//! The configuration: storages, backup plans and settings, and the only place their values are checked.
//!
//! Every value that reaches a restic command line, its environment or a path of the host goes
//! through here, and a problem is reported as {field, code, params}, translated as
//! error.<code> by the page. Nothing is fixed up silently.
//!
//! A storage is where backups go: a local folder, a restic REST server, or any backend of
//! rclone. Each plan has its own restic repository: a path inside a storage (and one more
//! for each replica). The repositories are not part of the document: they are derived from
//! the plans (Config::repos), so two plans never share one.
//!
//! What the core may touch is set by the environment, never by the page (a gateway taken
//! over can send any configuration):
//!
//! - BACKUP_ROOTS: the folders a plan may back up;
//! - RESTORE_ROOTS: the folders a restore may make a new folder in (never over existing
//!   files);
//! - RESTORE_INPLACE_ROOTS: the folders a restore may write over what is there (back
//!   where the files were, or into a folder chosen there);
//! - REPO_ROOTS: the folders a local storage may live in.
//!
//! Unset means none. Paths are compared once cleaned, and again, at run time, as real paths
//! (paths.rs), so a link cannot lead out of a root.
//!
//! Secrets (the global encryption key and the repositories' own, the secret options of the
//! storages, the notification address, the health check addresses) are not part of this
//! document: vault.rs keeps them, and the API takes them write-only.
//!
//! The encryption key: every repository uses the global key, unless own_key is set, and then
//! its own (vault).
//!
//! rclone storages take a type of providers.rs and only the options it lists (rclone.rs
//! writes rclone.conf from them). Never an option that names a program or a file of the host
//! (sftp's ssh, *_command, service_account_file, key_file...), nor the local, alias or union
//! types: as root, any of those would run a program or read or write any file for whoever
//! controls the configuration.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::consts::Env;
use crate::restoring::readable;
use crate::{containers, cron, notify, providers, random, text};

/// The secret options of a REST server storage: restic reads them from its environment.
pub const REST_ENV: &[&str] = &["RESTIC_REST_USERNAME", "RESTIC_REST_PASSWORD"];
/// The kinds of storage.
pub const STORAGE_KINDS: &[&str] = &["local", "rest", "rclone"];
/// The databases a plan can dump.
pub const DB_KINDS: &[&str] = &["postgresql", "mysql", "mariadb"];
/// Where a database runs: this machine (""), or a container of Docker or Podman.
pub const DB_RUNTIMES: &[&str] = &["", "docker", "podman"];
/// restic's compression modes.
const COMPRESSION: &[&str] = &["auto", "off", "max"];
/// The notification formats.
pub const NOTIFY_FORMATS: &[&str] = &["ntfy", "gotify", "json", "discord", "slack", "telegram", "email"];
/// How an email server is reached: TLS from the start (465), or STARTTLS, always required (587).
pub const EMAIL_SECURITY: &[&str] = &["tls", "starttls"];
/// Recipients of the emails, at most.
const MAX_EMAIL_TO: usize = 10;
/// The longest instance name.
const MAX_INSTANCE_NAME: usize = 60;
/// When the copies of quickrest's own state are made, by default: every night at 00:15.
pub const STATE_COPY_SCHEDULE: &str = "15 0 * * *";
/// When the summary of the week is sent where the notifications go: Mondays at 08:00.
pub const SUMMARY_SCHEDULE: &str = "0 8 * * 1";
/// How many copies of the state are kept, by default.
pub const STATE_COPIES: i64 = 14;
/// The most copies of the state kept.
const MAX_STATE_COPIES: i64 = 365;
/// The longest email address (RFC 5321).
const MAX_EMAIL: usize = 254;
/// When to notify.
const NOTIFY_ON: &[&str] = &["failure", "always", "never"];
/// The hooks of a plan, as its document names them (the order of Hooks).
const HOOK_KEYS: [&str; 5] = ["before", "after", "failure", "restore_before", "restore_after"];
/// The modes of the page ("" until one is chosen).
const UI_MODES: &[&str] = &["", "basic", "advanced"];
/// The languages of the notifications (those of the page).
// English only for now: the other translations come later.
pub const LANGUAGES: &[&str] = &["en"];
/// Heavy operations (backup, prune, check) at once on the whole node, by default.
const CONCURRENT: i64 = 4;
/// Heavy operations (backup, prune, check) at once on the whole node, at most.
const MAX_CONCURRENT: i64 = 64;
/// Heavy operations at once on one storage, at most.
const MAX_STORAGE_CONCURRENT: i64 = 32;
/// Parts of the path of a repository inside its storage, at most.
const MAX_REPO_DEPTH: usize = 16;
/// The longest part of that path.
const MAX_REPO_PART: usize = 128;
/// The longest name.
const MAX_NAME: usize = 80;
/// Paths of a plan, at most.
const MAX_PATHS: usize = 100;
/// The longest path.
pub const MAX_PATH: usize = 4096;
/// Containers and projects a plan names, at most.
const MAX_CONTAINERS: usize = 100;
/// What the containers of a plan do while their files are read (still.rs): they run on.
pub const RUN: &str = "run";
/// They are paused: they stand still, with what they have in memory.
pub const PAUSE: &str = "pause";
/// Those, and to be stopped.
const CONTAINERS_MEANWHILE: &[&str] = &[RUN, "stop", PAUSE];
/// For how many minutes they stand still at most, unless the plan says otherwise.
const CONTAINERS_MINUTES: i64 = 60;
/// The most of them: a day.
const MAX_CONTAINERS_MINUTES: i64 = 1440;
/// Exclude patterns of a plan, at most.
const MAX_EXCLUDES: usize = 500;
/// The longest exclude pattern.
const MAX_PATTERN: usize = 1024;
/// The problem of a pattern that cannot be one of what is left out.
const EXCLUDE_INVALID: &str = "exclude_invalid";
/// The groups of patterns a dry run counts apart, at most (the engine takes no more).
const APART_NAMES: usize = 8;
/// The patterns of such a group, at most.
const APART_PATTERNS: usize = 20;
/// Tags of a plan, at most.
const MAX_TAGS: usize = 20;
/// Retries of a backup, at most.
const MAX_RETRIES: i64 = 5;
/// The longest wait before a retry, in minutes.
const MAX_RETRY_DELAY: i64 = 24 * 60;
/// The longest random delay of a scheduled backup, in minutes.
pub const MAX_START_DELAY: i64 = 120;
/// The longest recovery point objective, in hours: a year, as long as the history is kept.
pub const MAX_RPO_HOURS: i64 = 8760;
/// For how many days a copy may lack something before somebody is told, unless the plan says otherwise: a month and some
/// days, for a disk that comes on the first Sunday of each month never to be late.
const COPY_DAYS: i64 = 35;
/// The most of them: a year.
const MAX_COPY_DAYS: i64 = 366;
/// The largest keep-* count.
const MAX_KEEP: i64 = 100_000;
/// The longest address.
const MAX_URL: usize = 1024;
/// The longest secret value.
pub const MAX_SECRET: usize = 4096;
/// The largest upload or download limit (KiB/s).
const MAX_RATE: i64 = 10_000_000;
/// The most connections restic may open to one storage (0 leaves restic's own: 2 for a
/// local folder, 5 for the others).
const MAX_CONNECTIONS: i64 = 64;
/// How long an operation waits at most for a storage it woke, in seconds.
const WAKE_WAIT_DEFAULT: i64 = 120;
const WAKE_WAIT_MIN: i64 = 10;
const WAKE_WAIT_MAX: i64 = 900;
/// The most a prune may rewrite in one run, in GiB (0: no limit).
const MAX_PRUNE_BUDGET: i64 = 100_000;
/// The pack sizes restic accepts, in MiB (0 leaves restic's own, 16).
const PACK_SIZE_MIN: i64 = 4;
const PACK_SIZE_MAX: i64 = 128;
/// Replicas of a plan, at most.
const MAX_REPLICAS: usize = 5;
/// The longest value of a plain rclone option.
const MAX_RCLONE_VALUE: usize = 1024;
/// Options the page offered once and no longer does, left out of a storage that has them
/// instead of refusing it. pin_host_key (sftp) trusts whatever key a server shows first.
const RETIRED_OPTIONS: &[&str] = &["pin_host_key"];
/// The longest value of a secret rclone option (a service account's JSON).
pub const MAX_RCLONE_SECRET: usize = 16384;
/// What every plan's snapshots are tagged with, so forget and copy touch only them.
pub const PLAN_TAG_PREFIX: &str = "qr-plan-";
/// When a plan tests a restore, unless it says otherwise.
pub const DEFAULT_VERIFY_SCHEDULE: &str = "@weekly";
/// The tags quickrest sets itself start with this: a plan cannot add one.
pub const RESERVED_TAG_PREFIX: &str = "qr-";
/// The tag of the snapshots that hold quickrest's configuration (recovery.rs).
pub const CONFIG_TAG: &str = "qr-config";
/// The tag of a pinned snapshot: no retention removes it, and it is not deleted by hand
/// until it is unpinned. It lives in the repository, so it outlives this install.
pub const PIN_TAG: &str = "qr-pin";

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
/// The name of a group of patterns counted apart.
static APART_NAME: LazyLock<Regex> = LazyLock::new(|| whole("[a-z0-9_]{1,32}"));
/// The name of a hook program.
pub static HOOK_NAME: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}"));
/// --exclude-larger-than.
static SIZE: LazyLock<Regex> = LazyLock::new(|| whole("[0-9]{1,12}[KMGT]?"));
/// --keep-within (never empty: Checker::pattern checks only a value given).
static WITHIN: LazyLock<Regex> = LazyLock::new(|| whole("(?:[0-9]{1,5}y)?(?:[0-9]{1,5}m)?(?:[0-9]{1,5}d)?(?:[0-9]{1,6}h)?"));
/// An email address: no space, quote, bracket or line break, one @, a domain with a dot.
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]{1,64}@[A-Za-z0-9](?:[A-Za-z0-9-]{0,62}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,62}[A-Za-z0-9])?)+",
    )
});
/// A host name or an IPv4 address.
static HOST: LazyLock<Regex> = LazyLock::new(|| whole(r"[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?"));
/// A database, a database user, a container: what a dump names, never an option (no leading -).
static DB_NAME: LazyLock<Regex> = LazyLock::new(|| whole(r"[A-Za-z0-9_][A-Za-z0-9_.@-]{0,127}"));
/// What a plan names of the containers of this machine: docker:NAME, or docker:PROJECT/* for all
/// those of a project of docker compose; the same with podman.
static CONTAINER: LazyLock<Regex> = LazyLock::new(|| {
    whole(&format!(
        r"(?:{}):{}(?:/\*)?",
        containers::RUNTIMES.join("|"),
        containers::NAME
    ))
});
/// A user of this machine a dump runs as (runuser).
static OS_USER: LazyLock<Regex> = LazyLock::new(|| whole("[a-z_][a-z0-9_-]{0,31}"));
/// Where a database server is: a host name, an IPv4 or IPv6 address, or the folder of its socket.
static DB_HOST: LazyLock<Regex> = LazyLock::new(|| whole(r"[A-Za-z0-9][A-Za-z0-9.:-]{0,252}|/[A-Za-z0-9._/-]{1,200}"));
/// --read-data-subset.
static SUBSET: LazyLock<Regex> =
    LazyLock::new(|| whole(r"[0-9]{1,3}(?:\.[0-9]{1,3})?%|[1-9][0-9]{0,4}/[1-9][0-9]{0,4}|\*/[1-9][0-9]{0,2}"));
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
/// The folders of a roots variable (BACKUP_ROOTS, RESTORE_ROOTS...), by ":", spaces or commas: absolute, cleaned, without
/// repeats. A comma that no "/" follows is of the name.
///
/// "/" stands for every path: allowed, since the administrator sets it in the
/// environment, but never a default.
pub fn parse_roots(text: Option<&str>) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    let text = text.unwrap_or_default().replace(':', " ").replace(",/", " /");
    for item in text.split_whitespace() {
        let Some(clean) = clean_path(item.trim_end_matches(',')) else {
            continue;
        };
        if !roots.contains(&clean) {
            roots.push(clean);
        }
    }
    roots
}

// ---------------------------
//   clean_path
// ---------------------------
/// An absolute path, cleaned; None when it is not one, has "." or ".." parts, control characters (C0, DEL and C1: in a log read in a terminal, U+009B starts an escape) or is too long.
pub fn clean_path(value: &str) -> Option<String> {
    if !value.starts_with('/') || value.len() > MAX_PATH || value.chars().any(char::is_control) {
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
/// The folders of BACKUP_ROOTS, RESTORE_ROOTS, RESTORE_INPLACE_ROOTS and REPO_ROOTS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// What a plan may back up.
    pub backup: Vec<String>,
    /// Where a restore may make a new folder.
    pub restore: Vec<String>,
    /// Where a restore may write over what is there.
    pub inplace: Vec<String>,
    /// Where a local repository may live.
    pub repo: Vec<String>,
}

// ---------------------------
//   Roots impl
// ---------------------------
impl Roots {
    /// Read the four variables.
    pub fn from_env(env: &Env) -> Self {
        let get = |name: &str| parse_roots(env.get(name).map(String::as_str));
        Self {
            backup: get("BACKUP_ROOTS"),
            restore: get("RESTORE_ROOTS"),
            inplace: get("RESTORE_INPLACE_ROOTS"),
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
//   maintenance_address_problem
// ---------------------------
/// The code of what is wrong with the address of a REST server for a maintenance, or None:
/// an http or https address, with no login in it (the login is typed each time).
pub fn maintenance_address_problem(address: &str) -> Option<&'static str> {
    if let Some(code) = check_location("rest", address, None) {
        return Some(code);
    }
    http_url(address)
        .is_none_or(|url| !url.username().is_empty() || url.password().is_some())
        .then_some("location_invalid")
}

// ---------------------------
//   login_of
// ---------------------------
/// An http(s) address without the login written in it (https://user:password@host/), and that
/// login's user and password as they are typed. None when there is none, or it is no text.
fn login_of(address: &str) -> Option<(String, String, String)> {
    let mut url = http_url(address)?;
    let typed = |part: &str| {
        let text = percent_encoding::percent_decode_str(part).decode_utf8();
        text.ok().map(std::borrow::Cow::into_owned)
    };
    let (user, password) = (typed(url.username())?, typed(url.password().unwrap_or_default())?);
    if user.is_empty() && password.is_empty() {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some((url.into(), user, password))
}

// ---------------------------
//   login_in_address
// ---------------------------
/// The address of a REST server without the login written in it (https://user:password@host/),
/// and that login as the secrets of REST_ENV that say the same. None when there is none, or
/// when it cannot be kept as a secret.
pub fn login_in_address(location: &str) -> Option<(String, BTreeMap<String, String>)> {
    let (bare, user, password) = login_of(location)?;
    let login: BTreeMap<String, String> = REST_ENV
        .iter()
        .zip([user, password])
        .filter(|(_, text)| !text.is_empty())
        .map(|(name, text)| ((*name).to_string(), text))
        .collect();
    login.values().all(|text| check_secret(text)).then_some((bare, login))
}

// ---------------------------
//   take_logins
// ---------------------------
/// Take out of a storage the logins written where everyone who logs in reads: in the address of
/// a REST or WebDAV server, in that of a proxy (which goes whole), in an option that was not kept
/// as a secret once (providers::MADE_SECRET). What is taken, as secrets to keep; None when no
/// login was there.
///
/// rclone gives a WebDAV server the login of its address only when the storage has no password
/// or token of its own (secret_names says so): with one, that login is of no use, and is dropped.
pub fn take_logins(storage: &mut Storage) -> Option<BTreeMap<String, String>> {
    if storage.kind == "rest" {
        let (location, login) = login_in_address(&storage.location)?;
        storage.location = location;
        return Some(login);
    }
    let mut taken = BTreeMap::new();
    let mut found = false;
    if storage.rclone_type == "webdav"
        && let Some((url, user, password)) = storage.options.get("url").and_then(|url| login_of(url))
        && !password.is_empty()
        && check_rclone_secret(&password)
        && text::printable(&user)
    {
        found = true;
        storage.options.insert("url".into(), url);
        if !storage
            .secret_names
            .iter()
            .any(|name| name == "pass" || name == "bearer_token")
        {
            if !user.is_empty() {
                storage.options.insert("user".into(), user);
            }
            taken.insert("pass".into(), password);
        }
    }
    let proxies = providers::PROXIES.iter().map(|name| (name, true));
    for (name, proxy) in proxies.chain(providers::MADE_SECRET.iter().map(|name| (name, false))) {
        let login = storage
            .options
            .get(*name)
            .is_some_and(|value| (!proxy || value.contains('@')) && check_rclone_secret(value));
        if login && let Some(value) = storage.options.remove(*name) {
            found = true;
            taken.insert((*name).to_string(), value);
        }
    }
    found.then_some(taken)
}

/// The problem of a saved secret whose server changed, when it is not typed again.
pub const SECRET_SERVER_CHANGED: &str = "secret_server_changed";

// ---------------------------
//   server_of
// ---------------------------
/// The server an address names (an http(s) address, or host:port): its name, and whether it is
/// spoken to in clear (http).
fn server_of(address: &str) -> (String, bool) {
    if let Some(url) = http_url(address.trim()) {
        return (url.host_str().unwrap_or_default().to_lowercase(), url.scheme() == "http");
    }
    let rest = address.trim().rsplit("://").next().unwrap_or_default();
    let place = rest.split('/').next().unwrap_or_default();
    let place = place.rsplit('@').next().unwrap_or_default();
    let name = match place.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() && (!name.contains(':') || name.ends_with(']')) => name,
        _ => place,
    };
    (name.trim_matches(['[', ']']).to_lowercase(), false)
}

// ---------------------------
//   same_server
// ---------------------------
/// Whether two addresses name the same server, on whatever port and path, and the second one
/// does not speak in clear where the first did not.
pub fn same_server(old: &str, new: &str) -> bool {
    let ((old, was_clear), (new, clear)) = (server_of(old), server_of(new));
    old == new && (was_clear || !clear)
}

// ---------------------------
//   same_storage_server
// ---------------------------
/// Whether the secrets saved for a storage would still go to the server they were given for,
/// once it is changed: else they are asked again (secret_server_changed), so that a password is
/// not sent where nobody meant to.
pub fn same_storage_server(old: &Storage, new: &Storage) -> bool {
    let option = |storage: &Storage, name: &str| storage.options.get(name).cloned().unwrap_or_default();
    let encrypted = |storage: &Storage| ["tls", "explicit_tls"].iter().any(|name| option(storage, name) == "true");
    old.kind == new.kind
        && old.rclone_type == new.rclone_type
        && same_server(&old.location, &new.location)
        && providers::SERVERS
            .iter()
            .all(|name| same_server(&option(old, name), &option(new, name)))
        && (encrypted(new) || !encrypted(old))
}

// ---------------------------
//   check_location
// ---------------------------
/// The code of what is wrong with where a local or REST storage is, or None.
///
/// local: an absolute folder, inside REPO_ROOTS (repo_roots None checks the form only:
/// reading config.json; the roots are checked again before every run). rest: an http or
/// https address (restic's REST server).
pub fn check_location(kind: &str, location: &str, repo_roots: Option<&[String]>) -> Option<&'static str> {
    const INVALID: Option<&str> = Some("location_invalid");
    if location.is_empty() || location.len() > MAX_URL || location.chars().any(char::is_control) {
        return INVALID;
    }
    match kind {
        "local" => {
            let Some(path) = clean_path(location) else { return INVALID };
            if path != location {
                // Kept as written: the check at run time compares the address itself.
                return INVALID;
            }
            match repo_roots {
                None => None,
                Some([]) => Some("repo_roots_unset"),
                Some(roots) if within(&path, roots) => None,
                Some(_) => Some("repo_outside_roots"),
            }
        }
        "rest" => match http_url(location) {
            Some(parsed) if parsed.query().is_none() && parsed.fragment().is_none() => None,
            _ => INVALID,
        },
        _ => INVALID,
    }
}

// ---------------------------
//   check_repo_path
// ---------------------------
/// The path of a repository inside its storage, cleaned ("a/b"), or the code of what is wrong.
///
/// Parts of letters, digits, spaces and "_.-@+", never starting with "." or "-" (no ".."
/// and nothing rclone or ssh could read as an option), at most MAX_REPO_DEPTH of them.
pub fn check_repo_path(path: &str) -> Result<String, &'static str> {
    let parts: Vec<&str> = path.split('/').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err("required");
    }
    let part_ok = |part: &str| {
        part.chars().count() <= MAX_REPO_PART
            && !part.starts_with(['.', '-'])
            && part.chars().all(|c| c.is_alphanumeric() || " _.-@+".contains(c))
    };
    if parts.len() > MAX_REPO_DEPTH || !parts.iter().all(|p| part_ok(p)) {
        return Err("repo_path_invalid");
    }
    Ok(parts.join("/"))
}

