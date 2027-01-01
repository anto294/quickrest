//! The operations: backups (with their hooks, retention and replicas), forget, prune, check, restore, unlock, stats, key changes.
//!
//! Each operation is queued, then run in a task of its own, and recorded in history.db. Three
//! limits order them:
//!
//! - a lock per plan's files: its backups share it until they have read them, a restore that
//!   puts files back in place holds it alone, so a backup never reads a folder half restored
//!   (it waits, queued); one that read nothing yet gives way to it (give_way);
//! - a lock per repository: operations that only add or read (backup, copy into it, restore,
//!   stats) share it; those that remove or rewrite (forget, prune, check, unlock, key change)
//!   take it alone, and once one waits, new sharers wait behind it, but for a restore and
//!   whatever else somebody waits for, and for all of them while that lasts (turns.rs).
//!   restic has locks of its own; this keeps quickrest from starting what restic would make
//!   wait or refuse. Two locks are always taken in the order of the repositories' IDs, so a
//!   copy between two repositories can never wait on another going the other way;
//! - places for the heavy ones (backup, prune, check): one of the storage's max_concurrent
//!   (of each storage, for a copy between two), then one of settings.max_concurrent, so
//!   neither a storage nor the host is swamped; a restore or a listing never waits behind
//!   a long backup. The storage's place is taken first: an operation waiting for a busy
//!   storage never holds a place another storage's operation could use. Nor is a place held
//!   while waiting for a repository, or a repository while waiting for a place: an operation
//!   takes both when both are free (slot_and_shared, slot_and_exclusive), so a backup behind a
//!   long prune of its own repository leaves the storage's places to the other plans.
//!
//! A backup runs: the health check start ping, the "before" hook (its failure stops the
//! backup), restic backup (retried after retry_delay minutes, up to retries times, unless the
//! key is wrong or the repository missing), forget with the plan's retention (unless
//! PROTECT_SNAPSHOTS), the copy to each replica and forget there, then the "after" or
//! "failure" hook, the ping and the notification. A backup whose source could not be read
//! whole (exit 3) is a warning: the snapshot exists, without what was unreadable. The copies may
//! go on for days: another backup of the plan is made beside them, and leaves its own to that
//! one (Stage).
//!
//! Every path is checked again here, as real paths, before restic or a hook starts
//! (paths.rs): the configuration may predate a change of the roots.
//!
//! A plan that backs up a folder of a storage first brings it into its local copy (phase
//! "download": rclone sync, one way, rclone.rs), with a place of the source storage, then
//! backs up that copy; a failed download is retried like a failed backup. A copy left empty
//! fails the backup (source_empty): a wrong folder must not make empty snapshots that the
//! retention would then keep in place of the good ones. With source_keep off the copy is
//! removed after the backup, whatever its outcome.
//!
//! After the retention, the repository is measured (restic stats --mode raw-data, the index
//! only): the size goes to the summary, and the page draws the use of each storage from it.
//!
//! A cancel (the page, or the core stopping) stops restic with SIGINT, so it removes its lock;
//! the failure hook and the fail ping still run.
//!
//! The key a repository opens with changes only while the key operation holds it alone, and
//! is in the vault before the repository is let go. So whoever holds a repository reads its
//! key again then (Engine::repo, or with_key_now): the one read before a wait may be gone.
//!
//! After a backup, and after each copy to a replica, the configuration bundle (recovery.rs) is
//! saved in the repository, when it is opened with the global key and the bundle changed since
//! the last one saved there (history.db's meta, config_mark), or the key did: the bundle is
//! sealed with it. The last CONFIG_KEEP are kept. A failure is a warning: the backup itself is
//! there.
//!
//! A restore test (verify) reads back VERIFY_FILES files chosen at random in the plan's newest
//! snapshot of a repository (restic dump, hashed as it comes, nothing written): restic checks
//! each piece against the repository, the size must be the one in the snapshot and, when the
//! source file did not change since (same size and time), its SHA-256 the source's. The
//! outcome goes to history.db's meta "verified:<repo>".
//!
//! While an operation runs, its progress (with the phase, and for a backup an estimate of the
//! totals from the scan before) is saved in history.db every PROGRESS_SAVE. At the next start,
//! resume() queues again, before anything else, each backup a stop interrupted, when its plan
//! has resume on (trigger "resume"). restic does not upload again what the interrupted run
//! already indexed in the repository. One that was under way more than MAX_RESUMES times in a row
//! when the host went down is left: a backup that brings it down must not do it at every start.
//! The times that QuickRest was stopped do not count. A file that was being prepared for download is
//! prepared again too, from its beginning (archive.rs).
//!
//! This file holds the queue, the slots and locks, and what every operation shares; the
//! operations themselves are in backup.rs, snapshots.rs and upkeep.rs, each an `impl Engine`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;
use nix::sys::signal::Signal;
use serde_json::{Map, Value, json};
use tokio::process::Command;
use tokio::sync::{
    OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, RwLockWriteGuard, Semaphore,
    watch,
};
use tokio_util::sync::CancellationToken;

use crate::alive;
use crate::config::{self, CONFIG_TAG, PIN_TAG, Plan, Repo};
use crate::consts::{
    CACHE_DIR, CONFIG_FILE, DOWNLOADS_DIR, HISTORY_DB, SECRETS_FILE, SOURCE_HOOK, SOURCE_QUICKREST, SOURCE_RCLONE,
    SOURCE_RESTIC, STEPS_DB, WEB_DIR,
};
use crate::deletions::{Deletions, MAX_DELAY_HOURS, local_time, now as now_seconds, same_snapshot};
use crate::errors;
use crate::ground::MadeUp;
use crate::history::{self, CANCELLED, FAILED, History, OpRow, QUEUED, RUNNING, Record, SUCCESS, WARNING};
use crate::keys;
use crate::notify;
use crate::paths;
use crate::procs::{Line, Lines, LogBuffer, Running, lock, new_session};
use crate::random;
use crate::rclone::Rclone;
use crate::recovery;
use crate::restic::{
    DUMP, EXIT_INCOMPLETE, EXIT_NO_REPO, EXIT_OK, EXIT_WRONG_PASSWORD, FileError, Outcome, Redactor, Restic, ResticError,
    Target, snapshot_id,
};
use crate::steps::{self, Level, Steps};
use crate::store::{KeyMissing, Store};

use self::turns::{Exclusive, Shared, Turns};

pub mod ahead;
mod apart;
mod archive;
mod backup;
pub mod elsewhere;
mod folders;
mod kept;
mod merged;
mod pace;
mod pruning;
mod settled;
pub mod shown;
mod snapshots;
mod stands;
mod still;
#[cfg(test)]
mod tests;
pub mod turns;
mod twins;
pub mod undo;
mod upkeep;

pub use stands::lacks;

/// What QuickRest reads and writes while it runs, in its configuration folder: a restore of a folder above
/// it leaves it as it is (Engine::in_use).
const OWN: &[&str] = &[
    CONFIG_FILE,
    SECRETS_FILE,
    HISTORY_DB,
    "history.db-wal",
    "history.db-shm",
    STEPS_DB,
    "steps.db-wal",
    "steps.db-shm",
    "rclone.conf",
    crate::selfbackup::COPIES_DIR,
    CACHE_DIR,
    DOWNLOADS_DIR,
    WEB_DIR,
];

/// A backup of a plan.
pub const BACKUP: &str = "backup";
/// A plan's retention, or snapshots chosen in the page.
pub const FORGET: &str = "forget";
/// restic prune.
pub const PRUNE: &str = "prune";
/// restic check.
pub const CHECK: &str = "check";
/// A restore: into a new folder, into a folder chosen, or in place (restoring.rs).
pub const RESTORE: &str = "restore";
/// A file prepared for download: a folder of a snapshot as a zip or a tar, or a file of it (params
/// "snapshot", "path", "archive", "by", NOTIFY).
pub const ARCHIVE: &str = "archive";
/// In what a file is asked with, and in the summary of its operation: that who asked is to be told once it is ready.
pub const NOTIFY: &str = "notify";
/// restic unlock.
pub const UNLOCK: &str = "unlock";
/// restic stats.
pub const STATS: &str = "stats";
/// A key change of a repository.
pub const KEY: &str = "key";
/// A recovery key added to a repository that has none.
pub const RECOVERY: &str = "recovery";
/// A restore test: a few files of the newest snapshot read back and compared.
pub const VERIFY: &str = "verify";
/// A command of the restic console (params "args", checked by console::check_command).
pub const COMMAND: &str = "command";
/// A snapshot pinned or unpinned (params "snapshot", "pinned"), in every repository of its plan.
pub const PIN: &str = "pin";
/// The snapshots of an imported repository made the plan's own (its tag added to them).
pub const ADOPT: &str = "adopt";
/// Snapshots given a tag in one run of restic, at most: their IDs are its arguments.
const ADOPT_CHUNK: usize = 500;
/// The retention and prune of a repository on an append-only storage, with a login typed in
/// the page (params "login", "address", "retention", "prune"; never kept).
pub const MAINTAIN: &str = "maintain";
/// The containers that stood still for an operation and do not run again, with why: the key of its summary, and the
/// code of one that ended with nothing worse.
pub const CONTAINERS_DOWN: &str = "containers_down";
/// A storage woken this recently is not woken again.
const WAKE_FRESH: Duration = Duration::from_secs(600);
/// How often an rclone storage is asked for its room (after a measure of a repository on it), in seconds.
const SPACE_EVERY: f64 = 6.0 * 3600.0;
/// How long who asks for an operation that ended waits for it to be written down.
const WRITTEN_WAIT: Duration = Duration::from_secs(10);
/// The kinds that take a place among max_concurrent.
const HEAVY: &[&str] = &[BACKUP, PRUNE, CHECK, VERIFY];
/// The files a restore test reads back.
const VERIFY_FILES: usize = 5;
/// Of a file larger than this a restore test reads back the start alone, VERIFY_PART.
const VERIFY_MAX_SIZE: u64 = if cfg!(test) { 100_000 } else { 256 * 1024 * 1024 };
/// The start of a large file that a restore test reads back.
const VERIFY_PART: u64 = if cfg!(test) { 40_000 } else { 64 * 1024 * 1024 };
/// A hook that runs longer than this is stopped (its process group killed), and counts as failed.
const HOOK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long the rest of a hook's output is read after it ended, when something still holds it open.
const HOOK_LAST_WORDS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
/// A failure hook run after a cancel gets this long.
const CANCELLED_HOOK_TIMEOUT: Duration = Duration::from_secs(60);
/// The lines of an operation's log kept in memory.
const OP_LOG_LINES: usize = history::LOG_LINES;
/// Errors restic reports for single files during an operation: at most this many reach the log.
const FILE_ERRORS_LOGGED: u64 = 50;
/// The characters of the first of them that are told with the reason of a warning.
const REASON_LIMIT: usize = 300;
/// The folders of a plan that are not there, named in the reason of a warning; the rest are counted.
const MISSING_NAMED: usize = 5;
/// How restic ends when it could not remove its own lock, after a minute of tries.
const LOCK_LEFT: &str = "error while unlocking: ";
/// What the log says after it.
const WHY_LOCK_LEFT: &str = "restic could not remove its own lock, which stays in the repository, and tried for a minute. If each run \
                             says so, the login of the storage may not delete it: it has to be allowed to, in the folder locks of a repository";
/// What the log says when the retention waits (stands.rs).
const RETENTION_WAITS: &str = "Retention not applied: the older backups may have what the last one lacks";
/// How often the progress of a running operation is saved in history.db.
#[cfg(not(test))]
const PROGRESS_SAVE: Duration = Duration::from_secs(5);
/// How often the progress of a running operation is saved in history.db (short, for the tests).
#[cfg(test)]
const PROGRESS_SAVE: Duration = Duration::from_millis(100);
/// The configuration snapshots kept in each repository.
const CONFIG_KEEP: usize = 10;
/// How long a key change waits for a repository another operation holds, before it fails with
/// repo_not_free and nothing changed: whoever asked waits for the answer, and a long backup does not end soon.
const KEY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 20 });
/// The keys with the same password a key change removes, at most: an earlier change that
/// stopped halfway may have left one more.
const SAME_KEYS: usize = 5;
/// How long an operation that somebody waits for waits for another one before it says which.
const TOLD_AFTER: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 2000 });
/// How often an operation looks whether its disk was pulled out.
const DISK_LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 5000 });
/// For how long it waits for that disk. Restic tries again for a quarter of an hour, more and more seldom, and goes on
/// from where it was when the disk is back in time; with less than that, it still has a try left once it is.
const DISK_BACK: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 600_000 });
/// After how long at the same point an operation is taken to stand still, beside a share that does not answer: a slow
/// server takes what restic reads some megabytes at a time. And one that asks for a folder before it uses it ends sooner,
/// with the reason: it would say that it waits for longer than it does.
const STANDS_STILL: Duration = Duration::from_millis(if cfg!(test) { 550 } else { 75_000 });
const _: () = assert!(STANDS_STILL.as_millis() > alive::PATIENT.as_millis() + alive::BRIEF.as_millis());
/// How many times in a row a backup that was under way when the machine went down is queued again; and how many
/// times in all a file that is prepared for download.
const MAX_RESUMES: u64 = 3;
/// In the summary of a backup: that QuickRest was stopped while it ran, as when the machine is turned off.
const STOPPED: &str = "stopped";
/// In the summary of a backup: how many times in a row it was under way when the machine went down, or
/// QuickRest was killed.
pub const CUTS: &str = "cuts";
/// The trigger of a backup that a restore in place waits for.
const FOR_RESTORE: &str = "restore";
/// The field of the progress with the storage whose disk was pulled out, and until when it is waited for (pulled_out).
const DISK_OUT: &str = "disk_out";
/// The one with the folder on a share that does not answer any more, and until when (falls_silent).
const SHARE_OUT: &str = "share_out";
/// The trigger of a backup, or of a file prepared for download, that is queued again after a stop.
pub const RESUME: &str = "resume";
/// The fields of a status line of restic the page shows.
const PROGRESS_KEYS: &[&str] = &[
    "percent_done",
    "total_files",
    "files_done",
    "total_bytes",
    "bytes_done",
    "seconds_elapsed",
    "seconds_remaining",
    "files_restored",
    "bytes_restored",
];
/// The phases in which an operation reads and writes nothing by itself, so that no share holds it up: a command of the plan
/// is at work, containers stop or start, or it waits for another operation.
const APART: [&str; 9] = [
    "after_hook",
    "backup_first",
    "before_hook",
    "containers_start",
    "containers_stop",
    "failure_hook",
    "waits_archive",
    "waits_plan",
    "waits_repository",
];
/// The fields of the progress that say how far an operation is (Operation::reached), and not how long it takes.
const FAR_KEYS: [&str; 5] = ["bytes_done", "files_done", "files_restored", "count", "current"];
/// The fields of restic backup's summary kept in the history.
const SUMMARY_KEYS: &[&str] = &[
    "snapshot_id",
    "files_new",
    "files_changed",
    "files_unmodified",
    "dirs_new",
    "dirs_changed",
    "data_added",
    "data_added_packed",
    "total_files_processed",
    "total_bytes_processed",
    "total_duration",
];

