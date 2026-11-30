//! The OrbStack sandbox. Every step (plan, implement, verify) is a fresh
//! `docker run --rm` that sees only the repo's sisyphus clone at /work, plus
//! caches. No home directory, SSH keys, git credentials or Docker socket.
//! The model itself stays on the Mac's GPU (containers can't reach it); pi
//! talks to Ollama through host.docker.internal.

use crate::config::Config;
use anyhow::{Context, Result};
use std::fs::File;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const LABEL: &str = "sisyphus=1";

pub enum Run {
    Exited(i32),
    TimedOut,
    /// Docker itself failed (exit 125): not the model's fault.
    Infra,
}

fn docker(args: &[&str]) -> bool {
    Command::new("docker")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn ollama_up(cfg: &Config) -> bool {
    cfg.ollama
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok())
}

/// Everything sisyphus needs from the outside world, or why it should wait.
pub fn ready(cfg: &Config) -> Result<(), String> {
    if !docker(&["info"]) {
        return Err("OrbStack isn't running".into());
    }
    if !ollama_up(cfg) {
        return Err(format!("Ollama isn't answering on {}", cfg.ollama));
    }
    if !docker(&["image", "inspect", &cfg.image.tag]) {
        eprintln!(
            "{} building sandbox image {}",
            crate::stamp(),
            cfg.image.tag
        );
        let log = cfg.log("image.log");
        let ok = File::create(&log).ok().and_then(|out| {
            let mut cmd = Command::new("docker");
            cmd.args(["build", "--pull", "-t", &cfg.image.tag]);
            for (k, v) in &cfg.image.build_args {
                cmd.arg("--build-arg").arg(format!("{k}={v}"));
            }
            cmd.arg(&cfg.image.context)
                .stdout(out.try_clone().ok()?)
                .stderr(out);
            cmd.status().ok()
        });
        if !ok.is_some_and(|s| s.success()) {
            return Err(format!("sandbox image build failed, see {}", log.display()));
        }
    }
    Ok(())
}

/// Remove sandboxes left behind by a crash or a kill.
pub fn reap() {
    let Ok(out) = Command::new("docker")
        .args(["ps", "-aq", "--filter", &format!("label={LABEL}")])
        .output()
    else {
        return;
    };
    for id in String::from_utf8_lossy(&out.stdout).split_whitespace() {
        docker(&["rm", "-f", id]);
    }
}

/// Create a build volume once, owned by the sandbox's `node` user (a new
/// volume mounted where the image has no directory is root's).
fn volume(cfg: &Config, name: &str) -> Result<()> {
    if docker(&["volume", "inspect", name]) {
        return Ok(());
    }
    let ok = docker(&["volume", "create", name])
        && docker(&[
            "run",
            "--rm",
            "--label",
            LABEL,
            "--user",
            "root",
            "-v",
            &format!("{name}:/v"),
            &cfg.image.tag,
            "chown",
            "node:node",
            "/v",
        ]);
    if !ok {
        docker(&["volume", "rm", name]);
        anyhow::bail!("creating build volume {name}");
    }
    Ok(())
}

