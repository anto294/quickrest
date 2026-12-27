//! quickrest's own state: copies kept in its folder, and a sealed file to take away.
//!
//! The state is the configuration and every secret of the vault (the keys, the storages'
//! secret options, the notification and health check addresses): what a lost or broken
//! install needs to work again as it was. The login and the TLS certificate are never in it:
//! they belong to the install, and a file brought in must not change who can log in.
//!
//! A copy is the state as a JSON file, with a copy of history.db next to it (made whole by
//! SQLite, while the core runs), in backups/ inside the configuration folder: root's, 0700,
//! the files 0600, like secrets.json itself, and sealed like it when SECRETS_KEY seals the
//! secrets at rest (sealing.rs). The scheduler makes one on the settings'
//! schedule and keeps the newest ones; one is made before every import or restore, so a
//! mistaken one can be undone. A copy can be brought back, with or without its history.
//!
//! The file to take away is the state sealed with a passphrase chosen when it is made
//! (AES-256-GCM, its key derived with scrypt, as the configuration in the repositories): it
//! can be kept anywhere, and opened only with that passphrase. It does not hold the history,
//! which stays with the install and its copies.
//!
//! Blocking: call these with `spawn_blocking` from async code.

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Value, json};

use crate::config::{self, Config, Problem};
use crate::consts::VERSION;
use crate::history::{self, History};
use crate::recovery::Seal;
use crate::sealing::{self, STATE_KIND, Sealer};
use crate::storage;
use crate::store::Store;
use crate::vault::Vault;

/// What a state document is.
pub const STATE_FORMAT: &str = "quickrest-state";
/// The version of its layout.
pub const STATE_VERSION: u64 = 1;
/// The state sealed with a passphrase, for a file to take away.
pub const STATE_SEAL: Seal = Seal {
    format: "quickrest-state-sealed",
    aad: b"quickrest-state-sealed/1",
    inner: STATE_FORMAT,
    version: STATE_VERSION,
};
/// The folder of the copies, inside the configuration folder.
pub const COPIES_DIR: &str = "backups";
/// The copies made before an import or a restore that are kept, the newest.
pub const BEFORE_KEPT: usize = 5;
/// A copy's state file is larger than this: it is broken.
const MAX_COPY: u64 = 32 * 1024 * 1024;
/// Why a copy was made.
pub const REASONS: &[&str] = &["schedule", "manual", "before-import", "before-restore"];

/// The name of a copy: state-<UTC time>[-n].
static COPY_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^state-[0-9]{8}T[0-9]{6}Z(?:-[0-9]{1,3})?$").expect("valid"));

// ---------------------------
//   document
// ---------------------------
/// The state of a configuration and its vault, on host, made now for reason.
pub fn document(config: &Config, vault: &Vault, host: &str, reason: &str) -> Value {
    json!({
        "format": STATE_FORMAT,
        "version": STATE_VERSION,
        "host": host,
        "quickrest": *VERSION,
        // Whole seconds: a fraction would not come back exactly from its JSON.
        "created": history::now().round(),
        "reason": reason,
        "config": config.to_json(),
        "secrets": vault.export(),
    })
}

// ---------------------------
//   read_document
// ---------------------------
/// The configuration and secrets of a state document, with what was dropped from the
/// configuration; the error code when it is not one.
pub fn read_document(document: &Value) -> Result<(Config, Value, Vec<Problem>), &'static str> {
    if document["format"] != STATE_FORMAT || document["version"] != STATE_VERSION {
        return Err("state_invalid");
    }
    if !document["config"].is_object() || !document["secrets"].is_object() {
        return Err("state_invalid");
    }
    let (config, problems) = config::from_json(&document["config"]);
    Ok((config, document["secrets"].clone(), problems))
}

// ---------------------------
//   Copies
// ---------------------------
/// The copies of the state in a folder.
#[derive(Debug, Clone)]
pub struct Copies {
    /// backups/ of the configuration folder.
    dir: PathBuf,
    /// What seals the copies, when the secrets at rest are sealed.
    sealer: Option<Arc<Sealer>>,
}

// ---------------------------
//   Copies impl
// ---------------------------
impl Copies {
    /// The copies in config_dir's backups/.
    pub fn new(config_dir: &Path) -> Self {
        Self {
            dir: config_dir.join(COPIES_DIR),
            sealer: None,
        }
    }

