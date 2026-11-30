//! The checkpoint. Every state change is written before the work it describes
//! starts, so a crash, reboot or `launchctl kickstart -k` resumes exactly where
//! it stopped: the half-done subtask is rolled back to its base commit and
//! retried. The first interrupted attempt of a subtask is free (a restart or
//! upgrade mid-attempt isn't the model's failure); later ones count against
//! the limit, so a subtask that crashes sisyphus can't keep it crashing forever.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
  id      INTEGER PRIMARY KEY,
  repo    TEXT NOT NULL,
  text    TEXT NOT NULL,
  -- queued | planning | running | done | failed | dropped
  status  TEXT NOT NULL DEFAULT 'queued',
  base    TEXT,              -- commit the task started from
  sorry   INTEGER NOT NULL DEFAULT 0, -- Lean `sorry` warnings at base (informational)
  reason  TEXT,
  created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE (repo, text)
);
CREATE TABLE IF NOT EXISTS subtasks (
  id     INTEGER PRIMARY KEY,
  task   INTEGER NOT NULL REFERENCES tasks (id),
  idx    INTEGER NOT NULL,
  text   TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued', -- queued | done | failed
  base   TEXT,                           -- commit the subtask started from
  sha    TEXT,                           -- its commit, once done
  UNIQUE (task, idx)
);
CREATE TABLE IF NOT EXISTS attempts (
  id       INTEGER PRIMARY KEY,
  task     INTEGER NOT NULL REFERENCES tasks (id),
  subtask  INTEGER REFERENCES subtasks (id), -- NULL for planning
  kind     TEXT NOT NULL,                    -- plan | implement
  outcome  TEXT,                             -- NULL while running (or crashed) | pass | fail | infra
  error    TEXT,                             -- what verification said, fed to the next attempt
  log      TEXT NOT NULL,
  started  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  finished TEXT
);
";

pub struct Db(Connection);

pub struct Task {
    pub id: i64,
    pub repo: String,
    pub text: String,
    pub status: String,
    pub base: Option<String>,
}

