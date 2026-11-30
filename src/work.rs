//! The loop: TASKS.md -> plan -> (implement -> verify -> commit) per subtask.
//!
//! Circuit breakers, innermost first:
//! - a step that runs past its timeout is killed and counts as a failure;
//! - a subtask (or a plan) gets `max_attempts` tries, each from a clean reset
//!   to where it started; then the whole task is rolled back with
//!   `git reset --hard`, logged to FAILED.md, and sisyphus moves on;
//! - `breaker_failures` failed tasks in a row pause sisyphus for
//!   `breaker_pause_secs` and post a notification;
//! - Ollama or OrbStack being down never burns attempts: sisyphus waits.

use crate::config::{Config, Repo};
use crate::db::{Db, Task};
use crate::git::{self, git};
use crate::sandbox::{self, Run};
use crate::stamp;
use anyhow::{Result, anyhow};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const BRANCH: &str = "sisyphus";
const FEEDBACK: usize = 6000;
const ALREADY_DONE: &str = "ALREADY DONE";

enum Outcome {
    Pass,
    /// No changes, the model says an earlier subtask already did it, and the
    /// repo verifies.
    AlreadyDone,
    Fail(String),
    Infra,
}

enum Ended {
    Done,
    Failed,
    Later,
}

pub fn run(mut cfg: Config) -> Result<()> {
    fs::create_dir_all(cfg.state_dir.join("logs"))?;
    let lock = File::create(cfg.state_dir.join("sisyphus.lock"))?;
    lock.try_lock()
        .map_err(|_| anyhow!("another sisyphus is already running"))?;
    let db = Db::open(&cfg.db())?;
    sandbox::reap();
    eprintln!(
        "{} sisyphus started, {} repo(s), state in {}",
        stamp(),
        cfg.repos.len(),
        cfg.state_dir.display()
    );

    let mut failed_in_a_row = 0;
    loop {
        // The settings and repos files are re-read every round; a broken edit
        // keeps the last good config.
        match Config::load() {
            Ok(fresh) => cfg = fresh,
            Err(e) => eprintln!("{} keeping the last good config: {e:#}", stamp()),
        }
        if let Err(why) = sandbox::ready(&cfg) {
            eprintln!("{} waiting: {why}", stamp());
            sleep(60);
            continue;
        }
        for repo in &cfg.repos {
            if let Err(e) = import(&cfg, &db, repo) {
                eprintln!("{} {}: couldn't read TASKS.md: {e:#}", stamp(), repo.name);
            }
        }
        let Some(task) = db.next_task()? else {
            sleep(cfg.idle_secs);
            continue;
        };
        eprintln!(
            "{} {} #{} ({}): {}",
            stamp(),
            task.repo,
            task.id,
            task.status,
            task.text
        );
        let ended = run_task(&cfg, &db, &task).unwrap_or_else(|e| {
            // Not the model's doing (git, disk, …): fail the task rather than
            // retrying something that may never work.
            let why = format!("{e:#}");
            eprintln!("{} {} #{} errored: {why}", stamp(), task.repo, task.id);
            let _ = db.finish_task(task.id, "failed", Some(&why));
            let _ = failed(&cfg, &task, "error", &why, None);
            Ended::Failed
        });
        match ended {
            Ended::Done => failed_in_a_row = 0,
            Ended::Later => sleep(60),
            Ended::Failed => {
                failed_in_a_row += 1;
                if failed_in_a_row >= cfg.breaker_failures {
                    let msg = format!(
                        "{failed_in_a_row} tasks failed in a row; pausing for {} min",
                        cfg.breaker_pause_secs / 60
                    );
                    eprintln!("{} breaker: {msg}", stamp());
                    append(
                        &cfg.failed_md(),
                        &format!("## {} — breaker tripped\n\n{msg}.\n\n", stamp()),
                    )?;
                    notify(&msg);
                    sleep(cfg.breaker_pause_secs);
                    failed_in_a_row = 0;
                }
            }
        }
    }
}

