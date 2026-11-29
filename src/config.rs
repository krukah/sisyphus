//! Settings. Built-in defaults, then `~/.config/sisyphus/config.json` (any
//! subset of the fields of [`Settings`]), plus the repos in
//! `~/.config/sisyphus/repos.json`. Both files are optional and re-read every
//! loop, so edits apply without a restart.
//!
//! What Nix builds (the sandbox's Dockerfile and scripts, the image tag, the
//! pi and Rust versions it installs) is baked into the binary at build time;
//! a plain `cargo build` falls back to ./sandbox and a `sisyphus:dev` tag.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SANDBOX: &str = match option_env!("SISYPHUS_SANDBOX") {
    Some(s) => s,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/sandbox"),
};
const IMAGE_TAG: &str = match option_env!("SISYPHUS_IMAGE_TAG") {
    Some(s) => s,
    None => "sisyphus:dev",
};
const PI_VERSION: &str = match option_env!("SISYPHUS_PI_VERSION") {
    Some(s) => s,
    None => "1.6.0",
};
const RUST_VERSION: &str = match option_env!("SISYPHUS_RUST_VERSION") {
    Some(s) => s,
    None => "stable",
};

/// What `~/.config/sisyphus/config.json` may set. Every field is optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Settings {
    /// pi model: `ollama/<a model Ollama has pulled>`.
    pub model: String,
    /// Context pi assumes. Every 32k costs ~3 GB of KV cache on the GPU.
    pub context_window: u64,
    /// Where Ollama listens on the Mac.
    pub ollama: String,
    /// Failed attempts (plan or implement) before giving up on a subtask.
    pub max_attempts: i64,
    pub max_subtasks: usize,
    /// Tasks failing in a row before sisyphus pauses, and for how long.
    pub breaker_failures: u32,
    pub breaker_pause_minutes: u64,
    /// Sleep between TASKS.md checks when there's nothing to do.
    pub idle_minutes: u64,
    pub timeout_minutes: Timeouts,
    pub container: Container,
    /// Repos to work on, in addition to those in repos.json.
    pub repos: Vec<RepoSpec>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: "ollama/qwen3-coder:30b".into(),
            context_window: 65536,
            ollama: "127.0.0.1:11434".into(),
            max_attempts: 3,
            max_subtasks: 8,
            breaker_failures: 4,
            breaker_pause_minutes: 60,
            idle_minutes: 5,
            timeout_minutes: Timeouts::default(),
            container: Container::default(),
            repos: Vec::new(),
        }
    }
}

#[derive(Deserialize, Clone, Copy)]
#[serde(default, deny_unknown_fields)]
pub struct Timeouts {
    pub plan: u64,
    pub implement: u64,
    pub verify: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        // The planner is one model call with no tools.
        Self {
            plan: 5,
            implement: 45,
            verify: 40,
        }
    }
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Container {
    pub cpus: String,
    /// Per container. The GPU wires most of the RAM; OrbStack's VM gets the rest.
    pub memory: String,
}

impl Default for Container {
    fn default() -> Self {
        Self {
            cpus: "8".into(),
            memory: "12g".into(),
        }
    }
}

/// A repo as written in the settings: only `path` is required.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSpec {
    pub path: PathBuf,
    pub name: Option<String>,
    pub base: Option<String>,
}

pub struct Config {
    /// SQLite checkpoint, FAILED.md, attempt logs and the repos' sisyphus clones.
    pub state_dir: PathBuf,
    pub config_dir: PathBuf,
    pub image: Image,
    /// pi's models.json for inside the sandbox, written from `model`.
    pub pi_models: PathBuf,
    pub model: String,
    pub ollama: String,
    pub max_attempts: i64,
    pub max_subtasks: usize,
    pub breaker_failures: u32,
    pub breaker_pause_secs: u64,
    pub idle_secs: u64,
    /// In seconds.
    pub timeouts: Timeouts,
    pub container: Container,
    pub repos: Vec<Repo>,
}

pub struct Image {
    pub tag: String,
    /// Directory holding the Dockerfile and the sandbox's scripts.
    pub context: PathBuf,
    pub build_args: BTreeMap<String, String>,
}

