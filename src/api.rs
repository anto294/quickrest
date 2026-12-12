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

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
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
use crate::config::{CONFIG_TAG, PIN_TAG, PLAN_TAG_PREFIX, check_repo_path, clean_path, latest_filter};
use crate::consts::{
    APPROVAL_NOTICE_PATH, HEADER_APPROVER, HEADER_CLIENT, HEADER_PLANS, HEADER_REAUTH, HEADER_ROLES, HEADER_USER,
    REAUTH_PATTERN, SOURCE_AUDIT, SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC, STATE_IMPORT_PATH, STATE_MAX_BODY, VERSION,
};
use crate::cron;
use crate::dashboard;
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
use crate::restic::{EXIT_NO_REPO, EXIT_OK, Redactor, Restic, ResticError, Target, snapshot_id};
use crate::roles;
use crate::selfbackup::{self, STATE_SEAL};
use crate::store::{Store, StoreError};
use crate::updates::Updates;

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
/// How long a read of the page waits for a repository held alone (a prune, a check, a
/// console command that writes) before answering repo_busy, well under CORE_TIMEOUT.
const READ_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
/// A restore of more paths than this at once is refused.
pub const RESTORE_MAX_PATHS: usize = 100;
/// Removing more operations than this at once is refused.
pub const OPERATIONS_REMOVE_MAX: usize = 500;
/// The IDs named one by one in the audit line of a removal; the rest are counted.
const AUDIT_IDS: usize = 20;
/// Removing more snapshots than this at once is refused.
pub const FORGET_MAX: usize = 200;
/// A test of a repository takes at most this long.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a dry run of a plan may count, under the gateway's own limit (CORE_TIMEOUT):
/// what it counted until then is given, marked as cut.
const DRY_RUN_TIME: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });
/// One dry run at a time: it walks whole folders as root.
static DRY_RUN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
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
/// An error answer with its problems.
pub fn error_with(status: u16, code: &str, problems: &Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({"error": code, "problems": problems}))).into_response()
}

// ---------------------------
//   restic_error
// ---------------------------
/// A 502 with the end of restic's error.
fn restic_error(code: &str, text: &str) -> Response {
    let skip = text.chars().count().saturating_sub(ERROR_TAIL);
    let tail: String = text.chars().skip(skip).collect();
    error_with(502, code, &json!([{"field": "", "code": code, "params": {"text": tail}}]))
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
    if !roles::allows(&caller.roles, roles::need(request.method(), &template, &path)) {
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
    let mut request = request;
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
    let response = next.run(request).await;
    // The path keeps %0A encoded, and the user is quoted: a client cannot add lines of its own to the log.
    app.audit.write(&format!(
        "{method} {path} by {user:?}{approved} from {client:?}: {}",
        response.status().as_u16()
    ));
    response
}

// ---------------------------
//   Caller
// ---------------------------
/// Who sent a request, as the gateway says: the roles, and the plans of a token kept to some.
#[derive(Debug, Clone)]
pub struct Caller {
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
        Self { roles, plans }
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
    let audit = AuditLog::new(Arc::clone(&parts.logs));
    let app = App {
        parts,
        peers: peers.map(Arc::new),
        audit: Arc::clone(&audit),
    };
    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/settings", put(put_settings))
        .route("/api/v1/storages", post(save_new_storage))
        .route("/api/v1/storages/{storage}", put(save_storage).delete(delete_storage))
        .route("/api/v1/storages/{storage}/test", post(test_storage))
        .route("/api/v1/storages/{storage}/folders", get(get_storage_folders))
        .route("/api/v1/storages/{storage}/repository", post(post_probe_repository))
        .route("/api/v1/certificates", post(post_certificates))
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
        .route("/api/v1/repos/{repo}/restore", post(post_restore))
        .route("/api/v1/repos/{repo}/key", post(post_repo_key))
        .route("/api/v1/plans", post(save_new_plan))
        .route("/api/v1/plans/dry-run", post(post_plan_dry_run))
        .route("/api/v1/plans/{plan}", put(save_plan).delete(delete_plan))
        .route("/api/v1/plans/{plan}/{op}", post(plan_operation))
        .route("/api/v1/plans/{plan}/command/write", post(plan_write_command))
        .route("/api/v1/operations", get(get_operations))
        .route("/api/v1/operations/remove", post(post_remove_operations))
        .route("/api/v1/operations/{op}", get(get_operation))
        .route("/api/v1/operations/{op}/cancel", post(cancel_operation))
        .route("/api/v1/logs", get(get_logs))
        .route("/api/v1/notify/test", post(post_notify_test))
        .route(APPROVAL_NOTICE_PATH, post(post_approval_notice))
        .route("/api/v1/cron", get(get_cron))
        .route("/api/v1/dashboard", get(get_dashboard))
        .route("/api/v1/report", get(get_report))
        .route("/api/v1/declared/export", get(get_declared_export))
        .route("/api/v1/disks", get(get_disks))
        .route("/api/v1/calendar", get(get_calendar))
        .route("/api/v1/browse", get(get_browse))
        .route("/api/v1/key", post(post_key))
        .route("/api/v1/key/reveal", post(post_key_reveal))
        .route("/api/v1/recovery-kit", post(post_recovery_kit))
        .route("/api/v1/recovery-kit/saved", post(post_recovery_kit_saved))
        .route("/api/v1/recovery/restore", post(post_recovery_restore))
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
        .route("/metrics", get(get_metrics))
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
async fn get_status(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    let config = parts.store.config();
    let history = Arc::clone(&parts.history);
    let now = history::now();
    // Everything that reads a file or the history waits off the event loop: a copy of the
    // history (VACUUM INTO) can hold the database for seconds.
    let (updates, store, host) = (Arc::clone(&parts.updates), Arc::clone(&parts.store), parts.host.clone());
    let reads = blocking(move || {
        let plans = config
            .plans
            .iter()
            .map(|plan| {
                let last = history.last(BACKUP, Some(&plan.id), None, DONE).ok().flatten();
                let good = history.last(BACKUP, Some(&plan.id), None, &[SUCCESS, WARNING]).ok().flatten();
                // A wall clock in seconds fits an i64.
                #[allow(clippy::cast_possible_truncation)]
                let next = (plan.enabled && !plan.schedule.is_empty())
                    .then(|| cron::parse(&plan.schedule).ok().and_then(|c| c.next(now as i64)))
                    .flatten();
                let verified = history
                    .get_meta(&format!("verified:{}", plan.id))
                    .ok()
                    .flatten()
                    .and_then(|v| serde_json::from_str::<Value>(&v).ok());
                json!({"id": plan.id, "last": last, "last_good": good, "next": next, "verified": verified})
            })
            .collect::<Vec<_>>();
        let kit = recovery::state(&store.config(), &store.vault(), &host);
        (plans, kit, cron::zone(), updates.status())
    })
    .await;
    let Ok((plans, kit, zone, update)) = reads else {
        return error(500, "internal_error");
    };
    Json(json!({
        "version": *VERSION,
        "operations": parts.engine.status(),
        "plans": plans,
        "checks": checks_now(&parts),
        "broken": parts.store.broken().is_some(),
        "protect": parts.protect,
        "delete_delay": parts.engine.delete_delay(),
        "deletions": deletions_waiting(&parts),
        "recovery_kit": kit,
        "log_seq": parts.logs.last_seq(),
        "zone": zone,
        "update": update,
        "declared": parts.declared.status(),
        "disks": parts.disks.status(&parts.store.config()),
    }))
    .into_response()
}

/// The checks made at the start that still hold: a configuration mended since (an import,
/// a copy brought back) no longer shows as broken.
fn checks_now(parts: &Parts) -> Vec<Value> {
    let broken = parts.store.broken().is_some();
    let problems = !parts.store.load_problems().is_empty();
    parts
        .checks
        .iter()
        .filter(|check| match check["code"].as_str() {
            Some("config_broken") => broken,
            Some("config_problems") => problems,
            _ => true,
        })
        .cloned()
        .collect()
}

// ---------------------------
//   get_config
// ---------------------------
/// The configuration without secrets, the roots and the choices the page offers.
async fn get_config(State(app): State<App>) -> Response {
    let store = Arc::clone(&app.parts.store);
    let Ok(mut data) = blocking(move || store.public()).await else {
        return error(500, "internal_error");
    };
    let parts = &app.parts;
    let roots = &parts.store.roots;
    data["roots"] = json!({"backup": roots.backup, "restore": roots.restore, "repo": roots.repo});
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
    // What this install lacks to dump a database inside a Podman container, "" when nothing.
    data["podman_problem"] = json!(crate::dbdump::podman_problem());
    // Where the local copies of storage folders go, and the room there, for the plan editor.
    data["staging"] = match parts.engine.staging().map(|p| p.to_string_lossy().into_owned()) {
        Some(path) => {
            let folders = [("staging", path.clone())];
            let disk = blocking(move || disk_space(&folders)).await.unwrap_or_default();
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
//   run_test
// ---------------------------
/// Open a repository (restic cat config); with init, create it when there is none. The error code, or "".
async fn run_test(parts: &Parts, repo_id: &str, init: bool) -> String {
    let Some(repo) = parts.store.config().repo(repo_id).cloned() else {
        return "not_found".into();
    };
    let (url, roots) = (repo.url.clone(), parts.store.roots.repo.clone());
    match blocking(move || check_local_repo(&url, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return err.code.to_string(),
        Err(_) => return "internal_error".into(),
    }
    let Ok(target) = parts.store.target(&repo, None) else {
        return "global_key_unset".into();
    };
    let cancel = CancellationToken::new();
    let cat = ["cat".to_string(), "config".into()];
    let attempt = async {
        let mut result = parts.restic.run(&target, &cat, None, None, None, true, &cancel).await?;
        if result.exit_code == EXIT_NO_REPO && init {
            parts
                .logs
                .add(SOURCE_RESTIC, &format!("Creating the repository {}", repo.name));
            let created = parts
                .restic
                .run(&target, &["init".into()], None, None, None, false, &cancel)
                .await?;
            if created.exit_code != EXIT_OK {
                return Err(ResticError::exited(
                    &created.error_text(),
                    created.exit_code,
                    "repo_init_failed",
                ));
            }
            // Only a creation that happened is in the audit log.
            parts
                .logs
                .add(SOURCE_AUDIT, &format!("Repository {} created ({})", repo.name, repo.url));
            // A new repository gets its recovery key at once; one that failed shows in the kit's state.
            let _ = parts.engine.submit(RECOVERY, &repo.id, None, "auto", Value::Null).await;
            result = parts.restic.run(&target, &cat, None, None, None, true, &cancel).await?;
        }
        if result.exit_code != EXIT_OK {
            return Err(ResticError::exited(&result.error_text(), result.exit_code, "restic_failed"));
        }
        Ok(())
    };
    match tokio::time::timeout(TEST_TIMEOUT, attempt).await {
        Ok(Ok(())) => String::new(),
        Ok(Err(err)) => {
            parts
                .logs
                .add(SOURCE_RESTIC, &format!("Test of {} failed: {}", repo.name, err.text));
            err.code
        }
        Err(_) => "test_timeout".into(),
    }
}

/// The history.db meta key (with a repository's ID) of a repository to create when its disk
/// is plugged in: its plan was saved while it was away.
pub const CREATE_ON_PLUG: &str = "create_on_plug:";

// ---------------------------
//   test_and_record
// ---------------------------
/// Test a repository, record the outcome with the fingerprint from before the test, and return
/// its state. One on a disk that is not plugged in is not tested: its state stays, with
/// "waiting": "disk_absent", and one to create is created when the disk is plugged in.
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
    let code = if parts.engine.disk_not_mounted(repo_id).await.is_some() {
        "disk_not_mounted".to_string()
    } else {
        run_test(parts, repo_id, init).await
    };
    let (store, id) = (Arc::clone(&parts.store), repo_id.to_string());
    blocking(move || {
        store.record_test("repo", &id, code.is_empty(), &code, Some(fingerprint));
        store.tested("repo", &id)
    })
    .await
    .unwrap_or_default()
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
            Json(json!({"error": "already_queued", "problems": [], "operation": op})),
        )
            .into_response(),
        Err(SubmitError::ShuttingDown) => error(409, "shutting_down"),
        Err(SubmitError::Held) => error(409, "state_changing"),
        Err(SubmitError::Storage(_)) => error(500, "internal_error"),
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
/// Share a repository with the other reads, waiting at most READ_WAIT for an operation
/// that holds it alone; else repo_busy, rather than the gateway's timeout.
async fn read_repo(parts: &Parts, id: &str) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, Response> {
    tokio::time::timeout(READ_WAIT, parts.engine.repo_lock(id).read_owned())
        .await
        .map_err(|_| error(409, "repo_busy"))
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
    blocking(move || check_local_repo(&url, &roots))
        .await?
        .map_err(|err| error(409, err.code))?;
    parts.store.target(&repo, None).map_err(|_| error(409, "global_key_unset"))
}

// ---------------------------
//   repo_plan
// ---------------------------
/// The plan of a repository, empty when it has none.
fn repo_plan(parts: &Parts, id: &str) -> String {
    parts.store.config().repo(id).map(|r| r.plan.clone()).unwrap_or_default()
}

// ---------------------------
//   get_snapshots
// ---------------------------
/// The snapshots of a repository, newest first, as a list. With "?meta=1":
/// {"snapshots": [...], "at": when they were read from it, "cached": whether this is the
/// list kept in history.db}. The list is kept until an operation may change it, or
/// SNAPSHOT_LIST_MAX_AGE (for what changes it from outside); "?refresh=1" reads it from
/// the repository again.
async fn get_snapshots(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let meta = self::query(&query, "meta") == "1";
    // The list alone, or with when it was read and whether it is the kept one.
    let answer = |mut list: Value, cached: bool| {
        if !meta {
            return Json(list["snapshots"].take()).into_response();
        }
        list["cached"] = json!(cached);
        Json(list).into_response()
    };
    // A disk that is away: the list read when it was last there, however old.
    if parts.engine.waits_for_disk(&id).is_some()
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
    {
        return answer(kept, true);
    }
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    if self::query(&query, "refresh") != "1"
        && let Some(kept) = parts.engine.cached_snapshot_list(&id).await
        && kept["at"]
            .as_f64()
            .is_some_and(|at| history::now() - at < SNAPSHOT_LIST_MAX_AGE.as_secs_f64())
    {
        return answer(kept, true);
    }
    let generation = parts.engine.snapshot_list_generation();
    let at = history::now();
    let data = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts.restic.json(&target, &["snapshots"], &CancellationToken::new()).await
    };
    let data = match data {
        Ok(data) => data,
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let mut snapshots: Vec<Value> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.is_object())
        // The configuration's own snapshots (recovery.rs) are not a plan's backups.
        .filter(|item| {
            !item
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG))
        })
        .map(snapshot_view)
        .collect();
    snapshots.sort_by_key(|s| std::cmp::Reverse(s["time"].as_str().unwrap_or_default().to_string()));
    let list = json!({"snapshots": snapshots, "at": at});
    parts.engine.keep_snapshot_list(&id, generation, list.clone()).await;
    answer(list, false)
}

// ---------------------------
//   snapshot_view
// ---------------------------
/// A snapshot as restic lists it, as the page shows it: the plan it belongs to (its tag)
/// and whether it is pinned (another tag of QuickRest's) apart from its other tags.
fn snapshot_view(item: &Value) -> Value {
    let tags: Vec<&str> = item
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let plan = tags.iter().find_map(|t| t.strip_prefix(PLAN_TAG_PREFIX));
    json!({
        "id": item.get("id"),
        "short_id": item.get("short_id"),
        "time": item.get("time"),
        "host": item.get("hostname"),
        "paths": item.get("paths").cloned().unwrap_or_else(|| json!([])),
        "tags": tags
            .iter()
            .filter(|t| !t.starts_with(PLAN_TAG_PREFIX) && **t != PIN_TAG)
            .collect::<Vec<_>>(),
        "plan": plan,
        "pinned": tags.contains(&PIN_TAG),
        "summary": item.get("summary"),
    })
}

// ---------------------------
//   snapshot_and_path
// ---------------------------
/// The snapshot ID and path of the query, checked.
fn snapshot_and_path(query: &HashMap<String, String>) -> Result<(String, String), Response> {
    let snapshot = snapshot_id(query.get("snapshot").map(String::as_str)).ok_or_else(|| error(400, "snapshot_invalid"))?;
    let path = clean_path(query.get("path").map_or("/", String::as_str)).ok_or_else(|| error(400, "path_invalid"))?;
    Ok((snapshot, path))
}

// ---------------------------
//   get_ls
// ---------------------------
/// The entries of one folder of a snapshot (not deeper), at most LS_LIMIT.
async fn get_ls(State(app): State<App>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut on_json = |data: &Value| {
        if data.get("struct_type").and_then(Value::as_str) != Some("node") && data.get("type").is_none() {
            return;
        }
        let Some(node_path) = data.get("path").and_then(Value::as_str) else {
            return;
        };
        if node_path == path {
            return;
        }
        if entries.len() >= LS_LIMIT {
            truncated = true;
            return;
        }
        entries.push(json!({
            "name": data.get("name"),
            "path": node_path,
            "type": data.get("type"),
            "size": data.get("size"),
            "mtime": data.get("mtime"),
        }));
    };
    let mut args = vec!["ls".to_string(), "--json".into()];
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".into(), snapshot, path.clone()]);
    let result = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return restic_error("restic_failed", &outcome.error_text()),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    entries.sort_by_key(|e| (e["type"] != "dir", e["name"].as_str().unwrap_or_default().to_lowercase()));
    Json(json!({"path": path, "entries": entries, "truncated": truncated})).into_response()
}

// ---------------------------
//   get_diff
// ---------------------------
/// What changed from one snapshot to another (restic diff): each path added, removed or
/// modified, at most LS_LIMIT, and the counts and bytes added and removed.
async fn get_diff(State(app): State<App>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (Some(from), Some(to)) = (
        snapshot_id(query.get("from").map(String::as_str)).filter(|s| s != "latest"),
        snapshot_id(query.get("to").map(String::as_str)).filter(|s| s != "latest"),
    ) else {
        return error(400, "snapshot_invalid");
    };
    let mut changes: Vec<Value> = Vec::new();
    let mut stats = Value::Null;
    let mut truncated = false;
    let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
        Some("change") => {
            if changes.len() >= LS_LIMIT {
                truncated = true;
                return;
            }
            changes.push(json!({"path": data.get("path"), "modifier": data.get("modifier")}));
        }
        Some("statistics") => {
            stats = json!({
                "changed_files": data.get("changed_files"),
                "added": data.get("added"),
                "removed": data.get("removed"),
            });
        }
        _ => {}
    };
    let args = ["diff".to_string(), "--json".into(), "--".into(), from, to];
    let result = {
        let _shared = match read_repo(parts, &id).await {
            Ok(shared) => shared,
            Err(busy) => return busy,
        };
        parts
            .restic
            .run(
                &target,
                &args,
                Some(&mut on_json),
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
    };
    match result {
        Ok(outcome) if outcome.exit_code == EXIT_OK => {}
        Ok(outcome) => return restic_error("restic_failed", &outcome.error_text()),
        Err(err) => return restic_error(&err.code, &err.text),
    }
    Json(json!({"changes": changes, "truncated": truncated, "stats": stats})).into_response()
}

// ---------------------------
//   download_name
// ---------------------------
/// The file name of a download: the last part of path, in safe characters.
fn download_name(path: &str, archive: &str) -> String {
    let last = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("snapshot");
    let base: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    if archive.is_empty() {
        base
    } else {
        format!("{base}.{archive}")
    }
}

// ---------------------------
//   get_download
// ---------------------------
/// Stream a file of a snapshot, or a folder as a zip or tar archive (restic dump).
///
/// A dump that fails once started ends the answer with an error: the browser sees a broken
/// download, never a complete-looking one. A client that goes away stops restic.
async fn get_download(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let archive = self::query(&query, "archive").to_string();
    if !["", "zip", "tar"].contains(&archive.as_str()) {
        return error(400, "archive_invalid");
    }
    let mut args = vec!["dump".to_string()];
    if !archive.is_empty() {
        args.push(format!("--archive={archive}"));
    }
    args.extend(latest_filter(&snapshot, &repo_plan(parts, &id)));
    args.extend(["--".to_string(), snapshot, path.clone()]);
    let shared = match read_repo(parts, &id).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let Ok((mut running, redact)) = parts.restic.spawn(&target, &args, None) else {
        return error(502, "restic_missing");
    };
    let (Some(mut stdout), Some(mut stderr)) = (running.child().stdout.take(), running.child().stderr.take()) else {
        return error(500, "internal_error");
    };
    // stderr is read to its end so restic never blocks on it; its end is kept.
    let errors = tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 8192];
        while let Ok(read) = stderr.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            kept.extend_from_slice(&buffer[..read]);
            let excess = kept.len().saturating_sub(64 * 1024);
            kept.drain(..excess);
        }
        kept
    });
    let mut first = vec![0u8; DOWNLOAD_CHUNK];
    let read = stdout.read(&mut first).await.unwrap_or(0);
    first.truncate(read);
    if first.is_empty() {
        let code = running.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
        if code != EXIT_OK {
            let text = redact.apply(&String::from_utf8_lossy(&errors.await.unwrap_or_default()));
            return restic_error("restic_failed", &text);
        }
    }
    let stream = futures_util::stream::unfold(
        (Some(Bytes::from(first)), stdout, running, shared),
        |(first, mut stdout, mut running, shared)| async move {
            if let Some(first) = first.filter(|f| !f.is_empty()) {
                return Some((Ok(first), (None, stdout, running, shared)));
            }
            let mut chunk = vec![0u8; DOWNLOAD_CHUNK];
            match stdout.read(&mut chunk).await {
                Ok(0) => {
                    let code = running.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
                    drop(shared);
                    if code == EXIT_OK {
                        None
                    } else {
                        // Never a complete-looking file: the connection breaks.
                        Some((
                            Err(std::io::Error::other("restic dump failed")),
                            (None, stdout, running, shared_none()),
                        ))
                    }
                }
                Ok(read) => {
                    chunk.truncate(read);
                    Some((Ok(Bytes::from(chunk)), (None, stdout, running, shared)))
                }
                Err(err) => Some((Err(err), (None, stdout, running, shared))),
            }
        },
    );
    let name = download_name(&path, &archive);
    let disposition = format!(
        "attachment; filename=\"{name}\"; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    (headers, Body::from_stream(stream)).into_response()
}

/// A lock guard that holds nothing, for the end of a failed download.
fn shared_none() -> tokio::sync::OwnedRwLockReadGuard<()> {
    Arc::new(tokio::sync::RwLock::new(()))
        .try_read_owned()
        .expect("a new lock is free")
}

// ---------------------------
//   post_restore
// ---------------------------
/// Queue a restore of paths of a snapshot into a new folder (root of RESTORE_ROOTS, name).
async fn post_restore(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    if parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    let data = match read_json(&body) {
        Ok(data) if data.is_object() => data,
        Ok(_) => return error(400, "invalid_document"),
        Err(response) => return response,
    };
    let Some(snapshot) = snapshot_id(data.get("snapshot").and_then(Value::as_str)) else {
        return error(400, "snapshot_invalid");
    };
    let raw = data.get("paths").and_then(Value::as_array).cloned().unwrap_or_default();
    if raw.is_empty() || raw.len() > RESTORE_MAX_PATHS {
        return error(400, "restore_paths_invalid");
    }
    let paths: Option<Vec<String>> = raw.iter().map(|p| p.as_str().and_then(clean_path)).collect();
    let Some(paths) = paths else {
        return error(400, "path_invalid");
    };
    let (Some(root), Some(name)) = (
        data.get("root").and_then(Value::as_str),
        data.get("name").and_then(Value::as_str),
    ) else {
        return error(400, "invalid_document");
    };
    if !parts.store.roots.restore.iter().any(|r| r == root) {
        return error(400, "restore_outside_roots");
    }
    let params = json!({"snapshot": snapshot, "paths": paths, "root": root, "name": name.trim()});
    submit(parts, RESTORE, &id, None, params).await
}