// ---------------------------
//   OpError
// ---------------------------
/// Why an operation did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    /// It failed; code is error.<code> of the page; retry: whether trying again may help.
    Failed {
        /// The page's code.
        code: String,
        /// For the log.
        text: String,
        /// Whether a retry may help.
        retry: bool,
    },
    /// It was cancelled.
    Cancelled,
}

// ---------------------------
//   OpError impl
// ---------------------------
impl OpError {
    /// A failure that a retry will not fix.
    pub fn failed(code: &str, text: &str) -> Self {
        Self::Failed {
            code: code.to_string(),
            text: if text.is_empty() { code.to_string() } else { text.to_string() },
            retry: false,
        }
    }

    /// The page's code.
    pub fn code(&self) -> &str {
        match self {
            Self::Failed { code, .. } => code,
            Self::Cancelled => "cancelled",
        }
    }

    /// The text for the log.
    pub fn text(&self) -> &str {
        match self {
            Self::Failed { text, .. } => text,
            Self::Cancelled => "cancelled",
        }
    }
}

// ---------------------------
//   OpError From
// ---------------------------
impl From<ResticError> for OpError {
    /// A cancelled run is a cancel; any other error a failure.
    fn from(err: ResticError) -> Self {
        if err.is_cancelled() {
            Self::Cancelled
        } else {
            Self::failed(&err.code, &err.text)
        }
    }
}

// ---------------------------
//   OpError From KeyMissing
// ---------------------------
impl From<KeyMissing> for OpError {
    /// Which key is not here.
    fn from(err: KeyMissing) -> Self {
        let text = match err {
            KeyMissing::Global => "no global encryption key is set",
            KeyMissing::Own => "the key of this repository is not here",
            KeyMissing::Unread => "the keys cannot be read: secrets.json is damaged",
        };
        Self::failed(err.code(), text)
    }
}

// ---------------------------
//   OpError From PathError
// ---------------------------
impl From<paths::PathError> for OpError {
    /// A path that may not be used.
    fn from(err: paths::PathError) -> Self {
        Self::failed(err.code, &err.to_string())
    }
}

/// The result of a step of an operation.
type OpResult<T> = Result<T, OpError>;
/// An operation being queued by another one.
type Submitted<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Arc<Operation>, SubmitError>> + Send + 'a>>;

// ---------------------------
//   SubmitError
// ---------------------------
/// An operation that was not queued.
#[derive(Debug, Clone)]
pub enum SubmitError {
    /// The same one is queued or running: its public state.
    Duplicate(Value),
    /// The core is stopping.
    ShuttingDown,
    /// The state is being replaced (Engine::hold): nothing starts until it is in.
    Held,
    /// history.db refused it.
    Storage(String),
}

// ---------------------------
//   Stage
// ---------------------------
/// How far a backup is, for another one of its plan that is made beside it once it has read the files: its
/// copies may go on for days, as the first one to a server far away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// It reads the files, or is to. In a plan with a command that comes after it, until its end.
    Reads,
    /// It let go of them, and is at the rest: the retention, the copies.
    Rest,
    /// So it is, and another one, made meanwhile, left its own rest to it: it does it once more.
    More,
    /// It does it once more, and no more than once: with a backup every hour it would never end, and what goes
    /// wrong with its copies would never be told.
    Last,
    /// It ends, or left its rest to another one.
    Over,
}

// ---------------------------
//   OpState
// ---------------------------
/// What changes while an operation runs.
#[derive(Debug, Clone)]
struct OpState {
    /// The row history.db keeps.
    row: OpRow,
    /// Whether it ends with a warning (warn), when it does not fail.
    warned: bool,
    /// Whether the older backups are to stay, whatever the retention: this one lacks something that
    /// they had, a disk that is not mounted for example (stands.rs).
    holds_old: bool,
    /// How far a backup is.
    stage: Stage,
    /// The repositories that a backup works with, or waits to, by their IDs and addresses: that of its plan, and
    /// the copy that it makes.
    places: Vec<(String, String)>,
    /// Whether QuickRest ended it by itself, to be made again (Engine::end_those): no failure.
    made_again: bool,
    /// What was cut off in the middle and did not come back: it was ended for that (cut_off).
    gone: Option<Gone>,
    /// The folders of this machine whose files it reads or writes now (Operation::works_in).
    folders: Vec<String>,
    /// The last status line of restic.
    progress: Map<String, Value>,
    /// How fast it goes, from one of those lines to the next.
    pace: pace::Pace,
    /// What it is doing ("backup", "retention", "replicas", a hook...), empty before it starts.
    phase: String,
    /// Fields shown with every progress (a backup's estimate).
    extra: Map<String, Value>,
    /// What it did so far.
    summary: Map<String, Value>,
    /// When the snapshot of a backup was made, once it is (elsewhere.rs).
    made: Option<i64>,
    /// What became of the containers of its plan.
    containers: still::Containers,
    /// Its log.
    log: VecDeque<String>,
}

// ---------------------------
//   OpState impl
// ---------------------------
impl OpState {
    /// Add a line to the log, the oldest dropped past OP_LOG_LINES. For a console command
    /// the lines dropped are counted in its summary ("log_dropped"), so the page knows
    /// where each line kept stands in the whole output.
    fn push_log(&mut self, text: &str, count: bool) {
        if self.log.len() >= OP_LOG_LINES {
            self.log.pop_front();
            if count {
                let dropped = self.summary.get("log_dropped").and_then(Value::as_u64).unwrap_or(0);
                self.summary.insert("log_dropped".into(), json!(dropped + 1));
            }
        }
        self.log.push_back(text.to_string());
    }

    /// The row, with the summary.
    fn full_row(&self) -> OpRow {
        let mut row = self.row.clone();
        row.summary = (!self.summary.is_empty()).then(|| Value::Object(self.summary.clone()));
        row
    }

    /// The progress, with the phase and the extra fields.
    fn full_progress(&self) -> Map<String, Value> {
        let mut progress = self.extra.clone();
        progress.extend(self.progress.clone());
        if !self.phase.is_empty() {
            progress.insert("phase".into(), json!(self.phase));
        }
        progress
    }
}

// ---------------------------
//   Operation
// ---------------------------
/// One queued or running operation.
pub struct Operation {
    /// Its ID in history.db.
    pub id: i64,
    /// backup, forget...
    pub kind: String,
    /// The repository.
    pub repo: String,
    /// The plan, for a backup or a plan's forget.
    pub plan: Option<String>,
    /// What it needs (a restore's paths, a new key): never shown.
    params: Mutex<Value>,
    /// What changes.
    state: Mutex<OpState>,
    /// Stops it.
    cancel: CancellationToken,
    /// True once it ended and was recorded. Set with send_replace: send drops the value
    /// when nobody listens yet, and a wait that starts after the end would never end.
    done: watch::Sender<bool>,
    /// Its extended log.
    steps: Steps,
}

// ---------------------------
//   Operation impl
// ---------------------------
impl Operation {
    /// For the page: the row, the ID and the progress; never params (a key change holds a key).
    pub fn public(&self) -> Value {
        let state = lock(&self.state);
        let mut value = serde_json::to_value(state.full_row()).unwrap_or_default();
        value["id"] = json!(self.id);
        value["progress"] = Value::Object(state.full_progress());
        value
    }

    /// The public state with the log.
    pub fn with_log(&self) -> Value {
        let mut value = self.public();
        value["log"] = json!(lock(&self.state).log.iter().collect::<Vec<_>>());
        value
    }

    /// The row as it is now.
    pub fn row(&self) -> OpRow {
        lock(&self.state).full_row()
    }

    /// The status now.
    pub fn status(&self) -> String {
        lock(&self.state).row.status.clone()
    }

    /// The error code, when it failed.
    pub fn error_code(&self) -> Option<String> {
        lock(&self.state).row.error_code.clone()
    }

    /// Whether it is a restore that this person asked for.
    pub fn is_restore_of(&self, who: &str) -> bool {
        self.kind == RESTORE && lock(&self.params)["by"] == *who
    }

    /// Whether a restore waits for it: a backup made first.
    fn is_for_restore(&self) -> bool {
        lock(&self.state).row.trigger == FOR_RESTORE
    }

    /// Whether it reads the files of a plan, or is to.
    fn reads(&self, plan: &str) -> bool {
        self.kind == BACKUP && self.plan.as_deref() == Some(plan) && lock(&self.state).stage == Stage::Reads
    }

    /// Say no more that it waits for what was cut off, a storage or a folder.
    fn waits_no_more(&self, name: &str) {
        let extra = &mut lock(&self.state).extra;
        for (field, key) in [(DISK_OUT, "storage"), (SHARE_OUT, "folder")] {
            if extra.get(field).is_some_and(|out| out[key] == name) {
                extra.remove(field);
            }
        }
    }

    /// Why it ended, from what stopped it: nobody cancelled one that was cut off for good.
    fn ended_by(&self, err: OpError) -> OpError {
        let gone = lock(&self.state).gone.clone().filter(|_| err == OpError::Cancelled);
        gone.map_or(err, |gone| gone.error())
    }

    /// Say that it reads, or writes, the files of these folders of this machine, until what is given back is dropped.
    fn works_in(&self, folders: Vec<String>) -> Works<'_> {
        lock(&self.state).folders = folders;
        Works(self)
    }

    /// The folders that it works with now (works_in), with place, that of a repository. None while it waits, for its turn
    /// or for its next try, or while others are at work (APART): nothing hangs there then.
    fn works_with(&self, place: Option<&String>) -> Vec<String> {
        let state = lock(&self.state);
        if state.row.status != RUNNING || APART.contains(&state.phase.as_str()) {
            return Vec::new();
        }
        // What is downloaded is not for the repository yet.
        let place = place.filter(|_| state.phase != "download");
        state.folders.iter().chain(place).cloned().collect()
    }

    /// How far it is: for as long as it stands still, the same.
    fn reached(&self) -> Vec<Value> {
        let state = lock(&self.state);
        let far = FAR_KEYS.map(|key| state.progress.get(key).cloned().unwrap_or_default());
        std::iter::once(json!(state.phase)).chain(far).collect()
    }

    /// Whether it waits for a time to come: its random delay, or the next try of a backup that failed.
    fn waits_for_a_time(&self) -> bool {
        let state = lock(&self.state);
        state.progress.contains_key("retry_at") || state.extra.contains_key("starts_at")
    }

    /// Wait until it ended and was recorded.
    pub async fn finished(&self) {
        let mut receiver = self.done.subscribe();
        let _ = receiver.wait_for(|done| *done).await;
    }

    /// Wait, when it ended and is being written down, for that to be done: told as ended before
    /// it, a plan's last backup would still be the one before, and another one would be refused as
    /// already queued. Whether it ended (one that cannot be written is told after a while).
    pub async fn written(&self) -> bool {
        let ended = lock(&self.state).row.ended.is_some();
        if ended {
            let _ = tokio::time::timeout(WRITTEN_WAIT, self.finished()).await;
        }
        ended
    }

    /// Change the summary.
    fn summary(&self, change: impl FnOnce(&mut Map<String, Value>)) {
        change(&mut lock(&self.state).summary);
    }

    /// What restic says of a backup at its end, once its snapshot is there.
    fn backed_up(&self, told: &Value) {
        let mut state = lock(&self.state);
        state.made = elsewhere::made_by(told);
        state.summary.extend(pick(told, SUMMARY_KEYS));
    }

    /// A number of the summary, 0 when it is not there.
    fn counted(&self, key: &str) -> u64 {
        lock(&self.state).summary.get(key).and_then(Value::as_u64).unwrap_or(0)
    }

    /// Set the progress, with how fast it goes.
    fn progress(&self, mut progress: Map<String, Value>) {
        let mut state = lock(&self.state);
        state.pace.tell(Instant::now(), &mut progress);
        state.progress = progress;
    }

    /// Restic is about to back up to target: how fast it goes is measured by what is sent there.
    fn sends(&self, target: &Target) {
        lock(&self.state).pace = pace::Pace::sending(target.under_way());
    }

    /// Restic is about to restore from target: how fast it goes is measured by what comes from there.
    fn fetches(&self, target: &Target) {
        lock(&self.state).pace = pace::Pace::fetching(target.under_way());
    }

    /// Hear how much rclone carries (rclone::carried).
    fn carried(&self, told: &Value) {
        if let Some(speed) = told["bytes_per_second"].as_u64() {
            lock(&self.state).pace.carries(Instant::now(), speed);
        }
    }

    /// Set the progress by a count of restic's (crate::counts): whole when that count is all that is left to do, else it is
    /// a step of some. Of how many bytes there are to copy it is known how large they all are, and how many packs are done.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn counts(&self, count: &Value, whole: bool) {
        if count["message_type"] == crate::rclone::CARRIED {
            return self.carried(count);
        }
        let number = |key: &str| count[key].as_u64().unwrap_or(0);
        let (what, done, total) = (count["what"].as_str().unwrap_or_default(), number("done"), number("total"));
        if what.is_empty() {
            // It is over, and what comes next is not known.
            lock(&self.state).pace = pace::Pace::default();
            return self.progress(Map::new());
        }
        let mut progress = Map::new();
        let named = json!({"what": what.replace(' ', "_"), "done": done, "total": count["total"]});
        progress.insert("count".into(), named);
        if total > 0 {
            let seconds = number("seconds");
            let one = pace::Count {
                what,
                done,
                total,
                seconds,
            };
            let share = done.min(total) as f64 / total as f64;
            // All read, and the last ones are being written still: how many of them there are nobody says.
            if done < total || !one.is_written_later() {
                progress.insert("percent_done".into(), json!(share));
            }
            let bytes = count["bytes"].as_u64().map(|bytes| bytes as f64);
            if let Some(bytes) = bytes {
                progress.insert("bytes_done".into(), json!((bytes * share) as u64));
                progress.insert("estimate_bytes".into(), json!(bytes as u64));
            }
            let now = Instant::now();
            let mut state = lock(&self.state);
            if let Some(carried) = state.pace.carried(now).filter(|carried| *carried > 0) {
                progress.insert("bytes_per_second".into(), json!(carried));
            }
            if let Some((speed, left)) = state.pace.counts(now, one) {
                if let Some(bytes) = bytes {
                    let speed = json!((bytes * speed / total as f64) as u64);
                    progress.entry("bytes_per_second").or_insert(speed);
                }
                if let Some(left) = left {
                    let key = if whole {
                        "seconds_remaining"
                    } else {
                        "step_seconds_remaining"
                    };
                    progress.insert(key.into(), json!(left));
                }
            }
        }
        self.progress(progress);
    }

    /// Set the phase; the progress of the one before is dropped.
    fn phase(&self, phase: &str) {
        let mut state = lock(&self.state);
        if state.phase != phase {
            phase.clone_into(&mut state.phase);
            state.progress = Map::new();
            state.pace = pace::Pace::default();
            if !phase.is_empty() {
                let words = page_words(&format!("phase.{phase}"));
                self.steps.say(SOURCE_QUICKREST, Level::Step, &words);
            }
        }
    }

    /// Say in the extended log how it ended, and how long it took.
    fn tell_end(&self) {
        let row = self.row();
        let after = row
            .started
            .map(|started| Duration::try_from_secs_f64(history::now() - started).unwrap_or_default());
        let after = after.map_or_else(String::new, |after| format!(", after {}", steps::lasted(after)));
        let why = row
            .error
            .filter(|_| row.status != CANCELLED)
            .map_or_else(String::new, |why| format!(": {why}"));
        let level = match row.status.as_str() {
            SUCCESS => Level::Step,
            FAILED => Level::Error,
            _ => Level::Warning,
        };
        self.steps.end(SOURCE_QUICKREST);
        let code = row.error_code.as_deref().filter(|_| row.status != CANCELLED);
        let code = code.map_or_else(String::new, errors::mark);
        let words = format!("{}{code}{after}{why}", page_words(&format!("status.{}", row.status)));
        self.steps.say(SOURCE_QUICKREST, level, &words);
    }

    /// End with a warning (the first reason is kept). Until then it runs: a backup still has its
    /// retention and its copies to make.
    fn warn(&self, code: &str, text: &str) {
        let mut state = lock(&self.state);
        state.warned = true;
        state.row.error_code.get_or_insert_with(|| code.to_string());
        state.row.error.get_or_insert_with(|| text.to_string());
    }
}