// ---------------------------
//   check_source_path
// ---------------------------
/// A clean folder of an rclone storage to back up from: its parts joined with "/", "" for the
/// top. Any printable name is allowed (folders of other people's systems are named freely),
/// but no "." or ".." part, and at most MAX_PATH characters.
pub fn check_source_path(path: &str) -> Result<String, &'static str> {
    if path.chars().count() > MAX_PATH || !text::printable(path) {
        return Err("source_path_invalid");
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == "." || *p == "..") {
        return Err("source_path_invalid");
    }
    Ok(parts.join("/"))
}

// ---------------------------
//   nested
// ---------------------------
/// Whether two clean repository paths are the same folder or one is inside the other.
fn nested(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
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

/// The options of a storage that say who logs in and what is trusted there, and not where its repositories are.
pub const OF_LOGIN: [&str; 8] = [
    "account",
    "client_id",
    "email",
    "host_keys",
    "http_proxy",
    "socks_proxy",
    "user",
    "username",
];

// ---------------------------
//   Storage
// ---------------------------
/// Where backups go. The values of its secret options are in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Storage {
    /// 8 letters and digits; also its name for rclone.
    pub id: String,
    /// Shown in the page.
    pub name: String,
    /// One of STORAGE_KINDS.
    pub kind: String,
    /// local: the folder; rest: the server's address; rclone: empty.
    pub location: String,
    /// rclone: a type of providers.rs; empty for the others.
    pub rclone_type: String,
    /// rclone: the plain options set, sorted.
    pub options: BTreeMap<String, String>,
    /// The secret options set (names only): rclone's, or REST_ENV for a REST server.
    pub secret_names: Vec<String>,
    /// Heavy operations at once on it.
    pub max_concurrent: i64,
    /// KiB/s, 0 for no limit.
    pub limit_upload: i64,
    /// KiB/s, 0 for no limit.
    pub limit_download: i64,
    /// "HH:MM", or "" (with limit_to): the limits hold only from this time of day to limit_to.
    pub limit_from: String,
    /// "HH:MM", or "" (with limit_from): the end of the window of the limits.
    pub limit_to: String,
    /// Connections restic opens to it at once, 0 for restic's own.
    pub connections: i64,
    /// The MAC address that wakes its machine (Wake-on-LAN) before an operation; "" for none.
    pub wake_mac: String,
    /// The IPv4 broadcast address the magic packet goes to; "" for 255.255.255.255.
    pub wake_broadcast: String,
    /// How long an operation waits at most for the woken machine to answer, in seconds.
    pub wake_wait: i64,
    /// rest (https) and rclone: PEM certificates trusted besides the system's (a server's own,
    /// or its authority's); "" for none. Not a secret.
    pub ca_cert: String,
    /// rest and rclone: the storage refuses deletions (a REST server started with
    /// --append-only, a bucket with Object Lock): QuickRest never forgets nor prunes there.
    pub append_only: bool,
    /// rest, append-only: the address of the same repositories where deletions are allowed
    /// (a second server without --append-only), offered for a maintenance; "" for none.
    pub maintenance_location: String,
    /// local: the UUID of the filesystem of the disk it is on, a disk plugged in when
    /// needed (a USB disk); "" for a folder always there.
    pub disk_uuid: String,
    /// With disk_uuid: back up the plans that write to it as soon as its disk is plugged in.
    pub on_plug: bool,
}

// ---------------------------
//   Storage impl
// ---------------------------
impl Storage {
    /// Take the login of another one at the same place: who logs in, which secrets that takes, what is trusted there.
    pub fn take_login(&mut self, of: &Self) {
        let of_login = |name: &str| OF_LOGIN.contains(&name);
        self.options.retain(|name, _| !of_login(name));
        let login = of.options.iter().filter(|(name, _)| of_login(name));
        self.options.extend(login.map(|(name, value)| (name.clone(), value.clone())));
        self.secret_names.clone_from(&of.secret_names);
        self.ca_cert.clone_from(&of.ca_cert);
    }

    /// Where its machine answers once awake: a REST server's address, or the host and port of an
    /// rclone storage on the network (SFTP, FTP, SMB, WebDAV); None for the others.
    pub fn wake_address(&self) -> Option<(String, u16)> {
        let from_url = |url: &str| {
            let (scheme, rest) = url.split_once("://")?;
            let authority = rest.split(['/', '?', '#']).next()?;
            let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
            let default = if scheme == "https" { 443 } else { 80 };
            if let Some(v6) = authority.strip_prefix('[') {
                let (host, after) = v6.split_once(']')?;
                let port = after.strip_prefix(':').map_or(Some(default), |p| p.parse().ok())?;
                return Some((host.to_string(), port));
            }
            match authority.rsplit_once(':') {
                Some((host, port)) => Some((host.to_string(), port.parse().ok()?)),
                None => Some((authority.to_string(), default)),
            }
        };
        match self.kind.as_str() {
            "rest" => from_url(&self.location),
            "rclone" if self.rclone_type == "webdav" => from_url(self.options.get("url")?),
            "rclone" => {
                let default = match self.rclone_type.as_str() {
                    "sftp" => 22,
                    "ftp" => 21,
                    "smb" => 445,
                    _ => return None,
                };
                let host = self.options.get("host")?.clone();
                let port = self.options.get("port").map_or(Some(default), |p| p.parse().ok())?;
                Some((host, port))
            }
            _ => None,
        }
        .filter(|(host, port)| !host.is_empty() && *port > 0)
    }

    /// The server it is on, by the name or the address it is reached at: a REST server's, or the
    /// one an rclone storage was given (SFTP, WebDAV, an S3 of one's own); "" when what it was
    /// given names none. None for a cloud, that rclone finds by itself, and for a folder.
    pub fn server(&self) -> Option<String> {
        if let Some((host, _)) = self.wake_address() {
            return Some(host);
        }
        let given = match self.kind.as_str() {
            "rest" => &self.location,
            "rclone" => ["endpoint", "url", "host", "api_url"]
                .iter()
                .find_map(|name| self.options.get(*name).filter(|value| !value.is_empty()))?,
            _ => return None,
        };
        // An address, or a name with or without its port.
        let address = if given.contains("://") {
            given.clone()
        } else {
            format!("https://{given}")
        };
        Some(crate::reach::Server::at(&address).map_or_else(String::new, |server| server.host))
    }

    /// What the first folder of a path in it is, when it is none to make as one likes: "bucket",
    /// "container", "share" (providers::Provider::first_folder); "" where any folder will do.
    pub fn first_folder(&self) -> &'static str {
        providers::find(&self.rclone_type).map_or("", |kind| kind.first_folder.as_str())
    }

    /// Whether what is deleted here is hidden instead: a key of Backblaze B2 that may not delete a file may
    /// hide it, and restic's own locks have to go from an append-only storage too.
    pub fn hides(&self) -> bool {
        self.append_only && self.rclone_type == "b2"
    }

    /// Its options as rclone has them.
    fn options_there(&self) -> BTreeMap<String, String> {
        let mut options = self.options.clone();
        if self.hides() {
            options.remove("hard_delete");
        }
        options
    }

    /// The variable that rclone reads an option of this storage from, before what rclone.conf says.
    pub fn rclone_variable(&self, option: &str) -> String {
        format!(
            "RCLONE_CONFIG_{}_{}",
            self.id.to_ascii_uppercase(),
            option.to_ascii_uppercase()
        )
    }

    /// What restic is given as the repository at path (clean) inside this storage.
    pub fn repo_url(&self, path: &str) -> String {
        match self.kind.as_str() {
            "local" => format!("{}/{path}", self.location.trim_end_matches('/')),
            "rest" => format!("rest:{}/{path}", self.location.trim_end_matches('/')),
            _ => format!("rclone:{}:{path}", self.id),
        }
    }

    /// The names of its secrets restic reads from its environment.
    pub fn env_names(&self) -> Vec<String> {
        if self.kind == "rest" {
            self.secret_names.clone()
        } else {
            Vec::new()
        }
    }
}

// ---------------------------
//   Repo
// ---------------------------
/// A restic repository: a plan's own, or one of its replicas. Derived from the plans, never saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Repo {
    /// The plan's ID, or the replica's.
    pub id: String,
    /// The plan it belongs to.
    pub plan: String,
    /// The storage it is in.
    pub storage: String,
    /// Shown in the page.
    pub name: String,
    /// What restic is given as the repository.
    pub url: String,
    /// False: the global encryption key; true: a key of its own (vault).
    pub own_key: bool,
    /// The storage's secrets restic reads from its environment.
    pub env_names: Vec<String>,
    /// auto, off or max.
    pub compression: String,
    /// The pack size restic aims at, in MiB; 0 for restic's own.
    pub pack_size: i64,
    /// Cron expressions (local time), empty for never.
    pub prune_schedule: String,
    /// The most a prune rewrites in one run, GiB; 0 for no limit.
    pub prune_budget: i64,
    /// When to check it.
    pub check_schedule: String,
    /// --read-data-subset of the scheduled check ("" reads the structure only; "*/m" reads the
    /// next of m slices each time, so the whole data over m checks).
    pub check_subset: String,
    /// When to test a restore of a few files of the newest snapshot (cron), empty for never.
    pub verify_schedule: String,
    /// KiB/s, 0 for no limit (the storage's).
    pub limit_upload: i64,
    /// KiB/s, 0 for no limit (the storage's).
    pub limit_download: i64,
    /// The window of the limits, "HH:MM" each, or both "" (the storage's).
    pub limit_from: String,
    /// The end of the window of the limits (the storage's).
    pub limit_to: String,
    /// Connections at once, 0 for restic's own (the storage's).
    pub connections: i64,
}

// ---------------------------
//   Remote
// ---------------------------
/// An rclone remote, as rclone.rs writes it: derived from an rclone storage, never saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Remote {
    /// The storage's ID.
    pub id: String,
    /// The name rclone and the repository addresses use: the storage's ID.
    pub name: String,
    /// A type of providers.rs.
    #[serde(rename = "type")]
    pub kind: String,
    /// The plain options set, sorted.
    pub options: BTreeMap<String, String>,
    /// The secret options set (names only).
    pub secret_names: Vec<String>,
    /// Its storage trusts certificates besides the system's (certs::file_of).
    pub ca_cert: bool,
}

// ---------------------------
//   Hooks
// ---------------------------
/// Names of programs of HOOKS_DIR run around a backup, and around a restore that puts
/// files back where they were; empty for none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Hooks {
    /// Before the backup; its failure stops it.
    pub before: String,
    /// After a successful backup.
    pub after: String,
    /// After a failed one.
    pub failure: String,
    /// Before a restore in place (to stop what uses the files); its failure stops it.
    pub restore_before: String,
    /// After a restore in place, however it ended (to start it again).
    pub restore_after: String,
}

// ---------------------------
//   Database
// ---------------------------
/// The database a plan dumps into its repository (its password is in the vault); kind ""
/// for a plan of folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Database {
    /// One of DB_KINDS, or "".
    pub kind: String,
    /// One of DB_RUNTIMES: "" runs the dump program of this machine, docker or podman the one
    /// in container.
    pub runtime: String,
    /// The container (docker, podman).
    pub container: String,
    /// The server: a host, or its socket's folder; "" for the program's own.
    pub host: String,
    /// Its port, 0 for the program's own.
    pub port: i64,
    /// The user the dump logs in as, "" for the program's own.
    pub user: String,
    /// The database, "" for all of them.
    pub name: String,
    /// The user of this machine (or of the container) the dump runs as, "" for root: a
    /// PostgreSQL server lets its own user in without a password.
    pub os_user: String,
    /// MySQL and MariaDB: dump the scheduled events too (--events). Off unless asked: the
    /// login then needs the EVENT privilege, and a dump without it fails.
    pub events: bool,
}

// ---------------------------
//   Database impl
// ---------------------------
impl Database {
    /// Whether the password saved for this database would still go to the same server, once it is
    /// changed to other (see same_storage_server).
    pub fn same_server(&self, other: &Self) -> bool {
        // This machine has several names, and the folder of a socket is one of them.
        let host = |db: &Self| {
            let host = db.host.trim().to_lowercase();
            let here = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") || host.starts_with('/');
            if here { String::new() } else { host }
        };
        (&self.kind, &self.runtime, &self.container) == (&other.kind, &other.runtime, &other.container)
            && host(self) == host(other)
    }

    /// Whether the plan dumps a database.
    pub fn is_set(&self) -> bool {
        !self.kind.is_empty()
    }

    /// The name of the dump in the snapshots: the same at every backup, so each finds its parent.
    pub fn file_name(&self) -> String {
        let name = if self.name.is_empty() { "all-databases" } else { &self.name };
        if self.container.is_empty() {
            format!("{}-{name}.sql", self.kind)
        } else {
            format!("{}-{}-{name}.sql", self.kind, self.container)
        }
    }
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
    /// The storage of its repository.
    pub storage: String,
    /// The path of its repository inside the storage ("a/b").
    pub path: String,
    /// False: the global encryption key; true: a key of its own (vault).
    pub own_key: bool,
    /// auto, off or max.
    pub compression: String,
    /// The pack size of its repositories, in MiB (PACK_SIZE_MIN to PACK_SIZE_MAX); 0 for
    /// restic's own. Larger packs mean fewer files, which suits cloud storages.
    pub pack_size: i64,
    /// When to prune its repositories (cron, local time), empty for never.
    pub prune_schedule: String,
    /// The most a prune rewrites in one run, in GiB (restic's --max-repack-size); 0 for no
    /// limit. A large rewrite is then spread over the next prunes.
    pub prune_budget: i64,
    /// When to check them.
    pub check_schedule: String,
    /// --read-data-subset of the scheduled check ("" reads the structure only; "*/m" reads the
    /// next of m slices each time, so the whole data over m checks).
    pub check_subset: String,
    /// When to test a restore of a few files of the newest snapshot (cron), empty for never.
    pub verify_schedule: String,
    /// A backup interrupted by a stop of quickrest is queued again at the next start.
    pub resume: bool,
    /// What to back up (folders of this machine); empty when source is set.
    pub paths: Vec<String>,
    /// The containers of this machine whose folders these are: docker:NAME, or docker:PROJECT/*
    /// for all those of a project; the same with podman. What is backed up is in paths; each
    /// backup looks whether these keep something that no plan backs up (containers::uncovered).
    pub containers: Vec<String>,
    /// What they do while their files are read: one of CONTAINERS_MEANWHILE. RUN without containers.
    pub containers_meanwhile: String,
    /// For how many minutes at most they stand still for that; 0 for as long as it takes.
    pub containers_minutes: i64,
    /// The rclone storage the plan backs up from, empty for folders of this machine. A backup
    /// first brings that folder into the plan's local copy (in STAGING_DIR), then backs up the copy.
    pub source: String,
    /// The folder inside that storage ("" for its top).
    pub source_path: String,
    /// Keep the local copy between backups, so only what changed is downloaded; false empties
    /// it after each backup (less space, everything downloaded each time).
    pub source_keep: bool,
    /// --exclude patterns.
    pub excludes: Vec<String>,
    /// --iexclude patterns.
    pub iexcludes: Vec<String>,
    /// --exclude-caches.
    pub exclude_caches: bool,
    /// --one-file-system.
    pub one_file_system: bool,
    /// Read the folders from a snapshot of their filesystem (ZFS, btrfs) taken just before.
    pub fs_snapshot: bool,
    /// The database it dumps instead of folders (kind "" for none).
    pub database: Database,
    /// --exclude-larger-than.
    pub exclude_larger_than: String,
    /// Tags of its snapshots, besides the plan's own.
    pub tags: Vec<String>,
    /// A cron expression, empty for manual only.
    pub schedule: String,
    /// A run missed while quickrest was stopped is made at the next start (within a day).
    pub run_missed: bool,
    /// A scheduled backup starts after a random delay of up to this many minutes, so plans
    /// scheduled at the same minute do not all start at once; 0 starts on the minute.
    pub start_delay: i64,
    /// The recovery point objective: the most hours of changes the plan may lose, that is the
    /// oldest its newest good backup may be; 0 for none.
    pub rpo_hours: i64,
    /// For how many days a copy may lack something before it is behind (copies.rs); 0 for never.
    pub copy_days: i64,
    /// Its backups (restic, and the copies to its replicas) run at low priority.
    pub low_priority: bool,
    /// Each request of rclone to its storages is in the extended log of its operations.
    pub log_requests: bool,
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
    pub replicas: Vec<Replica>,
    /// Whether the schedule runs.
    pub enabled: bool,
}