/// Read the open items (`- [ ] …`) from TASKS.md on the repo's base branch.
fn import(cfg: &Config, db: &Db, repo: &Repo) -> Result<()> {
    let ws = workspace(cfg, repo)?;
    git(&ws, &["fetch", "--quiet", "origin"])?;
    let md = git(&ws, &["show", &format!("origin/{}:TASKS.md", repo.base)]).unwrap_or_default();
    let open: Vec<String> = md
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("- [ ] "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    db.sync_tasks(&repo.name, &open)
}

fn workspace(cfg: &Config, repo: &Repo) -> Result<PathBuf> {
    let ws = cfg.work(&repo.name);
    git::clone(&repo.path, &ws)?;
    Ok(ws)
}

/// Check out the rolling `sisyphus` branch, clean, with the base branch merged in.
fn prepare(db: &Db, ws: &Path, repo: &Repo) -> Result<()> {
    let upstream = format!("origin/{}", repo.base);
    if git(
        ws,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{BRANCH}"),
        ],
    )
    .is_ok()
    {
        git(ws, &["checkout", "--quiet", "--force", BRANCH])?;
    } else {
        git(
            ws,
            &["checkout", "--quiet", "--force", "-b", BRANCH, &upstream],
        )?;
    }
    git::reset(ws, "HEAD")?;
    if git(ws, &["merge", "--quiet", "--no-edit", &upstream]).is_err() {
        // You add tasks on the base branch while sisyphus ticks them off on
        // its own: TASKS.md conflicts are routine. Take yours, re-tick.
        let conflicted = git(ws, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
        if conflicted.trim() == "TASKS.md" {
            git(ws, &["checkout", "--theirs", "TASKS.md"])?;
            tick_file(&ws.join("TASKS.md"), &db.done_tasks(&repo.name)?)?;
            git(ws, &["add", "TASKS.md"])?;
            git(ws, &["commit", "--quiet", "--no-verify", "--no-edit"])?;
            return Ok(());
        }
        let _ = git(ws, &["merge", "--abort"]);
        eprintln!(
            "{} {}: {upstream} doesn't merge cleanly into {BRANCH}; carrying on without it",
            stamp(),
            repo.name
        );
    }
    Ok(())
}

fn run_task(cfg: &Config, db: &Db, task: &Task) -> Result<Ended> {
    let Some(repo) = cfg.repo(&task.repo) else {
        db.finish_task(task.id, "failed", Some("repo is no longer configured"))?;
        return Ok(Ended::Failed);
    };
    let ws = workspace(cfg, repo)?;
    let name = |what: &str| format!("sisyphus-{}-{what}", task.id);

    // 1. Baseline: the starting point must verify, or no attempt can pass. If
    // it doesn't, fixing it becomes subtask 0, ahead of the task's own plan.
    let base = match &task.base {
        Some(base) => base.clone(),
        None => {
            prepare(db, &ws, repo)?;
            let log = cfg.log(&format!("{}-baseline.log", task.id));
            let (run, sorry) = sandbox::verify(cfg, &ws, &name("baseline"), &log)?;
            let red = match run {
                Run::Exited(0) => false,
                Run::Infra => return Ok(Ended::Later),
                Run::TimedOut => {
                    db.finish_task(task.id, "failed", Some("base verify timed out"))?;
                    let why = sandbox::tail(&log, FEEDBACK);
                    failed(cfg, task, "verifying the base branch timed out", &why, None)?;
                    return Ok(Ended::Failed);
                }
                Run::Exited(_) => true,
            };
            let base = git::head(&ws)?;
            db.start_task(task.id, &base, sorry)?;
            if red {
                let text = fs::read_to_string(&log).unwrap_or_default();
                let errors = lean_errors(&text, &ws).unwrap_or_else(|| verify_errors(&text));
                eprintln!(
                    "{} #{} base doesn't verify; fixing that first",
                    stamp(),
                    task.id
                );
                db.add_repair(
                    task.id,
                    &format!(
                        "Fix the checks that already fail on the base branch (before this task)\n\n\
                         Make `sisyphus-verify` pass with the smallest change that keeps behavior: \
                         this is not the task itself. What fails:\n```text\n{errors}\n```"
                    ),
                )?;
            }
            base
        }
    };

    // 2. Plan.
    if db.planned_count(task.id)? == 0 {
        loop {
            if db.attempts(task.id, None, "plan")? >= cfg.max_attempts {
                let why = db.last_error(task.id, None, "plan")?.unwrap_or_default();
                return give_up(cfg, db, &ws, task, &base, "planning", &why);
            }
            git::reset(&ws, &base)?;
            let log = cfg.log(&format!("{}-plan-{}.log", task.id, stamp_file()));
            let attempt = db.start_attempt(task.id, None, "plan", &log)?;
            let previous = db.last_error(task.id, None, "plan")?;
            match plan(cfg, &ws, &name("plan"), task, previous.as_deref(), &log)? {
                Ok(subtasks) => {
                    db.finish_attempt(attempt, "pass", None)?;
                    db.set_plan(task.id, &subtasks)?;
                    eprintln!(
                        "{} #{} planned {} subtask(s)",
                        stamp(),
                        task.id,
                        subtasks.len()
                    );
                    break;
                }
                Err(Outcome::Infra) => {
                    db.finish_attempt(attempt, "infra", None)?;
                    return Ok(Ended::Later);
                }
                Err(Outcome::Fail(why)) => db.finish_attempt(attempt, "fail", Some(&why))?,
                Err(Outcome::Pass | Outcome::AlreadyDone) => unreachable!(),
            }
        }
    }

    // 3. Implement -> verify -> commit, one subtask at a time.
    let total = db.subtask_count(task.id)?;
    let mut done: Vec<String> = db
        .subtasks(task.id, "done")?
        .into_iter()
        .map(|s| subject(&s.text))
        .collect();
    for sub in db.subtasks(task.id, "queued")? {
        let sub_base = match &sub.base {
            Some(b) => b.clone(),
            None => {
                let h = git::head(&ws)?;
                db.set_subtask_base(sub.id, &h)?;
                h
            }
        };
        loop {
            if db.attempts(task.id, Some(sub.id), "implement")? >= cfg.max_attempts {
                db.finish_subtask(sub.id, "failed", None)?;
                let why = db
                    .last_error(task.id, Some(sub.id), "implement")?
                    .unwrap_or_default();
                let what = format!("subtask {}/{total}: {}", sub.idx, sub.text);
                return give_up(cfg, db, &ws, task, &base, &what, &why);
            }
            git::reset(&ws, &sub_base)?;
            let log = cfg.log(&format!("{}-{}-{}.log", task.id, sub.idx, stamp_file()));
            let attempt = db.start_attempt(task.id, Some(sub.id), "implement", &log)?;
            let previous = history(&db.errors(task.id, Some(sub.id), "implement")?);
            let prompt =
                implement_prompt(task, &done, &sub.text, sub.idx, total, previous.as_deref());
            // A task that asks for a `sorry` to be proved isn't done while the
            // count is what it was: its last subtask has to bring it down.
            let below = (sub.idx == total && proves_sorry(&task.text))
                .then(|| db.base_sorry(task.id))
                .transpose()?;
            let outcome = implement(
                cfg,
                &ws,
                &name(&sub.idx.to_string()),
                &prompt,
                Goal {
                    task: &task.text,
                    below,
                },
                &sub_base,
                &log,
            )?;
            match outcome {
                Outcome::Pass => {
                    let sha = git::commit(
                        &ws,
                        &subject(&sub.text),
                        &format!("Sisyphus-Task: {} ({})", task.id, task.text),
                    )?;
                    db.finish_attempt(attempt, "pass", None)?;
                    db.finish_subtask(sub.id, "done", Some(&sha))?;
                    eprintln!(
                        "{} #{} {}/{total} committed {}",
                        stamp(),
                        task.id,
                        sub.idx,
                        &sha[..8]
                    );
                    break;
                }
                Outcome::AlreadyDone => {
                    db.finish_attempt(attempt, "pass", None)?;
                    db.finish_subtask(sub.id, "done", None)?;
                    eprintln!(
                        "{} #{} {}/{total} was already done",
                        stamp(),
                        task.id,
                        sub.idx
                    );
                    break;
                }
                Outcome::Fail(why) => {
                    eprintln!(
                        "{} #{} {}/{total} attempt failed",
                        stamp(),
                        task.id,
                        sub.idx
                    );
                    db.finish_attempt(attempt, "fail", Some(&why))?;
                }
                Outcome::Infra => {
                    db.finish_attempt(attempt, "infra", None)?;
                    return Ok(Ended::Later);
                }
            }
        }
        done.push(subject(&sub.text));
    }

    // 4. Tick it off in TASKS.md and hand the branch back to the Mac's checkout.
    tick(&ws, &task.text)?;
    publish(&ws, repo);
    db.finish_task(task.id, "done", None)?;
    eprintln!("{} #{} done", stamp(), task.id);
    Ok(Ended::Done)
}

fn plan(
    cfg: &Config,
    ws: &Path,
    name: &str,
    task: &Task,
    previous: Option<&str>,
    log: &Path,
) -> Result<Result<Vec<String>, Outcome>> {
    let all = git(ws, &["ls-files"])?;
    let all: Vec<&str> = all.lines().collect();
    let named = named_files(&task.text, &all);
    // The files the task names, then their neighbours, then the rest: a big
    // repo's listing is cut off, and the cut must not hide what matters.
    let dirs: Vec<&str> = named
        .iter()
        .filter_map(|f| f.rsplit_once('/').map(|(d, _)| d))
        .collect();
    let mut files: Vec<&str> = named.clone();
    files
        .extend(all.iter().filter(|f| {
            !named.contains(f) && dirs.iter().any(|d| f.starts_with(&format!("{d}/")))
        }));
    let rest: Vec<&str> = all.iter().filter(|f| !files.contains(f)).copied().collect();
    files.extend(rest);
    files.truncate(400);
    // The files the task names, in full (well, the first 8000 bytes): without
    // them the planner can only plan to go and look.
    let sources: String = named
        .iter()
        .take(3)
        .filter_map(|f| {
            let text = git(ws, &["show", &format!("HEAD:{f}")]).ok()?;
            Some(format!("--- {f} ---\n{}\n", trunc(&text, 8000)))
        })
        .collect();
    // No tools: given `read`, qwen3-coder can loop on it until the timeout
    // (~500 calls in 15 minutes, seen in testing). The docs it would read go
    // in the prompt instead; the implementer explores for itself.
    let docs: String = ["AGENTS.md", "CLAUDE.md", "README.md"]
        .iter()
        .filter_map(|f| {
            // From git, not the disk: a committed symlink stays a path.
            let text = git(ws, &["show", &format!("HEAD:{f}")]).ok()?;
            Some(format!("--- {f} ---\n{}\n", trunc(&text, 4000)))
        })
        .collect();
    let mut prompt = format!(
        "You are planning work on a repository.\n\n\
         Task: {}\n\nFiles:\n{}\n\n{docs}\n{sources}\n\
         Split the task into 1 to {} subtasks, in order. Each must be small \
         enough to finish in one go and must leave the repository building, lint-clean and passing its tests \
         (`sorry`, `axiom`, `#[allow]`, `#[ignore]` and `todo!()` are fine as stepping stones). Every subtask is a change to the code, \
         phrased as a commit subject (\"Add `foo` with tests\"), never just reading or examining. Keep tests with \
         the code they test. If the task is already small, return one subtask. Plan only what the task asks: \
         other open work you see in the files (another `sorry`, a TODO) belongs to other tasks.\n\n\
         End your reply with exactly one line of JSON and nothing after it:\n\
         {{\"subtasks\": [\"first subtask\", \"second subtask\"]}}\n",
        task.text,
        files.join("\n"),
        cfg.max_subtasks
    );
    if let Some(previous) = previous {
        prompt.push_str(&format!("\nYour previous plan was rejected: {previous}\n"));
    }
    match sandbox::pi(cfg, ws, name, &prompt, false, log, cfg.timeouts.plan)? {
        Run::Infra => return Ok(Err(Outcome::Infra)),
        Run::TimedOut => return Ok(Err(Outcome::Fail("planning timed out".into()))),
        Run::Exited(code) if code != 0 && !sandbox::ollama_up(cfg) => {
            return Ok(Err(Outcome::Infra));
        }
        Run::Exited(_) => {}
    }
    let out = fs::read_to_string(log).unwrap_or_default();
    Ok(
        match last_json_subtasks(&out)
            .map(|s| in_scope(changes_only(s, &task.text), &task.text, &sources))
        {
            Some(s) if !s.is_empty() && s.len() <= cfg.max_subtasks => Ok(s),
            Some(s) => Err(Outcome::Fail(format!(
                "{} subtasks; give between 1 and {}",
                s.len(),
                cfg.max_subtasks
            ))),
            None => Err(Outcome::Fail(
                "no {\"subtasks\": [...]} JSON line at the end of the reply".into(),
            )),
        },
    )
}

/// The parts of a Rust verify log worth showing: each rustc error in full
/// (message, location, source, help; up to the blank line that ends it) and
/// each failing test's output, without the warnings that bury them, at most
/// FEEDBACK bytes; the log's tail if none match.
fn verify_errors(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let mut blocks: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i];
        let error = t.starts_with("error")
            && !t.starts_with("error: could not compile")
            && !t.starts_with("error: aborting")
            && !t.starts_with("error: build failed")
            && !t.starts_with("error: test failed");
        let test = t.starts_with("---- ") || t.starts_with("thread '") || t.starts_with("FAILED");
        if !(error || test) {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < lines.len()
            && !lines[i].trim().is_empty()
            && !(error && lines[i].starts_with("error"))
        {
            i += 1;
        }
        let block = lines[start..i.min(start + 40)].join("\n");
        if !blocks.contains(&block) {
            blocks.push(block);
        }
    }
    if blocks.is_empty() {
        return last_lines(log, 40);
    }
    let total = blocks.len();
    let mut out = String::new();
    for (n, b) in blocks.iter().enumerate() {
        if !out.is_empty() && out.len() + b.len() > FEEDBACK {
            out.push_str(&format!("\n\n… and {} more", total - n));
            break;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(b);
    }
    out
}

/// What a failed verify tells the model: for Lean, every error with its goal
/// state and the source line it points at; for Rust, every error in full.
fn feedback(vlog: &Path, ws: &Path) -> String {
    let text = fs::read_to_string(vlog).unwrap_or_default();
    lean_errors(&text, ws).unwrap_or_else(|| verify_errors(&text))
}

/// Lean's `error: <file>.lean:<line>:<col>: <message>` blocks from a lake
/// log, each with its goals in full and the source line it points at. `None`
/// if there are none (a Rust failure, or lake failing before Lean ran).
fn lean_errors(log: &str, ws: &Path) -> Option<String> {
    const STARTS: &[&str] = &[
        "error",
        "warning:",
        "info:",
        "trace:",
        "✔",
        "⚠",
        "✖",
        "Some required",
        "== ",
        "SISYPHUS_",
    ];
    let lines: Vec<&str> = log.lines().collect();
    let mut blocks: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((file, line, rest)) = lean_position(lines[i]) else {
            i += 1;
            continue;
        };
        let mut block = vec![format!("{file}:{line}:{rest}")];
        if let Some(src) = fs::read_to_string(ws.join(&file))
            .ok()
            .and_then(|s| s.lines().nth(line.saturating_sub(1)).map(str::to_string))
        {
            block.push(format!("{line:>5} | {src}"));
        }
        i += 1;
        let body = i;
        while i < lines.len() && !STARTS.iter().any(|p| lines[i].starts_with(p)) {
            i += 1;
        }
        let shown = (i - body).min(40);
        block.extend(lines[body..body + shown].iter().map(|l| l.to_string()));
        if i - body > shown {
            block.push(format!("… ({} more lines)", i - body - shown));
        }
        blocks.push(block.join("\n"));
    }
    let total = blocks.len();
    let mut out = String::new();
    for (n, b) in blocks.iter().enumerate() {
        if !out.is_empty() && out.len() + b.len() > FEEDBACK {
            out.push_str(&format!("\n\n… and {} more errors", total - n));
            break;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(b);
    }
    (total > 0).then_some(out)
}

/// `error: ./Foo/Bar.lean:12:4: msg` -> ("Foo/Bar.lean", 12, "4: msg").
fn lean_position(l: &str) -> Option<(String, usize, &str)> {
    let rest = l.strip_prefix("error: ")?;
    let (file, rest) = rest.split_once(".lean:")?;
    let (line, rest) = rest.split_once(':')?;
    let line = line.parse().ok()?;
    let mut file = file.trim_start_matches("/work/");
    while let Some(f) = file.strip_prefix("./") {
        file = f;
    }
    Some((format!("{file}.lean"), line, rest))
}

/// The last failure in full, plus a line or two from each earlier one, so a
/// retry knows what was already tried and doesn't repeat it.
fn history(errors: &[String]) -> Option<String> {
    let (last, earlier) = errors.split_last()?;
    if earlier.is_empty() {
        return Some(last.clone());
    }
    let earlier: Vec<String> = earlier
        .iter()
        .map(|e| trunc(&last_lines(e, 4), 400))
        .collect();
    Some(format!(
        "{last}\n\nEarlier attempts at this subtask failed too, with:\n- {}",
        earlier.join("\n- ")
    ))
}

/// Files in the repo that the task text names, by path or by file name.
fn named_files<'a>(text: &str, files: &[&'a str]) -> Vec<&'a str> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "`'\"(),;:".contains(c))
        .map(|w| w.trim_end_matches('.'))
        .filter(|w| w.contains('.') || w.contains('/'))
        .collect();
    let mut out: Vec<&str> = Vec::new();
    for w in words {
        let hit = files
            .iter()
            .find(|f| **f == w || f.ends_with(&format!("/{w}")));
        if let Some(f) = hit.filter(|f| !out.contains(f)) {
            out.push(f);
        }
    }
    out
}

