//! The history of the operations (backups, forgets, prunes, checks, copies, restores) in SQLite.
//!
//! history.db, WAL. One row per operation, with its summary (JSON), its error, the last
//! LOG_LINES lines of its log and, while it runs, its last progress (saved every few seconds,
//! so an operation a stop interrupted still shows how far it got). The meta table keeps small
//! values: when each schedule last ran (for the runs missed while QuickRest was stopped), the last
//! statistics of each repository and the test state of each repository and remote.
//!
//! It cleans itself: purge() drops operations older than KEEP_DAYS, and past KEEP_ROWS the
//! oldest. Blocking: call it with `spawn_blocking`.
//!
//! No operation starts without a row here, so a database that is damaged, as a power cut leaves it on a
//! disk that fails, would stop every backup, and the service itself at the next start. It is put
//! aside (BROKEN) and a new one is begun, which is told (scheduler.rs): what is lost is what was,
//! never a backup. So it is at the start, when an operation is added, and once an hour (purge).

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, ffi, params, params_from_iter};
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
/// Added to the name of a damaged database that was put aside.
pub const BROKEN: &str = ".broken";
/// The meta key of a history that was begun again, with when: the one before it was damaged.
const BEGUN_AGAIN: &str = "begun_again";

/// Waiting for its turn.
pub const QUEUED: &str = "queued";
/// Under way.
pub const RUNNING: &str = "running";
/// Done.
pub const SUCCESS: &str = "success";
/// Done, with something missing (unreadable files, a replica).
pub const WARNING: &str = "warning";
/// In the summary of a backup that ended so, true when it lacks something that the older ones have: a
/// disk that is not mounted, all of its files. There is a snapshot, and it is not a good one.
pub const LACKS: &str = "lacks";
/// Not done.
pub const FAILED: &str = "failed";
/// Stopped by the user.
pub const CANCELLED: &str = "cancelled";
/// Queued or running when quickrest stopped.
pub const INTERRUPTED: &str = "interrupted";
/// The states of an ended operation.
pub const DONE: &[&str] = &[SUCCESS, WARNING, FAILED, CANCELLED, INTERRUPTED];

/// The states of a check or a restore test that tell how it went: not of one that somebody or a stop ended.
pub const LOOKED: &[&str] = &[SUCCESS, WARNING, FAILED];

/// Every state.
pub const STATES: &[&str] = &[QUEUED, RUNNING, SUCCESS, WARNING, FAILED, CANCELLED, INTERRUPTED];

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
    log TEXT,
    progress TEXT
);
CREATE INDEX IF NOT EXISTS operations_plan ON operations (plan, id);
CREATE INDEX IF NOT EXISTS operations_repo ON operations (repo, id);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";
/// The backups to go back to: a success, or a warning that lacks nothing the older ones have (LACKS).
const GOOD: &str = "(status = 'success' OR status = 'warning' AND instr(COALESCE(summary, ''), '\"lacks\":true') = 0)";
/// Sets a meta value, whether it is there or not.
const SET_META: &str = "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value";
/// The columns of a row, without the log.
const COLUMNS: &str =
    "id, kind, plan, repo, trigger, status, queued, started, ended, attempt, summary, error, error_code, progress";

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
//   OpRow impl
// ---------------------------
impl OpRow {
    /// Whether a backup is one to go back to (GOOD).
    pub fn good(&self) -> bool {
        let lacks = || self.summary.as_ref().is_some_and(|summary| summary[LACKS] == true);
        self.status == SUCCESS || self.status == WARNING && !lacks()
    }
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
    /// The last progress saved, while it ran (or when a stop interrupted it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<Value>,
    /// The log, only when one operation is read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<Vec<String>>,
}

// ---------------------------
//   Filter
// ---------------------------
/// Which operations to read: each field given leaves out the others.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// The operations of a plan.
    pub plan: Option<String>,
    /// With a plan, those on these repositories too, whose checks and restores are of no plan.
    pub with: Vec<String>,
    /// The operations on a repository.
    pub repo: Option<String>,
    /// backup, forget, prune...
    pub kind: Option<String>,
    /// One of the states above.
    pub status: Option<String>,
}

// ---------------------------
//   Filter impl
// ---------------------------
impl Filter {
    /// The WHERE clause of the fields given, and its values.
    fn clause(&self) -> (String, Vec<rusqlite::types::Value>) {
        let mut sql = String::from(" WHERE 1 = 1");
        let mut values = Vec::new();
        if let Some(plan) = &self.plan {
            let marks = vec!["?"; self.with.len()].join(", ");
            let _ = write!(sql, " AND (plan = ? OR repo IN ({marks}))");
            values.extend(std::iter::once(plan).chain(&self.with).map(|id| id.clone().into()));
        }
        for (condition, value) in [
            (" AND repo = ?", &self.repo),
            (" AND kind = ?", &self.kind),
            (" AND status = ?", &self.status),
        ] {
            if let Some(value) = value {
                sql.push_str(condition);
                values.push(value.clone().into());
            }
        }
        (sql, values)
    }
}

// ---------------------------
//   Ran
// ---------------------------
/// An operation as a day of the calendar shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ran {
    /// Its ID.
    pub id: i64,
    /// When it started, or was queued when it never did.
    pub at: f64,
    /// backup, prune, check...
    pub kind: String,
    /// The plan, when it was of one.
    pub plan: Option<String>,
    /// The repository.
    pub repo: Option<String>,
    /// One of the states above.
    pub status: String,
}