pub struct Subtask {
    pub id: i64,
    pub idx: i64,
    pub text: String,
    pub base: Option<String>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self(conn))
    }

    /// Queue new open items from TASKS.md; drop queued ones that were removed.
    pub fn sync_tasks(&self, repo: &str, open: &[String]) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        for text in open {
            tx.execute(
                "INSERT OR IGNORE INTO tasks (repo, text) VALUES (?1, ?2)",
                params![repo, text],
            )?;
        }
        let queued: Vec<(i64, String)> = {
            let mut stmt =
                tx.prepare("SELECT id, text FROM tasks WHERE repo = ?1 AND status = 'queued'")?;
            stmt.query_map([repo], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (id, text) in queued {
            if !open.contains(&text) {
                tx.execute("UPDATE tasks SET status = 'dropped', updated = CURRENT_TIMESTAMP WHERE id = ?1", [id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// An interrupted task first, else the oldest queued one.
    pub fn next_task(&self) -> Result<Option<Task>> {
        Ok(self
            .0
            .query_row(
                "SELECT id, repo, text, status, base FROM tasks
                 WHERE status IN ('queued', 'planning', 'running')
                 ORDER BY status = 'queued', id LIMIT 1",
                [],
                |r| {
                    Ok(Task {
                        id: r.get(0)?,
                        repo: r.get(1)?,
                        text: r.get(2)?,
                        status: r.get(3)?,
                        base: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Lean `sorry` warnings at the task's base.
    pub fn base_sorry(&self, task: i64) -> Result<i64> {
        Ok(self
            .0
            .query_row("SELECT sorry FROM tasks WHERE id = ?1", [task], |r| {
                r.get(0)
            })?)
    }

    pub fn start_task(&self, id: i64, base: &str, sorry: i64) -> Result<()> {
        self.0.execute(
            "UPDATE tasks SET status = 'planning', base = ?2, sorry = ?3, updated = CURRENT_TIMESTAMP WHERE id = ?1",
            params![id, base, sorry],
        )?;
        Ok(())
    }

    pub fn finish_task(&self, id: i64, status: &str, reason: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE tasks SET status = ?2, reason = ?3, updated = CURRENT_TIMESTAMP WHERE id = ?1",
            params![id, status, reason],
        )?;
        Ok(())
    }

    /// Store the plan and move the task on, atomically.
    pub fn set_plan(&self, task: i64, subtasks: &[String]) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        // idx 0 is a base repair (add_repair); the plan is 1..
        tx.execute("DELETE FROM subtasks WHERE task = ?1 AND idx > 0", [task])?;
        for (i, text) in subtasks.iter().enumerate() {
            tx.execute(
                "INSERT INTO subtasks (task, idx, text) VALUES (?1, ?2, ?3)",
                params![task, i as i64 + 1, text],
            )?;
        }
        tx.execute(
            "UPDATE tasks SET status = 'running', updated = CURRENT_TIMESTAMP WHERE id = ?1",
            [task],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fix a red base before the plan: subtask 0.
    pub fn add_repair(&self, task: i64, text: &str) -> Result<()> {
        self.0.execute(
            "INSERT INTO subtasks (task, idx, text) VALUES (?1, 0, ?2)",
            params![task, text],
        )?;
        Ok(())
    }

    /// Subtasks from the plan, not counting a base repair.
    pub fn planned_count(&self, task: i64) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT count(*) FROM subtasks WHERE task = ?1 AND idx > 0",
            [task],
            |r| r.get(0),
        )?)
    }

    pub fn subtasks(&self, task: i64, status: &str) -> Result<Vec<Subtask>> {
        let mut stmt = self.0.prepare(
            "SELECT id, idx, text, base FROM subtasks WHERE task = ?1 AND status = ?2 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![task, status], |r| {
            Ok(Subtask {
                id: r.get(0)?,
                idx: r.get(1)?,
                text: r.get(2)?,
                base: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn subtask_count(&self, task: i64) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT count(*) FROM subtasks WHERE task = ?1",
            [task],
            |r| r.get(0),
        )?)
    }

    pub fn set_subtask_base(&self, id: i64, base: &str) -> Result<()> {
        self.0.execute(
            "UPDATE subtasks SET base = ?2 WHERE id = ?1",
            params![id, base],
        )?;
        Ok(())
    }

    pub fn finish_subtask(&self, id: i64, status: &str, sha: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE subtasks SET status = ?2, sha = ?3 WHERE id = ?1",
            params![id, status, sha],
        )?;
        Ok(())
    }

    /// Attempts that count against the limit: everything but infrastructure
    /// failures (Ollama or OrbStack down) and the first interrupted one.
    pub fn attempts(&self, task: i64, subtask: Option<i64>, kind: &str) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT count(outcome) - count(outcome = 'infra' OR NULL) + max(count(*) - count(outcome) - 1, 0)
             FROM attempts WHERE task = ?1 AND subtask IS ?2 AND kind = ?3",
            params![task, subtask, kind],
            |r| r.get(0),
        )?)
    }

    /// What the last failed attempt was told, so a retry after a restart
    /// still gets the feedback.
    pub fn last_error(
        &self,
        task: i64,
        subtask: Option<i64>,
        kind: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT error FROM attempts
                 WHERE task = ?1 AND subtask IS ?2 AND kind = ?3 AND outcome = 'fail'
                 ORDER BY id DESC LIMIT 1",
                params![task, subtask, kind],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Every failure's error, oldest first.
    pub fn errors(&self, task: i64, subtask: Option<i64>, kind: &str) -> Result<Vec<String>> {
        let mut stmt = self.0.prepare(
            "SELECT error FROM attempts
             WHERE task = ?1 AND subtask IS ?2 AND kind = ?3 AND outcome = 'fail' AND error IS NOT NULL
             ORDER BY id",
        )?;
        let rows = stmt.query_map(params![task, subtask, kind], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn start_attempt(
        &self,
        task: i64,
        subtask: Option<i64>,
        kind: &str,
        log: &Path,
    ) -> Result<i64> {
        self.0.execute(
            "INSERT INTO attempts (task, subtask, kind, log) VALUES (?1, ?2, ?3, ?4)",
            params![task, subtask, kind, log.display().to_string()],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn finish_attempt(&self, id: i64, outcome: &str, error: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE attempts SET outcome = ?2, error = ?3, finished = CURRENT_TIMESTAMP WHERE id = ?1",
            params![id, outcome, error],
        )?;
        Ok(())
    }

    pub fn done_tasks(&self, repo: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .0
            .prepare("SELECT text FROM tasks WHERE repo = ?1 AND status = 'done'")?;
        let rows = stmt.query_map([repo], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Put a task back in the queue with a clean slate.
    pub fn retry(&self, task: i64) -> Result<bool> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute("DELETE FROM attempts WHERE task = ?1", [task])?;
        tx.execute("DELETE FROM subtasks WHERE task = ?1", [task])?;
        let n = tx.execute(
            "UPDATE tasks SET status = 'queued', base = NULL, sorry = 0, reason = NULL, updated = CURRENT_TIMESTAMP
             WHERE id = ?1",
            [task],
        )?;
        tx.commit()?;
        Ok(n == 1)
    }

    /// (id, repo, status, done subtasks, all subtasks, updated, text, reason), newest first.
    #[allow(clippy::type_complexity)]
    pub fn report(
        &self,
        limit: i64,
    ) -> Result<
        Vec<(
            i64,
            String,
            String,
            i64,
            i64,
            String,
            String,
            Option<String>,
        )>,
    > {
        let mut stmt = self.0.prepare(
            "SELECT t.id, t.repo, t.status,
                    (SELECT count(*) FROM subtasks s WHERE s.task = t.id AND s.status = 'done'),
                    (SELECT count(*) FROM subtasks s WHERE s.task = t.id),
                    t.updated, t.text, t.reason
             FROM tasks t WHERE t.status != 'dropped' ORDER BY t.id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_interruption_is_free() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.sync_tasks("r", &["t".to_string()]).unwrap();
        let log = Path::new("x.log");
        let count = || db.attempts(1, None, "plan").unwrap();
        db.start_attempt(1, None, "plan", log).unwrap(); // interrupted: free
        assert_eq!(count(), 0);
        let id = db.start_attempt(1, None, "plan", log).unwrap();
        db.finish_attempt(id, "infra", None).unwrap();
        assert_eq!(count(), 0);
        let id = db.start_attempt(1, None, "plan", log).unwrap();
        db.finish_attempt(id, "fail", None).unwrap();
        assert_eq!(count(), 1);
        db.start_attempt(1, None, "plan", log).unwrap(); // interrupted again: counts
        assert_eq!(count(), 2);
    }
}
