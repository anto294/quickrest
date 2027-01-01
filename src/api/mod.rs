//! The core API of quickrest: JSON over a Unix socket, for the gateway only.
//!
//! This process runs as root (it reads what it backs up and writes what it restores), so the
//! network never reaches it: the gateway, run without privileges, holds the port, TLS, the
//! login, the CSRF check and the static files, and passes on only the requests it let
//! through, over a Unix socket that only its group can open. The guard checks the user at
//! the other end again on every connection (SO_PEERCRED), and logs every change in the audit
//! log with the user and client address the gateway sends.
//!
//! The key endpoints (REAUTH_PATHS) answer only requests the gateway marked with
//! HEADER_REAUTH, which it sets after checking the password (and the one-time code) sent
//! with the request: a stolen session alone cannot read or change a key.
//!
//! Every value is checked in config.rs and again, as a real path, in paths.rs.
//!
//! This file holds the guard, the router and what every route shares; the routes are in a
//! file for each area (snapshots, storages, plans, activity, system, keyring, state,
//! metrics).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::serve::IncomingStream;
use axum::{Json, Router};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use crate::alerts::Notifier;
use crate::alive;
use crate::config::{CONFIG_TAG, PIN_TAG, PLAN_TAG_PREFIX, Storage, check_repo_path, clean_path, latest_filter, within};
use crate::consts::{
    APPROVAL_NOTICE_PATH, COMMAND_CLIENT, HEADER_APPROVER, HEADER_CLIENT, HEADER_PLANS, HEADER_REAUTH, HEADER_ROLES,
    HEADER_USER, REAUTH_PATTERN, RECOVERY_PATH, SOURCE_ALERTS, SOURCE_AUDIT, SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC,
    STATE_IMPORT_PATH, STATE_MAX_BODY, VERSION,
};
use crate::cron;
use crate::dashboard;
use crate::engine::turns::Shared;
use crate::engine::{
    ADOPT, BACKUP, CHECK, COMMAND, Engine, FORGET, Hold, MAINTAIN, PIN, PRUNE, RECOVERY, RESTORE, STATS, SubmitError, UNLOCK,
    VERIFY,
};
use crate::history::{self, DONE, History, SUCCESS, WARNING};
use crate::keys::{self, KeyChangeError};
use crate::paths::{self, browse, check_local_repo};
use crate::procs::{LogBuffer, lock};
use crate::rclone::Rclone;
use crate::rclone::{JOTTACLOUD, LOGIN_TOKEN};
use crate::recovery::{self, SealError};
use crate::restic::{DUMP, EXIT_LOCKED, EXIT_NO_REPO, EXIT_OK, Outcome, Redactor, Restic, ResticError, Target, snapshot_id};
use crate::roles;
use crate::selfbackup::{self, STATE_SEAL};
use crate::store::{Store, StoreError};
use crate::updates::Updates;

mod activity;
mod archives;
mod dump;
mod idle;
mod keyring;
mod metrics;
mod plans;
mod snapshots;
mod state;
mod storages;
mod system;
#[cfg(test)]
pub mod tests;

use self::activity::{
    cancel_operation, get_logs, get_operation, get_operations, get_steps, post_approval_notice, post_notify_test,
    post_remove_operations,
};
use self::archives::{delete_archive, get_all_archives, get_archive, get_archives, post_archive};
use self::keyring::{
    post_key, post_key_reveal, post_recovery_kit, post_recovery_kit_saved, post_recovery_restore, post_repo_key,
};
pub use self::metrics::g15;
use self::metrics::get_metrics;
#[cfg(test)]
use self::metrics::labels;
use self::plans::{
    delete_plan, get_written, plan_operation, plan_write_command, post_plan_dry_run, post_plan_same_disk, post_use_copy,
    save_new_plan, save_plan,
};
pub use self::plans::{plan_deleted, plan_saved};
use self::snapshots::{
    deletions_waiting, get_deletions, get_diff, get_download, get_find, get_ls, get_restore_folders, get_snapshots,
    post_adopt_snapshots, post_forget_snapshots, post_keep_deletions, post_maintain, post_pin_snapshot, post_restore,
    post_restore_preview, post_unpin_snapshot,
};
#[cfg(test)]
use self::snapshots::{download_name, find_patterns, name_matches};
use self::state::{
    delete_state_copy, get_state_copies, post_state_copy, post_state_copy_restore, post_state_export, post_state_import,
};
#[cfg(test)]
use self::storages::repository_summary;
pub use self::storages::{IS_NEW, storage_saved};
use self::storages::{
    delete_sign_in, delete_storage, get_sign_in, get_storage_folders, post_certificates, post_host_keys,
    post_probe_repository, post_sign_in, post_sign_in_answer, save_new_storage, save_storage, test_storage,
};
#[cfg(test)]
use self::system::storage_space;
use self::system::{
    disk_space, get_browse, get_calendar, get_calendar_past, get_containers, get_cron, get_dashboard, get_declared_export,
    get_disks, get_report, get_system, post_declared_apply, post_declared_check, post_update_check, post_update_install,
};

/// What a command may do (command_router), besides command_may.
const COMMAND_ROLES: &str = "operator,restorer";
/// Where the command line has the configuration as code applied: on its own socket alone.
pub const DECLARED_APPLY_PATH: &str = "/api/v1/declared/apply";
/// Where it has a file of configuration as code checked: there too.
pub const DECLARED_CHECK_PATH: &str = "/api/v1/declared/check";
/// The largest body of both: a file of declared::MAX_FILE bytes, as JSON.
const DECLARED_MAX_BODY: usize = 4 * 1024 * 1024;
/// The paths that need HEADER_REAUTH.
static REAUTH_PATHS: LazyLock<Regex> = LazyLock::new(|| Regex::new(REAUTH_PATTERN).expect("valid"));
/// The ID of a repository, remote or plan in a path.
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]{8}$").expect("valid"));
/// The same audit line again within this long is counted instead of logged again.
pub const AUDIT_REPEAT: Duration = Duration::from_secs(60);
/// How long a repository's snapshot list is kept before it is read again, for what
/// changes it from outside QuickRest (another machine, restic by hand).
pub const SNAPSHOT_LIST_MAX_AGE: Duration = Duration::from_secs(6 * 3600);
/// A listing of a snapshot folder gives at most this many entries.
pub const LS_LIMIT: usize = 5000;
/// The longest search for a file name.
const FIND_PATTERN_MAX: usize = 200;
/// The snapshots one restic find reads, newest first: a search stops once it has enough.
const FIND_BATCH: usize = 10;
/// How long a search may take in all, from its request on, under the gateway's own
/// limit (CORE_TIMEOUT).
const FIND_TIME: Duration = Duration::from_secs(90);
/// The longest value of a maintenance's login.
const MAX_LOGIN_VALUE: usize = 1024;
/// How long a read of the page waits for a repository held alone (a prune, a deletion, a
/// console command that writes) before answering repo_busy, well under CORE_TIMEOUT.
const READ_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
/// How long the answer to a key change waits for its end, under CORE_TIMEOUT: past it the
/// change goes on, and the answer says so.
const KEY_ANSWER: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 100 });
/// The requests that only look, for long and one at a time: they stop when who asked goes
/// away, and leave their place to the next. Every other one is finished (guard).
const STOP_WITH_CLIENT: &[&str] = &["/api/v1/plans/dry-run", "/api/v1/repos/{repo}/restore/preview"];
/// How long the preview of a restore may take in all, like a search (FIND_TIME).
const PREVIEW_TIME: Duration = Duration::from_secs(90);
/// Removing more operations than this at once is refused.
pub const OPERATIONS_REMOVE_MAX: usize = 500;
/// For how long it is told that the history was damaged and is a new one, in seconds: a week.
const DAMAGE_TOLD: f64 = 7.0 * 86400.0;
/// The IDs named one by one in the audit line of a removal; the rest are counted.
const AUDIT_IDS: usize = 20;
/// Removing more snapshots than this at once is refused.
pub const FORGET_MAX: usize = 200;
/// A test of a repository takes at most this long.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a dry run of a plan may count, under the gateway's own limit (CORE_TIMEOUT):
/// what it counted until then is given, marked as cut.
const DRY_RUN_TIME: Duration = Duration::from_secs(60);
/// How long the look at what the files of a plan stand on may take: it reads a few small files.
const GROUND_TIME: Duration = Duration::from_secs(5);
/// The hosts, the folders and the patterns of a repository about to be imported that are told, at most.
const PROBE_NAMES: usize = 50;
/// The largest request body.
pub const MAX_BODY: usize = 256 * 1024;
/// The latest timestamp the calendar takes (year 9999).
const MAX_STAMP: i64 = 253_402_300_799;
/// Most entries a storage's folder listing reads.
const FOLDER_LIMIT: usize = 2000;
/// The size of a piece of a download.
const DOWNLOAD_CHUNK: usize = 64 * 1024;
/// The end of restic's error output kept for the answer.
const ERROR_TAIL: usize = 500;