    /// The copies sealed by sealer, when given.
    #[must_use]
    pub fn sealed(mut self, sealer: Option<Arc<Sealer>>) -> Self {
        self.sealer = sealer;
        self
    }

    /// The folder of the copies.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The state file of the copy name, when name is the name of a copy.
    fn state_path(&self, name: &str) -> Option<PathBuf> {
        COPY_NAME.is_match(name).then(|| self.dir.join(format!("{name}.json")))
    }

    /// The history of the copy name, when it has one.
    pub fn history_path(&self, name: &str) -> Option<PathBuf> {
        let path = self.state_path(name)?.with_extension("db");
        fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file())
            .then_some(path)
    }

    /// Make a copy of document, and of history when given: its name. The folder is made 0700.
    pub fn make(&self, document: &Value, history: Option<&History>) -> io::Result<String> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        let stamp = crate::clock::utc_text("state-%Y%m%dT%H%M%SZ", 0);
        // A name is taken by creating its .lock (create_new): two copies of the same second
        // never pick the same one, and each removes only files it made.
        let (name, lock) = (0..1000)
            .map(|n| if n == 0 { stamp.clone() } else { format!("{stamp}-{n}") })
            .find_map(|name| {
                let taken = self.dir.join(format!("{name}.json")).exists() || self.dir.join(format!("{name}.db")).exists();
                let lock = self.dir.join(format!("{name}.lock"));
                (!taken
                    && fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&lock)
                        .is_ok())
                .then_some((name, lock))
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "too many copies this second"))?;
        let made = self.fill(&name, document, history);
        let _ = fs::remove_file(&lock);
        made.map(|()| name)
    }

    /// Write the copy name taken by make: its history (when given), then its state; on
    /// failure, neither.
    fn fill(&self, name: &str, document: &Value, history: Option<&History>) -> io::Result<()> {
        let db = self.dir.join(format!("{name}.db"));
        if let Some(history) = history {
            let copied = history
                .copy_to(&db)
                .map_err(io::Error::other)
                .and_then(|()| fs::set_permissions(&db, fs::Permissions::from_mode(0o600)));
            if let Err(err) = copied {
                let _ = fs::remove_file(&db);
                return Err(err);
            }
        }
        let mut text = serde_json::to_vec_pretty(document).unwrap_or_default();
        if let Some(sealer) = &self.sealer {
            text = sealer.seal(STATE_KIND, &text);
        }
        if let Err(err) = storage::write_atomic(&self.dir.join(format!("{name}.json")), &text) {
            let _ = fs::remove_file(&db);
            return Err(err);
        }
        Ok(())
    }

    /// The copies, newest first: name, when, why, by which version, size in bytes, whether
    /// it has its history. A file that cannot be read is listed with its error.
    pub fn list(&self) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|n| n.strip_suffix(".json"))
                    .map(str::to_string)
            })
            .filter(|n| COPY_NAME.is_match(n))
            .collect();
        names.sort_unstable_by(|a, b| copy_order(b).cmp(&copy_order(a)));
        names
            .iter()
            .map(|name| {
                let history = self.history_path(name);
                let size = [self.state_path(name), history.clone()]
                    .iter()
                    .flatten()
                    .filter_map(|p| fs::symlink_metadata(p).ok())
                    .map(|m| m.len())
                    .sum::<u64>();
                let mut entry = json!({"name": name, "size": size, "history": history.is_some()});
                match self.read(name) {
                    Ok(document) => {
                        for key in ["created", "reason", "quickrest", "host"] {
                            entry[key] = document[key].clone();
                        }
                        entry["plans"] = json!(document["config"]["plans"].as_array().map_or(0, Vec::len));
                        entry["storages"] = json!(document["config"]["storages"].as_array().map_or(0, Vec::len));
                    }
                    Err(code) => entry["error"] = json!(code),
                }
                entry
            })
            .collect()
    }

    /// The state document of the copy name; the error code when it is missing or broken.
    pub fn read(&self, name: &str) -> Result<Value, &'static str> {
        let path = self.state_path(name).ok_or("copy_unknown")?;
        let raw = storage::read_small(&path, MAX_COPY)
            .map_err(|_| "state_invalid")?
            .ok_or("copy_unknown")?;
        let raw = match (&self.sealer, sealing::is_sealed(&raw)) {
            (Some(sealer), true) => sealer.open(STATE_KIND, &raw).map_err(|_| "copy_sealed")?,
            (None, true) => return Err("copy_sealed"),
            (_, false) => raw,
        };
        let document: Value = serde_json::from_slice(&raw).map_err(|_| "state_invalid")?;
        read_document(&document)?;
        Ok(document)
    }

    /// Remove the copy name (its state and its history); false when there is no such copy.
    pub fn remove(&self, name: &str) -> io::Result<bool> {
        let Some(path) = self.state_path(name) else {
            return Ok(false);
        };
        let mut found = false;
        for file in [path.with_extension("db"), path] {
            match fs::remove_file(&file) {
                Ok(()) => found = true,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Ok(found)
    }

    /// Keep the newest keep scheduled copies and the newest BEFORE_KEPT made before a change,
    /// remove the older ones: how many went. The copies made by hand stay until removed by
    /// hand; 0 keeps every copy. spare is never removed, nor counted (the copy being
    /// brought back). Those dated later than now, by a clock that was wrong, are the first to go:
    /// as the newest they would take the place of each new one.
    pub fn prune(&self, keep: usize, spare: Option<&str>) -> io::Result<usize> {
        if keep == 0 {
            return Ok(0);
        }
        let mut gone = 0;
        let mut all = self.list();
        all.retain(|entry| spare.is_none_or(|name| entry["name"] != name));
        let latest = crate::clock::utc_text("state-%Y%m%dT%H%M%SZ", crate::clock::SLACK);
        // In the order of the list otherwise.
        all.sort_by_key(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| copy_order(name).0 > latest.as_str())
        });
        let made = |why: fn(&str) -> bool| all.iter().filter(move |entry| entry["reason"].as_str().is_some_and(why));
        let scheduled = made(|reason| reason == "schedule").skip(keep);
        let before = made(|reason| reason.starts_with("before-")).skip(BEFORE_KEPT);
        for entry in scheduled.chain(before) {
            if let Some(name) = entry["name"].as_str()
                && self.remove(name)?
            {
                gone += 1;
            }
        }
        Ok(gone)
    }
}

