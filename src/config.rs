//! The configuration: repositories, backup plans, rclone remotes and settings, and the only place their values are checked.
//!
//! Every value that reaches a restic command line, its environment or a path of the host goes
//! through here, and a problem is reported as {field, code, params}, translated as
//! error.<code> by the page. Nothing is fixed up silently.
//!
//! What the core may touch is set by the environment, never by the page (a gateway taken
//! over can send any configuration):
//!
//! - BACKUP_ROOTS: the folders a plan may back up;
//! - RESTORE_ROOTS: the folders a restore may write into (always a new subfolder, never
//!   over existing files);
//! - REPO_ROOTS: the folders a local repository may live in.
//!
//! Unset means none. Paths are compared once cleaned, and again, at run time, as real paths
//! (paths.rs), so a link cannot lead out of a root.
//!
//! Secrets (the global encryption key and the repositories' own, backend keys, the secret
//! options of rclone remotes, the notification address, the health check addresses) are not
//! part of this document: vault.rs keeps them, and the API takes them write-only.
//!
//! The encryption key: every repository uses the global key, unless own_key is set, and then
//! its own (vault).
//!
//! rclone remotes are configured here too (rclone.rs writes rclone.conf from them): a type of
//! RCLONE_TYPES and only the options it lists. Never an option that names a program or a file
//! of the host (sftp's ssh, *_command, service_account_file, key_file...), nor the local,
//! alias or union types: as root, any of those would run a program or read or write any file
//! for whoever controls the configuration.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::consts::Env;
use crate::{cron, notify, random, text};

/// The variables a repository may set for restic, rclone or ssh: the keys of the cloud
/// backends. Never one that names a file or a program restic would read or run
/// (AWS_SHARED_CREDENTIALS_FILE, GOOGLE_APPLICATION_CREDENTIALS, RESTIC_PASSWORD_COMMAND...).
pub const BACKEND_ENV: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_DEFAULT_REGION",
    "RESTIC_S3_STORAGE_CLASS",
    "B2_ACCOUNT_ID",
    "B2_ACCOUNT_KEY",
    "AZURE_ACCOUNT_NAME",
    "AZURE_ACCOUNT_KEY",
    "AZURE_ACCOUNT_SAS",
    "AZURE_ENDPOINT_SUFFIX",
    "GOOGLE_PROJECT_ID",
    "GOOGLE_ACCESS_TOKEN",
    "OS_AUTH_URL",
    "OS_REGION_NAME",
    "OS_USERNAME",
    "OS_USER_ID",
    "OS_PASSWORD",
    "OS_TENANT_ID",
    "OS_TENANT_NAME",
    "OS_USER_DOMAIN_NAME",
    "OS_USER_DOMAIN_ID",
    "OS_PROJECT_NAME",
    "OS_PROJECT_DOMAIN_NAME",
    "OS_PROJECT_DOMAIN_ID",
    "OS_TRUST_ID",
    "OS_APPLICATION_CREDENTIAL_ID",
    "OS_APPLICATION_CREDENTIAL_NAME",
    "OS_APPLICATION_CREDENTIAL_SECRET",
    "OS_STORAGE_URL",
    "OS_AUTH_TOKEN",
    "RESTIC_REST_USERNAME",
    "RESTIC_REST_PASSWORD",
];
/// restic's compression modes.
const COMPRESSION: &[&str] = &["auto", "off", "max"];
/// The notification formats.
pub const NOTIFY_FORMATS: &[&str] = &["ntfy", "gotify", "json", "discord", "slack"];
/// When to notify.
const NOTIFY_ON: &[&str] = &["failure", "always", "never"];
/// The languages of the notifications (those of the page).
// English only for now: the other translations come later.
pub const LANGUAGES: &[&str] = &["en"];
/// Heavy operations (backup, prune, check) at once, at most.
const MAX_CONCURRENT: i64 = 4;
/// The longest name.
const MAX_NAME: usize = 80;
/// Paths of a plan, at most.
const MAX_PATHS: usize = 100;
/// The longest path.
pub const MAX_PATH: usize = 4096;
/// Exclude patterns of a plan, at most.
const MAX_EXCLUDES: usize = 500;
/// The longest exclude pattern.
const MAX_PATTERN: usize = 1024;
/// Tags of a plan, at most.
const MAX_TAGS: usize = 20;
/// Retries of a backup, at most.
const MAX_RETRIES: i64 = 5;
/// The longest wait before a retry, in minutes.
const MAX_RETRY_DELAY: i64 = 24 * 60;
/// The largest keep-* count.
const MAX_KEEP: i64 = 100_000;
/// The longest address.
const MAX_URL: usize = 1024;
/// The longest secret value.
pub const MAX_SECRET: usize = 4096;
/// The largest upload or download limit (KiB/s).
const MAX_RATE: i64 = 10_000_000;
/// Replicas of a plan, at most.
const MAX_REPLICAS: usize = 5;
/// The longest value of a plain rclone option.
const MAX_RCLONE_VALUE: usize = 1024;
/// The longest value of a secret rclone option (a service account's JSON).
pub const MAX_RCLONE_SECRET: usize = 16384;
/// What every plan's snapshots are tagged with, so forget and copy touch only them.
pub const PLAN_TAG_PREFIX: &str = "qr-plan-";
/// The secret rclone options rclone wants "obscured" in its file.
pub const RCLONE_OBSCURED: &[&str] = &["pass", "password", "key_file_pass"];

/// rclone remote types: (type, plain options, secret options).
pub const RCLONE_TYPES: &[(&str, &[&str], &[&str])] = &[
    (
        "s3",
        &[
            "provider",
            "region",
            "endpoint",
            "location_constraint",
            "acl",
            "storage_class",
            "server_side_encryption",
            "force_path_style",
            "no_check_bucket",
        ],
        &["access_key_id", "secret_access_key", "session_token"],
    ),
    ("b2", &["account", "endpoint", "hard_delete"], &["key"]),
    ("azureblob", &["account", "endpoint", "access_tier"], &["key", "sas_url"]),
    (
        "gcs",
        &[
            "project_number",
            "bucket_policy_only",
            "location",
            "storage_class",
            "client_id",
        ],
        &["service_account_credentials", "token", "client_secret"],
    ),
    (
        "swift",
        &["user", "auth", "tenant", "region", "domain", "auth_version", "storage_url"],
        &["key"],
    ),
    (
        "drive",
        &["client_id", "scope", "root_folder_id", "team_drive"],
        &["client_secret", "token", "service_account_credentials"],
    ),
    (
        "onedrive",
        &["client_id", "drive_id", "drive_type", "region"],
        &["client_secret", "token"],
    ),
    ("dropbox", &["client_id"], &["client_secret", "token"]),
    ("box", &["client_id", "box_sub_type"], &["client_secret", "token"]),
    ("pcloud", &["client_id", "hostname"], &["client_secret", "token"]),
    ("mega", &["user"], &["pass"]),
    ("webdav", &["url", "vendor", "user"], &["pass", "bearer_token"]),
    (
        "sftp",
        &["host", "user", "port", "shell_type"],
        &["pass", "key_pem", "key_file_pass"],
    ),
    ("ftp", &["host", "user", "port", "tls", "explicit_tls"], &["pass"]),
    ("smb", &["host", "user", "port", "domain"], &["pass"]),
    ("koofr", &["provider", "endpoint", "user"], &["password"]),
];