// ---------------------------
//   post_forget_snapshots
// ---------------------------
/// Queue the removal of snapshots chosen in the page (refused with PROTECT_SNAPSHOTS); with a
/// delay of deletions, write it down instead, due then, and say so ({delayed, due}).
async fn post_forget_snapshots(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let parts = &app.parts;
    if parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids = data.get("snapshots").and_then(Value::as_array).cloned().unwrap_or_default();
    if ids.is_empty() || ids.len() > FORGET_MAX {
        return error(400, "snapshots_invalid");
    }
    let checked: Option<Vec<String>> = ids
        .iter()
        .map(|i| snapshot_id(i.as_str()).filter(|s| s != "latest"))
        .collect();
    let Some(checked) = checked else {
        return error(400, "snapshot_invalid");
    };
    let delay = parts.engine.delete_delay();
    if delay == 0 {
        return submit(parts, FORGET, &id, None, json!({"snapshots": checked})).await;
    }
    let who = header_name(&headers, HEADER_USER);
    match parts
        .engine
        .deletions
        .ask(&id, &checked, &who, crate::deletions::now(), delay)
        .await
    {
        Ok((added, due)) => {
            let repo = parts.store.config().repo(&id).cloned();
            if let Some(repo) = repo.filter(|_| added > 0) {
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "Deletion of {added} snapshots of {} by {who:?} waits until {}",
                        repo.name,
                        crate::deletions::local_time(due)
                    ),
                );
                parts.engine.delayed(&repo, added, due);
            }
            Json(json!({"delayed": added, "due": due})).into_response()
        }
        Err(failure) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: deletions not written down: {}", failure.text),
            );
            error(if failure.code == "deletions_full" { 409 } else { 500 }, failure.code)
        }
    }
}

// ---------------------------
//   post_pin_snapshot
// ---------------------------
/// Queue the pinning of a snapshot ({snapshot}): no retention removes it and it is not
/// deleted by hand, in every repository of its plan, until it is unpinned. It keeps more,
/// never less: for whoever may run the plan's operations.
async fn post_pin_snapshot(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    set_pin(&app.parts, &id, &headers, &body, true).await
}

// ---------------------------
//   post_unpin_snapshot
// ---------------------------
/// Queue the unpinning of a snapshot ({snapshot}): the retention may remove it at its next
/// run. Its path is in REAUTH_PATHS, as every change that lets snapshots go.
async fn post_unpin_snapshot(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    set_pin(&app.parts, &id, &headers, &body, false).await
}

// ---------------------------
//   set_pin
// ---------------------------
/// Queue a snapshot's pin or unpin, noted in the audit log. Refused with PROTECT_SNAPSHOTS
/// and on a storage that refuses deletions: nothing is forgotten there, and restic writes
/// a snapshot with another tag as a new one, removing the old.
async fn set_pin(parts: &Parts, id: &str, headers: &HeaderMap, body: &Bytes, pinned: bool) -> Response {
    let Some(repo) = parts.store.config().repo(id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), id) {
        return error(409, "storage_append_only");
    }
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(snapshot) = snapshot_id(data.get("snapshot").and_then(Value::as_str)).filter(|s| s != "latest") else {
        return error(400, "snapshot_invalid");
    };
    let who = header_name(headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "Snapshot {snapshot} of {} {} by {who:?}",
            repo.name,
            if pinned { "pinned" } else { "unpinned" }
        ),
    );
    submit(parts, PIN, id, None, json!({"snapshot": snapshot, "pinned": pinned})).await
}

// ---------------------------
//   post_adopt_snapshots
// ---------------------------
/// Queue the adoption of the snapshots a plan did not make (an imported repository's):
/// they become the plan's, so its retention counts them, and may remove them. Its path is
/// in REAUTH_PATHS, as every change that lets snapshots go; noted in the audit log.
async fn post_adopt_snapshots(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let parts = &app.parts;
    let Some(repo) = parts.store.config().repo(&id).cloned() else {
        return error(404, "not_found");
    };
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if append_only(&parts.store.config(), &id) {
        return error(409, "storage_append_only");
    }
    let who = header_name(&headers, HEADER_USER);
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Snapshots of {} not made by its plan made the plan's by {who:?}", repo.name),
    );
    submit(parts, ADOPT, &id, None, Value::Null).await
}

// ---------------------------
//   deletions_waiting
// ---------------------------
/// For the status: how many deletions wait, and when the first is due.
fn deletions_waiting(parts: &Parts) -> Value {
    let (waiting, next) = parts.engine.deletions.waiting();
    json!({"waiting": waiting, "next": next})
}

// ---------------------------
//   get_deletions
// ---------------------------
/// The deletions that wait ({delay, forced, deletions: [...]}), the first due first. A
/// token kept to some plans is refused (roles::in_scope): the list is of every plan.
async fn get_deletions(State(app): State<App>) -> Response {
    let parts = &app.parts;
    let list = parts.engine.deletions.list();
    Json(json!({
        "delay": parts.engine.delete_delay(),
        "forced": parts.engine.delete_delay_forced().is_some(),
        "deletions": list,
    }))
    .into_response()
}

// ---------------------------
//   post_keep_deletions
// ---------------------------
/// Keep the snapshots of some deletions that wait ({ids}): written to the audit log, one
/// line each. How many were kept; not_found when none was waiting.
async fn post_keep_deletions(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids: Vec<String> = data
        .get("ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > crate::deletions::MAX_DELETIONS {
        return error(400, "deletions_invalid");
    }
    let who = header_name(&headers, HEADER_USER);
    match parts.engine.deletions.keep(&ids, &who).await {
        Ok(kept) if kept.is_empty() => error(404, "not_found"),
        Ok(kept) => {
            let config = parts.store.config();
            for (repo, snapshot) in &kept {
                let name = config.repo(repo).map_or(repo.as_str(), |r| r.name.as_str());
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!("Snapshot {snapshot} of {name} kept by {who:?}: not deleted"),
                );
            }
            Json(json!({"kept": kept.len()})).into_response()
        }
        Err(err) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: the list of deletions was not saved: {err}"),
            );
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   post_maintain
// ---------------------------
/// Queue the maintenance of a repository on an append-only storage ({login: {name: value},
/// address, retention, prune}): the login is typed now and kept in memory only. Its path is
/// in REAUTH_PATHS, and it goes to the audit log (never the login).
async fn post_maintain(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let config = parts.store.config();
    if config.repo(&id).is_none() {
        return error(404, "not_found");
    }
    if parts.protect {
        return error(403, "snapshots_protected");
    }
    if !append_only(&config, &id) {
        return error(409, "not_append_only");
    }
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let mut login = serde_json::Map::new();
    for (name, value) in data.get("login").and_then(Value::as_object).into_iter().flatten() {
        let Some(value) = value.as_str() else {
            return error(400, "login_invalid");
        };
        let named = name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !named || value.len() > MAX_LOGIN_VALUE || !crate::text::printable(value) {
            return error(400, "login_invalid");
        }
        login.insert(name.clone(), json!(value));
    }
    let address = data
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if !address.is_empty() && crate::config::maintenance_address_problem(&address).is_some() {
        return error(400, "location_invalid");
    }
    let flag = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(false);
    let (retention, prune) = (flag("retention"), flag("prune"));
    if !retention && !prune {
        return error(400, "maintenance_empty");
    }
    parts.logs.add(
        SOURCE_AUDIT,
        &format!("Maintenance of {id} queued (retention: {retention}, prune: {prune})"),
    );
    let params = json!({"login": login, "address": address, "retention": retention, "prune": prune});
    submit(parts, MAINTAIN, &id, None, params).await
}

// ---------------------------
//   test_storage_now
// ---------------------------
/// Reach a storage; record and return the outcome.
///
/// local: the folder exists, inside REPO_ROOTS as a real path. rest: the server answers a
/// TCP connection, and at an https address a TLS handshake (its certificate trusted, by the
/// system or by the storage's own). rclone: rclone lists its top.
async fn test_storage_now(parts: &Arc<Parts>, storage_id: &str) -> Value {
    let config = parts.store.config();
    let Some(storage) = config.storage(storage_id).cloned() else {
        return json!({"state": "failed", "code": "not_found"});
    };
    // A disk that is away is not tested (its folder would be empty, or mount it in vain).
    if !parts.disks.present(&storage) {
        let mut state = parts.store.tested("storage", storage_id);
        if let Value::Object(map) = &mut state {
            map.insert("waiting".into(), json!("disk_absent"));
        }
        return state;
    }
    let fingerprint = parts.store.fingerprint("storage", storage_id);
    let result: Result<(), (String, String)> = match storage.kind.as_str() {
        // Plugged in but not mounted: the folder is not the disk.
        _ if parts.disks.not_mounted(&storage).await => Err(("disk_not_mounted".into(), storage.location.clone())),
        "local" => {
            let (location, roots) = (storage.location.clone(), parts.store.roots.repo.clone());
            match blocking(move || {
                check_local_repo(&location, &roots)
                    .map_err(|e| e.code.to_string())
                    .and_then(|()| {
                        if std::path::Path::new(&location).is_dir() {
                            Ok(())
                        } else {
                            Err("storage_missing".to_string())
                        }
                    })
            })
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(code)) => Err((code, storage.location.clone())),
                Err(_) => Err(("internal_error".into(), String::new())),
            }
        }
        // At an https address, a handshake: the server's certificate is trusted, for its name.
        // Then whether it refuses deletions, as the storage says.
        "rest" => {
            let reached = if storage.location.starts_with("https://") {
                crate::certs::check(&storage.location, &storage.ca_cert).await
            } else {
                reach(&storage.location).await
            };
            match reached {
                Ok(()) => append_only_agrees(parts, &storage).await,
                failed => failed,
            }
        }
        _ => match config.remote(&storage.id) {
            Some(remote) => parts.rclone.test(remote).await.map_err(|err| {
                let secrets: Vec<String> = parts
                    .store
                    .vault()
                    .storage_secrets(&storage.id, &storage.secret_names)
                    .into_values()
                    .collect();
                (err.code.to_string(), Redactor::new(secrets).apply(&err.text))
            }),
            None => Err(("not_found".into(), String::new())),
        },
    };
    let code = match result {
        Ok(()) => String::new(),
        Err((code, text)) => {
            parts
                .logs
                .add(SOURCE_RCLONE, &format!("Test of {} failed: {code} {text}", storage.name));
            code
        }
    };
    let (store, id) = (Arc::clone(&parts.store), storage_id.to_string());
    blocking(move || {
        store.record_test("storage", &id, code.is_empty(), &code, Some(fingerprint));
        store.tested("storage", &id)
    })
    .await
    .unwrap_or_default()
}

// ---------------------------
//   append_only_agrees
// ---------------------------
/// Whether a REST server refuses deletions as its storage says: append_only_refuted when it
/// is marked append-only and deletes, append_only_unmarked when it refuses them unmarked
/// (each retention would fail). A server that does not tell is the storage's failure only
/// when marked.
async fn append_only_agrees(parts: &Arc<Parts>, storage: &crate::config::Storage) -> Result<(), (String, String)> {
    let secrets = parts.store.vault().storage_secrets(&storage.id, &storage.secret_names);
    let login = crate::appendonly::Login {
        user: secrets.get(crate::config::REST_ENV[0]).cloned().unwrap_or_default(),
        password: secrets.get(crate::config::REST_ENV[1]).cloned().unwrap_or_default(),
    };
    match crate::appendonly::probe(&storage.location, &storage.ca_cert, &login).await {
        Ok(true) if !storage.append_only => Err(("append_only_unmarked".into(), String::new())),
        Ok(false) if storage.append_only => Err(("append_only_refuted".into(), String::new())),
        Err(failure) if storage.append_only => Err(failure),
        _ => Ok(()),
    }
}

// ---------------------------
//   reach
// ---------------------------
/// Open a TCP connection to the host and port of an http(s) address, within TEST_TIMEOUT.
async fn reach(address: &str) -> Result<(), (String, String)> {
    let parsed = url::Url::parse(address).map_err(|_| ("location_invalid".to_string(), String::new()))?;
    let host = parsed.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    match tokio::time::timeout(TEST_TIMEOUT, tokio::net::TcpStream::connect((host.as_str(), port))).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(("storage_unreachable".into(), err.to_string())),
        Err(_) => Err(("test_timeout".into(), String::new())),
    }
}

// ---------------------------
//   save_new_storage
// ---------------------------
/// Add a storage.
async fn save_new_storage(State(app): State<App>, body: Bytes) -> Response {
    write_storage(&app, None, &body).await
}

// ---------------------------
//   save_storage
// ---------------------------
/// Change a storage.
async fn save_storage(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    if !ID.is_match(&id) {
        return error(404, "not_found");
    }
    write_storage(&app, Some(&id), &body).await
}

// ---------------------------
//   write_storage
// ---------------------------
/// Add or change a storage, then test it.
async fn write_storage(app: &App, id: Option<&str>, body: &Bytes) -> Response {
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let named = |name: &str| app.parts.declared.names("storages", name);
    let current = id.and_then(|id| app.parts.store.config().storage(id).map(|s| s.name.clone()));
    if current.as_deref().is_some_and(named) || data.get("name").and_then(Value::as_str).is_some_and(named) {
        return error(409, "managed_by_file");
    }
    let data = match sign_in(&app.parts, data).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    // A disk's storage is where the disk is mounted: a folder inside that place would
    // count as not mounted for ever. Said now, with where the disk is.
    let text = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let (uuid, folder, disks) = (text("disk_uuid"), text("location"), Arc::clone(&app.parts.disks));
    if !uuid.is_empty() {
        let inside = blocking(move || {
            disks
                .disks()
                .and_then(|found| crate::disks::folder_inside(&found, &uuid, &folder))
        })
        .await
        .ok()
        .flatten();
        if let Some(point) = inside {
            let problem = crate::config::Problem::new("location", "disk_folder_inside", json!({"point": point}));
            return error_with(400, "invalid_config", &json!([problem]));
        }
    }
    let storage = match app.parts.store.save_storage(id, &data).await {
        Ok(storage) => storage,
        Err(err) => return store_error(&app.parts, err),
    };
    let tested = storage_saved(&app.parts, &storage).await;
    let status = if id.is_none() { StatusCode::CREATED } else { StatusCode::OK };
    (status, Json(json!({"storage": storage, "tested": tested}))).into_response()
}

// ---------------------------
//   storage_saved
// ---------------------------
/// After a storage is saved (from the page or the file): its repositories' snapshots read
/// again (they may be somewhere else now), and the storage tested: the test's result.
pub async fn storage_saved(parts: &Arc<Parts>, storage: &crate::config::Storage) -> Value {
    let repos: Vec<String> = parts
        .store
        .config()
        .repos
        .iter()
        .filter(|r| r.storage == storage.id)
        .map(|r| r.id.clone())
        .collect();
    parts.engine.drop_snapshot_lists(repos).await;
    test_storage_now(parts, &storage.id).await
}

// ---------------------------
//   sign_in
// ---------------------------
/// A Jottacloud storage sent with a personal login token: the token exchanged for the OAuth
/// token rclone needs, which goes into its secrets (client_id into its options). The login
/// token itself is never kept, for any storage.
async fn sign_in(parts: &Parts, mut data: Value) -> Result<Value, Response> {
    let jottacloud = data.get("kind").and_then(Value::as_str) == Some("rclone")
        && data.get("rclone_type").and_then(Value::as_str) == Some(JOTTACLOUD);
    let login = data
        .get_mut("secrets")
        .and_then(Value::as_object_mut)
        .and_then(|secrets| secrets.remove(LOGIN_TOKEN));
    let login = match login {
        Some(Value::String(login)) if jottacloud && !login.trim().is_empty() => login,
        _ => return Ok(data),
    };
    match parts.store.rclone.jottacloud_login(&login).await {
        Ok(found) => {
            for (key, value) in found {
                let place = if key == "client_id" { "options" } else { "secrets" };
                if !data.get(place).is_some_and(Value::is_object) {
                    data[place] = json!({});
                }
                data[place][key] = Value::String(value);
            }
            parts
                .logs
                .add(SOURCE_RCLONE, "Jottacloud: signed in with a personal login token");
            Ok(data)
        }
        Err(err) => {
            let text = Redactor::new([login.as_str()]).apply(&err.text);
            parts
                .logs
                .add(SOURCE_RCLONE, &format!("ERROR: Jottacloud sign-in failed: {text}"));
            Err(error_with(
                400,
                err.code,
                &json!([{"field": format!("secrets.{LOGIN_TOKEN}"), "code": err.code, "params": {}}]),
            ))
        }
    }
}

// ---------------------------
//   test_storage
// ---------------------------
/// Test a storage now.
async fn test_storage(State(app): State<App>, Path(id): Path<String>) -> Response {
    if app.parts.store.config().storage(&id).is_none() {
        return error(404, "not_found");
    }
    Json(test_storage_now(&app.parts, &id).await).into_response()
}

// ---------------------------
//   post_certificates
// ---------------------------
/// Certificates for a storage to trust, before it is saved: those of "pem" (pasted or read
/// from a file) written again, or those an https server at "address" shows, for the user to
/// compare their fingerprints before trusting them. Each with its subject, issuer, end and
/// SHA-256.
async fn post_certificates(body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let pem = match (
        data.get("pem").and_then(Value::as_str),
        data.get("address").and_then(Value::as_str),
    ) {
        (Some(pem), None) => match crate::certs::parse(pem) {
            Ok(certs) => crate::certs::to_pem(&certs),
            Err(code) => return error_with(400, code, &json!([{"field": "ca_cert", "code": code}])),
        },
        (None, Some(address)) => match crate::certs::fetch(address.trim()).await {
            Ok(pem) => pem,
            Err((code, text)) => {
                return error_with(502, &code, &json!([{"field": "", "code": code, "params": {"text": text}}]));
            }
        },
        _ => return error(400, "invalid_json"),
    };
    let certs = crate::certs::describe(&pem);
    Json(json!({"pem": pem, "certs": certs})).into_response()
}

// ---------------------------
//   post_probe_repository
// ---------------------------
/// What a repository that is already in a storage holds, opened with the password typed
/// ({path, password}), before it is imported as a plan: {snapshots, first, last, hosts,
/// paths and excludes of the newest, plans (those made by a QuickRest plan), config
/// (whether it holds a QuickRest configuration)}.
///
/// Nothing is saved and nothing is written: restic lists the snapshots without a lock of
/// its own (--no-lock), so a repository that only lets itself be read answers too. The
/// password travels as a plan's own key does, and is kept nowhere.
async fn post_probe_repository(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let parts = &app.parts;
    let config = parts.store.config();
    let Some(storage) = config.storage(&id).cloned() else {
        return error(404, "not_found");
    };
    if !parts.disks.present(&storage) {
        return error(409, "disk_absent");
    }
    if parts.disks.not_mounted(&storage).await {
        return error(409, "disk_not_mounted");
    }
    let data = match read_json(&body) {
        Ok(data) if data.is_object() => data,
        Ok(_) => return error(400, "invalid_document"),
        Err(response) => return response,
    };
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => return error_with(400, "invalid_config", &json!([{"field": "path", "code": code, "params": {}}])),
    };
    let password = data.get("password").and_then(Value::as_str).unwrap_or_default();
    if password.is_empty() || !crate::config::check_secret(password) {
        return error_with(
            400,
            "invalid_config",
            &json!([{"field": "password", "code": if password.is_empty() { "required" } else { "secret_invalid" }, "params": {"limit": crate::config::MAX_SECRET}}]),
        );
    }
    let url = storage.repo_url(&path);
    // A folder that is a plan's repository already is not imported twice.
    if config.repos.iter().any(|r| r.url == url) {
        return error_with(
            409,
            "invalid_config",
            &json!([{"field": "path", "code": "repo_path_taken", "params": {}}]),
        );
    }
    let target = Target {
        url,
        password: password.to_string(),
        env: parts.store.vault().storage_secrets(&storage.id, &storage.env_names()),
        options: Vec::new(),
        limit_upload: storage.limit_upload,
        limit_download: storage.limit_download,
        pack_size: 0,
        bwlimit: String::new(),
        ca_cert: parts.store.ca_file(&storage),
        low_priority: false,
    };
    let (address, roots) = (target.url.clone(), parts.store.roots.repo.clone());
    match blocking(move || check_local_repo(&address, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return error(409, err.code),
        Err(response) => return response,
    }
    let cancel = CancellationToken::new();
    let listed =
        match tokio::time::timeout(TEST_TIMEOUT, parts.restic.json(&target, &["snapshots", "--no-lock"], &cancel)).await {
            Ok(Ok(listed)) => listed,
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                return error(504, "test_timeout");
            }
        };
    Json(repository_summary(&listed)).into_response()
}

// ---------------------------
//   repository_summary
// ---------------------------
/// What the snapshots of a repository say of it, for an import: how many there are (the
/// configuration's own left out), the first and the last time, the hosts (at most
/// PROBE_NAMES), the folders and the patterns left out of the newest, how many were made by
/// a QuickRest plan, and whether a QuickRest configuration is there.
fn repository_summary(listed: &Value) -> Value {
    let has = |snapshot: &Value, wanted: &dyn Fn(&str) -> bool| {
        snapshot["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().filter_map(Value::as_str).any(wanted))
    };
    let all: Vec<&Value> = listed.as_array().into_iter().flatten().collect();
    let config = all.iter().any(|s| has(s, &|t| t == CONFIG_TAG));
    let mut snapshots: Vec<&Value> = all.into_iter().filter(|s| !has(s, &|t| t == CONFIG_TAG)).collect();
    snapshots.sort_by_key(|s| s["time"].as_str().unwrap_or_default().to_string());
    let mut hosts: Vec<&str> = snapshots.iter().filter_map(|s| s["hostname"].as_str()).collect();
    hosts.sort_unstable();
    hosts.dedup();
    hosts.truncate(PROBE_NAMES);
    let texts = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(PROBE_NAMES)
            .map(str::to_string)
            .collect()
    };
    let newest = snapshots.last();
    json!({
        "snapshots": snapshots.len(),
        "first": snapshots.first().map(|s| s["time"].clone()),
        "last": newest.map(|s| s["time"].clone()),
        "hosts": hosts,
        "paths": newest.map(|s| texts(&s["paths"])).unwrap_or_default(),
        "excludes": newest.map(|s| texts(&s["excludes"])).unwrap_or_default(),
        "plans": snapshots.iter().filter(|s| has(s, &|t| t.starts_with(PLAN_TAG_PREFIX))).count(),
        "config": config,
    })
}