// ---------------------------
//   Parts
// ---------------------------
/// What the handlers use.
pub struct Parts {
    /// The configuration and secrets.
    pub store: Arc<Store>,
    /// The operations.
    pub engine: Arc<Engine>,
    /// Runs restic.
    pub restic: Arc<Restic>,
    /// Runs rclone.
    pub rclone: Arc<Rclone>,
    /// The record of the operations.
    pub history: Arc<History>,
    /// The log of the core.
    pub logs: Arc<LogBuffer>,
    /// The notifications.
    pub notifier: Arc<Notifier>,
    /// The host name in the snapshots.
    pub host: String,
    /// PROTECT_SNAPSHOTS.
    pub protect: bool,
    /// Problems found at the start (restic missing, roots unset...): [{code, params}].
    pub checks: Vec<Value>,
    /// The new releases.
    pub updates: Arc<Updates>,
    /// CONFIG_DIR.
    pub config_dir: PathBuf,
    /// When the core started (seconds).
    pub started: f64,
    /// The configuration as code (CONFIG_AS_CODE) and its last reading.
    pub declared: Arc<crate::declared::Declared>,
    /// The disks plugged in when needed.
    pub disks: Arc<crate::disks::Watch>,
    /// Looks at the containers of this machine.
    pub containers: Arc<crate::containers::Containers>,
    /// The turns of what goes one at a time.
    pub turns: Turns,
    /// Who signs in to a storage's service through a browser.
    pub sign_ins: crate::signin::SignIns,
}

// ---------------------------
//   Turns
// ---------------------------
/// What only looks, for long, goes one at a time (STOP_WITH_CLIENT): whose turn it is.
#[derive(Debug)]
pub struct Turns {
    /// The preview of a restore: it reads the files in place to compare them.
    preview: Turn,
    /// The dry run of a plan: it walks whole folders as root.
    dry_run: Turn,
    /// What the folders of a plan stand on: quick, but for a network share that does not answer.
    ground: Turn,
}

// ---------------------------
//   Turn
// ---------------------------
/// The place of one that looks, and how long it may keep it.
#[derive(Debug)]
struct Turn {
    /// Taken while one looks.
    place: tokio::sync::Semaphore,
    /// How long at most.
    most: Duration,
    /// Less than that, for a test that waits for the end of it.
    #[cfg(test)]
    less: std::sync::OnceLock<Duration>,
}

// ---------------------------
//   Turn impl
// ---------------------------
impl Turn {
    /// A free place, for so long at most.
    fn new(most: Duration) -> Self {
        Self {
            place: tokio::sync::Semaphore::new(1),
            most,
            #[cfg(test)]
            less: std::sync::OnceLock::new(),
        }
    }

    /// How long one may take.
    fn most(&self) -> Duration {
        #[cfg(test)]
        if let Some(less) = self.less.get() {
            return *less;
        }
        self.most
    }
}

// ---------------------------
//   Turns Default
// ---------------------------
impl Default for Turns {
    /// Every turn is free.
    fn default() -> Self {
        Self {
            preview: Turn::new(PREVIEW_TIME),
            dry_run: Turn::new(DRY_RUN_TIME),
            ground: Turn::new(GROUND_TIME),
        }
    }
}

// ---------------------------
//   AuditLog
// ---------------------------
/// The audit lines, with a run of the same line counted: the line, then how many more came in its minute.
pub struct AuditLog {
    /// Where the lines go.
    logs: Arc<LogBuffer>,
    /// (last line, when it was logged, repeats since, a flush is pending).
    state: Mutex<(String, Option<Instant>, u64, bool)>,
}

// ---------------------------
//   AuditLog impl
// ---------------------------
impl AuditLog {
    /// An audit log writing to logs.
    pub fn new(logs: Arc<LogBuffer>) -> Arc<Self> {
        Arc::new(Self {
            logs,
            state: Mutex::new((String::new(), None, 0, false)),
        })
    }

    /// Log line, or count it when it is the last one again within AUDIT_REPEAT of when that was logged.
    pub fn write(self: &Arc<Self>, line: &str) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        if state.0 == line && state.1.is_some_and(|at| now.duration_since(at) < AUDIT_REPEAT) {
            state.2 += 1;
            if !state.3 {
                state.3 = true;
                let wait = AUDIT_REPEAT.saturating_sub(now.duration_since(state.1.unwrap_or(now)));
                let audit = Arc::clone(self);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(async move {
                        tokio::time::sleep(wait).await;
                        audit.flush();
                    });
                }
            }
            return;
        }
        Self::flush_locked(&self.logs, &mut state);
        self.logs.add(SOURCE_AUDIT, line);
        *state = (line.to_string(), Some(now), 0, false);
    }

    /// Log how many times the last line came again, if it did; the next one is logged afresh.
    pub fn flush(&self) {
        Self::flush_locked(&self.logs, &mut lock(&self.state));
    }

    /// flush with the state held.
    fn flush_locked(logs: &LogBuffer, state: &mut (String, Option<Instant>, u64, bool)) {
        if state.2 > 0 {
            logs.add(SOURCE_AUDIT, &format!("{} (and {} more like it)", state.0, state.2));
        }
        *state = (String::new(), None, 0, false);
    }
}

// ---------------------------
//   Peer
// ---------------------------
/// The user ID of the process at the other end of the socket.
#[derive(Debug, Clone, Copy)]
pub struct Peer(pub Option<u32>);

// ---------------------------
//   Peer Connected
// ---------------------------
impl Connected<IncomingStream<'_, UnixListener>> for Peer {
    /// Read SO_PEERCRED when the connection is accepted.
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        Self(stream.io().peer_cred().ok().map(|cred| cred.uid()))
    }
}