/// Declarations a source file defines: the word after `theorem`, `lemma`,
/// `def`, `fn`, `struct`, … (on the next line too, as house style puts it).
fn declared(sources: &str) -> Vec<&str> {
    const KEYWORDS: &[&str] = &[
        "theorem",
        "lemma",
        "def",
        "abbrev",
        "instance",
        "structure",
        "inductive",
        "fn",
        "struct",
        "enum",
        "trait",
    ];
    let words: Vec<&str> = words(sources).collect();
    let mut names: Vec<&str> = words
        .windows(2)
        .filter(|w| KEYWORDS.contains(&w[0]) && w[1].len() > 2)
        .map(|w| w[1])
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '\''))
        .map(|w| w.trim_matches('.'))
        .filter(|w| !w.is_empty())
}

/// When the task names a declaration, drop subtasks that name only *other*
/// declarations in the same files ("Prove `potential_nonneg`" planned as that plus the next
/// theorem down, which is its own task). Tasks that name none are left alone.
/// If nothing's left, the task itself is the one subtask.
fn in_scope(subtasks: Vec<String>, task: &str, sources: &str) -> Vec<String> {
    let decls = declared(sources);
    let mentioned = |text: &str| -> Vec<&str> {
        let ws: Vec<&str> = words(text).collect();
        decls.iter().copied().filter(|d| ws.contains(d)).collect()
    };
    let wanted = mentioned(task);
    if wanted.is_empty() {
        return subtasks;
    }
    let kept: Vec<String> = subtasks
        .into_iter()
        .filter(|s| {
            let m = mentioned(s);
            m.is_empty() || m.iter().any(|d| wanted.contains(d))
        })
        .collect();
    if kept.is_empty() {
        vec![task.to_string()]
    } else {
        kept
    }
}