// ---------------------------
//   get_storage_folders
// ---------------------------
/// The folders directly in a path of a storage ("" for its top), for the plan's path picker,
/// and whether that path already holds a restic repository. A REST server cannot be listed.
async fn get_storage_folders(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let config = app.parts.store.config();
    let Some(storage) = config.storage(&id).cloned() else {
        return error(404, "not_found");
    };
    if !app.parts.disks.present(&storage) {
        return error(409, "disk_absent");
    }
    if app.parts.disks.not_mounted(&storage).await {
        return error(409, "disk_not_mounted");
    }
    let path = match self::query(&query, "path") {
        "" => String::new(),
        wanted => match check_repo_path(wanted) {
            Ok(clean) => clean,
            Err(code) => return error(400, code),
        },
    };
    let listed = match storage.kind.as_str() {
        "local" => {
            let (location, roots, wanted) = (storage.location.clone(), app.parts.store.roots.repo.clone(), path.clone());
            match blocking(move || paths::list_folder(&location, &wanted, &roots, FOLDER_LIMIT)).await {
                Ok(found) => found.map_err(|err| err.code.to_string()),
                Err(response) => return response,
            }
        }
        "rclone" => match config.remote(&storage.id) {
            Some(remote) => app.parts.rclone.list(remote, &path, FOLDER_LIMIT).await.map_err(|err| {
                let secrets: Vec<String> = app
                    .parts
                    .store
                    .vault()
                    .storage_secrets(&storage.id, &storage.secret_names)
                    .into_values()
                    .collect();
                let text = Redactor::new(secrets).apply(&err.text);
                app.parts
                    .logs
                    .add(SOURCE_RCLONE, &format!("Listing {} of {} failed: {text}", path, storage.name));
                err.code.to_string()
            }),
            None => Err("not_found".to_string()),
        },
        _ => Err("browse_unsupported".to_string()),
    };
    match listed {
        Ok((entries, more)) => {
            let repo =
                entries.iter().any(|(n, dir)| n == "config" && !dir) && entries.iter().any(|(n, dir)| n == "keys" && *dir);
            let folders: Vec<&String> = entries.iter().filter(|(_, dir)| *dir).map(|(n, _)| n).collect();
            Json(json!({"path": path, "folders": folders, "truncated": more, "repo": repo})).into_response()
        }
        Err(code) => error(400, &code),
    }
}

// ---------------------------
//   delete_storage
// ---------------------------
/// Remove a storage; its data stays.
async fn delete_storage(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Some(storage) = app.parts.store.config().storage(&id)
        && app.parts.declared.names("storages", &storage.name)
    {
        return error(409, "managed_by_file");
    }
    match app.parts.store.delete_storage(&id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(err) => store_error(&app.parts, err),
    }
}

// ---------------------------
//   save_new_plan
// ---------------------------
/// Add a plan.
async fn save_new_plan(State(app): State<App>, body: Bytes) -> Response {
    write_plan(&app, None, &body, false).await
}

