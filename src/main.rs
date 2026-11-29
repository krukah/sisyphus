//! `sisyphus`: an unattended coding loop. See nix/module.nix.

mod config;
mod db;
mod git;
mod sandbox;
mod work;

use anyhow::{Context, Result};

const USAGE: &str = "sisyphus: an around-the-clock coding loop

  sisyphus run          work through every repo's TASKS.md, forever (launchd runs this)
  sisyphus status       recent tasks and how far each got
  sisyphus retry <id>   queue a failed task again, from scratch

Config: $SISYPHUS_CONFIG, else /etc/sisyphus/config.json (written by the nix-darwin module).";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let load = || {
        let path =
            std::env::var("SISYPHUS_CONFIG").unwrap_or_else(|_| "/etc/sisyphus/config.json".into());
        config::Config::load(&path)
    };
    match cmd.as_str() {
        "run" => work::run(load()?),
        "status" => work::status(&load()?),
        "retry" => {
            let id = args
                .next()
                .context("usage: sisyphus retry <id>")?
                .parse()
                .context("task id")?;
            work::retry(&load()?, id)
        }
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

/// UTC, minute precision: `2026-11-29 03:14Z`.
pub fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, day) = ((secs / 86400) as i64, secs % 86400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}Z",
        day / 3600,
        day % 3600 / 60
    )
}
