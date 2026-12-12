//! The operations: backups (with their hooks, retention and replicas), forget, prune, check, restore, unlock, stats, key changes.
//!
//! Each operation is queued, then run in a task of its own, and recorded in history.db. Two
//! limits order them:
//!
//! - a lock per repository: operations that only add or read (backup, copy into it, restore,
//!   stats) share it; those that remove or rewrite (forget, prune, check, unlock, key change)
//!   take it alone, and once one waits, new sharers wait behind it. restic has locks of its
//!   own; this keeps quickrest from starting what restic would make wait or refuse. Two
//!   locks are always taken in the order of the repositories' IDs, so a copy between two
//!   repositories can never wait on another going the other way;
//! - places for the heavy ones (backup, prune, check): one of the storage's max_concurrent
//!   (of each storage, for a copy between two), then one of settings.max_concurrent, so
//!   neither a storage nor the host is swamped; a restore or a listing never waits behind
//!   a long backup. The storage's place is taken first: an operation waiting for a busy
//!   storage never holds a place another storage's operation could use.
//!
//! A backup runs: the health check start ping, the "before" hook (its failure stops the
//! backup), restic backup (retried after retry_delay minutes, up to retries times, unless the
//! key is wrong or the repository missing), forget with the plan's retention (unless
//! PROTECT_SNAPSHOTS), the copy to each replica and forget there, then the "after" or
//! "failure" hook, the ping and the notification. A backup whose source could not be read
//! whole (exit 3) is a warning: the snapshot exists, without what was unreadable.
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
//! After a backup, and after each copy to a replica, the configuration bundle (recovery.rs) is
//! saved in the repository, when it is opened with the global key and the bundle changed since
//! the last one saved there (history.db's meta "config_saved:<repo>"); the last CONFIG_KEEP are
//! kept. A failure is a warning: the backup itself is there.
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
//! already indexed in the repository. A backup interrupted MAX_RESUMES times in a row is not
//! queued again: a backup that brings the host down must not do it at every start.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nix::sys::signal::Signal;
use serde_json::{Map, Value, json};
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::config::{self, CONFIG_TAG, PIN_TAG, Plan, Repo};
use crate::consts::{SOURCE_HOOK, SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC};
use crate::deletions::{Deletions, MAX_DELAY_HOURS, local_time, now as now_seconds, same_snapshot};
use crate::history::{self, CANCELLED, FAILED, History, OpRow, QUEUED, RUNNING, SUCCESS, WARNING};
use crate::keys;
use crate::notify;
use crate::paths;
use crate::procs::{Line, LogBuffer, Running, lock, new_session, next_line, stop_child};
use crate::random;
use crate::rclone::Rclone;
use crate::recovery;
use crate::restic::{
    EXIT_INCOMPLETE, EXIT_NO_REPO, EXIT_OK, EXIT_WRONG_PASSWORD, Redactor, Restic, ResticError, Target, code_of, snapshot_id,
};
use crate::store::{KeyMissing, Store};

/// A backup of a plan.
pub const BACKUP: &str = "backup";
/// A plan's retention, or snapshots chosen in the page.
pub const FORGET: &str = "forget";
/// restic prune.
pub const PRUNE: &str = "prune";
/// restic check.
pub const CHECK: &str = "check";
/// A restore into a new folder.
pub const RESTORE: &str = "restore";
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
/// A storage woken this recently is not woken again.
const WAKE_FRESH: Duration = Duration::from_secs(600);
/// How often an rclone storage is asked for its room (after a measure of a repository on it), in seconds.
const SPACE_EVERY: f64 = 6.0 * 3600.0;
/// The kinds that take a place among max_concurrent.
const HEAVY: &[&str] = &[BACKUP, PRUNE, CHECK, VERIFY];
/// The files a restore test reads back.
const VERIFY_FILES: usize = 5;
/// A file larger than this is not chosen by a restore test.
const VERIFY_MAX_SIZE: u64 = 256 * 1024 * 1024;
/// A hook that runs longer than this is stopped (its process group killed), and counts as failed.
const HOOK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// A failure hook run after a cancel gets this long.
const CANCELLED_HOOK_TIMEOUT: Duration = Duration::from_secs(60);
/// The lines of an operation's log kept in memory.
const OP_LOG_LINES: usize = history::LOG_LINES;
/// Errors restic reports for single files during a backup: at most this many reach the log.
const FILE_ERRORS_LOGGED: u64 = 50;
/// How often the progress of a running operation is saved in history.db.
#[cfg(not(test))]
const PROGRESS_SAVE: Duration = Duration::from_secs(5);
/// How often the progress of a running operation is saved in history.db (short, for the tests).
#[cfg(test)]
const PROGRESS_SAVE: Duration = Duration::from_millis(100);
/// The configuration snapshots kept in each repository.
const CONFIG_KEEP: u32 = 10;
/// A backup interrupted this many times in a row is not queued again.
const MAX_RESUMES: u64 = 3;
/// The trigger of a backup queued again after a stop.
pub const RESUME: &str = "resume";
/// Characters of a path inside a snapshot that restic's --include would read as a pattern.
const PATTERN_CHARS: &[char] = &['*', '?', '[', ']', '\\'];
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
    /// No global key.
    fn from(_: KeyMissing) -> Self {
        Self::failed("global_key_unset", "no global encryption key is set")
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
//   OpState
// ---------------------------
/// What changes while an operation runs.
#[derive(Debug, Clone)]
struct OpState {
    /// The row history.db keeps.
    row: OpRow,
    /// The last status line of restic.
    progress: Map<String, Value>,
    /// What it is doing ("backup", "retention", "replicas", a hook...), empty before it starts.
    phase: String,
    /// Fields shown with every progress (a backup's estimate).
    extra: Map<String, Value>,
    /// What it did so far.
    summary: Map<String, Value>,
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

    /// Wait until it ended and was recorded.
    pub async fn finished(&self) {
        let mut receiver = self.done.subscribe();
        let _ = receiver.wait_for(|done| *done).await;
    }

    /// Change the summary.
    fn summary(&self, change: impl FnOnce(&mut Map<String, Value>)) {
        change(&mut lock(&self.state).summary);
    }

    /// Set the progress.
    fn progress(&self, progress: Map<String, Value>) {
        lock(&self.state).progress = progress;
    }

    /// Set the phase; the progress of the one before is dropped.
    fn phase(&self, phase: &str) {
        let mut state = lock(&self.state);
        if state.phase != phase {
            phase.clone_into(&mut state.phase);
            state.progress = Map::new();
        }
    }

    /// End with a warning (the first reason is kept).
    fn warn(&self, code: &str, text: &str) {
        let mut state = lock(&self.state);
        state.row.status = WARNING.to_string();
        state.row.error_code.get_or_insert_with(|| code.to_string());
        state.row.error.get_or_insert_with(|| text.to_string());
    }
}

/// A repository's lock held to share it.
type Shared = OwnedRwLockReadGuard<()>;
/// A repository's lock held alone.
type Exclusive = OwnedRwLockWriteGuard<()>;
/// Called with each operation that ended.
pub type OnDone = Box<dyn Fn(&Operation) + Send + Sync>;
/// Called when snapshots of a repository start to wait to be deleted: its name, how many,
/// and when they are due (the notification).
pub type OnDelayed = Box<dyn Fn(&str, usize, i64) + Send + Sync>;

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
    /// The lock of each repository.
    locks: Mutex<HashMap<String, Arc<RwLock<()>>>>,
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
    /// What brings a storage's folder into a plan's local copy: rclone, and STAGING_DIR.
    sources: OnceLock<(Arc<Rclone>, PathBuf)>,
    /// Counts the times cached snapshot lists were dropped: a list read before a drop is
    /// never kept after it (see keep_snapshot_list).
    lists: Arc<Mutex<u64>>,
    /// When each storage with Wake-on-LAN was last woken.
    woken: Mutex<HashMap<String, std::time::Instant>>,
    /// Which disks plugged in when needed are there; unset, every storage is.
    disks: OnceLock<Arc<crate::disks::Watch>>,
}

// ---------------------------
//   Hold
// ---------------------------
/// While it lives, no operation is queued (Engine::hold).
pub struct Hold {
    /// The engine held.
    engine: Arc<Engine>,
}