/// Run `argv` in a fresh sandbox, output to `log`, killed after `timeout` seconds.
pub fn run(
    cfg: &Config,
    ws: &Path,
    name: &str,
    argv: &[&str],
    log: &Path,
    timeout: u64,
) -> Result<Run> {
    let out = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    // Toolchain volumes are per image, so bumping a pin starts them fresh.
    let v = cfg.image.tag.rsplit(':').next().unwrap_or("latest");
    let repo = ws
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Build output lives in per-repo volumes inside the VM, not in the shared
    // folder: Lean maps thousands of Mathlib files at once and runs OrbStack's
    // Mac-side file server out of handles ("Too many open files"). Faster, too.
    let builds = [
        (format!("sisyphus-lake-{repo}"), "/work/.lake"),
        (format!("sisyphus-target-{repo}"), "/work/target"),
    ];
    if builds.iter().any(|(vol, _)| volume(cfg, vol).is_err()) {
        return Ok(Run::Infra);
    }
    let mut mounts = vec![
        format!("{}:/work", ws.display()),
        format!(
            "{}:/home/node/.pi/agent/models.json:ro",
            cfg.pi_models.display()
        ),
        "sisyphus-cargo:/cache/cargo".to_string(),
        format!("sisyphus-rustup-{v}:/opt/rustup"),
        format!("sisyphus-elan-{v}:/opt/elan"),
    ];
    mounts.extend(builds.iter().map(|(vol, dst)| format!("{vol}:{dst}")));
    // Unique, so a container that outlived a crash can never block the name.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = &format!("{name}-{nanos:x}");
    let mut cmd = Command::new("docker");
    cmd.args(["run", "--rm", "--init", "--name", name, "--label", LABEL])
        .args([
            "--cpus",
            &cfg.container.cpus,
            "--memory",
            &cfg.container.memory,
            "--pids-limit",
            "4096",
        ])
        .args([
            "--security-opt",
            "no-new-privileges",
            "--cap-drop",
            "ALL",
            "-w",
            "/work",
        ]);
    for m in &mounts {
        cmd.arg("-v").arg(m);
    }
    cmd.arg(&cfg.image.tag)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);

    let mut child = cmd.spawn().context("starting docker")?;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(match status.code() {
                Some(125) | None => Run::Infra,
                Some(code) => Run::Exited(code),
            });
        }
        if Instant::now() > deadline {
            // Killing the client leaves the container running; remove it.
            docker(&["rm", "-f", name]);
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Run::TimedOut);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// pi, headless, as a brand-new process: no session, no memory of earlier
/// attempts beyond what the prompt says. That's the context wipe.
///
/// pi's default system prompt (its own `<tools>` list and rules) makes
/// qwen3-coder write tool calls out as text that Ollama doesn't parse: 2 real
/// calls in 5 tries, against 5 in 5 with a blank one. So the system prompt is
/// blank (an empty one means "default" to pi) and the rules are in `prompt`.
/// pi's own `edit` takes an array of objects, which qwen3-coder can't express
/// in its tool-call format (Ollama drops the stream mid-call), so
/// sandbox/edit.ts replaces it with flat `path`, `oldText`, `newText`.
/// Output is pi's JSON event stream, cut down to a readable log by
/// sandbox/events.js, which ends with `SISYPHUS_TOOL_CALLS=<n>`.
pub fn pi(
    cfg: &Config,
    ws: &Path,
    name: &str,
    prompt: &str,
    tools: bool,
    log: &Path,
    timeout: u64,
) -> Result<Run> {
    let mut argv = vec![
        "bash",
        "-c",
        "set -o pipefail; pi \"$@\" | node /usr/local/lib/sisyphus/events.js",
        "pi",
        "-p",
        "--mode",
        "json",
        "--system-prompt",
        " ",
        "--no-session",
        "--offline",
        "--no-approve",
        "--no-extensions",
        "--extension",
        "/usr/local/lib/sisyphus/edit.ts",
        "--no-skills",
        "--no-prompt-templates",
        "--no-mcp",
        "--model",
        &cfg.model,
    ];
    if !tools {
        argv.push("--no-tools");
    }
    argv.extend(["--", prompt]);
    run(cfg, ws, name, &argv, log, timeout)
}

/// How many tools pi called, from the log's last `SISYPHUS_TOOL_CALLS=`.
pub fn tool_calls(log: &Path) -> Option<u64> {
    std::fs::read_to_string(log)
        .ok()?
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("SISYPHUS_TOOL_CALLS=")?.trim().parse().ok())
}

/// `sisyphus-verify` (sandbox/verify.sh) and the Lean `sorry` count it reports.
pub fn verify(cfg: &Config, ws: &Path, name: &str, log: &Path) -> Result<(Run, i64)> {
    let run = run(
        cfg,
        ws,
        name,
        &["sisyphus-verify"],
        log,
        cfg.timeouts.verify,
    )?;
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let sorry = text
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("SISYPHUS_SORRY=")?.trim().parse().ok())
        .unwrap_or(0);
    Ok((run, sorry))
}

/// The last `max` bytes of a log, for feeding back to the model.
pub fn tail(path: &Path, max: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}