/// The state of the router.
#[derive(Clone)]
struct App {
    /// What the handlers use.
    parts: Arc<Parts>,
    /// The users that may connect; None lets anyone (the tests).
    peers: Option<Arc<Vec<u32>>>,
    /// The audit log.
    audit: Arc<AuditLog>,
    /// Whether this is the socket of the command line (command_router).
    commands: bool,
}

// ---------------------------
//   error
// ---------------------------
/// An error answer that the page translates by its code.
pub fn error(status: u16, code: &str) -> Response {
    error_with(status, code, &json!([]))
}

// ---------------------------
//   error_with
// ---------------------------
/// An error answer with its problems: its name, and the code that people know it by.
pub fn error_with(status: u16, code: &str, problems: &Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let number = crate::errors::code(code);
    (status, Json(json!({"error": code, "number": number, "problems": problems}))).into_response()
}

// ---------------------------
//   restic_error
// ---------------------------
/// A 502 with the end of restic's error.
fn restic_error(code: &str, text: &str) -> Response {
    error_with(
        502,
        code,
        &json!([{"field": "", "code": code, "params": {"text": error_tail(text)}}]),
    )
}

/// The end of what restic said, short enough for an answer.
fn error_tail(text: &str) -> String {
    let skip = text.chars().count().saturating_sub(ERROR_TAIL);
    text.chars().skip(skip).collect()
}

// ---------------------------
//   run_error
// ---------------------------
/// The answer for a run of restic that failed: its own code when it says what is wrong (a
/// locked repository, a wrong password), and the last lines restic wrote.
fn run_error(outcome: &Outcome) -> Response {
    restic_error(&outcome.code("restic_failed"), &outcome.error_text())
}

// ---------------------------
//   read_json
// ---------------------------
/// The JSON body, or a 400 answer (for a body nested too deep too).
fn read_json(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice(body).map_err(|_| error(400, "invalid_json"))
}

// ---------------------------
//   store_error
// ---------------------------
/// The answer for an error of a configuration change.
fn store_error(parts: &Parts, err: StoreError) -> Response {
    match err {
        StoreError::Invalid(status, code, problems) => {
            error_with(status, code, &serde_json::to_value(problems).unwrap_or_default())
        }
        StoreError::Broken => error(409, "config_broken"),
        StoreError::Io(err) => {
            parts
                .logs
                .add(SOURCE_RESTIC, &format!("ERROR: cannot save the configuration: {err}"));
            error(500, "save_failed")
        }
        StoreError::Rclone(err) => error(500, err.code),
    }
}

// ---------------------------
//   guard
// ---------------------------
/// Answer only the users of peers (the gateway, and root); key paths only re-authenticated; audit every change.
async fn guard(State(app): State<App>, ConnectInfo(peer): ConnectInfo<Peer>, request: Request, next: Next) -> Response {
    if let Some(peers) = &app.peers
        && !peer.0.is_some_and(|uid| peers.contains(&uid))
    {
        return error(403, "forbidden");
    }
    let mut request = request;
    if app.commands {
        as_command(request.headers_mut());
    }
    let path = request.uri().path().to_string();
    // The router decodes the path, REAUTH_PATHS does not: an escaped character could hide
    // a key path from the check. No path of the API holds one.
    if path.contains('%') {
        return error(400, "bad_request");
    }
    if REAUTH_PATHS.is_match(&path) && request.headers().get(HEADER_REAUTH).is_none_or(|v| v != "1") {
        return error(403, "reauth_required");
    }
    let caller = Caller::of(request.headers());
    let template = request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(String::new, |m| m.as_str().to_string());
    // A refusal is audited whatever the method: someone tried what their roles do not allow.
    let refused = |code: &str| {
        app.audit.write(&format!(
            "{} {path} by {:?} from {:?}: 403 ({code})",
            request.method(),
            header_name(request.headers(), HEADER_USER),
            header_text(request.headers(), HEADER_CLIENT),
        ));
    };
    let need = roles::need(request.method(), &template, &path);
    if !(roles::allows(&caller.roles, need) || (app.commands && command_may(request.method(), &template, &path))) {
        refused("role_forbidden");
        return error(403, "role_forbidden");
    }
    if let Some(plans) = &caller.plans {
        let config = app.parts.store.config();
        let plan_of_repo = |repo: &str| {
            config
                .plans
                .iter()
                .find(|p| p.places().iter().any(|(r, ..)| *r == repo))
                .map(|p| p.id.clone())
        };
        if !roles::in_scope(&template, &path, plans, plan_of_repo) {
            refused("token_out_of_scope");
            return error(403, "token_out_of_scope");
        }
    }
    request.extensions_mut().insert(caller);
    let method = request.method().clone();
    if method == Method::GET || method == Method::HEAD {
        return next.run(request).await;
    }
    // The gateway's notice of a request for approval: the gateway audits the request itself.
    if path == APPROVAL_NOTICE_PATH {
        return next.run(request).await;
    }
    let (user, client) = (
        header_name(request.headers(), HEADER_USER),
        header_text(request.headers(), HEADER_CLIENT),
    );
    let approved = request
        .headers()
        .get(HEADER_APPROVER)
        .and_then(|v| v.to_str().ok())
        .map(crate::text::name_of_header)
        .map_or_else(String::new, |approver| format!(", approved by {approver:?}"));
    let work = async move {
        let response = next.run(request).await;
        // The path keeps %0A encoded, and the user is quoted: a client cannot add lines of its own to the log.
        app.audit.write(&format!(
            "{method} {path} by {user:?}{approved} from {client:?}: {}",
            response.status().as_u16()
        ));
        response
    };
    if STOP_WITH_CLIENT.contains(&template.as_str()) {
        return work.await;
    }
    // In a task of its own: when who asked goes away (a page closed, the gateway's time over),
    // this future is dropped wherever it waits. A change stopped there would be made by half,
    // and one already made would have no line in the audit log.
    tokio::spawn(work).await.unwrap_or_else(|_| error(500, "internal_error"))
}

// ---------------------------
//   as_command
// ---------------------------
/// Make the headers those of a command, whatever came: the roles COMMAND_ROLES, no password
/// given again, nobody's approval. Only who asked is kept, for the audit log.
///
/// So a command does what an operator and a restorer may do, and nothing that the page asks the
/// password again for: the four eyes are the gateway's (approvals.rs), and a command does not
/// pass there. Root can do all of it in other ways; what this keeps out is a mistake.
fn as_command(headers: &mut HeaderMap) {
    for name in [HEADER_REAUTH, HEADER_APPROVER, HEADER_PLANS] {
        headers.remove(name);
    }
    headers.insert(HEADER_ROLES, HeaderValue::from_static(COMMAND_ROLES));
    headers.insert(HEADER_CLIENT, HeaderValue::from_static(COMMAND_CLIENT));
}