impl Drop for Hold {
    /// Let operations be queued again.
    fn drop(&mut self) {
        self.engine.held.store(false, Ordering::SeqCst);
    }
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
        Arc::new(Self {
            history: Arc::clone(&store.history),
            store,
            restic,
            logs,
            host: host.to_string(),
            tmp_dir,
            protect_snapshots,
            on_done: Mutex::new(None),
            on_delayed: Mutex::new(None),
            deletions,
            delay_forced: OnceLock::new(),
            active: Mutex::new(BTreeMap::new()),
            locks: Mutex::new(HashMap::new()),
            slots: Mutex::new((size, Arc::new(Semaphore::new(usize::try_from(size).unwrap_or(1))))),
            storage_slots: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
            held: AtomicBool::new(false),
            gate: RwLock::new(()),
            sources: OnceLock::new(),
            lists: Arc::new(Mutex::new(0)),
            woken: Mutex::new(HashMap::new()),
            disks: OnceLock::new(),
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

    /// Drop every cached snapshot list: after the state or the history were replaced, a
    /// repository ID may now be another repository, and a history brought back holds
    /// the lists of its own day.
    pub async fn drop_all_snapshot_lists(&self) {
        let (history, lists) = (Arc::clone(&self.history), Arc::clone(&self.lists));
        let _ = tokio::task::spawn_blocking(move || {
            let mut count = lock(&lists);
            *count += 1;
            let _ = history.delete_meta_prefix(&snapshot_list_key(""));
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

    /// Say that count snapshots of a repository wait to be deleted until due.
    pub fn delayed(&self, repo: &Repo, count: usize, due: i64) {
        if let Some(on_delayed) = lock(&self.on_delayed).as_ref() {
            on_delayed(&repo.name, count, due);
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

    /// The name of the storage of a repository when it is on a disk that is not plugged in.
    pub fn waits_for_disk(&self, repo_id: &str) -> Option<String> {
        let disks = self.disks.get()?;
        let config = self.store.config();
        let storage = config.repo(repo_id).and_then(|r| config.storage(&r.storage))?;
        (!disks.present(storage)).then(|| storage.name.clone())
    }

    /// The name of the storage of a repository when its disk is plugged in but not mounted
    /// at the storage's folder (disks::Watch::not_mounted): nothing may be written there.
    pub async fn disk_not_mounted(&self, repo_id: &str) -> Option<String> {
        let disks = self.disks.get()?;
        let config = self.store.config();
        let storage = config.repo(repo_id).and_then(|r| config.storage(&r.storage))?;
        disks.not_mounted(storage).await.then(|| storage.name.clone())
    }

    /// The lock of a repository.
    pub fn repo_lock(&self, repo_id: &str) -> Arc<RwLock<()>> {
        Arc::clone(lock(&self.locks).entry(repo_id.to_string()).or_default())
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

    /// Queue an operation; Duplicate when the same one (kind, plan or repository) is queued or running.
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
        let _gate = self.gate.read().await;
        if self.held.load(Ordering::SeqCst) {
            return Err(SubmitError::Held);
        }
        if kind != RESTORE {
            let active = lock(&self.active);
            if let Some(op) = active
                .values()
                .find(|op| op.kind == kind && op.repo == repo && op.plan.as_deref() == plan)
            {
                return Err(SubmitError::Duplicate(op.public()));
            }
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
        let op = Arc::new(Operation {
            id,
            kind: kind.to_string(),
            repo: repo.to_string(),
            plan: plan.map(str::to_string),
            params: Mutex::new(params),
            state: Mutex::new(OpState {
                row,
                progress: Map::new(),
                phase: String::new(),
                extra: Map::new(),
                summary: Map::new(),
                log: VecDeque::new(),
            }),
            cancel: CancellationToken::new(),
            done: watch::channel(false).0,
        });
        lock(&self.active).insert(id, Arc::clone(&op));
        let engine = Arc::clone(self);
        let running = Arc::clone(&op);
        tokio::spawn(async move { engine.run(running).await });
        Ok(op)
    }

    /// Stop new operations while the state is replaced, if none is queued or running (and
    /// none is being queued); None when one is, or another hold is in force.
    pub async fn hold(self: &Arc<Self>) -> Option<Hold> {
        let _gate = self.gate.write().await;
        if !lock(&self.active).is_empty() || self.held.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(Hold {
            engine: Arc::clone(self),
        })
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
    }

    /// The queued and running operations, for the page.
    pub fn status(&self) -> Vec<Value> {
        lock(&self.active).values().map(|op| op.public()).collect()
    }

    /// Add a line to an operation's log, and to the log buffer with its ID.
    fn log(&self, op: &Operation, text: &str, source: &str) {
        lock(&op.state).push_log(text, op.kind == COMMAND);
        self.logs.add(source, &format!("#{} {text}", op.id));
    }

    /// Queue again each backup a stop interrupted, for plans with resume on; call once, at the start.
    pub async fn resume(self: &Arc<Self>) {
        let history = Arc::clone(&self.history);
        let interrupted = tokio::task::spawn_blocking(move || history.take_interrupted())
            .await
            .unwrap_or_default();
        let config = self.store.config();
        for old in interrupted.iter().filter(|r| r.row.kind == BACKUP) {
            let Some(plan) = old.row.plan.as_deref().and_then(|id| config.plan(id)) else {
                continue;
            };
            if !plan.resume {
                continue;
            }
            let resumes = old
                .row
                .summary
                .as_ref()
                .and_then(|s| s.get("resumes"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + 1;
            if resumes > MAX_RESUMES {
                self.logs.add(
                    SOURCE_RESTIC,
                    &format!("#{} interrupted {MAX_RESUMES} times in a row: not queued again", old.id),
                );
                continue;
            }
            let mut params = json!({"resumes": resumes, "resumed_from": old.id});
            if let Some(estimate) = old.progress.as_ref().and_then(estimate_of_progress) {
                params["estimate"] = Value::Object(estimate);
            }
            match self.submit(BACKUP, &plan.id, Some(&plan.id), RESUME, params).await {
                Ok(op) => self
                    .logs
                    .add(SOURCE_RESTIC, &format!("#{} queued again as #{}", old.id, op.id)),
                Err(err) => self
                    .logs
                    .add(SOURCE_RESTIC, &format!("#{} cannot be queued again: {err:?}", old.id)),
            }
        }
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
            match op.kind.as_str() {
                BACKUP => self.backup(&op).await,
                FORGET => self.forget_op(&op).await,
                PRUNE => self.prune(&op).await,
                CHECK => self.check(&op).await,
                RESTORE => self.restore(&op).await,
                UNLOCK => self.simple(&op, UNLOCK, &["unlock"], false).await,
                STATS => self.stats(&op).await,
                KEY => self.key(&op).await,
                RECOVERY => self.recovery(&op).await,
                VERIFY => self.verify(&op).await,
                COMMAND => self.command(&op).await,
                PIN => self.pin(&op).await,
                ADOPT => self.adopt(&op).await,
                MAINTAIN => self.maintain(&op).await,
                other => Err(OpError::failed("internal_error", &format!("unknown kind {other}"))),
            }
        };
        tokio::pin!(work);
        let mut save = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_SAVE, PROGRESS_SAVE);
        let result = loop {
            tokio::select! {
                result = &mut work => break result,
                _ = save.tick() => self.save_progress(&op).await,
            }
        };
        if result == Err(OpError::Cancelled) && self.closing.load(Ordering::SeqCst) {
            // Stopped with the core: left queued or running in history.db, with its progress,
            // so the next start sees it interrupted (and resume() may queue it again).
            self.log(&op, "Interrupted by a stop of quickrest", SOURCE_RESTIC);
            // It may have changed them before it was stopped (a backup in its replicas).
            let changed = self.changed_repos(&op);
            if !changed.is_empty() {
                self.drop_snapshot_lists(changed).await;
            }
            *lock(&op.params) = Value::Null;
            lock(&self.active).remove(&op.id);
            self.record_interrupted(&op).await;
            op.done.send_replace(true);
            return;
        }
        {
            let mut state = lock(&op.state);
            match &result {
                Ok(()) if state.row.status != WARNING => state.row.status = SUCCESS.to_string(),
                Ok(()) => {}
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
            Err(OpError::Cancelled) => self.log(&op, "Cancelled", SOURCE_RESTIC),
            Err(err) => self.log(&op, &format!("Failed: {}", err.text()), SOURCE_RESTIC),
            Ok(()) => {}
        }
        let changed = self.changed_repos(&op);
        *lock(&op.params) = Value::Null;
        if !changed.is_empty() {
            self.drop_snapshot_lists(changed).await;
        }
        lock(&self.active).remove(&op.id);
        self.record(&op).await;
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
        self.log(op, &format!("Starts in {delay} s (random delay)"), SOURCE_RESTIC);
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
            self.logs.add(SOURCE_RESTIC, &format!("#{id} cannot record the operation"));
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
            self.logs.add(SOURCE_RESTIC, &format!("#{id} cannot record the operation"));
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
            self.logs.add(SOURCE_RESTIC, &format!("#{id} cannot save the progress"));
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
        self.log(op, &format!("Started {}{suffix}", op.kind), SOURCE_RESTIC);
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
            tokio::select! {
                permit = semaphore.acquire_owned() => permits.extend(permit.ok()),
                () = cancel.cancelled() => return Err(OpError::Cancelled),
            }
        }
        Ok(permits)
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
            let lock = self.repo_lock(id);
            tokio::select! {
                guard = lock.read_owned() => guards.push(guard),
                () = cancel.cancelled() => return Err(OpError::Cancelled),
            }
        }
        Ok(guards)
    }

    /// Hold the lock of a repository alone.
    async fn exclusive(&self, repo: &str, cancel: &CancellationToken) -> OpResult<Exclusive> {
        let lock = self.repo_lock(repo);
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

    /// A repository and how to reach it; a failure when it is gone or local outside REPO_ROOTS.
    fn repo(&self, id: &str) -> OpResult<(Repo, Target)> {
        let repo = self
            .store
            .config()
            .repo(id)
            .cloned()
            .ok_or_else(|| OpError::failed("repo_unknown", ""))?;
        paths::check_local_repo(&repo.url, &self.store.roots.repo)?;
        let target = self.store.target(&repo, None)?;
        Ok((repo, target))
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

    /// restic, run in folder dir when given (a backup of a local copy, as ".").
    async fn restic_in(
        &self,
        op: &Operation,
        dir: Option<&std::path::Path>,
        target: &Target,
        args: &[String],
        on_json: Option<crate::restic::OnJson<'_>>,
        source: Option<&Target>,
    ) -> OpResult<i32> {
        let mut on_text = |text: &str| self.log(op, text, SOURCE_RESTIC);
        let outcome = match dir {
            Some(dir) => {
                self.restic
                    .run_in(dir, target, args, on_json, Some(&mut on_text), &op.cancel)
                    .await?
            }
            None => {
                self.restic
                    .run(target, args, on_json, Some(&mut on_text), source, false, &op.cancel)
                    .await?
            }
        };
        if outcome.exit_code != EXIT_OK && outcome.exit_code != EXIT_INCOMPLETE {
            return Err(OpError::Failed {
                code: code_of(outcome.exit_code, "restic_failed"),
                text: outcome.error_text(),
                retry: outcome.exit_code != EXIT_NO_REPO && outcome.exit_code != EXIT_WRONG_PASSWORD,
            });
        }
        Ok(outcome.exit_code)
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
        let mut on_text = |text: &str| self.log(op, text, SOURCE_RESTIC);
        let outcome = self
            .restic
            .run_bound(target, args, Some(on_json), Some(&mut on_text), binds, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK && outcome.exit_code != EXIT_INCOMPLETE {
            return Err(OpError::Failed {
                code: code_of(outcome.exit_code, "restic_failed"),
                text: outcome.error_text(),
                retry: outcome.exit_code != EXIT_NO_REPO && outcome.exit_code != EXIT_WRONG_PASSWORD,
            });
        }
        Ok(outcome.exit_code)
    }

    /// Record that an operation reached a repository (or could not); never fails.
    async fn tested(&self, repo: &Repo, ok: bool, code: &str) {
        let store = Arc::clone(&self.store);
        let (id, code) = (repo.id.clone(), code.to_string());
        let _ = tokio::task::spawn_blocking(move || store.record_test("repo", &id, ok, &code, None)).await;
    }

    // ---- backup ----

    /// A backup with its hooks, retention and replicas.
    async fn backup(&self, op: &Operation) -> OpResult<()> {
        let config = self.store.config();
        let plan = config
            .plan(op.plan.as_deref().unwrap_or_default())
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        let store = Arc::clone(&self.store);
        let hooks = tokio::task::spawn_blocking(move || store.hooks()).await.unwrap_or_default();
        let document = serde_json::to_value(&plan).unwrap_or_default();
        let others: Vec<Plan> = config.plans.iter().filter(|p| p.id != plan.id).cloned().collect();
        if let Err(problems) = config::plan_from_json(
            &document,
            &plan.id,
            Some(&self.store.roots),
            &config.storages,
            &others,
            Some(&hooks),
        ) {
            let text: Vec<String> = problems.iter().map(|p| format!("{}: {}", p.field, p.code)).collect();
            return Err(OpError::failed("plan_invalid", &text.join("; ")));
        }
        let (repo, mut target) = self.repo(&plan.id)?;
        target.low_priority = plan.low_priority;
        self.prepare_backup(op, &plan).await;
        let health = self.store.vault().healthcheck_url(&plan.id).to_string();
        self.ping(op, &health, "start", "").await;
        let result = async {
            if !plan.hooks.before.is_empty() {
                self.start(op);
                op.phase("before_hook");
                self.hook(op, &plan, &repo, &plan.hooks.before, "before", "", &op.cancel, HOOK_TIMEOUT)
                    .await?;
            }
            let backed = self.backup_with_retries(op, &plan, &repo, &target).await;
            if !plan.source.is_empty() && !plan.source_keep {
                self.tidy_copies(Some(&plan.id)).await;
            }
            backed?;
            self.after_backup(op, &plan, &repo, &target).await
        }
        .await;
        let log = || lock(&op.state).log.iter().cloned().collect::<Vec<_>>().join("\n");
        if let Err(err) = result {
            if !plan.hooks.failure.is_empty() {
                op.phase("failure_hook");
                // After a cancel the hook still runs, briefly, with a token of its own.
                let limit = if err == OpError::Cancelled {
                    CANCELLED_HOOK_TIMEOUT
                } else {
                    HOOK_TIMEOUT
                };
                let _ = self
                    .hook(
                        op,
                        &plan,
                        &repo,
                        &plan.hooks.failure,
                        "failure",
                        err.text(),
                        &CancellationToken::new(),
                        limit,
                    )
                    .await;
            }
            self.ping(op, &health, "fail", &log()).await;
            return Err(err);
        }
        if !plan.hooks.after.is_empty() {
            op.phase("after_hook");
            self.hook(op, &plan, &repo, &plan.hooks.after, "after", "", &op.cancel, HOOK_TIMEOUT)
                .await?;
        }
        let event = if op.status() == WARNING { "fail" } else { "success" };
        self.ping(op, &health, event, &log()).await;
        Ok(())
    }

    /// Before a backup: note a resumed one in its log and summary, and set the estimate of the
    /// totals (from the interrupted run's scan, else from the last backup that ended).
    async fn prepare_backup(&self, op: &Operation, plan: &Plan) {
        let (resumes, resumed_from, estimate) = {
            let params = lock(&op.params);
            (
                params.get("resumes").and_then(Value::as_u64),
                params.get("resumed_from").and_then(Value::as_i64),
                params.get("estimate").and_then(Value::as_object).cloned(),
            )
        };
        if let (Some(resumes), Some(from)) = (resumes, resumed_from) {
            op.summary(|s| {
                s.insert("resumes".into(), json!(resumes));
                s.insert("resumed_from".into(), json!(from));
            });
            self.log(
                op,
                &format!("Resuming the backup #{from}, interrupted by a stop"),
                SOURCE_RESTIC,
            );
        }
        let estimate = if estimate.is_some() {
            estimate
        } else {
            let history = Arc::clone(&self.history);
            let id = plan.id.clone();
            tokio::task::spawn_blocking(move || history.last(BACKUP, Some(&id), None, &[SUCCESS, WARNING]))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|r| r.row.summary)
                .as_ref()
                .and_then(estimate_of_summary)
        };
        if let Some(estimate) = estimate {
            lock(&op.state).extra = estimate;
        }
    }

    /// restic backup, tried again after retry_delay minutes while it fails in a way that may pass.
    async fn backup_with_retries(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        loop {
            let attempt = async {
                let copy = if plan.source.is_empty() {
                    None
                } else {
                    Some(self.download(op, plan).await?)
                };
                let _slot = self.slot(BACKUP, &[&repo.storage], &op.cancel).await?;
                let _shared = self.shared(&[&repo.id], &op.cancel).await?;
                self.start(op);
                op.phase("backup");
                self.backup_once(op, plan, repo, target, copy).await
            }
            .await;
            match attempt {
                Ok(()) => {
                    self.tested(repo, true, "").await;
                    return Ok(());
                }
                Err(OpError::Failed { code, text, retry }) => {
                    if code == "repo_missing" || code == "repo_wrong_password" {
                        self.tested(repo, false, &code).await;
                    }
                    let attempt = lock(&op.state).row.attempt;
                    if !retry || attempt > plan.retries {
                        return Err(OpError::Failed { code, text, retry });
                    }
                    let wait = u64::try_from(plan.retry_delay * 60).unwrap_or(60);
                    self.log(
                        op,
                        &format!("Failed ({text}); trying again in {} min", plan.retry_delay),
                        SOURCE_RESTIC,
                    );
                    {
                        let mut state = lock(&op.state);
                        state.progress =
                            json!({"retry_at": history::now() + f64::from(u32::try_from(wait).unwrap_or(u32::MAX))})
                                .as_object()
                                .cloned()
                                .unwrap_or_default();
                        state.row.status = QUEUED.to_string();
                    }
                    self.record(op).await;
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(wait)) => {}
                        () = op.cancel.cancelled() => return Err(OpError::Cancelled),
                    }
                    lock(&op.state).row.attempt += 1;
                }
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
            }
        }
    }

    /// Bring the folder of the plan's source storage into its local copy: the folder restic backs up.
    async fn download(&self, op: &Operation, plan: &Plan) -> OpResult<PathBuf> {
        let (rclone, staging) = self
            .sources
            .get()
            .cloned()
            .ok_or_else(|| OpError::failed("staging_invalid", "no folder for local copies"))?;
        let config = self.store.config();
        let (Some(storage), Some(remote)) = (config.storage(&plan.source).cloned(), config.remote(&plan.source).cloned())
        else {
            return Err(OpError::failed("source_storage_invalid", &plan.source));
        };
        let id = plan.id.clone();
        let copy = tokio::task::spawn_blocking(move || paths::staging_copy(&staging, &id))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))??;
        let _slot = self.slot(BACKUP, &[&storage.id], &op.cancel).await?;
        self.wake(op, &storage.id).await;
        self.start(op);
        op.phase("download");
        self.log(
            op,
            &format!("Downloading {}:/{} into {}", storage.name, plan.source_path, copy.display()),
            SOURCE_RCLONE,
        );
        let secrets: Vec<String> = self
            .store
            .vault()
            .storage_secrets(&storage.id, &storage.secret_names)
            .into_values()
            .collect();
        let redact = Redactor::new(secrets);
        let mut last = Value::Null;
        let mut on_stats = |stats: &Value| {
            op.progress(download_progress(stats));
            last = stats.clone();
        };
        let mut messages: u64 = 0;
        let mut on_message = |text: &str| {
            messages += 1;
            if messages <= FILE_ERRORS_LOGGED {
                self.log(op, text, SOURCE_RCLONE);
            }
        };
        let outcome = rclone
            .sync_into(
                &remote,
                &plan.source_path,
                &copy,
                &config::download_limit(&storage),
                &redact,
                &mut on_stats,
                &mut on_message,
                &op.cancel,
            )
            .await;
        match outcome {
            Ok(()) => {}
            Err(err) if err.code == "cancelled" => return Err(OpError::Cancelled),
            Err(err) => {
                return Err(OpError::Failed {
                    code: err.code.to_string(),
                    text: err.text,
                    retry: err.code != "rclone_missing",
                });
            }
        }
        let files = last.get("transfers").and_then(Value::as_u64).unwrap_or(0);
        let size = last.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let deleted = last.get("deletes").and_then(Value::as_u64).unwrap_or(0);
        op.summary(|s| {
            s.insert("downloaded_files".into(), json!(files));
            s.insert("downloaded_bytes".into(), json!(size));
            s.insert("downloaded_deleted".into(), json!(deleted));
        });
        self.log(
            op,
            &format!("Downloaded {files} changed files ({size} bytes), {deleted} removed"),
            SOURCE_RCLONE,
        );
        let checked = copy.clone();
        if tokio::task::spawn_blocking(move || paths::folder_is_empty(&checked))
            .await
            .unwrap_or(true)
        {
            return Err(OpError::Failed {
                code: "source_empty".into(),
                text: format!("{}:/{} is empty", storage.name, plan.source_path),
                retry: false,
            });
        }
        Ok(copy)
    }

    /// One run of restic backup: of the plan's folders, or of its local copy when it backs up a storage.
    async fn backup_once(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        target: &Target,
        copy: Option<PathBuf>,
    ) -> OpResult<()> {
        if plan.database.is_set() {
            return self.backup_dump(op, plan, repo, target).await;
        }
        // A local copy is backed up as "." from inside it: its content is at the top of the
        // snapshot, as it is in the storage, whatever STAGING_DIR is.
        let present = if copy.is_some() {
            vec![".".to_string()]
        } else {
            let (wanted, roots) = (plan.paths.clone(), self.store.roots.backup.clone());
            tokio::task::spawn_blocking(move || paths::check_sources(&wanted, &roots))
                .await
                .map_err(|err| OpError::failed("internal_error", &err.to_string()))??
        };
        for missing in plan.paths.iter().filter(|p| !present.contains(p)) {
            self.log(op, &format!("Missing, left out: {missing}"), SOURCE_RESTIC);
        }
        let mut args = vec![
            "backup".to_string(),
            "--json".into(),
            format!("--host={}", self.host),
            format!("--tag={}", plan.tag()),
            format!("--compression={}", repo.compression),
        ];
        args.extend(plan.tags.iter().map(|t| format!("--tag={t}")));
        args.extend(plan.excludes.iter().map(|p| format!("--exclude={p}")));
        args.extend(plan.iexcludes.iter().map(|p| format!("--iexclude={p}")));
        if plan.exclude_caches {
            args.push("--exclude-caches".into());
        }
        if plan.one_file_system {
            args.push("--one-file-system".into());
        }
        if !plan.exclude_larger_than.is_empty() {
            args.push(format!("--exclude-larger-than={}", plan.exclude_larger_than));
        }
        // The folders read from snapshots of their filesystems, taken now (not for a local copy).
        let taken = if plan.fs_snapshot && copy.is_none() {
            op.phase("snapshot");
            let tools = self.store.snapshot_tools();
            let taken = crate::fssnap::take(&tools, &present, &plan.id, op.id, !plan.one_file_system)
                .await
                .map_err(|err| OpError::failed(err.code, &err.text))?;
            for line in &taken.described {
                self.log(op, line, SOURCE_RESTIC);
            }
            op.phase("backup");
            args.extend(taken.excludes.iter().map(|p| format!("--exclude={p}")));
            Some(taken)
        } else {
            None
        };
        args.push("--".into());
        args.extend(present.iter().cloned());
        let mut file_errors: u64 = 0;
        let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
            Some("status") => op.progress(progress_of(data)),
            Some("error") => {
                file_errors += 1;
                if file_errors <= FILE_ERRORS_LOGGED {
                    let message = data
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map_or_else(|| data.get("error").map(Value::to_string).unwrap_or_default(), str::to_string);
                    let item = data.get("item").and_then(Value::as_str).unwrap_or("?");
                    self.log(op, &format!("Cannot read {item}: {message}"), SOURCE_RESTIC);
                }
            }
            Some("summary") => op.summary(|summary| summary.extend(pick(data, SUMMARY_KEYS))),
            _ => {}
        };
        let exit_code = match taken {
            Some(taken) => {
                let ran = self.restic_bound(op, target, &args, &mut on_json, &taken.binds).await;
                // Removed whatever restic did, even after a cancel.
                let failed = taken.release().await;
                if failed.is_empty() {
                    self.log(op, "Snapshots removed", SOURCE_RESTIC);
                }
                for text in failed {
                    self.log(op, &format!("Cannot remove a snapshot: {text}"), SOURCE_RESTIC);
                }
                ran?
            }
            None => {
                self.restic_in(op, copy.as_deref(), target, &args, Some(&mut on_json), None)
                    .await?
            }
        };
        let missing = plan.paths.iter().filter(|p| !present.contains(p)).count();
        op.summary(|summary| {
            if file_errors > 0 {
                summary.insert("file_errors".into(), json!(file_errors));
            }
            if missing > 0 {
                summary.insert("missing_paths".into(), json!(missing));
            }
        });
        if exit_code == EXIT_INCOMPLETE || missing > 0 {
            let text = if file_errors > 0 {
                format!("{file_errors} files could not be read")
            } else {
                "some paths are missing".to_string()
            };
            op.warn("backup_incomplete", &text);
        }
        Ok(())
    }

    /// One run of restic backup of a plan's database: its dump, streamed into the repository
    /// as one file (Database::file_name). A dump that fails saves nothing.
    async fn backup_dump(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        let db = &plan.database;
        let password = self.store.vault().db_password(&plan.id).to_string();
        let redact = Redactor::new(vec![password.clone()]);
        let dump = crate::dbdump::command(db, &password, &self.store.dump_programs())
            .map_err(|err| OpError::failed(err.code, &err.text))?;
        let what = if db.name.is_empty() {
            "every database".to_string()
        } else {
            db.name.clone()
        };
        let place = if db.container.is_empty() {
            String::new()
        } else {
            format!(" in {}", db.container)
        };
        self.log(
            op,
            &format!("Dumping {what} ({}{place}) into {}", db.kind, db.file_name()),
            SOURCE_RESTIC,
        );
        let mut args = vec![
            "backup".to_string(),
            "--json".into(),
            format!("--host={}", self.host),
            format!("--tag={}", plan.tag()),
            format!("--compression={}", repo.compression),
        ];
        args.extend(plan.tags.iter().map(|t| format!("--tag={t}")));
        args.extend(["--stdin".to_string(), format!("--stdin-filename={}", db.file_name())]);
        let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
            Some("status") => op.progress(progress_of(data)),
            Some("summary") => op.summary(|summary| summary.extend(pick(data, SUMMARY_KEYS))),
            _ => {}
        };
        let mut on_text = |text: &str| self.log(op, text, SOURCE_RESTIC);
        let outcome = self
            .restic
            .run_fed(target, &args, Some(&mut on_json), Some(&mut on_text), &dump, &op.cancel)
            .await
            .map_err(|err| {
                if err.code.starts_with("dump_") {
                    // A database that does not answer may answer at the next try.
                    OpError::Failed {
                        code: err.code.clone(),
                        text: redact.apply(&err.text),
                        retry: err.code == "dump_failed",
                    }
                } else {
                    OpError::from(err)
                }
            })?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::Failed {
                code: code_of(outcome.exit_code, "restic_failed"),
                text: outcome.error_text(),
                retry: outcome.exit_code != EXIT_NO_REPO && outcome.exit_code != EXIT_WRONG_PASSWORD,
            });
        }
        Ok(())
    }

    /// Retention on the repository, then copy to each replica and retention there; a replica's failure is a warning.
    async fn after_backup(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        let forget = plan.forget && !self.protect_snapshots;
        if forget && self.keeps_all(repo).is_some() {
            self.log(
                op,
                &format!("Retention not applied in {}: its storage is append-only", repo.name),
                SOURCE_RESTIC,
            );
        } else if forget {
            let _alone = self.exclusive(&repo.id, &op.cancel).await?;
            op.phase("retention");
            let removed = self.forget(op, plan, repo, target).await?;
            op.summary(|s| {
                s.insert("forgot".into(), json!(removed));
            });
        }
        self.save_config(op, repo, target).await?;
        self.measure(op, repo, target).await?;
        let mut replicas = Vec::new();
        for replica_id in plan.replicas.iter().map(|r| &r.id) {
            // A copy on a disk that is away waits for it to be plugged in: not a failure.
            if let Some(name) = self.waits_for_disk(replica_id) {
                self.log(
                    op,
                    &format!("Not copied to {name}: its disk is not plugged in"),
                    SOURCE_RESTIC,
                );
                replicas.push(json!({"repo": replica_id, "ok": true, "waiting": "disk_absent"}));
                continue;
            }
            let result = async {
                if let Some(name) = self.disk_not_mounted(replica_id).await {
                    return Err(OpError::failed("disk_not_mounted", &name));
                }
                let (replica, mut replica_target) = self.repo(replica_id)?;
                replica_target.low_priority = plan.low_priority;
                self.wake(op, &replica.storage).await;
                {
                    let _slot = self.slot(BACKUP, &[&repo.storage, &replica.storage], &op.cancel).await?;
                    let _shared = self.shared(&[&repo.id, &replica.id], &op.cancel).await?;
                    let conflict: Vec<&String> = replica_target
                        .env
                        .iter()
                        .filter(|(n, v)| target.env.get(*n).is_some_and(|w| w != *v))
                        .map(|(n, _)| n)
                        .collect();
                    if !conflict.is_empty() {
                        let names: Vec<&str> = conflict.iter().map(|n| n.as_str()).collect();
                        return Err(OpError::failed("replica_env_conflict", &names.join(", ")));
                    }
                    op.phase("replicas");
                    self.log(op, &format!("Copying to {}", replica.name), SOURCE_RESTIC);
                    self.restic(
                        op,
                        &replica_target,
                        &["copy".to_string(), format!("--tag={}", plan.tag())],
                        None,
                        Some(target),
                    )
                    .await?;
                }
                if forget && self.keeps_all(&replica).is_none() {
                    let _alone = self.exclusive(&replica.id, &op.cancel).await?;
                    self.forget(op, plan, &replica, &replica_target).await?;
                }
                self.save_config(op, &replica, &replica_target).await?;
                self.tested(&replica, true, "").await;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => replicas.push(json!({"repo": replica_id, "ok": true})),
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                Err(err) => {
                    self.log(op, &format!("Replica {replica_id} failed: {}", err.text()), SOURCE_RESTIC);
                    replicas.push(json!({"repo": replica_id, "ok": false, "code": err.code()}));
                    op.warn("replica_failed", err.text());
                }
            }
        }
        if !replicas.is_empty() {
            op.summary(|s| {
                s.insert("replicas".into(), Value::Array(replicas));
            });
        }
        Ok(())
    }

    /// The size of the repository after a backup (restic stats --mode raw-data, which reads the
    /// index only), in the summary (repo_size, repo_uncompressed) and in history.db's meta
    /// "stats:<repo>": the page draws the use of each storage over time from it. Only a cancel
    /// is an error; a failure is logged.
    async fn measure(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<()> {
        op.phase("size");
        let found = {
            let _shared = self.shared(&[&repo.id], &op.cancel).await?;
            self.restic.json(target, &["stats", "--mode=raw-data"], &op.cancel).await
        };
        match found {
            Ok(data) => {
                let mut stored = pick(
                    &data,
                    &[
                        "total_size",
                        "total_uncompressed_size",
                        "snapshots_count",
                        "compression_ratio",
                    ],
                );
                stored.insert("at".into(), json!(history::now()));
                op.summary(|s| {
                    s.insert("repo_size".into(), data.get("total_size").cloned().unwrap_or(Value::Null));
                    s.insert(
                        "repo_uncompressed".into(),
                        data.get("total_uncompressed_size").cloned().unwrap_or(Value::Null),
                    );
                });
                let history = Arc::clone(&self.history);
                let key = format!("stats:{}", repo.id);
                let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(stored).to_string())).await;
                Ok(())
            }
            Err(err) if err.is_cancelled() => Err(OpError::Cancelled),
            Err(err) => {
                self.log(op, &format!("Cannot measure the repository: {}", err.text), SOURCE_RESTIC);
                Ok(())
            }
        }
    }