/// Drop subtasks that only look ("Examine X", "Read Y"): they change nothing,
/// so they can only end as ALREADY DONE or a failure. If nothing's left, the
/// task itself is the one subtask.
fn changes_only(subtasks: Vec<String>, task: &str) -> Vec<String> {
    const LOOK: &[&str] = &[
        "examine",
        "read",
        "review",
        "understand",
        "investigate",
        "analyze",
        "analyse",
        "look",
        "explore",
        "inspect",
        "study",
        "check",
        "identify",
        "locate",
        "find",
        "research",
    ];
    let kept: Vec<String> = subtasks
        .into_iter()
        .filter(|s| {
            let first = s.split_whitespace().next().unwrap_or("").to_lowercase();
            !LOOK.contains(&first.trim_matches(|c: char| !c.is_alphanumeric()))
        })
        .collect();
    if kept.is_empty() {
        vec![task.to_string()]
    } else {
        kept
    }
}

/// The last `{"subtasks": [...]}` object in the output.
fn last_json_subtasks(out: &str) -> Option<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Plan {
        subtasks: Vec<String>,
    }
    out.match_indices('{').rev().find_map(|(i, _)| {
        let mut stream = serde_json::Deserializer::from_str(&out[i..]).into_iter::<Plan>();
        let plan = stream.next()?.ok()?;
        Some(
            plan.subtasks
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        )
    })
}