pub struct Repo {
    pub name: String,
    /// The checkout on the Mac (e.g. ~/Code/project). Sisyphus clones it and
    /// never touches its working tree; finished work is pushed back to it as
    /// the `sisyphus` branch.
    pub path: PathBuf,
    /// Branch the work starts from and TASKS.md is read from.
    pub base: String,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn dir(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(|| home().join(default), PathBuf::from)
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

impl Config {
    /// `$SISYPHUS_CONFIG_DIR` (default ~/.config/sisyphus) and
    /// `$SISYPHUS_STATE_DIR` (default ~/.local/state/sisyphus).
    pub fn load() -> Result<Self> {
        let config_dir = dir("SISYPHUS_CONFIG_DIR", ".config/sisyphus");
        let state_dir = dir("SISYPHUS_STATE_DIR", ".local/state/sisyphus");
        let s: Settings = read(&config_dir.join("config.json"))?.unwrap_or_default();
        let extra: Vec<RepoSpec> = read(&config_dir.join("repos.json"))?.unwrap_or_default();
        let mut repos: Vec<Repo> = Vec::new();
        for spec in s.repos.into_iter().chain(extra) {
            let repo = Repo {
                name: match spec.name {
                    Some(n) => n,
                    None => spec
                        .path
                        .file_name()
                        .with_context(|| format!("repo path {}", spec.path.display()))?
                        .to_string_lossy()
                        .into_owned(),
                },
                path: spec.path,
                base: spec.base.unwrap_or_else(|| "main".into()),
            };
            if repos.iter().any(|r| r.name == repo.name) {
                bail!("two repos are named {:?}; give one a `name`", repo.name);
            }
            repos.push(repo);
        }

        let Some(model_id) = s.model.strip_prefix("ollama/") else {
            bail!("model {:?} must be ollama/<model>", s.model);
        };
        std::fs::create_dir_all(&state_dir)?;
        let pi_models = state_dir.join("pi-models.json");
        let models = serde_json::json!({
            "providers": { "ollama": {
                "name": "Ollama (this Mac)",
                "baseUrl": "http://host.docker.internal:11434/v1",
                "api": "openai-completions",
                "apiKey": "ollama",
                "models": [{
                    "id": model_id,
                    "reasoning": false,
                    "input": ["text"],
                    "contextWindow": s.context_window,
                }],
            }},
        });
        std::fs::write(&pi_models, serde_json::to_string_pretty(&models)?)?;

        let minutes = |m: u64| m * 60;
        Ok(Self {
            state_dir,
            config_dir,
            image: Image {
                tag: IMAGE_TAG.into(),
                context: SANDBOX.into(),
                build_args: [
                    ("PI_VERSION".to_string(), PI_VERSION.to_string()),
                    ("RUST_VERSION".to_string(), RUST_VERSION.to_string()),
                ]
                .into(),
            },
            pi_models,
            model: s.model,
            ollama: s.ollama,
            max_attempts: s.max_attempts,
            max_subtasks: s.max_subtasks,
            breaker_failures: s.breaker_failures,
            breaker_pause_secs: minutes(s.breaker_pause_minutes),
            idle_secs: minutes(s.idle_minutes),
            timeouts: Timeouts {
                plan: minutes(s.timeout_minutes.plan),
                implement: minutes(s.timeout_minutes.implement),
                verify: minutes(s.timeout_minutes.verify),
            },
            container: s.container,
            repos,
        })
    }

    pub fn repo(&self, name: &str) -> Option<&Repo> {
        self.repos.iter().find(|r| r.name == name)
    }

    pub fn db(&self) -> PathBuf {
        self.state_dir.join("sisyphus.db")
    }

    pub fn failed_md(&self) -> PathBuf {
        self.state_dir.join("FAILED.md")
    }

    pub fn log(&self, name: &str) -> PathBuf {
        self.state_dir.join("logs").join(name)
    }

    pub fn work(&self, repo: &str) -> PathBuf {
        self.state_dir.join("work").join(repo)
    }
}