// ---------------------------
//   latest_filter
// ---------------------------
/// The option that makes restic's "latest" the plan's newest snapshot (not the newest of the
/// repository, which may be a configuration snapshot); none for a snapshot ID.
pub fn latest_filter(snapshot: &str, plan_id: &str) -> Option<String> {
    (snapshot == "latest").then(|| format!("--tag={PLAN_TAG_PREFIX}{plan_id}"))
}

// ---------------------------
//   Replica
// ---------------------------
/// A second repository of a plan, on another storage (or another path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Replica {
    /// 8 letters and digits: the ID of its repository.
    pub id: String,
    /// The storage.
    pub storage: String,
    /// The path inside it.
    pub path: String,
    /// False: the global encryption key; true: a key of its own (vault).
    pub own_key: bool,
}

// ---------------------------
//   Plan impl
// ---------------------------
impl Plan {
    /// The tag of this plan's snapshots.
    pub fn tag(&self) -> String {
        format!("{PLAN_TAG_PREFIX}{}", self.id)
    }

    /// The folders it reads and what it leaves out of them.
    pub fn sources(&self) -> Sources {
        Sources {
            paths: self.paths.clone(),
            excludes: self.excludes.clone(),
            iexcludes: self.iexcludes.clone(),
            exclude_caches: self.exclude_caches,
            one_file_system: self.one_file_system,
            exclude_larger_than: self.exclude_larger_than.clone(),
        }
    }

    /// (repository ID, storage, path, own_key) of its own repository, then of each replica.
    pub fn places(&self) -> Vec<(&str, &str, &str, bool)> {
        let mut places = vec![(self.id.as_str(), self.storage.as_str(), self.path.as_str(), self.own_key)];
        places.extend(
            self.replicas
                .iter()
                .map(|r| (r.id.as_str(), r.storage.as_str(), r.path.as_str(), r.own_key)),
        );
        places
    }
}

// ---------------------------
//   Settings
// ---------------------------
/// Settings of the whole application; the notification address is in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// The name of this install, shown in the page and in front of its notifications; empty for none.
    pub instance_name: String,
    /// One of NOTIFY_FORMATS.
    pub notify_format: String,
    /// failure, always or never.
    pub notify_on: String,
    /// One of LANGUAGES.
    pub notify_language: String,
    /// Whether a notification says why in full: which folder or file, what the server answered.
    pub notify_details: bool,
    /// Whether each backup whose retention is about to delete snapshots is told (delayed deletions); what is out of
    /// the ordinary always is (alerts.rs).
    pub notify_deletions: bool,
    /// Heavy operations at once on the whole node.
    pub max_concurrent: i64,
    /// The email server (format "email"); its password is in the vault.
    pub email_host: String,
    /// Its port.
    pub email_port: i64,
    /// One of EMAIL_SECURITY.
    pub email_security: String,
    /// The user name on it, empty to send without logging in.
    pub email_user: String,
    /// The sender's address.
    pub email_from: String,
    /// The recipients.
    pub email_to: Vec<String>,
    /// When a copy of quickrest's own state is made in its folder (cron), empty for never.
    pub state_copy_schedule: String,
    /// How many of those copies are kept; 0 makes none.
    pub state_copies: i64,
    /// When a summary of the last week is sent where the notifications go (cron), empty for never.
    pub summary_schedule: String,
    /// How long a deletion of snapshots waits, in hours, kept until then if someone wants
    /// (deletions.rs); 0 deletes at once.
    pub delete_delay: i64,
    /// How long a file prepared for download is kept, in hours (archives.rs).
    pub archive_hours: i64,
    /// How much the page shows: "basic" (the essentials, safe defaults for the rest),
    /// "advanced" (every option), or "" until chosen at the first login.
    pub ui_mode: String,
}

// ---------------------------
//   Settings impl
// ---------------------------
impl Settings {
    /// Whether the email password saved would still go to the same server, once these are changed
    /// to other (see same_storage_server). Without a server it goes nowhere.
    pub fn same_mail_server(&self, other: &Self) -> bool {
        other.email_host.is_empty() || self.email_host.eq_ignore_ascii_case(&other.email_host)
    }
}

// ---------------------------
//   Settings Default
// ---------------------------
impl Default for Settings {
    /// ntfy, on failure, in English, four at a time; email over TLS on 465; a copy of the
    /// state every night, the last 14 kept.
    fn default() -> Self {
        Self {
            instance_name: String::new(),
            notify_format: "ntfy".into(),
            notify_on: "failure".into(),
            notify_language: "en".into(),
            notify_details: true,
            notify_deletions: true,
            max_concurrent: CONCURRENT,
            email_host: String::new(),
            email_port: 465,
            email_security: "tls".into(),
            email_user: String::new(),
            email_from: String::new(),
            email_to: Vec::new(),
            state_copy_schedule: STATE_COPY_SCHEDULE.into(),
            state_copies: STATE_COPIES,
            summary_schedule: SUMMARY_SCHEDULE.into(),
            delete_delay: 0,
            archive_hours: crate::archives::HOURS,
            ui_mode: String::new(),
        }
    }
}

// ---------------------------
//   Config
// ---------------------------
/// The whole configuration document, and what is derived from it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The settings.
    pub settings: Settings,
    /// The storages.
    pub storages: Vec<Storage>,
    /// The plans.
    pub plans: Vec<Plan>,
    /// The repositories of the plans (derived: Config::derive).
    pub repos: Vec<Repo>,
    /// The rclone remotes of the rclone storages (derived).
    pub remotes: Vec<Remote>,
}

// ---------------------------
//   Config impl
// ---------------------------
impl Config {
    /// A configuration of these parts, with what derives from them.
    pub fn new(settings: Settings, storages: Vec<Storage>, plans: Vec<Plan>) -> Self {
        let mut config = Self {
            settings,
            storages,
            plans,
            repos: Vec::new(),
            remotes: Vec::new(),
        };
        config.derive();
        config
    }

    /// Build the repositories and the rclone remotes again from the storages and the plans.
    pub fn derive(&mut self) {
        self.remotes = self
            .storages
            .iter()
            .filter(|s| s.kind == "rclone")
            .map(|s| Remote {
                id: s.id.clone(),
                name: s.id.clone(),
                kind: s.rclone_type.clone(),
                options: s.options_there(),
                secret_names: s.secret_names.clone(),
                ca_cert: !s.ca_cert.is_empty(),
            })
            .collect();
        let mut repos = Vec::new();
        for plan in &self.plans {
            for (index, (id, storage_id, path, own_key)) in plan.places().into_iter().enumerate() {
                let Some(storage) = self.storage(storage_id) else { continue };
                let name = if index == 0 {
                    plan.name.clone()
                } else {
                    format!("{} → {}", plan.name, storage.name)
                };
                repos.push(Repo {
                    id: id.to_string(),
                    plan: plan.id.clone(),
                    storage: storage.id.clone(),
                    name,
                    url: storage.repo_url(path),
                    own_key,
                    env_names: storage.env_names(),
                    compression: plan.compression.clone(),
                    pack_size: plan.pack_size,
                    prune_schedule: plan.prune_schedule.clone(),
                    prune_budget: plan.prune_budget,
                    check_schedule: plan.check_schedule.clone(),
                    check_subset: plan.check_subset.clone(),
                    verify_schedule: plan.verify_schedule.clone(),
                    limit_upload: storage.limit_upload,
                    limit_download: storage.limit_download,
                    limit_from: storage.limit_from.clone(),
                    limit_to: storage.limit_to.clone(),
                    connections: storage.connections,
                });
            }
        }
        self.repos = repos;
    }

    /// The repository with this ID.
    pub fn repo(&self, id: &str) -> Option<&Repo> {
        self.repos.iter().find(|r| r.id == id)
    }

    /// The plan with this ID.
    pub fn plan(&self, id: &str) -> Option<&Plan> {
        self.plans.iter().find(|p| p.id == id)
    }

    /// The storage with this ID.
    pub fn storage(&self, id: &str) -> Option<&Storage> {
        self.storages.iter().find(|s| s.id == id)
    }

    /// The rclone remote with this ID.
    pub fn remote(&self, id: &str) -> Option<&Remote> {
        self.remotes.iter().find(|r| r.id == id)
    }

    /// Whether an ID is taken by a storage, a plan or a replica.
    pub fn taken(&self, id: &str) -> bool {
        self.storage(id).is_some() || self.plans.iter().any(|p| p.places().iter().any(|(r, ..)| *r == id))
    }

    /// What config.json holds: no secret, nothing derived.
    pub fn to_json(&self) -> Value {
        json!({"version": 2, "settings": self.settings, "storages": self.storages, "plans": self.plans})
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
        if !value.is_empty()
            && let Err(err) = cron::parse(&value)
        {
            self.problems.push(Problem {
                field: format!("{}{key}", self.prefix),
                code: err.code.to_string(),
                params: err.params,
            });
            return String::new();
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
//   storage_from_json
// ---------------------------
/// A storage from the page's document (secret values apart), or its problems.
///
/// roots None checks no root (reading config.json: the roots are checked again before
/// every run).
pub fn storage_from_json(data: &Value, id: &str, roots: Option<&Roots>) -> Result<Storage, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let name = check.text("name", "", true, MAX_NAME);
    let kind = check.choice("kind", "", STORAGE_KINDS);
    if kind.is_empty() {
        if !check.problems.iter().any(|p| p.field == "kind") {
            check.problem("kind", "required", Value::Null);
        }
        return Err(check.problems);
    }
    let location = match data.get("location") {
        Some(Value::String(location)) => location.trim().to_string(),
        _ => String::new(),
    };
    let (mut rclone_type, mut options) = (String::new(), BTreeMap::new());
    let secret_names = if kind == "rclone" {
        if !location.is_empty() {
            check.problem("location", "location_invalid", Value::Null);
        }
        let wanted = data.get("rclone_type").and_then(Value::as_str).unwrap_or_default();
        let Some(provider) = providers::find(wanted) else {
            check.problem("rclone_type", "choice_invalid", json!({"choices": providers::kinds()}));
            return Err(check.problems);
        };
        rclone_type = wanted.to_string();
        options = rclone_options(data, &provider.plain(), &mut check);
        if rclone_type == "sftp" {
            host_keys_of(&mut options, &mut check);
        }
        let mut names = secret_names_of(&mut check, &provider.secrets());
        // A proxy given in clear takes the place of the one saved with its login.
        names.retain(|name| !options.contains_key(name));
        names
    } else {
        if let Some(code) = check_location(&kind, &location, roots.map(|r| r.repo.as_slice())) {
            check.problem("location", code, Value::Null);
        }
        if data
            .get("options")
            .is_some_and(|o| o.as_object().is_none_or(|o| !o.is_empty()))
        {
            check.problem("options", "option_not_allowed", Value::Null);
        }
        let allowed: &[&str] = if kind == "rest" { REST_ENV } else { &[] };
        secret_names_of(&mut check, allowed)
    };
    let default_concurrent = if kind == "local" { 4 } else { 2 };
    let (limit_from, limit_to) = limit_window_of(&mut check);
    let wake_mac = check.text("wake_mac", "", false, 17).to_ascii_lowercase();
    if !wake_mac.is_empty() && crate::wake::parse_mac(&wake_mac).is_none() {
        check.problem("wake_mac", "mac_invalid", Value::Null);
    }
    let wake_broadcast = check.text("wake_broadcast", "", false, 15);
    if !wake_broadcast.is_empty() && wake_broadcast.parse::<std::net::Ipv4Addr>().is_err() {
        check.problem("wake_broadcast", "ipv4_invalid", Value::Null);
    }
    let ca_cert = ca_cert_of(&mut check, &kind, &location);
    // A folder of this machine refuses nothing to root: only a server can keep what it got.
    let append_only = check.flag("append_only", false);
    if append_only && kind == "local" {
        check.problem("append_only", "append_only_not_here", Value::Null);
    }
    let maintenance_location = check.text("maintenance_location", "", false, MAX_URL);
    if !maintenance_location.is_empty() {
        if kind != "rest" {
            check.problem("maintenance_location", "location_invalid", Value::Null);
        } else if let Some(code) = maintenance_address_problem(&maintenance_location) {
            check.problem("maintenance_location", code, Value::Null);
        }
    }
    // A disk plugged in when needed is a folder of this machine, found by its filesystem's UUID.
    let disk_uuid = check.text("disk_uuid", "", false, 64);
    if !disk_uuid.is_empty() && (kind != "local" || !crate::disks::uuid_valid(&disk_uuid)) {
        check.problem("disk_uuid", "disk_uuid_invalid", Value::Null);
    }
    let on_plug = check.flag("on_plug", true) && !disk_uuid.is_empty();
    let storage = Storage {
        id: id.to_string(),
        name,
        location: if kind == "rclone" { String::new() } else { location },
        kind,
        rclone_type,
        options,
        secret_names,
        max_concurrent: check.number("max_concurrent", default_concurrent, 1, MAX_STORAGE_CONCURRENT),
        limit_upload: check.number("limit_upload", 0, 0, MAX_RATE),
        limit_download: check.number("limit_download", 0, 0, MAX_RATE),
        limit_from,
        limit_to,
        connections: check.number("connections", 0, 0, MAX_CONNECTIONS),
        wake_mac,
        wake_broadcast,
        wake_wait: check.number("wake_wait", WAKE_WAIT_DEFAULT, WAKE_WAIT_MIN, WAKE_WAIT_MAX),
        ca_cert,
        append_only,
        maintenance_location,
        disk_uuid,
        on_plug,
    };
    if check.problems.is_empty() {
        Ok(storage)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   ca_cert_of
// ---------------------------
/// The certificates a storage trusts, as PEM text written again (only the certificates): none
/// for a local folder, and for a REST server only at an https address.
fn ca_cert_of(check: &mut Checker<'_>, kind: &str, location: &str) -> String {
    let text = match check.data.get("ca_cert") {
        None | Some(Value::Null) => return String::new(),
        Some(Value::String(text)) => text.trim(),
        Some(_) => {
            check.problem("ca_cert", "not_text", Value::Null);
            return String::new();
        }
    };
    if text.is_empty() {
        return String::new();
    }
    let code = match kind {
        "local" => Some("cert_not_here"),
        "rest" if !location.starts_with("https://") => Some("cert_needs_https"),
        _ => None,
    };
    let parsed = code.map_or_else(|| crate::certs::parse(text), Err);
    match parsed {
        Ok(certs) => crate::certs::to_pem(&certs),
        Err(code) => {
            check.problem("ca_cert", code, Value::Null);
            String::new()
        }
    }
}

// ---------------------------
//   limit_window_of
// ---------------------------
/// The window of a storage's limits: two different "HH:MM" times, or both empty (always).
fn limit_window_of(check: &mut Checker<'_>) -> (String, String) {
    let from = check.text("limit_from", "", false, 5);
    let to = check.text("limit_to", "", false, 5);
    if from.is_empty() && to.is_empty() {
        return (from, to);
    }
    let mut good = true;
    for (key, value) in [("limit_from", &from), ("limit_to", &to)] {
        if clock_minutes(value).is_none() {
            check.problem(key, "time_invalid", Value::Null);
            good = false;
        }
    }
    if good && from == to {
        check.problem("limit_to", "window_empty", Value::Null);
        good = false;
    }
    if good { (from, to) } else { (String::new(), String::new()) }
}

// ---------------------------
//   clock_minutes
// ---------------------------
/// The minutes since midnight of a time of day written "HH:MM" (24 hours).
pub fn clock_minutes(text: &str) -> Option<u32> {
    let (hours, minutes) = text.split_once(':')?;
    if hours.len() != 2 || minutes.len() != 2 || !(hours.bytes().chain(minutes.bytes())).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

// ---------------------------
//   Limits
// ---------------------------
/// The speed limits of a run: restic's own, fixed for the whole run, and the timetable rclone
/// follows while it runs (RCLONE_BWLIMIT), which changes the limit at the window's edges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    /// KiB/s, 0 for none.
    pub upload: i64,
    /// KiB/s, 0 for none.
    pub download: i64,
    /// rclone's --bwlimit timetable, "" for none.
    pub rclone: String,
}

// ---------------------------
//   limits_now
// ---------------------------
/// The limits of a run that starts at minute now of the day, on a repository of the storage.
///
/// Without a window the limits always hold, as restic's. With one, an rclone storage gets a
/// timetable rclone follows while it runs (a long backup slows down when the window opens and
/// speeds up when it closes); restic alone cannot change its limits once started, so on the
/// other kinds the limits hold for a whole run that starts inside the window, and not at all
/// for one that starts outside it.
pub fn limits_now(repo: &Repo, now: u32) -> Limits {
    let (Some(from), Some(to)) = (clock_minutes(&repo.limit_from), clock_minutes(&repo.limit_to)) else {
        return Limits {
            upload: repo.limit_upload,
            download: repo.limit_download,
            rclone: String::new(),
        };
    };
    if repo.limit_upload == 0 && repo.limit_download == 0 {
        return Limits::default();
    }
    if repo.url.starts_with("rclone:") {
        let rate = |kib: i64| if kib > 0 { format!("{kib}K") } else { "off".to_string() };
        return Limits {
            upload: 0,
            download: 0,
            rclone: format!(
                "{},{}:{} {},off",
                repo.limit_from,
                rate(repo.limit_upload),
                rate(repo.limit_download),
                repo.limit_to
            ),
        };
    }
    let inside = if from < to {
        (from..to).contains(&now)
    } else {
        now >= from || now < to
    };
    if inside {
        Limits {
            upload: repo.limit_upload,
            download: repo.limit_download,
            rclone: String::new(),
        }
    } else {
        Limits::default()
    }
}

// ---------------------------
//   download_limit
// ---------------------------
/// rclone's --bwlimit for a download from the storage: its download limit, only inside its
/// window when it has one (a timetable rclone follows while it runs); "" for none.
pub fn download_limit(storage: &Storage) -> String {
    if storage.limit_download <= 0 {
        return String::new();
    }
    if storage.limit_from.is_empty() {
        format!("{}K", storage.limit_download)
    } else {
        format!("{},{}K {},off", storage.limit_from, storage.limit_download, storage.limit_to)
    }
}

// ---------------------------
//   connections_option
// ---------------------------
/// restic's "-o" option for the connections to a repository at url, or None for restic's own.
pub fn connections_option(url: &str, connections: i64) -> Option<String> {
    if connections <= 0 {
        return None;
    }
    let backend = if url.starts_with("rclone:") {
        "rclone"
    } else if url.starts_with("rest:") {
        "rest"
    } else {
        "local"
    };
    Some(format!("{backend}.connections={connections}"))
}

// ---------------------------
//   rclone_options
// ---------------------------
/// The plain options of an rclone storage's document, only those of plain; problems go to check.
fn rclone_options(data: &Map<String, Value>, plain: &[&str], check: &mut Checker<'_>) -> BTreeMap<String, String> {
    let mut options = BTreeMap::new();
    match data.get("options") {
        None => {}
        Some(Value::Object(raw)) => {
            for (key, value) in raw {
                let field = format!("options.{}", text::clip(key, 64));
                // No longer offered, and saved by nobody's choice of today: left out, the storage kept.
                if RETIRED_OPTIONS.contains(&key.as_str()) {
                    continue;
                }
                if !plain.contains(&key.as_str()) {
                    check.problem(&field, "option_not_allowed", Value::Null);
                    continue;
                }
                // A server's keys are longer than any other value, and checked as keys.
                let limit = if key == crate::hostkeys::OPTION {
                    crate::hostkeys::MAX_TEXT
                } else {
                    MAX_RCLONE_VALUE
                };
                match value.as_str() {
                    Some(value) if value.chars().count() <= limit && text::printable(value) => {
                        if !value.trim().is_empty() {
                            options.insert(key.clone(), value.trim().to_string());
                        }
                    }
                    _ => check.problem(&field, "text_invalid", json!({"limit": limit})),
                }
            }
        }
        Some(_) => check.problem("options", "invalid_document", Value::Null),
    }
    options
}

// ---------------------------
//   host_keys_of
// ---------------------------
/// Check the host keys of an SFTP storage's options and write them again as rclone reads
/// them (hostkeys.rs): a value rclone could not read would stop every use of the storage.
fn host_keys_of(options: &mut BTreeMap<String, String>, check: &mut Checker<'_>) {
    let Some(text) = options.get(crate::hostkeys::OPTION) else {
        return;
    };
    match crate::hostkeys::parse(text) {
        Ok(keys) if keys.is_empty() => {
            options.remove(crate::hostkeys::OPTION);
        }
        Ok(keys) => {
            options.insert(crate::hostkeys::OPTION.into(), crate::hostkeys::to_option(&keys));
        }
        Err(code) => check.problem(&format!("options.{}", crate::hostkeys::OPTION), code, Value::Null),
    }
}

// ---------------------------
//   secret_names_of
// ---------------------------
/// The names in the document's secret_names, only those of allowed, without repeats.
fn secret_names_of(check: &mut Checker<'_>, allowed: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for item in check.items("secret_names", allowed.len().max(1)) {
        match item.as_str() {
            Some(key) if allowed.contains(&key) => {
                if !names.iter().any(|n| n == key) {
                    names.push(key.to_string());
                }
            }
            _ => check.problem(&format!("secrets.{}", short(item, 64)), "option_not_allowed", Value::Null),
        }
    }
    names
}

// ---------------------------
//   check_rclone_secret
// ---------------------------
/// Whether a value of a secret rclone option may be kept: printable, one line (rclone.conf is INI), not too long.
pub fn check_rclone_secret(value: &str) -> bool {
    value.chars().count() <= MAX_RCLONE_SECRET && text::printable(value)
}

// ---------------------------
//   rclone_secret_value
// ---------------------------
/// The secret rclone options that rclone reads on one line, each line break written \n
/// (backend, option): an SFTP server's private key, which rclone unquotes as Go does.
const ONE_LINE_SECRETS: &[(&str, &str)] = &[("sftp", "key_pem")];

/// The secret rclone options that hold JSON, in whichever backend has them: an OAuth token,
/// a Google service account's key, a Box app's config.json. Pasted from a file, the JSON
/// spans lines.
const JSON_SECRETS: &[&str] = &["token", "service_account_credentials", "config_credentials"];

/// A secret option of an rclone backend as it is kept; rclone.conf cannot hold a value of
/// more than one line. A private key pasted as it is spans lines, which rclone reads on one
/// line, each line break written \n: it is put that way, each line without the spaces around
/// it, the empty lines before and after it dropped (one inside, as after the headers of an
/// encrypted key, stays). JSON of an object that spans lines is put on one line, as
/// json_on_one_line says. A value already on one line (rclone's own form), one of only
/// empty lines, one that is not what its option holds, and any other option are kept as
/// given (and a value of more lines is refused).
pub fn rclone_secret_value(rclone_type: &str, name: &str, value: &str) -> String {
    if !text::multiline(value) {
        return value.to_string();
    }
    if JSON_SECRETS.contains(&name) {
        return json_on_one_line(value).unwrap_or_else(|| value.to_string());
    }
    if !ONE_LINE_SECRETS.contains(&(rclone_type, name)) {
        return value.to_string();
    }
    let unix = value.replace("\r\n", "\n");
    let lines: Vec<&str> = unix.split(text::line_break).map(str::trim).collect();
    let Some(first) = lines.iter().position(|line| !line.is_empty()) else {
        return value.to_string();
    };
    let last = lines.iter().rposition(|line| !line.is_empty()).unwrap_or(first);
    lines[first..=last].join("\\n")
}

/// JSON of an object on one line: the spaces and line breaks between its parts dropped,
/// nothing else changed (the order of the keys, the numbers, the strings and their escapes
/// stay as written). None when the text is not JSON of an object.
fn json_on_one_line(text: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Map<String, Value>>(text).ok()?;
    let mut line = String::with_capacity(text.len());
    let (mut inside, mut escaped) = (false, false);
    for c in text.chars() {
        if inside {
            line.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                inside = false;
            }
        } else if !matches!(c, ' ' | '\t' | '\n' | '\r') {
            // Outside strings, JSON's own spaces are these four, and only these.
            inside = c == '"';
            line.push(c);
        }
    }
    Some(line)
}

// ---------------------------
//   Sources
// ---------------------------
/// The folders of this machine a plan reads and what it leaves out of them: what a backup
/// and a dry run are both given, so that the two cannot differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    /// The folders, each inside the backup roots.
    pub paths: Vec<String>,
    /// The patterns left out.
    pub excludes: Vec<String>,
    /// The patterns left out whatever their case.
    pub iexcludes: Vec<String>,
    /// Whether a folder marked as a cache (CACHEDIR.TAG) is left out.
    pub exclude_caches: bool,
    /// Whether the other filesystems mounted below the folders are left out.
    pub one_file_system: bool,
    /// The size above which a file is left out, or empty.
    pub exclude_larger_than: String,
}

// ---------------------------
//   Sources impl
// ---------------------------
impl Sources {
    /// The arguments of restic that leave out what the plan leaves out.
    pub fn filter_args(&self) -> Vec<String> {
        let mut args: Vec<String> = self.excludes.iter().map(|p| format!("--exclude={p}")).collect();
        args.extend(self.iexcludes.iter().map(|p| format!("--iexclude={p}")));
        if self.exclude_caches {
            args.push("--exclude-caches".into());
        }
        if self.one_file_system {
            args.push("--one-file-system".into());
        }
        if !self.exclude_larger_than.is_empty() {
            args.push(format!("--exclude-larger-than={}", self.exclude_larger_than));
        }
        args
    }
}

// ---------------------------
//   folders_of
// ---------------------------
/// The folders of a plan's document (paths): each a clean absolute path inside the backup
/// roots (when roots are given), none twice; at least one is required.
fn folders_of(check: &mut Checker<'_>, roots: Option<&Roots>) -> Vec<String> {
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
    paths
}

// ---------------------------
//   containers_of
// ---------------------------
/// The containers a plan's document names, none twice (Plan::containers).
fn containers_of(check: &mut Checker<'_>) -> Vec<String> {
    let mut containers: Vec<String> = Vec::new();
    for raw in check.items("containers", MAX_CONTAINERS) {
        match raw.as_str() {
            Some(name) if CONTAINER.is_match(name) => {
                if !containers.iter().any(|known| known == name) {
                    containers.push(name.to_string());
                }
            }
            _ => check.problem("containers", "container_invalid", json!({"container": short(raw, 64)})),
        }
    }
    containers
}

// ---------------------------
//   patterns_of
// ---------------------------
/// The patterns a plan's document leaves out (excludes, then iexcludes), each a short printable text.
fn patterns_of(check: &mut Checker<'_>) -> [Vec<String>; 2] {
    let mut patterns: [Vec<String>; 2] = [Vec::new(), Vec::new()];
    for (index, key) in ["excludes", "iexcludes"].iter().enumerate() {
        for raw in check.items(key, MAX_EXCLUDES) {
            match raw.as_str() {
                Some(text_) if pattern_ok(text_) => patterns[index].push(text_.trim().to_string()),
                _ => check.problem(key, EXCLUDE_INVALID, json!({"pattern": short(raw, 200)})),
            }
        }
    }
    patterns
}

// ---------------------------
//   unread_patterns
// ---------------------------
/// The patterns of what is left out that restic cannot read, each a problem of its field: it refuses every backup for
/// one. Said when they are written, and not at the first backup. A plan that is there already is not asked: what it
/// does with its patterns only restic can say.
#[must_use]
pub fn unread_patterns(excludes: &[String], iexcludes: &[String]) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (field, patterns) in [("excludes", excludes), ("iexcludes", iexcludes)] {
        for pattern in patterns.iter().filter(|pattern| !readable(pattern)) {
            let told = json!({"pattern": text::clip(pattern, 200)});
            problems.push(Problem::new(field, EXCLUDE_INVALID, told));
        }
    }
    problems
}