/// The lock of a plan's files shared.
type FilesShared = OwnedRwLockReadGuard<()>;
/// The lock of a plan's files held alone.
type FilesAlone = OwnedRwLockWriteGuard<()>;
/// Called with each operation that ended.
pub type OnDone = Box<dyn Fn(&Operation) + Send + Sync>;
/// Called when snapshots of a repository start to wait to be deleted: its name, how many,
/// when they are due, and whether that is a retention at work (the notification).
pub type OnDelayed = Box<dyn Fn(&str, usize, i64, bool) + Send + Sync>;

// ---------------------------
//   Engine
// ---------------------------
/// Queue and run the operations.
pub struct Engine {
    /// The configuration and secrets.
    pub store: Arc<Store>,
    /// Runs restic.
    pub restic: Arc<Restic>,
    /// The record of the operations.
    pub history: Arc<History>,
    /// The log of the core.
    pub logs: Arc<LogBuffer>,
    /// The extended logs of the operations.
    pub steps: Arc<steps::Book>,
    /// The host name recorded in every snapshot (stable, so restic finds the parent snapshot).
    pub host: String,
    /// Where a new key waits for restic.
    tmp_dir: PathBuf,
    /// PROTECT_SNAPSHOTS: no forget at all.
    pub protect_snapshots: bool,
    /// Called with each operation that ended.
    on_done: Mutex<Option<OnDone>>,
    /// Called when snapshots start to wait to be deleted.
    on_delayed: Mutex<Option<OnDelayed>>,
    /// The deletions that wait (settings.delete_delay).
    pub deletions: Deletions,
    /// DELETE_DELAY_HOURS: the delay, over the setting's.
    delay_forced: OnceLock<i64>,
    /// The queued and running operations.
    active: Mutex<BTreeMap<i64, Arc<Operation>>>,
    /// Held while an operation is queued, from the look for one like it to its place among the
    /// active ones: two of the same asked at the same instant are one, and the other is told.
    submitting: tokio::sync::Mutex<()>,
    /// The turns on each repository.
    turns: Mutex<HashMap<String, Arc<Turns>>>,
    /// The lock of each plan's files: shared by its backups, held alone by a restore that
    /// puts files back in place, so no backup reads a folder half restored.
    files: Mutex<HashMap<String, Arc<RwLock<()>>>>,
    /// (size, semaphore) of the heavy operations.
    slots: Mutex<(i64, Arc<Semaphore>)>,
    /// (size, semaphore) of the heavy operations of each storage.
    storage_slots: Mutex<HashMap<String, (i64, Arc<Semaphore>)>>,
    /// No new operation once the core stops.
    closing: AtomicBool,
    /// No new operation while the state is replaced (Engine::hold).
    held: AtomicBool,
    /// Taken by every submit until its operation is in `active`, and by hold to see none is
    /// on its way: a hold never misses an operation queued at the same moment.
    gate: RwLock<()>,
    /// Held by a change of keys from its first repository to the vault's last save (keys.rs),
    /// and by a hold: one at a time, and never while the state is replaced.
    key_changes: Arc<tokio::sync::Mutex<()>>,
    /// What brings a storage's folder into a plan's local copy: rclone, and STAGING_DIR.
    sources: OnceLock<(Arc<Rclone>, PathBuf)>,
    /// Counts the times cached snapshot lists were dropped: a list read before a drop is
    /// never kept after it (see keep_snapshot_list).
    pub(crate) lists: Arc<Mutex<u64>>,
    /// When each storage with Wake-on-LAN was last woken.
    woken: Mutex<HashMap<String, Instant>>,
    /// Which disks plugged in when needed are there; unset, every storage is.
    disks: OnceLock<Arc<crate::disks::Watch>>,
    /// Looks at the containers of this machine; unset, no plan is looked after for its own.
    containers: OnceLock<Arc<crate::containers::Containers>>,
    /// Those that stand still for an operation.
    still: still::Still,
    /// The files prepared for download; unset, none can be.
    archives: OnceLock<Arc<crate::archives::Archives>>,
    /// When QuickRest ran here, for the snapshots that somebody else made.
    here: Arc<Mutex<elsewhere::Here>>,
}

// ---------------------------
//   Hold
// ---------------------------
/// While it lives, no operation is queued and no key is changed (Engine::hold).
pub struct Hold {
    /// The engine held.
    engine: Arc<Engine>,
    /// No change of keys meanwhile.
    _keys: OwnedMutexGuard<()>,
}

impl Drop for Hold {
    /// Let operations be queued again.
    fn drop(&mut self) {
        self.engine.held.store(false, Ordering::SeqCst);
    }
}

// ---------------------------
//   Still
// ---------------------------
/// While it lives, no operation starts and no key is changed, for a moment (Engine::still).
pub struct Still<'a> {
    /// No operation is queued: who asks for one waits.
    _gate: RwLockWriteGuard<'a, ()>,
    /// No change of keys meanwhile.
    _keys: OwnedMutexGuard<()>,
}

