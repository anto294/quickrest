//! The history of the operations (backups, forgets, prunes, checks, copies, restores) in SQLite.
//!
//! history.db, WAL. One row per operation, with its summary (JSON), its error and the last
//! LOG_LINES lines of its log. The meta table keeps small values: when each schedule last ran
//! (for the runs missed while quickrest was stopped), the last statistics of each repository
//! and the test state of each repository and remote.
//!
//! It cleans itself: purge() drops operations older than KEEP_DAYS, and past KEEP_ROWS the
//! oldest. Blocking: call it with `spawn_blocking`.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::Serialize;
use serde_json::Value;

/// Operations older than this many days are dropped.
const KEEP_DAYS: f64 = 365.0;
/// Past this many rows, the oldest are dropped.
const KEEP_ROWS: i64 = 50_000;
/// The lines of an operation's log kept.
pub const LOG_LINES: usize = 400;
/// The longest page of the history.
const PAGE_MAX: i64 = 500;

/// Waiting for its turn.
pub const QUEUED: &str = "queued";
/// Under way.
pub const RUNNING: &str = "running";
/// Done.
pub const SUCCESS: &str = "success";
/// Done, with something missing (unreadable files, a replica).
pub const WARNING: &str = "warning";
/// Not done.
pub const FAILED: &str = "failed";
/// Stopped by the user.
pub const CANCELLED: &str = "cancelled";
/// Queued or running when quickrest stopped.
pub const INTERRUPTED: &str = "interrupted";
/// The states of an ended operation.
pub const DONE: &[&str] = &[SUCCESS, WARNING, FAILED, CANCELLED, INTERRUPTED];

/// The tables.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    plan TEXT,
    repo TEXT,
    trigger TEXT NOT NULL,
    status TEXT NOT NULL,
    queued REAL NOT NULL,
    started REAL,
    ended REAL,
    attempt INTEGER NOT NULL DEFAULT 1,
    summary TEXT,
    error TEXT,
    error_code TEXT,
    log TEXT
);
CREATE INDEX IF NOT EXISTS operations_plan ON operations (plan, id);
CREATE INDEX IF NOT EXISTS operations_repo ON operations (repo, id);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";
/// The columns of a row, without the log.
const COLUMNS: &str = "id, kind, plan, repo, trigger, status, queued, started, ended, attempt, summary, error, error_code";

// ---------------------------
//   now
// ---------------------------
/// The current Unix time, in seconds with a fraction.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

// ---------------------------
//   OpRow
// ---------------------------
/// The fields of an operation that history.db keeps (and the page shows).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OpRow {
    /// backup, forget, prune...
    pub kind: String,
    /// The plan, for a backup or a plan's forget.
    pub plan: Option<String>,
    /// The repository.
    pub repo: Option<String>,
    /// manual, schedule or missed.
    pub trigger: String,
    /// One of the states above.
    pub status: String,
    /// When it was queued.
    pub queued: f64,
    /// When it started.
    pub started: Option<f64>,
    /// When it ended.
    pub ended: Option<f64>,
    /// The attempt (a retried backup).
    pub attempt: i64,
    /// What it did (restic's summary, the snapshots removed...).
    pub summary: Option<Value>,
    /// Why it failed, for the log.
    pub error: Option<String>,
    /// Why it failed, for the page.
    pub error_code: Option<String>,
}

// ---------------------------
//   Record
// ---------------------------
/// A row with its ID (and, from get(), its log).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    /// The operation's ID.
    pub id: i64,
    /// The fields.
    #[serde(flatten)]
    pub row: OpRow,
    /// The log, only when one operation is read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<Vec<String>>,
}

// ---------------------------
//   History
// ---------------------------
/// The operations table and the meta values.
pub struct History {
    /// The database, used by one thread at a time.
    db: Mutex<Connection>,
}