// ---------------------------
//   is_damaged
// ---------------------------
/// Whether an error says that the database is damaged, not that its disk is full, read-only or away.
pub fn is_damaged(err: &rusqlite::Error) -> bool {
    let code = err.sqlite_error_code();
    matches!(code, Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
}

// ---------------------------
//   whole
// ---------------------------
/// An error when a database is damaged somewhere. Of the largest that there is, a tenth of a second.
fn whole(db: &Connection) -> rusqlite::Result<()> {
    let state: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if state == "ok" {
        return Ok(());
    }
    Err(rusqlite::Error::SqliteFailure(
        ffi::Error::new(ffi::SQLITE_CORRUPT),
        Some(state),
    ))
}

// ---------------------------
//   opened
// ---------------------------
/// The database at path, made when there is none, with the operations that a stop interrupted as they were:
/// they are marked so.
fn opened(path: &Path) -> rusqlite::Result<(Connection, Vec<Record>)> {
    let db = Connection::open(path)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    whole(&db)?;
    db.execute_batch(SCHEMA)?;
    let has_progress: bool = db.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('operations') WHERE name = 'progress'",
        [],
        |row| row.get(0),
    )?;
    if !has_progress {
        db.execute_batch("ALTER TABLE operations ADD COLUMN progress TEXT")?;
    }
    let interrupted = {
        let mut statement = db.prepare(&format!(
            "SELECT {COLUMNS} FROM operations WHERE status IN (?1, ?2) ORDER BY id"
        ))?;
        let rows = statement.query_map(params![QUEUED, RUNNING], record)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    db.execute(
        "UPDATE operations SET status = ?1, ended = COALESCE(ended, ?2) WHERE status IN (?3, ?4)",
        params![INTERRUPTED, now(), QUEUED, RUNNING],
    )?;
    Ok((db, interrupted))
}

// ---------------------------
//   begun_again
// ---------------------------
/// Put the damaged database at path aside (BROKEN), closed by now, and begin a new one. Of two that were
/// put aside the larger one stays: a disk that fails damages the new one too, which has less.
fn begun_again(path: &Path) -> rusqlite::Result<Connection> {
    let named = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |found| found.len());
    let broken = named(BROKEN);
    let aside = if size(path) < size(&broken) {
        std::fs::remove_file(path)
    } else {
        std::fs::rename(path, broken)
    };
    // SQLite brings its journal into it as it closes: one that is still there would be read as the new one's.
    aside
        .and_then(|()| gone(&named("-wal")))
        .and_then(|()| gone(&named("-shm")))
        .map_err(|err| rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CANTOPEN), Some(err.to_string())))?;
    let (db, _) = opened(path)?;
    db.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        params![BEGUN_AGAIN, now().to_string()],
    )?;
    Ok(db)
}

// ---------------------------
//   begun
// ---------------------------
/// When a database was begun in the place of a damaged one.
fn begun(db: &Connection) -> Option<f64> {
    let kept = db.query_row("SELECT value FROM meta WHERE key = ?1", params![BEGUN_AGAIN], |row| {
        row.get::<_, String>(0)
    });
    kept.ok()?.parse().ok()
}