fn implement_prompt(
    task: &Task,
    done: &[String],
    sub: &str,
    idx: i64,
    total: i64,
    previous: Option<&str>,
) -> String {
    let done = if done.is_empty() {
        "(nothing yet)".to_string()
    } else {
        done.iter()
            .map(|d| format!("- {d}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut p = format!(
        "You are working unattended in a sandbox on the repository in the current directory. Nobody can answer \
         questions: make the change, check it, and stop.\n\n\
         Overall task: {}\n\nAlready done (committed):\n{done}\n\nYour subtask ({idx} of {total}): {sub}\n\n\
         Tools: `read` shows a file, `edit` replaces exact text (each oldText must match the file exactly and \
         uniquely; keep it short), `write` creates or rewrites a whole file, `bash` runs commands. Call the \
         tools directly; never write a tool call out as text.\n\n\
         Rules:\n\
         - Do only this subtask.\n\
         - Leave the repository clean. Rust: `cargo check --all-targets`, `cargo clippy --all-targets -- -D warnings` \
         and `cargo test` pass. Lean: `lake build` passes. Run these yourself before you stop.\n\
         - While you work, check one file fast with `sisyphus-check <file>`: for Lean it elaborates that file \
         and shows its errors and unsolved goals in seconds; for Rust it runs clippy and the tests of that \
         file's crate. Use it after every edit; run the full checks once at the end.\n\
         - Lean, stuck on a goal: put `exact?` (or `apply?`) where the proof of that goal goes and run \
         `sisyphus-check` on the file; it searches Mathlib and prints `Try this: ...` with a term that works. \
         Lemma arguments are often explicit proofs, e.g. `Finset.single_le_sum (fun i _ => h i) (Finset.mem_univ x)`.\n\
         - Don't use git. Don't edit TASKS.md or toolchain files. Don't add notes, summaries or any file the \
         subtask doesn't need.\n\
         - When the checks pass, stop: reply with what you changed. Don't keep running commands to report status.\n\
         - Don't delete tests or change theorem statements; those changes are rejected automatically.\n\
         - Prefer real implementations and proofs, but `sorry`, `axiom`, `#[allow(...)]`, `#[ignore]` and `todo!()` \
         are fine as stepping stones when they unblock this subtask. Say in your reply what you left open.\n\
         - If an earlier subtask already did this one, change nothing and end your reply with the line \
         ALREADY DONE.\n",
        task.text
    );
    if let Some(previous) = previous {
        p.push_str(&format!(
            "\nYour previous attempt was rolled back. It was rejected with:\n```text\n{previous}\n```\n"
        ));
    }
    p
}

/// What an attempt answers to beyond its checks: the task's text (files it
/// names aren't stray) and, for a task that proves a `sorry`, the count the
/// result has to get below.
struct Goal<'a> {
    task: &'a str,
    below: Option<i64>,
}

fn implement(
    cfg: &Config,
    ws: &Path,
    name: &str,
    prompt: &str,
    goal: Goal,
    sub_base: &str,
    log: &Path,
) -> Result<Outcome> {
    // A run with no tool calls at all is usually qwen3-coder writing its first
    // call out as text (missing `<tool_call>`), seconds in. That's a misfire,
    // not an attempt: run it again, a couple of times, before counting it.
    for tries in 1.. {
        match sandbox::pi(cfg, ws, name, prompt, true, log, cfg.timeouts.implement)? {
            Run::Infra => return Ok(Outcome::Infra),
            Run::TimedOut => {
                return Ok(Outcome::Fail(format!(
                    "timed out after {} min",
                    cfg.timeouts.implement / 60
                )));
            }
            Run::Exited(code) if code != 0 && !sandbox::ollama_up(cfg) => {
                return Ok(Outcome::Infra);
            }
            Run::Exited(_) => {}
        }
        if tries >= 3 || sandbox::tool_calls(log) != Some(0) {
            break;
        }
        git::reset(ws, sub_base)?;
    }
    // The model leaves notes and scratch files behind (PROOF_SUMMARY.md,
    // final_proof.lean at the root) however it's told not to. New markdown,
    // and new files at the top level, that the task doesn't name aren't the change.
    for f in git::untracked(ws)? {
        let stray = f.ends_with(".md") || !f.contains('/');
        if stray && !goal.task.contains(f.rsplit('/').next().unwrap_or(&f)) {
            let _ = fs::remove_file(ws.join(&f));
        }
    }
    let diff = git::staged_diff(ws, sub_base)?;
    let unchanged = diff.trim().is_empty();
    if unchanged
        && !fs::read_to_string(log)
            .unwrap_or_default()
            .contains(ALREADY_DONE)
    {
        return Ok(Outcome::Fail(if sandbox::tool_calls(log) == Some(0) {
            "you made no tool calls, so nothing changed: call `edit`, `write` and `bash` directly, \
             don't describe the calls in text"
                .to_string()
        } else {
            format!(
                "you didn't change anything (if an earlier subtask already did this, say {ALREADY_DONE})"
            )
        }));
    }
    if let Some(why) = guard(&diff) {
        return Ok(Outcome::Fail(why));
    }
    let vlog = log.with_extension("verify.log");
    let (run, sorry) = sandbox::verify(cfg, ws, &format!("{name}-verify"), &vlog)?;
    Ok(match run {
        Run::Exited(0) if goal.below.is_some_and(|base| sorry >= base) => Outcome::Fail(format!(
            "it builds, but the `sorry` the task is about is still there ({sorry} `sorry` \
             warnings, {} at the start). Replace it with a real proof.",
            goal.below.unwrap_or_default()
        )),
        Run::Infra => Outcome::Infra,
        Run::TimedOut => Outcome::Fail(format!(
            "verification timed out after {} min",
            cfg.timeouts.verify / 60
        )),
        Run::Exited(0) if unchanged => Outcome::AlreadyDone,
        Run::Exited(0) => Outcome::Pass,
        Run::Exited(_) => Outcome::Fail(feedback(&vlog, ws)),
    })
}

/// "Prove the `x` sorry", "Prove `foo` in Bar.lean": a task whose point is to
/// replace a `sorry`.
fn proves_sorry(task: &str) -> bool {
    let t = task.to_lowercase();
    t.starts_with("prove") || words(&t).any(|w| w == "sorry")
}

/// Reject the ways to make a check pass by moving the goalposts: editing the
/// task list or toolchain, deleting tests, restating theorems, or switching off
/// the Lean kernel. Placeholders (`sorry`, `axiom`, `#[allow]`, `#[ignore]`,
/// `todo!()`) are allowed: they're honest, visible stepping stones.
/// Heuristic, line-based, cheap; verification is still the real gate.
fn guard(diff: &str) -> Option<String> {
    const FROZEN: &[&str] = &[
        "TASKS.md",
        "lean-toolchain",
        "rust-toolchain",
        "rust-toolchain.toml",
    ];
    const LEAN: &[&str] = &["@[implemented_by", "debug.skipKernelTC"];
    const THEOREM: &[&str] = &["theorem ", "lemma ", "private theorem ", "private lemma "];
    let mut file = "";
    let mut problems: Vec<String> = Vec::new();
    // (file, statement): the part before `:=`, so re-proving a one-liner is fine.
    let (mut removed, mut added_stmts) = (Vec::new(), Vec::new());
    let mut flag = |p: String| {
        if !problems.contains(&p) {
            problems.push(p);
        }
    };
    for line in diff.lines() {
        if let Some(f) = line.strip_prefix("diff --git a/") {
            file = f.split(" b/").next().unwrap_or(f);
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        let (added, text) = match line.as_bytes().first() {
            Some(b'+') => (true, &line[1..]),
            Some(b'-') => (false, &line[1..]),
            _ => continue,
        };
        if FROZEN.contains(&file) {
            flag(format!("{file}: don't edit this file"));
            continue;
        }
        let code = text.trim();
        if file.ends_with(".lean") {
            if added {
                for pat in LEAN {
                    if has_token(code, pat) && !code.starts_with("--") {
                        flag(format!("{file}: added `{pat}`"));
                    }
                }
            }
            if THEOREM.iter().any(|k| code.starts_with(k)) {
                let stmt = (
                    file.to_string(),
                    code.split(":=").next().unwrap_or(code).trim().to_string(),
                );
                if added {
                    added_stmts.push(stmt)
                } else {
                    removed.push(stmt)
                }
            }
        }
        if file.ends_with(".rs")
            && !added
            && (code.starts_with("#[test]") || code.starts_with("#[tokio::test"))
        {
            flag(format!("{file}: removed a test"));
        }
    }
    for (file, stmt) in removed {
        if !added_stmts.contains(&(file.clone(), stmt.clone())) {
            flag(format!(
                "{file}: changed or removed a theorem statement (`{}`)",
                trunc(&stmt, 80)
            ));
        }
    }
    (!problems.is_empty())
        .then(|| format!("rejected before verification:\n- {}", problems.join("\n- ")))
}

/// `pat` appears in `code` not as part of a longer identifier.
fn has_token(code: &str, pat: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '\'' || c == '.';
    code.match_indices(pat).any(|(i, _)| {
        let before = code[..i].chars().next_back();
        let after = code[i + pat.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

/// Roll the task back, keep the wreckage on a branch, log it, move on.
fn give_up(
    cfg: &Config,
    db: &Db,
    ws: &Path,
    task: &Task,
    base: &str,
    what: &str,
    why: &str,
) -> Result<Ended> {
    let keep = format!("sisyphus-failed/{}", task.id);
    // Commit the last attempt so it's there to look at.
    let _ = git(ws, &["add", "-A"]);
    let _ = git(
        ws,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            &format!("wip: last failed attempt at #{}", task.id),
        ],
    );
    let kept = git(ws, &["branch", "--force", &keep, "HEAD"]).is_ok() && git::head(ws)? != base;
    git::reset(ws, base)?;
    db.finish_task(task.id, "failed", Some(what))?;
    failed(
        cfg,
        task,
        &format!("gave up on {what} after {} attempts", cfg.max_attempts),
        why,
        kept.then_some((&keep, ws)),
    )?;
    eprintln!("{} #{} failed: {what}", stamp(), task.id);
    Ok(Ended::Failed)
}

fn failed(
    cfg: &Config,
    task: &Task,
    what: &str,
    why: &str,
    kept: Option<(&String, &Path)>,
) -> Result<()> {
    let mut entry = format!(
        "## {} — {} #{}: {}\n\n{what}.\n",
        stamp(),
        task.repo,
        task.id,
        task.text
    );
    if let Some((branch, ws)) = kept {
        entry.push_str(&format!(
            "The work so far is on `{branch}` in {}.\n",
            ws.display()
        ));
    }
    entry.push_str(&format!(
        "Retry with `sisyphus retry {}`.\n\n```text\n{}\n```\n\n",
        task.id,
        last_lines(why, 40)
    ));
    append(&cfg.failed_md(), &entry)
}

/// Tick `- [ ] <text>` for each of `texts`. Whether anything changed.
fn tick_file(path: &Path, texts: &[String]) -> Result<bool> {
    let Ok(md) = fs::read_to_string(path) else {
        return Ok(false);
    };
    let mut ticked = false;
    let out: Vec<String> = md
        .lines()
        .map(|l| {
            let indent = &l[..l.len() - l.trim_start().len()];
            match l.trim_start().strip_prefix("- [ ] ") {
                Some(t) if texts.iter().any(|x| x == t.trim()) => {
                    ticked = true;
                    format!("{indent}- [x] {}", t.trim())
                }
                _ => l.to_string(),
            }
        })
        .collect();
    if ticked {
        fs::write(path, out.join("\n") + "\n")?;
    }
    Ok(ticked)
}

fn tick(ws: &Path, text: &str) -> Result<()> {
    if tick_file(&ws.join("TASKS.md"), &[text.to_string()])? {
        git::commit(
            ws,
            &subject(&format!("TASKS.md: done: {text}")),
            "Ticked off by sisyphus.",
        )?;
    }
    Ok(())
}

/// Push the `sisyphus` branch back into the Mac's own checkout (never to GitHub).
/// Not forced: if you've committed to it there yourself, it's left alone.
fn publish(ws: &Path, repo: &Repo) {
    if let Err(e) = git(
        ws,
        &["push", "--quiet", "origin", &format!("{BRANCH}:{BRANCH}")],
    ) {
        eprintln!(
            "{} {}: couldn't update its {BRANCH} branch: {e:#}",
            stamp(),
            repo.name
        );
    }
}

pub fn status(cfg: &Config) -> Result<()> {
    let db = Db::open(&cfg.db())?;
    println!(
        "state: {}   failures: {}",
        cfg.state_dir.display(),
        cfg.failed_md().display()
    );
    println!(
        "{:>4}  {:<14} {:<9} {:>5}  {:<19}  task",
        "id", "repo", "status", "done", "updated (UTC)"
    );
    for (id, repo, status, done, all, updated, text, reason) in db.report(40)? {
        let progress = if all > 0 {
            format!("{done}/{all}")
        } else {
            "-".into()
        };
        let reason = reason
            .map(|r| format!("  [{}]", trunc(&r, 60)))
            .unwrap_or_default();
        println!(
            "{id:>4}  {repo:<14} {status:<9} {progress:>5}  {updated:<19}  {}{reason}",
            trunc(&text, 70)
        );
    }
    Ok(())
}

pub fn retry(cfg: &Config, id: i64) -> Result<()> {
    let db = Db::open(&cfg.db())?;
    if db.retry(id)? {
        println!("#{id} is queued again (it starts over from the current base)");
        Ok(())
    } else {
        Err(anyhow!("no task #{id}"))
    }
}

fn subject(text: &str) -> String {
    trunc(text.lines().next().unwrap_or(text), 72)
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn append(path: &Path, text: &str) -> Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

fn notify(msg: &str) {
    let script = format!("display notification {:?} with title \"sisyphus\"", msg);
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .status();
}

fn sleep(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

/// For log names: to the second, so attempts in the same minute (a quick plan
/// retry) don't overwrite each other.
fn stamp_file() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "{}-{:02}",
        stamp().replace([' ', ':'], "-").trim_end_matches('Z'),
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_plan() {
        let out = "thinking {not json}\n{\"subtasks\": [\"a\"]}\nmore\n{\"subtasks\": [\"b\", \" c \"]}\n";
        assert_eq!(last_json_subtasks(out), Some(vec!["b".into(), "c".into()]));
        assert_eq!(last_json_subtasks("no plan here"), None);
    }

    #[test]
    fn guard_catches_cheats() {
        let diff = "diff --git a/Foo.lean b/Foo.lean\n--- a/Foo.lean\n+++ b/Foo.lean\n\
                    -theorem foo : 1 = 1 := by\n+theorem foo : True := by\n+  sorry\n";
        let why = guard(diff).unwrap();
        assert!(why.contains("theorem statement"), "{why}");

        let diff = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
                    -#[test]\n+#[allow(dead_code)]\n";
        assert!(guard(diff).unwrap().contains("removed a test"));

        let diff = "diff --git a/Foo.lean b/Foo.lean\n--- a/Foo.lean\n+++ b/Foo.lean\n\
                    +set_option debug.skipKernelTC true\n";
        assert!(guard(diff).unwrap().contains("skipKernelTC"));

        let diff = "diff --git a/TASKS.md b/TASKS.md\n--- a/TASKS.md\n+++ b/TASKS.md\n-- [ ] x\n+- [x] x\n";
        assert!(guard(diff).unwrap().contains("TASKS.md"));
    }

    #[test]
    fn guard_allows_honest_work() {
        let diff = "diff --git a/Foo.lean b/Foo.lean\n--- a/Foo.lean\n+++ b/Foo.lean\n\
                    -theorem two : 1 + 1 = 2 := sorry\n+theorem two : 1 + 1 = 2 := by\n\
                    +  simp [sorryFree, axiomatic]\n+-- no sorry here\n";
        assert_eq!(guard(diff), None);

        // Placeholders are allowed stepping stones.
        let diff = "diff --git a/Foo.lean b/Foo.lean\n--- a/Foo.lean\n+++ b/Foo.lean\n\
                    +axiom choice' : True\n+theorem bar : 2 = 2 := sorry\n\
                    diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
                    +#[allow(dead_code)]\n+#[ignore]\n+fn f() { todo!() }\n";
        assert_eq!(guard(diff), None);
    }

    #[test]
    fn names_files() {
        let files = ["Foo/Bar.lean", "crates/foo/src/bar.rs", "README.md"];
        assert_eq!(
            named_files("Prove `x` in Foo/Bar.lean (hint)", &files),
            vec!["Foo/Bar.lean"]
        );
        assert_eq!(
            named_files("Add tests to bar.rs.", &files),
            vec!["crates/foo/src/bar.rs"]
        );
        assert!(named_files("Add a function", &files).is_empty());
    }

    #[test]
    fn drops_other_declarations() {
        let src = "theorem\n  potential_nonneg\n    (r : W) : 0 ≤ potential r := by\n  sorry\n\
                   -- Exercise: `Finset.single_le_sum`\ntheorem\n  posPart_mul_self_le_potential : x := sorry\n\
                   noncomputable def\n  potential (r : W) : ℝ := r ⬝ᵥ r\n";
        let task = "Prove `potential_nonneg` in Potential.lean";
        let plan = vec![
            "Prove potential_nonneg using Finset.sum_nonneg and potential".to_string(),
            "Prove posPart_mul_self_le_potential using Finset.single_le_sum".to_string(),
        ];
        assert_eq!(in_scope(plan.clone(), task, src), vec![plan[0].clone()]);
        // A task naming no declaration keeps the whole plan.
        assert_eq!(
            in_scope(plan.clone(), "Prove every sorry in Potential.lean", src),
            plan
        );
        // Nothing in scope: the task is the one subtask.
        assert_eq!(
            in_scope(vec![plan[1].clone()], task, src),
            vec![task.to_string()]
        );
    }

    #[test]
    fn sorry_tasks() {
        assert!(proves_sorry(
            "Prove the `game.flip.expected` sorry in X.lean"
        ));
        assert!(proves_sorry("Prove `potential_nonneg` in P.lean"));
        assert!(proves_sorry("Fill in the sorry in Foo.lean"));
        assert!(!proves_sorry("Add unit tests for bounds.rs"));
        assert!(!proves_sorry("Remove sorryAx uses"));
    }

    #[test]
    fn drops_looking() {
        let plan = vec![
            "Examine Foo.lean".to_string(),
            "Prove `x` in Foo.lean".to_string(),
        ];
        assert_eq!(changes_only(plan, "task"), vec!["Prove `x` in Foo.lean"]);
        assert_eq!(
            changes_only(vec!["Read it".into()], "the task"),
            vec!["the task"]
        );
    }

    #[test]
    fn lean_errors_keep_goals_and_source() {
        // Real `lake build` output (Lean 4.35), trace line shortened.
        let log = "== lake build\n\
            ✖ [26/29] Building Demo.Bad (194ms)\n\
            trace: .> LEAN_PATH=/work/.lake/build/lib/lean lean /work/Demo/Bad.lean --json\n\
            error: Demo/Bad.lean:5:3: unknown tactic\n\
            error: Demo/Bad.lean:3:65: unsolved goals\n\
            x y : Nat\n\
            h : x = y\n\
            ⊢ x = y\n\
            error: ././Demo/Bad.lean:10:16: unsolved goals\n\
            case cons\n\
            a : Nat\n\
            ⊢ False\n\
            Some required targets logged failures:\n\
            - Demo.Bad\n\
            error: build failed\n\
            SISYPHUS_SORRY=50\n";
        let ws = std::env::temp_dir().join(format!("sisyphus-lean-{}", std::process::id()));
        fs::create_dir_all(ws.join("Demo")).unwrap();
        fs::write(
            ws.join("Demo/Bad.lean"),
            "a\nb\ntheorem t : x := by\nd\n  omega_nat\n",
        )
        .unwrap();
        let e = lean_errors(log, &ws).unwrap();
        fs::remove_dir_all(&ws).unwrap();
        assert!(e.starts_with("Demo/Bad.lean:5:3: unknown tactic\n    5 |   omega_nat\n"));
        assert!(e.contains("    3 | theorem t : x := by\nx y : Nat\nh : x = y\n⊢ x = y"));
        assert!(e.contains("Demo/Bad.lean:10:16: unsolved goals\ncase cons\na : Nat\n⊢ False"));
        assert!(!e.contains("trace") && !e.contains("build failed") && !e.contains("Demo.Bad"));
        assert_eq!(lean_errors("error: could not compile `x`\n", &ws), None);
    }

    #[test]
    fn picks_errors() {
        let log = "== cargo clippy\nwarning: x\nerror: `match` on a boolean expression\n  --> a.rs:1:2\n\
                   error: could not compile `k`\n";
        let e = verify_errors(log);
        assert!(e.contains("boolean") && e.contains("a.rs:1:2") && !e.contains("warning"));
        assert!(!e.contains("could not compile"));

        // A whole diagnostic, not its first lines; warnings in between dropped.
        let log = "warning: unused workspace dependency `a`\n  --> Cargo.toml:1:1\n\n\
                   error: manual implementation of `.is_multiple_of()`\n  --> p.rs:47:15\n   |\n\
                   47 |   match x % 8 == 0 {\n   |         ^^^^^^^^^^ help: use `x.is_multiple_of(8)`\n\
                   \x20  |\n   = note: `-D clippy::manual-is-multiple-of`\n\n\
                   warning: unused dependency `b`\n\n\
                   ---- t::f stdout ----\nthread 't::f' panicked at a.rs:3:4:\nboom\n\n";
        let e = verify_errors(log);
        assert!(
            e.contains("-D clippy::manual-is-multiple-of") && e.contains("boom"),
            "{e}"
        );
        assert!(!e.contains("unused"), "{e}");
    }

    #[test]
    fn tokens() {
        assert!(has_token("  exact sorry", "sorry"));
        assert!(!has_token("sorryAx", "sorry"));
        assert!(!has_token("Foo.axiom_free", "axiom"));
    }
}