// ---------------------------
//   Engine impl
// ---------------------------
impl Engine {
    /// An engine for store, running restic.
    pub fn new(
        store: Arc<Store>,
        restic: Arc<Restic>,
        logs: Arc<LogBuffer>,
        host: &str,
        tmp_dir: PathBuf,
        protect_snapshots: bool,
    ) -> Arc<Self> {
        let size = store.config().settings.max_concurrent;
        let (deletions, problem) = Deletions::open(&store.dir());
        if let Some(problem) = problem {
            logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: the list of deletions that wait cannot be read, it was set aside: {problem}"),
            );
        }
        let (steps, problem) = steps::Book::open(&store.dir().join(STEPS_DB));
        if let Some(problem) = problem {
            let words = format!("WARNING: the extended log of the operations cannot be kept: {problem}");
            logs.add(SOURCE_QUICKREST, &words);
        }
        let here = elsewhere::Here::of(&store.history);
        let still = still::Still::of(&store.history);
        Arc::new(Self {
            history: Arc::clone(&store.history),
            store,
            restic,
            logs,
            steps,
            host: host.to_string(),
            tmp_dir,
            protect_snapshots,
            on_done: Mutex::new(None),
            on_delayed: Mutex::new(None),
            deletions,
            delay_forced: OnceLock::new(),
            active: Mutex::new(BTreeMap::new()),
            submitting: tokio::sync::Mutex::new(()),
            turns: Mutex::new(HashMap::new()),
            files: Mutex::new(HashMap::new()),
            slots: Mutex::new((size, Arc::new(Semaphore::new(usize::try_from(size).unwrap_or(1))))),
            storage_slots: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
            held: AtomicBool::new(false),
            gate: RwLock::new(()),
            key_changes: Arc::new(tokio::sync::Mutex::new(())),
            sources: OnceLock::new(),
            lists: Arc::new(Mutex::new(0)),
            woken: Mutex::new(HashMap::new()),
            disks: OnceLock::new(),
            containers: OnceLock::new(),
            still,
            archives: OnceLock::new(),
            here: Arc::new(Mutex::new(here)),
        })
    }

    /// The cached snapshot list of a repository (history.db's meta "snapshots:<repo>"):
    /// {"at": when it was read, "snapshots": [...]}, when there is one.
    pub async fn cached_snapshot_list(&self, repo: &str) -> Option<Value> {
        let history = Arc::clone(&self.history);
        let key = snapshot_list_key(repo);
        tokio::task::spawn_blocking(move || history.get_meta(&key))
            .await
            .ok()?
            .ok()?
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(|list| list.get("snapshots").is_some_and(Value::is_array))
    }

    /// The count of drops, to give keep_snapshot_list: read it before reading the list.
    pub fn snapshot_list_generation(&self) -> u64 {
        *lock(&self.lists)
    }

    /// Keep a repository's snapshot list, read from it at a moment of generation; not
    /// when a list was dropped since (an operation may have changed it while it was read).
    pub async fn keep_snapshot_list(&self, repo: &str, generation: u64, list: Value) {
        let (history, lists, key) = (Arc::clone(&self.history), Arc::clone(&self.lists), snapshot_list_key(repo));
        let _ = tokio::task::spawn_blocking(move || {
            let now = lock(&lists);
            if *now == generation {
                let _ = history.set_meta(&key, &list.to_string());
            }
        })
        .await;
    }

    /// Drop the cached snapshot lists of repositories: the next look reads them again.
    pub async fn drop_snapshot_lists(&self, repos: Vec<String>) {
        let (history, lists) = (Arc::clone(&self.history), Arc::clone(&self.lists));
        let _ = tokio::task::spawn_blocking(move || {
            let mut count = lock(&lists);
            *count += 1;
            for repo in repos {
                let _ = history.delete_meta(&snapshot_list_key(&repo));
            }
        })
        .await;
    }

    /// Drop every cached snapshot list, and what is known of the last snapshots that were put in each
    /// repository: after the state or the history were replaced, a repository ID may now be another
    /// repository, and a history brought back holds those of its own day.
    pub async fn drop_all_snapshot_lists(&self) {
        let (history, lists) = (Arc::clone(&self.history), Arc::clone(&self.lists));
        let _ = tokio::task::spawn_blocking(move || {
            let mut count = lock(&lists);
            *count += 1;
            for key in [snapshot_list_key("").as_str(), shown::PUT, shown::PUT_CONFIG] {
                let _ = history.delete_meta_prefix(key);
            }
        })
        .await;
    }

    /// The repositories an operation may have changed the snapshots of: none for one that
    /// only reads; else its own and the others of its plan (a backup copies to replicas).
    fn changed_repos(&self, op: &Operation) -> Vec<String> {
        let changes = match op.kind.as_str() {
            BACKUP | FORGET | MAINTAIN | PIN | ADOPT => true,
            COMMAND => {
                let words: Vec<String> = lock(&op.params)
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                crate::console::check_command(&words).is_ok_and(|(_, writes)| writes)
            }
            _ => false,
        };
        if !changes {
            return Vec::new();
        }
        let config = self.store.config();
        let plan = op
            .plan
            .clone()
            .or_else(|| config.repo(&op.repo).map(|r| r.plan.clone()))
            .unwrap_or_default();
        let mut repos: Vec<String> = config
            .repos
            .iter()
            .filter(|r| !plan.is_empty() && r.plan == plan)
            .map(|r| r.id.clone())
            .collect();
        if !repos.contains(&op.repo) {
            repos.push(op.repo.clone());
        }
        repos
    }

    /// Let plans back up a folder of a storage: rclone downloads it into a copy in staging.
    pub fn set_sources(&self, rclone: Arc<Rclone>, staging: PathBuf) {
        let _ = self.sources.set((rclone, staging));
    }

    /// STAGING_DIR, where the local copies are; None when plans cannot back up a storage.
    pub fn staging(&self) -> Option<&std::path::Path> {
        self.sources.get().map(|(_, dir)| dir.as_path())
    }

    /// Remove the local copies no plan backs up into any more, and drop's (a plan deleted or changed).
    pub async fn tidy_copies(&self, drop: Option<&str>) {
        let Some(staging) = self.staging().map(std::path::Path::to_path_buf) else {
            return;
        };
        if !alive::answers_still(&staging.to_string_lossy(), alive::BRIEF).await {
            return;
        }
        let keep: Vec<String> = self
            .store
            .config()
            .plans
            .iter()
            .filter(|p| !p.source.is_empty())
            .map(|p| p.id.clone())
            .collect();
        let drop = drop.map(str::to_string);
        let removed = tokio::task::spawn_blocking(move || paths::tidy_staging(&staging, &keep, drop.as_deref()))
            .await
            .unwrap_or_default();
        for name in removed {
            self.logs.add(SOURCE_RCLONE, &format!("Removed the local copy of {name}"));
        }
    }

    /// Call on_done with each operation that ended (the notifications).
    pub fn set_on_done(&self, on_done: OnDone) {
        *lock(&self.on_done) = Some(on_done);
    }

    /// Call on_delayed when snapshots start to wait to be deleted (the notifications).
    pub fn set_on_delayed(&self, on_delayed: OnDelayed) {
        *lock(&self.on_delayed) = Some(on_delayed);
    }

    /// Say that count snapshots of a repository wait to be deleted until due; usual: by a retention at work, and not by
    /// a person, nor by one that would remove more than it keeps.
    pub fn delayed(&self, repo: &Repo, count: usize, due: i64, usual: bool) {
        if let Some(on_delayed) = lock(&self.on_delayed).as_ref() {
            on_delayed(&repo.name, count, due, usual);
        }
    }

    /// Set the delay of deletions from DELETE_DELAY_HOURS: the page cannot change it then.
    pub fn force_delete_delay(&self, hours: i64) {
        let _ = self.delay_forced.set(hours.clamp(0, MAX_DELAY_HOURS));
    }

    /// The delay set by DELETE_DELAY_HOURS, if any.
    pub fn delete_delay_forced(&self) -> Option<i64> {
        self.delay_forced.get().copied()
    }

    /// How long a deletion of snapshots waits, in hours (0: none).
    pub fn delete_delay(&self) -> i64 {
        self.delete_delay_forced()
            .unwrap_or_else(|| self.store.config().settings.delete_delay)
    }

    /// Tell which disks plugged in when needed are there.
    pub fn set_disks(&self, disks: Arc<crate::disks::Watch>) {
        let _ = self.disks.set(disks);
    }

    /// Look at each backup at the containers its plan was made for.
    pub fn set_containers(&self, containers: Arc<crate::containers::Containers>) {
        let _ = self.containers.set(containers);
    }

    /// The name of the storage of a repository when it is on a disk that is not plugged in.
    pub fn waits_for_disk(&self, repo_id: &str) -> Option<String> {
        let disks = self.disks.get()?;
        let config = self.store.config();
        let storage = config.repo(repo_id).and_then(|r| config.storage(&r.storage))?;
        (!disks.present(storage)).then(|| storage.name.clone())
    }

    /// Ends once what an operation works with was cut off in the middle, and did not come back: the disk of a
    /// repository, or a share.
    async fn cut_off(&self, op: &Operation, repo: &str) -> Gone {
        tokio::select! {
            name = self.pulled_out(op, repo) => Gone::Disk(name),
            folder = self.falls_silent(op, repo) => Gone::Share(folder),
        }
    }

    /// Ends once an operation has stood still for DISK_BACK beside a share that does not answer (alive.rs): with the
    /// folder on it, that of a repository or one whose files it reads or writes then (works_in). Until then the operation
    /// goes on, as what waits for such a share does once its server is back, and says what it waits for. One that goes
    /// forward all the same is at something else, or has read already what is there: it is left alone.
    async fn falls_silent(&self, op: &Operation, repo: &str) -> String {
        let place = self.store.config().repo(repo).map(|repo| repo.url.clone());
        let place = place.filter(|url| url.starts_with('/'));
        // Where it is, and since when.
        let (mut at, mut there) = (op.reached(), Instant::now());
        let mut quiet: Option<Quiet<'_>> = None;
        loop {
            tokio::time::sleep(DISK_LOOK).await;
            let silent = self.silent_in_use(op, place.as_ref()).await;
            let now = op.reached();
            if now != at {
                (at, there) = (now, Instant::now());
            }
            if let Some(one) = quiet.take_if(|one| silent.as_ref() != Some(&one.folder)) {
                // One that is not worked with any more may be as silent as before.
                if one.logged && op.works_with(place.as_ref()).contains(&one.folder) {
                    self.log(op, &format!("{} answers again", one.folder), SOURCE_QUICKREST);
                }
            }
            let Some(folder) = silent else { continue };
            let one = quiet.get_or_insert_with(|| Quiet::from_now(folder));
            let Some(stands) = one.since.max(there).elapsed().checked_sub(STANDS_STILL) else {
                one.told = None;
                continue;
            };
            let folder = one.folder.clone();
            if stands >= DISK_BACK {
                self.log(op, &format!("{folder} did not answer again"), SOURCE_QUICKREST);
                return folder;
            }
            if !one.logged {
                let minutes = DISK_BACK.as_secs() / 60;
                let text = format!("{folder} does not answer. It goes on if that is back within {minutes} minutes");
                self.log(op, &text, SOURCE_QUICKREST);
                one.logged = true;
            }
            if one.told.is_none() {
                let until = history::now() + DISK_BACK.saturating_sub(stands).as_secs_f64();
                let out = json!({"folder": folder, "until": until});
                lock(&op.state).extra.insert(SHARE_OUT.into(), out);
                one.told = Some(Told { op, name: folder });
            }
        }
    }

    /// The first folder of those that an operation works with now, on a share, that does not answer.
    async fn silent_in_use(&self, op: &Operation, place: Option<&String>) -> Option<String> {
        let mut folders = op.works_with(place);
        let disks = self.disks.get().cloned()?;
        let on_shares = move || {
            folders.retain(|folder| disks.told_by_path(folder));
            folders
        };
        let folders = tokio::task::spawn_blocking(on_shares).await.ok()?;
        alive::silent_still(&folders, alive::BRIEF).await.into_iter().next()
    }

    /// Ends once the disk of a repository that an operation works with was pulled out in the middle, and is not back
    /// within DISK_BACK: with the name of its storage. Never of one that is on no disk. Until then the operation goes
    /// on, and says what it waits for.
    async fn pulled_out(&self, op: &Operation, repo: &str) -> String {
        let config = self.store.config();
        let storage = config.repo(repo).and_then(|repo| config.storage(&repo.storage));
        let (Some(disks), Some(storage)) = (self.disks.get(), storage.filter(|storage| !storage.disk_uuid.is_empty())) else {
            return std::future::pending().await;
        };
        let name = &storage.name;
        // However this ends, also with the work that it is beside of.
        let _told = Told { op, name: name.clone() };
        let mut since: Option<Instant> = None;
        loop {
            tokio::time::sleep(DISK_LOOK).await;
            match (disks.out(storage) == Some(true), since) {
                (true, None) => {
                    since = Some(Instant::now());
                    let minutes = DISK_BACK.as_secs() / 60;
                    let text =
                        format!("{name}: its disk was unplugged. It goes on if the disk is back within {minutes} minutes");
                    self.log(op, &text, SOURCE_QUICKREST);
                    let until = history::now() + DISK_BACK.as_secs_f64();
                    let out = json!({"storage": name, "until": until});
                    lock(&op.state).extra.insert(DISK_OUT.into(), out);
                }
                (true, Some(since)) if since.elapsed() >= DISK_BACK => {
                    self.log(op, &format!("{name}: its disk did not come back"), SOURCE_QUICKREST);
                    return name.clone();
                }
                (false, Some(_)) => {
                    since = None;
                    self.log(op, &format!("{name}: its disk is back"), SOURCE_QUICKREST);
                    op.waits_no_more(name);
                }
                _ => {}
            }
        }
    }

    /// The operations under way that write to a storage, or read it: those of a repository that is there, and the
    /// backups of the plans with a copy there. Not one that waits for a time to come.
    pub fn at_work_on(&self, storage: &str) -> Vec<Arc<Operation>> {
        let config = self.store.config();
        let there = |op: &&Arc<Operation>| {
            let plan = op
                .plan
                .as_deref()
                .filter(|_| op.kind == BACKUP)
                .and_then(|id| config.plan(id));
            config.repo(&op.repo).is_some_and(|repo| repo.storage == storage)
                || plan.is_some_and(|plan| plan.replicas.iter().any(|copy| copy.storage == storage))
        };
        let active = lock(&self.active);
        active
            .values()
            .filter(there)
            .filter(|op| !op.waits_for_a_time())
            .cloned()
            .collect()
    }

    /// The name of the storage of a repository when its disk is plugged in but not mounted
    /// at the storage's folder (disks::Watch::not_mounted): nothing may be written there.
    pub async fn disk_not_mounted(&self, repo_id: &str) -> Option<String> {
        let disks = self.disks.get()?;
        let config = self.store.config();
        let storage = config.repo(repo_id).and_then(|r| config.storage(&r.storage))?;
        disks.not_mounted(storage).await.then(|| storage.name.clone())
    }

    /// The turns on a repository.
    pub fn turns(&self, repo_id: &str) -> Arc<Turns> {
        Arc::clone(lock(&self.turns).entry(repo_id.to_string()).or_default())
    }

    /// The lock of a repository, for a test to hold it as an operation does.
    #[cfg(test)]
    pub fn repo_lock(&self, repo_id: &str) -> Arc<RwLock<()>> {
        Arc::clone(&self.turns(repo_id).lock)
    }

    /// Follow a change of max_concurrent (for the operations queued from now on).
    pub fn resize(&self) {
        let size = self.store.config().settings.max_concurrent;
        let mut slots = lock(&self.slots);
        if slots.0 != size {
            *slots = (size, Arc::new(Semaphore::new(usize::try_from(size).unwrap_or(1))));
        }
    }

    /// An operation queued or running.
    pub fn active(&self, id: i64) -> Option<Arc<Operation>> {
        lock(&self.active).get(&id).cloned()
    }

    /// How many operations are queued or running.
    pub fn active_count(&self) -> usize {
        lock(&self.active).len()
    }

    /// Whether a restore is queued or runs.
    pub fn is_restoring(&self) -> bool {
        lock(&self.active).values().any(|op| op.kind == RESTORE)
    }

    /// Queue an operation; Duplicate when the same one (kind, plan or repository) is queued or running. One
    /// that waits for a time to come, as a backup for its next try, ends when somebody asks for it: this one
    /// begins now, with the plan and the storage as they are, where what was wrong may have been put right.
    pub async fn submit(
        self: &Arc<Self>,
        kind: &str,
        repo: &str,
        plan: Option<&str>,
        trigger: &str,
        params: Value,
    ) -> Result<Arc<Operation>, SubmitError> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(SubmitError::ShuttingDown);
        }
        if trigger == "manual" {
            let same = |op: &Operation| op.kind == kind && op.repo == repo && op.plan.as_deref() == plan;
            self.end_waiting(&same, "asked for again").await;
        }
        let _gate = self.gate.read().await;
        if self.held.load(Ordering::SeqCst) {
            return Err(SubmitError::Held);
        }
        // Its row is written between the look and the insert: one submission at a time.
        let _one = self.submitting.lock().await;
        // A backup is made beside one that has read the files (Stage).
        let same = lock(&self.active)
            .values()
            .find(|op| {
                let is_it = op.kind == kind && op.repo == repo && op.plan.as_deref() == plan;
                ![RESTORE, ARCHIVE].contains(&kind) && is_it && lock(&op.state).stage == Stage::Reads
            })
            .cloned();
        if let Some(op) = same
            && !op.written().await
        {
            return Err(SubmitError::Duplicate(op.public()));
        }
        let row = OpRow {
            kind: kind.to_string(),
            plan: plan.map(str::to_string),
            repo: Some(repo.to_string()),
            trigger: trigger.to_string(),
            status: QUEUED.to_string(),
            queued: history::now(),
            attempt: 1,
            ..OpRow::default()
        };
        let history = Arc::clone(&self.history);
        let added = row.clone();
        let id = tokio::task::spawn_blocking(move || history.add(&added))
            .await
            .map_err(|err| SubmitError::Storage(err.to_string()))?
            .map_err(|err| SubmitError::Storage(err.to_string()))?;
        let steps = self.steps.begin(id, self.is_detailed(repo, plan));
        steps.say(SOURCE_QUICKREST, Level::Step, &self.asked_words(id, kind, repo, trigger));
        let op = Arc::new(Operation {
            id,
            kind: kind.to_string(),
            repo: repo.to_string(),
            plan: plan.map(str::to_string),
            params: Mutex::new(params),
            state: Mutex::new(OpState {
                row,
                warned: false,
                holds_old: false,
                stage: Stage::Reads,
                places: Vec::new(),
                made_again: false,
                gone: None,
                folders: Vec::new(),
                progress: Map::new(),
                pace: pace::Pace::default(),
                phase: String::new(),
                extra: Map::new(),
                summary: Map::new(),
                made: None,
                containers: still::Containers::default(),
                log: VecDeque::new(),
            }),
            cancel: CancellationToken::new(),
            done: watch::channel(false).0,
            steps,
        });
        lock(&self.active).insert(id, Arc::clone(&op));
        let engine = Arc::clone(self);
        let running = Arc::clone(&op);
        tokio::spawn(async move { Box::pin(engine.run(running)).await });
        Ok(op)
    }

    /// Queue a backup of a plan for an operation that needs one first (a restore in place).
    ///
    /// Not an async fn: submit starts operations, and one of them calling submit back would
    /// make its future hold itself. The box ends that loop.
    fn submit_backup<'a>(self: &'a Arc<Self>, plan: &'a str) -> Submitted<'a> {
        Box::pin(self.submit(BACKUP, plan, Some(plan), FOR_RESTORE, json!({})))
    }

    /// Queue again a backup of a plan that gave way to a restore, by what it was started by; boxed as
    /// submit_backup is.
    fn submit_again<'a>(self: &'a Arc<Self>, plan: &'a str, trigger: &'a str) -> Submitted<'a> {
        self.submit_with(plan, trigger, Value::Null)
    }

    /// Queue a backup of a plan with some params, after another operation; boxed as submit_backup is.
    fn submit_with<'a>(self: &'a Arc<Self>, plan: &'a str, trigger: &'a str, params: Value) -> Submitted<'a> {
        Box::pin(self.submit(BACKUP, plan, Some(plan), trigger, params))
    }

    /// Queue the recovery key of a repository that a backup has just written; boxed as submit_backup is.
    fn submit_recovery<'a>(self: &'a Arc<Self>, repo: &'a str) -> Submitted<'a> {
        Box::pin(self.submit(RECOVERY, repo, None, "auto", Value::Null))
    }

    /// Stop new operations while the state is replaced, if none is queued or running (and
    /// none is being queued); None when one is, keys are being changed, or another hold is in force.
    pub async fn hold(self: &Arc<Self>) -> Option<Hold> {
        let _gate = self.gate.write().await;
        let keys = self.change_keys()?;
        if !lock(&self.active).is_empty() || self.held.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(Hold {
            engine: Arc::clone(self),
            _keys: keys,
        })
    }

    /// Keep the operations from starting for as long as what this gives lives, which is a moment: those that
    /// are asked for meanwhile wait. None when one of the plan, or on one of its repositories, is queued or
    /// runs, and while keys are being changed or the state is being replaced, which holds the keys too.
    pub async fn still(&self, plan: &str) -> Option<Still<'_>> {
        let gate = self.gate.write().await;
        let keys = self.change_keys()?;
        let config = self.store.config();
        let of_it = |op: &Arc<Operation>| {
            op.plan.as_deref() == Some(plan) || config.repo(&op.repo).is_some_and(|repo| repo.plan == plan)
        };
        if lock(&self.active).values().any(of_it) {
            return None;
        }
        Some(Still {
            _gate: gate,
            _keys: keys,
        })
    }

    /// Start a change of keys, which lasts as long as what this gives lives; None while
    /// another one is under way, or the state is being replaced.
    pub fn change_keys(&self) -> Option<OwnedMutexGuard<()>> {
        Arc::clone(&self.key_changes).try_lock_owned().ok()
    }

    /// End the operations of a plan that wait for a time to come, as a backup for its next try.
    pub async fn stop_waiting(&self, plan: &str, why: &str) {
        self.end_waiting(&|op| op.plan.as_deref() == Some(plan), why).await;
    }

    /// Have the backups of a plan that read none of its files yet give way to a restore in place: one that
    /// waits for its next try or for its turn, or for a server that does not answer, would hold the files for
    /// as long. What each was started by, for it to be made again after.
    async fn give_way(&self, plan: &str) -> Vec<String> {
        let reads_nothing = |op: &Operation| {
            let state = lock(&op.state);
            let opens = state.phase == "backup" && state.progress.is_empty();
            state.row.trigger != FOR_RESTORE && (state.row.status == QUEUED || opens)
        };
        let of_it = |op: &Operation| op.kind == BACKUP && op.plan.as_deref() == Some(plan) && reads_nothing(op);
        self.end_those(&of_it, "a restore of this plan waits, and it is made again after")
            .await
    }

    /// End those, among some, that wait for a time to come.
    async fn end_waiting(&self, of_them: &(dyn Fn(&Operation) -> bool + Sync), why: &str) {
        self.end_those(&|op| of_them(op) && op.waits_for_a_time(), why).await;
    }

    /// Make again at once the backups of some plans that wait for their next try, when the plan or its storage
    /// was changed: that may have put right what was wrong, and the try would go with what they were.
    pub async fn try_again_now(self: &Arc<Self>, plans: &[String]) {
        let waits = |plan: &String| {
            let active = lock(&self.active);
            let mut of_it = active
                .values()
                .filter(|op| op.kind == BACKUP && op.plan.as_ref() == Some(plan));
            of_it.any(|op| lock(&op.state).progress.contains_key("retry_at"))
        };
        for plan in plans.iter().filter(|plan| waits(plan)) {
            // One refused, by a stop for example, is told by what refuses it.
            let _ = self.submit(BACKUP, plan, Some(plan), "manual", Value::Null).await;
        }
    }

    /// End the backups that are at work where their plan does not back up any more, on a repository that is
    /// elsewhere now or on a copy that was taken away, and make them again as the plan is now. They would go on
    /// for days where nobody wants them, and end as a backup of the plan, that has none where it is.
    pub async fn follow_places(self: &Arc<Self>) {
        let config = self.store.config();
        let gone = |(id, url): &(String, String)| config.repo(id).is_none_or(|repo| repo.url != *url);
        let left = |op: &Operation| lock(&op.state).places.iter().any(gone);
        let of_them: Vec<Arc<Operation>> = lock(&self.active).values().filter(|op| left(op)).cloned().collect();
        self.end_those(&left, "the plan does not back up there any more").await;
        let plans = of_them.iter().filter_map(|op| op.plan.as_deref());
        for plan in plans.filter(|id| config.plan(id).is_some_and(|plan| plan.enabled)) {
            // One refused, by a stop for example, is told by what refuses it.
            let _ = self.submit(BACKUP, plan, Some(plan), "manual", Value::Null).await;
        }
    }

    /// End the operations of a plan that is no more, with these repositories: a first backup would go on
    /// writing for days. Not a restore, which somebody waits for.
    pub async fn end_of_plan(&self, plan: &str, repos: &[String]) {
        let of_it = |op: &Operation| op.plan.as_deref() == Some(plan) || repos.contains(&op.repo);
        self.end_those(&|op| op.kind != RESTORE && of_it(op), "the plan was deleted")
            .await;
    }

    /// End some operations, and wait for their end; their log says why. What each was started by.
    async fn end_those(&self, those: &(dyn Fn(&Operation) -> bool + Sync), why: &str) -> Vec<String> {
        let active: Vec<Arc<Operation>> = lock(&self.active).values().cloned().collect();
        let mut ended = Vec::new();
        for op in active.iter().filter(|op| those(op)) {
            self.log(op, &format!("Stopped: {why}"), SOURCE_QUICKREST);
            lock(&op.state).made_again = true;
            self.cancel(op.id).await;
            ended.push(op.row().trigger);
        }
        ended
    }

    /// Whether a hold is in force: the state is being replaced.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Cancel a queued or running operation and wait for its end; whether there was one.
    pub async fn cancel(&self, id: i64) -> bool {
        let Some(op) = self.active(id) else {
            return false;
        };
        op.cancel.cancel();
        op.finished().await;
        true
    }

    /// What an operation is, in words: the first line of its extended log.
    fn asked_words(&self, id: i64, kind: &str, repo: &str, trigger: &str) -> String {
        let config = self.store.config();
        let of = config.repo(repo).map_or_else(String::new, |one| {
            let storage = config.storage(&one.storage);
            let on = storage.map_or_else(String::new, |storage| format!(", on {}", storage.name));
            format!(" of {}{on}", one.name)
        });
        let words = |key: &str, of: &str| page_words(&format!("{key}.{of}"));
        format!("{} #{id}{of}. Started by: {}", words("kind", kind), words("trigger", trigger))
    }

    /// Cancel every operation and wait for them (restic is stopped and unlocks).
    pub async fn stop(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let all: Vec<Arc<Operation>> = lock(&self.active).values().cloned().collect();
        for op in &all {
            op.cancel.cancel();
        }
        for op in all {
            op.finished().await;
        }
        self.ran_here().await;
        let steps = Arc::clone(&self.steps);
        let _ = tokio::task::spawn_blocking(move || steps.settle()).await;
    }

    /// The queued and running operations, for the page of who: of each, whether it is a restore of their own.
    pub fn status(&self, who: &str) -> Vec<Value> {
        let active = lock(&self.active);
        let told = active.values().map(|op| {
            let mut told = op.public();
            told["yours"] = json!(op.is_restore_of(who));
            told
        });
        told.collect()
    }

    /// Add a line to an operation's log, to its extended one, and to the log buffer with its ID.
    fn log(&self, op: &Operation, text: &str, source: &str) {
        lock(&op.state).push_log(text, op.kind == COMMAND);
        op.steps.say(source, Level::of(text), text);
        self.logs.add(source, &format!("#{} {text}", op.id));
    }

    /// Whether each request of rclone is to be in the extended log of an operation: that is asked for in the plan that it is
    /// of, or whose repository it works on.
    fn is_detailed(&self, repo: &str, plan: Option<&str>) -> bool {
        let config = self.store.config();
        let of = plan.or_else(|| config.repo(repo).map(|repo| repo.plan.as_str()));
        of.and_then(|plan| config.plan(plan)).is_some_and(|plan| plan.log_requests)
    }

    /// Queue again each backup a stop interrupted, for plans with resume on, and each file that was being prepared
    /// for download; call once, at the start.
    ///
    /// What does not go on is given back, for who waits for it to be told: the restores, whose files are half
    /// there, and what was stopped too many times.
    pub async fn resume(self: &Arc<Self>) -> Vec<Record> {
        let history = Arc::clone(&self.history);
        let interrupted = tokio::task::spawn_blocking(move || history.take_interrupted())
            .await
            .unwrap_or_default();
        let config = self.store.config();
        // One that was told to stop says so itself. Of the others nothing is said but what they were at.
        let told = |old: &&Record| old.row.summary.as_ref().is_some_and(|summary| summary.get(STOPPED).is_some());
        for cut in interrupted.iter().filter(|old| !told(old)) {
            let words = "Cut in the middle: QuickRest, or this machine, stopped all at once. This is the start after that";
            self.steps.of(cut.id, false).say(SOURCE_QUICKREST, Level::Warning, words);
        }
        let (mut left, stopped): (Vec<Record>, _) = interrupted.into_iter().partition(|old| old.row.kind == RESTORE);
        for old in &left {
            self.logs.add(
                SOURCE_QUICKREST,
                &format!("#{} was a restore, stopped by a restart: it does not go on", old.id),
            );
        }
        let (files, stopped): (Vec<Record>, Vec<Record>) = stopped.into_iter().partition(|old| old.row.kind == ARCHIVE);
        for old in stopped.into_iter().filter(|old| old.row.kind == BACKUP) {
            let Some(plan) = old.row.plan.as_deref().and_then(|id| config.plan(id)) else {
                continue;
            };
            if !plan.resume {
                continue;
            }
            let told = |key: &str| old.row.summary.as_ref().and_then(|summary| summary.get(key));
            let number = |key: &str| told(key).and_then(Value::as_u64).unwrap_or(0);
            let resumes = number("resumes") + 1;
            // On a machine that is turned off each evening the first one goes on for many days: it does not
            // bring the machine down.
            let cuts = if told(STOPPED).is_some() { 0 } else { number(CUTS) + 1 };
            if cuts > MAX_RESUMES {
                self.logs.add(
                    SOURCE_QUICKREST,
                    &format!("#{} interrupted {cuts} times in a row: not queued again", old.id),
                );
                left.push(old);
                continue;
            }
            let mut params = json!({"resumes": resumes, CUTS: cuts, "resumed_from": old.id});
            if let Some(estimate) = old.progress.as_ref().and_then(estimate_of_progress) {
                params["estimate"] = Value::Object(estimate);
            }
            match self.submit(BACKUP, &plan.id, Some(&plan.id), RESUME, params).await {
                Ok(op) => self
                    .logs
                    .add(SOURCE_QUICKREST, &format!("#{} queued again as #{}", old.id, op.id)),
                // Two of a plan, one beside the copies of the other.
                Err(SubmitError::Duplicate(one)) => self.logs.add(
                    SOURCE_QUICKREST,
                    &format!("#{} is not queued again: #{} does the same", old.id, one["id"]),
                ),
                Err(err) => self
                    .logs
                    .add(SOURCE_QUICKREST, &format!("#{} cannot be queued again: {err:?}", old.id)),
            }
        }
        for old in files {
            if self.prepare_again(&old).await {
                left.push(old);
            }
        }
        left
    }

    /// Run an operation to its end, saving its progress every PROGRESS_SAVE, and record it.
    async fn run(self: Arc<Self>, op: Arc<Operation>) {
        let work = async {
            self.wait_delay(&op).await?;
            if let Some(name) = self.waits_for_disk(&op.repo) {
                return Err(OpError::failed("disk_absent", &name));
            }
            if let Some(name) = self.disk_not_mounted(&op.repo).await {
                return Err(OpError::failed("disk_not_mounted", &name));
            }
            self.wake_repo(&op, &op.repo).await;
            self.join_twins(&op).await?;
            match op.kind.as_str() {
                BACKUP => self.backup(&op).await,
                FORGET => self.forget_op(&op).await,
                PRUNE => self.prune(&op).await,
                CHECK => self.check(&op).await,
                RESTORE => self.restore(&op).await,
                ARCHIVE => self.archive(&op).await,
                UNLOCK => self.unlock(&op).await,
                STATS => self.stats(&op).await,
                KEY => self.key(&op).await,
                RECOVERY => self.recovery(&op).await,
                VERIFY => self.verify(&op).await,
                COMMAND => self.command(&op).await,
                PIN => self.pin(&op).await,
                ADOPT => self.adopt(&op).await,
                MAINTAIN => self.maintain(&op).await,
                #[cfg(test)]
                tests::BREAKS => panic!("a fault of its own"),
                other => Err(OpError::failed("internal_error", &format!("unknown kind {other}"))),
            }
        };
        // Each program that it starts is said in its extended log.
        let work = steps::of(op.steps.clone(), work);
        // A fault of QuickRest's own ends this operation as a failure, recorded and told. Left to
        // end the task alone, the operation would stay among those that run, and every later
        // backup of the plan would be skipped as already running, without a word.
        let work = std::panic::AssertUnwindSafe(work).catch_unwind();
        let work =
            work.map(|ended| ended.unwrap_or_else(|fault| Err(OpError::failed("internal_error", &fault_text(&*fault)))));
        tokio::pin!(work);
        let mut save = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_SAVE, PROGRESS_SAVE);
        let mut out = std::pin::pin!(self.cut_off(&op, &op.repo));
        let mut waits = true;
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                _ = save.tick() => self.save_progress(&op).await,
                // Ended as when somebody asks for it: what a hook stopped is started again. When somebody did
                // already, that is why it ends.
                gone = &mut out, if waits => {
                    waits = false;
                    if !op.cancel.is_cancelled() {
                        lock(&op.state).gone = Some(gone);
                        op.cancel.cancel();
                    }
                }
            }
        };
        let result = result.map_err(|err| op.ended_by(err));
        let result = match result {
            Err(err) => Err(self.explained(&op, &op.repo, err).await),
            done => done,
        };
        let stopped = result == Err(OpError::Cancelled) && self.closing.load(Ordering::SeqCst);
        // One stopped with the core is not told as a failure: it goes on at the next start. Nor is one that
        // gave way to another operation, or to the plan as it was changed. If nothing follows, its health
        // check warns by itself that nothing came.
        let made_again = lock(&op.state).made_again && result == Err(OpError::Cancelled);
        if op.kind == BACKUP && !stopped && !made_again {
            self.ping_end(&op, &result).await;
        }
        if stopped {
            // Stopped with the core: left queued or running in history.db, with its progress,
            // so the next start sees it interrupted (and resume() may queue it again).
            self.log(&op, "Interrupted by a stop of quickrest", SOURCE_QUICKREST);
            op.summary(|s| {
                s.insert(STOPPED.into(), json!(true));
            });
            // It may have changed them before it was stopped (a backup in its replicas).
            let changed = self.changed_repos(&op);
            if !changed.is_empty() {
                self.drop_snapshot_lists(changed).await;
            }
            *lock(&op.params) = Value::Null;
            op.steps.end(SOURCE_QUICKREST);
            self.record_interrupted(&op).await;
            lock(&self.active).remove(&op.id);
            op.done.send_replace(true);
            return;
        }
        // A service that is down is what one has to know first of all: the operation ends with that, unless it failed
        // for a reason of its own, and then has it beside.
        let result = if let Some(down) = self.who_is_down(&op).await {
            op.summary(|s| {
                s.insert(CONTAINERS_DOWN.into(), json!(down));
            });
            match result {
                Ok(()) => {
                    let mut state = lock(&op.state);
                    (state.row.error_code, state.row.error) = (None, None);
                    drop(state);
                    op.warn(CONTAINERS_DOWN, &down);
                    Ok(())
                }
                Err(OpError::Cancelled) => Err(OpError::failed(CONTAINERS_DOWN, &down)),
                failed @ Err(OpError::Failed { .. }) => failed,
            }
        } else {
            result
        };
        {
            let mut state = lock(&op.state);
            match &result {
                Ok(()) => state.row.status = if state.warned { WARNING } else { SUCCESS }.to_string(),
                Err(OpError::Cancelled) => {
                    state.row.status = CANCELLED.to_string();
                    state.row.error_code = Some("cancelled".into());
                    state.row.error = Some("cancelled".into());
                }
                Err(err) => {
                    state.row.status = FAILED.to_string();
                    state.row.error_code = Some(err.code().to_string());
                    state.row.error = Some(err.text().to_string());
                }
            }
            state.row.ended = Some(history::now());
            state.progress = Map::new();
            state.phase.clear();
            state.extra = Map::new();
        }
        match &result {
            Err(OpError::Cancelled) => self.log(&op, "Cancelled", SOURCE_QUICKREST),
            Err(err) => self.log(
                &op,
                &format!("Failed{}: {}", errors::mark(err.code()), err.text()),
                SOURCE_QUICKREST,
            ),
            Ok(()) => {}
        }
        op.tell_end();
        let changed = self.changed_repos(&op);
        *lock(&op.params) = Value::Null;
        if !changed.is_empty() {
            self.drop_snapshot_lists(changed).await;
        }
        // First written, then no longer under way: whoever does not find it among those that run
        // finds in the history how it ended, and a stop waits for it to be there.
        self.record(&op).await;
        lock(&self.active).remove(&op.id);
        if op.kind == BACKUP && result.is_ok() {
            self.try_recovery_keys(&op).await;
            self.follow_first(&op).await;
        }
        if let Some(on_done) = lock(&self.on_done).as_ref() {
            on_done(&op);
        }
        op.done.send_replace(true);
    }

    /// Wait the random delay of a scheduled run (params "delay", in seconds), still queued;
    /// the page sees when it starts. A cancel stops the wait.
    async fn wait_delay(&self, op: &Operation) -> Result<(), OpError> {
        let delay = lock(&op.params).get("delay").and_then(Value::as_u64).unwrap_or(0);
        if delay == 0 {
            return Ok(());
        }
        #[allow(clippy::cast_precision_loss)]
        let starts = history::now() + delay as f64;
        lock(&op.state).extra.insert("starts_at".into(), json!(starts));
        self.log(op, &format!("Starts in {delay} s (random delay)"), SOURCE_QUICKREST);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(delay)) => {}
            () = op.cancel.cancelled() => return Err(OpError::Cancelled),
        }
        lock(&op.state).extra.remove("starts_at");
        Ok(())
    }

    /// Save an operation in history.db; a failure is logged, never raised.
    async fn record(&self, op: &Operation) {
        let history = Arc::clone(&self.history);
        let (row, log) = {
            let state = lock(&op.state);
            (state.full_row(), state.log.iter().cloned().collect::<Vec<_>>())
        };
        let id = op.id;
        let saved = tokio::task::spawn_blocking(move || history.update(id, &row, Some(&log))).await;
        if !matches!(saved, Ok(Ok(()))) {
            self.logs.add(SOURCE_QUICKREST, &format!("#{id} cannot record the operation"));
        }
    }

    /// Save an operation a stop interrupted as it is, with its log and progress; a failure is logged, never raised.
    async fn record_interrupted(&self, op: &Operation) {
        let history = Arc::clone(&self.history);
        let (row, log, progress) = {
            let state = lock(&op.state);
            (
                state.full_row(),
                state.log.iter().cloned().collect::<Vec<_>>(),
                Value::Object(state.full_progress()),
            )
        };
        let id = op.id;
        let saved = tokio::task::spawn_blocking(move || {
            history.update(id, &row, Some(&log))?;
            history.save_progress(id, &row, &progress)
        })
        .await;
        if !matches!(saved, Ok(Ok(()))) {
            self.logs.add(SOURCE_QUICKREST, &format!("#{id} cannot record the operation"));
        }
    }

    /// Save the row and progress of a running operation; a failure is logged, never raised.
    async fn save_progress(&self, op: &Operation) {
        let (row, progress) = {
            let state = lock(&op.state);
            if state.row.status != RUNNING {
                return;
            }
            (state.full_row(), Value::Object(state.full_progress()))
        };
        let history = Arc::clone(&self.history);
        let id = op.id;
        let saved = tokio::task::spawn_blocking(move || history.save_progress(id, &row, &progress)).await;
        if !matches!(saved, Ok(Ok(()))) {
            self.logs.add(SOURCE_QUICKREST, &format!("#{id} cannot save the progress"));
        }
    }

    /// Mark an operation as running (once per attempt).
    fn start(&self, op: &Operation) {
        let attempt = {
            let mut state = lock(&op.state);
            if state.row.status == RUNNING {
                return;
            }
            state.row.status = RUNNING.to_string();
            state.row.started.get_or_insert_with(history::now);
            state.row.attempt
        };
        let suffix = if attempt > 1 {
            format!(" (attempt {attempt})")
        } else {
            String::new()
        };
        self.log(op, &format!("Started {}{suffix}", op.kind), SOURCE_QUICKREST);
    }

    /// The places of a heavy operation on these storages: one of each storage's, then one of the node's; none for the others.
    async fn slot(&self, kind: &str, storages: &[&str], cancel: &CancellationToken) -> OpResult<Vec<OwnedSemaphorePermit>> {
        if !HEAVY.contains(&kind) {
            return Ok(Vec::new());
        }
        let mut ids: Vec<&str> = storages.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut semaphores: Vec<Arc<Semaphore>> = ids.iter().map(|id| self.storage_semaphore(id)).collect();
        semaphores.push(Arc::clone(&lock(&self.slots).1));
        let mut permits = Vec::new();
        for semaphore in semaphores {
            if let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() {
                permits.push(permit);
                continue;
            }
            let words = "Waiting for its turn: as many are at work, on the storage or in all, as the settings let";
            steps::say(SOURCE_QUICKREST, Level::Step, words);
            tokio::select! {
                permit = semaphore.acquire_owned() => permits.extend(permit.ok()),
                () = cancel.cancelled() => return Err(OpError::Cancelled),
            }
        }
        Ok(permits)
    }

    /// The places of a heavy operation if all are free now, without waiting; none for the others.
    fn try_slot(&self, kind: &str, storages: &[&str]) -> Option<Vec<OwnedSemaphorePermit>> {
        if !HEAVY.contains(&kind) {
            return Some(Vec::new());
        }
        let mut ids: Vec<&str> = storages.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut semaphores: Vec<Arc<Semaphore>> = ids.iter().map(|id| self.storage_semaphore(id)).collect();
        semaphores.push(Arc::clone(&lock(&self.slots).1));
        // All or none: a place taken is given back when another is not free.
        semaphores
            .into_iter()
            .map(|semaphore| semaphore.try_acquire_owned().ok())
            .collect()
    }

    /// The locks of these repositories shared if all can be now, without waiting (never ahead of one that waits to hold it alone).
    fn try_shared(&self, repos: &[&str]) -> Option<Vec<Shared>> {
        let mut ids: Vec<&str> = repos.to_vec();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().map(|id| self.turns(id).try_share()).collect()
    }

    /// The places of a heavy operation and its repositories shared, both or neither: a place is
    /// never held while a repository is waited for, nor a repository while a place is. What is
    /// free is taken, what is not is waited for with nothing held, then the other is asked for
    /// again; whoever holds either always has both, so nothing here can wait in a circle.
    async fn slot_and_shared(
        &self,
        kind: &str,
        storages: &[&str],
        repos: &[&str],
        cancel: &CancellationToken,
    ) -> OpResult<(Vec<OwnedSemaphorePermit>, Vec<Shared>)> {
        loop {
            let permits = self.slot(kind, storages, cancel).await?;
            if let Some(guards) = self.try_shared(repos) {
                return Ok((permits, guards));
            }
            drop(permits);
            let guards = self.shared(repos, cancel).await?;
            if let Some(permits) = self.try_slot(kind, storages) {
                return Ok((permits, guards));
            }
        }
    }

    /// The places of a heavy operation and its repository held alone, both or neither: see slot_and_shared.
    async fn slot_and_exclusive(
        &self,
        op: &Operation,
        kind: &str,
        storages: &[&str],
        repo: &str,
    ) -> OpResult<(Vec<OwnedSemaphorePermit>, Exclusive)> {
        loop {
            let permits = self.slot(kind, storages, &op.cancel).await?;
            if let Some(guard) = self.turns(repo).try_alone(op.id) {
                return Ok((permits, guard));
            }
            drop(permits);
            let guard = self.exclusive(op, repo).await?;
            if let Some(permits) = self.try_slot(kind, storages) {
                return Ok((permits, guard));
            }
        }
    }

    /// How a path really is (Watch::real).
    fn real(disks: Option<&crate::disks::Watch>, path: &str) -> PathBuf {
        disks.map_or_else(
            || paths::realpath(std::path::Path::new(path)),
            |disks| PathBuf::from(disks.real(path)),
        )
    }

    /// What says every place where a path of this machine, as it really is, is seen (Watch::seen).
    fn seen(disks: Option<&crate::disks::Watch>) -> Box<dyn Fn(PathBuf) -> Vec<PathBuf>> {
        match disks {
            Some(disks) => Box::new(disks.seen()),
            None => Box::new(|path| vec![path]),
        }
    }

    /// What no restore goes over, as it really is and wherever it is seen: the folders of all the repositories of
    /// this machine (held::repositories), and the files of QuickRest's own state, which it has open (OWN).
    pub async fn in_use(&self) -> OpResult<Vec<String>> {
        let (config, disks, own) = (self.store.config(), self.disks.get().cloned(), self.store.dir());
        let downloads = self.archives().map(|all| all.folder().to_path_buf());
        let look = move || {
            let (seen, real) = (Self::seen(disks.as_deref()), |path: &str| Self::real(disks.as_deref(), path));
            let mut found = crate::held::repositories(&config, &real, &seen);
            let own = seen(real(&own.to_string_lossy()));
            let state = own.iter().flat_map(|folder| OWN.iter().map(|name| folder.join(name)));
            let downloads = downloads.map(|folder| seen(real(&folder.to_string_lossy())));
            let more = state.chain(downloads.into_iter().flatten());
            found.extend(more.map(|path| path.to_string_lossy().into_owned()));
            found
        };
        let looked = tokio::task::spawn_blocking(look).await;
        looked.map_err(|err| OpError::failed("internal_error", &err.to_string()))
    }

    /// Where a backup of a plan meets the files prepared for download: what they hold is in the backups already.
    async fn downloads_in(&self, files: crate::held::Files) -> Vec<String> {
        let Some(folder) = self.archives().map(|all| all.folder().to_path_buf()) else {
            return Vec::new();
        };
        let disks = self.disks.get().cloned();
        let look = move || {
            let real = |path: &str| Self::real(disks.as_deref(), path);
            let places = Self::seen(disks.as_deref())(real(&folder.to_string_lossy()));
            let met = places.iter().flat_map(|place| crate::held::met(&files, place, &real));
            met.collect()
        };
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// Delete the files prepared for download whose time is over at now, and those of repositories that are
    /// not there any more.
    pub async fn expire_archives(&self, now: f64) {
        let Some(archives) = self.archives().cloned() else { return };
        // On a share whose server is off they go once it is back.
        if !alive::answers_still(&archives.folder().to_string_lossy(), alive::BRIEF).await {
            return;
        }
        // Of a configuration that cannot be read nobody knows the plans, nor how long they are kept.
        let (config, unread) = (self.store.config(), self.store.broken().is_some());
        let hours = if unread {
            crate::archives::HOURS_MAX
        } else {
            config.settings.archive_hours
        };
        let expire = move || archives.expire(now, hours, |repo| unread || config.repo(repo).is_some());
        for (one, deleted) in tokio::task::spawn_blocking(expire).await.unwrap_or_default() {
            let path = crate::text::one_line(&one.path);
            let said = match deleted {
                Ok(()) => format!("The file prepared for download of {path} is deleted: its time was over"),
                Err(err) => format!("ERROR: the file prepared for download of {path} cannot be deleted: {err}"),
            };
            self.logs.add(SOURCE_QUICKREST, &said);
        }
    }

    /// Where a backup of a plan meets what the system makes up, as /proc in the folder of a whole machine
    /// (ground::made_up): no file of it is on a disk, and to read all of it takes for ever.
    pub async fn made_up_in(&self, files: crate::held::Files) -> Vec<MadeUp> {
        let Some(disks) = self.disks.get().cloned() else {
            return Vec::new();
        };
        let look = move || {
            let real = |path: &str| Self::real(Some(&disks), path);
            let left_out = crate::held::left_out(&files);
            let mut found = BTreeSet::new();
            for folder in &files.folders {
                let alone = crate::held::Files {
                    folders: vec![folder.clone()],
                    ..crate::held::Files::default()
                };
                for place in disks.made_up(&real(folder)) {
                    let met = crate::held::met(&alone, Path::new(&place.path), &real);
                    let met = met.into_iter().filter(|path| !left_out(path));
                    // The first ones are named: those of the machine come before those of its containers.
                    let depth = |path: &str| path.matches('/').count();
                    found.extend(met.map(|path| (depth(&path), MadeUp { path, ..place.clone() })));
                }
            }
            found.into_iter().map(|(_, place)| place).collect()
        };
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// The shares that are mounted in the folders of a plan, where a backup meets them: not one that the plan leaves
    /// out. Whether they answer is another matter (alive.rs).
    pub async fn shares_in(&self, files: crate::held::Files) -> Vec<String> {
        let Some(disks) = self.disks.get().cloned() else {
            return Vec::new();
        };
        let look = move || {
            let real = |path: &str| Self::real(Some(&disks), path);
            let left_out = crate::held::left_out(&files);
            let shares = disks.shares();
            let met = shares.iter().flat_map(|share| crate::held::met(&files, share, &real));
            let inside = met.filter(|path| !files.folders.contains(path) && !left_out(path));
            inside.collect::<BTreeSet<_>>().into_iter().collect()
        };
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// The repositories of this machine among the files of a plan (held::Places).
    pub async fn repositories_in(&self, files: crate::held::Files) -> Vec<crate::held::Held> {
        let (config, disks) = (self.store.config(), self.disks.get().cloned());
        let look = move || {
            let real = |path: &str| Self::real(disks.as_deref(), path);
            crate::held::Places::look(&config, &real, &*Self::seen(disks.as_deref())).among(&files)
        };
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// The semaphore of a storage, made again when its max_concurrent changed (for the operations from now on).
    fn storage_semaphore(&self, storage_id: &str) -> Arc<Semaphore> {
        let size = self.store.config().storage(storage_id).map_or(1, |s| s.max_concurrent);
        let mut slots = lock(&self.storage_slots);
        let entry = slots
            .entry(storage_id.to_string())
            .or_insert_with(|| (size, Arc::new(Semaphore::new(usize::try_from(size).unwrap_or(1)))));
        if entry.0 != size {
            *entry = (size, Arc::new(Semaphore::new(usize::try_from(size).unwrap_or(1))));
        }
        Arc::clone(&entry.1)
    }

    /// Share the locks of these repositories, taken in the order of their IDs.
    async fn shared(&self, repos: &[&str], cancel: &CancellationToken) -> OpResult<Vec<Shared>> {
        let mut ids: Vec<&str> = repos.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut guards = Vec::new();
        for id in ids {
            let turns = self.turns(id);
            tokio::select! {
                guard = turns.share() => guards.push(guard),
                () = cancel.cancelled() => return Err(OpError::Cancelled),
            }
        }
        Ok(guards)
    }

    /// Share a repository for an operation that somebody waits for: before those that wait to have it alone
    /// (turns.rs). While one has it, for hours perhaps when it is a prune, this one says which.
    async fn shared_first(&self, op: &Operation, repo: &str) -> OpResult<Shared> {
        let turns = self.turns(repo);
        self.turn_of(op, &turns, turns.share_first()).await
    }

    /// The same for one that only reads, which a check lets in beside it: its restic is to read as target says then.
    async fn reads_first(&self, op: &Operation, repo: &str, target: &mut Target) -> OpResult<Shared> {
        let turns = self.turns(repo);
        let shared = self.turn_of(op, &turns, turns.read_first()).await?;
        target.unlocked = shared.is_beside();
        Ok(shared)
    }

    /// Wait for a turn that comes first, and say which operation it waits for.
    async fn turn_of(&self, op: &Operation, turns: &Turns, turn: impl Future<Output = Shared>) -> OpResult<Shared> {
        let mut turn = std::pin::pin!(turn);
        let phase = lock(&op.state).phase.clone();
        let mut told = false;
        loop {
            tokio::select! {
                shared = &mut turn => {
                    op.phase(&phase);
                    return Ok(shared.that_lasts());
                }
                () = op.cancel.cancelled() => return Err(OpError::Cancelled),
                () = tokio::time::sleep(TOLD_AFTER), if !told => {}
            }
            told = true;
            if let Some(other) = turns.holder().and_then(|id| self.active(id)) {
                op.phase("waits_repository");
                let text = format!(
                    "Waiting for operation {} ({}) to end: it has the repository alone. To go on now, stop it in Activity",
                    other.id, other.kind
                );
                self.log(op, &text, SOURCE_QUICKREST);
            }
        }
    }

    /// Have a repository alone. While a download straight from the page keeps it from that the operation says so:
    /// a download is not among the operations, where one would look for what this one waits for.
    async fn exclusive(&self, op: &Operation, repo: &str) -> OpResult<Exclusive> {
        let turns = self.turns(repo);
        let mut turn = std::pin::pin!(turns.alone(op.id));
        let phase = lock(&op.state).phase.clone();
        let mut told = false;
        loop {
            tokio::select! {
                guard = &mut turn => {
                    op.phase(&phase);
                    return Ok(guard);
                }
                () = op.cancel.cancelled() => return Err(OpError::Cancelled),
                () = tokio::time::sleep(TOLD_AFTER) => {}
            }
            let downloaded = turns.is_downloaded();
            op.phase(if downloaded { "waits_download" } else { &phase });
            if downloaded && !told {
                told = true;
                self.log(op, "Waiting for a download from this repository to end", SOURCE_QUICKREST);
            }
        }
    }

    /// Share the lock of a plan's files (a backup reads them).
    async fn files_shared(&self, plan: &str, cancel: &CancellationToken) -> OpResult<FilesShared> {
        let lock = Arc::clone(lock(&self.files).entry(plan.to_string()).or_default());
        tokio::select! {
            guard = lock.read_owned() => Ok(guard),
            () = cancel.cancelled() => Err(OpError::Cancelled),
        }
    }

    /// Hold the lock of a plan's files alone (a restore in place writes them).
    async fn files_alone(&self, plan: &str, cancel: &CancellationToken) -> OpResult<FilesAlone> {
        let lock = Arc::clone(lock(&self.files).entry(plan.to_string()).or_default());
        tokio::select! {
            guard = lock.write_owned() => Ok(guard),
            () = cancel.cancelled() => Err(OpError::Cancelled),
        }
    }

    /// Why nothing may be removed from a repository here: snapshots_protected
    /// (PROTECT_SNAPSHOTS), storage_append_only (its storage refuses deletions); None when
    /// its snapshots may be forgotten and its packs pruned.
    pub fn keeps_all(&self, repo: &Repo) -> Option<&'static str> {
        if self.protect_snapshots {
            return Some("snapshots_protected");
        }
        let config = self.store.config();
        config
            .storage(&repo.storage)
            .is_some_and(|s| s.append_only)
            .then_some("storage_append_only")
    }

    /// A repository and how to reach it now; a failure when it is gone, local outside REPO_ROOTS, or in a folder
    /// that does not answer. Its key may change until the repository is held: see with_key_now.
    async fn repo(&self, op: &Operation, id: &str) -> OpResult<(Repo, Target)> {
        let found = self.repo_known(id)?;
        self.look_at_place(op, &found.0.url).await?;
        Ok(found)
    }

    /// The same, of what the configuration says alone: nothing is looked at.
    fn repo_known(&self, id: &str) -> OpResult<(Repo, Target)> {
        let (config, vault) = self.store.config_and_vault();
        let repo = config.repo(id).cloned().ok_or_else(|| OpError::failed("repo_unknown", ""))?;
        let target = self.store.target(&repo, Some(&vault))?;
        Ok((repo, target))
    }

    /// See that a repository of this machine answers and is inside REPO_ROOTS, its links followed; any other passes.
    async fn look_at_place(&self, op: &Operation, url: &str) -> OpResult<()> {
        if !url.starts_with('/') {
            return Ok(());
        }
        let (url, roots) = (url.to_string(), self.store.roots.repo.clone());
        self.reach(op, std::slice::from_ref(&url), &roots).await?;
        let checked = tokio::task::spawn_blocking(move || paths::check_local_repo(&url, &roots)).await;
        checked.map_err(|err| OpError::failed("internal_error", &err.to_string()))??;
        Ok(())
    }

    /// Go on only when some folders of this machine answer (alive.rs): the failure tells those that do not, on a share
    /// whose server is off. Those outside roots are not looked at: who looks refuses them by their path. A cancel is not
    /// held up by it.
    async fn reach(&self, op: &Operation, folders: &[String], roots: &[String]) -> OpResult<()> {
        let folders = folders.iter().filter(|folder| config::within(folder, roots));
        let folders: Vec<String> = folders.cloned().collect();
        let silent = tokio::select! {
            silent = alive::silent(&folders, alive::PATIENT) => silent,
            () = op.cancel.cancelled() => return Err(OpError::Cancelled),
        };
        if silent.is_empty() {
            return Ok(());
        }
        Err(OpError::Failed {
            code: alive::SILENT.into(),
            text: alive::words(&silent),
            retry: true,
        })
    }

    /// The target of a repository just taken (shared or alone) with the key it has now: a key
    /// change may have come while it was waited for, and none can until it is let go. One no
    /// longer in the configuration keeps the key it had: none changes it there.
    fn with_key_now(&self, target: &Target, repo: &str) -> Target {
        let mut target = target.clone();
        if let Some(key) = self.store.key_now(repo) {
            target.password = key;
        }
        target
    }

    /// What takes the lines of restic to the log of an operation, with the reason where its own lock stays.
    fn heard<'a>(&'a self, op: &'a Operation) -> impl FnMut(&str) + 'a {
        |text| {
            self.log(op, text, SOURCE_RESTIC);
            if text.starts_with(LOCK_LEFT) {
                self.log(op, WHY_LOCK_LEFT, SOURCE_QUICKREST);
            }
        }
    }

    /// Run restic for an operation, its text into the log; the exit code (0 or 3).
    async fn restic(
        &self,
        op: &Operation,
        target: &Target,
        args: &[String],
        on_json: Option<crate::restic::OnJson<'_>>,
        source: Option<&Target>,
    ) -> OpResult<i32> {
        self.restic_in(op, None, target, args, on_json, source).await
    }

    /// restic, run in folder dir when given (a backup of a local copy, as "."). How far one is that writes no JSON is told
    /// from its words.
    async fn restic_in(
        &self,
        op: &Operation,
        dir: Option<&std::path::Path>,
        target: &Target,
        args: &[String],
        mut on_json: Option<crate::restic::OnJson<'_>>,
        source: Option<&Target>,
    ) -> OpResult<i32> {
        let mut on_text = self.heard(op);
        // The data is what a check reads last, when it reads some. The others have more steps than one can tell.
        let (checks, reads) = (
            args.iter().any(|arg| arg == "check"),
            args.iter().any(|arg| arg.starts_with("--read-data")),
        );
        let last = |what: &Value| checks && (what == "packs" || !reads);
        let mut on_count = |count: &Value| op.counts(count, last(&count["what"]));
        let on_json = match on_json.as_mut() {
            Some(call) => &mut **call as crate::restic::OnJson<'_>,
            None => &mut on_count,
        };
        let outcome = match dir {
            Some(dir) => {
                self.restic
                    .run_in(dir, target, args, Some(on_json), Some(&mut on_text), &op.cancel)
                    .await?
            }
            None => {
                self.restic
                    .run(target, args, Some(on_json), Some(&mut on_text), source, false, &op.cancel)
                    .await?
            }
        };
        ended(&outcome)
    }

    /// Run restic with binds (snapshots over the folders) for op; its exit code (an error past
    /// the codes of a finished backup, as restic_in).
    async fn restic_bound(
        &self,
        op: &Operation,
        target: &Target,
        args: &[String],
        on_json: crate::restic::OnJson<'_>,
        binds: &crate::fssnap::Binds,
    ) -> OpResult<i32> {
        let mut on_text = self.heard(op);
        let outcome = self
            .restic
            .run_bound(target, args, Some(on_json), Some(&mut on_text), binds, &op.cancel)
            .await?;
        ended(&outcome)
    }

    /// Record that an operation reached a repository (or could not); never fails.
    async fn tested(&self, repo: &Repo, ok: bool, code: &str) {
        let store = Arc::clone(&self.store);
        let (id, code) = (repo.id.clone(), code.to_string());
        let _ = tokio::task::spawn_blocking(move || store.record_test("repo", &id, ok, &code, &Value::Null, None)).await;
    }
}

// ---------------------------
//   look
// ---------------------------
/// Look at the disk, away from the threads that others wait for. A cancel is not held up by it.
async fn look<T: Send + 'static>(cancel: &CancellationToken, work: impl FnOnce() -> T + Send + 'static) -> OpResult<T> {
    tokio::select! {
        seen = tokio::task::spawn_blocking(work) => seen.map_err(|err| OpError::failed("internal_error", &err.to_string())),
        () = cancel.cancelled() => Err(OpError::Cancelled),
    }
}

// ---------------------------
//   ended
// ---------------------------
/// The exit code of a run of restic that did its work (0, or 3 when not of everything), or its failure.
fn ended(outcome: &Outcome) -> OpResult<i32> {
    match outcome.exit_code {
        code @ (EXIT_OK | EXIT_INCOMPLETE) => Ok(code),
        code => Err(OpError::Failed {
            code: outcome.code("restic_failed"),
            text: outcome.error_text(),
            retry: code != EXIT_NO_REPO && code != EXIT_WRONG_PASSWORD,
        }),
    }
}

// ---------------------------
//   FileErrors
// ---------------------------
/// The files and the folders that restic could not read, or restore, in an operation: the first ones
/// are named in its log, and all are counted.
#[derive(Debug, Default)]
struct FileErrors {
    /// How many.
    count: u64,
    /// The first one, in words.
    first: String,
    /// Those that were read well and stored again (FileError::stored_again), which are not errors.
    again: u64,
}

// ---------------------------
//   FileErrors impl
// ---------------------------
impl FileErrors {
    /// Add the one that an object of restic's tells of, that it could not verb ("read").
    fn add(&mut self, engine: &Engine, op: &Operation, verb: &str, data: &Value) -> Option<FileError> {
        self.tell(engine, op, verb, FileError::of(data)?)
    }

    /// Add one.
    fn tell(&mut self, engine: &Engine, op: &Operation, verb: &str, error: FileError) -> Option<FileError> {
        if error.stored_again() {
            self.again += 1;
            if self.again <= FILE_ERRORS_LOGGED {
                let words = format!("Stored again, the repository had lost parts of it: {}", error.item);
                engine.log(op, &words, SOURCE_RESTIC);
            }
            return None;
        }
        let words = format!("Cannot {verb} {}: {}", error.item, error.why);
        self.count += 1;
        if self.count <= FILE_ERRORS_LOGGED {
            engine.log(op, &words, SOURCE_RESTIC);
        } else {
            op.steps.say(SOURCE_RESTIC, Level::Error, &words);
        }
        if self.count == 1 {
            self.first = words;
        }
        Some(error)
    }

    /// Say in the log, at the end, how many were not named.
    fn end(&self, engine: &Engine, op: &Operation, verb: &str) {
        if self.count > FILE_ERRORS_LOGGED {
            let more = self.count - FILE_ERRORS_LOGGED;
            engine.log(op, &format!("Cannot {verb} {more} more"), SOURCE_RESTIC);
        }
    }

    /// The first one and how many more, as the reason of a warning.
    fn words(&self) -> String {
        let first = crate::text::clip(&self.first, REASON_LIMIT);
        match self.count {
            0 => String::new(),
            1 => first,
            count => format!("{first} (and {} more)", count - 1),
        }
    }
}

// ---------------------------
//   page_words
// ---------------------------
/// A text of the page, in English as the logs are.
fn page_words(key: &str) -> String {
    let texts = crate::alerts::texts("en");
    texts.get(key).cloned().unwrap_or_else(|| key.to_string())
}

// ---------------------------
//   fault_text
// ---------------------------
/// What a panic said.
fn fault_text(fault: &(dyn std::any::Any + Send)) -> String {
    let said = fault
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| fault.downcast_ref::<&str>().copied());
    format!("a fault in QuickRest: {}", said.unwrap_or("no reason given"))
}

