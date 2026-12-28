//! New releases of quickrest: whether one is out, and installing it from the page.
//!
//! Once a day the core asks GitHub for the latest release (one GET of RELEASES_URL; nothing
//! about this install is sent but the request itself). UPDATE_CHECK=false turns it off: an
//! install without internet, or one kept up to date by other means. What it found is kept
//! in the history's meta (update), so a restart does not ask again.
//! UPDATE_URL replaces the address asked (a test server).
//!
//! Installing from the page is off unless UPDATE_FROM_UI=true in the service's environment
//! (/etc/quickrest/env, root's alone: the page can never turn it on), and works for an
//! install from the package repository only (apt, dnf or pacman), where the package
//! manager checks the package against the repository's key. The core writes REQUEST_FILE
//! in CONFIG_DIR (root's alone); the package's quickrest-update.path sees it and starts
//! quickrest-update.service, a unit of its own, outside the service's sandbox, that lives
//! on when the package restarts the service, and needs no D-Bus nor polkit from the core.
//! `quickrest update` removes the request, checks UPDATE_FROM_UI again, updates quickrest
//! alone with the system's package manager (run_update; no shell), and writes how it went
//! to update-result.json in CONFIG_DIR, for the page. Every other install gets the command
//! to type.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::clock::younger;
use crate::consts::{Env, SOURCE_QUICKREST, VERSION, env_flag, env_text};
use crate::history::{self, History};
use crate::notify;
use crate::procs::LogBuffer;

// ---------------------------
//   Constants
// ---------------------------
/// The latest release of quickrest (drafts and pre-releases are never "latest").
pub const RELEASES_URL: &str = "https://api.github.com/repos/anto294/quickrest/releases/latest";
/// The package repository, of apt, dnf and pacman: where it is among the system's, the package
/// is updated with the rest of the system, and from the page too.
pub const REPOSITORY: &str = "packages.drsprojects.app";
/// How often the latest release is asked for.
pub const CHECK_EVERY: f64 = 86_400.0;
/// How often the core looks whether a check is due.
const WAKE_EVERY: Duration = Duration::from_secs(3_600);
/// The longest answer of RELEASES_URL read.
const ANSWER_LIMIT: usize = 4 << 20;
/// The key of what was found, in the history's meta.
const META_KEY: &str = "update";
/// The unit that starts the update when REQUEST_FILE appears (installed by the package).
pub const UPDATE_PATH_UNIT: &str = "/usr/lib/systemd/system/quickrest-update.path";
/// Written by the core to ask for the update, in CONFIG_DIR.
pub const REQUEST_FILE: &str = "update-request";
/// An update still "running" after this long (seconds) is taken as lost.
const RUN_LOST_AFTER: f64 = 1_800.0;
/// A request still there after this long was never taken (the path unit takes it at
/// once; the page gives up waiting after 10 minutes): it is asked again, not refused.
const REQUEST_LOST_AFTER: std::time::Duration = std::time::Duration::from_secs(600);
/// How the update went, in CONFIG_DIR.
pub const RESULT_FILE: &str = "update-result.json";
/// The address of a release's page starts so.
const PAGE_PREFIX: &str = "https://github.com/anto294/quickrest/releases/";

/// A release's tag.
static TAG: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^v(\d{1,6})\.(\d{1,6})\.(\d{1,6})$").expect("valid"));
/// The kinds of install (install_kind) the page can update: from the package repository.
pub const UPDATABLE: &[&str] = &["apt", "dnf", "pacman"];
/// The package, as the package managers name it.
const PACKAGE: &str = "quickrest";
/// Where an update with pacman makes its folder (its own list, the package downloaded): a
/// place pacman's DownloadUser can reach.
const PACMAN_SCRATCH: &str = "/var/tmp";
/// The signatures pacman requires of the repository's list and of its packages: there, and
/// made by a key the system trusts.
const PACMAN_STRICT: &str = "PackageRequired PackageTrustedOnly DatabaseRequired DatabaseTrustedOnly";
/// The signature pacman requires of the package file it installs.
const PACMAN_STRICT_FILE: &str = "PackageRequired PackageTrustedOnly";
/// A repository's name as dnf and pacman take it, never read as an option.
static REPO_NAME: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,99}$").expect("valid"));
/// What `pacman -Sp --print-format '%v %f'` says of the package: its version and its file.
static PACMAN_FOUND: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"^([0-9A-Za-z.:+~_]+-[0-9.]+) (quickrest-[0-9A-Za-z.:+~_-]+\.pkg\.tar(?:\.[a-z0-9]+)?)$").expect("valid")
});

// ---------------------------
//   version_numbers
// ---------------------------
/// The three numbers of a version ("1.2.3", "v1.2.3", "1.2.3-rc1"), or None ("dev").
pub fn version_numbers(text: &str) -> Option<(u64, u64, u64)> {
    let bare = text.strip_prefix('v').unwrap_or(text);
    let core = bare.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.').map(|n| n.parse::<u64>().ok());
    let numbers = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(numbers)
}

// ---------------------------
//   is_newer
// ---------------------------
/// Whether latest is a later version than current; never for a build without a version ("dev").
pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((version_numbers(latest), version_numbers(current)), (Some(l), Some(c)) if l > c)
}

// ---------------------------
//   uses_repository
// ---------------------------
/// Whether a file of apt, dnf or pacman uses the repository: names it, not in a comment left
/// by who took it away, nor in a part that is turned off (enabled=0, Enabled: no). A part is a
/// "[section]" of dnf's and pacman's files; of apt's *.sources, what is between empty lines.
fn uses_repository(text: &str, stanzas: bool) -> bool {
    let turned_off = |line: &str| {
        line.split_once(['=', ':']).is_some_and(|(key, value)| {
            let value = value.trim().to_ascii_lowercase();
            key.trim().eq_ignore_ascii_case("enabled") && matches!(value.as_str(), "0" | "no" | "false" | "off")
        })
    };
    let (mut named, mut off) = (false, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') || (stanzas && line.is_empty()) {
            if named && !off {
                return true;
            }
            (named, off) = (false, false);
        }
        if !line.starts_with(['#', ';']) {
            named |= line.contains(REPOSITORY);
            off |= turned_off(line);
        }
    }
    named && !off
}

/// The program, where a package puts it.
const PACKAGED: &str = "/usr/bin/quickrest";
/// The folder of install.sh, with the program in it.
const EXTRACTED: &str = "/opt/quickrest";

// ---------------------------
//   has_unit
// ---------------------------
/// Whether a unit of systemd starts exe, this program: it is the one of a package or of install.sh, which bring that unit,
/// and systemd runs the machine. root is "/" but in tests.
pub fn has_unit(root: &Path, exe: &Path) -> bool {
    (exe == Path::new(PACKAGED) || exe.starts_with(EXTRACTED)) && root.join("run/systemd/system").is_dir()
}

// ---------------------------
//   install_kind
// ---------------------------
/// How this copy was installed, under root ("/" but in tests), exe being this program.
///
/// docker (a container: updated by pulling the image), apt, dnf or pacman (the package, with
/// the repository among that program's, in a file it reads: *.list or *.sources for apt,
/// *.repo for dnf, and not turned off there), package (a .deb, .rpm or Arch package without
/// it), tarball (install.sh, under /opt/quickrest) or other (built from source).
pub fn install_kind(root: &Path, exe: &Path) -> &'static str {
    if root.join(".dockerenv").exists() || root.join("run/.containerenv").exists() {
        return "docker";
    }
    if exe.starts_with(EXTRACTED) {
        return "tarball";
    }
    if exe != Path::new(PACKAGED) {
        return "other";
    }
    let names_it = |path: &Path| {
        let stanzas = path.extension().is_some_and(|ext| ext == "sources");
        std::fs::read_to_string(path).is_ok_and(|text| uses_repository(&text, stanzas))
    };
    // A file of the folder that the program reads (one of its extensions) names it.
    let one_names_it = |folder: &str, extensions: &[&str]| {
        std::fs::read_dir(root.join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| extensions.iter().any(|known| ext == *known))
            })
            .any(|path| names_it(&path))
    };
    if one_names_it("etc/apt/sources.list.d", &["list", "sources"]) || names_it(&root.join("etc/apt/sources.list")) {
        "apt"
    } else if one_names_it("etc/yum.repos.d", &["repo"]) {
        "dnf"
    } else if names_it(&root.join("etc/pacman.conf")) {
        "pacman"
    } else {
        "package"
    }
}