// ---------------------------
//   copy_state
// ---------------------------
/// Make a copy of the state of store (and of history) for reason, then keep the newest
/// keep copies when keep is given: the copy's name and how many older ones went. spare
/// (the copy being brought back) is never removed.
pub fn copy_state(
    store: &Store,
    history: &History,
    host: &str,
    reason: &str,
    keep: Option<usize>,
    spare: Option<&str>,
) -> io::Result<(String, usize)> {
    let copies = store.copies();
    // The history can be large: the nightly copies leave it out, those made by hand or
    // before a change keep it.
    let history = (reason != "schedule").then_some(history);
    let name = copies.make(&store.state_document(host, reason), history)?;
    let gone = match keep {
        Some(keep) => copies.prune(keep, spare)?,
        None if reason.starts_with("before-") => copies.prune(usize::MAX, spare)?,
        None => 0,
    };
    Ok((name, gone))
}

// ---------------------------
//   copy_order
// ---------------------------
/// The order of a copy's name: its time (text sorts it, UTC, fixed width), then the number
/// of the copies made in the same second (as a number: -10 comes after -9).
fn copy_order(name: &str) -> (&str, u32) {
    let stamp_end = "state-YYYYMMDDTHHMMSSZ".len().min(name.len());
    let (stamp, rest) = name.split_at(stamp_end);
    (stamp, rest.strip_prefix('-').and_then(|n| n.parse().ok()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{SealError, seal_as, unseal_as};
    use crate::store::tests::{local_storage, plan_on, store_in};

    /// Sealed copies are written sealed and read with their key only.
    #[test]
    fn sealed_copies_open_with_their_key() {
        let dir = tempfile::tempdir().unwrap();
        let document =
            json!({"format": STATE_FORMAT, "version": STATE_VERSION, "config": {}, "secrets": {"global_password": "g-key"}});
        let copies = Copies::new(dir.path()).sealed(Some(Arc::new(Sealer::for_tests(1))));
        let name = copies.make(&document, None).unwrap();
        let raw = fs::read(dir.path().join(COPIES_DIR).join(format!("{name}.json"))).unwrap();
        assert!(sealing::is_sealed(&raw) && !String::from_utf8_lossy(&raw).contains("g-key"));
        assert_eq!(copies.read(&name).unwrap()["secrets"]["global_password"], "g-key");
        assert_eq!(Copies::new(dir.path()).read(&name).unwrap_err(), "copy_sealed");
        let other = Copies::new(dir.path()).sealed(Some(Arc::new(Sealer::for_tests(2))));
        assert_eq!(other.read(&name).unwrap_err(), "copy_sealed");
        assert_eq!(other.list()[0]["error"], "copy_sealed");
    }

    /// A copy holds the state and the history; it lists, reads, prunes and removes.
    #[tokio::test]
    async fn copies_are_made_listed_read_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let storage = local_storage(&store, dir.path(), "Disk").await;
        plan_on(&store, dir.path(), &storage, "docs", json!({})).await;
        let history = History::open(&dir.path().join("history.db")).unwrap();
        history.set_meta("hello", "world").unwrap();
        let copies = Copies::new(dir.path());
        assert!(copies.list().is_empty());
        let document = document(&store.config(), &store.vault(), "host", "manual");
        let first = copies.make(&document, Some(&history)).unwrap();
        let second = copies.make(&document, Some(&history)).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::metadata(copies.dir()).unwrap().permissions().mode() & 0o777, 0o700);
        let db = copies.history_path(&first).unwrap();
        assert_eq!(fs::metadata(&db).unwrap().permissions().mode() & 0o777, 0o600);
        let list = copies.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["name"], second.as_str());
        assert_eq!(list[0]["reason"], "manual");
        assert_eq!(list[0]["plans"], 1);
        assert_eq!(list[0]["history"], true);
        let (config, secrets, problems) = read_document(&copies.read(&first).unwrap()).unwrap();
        assert_eq!(config.plans.len(), 1);
        assert!(problems.is_empty());
        assert_eq!(secrets["global_password"], store.vault().global_password());
        // The history comes back from the copy.
        history.set_meta("hello", "changed").unwrap();
        history.restore_from(&db).unwrap();
        assert_eq!(history.get_meta("hello").unwrap().as_deref(), Some("world"));
        // Names that are not copies are refused; a broken copy is listed with its error.
        assert_eq!(copies.read("../config").unwrap_err(), "copy_unknown");
        assert_eq!(copies.read("state-20260101T000000Z").unwrap_err(), "copy_unknown");
        fs::write(copies.dir().join("state-20200101T000000Z.json"), "{").unwrap();
        assert_eq!(copies.list()[2]["error"], "state_invalid");
        assert!(!copies.remove("../config").unwrap());
        assert_eq!(copies.prune(0, None).unwrap(), 0);
        assert_eq!(copies.prune(1, None).unwrap(), 0, "copies by hand stay");
        assert!(copies.remove("state-20200101T000000Z").unwrap());
        let scheduled = super::document(&store.config(), &store.vault(), "host", "schedule");
        copies.make(&scheduled, Some(&history)).unwrap();
        copies.make(&scheduled, Some(&history)).unwrap();
        assert_eq!(copies.prune(1, None).unwrap(), 1);
        assert_eq!(copies.list().len(), 3);
        // The copies made before a change: the newest BEFORE_KEPT stay.
        let before = super::document(&store.config(), &store.vault(), "host", "before-import");
        for _ in 0..=BEFORE_KEPT {
            copies.make(&before, None).unwrap();
        }
        assert_eq!(copies.prune(usize::MAX, None).unwrap(), 1);
        let kept = copies.list().into_iter().filter(|c| c["reason"] == "before-import").count();
        assert_eq!(kept, BEFORE_KEPT);
        // The copy being brought back stays, even when it is the oldest one past the count.
        let oldest = copies.list().into_iter().rfind(|c| c["reason"] == "before-import").unwrap()["name"]
            .as_str()
            .unwrap()
            .to_string();
        copies.make(&before, None).unwrap();
        assert_eq!(copies.prune(usize::MAX, Some(&oldest)).unwrap(), 0);
        assert!(copies.list().iter().any(|c| c["name"] == oldest.as_str()));
        assert_eq!(copies.prune(usize::MAX, None).unwrap(), 1);
        assert!(
            copies
                .list()
                .iter()
                .filter(|c| c["reason"] == "before-import")
                .all(|c| c["history"] == false)
        );
        for copy in copies.list().into_iter().filter(|c| c["reason"] == "before-import") {
            assert!(copies.remove(copy["name"].as_str().unwrap()).unwrap());
        }
        assert!(copies.remove(&first).unwrap());
        assert!(copies.remove(&second).unwrap());
        assert!(!copies.remove(&second).unwrap());
        assert_eq!(copies.list().len(), 1);
    }

    /// The copies of a week with a clock ten years ahead are the first to go: as the newest they would
    /// take the place of each new one.
    #[test]
    fn copies_of_the_future_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let (store, copies) = (store_in(dir.path()), Copies::new(dir.path()));
        let scheduled = document(&store.config(), &store.vault(), "host", "schedule");
        let text = scheduled.to_string();
        let earlier = copies.make(&scheduled, None).unwrap();
        for day in 1..=3 {
            let name = crate::clock::utc_text("state-%Y%m%dT%H%M%SZ", (3650 + day) * 86400);
            fs::write(copies.dir().join(format!("{name}.json")), &text).unwrap();
        }
        let last = copies.make(&scheduled, None).unwrap();
        assert_eq!(copies.prune(3, None).unwrap(), 2);
        let names: Vec<Value> = copies.list().into_iter().map(|copy| copy["name"].clone()).collect();
        assert_eq!((names.len(), &names[1], &names[2]), (3, &json!(last), &json!(earlier)));
        assert_eq!(copies.prune(1, None).unwrap(), 2);
        assert_eq!(copies.list()[0]["name"], json!(last));
    }

    #[test]
    fn a_name_taken_is_never_reused() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("history.db")).unwrap();
        let copies = Copies::new(&dir.path().join("backups"));
        // Every name of this second (and the next, if it ticks) is being made elsewhere.
        fs::create_dir_all(copies.dir()).unwrap();
        for second in 0..2 {
            let stamp = crate::clock::utc_text("state-%Y%m%dT%H%M%SZ", second);
            fs::write(copies.dir().join(format!("{stamp}.lock")), "").unwrap();
        }
        let name = copies.make(&json!({}), Some(&history)).unwrap();
        assert!(name.ends_with("-1"), "{name}");
        assert!(!copies.dir().join(format!("{name}.lock")).exists());
        assert!(copies.history_path(&name).is_some());
    }

    #[test]
    fn copies_of_one_second_in_order() {
        let mut names = [
            "state-20261211T001500Z-9",
            "state-20261211T001500Z",
            "state-20261211T001500Z-10",
            "state-20261212T000000Z",
        ];
        names.sort_unstable_by(|a, b| copy_order(b).cmp(&copy_order(a)));
        assert_eq!(
            names,
            [
                "state-20261212T000000Z",
                "state-20261211T001500Z-10",
                "state-20261211T001500Z-9",
                "state-20261211T001500Z"
            ]
        );
    }

    /// Only a state document is read; a sealed state opens with its passphrase only, and
    /// never as the configuration of the repositories.
    #[test]
    fn documents_and_their_seal() {
        assert_eq!(read_document(&json!({"format": "x"})).unwrap_err(), "state_invalid");
        let empty = json!({"format": STATE_FORMAT, "version": STATE_VERSION, "config": {}, "secrets": []});
        assert_eq!(read_document(&empty).unwrap_err(), "state_invalid");
        let document = document(&Config::default(), &Vault::new(Path::new("/nonexistent")), "h", "manual");
        assert!(read_document(&document).is_ok());
        let sealed = seal_as(&STATE_SEAL, &document, "a long passphrase");
        let raw = sealed.to_string();
        assert_eq!(unseal_as(&STATE_SEAL, raw.as_bytes(), "a long passphrase").unwrap(), document);
        assert_eq!(
            unseal_as(&STATE_SEAL, raw.as_bytes(), "another one").unwrap_err(),
            SealError::WrongKey
        );
        assert_eq!(
            crate::recovery::unseal(raw.as_bytes(), "a long passphrase").unwrap_err(),
            SealError::Format
        );
    }
}