// ---------------------------
//   pick
// ---------------------------
/// The fields of keys found in data.
fn pick(data: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|k| data.get(*k).map(|v| ((*k).to_string(), v.clone())))
        .collect()
}

// ---------------------------
//   unchanged_source_hash
// ---------------------------
/// The SHA-256 of a source file that a restore test may read and that did not change since the
/// snapshot (the same size, and the time restic recorded), or of its first part; None otherwise.
/// Blocking.
fn unchanged_source_hash(path: &str, roots: &[String], size: u64, mtime: &str, part: Option<u64>) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    if !paths::readable_source(path, roots) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.len() != size || !crate::clock::same_instant(mtime, metadata.modified().ok()?) {
        return None;
    }
    let mut file = file.take(part.unwrap_or(u64::MAX));
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => hasher.update(&buffer[..count]),
            Err(_) => return None,
        }
    }
    Some(hasher.finalize().into())
}

// ---------------------------
//   estimate_of_summary
// ---------------------------
/// The estimate of a backup's totals from the summary of the last one that ended.
fn estimate_of_summary(summary: &Value) -> Option<Map<String, Value>> {
    estimate(summary, "total_files_processed", "total_bytes_processed")
}

// ---------------------------
//   estimate_of_progress
// ---------------------------
/// The estimate of a backup's totals from the progress an interrupted one saved (its scan's
/// totals so far, or its own estimate when its scan had not counted anything).
fn estimate_of_progress(progress: &Value) -> Option<Map<String, Value>> {
    let scanned = estimate(progress, "total_files", "total_bytes");
    let earlier = estimate(progress, "estimate_files", "estimate_bytes");
    let size = |e: &Option<Map<String, Value>>| {
        e.as_ref()
            .and_then(|e| e.get("estimate_bytes"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    if size(&scanned) >= size(&earlier) { scanned } else { earlier }
}

// ---------------------------
//   estimate
// ---------------------------
/// {estimate_files, estimate_bytes} from two numeric fields of data, when both are there.
fn estimate(data: &Value, files: &str, bytes: &str) -> Option<Map<String, Value>> {
    let files = data.get(files).and_then(Value::as_u64)?;
    let bytes = data.get(bytes).and_then(Value::as_u64)?;
    let mut estimate = Map::new();
    estimate.insert("estimate_files".into(), json!(files));
    estimate.insert("estimate_bytes".into(), json!(bytes));
    Some(estimate)
}

// ---------------------------
//   has_tag
// ---------------------------
/// Whether a snapshot, as restic lists it, has a tag.
fn has_tag(snapshot: &Value, tag: &str) -> bool {
    snapshot
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| tags.iter().any(|t| t == tag))
}

// ---------------------------
//   is_pinned
// ---------------------------
/// Whether a snapshot, as restic lists it, is pinned.
pub fn is_pinned(snapshot: &Value) -> bool {
    has_tag(snapshot, PIN_TAG)
}

// ---------------------------
//   first_id
// ---------------------------
/// The ID a snapshot had when its backup was made: restic keeps it as "original" when the
/// snapshot is written again (a tag changed) or copied to another repository; else its ID.
fn first_id(snapshot: &Value) -> &str {
    snapshot
        .get("original")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .or_else(|| snapshot.get("id").and_then(Value::as_str))
        .unwrap_or_default()
}

// ---------------------------
//   Told
// ---------------------------
/// While it lasts, an operation may say that it waits for the disk of a storage (Engine::pulled_out), or for a folder on a
/// share (Engine::falls_silent).
struct Told<'a> {
    /// The operation.
    op: &'a Operation,
    /// The name of the storage, or the folder.
    name: String,
}

// ---------------------------
//   Told Drop
// ---------------------------
impl Drop for Told<'_> {
    /// It says so no more.
    fn drop(&mut self) {
        self.op.waits_no_more(&self.name);
    }
}