// ---------------------------
//   History impl
// ---------------------------
impl History {
    /// Open (or create) the database, and mark what a stop interrupted.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(SCHEMA)?;
        db.execute(
            "UPDATE operations SET status = ?1, ended = COALESCE(ended, ?2) WHERE status IN (?3, ?4)",
            params![INTERRUPTED, now(), QUEUED, RUNNING],
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    /// The connection.
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record a new operation and return its ID.
    pub fn add(&self, row: &OpRow) -> rusqlite::Result<i64> {
        let db = self.db();
        db.execute(
            "INSERT INTO operations (kind, plan, repo, trigger, status, queued, attempt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![row.kind, row.plan, row.repo, row.trigger, row.status, row.queued, row.attempt],
        )?;
        Ok(db.last_insert_rowid())
    }

    /// Save the state of an operation; the log, when given, keeps its last LOG_LINES lines.
    pub fn update(&self, id: i64, row: &OpRow, log: Option<&[String]>) -> rusqlite::Result<()> {
        let summary = row.summary.as_ref().map(Value::to_string);
        let db = self.db();
        db.execute(
            "UPDATE operations SET status = ?1, started = ?2, ended = ?3, attempt = ?4, summary = ?5, error = ?6, error_code = ?7 WHERE id = ?8",
            params![row.status, row.started, row.ended, row.attempt, summary, row.error, row.error_code, id],
        )?;
        if let Some(log) = log {
            let start = log.len().saturating_sub(LOG_LINES);
            db.execute(
                "UPDATE operations SET log = ?1 WHERE id = ?2",
                params![log[start..].join("\n"), id],
            )?;
        }
        Ok(())
    }

    /// The newest operations (without their logs), of a plan or a repository, older than the ID before.
    pub fn list(
        &self,
        plan: Option<&str>,
        repo: Option<&str>,
        before: Option<i64>,
        limit: i64,
    ) -> rusqlite::Result<Vec<Record>> {
        let mut sql = format!("SELECT {COLUMNS} FROM operations WHERE 1 = 1");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(plan) = plan.filter(|p| !p.is_empty()) {
            sql.push_str(" AND plan = ?");
            values.push(plan.to_string().into());
        }
        if let Some(repo) = repo.filter(|r| !r.is_empty()) {
            sql.push_str(" AND repo = ?");
            values.push(repo.to_string().into());
        }
        if let Some(before) = before.filter(|b| *b > 0) {
            sql.push_str(" AND id < ?");
            values.push(before.into());
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        values.push(limit.clamp(1, PAGE_MAX).into());
        let db = self.db();
        let mut statement = db.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(values), record)?;
        rows.collect()
    }

    /// One operation with its log.
    pub fn get(&self, id: i64) -> rusqlite::Result<Option<Record>> {
        let db = self.db();
        db.query_row(
            &format!("SELECT {COLUMNS}, log FROM operations WHERE id = ?1"),
            params![id],
            |row| {
                let mut found = record(row)?;
                let log: Option<String> = row.get(13)?;
                found.log = Some(
                    log.filter(|l| !l.is_empty())
                        .map_or_else(Vec::new, |l| l.split('\n').map(str::to_string).collect()),
                );
                Ok(found)
            },
        )
        .optional()
    }

    /// The newest ended operation of a kind for a plan or repository, with a status among status.
    pub fn last(
        &self,
        kind: &str,
        plan: Option<&str>,
        repo: Option<&str>,
        status: &[&str],
    ) -> rusqlite::Result<Option<Record>> {
        let marks = vec!["?"; status.len()].join(", ");
        let mut sql = format!("SELECT {COLUMNS} FROM operations WHERE kind = ? AND status IN ({marks})");
        let mut values: Vec<rusqlite::types::Value> = vec![kind.to_string().into()];
        values.extend(status.iter().map(|s| rusqlite::types::Value::from((*s).to_string())));
        if let Some(plan) = plan {
            sql.push_str(" AND plan = ?");
            values.push(plan.to_string().into());
        }
        if let Some(repo) = repo {
            sql.push_str(" AND repo = ?");
            values.push(repo.to_string().into());
        }
        sql.push_str(" ORDER BY id DESC LIMIT 1");
        self.db().query_row(&sql, params_from_iter(values), record).optional()
    }

    /// A meta value.
    pub fn get_meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.db()
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0))
            .optional()
    }

    /// Set a meta value.
    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.db().execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Drop operations older than KEEP_DAYS, and the oldest past KEEP_ROWS; how many went.
    pub fn purge(&self, now: f64) -> rusqlite::Result<usize> {
        let cutoff = now - KEEP_DAYS * 86400.0;
        let db = self.db();
        let mut gone = db.execute(
            "DELETE FROM operations WHERE queued < ?1 AND status IN (?2, ?3, ?4, ?5, ?6)",
            params![cutoff, DONE[0], DONE[1], DONE[2], DONE[3], DONE[4]],
        )?;
        gone += db.execute(
            "DELETE FROM operations WHERE id <= (SELECT id FROM operations ORDER BY id DESC LIMIT 1 OFFSET ?1)",
            params![KEEP_ROWS],
        )?;
        Ok(gone)
    }
}