// ---------------------------
//   apart_from_json
// ---------------------------
/// The groups of patterns a dry run counts apart, by name (apart: {name: [pattern, ...]}):
/// APART_NAMES of them at most, each with some patterns, short printable texts as the excludes
/// are. One that takes back what others match ("!...") says something only among all of them:
/// it is refused.
pub fn apart_from_json(data: &Value) -> Result<Vec<(String, Vec<String>)>, Vec<Problem>> {
    let bad = |params: Value| vec![Problem::new("apart", EXCLUDE_INVALID, params)];
    let groups = match data.get("apart") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(groups)) if groups.len() <= APART_NAMES => groups,
        Some(_) => return Err(vec![Problem::new("apart", "invalid_document", Value::Null)]),
    };
    let mut apart = Vec::with_capacity(groups.len());
    for (name, raw) in groups {
        let patterns = raw.as_array().map(Vec::as_slice).unwrap_or_default();
        if !APART_NAME.is_match(name) || patterns.is_empty() || patterns.len() > APART_PATTERNS {
            return Err(vec![Problem::new("apart", "invalid_document", Value::Null)]);
        }
        let mut read = Vec::with_capacity(patterns.len());
        for raw in patterns {
            match raw.as_str().map(str::trim) {
                Some(pattern) if pattern_ok(pattern) && readable(pattern) && !pattern.starts_with('!') => {
                    read.push(pattern.to_string());
                }
                _ => return Err(bad(json!({"pattern": short(raw, 200)}))),
            }
        }
        apart.push((name.clone(), read));
    }
    Ok(apart)
}

// ---------------------------
//   pattern_ok
// ---------------------------
/// Whether a text can be a pattern of what is left out: not empty, short enough, printable.
fn pattern_ok(pattern: &str) -> bool {
    !pattern.trim().is_empty() && pattern.chars().count() <= MAX_PATTERN && text::printable(pattern)
}

// ---------------------------
//   sources_from_json
// ---------------------------
/// The folders and filters of a plan's document, checked as plan_from_json checks them and
/// nothing else of it: what a dry run needs of a plan that is still being written.
///
/// A plan of a storage's folder or of a database reads no folder of this machine: it is
/// the problem dry_run_folders_only.
pub fn sources_from_json(data: &Value, roots: &Roots) -> Result<Sources, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let from_storage = data.get("source").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let database = data
        .get("database")
        .and_then(|d| d.get("kind"))
        .is_some_and(|k| k.as_str() != Some(""));
    if from_storage || database {
        return Err(vec![Problem::new("paths", "dry_run_folders_only", Value::Null)]);
    }
    let paths = folders_of(&mut check, Some(roots));
    let [excludes, iexcludes] = patterns_of(&mut check);
    check.problems.extend(unread_patterns(&excludes, &iexcludes));
    let sources = Sources {
        paths,
        excludes,
        iexcludes,
        exclude_caches: check.flag("exclude_caches", true),
        one_file_system: check.flag("one_file_system", false),
        exclude_larger_than: check.pattern("exclude_larger_than", &SIZE),
    };
    if check.problems.is_empty() {
        Ok(sources)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   plan_from_json
// ---------------------------
/// A plan from the page's document, or its problems.
///
/// hooks: the names HOOKS_DIR offers now. roots and hooks None check the form only: reading
/// config.json must not drop a plan because a root was narrowed or a hook removed since; the
/// engine checks both again before each run, and refuses it then. others: the other plans,
/// whose repositories this one's must not overlap.
pub fn plan_from_json(
    data: &Value,
    id: &str,
    roots: Option<&Roots>,
    storages: &[Storage],
    others: &[Plan],
    hooks: Option<&[String]>,
) -> Result<Plan, Vec<Problem>> {
    let data = object(data)?;
    let mut check = Checker::new(data, "");
    let name = check.text("name", "", true, MAX_NAME);
    let storage = data.get("storage").and_then(Value::as_str).unwrap_or_default().to_string();
    if !storages.iter().any(|s| s.id == storage) {
        check.problem("storage", "storage_unknown", Value::Null);
    }
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => {
            check.problem("path", code, Value::Null);
            String::new()
        }
    };
    let source = data.get("source").and_then(Value::as_str).unwrap_or_default().to_string();
    let from_storage = !source.is_empty();
    if from_storage && !storages.iter().any(|s| s.id == source && s.kind == "rclone") {
        check.problem("source", "source_storage_invalid", Value::Null);
    }
    let source_path = if from_storage {
        match check_source_path(data.get("source_path").and_then(Value::as_str).unwrap_or_default()) {
            Ok(path) => path,
            Err(code) => {
                check.problem("source_path", code, Value::Null);
                String::new()
            }
        }
    } else {
        String::new()
    };
    let database = database_of(data.get("database"), &mut check);
    if database.is_set() && from_storage {
        check.problem("database", "source_one", Value::Null);
    }
    // A plan backing up a storage or a database has no folders of this machine: its paths are not read.
    let no_folders = from_storage || database.is_set();
    let (paths, containers) = if no_folders {
        (Vec::new(), Vec::new())
    } else {
        (folders_of(&mut check, roots), containers_of(&mut check))
    };
    let meanwhile = check.choice("containers_meanwhile", RUN, CONTAINERS_MEANWHILE);
    let patterns = patterns_of(&mut check);
    let mut tags: Vec<String> = Vec::new();
    for raw in check.items("tags", MAX_TAGS) {
        match raw.as_str() {
            Some(tag) if TAG.is_match(tag) && !tag.starts_with(RESERVED_TAG_PREFIX) => {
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
    let mut hook_values: [String; HOOK_KEYS.len()] = Default::default();
    for (index, key) in HOOK_KEYS.iter().enumerate() {
        match hooks_data.get(*key) {
            None => {}
            Some(Value::String(value)) if value.is_empty() => {}
            Some(Value::String(value)) if HOOK_NAME.is_match(value) && hooks.is_none_or(|h| h.contains(value)) => {
                hook_values[index].clone_from(value);
            }
            Some(value) => check.problem(&format!("hooks.{key}"), "hook_unknown", json!({"hook": short(value, 64)})),
        }
    }
    let mut replicas: Vec<Replica> = Vec::new();
    for (index, raw) in check.items("replicas", MAX_REPLICAS).iter().enumerate() {
        if let Some(mut replica) = replica_of(raw, index, storages, &mut check) {
            let used = |candidate: &str| {
                candidate == id
                    || storages.iter().any(|s| s.id == candidate)
                    || replicas.iter().any(|r| r.id == candidate)
                    || others.iter().any(|p| p.places().iter().any(|(r, ..)| *r == candidate))
            };
            if replica.id.is_empty() || used(&replica.id) {
                replica.id = loop {
                    let candidate = new_id();
                    if !used(&candidate) {
                        break candidate;
                    }
                };
            }
            replicas.push(replica);
        }
    }
    let [before, after, failure, restore_before, restore_after] = hook_values;
    let [excludes, iexcludes] = patterns;
    let plan = Plan {
        id: id.to_string(),
        name,
        storage,
        path,
        own_key: check.flag("own_key", false),
        compression: check.choice("compression", "auto", COMPRESSION),
        pack_size: pack_size_of(&mut check),
        prune_schedule: check.cron("prune_schedule"),
        prune_budget: check.number("prune_budget", 0, 0, MAX_PRUNE_BUDGET),
        check_schedule: check.cron("check_schedule"),
        check_subset: subset_of(&mut check),
        // Restore tests run weekly unless the plan says otherwise ("" turns them off).
        verify_schedule: if data.contains_key("verify_schedule") {
            check.cron("verify_schedule")
        } else {
            DEFAULT_VERIFY_SCHEDULE.to_string()
        },
        resume: check.flag("resume", true),
        containers_meanwhile: if containers.is_empty() { RUN.into() } else { meanwhile },
        containers_minutes: check.number("containers_minutes", CONTAINERS_MINUTES, 0, MAX_CONTAINERS_MINUTES),
        paths,
        containers,
        source,
        source_path,
        source_keep: check.flag("source_keep", true),
        excludes,
        iexcludes,
        exclude_caches: check.flag("exclude_caches", true),
        one_file_system: check.flag("one_file_system", false),
        // A folder of a storage is a local copy: nothing to snapshot.
        fs_snapshot: check.flag("fs_snapshot", false) && !no_folders,
        database,
        exclude_larger_than: check.pattern("exclude_larger_than", &SIZE),
        tags,
        schedule: check.cron("schedule"),
        run_missed: check.flag("run_missed", true),
        start_delay: check.number("start_delay", 0, 0, MAX_START_DELAY),
        rpo_hours: check.number("rpo_hours", 0, 0, MAX_RPO_HOURS),
        copy_days: check.number("copy_days", COPY_DAYS, 0, MAX_COPY_DAYS),
        low_priority: check.flag("low_priority", false),
        log_requests: check.flag("log_requests", false),
        retention,
        forget,
        hooks: Hooks {
            before,
            after,
            failure,
            restore_before,
            restore_after,
        },
        retries: check.number("retries", 2, 0, MAX_RETRIES),
        retry_delay: check.number("retry_delay", 10, 1, MAX_RETRY_DELAY),
        replicas,
        enabled: check.flag("enabled", true),
    };
    if check.problems.is_empty() {
        check_overlaps(&plan, others, &mut check);
    }
    if check.problems.is_empty() {
        Ok(plan)
    } else {
        Err(check.problems)
    }
}

// ---------------------------
//   database_of
// ---------------------------
/// The database of a plan's document: none when it has none, else each value checked.
fn database_of(data: Option<&Value>, parent: &mut Checker<'_>) -> Database {
    let data = match data {
        None | Some(Value::Null) => return Database::default(),
        Some(Value::Object(map)) => map,
        Some(_) => {
            parent.problem("database", "invalid_document", Value::Null);
            return Database::default();
        }
    };
    // No kind, or an empty one: a plan of folders.
    if data.get("kind").is_none_or(|k| k.as_str() == Some("")) {
        return Database::default();
    }
    let mut check = Checker::new(data, "database.");
    let kind = check.choice("kind", "", DB_KINDS);
    if kind.is_empty() {
        parent.problems.append(&mut check.problems);
        return Database::default();
    }
    let runtime = check.choice("runtime", "", DB_RUNTIMES);
    let named = |check: &mut Checker<'_>, key: &str, pattern: &Regex, limit: usize| {
        let value = check.text(key, "", false, limit);
        if !value.is_empty() && !pattern.is_match(&value) {
            check.problem(key, "format_invalid", Value::Null);
            return String::new();
        }
        value
    };
    let container = named(&mut check, "container", &DB_NAME, 128);
    if runtime.is_empty() != container.is_empty() {
        check.problem(
            "container",
            if runtime.is_empty() {
                "container_not_here"
            } else {
                "required"
            },
            Value::Null,
        );
    }
    let database = Database {
        host: named(&mut check, "host", &DB_HOST, 253),
        port: check.number("port", 0, 0, 65_535),
        user: named(&mut check, "user", &DB_NAME, 128),
        name: named(&mut check, "name", &DB_NAME, 128),
        os_user: named(&mut check, "os_user", &OS_USER, 32),
        // PostgreSQL has no such thing: its dump is whole.
        events: check.flag("events", false) && kind != "postgresql",
        kind,
        runtime,
        container,
    };
    parent.problems.append(&mut check.problems);
    database
}

// ---------------------------
//   subset_of
// ---------------------------
/// The part of the data a check reads: a percentage above 0 and at most 100, a slice n/m
/// with n at most m, a rotating slice */m, or "" for none.
fn subset_of(check: &mut Checker<'_>) -> String {
    let subset = check.pattern("check_subset", &SUBSET);
    if subset_fits(&subset) {
        subset
    } else {
        check.problem("check_subset", "subset_invalid", Value::Null);
        String::new()
    }
}

/// Whether a subset of the SUBSET form is in range: 0 < percent <= 100, n <= m.
fn subset_fits(subset: &str) -> bool {
    if let Some(percent) = subset.strip_suffix('%') {
        percent.parse::<f64>().is_ok_and(|p| p > 0.0 && p <= 100.0)
    } else if let Some((n, m)) = subset.split_once('/').filter(|(n, _)| *n != "*") {
        matches!((n.parse::<u32>(), m.parse::<u32>()), (Ok(n), Ok(m)) if n <= m)
    } else {
        true
    }
}

// ---------------------------
//   pack_size_of
// ---------------------------
/// The plan's pack_size: 0, or PACK_SIZE_MIN to PACK_SIZE_MAX MiB.
fn pack_size_of(check: &mut Checker<'_>) -> i64 {
    let size = check.number("pack_size", 0, 0, PACK_SIZE_MAX);
    if size != 0 && size < PACK_SIZE_MIN {
        check.problem(
            "pack_size",
            "number_range",
            json!({"min": PACK_SIZE_MIN, "max": PACK_SIZE_MAX}),
        );
        return 0;
    }
    size
}
// ---------------------------
//   replica_of
// ---------------------------
/// A replica of a plan's document (its ID empty when it has none yet); problems go to check.
fn replica_of(raw: &Value, index: usize, storages: &[Storage], check: &mut Checker<'_>) -> Option<Replica> {
    let field = format!("replicas.{index}");
    let Some(data) = raw.as_object() else {
        check.problem(&field, "invalid_document", Value::Null);
        return None;
    };
    let storage = data.get("storage").and_then(Value::as_str).unwrap_or_default();
    if !storages.iter().any(|s| s.id == storage) {
        check.problem(&format!("{field}.storage"), "storage_unknown", Value::Null);
        return None;
    }
    let path = match check_repo_path(data.get("path").and_then(Value::as_str).unwrap_or_default()) {
        Ok(path) => path,
        Err(code) => {
            check.problem(&format!("{field}.path"), code, Value::Null);
            return None;
        }
    };
    let own_key = match data.get("own_key") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            check.problem(&format!("{field}.own_key"), "not_bool", Value::Null);
            return None;
        }
    };
    let id = data
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| ID.is_match(id))
        .unwrap_or_default();
    Some(Replica {
        id: id.to_string(),
        storage: storage.to_string(),
        path,
        own_key,
    })
}