// ---------------------------
//   Quiet
// ---------------------------
/// A folder that an operation works with, and that does not answer (Engine::falls_silent).
struct Quiet<'a> {
    /// The folder.
    folder: String,
    /// Since when it does not.
    since: Instant,
    /// Whether the log of the operation says so.
    logged: bool,
    /// While the operation stands still for it, and says so.
    told: Option<Told<'a>>,
}

impl Quiet<'_> {
    /// One that was found silent now.
    fn from_now(folder: String) -> Self {
        Self {
            folder,
            since: Instant::now(),
            logged: false,
            told: None,
        }
    }
}

// ---------------------------
//   Gone
// ---------------------------
/// What an operation worked with, and was cut off in the middle for good.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Gone {
    /// The disk of a storage, by the name of this one: it was pulled out.
    Disk(String),
    /// A share, by the folder on it: its server does not answer any more.
    Share(String),
}

impl Gone {
    /// The failure of what worked with it.
    fn error(&self) -> OpError {
        match self {
            Self::Disk(name) => OpError::failed("disk_unplugged", name),
            Self::Share(folder) => OpError::failed(alive::SILENT, &alive::words(std::slice::from_ref(folder))),
        }
    }
}

// ---------------------------
//   Works
// ---------------------------
/// While it lasts, an operation reads or writes files of this machine (Operation::works_in).
struct Works<'a>(&'a Operation);