// ---------------------------
//   release_of
// ---------------------------
/// What a release's JSON says that the page shows: {version, url, published}, or None when it does not look right.
fn release_of(answer: &Value) -> Option<Value> {
    let tag = answer["tag_name"].as_str()?;
    if !TAG.is_match(tag) || answer["draft"] == true || answer["prerelease"] == true {
        return None;
    }
    let url = answer["html_url"]
        .as_str()
        .filter(|u| u.starts_with(PAGE_PREFIX))
        .unwrap_or(PAGE_PREFIX);
    Some(json!({
        "version": &tag[1..],
        "url": url,
        "published": answer["published_at"].as_str().unwrap_or_default(),
    }))
}

// ---------------------------
//   Updates
// ---------------------------
/// What check_now says when UPDATE_CHECK=false: nothing was asked.
pub const CHECK_OFF: &str = "UPDATE_CHECK is off";

/// The releases: the check, what it found, and the install from the page.
pub struct Updates {
    /// UPDATE_CHECK.
    check: bool,
    /// UPDATE_FROM_UI.
    from_ui: bool,
    /// Where the latest release is asked for.
    url: String,
    /// How this copy was installed (install_kind).
    kind: &'static str,
    /// Where what was found is kept.
    history: Arc<History>,
    /// CONFIG_DIR: where the update writes how it went.
    config_dir: PathBuf,
    /// The path unit that starts the update; without it, no update from the page.
    path_unit: PathBuf,
    /// The last check's failure, until one works.
    failure: Mutex<Option<String>>,
    /// What the last check that worked found (kept in the history too): the page asks every
    /// few seconds, and must not wait on the database.
    found: Mutex<Option<Value>>,
}

// ---------------------------
//   Updates impl
// ---------------------------
impl Updates {
    /// The releases, as the environment says; program is this program, config_dir CONFIG_DIR.
    pub fn new(env: &Env, history: Arc<History>, program: &Path, config_dir: &Path) -> Arc<Self> {
        let found = history
            .get_meta(META_KEY)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok());
        Arc::new(Self {
            check: env_flag(env, "UPDATE_CHECK", true),
            from_ui: env_flag(env, "UPDATE_FROM_UI", false),
            url: match env_text(env, "UPDATE_URL") {
                "" => RELEASES_URL.to_string(),
                url => url.to_string(),
            },
            kind: install_kind(Path::new("/"), program),
            history,
            config_dir: config_dir.to_path_buf(),
            path_unit: PathBuf::from(UPDATE_PATH_UNIT),
            failure: Mutex::new(None),
            found: Mutex::new(found),
        })
    }

    /// The same, with the install kind and the path unit given (tests).
    #[cfg(test)]
    pub fn with(self: Arc<Self>, kind: &'static str, path_unit: PathBuf) -> Arc<Self> {
        let me = Arc::try_unwrap(self).ok().expect("one owner");
        Arc::new(Self { kind, path_unit, ..me })
    }

    /// What was found by the last check that worked: {version, url, published, checked}.
    fn found(&self) -> Option<Value> {
        self.found.lock().expect("not poisoned").clone()
    }

    /// Whether the latest release found is newer than this program.
    fn newer(found: Option<&Value>) -> bool {
        found
            .and_then(|f| f["version"].as_str())
            .is_some_and(|v| is_newer(v, &VERSION))
    }

    /// How the last update from the page went: {time, ok, error}, or null.
    fn last_run(&self) -> Value {
        std::fs::read_to_string(self.config_dir.join(RESULT_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null)
    }

    /// The state for the page (blocking: reads how the last update went).
    pub fn status(&self) -> Value {
        let found = self.found();
        let newer = Self::newer(found.as_ref());
        json!({
            "check": self.check,
            "from_ui": self.from_ui,
            "kind": self.kind,
            "from_repository": UPDATABLE.contains(&self.kind),
            "current": *VERSION,
            "latest": found,
            "newer": newer,
            "can_install": self.from_ui && UPDATABLE.contains(&self.kind) && newer,
            "failure": *self.failure.lock().expect("not poisoned"),
            "last_run": self.last_run(),
        })
    }

    /// Ask for the latest release now and keep what it says; Err is the reason, kept for the page too.
    pub async fn check_now(&self) -> Result<(), String> {
        if !self.check {
            return Err(CHECK_OFF.into());
        }
        let result = match notify::get_json(&self.url, ANSWER_LIMIT).await {
            Ok(answer) => release_of(&answer).ok_or_else(|| "the answer does not name a release".to_string()),
            Err(err) => Err(err.text),
        };
        let release = match result {
            Ok(release) => release,
            Err(text) => {
                *self.failure.lock().expect("not poisoned") = Some(text.clone());
                return Err(text);
            }
        };
        *self.failure.lock().expect("not poisoned") = None;
        let mut kept = release;
        kept["checked"] = json!(history::now());
        *self.found.lock().expect("not poisoned") = Some(kept.clone());
        let history = Arc::clone(&self.history);
        tokio::task::spawn_blocking(move || history.set_meta(META_KEY, &kept.to_string()))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| format!("cannot keep it: {err}"))
    }

    /// Whether a check is due: on, and none worked in the last CHECK_EVERY.
    fn due(&self, now: f64) -> bool {
        self.check
            && self
                .found()
                .and_then(|f| f["checked"].as_f64())
                .is_none_or(|checked| !younger(checked, now, CHECK_EVERY))
    }

    /// Check when due, until stop; each failure and each new release goes to the log.
    pub async fn run(self: Arc<Self>, logs: Arc<LogBuffer>, stop: CancellationToken) {
        loop {
            if self.due(history::now()) {
                let before = self.found().and_then(|f| f["version"].as_str().map(String::from));
                if let Err(text) = self.check_now().await {
                    logs.add(SOURCE_QUICKREST, &format!("WARNING: cannot check for a new release: {text}"));
                } else {
                    let found = self.found();
                    let after = found.as_ref().and_then(|f| f["version"].as_str().map(String::from));
                    if Self::newer(found.as_ref()) && after != before {
                        logs.add(
                            SOURCE_QUICKREST,
                            &format!("QuickRest {} is out (this is {})", after.unwrap_or_default(), *VERSION),
                        );
                    }
                }
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(WAKE_EVERY) => {}
            }
        }
    }

    /// Ask for the update from the page: Err is a code for the page (error.<code>) and,
    /// when it cannot start, why (for the log).
    pub async fn install(&self) -> Result<(), (&'static str, String)> {
        if !self.from_ui {
            return Err(("update_not_allowed", String::new()));
        }
        if !UPDATABLE.contains(&self.kind) {
            return Err(("update_not_here", String::new()));
        }
        if !Self::newer(self.found().as_ref()) {
            return Err(("update_none", String::new()));
        }
        let (dir, path_unit) = (self.config_dir.clone(), self.path_unit.clone());
        tokio::task::spawn_blocking(move || request_update(&dir, &path_unit))
            .await
            .map_err(|err| ("update_cannot_start", err.to_string()))?
    }
}

