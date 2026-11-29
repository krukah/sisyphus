//! The config, written by nix/module.nix to /etc/sisyphus/config.json.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// SQLite checkpoint, FAILED.md, attempt logs and the repos' sisyphus clones.
    pub state_dir: PathBuf,
    pub image: Image,
    /// pi's models.json for inside the sandbox (Ollama via host.docker.internal).
    pub pi_models: PathBuf,
    /// pi model, e.g. `ollama/qwen3-coder:30b`.
    pub model: String,
    /// Where Ollama listens on the Mac, for the liveness check.
    pub ollama: String,
    /// Failed attempts (plan or implement) before giving up on a subtask.
    pub max_attempts: i64,
    pub max_subtasks: usize,
    /// Tasks failing in a row before sisyphus pauses.
    pub breaker_failures: u32,
    pub breaker_pause_secs: u64,
    /// Sleep between TASKS.md checks when there's nothing to do.
    pub idle_secs: u64,
    pub timeouts: Timeouts,
    pub container: Container,
    pub repos: Vec<Repo>,
}

#[derive(Deserialize)]
pub struct Image {
    pub tag: String,
    /// Directory holding the Dockerfile and verify.sh.
    pub context: PathBuf,
    #[serde(rename = "buildArgs")]
    pub build_args: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct Timeouts {
    pub plan: u64,
    pub implement: u64,
    pub verify: u64,
}

#[derive(Deserialize)]
pub struct Container {
    pub cpus: String,
    pub memory: String,
}

#[derive(Deserialize)]
pub struct Repo {
    pub name: String,
    /// The checkout on the Mac (e.g. ~/Code/noether-labs). Sisyphus clones it and
    /// never touches its working tree; finished work is pushed back to it as
    /// the `sisyphus` branch.
    pub path: PathBuf,
    /// Branch the work starts from and TASKS.md is read from.
    pub base: String,
}

impl Config {
    pub fn load(path: &str) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {path}"))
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