impl Drop for Works<'_> {
    /// It does no more.
    fn drop(&mut self) {
        lock(&self.0.state).folders.clear();
    }
}

// ---------------------------
//   config_mark
// ---------------------------
/// Before the ID of a repository, the history.db meta key of the configuration saved in it: the
/// fingerprint of the bundle there. A change of the repository's key removes it, since the bundle is
/// sealed with the key: up to 0.3.9 it stayed (as "config_saved:"), and a bundle no key of the
/// recovery kit opened was taken for good. With another name, each repository is given its bundle again.
pub const CONFIG_SEALED: &str = "config_sealed:";

/// CONFIG_SEALED of a repository.
fn config_mark(repo: &str) -> String {
    format!("{CONFIG_SEALED}{repo}")
}

// ---------------------------
//   snapshot_list_key
// ---------------------------
/// The meta key of a repository's cached snapshot list in history.db.
#[must_use]
pub fn snapshot_list_key(repo: &str) -> String {
    format!("snapshots:{repo}")
}

// ---------------------------
//   download_progress
// ---------------------------
/// The progress of a download from rclone's statistics, in the fields of restic's.
fn download_progress(stats: &Value) -> Map<String, Value> {
    let number = |key: &str| stats.get(key).and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0);
    let mut progress = Map::new();
    for (from, to) in [
        ("transfers", "files_done"),
        ("totalTransfers", "total_files"),
        ("bytes", "bytes_done"),
        ("totalBytes", "total_bytes"),
        ("elapsedTime", "seconds_elapsed"),
        ("eta", "seconds_remaining"),
    ] {
        if let Some(value) = number(from) {
            progress.insert(to.into(), json!(value));
        }
    }
    if let (Some(done), Some(total)) = (number("bytes"), number("totalBytes"))
        && total > 0.0
    {
        progress.insert("percent_done".into(), json!((done / total).min(1.0)));
    }
    progress
}

