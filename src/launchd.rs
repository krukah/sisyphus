//! `sisyphus install` / `uninstall`: a per-user launchd agent that runs
//! `sisyphus run` at login and restarts it if it dies.
//!
//! The agent points at a GC root in the state dir, so the Nix store path it
//! runs can't be collected out from under it. Install from wherever the binary
//! lives: `nix run github:krukah/sisyphus -- install`, or after
//! `nix profile install github:krukah/sisyphus`. Running `install` again
//! moves the agent to the binary you ran it from.

use crate::config::Config;
use anyhow::{Context, Result, bail};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const LABEL: &str = "io.github.krukah.sisyphus";

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn plist_path() -> PathBuf {
    home()
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

fn log_path() -> PathBuf {
    home().join("Library/Logs/sisyphus.log")
}

fn domain() -> Result<String> {
    let out = Command::new("id").arg("-u").output()?;
    Ok(format!(
        "gui/{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

/// /nix/store/<hash>-sisyphus-x.y.z for a binary inside the store.
fn store_root(exe: &Path) -> Option<PathBuf> {
    let parts: Vec<Component> = exe.components().collect();
    let is_store =
        parts.len() > 3 && parts[1].as_os_str() == "nix" && parts[2].as_os_str() == "store";
    is_store.then(|| parts[..4].iter().collect())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn install(cfg: &Config) -> Result<()> {
    let exe = std::env::current_exe()?
        .canonicalize()
        .context("finding the running binary")?;
    let program = match store_root(&exe) {
        Some(root) => {
            // Root the store path; the agent runs the wrapper inside it (bin/sisyphus
            // puts git on PATH), not the unwrapped binary we're running as.
            let link = cfg.state_dir.join("current");
            let ok = Command::new("nix-store")
                .args(["--realise"])
                .arg(&root)
                .arg("--add-root")
                .arg(&link)
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                bail!("couldn't add a GC root for {}", root.display());
            }
            link.join("bin/sisyphus")
        }
        None => {
            eprintln!(
                "note: {} isn't in the Nix store; the agent will run it in place",
                exe.display()
            );
            exe
        }
    };

    let path = [
        "/usr/local/bin", // OrbStack's docker
        &home().join(".orbstack/bin").to_string_lossy(),
        "/usr/bin",
        "/bin",
    ]
    .join(":");
    let log = log_path();
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{program}</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>60</integer>
  <key>ProcessType</key><string>Background</string>
  <key>EnvironmentVariables</key>
  <dict><key>PATH</key><string>{path}</string></dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        program = xml(&program.to_string_lossy()),
        path = xml(&path),
        log = xml(&log.to_string_lossy()),
    );
    let file = plist_path();
    std::fs::create_dir_all(file.parent().unwrap_or(&file))?;
    std::fs::write(&file, plist)?;

    let domain = domain()?;
    // Replace a running agent, if any.
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{LABEL}")])
        .stderr(std::process::Stdio::null())
        .status();
    let ok = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&file)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        bail!("launchctl bootstrap {} failed", file.display());
    }
    println!(
        "installed {LABEL}: runs {} at login, restarts if it dies\n  log: {}\n  repos: {} ({} configured)",
        program.display(),
        log.display(),
        cfg.config_dir.join("repos.json").display(),
        cfg.repos.len()
    );
    Ok(())
}

pub fn uninstall(cfg: &Config) -> Result<()> {
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{}/{LABEL}", domain()?)])
        .stderr(std::process::Stdio::null())
        .status();
    for f in [plist_path(), cfg.state_dir.join("current")] {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", f.display()));
            }
            _ => {}
        }
    }
    println!(
        "uninstalled {LABEL}; state is still in {}",
        cfg.state_dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_store_root() {
        assert_eq!(
            store_root(Path::new(
                "/nix/store/abc-sisyphus-0.1.0/bin/.sisyphus-wrapped"
            )),
            Some(PathBuf::from("/nix/store/abc-sisyphus-0.1.0"))
        );
        assert_eq!(
            store_root(Path::new("/Users/me/target/release/sisyphus")),
            None
        );
    }
}