// ---------------------------
//   check_overlaps
// ---------------------------
/// Report a repository of plan that is the folder of another (of its own or of others), or inside one.
fn check_overlaps(plan: &Plan, others: &[Plan], check: &mut Checker<'_>) {
    let places = plan.places();
    for (index, (_, storage, path, _)) in places.iter().enumerate() {
        let field = if index == 0 {
            "path".to_string()
        } else {
            format!("replicas.{}.path", index - 1)
        };
        let clash_own = places[..index].iter().any(|(_, s, p, _)| s == storage && nested(p, path));
        let clash_other = others
            .iter()
            .filter(|o| o.id != plan.id)
            .flat_map(Plan::places)
            .any(|(_, s, p, _)| s == *storage && nested(p, path));
        if clash_own || clash_other {
            check.problem(&field, "repo_path_taken", Value::Null);
        }
        // The other way round: a repository inside a folder another plan backs up.
        let in_source = others
            .iter()
            .filter(|o| o.id != plan.id && o.source == *storage)
            .any(|o| o.source_path.is_empty() || nested(path, &o.source_path));
        if in_source {
            check.problem(&field, "repo_in_source", Value::Null);
        }
    }
    // Backing up a folder that holds a repository would copy the backups into themselves.
    if !plan.source.is_empty() {
        let holds = std::iter::once(plan)
            .chain(others.iter().filter(|o| o.id != plan.id))
            .flat_map(Plan::places)
            .any(|(_, s, p, _)| s == plan.source && (plan.source_path.is_empty() || nested(p, &plan.source_path)));
        if holds {
            check.problem("source_path", "source_holds_repository", Value::Null);
        }
    }
}

// ---------------------------
//   removes_more
// ---------------------------
/// Whether a plan changed from before to after may remove snapshots before would have
/// kept: forget turned on, or a rule of the retention made shorter (a keep count lower,
/// 0 for a rule dropped; keep_within shorter or dropped). Saving such a change asks for
/// the password again, as removing snapshots by hand does.
#[must_use]
pub fn removes_more(before: &Plan, after: &Plan) -> bool {
    if !after.forget {
        return false;
    }
    if !before.forget {
        return true;
    }
    let (old, new) = (&before.retention, &after.retention);
    let counts = [
        (old.keep_last, new.keep_last),
        (old.keep_hourly, new.keep_hourly),
        (old.keep_daily, new.keep_daily),
        (old.keep_weekly, new.keep_weekly),
        (old.keep_monthly, new.keep_monthly),
        (old.keep_yearly, new.keep_yearly),
    ];
    counts.iter().any(|(old, new)| new < old) || within_hours(&new.keep_within) < within_hours(&old.keep_within)
}