// ---------------------------
//   record
// ---------------------------
/// A row of COLUMNS as a Record, with its summary decoded.
fn record(row: &Row<'_>) -> rusqlite::Result<Record> {
    let summary: Option<String> = row.get(10)?;
    Ok(Record {
        id: row.get(0)?,
        row: OpRow {
            kind: row.get(1)?,
            plan: row.get(2)?,
            repo: row.get(3)?,
            trigger: row.get(4)?,
            status: row.get(5)?,
            queued: row.get(6)?,
            started: row.get(7)?,
            ended: row.get(8)?,
            attempt: row.get(9)?,
            summary: summary.and_then(|s| serde_json::from_str(&s).ok()),
            error: row.get(11)?,
            error_code: row.get(12)?,
        },
        log: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A row of a kind, plan and status.
    fn row(kind: &str, plan: &str, status: &str) -> OpRow {
        OpRow {
            kind: kind.into(),
            plan: Some(plan.into()),
            repo: Some("r1".into()),
            trigger: "manual".into(),
            status: status.into(),
            queued: now(),
            attempt: 1,
            ..OpRow::default()
        }
    }

    #[test]
    fn operations_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let first = history.add(&row("backup", "p1", QUEUED)).unwrap();
        let mut done = row("backup", "p1", SUCCESS);
        done.summary = Some(json!({"files_new": 3}));
        done.ended = Some(now());
        let log: Vec<String> = (0..500).map(|n| format!("line {n}")).collect();
        history.update(first, &done, Some(&log)).unwrap();
        let second = history.add(&row("backup", "p2", QUEUED)).unwrap();
        let read = history.get(first).unwrap().unwrap();
        assert_eq!(read.row.summary, Some(json!({"files_new": 3})));
        assert_eq!(read.log.as_ref().unwrap().len(), LOG_LINES);
        assert_eq!(read.log.as_ref().unwrap()[0], "line 100");
        assert!(history.get(999).unwrap().is_none());
        assert_eq!(history.list(None, None, None, 100).unwrap().len(), 2);
        assert_eq!(history.list(Some("p1"), Some("r1"), None, 100).unwrap().len(), 1);
        assert_eq!(history.list(None, None, Some(second), 0).unwrap()[0].id, first);
        assert_eq!(history.last("backup", Some("p1"), None, DONE).unwrap().unwrap().id, first);
        assert!(history.last("backup", Some("p2"), Some("r1"), DONE).unwrap().is_none());
        let serialized = serde_json::to_value(&read).unwrap();
        assert_eq!(serialized["kind"], "backup");
        assert_eq!(serialized["id"], first);
        drop(history);
        let reopened = History::open(&dir.path().join("h.db")).unwrap();
        assert_eq!(reopened.get(second).unwrap().unwrap().row.status, INTERRUPTED);
        assert!(reopened.get(second).unwrap().unwrap().log.unwrap().is_empty());
    }

    #[test]
    fn meta_and_purge() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        assert_eq!(history.get_meta("k").unwrap(), None);
        history.set_meta("k", "1").unwrap();
        history.set_meta("k", "2").unwrap();
        assert_eq!(history.get_meta("k").unwrap().as_deref(), Some("2"));
        let id = history.add(&row("prune", "", SUCCESS)).unwrap();
        history.update(id, &row("prune", "", SUCCESS), None).unwrap();
        assert_eq!(history.purge(now()).unwrap(), 0);
        assert_eq!(history.purge(now() + 400.0 * 86400.0).unwrap(), 1);
    }
}