// ---------------------------
//   regex
// ---------------------------
/// A pattern matched against a whole text.
fn whole(pattern: &str) -> Regex {
    Regex::new(&format!("^(?:{pattern})$")).expect("a valid fixed pattern")
}

/// The ID of a repository, plan or remote.
pub static ID: LazyLock<Regex> = LazyLock::new(|| whole("[a-z0-9]{8}"));
/// A tag of a plan.
static TAG: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9_.@+-]{1,64}"));
/// The name of a hook program.
pub static HOOK_NAME: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}"));
/// --exclude-larger-than.
static SIZE: LazyLock<Regex> = LazyLock::new(|| whole("[0-9]{1,12}[KMGT]?"));
/// --keep-within (never empty: Checker::pattern checks only a value given).
static WITHIN: LazyLock<Regex> = LazyLock::new(|| whole("(?:[0-9]{1,5}y)?(?:[0-9]{1,5}m)?(?:[0-9]{1,5}d)?(?:[0-9]{1,6}h)?"));
/// --read-data-subset.
static SUBSET: LazyLock<Regex> = LazyLock::new(|| whole(r"[0-9]{1,3}(?:\.[0-9]{1,3})?%|[1-9][0-9]{0,4}/[1-9][0-9]{0,4}"));
/// sftp:user@host:/path.
static SFTP: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"sftp:(?:(?P<user>[A-Za-z0-9_][A-Za-z0-9_.-]{0,63})@)?(?P<host>[A-Za-z0-9][A-Za-z0-9.-]{0,252}|\[[0-9A-Fa-f:.]+\]):(?P<path>\S+)",
    )
});
/// sftp://user@host:port//path.
static SFTP_URL: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"sftp://(?:(?P<user>[A-Za-z0-9_][A-Za-z0-9_.-]{0,63})@)?(?P<host>[A-Za-z0-9][A-Za-z0-9.-]{0,252}|\[[0-9A-Fa-f:.]+\])(?::[0-9]{1,5})?/(?P<path>\S*)",
    )
});
/// A bucket or container name.
const BUCKET: &str = r"[A-Za-z0-9][A-Za-z0-9._-]{0,254}";
/// The cloud backends with a bucket.
static BUCKETS: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        whole(&format!(r"b2:{BUCKET}(?::\S*)?")),
        whole(&format!(r"azure:{BUCKET}:/\S*")),
        whole(&format!(r"gs:{BUCKET}:/\S*")),
        whole(&format!(r"swift:{BUCKET}:/\S*")),
        whole(&format!(
            r"s3:[A-Za-z0-9][A-Za-z0-9.-]{{0,252}}(?::[0-9]{{1,5}})?/{BUCKET}(?:/\S*)?"
        )),
    ]
});
/// An rclone remote by name only: never a connection string (":s3,provider=...:"), which sets any option of rclone.
pub static RCLONE: LazyLock<Regex> =
    LazyLock::new(|| whole(r"rclone:(?P<remote>[A-Za-z0-9_][A-Za-z0-9_.+@-]{0,63}):(?P<path>\S*)"));
/// The name of an rclone remote (usable as an environment name too).
static RCLONE_NAME: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9_]{1,40}"));

// ---------------------------
//   Problem
// ---------------------------
/// What is wrong with one field of a document: the page shows error.<code> with params.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    /// The field, as "retention.keep_daily" or "repos.<id>.url".
    pub field: String,
    /// The code the page translates.
    pub code: String,
    /// The values of its placeholders.
    pub params: Map<String, Value>,
}

// ---------------------------
//   Problem impl
// ---------------------------
impl Problem {
    /// A problem of a field, with params (a JSON object, or null for none).
    pub fn new(field: &str, code: &str, params: Value) -> Self {
        Self {
            field: field.to_string(),
            code: code.to_string(),
            params: match params {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        }
    }

    /// The same problem under a prefix ("repos.<id>.").
    fn prefixed(mut self, prefix: &str) -> Self {
        self.field = format!("{prefix}{}", self.field);
        self
    }
}

// ---------------------------
//   new_id
// ---------------------------
/// A new random ID for a repository, plan or remote: 8 lower case letters and digits.
pub fn new_id() -> String {
    random::choice(b"abcdefghijklmnopqrstuvwxyz0123456789", 8)
}

// ---------------------------
//   normalize
// ---------------------------
/// An absolute path with its empty parts dropped ("//a/b/" is "/a/b").
fn normalize(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    format!("/{}", parts.join("/"))
}

// ---------------------------
//   parse_roots
// ---------------------------
/// The folders of BACKUP_ROOTS, RESTORE_ROOTS or REPO_ROOTS (by ":" or spaces): absolute, cleaned, without repeats.
///
/// "/" stands for every path: allowed, since the administrator sets it in the
/// environment, but never a default.
pub fn parse_roots(text: Option<&str>) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for item in text.unwrap_or_default().replace(':', " ").split_whitespace() {
        let Some(clean) = clean_path(item) else { continue };
        if !roots.contains(&clean) {
            roots.push(clean);
        }
    }
    roots
}

// ---------------------------
//   clean_path
// ---------------------------
/// An absolute path, cleaned; None when it is not one, has "." or ".." parts, control characters or is too long.
pub fn clean_path(value: &str) -> Option<String> {
    if !value.starts_with('/') || value.len() > MAX_PATH || value.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
        return None;
    }
    if value.split('/').any(|part| part == "." || part == "..") {
        return None;
    }
    Some(normalize(value))
}

// ---------------------------
//   within
// ---------------------------
/// Whether a clean path is one of roots or inside one (as written: paths.rs checks the real path at run time).
pub fn within<S: AsRef<str>>(path: &str, roots: &[S]) -> bool {
    roots.iter().any(|root| Path::new(path).starts_with(root.as_ref()))
}

// ---------------------------
//   Roots
// ---------------------------
/// The folders of BACKUP_ROOTS, RESTORE_ROOTS and REPO_ROOTS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// What a plan may back up.
    pub backup: Vec<String>,
    /// Where a restore may write.
    pub restore: Vec<String>,
    /// Where a local repository may live.
    pub repo: Vec<String>,
}

// ---------------------------
//   Roots impl
// ---------------------------
impl Roots {
    /// Read the three variables.
    pub fn from_env(env: &Env) -> Self {
        let get = |name: &str| parse_roots(env.get(name).map(String::as_str));
        Self {
            backup: get("BACKUP_ROOTS"),
            restore: get("RESTORE_ROOTS"),
            repo: get("REPO_ROOTS"),
        }
    }
}