    /// Save the configuration bundle in a repository opened with the global key, when it changed
    /// since the last one saved there, and keep the last CONFIG_KEEP. Only a cancel is an error;
    /// a failure is a warning.
    async fn save_config(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<()> {
        if repo.own_key {
            return Ok(());
        }
        let bundle = recovery::bundle(&self.store.config(), &self.store.vault(), &self.host);
        let fingerprint = bundle["fingerprint"].as_str().unwrap_or_default().to_string();
        let key = format!("config_saved:{}", repo.id);
        let history = Arc::clone(&self.history);
        let lookup = key.clone();
        let saved = tokio::task::spawn_blocking(move || history.get_meta(&lookup))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        if saved.as_deref() == Some(fingerprint.as_str()) {
            return Ok(());
        }
        op.phase("configuration");
        let global_key = target.password.clone();
        let result = async {
            let sealed = tokio::task::spawn_blocking(move || recovery::seal(&bundle, &global_key).to_string())
                .await
                .map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
            {
                let _shared = self.shared(&[&repo.id], &op.cancel).await?;
                let args = vec![
                    "backup".to_string(),
                    "--stdin".into(),
                    format!("--stdin-filename={}", recovery::BUNDLE_FILE),
                    format!("--tag={CONFIG_TAG}"),
                    format!("--host={}", self.host),
                ];
                let outcome = self.restic.run_input(target, &args, sealed.into_bytes(), &op.cancel).await?;
                if outcome.exit_code != EXIT_OK {
                    return Err(OpError::failed(
                        &code_of(outcome.exit_code, "config_backup_failed"),
                        &outcome.error_text(),
                    ));
                }
            }
            if self.keeps_all(repo).is_none() {
                let _alone = self.exclusive(&repo.id, &op.cancel).await?;
                let args = vec![
                    "forget".to_string(),
                    format!("--tag={CONFIG_TAG}"),
                    "--group-by=".into(),
                    format!("--keep-last={CONFIG_KEEP}"),
                ];
                let outcome = self.restic.run(target, &args, None, None, None, true, &op.cancel).await?;
                if outcome.exit_code != EXIT_OK {
                    return Err(OpError::failed(
                        &code_of(outcome.exit_code, "config_backup_failed"),
                        &outcome.error_text(),
                    ));
                }
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                let history = Arc::clone(&self.history);
                let stored = tokio::task::spawn_blocking(move || history.set_meta(&key, &fingerprint)).await;
                if !matches!(stored, Ok(Ok(()))) {
                    self.logs
                        .add(SOURCE_RESTIC, &format!("#{} cannot note the configuration saved", op.id));
                }
                self.log(op, &format!("Configuration saved in {}", repo.name), SOURCE_RESTIC);
                Ok(())
            }
            Err(OpError::Cancelled) => Err(OpError::Cancelled),
            Err(err) => {
                self.log(
                    op,
                    &format!("Configuration not saved in {}: {}", repo.name, err.text()),
                    SOURCE_RESTIC,
                );
                op.warn("config_backup_failed", err.text());
                Ok(())
            }
        }
    }

    /// restic forget with the plan's retention, on its snapshots only; how many were removed.
    /// With deletions that wait (or some written down before), delayed_forget does it.
    async fn forget(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<u64> {
        let delay = self.delete_delay();
        if delay > 0 || self.deletions.has(&repo.id) {
            return self.delayed_forget(op, plan, repo, target, delay).await;
        }
        let mut args = vec![
            "forget".to_string(),
            "--json".into(),
            format!("--tag={}", plan.tag()),
            "--group-by=".into(),
            // A pinned snapshot is kept, whatever the counts.
            format!("--keep-tag={PIN_TAG}"),
        ];
        args.extend(plan.retention.args());
        let mut on_text = |text: &str| self.log(op, text, SOURCE_RESTIC);
        let outcome = self
            .restic
            .run(target, &args, None, Some(&mut on_text), None, true, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(
                &code_of(outcome.exit_code, "forget_failed"),
                &outcome.error_text(),
            ));
        }
        let groups: Value = serde_json::from_slice(&outcome.stdout).unwrap_or(Value::Null);
        let removed: u64 = groups.as_array().map_or(0, |groups| {
            groups
                .iter()
                .map(|g| g.get("remove").and_then(Value::as_array).map_or(0, |r| r.len() as u64))
                .sum()
        });
        self.log(op, &format!("Retention: {removed} snapshots removed"), SOURCE_RESTIC);
        Ok(removed)
    }

    /// The retention when deletions wait: what restic would remove (a dry run) is written
    /// down, due delay hours from now; only what waited its time, and was not kept, is
    /// forgotten. How many were removed; the summary says how many wait.
    async fn delayed_forget(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target, delay: i64) -> OpResult<u64> {
        let mut args = vec![
            "forget".to_string(),
            "--json".into(),
            "--dry-run".into(),
            format!("--tag={}", plan.tag()),
            "--group-by=".into(),
            // A pinned snapshot is kept, whatever the counts.
            format!("--keep-tag={PIN_TAG}"),
        ];
        args.extend(plan.retention.args());
        let outcome = self.restic.run(target, &args, None, None, None, true, &op.cancel).await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(
                &code_of(outcome.exit_code, "forget_failed"),
                &outcome.error_text(),
            ));
        }
        let groups: Value = serde_json::from_slice(&outcome.stdout).unwrap_or(Value::Null);
        let remove: Vec<String> = groups
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|g| g.get("remove").and_then(Value::as_array))
            .flatten()
            .filter_map(|s| s.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        let now = now_seconds();
        let marked = self
            .deletions
            .retention(&repo.id, &plan.id, &remove, now, delay)
            .await
            .map_err(|failure| OpError::failed(failure.code, &failure.text))?;
        if !marked.now.is_empty() {
            let mut args = vec!["forget".to_string(), "--".into()];
            args.extend(marked.now.iter().cloned());
            self.restic(op, target, &args, None, None).await?;
            if let Err(err) = self.deletions.done(&repo.id, &marked.now).await {
                self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_RESTIC);
            }
        }
        let removed = marked.now.len() as u64;
        let text = match marked.next {
            Some(next) => format!(
                "Retention: {removed} snapshots removed, {} waiting to be deleted (the first after {})",
                marked.waiting,
                local_time(next)
            ),
            None => format!("Retention: {removed} snapshots removed"),
        };
        self.log(op, &text, SOURCE_RESTIC);
        if marked.added > 0 && delay > 0 {
            self.delayed(repo, marked.added, now + delay * 3600);
        }
        op.summary(|s| {
            s.insert("delayed".into(), json!(marked.waiting));
        });
        Ok(removed)
    }

    /// Of the snapshots ids that a queued deletion names, those still to delete: their wait
    /// is over, nobody kept them, and they are in the repository (the deletions of those
    /// gone end here).
    async fn chosen_due(&self, op: &Operation, repo: &Repo, target: &Target, ids: &[String]) -> OpResult<Vec<String>> {
        let due: Vec<String> = self
            .deletions
            .chosen_due(&repo.id, now_seconds())
            .into_iter()
            .filter(|d| ids.iter().any(|i| same_snapshot(d, i)))
            .collect();
        if due.is_empty() {
            return Ok(due);
        }
        let listed = self.restic.json(target, &["snapshots"], &op.cancel).await?;
        // A pinned snapshot is not deleted: its deletion ends here, as that of one gone.
        let there: Vec<&str> = listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| !is_pinned(s))
            .filter_map(|s| s.get("id").and_then(Value::as_str))
            .collect();
        let (present, gone): (Vec<String>, Vec<String>) =
            due.into_iter().partition(|d| there.iter().any(|t| same_snapshot(d, t)));
        if !gone.is_empty() {
            self.log(
                op,
                &format!("{} snapshots to delete are no longer there, or are pinned", gone.len()),
                SOURCE_RESTIC,
            );
            if let Err(err) = self.deletions.done(&repo.id, &gone).await {
                self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_RESTIC);
            }
        }
        Ok(present)
    }

    // ---- other operations ----

    /// forget with a plan's retention, alone; or of the snapshots chosen in the page (params
    /// snapshots), at once, or when they waited their time (params delayed: those not kept).
    async fn forget_op(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let params = lock(&op.params).clone();
        let chosen: Option<Vec<String>> = params
            .get("snapshots")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect());
        if let Some(ids) = chosen {
            let delayed = params.get("delayed").and_then(Value::as_bool).unwrap_or(false);
            // Deletions wait: one chosen in the page is written down first (the API does).
            if !delayed && self.delete_delay() > 0 {
                return Err(OpError::failed("deletions_delayed", ""));
            }
            let (repo, target) = self.repo(&op.repo)?;
            if let Some(code) = self.keeps_all(&repo) {
                return Err(OpError::failed(code, ""));
            }
            let _alone = self.exclusive(&repo.id, &op.cancel).await?;
            self.start(op);
            let ids = if delayed {
                self.chosen_due(op, &repo, &target, &ids).await?
            } else {
                let listed = self.restic.json(&target, &["snapshots"], &op.cancel).await?;
                let pinned = listed.as_array().into_iter().flatten().any(|s| {
                    is_pinned(s)
                        && s.get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| ids.iter().any(|i| same_snapshot(i, id)))
                });
                if pinned {
                    return Err(OpError::failed("snapshot_pinned", ""));
                }
                ids
            };
            if !ids.is_empty() {
                let mut args = vec!["forget".to_string(), "--".into()];
                args.extend(ids.iter().cloned());
                self.restic(op, &target, &args, None, None).await?;
                if let Err(err) = self.deletions.done(&repo.id, &ids).await {
                    self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_RESTIC);
                }
            }
            op.summary(|s| {
                s.insert("forgot".into(), json!(ids.len()));
            });
            return Ok(());
        }
        let plan = self
            .store
            .config()
            .plan(op.plan.as_deref().unwrap_or_default())
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        // A plan kept forever has counts saved for a change of mind, never to be applied.
        if !plan.forget {
            return Err(OpError::failed("retention_forever", ""));
        }
        if plan.retention.empty() {
            return Err(OpError::failed("retention_empty", ""));
        }
        let (repo, target) = self.repo(&op.repo)?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        let _alone = self.exclusive(&repo.id, &op.cancel).await?;
        self.start(op);
        let removed = self.forget(op, &plan, &repo, &target).await?;
        op.summary(|s| {
            s.insert("forgot".into(), json!(removed));
        });
        Ok(())
    }

    /// Pin or unpin a snapshot (params snapshot, pinned): the tag config::PIN_TAG is added
    /// to it, or taken away, in the repository asked and in the others of its plan, where
    /// the same backup was copied.
    ///
    /// restic writes a snapshot with another tag as a new one (a new ID, its first ID kept
    /// as "original") and removes the old; a copy keeps the first ID of its source the same
    /// way. So the same backup is found in each repository by that first ID. A replica left
    /// as it was would get the snapshot copied again at the next backup, as a second one.
    /// A repository that cannot be changed now (its storage refuses deletions, its disk is
    /// away, it does not answer) is a warning, never a failure of the one asked.
    async fn pin(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let params = lock(&op.params).clone();
        let pinned = params.get("pinned").and_then(Value::as_bool).unwrap_or(true);
        let asked = snapshot_id(params.get("snapshot").and_then(Value::as_str))
            .filter(|id| id != "latest")
            .ok_or_else(|| OpError::failed("snapshot_invalid", ""))?;
        let (repo, target) = self.repo(&op.repo)?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        let first = {
            let _alone = self.exclusive(&repo.id, &op.cancel).await?;
            self.start(op);
            let listed = self.restic.json(&target, &["snapshots"], &op.cancel).await?;
            let found = listed
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| {
                    s.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| same_snapshot(id, &asked))
                })
                .cloned()
                .ok_or_else(|| OpError::failed("snapshot_unknown", &asked))?;
            // The configuration's own snapshots are not a plan's: nothing to keep or let go.
            if has_tag(&found, CONFIG_TAG) {
                return Err(OpError::failed("snapshot_invalid", ""));
            }
            let first = first_id(&found).to_string();
            self.set_pin(op, &target, &[found], pinned).await?;
            first
        };
        let mut changed = 1;
        let others: Vec<Repo> = self
            .store
            .config()
            .repos
            .iter()
            .filter(|r| r.plan == repo.plan && r.id != repo.id)
            .cloned()
            .collect();
        for other in others {
            let result = async {
                if let Some(name) = self.waits_for_disk(&other.id) {
                    return Err(OpError::failed("disk_absent", &name));
                }
                if let Some(code) = self.keeps_all(&other) {
                    return Err(OpError::failed(code, ""));
                }
                let (other, other_target) = self.repo(&other.id)?;
                self.wake(op, &other.storage).await;
                let _alone = self.exclusive(&other.id, &op.cancel).await?;
                let listed = self.restic.json(&other_target, &["snapshots"], &op.cancel).await?;
                let same: Vec<Value> = listed
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| first_id(s) == first && !has_tag(s, CONFIG_TAG))
                    .cloned()
                    .collect();
                self.set_pin(op, &other_target, &same, pinned).await?;
                Ok(same.len())
            }
            .await;
            match result {
                Ok(count) => changed += count,
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                Err(err) => {
                    self.log(
                        op,
                        &format!("Not done in {}: {} {}", other.name, err.code(), err.text()),
                        SOURCE_RESTIC,
                    );
                    op.warn("pin_replica_failed", &other.name);
                }
            }
        }
        op.summary(|s| {
            s.insert("pinned".into(), json!(pinned));
            s.insert("snapshots".into(), json!(changed));
        });
        Ok(())
    }

    /// Make the plan's own the snapshots of its repository that it did not make (those of an
    /// imported repository): its tag is added to them, and the tag of another QuickRest
    /// plan taken away, so its retention counts them and its copies take them. Until then
    /// they are left alone: no retention removes them. How many, in the summary.
    ///
    /// restic writes each again with a new ID and removes the old, so nothing is adopted
    /// where nothing may be removed. The configuration's own snapshots are no plan's.
    async fn adopt(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, target) = self.repo(&op.repo)?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        let tag = format!("{}{}", config::PLAN_TAG_PREFIX, repo.plan);
        let _alone = self.exclusive(&repo.id, &op.cancel).await?;
        self.start(op);
        let listed = self.restic.json(&target, &["snapshots"], &op.cancel).await?;
        let others: Vec<&Value> = listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| !has_tag(s, CONFIG_TAG) && !has_tag(s, &tag))
            .collect();
        // The tags of plans that are no more (another install's), taken away with it.
        let mut stale: Vec<&str> = others
            .iter()
            .filter_map(|s| s.get("tags").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .filter(|t| t.starts_with(config::PLAN_TAG_PREFIX))
            .collect();
        stale.sort_unstable();
        stale.dedup();
        let ids: Vec<&str> = others.iter().filter_map(|s| s.get("id").and_then(Value::as_str)).collect();
        for chunk in ids.chunks(ADOPT_CHUNK) {
            let mut args = vec!["tag".to_string(), format!("--add={tag}")];
            args.extend(stale.iter().map(|t| format!("--remove={t}")));
            args.push("--".into());
            args.extend(chunk.iter().map(|id| (*id).to_string()));
            self.restic(op, &target, &args, None, None).await?;
        }
        self.log(op, &format!("{} snapshots are now the plan's", ids.len()), SOURCE_RESTIC);
        op.summary(|s| {
            s.insert("adopted".into(), json!(ids.len()));
        });
        Ok(())
    }

    /// Add the pin tag to snapshots of a repository, or take it away; those that have it
    /// already (or not) are left as they are, so their IDs do not change for nothing.
    async fn set_pin(&self, op: &Operation, target: &Target, snapshots: &[Value], pinned: bool) -> OpResult<()> {
        let ids: Vec<String> = snapshots
            .iter()
            .filter(|s| is_pinned(s) != pinned)
            .filter_map(|s| s.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "tag".to_string(),
            format!("--{}={PIN_TAG}", if pinned { "add" } else { "remove" }),
            "--".into(),
        ];
        args.extend(ids);
        self.restic(op, target, &args, None, None).await?;
        Ok(())
    }

    /// prune or unlock: one restic command on the repository, held alone.
    async fn simple(&self, op: &Operation, kind: &str, args: &[&str], record: bool) -> OpResult<()> {
        let (repo, target) = self.repo(&op.repo)?;
        {
            let _slot = self.slot(kind, &[&repo.storage], &op.cancel).await?;
            let _alone = self.exclusive(&repo.id, &op.cancel).await?;
            self.start(op);
            let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
            self.restic(op, &target, &args, None, None).await?;
        }
        if record {
            self.tested(&repo, true, "").await;
        }
        Ok(())
    }

    /// Wake the machine of a repository's storage before the operation uses it (wake).
    async fn wake_repo(&self, op: &Operation, repo_id: &str) {
        let storage = self.store.config().repo(repo_id).map(|r| r.storage.clone());
        if let Some(storage) = storage {
            self.wake(op, &storage).await;
        }
    }

    /// Wake the machine of a storage (Wake-on-LAN) before the operation uses it, when it has a
    /// MAC and was not woken in the last WAKE_FRESH, and wait until it answers (at most its
    /// wake_wait). A machine that does not answer is logged; the operation goes on and fails
    /// if it must. Every storage an operation uses is woken: its repository's, the one a plan
    /// reads its files from, and each replica's.
    async fn wake(&self, op: &Operation, storage_id: &str) {
        let Some(storage) = self.store.config().storage(storage_id).cloned() else {
            return;
        };
        let Some(mac) = crate::wake::parse_mac(&storage.wake_mac) else {
            return;
        };
        if lock(&self.woken).get(&storage.id).is_some_and(|at| at.elapsed() < WAKE_FRESH) {
            return;
        }
        let broadcast = storage.wake_broadcast.parse().unwrap_or(std::net::Ipv4Addr::BROADCAST);
        if let Err(err) = crate::wake::send(mac, broadcast) {
            self.log(op, &format!("Cannot wake {}: {err}", storage.name), SOURCE_RESTIC);
            return;
        }
        self.log(op, &format!("Waking {} ({})", storage.name, storage.wake_mac), SOURCE_RESTIC);
        let wait = Duration::from_secs(u64::try_from(storage.wake_wait).unwrap_or(0));
        if crate::wake::wait_for(storage.wake_address(), wait, &op.cancel).await {
            lock(&self.woken).insert(storage.id.clone(), std::time::Instant::now());
            self.log(op, &format!("{} is awake", storage.name), SOURCE_RESTIC);
        } else {
            self.log(
                op,
                &format!("{} did not answer within {}s", storage.name, storage.wake_wait),
                SOURCE_RESTIC,
            );
        }
    }

    /// A prune, rewriting at most the plan's budget (the rest waits for the next prune).
    async fn prune(&self, op: &Operation) -> OpResult<()> {
        if let Some(code) = self.store.config().repo(&op.repo).and_then(|r| self.keeps_all(r)) {
            return Err(OpError::failed(code, ""));
        }
        let budget = self.store.config().repo(&op.repo).map_or(0, |r| r.prune_budget);
        let args = prune_args(budget);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.simple(op, PRUNE, &args, true).await
    }

    /// The maintenance of a repository on an append-only storage: the plan's retention and a
    /// prune, through a login that may delete, typed in the page and kept in memory only. A
    /// REST server is reached at the maintenance address (a second server without
    /// --append-only) with that login; an rclone storage with the options typed over its own
    /// (RCLONE_CONFIG_<REMOTE>_<OPTION>, which rclone reads before rclone.conf).
    async fn maintain(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, mut target) = self.repo(&op.repo)?;
        let config = self.store.config();
        let storage = config
            .storage(&repo.storage)
            .cloned()
            .ok_or_else(|| OpError::failed("storage_unknown", ""))?;
        let plan = config
            .plan(&repo.plan)
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        let params = lock(&op.params).clone();
        let login: BTreeMap<String, String> = params
            .get("login")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let login = self.maintenance_login(&storage, login).await?;
        maintenance_target(
            &storage,
            &repo,
            &mut target,
            params.get("address").and_then(Value::as_str),
            &login,
        )?;
        let retention =
            params.get("retention").and_then(Value::as_bool).unwrap_or(false) && plan.forget && !plan.retention.empty();
        let prune = params.get("prune").and_then(Value::as_bool).unwrap_or(false);
        let _slot = self.slot(PRUNE, &[&repo.storage], &op.cancel).await?;
        let _alone = self.exclusive(&repo.id, &op.cancel).await?;
        self.start(op);
        self.log(
            op,
            &format!("Maintenance of {} with a login typed now", repo.name),
            SOURCE_RESTIC,
        );
        if retention {
            op.phase("retention");
            let removed = self.forget(op, &plan, &repo, &target).await?;
            op.summary(|s| {
                s.insert("forgot".into(), json!(removed));
            });
        }
        if prune {
            op.phase("prune");
            self.restic(op, &target, &prune_args(repo.prune_budget), None, None).await?;
        }
        Ok(())
    }

    /// The login typed for a maintenance as the storage's programs want it: for an rclone
    /// storage, each option rclone keeps obscured (its passwords: SFTP's, WebDAV's, SMB's)
    /// is obscured. rclone reveals such a value wherever it reads it, its environment
    /// included: given as typed, the login would never work.
    async fn maintenance_login(
        &self,
        storage: &crate::config::Storage,
        mut login: BTreeMap<String, String>,
    ) -> OpResult<BTreeMap<String, String>> {
        if storage.kind != "rclone" {
            return Ok(login);
        }
        for (name, value) in &mut login {
            if value.is_empty() || !crate::providers::obscured(&storage.rclone_type, name) {
                continue;
            }
            let (rclone, _) = self
                .sources
                .get()
                .ok_or_else(|| OpError::failed("rclone_failed", "rclone is not set"))?;
            *value = rclone
                .obscure(value)
                .await
                .map_err(|err| OpError::failed(err.code, "rclone cannot obscure the password typed"))?;
        }
        Ok(login)
    }

    /// A command of the restic console on a repository, alone on it. The words are checked
    /// again here, whoever queued them. Its output goes to the operation's log only (the
    /// last LOG_LINES lines), not to QuickRest's log: a listing can be long.
    async fn command(&self, op: &Operation) -> OpResult<()> {
        let words: Vec<String> = lock(&op.params)
            .get("args")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let (args, writes) = crate::console::check_command(&words).map_err(|code| OpError::failed(code, ""))?;
        // PROTECT_SNAPSHOTS: nothing from the console changes the snapshots either.
        if writes && self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, target) = self.repo(&op.repo)?;
        if writes && let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        // Deletions wait: the console deletes no snapshot, it would not wait.
        if crate::console::deletes_snapshots(&args) && self.delete_delay() > 0 {
            return Err(OpError::failed("deletions_delayed", ""));
        }
        // A prune or a check typed here keeps to the storage's places, as a queued one does.
        let heavy = if crate::console::is_heavy(&args) { PRUNE } else { COMMAND };
        let _slot = self.slot(heavy, &[&repo.storage], &op.cancel).await?;
        let _alone = self.exclusive(&repo.id, &op.cancel).await?;
        self.start(op);
        self.log(op, &format!("$ restic {}", args.join(" ")), SOURCE_RESTIC);
        let mut on_text = |text: &str| lock(&op.state).push_log(text, true);
        let outcome = self
            .restic
            .run(&target, &args, None, Some(&mut on_text), None, false, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::Failed {
                code: code_of(outcome.exit_code, "restic_failed"),
                text: outcome.error_text(),
                retry: false,
            });
        }
        Ok(())
    }

    /// restic check, reading the share of the data the repository asks for; with "*/m", the
    /// slice after the last one checked whole (history.db's meta "check_slice:<repo>").
    async fn check(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(&op.repo)?;
        let mut args = vec!["check".to_string()];
        let mut slice = None;
        if let Some(slices) = repo.check_subset.strip_prefix("*/").and_then(|m| m.parse::<u64>().ok()) {
            let history = Arc::clone(&self.history);
            let key = format!("check_slice:{}", repo.id);
            let last = tokio::task::spawn_blocking(move || history.get_meta(&key))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
            let next = last % slices + 1;
            slice = Some(next);
            args.push(format!("--read-data-subset={next}/{slices}"));
            op.summary(|s| {
                s.insert("slice".into(), json!(format!("{next}/{slices}")));
            });
        } else if !repo.check_subset.is_empty() {
            args.push(format!("--read-data-subset={}", repo.check_subset));
        }
        {
            let _slot = self.slot(CHECK, &[&repo.storage], &op.cancel).await?;
            let _alone = self.exclusive(&repo.id, &op.cancel).await?;
            self.start(op);
            self.restic(op, &target, &args, None, None).await?;
        }
        if let Some(next) = slice {
            let history = Arc::clone(&self.history);
            let key = format!("check_slice:{}", repo.id);
            let saved = tokio::task::spawn_blocking(move || history.set_meta(&key, &next.to_string())).await;
            if !matches!(saved, Ok(Ok(()))) {
                self.logs
                    .add(SOURCE_RESTIC, &format!("#{} cannot save the slice checked", op.id));
            }
        }
        self.tested(&repo, true, "").await;
        Ok(())
    }

    /// restic stats in raw-data mode: the size the repository takes.
    async fn stats(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(&op.repo)?;
        let data = {
            let _shared = self.shared(&[&repo.id], &op.cancel).await?;
            self.start(op);
            self.restic.json(&target, &["stats", "--mode=raw-data"], &op.cancel).await?
        };
        let summary = pick(
            &data,
            &[
                "total_size",
                "total_uncompressed_size",
                "snapshots_count",
                "compression_ratio",
                "total_blob_count",
            ],
        );
        let mut stored = summary.clone();
        stored.insert("at".into(), json!(history::now()));
        op.summary(|s| *s = summary);
        let history = Arc::clone(&self.history);
        let key = format!("stats:{}", repo.id);
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(stored).to_string())).await;
        self.measure_space(&repo.storage).await;
        Ok(())
    }

    /// Ask an rclone storage how much room it has (rclone about), at most every SPACE_EVERY,
    /// for the forecast of when it is full: kept in history.db as space:<storage>, with when.
    /// A backend that cannot tell, or a failure, leaves the last measure as it is.
    async fn measure_space(&self, storage: &str) {
        let Some((rclone, _)) = self.sources.get().cloned() else {
            return;
        };
        let Some(remote) = self.store.config().remote(storage).cloned() else {
            return;
        };
        let key = format!("space:{storage}");
        let history = Arc::clone(&self.history);
        let read = key.clone();
        let last = tokio::task::spawn_blocking(move || history.get_meta(&read))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if last
            .and_then(|l| l.get("at").and_then(Value::as_f64))
            .is_some_and(|at| history::now() - at < SPACE_EVERY)
        {
            return;
        }
        let Ok(mut space) = rclone.about(&remote).await else {
            return;
        };
        space.insert("at".into(), json!(history::now()));
        let history = Arc::clone(&self.history);
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(space).to_string())).await;
    }

    /// restic restore of paths of a snapshot into a new folder inside a restore root.
    async fn restore(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(&op.repo)?;
        let params = lock(&op.params).clone();
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let (snapshot, root, name) = (text("snapshot"), text("root"), text("name"));
        let paths: Vec<String> = params
            .get("paths")
            .and_then(Value::as_array)
            .map(|p| p.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        for path in &paths {
            if config::clean_path(path).as_deref() != Some(path.as_str()) || path.contains(PATTERN_CHARS) {
                return Err(OpError::failed("restore_path_invalid", path));
            }
        }
        let roots = self.store.roots.restore.clone();
        let folder = tokio::task::spawn_blocking(move || paths::restore_target(&root, &name, &roots))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))??;
        let shown = folder.to_string_lossy().into_owned();
        op.summary(|s| {
            s.insert("target".into(), json!(shown));
        });
        let mut args = vec!["restore".to_string(), "--json".into(), format!("--target={shown}")];
        args.extend(paths.iter().filter(|p| *p != "/").map(|p| format!("--include={p}")));
        args.extend(config::latest_filter(&snapshot, &repo.plan));
        args.push("--".into());
        args.push(snapshot);
        let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
            Some("status") => op.progress(progress_of(data)),
            Some("summary") => op.summary(|s| {
                for (key, value) in data.as_object().into_iter().flatten().filter(|(k, _)| *k != "message_type") {
                    s.insert(key.clone(), value.clone());
                }
            }),
            _ => {}
        };
        let _shared = self.shared(&[&repo.id], &op.cancel).await?;
        self.start(op);
        self.restic(op, &target, &args, Some(&mut on_json), None).await?;
        Ok(())
    }

    /// Change the key of a repository: restic key passwd with the new one (params new).
    async fn key(&self, op: &Operation) -> OpResult<()> {
        let repo = self
            .store
            .config()
            .repo(&op.repo)
            .cloned()
            .ok_or_else(|| OpError::failed("repo_unknown", ""))?;
        // Opened with the key in force now: the vault changes only once this succeeded (keys.rs).
        let target = self.store.target(&repo, None)?;
        let new = lock(&op.params)
            .get("new")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let _alone = self.exclusive(&repo.id, &op.cancel).await?;
        self.start(op);
        std::fs::create_dir_all(&self.tmp_dir).map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        // A new file with a random name, mode 0600, removed when this ends (the drop).
        let mut file = tempfile::Builder::new()
            .prefix(".key-")
            .tempfile_in(&self.tmp_dir)
            .map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        file.write_all(new.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        let args = vec![
            "key".to_string(),
            "passwd".into(),
            format!("--new-password-file={}", file.path().display()),
        ];
        let result = self.restic(op, &target, &args, None, None).await;
        drop(file);
        *lock(&op.params) = Value::Null;
        result.map(|_| ())
    }

    /// A restore test of the plan's newest snapshot in a repository: see the module's notes.
    async fn verify(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(&op.repo)?;
        let _slot = self.slot(VERIFY, &[&repo.storage], &op.cancel).await?;
        let _shared = self.shared(&[&repo.id], &op.cancel).await?;
        self.start(op);
        let tag = format!("--tag={}{}", config::PLAN_TAG_PREFIX, repo.plan);
        let found = self
            .restic
            .json(&target, &["snapshots", &tag, "--latest=1"], &op.cancel)
            .await?;
        let Some(snapshot) = found
            .as_array()
            .and_then(|l| l.last())
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return Err(OpError::failed("no_snapshot", ""));
        };
        // Choose VERIFY_FILES files at random as restic lists them (reservoir sampling).
        let mut seen: u64 = 0;
        let mut chosen: Vec<Value> = Vec::new();
        let mut on_json = |node: &Value| {
            let size = node.get("size").and_then(Value::as_u64).unwrap_or(0);
            if node.get("type").and_then(Value::as_str) != Some("file") || size > VERIFY_MAX_SIZE {
                return;
            }
            seen += 1;
            if chosen.len() < VERIFY_FILES {
                chosen.push(node.clone());
            } else {
                let pick = u64::from_le_bytes(random::bytes(8).try_into().unwrap_or_default()) % seen;
                if let Some(slot) = usize::try_from(pick).ok().and_then(|i| chosen.get_mut(i)) {
                    *slot = node.clone();
                }
            }
        };
        let args = vec!["ls".to_string(), "--json".into(), "--".into(), snapshot.clone()];
        let listed = self
            .restic
            .run(&target, &args, Some(&mut on_json), None, None, false, &op.cancel)
            .await?;
        if listed.exit_code != EXIT_OK {
            return Err(OpError::failed(
                &code_of(listed.exit_code, "restore_test_failed"),
                &listed.error_text(),
            ));
        }
        let roots = self.store.roots.backup.clone();
        let mut compared = 0;
        for (index, node) in chosen.iter().enumerate() {
            let path = node.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            let size = node.get("size").and_then(Value::as_u64).unwrap_or(0);
            op.progress(
                json!({"files_done": index, "total_files": chosen.len(), "current": path})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            );
            let args = vec!["dump".to_string(), "--".into(), snapshot.clone(), path.clone()];
            let (read, hash) = self.restic.dump_hash(&target, &args, &op.cancel).await?;
            if read != size {
                return Err(OpError::failed(
                    "restore_mismatch",
                    &format!("{path}: {read} bytes read back, {size} in the snapshot"),
                ));
            }
            let mtime = node.get("mtime").and_then(Value::as_str).unwrap_or_default().to_string();
            let source = (path.clone(), roots.clone());
            let live = tokio::task::spawn_blocking(move || unchanged_source_hash(&source.0, &source.1, size, &mtime))
                .await
                .map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
            if let Some(live) = live {
                if live != hash {
                    return Err(OpError::failed(
                        "restore_mismatch",
                        &format!("{path}: what was read back differs from the unchanged source"),
                    ));
                }
                compared += 1;
            }
        }
        let outcome = json!({
            "time": history::now(),
            "snapshot": snapshot,
            "files": chosen.len(),
            "compared": compared,
        });
        let summary = outcome.clone();
        op.summary(|s| {
            s.extend(summary.as_object().cloned().unwrap_or_default());
        });
        self.log(
            op,
            &format!(
                "Restore test: {} files read back, {compared} compared with their source",
                chosen.len()
            ),
            SOURCE_RESTIC,
        );
        let history = Arc::clone(&self.history);
        let key = format!("verified:{}", repo.id);
        let stored = tokio::task::spawn_blocking(move || history.set_meta(&key, &outcome.to_string())).await;
        if !matches!(stored, Ok(Ok(()))) {
            self.logs
                .add(SOURCE_RESTIC, &format!("#{} cannot record the restore test", op.id));
        }
        Ok(())
    }

    /// Add a recovery key to a repository that has none (restic key add), then save it in the
    /// vault. A key added whose save failed is a random one nobody knows: it opens nothing.
    async fn recovery(&self, op: &Operation) -> OpResult<()> {
        let repo = self
            .store
            .config()
            .repo(&op.repo)
            .cloned()
            .ok_or_else(|| OpError::failed("repo_unknown", ""))?;
        if !self.store.vault().recovery_key(&repo.id).is_empty() {
            op.summary(|s| {
                s.insert("added".into(), json!(false));
            });
            return Ok(());
        }
        let key = random::token(keys::GENERATED_LENGTH);
        let _shared = self.shared(&[&repo.id], &op.cancel).await?;
        // Opened with the key in force once the lock is held: a key change may have ended meanwhile.
        let target = self.store.target(&repo, None)?;
        self.start(op);
        std::fs::create_dir_all(&self.tmp_dir).map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        let mut file = tempfile::Builder::new()
            .prefix(".key-")
            .tempfile_in(&self.tmp_dir)
            .map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        file.write_all(key.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|err| OpError::failed("save_failed", &err.to_string()))?;
        let args = vec![
            "key".to_string(),
            "add".into(),
            "--user=recovery".into(),
            format!("--host={}", self.host),
            format!("--new-password-file={}", file.path().display()),
        ];
        let result = self.restic(op, &target, &args, None, None).await;
        drop(file);
        result?;
        self.store
            .set_recovery_key(&repo.id, &key)
            .await
            .map_err(|err| OpError::failed("save_failed", &format!("{err:?}")))?;
        self.log(op, "Recovery key added", SOURCE_RESTIC);
        op.summary(|s| {
            s.insert("added".into(), json!(true));
        });
        Ok(())
    }

    // ---- hooks and pings ----

    /// Run a hook program, without a shell, with what it may want to know in its environment.
    ///
    /// It never gets a secret: no key, no backend variable, no address of the vault.
    // The hook, what it runs for, and how it may be stopped: all needed, none worth a struct.
    #[allow(clippy::too_many_arguments)]
    async fn hook(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        name: &str,
        event: &str,
        error: &str,
        cancel: &CancellationToken,
        limit: Duration,
    ) -> OpResult<()> {
        let (folder, hook_name) = (self.store.hooks_dir.clone(), name.to_string());
        let path = tokio::task::spawn_blocking(move || paths::hook(&folder, &hook_name))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))?
            .map_err(|err| OpError::failed(err.code, name))?;
        let secrets = self.store.target(repo, None).map(|t| t.secrets()).unwrap_or_default();
        let error: String = Redactor::new(secrets).apply(error).chars().take(2000).collect();
        let (status, snapshot) = {
            let state = lock(&op.state);
            (
                state.row.status.clone(),
                state
                    .summary
                    .get("snapshot_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        let env = [
            (
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/sbin:/usr/bin:/sbin:/bin".into()),
            ),
            ("LANG", "C.UTF-8".into()),
            ("QUICKREST_EVENT", event.into()),
            ("QUICKREST_PLAN_ID", plan.id.clone()),
            ("QUICKREST_PLAN_NAME", plan.name.clone()),
            ("QUICKREST_REPO_NAME", repo.name.clone()),
            ("QUICKREST_OPERATION_ID", op.id.to_string()),
            ("QUICKREST_STATUS", status),
            ("QUICKREST_SNAPSHOT_ID", snapshot),
            ("QUICKREST_ERROR", error),
        ];
        self.log(op, &format!("Running the {event} hook {name}"), SOURCE_HOOK);
        let mut command = Command::new(&path);
        command
            .env_clear()
            .envs(env)
            .current_dir("/")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        new_session(&mut command);
        let mut child = command
            .spawn()
            .map_err(|err| OpError::failed("hook_failed", &format!("{name}: {err}")))?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let mut running = Running::new(child);
        let read = async {
            let lines = |stream| async move {
                let mut found = Vec::new();
                if let Some(stream) = stream {
                    let mut reader = BufReader::new(stream);
                    while let Ok(Some(Line::Text(text))) = next_line(&mut reader, 64 * 1024).await {
                        found.push(text);
                    }
                }
                found
            };
            let out = async {
                if let Some(stream) = stdout {
                    let mut reader = BufReader::new(stream);
                    while let Ok(Some(line)) = next_line(&mut reader, 64 * 1024).await {
                        if let Line::Text(text) = line {
                            self.log(op, &format!("[{name}] {text}"), SOURCE_HOOK);
                        }
                    }
                }
            };
            let ((), errors) = tokio::join!(out, lines(stderr));
            for text in errors {
                self.log(op, &format!("[{name}] {text}"), SOURCE_HOOK);
            }
            running.wait().await
        };
        let status = tokio::select! {
            status = tokio::time::timeout(limit, read) => status,
            () = cancel.cancelled() => {
                running.stop(Signal::SIGTERM).await;
                return Err(OpError::Cancelled);
            }
        };
        match status {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(OpError::failed(
                "hook_failed",
                &format!("{name} exited with code {}", status.code().unwrap_or(-1)),
            )),
            Ok(Err(err)) => Err(OpError::failed("hook_failed", &format!("{name}: {err}"))),
            Err(_) => {
                stop_child(running.child(), Signal::SIGKILL, Duration::from_secs(5)).await;
                Err(OpError::failed("hook_timeout", name))
            }
        }
    }

    /// Ping a plan's health check address; a failure is logged, never raised.
    async fn ping(&self, op: &Operation, url: &str, event: &str, body: &str) {
        if url.is_empty() {
            return;
        }
        if let Err(err) = notify::ping(url, event, body).await {
            self.log(op, &format!("Health check ping failed: {err}"), SOURCE_RESTIC);
        }
    }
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
/// snapshot (the same size, and the time restic recorded); None otherwise. Blocking.
fn unchanged_source_hash(path: &str, roots: &[String], size: u64, mtime: &str) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    if !paths::readable_source(path, roots) {
        return None;
    }
    let recorded = chrono::DateTime::parse_from_rfc3339(mtime).ok()?;
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let modified: chrono::DateTime<chrono::Utc> = metadata.modified().ok()?.into();
    if metadata.len() != size || modified != recorded {
        return None;
    }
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
/// The fields of a status line of restic the page shows.
fn progress_of(data: &Value) -> Map<String, Value> {
    let mut progress: Map<String, Value> = PROGRESS_KEYS
        .iter()
        .filter_map(|k| data.get(*k).filter(|v| v.is_number()).map(|v| ((*k).to_string(), v.clone())))
        .collect();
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
            let allowed: Vec<&str> = provider.plain().into_iter().chain(provider.secrets()).collect();
            for (name, value) in login {
                if !allowed.contains(&name.as_str()) {
                    return Err(invalid("option_not_allowed"));
                }
                target.env.insert(
                    format!(
                        "RCLONE_CONFIG_{}_{}",
                        storage.id.to_ascii_uppercase(),
                        name.to_ascii_uppercase()
                    ),
                    value.clone(),
                );
            }
        }
        _ => return Err(invalid("append_only_not_here")),
    }
    Ok(())
}

