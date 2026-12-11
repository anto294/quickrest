//! Constants shared by the modules of quickrest.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The words a true/false environment variable takes for true.
const TRUE_WORDS: [&str; 4] = ["1", "true", "yes", "on"];

/// The environment of a process, read once (the core's or the gateway's).
pub type Env = HashMap<String, String>;

// ---------------------------
//   env_flag
// ---------------------------
/// Read a true/false variable of env: missing or empty is default.
pub fn env_flag(env: &Env, name: &str, default: bool) -> bool {
    let value = env.get(name).map(|v| v.trim().to_lowercase()).unwrap_or_default();
    if value.is_empty() {
        return default;
    }
    TRUE_WORDS.contains(&value.as_str())
}

// ---------------------------
//   env_text
// ---------------------------
/// A variable of env, trimmed; empty when it is missing.
pub fn env_text<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map_or("", |v| v.trim())
}

// ---------------------------
//   VERSION
// ---------------------------
/// The version without a leading "v": APP_VERSION in the image, the crate version otherwise, "dev" for 0.0.0.
pub static VERSION: LazyLock<String> = LazyLock::new(|| {
    if let Ok(value) = std::env::var("APP_VERSION") {
        if !value.is_empty() {
            let bare = value
                .strip_prefix('v')
                .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
            return bare.unwrap_or(&value).to_string();
        }
    }
    match env!("CARGO_PKG_VERSION") {
        "0.0.0" => "dev".to_string(),
        version => version.to_string(),
    }
});

/// Where the configuration lives unless CONFIG_DIR says otherwise.
pub const DEFAULT_CONFIG_DIR: &str = "/config";
/// The configuration document (no secret).
pub const CONFIG_FILE: &str = "config.json";
/// The secrets: keys, backend variables, notification and health check addresses.
pub const SECRETS_FILE: &str = "secrets.json";
/// The history of the operations.
pub const HISTORY_DB: &str = "history.db";
/// restic's cache, unless CACHE_DIR says otherwise.
pub const CACHE_DIR: &str = "cache";
/// The home of restic, rclone and ssh (known_hosts, keys), unless RESTIC_HOME says otherwise.
pub const HOME_DIR: &str = "home";
/// The hook programs the administrator placed, unless HOOKS_DIR says otherwise.
pub const HOOKS_DIR: &str = "hooks";
/// rclone's configuration, written by quickrest from the remotes.
pub const RCLONE_CONFIG: &str = "rclone/rclone.conf";
/// Temporary files of the core (a new key on its way to restic).
pub const TMP_DIR: &str = "tmp";
/// The gateway's own folder in the configuration folder.
pub const WEB_DIR: &str = "web";

/// The port of the web UI unless WEBUI_PORT says otherwise.
pub const DEFAULT_PORT: u16 = 28470;
/// The restic program unless RESTIC_BIN says otherwise.
pub const RESTIC_BIN: &str = "restic";
/// The rclone program unless RCLONE_BIN says otherwise.
pub const RCLONE_BIN: &str = "rclone";

/// Names of the parts, as they appear in the logs and in the API.
pub const SOURCE_QUICKREST: &str = "quickrest";
/// The scheduler's lines.
pub const SOURCE_SCHEDULER: &str = "scheduler";
/// The lines of restic runs.
pub const SOURCE_RESTIC: &str = "restic";
/// The lines of rclone runs.
pub const SOURCE_RCLONE: &str = "rclone";
/// The lines of hook programs.
pub const SOURCE_HOOK: &str = "hook";
/// The lines of the notifications.
pub const SOURCE_ALERTS: &str = "alerts";
/// The gateway's own output.
pub const SOURCE_GATEWAY: &str = "gateway";
/// The audit log of every change.
pub const SOURCE_AUDIT: &str = "audit";

/// Lines of the log buffer kept for the Logs tab.
pub const LOG_BUFFER_LINES: usize = 2000;

/// A gateway that exits is started again after this many seconds, doubled after every quick exit up to the maximum.
pub const RESTART_DELAY_MIN: f64 = 5.0;
/// The longest wait before the gateway is started again.
pub const RESTART_DELAY_MAX: f64 = 60.0;
/// A gateway that ran this long starts again from the first delay.
pub const RESTART_RESET_AFTER: f64 = 60.0;
/// A program asked to stop gets this long before SIGKILL: restic removes its lock.
pub const STOP_TIMEOUT_S: u64 = 30;

/// The user the gateway runs as unless WEBUI_USER says otherwise.
pub const DEFAULT_WEB_USER: &str = "quickrest";
/// Where the gateway finds the core's socket.
pub const CORE_SOCKET_ENV: &str = "QR_CORE_SOCKET";
/// Where the gateway keeps its own files.
pub const WEB_DIR_ENV: &str = "QR_WEB_DIR";
/// Set by the gateway: the user of the session.
pub const HEADER_USER: &str = "x-quickrest-user";
/// Set by the gateway: the client address.
pub const HEADER_CLIENT: &str = "x-quickrest-client";
/// Set by the gateway on a request whose password (and code) it checked just now.
pub const HEADER_REAUTH: &str = "x-quickrest-reauth";