// ---------------------------
//   post_plan_dry_run
// ---------------------------
/// What a backup of a plan that is still being written would hold: the document's folders
/// and filters alone are read (checked as a saved plan's are), nothing is saved and no
/// repository is touched. {files, dirs, others, bytes, folders: [{path, files, dirs,
/// others, bytes}], missing: the folders that are not there, errors, unreadable: [{item,
/// error}], truncated}.
///
/// The engine counts with restic's own scanner and the filters of the backup, without
/// reading a file. One at a time (dry_run_busy), at the lowest priority, for DRY_RUN_TIME
/// at most.
async fn post_plan_dry_run(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let sources = match crate::config::sources_from_json(&data, &parts.store.roots) {
        Ok(sources) => sources,
        Err(problems) => return error_with(400, "invalid_config", &serde_json::to_value(problems).unwrap_or_default()),
    };
    let (wanted, roots) = (sources.paths.clone(), parts.store.roots.backup.clone());
    let present = match blocking(move || paths::check_sources(&wanted, &roots)).await {
        Ok(Ok(present)) => present,
        Ok(Err(err)) => {
            return error_with(
                409,
                "invalid_config",
                &json!([{"field": "paths", "code": err.code, "params": {"path": crate::text::clip(&err.path, 200)}}]),
            );
        }
        Err(response) => return response,
    };
    let Ok(_one) = DRY_RUN.try_acquire() else {
        return error(409, "dry_run_busy");
    };
    let mut args = sources.filter_args();
    args.push("--".into());
    args.extend(present.iter().cloned());
    let scan = match parts.restic.scan(&args, DRY_RUN_TIME).await {
        Ok(scan) => scan,
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let total = |of: fn(&crate::restic::Counted) -> u64| scan.folders.iter().map(of).sum::<u64>();
    let missing: Vec<&String> = sources.paths.iter().filter(|p| !present.contains(p)).collect();
    Json(json!({
        "files": total(|c| c.files),
        "dirs": total(|c| c.dirs),
        "others": total(|c| c.others),
        "bytes": total(|c| c.bytes),
        "folders": scan.folders,
        "missing": missing,
        "errors": scan.errors,
        "unreadable": scan.unreadable,
        "truncated": scan.truncated,
    }))
    .into_response()
}

// ---------------------------
//   save_plan
// ---------------------------
/// Change a plan.
/// A change that may remove snapshots the plan kept needs the password again: the gateway
/// checks one sent with any request and says so in HEADER_REAUTH.
async fn save_plan(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    if !ID.is_match(&id) {
        return error(404, "not_found");
    }
    let reauthenticated = headers.get(HEADER_REAUTH).is_some_and(|v| v == "1");
    write_plan(&app, Some(&id), &body, reauthenticated).await
}

// ---------------------------
//   write_plan
// ---------------------------
/// Add or change a plan, then test its repositories: a new one (or one at a new address) is created when there is none.
async fn write_plan(app: &App, id: Option<&str>, body: &Bytes, reauthenticated: bool) -> Response {
    let parts = &app.parts;
    let data = match read_json(body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let named = |name: &str| parts.declared.names("plans", name);
    let current = id.and_then(|id| parts.store.config().plan(id).map(|p| p.name.clone()));
    if current.as_deref().is_some_and(named) || data.get("name").and_then(Value::as_str).is_some_and(named) {
        return error(409, "managed_by_file");
    }
    let before = repo_urls(parts);
    let plan = match parts.store.save_plan_as(id, &data, reauthenticated).await {
        Ok(plan) => plan,
        Err(err) => return store_error(parts, err),
    };
    let tested = plan_saved(parts, &plan, &before).await;
    let status = if id.is_none() { StatusCode::CREATED } else { StatusCode::OK };
    (status, Json(json!({"plan": plan, "tested": tested}))).into_response()
}

// ---------------------------
//   repo_urls
// ---------------------------
/// The address of each repository in force (ID -> URL): taken before a plan is saved, to
/// tell its new repositories after.
pub fn repo_urls(parts: &Parts) -> HashMap<String, String> {
    parts
        .store
        .config()
        .repos
        .iter()
        .map(|r| (r.id.clone(), r.url.clone()))
        .collect()
}

// ---------------------------
//   plan_saved
// ---------------------------
/// After a plan is saved (from the page or the file): its local copy dropped when it no
/// longer needs one, its snapshots read again, and its repositories tested, a new one (or one
/// at a new address, not in before) created when there is none. The tests' results.
pub async fn plan_saved<S: std::hash::BuildHasher>(
    parts: &Arc<Parts>,
    plan: &crate::config::Plan,
    before: &HashMap<String, String, S>,
) -> Value {
    // A plan back to folders of this machine needs its local copy no more.
    parts.engine.tidy_copies(None).await;
    let repos: Vec<(String, String)> = parts
        .store
        .config()
        .repos
        .iter()
        .filter(|r| r.plan == plan.id)
        .map(|r| (r.id.clone(), r.url.clone()))
        .collect();
    // A repository may now be somewhere else: its snapshots are read again.
    parts
        .engine
        .drop_snapshot_lists(repos.iter().map(|(id, _)| id.clone()).collect())
        .await;
    let mut tested = serde_json::Map::new();
    for (repo_id, url) in repos {
        let init = before.get(&repo_id) != Some(&url);
        tested.insert(repo_id.clone(), test_and_record(parts, &repo_id, init).await);
    }
    Value::Object(tested)
}

// ---------------------------
//   delete_plan
// ---------------------------
/// Remove a plan; its snapshots stay.
async fn delete_plan(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Some(plan) = app.parts.store.config().plan(&id)
        && app.parts.declared.names("plans", &plan.name)
    {
        return error(409, "managed_by_file");
    }
    match plan_deleted(&app.parts, &id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(err) => store_error(&app.parts, err),
    }
}

// ---------------------------
//   plan_deleted
// ---------------------------
/// Remove a plan (from the page or the file), and what it kept here: its snapshot lists, its
/// local copy. Its snapshots stay.
pub async fn plan_deleted(parts: &Arc<Parts>, id: &str) -> Result<(), StoreError> {
    let repos: Vec<String> = parts
        .store
        .config()
        .repos
        .iter()
        .filter(|r| r.plan == id)
        .map(|r| r.id.clone())
        .collect();
    parts.store.delete_plan(id).await?;
    parts.engine.drop_snapshot_lists(repos).await;
    parts.engine.tidy_copies(Some(id)).await;
    Ok(())
}

// ---------------------------
//   plan_operation
// ---------------------------
/// Run a plan's backup now, its retention alone, or a command of the restic console
/// ({args: [words], repo: one of the plan's repositories, its main one when left out}).
/// A console command that changes the repository is refused here: it goes to
/// plan_write_command, behind the password.
async fn plan_operation(State(app): State<App>, Path((id, op)): Path<(String, String)>, body: Bytes) -> Response {
    let kind = match op.as_str() {
        "run" => BACKUP,
        "forget" => FORGET,
        "command" => return console_command(&app, &id, &body, false).await,
        _ => return error(404, "not_found"),
    };
    let config = app.parts.store.config();
    let Some(plan) = config.plan(&id).cloned() else {
        return error(404, "not_found");
    };
    if kind == FORGET && append_only(&config, &plan.id) {
        return error(409, "storage_append_only");
    }
    submit(&app.parts, kind, &plan.id, Some(&plan.id), Value::Null).await
}

// ---------------------------
//   plan_write_command
// ---------------------------
/// A command of the restic console that may change the repository (tag, forget, prune,
/// repair): its path is in REAUTH_PATHS, so the password (and code) were checked just now.
async fn plan_write_command(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    console_command(&app, &id, &body, true).await
}

// ---------------------------
//   console_command
// ---------------------------
/// Queue a command of the restic console on one of the plan's repositories, when
/// console::check_command lets it through; one that changes the repository only when
/// reauthenticated, and written to the audit log.
async fn console_command(app: &App, id: &str, body: &[u8], reauthenticated: bool) -> Response {
    let config = app.parts.store.config();
    let Some(plan) = config.plan(id).cloned() else {
        return error(404, "not_found");
    };
    let Ok(data) = serde_json::from_slice::<Value>(body) else {
        return error(400, "invalid_json");
    };
    let repo = data.get("repo").and_then(Value::as_str).unwrap_or(&plan.id).to_string();
    if !config.repos.iter().any(|r| r.id == repo && r.plan == plan.id) {
        return error(404, "repo_unknown");
    }
    let words: Vec<String> = data
        .get("args")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    match crate::console::check_command(&words) {
        Ok((_, true)) if app.parts.protect => error(403, "snapshots_protected"),
        Ok((_, true)) if append_only(&config, &repo) => error(409, "storage_append_only"),
        Ok((_, true)) if !reauthenticated => error(403, "reauth_required"),
        Ok((args, true)) if crate::console::deletes_snapshots(&args) && app.parts.engine.delete_delay() > 0 => {
            error(409, "deletions_delayed")
        }
        Ok((args, writes)) => {
            if writes {
                // Debug quoting: a word cannot add a line of its own to the log.
                app.parts
                    .logs
                    .add(SOURCE_AUDIT, &format!("Console on {repo}: restic {args:?}"));
            }
            submit(&app.parts, COMMAND, &repo, Some(&plan.id), json!({"args": args})).await
        }
        Err(code) => error(400, code),
    }
}

// ---------------------------
//   get_operations
// ---------------------------
/// The history of the operations, newest first, by plan or repository, a page at a time (before: an ID).
async fn get_operations(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let before = match query.get("before").map(|b| b.parse::<i64>()) {
        None => None,
        Some(Ok(before)) => Some(before),
        Some(Err(_)) => return error(400, "invalid_query"),
    };
    let Ok(limit) = query.get("limit").map_or("100", String::as_str).parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let history = Arc::clone(&app.parts.history);
    let plan = Some(self::query(&query, "plan").to_string()).filter(|p| !p.is_empty());
    let repo = Some(self::query(&query, "repo").to_string()).filter(|r| !r.is_empty());
    match blocking(move || history.list(plan.as_deref(), repo.as_deref(), before, limit.clamp(1, 500))).await {
        Ok(Ok(rows)) => Json(rows).into_response(),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   post_remove_operations
// ---------------------------
/// Remove finished operations from the history ({"ids": [...]}, at most OPERATIONS_REMOVE_MAX):
/// the IDs removed. A queued or running one stays.
async fn post_remove_operations(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ids: Option<Vec<i64>> = data
        .get("ids")
        .and_then(Value::as_array)
        .and_then(|ids| ids.iter().map(Value::as_i64).collect());
    let Some(ids) = ids.filter(|ids| !ids.is_empty() && ids.len() <= OPERATIONS_REMOVE_MAX) else {
        return error(400, "ids_invalid");
    };
    let history = Arc::clone(&parts.history);
    let Ok(Ok(removed)) = blocking(move || history.remove(&ids)).await else {
        return error(500, "internal_error");
    };
    if !removed.is_empty() {
        let shown: Vec<String> = removed.iter().take(AUDIT_IDS).map(|id| format!("#{id}")).collect();
        let rest = removed.len().saturating_sub(AUDIT_IDS);
        let more = if rest > 0 {
            format!(" and {rest} more")
        } else {
            String::new()
        };
        parts.logs.add(
            SOURCE_AUDIT,
            &format!("Operations removed from the history: {}{more}", shown.join(", ")),
        );
    }
    Json(json!({"removed": removed})).into_response()
}

// ---------------------------
//   get_operation
// ---------------------------
/// One operation with its log; a running one with its live log and progress.
async fn get_operation(State(app): State<App>, Extension(caller): Extension<Caller>, Path(op): Path<String>) -> Response {
    let Ok(id) = op.parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let config = app.parts.store.config();
    if let Some(op) = app.parts.engine.active(id) {
        if !caller.sees_repo(&config, &op.repo) {
            return error(404, "not_found");
        }
        return Json(op.with_log()).into_response();
    }
    let history = Arc::clone(&app.parts.history);
    match blocking(move || history.get(id)).await {
        Ok(Ok(Some(record))) if !caller.sees_repo(&config, record.row.repo.as_deref().unwrap_or_default()) => {
            error(404, "not_found")
        }
        Ok(Ok(Some(record))) => Json(record).into_response(),
        Ok(Ok(None)) => error(404, "not_found"),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   cancel_operation
// ---------------------------
/// Cancel a queued or running operation.
async fn cancel_operation(State(app): State<App>, Extension(caller): Extension<Caller>, Path(op): Path<String>) -> Response {
    let Ok(id) = op.parse::<i64>() else {
        return error(400, "invalid_query");
    };
    let config = app.parts.store.config();
    if app
        .parts
        .engine
        .active(id)
        .is_some_and(|op| !caller.sees_repo(&config, &op.repo))
    {
        return error(404, "not_found");
    }
    if app.parts.engine.cancel(id).await {
        Json(json!({"ok": true})).into_response()
    } else {
        error(404, "not_found")
    }
}

// ---------------------------
//   get_logs
// ---------------------------
/// The log lines newer than since.
async fn get_logs(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Ok(since) = query.get("since").map_or("0", String::as_str).parse::<u64>() else {
        return error(400, "invalid_query");
    };
    Json(app.parts.logs.since(since)).into_response()
}

// ---------------------------
//   post_approval_notice
// ---------------------------
/// The gateway asks to tell the admins that someone waits for an approval ({who, what, reason}).
async fn post_approval_notice(State(app): State<App>, body: Bytes) -> Response {
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return error(400, "invalid_json");
    };
    let text = |name: &str| crate::text::clip(data[name].as_str().unwrap_or_default(), 300);
    app.parts.notifier.approval(&text("who"), &text("what"), &text("reason"));
    Json(json!({"ok": true})).into_response()
}

// ---------------------------
//   post_notify_test
// ---------------------------
/// Send a test notification with the saved settings.
async fn post_notify_test(State(app): State<App>) -> Response {
    match app.parts.notifier.test().await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(err) => error(502, err.code),
    }
}

// ---------------------------
//   find_pattern
// ---------------------------
/// The pattern restic find gets for what was typed: a name part becomes *part*, a glob stays; None when unusable.
fn find_pattern(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty()
        || typed.chars().count() > FIND_PATTERN_MAX
        || typed.starts_with('-')
        || typed.chars().any(char::is_control)
    {
        return None;
    }
    Some(if typed.contains(['*', '?', '[']) {
        typed.to_string()
    } else {
        format!("*{typed}*")
    })
}

// ---------------------------
//   name_matches
// ---------------------------
/// Whether name matches a glob, in any case, as restic matches a pattern on one name (Go's
/// filepath.Match): `*`, `?`, `[set]` with ranges, `[^set]` (only `^` negates: `!` is a
/// character), and a backslash taking the next character as it is. A broken pattern
/// (an open `[`, a `\` at the end) matches nothing: restic refuses it.
///
/// One pass with a single point to go back to (the last *): time in O(pattern × name),
/// whatever the pattern, so no search can be made to spin.
fn name_matches(pattern: &str, name: &str) -> bool {
    /// One character of a set at k, escaped or not, and where the next starts; None
    /// where Go's pattern is broken (a bare `-` or `]`, or nothing left).
    fn one(p: &[char], k: usize) -> Option<(char, usize)> {
        match *p.get(k)? {
            '\\' => p.get(k + 1).map(|c| (*c, k + 2)),
            '-' | ']' => None,
            c => Some((c, k + 1)),
        }
    }
    /// The length of the item at the start of p, and whether it takes c (one char); None
    /// when the pattern is broken there.
    fn item(p: &[char], c: char) -> Option<(usize, bool)> {
        match p[0] {
            '?' => Some((1, true)),
            '\\' => p.get(1).map(|e| (2, *e == c)),
            '[' => {
                let negated = p.get(1) == Some(&'^');
                let mut k = if negated { 2 } else { 1 };
                let mut hit = false;
                let mut first = true;
                loop {
                    if !first && *p.get(k)? == ']' {
                        return Some((k + 1, hit != negated));
                    }
                    first = false;
                    let (low, next) = one(p, k)?;
                    let (high, next) = if p.get(next) == Some(&'-') {
                        one(p, next + 1)?
                    } else {
                        (low, next)
                    };
                    hit |= (low..=high).contains(&c);
                    k = next;
                }
            }
            x => Some((1, x == c)),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            pi += 1;
            back = Some((pi, ni));
            continue;
        }
        if pi < p.len() {
            let Some((len, takes)) = item(&p[pi..], n[ni]) else {
                return false;
            };
            if takes {
                pi += len;
                ni += 1;
                continue;
            }
        }
        match back {
            Some((star_p, star_n)) => {
                pi = star_p;
                ni = star_n + 1;
                back = Some((star_p, star_n + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

// ---------------------------
//   get_find
// ---------------------------
/// The files and folders whose name matches pattern (any case) in the snapshots of a
/// repository, newest first, at most LS_LIMIT; truncated when the search stopped early.
///
/// restic find is asked FIND_BATCH snapshots at a time, so a broad pattern stops once it
/// has enough (or after FIND_TIME) instead of reading every snapshot. restic also matches
/// a pattern without / against every folder of a path (all of ~/Documents for "doc"):
/// only the entries whose own name matches are kept. Each: {path, type, size, mtime,
/// snapshot}; the configuration's own snapshots are left out.
async fn get_find(State(app): State<App>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let parts = &app.parts;
    let target = match repo_target(parts, &id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(pattern) = find_pattern(self::query(&query, "pattern")) else {
        return error(400, "pattern_invalid");
    };
    // The whole search keeps to FIND_TIME, the wait for the repository and its list included.
    let deadline = tokio::time::Instant::now() + FIND_TIME;
    let _shared = match read_repo(parts, &id).await {
        Ok(shared) => shared,
        Err(busy) => return busy,
    };
    let cancel = CancellationToken::new();
    let listed = match tokio::time::timeout_at(deadline, parts.restic.json(&target, &["snapshots"], &cancel)).await {
        Ok(Ok(listed)) => listed,
        Ok(Err(err)) => return restic_error(&err.code, &err.text),
        Err(_) => {
            cancel.cancel();
            return Json(json!({"found": [], "snapshots": [], "truncated": true})).into_response();
        }
    };
    let mut snapshots: Vec<(String, String)> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| !s["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t == CONFIG_TAG)))
        .filter_map(|s| Some((s["time"].as_str()?.to_string(), s["id"].as_str()?.to_string())))
        .collect();
    snapshots.sort_unstable_by(|a, b| b.cmp(a));
    let own_name = !pattern.contains('/');
    let mut found = Vec::new();
    let mut truncated = false;
    'batches: for batch in snapshots.chunks(FIND_BATCH) {
        let mut args = vec!["find".to_string(), "--ignore-case".to_string()];
        args.extend(batch.iter().map(|(_, id)| format!("--snapshot={id}")));
        args.extend(["--".to_string(), pattern.clone()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let data = match tokio::time::timeout_at(deadline, parts.restic.json(&target, &args, &cancel)).await {
            Ok(Ok(data)) => data,
            // Too many matches in these snapshots, or no time left: what was found so far.
            Ok(Err(err)) if err.code == "restic_output_too_large" => {
                truncated = true;
                break;
            }
            Ok(Err(err)) => return restic_error(&err.code, &err.text),
            Err(_) => {
                cancel.cancel();
                truncated = true;
                break;
            }
        };
        // restic answers per snapshot, in its own order: newest first, as the batch is.
        let mut answers: Vec<&Value> = data.as_array().into_iter().flatten().collect();
        let rank = |answer: &Value| {
            let id = answer["snapshot"].as_str().unwrap_or_default();
            batch
                .iter()
                .position(|(_, full)| full.starts_with(id) || id.starts_with(full.as_str()))
        };
        answers.sort_by_key(|answer| rank(answer));
        for snapshot in answers {
            // Its full ID, as the list gives it, whichever form restic answered with.
            let Some(full) = rank(snapshot).map(|at| batch[at].1.clone()) else {
                continue;
            };
            for item in snapshot.get("matches").and_then(Value::as_array).into_iter().flatten() {
                let path = item.get("path").and_then(Value::as_str).unwrap_or_default();
                if own_name && !name_matches(&pattern, path.rsplit('/').next().unwrap_or(path)) {
                    continue;
                }
                if found.len() >= LS_LIMIT {
                    truncated = true;
                    break 'batches;
                }
                found.push(json!({
                    "path": item.get("path"),
                    "type": item.get("type"),
                    "size": item.get("size"),
                    "mtime": item.get("mtime"),
                    "snapshot": full,
                }));
            }
        }
    }
    // The snapshots the matches are in, newest first, as the list of snapshots gives them:
    // read now, with the search, never an older kept list that would miss the newest.
    let mut seen: Vec<&str> = found.iter().filter_map(|f| f["snapshot"].as_str()).collect();
    seen.sort_unstable();
    seen.dedup();
    let mut matched: Vec<Value> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["id"].as_str().is_some_and(|id| seen.binary_search(&id).is_ok()))
        .map(snapshot_view)
        .collect();
    matched.sort_by_key(|s| std::cmp::Reverse(s["time"].as_str().unwrap_or_default().to_string()));
    Json(json!({"found": found, "snapshots": matched, "truncated": truncated})).into_response()
}

// ---------------------------
//   disk_space
// ---------------------------
/// The space of the filesystems holding folders, each (use, path): one entry per device,
/// {folders: [{use, path}], total, free}, in the order first met.
fn disk_space(folders: &[(&'static str, String)]) -> Vec<Value> {
    let mut found: Vec<(u64, Vec<Value>, u64, u64)> = Vec::new();
    for (purpose, path) in folders {
        let Ok(stat) = nix::sys::statvfs::statvfs(path.as_str()) else {
            continue;
        };
        // The device of the folder tells mounts apart; f_fsid does not on every filesystem
        // (0 on some FUSE, NFS and overlay mounts), which would merge distinct disks.
        let Ok(meta) = std::fs::metadata(path.as_str()) else {
            continue;
        };
        let id = std::os::unix::fs::MetadataExt::dev(&meta);
        let size = stat.fragment_size();
        let total = stat.blocks().saturating_mul(size);
        let free = stat.blocks_available().saturating_mul(size);
        let folder = json!({"use": purpose, "path": path});
        match found.iter_mut().find(|(fs, ..)| *fs == id) {
            Some(entry) => entry.1.push(folder),
            None => found.push((id, vec![folder], total, free)),
        }
    }
    found
        .into_iter()
        .map(|(_, folders, total, free)| json!({"folders": folders, "total": total, "free": free}))
        .collect()
}

// ---------------------------
//   get_system
// ---------------------------
/// The health of the install: the programs' versions, how long the core runs, the space
/// of its folders' filesystems, the size of the history and the checks made at the start.
async fn get_system(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    let (restic, rclone) = tokio::join!(parts.restic.version(), parts.rclone.version());
    let config_dir = parts.config_dir.to_string_lossy().into_owned();
    let roots = &parts.store.roots;
    // Each folder once, under its first use: QuickRest's data, local repositories, restores.
    let mut folders = vec![("config", config_dir.clone())];
    if let Some(staging) = parts.engine.staging() {
        folders.push(("staging", staging.to_string_lossy().into_owned()));
    }
    let uses = roots
        .repo
        .iter()
        .map(|p| ("repo", p))
        .chain(roots.restore.iter().map(|p| ("restore", p)));
    for (purpose, path) in uses {
        if !folders.iter().any(|(_, known)| known == path) {
            folders.push((purpose, path.clone()));
        }
    }
    let history_file = parts.config_dir.join(crate::consts::HISTORY_DB);
    let (disks, history_size, zone) = blocking(move || {
        let size = std::fs::metadata(history_file).map(|m| m.len()).ok();
        (disk_space(&folders), size, cron::zone())
    })
    .await
    .unwrap_or_default();
    Json(json!({
        "version": *VERSION,
        "restic": restic.ok(),
        "rclone": rclone.ok(),
        "root": nix::unistd::geteuid().is_root(),
        "host": parts.host,
        "zone": zone,
        "started": parts.started,
        "config_dir": config_dir,
        "history_size": history_size,
        "disks": disks,
        "checks": checks_now(&parts),
        "broken": parts.store.broken().is_some(),
    }))
    .into_response()
}

// ---------------------------
//   post_update_check
// ---------------------------
/// Ask for the latest release now: the update state, or 502 update_check_failed.
async fn post_update_check(State(app): State<App>) -> Response {
    match app.parts.updates.check_now().await {
        Ok(()) => Json(app.parts.updates.status()).into_response(),
        Err(text) if text == crate::updates::CHECK_OFF => error(409, "update_check_off"),
        Err(_) => error(502, "update_check_failed"),
    }
}

// ---------------------------
//   post_update_install
// ---------------------------
/// Start installing the latest release (UPDATE_FROM_UI, APT installs only); the service restarts when it is in.
async fn post_update_install(State(app): State<App>) -> Response {
    match app.parts.updates.install().await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err((code, said)) => {
            if !said.is_empty() {
                app.parts
                    .logs
                    .add(SOURCE_QUICKREST, &format!("ERROR: the update cannot start: {said}"));
            }
            error(409, code)
        }
    }
}

// ---------------------------
//   get_cron
// ---------------------------
/// The next runs of a cron expression (server time), for the preview under each schedule field.
async fn get_cron(Query(query): Query<HashMap<String, String>>) -> Response {
    let cron = match cron::parse(self::query(&query, "expr")) {
        Ok(cron) => cron,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": err.code, "params": err.params})),
            )
                .into_response();
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    let mut at = history::now() as i64;
    let mut runs = Vec::new();
    for _ in 0..5 {
        let Some(found) = cron.next(at) else { break };
        runs.push(found);
        at = found;
    }
    Json(json!({"runs": runs})).into_response()
}

// ---------------------------
//   storage_space
// ---------------------------
/// The room of a storage, {total, free, at}: a local folder's filesystem now, an rclone
/// storage as it last told (rclone about, when the backend gives both), a disk plugged in
/// when needed as it was when last mounted (never read otherwise: that would mount it, and
/// keep it mounted); null when unknown.
fn storage_space(storage: &crate::config::Storage, history: &History, disks: &crate::disks::Watch) -> rusqlite::Result<Value> {
    let on_disk = !storage.disk_uuid.is_empty();
    if storage.kind == "local" && (!on_disk || disks.mounted(&storage.location)) {
        let Ok(stat) = nix::sys::statvfs::statvfs(storage.location.as_str()) else {
            return Ok(Value::Null);
        };
        let size = stat.fragment_size();
        let found = json!({
            "total": stat.blocks().saturating_mul(size),
            "free": stat.blocks_available().saturating_mul(size),
            "at": history::now(),
        });
        if on_disk {
            history.set_meta(&format!("space:{}", storage.id), &found.to_string())?;
        }
        return Ok(found);
    }
    let told = history
        .get_meta(&format!("space:{}", storage.id))?
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    Ok(if told.get("total").is_some() && told.get("free").is_some() {
        told
    } else {
        Value::Null
    })
}

// ---------------------------
//   get_disks
// ---------------------------
/// The disks that could hold a storage plugged in when needed, USB first, each with the
/// storage on it if one is: {disks (null without udev's database, in a container), roots
/// (REPO_ROOTS, under which its folder goes)}.
async fn get_disks(State(app): State<App>) -> Response {
    let disks = Arc::clone(&app.parts.disks);
    let Ok(found) = tokio::task::spawn_blocking(move || disks.disks()).await else {
        return error(500, "internal_error");
    };
    let config = app.parts.store.config();
    let found = found.map(|list| {
        list.into_iter()
            .map(|disk| {
                let used = config
                    .storages
                    .iter()
                    .find(|s| s.disk_uuid.eq_ignore_ascii_case(&disk.uuid))
                    .map(|s| s.id.clone());
                let mut value = serde_json::to_value(&disk).unwrap_or_default();
                value["storage"] = json!(used);
                value
            })
            .collect::<Vec<_>>()
    });
    Json(json!({"disks": found, "roots": app.parts.store.roots.repo})).into_response()
}

// ---------------------------
//   get_declared_export
// ---------------------------
/// The configuration in force as the YAML of a file of configuration as code (no secret).
async fn get_declared_export(State(app): State<App>) -> Response {
    let config = app.parts.store.config();
    let text = crate::declared::export(&config, &config.settings.instance_name);
    ([(header::CONTENT_TYPE, "application/yaml; charset=utf-8")], text).into_response()
}

// ---------------------------
//   get_report
// ---------------------------
/// The compliance report of the last days (days, 1 to rpo::MAX_DAYS, 30 by default): each
/// plan's recovery point objective and how it was kept, its backups, restore tests, checks,
/// copies and retention.
async fn get_report(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let days = match self::query(&query, "days") {
        "" => 30,
        text => match text.parse::<i64>() {
            Ok(days) if (1..=crate::rpo::MAX_DAYS).contains(&days) => days,
            _ => return error(400, "days_invalid"),
        },
    };
    let config = app.parts.store.config();
    let history = Arc::clone(&app.parts.history);
    match blocking(move || crate::rpo::report(&config, &history, history::now(), days)).await {
        Ok(Ok(report)) => Json(report).into_response(),
        _ => error(500, "internal_error"),
    }
}

// ---------------------------
//   get_dashboard
// ---------------------------
/// The dashboard over the last days (1 to dashboard::MAX_DAYS, 30 by default).
async fn get_dashboard(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let days = match self::query(&query, "days") {
        "" => 30,
        text => match text.parse::<i64>() {
            Ok(days) if (1..=dashboard::MAX_DAYS).contains(&days) => days,
            _ => return error(400, "days_invalid"),
        },
    };
    let config = app.parts.store.config();
    let history = Arc::clone(&app.parts.history);
    let disks = Arc::clone(&app.parts.disks);
    let now = history::now();
    let found = blocking(move || {
        let mut summary = dashboard::collect(&config, &history, now, days)?;
        // The last size measured of each plan's repository, older than the range too, and
        // what it would take without compression.
        for entry in summary["plans"].as_array_mut().into_iter().flatten() {
            let id = entry["id"].as_str().unwrap_or_default().to_string();
            let stats = history
                .get_meta(&format!("stats:{id}"))?
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or(Value::Null);
            entry["size"] = stats.get("total_size").cloned().unwrap_or(Value::Null);
            entry["uncompressed"] = stats.get("total_uncompressed_size").cloned().unwrap_or(Value::Null);
        }
        // The room of each storage that can tell, for the forecast of when it is full.
        let mut space = serde_json::Map::new();
        for storage in &config.storages {
            let found = storage_space(storage, &history, &disks)?;
            if !found.is_null() {
                space.insert(storage.id.clone(), found);
            }
        }
        summary["space"] = Value::Object(space);
        Ok::<_, rusqlite::Error>(summary)
    })
    .await;
    match found {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(_)) => error(500, "internal_error"),
        Err(response) => response,
    }
}

// ---------------------------
//   get_calendar
// ---------------------------
/// The scheduled runs from from to to (timestamps; at most dashboard::CALENDAR_SPAN apart).
async fn get_calendar(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let stamp = |name: &str| {
        self::query(&query, name)
            .parse::<i64>()
            .ok()
            .filter(|t| (0..=MAX_STAMP).contains(t))
    };
    let (Some(from), Some(to)) = (stamp("from"), stamp("to")) else {
        return error(400, "range_invalid");
    };
    if to < from {
        return error(400, "range_invalid");
    }
    let config = app.parts.store.config();
    match blocking(move || dashboard::calendar(&config, from, to)).await {
        Ok(found) => Json(found).into_response(),
        Err(response) => response,
    }
}

// ---------------------------
//   get_browse
// ---------------------------
/// The subfolders of a folder inside BACKUP_ROOTS, for the path picker.
async fn get_browse(State(app): State<App>, Query(query): Query<HashMap<String, String>>) -> Response {
    let roots = app.parts.store.roots.backup.clone();
    let path = self::query(&query, "path").to_string();
    match blocking(move || browse(&path, &roots)).await {
        Ok(Ok(found)) => Json(found).into_response(),
        Ok(Err(err)) => error(400, err.code),
        Err(response) => response,
    }
}

// ---------------------------
//   key_error
// ---------------------------
/// The answer for a key change that failed.
fn key_error(parts: &Parts, err: KeyChangeError) -> Response {
    match err {
        KeyChangeError::Code(code) => error(if code == "not_found" { 404 } else { 400 }, code),
        KeyChangeError::Store(err) => store_error(parts, err),
    }
}

// ---------------------------
//   post_key
// ---------------------------
/// Change the global key (re-authenticated); a generated key is in the answer, shown once.
async fn post_key(State(app): State<App>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let given = data.get("new").and_then(Value::as_str);
    if data.get("new").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return error(400, "key_too_short");
    }
    // Changing a global key that exists touches every repository on it: the phrase must be typed.
    let changing = !app.parts.store.vault().global_password().is_empty();
    if changing && data.get("confirm").and_then(Value::as_str) != Some(keys::CHANGE_PHRASE) {
        return error(400, "confirm_phrase");
    }
    match keys::change_global(&app.parts.engine, given).await {
        Ok(mut report) => {
            if report["generated"] == true {
                report["key"] = json!(app.parts.store.vault().global_password());
            }
            Json(report).into_response()
        }
        Err(err) => key_error(&app.parts, err),
    }
}

// ---------------------------
//   post_repo_key
// ---------------------------
/// Give a repository its own new key, or the global one (re-authenticated).
async fn post_repo_key(State(app): State<App>, Path(id): Path<String>, body: Bytes) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let use_global = match data.get("use_global") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return error(400, "invalid_document"),
    };
    if !data.is_object() || data.get("new").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return error(400, "invalid_document");
    }
    match keys::change_repo(&app.parts.engine, &id, use_global, data.get("new").and_then(Value::as_str)).await {
        Ok(mut report) => {
            if report["generated"] == true && report["repos"][0]["ok"] == true {
                report["key"] = json!(app.parts.store.vault().repo_password(&id));
            }
            Json(report).into_response()
        }
        Err(err) => key_error(&app.parts, err),
    }
}

// ---------------------------
//   post_key_reveal
// ---------------------------
/// Show the global key, or a repository's key (re-authenticated): the only way a key leaves the core.
async fn post_key_reveal(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let repo_id = data.get("repo").and_then(Value::as_str).unwrap_or_default();
    let vault = parts.store.vault();
    let key = if repo_id.is_empty() {
        vault.global_password().to_string()
    } else {
        let Some(repo) = parts.store.config().repo(repo_id).cloned() else {
            return error(404, "not_found");
        };
        vault.key_of(&repo.id, repo.own_key).to_string()
    };
    if key.is_empty() {
        return error(404, "global_key_unset");
    }
    let which = if repo_id.is_empty() {
        "global".to_string()
    } else {
        format!("repository {repo_id}")
    };
    parts.logs.add(SOURCE_AUDIT, &format!("Encryption key shown ({which})"));
    Json(json!({"key": key})).into_response()
}

// ---------------------------
//   post_recovery_kit
// ---------------------------
/// The recovery kit (re-authenticated), dated now.
async fn post_recovery_kit(State(app): State<App>) -> Response {
    let parts = &app.parts;
    if parts.store.vault().global_password().is_empty() {
        return error(409, "global_key_unset");
    }
    let mut kit = recovery::kit(&parts.store.config(), &parts.store.vault(), &parts.host);
    kit["created"] = json!(history::now());
    parts.logs.add(SOURCE_AUDIT, "Recovery kit shown");
    Json(kit).into_response()
}

// ---------------------------
//   post_recovery_kit_saved
// ---------------------------
/// Note that the kit was saved: its fingerprint must be the current kit's.
async fn post_recovery_kit_saved(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let given = data.get("fingerprint").and_then(Value::as_str).unwrap_or_default();
    let current = recovery::kit(&parts.store.config(), &parts.store.vault(), &parts.host);
    if given.is_empty() || current["fingerprint"] != given {
        return error(409, "kit_changed");
    }
    if let Err(err) = parts.store.set_kit_saved(given).await {
        return store_error(parts, err);
    }
    parts.logs.add(SOURCE_AUDIT, "Recovery kit saved");
    Json(recovery::state(&parts.store.config(), &parts.store.vault(), &parts.host)).into_response()
}

// ---------------------------
//   post_recovery_restore
// ---------------------------
/// Bring back the configuration saved in a repository (re-authenticated), on an install without
/// plans: {storage (one set up here), path, key (the global key), keys (own keys, from the kit)}.
async fn post_recovery_restore(State(app): State<App>, body: Bytes) -> Response {
    let parts = &app.parts;
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    if !parts.store.config().plans.is_empty() {
        return error(409, "config_not_empty");
    }
    let key = data.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
    let own_keys: Option<BTreeMap<String, String>> = match data.get("keys") {
        None | Some(Value::Null) => Some(BTreeMap::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(id, k)| k.as_str().map(|k| (id.clone(), k.to_string())))
            .collect(),
        Some(_) => None,
    };
    let Some(own_keys) = own_keys else {
        return error(400, "keys_invalid");
    };
    if key.is_empty() {
        return error(400, "key_required");
    }
    let Some(storage) = data
        .get("storage")
        .and_then(Value::as_str)
        .and_then(|id| parts.store.config().storage(id).cloned())
    else {
        return error(404, "storage_unknown");
    };
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => return error(400, code),
    };
    let target = Target {
        url: storage.repo_url(&path),
        password: key.clone(),
        env: parts.store.vault().storage_secrets(&storage.id, &storage.env_names()),
        options: Vec::new(),
        limit_upload: storage.limit_upload,
        limit_download: storage.limit_download,
        pack_size: 0,
        bwlimit: String::new(),
        ca_cert: parts.store.ca_file(&storage),
        low_priority: false,
    };
    let (url, roots) = (target.url.clone(), parts.store.roots.repo.clone());
    match blocking(move || check_local_repo(&url, &roots)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return error(409, err.code),
        Err(response) => return response,
    }
    let cancel = CancellationToken::new();
    let tag = format!("--tag={CONFIG_TAG}");
    let found = parts.restic.json(&target, &["snapshots", &tag, "--latest=1"], &cancel).await;
    let snapshot = match found {
        Ok(list) => list
            .as_array()
            .and_then(|l| l.last())
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string),
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let Some(snapshot) = snapshot else {
        return error(404, "config_backup_missing");
    };
    let args = ["dump".to_string(), snapshot, format!("/{}", recovery::BUNDLE_FILE)];
    let dumped = match parts.restic.run(&target, &args, None, None, None, true, &cancel).await {
        Ok(outcome) if outcome.exit_code == EXIT_OK => outcome.stdout,
        Ok(outcome) => return restic_error("restic_failed", &outcome.error_text()),
        Err(err) => return restic_error(&err.code, &err.text),
    };
    let opened = blocking(move || recovery::unseal(&dumped, &key).map(|bundle| (bundle, key))).await;
    let (bundle, key) = match opened {
        Ok(Ok(found)) => found,
        Ok(Err(recovery::SealError::WrongKey)) => return error(409, "config_key_wrong"),
        Ok(Err(recovery::SealError::Format)) => return error(409, "config_backup_invalid"),
        Err(response) => return response,
    };
    match parts.store.restore_bundle(&bundle, &key, &own_keys).await {
        Ok(summary) => {
            parts.engine.resize();
            parts.logs.add(
                SOURCE_AUDIT,
                &format!("Configuration restored from {} ({path})", storage.name),
            );
            Json(summary).into_response()
        }
        Err(err) => store_error(parts, err),
    }
}

// ---------------------------
//   State: export, import, copies
// ---------------------------
/// Hold the engine while the state is replaced: no operation is queued until the hold is
/// dropped. 409 while one is queued or running: the state must not change under it.
async fn hold_engine(parts: &Parts) -> Result<Hold, Response> {
    parts.engine.hold().await.ok_or_else(|| error(409, "operations_running"))
}

/// The passphrase of a sealed state in data: at least as long as a key; else the answer.
fn passphrase_of(data: &Value) -> Result<String, Response> {
    let given = data.get("passphrase").and_then(Value::as_str).unwrap_or_default();
    match keys::new_key(Some(given)) {
        Ok(passphrase) if !given.is_empty() => Ok(passphrase),
        _ => Err(error_with(
            400,
            "passphrase_too_short",
            &json!([{"field": "passphrase", "code": "key_too_short", "params": null}]),
        )),
    }
}

/// A copy of the state of now, made for reason; None when the state cannot be read (an
/// empty state is not worth a copy: the unreadable files are kept aside by the restore).
/// A failure is in the audit log as failure.
async fn copy_before(
    parts: &Arc<Parts>,
    reason: &'static str,
    failure: &'static str,
    spare: Option<String>,
) -> Result<Option<String>, Response> {
    if parts.store.broken().is_some() {
        return Ok(None);
    }
    let (store, history, host) = (Arc::clone(&parts.store), Arc::clone(&parts.history), parts.host.clone());
    match blocking(move || selfbackup::copy_state(&store, &history, &host, reason, None, spare.as_deref())).await? {
        Ok((name, _)) => Ok(Some(name)),
        Err(err) => {
            parts.logs.add(SOURCE_AUDIT, &format!("ERROR: {failure}: {err}"));
            Err(error(500, "state_copy_failed"))
        }
    }
}

/// Where the state before a change is: its copy, or the files kept aside.
fn before_text(before: Option<&String>) -> String {
    before.map_or_else(
        || "the files that could not be read are kept as config.json.broken and secrets.json.broken".to_string(),
        |name| format!("the state before it is in copy {name}"),
    )
}

// ---------------------------
//   post_state_export
// ---------------------------
/// The state (now, or of a copy) sealed with the passphrase given, as a file to take away.
async fn post_state_export(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let passphrase = match passphrase_of(&data) {
        Ok(passphrase) => passphrase,
        Err(response) => return response,
    };
    let copy = data.get("copy").and_then(Value::as_str).map(str::to_string);
    // The state of a broken install is an empty one: sealed, it would empty an install it is brought to.
    if copy.is_none() && parts.store.broken().is_some() {
        return error(409, "config_broken");
    }
    let (store, host) = (Arc::clone(&parts.store), parts.host.clone());
    let what = copy.clone();
    let sealed = blocking(move || {
        let document = match &what {
            Some(name) => store.copies().read(name)?,
            None => store.state_document(&host, "export"),
        };
        Ok::<_, &'static str>(recovery::seal_as(&STATE_SEAL, &document, &passphrase))
    })
    .await;
    match sealed {
        Ok(Ok(sealed)) => {
            let from = copy.map_or_else(String::new, |name| format!(" (copy {name})"));
            parts.logs.add(SOURCE_AUDIT, &format!("State exported{from}"));
            Json(sealed).into_response()
        }
        Ok(Err(code)) => error(if code == "copy_unknown" { 404 } else { 409 }, code),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_import
// ---------------------------
/// Replace the whole state by a sealed one (its file, and its passphrase), after a copy of
/// the state of now. Never while an operation runs.
async fn post_state_import(State(app): State<App>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let Some(file) = data.get("file").filter(|f| f.is_object()).map(Value::to_string) else {
        return error(400, "state_invalid");
    };
    let passphrase = data.get("passphrase").and_then(Value::as_str).unwrap_or_default().to_string();
    if passphrase.is_empty() {
        return error(400, "passphrase_required");
    }
    let _hold = match hold_engine(&parts).await {
        Ok(hold) => hold,
        Err(busy) => return busy,
    };
    let opened = blocking(move || recovery::unseal_as(&STATE_SEAL, file.as_bytes(), &passphrase)).await;
    let document = match opened {
        Ok(Ok(document)) => document,
        Ok(Err(SealError::WrongKey)) => return error(409, "passphrase_wrong"),
        Ok(Err(SealError::Format)) => return error(409, "state_invalid"),
        Err(response) => return response,
    };
    if let Err(code) = selfbackup::read_document(&document) {
        return error(409, code);
    }
    let before = match copy_before(&parts, "before-import", "cannot copy the state before the import", None).await {
        Ok(name) => name,
        Err(response) => return response,
    };
    match parts.store.replace_state(&document).await {
        Ok(mut summary) => {
            parts.engine.resize();
            parts.engine.drop_all_snapshot_lists().await;
            let host = document["host"].as_str().unwrap_or("?");
            parts.logs.add(
                SOURCE_AUDIT,
                &format!("State imported (made on {host}); {}", before_text(before.as_ref())),
            );
            summary["before"] = json!(before);
            Json(summary).into_response()
        }
        Err(err) => store_error(&parts, err),
    }
}

// ---------------------------
//   get_state_copies
// ---------------------------
/// The copies of the state, newest first, and where they are.
async fn get_state_copies(State(app): State<App>) -> Response {
    let copies = app.parts.store.copies();
    let dir = copies.dir().display().to_string();
    match blocking(move || copies.list()).await {
        Ok(list) => Json(json!({"dir": dir, "copies": list})).into_response(),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_copy
// ---------------------------
/// Make a copy of the state now.
async fn post_state_copy(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    if parts.store.broken().is_some() {
        return error(409, "config_broken");
    }
    // An import or a restore is replacing the state: a copy now would catch it halfway.
    if parts.engine.is_held() {
        return error(409, "state_changing");
    }
    match copy_before(&parts, "manual", "cannot copy the state", None).await {
        Ok(Some(name)) => {
            parts.logs.add(SOURCE_AUDIT, &format!("State copied: {name}"));
            (StatusCode::CREATED, Json(json!({"name": name}))).into_response()
        }
        Ok(None) => error(409, "config_broken"),
        Err(response) => response,
    }
}

// ---------------------------
//   delete_state_copy
// ---------------------------
/// Remove a copy of the state.
async fn delete_state_copy(State(app): State<App>, Path(name): Path<String>) -> Response {
    let parts = Arc::clone(&app.parts);
    let copies = parts.store.copies();
    let target = name.clone();
    match blocking(move || copies.remove(&target)).await {
        Ok(Ok(true)) => {
            parts.logs.add(SOURCE_AUDIT, &format!("State copy removed: {name}"));
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Ok(false)) => error(404, "copy_unknown"),
        Ok(Err(_)) => error(500, "state_copy_failed"),
        Err(response) => response,
    }
}

// ---------------------------
//   post_state_copy_restore
// ---------------------------
/// Bring a copy of the state back (with its history when asked), after a copy of the
/// state of now. Never while an operation runs.
async fn post_state_copy_restore(State(app): State<App>, Path(name): Path<String>, body: Bytes) -> Response {
    let parts = Arc::clone(&app.parts);
    let data = if body.is_empty() {
        json!({})
    } else {
        match read_json(&body) {
            Ok(data) => data,
            Err(response) => return response,
        }
    };
    let with_history = data.get("history").and_then(Value::as_bool).unwrap_or(false);
    let _hold = match hold_engine(&parts).await {
        Ok(hold) => hold,
        Err(busy) => return busy,
    };
    let copies = parts.store.copies();
    let (reader, target) = (copies.clone(), name.clone());
    let document = match blocking(move || reader.read(&target)).await {
        Ok(Ok(document)) => document,
        Ok(Err(code)) => return error(if code == "copy_unknown" { 404 } else { 409 }, code),
        Err(response) => return response,
    };
    let history_file = copies.history_path(&name);
    if with_history && history_file.is_none() {
        return error(409, "copy_has_no_history");
    }
    // The history is taken aside and checked first: a copy removed meanwhile, or a
    // database that does not open, stops the restore before anything is replaced.
    let taken = match history_file.filter(|_| with_history) {
        Some(file) => {
            let dir = copies.dir().to_path_buf();
            match blocking(move || {
                let taken = tempfile::Builder::new().prefix(".restore-").suffix(".db").tempfile_in(&dir)?;
                std::fs::copy(&file, taken.path())?;
                History::check_file(taken.path()).map_err(std::io::Error::other)?;
                Ok::<_, std::io::Error>(taken)
            })
            .await
            {
                Ok(Ok(taken)) => Some(taken),
                Ok(Err(_)) => return error(409, "copy_history_invalid"),
                Err(response) => return response,
            }
        }
        None => None,
    };
    let before = match copy_before(
        &parts,
        "before-restore",
        "cannot copy the state before the restore",
        Some(name.clone()),
    )
    .await
    {
        Ok(before) => before,
        Err(response) => return response,
    };
    let mut summary = match parts.store.replace_state(&document).await {
        Ok(summary) => summary,
        Err(err) => return store_error(&parts, err),
    };
    parts.engine.resize();
    parts.engine.drop_all_snapshot_lists().await;
    if let Some(taken) = taken {
        let history = Arc::clone(&parts.history);
        match blocking(move || history.restore_from(taken.path())).await {
            // The history brought back holds the lists kept on its day.
            Ok(Ok(())) => parts.engine.drop_all_snapshot_lists().await,
            Ok(Err(err)) => {
                // The state is the copy's already: say so, with what failed.
                parts.logs.add(
                    SOURCE_AUDIT,
                    &format!(
                        "State brought back from copy {name}, but not its history: {err}; {}",
                        before_text(before.as_ref())
                    ),
                );
                return error(500, "history_restore_failed");
            }
            Err(response) => return response,
        }
    }
    let history_note = if with_history { " with its history" } else { "" };
    parts.logs.add(
        SOURCE_AUDIT,
        &format!(
            "State brought back from copy {name}{history_note}; {}",
            before_text(before.as_ref())
        ),
    );
    summary["before"] = json!(before);
    Json(summary).into_response()
}

// ---------------------------
//   g15
// ---------------------------
/// A number as Python's "%.15g" (what Prometheus reads back exactly for the values here).
pub fn g15(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    if value == 0.0 {
        return "0".into();
    }
    let scientific = format!("{value:.14e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text.to_string()
        }
    };
    if !(-4..15).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim(mantissa), exponent.abs());
    }
    let decimals = usize::try_from(14 - exponent).unwrap_or(0);
    trim(&format!("{value:.decimals$}"))
}

// ---------------------------
//   labels
// ---------------------------
/// Prometheus labels, escaped.
fn labels(pairs: &[(&str, &str)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let items: Vec<String> = pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{key}=\"{}\"",
                value.replace('\\', "\\\\").replace('\n', "\\n").replace('"', "\\\"")
            )
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// The samples of a metric: (labels, value).
type Samples = Vec<(Vec<(&'static str, String)>, f64)>;

// ---------------------------
//   get_metrics
// ---------------------------
/// The state in the Prometheus text format: the last backup of each plan, the size of each repository.
async fn get_metrics(State(app): State<App>) -> Response {
    let parts = Arc::clone(&app.parts);
    let collected = blocking(move || {
        let config = parts.store.config();
        let mut text = String::new();
        let mut metric = |name: &str, help: &str, samples: &Samples| {
            let _ = writeln!(text, "# HELP quickrest_{name} {help}");
            let _ = writeln!(text, "# TYPE quickrest_{name} gauge");
            for (pairs, value) in samples {
                let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let _ = writeln!(text, "quickrest_{name}{} {}", labels(&pairs), g15(*value));
            }
        };
        metric("up", "quickrest runs.", &vec![(vec![("version", VERSION.clone())], 1.0)]);
        #[allow(clippy::cast_precision_loss)]
        let active = parts.engine.active_count() as f64;
        metric("operations_active", "Operations queued or running.", &vec![(vec![], active)]);
        let (mut status, mut ok, mut duration, mut added) = (Samples::new(), Samples::new(), Samples::new(), Samples::new());
        for plan in &config.plans {
            let tags = vec![("plan", plan.name.clone()), ("id", plan.id.clone())];
            if let Ok(Some(last)) = parts.history.last(BACKUP, Some(&plan.id), None, DONE) {
                let value = match last.row.status.as_str() {
                    SUCCESS => 0.0,
                    WARNING => 1.0,
                    _ => 2.0,
                };
                status.push((tags.clone(), value));
            }
            if let Ok(Some(good)) = parts.history.last(BACKUP, Some(&plan.id), None, &[SUCCESS, WARNING]) {
                ok.push((tags.clone(), good.row.ended.unwrap_or(0.0)));
                if let (Some(started), Some(ended)) = (good.row.started, good.row.ended) {
                    duration.push((tags.clone(), ended - started));
                }
                if let Some(bytes) = good
                    .row
                    .summary
                    .as_ref()
                    .and_then(|s| s.get("data_added"))
                    .and_then(Value::as_f64)
                {
                    added.push((tags, bytes));
                }
            }
        }
        metric(
            "backup_last_status",
            "The last backup of the plan: 0 success, 1 warning, 2 failed.",
            &status,
        );
        metric(
            "backup_last_success_timestamp_seconds",
            "When the last successful backup of the plan ended.",
            &ok,
        );
        metric(
            "backup_last_duration_seconds",
            "How long the last successful backup took.",
            &duration,
        );
        metric(
            "backup_last_added_bytes",
            "Bytes the last successful backup added (before compression).",
            &added,
        );
        let (mut size, mut tested) = (Samples::new(), Samples::new());
        for repo in &config.repos {
            let tags = vec![("repo", repo.name.clone()), ("id", repo.id.clone())];
            tested.push((
                tags.clone(),
                if parts.store.tested("repo", &repo.id)["state"] == "ok" {
                    1.0
                } else {
                    0.0
                },
            ));
            let last_stats: Value = parts
                .history
                .get_meta(&format!("stats:{}", repo.id))
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            if let Some(total) = last_stats.get("total_size").and_then(Value::as_f64) {
                size.push((tags, total));
            }
        }
        metric("repo_size_bytes", "Size of the repository at its last statistics.", &size);
        metric(
            "repo_tested",
            "1 when the repository was tested with its current configuration.",
            &tested,
        );
        text
    })
    .await;
    match collected {
        Ok(text) => ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], text).into_response(),
        Err(response) => response,
    }
}

#[cfg(test)]
pub mod tests {
    //! Tests, and a client over a Unix socket the gateway's tests use too.
    use super::*;
    use crate::procs::LogBuffer;
    use crate::restic::tests::fake_restic;
    use crate::store::tests::store_in;
    use http_body_util::{BodyExt, Full};
    use hyper::client::conn::http1;
    use hyper_util::rt::TokioIo;
    use std::path::{Path as FsPath, PathBuf};

    /// Send one request over the Unix socket at path: (status, headers, body).
    pub async fn call(
        socket: &FsPath,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, HeaderMap, Vec<u8>) {
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let mut request = hyper::Request::builder().method(method).uri(uri).header("host", "core");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = sender
            .send_request(request.body(Full::new(Bytes::from(body.to_string()))).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .map_or_else(|_| b"<broken>".to_vec(), |b| b.to_bytes().to_vec());
        (status, headers, body)
    }

    /// A running core API in dir: its socket, its parts and the stop token.
    pub struct Core {
        /// The socket.
        pub socket: PathBuf,
        /// What the handlers use.
        pub parts: Arc<Parts>,
        /// Stops the server.
        pub stop: CancellationToken,
    }

    /// Start a core API on a store in dir (global key set), with peers.
    pub async fn start(dir: &FsPath, peers: Option<Vec<u32>>, protect: bool) -> Core {
        start_with(dir, peers, protect, None).await
    }

    /// Start a core API as start does, its configuration as code in declared.
    pub async fn start_with(dir: &FsPath, peers: Option<Vec<u32>>, protect: bool, declared: Option<PathBuf>) -> Core {
        let store = Arc::new(store_in(dir));
        if store.broken().is_none() {
            store.set_global_key("global-key-123").await.unwrap();
        }
        let (restic, _) = fake_restic(dir);
        let restic = Arc::new(restic);
        let logs = LogBuffer::new(1000, false);
        let engine = Engine::new(
            Arc::clone(&store),
            Arc::clone(&restic),
            Arc::clone(&logs),
            "testhost",
            dir.join("tmp"),
            protect,
        );
        std::fs::create_dir_all(dir.join("staging")).unwrap();
        engine.set_sources(Arc::clone(&store.rclone), dir.join("staging"));
        // The disks of a test: none plugged in, until a test says so (crate::disks::tests).
        let disks = Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir)));
        engine.set_disks(Arc::clone(&disks));
        let notifier = Notifier::start(Arc::clone(&store), Arc::clone(&logs));
        let parts = Arc::new(Parts {
            rclone: Arc::clone(&store.rclone),
            history: Arc::clone(&store.history),
            store,
            engine,
            restic,
            logs,
            notifier,
            host: "testhost".into(),
            protect,
            checks: vec![json!({"code": "x", "params": {}})],
            updates: Updates::new(
                &[("UPDATE_URL".to_string(), "http://127.0.0.1:9/none".to_string())]
                    .into_iter()
                    .collect(),
                Arc::new(History::open(&dir.join("updates.db")).unwrap()),
                FsPath::new("/usr/local/bin/quickrest"),
                dir,
            ),
            config_dir: dir.to_path_buf(),
            started: history::now(),
            declared: Arc::new(crate::declared::Declared::new(declared, crate::declared::Secrets::default())),
            disks,
        });
        let socket = dir.join("core.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (router, _) = router(Arc::clone(&parts), peers);
        let stop = CancellationToken::new();
        tokio::spawn(serve(listener, router, stop.clone()));
        Core { socket, parts, stop }
    }

    /// The JSON of a body.
    fn parsed(body: &[u8]) -> Value {
        serde_json::from_slice(body).unwrap_or(Value::Null)
    }

    /// Wait until no operation runs.
    async fn idle(core: &Core) {
        while core.parts.engine.active_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn numbers_as_python_prints_them() {
        assert_eq!(g15(1.0), "1");
        assert_eq!(g15(0.0), "0");
        assert_eq!(g15(1_700_000_000.5), "1700000000.5");
        assert_eq!(g15(0.1), "0.1");
        assert_eq!(g15(1e20), "1e+20");
        assert_eq!(g15(1.5e-7), "1.5e-07");
        assert_eq!(g15(123_456_789_012_345_678.0), "1.23456789012346e+17");
        assert_eq!(g15(f64::NAN), "NaN");
        assert_eq!(g15(f64::INFINITY), "+Inf");
        assert_eq!(g15(f64::NEG_INFINITY), "-Inf");
        assert_eq!(labels(&[("a", "x\"y\\\n")]), "{a=\"x\\\"y\\\\\\n\"}");
        assert_eq!(download_name("/a/b c.txt", ""), "b_c.txt");
        assert_eq!(download_name("/", "zip"), "snapshot.zip");
    }

    #[test]
    fn names_and_globs() {
        for (pattern, name) in [
            ("*doc*", "My Docs.txt"),
            ("*.JPG", "a.jpg"),
            ("?.txt", "a.txt"),
            ("[a-c]x", "Bx"),
            ("[^a]x", "bx"),
            // As Go's filepath.Match: ! is a character in a set, and \ takes the next one.
            ("[!a]x", "ax"),
            ("[!a]x", "!x"),
            ("a\\*b", "a*b"),
            ("a\\b", "ab"),
            ("[a\\]]x", "]x"),
        ] {
            assert!(name_matches(pattern, name), "{pattern} {name}");
        }
        for (pattern, name) in [
            ("*doc*", "a.txt"),
            ("?.txt", "ab.txt"),
            ("[a-c]x", "dx"),
            ("[^a]x", "ax"),
            ("[!a]x", "bx"),
            ("a\\*b", "axb"),
            ("*.jpg", "a.jpg.bak"),
            // Broken patterns match nothing (restic refuses them).
            ("[", "["),
            ("[]a]", "a"),
            ("[a-]x", "ax"),
            ("x[a", "xa"),
            ("a\\", "a\\"),
        ] {
            assert!(!name_matches(pattern, name), "{pattern} {name}");
        }
        // Many stars against a long name that never matches: at once.
        let started = Instant::now();
        assert!(!name_matches(&format!("{}b", "*a".repeat(90)), &"a".repeat(200)));
        assert!(name_matches(&"*a".repeat(90), &"a".repeat(200)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn guards_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), Some(vec![u32::MAX - 1]), false).await;
        let (status, _, body) = call(&core.socket, "GET", "/api/v1/status", &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("forbidden")));
        core.stop.cancel();
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), Some(vec![nix::unistd::getuid().as_raw()]), false).await;
        assert_eq!(call(&core.socket, "GET", "/healthz", &[], "").await.2, b"ok");
        let (status, _, body) = call(&core.socket, "POST", "/api/v1/key/reveal", &[], "{}").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        let (status, _, body) = call(
            &core.socket,
            "POST",
            "/api/v1/state/copies/%73tate-20261211T001500Z/restore",
            &[],
            "{}",
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("bad_request")));
        let (status, _, body) = call(
            &core.socket,
            "POST",
            "/api/v1/key/reveal",
            &[(HEADER_REAUTH, "1"), (HEADER_USER, "ann\"x")],
            "{}",
        )
        .await;
        assert_eq!((status, parsed(&body)["key"].clone()), (200, json!("global-key-123")));
        let (status, _, _) = call(&core.socket, "POST", "/api/v1/key/reveal", &[(HEADER_REAUTH, "1")], "{").await;
        assert_eq!(status, 400);
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(audit.iter().any(|l| l.contains("by \"ann\\\"x\"")), "{audit:?}");
        assert!(audit.iter().any(|l| l == "Encryption key shown (global)"));
        assert_eq!(call(&core.socket, "GET", "/nothing", &[], "").await.0, 404);
        let big = "x".repeat(MAX_BODY + 1);
        assert_eq!(call(&core.socket, "PUT", "/api/v1/settings", &[], &big).await.0, 413);
        core.stop.cancel();
    }

    #[tokio::test]
    async fn audit_counts_repeats() {
        let logs = LogBuffer::new(100, false);
        let audit = AuditLog::new(Arc::clone(&logs));
        audit.write("a");
        audit.write("a");
        audit.write("a");
        audit.write("b");
        audit.flush();
        let lines: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert_eq!(lines, vec!["a", "a (and 2 more like it)", "b"]);
    }

    /// DELETE_DELAY_HOURS: the page cannot change the delay.
    #[tokio::test]
    async fn forced_delete_delay() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        core.parts.engine.force_delete_delay(5);
        let (status, _, body) = call(&core.socket, "PUT", "/api/v1/settings", &[], "{\"delete_delay\": 1}").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("delete_delay_forced")));
        assert_eq!(
            call(&core.socket, "PUT", "/api/v1/settings", &[], "{\"delete_delay\": 0}")
                .await
                .0,
            200
        );
        let (_, _, body) = call(&core.socket, "GET", "/api/v1/deletions", &[], "").await;
        assert_eq!(
            (parsed(&body)["delay"].clone(), parsed(&body)["forced"].clone()),
            (json!(5), json!(true))
        );
    }

    #[tokio::test]
    async fn approval_notice() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let notice = json!({"who": "anna", "what": "POST /api/v1/key", "reason": "rotation"}).to_string();
        assert_eq!(call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &[], &notice).await.0, 200);
        assert_eq!(call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &[], "{").await.0, 400);
        // Asked by the gateway alone, which audits the request itself.
        let notice_role = [(HEADER_ROLES, "operator")];
        assert_eq!(
            call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &notice_role, &notice)
                .await
                .0,
            403
        );
        assert!(
            !core
                .parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.source == SOURCE_AUDIT && l.text.contains("notice: 200"))
        );
    }

    #[tokio::test]
    async fn repositories_plans_and_operations() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        // A storage whose folder is missing fails its test; once made, it passes.
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        assert_eq!(status, 201);
        let body = parsed(&body);
        assert_eq!(body["tested"]["code"], "storage_missing");
        let storage = body["storage"]["id"].as_str().unwrap().to_string();
        std::fs::create_dir_all(&location).unwrap();
        let (status, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{storage}"), &[], &document).await;
        assert_eq!((status, parsed(&body)["tested"]["state"].clone()), (200, json!("ok")));
        assert_eq!(
            parsed(
                &call(socket, "POST", &format!("/api/v1/storages/{storage}/test"), &[], "")
                    .await
                    .2
            )["state"],
            "ok"
        );
        assert_eq!(call(socket, "PUT", "/api/v1/storages/BAD", &[], "{}").await.0, 404);
        assert_eq!(call(socket, "POST", "/api/v1/storages", &[], "[1]").await.0, 400);
        assert_eq!(call(socket, "POST", "/api/v1/storages/zzzz9999/test", &[], "").await.0, 404);
        assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/test", &[], "").await.0, 404);
        // A plan: its repository is made when it is saved; then it runs now.
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/plans",
            &[],
            &json!({"name": "Data", "storage": storage, "path": "main", "paths": [data], "schedule": "0 3 * * *"}).to_string(),
        )
        .await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let body = parsed(&body);
        let plan = body["plan"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["tested"][&plan]["state"], "ok", "{body}");
        let id = plan.clone();
        assert_eq!(
            parsed(&call(socket, "POST", &format!("/api/v1/repos/{id}/test"), &[], "").await.2)["state"],
            "ok"
        );
        // Its folder in the storage, which now holds a repository.
        let folders = |path: &str| format!("/api/v1/storages/{storage}/folders?path={path}");
        let top = parsed(&call(socket, "GET", &folders(""), &[], "").await.2);
        assert_eq!((top["folders"].clone(), top["repo"].clone()), (json!(["main"]), json!(false)));
        assert_eq!(parsed(&call(socket, "GET", &folders("main"), &[], "").await.2)["repo"], true);
        assert_eq!(call(socket, "GET", &folders("..%2Fx"), &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", &folders("missing"), &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", "/api/v1/storages/zzzz9999/folders", &[], "").await.0, 404);
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
                .await
                .0,
            409
        );
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
        assert_eq!(status, 202);
        let op = parsed(&body)["id"].as_i64().unwrap();
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await;
        assert_eq!(parsed(&body)["status"], SUCCESS);
        // The backup, and the recovery key added when the repository was created.
        let kinds: Vec<Value> = parsed(&call(socket, "GET", "/api/v1/operations?limit=5", &[], "").await.2)
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["kind"].clone())
            .collect();
        assert_eq!(kinds, [json!("backup"), json!("recovery")]);
        // The dashboard and the calendar.
        let board = parsed(&call(socket, "GET", "/api/v1/dashboard?days=7", &[], "").await.2);
        assert_eq!(
            (board["backups"].clone(), board["success_rate"].clone()),
            (json!(1), json!(1.0))
        );
        assert_eq!(board["days"].as_array().unwrap().len(), 7);
        assert_eq!(board["plans"][0]["state"], "ok");
        assert_eq!(
            (board["plans"][0]["size"].clone(), board["plans"][0]["uncompressed"].clone()),
            (json!(1234), json!(2000))
        );
        assert_eq!(board["sizes"][&storage].as_array().unwrap().last().unwrap(), 1234);
        assert_eq!(call(socket, "GET", "/api/v1/dashboard?days=0", &[], "").await.0, 400);
        // The room of a local storage is its filesystem's; an rclone one's, what it last told.
        assert!(board["space"][&storage]["total"].as_u64().unwrap() > 0);
        let mut cloud = core.parts.store.config().storage(&storage).unwrap().clone();
        cloud.kind = "rclone".into();
        let history = &core.parts.history;
        assert_eq!(
            storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
            Value::Null
        );
        history
            .set_meta(&format!("space:{storage}"), &json!({"used": 5, "at": 1.0}).to_string())
            .unwrap();
        assert_eq!(
            storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
            Value::Null
        );
        let told = json!({"total": 10, "free": 4, "used": 6, "at": 1.0});
        history.set_meta(&format!("space:{storage}"), &told.to_string()).unwrap();
        assert_eq!(
            storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
            told
        );
        #[allow(clippy::cast_possible_truncation)]
        let now = history::now() as i64;
        let (status, _, body) = call(
            socket,
            "GET",
            &format!("/api/v1/calendar?from={now}&to={}", now + 86400),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 200);
        assert!(
            parsed(&body)["runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == "backup" && r["plan"] == json!(plan))
        );
        assert_eq!(call(socket, "GET", "/api/v1/calendar?from=5", &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", "/api/v1/calendar?from=5&to=4", &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", "/api/v1/operations?before=x", &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", "/api/v1/operations/x", &[], "").await.0, 400);
        assert_eq!(call(socket, "GET", "/api/v1/operations/999", &[], "").await.0, 404);
        assert_eq!(call(socket, "POST", "/api/v1/operations/999/cancel", &[], "").await.0, 404);
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/plans/{plan}/other"), &[], "").await.0,
            404
        );
        assert_eq!(
            call(
                socket,
                "PUT",
                &format!("/api/v1/plans/{plan}"),
                &[],
                &json!({"name": "Data", "storage": storage, "path": "main", "paths": [data]}).to_string()
            )
            .await
            .0,
            200
        );
        // A retention that removes more needs the password again; one that keeps more does not.
        let retention = |last: i64| {
            json!({"name": "Data", "storage": storage, "path": "main", "paths": [data],
                   "retention": {"keep_last": last, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0, "keep_yearly": 0}})
            .to_string()
        };
        let path = format!("/api/v1/plans/{plan}");
        // Only the last ones, where the default also kept days, weeks and months: removes more.
        assert_eq!(call(socket, "PUT", &path, &[], &retention(50)).await.0, 403);
        assert_eq!(
            call(socket, "PUT", &path, &[(HEADER_REAUTH, "1")], &retention(50)).await.0,
            200
        );
        let (status, _, body) = call(socket, "PUT", &path, &[], &retention(3)).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        assert_eq!(core.parts.store.config().plan(&plan).unwrap().retention.keep_last, 50);
        assert_eq!(
            call(socket, "PUT", &path, &[(HEADER_REAUTH, "1")], &retention(3)).await.0,
            200
        );
        assert_eq!(call(socket, "PUT", &path, &[], &retention(4)).await.0, 200);
        // Status and metrics.
        let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
        assert_eq!(status["plans"][0]["last"]["status"], SUCCESS);
        assert_eq!(status["checks"][0]["code"], "x");
        assert!(status["zone"]["offset"].is_string());
        assert_eq!(status["update"]["check"], true);
        assert_eq!(status["update"]["from_ui"], false);
        // The health of the install.
        let system = parsed(&call(socket, "GET", "/api/v1/system", &[], "").await.2);
        assert_eq!(system["version"], json!(*VERSION));
        assert_eq!(system["host"], "testhost");
        assert!(system["history_size"].as_u64().is_some_and(|n| n > 0), "{system}");
        let disk = &system["disks"][0];
        assert!(disk["total"].as_u64().unwrap() >= disk["free"].as_u64().unwrap(), "{system}");
        assert_eq!(
            disk["folders"][0],
            json!({"use": "config", "path": dir.path().to_string_lossy()})
        );
        assert!(disk_space(&[("config", "/nonexistent/x".to_string())]).is_empty());
        // Two folders of one filesystem are one disk; /proc is another.
        let here = dir.path().to_string_lossy().into_owned();
        let sub = dir.path().join("repos").to_string_lossy().into_owned();
        let disks = disk_space(&[("config", here.clone()), ("repo", sub.clone()), ("restore", "/proc".into())]);
        assert_eq!(
            disks[0]["folders"],
            json!([{"use": "config", "path": here}, {"use": "repo", "path": sub}])
        );
        assert_eq!(disks.len(), 2, "{disks:?}");
        // No release server here; installing needs the password again, then UPDATE_FROM_UI.
        assert_eq!(call(socket, "POST", "/api/v1/update/check", &[], "").await.0, 502);
        assert_eq!(call(socket, "POST", "/api/v1/update/install", &[], "").await.0, 403);
        let (code, _, body) = call(socket, "POST", "/api/v1/update/install", &[(HEADER_REAUTH, "1")], "").await;
        assert_eq!((code, parsed(&body)["error"].clone()), (409, json!("update_not_allowed")));
        let (_, _, metrics) = call(socket, "GET", "/metrics", &[], "").await;
        let metrics = String::from_utf8(metrics).unwrap();
        assert!(
            metrics.contains(&format!("quickrest_backup_last_status{{plan=\"Data\",id=\"{plan}\"}} 0")),
            "{metrics}"
        );
        assert!(metrics.contains("quickrest_repo_tested{repo=\"Data\""));
        // Snapshots, listing, download, restore.
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "").await;
        let listed = parsed(&body);
        assert_eq!(listed["cached"], false, "read from the repository the first time");
        let snapshots = &listed["snapshots"];
        assert_eq!(snapshots[0]["plan"], plan);
        // Then kept, until an operation may change it, or asked again.
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "").await;
        assert_eq!(
            (parsed(&body)["cached"].clone(), parsed(&body)["at"].clone()),
            (json!(true), listed["at"].clone())
        );
        let (_, _, body) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/snapshots?meta=1&refresh=1"),
            &[],
            "",
        )
        .await;
        assert_eq!(parsed(&body)["cached"], false);
        // Without meta, the list as it always was: v1 stays as it is for other clients.
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
        assert_eq!(&parsed(&body), snapshots);
        let snapshot = snapshots[0]["id"].as_str().unwrap().to_string();
        let (status, _, body) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/ls?snapshot={snapshot}&path={data}"),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(parsed(&body)["entries"][0]["name"], "f.txt");
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/repos/{id}/ls?snapshot=-x"), &[], "")
                .await
                .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "GET",
                &format!("/api/v1/repos/{id}/ls?snapshot=latest&path=a/../b"),
                &[],
                ""
            )
            .await
            .0,
            400
        );
        // What changed between two snapshots: a second backup with one more file.
        std::fs::write(format!("{data}/g.txt"), "more").unwrap();
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await.0,
            202
        );
        idle(&core).await;
        // The backup dropped the kept list: the new snapshot is in it.
        let listed = parsed(
            &call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "")
                .await
                .2,
        );
        assert_eq!(listed["cached"], false);
        let newest = listed["snapshots"][0]["id"].as_str().unwrap().to_string();
        assert_ne!(newest, snapshot);
        let (status, _, body) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/diff?from={snapshot}&to={newest}"),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let diff = parsed(&body);
        assert_eq!(diff["changes"], json!([{"path": format!("{data}/g.txt"), "modifier": "+"}]));
        assert_eq!(
            (diff["stats"]["added"]["files"].clone(), diff["truncated"].clone()),
            (json!(1), json!(false))
        );
        for query in [
            format!("from={snapshot}&to=latest"),
            format!("from=-x&to={newest}"),
            "from=&to=".into(),
        ] {
            assert_eq!(
                call(socket, "GET", &format!("/api/v1/repos/{id}/diff?{query}"), &[], "")
                    .await
                    .0,
                400
            );
        }
        // Finding a file by a part of its name, in any case, or by a glob.
        let found = parsed(
            &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=G.TX"), &[], "")
                .await
                .2,
        );
        assert_eq!(
            found["found"],
            json!([{"path": format!("{data}/g.txt"), "type": "file", "size": 4, "mtime": "2026-01-01T00:00:00Z", "snapshot": newest}])
        );
        // With the snapshots the matches are in, read with the search.
        assert_eq!(found["snapshots"].as_array().unwrap().len(), 1);
        assert_eq!(
            (found["snapshots"][0]["id"].as_str(), found["snapshots"][0]["plan"].as_str()),
            (Some(newest.as_str()), Some(plan.as_str()))
        );
        let found = parsed(
            &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=*.txt"), &[], "")
                .await
                .2,
        );
        assert_eq!(
            (found["found"].as_array().unwrap().len(), found["truncated"].clone()),
            (3, json!(false))
        );
        assert_eq!(found["snapshots"].as_array().unwrap().len(), 2);
        assert!(found["snapshots"][0]["time"].as_str() > found["snapshots"][1]["time"].as_str());
        // A folder whose name matches does not bring every file inside it along.
        let found = parsed(
            &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=dat"), &[], "")
                .await
                .2,
        );
        assert!(
            found["found"].as_array().unwrap().iter().all(|f| f["type"] == "dir"),
            "{found}"
        );
        for pattern in ["", "-x", "%0A", &"a".repeat(201)] {
            assert_eq!(
                call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern={pattern}"), &[], "")
                    .await
                    .0,
                400,
                "{pattern}"
            );
        }
        let file = format!("{data}/f.txt");
        let (status, headers, body) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/download?snapshot={snapshot}&path={file}"),
            &[],
            "",
        )
        .await;
        assert_eq!((status, body.as_slice()), (200, b"content".as_slice()));
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains("filename=\"f.txt\"")
        );
        assert_eq!(
            call(
                socket,
                "GET",
                &format!("/api/v1/repos/{id}/download?snapshot=latest&archive=rar"),
                &[],
                ""
            )
            .await
            .0,
            400
        );
        let (status, _, _) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/download?snapshot=latest&path=/missing"),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 502);
        let root = dir.path().join("restore").to_string_lossy().into_owned();
        let restore =
            |paths: Value, root: &str| json!({"snapshot": "latest", "paths": paths, "root": root, "name": "r1"}).to_string();
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                &restore(json!([file]), &root)
            )
            .await
            .0,
            202
        );
        idle(&core).await;
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                &restore(json!([]), &root)
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                &restore(json!(["a/../b"]), &root)
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                &restore(json!(["/"]), "/etc")
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/restore"), &[], "[]")
                .await
                .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                "{\"snapshot\": \"-\"}"
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/restore"),
                &[],
                &json!({"snapshot": "latest", "paths": ["/"]}).to_string()
            )
            .await
            .0,
            400
        );
        assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/restore", &[], "{}").await.0, 404);
        // Repository operations and a duplicate.
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/stats"), &[], "").await.0,
            202
        );
        idle(&core).await;
        let lock = core.parts.engine.repo_lock(&id);
        let held = lock.write_owned().await;
        // Held alone: a read of the page says so, rather than waiting past the gateway.
        for path in [
            format!("/api/v1/repos/{id}/snapshots?refresh=1"),
            format!("/api/v1/repos/{id}/find?pattern=x"),
            format!("/api/v1/repos/{id}/ls?snapshot=latest&path=/"),
        ] {
            let (status, _, body) = call(socket, "GET", &path, &[], "").await;
            assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("repo_busy")), "{path}");
        }
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/prune"), &[], "").await.0,
            202
        );
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/prune"), &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("already_queued")));
        let running = parsed(&body)["operation"]["id"].as_i64().unwrap();
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/operations/{running}/cancel"), &[], "")
                .await
                .0,
            200
        );
        drop(held);
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/nothing"), &[], "").await.0,
            404
        );
        assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/check", &[], "").await.0, 404);
        // Forget chosen snapshots.
        let forget = |ids: Value| json!({"snapshots": ids}).to_string();
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/snapshots/forget"),
                &[(HEADER_REAUTH, "1")],
                &forget(json!(["latest"]))
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/snapshots/forget"),
                &[(HEADER_REAUTH, "1")],
                &forget(json!([]))
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/snapshots/forget"),
                &[(HEADER_REAUTH, "1")],
                &forget(json!([snapshot]))
            )
            .await
            .0,
            202
        );
        idle(&core).await;
        assert_eq!(
            call(
                socket,
                "POST",
                "/api/v1/repos/zzzz9999/snapshots/forget",
                &[(HEADER_REAUTH, "1")],
                "{}"
            )
            .await
            .0,
            404
        );
        // Deleting snapshots needs the password again.
        let (status, _, body) = call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[],
            &forget(json!([snapshot])),
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        // With a delay, a deletion waits: written down, listed, kept by an operator.
        let delay = |hours: i64| json!({"delete_delay": hours}).to_string();
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &delay(2)).await.0, 200);
        let (status, _, body) = call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[(HEADER_REAUTH, "1"), (HEADER_USER, "sso:j%C3%BCrgen")],
            &forget(json!([snapshot])),
        )
        .await;
        assert_eq!((status, parsed(&body)["delayed"].clone()), (200, json!(1)));
        let viewer = [(HEADER_ROLES, "viewer")];
        let (status, _, body) = call(socket, "GET", "/api/v1/deletions", &viewer, "").await;
        let list = parsed(&body);
        assert_eq!(
            (status, list["delay"].clone(), list["forced"].clone()),
            (200, json!(2), json!(false))
        );
        assert_eq!(list["deletions"][0]["by"], "sso:jürgen", "a name the gateway encoded");
        let deletion = list["deletions"][0]["id"].as_str().unwrap().to_string();
        let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
        assert_eq!(parsed(&body)["delete_delay"], 2);
        assert_eq!(parsed(&body)["deletions"]["waiting"], 1);
        // A body without the delay keeps it: leaving it out is no way to end it.
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], "{}").await.0, 200);
        let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
        assert_eq!(parsed(&body)["delete_delay"], 2);
        // A shorter delay needs the password again; a longer one does not.
        let (status, _, body) = call(socket, "PUT", "/api/v1/settings", &[], &delay(1)).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &delay(3)).await.0, 200);
        let keep = json!({"ids": [deletion]}).to_string();
        assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &viewer, &keep).await.0, 403);
        let operator = [(HEADER_ROLES, "operator"), (HEADER_USER, "olga")];
        let (status, _, body) = call(socket, "POST", "/api/v1/deletions/keep", &operator, &keep).await;
        assert_eq!((status, parsed(&body)["kept"].clone()), (200, json!(1)));
        assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, &keep).await.0, 404);
        assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, "{}").await.0, 400);
        assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, "[").await.0, 400);
        assert!(core.parts.logs.since(0).iter().any(|l| l.source == SOURCE_AUDIT
            && l.text.contains(&format!("Snapshot {snapshot}"))
            && l.text.contains("kept by \"olga\"")));
        assert!(core.parts.engine.deletions.list().is_empty());
        let reauth = [(HEADER_REAUTH, "1")];
        // Nor from the console: it would not wait.
        let typed = json!({"args": ["forget", snapshot]}).to_string();
        let write = format!("/api/v1/plans/{plan}/command/write");
        let (status, _, body) = call(socket, "POST", &write, &reauth, &typed).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("deletions_delayed")));
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &reauth, &delay(0)).await.0, 200);
        // Pinning a snapshot: an operator may, a viewer may not; the list says it is pinned,
        // under its new ID, and leaves QuickRest's tag out of its tags.
        let pin = format!("/api/v1/repos/{id}/snapshots/pin");
        let unpin = format!("/api/v1/repos/{id}/snapshots/unpin");
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
        let snapshot = parsed(&body)[0]["id"].as_str().unwrap().to_string();
        let one = json!({"snapshot": snapshot}).to_string();
        assert_eq!(call(socket, "POST", &pin, &viewer, &one).await.0, 403);
        assert_eq!(call(socket, "POST", &pin, &operator, "{}").await.0, 400);
        assert_eq!(
            call(socket, "POST", &pin, &operator, r#"{"snapshot": "latest"}"#).await.0,
            400
        );
        assert_eq!(
            call(socket, "POST", "/api/v1/repos/zzzz9999/snapshots/pin", &operator, &one)
                .await
                .0,
            404
        );
        assert_eq!(call(socket, "POST", &pin, &operator, &one).await.0, 202);
        idle(&core).await;
        assert!(core.parts.logs.since(0).iter().any(|l| l.source == SOURCE_AUDIT
            && l.text.contains(&format!("Snapshot {snapshot}"))
            && l.text.contains("pinned by \"olga\"")));
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
        let listed = parsed(&body);
        let pinned: Vec<&Value> = listed.as_array().unwrap().iter().filter(|s| s["pinned"] == true).collect();
        assert_eq!(pinned.len(), 1, "{listed}");
        assert_ne!(pinned[0]["id"], snapshot);
        assert!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["tags"].as_array().unwrap().iter().all(|t| t != "qr-pin")),
            "{listed}"
        );
        let snapshot = pinned[0]["id"].as_str().unwrap().to_string();
        let one = json!({"snapshot": snapshot}).to_string();
        // Unpinning lets the retention remove it: the password again, and an admin.
        let (status, _, body) = call(socket, "POST", &unpin, &[], &one).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        let operator_again = [(HEADER_ROLES, "operator"), (HEADER_REAUTH, "1")];
        assert_eq!(call(socket, "POST", &unpin, &operator_again, &one).await.0, 403);
        assert_eq!(call(socket, "POST", &unpin, &reauth, &one).await.0, 202);
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
        let listed = parsed(&body);
        assert!(listed.as_array().unwrap().iter().all(|s| s["pinned"] == false), "{listed}");
        let snapshot = listed[0]["id"].as_str().unwrap().to_string();
        // On a storage that refuses deletions, nothing is forgotten nor pruned from here.
        core.parts.store.edit_config(|config| {
            for s in &mut config.storages {
                s.append_only = true;
            }
        });
        for path in [format!("/api/v1/plans/{plan}/forget"), format!("/api/v1/repos/{id}/prune")] {
            let (status, _, body) = call(socket, "POST", &path, &[], "").await;
            assert_eq!(
                (status, parsed(&body)["error"].clone()),
                (409, json!("storage_append_only")),
                "{path}"
            );
        }
        let (status, _, body) = call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[(HEADER_REAUTH, "1")],
            &forget(json!([snapshot])),
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
        // Nor pinned: restic removes the snapshot it writes again.
        let (status, _, body) = call(socket, "POST", &pin, &operator, &json!({"snapshot": snapshot}).to_string()).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
        let (status, _, body) = call(
            socket,
            "POST",
            &format!("/api/v1/plans/{plan}/command/write"),
            &[(HEADER_REAUTH, "1")],
            &json!({"args": ["tag", "--add", "x", "latest"]}).to_string(),
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await.0,
            202
        );
        // Its maintenance takes a login typed now, behind the password.
        let maintain = format!("/api/v1/repos/{id}/maintain");
        let reauth = [(HEADER_REAUTH, "1")];
        assert_eq!(call(socket, "POST", &maintain, &[], "{}").await.0, 403);
        for (document, code) in [
            (json!({"login": {"user": 3}, "prune": true}), "login_invalid"),
            (json!({"login": {"User": "x"}, "prune": true}), "login_invalid"),
            (json!({"login": {"user": "a\nb"}, "prune": true}), "login_invalid"),
            (json!({"address": "ftp://x/", "prune": true}), "location_invalid"),
            (json!({"address": "http://u:p@nas/", "prune": true}), "location_invalid"),
            (json!({"login": {}}), "maintenance_empty"),
        ] {
            let (status, _, body) = call(socket, "POST", &maintain, &reauth, &document.to_string()).await;
            assert_eq!((status, parsed(&body)["error"].clone()), (400, json!(code)), "{document}");
        }
        let document =
            json!({"login": {"user": "admin", "password": "pw"}, "address": "http://nas.lan:8001/", "retention": true});
        assert_eq!(call(socket, "POST", &maintain, &reauth, &document.to_string()).await.0, 202);
        assert_eq!(
            call(socket, "POST", "/api/v1/repos/zzzz9999/maintain", &reauth, "{}").await.0,
            404
        );
        core.parts.store.edit_config(|config| {
            for s in &mut config.storages {
                s.append_only = false;
            }
        });
        let (status, _, body) = call(socket, "POST", &maintain, &reauth, &document.to_string()).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("not_append_only")));
        // Delete: plan first (a storage in use cannot go).
        assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 200);
        assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 404);
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
                .await
                .0,
            200
        );
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
                .await
                .0,
            404
        );
        core.stop.cancel();
    }

    #[tokio::test]
    async fn recovery_kit() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let reauth = [(HEADER_REAUTH, "1")];
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        std::fs::create_dir_all(&data).unwrap();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let document = json!({"name": "R", "storage": storage, "path": "r", "paths": [data]}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        // The new repository got its recovery key.
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
        let state = parsed(&body)["recovery_kit"].clone();
        assert_eq!(state, json!({"state": "unsaved", "missing_recovery_keys": []}));
        // The kit needs the password again.
        assert_eq!(call(socket, "POST", "/api/v1/recovery-kit", &[], "").await.0, 403);
        let (status, _, body) = call(socket, "POST", "/api/v1/recovery-kit", &reauth, "").await;
        assert_eq!(status, 200);
        let kit = parsed(&body);
        assert_eq!(kit["repositories"][0]["id"], id);
        let recovery_key = kit["repositories"][0]["recovery_key"].as_str().unwrap().to_string();
        assert_eq!(recovery_key.len(), keys::GENERATED_LENGTH);
        assert!(kit["created"].is_number());
        let saved = |fingerprint: &str| json!({"fingerprint": fingerprint}).to_string();
        assert_eq!(
            call(socket, "POST", "/api/v1/recovery-kit/saved", &[], &saved("0000"))
                .await
                .0,
            409
        );
        assert_eq!(call(socket, "POST", "/api/v1/recovery-kit/saved", &[], "{").await.0, 400);
        let fingerprint = kit["fingerprint"].as_str().unwrap();
        let (status, _, body) = call(socket, "POST", "/api/v1/recovery-kit/saved", &[], &saved(fingerprint)).await;
        assert_eq!((status, parsed(&body)["state"].clone()), (200, json!("saved")));
        // Asked again, the recovery key stays the one in the kit.
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/recovery"), &[], "").await;
        assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
        idle(&core).await;
        assert_eq!(core.parts.store.vault().recovery_key(&id), recovery_key);
        // The recovery key opens the repository.
        let repo = core.parts.store.config().repo(&id).unwrap().clone();
        let mut target = core.parts.store.target(&repo, None).unwrap();
        target.password = recovery_key;
        let opened = core
            .parts
            .restic
            .run(
                &target,
                &["cat".into(), "config".into()],
                None,
                None,
                None,
                true,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(opened.exit_code, EXIT_OK);
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(audit.iter().any(|l| l.contains("Recovery kit shown")));
        assert!(audit.iter().any(|l| l.contains("Recovery kit saved")));
        core.stop.cancel();
    }

    /// The restic console runs what is on its list on the plan's repositories, and refuses
    /// the rest before anything is queued.
    #[tokio::test]
    async fn restic_console() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let document = json!({"name": "P", "storage": storage, "path": "p", "paths": [data]}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        idle(&core).await;
        let path = format!("/api/v1/plans/{plan}/command");
        let command = |args: Value| json!({"args": args}).to_string();
        let (status, _, body) = call(socket, "POST", &path, &[], &command(json!(["restic", "snapshots", "--json"]))).await;
        assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
        let op = parsed(&body)["id"].as_i64().unwrap();
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await;
        let record = parsed(&body);
        assert_eq!(record["kind"], "command", "{record}");
        assert_eq!(record["status"], SUCCESS, "{record}");
        assert_eq!(record["log"][1], "$ restic snapshots --json", "{record}");
        assert_eq!(record["log"][2], "[]", "the output, in the log");
        for (args, code) in [
            (json!(["restore", "latest", "--target", "/"]), "command_not_allowed"),
            (json!(["snapshots", "--password-command=sh"]), "flag_not_allowed"),
            (json!(["snapshots", "-o", "rclone.program=/bin/sh"]), "flag_not_allowed"),
            (json!(["cat", "masterkey"]), "argument_not_allowed"),
            (json!(["snapshots", "&", "touch", "/tmp/x"]), "argument_not_allowed"),
            (json!(["snapshots & touch /tmp/x"]), "argument_not_allowed"),
            (json!([]), "command_empty"),
        ] {
            let (status, _, body) = call(socket, "POST", &path, &[], &command(args.clone())).await;
            assert_eq!((status, parsed(&body)["error"].clone()), (400, json!(code)), "{args}");
        }
        // What changes the repository: only on the write path, behind the password.
        let tag = command(json!(["tag", "--add", "kept", "latest"]));
        let (status, _, body) = call(socket, "POST", &path, &[], &tag).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        let write = format!("{path}/write");
        let (status, _, body) = call(socket, "POST", &write, &[], &tag).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        let reauth = [(HEADER_REAUTH, "1")];
        let (status, _, body) = call(socket, "POST", &write, &reauth, &tag).await;
        assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
        idle(&core).await;
        let (status, _, body) = call(socket, "POST", &write, &reauth, &command(json!(["key", "passwd"]))).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("argument_not_allowed")));
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(
            audit
                .iter()
                .any(|l| l.contains(r#"restic ["tag", "--add", "kept", "latest"]"#)),
            "{audit:?}"
        );
        let elsewhere = json!({"args": ["snapshots"], "repo": "zzzz9999"}).to_string();
        assert_eq!(call(socket, "POST", &path, &[], &elsewhere).await.0, 404);
        assert_eq!(call(socket, "POST", &path, &[], "[").await.0, 400);
        assert_eq!(
            call(
                socket,
                "POST",
                "/api/v1/plans/zzzz9999/command",
                &[],
                &command(json!(["version"]))
            )
            .await
            .0,
            404
        );
        core.stop.cancel();
    }

    #[tokio::test]
    async fn operations_removed_from_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let document = json!({"name": "P", "storage": storage, "path": "p", "paths": [data]}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        idle(&core).await;
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
        assert_eq!(status, 202);
        let backup = parsed(&body)["id"].as_i64().unwrap();
        idle(&core).await;
        let remove = |ids: Value| json!({"ids": ids}).to_string();
        for wrong in [remove(json!([])), remove(json!(["1"])), "{}".to_string(), "[".to_string()] {
            assert_eq!(
                call(socket, "POST", "/api/v1/operations/remove", &[], &wrong).await.0,
                400,
                "{wrong}"
            );
        }
        let too_many: Vec<i64> = (1..=501).collect();
        assert_eq!(
            call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!(too_many)))
                .await
                .0,
            400
        );
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/operations/remove",
            &[],
            &remove(json!([backup, backup, 9999])),
        )
        .await;
        assert_eq!((status, parsed(&body)), (200, json!({"removed": [backup]})));
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/operations/{backup}"), &[], "").await.0,
            404
        );
        let (_, _, body) = call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!([backup]))).await;
        assert_eq!(parsed(&body), json!({"removed": []}));
        // A long removal names the first IDs and counts the rest.
        let many: Vec<i64> = (0..25)
            .map(|_| {
                core.parts
                    .history
                    .add(&crate::history::OpRow {
                        kind: BACKUP.into(),
                        plan: Some(plan.clone()),
                        repo: Some(plan.clone()),
                        trigger: "manual".into(),
                        status: crate::history::SUCCESS.into(),
                        ..Default::default()
                    })
                    .unwrap()
            })
            .collect();
        let (_, _, body) = call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!(many))).await;
        assert_eq!(parsed(&body)["removed"].as_array().unwrap().len(), 25);
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(audit.iter().any(|l| l.ends_with(&format!("history: #{backup}"))), "{audit:?}");
        assert!(audit.iter().any(|l| l.ends_with("and 5 more")), "{audit:?}");
        // A repository gone is not created again by a test, only when asked.
        std::fs::remove_dir_all(dir.path().join("repos/disk/p")).unwrap();
        let test = format!("/api/v1/repos/{plan}/test");
        let (_, _, body) = call(socket, "POST", &test, &[], "").await;
        assert_eq!(parsed(&body)["code"], "repo_missing");
        assert_eq!(call(socket, "POST", &test, &[], "{").await.0, 400);
        let (_, _, body) = call(socket, "POST", &test, &[], &json!({"create": true}).to_string()).await;
        assert_eq!(parsed(&body)["state"], "ok", "{body:?}");
        assert!(dir.path().join("repos/disk/p/config").exists());
        // Asked again, nothing is created, and the audit says nothing was.
        let created = || {
            core.parts
                .logs
                .since(0)
                .into_iter()
                .filter(|l| l.source == SOURCE_AUDIT && l.text.starts_with("Repository "))
                .count()
        };
        let before = created();
        assert!(before >= 1);
        let (_, _, body) = call(socket, "POST", &test, &[], &json!({"create": true}).to_string()).await;
        assert_eq!(parsed(&body)["state"], "ok", "{body:?}");
        assert_eq!(created(), before);
        core.stop.cancel();
    }

    #[test]
    fn what_needs_the_password_again() {
        for path in [
            "/api/v1/key",
            "/api/v1/key/reveal",
            "/api/v1/repos/abcd1234/key",
            "/api/v1/recovery-kit",
            "/api/v1/recovery/restore",
            "/api/v1/state/export",
            STATE_IMPORT_PATH,
            "/api/v1/state/copies/state-20261211T001500Z/restore",
            "/api/v1/state/copies/state-20261211T001500Z-2/restore",
            "/api/v1/state/copies/state-20261211T001500Z",
            "/api/v1/repos/abcd1234/snapshots/unpin",
            "/api/v1/repos/abcd1234/snapshots/adopt",
        ] {
            assert!(REAUTH_PATHS.is_match(path), "{path}");
        }
        for path in [
            "/api/v1/state/copies",
            "/api/v1/state/export/x",
            "/api/v1/repos/abcd1234/snapshots/pin",
        ] {
            assert!(!REAUTH_PATHS.is_match(path), "{path}");
        }
    }

    /// A repository that is already in a storage is opened with its password, imported as
    /// a plan with a key of its own, and its snapshots made the plan's when asked.
    #[tokio::test]
    async fn dry_run_of_a_plan() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("docs/cache")).unwrap();
        std::fs::create_dir_all(data.join("photos")).unwrap();
        std::fs::write(data.join("docs/a.txt"), "12345").unwrap();
        std::fs::write(data.join("docs/cache/b.tmp"), "123").unwrap();
        std::fs::write(data.join("photos/c.jpg"), "1234567").unwrap();
        let at = |name: &str| data.join(name).to_string_lossy().into_owned();
        let dry = "/api/v1/plans/dry-run";
        // A draft: no name, no storage yet. Each folder counted, the one that is not there told.
        let draft = json!({"paths": [at("docs"), at("photos"), at("gone")]});
        let (status, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
        let found = parsed(&body);
        assert_eq!(status, 200, "{found}");
        assert_eq!((found["files"].clone(), found["bytes"].clone()), (json!(3), json!(15)));
        assert_eq!(found["folders"].as_array().unwrap().len(), 2);
        assert_eq!(
            found["folders"][0],
            json!({"path": at("docs"), "files": 2, "dirs": 2, "others": 0, "bytes": 8})
        );
        assert_eq!(found["missing"], json!([at("gone")]));
        assert_eq!(
            (found["errors"].clone(), found["truncated"].clone()),
            (json!(0), json!(false))
        );
        // What the filters leave out is not counted.
        let draft = json!({"paths": [at("docs"), at("photos")], "excludes": ["*.tmp"]});
        let (_, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
        assert_eq!(
            (parsed(&body)["files"].clone(), parsed(&body)["bytes"].clone()),
            (json!(2), json!(12))
        );
        // Nothing was saved and no operation was started.
        assert!(core.parts.store.config().plans.is_empty());
        let (_, _, body) = call(socket, "GET", "/api/v1/operations", &[], "").await;
        assert_eq!(parsed(&body), json!([]));
        // Only an admin.
        for roles in ["viewer", "operator", "restorer"] {
            assert_eq!(
                call(socket, "POST", dry, &[(HEADER_ROLES, roles)], &draft.to_string())
                    .await
                    .0,
                403
            );
        }
        // Folders checked as a saved plan's are; none of this machine in a plan of a database.
        for (draft, code) in [
            (json!({}), "required"),
            (json!({"paths": ["/etc"]}), "path_outside_roots"),
            (json!({"paths": [at("docs")], "excludes": [""]}), "pattern_invalid"),
            (json!({"database": {"kind": "postgres"}}), "dry_run_folders_only"),
        ] {
            let (status, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
            assert_eq!(
                (status, parsed(&body)["problems"][0]["code"].clone()),
                (400, json!(code)),
                "{draft}"
            );
        }
        let (status, _, body) = call(socket, "POST", dry, &[], &json!({"paths": [at("gone")]}).to_string()).await;
        assert_eq!(
            (status, parsed(&body)["problems"][0]["code"].clone()),
            (409, json!("paths_missing"))
        );
        // A link out of the roots is not followed.
        std::os::unix::fs::symlink("/etc", data.join("out")).unwrap();
        let (status, _, body) = call(socket, "POST", dry, &[], &json!({"paths": [at("out")]}).to_string()).await;
        assert_eq!(
            (status, parsed(&body)["problems"][0]["code"].clone()),
            (409, json!("path_outside_roots"))
        );
        // Out of time: what was counted until then; one at a time.
        std::fs::write(dir.path().join("scan-slow"), "").unwrap();
        let draft = json!({"paths": [at("docs")]}).to_string();
        let (first, second) = tokio::join!(call(socket, "POST", dry, &[], &draft), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            call(socket, "POST", dry, &[], &draft).await
        });
        assert_eq!((second.0, parsed(&second.2)["error"].clone()), (409, json!("dry_run_busy")));
        assert_eq!(
            (
                first.0,
                parsed(&first.2)["truncated"].clone(),
                parsed(&first.2)["files"].clone()
            ),
            (200, json!(true), json!(2))
        );
    }

    #[tokio::test]
    async fn imports_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let location = dir.path().join("repos/disk");
        std::fs::create_dir_all(location.join("old")).unwrap();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        assert_eq!(status, 201);
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        // Made by restic alone, long before: two snapshots, one with a tag of the user's.
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let old = Target {
            url: location.join("old").to_string_lossy().into_owned(),
            password: "old-secret".into(),
            ..Target::default()
        };
        for args in [
            vec!["init"],
            vec!["backup", "--host=nas", "--", &data],
            vec!["backup", "--host=nas", "--tag=mine", "--", &data],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_string).collect();
            let made = core
                .parts
                .restic
                .run(&old, &args, None, None, None, false, &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(made.exit_code, 0, "{args:?}");
        }
        let probe = format!("/api/v1/storages/{storage}/repository");
        let ask = |path: &str, password: &str| json!({"path": path, "password": password}).to_string();
        // Only an admin; a path and a password; the right password; a repository there.
        for roles in ["viewer", "operator", "restorer"] {
            assert_eq!(
                call(socket, "POST", &probe, &[(HEADER_ROLES, roles)], &ask("old", "old-secret"))
                    .await
                    .0,
                403
            );
        }
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("", "old-secret")).await;
        assert_eq!((status, parsed(&body)["problems"][0]["field"].clone()), (400, json!("path")));
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "")).await;
        assert_eq!(
            (status, parsed(&body)["problems"][0]["code"].clone()),
            (400, json!("required"))
        );
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "wrong")).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("repo_wrong_password")));
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("nothing", "old-secret")).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("repo_missing")));
        assert_eq!(
            call(socket, "POST", "/api/v1/storages/zzzz9999/repository", &[], &ask("old", "x"))
                .await
                .0,
            404
        );
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "old-secret")).await;
        let found = parsed(&body);
        assert_eq!(status, 200, "{found}");
        assert_eq!(
            (found["snapshots"].clone(), found["hosts"].clone(), found["paths"].clone()),
            (json!(2), json!(["nas"]), json!([data]))
        );
        assert_eq!((found["plans"].clone(), found["config"].clone()), (json!(0), json!(false)));
        assert!(found["first"].as_str().unwrap() < found["last"].as_str().unwrap(), "{found}");
        // Imported: a plan with that password as its own key; the repository is not made anew.
        let plan = json!({"name": "Old", "storage": storage, "path": "old", "own_key": true, "password": "old-secret", "paths": [data], "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}});
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
        let saved = parsed(&body);
        assert_eq!(status, 201, "{saved}");
        let id = saved["plan"]["id"].as_str().unwrap().to_string();
        assert_eq!(saved["tested"][&id]["state"], "ok", "{saved}");
        assert!(
            !core
                .parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.text.contains("Repository Old created"))
        );
        let snapshots = format!("/api/v1/repos/{id}/snapshots");
        let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
        assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
        assert!(listed.as_array().unwrap().iter().all(|s| s["plan"].is_null()), "{listed}");
        // The folder is a plan's now: not imported a second time.
        let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "old-secret")).await;
        assert_eq!(
            (status, parsed(&body)["problems"][0]["code"].clone()),
            (409, json!("repo_path_taken"))
        );
        // Its backups keep one; the two that were there are left alone.
        for _ in 0..2 {
            assert_eq!(call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await.0, 202);
            idle(&core).await;
        }
        let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
        assert_eq!(
            listed.as_array().unwrap().iter().filter(|s| s["plan"].is_null()).count(),
            2,
            "{listed}"
        );
        assert_eq!(
            listed.as_array().unwrap().iter().filter(|s| s["plan"] == id.as_str()).count(),
            1,
            "{listed}"
        );
        // Adopted (the password again, an admin): the plan's, with the user's tag kept.
        let adopt = format!("/api/v1/repos/{id}/snapshots/adopt");
        let (status, _, body) = call(socket, "POST", &adopt, &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
        let operator = [(HEADER_ROLES, "operator"), (HEADER_REAUTH, "1")];
        assert_eq!(call(socket, "POST", &adopt, &operator, "").await.0, 403);
        let admin = [(HEADER_REAUTH, "1"), (HEADER_USER, "anna")];
        assert_eq!(call(socket, "POST", &adopt, &admin, "").await.0, 202);
        idle(&core).await;
        assert!(
            core.parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.source == SOURCE_AUDIT && l.text.contains("made the plan's by \"anna\""))
        );
        let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
        assert_eq!(listed.as_array().unwrap().len(), 3, "{listed}");
        assert!(
            listed.as_array().unwrap().iter().all(|s| s["plan"] == id.as_str()),
            "{listed}"
        );
        assert!(
            listed.as_array().unwrap().iter().any(|s| s["tags"] == json!(["mine"])),
            "{listed}"
        );
        assert_eq!(
            call(socket, "POST", "/api/v1/repos/zzzz9999/snapshots/adopt", &admin, "")
                .await
                .0,
            404
        );
    }

    #[tokio::test]
    async fn a_broken_state_is_neither_copied_nor_exported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let reauth = [(HEADER_REAUTH, "1")];
        let export = json!({"passphrase": "a-long-passphrase-123"}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_broken")));
        let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_broken")));
        core.stop.cancel();
    }

    #[tokio::test]
    async fn state_exported_imported_copied_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let reauth = [(HEADER_REAUTH, "1")];
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let plan = |name: &str| json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
        assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan("first")).await.0, 201);
        idle(&core).await;
        // The export needs the password again, and a passphrase as long as a key.
        let export = |passphrase: &str, copy: Option<&str>| json!({"passphrase": passphrase, "copy": copy}).to_string();
        let long = "a long passphrase";
        assert_eq!(
            call(socket, "POST", "/api/v1/state/export", &[], &export(long, None)).await.0,
            403
        );
        let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export("short", None)).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("passphrase_too_short")));
        assert_eq!(
            call(socket, "POST", "/api/v1/state/export", &reauth, &export("", None))
                .await
                .0,
            400
        );
        assert_eq!(call(socket, "POST", "/api/v1/state/export", &reauth, "{").await.0, 400);
        let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export(long, None)).await;
        assert_eq!(status, 200);
        let sealed = parsed(&body);
        assert_eq!(sealed["format"], "quickrest-state-sealed");
        assert!(!String::from_utf8_lossy(&body).contains("global-key-123"));
        // A copy now, then a second plan.
        let (status, _, body) = call(socket, "GET", "/api/v1/state/copies", &[], "").await;
        assert_eq!((status, parsed(&body)["copies"].clone()), (200, json!([])));
        // Not while the state is being replaced.
        let hold = core.parts.engine.hold().await.unwrap();
        let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("state_changing")));
        drop(hold);
        let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
        assert_eq!(status, 201);
        let manual = parsed(&body)["name"].as_str().unwrap().to_string();
        assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan("second")).await.0, 201);
        idle(&core).await;
        assert_eq!(core.parts.store.config().plans.len(), 2);
        // The import needs the password again, the file and its passphrase.
        let import = |file: &Value, passphrase: &str| json!({"file": file, "passphrase": passphrase}).to_string();
        assert_eq!(
            call(socket, "POST", STATE_IMPORT_PATH, &[], &import(&sealed, long)).await.0,
            403
        );
        let cases = [
            (import(&json!("text"), long), 400, "state_invalid"),
            (import(&sealed, ""), 400, "passphrase_required"),
            (import(&sealed, "another passphrase"), 409, "passphrase_wrong"),
            (import(&json!({"format": "x"}), long), 409, "state_invalid"),
            ("[".to_string(), 400, "invalid_json"),
        ];
        for (body, status, code) in cases {
            let (got, _, answer) = call(socket, "POST", STATE_IMPORT_PATH, &reauth, &body).await;
            assert_eq!((got, parsed(&answer)["error"].clone()), (status, json!(code)), "{body}");
        }
        let (status, _, body) = call(socket, "POST", STATE_IMPORT_PATH, &reauth, &import(&sealed, long)).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let summary = parsed(&body);
        assert_eq!(summary["plans"], 1);
        let before = summary["before"].as_str().unwrap().to_string();
        assert_eq!(core.parts.store.config().plans.len(), 1);
        assert_eq!(core.parts.store.vault().global_password(), "global-key-123");
        let (_, _, body) = call(socket, "GET", "/api/v1/state/copies", &[], "").await;
        let list = parsed(&body)["copies"].clone();
        assert_eq!(list.as_array().unwrap().len(), 2);
        assert_eq!(list[0]["reason"], "before-import");
        assert_eq!(list[0]["plans"], 2);
        // The copy made before the import brings the second plan back, with its history.
        let restore = |name: &str| format!("/api/v1/state/copies/{name}/restore");
        let with_history = json!({"history": true}).to_string();
        assert_eq!(call(socket, "POST", &restore(&before), &[], "").await.0, 403);
        assert_eq!(
            call(socket, "POST", &restore("state-20200101T000000Z"), &reauth, "").await.0,
            404
        );
        assert_eq!(call(socket, "POST", &restore(&before), &reauth, "{").await.0, 400);
        let (status, _, body) = call(socket, "POST", &restore(&before), &reauth, &with_history).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(core.parts.store.config().plans.len(), 2);
        // A history that does not open stops the restore before anything changes.
        let copies = core.parts.store.copies();
        std::fs::write(copies.history_path(&manual).unwrap(), "not a database").unwrap();
        let (status, _, body) = call(socket, "POST", &restore(&manual), &reauth, &with_history).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("copy_history_invalid")));
        assert_eq!(core.parts.store.config().plans.len(), 2);
        // Without its history, a copy cannot bring one back; without asking, it does not need one.
        std::fs::remove_file(copies.history_path(&manual).unwrap()).unwrap();
        let (status, _, body) = call(socket, "POST", &restore(&manual), &reauth, &with_history).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("copy_has_no_history")));
        assert_eq!(call(socket, "POST", &restore(&manual), &reauth, "").await.0, 200);
        assert_eq!(core.parts.store.config().plans.len(), 1);
        // A copy can be taken away sealed, and removed.
        let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export(long, Some(&manual))).await;
        assert_eq!(status, 200);
        let opened = recovery::unseal_as(&STATE_SEAL, &body, long).unwrap();
        assert_eq!(opened["reason"], "manual");
        let missing = export(long, Some("state-20200101T000000Z"));
        assert_eq!(call(socket, "POST", "/api/v1/state/export", &reauth, &missing).await.0, 404);
        let gone = format!("/api/v1/state/copies/{manual}");
        assert_eq!(call(socket, "DELETE", &gone, &[], "").await.0, 403);
        assert_eq!(call(socket, "DELETE", &gone, &reauth, "").await.0, 204);
        assert_eq!(call(socket, "DELETE", &gone, &reauth, "").await.0, 404);
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        for line in [
            "State exported",
            "State copied",
            "State imported",
            "State brought back",
            "State copy removed",
        ] {
            assert!(audit.iter().any(|l| l.contains(line)), "{line}");
        }
        core.stop.cancel();
    }

    #[tokio::test]
    async fn configuration_saved_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let reauth = [(HEADER_REAUTH, "1")];
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let document = json!({"name": "Saved", "storage": storage, "path": "s", "paths": [data]}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        idle(&core).await;
        // PROTECT_SNAPSHOTS: the console changes nothing, even with the password.
        let tag = json!({"args": ["tag", "--add", "x", "latest"]}).to_string();
        let write = format!("/api/v1/plans/{plan}/command/write");
        let (status, _, body) = call(socket, "POST", &write, &[(HEADER_REAUTH, "1")], &tag).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("snapshots_protected")));
        // A backup saves the configuration; a second one, unchanged, does not again.
        for _ in 0..2 {
            call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
            idle(&core).await;
        }
        let repo = core.parts.store.config().repo(&plan).unwrap().clone();
        let target = core.parts.store.target(&repo, None).unwrap();
        let cancel = CancellationToken::new();
        let all = core.parts.restic.json(&target, &["snapshots"], &cancel).await.unwrap();
        let saved: Vec<&Value> = all
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["tags"].as_array().unwrap().contains(&json!(CONFIG_TAG)))
            .collect();
        assert_eq!(saved.len(), 1);
        // A restore test of the plan's newest snapshot shows in the status.
        let (status, _, _) = call(socket, "POST", &format!("/api/v1/repos/{plan}/verify"), &[], "").await;
        assert_eq!(status, 202);
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
        assert_eq!(parsed(&body)["plans"][0]["verified"]["files"], 1);
        // The page sees only the plan's snapshots.
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{plan}/snapshots"), &[], "").await;
        assert_eq!(parsed(&body).as_array().unwrap().len(), 2);
        // Not on an install with plans.
        let restore = |storage: &str, path: &str, key: &str| json!({"storage": storage, "path": path, "key": key}).to_string();
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/recovery/restore",
            &reauth,
            &restore(&storage, "s", "global-key-123"),
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_not_empty")));
        assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 200);
        // Without the password again, or with wrong values: refused.
        assert_eq!(
            call(socket, "POST", "/api/v1/recovery/restore", &[], &restore(&storage, "s", "k"))
                .await
                .0,
            403
        );
        for (body, code) in [
            (restore(&storage, "s", ""), "key_required"),
            (restore("zzzz9999", "s", "k"), "storage_unknown"),
            (restore(&storage, "../x", "k"), "repo_path_invalid"),
            (
                json!({"storage": storage, "path": "s", "key": "k", "keys": 1}).to_string(),
                "keys_invalid",
            ),
        ] {
            let (_, _, answer) = call(socket, "POST", "/api/v1/recovery/restore", &reauth, &body).await;
            assert_eq!(parsed(&answer)["error"], code, "{body}");
        }
        let (status, _, _) = call(
            socket,
            "POST",
            "/api/v1/recovery/restore",
            &reauth,
            &restore(&storage, "s", "wrong-key-0000"),
        )
        .await;
        assert_eq!(status, 502);
        std::fs::create_dir_all(dir.path().join("repos/disk/empty")).unwrap();
        let empty = core
            .parts
            .restic
            .run(
                &Target {
                    url: format!("{location}/empty"),
                    password: "global-key-123".into(),
                    ..target.clone()
                },
                &["init".into()],
                None,
                None,
                None,
                false,
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(empty.exit_code, EXIT_OK);
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/recovery/restore",
            &reauth,
            &restore(&storage, "empty", "global-key-123"),
        )
        .await;
        assert_eq!(
            (status, parsed(&body)["error"].clone()),
            (404, json!("config_backup_missing"))
        );
        // Restored: the plan is back, with its ID.
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/recovery/restore",
            &reauth,
            &restore(&storage, "s", "global-key-123"),
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(parsed(&body)["plans"], 1);
        assert_eq!(parsed(&body)["own_keys_missing"], json!([]));
        assert_eq!(core.parts.store.config().plan(&plan).unwrap().name, "Saved");
        assert_eq!(core.parts.store.vault().global_password(), "global-key-123");
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(audit.iter().any(|l| l.contains("Configuration restored from Disk (s)")));
        core.stop.cancel();
    }

    #[tokio::test]
    async fn storage_certificates() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let (cert, key) = crate::certs::tests::self_signed("localhost");
        let address = crate::certs::tests::server(cert, key).await;
        // The certificate the server shows, to compare before trusting it.
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/certificates",
            &[],
            &json!({"address": address}).to_string(),
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let shown = parsed(&body);
        let pem = shown["pem"].as_str().unwrap().to_string();
        assert_eq!(shown["certs"][0]["subject"], "Test server");
        assert_eq!(shown["certs"][0]["sha256"].as_str().unwrap().len(), 95);
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/certificates",
            &[],
            &json!({"pem": format!("x\n{pem}")}).to_string(),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(parsed(&body)["pem"], pem.as_str());
        let (status, _, body) = call(socket, "POST", "/api/v1/certificates", &[], "{\"pem\": \"x\"}").await;
        assert_eq!((status, parsed(&body)["error"].as_str()), (400, Some("cert_invalid")));
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/certificates",
            &[],
            "{\"address\": \"http://localhost:1/\"}",
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].as_str()), (502, Some("cert_needs_https")));
        assert_eq!(call(socket, "POST", "/api/v1/certificates", &[], "{}").await.0, 400);
        assert_eq!(call(socket, "POST", "/api/v1/certificates", &[], "[").await.0, 400);

        // Without it the server is not trusted; with it, it is, and its file is written.
        let document = json!({"name": "Nas", "kind": "rest", "location": address});
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
        assert_eq!(parsed(&body)["code"], "cert_untrusted", "{}", String::from_utf8_lossy(&body));
        let mut document = document;
        document["ca_cert"] = json!(pem);
        let (status, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string()).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
        assert_eq!(parsed(&body)["state"], "ok", "{}", String::from_utf8_lossy(&body));
        let file = crate::certs::file_of(&core.parts.store.dir(), &id);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), pem);
        let (_, _, body) = call(socket, "GET", "/api/v1/config", &[], "").await;
        let config = parsed(&body);
        let saved = config["storages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id.as_str())
            .unwrap()
            .clone();
        assert_eq!(saved["ca_certs"][0]["subject"], "Test server");
        assert!(saved["ca_certs"][0]["self_signed"].as_bool().unwrap());
        // Taken away: so is its file.
        document["ca_cert"] = json!("");
        assert_eq!(
            call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string())
                .await
                .0,
            200
        );
        assert!(!file.exists());
    }

    /// The compliance report, over the days asked for.
    #[tokio::test]
    async fn compliance_report() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let (status, _, body) = call(&core.socket, "GET", "/api/v1/report?days=90", &[], "").await;
        assert_eq!(status, 200);
        assert_eq!(parsed(&body)["days"], 90);
        for days in ["0", "366", "x"] {
            let (status, _, body) = call(&core.socket, "GET", &format!("/api/v1/report?days={days}"), &[], "").await;
            assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("days_invalid")));
        }
        assert_eq!(
            parsed(&call(&core.socket, "GET", "/api/v1/report", &[], "").await.2)["days"],
            30
        );
        core.stop.cancel();
    }

    /// A REST server's test says whether it refuses deletions as its storage says.
    #[tokio::test]
    async fn storage_append_only() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let test = |address: String, append_only: bool| async move {
            let document = json!({"name": "Nas", "kind": "rest", "location": address, "append_only": append_only});
            let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
            assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
            let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
            let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
            let answer = parsed(&body);
            (
                answer["state"].as_str().unwrap_or_default().to_string(),
                answer["code"].as_str().unwrap_or_default().to_string(),
            )
        };
        let (refuses, _) = crate::appendonly::tests::server(403).await;
        let (deletes, _) = crate::appendonly::tests::server(404).await;
        let (odd, _) = crate::appendonly::tests::server(500).await;
        assert_eq!(test(refuses.clone(), true).await.0, "ok");
        assert_eq!(test(deletes.clone(), false).await.0, "ok");
        assert_eq!(test(refuses, false).await.1, "append_only_unmarked");
        assert_eq!(test(deletes, true).await.1, "append_only_refuted");
        assert_eq!(test(odd.clone(), true).await.1, "append_only_unknown");
        assert_eq!(test(odd, false).await.0, "ok");
        core.stop.cancel();
    }

    #[tokio::test]
    async fn keys_remotes_and_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        let socket = &core.socket;
        let reauth = [(HEADER_REAUTH, "1")];
        let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
        std::fs::create_dir_all(&location).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let document = json!({"name": "K", "storage": storage, "path": "k", "paths": [data]}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        // A generated repository key is shown once.
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/key"), &reauth, "{}").await;
        assert_eq!(status, 200);
        let key = parsed(&body)["key"].as_str().unwrap().to_string();
        let (_, _, body) = call(
            socket,
            "POST",
            "/api/v1/key/reveal",
            &reauth,
            &json!({"repo": id}).to_string(),
        )
        .await;
        assert_eq!(parsed(&body)["key"], key);
        assert_eq!(
            call(socket, "POST", "/api/v1/key/reveal", &reauth, "{\"repo\": \"zzzz9999\"}")
                .await
                .0,
            404
        );
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/key"),
                &reauth,
                "{\"use_global\": 1}"
            )
            .await
            .0,
            400
        );
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/repos/{id}/key"), &reauth, "{\"new\": 1}")
                .await
                .0,
            400
        );
        assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/key", &reauth, "{}").await.0, 404);
        assert_eq!(
            call(
                socket,
                "POST",
                &format!("/api/v1/repos/{id}/key"),
                &reauth,
                "{\"new\": \"short\"}"
            )
            .await
            .0,
            400
        );
        // The global key: the repository has its own, so none moves.
        let generate = json!({"confirm": keys::CHANGE_PHRASE}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/key", &reauth, &generate).await;
        let body = parsed(&body);
        assert_eq!(body["repos"], json!([]));
        assert_eq!(body["key"].as_str().unwrap().len(), keys::GENERATED_LENGTH);
        assert_eq!(call(socket, "POST", "/api/v1/key", &reauth, "{\"new\": 5}").await.0, 400);
        // Once set, changing it needs the phrase typed.
        let (status, _, body) = call(socket, "POST", "/api/v1/key", &reauth, "{\"new\": \"a-given-key-12\"}").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("confirm_phrase")));
        let change = json!({"new": "a-given-key-12", "confirm": keys::CHANGE_PHRASE}).to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/key", &reauth, &change).await;
        assert!(parsed(&body).get("key").is_none());
        // Protected snapshots: not even with the password.
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/snapshots/forget"), &reauth, "{}").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("snapshots_protected")));
        // An rclone storage: tested through its remote, named by the storage id.
        let document =
            json!({"name": "Box", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "example.com", "user": "u"}});
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let body = parsed(&body);
        let remote = body["storage"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["tested"]["state"], "ok", "{body}");
        assert_eq!(
            parsed(
                &call(socket, "POST", &format!("/api/v1/storages/{remote}/test"), &[], "")
                    .await
                    .2
            )["state"],
            "ok"
        );
        let listing = parsed(
            &call(socket, "GET", &format!("/api/v1/storages/{remote}/folders"), &[], "")
                .await
                .2,
        );
        assert_eq!(
            (listing["folders"].clone(), listing["repo"].clone()),
            (json!([]), json!(false))
        );
        // Jottacloud: the login token is exchanged, never kept; a refused one saves nothing.
        let jotta = |token: &str| {
            json!({"name": "Jotta", "kind": "rclone", "rclone_type": "jottacloud", "options": {"hard_delete": "true"},
                "secrets": {"login_token": token}})
            .to_string()
        };
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &jotta("bad-token")).await;
        let body = parsed(&body);
        assert_eq!((status, body["error"].clone()), (400, json!("login_failed")), "{body}");
        assert_eq!(body["problems"][0]["field"], "secrets.login_token");
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &jotta("Zm9vYmFy")).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let body = parsed(&body);
        let jotta_id = body["storage"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["storage"]["options"]["client_id"], "jottacli");
        let names = body["storage"]["secret_names"].clone();
        assert!(
            names.as_array().unwrap().contains(&json!("token")) && !names.to_string().contains("login"),
            "{names}"
        );
        let conf = std::fs::read_to_string(&core.parts.store.rclone.conf).unwrap();
        assert!(
            conf.contains("at-Zm9vYmFy") && conf.contains("configVersion = 1") && !conf.contains("login_token"),
            "{conf}"
        );
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{jotta_id}"), &[], "")
                .await
                .0,
            200
        );
        let document = json!({"name": "Box", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "bad.example.com", "user": "u"}});
        let (_, _, body) = call(
            socket,
            "PUT",
            &format!("/api/v1/storages/{remote}"),
            &[],
            &document.to_string(),
        )
        .await;
        assert_eq!(parsed(&body)["tested"]["state"], "failed");
        let (status, _, body) = call(socket, "GET", &format!("/api/v1/storages/{remote}/folders"), &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("rclone_failed")));
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{remote}"), &[], "").await.0,
            200
        );
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/storages/{remote}"), &[], "").await.0,
            404
        );
        // Settings, notifications, cron, browse, logs, config.
        assert_eq!(
            call(socket, "PUT", "/api/v1/settings", &[], "{\"max_concurrent\": 2}")
                .await
                .0,
            200
        );
        assert_eq!(
            call(socket, "PUT", "/api/v1/settings", &[], "{\"max_concurrent\": 0}")
                .await
                .0,
            400
        );
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], "x").await.0, 400);
        let (status, _, body) = call(socket, "POST", "/api/v1/notify/test", &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("notify_unset")));
        assert_eq!(
            parsed(&call(socket, "GET", "/api/v1/cron?expr=0+3+*+*+*", &[], "").await.2)["runs"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        assert_eq!(call(socket, "GET", "/api/v1/cron?expr=x", &[], "").await.0, 400);
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/browse?path={data}"), &[], "").await.0,
            200
        );
        assert_eq!(call(socket, "GET", "/api/v1/browse?path=/etc", &[], "").await.0, 400);
        assert!(
            !parsed(&call(socket, "GET", "/api/v1/logs?since=0", &[], "").await.2)
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(call(socket, "GET", "/api/v1/logs?since=x", &[], "").await.0, 400);
        let config = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
        assert_eq!(config["protect"], true);
        assert_eq!(config["host"], "testhost");
        assert!(config["roots"]["backup"].is_array());
        assert!(config["snapshots_possible"].is_boolean());
        assert!(config["snapshots_problem"].is_string());
        assert!(config["podman_problem"].is_string());
        assert!(config["staging"]["path"].as_str().unwrap().ends_with("/staging"));
        assert!(config["staging"]["free"].as_u64().is_some());
        core.stop.cancel();
    }

    /// The file of the configuration as code is applied through the page's saves, again to
    /// no change; what it names is refused from the page; a problem applies nothing;
    /// exclusive mode removes what it does not name.
    #[tokio::test]
    async fn configuration_as_code() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("quickrest.yaml");
        let ntfy = dir.path().join("ntfy");
        std::fs::write(&ntfy, "https://ntfy.example/backups\n").unwrap();
        let disk = dir.path().join("repos/disk");
        std::fs::create_dir_all(&disk).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let write = |schedule: &str, extra: &str| {
            std::fs::write(
                &file,
                format!(
                    "version: 1\n{extra}settings:\n  instance_name: Office\n  notify_url: {{file: {}}}\nstorages:\n  - name: Disk\n    kind: local\n    location: {}\nplans:\n  - name: Docs\n    storage: Disk\n    path: docs\n    paths: [{data}]\n    schedule: \"{schedule}\"\n    retention: {{keep_daily: 3}}\n",
                    ntfy.display(),
                    disk.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write("0 3 * * *", "");
        let core = start_with(dir.path(), None, false, Some(file.clone())).await;
        let declared = Arc::clone(&core.parts.declared);
        declared.run(&core.parts, "test").await;
        assert_eq!(declared.status()["state"], "applied", "{}", declared.status());
        let config = core.parts.store.config();
        let storage = config.storages.iter().find(|s| s.name == "Disk").unwrap().clone();
        let plan = config.plans.iter().find(|p| p.name == "Docs").unwrap().clone();
        assert_eq!((plan.storage.as_str(), plan.retention.keep_daily), (storage.id.as_str(), 3));
        assert_eq!(config.settings.instance_name, "Office");
        assert_eq!(core.parts.store.vault().notify_url(), "https://ntfy.example/backups");
        assert!(
            core.parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.text.contains("Configuration as code applied"))
        );

        // Again: nothing changes.
        declared.run(&core.parts, "test").await;
        assert_eq!(declared.status()["state"], "unchanged");

        // The page may not change what the file names.
        let (status, _, body) = call(
            &core.socket,
            "PUT",
            &format!("/api/v1/plans/{}", plan.id),
            &[],
            &json!({"name": "Docs", "storage": storage.id, "path": "docs", "paths": [data]}).to_string(),
        )
        .await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("managed_by_file")));
        assert_eq!(
            call(&core.socket, "DELETE", &format!("/api/v1/storages/{}", storage.id), &[], "")
                .await
                .0,
            409
        );
        assert_eq!(
            call(
                &core.socket,
                "PUT",
                "/api/v1/settings",
                &[],
                &json!({"instance_name": "Home"}).to_string()
            )
            .await
            .0,
            409
        );
        assert_eq!(
            call(
                &core.socket,
                "PUT",
                "/api/v1/settings",
                &[],
                &json!({"instance_name": "Office", "ui_mode": "advanced"}).to_string()
            )
            .await
            .0,
            200
        );
        let (status, _, body) = call(&core.socket, "GET", "/api/v1/declared/export", &[], "").await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&body).contains("name: Docs"));

        // A change of the file changes the plan, its ID kept.
        write("0 2 * * *", "");
        declared.run(&core.parts, "reload").await;
        assert_eq!(declared.status()["state"], "applied");
        let changed = core.parts.store.config().plan(&plan.id).unwrap().clone();
        assert_eq!(changed.schedule, "0 2 * * *");

        // A problem: nothing is applied.
        write("0 1 * * *", "colour: blue\n");
        declared.run(&core.parts, "reload").await;
        assert_eq!(declared.status()["state"], "refused");
        assert_eq!(core.parts.store.config().plan(&plan.id).unwrap().schedule, "0 2 * * *");
        // A file that does not read keeps what it named its own.
        std::fs::write(&file, "plans: [\n").unwrap();
        declared.run(&core.parts, "reload").await;
        assert_eq!(declared.status()["state"], "refused");
        assert!(
            declared.names("plans", "Docs") && declared.names("storages", "Disk"),
            "{}",
            declared.status()
        );

        // Exclusive: a plan made in the page goes, its backups stay.
        let other =
            crate::store::tests::plan_on(&core.parts.store, dir.path(), &storage.id, "other", json!({"name": "Other"})).await;
        write("0 2 * * *", "mode: exclusive\n");
        declared.run(&core.parts, "reload").await;
        assert_eq!(declared.status()["state"], "applied", "{}", declared.status());
        assert!(core.parts.store.config().plan(&other.id).is_none());
        assert!(core.parts.store.config().plan(&plan.id).is_some());

        // A file others may write is refused.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        declared.run(&core.parts, "reload").await;
        assert!(
            declared.status()["problems"][0]
                .as_str()
                .unwrap()
                .contains("written by others")
        );
        core.stop.cancel();
    }

    /// A storage on a disk plugged in when needed: away, its runs are refused, its plan's
    /// repository waits to be made and a copy to it waits; plugged in, the repository is made
    /// and the plans that write to it back up.
    #[tokio::test]
    async fn disk_plugged_in_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        let paths = crate::disks::tests::paths_in(dir.path());
        let location = dir.path().join("repos/usb");
        std::fs::create_dir_all(&location).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
        let document =
            json!({"name": "Usb", "kind": "local", "location": location.to_string_lossy(), "disk_uuid": "2f6c1b2e-9a7d"})
                .to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let body = parsed(&body);
        assert_eq!(body["tested"]["waiting"], "disk_absent");
        let usb = body["storage"]["id"].as_str().unwrap().to_string();
        assert_eq!(body["storage"]["on_plug"], true);
        let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "Here").await;
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let plan_on = |name: &str, storage: &str, replicas: Value| {
            json!({"name": name, "storage": storage, "path": name.to_lowercase(), "paths": [data], "replicas": replicas})
                .to_string()
        };
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan_on("Docs", &usb, json!([]))).await;
        assert_eq!(status, 201);
        let docs = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        assert_eq!(parsed(&body)["tested"][&docs]["waiting"], "disk_absent");
        let (status, _, body) = call(
            socket,
            "POST",
            "/api/v1/plans",
            &[],
            &plan_on("Mail", &disk, json!([{"storage": usb, "path": "mail"}])),
        )
        .await;
        assert_eq!(status, 201);
        let mail = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        // Away: a run is refused, a backup copies nowhere and says so, the disks are listed.
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{docs}/run"), &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_absent")));
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{mail}/run"), &[], "").await;
        assert_eq!(status, 202);
        let op = parsed(&body)["id"].as_i64().unwrap();
        idle(&core).await;
        let op = parsed(&call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await.2);
        assert_eq!(op["status"], SUCCESS, "{op}");
        assert_eq!(op["summary"]["replicas"][0]["waiting"], "disk_absent");
        let listed = parsed(&call(socket, "GET", "/api/v1/disks", &[], "").await.2);
        assert_eq!(listed["disks"], Value::Null);
        for uri in [
            format!("/api/v1/repos/{docs}/snapshots"),
            format!("/api/v1/storages/{usb}/folders"),
        ] {
            let (status, _, body) = call(socket, "GET", &uri, &[], "").await;
            assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_absent")), "{uri}");
        }
        // Plugged in: listed with its storage, its plan's repository made, both plans backed up.
        crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
        let listed = parsed(&call(socket, "GET", "/api/v1/disks", &[], "").await.2);
        assert_eq!(
            (listed["disks"][0]["uuid"].clone(), listed["disks"][0]["storage"].clone()),
            (json!("2f6c1b2e-9a7d"), json!(usb))
        );
        // Plugged in but not mounted at its folder: nothing is tested, created or written there.
        let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{usb}/test"), &[], "").await;
        assert_eq!(parsed(&body)["code"], "disk_not_mounted", "{}", parsed(&body));
        let (_, _, body) = call(
            socket,
            "POST",
            &format!("/api/v1/repos/{docs}/test"),
            &[],
            "{\"create\": true}",
        )
        .await;
        assert_eq!(parsed(&body)["code"], "disk_not_mounted");
        assert!(!location.join("docs/config").exists());
        let (status, _, body) = call(socket, "GET", &format!("/api/v1/storages/{usb}/folders"), &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_not_mounted")));
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{docs}/run"), &[], "").await;
        assert_eq!(status, 202);
        let op = parsed(&body)["id"].as_i64().unwrap();
        idle(&core).await;
        let op = parsed(&call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await.2);
        assert_eq!(op["error_code"], "disk_not_mounted", "{op}");
        // Mounted.
        std::fs::write(
            &paths.mountinfo,
            format!("81 1 8:17 / {} rw - ext4 /dev/sdb1 rw\n", location.to_string_lossy()),
        )
        .unwrap();
        let storage = core.parts.store.config().storage(&usb).unwrap().clone();
        Arc::clone(&core.parts.disks).plug(&core.parts, &storage).await;
        assert_eq!(core.parts.store.tested("repo", &docs)["state"], "ok");
        idle(&core).await;
        let ops = parsed(&call(socket, "GET", "/api/v1/operations?limit=10", &[], "").await.2);
        let plugged: Vec<(Value, Value)> = ops
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["trigger"] == "plug")
            .map(|o| (o["plan"].clone(), o["status"].clone()))
            .collect();
        assert_eq!(plugged.len(), 2, "{ops}");
        assert!(plugged.iter().all(|(_, status)| status == SUCCESS), "{ops}");
        // The end of the plug: flushed, not mounted (so it can be unplugged), in the status.
        std::fs::write(&paths.mountinfo, "").unwrap();
        // Up to 30 s: the flush (syncfs) waits for the whole filesystem, slow on a busy runner.
        for _ in 0..1500 {
            if !core.parts.disks.status(&core.parts.store.config())[&usb]["last"].is_null() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
        assert_eq!(status["disks"][&usb]["last"]["ok"], 2, "{}", status["disks"]);
        assert_eq!(status["disks"][&usb]["last"]["unmounted"], true);
        assert!(
            core.parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.text.contains("Usb: 2 backups done, 0 failed; it can be unplugged"))
        );
    }

    /// Roles: a viewer reads and changes nothing, an operator runs, a restorer browses, and a
    /// token kept to one plan reaches that plan's paths and operations only.
    #[tokio::test]
    async fn roles_and_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, false).await;
        let socket = &core.socket;
        crate::store::tests::local_storage(&core.parts.store, dir.path(), "Here").await;
        let storage = core.parts.store.config().storages[0].id.clone();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let plan = |name: &str| json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan("One")).await;
        assert_eq!(status, 201);
        let one = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
        let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan("Two")).await;
        let two = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();

        let viewer = [(HEADER_ROLES, "viewer")];
        assert_eq!(call(socket, "GET", "/api/v1/status", &viewer, "").await.0, 200);
        assert_eq!(call(socket, "GET", "/api/v1/config", &viewer, "").await.0, 200);
        let (status, _, body) = call(socket, "PUT", "/api/v1/settings", &viewer, "{}").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("role_forbidden")));
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &viewer, "").await.0,
            403
        );
        assert_eq!(call(socket, "GET", "/api/v1/browse?path=/", &viewer, "").await.0, 403);
        assert_eq!(
            call(
                socket,
                "GET",
                &format!("/api/v1/repos/{one}/ls?snapshot=abcdef12&path=/"),
                &viewer,
                ""
            )
            .await
            .0,
            403
        );
        // A header naming no role gives none.
        assert_eq!(
            call(socket, "GET", "/api/v1/status", &[(HEADER_ROLES, "root")], "").await.0,
            403
        );

        let operator = [(HEADER_ROLES, "operator")];
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &operator, "").await;
        assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
        let op = parsed(&body)["id"].as_i64().unwrap();
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/plans/{one}/command"), &operator, "{}")
                .await
                .0,
            403
        );
        assert_eq!(
            call(socket, "DELETE", &format!("/api/v1/plans/{two}"), &operator, "").await.0,
            403
        );
        let restorer = [(HEADER_ROLES, "viewer,restorer")];
        assert_ne!(
            call(
                socket,
                "GET",
                &format!("/api/v1/repos/{one}/ls?snapshot=abcdef12&path=/"),
                &restorer,
                ""
            )
            .await
            .0,
            403
        );
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &restorer, "")
                .await
                .0,
            403
        );

        // A token kept to plan one.
        let token = [(HEADER_ROLES, "operator"), (HEADER_PLANS, one.as_str())];
        assert_eq!(call(socket, "GET", "/api/v1/status", &token, "").await.0, 403);
        assert_eq!(call(socket, "GET", "/api/v1/operations", &token, "").await.0, 403);
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{two}/run"), &token, "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("token_out_of_scope")));
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/repos/{two}/snapshots"), &token, "")
                .await
                .0,
            403
        );
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/repos/{one}/snapshots"), &token, "")
                .await
                .0,
            200
        );
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/operations/{op}"), &token, "").await.0,
            200
        );
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{two}/run"), &operator, "").await;
        assert_eq!(status, 202);
        let other = parsed(&body)["id"].as_i64().unwrap();
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/operations/{other}"), &token, "")
                .await
                .0,
            404
        );
        assert_eq!(
            call(socket, "POST", &format!("/api/v1/operations/{other}/cancel"), &token, "")
                .await
                .0,
            404
        );
        // Every change is audited with who sent it.
        let (status, ..) = call(
            socket,
            "POST",
            &format!("/api/v1/operations/{other}/cancel"),
            &[(HEADER_ROLES, "operator"), (HEADER_USER, "token:ci")],
            "",
        )
        .await;
        assert!(status == 200 || status == 404);
        assert!(
            core.parts
                .logs
                .since(0)
                .iter()
                .any(|l| l.source == SOURCE_AUDIT && l.text.contains("\"token:ci\""))
        );
    }
}