// ---------------------------
//   progress_of
// ---------------------------
/// The fields of a status line of restic the page shows. What a restore has gone through is told under other names:
/// the bytes written, and those of the files that were there already.
fn progress_of(data: &Value) -> Map<String, Value> {
    let mut progress: Map<String, Value> = PROGRESS_KEYS
        .iter()
        .filter_map(|k| data.get(*k).filter(|v| v.is_number()).map(|v| ((*k).to_string(), v.clone())))
        .collect();
    let bytes = |key: &str| data.get(key).and_then(Value::as_u64);
    if let Some(restored) = bytes("bytes_restored") {
        let done = restored.saturating_add(bytes("bytes_skipped").unwrap_or(0));
        progress.insert("bytes_done".into(), json!(done));
    } else if progress.contains_key("total_bytes") {
        // It says nothing of none, which may be so for minutes: until the first packs of a restore are there.
        progress
            .entry("bytes_done")
            .or_insert_with(|| json!(bytes("bytes_skipped").unwrap_or(0)));
    }
    if let Some(current) = data.get("current_files").and_then(Value::as_array).and_then(|c| c.first()) {
        let text = current.as_str().map_or_else(|| current.to_string(), str::to_string);
        let skip = text.chars().count().saturating_sub(300);
        progress.insert("current".into(), json!(text.chars().skip(skip).collect::<String>()));
    }
    progress
}

// ---------------------------
//   maintenance_target
// ---------------------------
/// Point target, a repository's own, at where its storage lets a maintenance delete: a REST
/// server's maintenance address (address, else the one saved, else its own) with the login
/// typed (user, password); an rclone storage with the provider's options typed (its
/// credentials) over its own. The code of what is wrong with the login otherwise.
fn maintenance_target(
    storage: &crate::config::Storage,
    repo: &Repo,
    target: &mut Target,
    address: Option<&str>,
    login: &BTreeMap<String, String>,
) -> OpResult<()> {
    let invalid = |code: &str| OpError::failed(code, "");
    if !storage.append_only {
        return Err(invalid("not_append_only"));
    }
    match storage.kind.as_str() {
        "rest" => {
            let address = address
                .filter(|a| !a.is_empty())
                .or(Some(storage.maintenance_location.as_str()).filter(|a| !a.is_empty()))
                .unwrap_or(&storage.location);
            if crate::config::maintenance_address_problem(address).is_some() {
                return Err(invalid("location_invalid"));
            }
            let base = format!("rest:{}/", storage.location.trim_end_matches('/'));
            let path = repo.url.strip_prefix(&base).ok_or_else(|| invalid("location_invalid"))?;
            target.url = format!("rest:{}/{path}", address.trim_end_matches('/'));
            for name in crate::config::REST_ENV {
                target.env.remove(*name);
            }
            for (key, name) in [("user", crate::config::REST_ENV[0]), ("password", crate::config::REST_ENV[1])] {
                if let Some(value) = login.get(key).filter(|v| !v.is_empty()) {
                    target.env.insert((*name).to_string(), value.clone());
                }
            }
        }
        "rclone" => {
            let provider = crate::providers::find(&storage.rclone_type).ok_or_else(|| invalid("storage_unknown"))?;
            let (plain, secrets) = (provider.plain(), provider.secrets());
            for (name, value) in login {
                // Only a secret is hidden in the log: the name of a user is in the paths of the files too.
                let kept = match name.as_str() {
                    secret if secrets.contains(&secret) => &mut target.env,
                    shown if plain.contains(&shown) => &mut target.plain,
                    _ => return Err(invalid("option_not_allowed")),
                };
                kept.insert(storage.rclone_variable(name), value.clone());
            }
            // This login may delete: what goes now is not hidden.
            target.hides = false;
        }
        _ => return Err(invalid("append_only_not_here")),
    }
    Ok(())
}