// ---------------------------
//   within_hours
// ---------------------------
/// The hours of a keep_within ("1y2m3d4h"; a year 365 days, a month 30): 0 when empty.
fn within_hours(within: &str) -> u64 {
    let mut hours = 0;
    let mut number = 0;
    for c in within.chars() {
        if let Some(digit) = c.to_digit(10) {
            number = number * 10 + u64::from(digit);
        } else {
            let unit = match c {
                'y' => 365 * 24,
                'm' => 30 * 24,
                'd' => 24,
                _ => 1,
            };
            hours += number * unit;
            number = 0;
        }
    }
    hours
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
    let notify_format = check.choice("notify_format", "ntfy", NOTIFY_FORMATS);
    let email = notify_format == "email";
    let mut settings = Settings {
        instance_name: check.text("instance_name", "", false, MAX_INSTANCE_NAME),
        notify_format,
        notify_on: check.choice("notify_on", "failure", NOTIFY_ON),
        notify_language: check.choice("notify_language", "en", LANGUAGES),
        // The settings of before there was a choice go on as they were: an update has nothing more go out by itself.
        notify_details: check.flag("notify_details", false),
        notify_deletions: check.flag("notify_deletions", true),
        max_concurrent: check.number("max_concurrent", CONCURRENT, 1, MAX_CONCURRENT),
        email_host: check.text("email_host", "", email, 253),
        email_port: check.number("email_port", 465, 1, 65535),
        email_security: check.choice("email_security", "tls", EMAIL_SECURITY),
        email_user: check.text("email_user", "", false, 256),
        email_from: check.text("email_from", "", email, MAX_EMAIL),
        email_to: Vec::new(),
        state_copy_schedule: if data.contains_key("state_copy_schedule") {
            check.cron("state_copy_schedule")
        } else {
            STATE_COPY_SCHEDULE.into()
        },
        state_copies: check.number("state_copies", STATE_COPIES, 0, MAX_STATE_COPIES),
        summary_schedule: if data.contains_key("summary_schedule") {
            check.cron("summary_schedule")
        } else {
            SUMMARY_SCHEDULE.into()
        },
        delete_delay: check.number("delete_delay", 0, 0, crate::deletions::MAX_DELAY_HOURS),
        archive_hours: check.number(
            "archive_hours",
            crate::archives::HOURS,
            crate::archives::HOURS_MIN,
            crate::archives::HOURS_MAX,
        ),
        ui_mode: check.choice("ui_mode", "", UI_MODES),
    };
    if !settings.email_host.is_empty()
        && (!HOST.is_match(&settings.email_host) || notify::forbidden_host(&settings.email_host))
    {
        let code = if HOST.is_match(&settings.email_host) {
            "notify_address_forbidden"
        } else {
            "host_invalid"
        };
        check.problem("email_host", code, Value::Null);
    }
    if !settings.email_from.is_empty() && !EMAIL.is_match(&settings.email_from) {
        check.problem("email_from", "email_invalid", Value::Null);
    }
    for (index, item) in check.items("email_to", MAX_EMAIL_TO).iter().enumerate() {
        match item.as_str().map(str::trim) {
            Some(address) if address.len() <= MAX_EMAIL && EMAIL.is_match(address) => {
                settings.email_to.push(address.to_string());
            }
            _ => check.problem(&format!("email_to.{index}"), "email_invalid", Value::Null),
        }
    }
    if email && settings.email_to.is_empty() && !check.problems.iter().any(|p| p.field.starts_with("email_to")) {
        check.problem("email_to", "required", Value::Null);
    }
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
//   secret_problem
// ---------------------------
/// The problem of a secret that cannot be kept (value: its text, None for another JSON
/// value; limit: its longest length). One of more than one line has a code of its own: the
/// way out is to put it on one line, not to make it shorter.
pub fn secret_problem(field: &str, value: Option<&str>, limit: usize) -> Problem {
    if value.is_some_and(text::multiline) {
        Problem::new(field, "secret_multiline", Value::Null)
    } else {
        Problem::new(field, "secret_invalid", json!({"limit": limit}))
    }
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
    let mut storages: Vec<Storage> = Vec::new();
    for item in items("storages") {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| ID.is_match(id) && !storages.iter().any(|s| s.id == *id))
        else {
            problems.push(Problem::new("storages", "id_invalid", Value::Null));
            continue;
        };
        match storage_from_json(&item, id, None) {
            Ok(storage) => storages.push(storage),
            Err(found) => problems.extend(found.into_iter().map(|p| p.prefixed(&format!("storages.{id}.")))),
        }
    }
    let mut plans: Vec<Plan> = Vec::new();
    for item in items("plans") {
        let Some(id) = item.get("id").and_then(Value::as_str).filter(|id| {
            ID.is_match(id)
                && !storages.iter().any(|s| s.id == *id)
                && !plans.iter().any(|p| p.places().iter().any(|(r, ..)| r == id))
        }) else {
            problems.push(Problem::new("plans", "id_invalid", Value::Null));
            continue;
        };
        // Older versions saved subsets out of range ("150%", "13/12"): the check then reads
        // no data until it is set again, and the plan stays rather than vanish over one field.
        let mut item = item.clone();
        if let Some(fields) = item.as_object_mut()
            && fields
                .get("check_subset")
                .and_then(Value::as_str)
                .is_some_and(|s| SUBSET.is_match(s) && !subset_fits(s))
        {
            fields.insert("check_subset".into(), Value::String(String::new()));
            problems.push(Problem::new(
                &format!("plans.{id}.check_subset"),
                "subset_invalid",
                Value::Null,
            ));
        }
        match plan_from_json(&item, id, None, &storages, &plans, None) {
            Ok(plan) => plans.push(plan),
            Err(found) => problems.extend(found.into_iter().map(|p| p.prefixed(&format!("plans.{id}.")))),
        }
    }
    (Config::new(settings, storages, plans), problems)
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
            inplace: Vec::new(),
            repo: owned(repo),
        }
    }

    /// The codes of a list of problems.
    fn codes(problems: &[Problem]) -> Vec<&str> {
        problems.iter().map(|p| p.code.as_str()).collect()
    }

    /// A local storage with this ID, in /repos/<id>.
    fn local(id: &str) -> Storage {
        storage_from_json(
            &json!({"name": id, "kind": "local", "location": format!("/repos/{id}")}),
            id,
            None,
        )
        .unwrap()
    }

    /// A plan of these parts on storage "ssss0000", backing up /data.
    fn plan(id: &str, path: &str, others: &[Plan]) -> Result<Plan, Vec<Problem>> {
        plan_from_json(
            &json!({"name": id, "storage": "ssss0000", "path": path, "paths": ["/data"]}),
            id,
            None,
            &[local("ssss0000"), local("tttt0000")],
            others,
            None,
        )
    }

    #[test]
    fn paths_and_roots() {
        assert_eq!(parse_roots(Some("/data:/srv  /data relative /x/../y")), vec!["/data", "/srv"]);
        // By commas too, and one that no folder follows is of the name.
        let by_commas = parse_roots(Some("/srv,/home, /mnt/a,b,"));
        assert_eq!(by_commas, vec!["/srv", "/home", "/mnt/a,b"]);
        assert_eq!(clean_path("//a//b/"), Some("/a/b".into()));
        assert_eq!(clean_path("/"), Some("/".into()));
        assert_eq!(clean_path("/a/./b"), None);
        assert_eq!(clean_path("/a/\u{7f}"), None);
        assert_eq!(clean_path("/J2\u{93}"), None);
        assert_eq!(clean_path("a"), None);
        assert!(within("/data/x", &["/data"]));
        assert!(!within("/database", &["/data"]));
        assert!(within("/etc", &["/"]));
        let env: Env = [("BACKUP_ROOTS".to_string(), "/a".to_string())].into_iter().collect();
        assert_eq!(Roots::from_env(&env), roots(&["/a"], &[], &[]));
    }

    #[test]
    fn servers_that_are_the_same() {
        for (old, new, same) in [
            ("https://nas.lan:8000/me/", "https://NAS.lan/other/", true),
            ("http://nas.lan:8000/", "https://nas.lan:8443/", true),
            // The password would go in clear.
            ("https://nas.lan/", "http://nas.lan/", false),
            ("https://nas.lan/", "https://nas.lan.example.com/", false),
            ("https://nas.lan/", "https://nas.lan@evil.example/", false),
            ("https://[fd00::1]:8000/", "https://[fd00::1]/", true),
            ("nas.lan", "nas.lan:22", true),
            ("fd00::1", "fd00::2", false),
            ("s3.example.com", "https://s3.example.com/", true),
            ("12abc@us1.storj.io:7777", "12abc@eu1.storj.io:7777", false),
            ("", "", true),
            ("", "s3.example.com", false),
        ] {
            assert_eq!(same_server(old, new), same, "{old} -> {new}");
        }
        let storage = |kind: &str, options: Value| {
            let data = json!({"name": "S", "kind": "rclone", "rclone_type": kind, "options": options});
            storage_from_json(&data, "abcd1234", None).unwrap()
        };
        let sftp = storage("sftp", json!({"host": "nas.lan", "user": "me"}));
        for (new, same) in [
            (
                storage("sftp", json!({"host": "nas.lan", "user": "you", "port": "2222"})),
                true,
            ),
            (storage("sftp", json!({"host": "other.lan", "user": "me"})), false),
            (storage("ftp", json!({"host": "nas.lan", "user": "me"})), false),
        ] {
            assert_eq!(same_storage_server(&sftp, &new), same, "{:?}", new.options);
        }
        let clear = storage("ftp", json!({"host": "nas.lan"}));
        let tls = storage("ftp", json!({"host": "nas.lan", "explicit_tls": "true"}));
        assert!(same_storage_server(&clear, &tls) && !same_storage_server(&tls, &clear));
        // A provider of S3 has an address of its own.
        let s3 = |provider: &str| storage("s3", json!({"provider": provider}));
        assert!(same_storage_server(&s3("AWS"), &s3("AWS")) && !same_storage_server(&s3("AWS"), &s3("Wasabi")));
        let db = |host: &str, container: &str| Database {
            kind: "postgresql".into(),
            host: host.into(),
            container: container.into(),
            ..Database::default()
        };
        for (old, new, same) in [
            (db("", ""), db("127.0.0.1", ""), true),
            (db("localhost", ""), db("/run/postgresql", ""), true),
            (db("", ""), db("db.lan", ""), false),
            (db("", "one"), db("", "two"), false),
        ] {
            assert_eq!(old.same_server(&new), same, "{old:?} {new:?}");
        }
    }

    #[test]
    fn a_login_in_an_address_is_taken_out() {
        let secrets = |user: &str, password: &str| {
            let given = REST_ENV.iter().zip([user, password]);
            given
                .filter(|(_, text)| !text.is_empty())
                .map(|(name, text)| ((*name).to_string(), text.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        for (address, bare, login) in [
            (
                "https://me:pw@nas.lan:8000/x/",
                "https://nas.lan:8000/x/",
                secrets("me", "pw"),
            ),
            ("http://me@nas.lan/", "http://nas.lan/", secrets("me", "")),
            ("http://:pw@nas.lan/", "http://nas.lan/", secrets("", "pw")),
            (
                "https://a%40b:p%3Aw%2F1@[fd00::2]/",
                "https://[fd00::2]/",
                secrets("a@b", "p:w/1"),
            ),
        ] {
            assert_eq!(login_in_address(address), Some((bare.to_string(), login)), "{address}");
            assert_eq!(login_in_address(bare), None);
        }
        // Nothing that could not be a secret (a line break, bytes that are no text) is taken.
        for address in [
            "https://nas.lan/me:pw@x",
            "https://me:p%0Aw@nas.lan/",
            "https://me:%ff@nas.lan/",
            "me:pw@nas.lan",
            "",
        ] {
            assert_eq!(login_in_address(address), None, "{address}");
        }
    }

    /// The login in a WebDAV server's address goes where rclone would take it from: the user's
    /// option and the password, unless the storage has a password or a token already.
    #[test]
    fn a_login_in_a_webdav_address_is_taken_out() {
        let storage = |url: &str, more: Value, saved: &[&str]| {
            let mut options = json!({"url": url, "vendor": "nextcloud"});
            options.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let data =
                json!({"name": "S", "kind": "rclone", "rclone_type": "webdav", "options": options, "secret_names": saved});
            storage_from_json(&data, "abcd1234", None).unwrap()
        };
        let bare = "https://cloud.lan/remote.php/dav/files/me/";
        let with_login = "https://me%40lan:p%3Aw@cloud.lan/remote.php/dav/files/me/";
        let pass = |text: &str| BTreeMap::from([("pass".to_string(), text.to_string())]);
        for (more, saved, user, taken) in [
            (json!({}), &[][..], Some("me@lan"), pass("p:w")),
            (json!({"user": "old"}), &[], Some("me@lan"), pass("p:w")),
            (json!({"user": "you"}), &["pass"], Some("you"), BTreeMap::new()),
            (json!({}), &["bearer_token"], None, BTreeMap::new()),
        ] {
            let mut one = storage(with_login, more, saved);
            assert_eq!(take_logins(&mut one), Some(taken), "{saved:?}");
            assert_eq!(one.options["url"], bare);
            assert_eq!(one.options.get("user").map(String::as_str), user);
            assert_eq!(take_logins(&mut one), None);
        }
        // Nothing secret in it, or nothing that can be kept; and of another kind of storage.
        for url in [bare, "https://me@cloud.lan/", "https://me:p%0Aw@cloud.lan/", "cloud.lan"] {
            let mut one = storage(url, json!({}), &[]);
            assert_eq!(take_logins(&mut one), None, "{url}");
            assert_eq!(one.options["url"], url);
        }
    }

    #[test]
    fn locations_and_repository_paths() {
        let repo_roots = vec!["/repos".to_string()];
        assert_eq!(check_location("local", "/repos/a", Some(&repo_roots)), None);
        assert_eq!(check_location("local", "/repos/a", None), None);
        assert_eq!(check_location("local", "/etc", Some(&repo_roots)), Some("repo_outside_roots"));
        assert_eq!(check_location("local", "/repos/a", Some(&[])), Some("repo_roots_unset"));
        assert_eq!(check_location("local", "/repos//a", None), Some("location_invalid"));
        assert_eq!(check_location("local", "repos", None), Some("location_invalid"));
        assert_eq!(check_location("rest", "https://backup.lan:8000/", None), None);
        assert_eq!(
            check_location("rest", "https://backup.lan/?x=1", None),
            Some("location_invalid")
        );
        assert_eq!(check_location("rest", "ftp://backup.lan/", None), Some("location_invalid"));
        assert_eq!(check_location("rest", "", None), Some("location_invalid"));
        assert_eq!(check_location("rclone", "x", None), Some("location_invalid"));
        assert_eq!(check_repo_path(" nas / Documenti /"), Ok("nas/Documenti".into()));
        assert_eq!(check_repo_path("Foto è 2024"), Ok("Foto è 2024".into()));
        assert_eq!(check_repo_path("/"), Err("required"));
        for bad in ["a/../b", "-o", "a/.hidden", "a;b", "a\\b"] {
            assert_eq!(check_repo_path(bad), Err("repo_path_invalid"), "{bad}");
        }
        assert_eq!(check_repo_path(&"a/".repeat(17)), Err("repo_path_invalid"));
        assert!(nested("a/b", "a"));
        assert!(nested("a", "a"));
        assert!(!nested("ab", "a"));
    }

    #[test]
    fn limits_and_connections() {
        assert_eq!(clock_minutes("00:00"), Some(0));
        assert_eq!(clock_minutes("23:59"), Some(1439));
        for bad in ["24:00", "12:60", "7:00", "07:0", "ab:cd", "0700", "", "+1:00"] {
            assert_eq!(clock_minutes(bad), None, "{bad}");
        }
        let storage = |extra: Value| {
            let mut data = json!({"name": "Box", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS"}});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            storage_from_json(&data, "cccc0000", None)
        };
        let cloud =
            storage(json!({"limit_upload": 512, "limit_from": "08:00", "limit_to": "23:00", "connections": 16})).unwrap();
        assert_eq!(
            (cloud.limit_from.as_str(), cloud.limit_to.as_str(), cloud.connections),
            ("08:00", "23:00", 16)
        );
        let plain = storage(json!({})).unwrap();
        assert_eq!((plain.limit_from.as_str(), plain.connections), ("", 0));
        let codes_of = |extra: Value| {
            let problems = storage(extra).unwrap_err();
            problems.iter().map(|p| format!("{} {}", p.field, p.code)).collect::<Vec<_>>()
        };
        assert_eq!(codes_of(json!({"limit_from": "08:00"})), vec!["limit_to time_invalid"]);
        assert_eq!(
            codes_of(json!({"limit_from": "25:00", "limit_to": "x"})),
            vec!["limit_from time_invalid", "limit_to time_invalid"]
        );
        assert_eq!(
            codes_of(json!({"limit_from": "08:00", "limit_to": "08:00"})),
            vec!["limit_to window_empty"]
        );
        assert_eq!(codes_of(json!({"connections": 65})), vec!["connections number_range"]);

        let repo = |url: &str, from: &str, to: &str| Repo {
            id: "r".into(),
            plan: "p".into(),
            storage: "s".into(),
            name: "n".into(),
            url: url.into(),
            own_key: false,
            env_names: Vec::new(),
            compression: "auto".into(),
            pack_size: 0,
            prune_schedule: String::new(),
            prune_budget: 0,
            check_schedule: String::new(),
            check_subset: String::new(),
            verify_schedule: String::new(),
            limit_upload: 512,
            limit_download: 0,
            limit_from: from.into(),
            limit_to: to.into(),
            connections: 0,
        };
        let fixed = |u, d| Limits {
            upload: u,
            download: d,
            rclone: String::new(),
        };
        // No window: restic's limits, always.
        assert_eq!(limits_now(&repo("/r", "", ""), 0), fixed(512, 0));
        assert_eq!(limits_now(&repo("rclone:c:r", "", ""), 0), fixed(512, 0));
        // An rclone storage: a timetable rclone follows, whenever the run starts.
        let timed = Limits {
            upload: 0,
            download: 0,
            rclone: "08:00,512K:off 23:00,off".into(),
        };
        assert_eq!(limits_now(&repo("rclone:c:r", "08:00", "23:00"), 0), timed);
        // The others: the limits for a run that starts inside the window, none outside.
        let day = repo("rest:https://b/r", "08:00", "23:00");
        assert_eq!(limits_now(&day, 8 * 60), fixed(512, 0));
        assert_eq!(limits_now(&day, 23 * 60), fixed(0, 0));
        assert_eq!(limits_now(&day, 7 * 60), fixed(0, 0));
        let night = repo("/r", "22:00", "06:00");
        assert_eq!(limits_now(&night, 23 * 60), fixed(512, 0));
        assert_eq!(limits_now(&night, 60), fixed(512, 0));
        assert_eq!(limits_now(&night, 12 * 60), fixed(0, 0));
        let mut none = repo("rclone:c:r", "08:00", "23:00");
        none.limit_upload = 0;
        assert_eq!(limits_now(&none, 0), Limits::default());

        assert_eq!(connections_option("rclone:c:r", 16).as_deref(), Some("rclone.connections=16"));
        assert_eq!(
            connections_option("rest:https://b/r", 8).as_deref(),
            Some("rest.connections=8")
        );
        assert_eq!(connections_option("/r", 4).as_deref(), Some("local.connections=4"));
        assert_eq!(connections_option("/r", 0), None);

        let mut down = storage(json!({"limit_download": 1024})).unwrap();
        assert_eq!(download_limit(&down), "1024K");
        down.limit_from = "08:00".into();
        down.limit_to = "18:00".into();
        assert_eq!(download_limit(&down), "08:00,1024K 18:00,off");
        assert_eq!(download_limit(&cloud), "");
    }

    #[test]
    fn certificates() {
        let make = |data: Value| storage_from_json(&data, "cccc0000", None);
        let mut params = rcgen::CertificateParams::new(vec!["nas.lan".to_string()]).unwrap();
        params.distinguished_name.push(rcgen::DnType::CommonName, "nas.lan");
        let pem = params.self_signed(&rcgen::KeyPair::generate().unwrap()).unwrap().pem();
        // Kept written again, only the certificate (openssl's text before it goes).
        let rest = make(json!({"name": "Nas", "kind": "rest", "location": "https://nas.lan:8000/", "ca_cert": format!("Subject: nas\n{pem}")})).unwrap();
        assert!(rest.ca_cert.starts_with("-----BEGIN CERTIFICATE-----"));
        assert_eq!(
            crate::certs::parse(&rest.ca_cert).unwrap(),
            crate::certs::parse(&pem).unwrap()
        );
        let dav = make(json!({"name": "D", "kind": "rclone", "rclone_type": "webdav", "options": {"url": "https://dav.lan/"}, "ca_cert": pem})).unwrap();
        assert!(!dav.ca_cert.is_empty());
        let none = make(json!({"name": "Nas", "kind": "rest", "location": "https://nas.lan/", "ca_cert": "  "})).unwrap();
        assert!(none.ca_cert.is_empty());
        let codes = |data: Value| {
            make(data)
                .unwrap_err()
                .into_iter()
                .map(|p| (p.field, p.code))
                .collect::<Vec<_>>()
        };
        let pair = |code: &str| vec![("ca_cert".to_string(), code.to_string())];
        assert_eq!(
            codes(json!({"name": "N", "kind": "rest", "location": "http://nas.lan/", "ca_cert": pem})),
            pair("cert_needs_https")
        );
        assert_eq!(
            codes(json!({"name": "N", "kind": "local", "location": "/r", "ca_cert": pem})),
            pair("cert_not_here")
        );
        assert_eq!(
            codes(json!({"name": "N", "kind": "rest", "location": "https://nas.lan/", "ca_cert": "x"})),
            pair("cert_invalid")
        );
        assert_eq!(
            codes(json!({"name": "N", "kind": "rest", "location": "https://nas.lan/", "ca_cert": 3})),
            pair("not_text")
        );
    }

    /// An SFTP key pasted as it is, on its lines, is kept on one, as rclone reads it; any
    /// other secret is kept as given. The keys are made up: only their form counts here.
    #[test]
    fn an_sftp_key_on_several_lines_is_put_on_one_line() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nQUJDRA==\n-----END OPENSSH PRIVATE KEY-----";
        let one =
            "-----BEGIN OPENSSH PRIVATE KEY-----\\nb3BlbnNzaC1rZXktdjEAAAAA\\nQUJDRA==\\n-----END OPENSSH PRIVATE KEY-----";
        for pasted in [
            format!("{key}\n"),
            key.replace('\n', "\r\n") + "\r\n",
            key.replace('\n', "\r"),
            format!("\n\n  {}\t \n\n", key.replace('\n', " \n\t")),
        ] {
            assert_eq!(rclone_secret_value("sftp", "key_pem", &pasted), one, "{pasted:?}");
        }
        assert!(check_rclone_secret(one));
        // rclone's own form, already on one line, stays as it is.
        assert_eq!(rclone_secret_value("sftp", "key_pem", one), one);
        // The empty line after the headers of a key encrypted the old way stays.
        let encrypted = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00FF\n\nQUJDRA==\n-----END RSA PRIVATE KEY-----\n";
        assert_eq!(
            rclone_secret_value("sftp", "key_pem", encrypted),
            "-----BEGIN RSA PRIVATE KEY-----\\nProc-Type: 4,ENCRYPTED\\nDEK-Info: AES-128-CBC,00FF\\n\\nQUJDRA==\\n-----END RSA PRIVATE KEY-----"
        );
        // A large key still fits: 100 lines of 68 characters.
        let body = format!("{}\n", "QUJD".repeat(17)).repeat(100);
        let large = format!("-----BEGIN RSA PRIVATE KEY-----\n{body}-----END RSA PRIVATE KEY-----\n");
        let kept = rclone_secret_value("sftp", "key_pem", &large);
        assert!(check_rclone_secret(&kept) && kept.matches("\\n").count() == 101);
        // Only empty lines: kept, to be refused, never taken for no key at all.
        assert_eq!(rclone_secret_value("sftp", "key_pem", "\n \r\n"), "\n \r\n");
        // Another option, or the same name in another backend, is kept as given.
        for (kind, name) in [("sftp", "pass"), ("s3", "key_pem")] {
            assert_eq!(rclone_secret_value(kind, name, "{\n}\n"), "{\n}\n");
        }
    }

    #[test]
    fn json_credentials_on_several_lines_are_put_on_one_line() {
        // A service account's key as Google gives it (its private key's line breaks escaped),
        // with a number, an escape and a quoted brace that stay as written.
        let pasted = r#"{
            "type": "service_account",
            "project_id": "p-1",
            "private_key": "-----BEGIN PRIVATE KEY-----\nQUJD\n-----END PRIVATE KEY-----\n",
            "client_email": "a b@p-1.iam.gserviceaccount.com",
            "n": 1.50,
            "u": "\u003d \" }\\"
        }
        "#;
        let one = concat!(
            r#"{"type":"service_account","project_id":"p-1","#,
            r#""private_key":"-----BEGIN PRIVATE KEY-----\nQUJD\n-----END PRIVATE KEY-----\n","#,
            r#""client_email":"a b@p-1.iam.gserviceaccount.com","n":1.50,"u":"\u003d \" }\\"}"#
        );
        for (kind, name) in [
            ("drive", "service_account_credentials"),
            ("gcs", "service_account_credentials"),
            ("box", "config_credentials"),
            ("onedrive", "token"),
        ] {
            assert_eq!(rclone_secret_value(kind, name, pasted), one);
            assert_eq!(rclone_secret_value(kind, name, &pasted.replace('\n', "\r\n")), one);
        }
        assert!(check_rclone_secret(one));
        assert_eq!(
            serde_json::from_str::<Value>(pasted).unwrap(),
            serde_json::from_str::<Value>(one).unwrap()
        );
        // Already on one line: as given.
        assert_eq!(rclone_secret_value("drive", "token", r#"{"a": 1}"#), r#"{"a": 1}"#);
        // Not JSON of an object: kept, to be refused.
        for value in ["{\n\"a\": \n", "[\n1\n]", "\"a\"\n", "line one\nline two"] {
            assert_eq!(rclone_secret_value("drive", "service_account_credentials", value), value);
        }
        // Another option holding the same text: kept as given.
        assert_eq!(rclone_secret_value("sftp", "pass", pasted), pasted);
    }

    #[test]
    fn host_keys_of_an_sftp_storage() {
        let make = |options: Value| {
            storage_from_json(
                &json!({"name": "S", "kind": "rclone", "rclone_type": "sftp", "options": options}),
                "ssss0000",
                None,
            )
        };
        let key = crate::hostkeys::tests::sample("ssh-ed25519");
        let rsa = crate::hostkeys::tests::sample("ssh-rsa");
        let written = crate::hostkeys::to_option(&[key.clone(), rsa.clone()]);
        // Lines of a known_hosts file are kept as rclone reads them, one line.
        let lines = format!(
            "[nas.lan]:2222 {}\nnas.lan {} root@nas\n",
            crate::hostkeys::to_option(std::slice::from_ref(&key)),
            crate::hostkeys::to_option(std::slice::from_ref(&rsa))
        );
        let kept = make(json!({"host": "nas.lan", "host_keys": written})).unwrap();
        assert_eq!(kept.options["host_keys"], written);
        assert!(written.len() > MAX_RCLONE_VALUE / 4 && !written.contains('\n'));
        // What is not a key is a problem of that field; text of several lines is not a value.
        for bad in ["nas.lan", "ssh-ed25519 AAAA", lines.as_str()] {
            let problems = make(json!({"host": "nas.lan", "host_keys": bad})).unwrap_err();
            assert_eq!(problems[0].field, "options.host_keys", "{bad}");
        }
        assert_eq!(
            make(json!({"host": "nas.lan", "host_keys": "nas.lan ssh-ed25519 AAAA"})).unwrap_err()[0].code,
            "host_key_invalid"
        );
        // Trust on first use is no longer offered: left out of a storage that has it, which stays.
        let old = make(json!({"host": "nas.lan", "pin_host_key": "true"})).unwrap();
        assert!(!old.options.contains_key("pin_host_key") && old.options["host"] == "nas.lan");
        // The keys belong to SFTP only.
        let dav = storage_from_json(
            &json!({"name": "D", "kind": "rclone", "rclone_type": "webdav", "options": {"url": "https://dav.lan/", "host_keys": written}}),
            "dddd0000",
            None,
        );
        assert_eq!(dav.unwrap_err()[0].code, "option_not_allowed");
    }

    #[test]
    fn wake_on_lan() {
        let make = |data: Value| storage_from_json(&data, "wwww0000", None);
        let rest = make(json!({"name": "Nas", "kind": "rest", "location": "https://u@nas.lan:8000/x", "wake_mac": "AA:bb:cc:dd:ee:ff", "wake_broadcast": "192.168.1.255", "wake_wait": 60})).unwrap();
        assert_eq!(
            (rest.wake_mac.as_str(), rest.wake_broadcast.as_str(), rest.wake_wait),
            ("aa:bb:cc:dd:ee:ff", "192.168.1.255", 60)
        );
        assert_eq!(rest.wake_address(), Some(("nas.lan".to_string(), 8000)));
        let plain = make(json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/"})).unwrap();
        assert_eq!((plain.wake_mac.as_str(), plain.wake_wait), ("", WAKE_WAIT_DEFAULT));
        assert_eq!(plain.wake_address(), Some(("nas.lan".to_string(), 80)));
        let v6 = make(json!({"name": "Nas", "kind": "rest", "location": "https://[fd00::2]/r"})).unwrap();
        assert_eq!(v6.wake_address(), Some(("fd00::2".to_string(), 443)));
        let sftp =
            make(json!({"name": "S", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.lan"}})).unwrap();
        assert_eq!(sftp.wake_address(), Some(("nas.lan".to_string(), 22)));
        let smb =
            make(json!({"name": "S", "kind": "rclone", "rclone_type": "smb", "options": {"host": "nas.lan", "port": "4445"}}))
                .unwrap();
        assert_eq!(smb.wake_address(), Some(("nas.lan".to_string(), 4445)));
        let dav = make(json!({"name": "D", "kind": "rclone", "rclone_type": "webdav", "options": {"url": "https://dav.lan:8443/remote.php"}})).unwrap();
        assert_eq!(dav.wake_address(), Some(("dav.lan".to_string(), 8443)));
        let s3 = make(json!({"name": "C", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS"}})).unwrap();
        assert_eq!(s3.wake_address(), None);
        // The server a storage is on: of an S3 of one's own too, "" when it cannot be read.
        assert_eq!((v6.server(), sftp.server()), (Some("fd00::2".into()), Some("nas.lan".into())));
        assert_eq!((s3.server(), dav.server()), (None, Some("dav.lan".into())));
        for (endpoint, server) in [
            ("http://nas.lan:9000", "nas.lan"),
            ("nas.lan:9000", "nas.lan"),
            ("s3.example.com", "s3.example.com"),
            ("[fd00::3]:9000", "fd00::3"),
            ("a b", ""),
        ] {
            let mine = make(json!({"name": "C", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "Minio", "endpoint": endpoint}})).unwrap();
            assert_eq!(mine.server().as_deref(), Some(server), "{endpoint}");
        }
        let folder = make(json!({"name": "F", "kind": "local", "location": "/srv/backup"})).unwrap();
        assert_eq!(folder.server(), None);
        // Only a server can refuse deletions.
        assert!(
            make(json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "append_only": true}))
                .unwrap()
                .append_only
        );
        assert!(!plain.append_only);
        let problems = make(json!({"name": "D", "kind": "local", "location": "/repos", "append_only": true})).unwrap_err();
        assert_eq!(problems[0].code, "append_only_not_here");
        let problems =
            make(json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "append_only": "yes"})).unwrap_err();
        assert_eq!(problems[0].code, "not_bool");
        // A maintenance address: a REST server's, without a login in it.
        let kept = make(json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "append_only": true, "maintenance_location": "http://nas.lan:8001/"})).unwrap();
        assert_eq!(kept.maintenance_location, "http://nas.lan:8001/");
        for (data, field) in [
            (
                json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "maintenance_location": "http://u:p@nas.lan/"}),
                "maintenance_location",
            ),
            (
                json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "maintenance_location": "ftp://nas.lan/"}),
                "maintenance_location",
            ),
            (
                json!({"name": "S", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS"}, "maintenance_location": "http://nas.lan/"}),
                "maintenance_location",
            ),
        ] {
            let problems = make(data).unwrap_err();
            assert_eq!(
                (problems[0].field.as_str(), problems[0].code.as_str()),
                (field, "location_invalid")
            );
        }
        let problems = make(json!({"name": "Nas", "kind": "rest", "location": "http://nas.lan/", "wake_mac": "nope", "wake_broadcast": "x", "wake_wait": 5})).unwrap_err();
        let fields: Vec<&str> = problems.iter().map(|p| p.field.as_str()).collect();
        assert_eq!(fields, ["wake_mac", "wake_broadcast", "wake_wait"]);
    }

    #[test]
    fn storages() {
        let r = roots(&[], &[], &["/repos"]);
        let disk = storage_from_json(
            &json!({"name": "Disk", "kind": "local", "location": "/repos/disk"}),
            "ssss0000",
            Some(&r),
        )
        .unwrap();
        assert_eq!(disk.max_concurrent, 4);
        assert_eq!(disk.repo_url("nas/docs"), "/repos/disk/nas/docs");
        assert!(disk.env_names().is_empty());
        let rest = storage_from_json(
            &json!({"name": "Rest", "kind": "rest", "location": "https://b.lan:8000/", "secret_names": ["RESTIC_REST_USERNAME"]}),
            "rrrr0000",
            None,
        )
        .unwrap();
        assert_eq!(rest.max_concurrent, 2);
        assert_eq!(rest.repo_url("a"), "rest:https://b.lan:8000/a");
        assert_eq!(rest.env_names(), vec!["RESTIC_REST_USERNAME"]);
        let cloud = storage_from_json(
            &json!({"name": "Cloud", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS", "region": " "}, "secret_names": ["secret_access_key", "secret_access_key"], "max_concurrent": 1}),
            "cccc0000",
            None,
        )
        .unwrap();
        assert_eq!(cloud.repo_url("x/y"), "rclone:cccc0000:x/y");
        assert_eq!(cloud.options.len(), 1);
        assert_eq!(cloud.secret_names, vec!["secret_access_key"]);
        assert!(cloud.env_names().is_empty());
        let problems = storage_from_json(
            &json!({"name": "", "kind": "rclone", "location": "/x", "rclone_type": "drive", "options": {"bad": "1", "scope": 5}, "secret_names": ["nope"], "max_concurrent": 99}),
            "x",
            None,
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                "required",
                "location_invalid",
                "option_not_allowed",
                "text_invalid",
                "option_not_allowed",
                "number_range"
            ]
        );
        let problems =
            storage_from_json(&json!({"name": "x", "kind": "rclone", "rclone_type": "local"}), "x", None).unwrap_err();
        assert_eq!(codes(&problems), vec!["choice_invalid"]);
        let problems = storage_from_json(
            &json!({"name": "x", "kind": "local", "location": "/etc", "options": {"a": "b"}, "secret_names": ["RESTIC_REST_USERNAME"]}),
            "x",
            Some(&r),
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec!["repo_outside_roots", "option_not_allowed", "option_not_allowed"]
        );
        assert_eq!(
            codes(&storage_from_json(&json!({"name": "x"}), "x", None).unwrap_err()),
            vec!["required"]
        );
        assert_eq!(
            codes(&storage_from_json(&json!({"name": "x", "kind": "ftp"}), "x", None).unwrap_err()),
            vec!["choice_invalid"]
        );
        assert_eq!(
            codes(&storage_from_json(&json!(1), "x", None).unwrap_err()),
            vec!["invalid_document"]
        );
        assert!(check_rclone_secret("{\"token\": 1}"));
        assert!(!check_rclone_secret("a\nb"));
    }

    #[test]
    fn databases() {
        let storages = vec![local("ssss0000")];
        let make = |database: Value| {
            plan_from_json(
                &json!({"name": "Db", "storage": "ssss0000", "path": "db", "database": database, "fs_snapshot": true}),
                "pppp0000",
                None,
                &storages,
                &[],
                None,
            )
        };
        // No folders needed, and none read; no snapshot of folders.
        let plan = make(
            json!({"kind": "postgresql", "name": "nextcloud", "os_user": "postgres", "host": "/run/postgresql", "port": 5432}),
        )
        .unwrap();
        assert!(plan.database.is_set() && plan.paths.is_empty() && !plan.fs_snapshot);
        assert_eq!(plan.database.file_name(), "postgresql-nextcloud.sql");
        let docker = make(json!({"kind": "mariadb", "runtime": "docker", "container": "maria-1", "host": "fd00::5"})).unwrap();
        assert_eq!(docker.database.file_name(), "mariadb-maria-1-all-databases.sql");
        // The scheduled events: asked for, MySQL and MariaDB only.
        assert!(!docker.database.events);
        assert!(make(json!({"kind": "mysql", "events": true})).unwrap().database.events);
        assert!(!make(json!({"kind": "postgresql", "events": true})).unwrap().database.events);
        // None: a plan of folders, which needs them.
        let fields = |data: Value| {
            make(data)
                .unwrap_err()
                .into_iter()
                .map(|p| (p.field, p.code))
                .collect::<Vec<_>>()
        };
        assert_eq!(fields(json!({"kind": ""})), [("paths".to_string(), "required".to_string())]);
        assert_eq!(
            fields(json!(3)),
            [
                ("database".to_string(), "invalid_document".to_string()),
                ("paths".to_string(), "required".to_string())
            ]
        );
        let pair = |field: &str, code: &str| vec![(format!("database.{field}"), code.to_string())];
        assert_eq!(
            fields(json!({"kind": "oracle"})).first().cloned(),
            pair("kind", "choice_invalid").first().cloned()
        );
        assert_eq!(
            fields(json!({"kind": "mysql", "runtime": "docker"})),
            pair("container", "required")
        );
        assert_eq!(
            fields(json!({"kind": "mysql", "container": "x"})),
            pair("container", "container_not_here")
        );
        // Nothing that could be read as an option or leave its argument.
        assert_eq!(
            fields(json!({"kind": "mysql", "name": "--all"})),
            pair("name", "format_invalid")
        );
        assert_eq!(
            fields(json!({"kind": "mysql", "user": "a b"})),
            pair("user", "format_invalid")
        );
        assert_eq!(fields(json!({"kind": "mysql", "host": "-h"})), pair("host", "format_invalid"));
        assert_eq!(
            fields(json!({"kind": "mysql", "os_user": "Root"})),
            pair("os_user", "format_invalid")
        );
        assert_eq!(fields(json!({"kind": "mysql", "events": "yes"})), pair("events", "not_bool"));
        assert_eq!(
            fields(json!({"kind": "mysql", "port": 70000})).first().map(|p| p.0.clone()),
            Some("database.port".to_string())
        );
        // A plan dumps a database or backs up a storage, not both.
        let both = plan_from_json(
            &json!({"name": "Db", "storage": "ssss0000", "path": "db", "source": "ssss0000", "source_path": "x", "database": {"kind": "mysql"}}),
            "pppp0000",
            None,
            &storages,
            &[],
            None,
        )
        .unwrap_err();
        assert!(both.iter().any(|p| p.code == "source_one"));
    }

    #[test]
    fn plans() {
        let r = roots(&["/data"], &[], &["/repos"]);
        let storages = vec![local("ssss0000"), local("tttt0000")];
        let hooks = vec!["notify.sh".to_string()];
        let plan = plan_from_json(
            &json!({"name": "Docs", "storage": "ssss0000", "path": "nas/Docs", "own_key": true, "check_subset": "*/12", "paths": ["/data/docs/", "/data/docs"], "excludes": ["*.tmp"], "tags": ["t1", "t1"], "schedule": "@daily", "retention": {"keep_last": 3, "keep_within": "1y2m"}, "hooks": {"before": "notify.sh", "after": ""}, "replicas": [{"storage": "tttt0000", "path": "nas/Docs", "own_key": true}]}),
            "pppp0000",
            Some(&r),
            &storages,
            &[],
            Some(&hooks),
        )
        .unwrap();
        assert_eq!(plan.paths, vec!["/data/docs"]);
        assert_eq!(plan.tag(), "qr-plan-pppp0000");
        assert!(plan.resume);
        assert_eq!(plan.verify_schedule, DEFAULT_VERIFY_SCHEDULE);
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
        assert_eq!(plan.replicas.len(), 1);
        assert!(ID.is_match(&plan.replicas[0].id), "a new replica gets an ID");
        assert_eq!(plan.places().len(), 2);
        let problems = plan_from_json(
            &json!({"name": "x", "storage": "zzzz9999", "path": "..", "paths": ["/etc", "rel"], "excludes": [""], "tags": ["qr-plan-x"], "retention": {"keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}, "hooks": {"before": "missing.sh"}, "replicas": [1, {"storage": "zzzz9999"}, {"storage": "tttt0000", "path": "-x"}, {"storage": "tttt0000", "path": "a", "own_key": 1}], "exclude_larger_than": "5Q", "check_subset": "*/0"}),
            "pppp0000",
            Some(&r),
            &storages,
            &[],
            Some(&hooks),
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                "storage_unknown",
                "repo_path_invalid",
                "path_outside_roots",
                "path_invalid",
                "exclude_invalid",
                "tag_invalid",
                "retention_empty",
                "hook_unknown",
                "invalid_document",
                "storage_unknown",
                "repo_path_invalid",
                "not_bool",
                "format_invalid",
                "format_invalid"
            ]
        );
        let unset = plan_from_json(
            &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"]}),
            "p",
            Some(&Roots::default()),
            &storages,
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(codes(&unset), vec!["backup_roots_unset"]);
        let empty = plan_from_json(
            &json!({"name": "x", "storage": "ssss0000", "paths": [], "hooks": 1, "retention": []}),
            "p",
            None,
            &storages,
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(
            codes(&empty),
            vec!["required", "required", "invalid_document", "invalid_document"]
        );
        let many = plan_from_json(
            &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": "x", "tags": vec!["t"; 21]}),
            "p",
            None,
            &storages,
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(codes(&many), vec!["not_list", "required", "too_many"]);
    }

    #[test]
    fn groups_counted_apart() {
        let read = |apart: Value| apart_from_json(&json!({"paths": ["/srv"], "apart": apart}));
        assert_eq!(apart_from_json(&json!({"paths": ["/srv"]})).unwrap(), []);
        assert_eq!(read(Value::Null).unwrap(), []);
        assert_eq!(
            read(json!({"caches": [" **/.cache ", "**/__pycache__"], "temporary": ["*.tmp"]})).unwrap(),
            [
                ("caches".to_string(), vec!["**/.cache".to_string(), "**/__pycache__".into()]),
                ("temporary".to_string(), vec!["*.tmp".to_string()]),
            ]
        );
        let refused = |apart: Value| -> Vec<String> {
            let problems = read(apart).unwrap_err();
            problems.into_iter().map(|p| format!("{}:{}", p.field, p.code)).collect()
        };
        // Not groups of patterns, too many of them, a name that is none.
        let nine: Map<String, Value> = (0..9).map(|n| (format!("n{n}"), json!(["x"]))).collect();
        for odd in [
            json!([]),
            json!("caches"),
            json!({"caches": "x"}),
            json!({"caches": []}),
            json!({"caches": vec!["x"; 21]}),
            json!({"a=b": ["x"]}),
            json!({"": ["x"]}),
            json!(nine),
        ] {
            assert_eq!(refused(odd.clone()), ["apart:invalid_document"], "{odd}");
        }
        // Patterns as those of the excludes; none that takes back what the others match.
        for odd in [
            json!(""),
            json!(3),
            json!("a\nb"),
            json!("x".repeat(1025)),
            json!("!keep.txt"),
            json!("photos[2024"),
        ] {
            assert_eq!(refused(json!({"caches": ["*.tmp", odd]})), ["apart:exclude_invalid"], "{odd}");
        }
    }

    #[test]
    fn sources_of_a_draft() {
        let roots = roots(&["/srv"], &[], &[]);
        // Only the folders and the filters are read: no name, no storage, no schedule yet.
        let draft = json!({
            "paths": ["/srv/data", "/srv/data", "/srv/photos/"],
            "excludes": [" *.tmp "],
            "iexcludes": ["thumbs.db"],
            "one_file_system": true,
            "exclude_larger_than": "2G",
        });
        let sources = sources_from_json(&draft, &roots).unwrap();
        assert_eq!(sources.paths, ["/srv/data", "/srv/photos"]);
        assert_eq!(
            sources.filter_args(),
            [
                "--exclude=*.tmp",
                "--iexclude=thumbs.db",
                "--exclude-caches",
                "--one-file-system",
                "--exclude-larger-than=2G"
            ]
        );
        // Checked as a saved plan's are.
        let refused = |draft: Value| -> Vec<String> {
            sources_from_json(&draft, &roots)
                .unwrap_err()
                .into_iter()
                .map(|p| format!("{}:{}", p.field, p.code))
                .collect()
        };
        assert_eq!(refused(json!({})), ["paths:required"]);
        assert_eq!(refused(json!({"paths": ["/etc"]})), ["paths:path_outside_roots"]);
        assert_eq!(refused(json!({"paths": ["/srv/../etc"]})), ["paths:path_invalid"]);
        assert_eq!(
            refused(json!({"paths": ["/srv"], "excludes": [""], "exclude_larger_than": "big"})),
            ["excludes:exclude_invalid", "exclude_larger_than:format_invalid"]
        );
        // A plan of a storage's folder or of a database reads no folder of this machine.
        assert_eq!(
            refused(json!({"source": "abcd1234", "source_path": "x"})),
            ["paths:dry_run_folders_only"]
        );
        assert_eq!(
            refused(json!({"database": {"kind": "postgres"}})),
            ["paths:dry_run_folders_only"]
        );
        assert!(sources_from_json(&json!({"paths": ["/srv"], "database": {"kind": ""}, "source": ""}), &roots).is_ok());
        // The backup is given the same arguments.
        let saved = plan_from_json(
            &json!({"name": "P", "storage": "ssss0000", "path": "p", "paths": ["/srv/data"], "excludes": ["*.tmp"]}),
            "abcd1234",
            Some(&roots),
            &[local("ssss0000")],
            &[],
            None,
        )
        .unwrap();
        assert_eq!(saved.sources().filter_args(), ["--exclude=*.tmp", "--exclude-caches"]);
    }

    #[test]
    fn repositories_never_overlap() {
        let first = plan("pppp0000", "nas/docs", &[]).unwrap();
        let others = vec![first.clone()];
        assert_eq!(
            codes(&plan("qqqq0000", "nas/docs", &others).unwrap_err()),
            vec!["repo_path_taken"]
        );
        assert_eq!(codes(&plan("qqqq0000", "nas", &others).unwrap_err()), vec!["repo_path_taken"]);
        assert_eq!(
            codes(&plan("qqqq0000", "nas/docs/old", &others).unwrap_err()),
            vec!["repo_path_taken"]
        );
        assert!(plan("qqqq0000", "nas/photos", &others).is_ok());
        assert!(
            plan("pppp0000", "nas/docs", &others).is_ok(),
            "a plan does not clash with itself"
        );
        let own = plan_from_json(
            &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "replicas": [{"storage": "ssss0000", "path": "a/b"}]}),
            "pppp0000",
            None,
            &[local("ssss0000")],
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(own[0].field, "replicas.0.path");
        let kept = plan_from_json(
            &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "replicas": [{"id": "rrrr1111", "storage": "tttt0000", "path": "a"}, {"id": "rrrr1111", "storage": "tttt0000", "path": "b"}]}),
            "pppp0000",
            None,
            &[local("ssss0000"), local("tttt0000")],
            &[],
            None,
        )
        .unwrap();
        assert_eq!(kept.replicas[0].id, "rrrr1111", "a replica keeps its ID");
        assert_ne!(kept.replicas[1].id, "rrrr1111", "a repeated ID is replaced");
    }

    #[test]
    fn check_subsets() {
        let subset = |value: &str| {
            plan_from_json(
                &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "check_subset": value}),
                "pppp0000",
                None,
                &[local("ssss0000")],
                &[],
                None,
            )
            .map(|p| p.check_subset)
            .map_err(|problems| problems[0].code.clone())
        };
        for good in ["", "2.5%", "100%", "1/12", "12/12", "*/4"] {
            assert_eq!(subset(good), Ok(good.to_string()), "{good}");
        }
        for wrong in ["0%", "0.0%", "100.5%", "150%", "13/12"] {
            assert_eq!(subset(wrong), Err("subset_invalid".to_string()), "{wrong}");
        }
        // A config.json of an older version keeps its plan, without the subset.
        let (config, problems) = from_json(&json!({
            "storages": [{"id": "ssss0000", "name": "s", "kind": "local", "location": "/repos"}],
            "plans": [{"id": "pppp0000", "name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "check_subset": "150%"}],
        }));
        assert_eq!(config.plans.len(), 1, "{problems:?}");
        assert_eq!(config.plans[0].check_subset, "");
        assert_eq!(problems[0].field, "plans.pppp0000.check_subset");
        assert_eq!(subset("half"), Err("format_invalid".to_string()));
    }

    /// A plan backing up a folder of an rclone storage: no paths of this machine, a clean
    /// folder, never one that holds a repository.
    #[test]
    fn sources_on_a_storage() {
        let cloud = storage_from_json(
            &json!({"name": "Cloud", "kind": "rclone", "rclone_type": "b2"}),
            "cccc0000",
            None,
        )
        .unwrap();
        let storages = vec![local("ssss0000"), cloud];
        let read = |extra: Value| {
            let mut data = json!({"name": "p", "storage": "ssss0000", "path": "a"});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            plan_from_json(&data, "pppp0000", Some(&roots(&["/data"], &[], &[])), &storages, &[], None)
        };
        let plan = read(json!({"source": "cccc0000", "source_path": "/Photos//2024 (Summer)/", "paths": ["/etc"]})).unwrap();
        assert_eq!(plan.source_path, "Photos/2024 (Summer)");
        assert!(plan.paths.is_empty() && plan.source_keep);
        let plan = read(json!({"source": "cccc0000", "source_keep": false})).unwrap();
        assert_eq!(plan.source_path, "");
        assert!(!plan.source_keep);
        let plan = read(json!({"paths": ["/data"]})).unwrap();
        assert_eq!((plan.source.as_str(), plan.paths.len()), ("", 1));
        assert_eq!(read(json!({})).unwrap_err()[0].field, "paths");
        // Only an rclone storage is a source; a local one is a folder of this machine.
        for (extra, code) in [
            (json!({"source": "ssss0000"}), "source_storage_invalid"),
            (json!({"source": "zzzz9999"}), "source_storage_invalid"),
            (json!({"source": "cccc0000", "source_path": "a/../b"}), "source_path_invalid"),
            (json!({"source": "cccc0000", "source_path": "a/\u{7}"}), "source_path_invalid"),
            (json!({"source": "cccc0000", "source_path": "./a"}), "source_path_invalid"),
        ] {
            let problems = read(extra.clone()).unwrap_err();
            assert_eq!(problems[0].code, code, "{extra}");
        }
        // The folder of a repository (its own replica, or another plan's) is never a source.
        let other = plan_from_json(
            &json!({"name": "o", "storage": "cccc0000", "path": "backups/o", "paths": ["/data"]}),
            "oooo0000",
            None,
            &storages,
            &[],
            None,
        )
        .unwrap();
        let with = |extra: Value| {
            let mut data = json!({"name": "p", "storage": "ssss0000", "path": "a", "source": "cccc0000"});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            plan_from_json(&data, "pppp0000", None, &storages, std::slice::from_ref(&other), None)
        };
        for path in ["", "backups", "backups/o", "backups/o/data"] {
            let problems = with(json!({"source_path": path})).unwrap_err();
            assert_eq!(problems[0].code, "source_holds_repository", "{path}");
        }
        with(json!({"source_path": "backups/other"})).unwrap();
        let problems =
            with(json!({"source_path": "mine", "replicas": [{"storage": "cccc0000", "path": "mine/copy"}]})).unwrap_err();
        assert_eq!(problems[0].code, "source_holds_repository");
        // Nor, the other way round, a repository put later inside a folder a plan backs up.
        let source = with(json!({"source_path": "photos"})).unwrap();
        let later = |path: &str, replica: &str| {
            plan_from_json(
                &json!({"name": "l", "storage": "cccc0000", "path": path, "paths": ["/data"],
                        "replicas": [{"storage": "cccc0000", "path": replica}]}),
                "llll0000",
                None,
                &storages,
                std::slice::from_ref(&source),
                None,
            )
        };
        let problems = later("photos/repo", "elsewhere").unwrap_err();
        assert_eq!(
            (problems[0].field.as_str(), problems[0].code.as_str()),
            ("path", "repo_in_source")
        );
        let problems = later("mine", "photos").unwrap_err();
        assert_eq!(
            (problems[0].field.as_str(), problems[0].code.as_str()),
            ("replicas.0.path", "repo_in_source")
        );
        later("mine", "photos2").unwrap();
    }

    /// A change that may remove snapshots the plan kept: forget on, a rule shorter or dropped.
    #[test]
    fn changes_that_remove_more() {
        let plan = |forget: bool, last: i64, within: &str| {
            plan_from_json(
                &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "forget": forget,
                        "retention": {"keep_last": last, "keep_within": within}}),
                "pppp0000",
                None,
                &[local("ssss0000")],
                &[],
                None,
            )
            .unwrap()
        };
        for (before, after) in [
            (plan(false, 5, ""), plan(true, 5, "")),
            (plan(true, 5, ""), plan(true, 4, "")),
            (plan(true, 5, ""), plan(true, 0, "")),
            (plan(true, 5, "1y"), plan(true, 5, "11m")),
            (plan(true, 5, "2d"), plan(true, 5, "")),
        ] {
            assert!(removes_more(&before, &after), "{before:?} {after:?}");
        }
        for (before, after) in [
            (plan(true, 5, ""), plan(false, 1, "")),
            (plan(false, 5, ""), plan(false, 1, "")),
            (plan(true, 5, ""), plan(true, 6, "")),
            (plan(true, 5, "11m"), plan(true, 5, "1y")),
            (plan(true, 5, "1y"), plan(true, 5, "1y")),
            (plan(true, 5, ""), plan(true, 5, "1d")),
        ] {
            assert!(!removes_more(&before, &after), "{before:?} {after:?}");
        }
        assert_eq!(within_hours("1y2m3d4h"), 365 * 24 + 60 * 24 + 3 * 24 + 4);
        assert_eq!(within_hours(""), 0);
    }

    /// The pack size: restic's own (0), or 4 to 128 MiB, carried to every repository of the plan.
    #[test]
    fn pack_sizes() {
        let pack = |value: Value| {
            plan_from_json(
                &json!({"name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "pack_size": value}),
                "pppp0000",
                None,
                &[local("ssss0000")],
                &[],
                None,
            )
            .map(|p| p.pack_size)
            .map_err(|problems| (problems[0].field.clone(), problems[0].code.clone()))
        };
        for good in [0, 4, 64, 128] {
            assert_eq!(pack(json!(good)), Ok(good), "{good}");
        }
        for wrong in [json!(1), json!(3), json!(129), json!(-1), json!("16")] {
            assert_eq!(
                pack(wrong.clone()),
                Err(("pack_size".into(), "number_range".into())),
                "{wrong}"
            );
        }
        let (config, _) = from_json(&json!({
            "storages": [{"id": "ssss0000", "name": "s", "kind": "local", "location": "/repos"}],
            "plans": [{"id": "pppp0000", "name": "x", "storage": "ssss0000", "path": "a", "paths": ["/data"], "pack_size": 32}],
        }));
        assert_eq!(config.repos[0].pack_size, 32);
    }

    #[test]
    fn settings_and_urls() {
        let settings =
            settings_from_json(&json!({"notify_format": "gotify", "notify_language": "en", "max_concurrent": 2})).unwrap();
        // A document that leaves something out gets its default, the one of a new install; but for how much a
        // notification says, which only who asks for it widens.
        let bare = settings_from_json(&json!({})).unwrap();
        let new = Settings::default();
        assert_eq!((bare.notify_details, new.notify_details), (false, true));
        assert_eq!(
            bare,
            Settings {
                notify_details: false,
                ..new
            }
        );
        assert!(settings_from_json(&json!({"notify_details": true})).unwrap().notify_details);
        // What is about to be deleted is told until somebody turns that off.
        let less = settings_from_json(&json!({"notify_deletions": false})).unwrap();
        assert!(bare.notify_deletions && !less.notify_deletions);
        assert_eq!(settings.notify_language, "en");
        assert_eq!(settings.instance_name, "");
        assert_eq!(
            (settings.state_copy_schedule.as_str(), settings.state_copies),
            (STATE_COPY_SCHEDULE, STATE_COPIES)
        );
        assert_eq!(settings.summary_schedule, SUMMARY_SCHEDULE);
        let never =
            settings_from_json(&json!({"state_copy_schedule": "", "state_copies": 0, "summary_schedule": ""})).unwrap();
        assert_eq!((never.state_copy_schedule.as_str(), never.state_copies), ("", 0));
        assert_eq!(never.summary_schedule, "");
        let wrong =
            settings_from_json(&json!({"state_copy_schedule": "61 * * * *", "state_copies": 366, "delete_delay": 721}))
                .unwrap_err();
        let fields: Vec<&str> = wrong.iter().map(|p| p.field.as_str()).collect();
        assert_eq!(fields, ["state_copy_schedule", "state_copies", "delete_delay"]);
        assert_eq!(settings.delete_delay, 0);
        assert_eq!(settings_from_json(&json!({"delete_delay": 48})).unwrap().delete_delay, 48);
        assert_eq!(settings.ui_mode, "");
        assert_eq!(settings_from_json(&json!({"ui_mode": "basic"})).unwrap().ui_mode, "basic");
        let problems = settings_from_json(&json!({"ui_mode": "expert"})).unwrap_err();
        assert_eq!(problems[0].field, "ui_mode");
        let named = settings_from_json(&json!({"instance_name": "  TrueNAS office  "})).unwrap();
        assert_eq!(named.instance_name, "TrueNAS office");
        for wrong in [json!("x".repeat(61)), json!("a\nb"), json!(5)] {
            let problems = settings_from_json(&json!({"instance_name": wrong})).unwrap_err();
            assert_eq!(problems[0].field, "instance_name");
        }
        let email = json!({"notify_format": "email", "email_host": "mail.example.com", "email_port": 587, "email_security": "starttls",
            "email_user": "me", "email_from": "backup@example.com", "email_to": ["a@example.com", " b@example.org "]});
        let settings = settings_from_json(&email).unwrap();
        assert_eq!(settings.email_to, ["a@example.com", "b@example.org"]);
        assert_eq!(settings.email_security, "starttls");
        let fields = |data: Value| -> Vec<String> {
            settings_from_json(&data)
                .unwrap_err()
                .into_iter()
                .map(|p| format!("{}:{}", p.field, p.code))
                .collect()
        };
        assert_eq!(
            fields(json!({"notify_format": "email"})),
            ["email_host:required", "email_from:required", "email_to:required"]
        );
        assert_eq!(
            fields(
                json!({"notify_format": "email", "email_host": "localhost", "email_from": "a@b", "email_to": ["x\r\nBcc: y@z.com", 5]})
            ),
            [
                "email_host:notify_address_forbidden",
                "email_from:email_invalid",
                "email_to.0:email_invalid",
                "email_to.1:email_invalid"
            ]
        );
        assert_eq!(
            fields(
                json!({"notify_format": "email", "email_host": "a b", "email_from": "a@b.c", "email_to": ["c@d.e"], "email_security": "none"})
            ),
            ["email_security:choice_invalid", "email_host:host_invalid"]
        );
        let problems = settings_from_json(&json!({"notify_on": "sometimes", "max_concurrent": 99})).unwrap_err();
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

    /// A plan names containers and projects of this machine; one of folders alone, each once.
    #[test]
    fn containers_of_a_plan() {
        let storages = vec![local("ssss0000")];
        let plan = |containers: Value, more: Value| {
            let mut document =
                json!({"name": "p", "storage": "ssss0000", "path": "a", "paths": ["/x"], "containers": containers});
            document.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            plan_from_json(&document, "pppp0000", None, &storages, &[], None)
        };
        let good = json!(["docker:cloud/*", "podman:wiki_db.1", "docker:cloud/*", "docker:cloud"]);
        assert_eq!(
            plan(good.clone(), json!({})).unwrap().containers,
            ["docker:cloud/*", "podman:wiki_db.1", "docker:cloud"]
        );
        // They run on unless it is said otherwise, and then stand still for an hour at most, as the page proposes.
        let as_proposed = plan(good.clone(), json!({})).unwrap();
        assert_eq!(
            (as_proposed.containers_meanwhile.as_str(), as_proposed.containers_minutes),
            (RUN, 60)
        );
        // Of a plan without containers nothing stands still, whatever is written.
        let stops = json!({"containers_meanwhile": "stop"});
        let meanwhile = |containers: Value| plan(containers, stops.clone()).unwrap().containers_meanwhile;
        assert_eq!((meanwhile(json!([])), meanwhile(good.clone())), (RUN.into(), "stop".into()));
        assert!(
            plan_from_json(
                &json!({"name": "p", "storage": "ssss0000", "path": "a", "paths": ["/x"]}),
                "pppp0000",
                None,
                &storages,
                &[],
                None
            )
            .unwrap()
            .containers
            .is_empty()
        );
        // A dump is of the container it names.
        let dump = json!({"database": {"kind": "mysql", "runtime": "docker", "container": "db-1"}});
        assert!(plan(good, dump).unwrap().containers.is_empty());
        for wrong in [
            "cloud",
            "docker:",
            "docker:-x",
            "docker:a/b",
            "docker:a/*/*",
            "lxc:a",
            "docker:a b",
            "docker:a\n",
            "docker:*",
        ] {
            let problems = plan(json!([wrong]), json!({})).unwrap_err();
            assert_eq!(
                (problems[0].field.as_str(), problems[0].code.as_str()),
                ("containers", "container_invalid"),
                "{wrong:?}"
            );
        }
        assert_eq!(plan(json!([7]), json!({})).unwrap_err()[0].code, "container_invalid");
        assert_eq!(plan(json!("docker:a"), json!({})).unwrap_err()[0].code, "not_list");
        let many: Vec<String> = (0..=MAX_CONTAINERS).map(|n| format!("docker:c{n}")).collect();
        assert_eq!(plan(json!(many), json!({})).unwrap_err()[0].code, "too_many");
        // Read back from the file as it was written.
        let whole = plan(json!(["docker:cloud/*"]), json!({})).unwrap();
        let config = Config::new(Settings::default(), storages.clone(), vec![whole]);
        assert_eq!(from_json(&config.to_json()), (config, Vec::new()));
    }

    #[test]
    fn whole_documents() {
        let cloud = storage_from_json(
            &json!({"name": "Cloud", "kind": "rclone", "rclone_type": "b2"}),
            "cccc0000",
            None,
        )
        .unwrap();
        let storages = vec![local("ssss0000"), cloud];
        let plan = plan_from_json(
            &json!({"name": "p", "storage": "ssss0000", "path": "a", "paths": ["/x"], "replicas": [{"id": "rrrr0000", "storage": "cccc0000", "path": "a"}]}),
            "pppp0000",
            None,
            &storages,
            &[],
            None,
        )
        .unwrap();
        let config = Config::new(Settings::default(), storages, vec![plan]);
        assert_eq!(config.repos.len(), 2);
        assert_eq!(config.repo("rrrr0000").unwrap().url, "rclone:cccc0000:a");
        assert_eq!(config.repo("rrrr0000").unwrap().name, "p → Cloud");
        assert_eq!(config.remotes.len(), 1);
        assert_eq!(config.remote("cccc0000").unwrap().kind, "b2");
        assert!(config.taken("rrrr0000") && config.taken("cccc0000") && !config.taken("zzzz0000"));
        let (read, problems) = from_json(&config.to_json());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(read, config);
        let (read, problems) = from_json(
            &json!({"settings": {"max_concurrent": 0}, "storages": [{"id": "BAD"}, {"id": "ssss0000", "name": "", "kind": "local", "location": "/r"}], "plans": [{"id": "pppp0000"}, {"id": "BAD"}]}),
        );
        assert_eq!(read, Config::default());
        assert_eq!(problems.len(), 8, "{problems:?}");
        assert_eq!(problems[0].field, "settings.max_concurrent");
        assert_eq!(problems[2].field, "storages.ssss0000.name");
        assert_eq!(from_json(&json!(1)).1.len(), 1);
        assert_eq!(new_id().len(), 8);
    }

    /// A key of Backblaze B2 that may not delete a file may hide it: on an append-only storage restic's own locks
    /// go so, whatever its options say. Any other storage is as they say.
    #[test]
    fn an_append_only_storage_of_backblaze_hides() {
        let there = |kind: &str, append_only: bool| {
            let document = json!({"name": "Cloud", "kind": "rclone", "rclone_type": kind, "options": {"hard_delete": "true"}, "append_only": append_only});
            let storage = storage_from_json(&document, "cccc0000", None).unwrap();
            let hides = storage.hides();
            assert_eq!(storage.options["hard_delete"], "true");
            let config = Config::new(Settings::default(), vec![storage], Vec::new());
            (hides, config.remotes[0].options.contains_key("hard_delete"))
        };
        assert_eq!(there("b2", false), (false, true));
        assert_eq!(there("b2", true), (true, false));
        assert_eq!(there("jottacloud", true), (false, true));
    }
}