// ---------------------------
//   has_space
// ---------------------------
/// Whether a text holds a whitespace character.
fn has_space(text: &str) -> bool {
    text.chars().any(char::is_whitespace)
}

// ---------------------------
//   http_url
// ---------------------------
/// The parsed address when it is http or https with a host, whole (no whitespace).
fn http_url(text: &str) -> Option<url::Url> {
    if has_space(text) {
        return None;
    }
    let parsed = url::Url::parse(text).ok()?;
    let ok = matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some_and(|h| !h.is_empty());
    ok.then_some(parsed)
}

// ---------------------------
//   check_repo_url
// ---------------------------
/// The code of what is wrong with a repository address, or None when restic may be given it.
///
/// Every backend restic offers, written so that no part can be read as an option of ssh or
/// rclone (a host or user starting with "-" would be one of ssh's: "sftp:-oProxyCommand=..."
/// runs a command as root). repo_roots None checks the form only (reading config.json: the
/// roots are checked again before every run).
pub fn check_repo_url(url: &str, repo_roots: Option<&[String]>) -> Option<&'static str> {
    const INVALID: Option<&str> = Some("repo_url_invalid");
    if url.is_empty() || url.len() > MAX_URL || url.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
        return INVALID;
    }
    if url.starts_with('/') {
        let path = clean_path(url)?;
        if path != url {
            // Kept as written: the check at run time compares the address itself.
            return INVALID;
        }
        return match repo_roots {
            None => None,
            Some([]) => Some("repo_roots_unset"),
            Some(roots) if within(&path, roots) => None,
            Some(_) => Some("repo_outside_roots"),
        };
    }
    if url.starts_with("sftp:") {
        let pattern = if url.starts_with("sftp://") { &SFTP_URL } else { &SFTP };
        return match pattern.captures(url) {
            Some(found) if !found.name("path").is_some_and(|p| p.as_str().starts_with('-')) => None,
            _ => INVALID,
        };
    }
    if let Some(rest) = url.strip_prefix("rest:") {
        return if http_url(rest).is_some() { None } else { INVALID };
    }
    if let Some(rest) = url.strip_prefix("s3:") {
        if rest.starts_with("http://") || rest.starts_with("https://") {
            return match http_url(rest) {
                Some(parsed) if parsed.path().len() > 1 => None,
                _ => INVALID,
            };
        }
    }
    if url.starts_with("rclone:") {
        return match RCLONE.captures(url) {
            Some(found) if !found.name("path").is_some_and(|p| p.as_str().starts_with('-')) => None,
            _ => INVALID,
        };
    }
    if BUCKETS.iter().any(|pattern| pattern.is_match(url)) {
        None
    } else {
        INVALID
    }
}

// ---------------------------
//   rclone_remote_of
// ---------------------------
/// The remote an "rclone:name:path" address names.
pub fn rclone_remote_of(url: &str) -> Option<&str> {
    RCLONE
        .captures(url)
        .and_then(|found| found.name("remote"))
        .map(|m| m.as_str())
}

// ---------------------------
//   backend_options
// ---------------------------
/// The "-o" options restic gets for an address: ssh in batch mode for sftp, so it never waits for a password.
pub fn backend_options(url: &str) -> Vec<String> {
    if url.starts_with("sftp:") {
        vec!["sftp.args=-oBatchMode=yes".to_string()]
    } else {
        Vec::new()
    }
}

// ---------------------------
//   Retention
// ---------------------------
/// Which snapshots of a plan forget keeps; all zero (and no keep_within) keeps everything: forget does not run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Retention {
    /// --keep-last.
    pub keep_last: i64,
    /// --keep-hourly.
    pub keep_hourly: i64,
    /// --keep-daily.
    pub keep_daily: i64,
    /// --keep-weekly.
    pub keep_weekly: i64,
    /// --keep-monthly.
    pub keep_monthly: i64,
    /// --keep-yearly.
    pub keep_yearly: i64,
    /// --keep-within, as "1y2m3d4h".
    pub keep_within: String,
}

// ---------------------------
//   Retention Default
// ---------------------------
impl Default for Retention {
    /// A week of days, a month of weeks, a year of months.
    fn default() -> Self {
        Self {
            keep_last: 0,
            keep_hourly: 0,
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 12,
            keep_yearly: 0,
            keep_within: String::new(),
        }
    }
}

// ---------------------------
//   Retention impl
// ---------------------------
impl Retention {
    /// (name, count) of each keep-* count.
    fn counts(&self) -> [(&'static str, i64); 6] {
        [
            ("last", self.keep_last),
            ("hourly", self.keep_hourly),
            ("daily", self.keep_daily),
            ("weekly", self.keep_weekly),
            ("monthly", self.keep_monthly),
            ("yearly", self.keep_yearly),
        ]
    }

    /// Whether the policy keeps everything.
    pub fn empty(&self) -> bool {
        self.counts().iter().all(|(_, n)| *n == 0) && self.keep_within.is_empty()
    }

    /// The options of restic forget.
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = self
            .counts()
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("--keep-{name}={n}"))
            .collect();
        if !self.keep_within.is_empty() {
            args.push(format!("--keep-within={}", self.keep_within));
        }
        args
    }
}

// ---------------------------
//   Repo
// ---------------------------
/// A restic repository. Its key and the values of env_names are in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Repo {
    /// 8 letters and digits.
    pub id: String,
    /// Shown in the page.
    pub name: String,
    /// What restic is given as the repository.
    pub url: String,
    /// False: the global encryption key; true: a key of its own (vault).
    pub own_key: bool,
    /// The backend variables set for it (names of BACKEND_ENV).
    pub env_names: Vec<String>,
    /// auto, off or max.
    pub compression: String,
    /// Cron expressions (local time), empty for never.
    pub prune_schedule: String,
    /// When to check it.
    pub check_schedule: String,
    /// --read-data-subset of the scheduled check ("" reads the structure only).
    pub check_subset: String,
    /// KiB/s, 0 for no limit.
    pub limit_upload: i64,
    /// KiB/s, 0 for no limit.
    pub limit_download: i64,
}

// ---------------------------
//   Remote
// ---------------------------
/// An rclone remote; the values of its secret options are in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remote {
    /// 8 letters and digits.
    pub id: String,
    /// The name rclone and the repository addresses use.
    pub name: String,
    /// One of RCLONE_TYPES.
    #[serde(rename = "type")]
    pub kind: String,
    /// The plain options set, sorted.
    pub options: BTreeMap<String, String>,
    /// The secret options set (names only).
    pub secret_names: Vec<String>,
}

// ---------------------------
//   Hooks
// ---------------------------
/// Names of programs of HOOKS_DIR run around a backup; empty for none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Hooks {
    /// Before the backup; its failure stops it.
    pub before: String,
    /// After a successful backup.
    pub after: String,
    /// After a failed one.
    pub failure: String,
}