// ---------------------------
//   prune_args
// ---------------------------
/// restic's words for a prune that rewrites at most budget GiB (0: no limit).
fn prune_args(budget: i64) -> Vec<String> {
    let mut args = vec!["prune".to_string()];
    if budget > 0 {
        args.push(format!("--max-repack-size={budget}G"));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rclone::tests::fake_rclone_reading;
    use crate::restic::tests::fake_restic;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use std::os::unix::fs::PermissionsExt;

    /// An engine on a store in dir, with a global key, one local repository and one plan of data/.
    async fn setup(dir: &std::path::Path) -> (Arc<Engine>, String, String) {
        let store = Arc::new(store_in(dir));
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir, "disk").await;
        std::fs::create_dir_all(dir.join("data/docs")).unwrap();
        std::fs::write(dir.join("data/docs/a.txt"), "hello").unwrap();
        let plan = plan_on(
            &store,
            dir,
            &disk,
            "main",
            json!({"retention": {"keep_last": 2, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}, "prune_budget": 50}),
        )
        .await;
        let repo = store.config().repo(&plan.id).unwrap().clone();
        let (restic, _) = fake_restic(dir);
        let logs = LogBuffer::new(1000, false);
        let engine = Engine::new(store, Arc::new(restic), logs, "testhost", dir.join("tmp"), false);
        let init = engine
            .restic
            .run(
                &engine.store.target(&repo, None).unwrap(),
                &["init".into()],
                None,
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0);
        (engine, repo.id, plan.id)
    }

    /// Run an operation and wait for its end.
    async fn run(engine: &Arc<Engine>, kind: &str, repo: &str, plan: Option<&str>, params: Value) -> Arc<Operation> {
        let op = engine.submit(kind, repo, plan, "manual", params).await.unwrap();
        op.finished().await;
        op
    }

    /// A console command's log keeps its last lines and counts those dropped; other
    /// operations' logs only keep their last lines.
    #[tokio::test]
    async fn console_log_counts_what_it_drops() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let op = run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["version"]})).await;
        let mut state = lock(&op.state).clone();
        let before = state.log.len();
        for n in 0..OP_LOG_LINES {
            state.push_log(&n.to_string(), true);
        }
        assert_eq!(state.log.len(), OP_LOG_LINES);
        assert_eq!(state.summary["log_dropped"], json!(before));
        assert_eq!(state.log.front().map(String::as_str), Some("0"));
        let mut other = lock(&op.state).clone();
        for n in 0..OP_LOG_LINES {
            other.push_log(&n.to_string(), false);
        }
        assert!(!other.summary.contains_key("log_dropped"));
    }

    /// A storage with Wake-on-LAN is woken before an operation, then not again for WAKE_FRESH.
    #[tokio::test]
    async fn wakes_the_storage_first() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, _) = setup(dir.path()).await;
        let storage = engine.store.config().repo(&repo).unwrap().storage.clone();
        let mut data = serde_json::to_value(engine.store.config().storage(&storage).unwrap()).unwrap();
        data["wake_mac"] = json!("02:00:00:00:00:01");
        data["wake_broadcast"] = json!("127.0.0.1");
        data["wake_wait"] = json!(10);
        engine.store.save_storage(Some(&storage), &data).await.unwrap();
        let first = run(&engine, UNLOCK, &repo, None, Value::Null).await;
        let log = first.with_log()["log"].to_string();
        assert!(
            log.contains("Waking disk (02:00:00:00:00:01)") && log.contains("disk is awake"),
            "{log}"
        );
        let again = run(&engine, UNLOCK, &repo, None, Value::Null).await;
        assert!(!again.with_log()["log"].to_string().contains("Waking"));
    }

    /// A replica on another storage with Wake-on-LAN: that storage is woken before the copy.
    #[tokio::test]
    async fn wakes_the_storage_of_a_replica() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let nas = local_storage(&store, dir.path(), "nas").await;
        let mut data = serde_json::to_value(store.config().storage(&nas).unwrap()).unwrap();
        data["wake_mac"] = json!("02:00:00:00:00:02");
        data["wake_broadcast"] = json!("127.0.0.1");
        data["wake_wait"] = json!(10);
        store.save_storage(Some(&nas), &data).await.unwrap();
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["replicas"] = json!([{"storage": nas, "path": "copy"}]);
        store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        let log = op.with_log()["log"].to_string();
        let (waking, copying) = (log.find("Waking nas (02:00:00:00:00:02)"), log.find("Copying to"));
        assert!(waking.is_some() && waking < copying, "{log}");
        assert!(!log.contains("Waking disk"), "{log}");
    }

    /// A plan of a database streams its dump into the repository as one file, with the
    /// password in the dump's environment only; a dump that fails saves nothing.
    #[tokio::test]
    async fn backs_up_database_dumps() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fakes = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fakes");
        for (name, from) in [
            ("pg_dump", "pg_dump"),
            ("pg_dumpall", "pg_dump"),
            ("mysqldump", "pg_dump"),
            ("runuser", "runuser"),
            ("docker", "docker"),
        ] {
            std::fs::copy(fakes.join(from), bin.join(name)).unwrap();
        }
        let at = |name: &str| bin.join(name).to_string_lossy().into_owned();
        engine.store.set_dump_programs(crate::dbdump::Programs {
            pg_dump: at("pg_dump"),
            pg_dumpall: at("pg_dumpall"),
            mysqldump: at("mysqldump"),
            docker: at("docker"),
            runuser: at("runuser"),
            ..crate::dbdump::Programs::default()
        });
        let disk = engine.store.config().storages[0].id.clone();
        let plan = crate::store::tests::plan_on(
            &engine.store,
            dir.path(),
            &disk,
            "db",
            json!({"database": {"kind": "postgresql", "name": "nextcloud", "os_user": "postgres"}, "db_password": "db-pw-123"}),
        )
        .await;
        assert!(plan.paths.is_empty());
        assert_eq!(engine.store.vault().db_password(&plan.id), "db-pw-123");
        let repo = plan.id.clone();
        let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
        let init = engine
            .restic
            .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0);
        let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let log = op.with_log()["log"].to_string();
        assert!(
            log.contains("Dumping nextcloud (postgresql) into postgresql-nextcloud.sql"),
            "{log}"
        );
        assert!(!log.contains("db-pw-123"), "{log}");
        let stored = |name: &str| {
            std::fs::read_dir(dir.path().join("repos/disk/db/data"))
                .unwrap()
                .map(|e| e.unwrap().path().join(name))
                .filter(|p| p.exists())
                .map(|p| std::fs::read_to_string(p).unwrap())
                .collect::<Vec<_>>()
        };
        let dumps = stored("postgresql-nextcloud.sql");
        assert_eq!(dumps.len(), 1);
        // As postgres, the password in its environment only, never restic's.
        assert!(
            dumps[0].starts_with(
                "-- as postgres\n-- pg_dump --no-password --dbname=nextcloud\n-- environment: PGPASSWORD db-pw-123"
            ),
            "{}",
            dumps[0]
        );
        assert!(dumps[0].contains("INSERT INTO t VALUES (99);"));
        // The restore test reads the dump back (there is no file here to compare it with).
        let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());

        // A dump that fails half-way: nothing saved, the server's words in the error.
        let mut document = serde_json::to_value(engine.store.config().plan(&plan.id).unwrap()).unwrap();
        document["database"]["name"] = json!("broken");
        document["retries"] = json!(0);
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("dump_failed"), "{:?}", op.with_log());
        assert!(
            op.with_log()["error"]
                .as_str()
                .unwrap()
                .contains("database \"broken\" does not exist")
        );
        assert!(stored("postgresql-broken.sql").is_empty());

        // MySQL in a Docker container: every database, the password passed by name.
        document["database"] = json!({"kind": "mysql", "runtime": "docker", "container": "db-1", "user": "root"});
        document["db_password"] = json!("my-pw");
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let dumps = stored("mysql-db-1-all-databases.sql");
        assert!(
            dumps[0].starts_with("-- container db-1 \n-- mysqldump --single-transaction"),
            "{}",
            dumps[0]
        );
        assert!(
            dumps[0].contains("--all-databases\n-- environment: MYSQL_PWD my-pw"),
            "{}",
            dumps[0]
        );
        // A container that is not running.
        document["database"]["container"] = json!("stopped");
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
        assert!(op.with_log()["error"].as_str().unwrap().contains("is not running"));
        // No program to dump with.
        document["database"] = json!({"kind": "mariadb"});
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
        assert_eq!(
            op.status(),
            SUCCESS,
            "mysqldump stands in for mariadb-dump: {:?}",
            op.with_log()
        );
        // Back to folders: the password is dropped.
        document["database"] = Value::Null;
        document["paths"] = json!([dir.path().join("data").to_string_lossy()]);
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        assert_eq!(engine.store.vault().db_password(&plan.id), "");
    }

    /// Whether this machine lets a user make a mount namespace in a user namespace of its own
    /// (some systems forbid it): the backups from snapshots run in one in the tests.
    async fn user_namespaces() -> bool {
        let mut command = tokio::process::Command::new("/bin/true");
        crate::fssnap::tests::user_binds().apply(command.as_std_mut());
        command.status().await.is_ok_and(|s| s.success())
    }

    /// A backup reads its folders from snapshots of their filesystems, bound over them in
    /// restic's namespace: the paths in the repository are the folders', the leftovers of an
    /// interrupted run are removed first, and the snapshots after.
    #[tokio::test]
    async fn backs_up_from_snapshots() {
        if !user_namespaces().await {
            eprintln!("no user namespaces here: the backup from snapshots is not tried");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let data = dir.path().join("data");
        let pool = data.join("pool");
        std::fs::create_dir_all(&pool).unwrap();
        std::fs::write(pool.join("db.bin"), "live").unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fakes = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fakes");
        for name in ["zfs", "btrfs"] {
            std::fs::copy(fakes.join(name), bin.join(name)).unwrap();
        }
        std::fs::write(bin.join("zfs.json"), json!({"tank/pool": pool}).to_string()).unwrap();
        // Two subvolumes inside the btrfs folder, one read-only: a snapshot of the folder
        // leaves them empty, so each is read from its own (or, read-only, as it is).
        for (name, file) in [("nested", "file.txt"), ("frozen", "old.txt"), ("frozen", ".readonly")] {
            std::fs::create_dir_all(data.join(name)).unwrap();
            std::fs::write(data.join(name).join(file), "inside").unwrap();
        }
        std::fs::write(
            bin.join("subvolumes.txt"),
            format!(
                "ID 257 gen 9 top level 5 path nested\nID 258 gen 9 top level 5 path frozen\n\
                 ID 259 gen 9 top level 5 path {}/quickrest-{plan}-7\n",
                crate::fssnap::SNAPSHOT_DIR
            ),
        )
        .unwrap();
        let mountinfo = dir.path().join("mountinfo");
        std::fs::write(
            &mountinfo,
            format!(
                "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / {} rw - btrfs /dev/sdb rw\n3 2 0:3 / {} rw - zfs tank/pool rw\n",
                data.display(),
                pool.display()
            ),
        )
        .unwrap();
        engine.store.set_snapshot_tools(crate::fssnap::Tools {
            zfs: bin.join("zfs").to_string_lossy().into_owned(),
            btrfs: bin.join("btrfs").to_string_lossy().into_owned(),
            mountinfo,
            namespace: true,
            zfs_device: bin.clone(),
            user_ns: true,
            plain_subvolumes: true,
        });
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["fs_snapshot"] = json!(true);
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        // Left by a backup cut by a crash.
        let left = data.join(crate::fssnap::SNAPSHOT_DIR).join(format!("quickrest-{plan}-7"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(pool.join(format!(".zfs/snapshot/quickrest-{plan}-6"))).unwrap();

        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let log = op.with_log()["log"].to_string();
        assert!(log.contains("Removed 2 snapshots left by an interrupted backup"), "{log}");
        assert!(
            log.contains("from the btrfs snapshot") && log.contains("from the ZFS snapshot tank/pool@"),
            "{log}"
        );
        assert!(log.contains("Snapshots removed"), "{log}");
        // Read from the snapshots, at the folders' own paths.
        let snapshot = std::fs::read_dir(dir.path().join("repos/disk/main/data"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.join(data.strip_prefix("/").unwrap()).exists())
            .unwrap();
        let stored = |path: &std::path::Path| snapshot.join(path.strip_prefix("/").unwrap());
        assert_eq!(
            std::fs::read_to_string(stored(&data.join("BTRFS.txt"))).unwrap(),
            "from the btrfs snapshot"
        );
        assert_eq!(
            std::fs::read_to_string(stored(&pool.join("ZFS.txt"))).unwrap(),
            "from the zfs snapshot"
        );
        assert_eq!(std::fs::read_to_string(stored(&pool.join("db.bin"))).unwrap(), "live");
        // The subvolumes inside are in the backup: one from its own snapshot, the
        // read-only one as it is.
        assert_eq!(
            std::fs::read_to_string(stored(&data.join("nested/file.txt"))).unwrap(),
            "inside"
        );
        assert!(stored(&data.join("nested/BTRFS.txt")).exists());
        assert_eq!(
            std::fs::read_to_string(stored(&data.join("frozen/old.txt"))).unwrap(),
            "inside"
        );
        assert!(!stored(&data.join("frozen/BTRFS.txt")).exists());
        assert!(log.contains("a read-only subvolume does not change"), "{log}");
        assert_eq!(
            std::fs::read_dir(data.join("nested").join(crate::fssnap::SNAPSHOT_DIR))
                .unwrap()
                .count(),
            0
        );
        // Nothing left, nothing changed outside restic's namespace.
        assert_eq!(std::fs::read_dir(data.join(crate::fssnap::SNAPSHOT_DIR)).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(pool.join(".zfs/snapshot")).unwrap().count(), 0);
        assert!(!data.join("BTRFS.txt").exists());
        let calls = std::fs::read_to_string(bin.join("tools.log")).unwrap();
        assert!(
            calls.contains(&format!("zfs snapshot tank/pool@quickrest-{plan}-{}", op.id)),
            "{calls}"
        );
        assert!(calls.contains("btrfs subvolume snapshot -r"), "{calls}");

        // Staying on one filesystem: the ZFS dataset inside is not snapshotted.
        document["one_file_system"] = json!(true);
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        std::fs::remove_file(bin.join("tools.log")).unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert!(
            !std::fs::read_to_string(bin.join("tools.log"))
                .unwrap()
                .contains("zfs snapshot")
        );

        // A snapshot that cannot be taken fails the backup, and what was taken is removed.
        std::fs::write(bin.join("zfs.json"), json!({"fail": pool}).to_string()).unwrap();
        let info = dir.path().join("mountinfo");
        let text = std::fs::read_to_string(&info).unwrap().replace("tank/pool", "fail");
        std::fs::write(&info, text).unwrap();
        document["one_file_system"] = json!(false);
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("snapshot_failed"));
        assert!(op.with_log()["log"].to_string().contains("dataset is busy"));

        // A folder on a filesystem without snapshots: refused when saved.
        std::fs::write(&info, "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n").unwrap();
        let err = engine.store.save_plan(Some(&plan), &document).await.unwrap_err();
        assert!(format!("{err:?}").contains("snapshot_unsupported"), "{err:?}");
    }

    /// A plan that backs up from snapshots is refused when saved where the service may not
    /// make a mount namespace (the packaged sandbox): said then, not at the first backup.
    #[tokio::test]
    async fn snapshots_need_what_the_install_allows() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let data = dir.path().join("data");
        let mountinfo = dir.path().join("mountinfo");
        std::fs::write(
            &mountinfo,
            format!(
                "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / {} rw - btrfs /dev/sdb rw\n",
                data.display()
            ),
        )
        .unwrap();
        engine.store.set_snapshot_tools(crate::fssnap::Tools {
            btrfs: "/bin/btrfs".into(),
            mountinfo,
            ..Default::default()
        });
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["fs_snapshot"] = json!(true);
        let err = engine.store.save_plan(Some(&plan), &document).await.unwrap_err();
        assert!(format!("{err:?}").contains("snapshot_no_namespace"), "{err:?}");
    }

    #[test]
    fn prune_budget() {
        assert_eq!(prune_args(0), vec!["prune"]);
        assert_eq!(prune_args(50), vec!["prune", "--max-repack-size=50G"]);
    }

    /// A repository's snapshot list is kept until an operation that may change it ends;
    /// one read before such an end is never kept after it.
    #[tokio::test]
    async fn snapshot_lists_kept_and_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let list = json!({"snapshots": [], "at": 1.0});
        engine
            .keep_snapshot_list(&repo, engine.snapshot_list_generation(), list.clone())
            .await;
        assert_eq!(engine.cached_snapshot_list(&repo).await, Some(list.clone()));
        // Commands that only read leave it; one that writes drops it.
        run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
        assert!(engine.cached_snapshot_list(&repo).await.is_some());
        run(&engine, STATS, &repo, None, Value::Null).await;
        assert!(engine.cached_snapshot_list(&repo).await.is_some());
        run(
            &engine,
            COMMAND,
            &repo,
            Some(&plan),
            json!({"args": ["tag", "--add", "x", "latest"]}),
        )
        .await;
        assert_eq!(engine.cached_snapshot_list(&repo).await, None);
        // Read before a drop, kept after it: never.
        let before = engine.snapshot_list_generation();
        engine.drop_snapshot_lists(vec![repo.clone()]).await;
        engine.keep_snapshot_list(&repo, before, list.clone()).await;
        assert_eq!(engine.cached_snapshot_list(&repo).await, None);
        // A backup drops it too.
        engine
            .keep_snapshot_list(&repo, engine.snapshot_list_generation(), list)
            .await;
        run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(engine.cached_snapshot_list(&repo).await, None);
        // Something else in meta is no list.
        engine.history.set_meta(&snapshot_list_key(&repo), "{\"at\": 1}").unwrap();
        assert_eq!(engine.cached_snapshot_list(&repo).await, None);
        // After the state is replaced, every list goes, and nothing else of meta.
        let list = json!({"snapshots": [], "at": 1.0});
        for id in [repo.as_str(), "other000"] {
            engine
                .keep_snapshot_list(id, engine.snapshot_list_generation(), list.clone())
                .await;
        }
        engine.history.set_meta("stats:x", "{}").unwrap();
        let before = engine.snapshot_list_generation();
        engine.drop_all_snapshot_lists().await;
        assert!(engine.snapshot_list_generation() > before);
        assert_eq!(engine.cached_snapshot_list(&repo).await, None);
        assert_eq!(engine.cached_snapshot_list("other000").await, None);
        assert_eq!(engine.history.get_meta("stats:x").unwrap().as_deref(), Some("{}"));
    }

    #[tokio::test]
    async fn backups_with_retention() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let done = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&done);
        engine.set_on_done(Box::new(move |op| seen.lock().unwrap().push(op.status())));
        for _ in 0..3 {
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        }
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        let summary = op.row().summary.unwrap();
        assert_eq!(summary["forgot"], 1);
        // Measured after each backup, for the use of the storage over time.
        assert_eq!(
            (summary["repo_size"].clone(), summary["repo_uncompressed"].clone()),
            (json!(1234), json!(2000))
        );
        assert_eq!(done.lock().unwrap().len(), 4);
        assert_eq!(engine.store.tested("repo", &repo)["state"], "ok");
        let record = engine.history.get(op.id).unwrap().unwrap();
        assert_eq!(record.row.status, SUCCESS);
        assert!(record.log.unwrap().iter().any(|l| l.contains("Retention")));
        let forget = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
        assert_eq!(forget.status(), SUCCESS);
        let stats = run(&engine, STATS, &repo, None, Value::Null).await;
        // The plan's two, and the configuration's.
        assert_eq!(stats.row().summary.unwrap()["snapshots_count"], 3);
        assert!(engine.history.get_meta(&format!("stats:{repo}")).unwrap().is_some());
        for kind in [PRUNE, CHECK, UNLOCK] {
            assert_eq!(run(&engine, kind, &repo, None, Value::Null).await.status(), SUCCESS, "{kind}");
        }
        let snapshots = engine
            .restic
            .json(
                &engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap(),
                &["snapshots"],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let id = snapshots[0]["id"].as_str().unwrap().to_string();
        let chosen = run(&engine, FORGET, &repo, None, json!({"snapshots": [id]})).await;
        assert_eq!(chosen.row().summary.unwrap()["forgot"], 1);
    }

    /// A pinned snapshot outlives the retention in the plan's repository and in its replica,
    /// where it is the same snapshot and not a second copy; it is not deleted by hand; once
    /// unpinned the retention removes it. Nothing is pinned with PROTECT_SNAPSHOTS.
    #[tokio::test]
    async fn pinned_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
        let saved = store.save_plan(Some(&plan), &document).await.unwrap();
        let replica = saved.replicas[0].id.clone();
        let target_of = |id: &str| store.target(store.config().repo(id).unwrap(), None).unwrap();
        let init = engine
            .restic
            .run(
                &target_of(&replica),
                &["init".into()],
                None,
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0);
        // The plan's snapshots of a repository: (ID, first ID, pinned), oldest first.
        let listed = async |id: &str| {
            let list = engine
                .restic
                .json(&target_of(id), &["snapshots"], &CancellationToken::new())
                .await
                .unwrap();
            list.as_array()
                .unwrap()
                .iter()
                .filter(|s| !has_tag(s, CONFIG_TAG))
                .map(|s| (s["id"].as_str().unwrap().to_string(), first_id(s).to_string(), is_pinned(s)))
                .collect::<Vec<_>>()
        };
        let backup = async || {
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        };
        backup().await;
        let first = listed(&repo).await[0].0.clone();
        // Pinned in both repositories; a second time changes nothing.
        let op = run(&engine, PIN, &repo, None, json!({"snapshot": &first[..8], "pinned": true})).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap(), json!({"pinned": true, "snapshots": 2}));
        let pinned = listed(&repo).await[0].clone();
        assert_eq!((pinned.1.as_str(), pinned.2), (first.as_str(), true));
        assert_ne!(pinned.0, first);
        let again = run(&engine, PIN, &repo, None, json!({"snapshot": pinned.0, "pinned": true})).await;
        assert_eq!(again.status(), SUCCESS);
        assert_eq!(listed(&repo).await[0].0, pinned.0);
        // The retention keeps two, and the pinned one besides, here and in the replica.
        for _ in 0..3 {
            backup().await;
        }
        for id in [&repo, &replica] {
            let now = listed(id).await;
            assert_eq!(now.len(), 3, "{id}: {now:?}");
            assert_eq!(now.iter().filter(|s| s.2).count(), 1, "{id}: {now:?}");
            assert!(now[0].2 && now[0].1 == first, "{id}: {now:?}");
        }
        // Not deleted by hand, alone or among others.
        let other = listed(&repo).await[1].0.clone();
        let forget = run(&engine, FORGET, &repo, None, json!({"snapshots": [other, pinned.0]})).await;
        assert_eq!(forget.error_code().as_deref(), Some("snapshot_pinned"));
        assert!(listed(&repo).await.iter().any(|s| s.0 == pinned.0));
        // A snapshot that is not there, and the configuration's own.
        let unknown = run(
            &engine,
            PIN,
            &repo,
            None,
            json!({"snapshot": "0123456789abcdef", "pinned": true}),
        )
        .await;
        assert_eq!(unknown.error_code().as_deref(), Some("snapshot_unknown"));
        let list = engine
            .restic
            .json(&target_of(&repo), &["snapshots"], &CancellationToken::new())
            .await
            .unwrap();
        let config = list.as_array().unwrap().iter().find(|s| has_tag(s, CONFIG_TAG)).unwrap();
        let own = run(&engine, PIN, &repo, None, json!({"snapshot": config["id"], "pinned": true})).await;
        assert_eq!(own.error_code().as_deref(), Some("snapshot_invalid"));
        // Unpinned (asked on the replica, with the ID it has there): the retention removes it.
        let there = listed(&replica).await[0].0.clone();
        let op = run(&engine, PIN, &replica, None, json!({"snapshot": there, "pinned": false})).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap(), json!({"pinned": false, "snapshots": 2}));
        backup().await;
        for id in [&repo, &replica] {
            let now = listed(id).await;
            assert_eq!(now.len(), 2, "{id}: {now:?}");
            assert!(now.iter().all(|s| !s.2 && s.1 != first), "{id}: {now:?}");
        }
        // With deletions that wait, the retention never writes a pinned snapshot down.
        let oldest = listed(&repo).await[0].0.clone();
        let op = run(&engine, PIN, &repo, None, json!({"snapshot": oldest, "pinned": true})).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let oldest = listed(&repo).await[0].clone();
        assert!(oldest.2);
        store.save_settings(&json!({"delete_delay": 24})).await.unwrap();
        backup().await;
        backup().await;
        let waiting = engine.deletions.list();
        assert_eq!(waiting.iter().filter(|d| d.repo == repo).count(), 1, "{waiting:?}");
        assert!(waiting.iter().all(|d| d.snapshot != oldest.0), "{waiting:?}");
        assert!(listed(&repo).await.iter().any(|s| s.0 == oldest.0));
        // Where nothing may be removed, nothing is pinned: restic removes the old snapshot.
        let protected = Engine::new(
            Arc::clone(&store),
            Arc::clone(&engine.restic),
            LogBuffer::new(100, false),
            "testhost",
            dir.path().join("tmp2"),
            true,
        );
        let newest = listed(&repo).await[0].0.clone();
        let op = run(&protected, PIN, &repo, None, json!({"snapshot": newest, "pinned": true})).await;
        assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
    }

    /// The snapshots a plan did not make (an imported repository's) are left alone by its
    /// retention until they are adopted; then they count as its own.
    #[tokio::test]
    async fn adopts_imported_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        // Made before the plan: by restic alone, and by a plan of an install that is no more.
        for tag in ["--tag=mine", "--tag=qr-plan-gone0000"] {
            let made = engine
                .restic
                .run(
                    &target,
                    &["backup".into(), tag.into(), "--".into(), data.clone()],
                    None,
                    None,
                    None,
                    false,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(made.exit_code, 0);
        }
        let tags = async || {
            let list = engine
                .restic
                .json(&target, &["snapshots"], &CancellationToken::new())
                .await
                .unwrap();
            list.as_array()
                .unwrap()
                .iter()
                .filter(|s| !has_tag(s, CONFIG_TAG))
                .map(|s| {
                    s["tags"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t.as_str().unwrap().to_string())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        // The plan keeps two of its own: the two that were there stay.
        for _ in 0..3 {
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        }
        let own = format!("qr-plan-{plan}");
        let before = tags().await;
        assert_eq!(before.len(), 4, "{before:?}");
        assert_eq!(before.iter().filter(|t| t.contains(&own)).count(), 2, "{before:?}");
        // Adopted: the plan's tag on each, the other plan's gone, the user's own kept.
        let op = run(&engine, ADOPT, &repo, None, Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap()["adopted"], 2);
        let after = tags().await;
        assert!(after.iter().all(|t| t.contains(&own)), "{after:?}");
        assert!(after.iter().all(|t| !t.iter().any(|x| x == "qr-plan-gone0000")), "{after:?}");
        assert!(after.iter().any(|t| t.iter().any(|x| x == "mine")), "{after:?}");
        // A second time finds none; the retention now counts them all.
        let again = run(&engine, ADOPT, &repo, None, Value::Null).await;
        assert_eq!(again.row().summary.unwrap()["adopted"], 0);
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(tags().await.len(), 2);
    }

    /// A plan at low priority: restic runs at the lowest niceness for its backup, its
    /// retention and the copy to its replica; a check of the same repository does not.
    #[tokio::test]
    async fn low_priority_plans() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let own = rustix::process::getpriority_process(None).unwrap();
        let priorities = dir.path().join("priorities");
        let said = || {
            let text = std::fs::read_to_string(&priorities).unwrap();
            std::fs::write(&priorities, "").unwrap();
            text.lines()
                .map(|l| {
                    l.split_once(' ')
                        .map(|(c, n)| (c.to_string(), n.parse::<i32>().unwrap()))
                        .unwrap()
                })
                .collect::<Vec<_>>()
        };
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
        let saved = store.save_plan(Some(&plan), &document).await.unwrap();
        let replica = store.config().repo(&saved.replicas[0].id).unwrap().clone();
        let target = store.target(&replica, None).unwrap();
        let init = engine
            .restic
            .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0);
        std::fs::write(&priorities, "").unwrap();
        // As saved: every restic at the niceness quickrest itself has.
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let usual = said();
        assert!(
            usual.iter().any(|(c, _)| c == "backup") && usual.iter().any(|(c, _)| c == "copy"),
            "{usual:?}"
        );
        assert!(usual.iter().all(|(_, n)| *n == own), "{usual:?}");
        // At low priority: the backup, the retention, the copy.
        document["low_priority"] = json!(true);
        store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let low = said();
        for command in ["backup", "forget", "copy"] {
            assert!(low.iter().any(|(c, _)| c == command), "{command}: {low:?}");
        }
        assert!(low.iter().all(|(_, n)| *n == crate::procs::LOW_NICE), "{low:?}");
        // A check is not the plan's backup.
        assert_eq!(run(&engine, CHECK, &repo, None, Value::Null).await.status(), SUCCESS);
        let check = said();
        assert!(!check.is_empty() && check.iter().all(|(_, n)| *n == own), "{check:?}");
    }

    /// With a delay, the retention writes down what it would remove and deletes it once due,
    /// never what was kept; a deletion chosen in the page runs only once it waited, and the
    /// console deletes nothing.
    #[tokio::test]
    async fn deletions_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&seen);
        engine.set_on_delayed(Box::new(move |repo, count, _| {
            told.lock().unwrap().push((repo.to_string(), count));
        }));
        assert_eq!((engine.delete_delay(), engine.delete_delay_forced()), (0, None));
        engine.force_delete_delay(2);
        assert_eq!((engine.delete_delay(), engine.delete_delay_forced()), (2, Some(2)));
        let mut last = None;
        for _ in 0..3 {
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
            last = Some(op);
        }
        let summary = last.unwrap().row().summary.unwrap();
        assert_eq!((summary["forgot"].clone(), summary["delayed"].clone()), (json!(0), json!(1)));
        assert_eq!(seen.lock().unwrap().len(), 1);
        let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
        let ids = |engine: Arc<Engine>, target: Target| async move {
            let listed = engine
                .restic
                .json(&target, &["snapshots"], &CancellationToken::new())
                .await
                .unwrap();
            listed
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| !s["tags"].to_string().contains(CONFIG_TAG))
                .map(|s| s["id"].as_str().unwrap().to_string())
                .collect::<Vec<String>>()
        };
        let before = ids(Arc::clone(&engine), target.clone()).await;
        assert_eq!(before.len(), 3);
        // Kept: the retention never deletes it.
        let first = engine.deletions.list()[0].clone();
        assert_eq!(
            (first.snapshot.as_str(), first.by.as_str()),
            (before[0].as_str(), "retention")
        );
        engine.deletions.keep(&[first.id], "ann").await.unwrap();
        // A fourth: the second waits too; made due now, the retention deletes it.
        run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        engine.deletions.done(&repo, &[before[1].clone()]).await.unwrap();
        engine
            .deletions
            .retention(&repo, &plan, &[before[0].clone(), before[1].clone()], 0, 0)
            .await
            .unwrap();
        let forget = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
        assert_eq!(forget.row().summary.unwrap()["forgot"], 1, "{:?}", forget.with_log());
        let after = ids(Arc::clone(&engine), target.clone()).await;
        assert!(after.contains(&before[0]) && !after.contains(&before[1]));
        // Chosen in the page: refused unless it waited its time.
        let chosen = json!({"snapshots": [before[2]]});
        let op = run(&engine, FORGET, &repo, None, chosen).await;
        assert_eq!(op.error_code().as_deref(), Some("deletions_delayed"));
        let gone = "deadbeefdeadbeef".to_string();
        engine
            .deletions
            .ask(&repo, &[before[2].clone(), gone.clone()], "ann", 0, 0)
            .await
            .unwrap();
        let due = json!({"snapshots": [before[2], gone], "delayed": true});
        let op = run(&engine, FORGET, &repo, None, due).await;
        assert_eq!(op.row().summary.unwrap()["forgot"], 1, "{:?}", op.with_log());
        assert!(!ids(Arc::clone(&engine), target).await.contains(&before[2]));
        assert!(engine.deletions.list().iter().all(|d| d.plan.is_some()));
        // Nothing left to delete: nothing runs.
        let op = run(
            &engine,
            FORGET,
            &repo,
            None,
            json!({"snapshots": [before[2]], "delayed": true}),
        )
        .await;
        assert_eq!(op.row().summary.unwrap()["forgot"], 0);
        let console = json!({"args": ["forget", before[0]]});
        let op = run(&engine, COMMAND, &repo, Some(&plan), console).await;
        assert_eq!(op.error_code().as_deref(), Some("deletions_delayed"));
    }

    /// A plan backing up a folder of a storage: downloaded into its local copy, the copy backed
    /// up; an empty copy fails; a copy not kept is removed after the backup.
    #[tokio::test]
    async fn backs_up_a_storage_folder_through_a_local_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let cloud = engine
            .store
            .save_storage(None, &json!({"name": "Cloud", "kind": "rclone", "rclone_type": "b2"}))
            .await
            .unwrap()
            .id;
        let remote = dir.path().join("remote");
        std::fs::create_dir_all(remote.join("Photos/2024")).unwrap();
        std::fs::create_dir_all(remote.join("Empty")).unwrap();
        std::fs::write(remote.join("Photos/a.jpg"), "a").unwrap();
        std::fs::write(remote.join("Photos/2024/b.jpg"), "bb").unwrap();
        let staging = dir.path().join("staging");
        // Without sources set, a plan of a storage cannot run.
        let disk = local_storage(&engine.store, dir.path(), "disk2").await;
        let plan = plan_on(
            &engine.store,
            dir.path(),
            &disk,
            "photos",
            json!({"source": cloud, "source_path": "Photos", "retention": {"keep_last": 5}}),
        )
        .await;
        assert!(plan.paths.is_empty());
        let repo = engine.store.config().repo(&plan.id).unwrap().clone();
        engine
            .restic
            .run(
                &engine.store.target(&repo, None).unwrap(),
                &["init".into()],
                None,
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("staging_invalid"));
        engine.set_sources(Arc::new(fake_rclone_reading(dir.path(), &remote)), staging.clone());
        assert_eq!(engine.staging(), Some(staging.as_path()));
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let summary = op.row().summary.unwrap();
        assert_eq!(
            (summary["downloaded_files"].clone(), summary["total_files_processed"].clone()),
            (json!(2), json!(2))
        );
        // The room of an rclone storage: measured, then kept for SPACE_EVERY.
        engine.measure_space(&cloud).await;
        let space: Value =
            serde_json::from_str(&engine.history.get_meta(&format!("space:{cloud}")).unwrap().unwrap()).unwrap();
        assert_eq!((space["total"].clone(), space["free"].clone()), (json!(1000), json!(600)));
        engine
            .history
            .set_meta(
                &format!("space:{cloud}"),
                &json!({"free": 1, "at": history::now()}).to_string(),
            )
            .unwrap();
        engine.measure_space(&cloud).await;
        assert!(
            engine
                .history
                .get_meta(&format!("space:{cloud}"))
                .unwrap()
                .unwrap()
                .contains("\"free\":1")
        );
        // A local storage is not asked: the page reads its filesystem.
        engine.measure_space(&disk).await;
        assert!(engine.history.get_meta(&format!("space:{disk}")).unwrap().is_none());
        let copy = staging.join(&plan.id);
        assert_eq!(std::fs::read_to_string(copy.join("2024/b.jpg")).unwrap(), "bb");
        let log = op.with_log()["log"].to_string();
        assert!(log.contains("Downloading Cloud:/Photos into"), "{log}");
        // restic backs up the copy from inside it: its content is at the top of the snapshot.
        let snapshots = engine
            .restic
            .json(
                &engine.store.target(&repo, None).unwrap(),
                &["snapshots"],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let last = snapshots
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|s| s["tags"][0] == json!(plan.tag()))
            .unwrap();
        assert_eq!(last["paths"], json!(["."]));
        // The second run downloads only what changed.
        std::fs::write(remote.join("Photos/c.jpg"), "c").unwrap();
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.row().summary.unwrap()["downloaded_files"], 1);
        // An empty folder makes no snapshot: the retention would keep it in place of the good ones.
        let mut document = serde_json::to_value(&plan).unwrap();
        document["source_path"] = json!("Empty");
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("source_empty"));
        assert_eq!(lock(&op.state).row.attempt, 1);
        // A missing folder fails the download.
        document["source_path"] = json!("Gone");
        document["retries"] = json!(0);
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("download_failed"));
        // A copy not kept is gone after the backup.
        document["source_path"] = json!("Photos");
        document["source_keep"] = json!(false);
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap()["downloaded_files"], 3);
        assert!(!copy.exists());
        // A plan deleted, or back to folders of this machine, leaves no copy behind.
        std::fs::create_dir_all(&copy).unwrap();
        engine.tidy_copies(None).await;
        assert!(copy.exists());
        engine.tidy_copies(Some(&plan.id)).await;
        assert!(!copy.exists());
    }

    #[tokio::test]
    async fn restores_into_a_new_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
        let root = dir.path().join("restore").to_string_lossy().into_owned();
        let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
        let op = run(
            &engine,
            RESTORE,
            &repo,
            None,
            json!({"snapshot": "latest", "paths": [docs], "root": root, "name": "back"}),
        )
        .await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let restored = dir
            .path()
            .join("restore/back")
            .join(dir.path().join("data/docs/a.txt").strip_prefix("/").unwrap());
        assert_eq!(std::fs::read_to_string(restored).unwrap(), "hello");
        let again = run(
            &engine,
            RESTORE,
            &repo,
            None,
            json!({"snapshot": "latest", "paths": ["/"], "root": root, "name": "back"}),
        )
        .await;
        assert_eq!(again.error_code().as_deref(), Some("restore_exists"));
        let pattern = run(
            &engine,
            RESTORE,
            &repo,
            None,
            json!({"snapshot": "latest", "paths": ["/a*"], "root": root, "name": "x"}),
        )
        .await;
        assert_eq!(pattern.error_code().as_deref(), Some("restore_path_invalid"));
    }

    #[tokio::test]
    async fn keys_change_inside_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, _) = setup(dir.path()).await;
        let op = run(&engine, KEY, &repo, None, json!({"new": "brand-new-key-1"})).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(*lock(&op.params), Value::Null);
        assert!(
            std::fs::read_dir(dir.path().join("tmp")).unwrap().next().is_none(),
            "the key file is removed"
        );
        let wrong = run(&engine, STATS, &repo, None, Value::Null).await;
        assert_eq!(wrong.error_code().as_deref(), Some("repo_wrong_password"));
    }

    #[tokio::test]
    async fn failures_hooks_and_replicas() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        // A replica that does not exist yet: the copy fails, the backup is a warning.
        let hooks = dir.path().join("hooks");
        std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = hooks.join("note.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$QUICKREST_EVENT $QUICKREST_STATUS\" >> {}\necho said $QUICKREST_EVENT\n",
                dir.path().join("hooks.log").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let failing = hooks.join("fail.sh");
        std::fs::write(&failing, "#!/bin/sh\necho no >&2\nexit 4\n").unwrap();
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
        document["hooks"] = json!({"before": "note.sh", "after": "note.sh", "failure": "note.sh"});
        let saved = store.save_plan(Some(&plan), &document).await.unwrap();
        let replica = store.config().repo(&saved.replicas[0].id).unwrap().clone();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), WARNING, "{:?}", op.with_log());
        assert_eq!(op.error_code().as_deref(), Some("replica_failed"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hooks.log")).unwrap(),
            "before running\nafter warning\n"
        );
        // Now the replica exists: the copy works.
        let replica_target = store.target(&replica, None).unwrap();
        engine
            .restic
            .run(
                &replica_target,
                &["init".into()],
                None,
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap()["replicas"][0]["ok"], true);
        // A failing before hook stops the backup, and the failure hook runs.
        document["hooks"] = json!({"before": "fail.sh", "failure": "note.sh"});
        document["replicas"] = json!([]);
        store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("hook_failed"));
        assert!(
            std::fs::read_to_string(dir.path().join("hooks.log"))
                .unwrap()
                .ends_with("failure running\n")
        );
        // A hook that became unsafe makes the plan invalid.
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o777)).unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("plan_invalid"));
        // A plan and a repository that are gone.
        assert_eq!(
            run(&engine, BACKUP, &repo, Some("zzzz9999"), Value::Null)
                .await
                .error_code()
                .as_deref(),
            Some("plan_unknown")
        );
        assert_eq!(
            run(&engine, PRUNE, "zzzz9999", None, Value::Null)
                .await
                .error_code()
                .as_deref(),
            Some("repo_unknown")
        );
        assert_eq!(
            run(&engine, KEY, "zzzz9999", None, Value::Null).await.error_code().as_deref(),
            Some("repo_unknown")
        );
        assert_eq!(
            run(&engine, "other", &repo, None, Value::Null).await.error_code().as_deref(),
            Some("internal_error")
        );
    }

    #[tokio::test]
    async fn a_hold_stops_new_operations() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let hold = engine.hold().await.expect("nothing runs");
        assert!(engine.is_held());
        assert!(engine.hold().await.is_none(), "one hold at a time");
        assert!(matches!(
            engine.submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null).await,
            Err(SubmitError::Held)
        ));
        drop(hold);
        assert!(!engine.is_held());
        let op = engine
            .submit(BACKUP, &repo, Some(&plan), "schedule", json!({"delay": 600}))
            .await
            .unwrap();
        assert!(engine.hold().await.is_none(), "an operation is queued");
        assert!(engine.cancel(op.id).await);
        assert!(engine.hold().await.is_some());
        engine.stop().await;
    }

    #[tokio::test]
    async fn retries_and_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["retries"] = json!(1);
        document["retry_delay"] = json!(1);
        store.save_plan(Some(&plan), &document).await.unwrap();
        // Missing sources: no retry, a failure.
        std::fs::remove_dir_all(dir.path().join("data/docs")).unwrap();
        std::fs::remove_dir_all(dir.path().join("data")).unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("paths_missing"));
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        // A failing restic is retried after a minute: cancel it while it waits.
        let locked = engine.repo_lock(&repo);
        let held = locked.write_owned().await;
        let op = engine
            .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
            .await
            .unwrap();
        assert!(matches!(
            engine.submit(BACKUP, &repo, Some(&plan), "manual", Value::Null).await,
            Err(SubmitError::Duplicate(_))
        ));
        assert_eq!(engine.status().len(), 1);
        assert_eq!(engine.active_count(), 1);
        assert!(engine.active(op.id).is_some());
        assert!(engine.cancel(op.id).await);
        drop(held);
        assert_eq!(op.status(), CANCELLED);
        assert!(!engine.cancel(op.id).await);
        // A random start delay: queued, with when it starts, until a cancel.
        let op = engine
            .submit(BACKUP, &repo, Some(&plan), "schedule", json!({"delay": 600}))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(op.status(), QUEUED);
        assert!(op.public()["progress"]["starts_at"].as_f64().unwrap() > history::now() + 500.0);
        assert!(engine.cancel(op.id).await);
        assert_eq!(op.status(), CANCELLED);
        let op = run(&engine, UNLOCK, &repo, None, json!({"delay": 1})).await;
        assert_eq!(op.status(), SUCCESS);
        assert!(op.with_log()["log"][0].as_str().unwrap().contains("random delay"));
        // A wrong key is not retried.
        store.set_global_key("not-the-key-000").await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("repo_wrong_password"));
        assert_eq!(engine.store.tested("repo", &repo)["state"], "failed");
        engine.resize();
        engine.stop().await;
        assert!(matches!(
            engine.submit(PRUNE, &repo, None, "manual", Value::Null).await,
            Err(SubmitError::ShuttingDown)
        ));
    }

    /// A plan kept forever refuses its retention run by hand: the counts it keeps for a
    /// change of mind are never applied.
    #[tokio::test]
    async fn a_plan_kept_forever_is_never_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let disk = engine.store.config().storages[0].id.clone();
        let extra =
            json!({"forget": false, "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}});
        let plan = plan_on(&engine.store, dir.path(), &disk, "forever", extra).await;
        let op = run(&engine, FORGET, &plan.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("retention_forever"));
    }

    #[tokio::test]
    async fn protected_snapshots_are_never_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let protected = Engine::new(
            Arc::clone(&engine.store),
            Arc::clone(&engine.restic),
            LogBuffer::new(10, false),
            "h",
            dir.path().join("tmp"),
            true,
        );
        let op = run(&protected, FORGET, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
        let op = run(&protected, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS);
        assert!(op.row().summary.unwrap().get("forgot").is_none());
        // Nor by hand in the console; reading is fine.
        let tag = json!({"args": ["tag", "--add", "x", "latest"]});
        let op = run(&protected, COMMAND, &repo, Some(&plan), tag).await;
        assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
        let op = run(&protected, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
        assert_eq!(op.status(), SUCCESS);
    }

    /// On a storage that refuses deletions, a backup leaves the retention to it, and a forget,
    /// a prune or a console command that writes is refused; reading still runs.
    #[tokio::test]
    async fn append_only_storages_are_never_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let storage = engine.store.config().repo(&repo).unwrap().storage.clone();
        let prunes = |engine: &Arc<Engine>| {
            crate::scheduler::schedules_of(&engine.store.config())
                .iter()
                .any(|s| s.repo == repo && s.kind == PRUNE)
        };
        engine.store.edit_config(|config| {
            for r in &mut config.repos {
                r.prune_schedule = "0 4 * * 0".into();
            }
        });
        assert!(prunes(&engine));
        engine.store.edit_config(|config| {
            for s in &mut config.storages {
                if s.id == storage {
                    s.append_only = true;
                }
            }
        });
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS);
        assert!(op.row().summary.unwrap().get("forgot").is_none());
        let log = op.with_log()["log"].to_string();
        assert!(log.contains("Retention not applied in"), "{log}");
        for (kind, params) in [
            (FORGET, Value::Null),
            (FORGET, json!({"snapshots": ["abcdef12"]})),
            (PRUNE, Value::Null),
            (COMMAND, json!({"args": ["tag", "--add", "x", "latest"]})),
        ] {
            let op = run(&engine, kind, &repo, Some(&plan), params).await;
            assert_eq!(op.error_code().as_deref(), Some("storage_append_only"), "{kind}");
        }
        let op = run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
        assert_eq!(op.status(), SUCCESS);
        // The scheduler leaves its prune out.
        assert!(!prunes(&engine));
    }

    /// The maintenance of an append-only REST server goes to its maintenance address with the
    /// login typed, applies the retention and prunes; the storage's own login is refused there.
    #[tokio::test]
    async fn maintains_append_only_storages() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, local_repo, _) = setup(dir.path()).await;
        let nas = engine
            .store
            .save_storage(
                None,
                &json!({"name": "nas", "kind": "rest", "location": "http://nas.test:8000/", "append_only": true,
                    "maintenance_location": "http://nas.test:8001/",
                    "secrets": {"RESTIC_REST_USERNAME": "writer", "RESTIC_REST_PASSWORD": "writer-pass"}}),
            )
            .await
            .unwrap()
            .id;
        let plan = plan_on(
            &engine.store,
            dir.path(),
            &nas,
            "docs",
            json!({"name": "Docs", "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}}),
        )
        .await;
        let repo = engine.store.config().repo(&plan.id).unwrap().clone();
        let target = engine.store.target(&repo, None).unwrap();
        assert_eq!(target.env["RESTIC_REST_USERNAME"], "writer");
        let init = engine
            .restic
            .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(init.exit_code, 0);
        std::fs::write(dir.path().join("rest-deleters"), "admin").unwrap();
        for _ in 0..2 {
            let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
        }
        let maintain = |login: Value| json!({"login": login, "retention": true, "prune": true});
        // Its own login cannot delete there.
        let op = run(
            &engine,
            MAINTAIN,
            &repo.id,
            None,
            maintain(json!({"user": "writer", "password": "w"})),
        )
        .await;
        assert_eq!(op.status(), crate::history::FAILED);
        let op = run(
            &engine,
            MAINTAIN,
            &repo.id,
            None,
            maintain(json!({"user": "admin", "password": "secret-typed"})),
        )
        .await;
        assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
        assert_eq!(op.row().summary.unwrap()["forgot"], json!(1));
        let log = op.with_log()["log"].to_string();
        assert!(log.contains("Maintenance of Docs") && !log.contains("secret-typed"), "{log}");
        // Only for an append-only storage, and only the provider's own options for rclone.
        let op = run(&engine, MAINTAIN, &local_repo, None, maintain(json!({}))).await;
        assert_eq!(op.error_code().as_deref(), Some("not_append_only"));
        let storage = crate::config::storage_from_json(
            &json!({"name": "S3", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS"}, "append_only": true}),
            "bkt00000",
            None,
        )
        .unwrap();
        let mut target = Target::default();
        let login = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        maintenance_target(
            &storage,
            &repo,
            &mut target,
            None,
            &login(&[("secret_access_key", "s"), ("access_key_id", "a")]),
        )
        .unwrap();
        assert_eq!(target.env["RCLONE_CONFIG_BKT00000_SECRET_ACCESS_KEY"], "s");
        assert_eq!(target.env["RCLONE_CONFIG_BKT00000_ACCESS_KEY_ID"], "a");
        let refused = maintenance_target(&storage, &repo, &mut target, None, &login(&[("type", "local")]));
        assert_eq!(refused.unwrap_err().code(), "option_not_allowed");
        // A password of rclone is given obscured, as rclone reads it; a key as it is.
        engine.set_sources(
            Arc::new(crate::rclone::tests::fake_rclone(dir.path())),
            dir.path().join("staging"),
        );
        let sftp = crate::config::storage_from_json(
            &json!({"name": "Sftp", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.test"}, "append_only": true}),
            "sftp0000",
            None,
        )
        .unwrap();
        let typed = engine
            .maintenance_login(&sftp, login(&[("user", "admin"), ("pass", "hunter2")]))
            .await
            .unwrap();
        assert_eq!(
            (typed["user"].as_str(), typed["pass"].as_str()),
            ("admin", "obscured-2retnuh")
        );
        let typed = engine
            .maintenance_login(&storage, login(&[("secret_access_key", "s")]))
            .await
            .unwrap();
        assert_eq!(typed["secret_access_key"], "s");
        // A REST address with a login in it is refused; one of its own is used.
        let nas = engine.store.config().storage(&repo.storage).unwrap().clone();
        let mut target = Target::default();
        let refused = maintenance_target(&nas, &repo, &mut target, Some("http://u:p@nas.test:9/"), &login(&[]));
        assert_eq!(refused.unwrap_err().code(), "location_invalid");
        maintenance_target(&nas, &repo, &mut target, Some("https://other.test/"), &login(&[])).unwrap();
        assert_eq!(target.url, "rest:https://other.test/docs");
        assert!(!target.env.contains_key("RESTIC_REST_USERNAME"));
    }

    #[tokio::test]
    async fn interrupted_backups_resume() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        // A first backup gives the estimate.
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        // A before hook that waits while a flag exists: the backup is stopped inside it.
        let hooks = dir.path().join("hooks");
        std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
        let flag = dir.path().join("hold");
        std::fs::write(&flag, "").unwrap();
        let script = hooks.join("wait.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh
while [ -e {} ]; do sleep 0.05; done
",
                flag.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["hooks"] = json!({"before": "wait.sh"});
        store.save_plan(Some(&plan), &document).await.unwrap();
        let op = engine
            .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
            .await
            .unwrap();
        let saved = loop {
            let record = engine.history.get(op.id).unwrap().unwrap();
            if record.progress.as_ref().is_some_and(|p| p["phase"] == "before_hook") {
                break record;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(saved.row.status, RUNNING);
        assert_eq!(saved.progress.unwrap()["estimate_files"], 1);
        assert_eq!(op.public()["progress"]["estimate_bytes"], 5);
        engine.stop().await;
        let left = engine.history.get(op.id).unwrap().unwrap();
        assert_eq!(left.row.status, RUNNING);
        assert!(left.log.unwrap().iter().any(|l| l.contains("Interrupted by a stop")));
        std::fs::remove_file(&flag).unwrap();
        drop(store);
        drop(engine);
        // The next start: queued again first, as a resume.
        let restart = |dir: &std::path::Path| {
            let store = Arc::new(store_in(dir));
            let (restic, _) = fake_restic(dir);
            Engine::new(
                store,
                Arc::new(restic),
                LogBuffer::new(1000, false),
                "testhost",
                dir.join("tmp"),
                false,
            )
        };
        let engine = restart(dir.path());
        engine.resume().await;
        let ops = engine.status();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["trigger"], RESUME);
        let resumed = engine.active(ops[0]["id"].as_i64().unwrap()).unwrap();
        resumed.finished().await;
        assert_eq!(resumed.status(), SUCCESS, "{:?}", resumed.with_log());
        let summary = resumed.row().summary.unwrap();
        assert_eq!(summary["resumes"], 1);
        assert_eq!(summary["resumed_from"], op.id);
        let old = engine.history.get(op.id).unwrap().unwrap();
        assert_eq!(old.row.status, history::INTERRUPTED);
        assert_eq!(old.progress.unwrap()["phase"], "before_hook");
        assert!(engine.history.get(resumed.id).unwrap().unwrap().progress.is_none());
        // A second resume() finds nothing.
        engine.resume().await;
        assert_eq!(engine.active_count(), 0);
        // Interrupted MAX_RESUMES times already, or of a plan with resume off: not queued again.
        let interrupted = |summary: Value| {
            let row = OpRow {
                kind: BACKUP.into(),
                plan: Some(plan.clone()),
                repo: Some(repo.clone()),
                trigger: RESUME.into(),
                status: RUNNING.into(),
                queued: history::now(),
                attempt: 1,
                summary: Some(summary),
                ..OpRow::default()
            };
            let id = engine.history.add(&row).unwrap();
            engine.history.update(id, &row, None).unwrap();
        };
        interrupted(json!({"resumes": MAX_RESUMES}));
        let engine = {
            drop(engine);
            restart(dir.path())
        };
        engine.resume().await;
        assert_eq!(engine.active_count(), 0);
        assert!(engine.logs.since(0).iter().any(|l| l.text.contains("not queued again")));
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["resume"] = json!(false);
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let row = OpRow {
            kind: BACKUP.into(),
            plan: Some(plan.clone()),
            repo: Some(repo.clone()),
            trigger: "manual".into(),
            status: QUEUED.into(),
            queued: history::now(),
            attempt: 1,
            ..OpRow::default()
        };
        engine.history.add(&row).unwrap();
        let engine = {
            drop(engine);
            restart(dir.path())
        };
        engine.resume().await;
        assert_eq!(engine.active_count(), 0);
    }

    #[tokio::test]
    async fn checks_rotate_over_slices() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["check_subset"] = json!("*/3");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let mut slices = Vec::new();
        for _ in 0..4 {
            let op = run(&engine, CHECK, &repo, None, Value::Null).await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
            slices.push(op.row().summary.unwrap()["slice"].as_str().unwrap().to_string());
        }
        assert_eq!(slices, ["1/3", "2/3", "3/3", "1/3"]);
        // Fewer slices now: the next one stays inside them.
        document["check_subset"] = json!("*/2");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, CHECK, &repo, None, Value::Null).await;
        assert_eq!(op.row().summary.unwrap()["slice"], "2/2");
        // A fixed share has no slice.
        document["check_subset"] = json!("10%");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let op = run(&engine, CHECK, &repo, None, Value::Null).await;
        assert!(op.row().summary.is_none());
    }

    #[tokio::test]
    async fn restore_tests_read_back_and_compare() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        // Nothing to test before the first backup.
        let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("no_snapshot"));
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let summary = op.row().summary.unwrap();
        assert_eq!((summary["files"].clone(), summary["compared"].clone()), (json!(1), json!(1)));
        let recorded: Value =
            serde_json::from_str(&engine.history.get_meta(&format!("verified:{repo}")).unwrap().unwrap()).unwrap();
        assert_eq!(recorded["files"], 1);
        // The source changed since: read back, not compared.
        let source = dir.path().join("data/docs/a.txt");
        std::fs::write(&source, "HELLO").unwrap();
        let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(op.row().summary.unwrap()["compared"], 0);
        // What the repository gives back differs from the unchanged source: a failure.
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS);
        let stored = std::fs::read_dir(dir.path().join("repos/disk/main/data"))
            .unwrap()
            .map(|e| e.unwrap().path().join(source.strip_prefix("/").unwrap()))
            .find(|p| p.exists() && std::fs::read_to_string(p).unwrap() == "HELLO")
            .unwrap();
        let times = std::fs::metadata(&stored).unwrap().modified().unwrap();
        std::fs::write(&stored, "HELLx").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stored)
            .unwrap()
            .set_modified(times)
            .unwrap();
        let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
        assert_eq!(op.error_code().as_deref(), Some("restore_mismatch"), "{:?}", op.with_log());
    }

    #[test]
    fn sources_compared_only_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let roots = vec![dir.path().join("data").to_string_lossy().into_owned()];
        std::fs::create_dir(dir.path().join("data")).unwrap();
        let file = dir.path().join("data/f");
        std::fs::write(&file, "abc").unwrap();
        let modified: chrono::DateTime<chrono::Utc> = std::fs::metadata(&file).unwrap().modified().unwrap().into();
        let stamp = modified.to_rfc3339_opts(chrono::SecondsFormat::Nanos, false);
        let path = file.to_string_lossy().into_owned();
        let hash = unchanged_source_hash(&path, &roots, 3, &stamp).unwrap();
        assert_eq!(
            hex::encode(hash),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(unchanged_source_hash(&path, &roots, 4, &stamp).is_none());
        assert!(unchanged_source_hash(&path, &roots, 3, "2001-01-01T00:00:00Z").is_none());
        assert!(unchanged_source_hash(&path, &roots, 3, "yesterday").is_none());
        assert!(unchanged_source_hash(&path, &["/elsewhere".to_string()], 3, &stamp).is_none());
        let link = dir.path().join("data/link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(unchanged_source_hash(&link.to_string_lossy(), &roots, 3, &stamp).is_none());
    }

    #[test]
    fn estimates() {
        let summary = json!({"total_files_processed": 4, "total_bytes_processed": 90});
        assert_eq!(
            Value::Object(estimate_of_summary(&summary).unwrap()),
            json!({"estimate_files": 4, "estimate_bytes": 90})
        );
        assert!(estimate_of_summary(&json!({"total_files_processed": 4})).is_none());
        // A scan that went further than the last estimate wins; one that did not, loses.
        let further = json!({"total_files": 9, "total_bytes": 200, "estimate_files": 4, "estimate_bytes": 90});
        assert_eq!(estimate_of_progress(&further).unwrap()["estimate_bytes"], 200);
        let early = json!({"total_files": 1, "total_bytes": 10, "estimate_files": 4, "estimate_bytes": 90});
        assert_eq!(estimate_of_progress(&early).unwrap()["estimate_bytes"], 90);
        assert!(estimate_of_progress(&json!({})).is_none());
    }

    #[test]
    fn progress_fields() {
        let progress = progress_of(&json!({"percent_done": 0.5, "total_files": "x", "current_files": ["/a/b"]}));
        assert_eq!(Value::Object(progress), json!({"percent_done": 0.5, "current": "/a/b"}));
        assert_eq!(OpError::Cancelled.code(), "cancelled");
        assert_eq!(OpError::Cancelled.text(), "cancelled");
        assert_eq!(OpError::from(ResticError::cancelled()), OpError::Cancelled);
    }
}