/// Write the request the path unit waits for (blocking), unless an update is asked or
/// running already. A request left from before, never taken (the path unit was off), is
/// written again.
fn request_update(dir: &Path, path_unit: &Path) -> Result<(), (&'static str, String)> {
    if !path_unit.exists() {
        return Err(("update_cannot_start", format!("{} is not installed", path_unit.display())));
    }
    let last: Value = std::fs::read_to_string(dir.join(RESULT_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let begun = last["time"].as_f64().filter(|_| last["running"] == true);
    let running = begun.is_some_and(|at| younger(at, history::now(), RUN_LOST_AFTER));
    if running {
        return Err(("update_running", String::new()));
    }
    let path = dir.join(REQUEST_FILE);
    let never_taken = std::fs::symlink_metadata(&path)
        .and_then(|meta| meta.modified())
        // One dated later than now, by a clock that was wrong, would be a new one for years.
        .is_ok_and(|at| at.elapsed().unwrap_or_else(|ahead| ahead.duration()) > REQUEST_LOST_AFTER);
    if never_taken {
        let _ = std::fs::remove_file(&path);
    }
    let request = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path);
    match request {
        Ok(_) => {
            let _ = std::fs::remove_file(dir.join(RESULT_FILE));
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(("update_running", String::new())),
        Err(err) => Err(("update_cannot_start", err.to_string())),
    }
}

// ---------------------------
//   run_update
// ---------------------------
/// The programs `quickrest update` runs, and where it reads and writes: the system's, or
/// stand-ins in tests.
pub struct Programs {
    /// apt-get.
    pub apt: String,
    /// dnf.
    pub dnf: String,
    /// pacman.
    pub pacman: String,
    /// pacman-conf: pacman's settings as pacman reads them, included files and all.
    pub pacman_conf: String,
    /// vercmp: which of two versions pacman takes for the later.
    pub vercmp: String,
    /// The root of the system's files ("/" but in tests).
    pub root: PathBuf,
    /// Where an update with pacman makes its folder (PACMAN_SCRATCH but in tests).
    pub scratch: PathBuf,
}

impl Programs {
    /// The system's own.
    pub fn system() -> Self {
        Self {
            apt: "apt-get".into(),
            dnf: "dnf".into(),
            pacman: "pacman".into(),
            pacman_conf: "pacman-conf".into(),
            vercmp: "vercmp".into(),
            root: PathBuf::from("/"),
            scratch: PathBuf::from(PACMAN_SCRATCH),
        }
    }
}

/// The command that updates each kind of install (install_kind) by hand, as the page gives it.
const BY_HAND: [(&str, &str); 7] = [
    ("apt", "sudo apt update && sudo apt install --only-upgrade quickrest"),
    ("dnf", "sudo dnf upgrade --refresh quickrest"),
    ("pacman", "sudo pacman -Syu"),
    (
        "package",
        "sudo apt install ./quickrest_*.deb   # or: dnf install ./quickrest-*.rpm, pacman -U quickrest-*.pkg.tar.zst",
    ),
    (
        "tarball",
        "curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh\nsudo sh get.sh",
    ),
    ("docker", "docker compose pull && docker compose up -d"),
    ("other", "git pull && cargo build --release --locked"),
];

// ---------------------------
//   how_by_hand
// ---------------------------
/// How a kind of install is updated by hand, for who types `quickrest update`: that is what the page starts, with
/// the settings of the service, and does nothing without.
pub fn how_by_hand(kind: &str) -> String {
    let command = BY_HAND.iter().find(|(of, _)| *of == kind).map_or("", |(_, command)| command);
    let words = crate::cli::text(&format!("update.how_{kind}"), &[]);
    format!("{words}\n\n  {}\n", command.replace('\n', "\n  "))
}

/// `quickrest update` (quickrest-update.service): take the request away, then, if
/// UPDATE_FROM_UI allows it and this install is from the package repository (kind, as
/// install_kind says), update quickrest alone with the system's package manager; how it
/// went goes to RESULT_FILE in CONFIG_DIR ({"running": true} meanwhile). The programs'
/// output goes to this process's own (the journal of the unit). Ok too when the repository
/// had nothing newer: the page sees the same version answer.
pub async fn run_update(env: &Env, kind: &str, programs: &Programs) -> Result<(), String> {
    let config_dir = PathBuf::from(match env_text(env, "CONFIG_DIR") {
        "" => crate::consts::DEFAULT_CONFIG_DIR,
        dir => dir,
    });
    // The path unit starts this again while the request is there: it goes first.
    let _ = std::fs::remove_file(config_dir.join(REQUEST_FILE));
    let write = |record: &Value| {
        let _ = crate::storage::write_atomic(&config_dir.join(RESULT_FILE), record.to_string().as_bytes());
    };
    let refused = if !env_flag(env, "UPDATE_FROM_UI", false) {
        Some("UPDATE_FROM_UI is not true in the environment of the update".to_string())
    } else if !UPDATABLE.contains(&kind) {
        Some(format!(
            "this install ({kind}) is not from the package repository: update it by hand"
        ))
    } else {
        None
    };
    if let Some(text) = refused {
        write(&json!({"time": history::now(), "ok": false, "error": text}));
        return Err(text);
    }
    write(&json!({"time": history::now(), "running": true}));
    // The package manager runs as from a root shell, with its umask (022) and not quickrest's
    // own (077): what it makes is for others too, such as the folders where pacman's user
    // alpm writes what it downloads, or the database of the packages that every user reads.
    // This process is the update's alone; its one file, the record, is 0600 whatever the umask.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o022));
    let result = match kind {
        "dnf" => with_dnf(programs).await,
        "pacman" => with_pacman(programs).await,
        _ => with_apt(&programs.apt, env).await,
    };
    let record = json!({
        "time": history::now(),
        "ok": result.is_ok(),
        "error": result.as_ref().err(),
    });
    write(&record);
    result
}

/// Run program with args, its output going to this process's own; Err says that it could
/// not run, or which step (what) ended badly.
async fn run(program: &str, what: &str, args: &[&str], env: &[(&str, &str)]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .status()
        .await;
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{program} {what} ended with {status}")),
        Err(err) => Err(format!("cannot run {program}: {err}")),
    }
}

/// Run program with args and give what it printed; what it says of errors goes to this
/// process's own output. Err as run.
async fn output(program: &str, what: &str, args: &[&str]) -> Result<String, String> {
    let done = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .await
        .map_err(|err| format!("cannot run {program}: {err}"))?;
    if !done.status.success() {
        return Err(format!("{program} {what} ended with {}", done.status));
    }
    String::from_utf8(done.stdout).map_err(|_| format!("{program} {what} printed something that is not text"))
}

/// apt: read the lists again, then upgrade quickrest alone, keeping the configuration files. The proxy
/// of the environment is one for it too, under names in small letters: it reads no others, unlike dnf
/// and pacman.
async fn with_apt(apt: &str, env: &Env) -> Result<(), String> {
    let proxies = crate::proxy::Proxies::from_env(env)?.environment();
    let small: Vec<(String, String)> = proxies
        .into_iter()
        .map(|(name, value)| (name.to_lowercase(), value))
        .collect();
    let mut quiet = vec![("DEBIAN_FRONTEND", "noninteractive")];
    quiet.extend(small.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    run(apt, "update", &["update", "-q"], &quiet).await?;
    let install = [
        "install",
        "-y",
        "-q",
        "--only-upgrade",
        "-o",
        "Dpkg::Options::=--force-confdef",
        "-o",
        "Dpkg::Options::=--force-confold",
        PACKAGE,
    ];
    run(apt, "install", &install, &quiet).await
}

/// dnf: upgrade quickrest alone, from QuickRest's repository alone (dnf_repositories), its
/// list read again and its signature checked against the repository's key first, whatever
/// the repository's file says (the packages are not signed one by one: the signed list
/// holds their checksums). That repository out of reach is a failure, not "nothing newer",
/// and nothing quickrest only recommends comes with it.
async fn with_dnf(programs: &Programs) -> Result<(), String> {
    let names = dnf_repositories(&programs.root);
    if names.is_empty() {
        return Err(format!("no repository turned on in /etc/yum.repos.d names {REPOSITORY}"));
    }
    let mut args = vec![
        "-y".to_string(),
        "upgrade".into(),
        "--refresh".into(),
        "--setopt=install_weak_deps=0".into(),
    ];
    for name in &names {
        args.push(format!("--repo={name}"));
        args.push(format!("--setopt={name}.skip_if_unavailable=0"));
        args.push(format!("--setopt={name}.repo_gpgcheck=1"));
    }
    args.push(PACKAGE.into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run(&programs.dnf, "upgrade", &args, &[]).await
}

/// dnf's repositories that are QuickRest's: the sections of /etc/yum.repos.d/*.repo under
/// root with a line that names REPOSITORY (not one commented out), and not turned off.
fn dnf_repositories(root: &Path) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("etc/yum.repos.d"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "repo"))
        .collect();
    files.sort();
    let mut names: Vec<String> = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        // Each section: its name, whether a line names the repository, whether it is off.
        let mut sections: Vec<(String, bool, bool)> = Vec::new();
        for line in text.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                sections.push((name.trim().to_string(), false, false));
            } else if let Some(section) = sections.last_mut()
                && !line.starts_with(['#', ';'])
            {
                section.1 |= line.contains(REPOSITORY);
                if let Some((key, value)) = line.split_once('=')
                    && key.trim() == "enabled"
                {
                    section.2 = matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "no" | "false" | "off");
                }
            }
        }
        for (name, names_it, off) in sections {
            if names_it && !off && REPO_NAME.is_match(&name) && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// pacman: quickrest alone, from its repository, never a partial upgrade.
///
/// `pacman -Sy` reads every list of the system again, and installing one package after it
/// leaves the rest of the system older than its lists: a partial upgrade, which Arch does
/// not support. So the system's lists are left as they are. QuickRest's repository is read
/// into a list of this update's own, in a folder of its own under scratch (where pacman's
/// DownloadUser can write), the signatures of the list and of the package required. When
/// the repository has a later version (vercmp), the package is downloaded there and
/// checked, then installed alone with `pacman -U`, its signature required again and no
/// repository at hand, so that nothing else can come with it. A quickrest in IgnorePkg is
/// left as it is. Everything else is the system's settings, as pacman-conf reads them.
async fn with_pacman(programs: &Programs) -> Result<(), String> {
    let conf = programs.pacman_conf.as_str();
    let (name, servers) = pacman_repository(conf).await?;
    if ignored_by(&output(conf, "IgnorePkg", &["IgnorePkg"]).await?, PACKAGE) {
        return Err(format!(
            "{PACKAGE} is in IgnorePkg of pacman's settings: it stays at its version"
        ));
    }
    let options = pacman_options(&output(conf, "settings", &[]).await?);
    let folder = tempfile::Builder::new()
        .prefix("quickrest-update.")
        .tempdir_in(&programs.scratch)
        .map_err(|err| format!("cannot make a folder in {}: {err}", programs.scratch.display()))?;
    let here = folder.path();
    std::fs::set_permissions(here, std::fs::Permissions::from_mode(0o755))
        .and_then(|()| std::fs::DirBuilder::new().mode(0o755).create(here.join("db")))
        .and_then(|()| std::fs::DirBuilder::new().mode(0o755).create(here.join("cache")))
        .map_err(|err| format!("cannot make a folder in {}: {err}", here.display()))?;
    // The list of its own: this repository alone, its list and packages signed.
    let servers: Vec<String> = servers.iter().map(|server| format!("Server = {server}\n")).collect();
    let list = format!(
        "{}DBPath = {here}/db/\nCacheDir = {here}/cache/\n\n[{name}]\nSigLevel = {PACMAN_STRICT}\n{}",
        options_without(&options, &["DBPath", "CacheDir"]),
        servers.concat(),
        here = here.display(),
    );
    // The install: the system's settings, the file's signature required, no repository.
    let install = format!(
        "{}LocalFileSigLevel = {PACMAN_STRICT_FILE}\n",
        options_without(&options, &["LocalFileSigLevel"])
    );
    let (list_conf, install_conf) = (here.join("list.conf"), here.join("install.conf"));
    std::fs::write(&list_conf, list)
        .and_then(|()| std::fs::write(&install_conf, install))
        .map_err(|err| format!("cannot write pacman's settings in {}: {err}", here.display()))?;
    let (list_conf, install_conf) = (list_conf.to_string_lossy(), install_conf.to_string_lossy());
    let pacman = programs.pacman.as_str();
    run(pacman, "-Sy", &["--config", &list_conf, "-Sy", "--noconfirm"], &[]).await?;
    let found = output(
        pacman,
        "-Sp",
        &[
            "--config",
            &list_conf,
            "-Sp",
            "--nodeps",
            "--nodeps",
            "--print-format",
            "%v %f",
            PACKAGE,
        ],
    )
    .await?;
    let Some((version, file)) = found.lines().find_map(|line| {
        PACMAN_FOUND
            .captures(line.trim())
            .map(|c| (c[1].to_string(), c[2].to_string()))
    }) else {
        return Err(format!(
            "pacman did not say which {PACKAGE} the repository has: {}",
            found.trim()
        ));
    };
    let installed = output(pacman, "-Q", &["--config", &install_conf, "-Q", PACKAGE]).await?;
    let installed = installed.split_whitespace().nth(1).unwrap_or_default();
    if output(&programs.vercmp, "of the versions", &[&version, installed])
        .await?
        .trim()
        != "1"
    {
        return Ok(());
    }
    let download = ["--config", &list_conf, "-Sw", "--noconfirm", "--nodeps", "--nodeps", PACKAGE];
    run(pacman, "-Sw", &download, &[]).await?;
    let package = here.join("cache").join(&file);
    run(
        pacman,
        "-U",
        &["--config", &install_conf, "-U", "--noconfirm", &package.to_string_lossy()],
        &[],
    )
    .await
}

/// QuickRest's repository among pacman's (conf: pacman-conf): its name and its servers, the
/// first whose servers name REPOSITORY.
async fn pacman_repository(conf: &str) -> Result<(String, Vec<String>), String> {
    let names = output(conf, "--repo-list", &["--repo-list"]).await?;
    for name in names.split_whitespace().filter(|name| REPO_NAME.is_match(name)) {
        let said = output(conf, "Server", &[&format!("--repo={name}"), "Server"]).await?;
        let servers: Vec<String> = said
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect();
        if servers.iter().any(|server| server.contains(REPOSITORY)) {
            return Ok((name.to_string(), servers));
        }
    }
    Err(format!("no repository in pacman's settings names {REPOSITORY}"))
}

/// The lines of the [options] section of pacman-conf's whole account of the settings.
fn pacman_options(said: &str) -> Vec<String> {
    said.lines()
        .skip_while(|line| line.trim() != "[options]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// An [options] section of lines, without the directives named in left_out.
fn options_without(lines: &[String], left_out: &[&str]) -> String {
    let mut text = String::from("[options]\n");
    for line in lines {
        let directive = line.split('=').next().unwrap_or_default().trim();
        if !left_out.contains(&directive) {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// Whether pacman leaves name out of its updates (patterns: IgnorePkg, one a word): the last
/// pattern that matches decides, one starting with ! keeps it in, as libalpm reads them.
fn ignored_by(patterns: &str, name: &str) -> bool {
    let patterns: Vec<&str> = patterns.split_whitespace().collect();
    for pattern in patterns.iter().rev() {
        let inverted = pattern.starts_with('!');
        let bare = if inverted || pattern.starts_with('\\') {
            &pattern[1..]
        } else {
            pattern
        };
        if fnmatch(bare.as_bytes(), name.as_bytes()) {
            return !inverted;
        }
    }
    false
}

/// Whether text matches pattern as fnmatch(3) without flags reads it: * any run of
/// characters, ? any one, [...] one of a set (ranges a-z; ! or ^ first for the others), \
/// the next one as it is; a [ that no ] closes is itself.
fn fnmatch(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|skip| fnmatch(rest, &text[skip..])),
        Some((b'?', rest)) => text.split_first().is_some_and(|(_, tail)| fnmatch(rest, tail)),
        Some((b'[', rest)) => match bracket(rest) {
            Some((negated, inside, after)) => text
                .split_first()
                .is_some_and(|(&c, tail)| in_set(inside, c) != negated && fnmatch(after, tail)),
            None => text.first() == Some(&b'[') && fnmatch(rest, &text[1..]),
        },
        Some((b'\\', rest)) if !rest.is_empty() => text.first() == Some(&rest[0]) && fnmatch(&rest[1..], &text[1..]),
        Some((&c, rest)) => text.first() == Some(&c) && fnmatch(rest, &text[1..]),
    }
}

/// The set of a [...] (rest: what follows the [): whether it is negated, its inside, and what
/// follows its ]; None when no ] closes it. A ] first in the set is itself.
fn bracket(rest: &[u8]) -> Option<(bool, &[u8], &[u8])> {
    let negated = matches!(rest.first(), Some(b'!' | b'^'));
    let start = usize::from(negated);
    let close = rest.get(start + 1..)?.iter().position(|&c| c == b']')? + start + 1;
    Some((negated, &rest[start..close], &rest[close + 1..]))
}

/// Whether c is in the inside of a set: characters, and ranges such as a-z.
fn in_set(inside: &[u8], c: u8) -> bool {
    let mut at = 0;
    while at < inside.len() {
        if at + 2 < inside.len() && inside[at + 1] == b'-' {
            if (inside[at]..=inside[at + 2]).contains(&c) {
                return true;
            }
            at += 3;
        } else {
            if inside[at] == c {
                return true;
            }
            at += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The releases with a history in dir, asking url.
    fn updates(dir: &Path, url: &str, from_ui: bool) -> Arc<Updates> {
        let history = Arc::new(History::open(&dir.join("h.db")).unwrap());
        let env: Env = [
            ("UPDATE_URL".to_string(), url.to_string()),
            ("UPDATE_FROM_UI".to_string(), from_ui.to_string()),
        ]
        .into_iter()
        .collect();
        Updates::new(&env, history, Path::new("/usr/local/bin/quickrest"), dir)
    }

    /// An HTTP server on loopback answering every request with status and body; its address.
    async fn server(status: u16, body: String) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        format!("http://{address}/latest")
    }

    /// An executable script at path.
    fn script(path: &Path, text: &str) {
        crate::procs::tests::program(path, &format!("#!/bin/sh\n{text}\n"));
    }

    #[test]
    fn versions() {
        assert_eq!(version_numbers("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(version_numbers("0.1.1-rc1"), Some((0, 1, 1)));
        assert_eq!(version_numbers("dev"), None);
        assert_eq!(version_numbers("1.2"), None);
        assert_eq!(version_numbers("1.2.3.4"), None);
        assert!(is_newer("0.1.2", "0.1.1"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("0.1.2", "dev"));
    }

    /// A repository that is there and turned off is not one to update from.
    #[test]
    fn repositories_turned_off() {
        let address = format!("https://{REPOSITORY}/quickrest");
        let dnf = |more: &str| format!("[other]\nenabled=0\n\n[quickrest]\nname=QuickRest\nbaseurl={address}/rpm\n\n{more}\n");
        for on in [
            "",
            "enabled=1",
            "enabled = true",
            "# enabled=0",
            "; enabled=0",
            "gpgcheck=0",
            "[last]\nenabled=0",
        ] {
            assert!(uses_repository(&dnf(on), false), "{on}");
        }
        for off in ["enabled=0", " Enabled = No", "enabled=false"] {
            assert!(!uses_repository(&dnf(off), false), "{off}");
        }
        let apt = |more: &str| {
            format!("Enabled: no\nURIs: https://other/\n\nTypes: deb\nURIs: {address}/deb\n{more}\nSuites: stable\n")
        };
        assert!(uses_repository(&apt("Enabled: yes"), true) && uses_repository(&apt("Components: main"), true));
        assert!(!uses_repository(&apt("Enabled: no"), true));
        assert!(uses_repository(
            &format!("deb [signed-by=/k] {address}/deb stable main\n"),
            false
        ));
        for left in [
            format!("# deb {address}/deb stable main\n"),
            format!("[quickrest]\n;baseurl={address}/rpm\n"),
        ] {
            assert!(!uses_repository(&left, false), "{left}");
        }
        assert!(uses_repository(
            &format!("[core]\n\n[quickrest]\nServer = {address}/arch\n"),
            false
        ));
    }

    /// The page and the terminal give the same command for each kind of install, with words for each.
    #[test]
    fn updated_by_hand_as_the_page_says() {
        let page = include_str!("../web/updates.js");
        let page = page.split("const UPDATE_COMMANDS = {").nth(1).unwrap();
        let page = page.split("\n};").next().unwrap();
        for (kind, command) in BY_HAND {
            let told = format!("\n  {kind}: {},", serde_json::to_string(command).unwrap());
            assert!(page.contains(&told), "{told}");
            let said = how_by_hand(kind);
            assert!(
                said.contains(command.lines().next().unwrap()) && !said.contains("update.how_"),
                "{said}"
            );
        }
        assert_eq!(page.trim().lines().count(), BY_HAND.len(), "every one of the page");
    }

    /// The program that a unit starts: a package's or install.sh's, where systemd runs the machine.
    #[test]
    fn the_program_of_a_unit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let installed = ["/usr/bin/quickrest", "/opt/quickrest/bin/quickrest"].map(Path::new);
        assert!(!installed.iter().any(|exe| has_unit(root, exe)));
        std::fs::create_dir_all(root.join("run/systemd/system")).unwrap();
        assert!(installed.iter().all(|exe| has_unit(root, exe)));
        let built = ["/home/x/target/debug/quickrest", "/usr/local/bin/quickrest"].map(Path::new);
        assert!(!built.iter().any(|exe| has_unit(root, exe)));
    }

    #[test]
    fn kinds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let usr = Path::new("/usr/bin/quickrest");
        assert_eq!(install_kind(root, Path::new("/opt/quickrest/quickrest")), "tarball");
        assert_eq!(install_kind(root, Path::new("/home/x/target/debug/quickrest")), "other");
        assert_eq!(install_kind(root, usr), "package");
        std::fs::create_dir_all(root.join("etc/apt/sources.list.d")).unwrap();
        std::fs::write(root.join("etc/apt/sources.list.d/other.list"), "deb http://deb.debian.org x").unwrap();
        assert_eq!(install_kind(root, usr), "package");
        // Arch: a section of pacman.conf, not one commented out.
        let conf = root.join("etc/pacman.conf");
        std::fs::write(
            &conf,
            "#[drsprojects]\n#Server = https://packages.drsprojects.app/arch/$arch\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "package");
        std::fs::write(&conf, "[drsprojects]\nServer = https://packages.drsprojects.app/arch/$arch\n").unwrap();
        assert_eq!(install_kind(root, usr), "pacman");
        std::fs::remove_file(&conf).unwrap();
        // A copy left beside, in a file apt or dnf does not read, is not the repository.
        std::fs::write(
            root.join("etc/apt/sources.list.d/drsprojects.sources.bak"),
            "Types: deb\nURIs: https://packages.drsprojects.app/apt\nSuites: trixie\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "package");
        // Fedora.
        std::fs::create_dir_all(root.join("etc/yum.repos.d")).unwrap();
        std::fs::write(
            root.join("etc/yum.repos.d/fedora.repo"),
            "[fedora]\nmetalink=https://mirrors.fedoraproject.org/x\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "package");
        std::fs::write(
            root.join("etc/yum.repos.d/drsprojects.repo.rpmsave"),
            "[drsprojects]\nbaseurl=https://packages.drsprojects.app/rpm/fedora/45\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "package");
        let repo = root.join("etc/yum.repos.d/drsprojects.repo");
        std::fs::write(
            &repo,
            "[drsprojects]\nbaseurl=https://packages.drsprojects.app/rpm/fedora/45\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "dnf");
        std::fs::remove_file(&repo).unwrap();
        std::fs::write(
            root.join("etc/apt/sources.list.d/drsprojects.sources"),
            "Types: deb\nURIs: https://packages.drsprojects.app/apt\nSuites: trixie\n",
        )
        .unwrap();
        assert_eq!(install_kind(root, usr), "apt");
        std::fs::write(root.join(".dockerenv"), "").unwrap();
        assert_eq!(install_kind(root, usr), "docker");
    }

    #[test]
    fn releases() {
        let good = json!({"tag_name": "v1.2.3", "html_url": "https://github.com/anto294/quickrest/releases/tag/v1.2.3", "published_at": "2026-12-01T10:00:00Z"});
        assert_eq!(release_of(&good).unwrap()["version"], "1.2.3");
        let elsewhere = json!({"tag_name": "v1.2.3", "html_url": "https://evil.example/x"});
        assert_eq!(release_of(&elsewhere).unwrap()["url"], PAGE_PREFIX);
        for bad in [
            json!({"tag_name": "1.2.3"}),
            json!({"tag_name": "v1.2.3-rc1"}),
            json!({"tag_name": "v1.2.3", "prerelease": true}),
            json!({"tag_name": "v1.2.3", "draft": true}),
            json!({}),
        ] {
            assert!(release_of(&bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn checks_and_installs() {
        let dir = tempfile::tempdir().unwrap();
        let body = json!({"tag_name": "v999.0.0", "html_url": "https://github.com/anto294/quickrest/releases/tag/v999.0.0", "published_at": "x"}).to_string();
        let url = server(200, body).await;
        let up = updates(dir.path(), &url, false);
        assert!(up.due(history::now()));
        let status = up.status();
        assert_eq!(status["latest"], Value::Null);
        assert_eq!(status["newer"], false);
        up.check_now().await.unwrap();
        assert!(!up.due(history::now()));
        assert!(up.due(history::now() + CHECK_EVERY));
        assert!(up.due(history::now() - 86400.0), "one of tomorrow, by a clock that was ahead");
        let status = up.status();
        assert_eq!(status["latest"]["version"], "999.0.0");
        assert_eq!(status["newer"], true);
        assert_eq!(status["kind"], "other");
        assert_eq!(status["can_install"], false);
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_not_allowed"));

        let up = updates(dir.path(), &url, true);
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_not_here"));
        // Without the path unit, the update cannot start.
        let unit = dir.path().join("quickrest-update.path");
        let up = up.with("package", unit.clone());
        assert_eq!(up.status()["from_repository"], false);
        assert_eq!(up.status()["can_install"], false);
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_not_here"));
        for kind in ["dnf", "pacman", "apt"] {
            let status = updates(dir.path(), &url, true).with(kind, unit.clone()).status();
            assert_eq!(
                (status["from_repository"].clone(), status["can_install"].clone()),
                (json!(true), json!(true)),
                "{kind}"
            );
        }
        let up = up.with("apt", unit.clone());
        assert_eq!(up.status()["can_install"], true);
        let (code, said) = up.install().await.unwrap_err();
        assert_eq!(code, "update_cannot_start");
        assert!(said.contains("not installed"), "{said}");
        // With it: the request is written once; asked again, an update is under way.
        std::fs::write(&unit, "").unwrap();
        assert_eq!(up.install().await, Ok(()));
        assert!(dir.path().join(REQUEST_FILE).exists());
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_running"));
        // A request never taken (the path unit was off) is asked again, not refused for ever.
        // Nor is one written by a clock that was ahead.
        let (now, day) = (std::time::SystemTime::now(), std::time::Duration::from_secs(86400));
        for at in [now - REQUEST_LOST_AFTER - std::time::Duration::from_secs(1), now + day] {
            let request = std::fs::File::options().write(true).open(dir.path().join(REQUEST_FILE));
            request.unwrap().set_modified(at).unwrap();
            assert_eq!(up.install().await, Ok(()));
            let age = std::fs::metadata(dir.path().join(REQUEST_FILE))
                .unwrap()
                .modified()
                .unwrap()
                .elapsed()
                .unwrap();
            assert!(age < REQUEST_LOST_AFTER);
        }
        std::fs::remove_file(dir.path().join(REQUEST_FILE)).unwrap();
        // One running (and not lost) is not asked for again.
        let running = json!({"time": history::now(), "running": true}).to_string();
        std::fs::write(dir.path().join(RESULT_FILE), &running).unwrap();
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_running"));
        for at in [history::now() - RUN_LOST_AFTER - 1.0, history::now() + 86400.0] {
            let lost = json!({"time": at, "running": true}).to_string();
            std::fs::write(dir.path().join(RESULT_FILE), lost).unwrap();
            assert_eq!(up.install().await, Ok(()));
            std::fs::remove_file(dir.path().join(REQUEST_FILE)).unwrap();
        }
    }

    #[tokio::test]
    async fn no_check_when_off() {
        let dir = tempfile::tempdir().unwrap();
        let history = Arc::new(History::open(&dir.path().join("h.db")).unwrap());
        // An address nothing answers on: a request would fail differently.
        let env: Env = [("UPDATE_URL", "http://127.0.0.1:9/latest"), ("UPDATE_CHECK", "false")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let up = Updates::new(&env, history, Path::new("/usr/local/bin/quickrest"), dir.path());
        assert_eq!(up.check_now().await, Err(CHECK_OFF.to_string()));
        assert_eq!(up.status()["failure"], Value::Null);
    }

    #[tokio::test]
    async fn nothing_newer() {
        let dir = tempfile::tempdir().unwrap();
        let body = json!({"tag_name": "v0.0.1", "html_url": "x"}).to_string();
        let up = updates(dir.path(), &server(200, body).await, true).with("apt", dir.path().join("unit"));
        up.check_now().await.unwrap();
        assert_eq!(up.status()["newer"], false);
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_none"));
    }

    #[tokio::test]
    async fn failed_checks() {
        let dir = tempfile::tempdir().unwrap();
        let up = updates(dir.path(), &server(500, "{}".into()).await, false);
        assert!(up.check_now().await.unwrap_err().contains("HTTP 500"));
        assert!(up.status()["failure"].as_str().unwrap().contains("HTTP 500"));
        let up = updates(dir.path(), &server(200, "{\"tag_name\": 1}".into()).await, false);
        assert!(up.check_now().await.unwrap_err().contains("does not name"));
        let up = updates(dir.path(), &server(200, "not json".into()).await, false);
        assert!(up.check_now().await.unwrap_err().contains("not JSON"));
        let up = updates(dir.path(), "ftp://x/y", false);
        assert!(up.check_now().await.is_err());
        let up = updates(dir.path(), "not a url", false);
        assert!(up.check_now().await.is_err());
    }

    #[tokio::test]
    async fn the_loop_checks_then_stops() {
        let dir = tempfile::tempdir().unwrap();
        let body = json!({"tag_name": "v999.0.0", "html_url": "x"}).to_string();
        let up = updates(dir.path(), &server(200, body).await, false);
        let logs = LogBuffer::new(100, false);
        let stop = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&up).run(Arc::clone(&logs), stop.clone()));
        while up.found().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.cancel();
        task.await.unwrap();
        let lines: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(lines.iter().any(|l| l.contains("999.0.0 is out")), "{lines:?}");

        // What was found is read at the start: a check is due again.
        History::open(&dir.path().join("h.db"))
            .unwrap()
            .set_meta(META_KEY, "{}")
            .unwrap();
        let up = updates(dir.path(), &server(500, "{}".into()).await, false);
        let stop = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&up).run(Arc::clone(&logs), stop.clone()));
        while up.failure.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.cancel();
        task.await.unwrap();
        let lines: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(
            lines.iter().any(|l| l.contains("cannot check for a new release")),
            "{lines:?}"
        );
    }

    /// The programs of the update, all stand-ins in dir (written by the test), dir the root.
    fn stand_ins(dir: &Path) -> Programs {
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.join("scratch")).unwrap();
        Programs {
            apt: at("apt-get"),
            dnf: at("dnf"),
            pacman: at("pacman"),
            pacman_conf: at("pacman-conf"),
            vercmp: at("vercmp"),
            root: dir.to_path_buf(),
            scratch: dir.join("scratch"),
        }
    }

    /// The environment of the update: CONFIG_DIR dir, UPDATE_FROM_UI as said.
    fn update_env(dir: &Path, from_ui: bool) -> Env {
        [
            ("CONFIG_DIR".to_string(), dir.to_string_lossy().into_owned()),
            ("UPDATE_FROM_UI".to_string(), from_ui.to_string()),
        ]
        .into_iter()
        .collect()
    }

    #[tokio::test]
    async fn the_update_itself() {
        let dir = tempfile::tempdir().unwrap();
        let programs = stand_ins(dir.path());
        let apt = Path::new(&programs.apt);
        // Not allowed in its own environment: nothing runs, and the request is gone.
        std::fs::write(dir.path().join(REQUEST_FILE), "").unwrap();
        let err = run_update(&update_env(dir.path(), false), "apt", &programs)
            .await
            .unwrap_err();
        assert!(err.contains("UPDATE_FROM_UI"), "{err}");
        assert!(!dir.path().join(REQUEST_FILE).exists());
        let env = update_env(dir.path(), true);
        script(apt, &format!("echo \"$@\" >> {}/calls", dir.path().display()));
        // Not from the package repository: refused, and nothing runs.
        let err = run_update(&env, "tarball", &programs).await.unwrap_err();
        assert!(err.contains("not from the package repository"), "{err}");
        assert!(!dir.path().join("calls").exists());
        let up = updates(dir.path(), "http://x", true);
        assert_eq!(up.status()["last_run"]["ok"], false);
        run_update(&env, "apt", &programs).await.unwrap();
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert!(calls.starts_with("update -q\ninstall -y -q --only-upgrade"), "{calls}");
        assert_eq!(up.status()["last_run"]["ok"], true);
        // The proxy of the environment, under the names that apt reads.
        script(
            apt,
            &format!(
                "echo \"$https_proxy|$http_proxy|$no_proxy\" >> {}/through",
                dir.path().display()
            ),
        );
        let mut behind = env.clone();
        for (name, value) in [("HTTPS_PROXY", "proxy.example:3128"), ("NO_PROXY", ".lan")] {
            behind.insert(name.into(), value.into());
        }
        run_update(&behind, "apt", &programs).await.unwrap();
        let through = std::fs::read_to_string(dir.path().join("through")).unwrap();
        assert_eq!(through, "http://proxy.example:3128/||.lan\n".repeat(2));

        script(apt, "[ \"$1\" = update ] && exit 0; exit 3");
        let err = run_update(&env, "apt", &programs).await.unwrap_err();
        assert!(err.contains("install ended"), "{err}");
        assert_eq!(up.status()["last_run"]["ok"], false);
        let gone = Programs {
            apt: "/nonexistent/apt-get".into(),
            ..stand_ins(dir.path())
        };
        let err = run_update(&env, "apt", &gone).await.unwrap_err();
        assert!(err.contains("cannot run"), "{err}");
    }

    #[tokio::test]
    async fn the_update_with_dnf() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let env = update_env(root, true);
        let programs = stand_ins(root);
        script(Path::new(&programs.dnf), &format!("echo \"$@\" >> {}/calls", root.display()));
        // No repository of QuickRest's: nothing runs.
        let err = run_update(&env, "dnf", &programs).await.unwrap_err();
        assert!(err.contains("no repository"), "{err}");
        assert!(!root.join("calls").exists());
        // Another repository, a copy left beside, a line commented out, a repository turned
        // off: none is QuickRest's.
        let repos = root.join("etc/yum.repos.d");
        std::fs::create_dir_all(&repos).unwrap();
        std::fs::write(
            repos.join("fedora.repo"),
            "[fedora]\nmetalink=https://mirrors.fedoraproject.org/x\n",
        )
        .unwrap();
        std::fs::write(
            repos.join("old.repo.rpmsave"),
            "[old]\nbaseurl=https://packages.drsprojects.app/rpm/fedora/44\n",
        )
        .unwrap();
        let repo = repos.join("drsprojects.repo");
        std::fs::write(
            &repo,
            "[drsprojects]\n# baseurl=https://packages.drsprojects.app/rpm/fedora/45\n",
        )
        .unwrap();
        assert!(dnf_repositories(root).is_empty());
        std::fs::write(
            &repo,
            "[drsprojects]\nbaseurl=https://packages.drsprojects.app/rpm/fedora/45\nenabled = 0\n",
        )
        .unwrap();
        assert!(dnf_repositories(root).is_empty());
        // The file the install guide gives: that repository alone, out of reach a failure.
        std::fs::write(
            &repo,
            "[drsprojects]\nname=drsprojects\nbaseurl=https://packages.drsprojects.app/rpm/fedora/$releasever/$basearch\n\
             enabled=1\nrepo_gpgcheck=1\ngpgcheck=0\ngpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-drsprojects\n\
             skip_if_unavailable=1\n\n[other]\nbaseurl=https://example.org/x\n",
        )
        .unwrap();
        assert_eq!(dnf_repositories(root), ["drsprojects"]);
        run_update(&env, "dnf", &programs).await.unwrap();
        // The signature of its list is required, even where the repository's file has it off.
        let calls = std::fs::read_to_string(root.join("calls")).unwrap();
        assert_eq!(
            calls.trim(),
            "-y upgrade --refresh --setopt=install_weak_deps=0 --repo=drsprojects \
             --setopt=drsprojects.skip_if_unavailable=0 --setopt=drsprojects.repo_gpgcheck=1 quickrest"
        );
        script(Path::new(&programs.dnf), "exit 1");
        let err = run_update(&env, "dnf", &programs).await.unwrap_err();
        assert!(err.contains("upgrade ended"), "{err}");
        assert_eq!(updates(root, "http://x", true).status()["last_run"]["ok"], false);
    }

    /// Stand-ins of pacman, pacman-conf and vercmp in dir: pacman notes its arguments in
    /// calls and the settings it was given; a file fail<operation> in dir makes that
    /// operation fail, ignore holds IgnorePkg, vercmp-says what vercmp says (1 without it).
    fn pacman_stand_ins(dir: &Path, programs: &Programs) {
        let d = dir.display();
        script(
            Path::new(&programs.pacman_conf),
            &format!(
                "case \"$1\" in\n\
                 --repo-list) printf 'core\\nextra\\ndrsprojects\\n' ;;\n\
                 --repo=core) echo https://mirror.example/core/os/x86_64 ;;\n\
                 --repo=extra) echo https://mirror.example/extra/os/x86_64 ;;\n\
                 --repo=drsprojects) [ -e {d}/no-repository ] || echo https://packages.drsprojects.app/arch/x86_64 ;;\n\
                 IgnorePkg) cat {d}/ignore 2>/dev/null; exit 0 ;;\n\
                 '') printf '[options]\\nRootDir = /\\nDBPath = /var/lib/pacman/\\nCacheDir = /var/cache/pacman/pkg/\\n\
                 DownloadUser = alpm\\nDisableSandboxFilesystem\\nSigLevel = PackageRequired\\nLocalFileSigLevel = PackageOptional\\n\
                 [core]\\nServer = https://mirror.example/core/os/x86_64\\n' ;;\n\
                 esac"
            ),
        );
        script(
            Path::new(&programs.pacman),
            &format!(
                "echo \"$@\" >> {d}/calls\n\
                 [ -e {d}/fail$3 ] && exit 1\n\
                 case \"$3\" in\n\
                 -Sy) cp \"$2\" {d}/list.conf; umask > {d}/umask\n\
                 stat -c %a \"$(sed -n 's/^DBPath = //p' \"$2\")\" \"$(sed -n 's/^CacheDir = //p' \"$2\")\" > {d}/folders ;;\n\
                 -Sp) echo 'quickrest-0.4.0-1-x86_64.pkg.tar.zst is not this line'; echo '0.4.0-1 quickrest-0.4.0-1-x86_64.pkg.tar.zst' ;;\n\
                 -Q) echo 'quickrest 0.3.9-1' ;;\n\
                 -Sw) cache=$(sed -n 's/^CacheDir = //p' \"$2\"); : > \"${{cache}}quickrest-0.4.0-1-x86_64.pkg.tar.zst\" ;;\n\
                 -U) cp \"$2\" {d}/install.conf; [ -f \"$5\" ] || exit 9; stat -c %a \"$(dirname \"$(dirname \"$5\")\")\" > {d}/mode ;;\n\
                 esac"
            ),
        );
        script(
            Path::new(&programs.vercmp),
            &format!("cat {d}/vercmp-says 2>/dev/null || echo 1"),
        );
    }

    #[tokio::test]
    async fn the_update_with_pacman() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let env = update_env(root, true);
        let programs = stand_ins(root);
        pacman_stand_ins(root, &programs);
        let calls = || std::fs::read_to_string(root.join("calls")).unwrap_or_default();
        run_update(&env, "pacman", &programs).await.unwrap();
        // The list of its own, read, then what it has, then what is installed; then the
        // package downloaded into the folder of its own and installed alone from there.
        let said: Vec<String> = calls().lines().map(String::from).collect();
        let folder = said[0]
            .strip_prefix("--config ")
            .and_then(|rest| rest.strip_suffix("/list.conf -Sy --noconfirm"))
            .unwrap_or_else(|| panic!("{said:?}"))
            .to_string();
        assert!(
            folder.starts_with(&programs.scratch.join("quickrest-update.").to_string_lossy().into_owned()),
            "{folder}"
        );
        assert_eq!(
            said[1..],
            [
                format!("--config {folder}/list.conf -Sp --nodeps --nodeps --print-format %v %f quickrest"),
                format!("--config {folder}/install.conf -Q quickrest"),
                format!("--config {folder}/list.conf -Sw --noconfirm --nodeps --nodeps quickrest"),
                format!("--config {folder}/install.conf -U --noconfirm {folder}/cache/quickrest-0.4.0-1-x86_64.pkg.tar.zst"),
            ]
        );
        // The list's settings: the system's, its own folders, this repository alone, signed.
        let list = std::fs::read_to_string(root.join("list.conf")).unwrap();
        for line in [
            "DownloadUser = alpm",
            "DisableSandboxFilesystem",
            &format!("DBPath = {folder}/db/"),
            &format!("CacheDir = {folder}/cache/"),
            "[drsprojects]",
            "SigLevel = PackageRequired PackageTrustedOnly DatabaseRequired DatabaseTrustedOnly",
            "Server = https://packages.drsprojects.app/arch/x86_64",
        ] {
            assert!(list.lines().any(|l| l == line), "{line} not in\n{list}");
        }
        assert!(
            !list.contains("/var/lib/pacman") && !list.contains("[core]") && !list.contains("mirror.example"),
            "{list}"
        );
        // The install's settings: the system's, the file's signature required, no repository.
        let install = std::fs::read_to_string(root.join("install.conf")).unwrap();
        assert!(install.lines().any(|l| l == "DBPath = /var/lib/pacman/"), "{install}");
        assert!(
            install
                .lines()
                .any(|l| l == "LocalFileSigLevel = PackageRequired PackageTrustedOnly"),
            "{install}"
        );
        assert!(
            !install.contains("PackageOptional") && install.matches('[').count() == 1,
            "{install}"
        );
        // The folder, and its folders of the list and of the download: ones pacman's download
        // user can reach, gone after.
        assert_eq!(std::fs::read_to_string(root.join("mode")).unwrap().trim(), "755");
        let folders = std::fs::read_to_string(root.join("folders")).unwrap();
        assert_eq!(folders.split_whitespace().collect::<Vec<_>>(), ["755", "755"]);
        assert!(!Path::new(&folder).exists());
        assert_eq!(updates(root, "http://x", true).status()["last_run"]["ok"], true);

        // Nothing later in the repository: nothing downloaded, nothing installed.
        std::fs::remove_file(root.join("calls")).unwrap();
        std::fs::write(root.join("vercmp-says"), "0\n").unwrap();
        run_update(&env, "pacman", &programs).await.unwrap();
        assert!(!calls().contains("-Sw") && !calls().contains("-U"), "{}", calls());
        std::fs::remove_file(root.join("vercmp-says")).unwrap();

        // In IgnorePkg (the last pattern that matches decides): left as it is, nothing read.
        std::fs::remove_file(root.join("calls")).unwrap();
        std::fs::write(root.join("ignore"), "linux\nquick*\n").unwrap();
        let err = run_update(&env, "pacman", &programs).await.unwrap_err();
        assert!(err.contains("IgnorePkg"), "{err}");
        assert_eq!(calls(), "");
        std::fs::write(root.join("ignore"), "quick*\n!quickrest\n").unwrap();
        run_update(&env, "pacman", &programs).await.unwrap();
        assert!(calls().contains(" -U "), "{}", calls());
        std::fs::remove_file(root.join("ignore")).unwrap();

        // The download fails: nothing installed, and the folder is gone.
        std::fs::remove_file(root.join("calls")).unwrap();
        std::fs::write(root.join("fail-Sw"), "").unwrap();
        let err = run_update(&env, "pacman", &programs).await.unwrap_err();
        assert!(err.contains("-Sw ended"), "{err}");
        assert!(!calls().contains(" -U "), "{}", calls());
        assert_eq!(std::fs::read_dir(&programs.scratch).unwrap().count(), 0);
        std::fs::remove_file(root.join("fail-Sw")).unwrap();

        // No repository of QuickRest's among pacman's: nothing runs.
        std::fs::remove_file(root.join("calls")).unwrap();
        std::fs::write(root.join("no-repository"), "").unwrap();
        let err = run_update(&env, "pacman", &programs).await.unwrap_err();
        assert!(err.contains("no repository"), "{err}");
        assert_eq!(calls(), "");
    }

    /// The package manager runs with a root shell's umask (022), not quickrest's (077, which
    /// main sets): with 077 the folders made for pacman's download user were 0700, and the
    /// download was refused. A umask is the whole process's: the test runs again, alone, in
    /// a process of its own that takes quickrest's.
    #[test]
    fn the_package_manager_runs_with_a_root_shells_umask() {
        const ALONE: &str = "QUICKREST_TEST_UMASK_077";
        if std::env::var_os(ALONE).is_none() {
            let name = format!(
                "{}::the_package_manager_runs_with_a_root_shells_umask",
                module_path!().split_once("::").unwrap().1
            );
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture", "--test-threads=1"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&done.stdout),
                String::from_utf8_lossy(&done.stderr)
            );
            assert!(done.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let programs = stand_ins(root);
        pacman_stand_ins(root, &programs);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime
            .block_on(run_update(&update_env(root, true), "pacman", &programs))
            .unwrap();
        assert_eq!(std::fs::read_to_string(root.join("umask")).unwrap().trim(), "0022");
        let folders = std::fs::read_to_string(root.join("folders")).unwrap();
        assert_eq!(folders.split_whitespace().collect::<Vec<_>>(), ["755", "755"]);
    }

    #[test]
    fn patterns_as_pacman_reads_them() {
        for (pattern, matches) in [
            ("quickrest", true),
            ("quick*", true),
            ("*", true),
            ("*rest", true),
            ("q?ickrest", true),
            ("[pq]uickrest", true),
            ("[a-r]uickrest", true),
            ("[!q]uickrest", false),
            ("[^a-p]uickrest", true),
            ("\\quickrest", true),
            ("quickrest?", false),
            ("quick", false),
            ("[quickrest", false),
            ("quickrest-*", false),
        ] {
            assert_eq!(fnmatch(pattern.as_bytes(), b"quickrest"), matches, "{pattern}");
        }
        assert!(fnmatch(b"[quickrest", b"[quickrest"));
        assert!(ignored_by("linux quick*", "quickrest"));
        assert!(!ignored_by("quick* !quickrest", "quickrest"));
        assert!(ignored_by("!quickrest quick*", "quickrest"));
        assert!(!ignored_by("", "quickrest"));
        assert!(!ignored_by("quickrest-extra\nlinux", "quickrest"));
    }
}