// ---------------------------
//   Plan
// ---------------------------
/// What to back up, where, when, and how long to keep it.
// A configuration document: each flag is a field of the page.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// 8 letters and digits.
    pub id: String,
    /// Shown in the page.
    pub name: String,
    /// The repository's ID.
    pub repo: String,
    /// What to back up.
    pub paths: Vec<String>,
    /// --exclude patterns.
    pub excludes: Vec<String>,
    /// --iexclude patterns.
    pub iexcludes: Vec<String>,
    /// --exclude-caches.
    pub exclude_caches: bool,
    /// --one-file-system.
    pub one_file_system: bool,
    /// --exclude-larger-than.
    pub exclude_larger_than: String,
    /// Tags of its snapshots, besides the plan's own.
    pub tags: Vec<String>,
    /// A cron expression, empty for manual only.
    pub schedule: String,
    /// A run missed while quickrest was stopped is made at the next start (within a day).
    pub run_missed: bool,
    /// What forget keeps.
    pub retention: Retention,
    /// Run forget with the retention after each successful backup (and on each replica).
    pub forget: bool,
    /// The hook programs.
    pub hooks: Hooks,
    /// Retries of a failed backup.
    pub retries: i64,
    /// Minutes before a retry.
    pub retry_delay: i64,
    /// Repositories the new snapshots are copied to after each backup (3-2-1).
    pub replicas: Vec<String>,
    /// Whether the schedule runs.
    pub enabled: bool,
}

// ---------------------------
//   Plan impl
// ---------------------------
impl Plan {
    /// The tag of this plan's snapshots.
    pub fn tag(&self) -> String {
        format!("{PLAN_TAG_PREFIX}{}", self.id)
    }
}

// ---------------------------
//   Settings
// ---------------------------
/// Settings of the whole application; the notification address is in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// One of NOTIFY_FORMATS.
    pub notify_format: String,
    /// failure, always or never.
    pub notify_on: String,
    /// One of LANGUAGES.
    pub notify_language: String,
    /// Heavy operations at once.
    pub max_concurrent: i64,
}

// ---------------------------
//   Settings Default
// ---------------------------
impl Default for Settings {
    /// ntfy, on failure, in English, one at a time.
    fn default() -> Self {
        Self {
            notify_format: "ntfy".into(),
            notify_on: "failure".into(),
            notify_language: "en".into(),
            max_concurrent: 1,
        }
    }
}

// ---------------------------
//   Config
// ---------------------------
/// The whole configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The settings.
    pub settings: Settings,
    /// The repositories.
    pub repos: Vec<Repo>,
    /// The plans.
    pub plans: Vec<Plan>,
    /// The rclone remotes.
    pub remotes: Vec<Remote>,
}

// ---------------------------
//   Config impl
// ---------------------------
impl Config {
    /// The repository with this ID.
    pub fn repo(&self, id: &str) -> Option<&Repo> {
        self.repos.iter().find(|r| r.id == id)
    }

    /// The plan with this ID.
    pub fn plan(&self, id: &str) -> Option<&Plan> {
        self.plans.iter().find(|p| p.id == id)
    }

    /// The rclone remote with this ID.
    pub fn remote(&self, id: &str) -> Option<&Remote> {
        self.remotes.iter().find(|r| r.id == id)
    }

    /// The remote an rclone repository address names.
    pub fn remote_of_url(&self, url: &str) -> Option<&Remote> {
        let name = rclone_remote_of(url)?;
        self.remotes.iter().find(|r| r.name == name)
    }

    /// What config.json holds: no secret.
    pub fn to_json(&self) -> Value {
        json!({"version": 1, "settings": self.settings, "repos": self.repos, "plans": self.plans, "remotes": self.remotes})
    }

    /// The configuration without a repository; it must not be any plan's own (replicas of it are dropped).
    #[must_use]
    pub fn without_repo(&self, repo_id: &str) -> Self {
        let mut config = self.clone();
        config.repos.retain(|r| r.id != repo_id);
        for plan in &mut config.plans {
            plan.replicas.retain(|r| r != repo_id);
        }
        config
    }
}

/// An empty JSON object, for a missing document.
static EMPTY: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);

// ---------------------------
//   Checker
// ---------------------------
/// Collect the problems of one document, each with its field.
struct Checker<'a> {
    /// The document.
    data: &'a Map<String, Value>,
    /// Put before each field's name.
    prefix: &'a str,
    /// What was found.
    problems: Vec<Problem>,
}

// ---------------------------
//   Checker impl
// ---------------------------
impl<'a> Checker<'a> {
    /// Check the values of data; fields are named prefix + key.
    fn new(data: &'a Map<String, Value>, prefix: &'a str) -> Self {
        Self {
            data,
            prefix,
            problems: Vec::new(),
        }
    }

    /// Record a problem of a field.
    fn problem(&mut self, key: &str, code: &str, params: Value) {
        self.problems
            .push(Problem::new(&format!("{}{key}", self.prefix), code, params));
    }

    /// A printable text of at most limit characters, trimmed.
    fn text(&mut self, key: &str, default: &str, required: bool, limit: usize) -> String {
        let value = match self.data.get(key) {
            None => return self.required_default(key, default, required),
            Some(Value::String(value)) => value,
            Some(_) => {
                self.problem(key, "not_text", Value::Null);
                return default.to_string();
            }
        };
        let clean = value.trim();
        if required && clean.is_empty() {
            self.problem(key, "required", Value::Null);
        } else if clean.chars().count() > limit || !text::printable(clean) {
            self.problem(key, "text_invalid", json!({"limit": limit}));
            return default.to_string();
        }
        clean.to_string()
    }

    /// The default of a missing text, which may be required.
    fn required_default(&mut self, key: &str, default: &str, required: bool) -> String {
        if required && default.trim().is_empty() {
            self.problem(key, "required", Value::Null);
        }
        default.to_string()
    }

    /// A true/false value.
    fn flag(&mut self, key: &str, default: bool) -> bool {
        match self.data.get(key) {
            None => default,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                self.problem(key, "not_bool", Value::Null);
                default
            }
        }
    }

    /// A whole number in [low, high].
    fn number(&mut self, key: &str, default: i64, low: i64, high: i64) -> i64 {
        match self.data.get(key) {
            None => default,
            Some(value) => {
                if let Some(n) = value.as_i64().filter(|n| (low..=high).contains(n)) {
                    n
                } else {
                    self.problem(key, "number_range", json!({"min": low, "max": high}));
                    default
                }
            }
        }
    }

    /// One of choices.
    fn choice(&mut self, key: &str, default: &str, choices: &[&str]) -> String {
        match self.data.get(key) {
            None => default.to_string(),
            Some(Value::String(value)) if choices.contains(&value.as_str()) => value.clone(),
            Some(_) => {
                self.problem(key, "choice_invalid", json!({"choices": choices}));
                default.to_string()
            }
        }
    }

    /// A cron expression, or empty for never.
    fn cron(&mut self, key: &str) -> String {
        let value = self.text(key, "", false, 200);
        if !value.is_empty() {
            if let Err(err) = cron::parse(&value) {
                self.problems.push(Problem {
                    field: format!("{}{key}", self.prefix),
                    code: err.code.to_string(),
                    params: err.params,
                });
                return String::new();
            }
        }
        value
    }

    /// A list of at most limit items.
    fn items(&mut self, key: &str, limit: usize) -> &'a [Value] {
        match self.data.get(key) {
            None => &[],
            Some(Value::Array(items)) if items.len() <= limit => items,
            Some(Value::Array(_)) => {
                self.problem(key, "too_many", json!({"limit": limit}));
                &[]
            }
            Some(_) => {
                self.problem(key, "not_list", Value::Null);
                &[]
            }
        }
    }

    /// A text that matches pattern whole, or empty.
    fn pattern(&mut self, key: &str, pattern: &Regex) -> String {
        let value = self.text(key, "", false, 64);
        if !value.is_empty() && !pattern.is_match(&value) {
            self.problem(key, "format_invalid", Value::Null);
            return String::new();
        }
        value
    }
}