// ---------------------------
//   gone
// ---------------------------
/// Remove a file, if it is there.
fn gone(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

// ---------------------------
//   History
// ---------------------------
/// The operations table and the meta values.
pub struct History {
    /// The database, used by one thread at a time.
    db: Mutex<Connection>,
    /// Its file.
    path: PathBuf,
    /// The operations queued or running when quickrest last stopped, until taken.
    interrupted: Mutex<Vec<Record>>,
    /// The last ID given: a history begun again goes on from there, as do the operations that run.
    last: AtomicI64,
    /// What was wrong with the one before this, until it is told.
    damage: Mutex<Option<String>>,
    /// When this one was begun in the place of a damaged one (BEGUN_AGAIN).
    begun: Mutex<Option<f64>>,
}

// ---------------------------
//   History impl
// ---------------------------
impl History {
    /// Open (or create) the database, and mark what a stop interrupted (kept for take_interrupted). A
    /// damaged one is put aside, and another begun.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let ((db, interrupted), damage) = match opened(path) {
            Err(err) if is_damaged(&err) => ((begun_again(path)?, Vec::new()), Some(err.to_string())),
            found => (found?, None),
        };
        let last: Option<i64> = db.query_row("SELECT MAX(id) FROM operations", [], |row| row.get(0))?;
        let begun = begun(&db);
        Ok(Self {
            db: Mutex::new(db),
            path: path.to_path_buf(),
            interrupted: Mutex::new(interrupted),
            last: AtomicI64::new(last.unwrap_or(0)),
            damage: Mutex::new(damage),
            begun: Mutex::new(begun),
        })
    }

    /// Put the database aside, which an error says is damaged, and go on with a new one. What runs keeps its
    /// ID, and its row is written again (update).
    fn begin_again(&self, why: &rusqlite::Error) -> rusqlite::Result<()> {
        let mut db = self.db();
        // Closed before: as it closes SQLite removes the journal at this path, by then that of the new one.
        *db = Connection::open_in_memory()?;
        match begun_again(&self.path) {
            Ok(new) => *db = new,
            Err(err) => {
                *db = Connection::open(&self.path)?;
                return Err(err);
            }
        }
        let last = self.last.load(Ordering::SeqCst);
        db.execute(
            "INSERT INTO sqlite_sequence (name, seq) VALUES ('operations', ?1)",
            params![last],
        )?;
        *self.begun.lock().unwrap_or_else(PoisonError::into_inner) = begun(&db);
        *self.damage.lock().unwrap_or_else(PoisonError::into_inner) = Some(why.to_string());
        Ok(())
    }

    /// What was wrong with a history that was put aside since this was last asked, once: to be told.
    pub fn take_damage(&self) -> Option<String> {
        self.damage.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// When this history was begun in the place of a damaged one; None when it was not.
    pub fn begun(&self) -> Option<f64> {
        *self.begun.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The operations a stop interrupted (as they were then), once: later calls get none.
    pub fn take_interrupted(&self) -> Vec<Record> {
        std::mem::take(&mut *self.interrupted.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The connection.
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record a new operation and return its ID. In a database that turns out to be damaged, in the new one
    /// that is begun: this is what every operation does first.
    pub fn add(&self, row: &OpRow) -> rusqlite::Result<i64> {
        match self.insert(None, row) {
            Err(err) if is_damaged(&err) => {
                self.begin_again(&err)?;
                self.insert(None, row)
            }
            added => added,
        }
    }

    /// Write the row of an operation, with an ID that it has or a new one, and return it.
    fn insert(&self, id: Option<i64>, row: &OpRow) -> rusqlite::Result<i64> {
        let db = self.db();
        db.execute(
            "INSERT INTO operations (id, kind, plan, repo, trigger, status, queued, attempt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, row.kind, row.plan, row.repo, row.trigger, row.status, row.queued, row.attempt],
        )?;
        let id = db.last_insert_rowid();
        self.last.fetch_max(id, Ordering::SeqCst);
        Ok(id)
    }

    /// Save the state of an operation; the log, when given, keeps its last LOG_LINES lines. An
    /// ended one loses its progress. One that began before the history was begun again has no row
    /// there yet.
    pub fn update(&self, id: i64, row: &OpRow, log: Option<&[String]>) -> rusqlite::Result<()> {
        let known: Option<i64> = self
            .db()
            .query_row("SELECT id FROM operations WHERE id = ?1", params![id], |row| row.get(0))
            .optional()?;
        if known.is_none() {
            self.insert(Some(id), row)?;
        }
        let summary = row.summary.as_ref().map(Value::to_string);
        let db = self.db();
        db.execute(
            "UPDATE operations SET status = ?1, started = ?2, ended = ?3, attempt = ?4, summary = ?5, error = ?6, error_code = ?7 WHERE id = ?8",
            params![row.status, row.started, row.ended, row.attempt, summary, row.error, row.error_code, id],
        )?;
        if DONE.contains(&row.status.as_str()) {
            db.execute("UPDATE operations SET progress = NULL WHERE id = ?1", params![id])?;
        }
        if let Some(log) = log {
            let start = log.len().saturating_sub(LOG_LINES);
            db.execute(
                "UPDATE operations SET log = ?1 WHERE id = ?2",
                params![log[start..].join("\n"), id],
            )?;
        }
        Ok(())
    }

    /// Save the state of a running operation with its progress.
    pub fn save_progress(&self, id: i64, row: &OpRow, progress: &Value) -> rusqlite::Result<()> {
        self.update(id, row, None)?;
        self.db().execute(
            "UPDATE operations SET progress = ?1 WHERE id = ?2",
            params![progress.to_string(), id],
        )?;
        Ok(())
    }

    /// The newest operations (without their logs) that filter lets through, older than the ID before.
    pub fn list(&self, filter: &Filter, before: Option<i64>, limit: i64) -> rusqlite::Result<Vec<Record>> {
        let (clause, mut values) = filter.clause();
        let mut sql = format!("SELECT {COLUMNS} FROM operations{clause}");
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

    /// How many operations filter lets through: (all of them, those not older than the ID
    /// before), so a page of list() knows which rows it holds.
    pub fn count(&self, filter: &Filter, before: Option<i64>) -> rusqlite::Result<(i64, i64)> {
        let (clause, rest) = filter.clause();
        let mut values: Vec<rusqlite::types::Value> = vec![before.filter(|b| *b > 0).unwrap_or(i64::MAX).into()];
        values.extend(rest);
        self.db().query_row(
            &format!("SELECT COUNT(*), COALESCE(SUM(id >= ?), 0) FROM operations{clause}"),
            params_from_iter(values),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// The kinds of operation the history holds, in order of name.
    pub fn kinds(&self) -> rusqlite::Result<Vec<String>> {
        let db = self.db();
        let mut statement = db.prepare("SELECT DISTINCT kind FROM operations ORDER BY kind")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    /// The operations of some kinds that started (or were queued, when they never did) from
    /// from to to, newest first, at most limit: past it the failed ones stay, so that none is
    /// hidden by the many that went well.
    pub fn ran_between(&self, kinds: &[&str], from: i64, to: i64, limit: usize) -> rusqlite::Result<Vec<Ran>> {
        let marks = vec!["?"; kinds.len()].join(", ");
        let sql = format!(
            "SELECT id, COALESCE(started, queued) AS at, kind, plan, repo, status FROM operations
             WHERE kind IN ({marks}) AND at >= ? AND at < ? ORDER BY status = ? DESC, id DESC LIMIT ?"
        );
        let mut values: Vec<rusqlite::types::Value> = kinds.iter().map(|k| (*k).to_string().into()).collect();
        // The whole of the last second too.
        values.extend([from.into(), to.saturating_add(1).into()]);
        values.push(FAILED.to_string().into());
        values.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
        let db = self.db();
        let mut statement = db.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(values), |row| {
            Ok(Ran {
                id: row.get(0)?,
                at: row.get(1)?,
                kind: row.get(2)?,
                plan: row.get(3)?,
                repo: row.get(4)?,
                status: row.get(5)?,
            })
        })?;
        let mut found = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        found.sort_by_key(|ran| std::cmp::Reverse(ran.id));
        Ok(found)
    }

    /// The ended operations of a kind queued since a time, oldest first, at most limit.
    pub fn ended_since(&self, kind: &str, since: f64, limit: i64) -> rusqlite::Result<Vec<Record>> {
        let marks = vec!["?"; DONE.len()].join(", ");
        let sql = format!(
            "SELECT {COLUMNS} FROM operations WHERE kind = ? AND queued >= ? AND status IN ({marks}) ORDER BY id LIMIT ?"
        );
        let mut values: Vec<rusqlite::types::Value> = vec![kind.to_string().into(), since.into()];
        values.extend(DONE.iter().map(|s| rusqlite::types::Value::from((*s).to_string())));
        values.push(limit.max(1).into());
        let db = self.db();
        let mut statement = db.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(values), record)?;
        rows.collect()
    }

    /// The recovery points of a plan: when each of its good backups (GOOD) started, oldest first,
    /// from the last one queued before since on.
    pub fn recovery_points(&self, kind: &str, plan: &str, since: f64) -> rusqlite::Result<Vec<f64>> {
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT COALESCE(started, queued) FROM operations
             WHERE kind = ?1 AND plan = ?2 AND {GOOD}
               AND (queued >= ?3 OR id = (SELECT MAX(id) FROM operations
                    WHERE kind = ?1 AND plan = ?2 AND {GOOD} AND queued < ?3))
             ORDER BY id"
        ))?;
        let rows = statement.query_map(params![kind, plan, since], |row| row.get(0))?;
        rows.collect()
    }

    /// How the operations of kind on repos queued since ended: (good, failed), the good ones
    /// a success or a warning, but for a backup that is not one to go back to (GOOD).
    pub fn outcomes_since(&self, kind: &str, repos: &[String], since: f64) -> rusqlite::Result<(u64, u64)> {
        if repos.is_empty() {
            return Ok((0, 0));
        }
        let marks = vec!["?"; repos.len()].join(", ");
        let sql = format!(
            "SELECT COALESCE(SUM({GOOD}), 0), COALESCE(SUM(status IN (?, ?) AND NOT {GOOD}), 0) FROM operations
             WHERE kind = ? AND queued >= ? AND repo IN ({marks})"
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            FAILED.to_string().into(),
            WARNING.to_string().into(),
            kind.to_string().into(),
            since.into(),
        ];
        values.extend(repos.iter().map(|r| rusqlite::types::Value::from(r.clone())));
        self.db().query_row(&sql, params_from_iter(values), |row| {
            let (good, failed): (i64, i64) = (row.get(0)?, row.get(1)?);
            Ok((good.unsigned_abs(), failed.unsigned_abs()))
        })
    }

    /// One operation with its log.
    pub fn get(&self, id: i64) -> rusqlite::Result<Option<Record>> {
        let db = self.db();
        db.query_row(
            &format!("SELECT {COLUMNS}, log FROM operations WHERE id = ?1"),
            params![id],
            |row| {
                let mut found = record(row)?;
                let log: Option<String> = row.get(14)?;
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

    /// Whether an operation of a kind that ended with a success or a warning began later than a time, for a
    /// plan: the clock was wrong then, or it went back since.
    pub fn began_after(&self, kind: &str, plan: &str, time: i64) -> rusqlite::Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM operations WHERE kind = ?1 AND plan = ?2 AND status IN (?3, ?4)
                   AND COALESCE(started, queued) > ?5)";
        self.db()
            .query_row(sql, params![kind, plan, SUCCESS, WARNING, time], |row| row.get(0))
    }

    /// From when to when each backup of a plan ran of which nobody can say what it made, for it did not end well or was
    /// tried again; of those that ended after a time.
    pub fn unsure_backups(&self, plan: &str, since: f64) -> rusqlite::Result<Vec<(f64, f64)>> {
        let sql = "SELECT started, ended FROM operations WHERE kind = 'backup' AND plan = ?1 AND ended > ?2
                   AND started IS NOT NULL AND (attempt > 1 OR status NOT IN (?3, ?4))";
        let db = self.db();
        let mut statement = db.prepare(sql)?;
        let rows = statement.query_map(params![plan, since, SUCCESS, WARNING], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// When the last backup of a plan began that was copied to a repository, and the first one since that was not, for
    /// its disk was away or the copy failed: each None when there is none. Those that say nothing of that copy, as one
    /// that left it to another, do not count.
    pub fn last_copied(&self, plan: &str, repo: &str) -> rusqlite::Result<(Option<f64>, Option<f64>)> {
        let db = self.db();
        let mut statement = db.prepare(
            "SELECT COALESCE(started, queued), summary FROM operations WHERE kind = 'backup' AND plan = ?1
             AND instr(COALESCE(summary, ''), '\"replicas\"') > 0 ORDER BY id DESC",
        )?;
        let mut rows = statement.query(params![plan])?;
        let mut lacks = None;
        while let Some(row) = rows.next()? {
            let (began, summary): (f64, String) = (row.get(0)?, row.get(1)?);
            let summary: Value = serde_json::from_str(&summary).unwrap_or_default();
            let copies = summary["replicas"].as_array();
            let Some(copy) = copies.into_iter().flatten().find(|copy| copy["repo"] == repo) else {
                continue;
            };
            if copy["ok"] == true && copy["waiting"].is_null() {
                return Ok((Some(began), lacks));
            }
            lacks = Some(began);
        }
        Ok((None, lacks))
    }

    /// The newest good backup of a plan (GOOD).
    pub fn last_good(&self, kind: &str, plan: &str) -> rusqlite::Result<Option<Record>> {
        let sql =
            format!("SELECT {COLUMNS} FROM operations WHERE kind = ?1 AND plan = ?2 AND {GOOD} ORDER BY id DESC LIMIT 1");
        self.db().query_row(&sql, params![kind, plan], record).optional()
    }

    /// A meta value.
    pub fn get_meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.db()
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0))
            .optional()
    }

    /// Set a meta value.
    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.db().execute(SET_META, params![key, value])?;
        Ok(())
    }

    /// Set a meta value that is on the disk when this returns: any other is there some seconds later, and is lost
    /// when the power goes away before.
    pub fn keep_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        let db = self.db();
        db.pragma_update(None, "synchronous", "FULL")?;
        let written = db.execute(SET_META, params![key, value]);
        db.pragma_update(None, "synchronous", "NORMAL")?;
        written.map(|_| ())
    }

    /// Set a meta value that is not there: one that is stays as it is.
    pub fn add_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.db()
            .execute("INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)", params![key, value])?;
        Ok(())
    }

    /// Remove every meta value whose key starts with prefix.
    pub fn delete_meta_prefix(&self, prefix: &str) -> rusqlite::Result<()> {
        let length = i64::try_from(prefix.chars().count()).unwrap_or(i64::MAX);
        self.db()
            .execute("DELETE FROM meta WHERE substr(key, 1, ?2) = ?1", params![prefix, length])?;
        Ok(())
    }

    /// Remove a meta value (none is fine).
    pub fn delete_meta(&self, key: &str) -> rusqlite::Result<()> {
        self.db().execute("DELETE FROM meta WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Two repositories take the place of each other, all of it or nothing: what ran on each, and the meta
    /// values kept of it (those whose keys are one of prefixes and its ID), are the other's from now on.
    pub fn swap_repos(&self, one: &str, other: &str, prefixes: &[&str]) -> rusqlite::Result<()> {
        let mut db = self.db();
        let all = db.transaction()?;
        all.execute(
            "UPDATE operations SET repo = CASE repo WHEN ?1 THEN ?2 ELSE ?1 END WHERE repo IN (?1, ?2)",
            params![one, other],
        )?;
        for prefix in prefixes {
            // Through a key that nothing has: each is there once.
            let [first, second, between] = [one, other, ""].map(|id| format!("{prefix}{id}"));
            for (from, to) in [(&first, &between), (&second, &first), (&between, &second)] {
                all.execute("UPDATE meta SET key = ?2 WHERE key = ?1", params![from, to])?;
            }
        }
        all.commit()
    }

    /// Copy the database, whole and consistent, into a new file at path. Blocking.
    pub fn copy_to(&self, path: &Path) -> rusqlite::Result<()> {
        let target = path.to_str().ok_or(rusqlite::Error::InvalidPath(path.to_path_buf()))?;
        self.db().execute("VACUUM INTO ?1", params![target])?;
        Ok(())
    }

    /// Whether the database at path is a whole history (read only): what restore_from
    /// needs, checked before anything is replaced.
    pub fn check_file(path: &Path) -> rusqlite::Result<()> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        whole(&db)?;
        db.query_row("SELECT count(*) FROM operations", [], |row| row.get::<_, i64>(0))?;
        Ok(())
    }

    /// Replace the database by a copy made with copy_to. What the copy had queued or running
    /// is marked interrupted: it is not running now. Blocking.
    pub fn restore_from(&self, path: &Path) -> rusqlite::Result<()> {
        let mut db = self.db();
        db.restore(rusqlite::MAIN_DB, path, None::<fn(rusqlite::backup::Progress)>)?;
        db.execute_batch(SCHEMA)?;
        db.execute(
            "UPDATE operations SET status = ?1, ended = COALESCE(ended, ?2) WHERE status IN (?3, ?4)",
            params![INTERRUPTED, now(), QUEUED, RUNNING],
        )?;
        Ok(())
    }

    /// Remove finished operations by ID (one queued or running is never removed): the IDs
    /// removed, in order.
    pub fn remove(&self, ids: &[i64]) -> rusqlite::Result<Vec<i64>> {
        let mut db = self.db();
        let transaction = db.transaction()?;
        let mut removed = Vec::new();
        for id in ids {
            let gone = transaction.execute(
                "DELETE FROM operations WHERE id = ?1 AND status IN (?2, ?3, ?4, ?5, ?6)",
                params![id, DONE[0], DONE[1], DONE[2], DONE[3], DONE[4]],
            )?;
            if gone > 0 {
                removed.push(*id);
            }
        }
        transaction.commit()?;
        removed.sort_unstable();
        removed.dedup();
        Ok(removed)
    }

    /// Drop operations older than KEEP_DAYS, and the oldest past KEEP_ROWS; how many went. First look
    /// whether the database is whole: a damage far from what is written is met by who reads alone.
    pub fn purge(&self, now: f64) -> rusqlite::Result<usize> {
        let looked = whole(&self.db());
        if let Err(err) = looked
            && is_damaged(&err)
        {
            self.begin_again(&err)?;
        }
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
/// A row of COLUMNS as a Record, with its summary and progress decoded.
fn record(row: &Row<'_>) -> rusqlite::Result<Record> {
    let summary: Option<String> = row.get(10)?;
    let progress: Option<String> = row.get(13)?;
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
        progress: progress.and_then(|p| serde_json::from_str(&p).ok()),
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
        let all = Filter::default();
        assert_eq!(history.list(&all, None, 100).unwrap().len(), 2);
        let of_plan = Filter {
            plan: Some("p1".into()),
            repo: Some("r1".into()),
            ..Filter::default()
        };
        assert_eq!(history.list(&of_plan, None, 100).unwrap().len(), 1);
        assert_eq!(history.list(&all, Some(second), 0).unwrap()[0].id, first);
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

    /// A backup that began later than a time is known, when it is there to go back to.
    #[test]
    fn what_began_after_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        for (kind, plan, started, status) in [
            ("backup", "one", 100.0, SUCCESS),
            ("backup", "one", 900.0, FAILED),
            ("check", "one", 900.0, SUCCESS),
            ("backup", "two", 700.0, WARNING),
        ] {
            let row = OpRow {
                kind: kind.into(),
                plan: Some(plan.into()),
                queued: started,
                started: Some(started),
                status: status.into(),
                ..OpRow::default()
            };
            history.add(&row).unwrap();
        }
        let after = |plan: &str, time: i64| history.began_after("backup", plan, time).unwrap();
        assert_eq!(
            [after("one", 99), after("one", 100), after("two", 699), after("two", 700)],
            [true, false, true, false]
        );
    }

    /// Two repositories that change place take what ran on each other, and what is kept of each other under the
    /// keys given; the rest stays as it is.
    #[test]
    fn repositories_that_change_place_take_what_is_of_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let on = |repo: &str, kind: &str| {
            let of_it = OpRow {
                repo: Some(repo.into()),
                ..row(kind, "p1", SUCCESS)
            };
            history.add(&of_it).unwrap()
        };
        let ran = [on("r1", "backup"), on("r2", "check"), on("r3", "check"), on("r1", "check")];
        for (key, value) in [
            ("size:r1", "1"),
            ("size:r2", "2"),
            ("test:r2", "t"),
            ("plan:r1", "p"),
            ("size:r3", "3"),
        ] {
            history.set_meta(key, value).unwrap();
        }
        let kept = |key: &str| history.get_meta(key).unwrap();
        let repos = || ran.map(|id| history.get(id).unwrap().unwrap().row.repo.unwrap());
        history.swap_repos("r1", "r2", &["size:", "test:"]).unwrap();
        assert_eq!(repos(), ["r2", "r1", "r3", "r2"]);
        assert_eq!(
            (kept("size:r1").as_deref(), kept("size:r2").as_deref()),
            (Some("2"), Some("1"))
        );
        assert_eq!((kept("test:r1").as_deref(), kept("test:r2")), (Some("t"), None));
        assert_eq!(
            (kept("plan:r1").as_deref(), kept("size:r3").as_deref()),
            (Some("p"), Some("3"))
        );
        assert_eq!((kept("size:"), kept("test:")), (None, None));
        history.swap_repos("r1", "r2", &["size:", "test:"]).unwrap();
        assert_eq!(repos(), ["r1", "r2", "r3", "r1"]);
        assert_eq!(
            (kept("size:r1").as_deref(), kept("test:r2").as_deref()),
            (Some("1"), Some("t"))
        );
    }

    /// A backup that lacks what the older ones have is there, and is not one to go back to: not the last
    /// good one, no recovery point, and among those that went wrong.
    #[test]
    fn a_backup_that_lacks_something_is_not_a_good_one() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let add = |status: &str, at: f64, summary: Option<Value>| {
            let mut one = row("backup", "p1", status);
            (one.queued, one.started, one.ended, one.summary) = (at, Some(at + 1.0), Some(at + 2.0), summary);
            assert_eq!(one.good(), status != FAILED && one.summary != Some(json!({"lacks": true})));
            let id = history.add(&one).unwrap();
            history.update(id, &one, None).unwrap();
            id
        };
        assert!(history.last_good("backup", "p1").unwrap().is_none());
        add(SUCCESS, 100.0, None);
        let read = add(WARNING, 200.0, Some(json!({"file_errors": 1, "note": "\"lacks\":true"})));
        add(WARNING, 300.0, Some(json!({"lacks": true})));
        add(FAILED, 400.0, None);
        assert_eq!(history.last_good("backup", "p1").unwrap().unwrap().id, read);
        assert!(history.last_good("backup", "p2").unwrap().is_none());
        assert!(history.last_good("check", "p1").unwrap().is_none());
        assert_eq!(history.recovery_points("backup", "p1", 0.0).unwrap(), [101.0, 201.0]);
        // The last one before a time is the last good one.
        assert_eq!(history.recovery_points("backup", "p1", 350.0).unwrap(), [201.0]);
        assert_eq!(history.outcomes_since("backup", &["r1".to_string()], 0.0).unwrap(), (2, 2));
    }

    #[test]
    fn pages_count_what_the_filter_lets_through() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        assert_eq!(history.count(&Filter::default(), None).unwrap(), (0, 0));
        assert!(history.kinds().unwrap().is_empty());
        // 60 operations: every third a check, every tenth failed.
        let ids: Vec<i64> = (0..60)
            .map(|n| {
                let kind = if n % 3 == 0 { "check" } else { "backup" };
                let status = if n % 10 == 0 { FAILED } else { SUCCESS };
                history.add(&row(kind, if n % 2 == 0 { "p1" } else { "p2" }, status)).unwrap()
            })
            .collect();
        assert_eq!(history.kinds().unwrap(), ["backup", "check"]);
        // Two pages of 25 and one of 10: each starts where the one before ended.
        let all = Filter::default();
        let (mut before, mut seen) = (None, Vec::new());
        for (newer, length) in [(0, 25), (25, 25), (50, 10)] {
            assert_eq!(history.count(&all, before).unwrap(), (60, newer));
            let page = history.list(&all, before, 25).unwrap();
            assert_eq!(page.len(), length);
            before = page.last().map(|r| r.id);
            seen.extend(page.into_iter().map(|r| r.id));
        }
        assert!(seen.iter().eq(ids.iter().rev()));
        // The filter looks at the whole history, not at a page of it.
        let failed_checks = Filter {
            kind: Some("check".into()),
            status: Some(FAILED.into()),
            ..Filter::default()
        };
        assert_eq!(history.count(&failed_checks, None).unwrap(), (2, 0));
        let found: Vec<i64> = history.list(&failed_checks, None, 25).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(found, [ids[30], ids[0]]);
        let none = Filter {
            plan: Some("p2".into()),
            ..failed_checks
        };
        assert_eq!(history.count(&none, None).unwrap(), (0, 0));
    }

    #[test]
    fn the_runs_of_a_time_keep_the_failed_ones() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let add = |kind: &str, status: &str, queued: f64, started: Option<f64>| {
            let mut made = row(kind, "p1", status);
            made.queued = queued;
            let id = history.add(&made).unwrap();
            made.started = started;
            history.update(id, &made, None).unwrap();
            id
        };
        // Queued before the range and started in it; never started; on its edges; out of it.
        let started = add("backup", SUCCESS, 90.0, Some(110.0));
        let never = add("backup", FAILED, 120.0, None);
        let last = add("check", SUCCESS, 200.9, Some(200.9));
        add("backup", SUCCESS, 150.0, Some(201.0));
        add("backup", SUCCESS, 99.0, Some(99.9));
        add("restore", SUCCESS, 150.0, Some(150.0));
        let ids = |limit| -> Vec<i64> {
            let found = history.ran_between(&["backup", "check"], 100, 200, limit).unwrap();
            found.iter().map(|r| r.id).collect()
        };
        assert_eq!(ids(10), [last, never, started]);
        // With no room for all of them the failed one stays.
        assert_eq!(ids(1), [never]);
        let found = history.ran_between(&["backup"], 100, 115, 10).unwrap();
        assert!((found[0].at - 110.0).abs() < 1e-9);
        assert_eq!((found[0].kind.as_str(), found[0].plan.as_deref()), ("backup", Some("p1")));
    }

    #[test]
    fn progress_and_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        // A database from before the progress column gains it.
        Connection::open(&path)
            .unwrap()
            .execute_batch(&SCHEMA.replace(",\n    progress TEXT", ""))
            .unwrap();
        let history = History::open(&path).unwrap();
        assert!(history.take_interrupted().is_empty());
        let running = history.add(&row("backup", "p1", RUNNING)).unwrap();
        history
            .save_progress(running, &row("backup", "p1", RUNNING), &json!({"phase": "backup"}))
            .unwrap();
        assert_eq!(
            history.get(running).unwrap().unwrap().progress,
            Some(json!({"phase": "backup"}))
        );
        let ended = history.add(&row("check", "", RUNNING)).unwrap();
        history.save_progress(ended, &row("check", "", RUNNING), &json!({})).unwrap();
        history.update(ended, &row("check", "", SUCCESS), None).unwrap();
        assert!(history.get(ended).unwrap().unwrap().progress.is_none());
        drop(history);
        let reopened = History::open(&path).unwrap();
        let interrupted = reopened.take_interrupted();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].id, running);
        assert_eq!(interrupted[0].row.status, RUNNING);
        assert_eq!(interrupted[0].progress, Some(json!({"phase": "backup"})));
        assert!(reopened.take_interrupted().is_empty());
        let now_row = reopened.get(running).unwrap().unwrap();
        assert_eq!(now_row.row.status, INTERRUPTED);
        assert_eq!(serde_json::to_value(&now_row).unwrap()["progress"]["phase"], "backup");
    }

    /// Write over a database, from a byte on, what no page of one is.
    fn spoil(path: &Path, from: u64) {
        use std::io::{Seek as _, Write as _};
        let mut file = std::fs::File::options().write(true).open(path).unwrap();
        let size = file.seek(io::SeekFrom::End(0)).unwrap();
        file.seek(io::SeekFrom::Start(from)).unwrap();
        file.write_all(&vec![0xA5; usize::try_from(size - from).unwrap()]).unwrap();
    }

    /// The database has all it was given, and keeps none of it in memory: what is on the disk is read again.
    fn settle(history: &History) {
        let db = history.db();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory")
            .unwrap();
    }

    /// A database that cannot be read is no reason not to start: it is put aside, whole, and a new one is
    /// begun, which is told once. One that is not damaged stays, and so does what is no file.
    #[test]
    fn a_damaged_history_does_not_stop_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let (path, broken) = (dir.path().join("history.db"), dir.path().join("history.db.broken"));
        let history = History::open(&path).unwrap();
        for _ in 0..50 {
            history.add(&row("backup", "p1", SUCCESS)).unwrap();
        }
        drop(history);
        let history = History::open(&path).unwrap();
        assert_eq!((history.take_damage(), history.begun()), (None, None));
        assert_eq!(history.list(&Filter::default(), None, 100).unwrap().len(), 50);
        drop(history);
        assert!(!broken.exists());
        spoil(&path, 0);
        let old = std::fs::read(&path).unwrap();
        let history = History::open(&path).unwrap();
        assert!(history.take_damage().unwrap().contains("not a database"));
        assert_eq!(history.take_damage(), None);
        assert_eq!(history.list(&Filter::default(), None, 100).unwrap().len(), 0);
        assert_eq!(history.add(&row("backup", "p1", SUCCESS)).unwrap(), 1);
        assert_eq!(std::fs::read(&broken).unwrap(), old);
        // It is known at the next starts too, for as long as it is told.
        let begun = history.begun().unwrap();
        assert!((now() - begun).abs() < 60.0);
        drop(history);
        let history = History::open(&path).unwrap();
        assert_eq!((history.take_damage(), history.begun()), (None, Some(begun)));
        drop(history);
        // Of two that were damaged the larger stays, which has more of what was.
        std::fs::write(&path, "not a database, and a short one: a disk that goes on failing").unwrap();
        std::fs::write(dir.path().join("history.db-wal"), "its journal").unwrap();
        let history = History::open(&path).unwrap();
        assert!(history.take_damage().is_some());
        assert_eq!(std::fs::read(&broken).unwrap(), old);
        drop(history);
        std::fs::write(&path, vec![0xA5; old.len() + 1]).unwrap();
        std::fs::write(dir.path().join("history.db-wal"), "its journal").unwrap();
        let history = History::open(&path).unwrap();
        assert!(history.take_damage().is_some());
        assert_eq!(std::fs::read(&broken).unwrap().len(), old.len() + 1);
        assert_eq!(history.add(&row("backup", "p1", SUCCESS)).unwrap(), 1);
        // No file at all, or one that cannot be opened: nothing is damaged, and nothing is moved.
        assert!(History::open(dir.path()).is_err());
        assert!(History::open(&dir.path().join("no/history.db")).is_err());
        assert!(path.is_file());
    }

    /// Damaged while it is in use: the operation that comes is recorded in the new one, and those that run
    /// keep their ID, and are there when they end.
    #[test]
    fn a_history_damaged_in_use_is_begun_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let history = History::open(&path).unwrap();
        for _ in 0..50 {
            history.add(&row("backup", "p1", SUCCESS)).unwrap();
        }
        let running = history.add(&row("prune", "p1", RUNNING)).unwrap();
        settle(&history);
        spoil(&path, 4096);
        let next = history.add(&row("backup", "p2", QUEUED)).unwrap();
        assert_eq!(next, running + 1);
        assert!(history.take_damage().is_some());
        assert!(history.begun().is_some());
        assert!(dir.path().join("history.db.broken").is_file());
        assert!(history.get(running).unwrap().is_none());
        history
            .save_progress(running, &row("prune", "p1", RUNNING), &json!({"phase": "prune"}))
            .unwrap();
        let log = ["done".to_string()];
        history.update(running, &row("prune", "p1", SUCCESS), Some(&log)).unwrap();
        let kept = history.get(running).unwrap().unwrap();
        assert_eq!((kept.row.kind.as_str(), kept.row.status.as_str()), ("prune", SUCCESS));
        assert_eq!(kept.row.repo.as_deref(), Some("r1"));
        // The new one is a file as the other was: it is all there at the next start.
        drop(history);
        let history = History::open(&path).unwrap();
        let ids: Vec<i64> = history
            .list(&Filter::default(), None, 10)
            .unwrap()
            .iter()
            .map(|op| op.id)
            .collect();
        assert_eq!(ids, [next, running]);
        assert_eq!(history.take_damage(), None);
    }

    /// A damage that no new operation meets, among the old ones, is found by the look of every hour.
    #[test]
    fn a_damage_among_the_old_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let history = History::open(&path).unwrap();
        let log = [String::from("a line of the log ").repeat(100)];
        for _ in 0..200 {
            let id = history.add(&row("backup", "p1", SUCCESS)).unwrap();
            history.update(id, &row("backup", "p1", SUCCESS), Some(&log)).unwrap();
        }
        assert_eq!(history.purge(now()).unwrap(), 0);
        settle(&history);
        let whole = std::fs::read(&path).unwrap();
        // One page in the middle, of those that hold the logs.
        let page = whole.len() / 4096 / 2 * 4096;
        let mut spoilt = whole.clone();
        spoilt[page..page + 4096].fill(0xA5);
        std::fs::write(&path, &spoilt).unwrap();
        assert_eq!(history.add(&row("backup", "p1", SUCCESS)).unwrap(), 201);
        assert_eq!(history.take_damage(), None);
        // At a start it would be found too, also where the start itself reads nothing: among the values of meta.
        let other = dir.path().join("other.db");
        std::fs::write(&other, &spoilt).unwrap();
        assert!(History::open(&other).unwrap().take_damage().is_some());
        let third = dir.path().join("third.db");
        let kept = History::open(&third).unwrap();
        for n in 0..500 {
            kept.set_meta(&format!("snapshots:{n:04}"), &"x".repeat(400)).unwrap();
        }
        drop(kept);
        let mut spoilt = std::fs::read(&third).unwrap();
        let middle = spoilt.len() / 4096 / 2 * 4096;
        spoilt[middle..middle + 4096].fill(0xA5);
        std::fs::write(&third, &spoilt).unwrap();
        assert!(History::open(&third).unwrap().take_damage().is_some());
        history.purge(now()).unwrap();
        assert!(history.take_damage().is_some());
        assert_eq!(history.add(&row("backup", "p1", SUCCESS)).unwrap(), 202);
        assert_eq!(history.list(&Filter::default(), None, 100).unwrap().len(), 1);
        assert_eq!(history.purge(now()).unwrap(), 0);
        assert_eq!(history.take_damage(), None);
    }

    /// One that is to be on the disk at once is there as any other, and what is written after it goes as before.
    #[test]
    fn a_meta_value_that_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let waits = || {
            let level: i64 = history.db().query_row("PRAGMA synchronous", [], |row| row.get(0)).unwrap();
            level
        };
        assert_eq!(waits(), 1);
        for value in ["1", "2"] {
            history.keep_meta("k", value).unwrap();
            assert_eq!((history.get_meta("k").unwrap().as_deref(), waits()), (Some(value), 1));
        }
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
