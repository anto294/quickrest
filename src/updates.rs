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
//! install from the APT repository only, where apt checks the package against the
//! repository's key. The core writes REQUEST_FILE in CONFIG_DIR (root's alone); the
//! package's quickrest-update.path sees it and starts quickrest-update.service, a unit of
//! its own, outside the service's sandbox, that lives on when the package restarts the
//! service, and needs no D-Bus nor polkit from the core. `quickrest update` removes the
//! request, checks UPDATE_FROM_UI again, runs apt-get update, then apt-get install
//! --only-upgrade quickrest (no shell), and writes how it went to update-result.json in
//! CONFIG_DIR, for the page. Every other install gets the command to type.

use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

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
/// is updated with the rest of the system; with apt from the page too.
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
//   install_kind
// ---------------------------
/// How this copy was installed, under root ("/" but in tests), exe being this program.
///
/// docker (a container: updated by pulling the image), apt, dnf or pacman (the package, with
/// the repository among that program's, in a file it reads: *.list or *.sources for apt,
/// *.repo for dnf), package (a .deb, .rpm or Arch package without it), tarball (install.sh,
/// under /opt/quickrest) or other (built from source).
pub fn install_kind(root: &Path, exe: &Path) -> &'static str {
    if root.join(".dockerenv").exists() || root.join("run/.containerenv").exists() {
        return "docker";
    }
    if exe.starts_with("/opt/quickrest") {
        return "tarball";
    }
    if exe != Path::new("/usr/bin/quickrest") {
        return "other";
    }
    // A line that names it, not a comment left by who took it away.
    let names_it = |path: &Path| {
        std::fs::read_to_string(path).is_ok_and(|text| {
            text.lines()
                .any(|line| !line.trim_start().starts_with('#') && line.contains(REPOSITORY))
        })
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
            "current": *VERSION,
            "latest": found,
            "newer": newer,
            "can_install": self.from_ui && self.kind == "apt" && newer,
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
                .is_none_or(|checked| checked + CHECK_EVERY <= now)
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
        if self.kind != "apt" {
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
    let running = last["running"] == true && last["time"].as_f64().is_some_and(|t| history::now() - t < RUN_LOST_AFTER);
    if running {
        return Err(("update_running", String::new()));
    }
    let path = dir.join(REQUEST_FILE);
    let never_taken = std::fs::symlink_metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age > REQUEST_LOST_AFTER);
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
/// `quickrest update` (quickrest-update.service): take the request away, then, if
/// UPDATE_FROM_UI allows it, apt-get update and upgrade quickrest; how it went goes to
/// RESULT_FILE in CONFIG_DIR ({"running": true} meanwhile).
///
/// apt is the program run (apt-get, or a fake in tests). Its output goes to this
/// process's own (the journal of the unit).
pub async fn run_update(env: &Env, apt: &str) -> Result<(), String> {
    let config_dir = PathBuf::from(match env_text(env, "CONFIG_DIR") {
        "" => crate::consts::DEFAULT_CONFIG_DIR,
        dir => dir,
    });
    // The path unit starts this again while the request is there: it goes first.
    let _ = std::fs::remove_file(config_dir.join(REQUEST_FILE));
    let write = |record: &Value| {
        let _ = crate::storage::write_atomic(&config_dir.join(RESULT_FILE), record.to_string().as_bytes());
    };
    if !env_flag(env, "UPDATE_FROM_UI", false) {
        let text = "UPDATE_FROM_UI is not true in the environment of the update".to_string();
        write(&json!({"time": history::now(), "ok": false, "error": text}));
        return Err(text);
    }
    write(&json!({"time": history::now(), "running": true}));
    let steps: [&[&str]; 2] = [
        &["update", "-q"],
        &[
            "install",
            "-y",
            "-q",
            "--only-upgrade",
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
            "quickrest",
        ],
    ];
    let mut result = Ok(());
    for step in steps {
        let status = Command::new(apt)
            .args(step)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .stdin(Stdio::null())
            .status()
            .await;
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                result = Err(format!("{apt} {} ended with {status}", step[0]));
                break;
            }
            Err(err) => {
                result = Err(format!("cannot run {apt}: {err}"));
                break;
            }
        }
    }
    let record = json!({
        "time": history::now(),
        "ok": result.is_ok(),
        "error": result.as_ref().err(),
    });
    write(&record);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
        std::fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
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
        let old = std::time::SystemTime::now() - REQUEST_LOST_AFTER - std::time::Duration::from_secs(1);
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(REQUEST_FILE))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(up.install().await, Ok(()));
        let age = std::fs::metadata(dir.path().join(REQUEST_FILE))
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(age < REQUEST_LOST_AFTER);
        std::fs::remove_file(dir.path().join(REQUEST_FILE)).unwrap();
        // One running (and not lost) is not asked for again.
        let running = json!({"time": history::now(), "running": true}).to_string();
        std::fs::write(dir.path().join(RESULT_FILE), &running).unwrap();
        assert_eq!(up.install().await.map_err(|(c, _)| c), Err("update_running"));
        let lost = json!({"time": history::now() - RUN_LOST_AFTER - 1.0, "running": true}).to_string();
        std::fs::write(dir.path().join(RESULT_FILE), lost).unwrap();
        assert_eq!(up.install().await, Ok(()));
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

    #[tokio::test]
    async fn the_update_itself() {
        let dir = tempfile::tempdir().unwrap();
        let mut env: Env = [("CONFIG_DIR".to_string(), dir.path().to_string_lossy().into_owned())]
            .into_iter()
            .collect();
        let apt = dir.path().join("apt-get");
        // Not allowed in its own environment: nothing runs, and the request is gone.
        std::fs::write(dir.path().join(REQUEST_FILE), "").unwrap();
        let err = run_update(&env, &apt.to_string_lossy()).await.unwrap_err();
        assert!(err.contains("UPDATE_FROM_UI"), "{err}");
        assert!(!dir.path().join(REQUEST_FILE).exists());
        env.insert("UPDATE_FROM_UI".into(), "true".into());
        script(&apt, &format!("echo \"$@\" >> {}/calls", dir.path().display()));
        run_update(&env, &apt.to_string_lossy()).await.unwrap();
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert!(calls.starts_with("update -q\ninstall -y -q --only-upgrade"), "{calls}");
        let up = updates(dir.path(), "http://x", true);
        assert_eq!(up.status()["last_run"]["ok"], true);

        script(&apt, "[ \"$1\" = update ] && exit 0; exit 3");
        let err = run_update(&env, &apt.to_string_lossy()).await.unwrap_err();
        assert!(err.contains("install ended"), "{err}");
        assert_eq!(up.status()["last_run"]["ok"], false);
        let err = run_update(&env, "/nonexistent/apt-get").await.unwrap_err();
        assert!(err.contains("cannot run"), "{err}");
    }
}