// ---------------------------
//   command_may
// ---------------------------
/// Whether a command may make a request that its roles do not allow (an administrator's): make,
/// change and delete plans and storages, let a copy take the place of a repository, pause a plan and
/// let it run again, count what a backup would hold, run a command of restic's that only reads, look
/// into a storage, at a repository there and at the containers of the machine, tell a plan as the command that
/// makes it, sign in to the service of a storage, change the settings, send a test notification, list and make the
/// copies of the state, note that the recovery kit was put away, look for an update, take operations out of the
/// history, and check and apply the configuration as code. One by one, so that a command does what quickrest has a
/// word for, and no more. What the page asks the password for is refused all the same: a command has none.
fn command_may(method: &Method, template: &str, path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or_default();
    match (method.as_str(), template) {
        (
            "POST",
            DECLARED_APPLY_PATH
            | DECLARED_CHECK_PATH
            | "/api/v1/plans"
            | "/api/v1/storages"
            | "/api/v1/storages/sign-in"
            | "/api/v1/plans/dry-run"
            | "/api/v1/notify/test"
            | "/api/v1/state/copies"
            | "/api/v1/recovery-kit/saved"
            | "/api/v1/storages/{storage}/repository"
            | "/api/v1/repos/{repo}/use"
            | "/api/v1/operations/remove"
            | "/api/v1/update/check",
        )
        | (
            "GET",
            "/api/v1/state/copies"
            | "/api/v1/storages/{storage}/folders"
            | "/api/v1/containers"
            | "/api/v1/plans/{plan}/written",
        )
        | ("GET" | "POST" | "DELETE", "/api/v1/storages/sign-in/{id}")
        | ("PUT", "/api/v1/settings")
        | ("PUT" | "DELETE", "/api/v1/plans/{plan}" | "/api/v1/storages/{storage}") => true,
        ("POST", "/api/v1/plans/{plan}/{op}") => matches!(last, "pause" | "resume" | "command"),
        _ => false,
    }
}

// ---------------------------
//   Caller
// ---------------------------
/// Who sent a request, as the gateway says: the name, the roles, and the plans of a token kept to some.
#[derive(Debug, Clone)]
pub struct Caller {
    /// The name (header_name).
    pub user: String,
    /// The roles (roles.rs).
    pub roles: Vec<String>,
    /// The plans a token is kept to; None: every plan.
    pub plans: Option<Vec<String>>,
}

// ---------------------------
//   Caller impl
// ---------------------------
impl Caller {
    /// The caller of a request's headers.
    ///
    /// Without HEADER_ROLES an admin: only the gateway and root reach the socket, and the
    /// gateway always sends the header (built from scratch, never the client's). A header
    /// that names no role gives no role.
    fn of(headers: &HeaderMap) -> Self {
        let roles = match headers.get(HEADER_ROLES).map(|v| v.to_str().unwrap_or_default()) {
            None => vec![roles::ADMIN.to_string()],
            Some(text) => roles::parse(text.split(',')).unwrap_or_default(),
        };
        let plans = headers.get(HEADER_PLANS).map(|v| {
            v.to_str()
                .unwrap_or_default()
                .split(',')
                .filter(|p| ID.is_match(p))
                .map(str::to_string)
                .collect()
        });
        let user = header_name(headers, HEADER_USER);
        Self { user, roles, plans }
    }

    /// Whether the caller may see the repository's operations: always, unless it is a token
    /// kept to plans that do not hold it.
    fn sees_repo(&self, config: &crate::config::Config, repo: &str) -> bool {
        let Some(plans) = &self.plans else {
            return true;
        };
        config
            .plans
            .iter()
            .any(|p| plans.contains(&p.id) && p.places().iter().any(|(r, ..)| *r == repo))
    }
}

// ---------------------------
//   header_text
// ---------------------------
/// A header's value as text, or "?".
fn header_text(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("?").to_string()
}

/// The name in a header the gateway set (HEADER_USER, HEADER_APPROVER), as it was before
/// text::header_name encoded it; "?" when there is none.
fn header_name(headers: &HeaderMap, name: &str) -> String {
    crate::text::name_of_header(&header_text(headers, name))
}

// ---------------------------
//   router
// ---------------------------
/// The core API; peers are the user IDs that may connect (None: anyone, as in the tests).
pub fn router(parts: Arc<Parts>, peers: Option<Vec<u32>>) -> (Router, Arc<AuditLog>) {
    routes(parts, peers, false)
}

// ---------------------------
//   command_router
// ---------------------------
/// The core API for the command line (cli/), on a socket of its own: uid is the only user that
/// may connect, and every request has the roles and the limits as_command gives it.
pub fn command_router(parts: Arc<Parts>, uid: u32) -> (Router, Arc<AuditLog>) {
    routes(parts, Some(vec![uid]), true)
}

/// The routes, for the gateway or for the command line.
fn routes(parts: Arc<Parts>, peers: Option<Vec<u32>>, commands: bool) -> (Router, Arc<AuditLog>) {
    let audit = AuditLog::new(Arc::clone(&parts.logs));
    let app = App {
        parts,
        peers: peers.map(Arc::new),
        audit: Arc::clone(&audit),
        commands,
    };
    let mut router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/settings", put(put_settings))
        .route("/api/v1/storages", post(save_new_storage))
        .route("/api/v1/storages/sign-in", post(post_sign_in))
        .route(
            "/api/v1/storages/sign-in/{id}",
            get(get_sign_in).post(post_sign_in_answer).delete(delete_sign_in),
        )
        .route("/api/v1/storages/{storage}", put(save_storage).delete(delete_storage))
        .route("/api/v1/storages/{storage}/test", post(test_storage))
        .route("/api/v1/storages/{storage}/folders", get(get_storage_folders))
        .route("/api/v1/storages/{storage}/repository", post(post_probe_repository))
        .route("/api/v1/certificates", post(post_certificates))
        .route("/api/v1/host-keys", post(post_host_keys))
        .route("/api/v1/repos/{repo}/test", post(test_repo))
        .route("/api/v1/repos/{repo}/{op}", post(repo_operation))
        .route("/api/v1/repos/{repo}/snapshots", get(get_snapshots))
        .route("/api/v1/repos/{repo}/snapshots/forget", post(post_forget_snapshots))
        .route("/api/v1/repos/{repo}/snapshots/pin", post(post_pin_snapshot))
        .route("/api/v1/repos/{repo}/snapshots/unpin", post(post_unpin_snapshot))
        .route("/api/v1/repos/{repo}/snapshots/adopt", post(post_adopt_snapshots))
        .route("/api/v1/deletions", get(get_deletions))
        .route("/api/v1/deletions/keep", post(post_keep_deletions))
        .route("/api/v1/repos/{repo}/maintain", post(post_maintain))
        .route("/api/v1/repos/{repo}/ls", get(get_ls))
        .route("/api/v1/repos/{repo}/diff", get(get_diff))
        .route("/api/v1/repos/{repo}/find", get(get_find))
        .route("/api/v1/repos/{repo}/download", get(get_download))
        .route("/api/v1/archives", get(get_all_archives))
        .route("/api/v1/repos/{repo}/archives", get(get_archives).post(post_archive))
        .route(
            "/api/v1/repos/{repo}/archives/{archive}",
            get(get_archive).delete(delete_archive),
        )
        .route("/api/v1/repos/{repo}/restore", post(post_restore))
        .route("/api/v1/repos/{repo}/restore/preview", post(post_restore_preview))
        .route("/api/v1/restore/folders", get(get_restore_folders))
        .route("/api/v1/repos/{repo}/key", post(post_repo_key))
        .route("/api/v1/repos/{repo}/use", post(post_use_copy))
        .route("/api/v1/plans", post(save_new_plan))
        .route("/api/v1/plans/dry-run", post(post_plan_dry_run))
        .route("/api/v1/plans/same-disk", post(post_plan_same_disk))
        .route("/api/v1/plans/{plan}", put(save_plan).delete(delete_plan))
        .route("/api/v1/plans/{plan}/written", get(get_written))
        .route("/api/v1/plans/{plan}/{op}", post(plan_operation))
        .route("/api/v1/plans/{plan}/command/write", post(plan_write_command))
        .route("/api/v1/operations", get(get_operations))
        .route("/api/v1/operations/remove", post(post_remove_operations))
        .route("/api/v1/operations/{op}", get(get_operation))
        .route("/api/v1/operations/{op}/steps", get(get_steps))
        .route("/api/v1/operations/{op}/cancel", post(cancel_operation))
        .route("/api/v1/logs", get(get_logs))
        .route("/api/v1/notify/test", post(post_notify_test))
        .route(APPROVAL_NOTICE_PATH, post(post_approval_notice))
        .route("/api/v1/cron", get(get_cron))
        .route("/api/v1/dashboard", get(get_dashboard))
        .route("/api/v1/report", get(get_report))
        .route("/api/v1/declared/export", get(get_declared_export))
        .route("/api/v1/disks", get(get_disks))
        .route("/api/v1/containers", get(get_containers))
        .route("/api/v1/calendar", get(get_calendar))
        .route("/api/v1/calendar/past", get(get_calendar_past))
        .route("/api/v1/browse", get(get_browse))
        .route("/api/v1/key", post(post_key))
        .route("/api/v1/key/reveal", post(post_key_reveal))
        .route("/api/v1/recovery-kit", post(post_recovery_kit))
        .route("/api/v1/recovery-kit/saved", post(post_recovery_kit_saved))
        .route(
            RECOVERY_PATH,
            post(post_recovery_restore).layer(DefaultBodyLimit::max(STATE_MAX_BODY)),
        )
        .route("/api/v1/state/export", post(post_state_export))
        .route(
            STATE_IMPORT_PATH,
            post(post_state_import).layer(DefaultBodyLimit::max(STATE_MAX_BODY)),
        )
        .route("/api/v1/state/copies", get(get_state_copies).post(post_state_copy))
        .route("/api/v1/state/copies/{name}", axum::routing::delete(delete_state_copy))
        .route("/api/v1/state/copies/{name}/restore", post(post_state_copy_restore))
        .route("/api/v1/system", get(get_system))
        .route("/api/v1/update/check", post(post_update_check))
        .route("/api/v1/update/install", post(post_update_install))
        .route("/metrics", get(get_metrics));
    // Never the gateway's: a secret of the document is read from the file it names, as root, and
    // an administrator of the page may not have any file of the machine read.
    if commands {
        let whole = || DefaultBodyLimit::max(DECLARED_MAX_BODY);
        router = router
            .route(DECLARED_APPLY_PATH, post(post_declared_apply).layer(whole()))
            .route(DECLARED_CHECK_PATH, post(post_declared_check).layer(whole()));
    }
    let router = router
        .fallback(|| async { error(404, "not_found") })
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(app);
    (router, audit)
}

