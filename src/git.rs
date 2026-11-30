//! Git, run on the Mac against sisyphus's own clone of each repo.
//!
//! The sandbox writes the working tree (state/work/<repo>), so the git dir
//! lives outside it (state/git/<repo>) and git never looks for one in the tree:
//! otherwise a sandboxed step could plant `core.fsmonitor` or a hook in
//! .git/config and have the Mac run it. Your global and system git config are
//! ignored too, so in-tree .gitattributes can't reach a driver defined there.

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// state/work/<repo> -> state/git/<repo>
fn git_dir(dir: &Path) -> PathBuf {
    let state = dir.parent().and_then(Path::parent).unwrap_or(dir);
    state.join("git").join(dir.file_name().unwrap_or_default())
}

fn command() -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    cmd
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command()
        .arg("--git-dir")
        .arg(git_dir(dir))
        .arg("--work-tree")
        .arg(dir)
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "HEAD"])
}

/// Throw away everything since `rev`, untracked files included. Ignored files
/// (target/, .lake/) stay, so builds stay incremental.
pub fn reset(dir: &Path, rev: &str) -> Result<()> {
    git(dir, &["reset", "--quiet", "--hard", rev])?;
    git(dir, &["clean", "-fdq"])?;
    Ok(())
}

/// New, untracked files (not ignored ones).
pub fn untracked(dir: &Path) -> Result<Vec<String>> {
    Ok(git(dir, &["ls-files", "--others", "--exclude-standard"])?
        .lines()
        .map(str::to_string)
        .collect())
}

/// Stage everything and return the diff against `rev`.
pub fn staged_diff(dir: &Path, rev: &str) -> Result<String> {
    git(dir, &["add", "-A"])?;
    git(
        dir,
        &["diff", "--cached", "--no-color", "--no-ext-diff", rev],
    )
}

pub fn commit(dir: &Path, subject: &str, body: &str) -> Result<String> {
    git(dir, &["add", "-A"])?;
    git(
        dir,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            subject,
            "-m",
            body,
        ],
    )?;
    head(dir)
}

/// Clone `source` to `dir` once, configured for unattended commits.
pub fn clone(source: &Path, dir: &Path) -> Result<()> {
    let gd = git_dir(dir);
    if gd.exists() {
        std::fs::create_dir_all(dir)?;
        return Ok(());
    }
    std::fs::create_dir_all(dir.parent().unwrap_or(dir))?;
    std::fs::create_dir_all(gd.parent().unwrap_or(&gd))?;
    let out = command()
        .args(["clone", "--quiet", "--no-hardlinks", "--separate-git-dir"])
        .arg(&gd)
        .arg(source)
        .arg(dir)
        .output()?;
    if !out.status.success() {
        bail!(
            "git clone {}: {}",
            source.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    for (key, value) in [
        ("user.name", "sisyphus"),
        ("user.email", "sisyphus@localhost"),
        // Signing would wait on 1Password / Touch ID that nobody is there to give.
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
        ("core.fsmonitor", "false"),
    ] {
        git(dir, &["config", key, value])?;
    }
    // The `gitdir:` pointer clone leaves behind; git is always told where to look.
    std::fs::remove_file(dir.join(".git"))?;
    Ok(())
}