// ---------------------------
//   object
// ---------------------------
/// The document as an object, or the problem of a document that is not one.
fn object(data: &Value) -> Result<&Map<String, Value>, Vec<Problem>> {
    data.as_object()
        .ok_or_else(|| vec![Problem::new("", "invalid_document", Value::Null)])
}

// ---------------------------
//   short
// ---------------------------
/// A value as a short text, for the params of a problem.
fn short(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text::clip(&text, limit)
}

// ---------------------------
//   repo_from_json
// ---------------------------
/// A repository from the page's document (secrets apart), or its problems.
///
/// roots None checks no root; remotes (the names of the rclone remotes) None does not check
/// that an rclone address names one of them.
pub fn repo_from_json(
    data: &Value,
    id: &str,
    roots: Option<&Roots>,
    remotes: Option<&[String]>,
) -> Result<Repo, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let name = check.text("name", "", true, MAX_NAME);
    let url = match data.get("url") {
        Some(Value::String(url)) => url.trim().to_string(),
        _ => String::new(),
    };
    if let Some(code) = check_repo_url(&url, roots.map(|r| r.repo.as_slice())) {
        check.problem("url", code, Value::Null);
    } else if let (Some(remotes), Some(remote)) = (remotes, rclone_remote_of(&url)) {
        if !remotes.iter().any(|r| r == remote) {
            check.problem("url", "remote_unknown", Value::Null);
        }
    }
    let mut env_names: Vec<String> = Vec::new();
    for item in check.items("env_names", BACKEND_ENV.len()) {
        match item.as_str() {
            Some(name) if BACKEND_ENV.contains(&name) => {
                if !env_names.iter().any(|n| n == name) {
                    env_names.push(name.to_string());
                }
            }
            _ => check.problem("env_names", "env_not_allowed", json!({"name": short(item, 64)})),
        }
    }
    let repo = Repo {
        id: id.to_string(),
        name,
        url,
        own_key: check.flag("own_key", false),
        env_names,
        compression: check.choice("compression", "auto", COMPRESSION),
        prune_schedule: check.cron("prune_schedule"),
        check_schedule: check.cron("check_schedule"),
        check_subset: check.pattern("check_subset", &SUBSET),
        limit_upload: check.number("limit_upload", 0, 0, MAX_RATE),
        limit_download: check.number("limit_download", 0, 0, MAX_RATE),
    };
    if check.problems.is_empty() {
        Ok(repo)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   rclone_type
// ---------------------------
/// The (plain, secret) options of an rclone type.
pub fn rclone_type(kind: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    RCLONE_TYPES
        .iter()
        .find(|(name, _, _)| *name == kind)
        .map(|(_, plain, secret)| (*plain, *secret))
}

// ---------------------------
//   remote_from_json
// ---------------------------
/// An rclone remote from the page's document (secret values apart), or its problems. others: the remotes besides it.
pub fn remote_from_json(data: &Value, id: &str, others: &[Remote]) -> Result<Remote, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let name = match data.get("name") {
        Some(Value::String(name)) if RCLONE_NAME.is_match(name) => {
            if others.iter().any(|r| r.name.eq_ignore_ascii_case(name) && r.id != id) {
                check.problem("name", "remote_name_taken", Value::Null);
            }
            name.clone()
        }
        _ => {
            check.problem("name", "remote_name_invalid", Value::Null);
            String::new()
        }
    };
    let kind = data.get("type").and_then(Value::as_str).unwrap_or_default();
    let Some((plain, secret)) = rclone_type(kind) else {
        let mut choices: Vec<&str> = RCLONE_TYPES.iter().map(|(n, _, _)| *n).collect();
        choices.sort_unstable();
        check.problem("type", "choice_invalid", json!({"choices": choices}));
        return Err(check.problems);
    };
    let mut options = BTreeMap::new();
    match data.get("options") {
        None => {}
        Some(Value::Object(raw)) => {
            for (key, value) in raw {
                let field = format!("options.{}", text::clip(key, 64));
                if !plain.contains(&key.as_str()) {
                    check.problem(&field, "option_not_allowed", Value::Null);
                    continue;
                }
                match value.as_str() {
                    Some(value) if value.chars().count() <= MAX_RCLONE_VALUE && text::printable(value) => {
                        if !value.trim().is_empty() {
                            options.insert(key.clone(), value.trim().to_string());
                        }
                    }
                    _ => check.problem(&field, "text_invalid", json!({"limit": MAX_RCLONE_VALUE})),
                }
            }
        }
        Some(_) => check.problem("options", "invalid_document", Value::Null),
    }
    let mut secret_names: Vec<String> = Vec::new();
    for item in check.items("secret_names", secret.len()) {
        match item.as_str() {
            Some(key) if secret.contains(&key) => {
                if !secret_names.iter().any(|n| n == key) {
                    secret_names.push(key.to_string());
                }
            }
            _ => check.problem(&format!("secrets.{}", short(item, 64)), "option_not_allowed", Value::Null),
        }
    }
    let remote = Remote {
        id: id.to_string(),
        name,
        kind: kind.to_string(),
        options,
        secret_names,
    };
    if check.problems.is_empty() {
        Ok(remote)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   check_rclone_secret
// ---------------------------
/// Whether a value of a secret rclone option may be kept: printable, one line (rclone.conf is INI), not too long.
pub fn check_rclone_secret(value: &str) -> bool {
    value.chars().count() <= MAX_RCLONE_SECRET && text::printable(value)
}

// ---------------------------
//   plan_from_json
// ---------------------------
/// A plan from the page's document, or its problems.
///
/// hooks: the names HOOKS_DIR offers now. roots and hooks None check the form only: reading
/// config.json must not drop a plan because a root was narrowed or a hook removed since; the
/// engine checks both again before each run, and refuses it then.
pub fn plan_from_json(
    data: &Value,
    id: &str,
    roots: Option<&Roots>,
    repos: &[Repo],
    hooks: Option<&[String]>,
) -> Result<Plan, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let name = check.text("name", "", true, MAX_NAME);
    let repo = data.get("repo").and_then(Value::as_str).unwrap_or_default().to_string();
    if !repos.iter().any(|r| r.id == repo) {
        check.problem("repo", "repo_unknown", Value::Null);
    }
    let mut paths: Vec<String> = Vec::new();
    let raw_paths = check.items("paths", MAX_PATHS);
    if raw_paths.is_empty() {
        check.problem("paths", "required", Value::Null);
    }
    for raw in raw_paths {
        match raw.as_str().and_then(clean_path) {
            None => check.problem("paths", "path_invalid", json!({"path": short(raw, 200)})),
            Some(_) if roots.is_some_and(|r| r.backup.is_empty()) => check.problem("paths", "backup_roots_unset", Value::Null),
            Some(path) if roots.is_some_and(|r| !within(&path, &r.backup)) => {
                check.problem("paths", "path_outside_roots", json!({"path": text::clip(&path, 200)}));
            }
            Some(path) => {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    let mut patterns: [Vec<String>; 2] = [Vec::new(), Vec::new()];
    for (index, key) in ["excludes", "iexcludes"].iter().enumerate() {
        for raw in check.items(key, MAX_EXCLUDES) {
            match raw.as_str() {
                Some(text_) if !text_.trim().is_empty() && text_.chars().count() <= MAX_PATTERN && text::printable(text_) => {
                    patterns[index].push(text_.trim().to_string());
                }
                _ => check.problem(key, "pattern_invalid", json!({"pattern": short(raw, 200)})),
            }
        }
    }
    let mut tags: Vec<String> = Vec::new();
    for raw in check.items("tags", MAX_TAGS) {
        match raw.as_str() {
            Some(tag) if TAG.is_match(tag) && !tag.starts_with(PLAN_TAG_PREFIX) => {
                if !tags.iter().any(|t| t == tag) {
                    tags.push(tag.to_string());
                }
            }
            _ => check.problem("tags", "tag_invalid", json!({"tag": short(raw, 64)})),
        }
    }
    let retention = retention_of(data.get("retention"), &mut check);
    let forget = check.flag("forget", true);
    if forget && retention.empty() {
        check.problem("retention", "retention_empty", Value::Null);
    }
    let hooks_data = match data.get("hooks") {
        None => &*EMPTY,
        Some(Value::Object(map)) => map,
        Some(_) => {
            check.problem("hooks", "invalid_document", Value::Null);
            &*EMPTY
        }
    };
    let mut hook_values = [String::new(), String::new(), String::new()];
    for (index, key) in ["before", "after", "failure"].iter().enumerate() {
        match hooks_data.get(*key) {
            None => {}
            Some(Value::String(value)) if value.is_empty() => {}
            Some(Value::String(value)) if HOOK_NAME.is_match(value) && hooks.is_none_or(|h| h.contains(value)) => {
                hook_values[index].clone_from(value);
            }
            Some(value) => check.problem(&format!("hooks.{key}"), "hook_unknown", json!({"hook": short(value, 64)})),
        }
    }
    let mut replicas: Vec<String> = Vec::new();
    for raw in check.items("replicas", MAX_REPLICAS) {
        match raw.as_str() {
            Some(replica) if replica != repo && repos.iter().any(|r| r.id == replica) => {
                if !replicas.iter().any(|r| r == replica) {
                    replicas.push(replica.to_string());
                }
            }
            _ => check.problem("replicas", "replica_invalid", Value::Null),
        }
    }
    let [before, after, failure] = hook_values;
    let [excludes, iexcludes] = patterns;
    let plan = Plan {
        id: id.to_string(),
        name,
        repo,
        paths,
        excludes,
        iexcludes,
        exclude_caches: check.flag("exclude_caches", true),
        one_file_system: check.flag("one_file_system", false),
        exclude_larger_than: check.pattern("exclude_larger_than", &SIZE),
        tags,
        schedule: check.cron("schedule"),
        run_missed: check.flag("run_missed", true),
        retention,
        forget,
        hooks: Hooks { before, after, failure },
        retries: check.number("retries", 2, 0, MAX_RETRIES),
        retry_delay: check.number("retry_delay", 10, 1, MAX_RETRY_DELAY),
        replicas,
        enabled: check.flag("enabled", true),
    };
    if check.problems.is_empty() {
        Ok(plan)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   retention_of
// ---------------------------
/// The retention of a plan's document; its problems go to parent.
fn retention_of(data: Option<&Value>, parent: &mut Checker<'_>) -> Retention {
    let data = match data {
        None => &*EMPTY,
        Some(Value::Object(map)) => map,
        Some(_) => {
            parent.problem("retention", "invalid_document", Value::Null);
            return Retention::default();
        }
    };
    let defaults = Retention::default();
    let mut check = Checker::new(data, "retention.");
    let retention = Retention {
        keep_last: check.number("keep_last", defaults.keep_last, 0, MAX_KEEP),
        keep_hourly: check.number("keep_hourly", defaults.keep_hourly, 0, MAX_KEEP),
        keep_daily: check.number("keep_daily", defaults.keep_daily, 0, MAX_KEEP),
        keep_weekly: check.number("keep_weekly", defaults.keep_weekly, 0, MAX_KEEP),
        keep_monthly: check.number("keep_monthly", defaults.keep_monthly, 0, MAX_KEEP),
        keep_yearly: check.number("keep_yearly", defaults.keep_yearly, 0, MAX_KEEP),
        keep_within: check.pattern("keep_within", &WITHIN),
    };
    parent.problems.append(&mut check.problems);
    retention
}

// ---------------------------
//   settings_from_json
// ---------------------------
/// The settings of the page's document (the notification address apart), or their problems.
pub fn settings_from_json(data: &Value) -> Result<Settings, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let settings = Settings {
        notify_format: check.choice("notify_format", "ntfy", NOTIFY_FORMATS),
        notify_on: check.choice("notify_on", "failure", NOTIFY_ON),
        notify_language: check.choice("notify_language", "en", LANGUAGES),
        max_concurrent: check.number("max_concurrent", 1, 1, MAX_CONCURRENT),
    };
    if check.problems.is_empty() {
        Ok(settings)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   check_web_url
// ---------------------------
/// The code of what is wrong with a notification or health check address, or None ("" is fine: none).
pub fn check_web_url(value: &str) -> Option<&'static str> {
    if value.is_empty() {
        return None;
    }
    if value.len() > MAX_URL {
        return Some("url_invalid");
    }
    let Some(parsed) = http_url(value) else {
        return Some("url_invalid");
    };
    if notify::forbidden_host(parsed.host_str().unwrap_or_default()) {
        return Some("notify_address_forbidden");
    }
    None
}

// ---------------------------
//   check_secret
// ---------------------------
/// Whether a secret value (password, key) may be kept: a printable text of at most MAX_SECRET characters.
pub fn check_secret(value: &str) -> bool {
    value.chars().count() <= MAX_SECRET && text::printable(value)
}

// ---------------------------
//   from_json
// ---------------------------
/// Read config.json, checking the form of every value but not the roots or the hooks (see plan_from_json).
///
/// What is broken is reported and dropped; the rest is kept.
pub fn from_json(data: &Value) -> (Config, Vec<Problem>) {
    let Some(map) = data.as_object() else {
        return (Config::default(), vec![Problem::new("", "invalid_document", Value::Null)]);
    };
    let mut problems = Vec::new();
    let settings = match settings_from_json(map.get("settings").unwrap_or(&Value::Object(Map::new()))) {
        Ok(settings) => settings,
        Err(found) => {
            problems.extend(found.into_iter().map(|p| p.prefixed("settings.")));
            Settings::default()
        }
    };
    let items = |key: &str| map.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut config = Config {
        settings,
        ..Config::default()
    };
    for item in items("repos") {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| ID.is_match(id) && config.repo(id).is_none())
        else {
            problems.push(Problem::new("repos", "id_invalid", Value::Null));
            continue;
        };
        match repo_from_json(&item, id, None, None) {
            Ok(repo) => config.repos.push(repo),
            Err(found) => problems.extend(found.into_iter().map(|p| p.prefixed(&format!("repos.{id}.")))),
        }
    }
    for item in items("plans") {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| ID.is_match(id) && config.plan(id).is_none())
        else {
            problems.push(Problem::new("plans", "id_invalid", Value::Null));
            continue;
        };
        match plan_from_json(&item, id, None, &config.repos, None) {
            Ok(plan) => config.plans.push(plan),
            Err(found) => problems.extend(found.into_iter().map(|p| p.prefixed(&format!("plans.{id}.")))),
        }
    }
    for item in items("remotes") {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| ID.is_match(id) && config.remote(id).is_none())
        else {
            problems.push(Problem::new("remotes", "id_invalid", Value::Null));
            continue;
        };
        let mut item = item.clone();
        // config.json keeps the secret names; the page's document sends them the same way.
        if let Some(object) = item.as_object_mut() {
            object.remove("id");
        }
        match remote_from_json(&item, id, &config.remotes) {
            Ok(remote) => config.remotes.push(remote),
            Err(found) => problems.extend(found.into_iter().map(|p| p.prefixed(&format!("remotes.{id}.")))),
        }
    }
    (config, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Roots of these lists.
    fn roots(backup: &[&str], restore: &[&str], repo: &[&str]) -> Roots {
        let owned = |list: &[&str]| list.iter().map(|s| (*s).to_string()).collect();
        Roots {
            backup: owned(backup),
            restore: owned(restore),
            repo: owned(repo),
        }
    }

    /// The codes of a list of problems.
    fn codes(problems: &[Problem]) -> Vec<&str> {
        problems.iter().map(|p| p.code.as_str()).collect()
    }

    #[test]
    fn paths_and_roots() {
        assert_eq!(parse_roots(Some("/data:/srv  /data relative /x/../y")), vec!["/data", "/srv"]);
        assert_eq!(clean_path("//a//b/"), Some("/a/b".into()));
        assert_eq!(clean_path("/"), Some("/".into()));
        assert_eq!(clean_path("/a/./b"), None);
        assert_eq!(clean_path("/a/\u{7f}"), None);
        assert_eq!(clean_path("a"), None);
        assert!(within("/data/x", &["/data"]));
        assert!(!within("/database", &["/data"]));
        assert!(within("/etc", &["/"]));
        let env: Env = [("BACKUP_ROOTS".to_string(), "/a".to_string())].into_iter().collect();
        assert_eq!(Roots::from_env(&env), roots(&["/a"], &[], &[]));
    }

    #[test]
    fn repository_addresses() {
        let repo_roots = vec!["/repos".to_string()];
        for good in [
            "sftp:user@host:/srv/restic",
            "sftp://user@host:2222//srv/restic",
            "sftp:[::1]:/x",
            "rest:https://user:pw@host:8000/repo",
            "s3:s3.amazonaws.com/bucket/path",
            "s3:https://minio.lan:9000/bucket",
            "b2:bucket:path",
            "azure:container:/path",
            "gs:bucket:/",
            "swift:container:/path",
            "rclone:remote:path/x",
        ] {
            assert_eq!(check_repo_url(good, Some(&repo_roots)), None, "{good}");
        }
        for bad in [
            "sftp:-oProxyCommand=x:/p",
            "sftp:host:-x",
            "rclone::s3,provider=x:path",
            "rclone:remote:-x",
            "rest:ftp://host/",
            "s3:https://host/",
            "local:/x",
            "",
            "/repos/a b\n",
            "/repos//a",
        ] {
            assert_eq!(check_repo_url(bad, Some(&repo_roots)), Some("repo_url_invalid"), "{bad}");
        }
        assert_eq!(check_repo_url("/srv/r", Some(&repo_roots)), Some("repo_outside_roots"));
        assert_eq!(check_repo_url("/srv/r", Some(&[])), Some("repo_roots_unset"));
        assert_eq!(check_repo_url("/srv/r", None), None);
        assert_eq!(rclone_remote_of("rclone:gdrive:backups"), Some("gdrive"));
        assert_eq!(backend_options("sftp:h:/x"), vec!["sftp.args=-oBatchMode=yes"]);
        assert!(backend_options("/x").is_empty());
    }

    #[test]
    fn repositories() {
        let r = roots(&["/data"], &["/restore"], &["/repos"]);
        let remotes = vec!["gdrive".to_string()];
        let repo = repo_from_json(
            &json!({"name": " Home ", "url": "/repos/home", "env_names": ["AWS_ACCESS_KEY_ID", "AWS_ACCESS_KEY_ID"], "compression": "max", "prune_schedule": "0 3 * * 0", "check_subset": "10%"}),
            "abcd1234",
            Some(&r),
            Some(&remotes),
        )
        .unwrap();
        assert_eq!(repo.name, "Home");
        assert_eq!(repo.env_names, vec!["AWS_ACCESS_KEY_ID"]);
        let problems = repo_from_json(
            &json!({"name": "", "url": "rclone:other:x", "env_names": ["RESTIC_PASSWORD_COMMAND"], "own_key": "yes", "compression": "zstd", "prune_schedule": "nope", "check_subset": "200", "limit_upload": -1}),
            "abcd1234",
            Some(&r),
            Some(&remotes),
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                "required",
                "remote_unknown",
                "env_not_allowed",
                "not_bool",
                "choice_invalid",
                "cron_fields",
                "format_invalid",
                "number_range"
            ]
        );
        assert_eq!(
            codes(&repo_from_json(&json!([]), "x", None, None).unwrap_err()),
            vec!["invalid_document"]
        );
        assert_eq!(
            codes(&repo_from_json(&json!({"name": 3, "url": "/r"}), "x", None, None).unwrap_err()),
            vec!["not_text"]
        );
        assert_eq!(
            codes(&repo_from_json(&json!({"name": "a\u{202e}b", "url": "/r"}), "x", None, None).unwrap_err()),
            vec!["text_invalid"]
        );
    }

    #[test]
    fn remotes() {
        let remote = remote_from_json(
            &json!({"name": "gdrive", "type": "drive", "options": {"scope": " drive ", "client_id": ""}, "secret_names": ["token", "token"]}),
            "aaaa1111",
            &[],
        )
        .unwrap();
        assert_eq!(remote.options.get("scope").map(String::as_str), Some("drive"));
        assert!(!remote.options.contains_key("client_id"));
        assert_eq!(remote.secret_names, vec!["token"]);
        let problems = remote_from_json(
            &json!({"name": "GDRIVE", "type": "sftp", "options": {"ssh": "evil", "host": "a\nb"}, "secret_names": ["key_file"]}),
            "bbbb2222",
            std::slice::from_ref(&remote),
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                "remote_name_taken",
                "text_invalid",
                "option_not_allowed",
                "option_not_allowed"
            ]
        );
        assert_eq!(
            codes(&remote_from_json(&json!({"name": "x", "type": "local"}), "c", &[]).unwrap_err()),
            vec!["choice_invalid"]
        );
        assert_eq!(
            codes(&remote_from_json(&json!({"name": "a b", "type": "b2", "options": 1}), "c", &[]).unwrap_err()),
            vec!["remote_name_invalid", "invalid_document"]
        );
        assert!(check_rclone_secret("{\"json\": 1}"));
        assert!(!check_rclone_secret("a\nb"));
    }

    /// A repository with this ID.
    fn repo(id: &str) -> Repo {
        repo_from_json(&json!({"name": id, "url": format!("/repos/{id}")}), id, None, None).unwrap()
    }

    #[test]
    fn plans() {
        let r = roots(&["/data"], &[], &["/repos"]);
        let repos = vec![repo("aaaa1111"), repo("bbbb2222")];
        let hooks = vec!["notify.sh".to_string()];
        let plan = plan_from_json(
            &json!({"name": "Docs", "repo": "aaaa1111", "paths": ["/data/docs/", "/data/docs"], "excludes": ["*.tmp"], "tags": ["t1", "t1"], "schedule": "@daily", "retention": {"keep_last": 3, "keep_within": "1y2m"}, "hooks": {"before": "notify.sh", "after": ""}, "replicas": ["bbbb2222"]}),
            "pppp0000",
            Some(&r),
            &repos,
            Some(&hooks),
        )
        .unwrap();
        assert_eq!(plan.paths, vec!["/data/docs"]);
        assert_eq!(plan.tag(), "qr-plan-pppp0000");
        assert_eq!(
            plan.retention.args(),
            vec![
                "--keep-last=3",
                "--keep-daily=7",
                "--keep-weekly=4",
                "--keep-monthly=12",
                "--keep-within=1y2m"
            ]
        );
        assert_eq!(plan.hooks.before, "notify.sh");
        let problems = plan_from_json(
            &json!({"name": "x", "repo": "zzzz9999", "paths": ["/etc", "rel"], "excludes": [""], "tags": ["qr-plan-x"], "retention": {"keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}, "hooks": {"before": "missing.sh"}, "replicas": ["zzzz9999"], "exclude_larger_than": "5Q"}),
            "pppp0000",
            Some(&r),
            &repos,
            Some(&hooks),
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                "repo_unknown",
                "path_outside_roots",
                "path_invalid",
                "pattern_invalid",
                "tag_invalid",
                "retention_empty",
                "hook_unknown",
                "replica_invalid",
                "format_invalid"
            ]
        );
        let unset = plan_from_json(
            &json!({"name": "x", "repo": "aaaa1111", "paths": ["/data"]}),
            "p",
            Some(&Roots::default()),
            &repos,
            None,
        )
        .unwrap_err();
        assert_eq!(codes(&unset), vec!["backup_roots_unset"]);
        let empty = plan_from_json(
            &json!({"name": "x", "repo": "aaaa1111", "paths": [], "hooks": 1, "retention": []}),
            "p",
            None,
            &repos,
            None,
        )
        .unwrap_err();
        assert_eq!(codes(&empty), vec!["required", "invalid_document", "invalid_document"]);
        let many = plan_from_json(
            &json!({"name": "x", "repo": "aaaa1111", "paths": "x", "tags": vec!["t"; 21]}),
            "p",
            None,
            &repos,
            None,
        )
        .unwrap_err();
        assert_eq!(codes(&many), vec!["not_list", "required", "too_many"]);
    }

    #[test]
    fn settings_and_urls() {
        let settings =
            settings_from_json(&json!({"notify_format": "gotify", "notify_language": "en", "max_concurrent": 2})).unwrap();
        assert_eq!(settings.notify_language, "en");
        let problems = settings_from_json(&json!({"notify_on": "sometimes", "max_concurrent": 9})).unwrap_err();
        assert_eq!(codes(&problems), vec!["choice_invalid", "number_range"]);
        assert_eq!(check_web_url(""), None);
        assert_eq!(check_web_url("https://ntfy.sh/topic"), None);
        assert_eq!(check_web_url("http://127.1/x"), Some("notify_address_forbidden"));
        assert_eq!(check_web_url("http://[::1]/x"), Some("notify_address_forbidden"));
        assert_eq!(check_web_url("ftp://x/"), Some("url_invalid"));
        assert_eq!(check_web_url("https://a b/"), Some("url_invalid"));
        assert!(check_secret("pässwörd"));
        assert!(!check_secret(&"x".repeat(MAX_SECRET + 1)));
    }

    #[test]
    fn whole_documents() {
        let config = Config {
            repos: vec![repo("aaaa1111")],
            plans: vec![
                plan_from_json(
                    &json!({"name": "p", "repo": "aaaa1111", "paths": ["/x"]}),
                    "pppp0000",
                    None,
                    &[repo("aaaa1111")],
                    None,
                )
                .unwrap(),
            ],
            remotes: vec![remote_from_json(&json!({"name": "r", "type": "b2"}), "rrrr0000", &[]).unwrap()],
            ..Config::default()
        };
        let (read, problems) = from_json(&config.to_json());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(read, config);
        let (read, problems) = from_json(
            &json!({"settings": {"max_concurrent": 0}, "repos": [{"id": "BAD"}, {"id": "aaaa1111", "name": "", "url": "/r"}], "plans": [{"id": "pppp0000"}], "remotes": [{"id": "rrrr0000", "name": "x", "type": "local"}]}),
        );
        assert_eq!(read, Config::default());
        assert_eq!(problems.len(), 7, "{problems:?}");
        assert_eq!(problems[0].field, "settings.max_concurrent");
        assert_eq!(problems[2].field, "repos.aaaa1111.name");
        assert_eq!(from_json(&json!(1)).1.len(), 1);
        let without = config.without_repo("aaaa1111");
        assert!(without.repos.is_empty());
        assert_eq!(config.remote_of_url("rclone:r:x").map(|r| r.id.as_str()), Some("rrrr0000"));
        assert_eq!(new_id().len(), 8);
    }
}