// ---------------------------
//   serve
// ---------------------------
/// Answer on listener until stop is cancelled.
pub async fn serve(listener: UnixListener, router: Router, stop: CancellationToken) -> std::io::Result<()> {
    axum::serve(listener, router.into_make_service_with_connect_info::<Peer>())
        .with_graceful_shutdown(stop.cancelled_owned())
        .await
}

/// A value of the query, or "".
fn query<'a>(map: &'a HashMap<String, String>, name: &str) -> &'a str {
    map.get(name).map_or("", String::as_str)
}

/// The blocking work of f, off the event loop.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(|_| error(500, "internal_error"))
}

// ---------------------------
//   get_status
// ---------------------------
/// The operations under way, the last backup and next run of each plan, the problems found at the start.
async fn get_status(State(app): State<App>, Extension(caller): Extension<Caller>) -> Response {
    let parts = Arc::clone(&app.parts);
    let config = parts.store.config();
    let history = Arc::clone(&parts.history);
    let now = history::now();
    // Before the history is read: a backup that ends meanwhile is still told as running, and the
    // next time as ended, with the plan's last backup. The other way round it could be told as
    // ended with the backup before: a page draws the plan at that end, and would go on showing it.
    let operations = parts.engine.status(&caller.user);
    // Everything that reads a file or the history waits off the event loop: a copy of the
    // history (VACUUM INTO) can hold the database for seconds.
    let (updates, store, host) = (Arc::clone(&parts.updates), Arc::clone(&parts.store), parts.host.clone());
    let notifier = Arc::clone(&parts.notifier);
    let reads = blocking(move || {
        let plans = config
            .plans
            .iter()
            .map(|plan| {
                let last = history.last(BACKUP, Some(&plan.id), None, DONE).ok().flatten();
                let good = history.last_good(BACKUP, &plan.id).ok().flatten();
                let next = next_run(plan, now);
                let verified = history
                    .get_meta(&format!("verified:{}", plan.id))
                    .ok()
                    .flatten()
                    .and_then(|v| serde_json::from_str::<Value>(&v).ok());
                let doubts = dashboard::doubts_told(&config, &history, &plan.id).unwrap_or_else(|_| json!([]));
                let lacks = crate::engine::lacks(&history, &plan.id);
                let copies = crate::copies::told(&history, plan, now).unwrap_or_default();
                json!({
                    "id": plan.id, "last": last, "last_good": good, "next": next, "verified": verified, "doubts": doubts,
                    "lacks": lacks, "copies": copies,
                })
            })
            .collect::<Vec<_>>();
        let kit = recovery::state(&store.config(), &store.vault(), &host);
        let undelivered = notifier.undelivered();
        (plans, kit, cron::zone(), updates.status(), store.revision(), undelivered)
    })
    .await;
    let Ok((plans, kit, zone, update, revision, undelivered)) = reads else {
        return error(500, "internal_error");
    };
    Json(json!({
        "version": *VERSION,
        "operations": operations,
        "plans": plans,
        "config_rev": revision,
        "checks": checks_now(&parts),
        "broken": parts.store.broken().is_some(),
        "protect": parts.protect,
        "delete_delay": parts.engine.delete_delay(),
        // Another number whenever the files prepared for download are others: to read them again.
        "archives": parts.engine.archives().map(|all| all.revision()),
        "deletions": deletions_waiting(&parts),
        "recovery_kit": kit,
        "undelivered": undelivered,
        "log_seq": parts.logs.last_seq(),
        "zone": zone,
        "update": update,
        "declared": parts.declared.status(),
        "disks": parts.disks.status(&parts.store.config()),
    }))
    .into_response()
}

/// When the schedule of a plan runs it next, None for a plan that is paused or has none.
fn next_run(plan: &crate::config::Plan, now: f64) -> Option<i64> {
    // A wall clock in seconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    let now = now as i64;
    let schedule = Some(&plan.schedule).filter(|schedule| plan.enabled && !schedule.is_empty())?;
    cron::parse(schedule).ok()?.next(now)
}

/// For the page, that the history was damaged: the one there is was begun in its place, not longer ago than
/// DAMAGE_TOLD.
fn damage(begun: Option<f64>, now: f64) -> Option<Value> {
    begun.filter(|begun| now - begun < DAMAGE_TOLD)?;
    let file = format!("{}{}", crate::consts::HISTORY_DB, history::BROKEN);
    Some(json!({"code": "history_damaged", "params": {"file": file}}))
}

/// The checks made at the start that still hold: a configuration mended since (an import,
/// a copy brought back) no longer shows as broken. And that the history was damaged (damage).
fn checks_now(parts: &Parts) -> Vec<Value> {
    let broken = parts.store.broken().is_some();
    let problems = !parts.store.load_problems().is_empty();
    parts
        .checks
        .iter()
        .filter(|check| match check["code"].as_str() {
            Some("config_broken") => broken,
            Some("config_problems") => problems,
            Some("roots_missing") => crate::core::nothing_there(&parts.disks, &parts.store.roots.backup),
            _ => true,
        })
        .cloned()
        .chain(damage(parts.history.begun(), history::now()))
        .collect()
}

// ---------------------------
//   get_config
// ---------------------------
/// The configuration without secrets, the roots and the choices the page offers.
async fn get_config(State(app): State<App>) -> Response {
    let (store, disks) = (Arc::clone(&app.parts.store), Arc::clone(&app.parts.disks));
    let read = move || {
        let mut data = store.public();
        // Which storages are off this machine: what backs up there outlives it.
        let config = store.config();
        for item in data["storages"].as_array_mut().into_iter().flatten() {
            let storage = config.storage(item["id"].as_str().unwrap_or_default());
            item["offsite"] = json!(storage.is_some_and(|storage| disks.offsite(storage)));
            // And which goes away with the container, with all that is backed up there.
            let inside = |storage: &Storage| storage.kind == "local" && disks.inside(&storage.location);
            item["inside"] = json!(storage.is_some_and(inside));
        }
        let of_roots = &store.roots;
        // One on a share is taken to be there: nobody may answer who looks into it, and the page would not open.
        let gone = |root: &&String| !disks.told_by_path(root) && !paths::is_folder(root);
        let inside = of_roots
            .restore
            .iter()
            .chain(&of_roots.repo)
            .filter(|root| disks.inside(root));
        data["roots"] = json!({
            "backup": of_roots.backup, "restore": of_roots.restore, "inplace": of_roots.inplace, "repo": of_roots.repo,
            "inside": inside.collect::<std::collections::BTreeSet<_>>(), "usual": disks.usual(&of_roots.backup),
            "absent": of_roots.backup.iter().filter(gone).collect::<Vec<_>>(),
        });
        // The repositories among the files of each plan: its own, which it leaves out, and others.
        let real = |path: &str| PathBuf::from(disks.real(path));
        let places = crate::held::Places::look(&config, &real, &disks.seen());
        for item in data["plans"].as_array_mut().into_iter().flatten() {
            let plan = config.plan(item["id"].as_str().unwrap_or_default());
            item["repositories"] = json!(plan.map(|plan| places.among(&plan.into())).unwrap_or_default());
        }
        data
    };
    let Ok(mut data) = blocking(read).await else {
        return error(500, "internal_error");
    };
    let parts = &app.parts;
    let roots = &parts.store.roots;
    // Whether a plan can read its folders from snapshots: some ZFS or btrfs in BACKUP_ROOTS;
    // and what this install lacks to take and use one (its sandbox), "" when nothing.
    let (store, backup) = (Arc::clone(&parts.store), roots.backup.clone());
    let (possible, problem) = blocking(move || {
        let tools = store.snapshot_tools();
        let filesystems = crate::fssnap::filesystems(&tools, &backup);
        (!filesystems.is_empty(), crate::fssnap::problem(&tools, &filesystems))
    })
    .await
    .unwrap_or((false, ""));
    data["snapshots_possible"] = json!(possible);
    data["snapshots_problem"] = json!(problem);
    // Whether a plan may have its containers stopped.
    data["containers_stop"] = json!(!parts.store.sockets().no_stop);
    // What this install lacks to dump a database inside a Podman container, "" when nothing.
    data["podman_problem"] = json!(crate::dbdump::podman_problem(&parts.store.sockets(), false));
    // Where the local copies of storage folders go, and the room there, for the plan editor.
    data["staging"] = match parts.engine.staging().map(|p| p.to_string_lossy().into_owned()) {
        Some(path) => {
            // Of one on a share whose server is off nobody can tell the room.
            let answers = alive::answers_still(&path, alive::GLANCE).await;
            let folders = [("staging", path.clone())];
            let disk = blocking(move || if answers { disk_space(&folders) } else { Vec::new() });
            let disk = disk.await.unwrap_or_default();
            let room = disk.first();
            json!({"path": path, "free": room.map(|d| d["free"].clone()), "total": room.map(|d| d["total"].clone())})
        }
        None => Value::Null,
    };
    data["host"] = json!(parts.host);
    data["protect"] = json!(parts.protect);
    data["load_problems"] = serde_json::to_value(parts.store.load_problems()).unwrap_or_default();
    Json(data).into_response()
}

// ---------------------------
//   put_settings
// ---------------------------
/// Save the settings. A shorter delay of deletions needs the password again (the gateway
/// checks one sent with any request and says so in HEADER_REAUTH); DELETE_DELAY_HOURS
/// leaves it as it is. A body without the delay, or without a setting the file names,
/// keeps the saved value: leaving one out is no way around its check.
async fn put_settings(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let mut data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let current = serde_json::to_value(&app.parts.store.config().settings).unwrap_or_default();
    let saved = app.parts.store.config().settings.delete_delay;
    if let Some(body) = data.as_object_mut() {
        body.entry("delete_delay").or_insert(json!(saved));
        // The settings the file names keep its values: one left out or null stays as saved.
        for key in app.parts.declared.settings() {
            if let Some(value) = current.get(&key)
                && body.get(&key).is_none_or(Value::is_null)
            {
                body.insert(key, value.clone());
            }
        }
    }
    if let Some(delay) = data.get("delete_delay").and_then(Value::as_i64)
        && delay != saved
    {
        if app.parts.engine.delete_delay_forced().is_some() {
            return error(409, "delete_delay_forced");
        }
        if delay < saved && headers.get(HEADER_REAUTH).is_none_or(|v| v != "1") {
            return error(403, "reauth_required");
        }
    }
    // One sent otherwise is refused.
    for key in app.parts.declared.settings() {
        if data.get(&key).is_some_and(|v| Some(v) != current.get(&key) && !v.is_null()) {
            return error(409, "managed_by_file");
        }
    }
    match app.parts.store.save_settings(&data).await {
        Ok(settings) => {
            app.parts.engine.resize();
            Json(settings).into_response()
        }
        Err(err) => store_error(&app.parts, err),
    }
}

// ---------------------------
//   Failure
// ---------------------------
/// Why a test failed.
struct Failure {
    /// The page's code.
    code: String,
    /// The values of the code's placeholders (the address that did not answer), or null.
    params: Value,
    /// What was said, for the log (without secrets), or "".
    text: String,
}

// ---------------------------
//   Failure impl
// ---------------------------
impl Failure {
    /// A failure that its code tells whole.
    fn coded(code: &str) -> Self {
        Self {
            code: code.into(),
            params: Value::Null,
            text: String::new(),
        }
    }

    /// With what was said among its values, in one line, when its code alone does not tell why.
    fn told(mut self) -> Self {
        let why = crate::text::reason(&self.text);
        if UNTOLD.contains(&self.code.as_str()) && self.params.is_null() && !why.is_empty() {
            self.params = json!({"text": why});
        }
        self
    }
}

// ---------------------------
//   heard
// ---------------------------
/// Whether the folder of a repository or a storage, inside roots, answers (alive.rs): the failure of one on a share
/// whose server is off. Any other place passes: one that is not on this machine, and one outside, which is not looked
/// at to be refused.
async fn heard(place: &str, roots: &[String]) -> Result<(), Failure> {
    if !within(place, roots) || alive::answers(place, alive::BRIEF).await {
        return Ok(());
    }
    Err(Failure {
        params: json!({"text": place}),
        ..Failure::coded(alive::SILENT)
    })
}

// ---------------------------
//   heard_all
// ---------------------------
/// Whether some folders of this machine answer, of those inside roots: else what is told to who asked for them.
async fn heard_all(folders: &[String], roots: &[String]) -> Result<(), Response> {
    let folders = folders.iter().filter_map(|folder| clean_path(folder));
    let folders: Vec<String> = folders.filter(|folder| within(folder, roots)).collect();
    let silent = alive::silent(&folders, alive::BRIEF).await;
    if silent.is_empty() {
        return Ok(());
    }
    let problem = json!([{"field": "", "code": alive::SILENT, "params": {"text": silent.join(", ")}}]);
    Err(error_with(409, alive::SILENT, &problem))
}

/// The codes of a failure that say that something went wrong, and not what.
const UNTOLD: [&str; 4] = ["rclone_failed", "restic_failed", "repo_init_failed", "test_timeout"];

// ---------------------------
//   Failure From<ResticError>
// ---------------------------
impl From<ResticError> for Failure {
    /// What restic said.
    fn from(err: ResticError) -> Self {
        Self {
            code: err.code,
            params: Value::Null,
            text: err.text,
        }
    }
}

/// How long a repository may take to open before its server is asked whether it is there.
const PATIENCE: Duration = Duration::from_secs(5);

// ---------------------------
//   run_test
// ---------------------------
/// Open a repository (restic cat config), within limit; with init, create it when there is none.
///
/// restic tries a server that does not answer again and again, for longer than the test may
/// take, and says nothing meanwhile: after PATIENCE the server is asked beside it, and one
/// that cannot be reached ends the test with the reason and the address; so does a share that is
/// not there. Only while nothing was written: a creation is never cut short for it. What was said up
/// to then tells why a test took too long.
///
/// It takes a lock, as a backup would, so one where nothing can be written is told. Not while an operation of
/// here has the repository alone, a check of some hours for example: restic would refuse it, and that is no
/// problem of the repository, that somebody would unlock.
async fn run_test(parts: &Arc<Parts>, repo_id: &str, init: bool, limit: Duration) -> Result<(), Failure> {
    let Some(repo) = parts.store.config().repo(repo_id).cloned() else {
        return Err(Failure::coded("not_found"));
    };
    let (url, roots) = (repo.url.clone(), parts.store.roots.repo.clone());
    heard(&url, &roots).await?;
    match blocking(move || check_local_repo(&url, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(Failure::coded(err.code)),
        Err(_) => return Err(Failure::coded("internal_error")),
    }
    // The repository and its key of the same moment: it may be made with that key just below.
    let (config, vault) = parts.store.config_and_vault();
    let Some(repo) = config.repo(repo_id) else {
        return Err(Failure::coded("not_found"));
    };
    let mut target = parts
        .store
        .target(repo, Some(&vault))
        .map_err(|err| Failure::coded(err.code()))?;
    target.asked = true;
    let cancel = CancellationToken::new();
    let turns = parts.engine.turns(repo_id);
    let cat = |alone: bool| {
        let words = ["cat", "config", "--no-lock"];
        words[..if alone { 3 } else { 2 }]
            .iter()
            .map(|word| (*word).to_string())
            .collect::<Vec<_>>()
    };
    let words = Mutex::new(Vec::new());
    let hear = |line: &str| lock(&words).push(line.to_string());
    let unreached = async {
        tokio::time::sleep(PATIENCE).await;
        match storages::unreached(parts, repo).await {
            Some(failure) => failure,
            // It is there: what is wrong, if anything is, is for restic to say.
            None => std::future::pending().await,
        }
    };
    let attempt = async {
        let opened = async {
            let alone = turns.holder().is_some();
            let (mut first, mut second) = (hear, hear);
            let result = parts
                .restic
                .run(&target, &cat(alone), None, Some(&mut first), None, true, &cancel)
                .await;
            // One took it in the meantime.
            let locked = result.as_ref().is_ok_and(|result| result.exit_code == EXIT_LOCKED);
            if locked && !alone && turns.holder().is_some() {
                return parts
                    .restic
                    .run(&target, &cat(true), None, Some(&mut second), None, true, &cancel)
                    .await;
            }
            result
        };
        let mut result = tokio::select! {
            result = opened => result?,
            failure = unreached => return Err(failure),
        };
        if result.exit_code == EXIT_NO_REPO && init {
            parts
                .logs
                .add(SOURCE_RESTIC, &format!("Creating the repository {}", repo.name));
            let args = ["init".to_string()];
            let make = async |target: &Target| {
                let mut told = hear;
                let made = parts.restic.run(target, &args, None, Some(&mut told), None, false, &cancel);
                made.await
            };
            let mut created = make(&target).await?;
            if created.exit_code != EXIT_OK {
                let said = created.error_text();
                let mut failure: Failure = ResticError::exited(&said, created.exit_code, "repo_init_failed").into();
                match storages::first_of(parts, repo).await {
                    storages::First::Missing(missing) => (failure.code, failure.params) = (missing.code, missing.params),
                    // rclone makes the bucket of a new repository without a look, and a key for one bucket may
                    // make none: it is told that this one is there.
                    storages::First::There(Some(variable)) if said.contains(crate::rclone::NOT_MADE) => {
                        parts.logs.add(SOURCE_RESTIC, BUCKET_AS_IT_IS);
                        let mut there = target.clone();
                        there.plain.insert(variable, "true".into());
                        created = make(&there).await?;
                        failure = ResticError::exited(&created.error_text(), created.exit_code, "repo_init_failed").into();
                    }
                    storages::First::There(_) | storages::First::Unknown => {}
                }
                if created.exit_code != EXIT_OK {
                    return Err(failure);
                }
            }
            // Only a creation that happened is in the audit log.
            parts
                .logs
                .add(SOURCE_AUDIT, &format!("Repository {} created ({})", repo.name, repo.url));
            // Where one was lost: what is kept of that one, its last restore test, the configuration that was
            // saved in it, says nothing of this one, which has none.
            let (history, id) = (Arc::clone(&parts.history), repo.id.clone());
            let _ = blocking(move || dashboard::repository_moved(&history, &id, history::now())).await;
            // A new repository gets its recovery key at once; one that failed shows in the kit's state.
            let _ = parts.engine.submit(RECOVERY, &repo.id, None, "auto", Value::Null).await;
            result = parts
                .restic
                .run(&target, &cat(false), None, None, None, true, &cancel)
                .await?;
        }
        if result.exit_code != EXIT_OK {
            return Err(ResticError::exited(&result.error_text(), result.exit_code, "restic_failed").into());
        }
        Ok(())
    };
    let ended = tokio::time::timeout(limit, attempt).await;
    let failure = match ended {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(failure)) => failure,
        Err(_) => Failure {
            text: lock(&words).join("\n"),
            ..Failure::coded("test_timeout")
        },
    };
    let why = if failure.text.is_empty() {
        &failure.code
    } else {
        &failure.text
    };
    parts.logs.add(SOURCE_RESTIC, &format!("Test of {} failed: {why}", repo.name));
    Err(failure.told())
}

/// What the log says when rclone could not make the bucket of a new repository, and it is there.
const BUCKET_AS_IT_IS: &str =
    "This login may make no bucket or container, and this one is there: making the repository in it as it is";

/// The history.db meta key (with a repository's ID) of a repository to create when its disk
/// is plugged in: its plan was saved while it was away.
pub const CREATE_ON_PLUG: &str = "create_on_plug:";

// ---------------------------
//   test_and_record
// ---------------------------
/// Test a repository, record the outcome with the fingerprint from before the test, and return
/// its state. One on a disk that is not plugged in is not tested: its state stays, with
/// "waiting": "disk_absent", and one to create is created when the disk is plugged in.
///
/// One that answers, on a storage whose own test had failed, has the storage tested again: the server
/// was off then, or it did not show the login what is at its top.
pub async fn test_and_record(parts: &Arc<Parts>, repo_id: &str, init: bool) -> Value {
    if parts.engine.waits_for_disk(repo_id).is_some() {
        if init {
            let _ = parts.history.set_meta(&format!("{CREATE_ON_PLUG}{repo_id}"), "1");
        }
        let mut state = parts.store.tested("repo", repo_id);
        if let Value::Object(map) = &mut state {
            map.insert("waiting".into(), json!("disk_absent"));
        }
        return state;
    }
    let fingerprint = parts.store.fingerprint("repo", repo_id);
    // Plugged in but not mounted: nothing is created in the empty folder under it.
    let result = if parts.engine.disk_not_mounted(repo_id).await.is_some() {
        Err(Failure::coded("disk_not_mounted"))
    } else {
        run_test(parts, repo_id, init, TEST_TIMEOUT).await
    };
    let (code, params) = result.err().map_or_else(Default::default, |f| (f.code, f.params));
    let (store, id, answers) = (Arc::clone(&parts.store), repo_id.to_string(), code.is_empty());
    let (state, doubted) = blocking(move || {
        store.record_test("repo", &id, answers, &code, &params, Some(fingerprint));
        let storage = store.config().repo(&id).map(|repo| repo.storage.clone());
        let doubted =
            storage.filter(|storage| answers && store.tested("storage", storage)["state"] == crate::store::TESTED_FAILED);
        (store.tested("repo", &id), doubted)
    })
    .await
    .unwrap_or_default();
    if let Some(storage) = doubted {
        storages::test_storage_now(parts, &storage).await;
    }
    state
}

// ---------------------------
//   test_repo
// ---------------------------
/// Test a repository now; with {"create": true}, create it when there is none there (a
/// repository that went missing is never created again unasked: it may be a disk not
/// mounted). The creation is in the audit log.
async fn test_repo(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    if app.parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    let create = if body.is_empty() {
        false
    } else {
        match read_json(&body) {
            Ok(data) => data.get("create").and_then(Value::as_bool).unwrap_or(false),
            Err(response) => return response,
        }
    };
    let tested = test_and_record(&app.parts, &id, create).await;
    if create {
        // A repository made now, where one went missing: not the list of the one before.
        app.parts.engine.drop_snapshot_lists(vec![id]).await;
    }
    Json(tested).into_response()
}

// ---------------------------
//   submit
// ---------------------------
/// Queue an operation: 202 with it, 409 when the same one is queued or running.
async fn submit(parts: &Parts, kind: &str, repo: &str, plan: Option<&str>, params: Value) -> Response {
    if parts.engine.waits_for_disk(repo).is_some() {
        return error(409, "disk_absent");
    }
    match parts.engine.submit(kind, repo, plan, "manual", params).await {
        Ok(op) => (StatusCode::ACCEPTED, Json(op.public())).into_response(),
        Err(SubmitError::Duplicate(op)) => (
            StatusCode::CONFLICT,
            Json(json!({"error": "already_queued", "number": crate::errors::code("already_queued"), "problems": [], "operation": op})),
        )
            .into_response(),
        Err(SubmitError::ShuttingDown) => error(409, "shutting_down"),
        Err(SubmitError::Held) => error(409, "state_changing"),
        Err(SubmitError::Storage(err)) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: {kind} not started, the history cannot be written ({err})"),
            );
            error(500, "history_unwritable")
        }
    }
}

// ---------------------------
//   repo_operation
// ---------------------------
/// Queue prune, check, unlock or stats of a repository.
async fn repo_operation(State(app): State<App>, Path((id, op)): Path<(String, String)>) -> Response {
    let kind = match op.as_str() {
        "prune" => PRUNE,
        "check" => CHECK,
        "unlock" => UNLOCK,
        "stats" => STATS,
        "recovery" => RECOVERY,
        "verify" => VERIFY,
        _ => return error(404, "not_found"),
    };
    let config = app.parts.store.config();
    if config.repo(&id).is_none() {
        return error(404, "not_found");
    }
    if kind == PRUNE && append_only(&config, &id) {
        return error(409, "storage_append_only");
    }
    submit(&app.parts, kind, &id, None, Value::Null).await
}

// ---------------------------
//   append_only
// ---------------------------
/// Whether the repository's storage refuses deletions: nothing is forgotten nor pruned there.
fn append_only(config: &crate::config::Config, repo: &str) -> bool {
    config
        .repo(repo)
        .and_then(|r| config.storage(&r.storage))
        .is_some_and(|s| s.append_only)
}

// ---------------------------
//   read_repo
// ---------------------------
/// Share a repository, to read it, before the operations that wait to have it alone, and beside a check that has it;
/// any other one is waited for, READ_WAIT at most: else repo_busy, rather than the gateway's timeout. target then has
/// the key of now: the operation waited for may have changed it. And it is asked: a lock that
/// another machine, or a run that did not end, left in the repository is told in seconds too.
async fn read_repo(parts: &Parts, id: &str, target: &mut Target) -> Result<Shared, Response> {
    let shared = tokio::time::timeout(READ_WAIT, parts.engine.turns(id).read_first())
        .await
        .map_err(|_| error(409, "repo_busy"))?;
    if let Some(key) = parts.store.key_now(id) {
        target.password = key;
    }
    target.asked = true;
    target.unlocked = shared.is_beside();
    Ok(shared)
}

// ---------------------------
//   repo_target
// ---------------------------
/// The ID and target of a repository, or an error answer (409 disk_absent on a disk that
/// is not plugged in: never read, which would only try to mount it).
async fn repo_target(parts: &Parts, id: &str) -> Result<Target, Response> {
    let repo = parts
        .store
        .config()
        .repo(id)
        .cloned()
        .ok_or_else(|| error(404, "not_found"))?;
    if parts.engine.waits_for_disk(id).is_some() {
        return Err(error(409, "disk_absent"));
    }
    if parts.engine.disk_not_mounted(id).await.is_some() {
        return Err(error(409, "disk_not_mounted"));
    }
    let (url, roots) = (repo.url.clone(), parts.store.roots.repo.clone());
    heard_all(std::slice::from_ref(&url), &roots).await?;
    blocking(move || check_local_repo(&url, &roots))
        .await?
        .map_err(|err| error(409, err.code))?;
    parts.store.target(&repo, None).map_err(|err| error(409, err.code()))
}

// ---------------------------
//   repo_plan
// ---------------------------
/// The plan of a repository, empty when it has none.
fn repo_plan(parts: &Parts, id: &str) -> String {
    parts.store.config().repo(id).map(|r| r.plan.clone()).unwrap_or_default()
}
