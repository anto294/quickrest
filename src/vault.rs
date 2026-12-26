//! The secrets of the configuration: secrets.json, root's, mode 0600.
//!
//! The global encryption key, the keys of the repositories that have their own, the recovery
//! key of each repository (a second key restic holds, shown only in the recovery kit), the
//! fingerprint of the last recovery kit saved, the secret options of the storages (rclone's, or a REST server's user and password), the notification
//! address and the health check addresses of the plans. None of them ever leaves the core
//! but by the re-authenticated reveal: the API takes them write-only (a value sent replaces
//! the saved one, null keeps it, "" removes it) and answers only whether each is set.
//!
//! When SECRETS_KEY seals the secrets at rest (sealing.rs), the file is sealed: read with the
//! data key the start had, and written sealed again.
//!
//! A broken file is never written over: the secrets in it would be lost, and with them the
//! way into the repositories. Changes are refused until it is fixed by hand.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sealing::{self, SECRETS_KIND, Sealer};
use crate::storage;

/// A secrets file larger than this is broken.
const MAX_FILE: u64 = 16 * 1024 * 1024;

// ---------------------------
//   RepoSecrets
// ---------------------------
/// The secrets of one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RepoSecrets {
    /// Its own key (with own_key), else empty.
    password: String,
    /// Its recovery key, empty when it has none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    recovery: String,
}

// ---------------------------
//   Swapped
// ---------------------------
/// A copy that takes the place of the repository of its plan (Store::use_copy): what the vault keeps of
/// the one is the other's from now on, and which repository is where is in the configuration, another file.
/// This stays in the vault until that one is written too: a stop between the two would leave each
/// repository with the key of the other, and the next start puts it right (Store::new).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Swapped {
    /// The plan: its ID is that of its repository.
    pub plan: String,
    /// The copy.
    pub copy: String,
    /// The storage where the repository of the plan is from now on.
    pub storage: String,
    /// The folder inside it.
    pub path: String,
}

// ---------------------------
//   Data
// ---------------------------
/// The whole file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Data {
    /// Per repository.
    repos: BTreeMap<String, RepoSecrets>,
    /// Per plan: the health check address.
    plans: BTreeMap<String, BTreeMap<String, String>>,
    /// Per storage: secret option -> value.
    storages: BTreeMap<String, BTreeMap<String, String>>,
    /// Where notifications go.
    notify_url: String,
    /// The password on the email server.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    email_password: String,
    /// The key of every repository without its own.
    global_password: String,
    /// The fingerprint of the last recovery kit saved, empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    kit_saved: String,
    /// The copy that is taking the place of a repository, until the configuration says so too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    swapped: Option<Swapped>,
}

/// The key of a plan's database password in its secrets.
const DB_PASSWORD: &str = "db_password";

// ---------------------------
//   StorageChange
// ---------------------------
/// A change of a storage's secret options: None keeps a value, "" removes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageChange {
    /// Option -> value.
    pub values: BTreeMap<String, Option<String>>,
    /// When set, the options not listed are dropped.
    pub keep: Option<Vec<String>>,
}

// ---------------------------
//   Change
// ---------------------------
/// A change of the vault, applied whole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Per repository: its own key ("" removes it).
    pub repos: BTreeMap<String, String>,
    /// Per repository: its recovery key.
    pub recovery: BTreeMap<String, String>,
    /// The fingerprint of the recovery kit saved (None keeps it).
    pub kit_saved: Option<String>,
    /// Per plan: the health check address (None keeps it).
    pub plans: BTreeMap<String, Option<String>>,
    /// Per plan: the password of its database (None keeps it, "" removes it).
    pub db_passwords: BTreeMap<String, Option<String>>,
    /// Per storage.
    pub storages: BTreeMap<String, StorageChange>,
    /// The notification address (None keeps it).
    pub notify_url: Option<String>,
    /// The password on the email server (None keeps it).
    pub email_password: Option<String>,
    /// The global key (None keeps it).
    pub global_password: Option<String>,
    /// Two repositories, of which each takes what is kept of the other.
    pub swap_repos: Option<(String, String)>,
    /// Why they were, until the configuration is written (Swapped); the next change takes it away.
    pub swapped: Option<Swapped>,
    /// Repositories forgotten.
    pub drop_repos: Vec<String>,
    /// Plans removed.
    pub drop_plans: Vec<String>,
    /// Storages removed.
    pub drop_storages: Vec<String>,
    /// Every secret replaced by these (a whole secrets.json, as `Vault::export` gives it),
    /// before the rest of the change.
    pub replace: Option<Value>,
}

// ---------------------------
//   Change impl
// ---------------------------
impl Change {
    /// Whether the change changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

// ---------------------------
//   VaultError
// ---------------------------
/// The vault cannot be changed: the file is broken, or the write failed.
#[derive(Debug)]
pub enum VaultError {
    /// secrets.json cannot be read: nothing is saved until it is fixed.
    Broken(String),
    /// The write failed; nothing changed.
    Io(io::Error),
}

// ---------------------------
//   Vault
// ---------------------------
/// Read and change secrets.json. The writes block: call them with `spawn_blocking`.
#[derive(Debug, Clone)]
pub struct Vault {
    /// secrets.json.
    path: PathBuf,
    /// Why the file cannot be read, when it cannot.
    pub error: Option<String>,
    /// What it holds.
    data: Data,
    /// What seals the file, when the secrets at rest are sealed.
    sealer: Option<Arc<Sealer>>,
}

// ---------------------------
//   strings
// ---------------------------
/// The text values of a JSON object, by name.
fn strings(value: Option<&Value>) -> BTreeMap<String, String> {
    value.and_then(Value::as_object).map_or_else(BTreeMap::new, |map| {
        map.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    })
}

// ---------------------------
//   text_of
// ---------------------------
/// A text field of a JSON object, empty when it is missing or not a text.
fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

// ---------------------------
//   data_of
// ---------------------------
/// The secrets in a JSON object laid out as secrets.json; what is not as expected is left out.
fn data_of(value: &Value) -> Data {
    let objects = |key: &str| value.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    Data {
        repos: objects("repos")
            .into_iter()
            .filter(|(_, v)| v.is_object())
            .map(|(k, v)| {
                (
                    k,
                    RepoSecrets {
                        password: text_of(&v, "password"),
                        recovery: text_of(&v, "recovery"),
                    },
                )
            })
            .collect(),
        plans: objects("plans")
            .into_iter()
            .filter(|(_, v)| v.is_object())
            .map(|(k, v)| (k, strings(Some(&v))))
            .collect(),
        storages: objects("storages")
            .into_iter()
            .filter(|(_, v)| v.is_object())
            .map(|(k, v)| (k, strings(Some(&v))))
            .collect(),
        notify_url: text_of(value, "notify_url"),
        email_password: text_of(value, "email_password"),
        global_password: text_of(value, "global_password"),
        kit_saved: text_of(value, "kit_saved"),
        swapped: value
            .get("swapped")
            .and_then(|swapped| serde_json::from_value(swapped.clone()).ok()),
    }
}

// ---------------------------
//   Vault impl
// ---------------------------
impl Vault {
    /// Read the file, plain; a missing one is empty, a broken one sets error.
    pub fn new(path: &Path) -> Self {
        Self::open(path, None)
    }

    /// Read the file, sealed when sealer is given; a missing one is empty, a broken one (or
    /// one sealed with another key) sets error.
    pub fn open(path: &Path, sealer: Option<Arc<Sealer>>) -> Self {
        let mut vault = Self {
            path: path.to_path_buf(),
            error: None,
            data: Data::default(),
            sealer,
        };
        let raw = match storage::read_small(path, MAX_FILE) {
            Ok(None) => return vault,
            Ok(Some(raw)) => raw,
            Err(err) => {
                vault.error = Some(format!("{} cannot be read: {err}", path.display()));
                return vault;
            }
        };
        let raw = match (&vault.sealer, sealing::is_sealed(&raw)) {
            (Some(sealer), true) => match sealer.open(SECRETS_KIND, &raw) {
                Ok(plain) => plain,
                Err(err) => {
                    vault.error = Some(format!("{} cannot be opened: {err}", path.display()));
                    return vault;
                }
            },
            (None, true) => {
                vault.error = Some(format!("{} is sealed, and SECRETS_KEY gives no key", path.display()));
                return vault;
            }
            (_, false) => raw,
        };
        let value: Value = match serde_json::from_slice(&raw) {
            Ok(value @ Value::Object(_)) => value,
            Ok(_) => {
                vault.error = Some(format!("{} is not a JSON object", path.display()));
                return vault;
            }
            Err(err) => {
                vault.error = Some(format!("{} cannot be read: {err}", path.display()));
                return vault;
            }
        };
        vault.data = data_of(&value);
        vault
    }

    /// The own key of a repository, empty when none is saved.
    pub fn repo_password(&self, repo_id: &str) -> &str {
        self.data.repos.get(repo_id).map(|r| r.password.as_str()).unwrap_or_default()
    }

    /// The recovery key of a repository, empty when it has none.
    pub fn recovery_key(&self, repo_id: &str) -> &str {
        self.data.repos.get(repo_id).map(|r| r.recovery.as_str()).unwrap_or_default()
    }

    /// The copy that was taking the place of a repository when the file was written last (Swapped).
    pub fn swapped(&self) -> Option<&Swapped> {
        self.data.swapped.as_ref()
    }

    /// The fingerprint of the last recovery kit saved, empty for none.
    pub fn kit_saved(&self) -> &str {
        &self.data.kit_saved
    }

    /// The global encryption key, empty when none is set.
    pub fn global_password(&self) -> &str {
        &self.data.global_password
    }

    /// The key a repository is opened with: its own, or the global one.
    pub fn key_of(&self, repo_id: &str, own_key: bool) -> &str {
        if own_key {
            self.repo_password(repo_id)
        } else {
            self.global_password()
        }
    }

    /// The saved values of a storage's secret options, only those of names that are set.
    pub fn storage_secrets(&self, storage_id: &str, names: &[String]) -> BTreeMap<String, String> {
        let saved = self.data.storages.get(storage_id);
        names
            .iter()
            .filter_map(|n| {
                saved
                    .and_then(|s| s.get(n))
                    .filter(|v| !v.is_empty())
                    .map(|v| (n.clone(), v.clone()))
            })
            .collect()
    }

    /// The health check address of a plan, empty for none.
    pub fn healthcheck_url(&self, plan_id: &str) -> &str {
        self.data
            .plans
            .get(plan_id)
            .and_then(|p| p.get("healthcheck_url"))
            .map_or("", String::as_str)
    }

    /// The password of a plan's database, empty for none.
    pub fn db_password(&self, plan_id: &str) -> &str {
        self.data
            .plans
            .get(plan_id)
            .and_then(|p| p.get(DB_PASSWORD))
            .map_or("", String::as_str)
    }

    /// The notification address, empty for none.
    pub fn notify_url(&self) -> &str {
        &self.data.notify_url
    }

    /// The password on the email server, empty for none.
    pub fn email_password(&self) -> &str {
        &self.data.email_password
    }

    /// Every secret, laid out as secrets.json: for a copy of the whole state, never for the page.
    pub fn export(&self) -> Value {
        serde_json::to_value(&self.data).unwrap_or_default()
    }

    /// A copy with the change applied, not saved: what a check of a new repository uses.
    #[must_use]
    pub fn preview(&self, change: &Change) -> Self {
        let mut copy = self.clone();
        copy.apply_in_memory(change);
        copy
    }

    /// secrets.json.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What seals the secrets at rest, when they are sealed.
    pub fn sealer(&self) -> Option<Arc<Sealer>> {
        self.sealer.clone()
    }

    /// Apply a change and save it. Blocking.
    pub fn apply(&mut self, change: &Change) -> Result<(), VaultError> {
        if let Some(error) = &self.error {
            return Err(VaultError::Broken(error.clone()));
        }
        let backup = self.data.clone();
        self.apply_in_memory(change);
        let mut text = serde_json::to_vec_pretty(&self.data).unwrap_or_default();
        if let Some(sealer) = &self.sealer {
            text = sealer.seal(SECRETS_KIND, &text);
        }
        if let Err(err) = storage::write_atomic(&self.path, &text) {
            self.data = backup;
            return Err(VaultError::Io(err));
        }
        Ok(())
    }

    /// Apply a change in memory.
    fn apply_in_memory(&mut self, change: &Change) {
        if let Some(whole) = &change.replace {
            self.data = data_of(whole);
        }
        self.data.swapped.clone_from(&change.swapped);
        if let Some((one, other)) = &change.swap_repos {
            let kept = [one, other].map(|id| self.data.repos.remove(id));
            for (id, secrets) in [other, one].into_iter().zip(kept) {
                self.data.repos.extend(secrets.map(|secrets| (id.clone(), secrets)));
            }
        }
        for (repo_id, password) in &change.repos {
            self.data
                .repos
                .entry(repo_id.clone())
                .or_default()
                .password
                .clone_from(password);
        }
        for (repo_id, recovery) in &change.recovery {
            self.data
                .repos
                .entry(repo_id.clone())
                .or_default()
                .recovery
                .clone_from(recovery);
        }
        if let Some(fingerprint) = &change.kit_saved {
            self.data.kit_saved.clone_from(fingerprint);
        }
        for (plan_id, url) in &change.plans {
            if let Some(url) = url {
                self.data
                    .plans
                    .entry(plan_id.clone())
                    .or_default()
                    .insert("healthcheck_url".into(), url.clone());
            }
        }
        for (plan_id, password) in &change.db_passwords {
            let entry = self.data.plans.entry(plan_id.clone()).or_default();
            apply_values(entry, &[(DB_PASSWORD.to_string(), password.clone())].into_iter().collect());
        }
        for (storage_id, storage) in &change.storages {
            let entry = self.data.storages.entry(storage_id.clone()).or_default();
            if let Some(keep) = &storage.keep {
                entry.retain(|name, _| keep.contains(name));
            }
            apply_values(entry, &storage.values);
        }
        if let Some(url) = &change.notify_url {
            self.data.notify_url.clone_from(url);
        }
        if let Some(password) = &change.email_password {
            self.data.email_password.clone_from(password);
        }
        if let Some(password) = &change.global_password {
            self.data.global_password.clone_from(password);
        }
        for id in &change.drop_storages {
            self.data.storages.remove(id);
        }
        for id in &change.drop_repos {
            self.data.repos.remove(id);
        }
        for id in &change.drop_plans {
            self.data.plans.remove(id);
        }
    }
}

// ---------------------------
//   apply_values
// ---------------------------
/// Set the values given into saved: None keeps one, "" removes it.
fn apply_values(saved: &mut BTreeMap<String, String>, values: &BTreeMap<String, Option<String>>) {
    for (name, value) in values {
        match value.as_deref() {
            None => {}
            Some("") => {
                saved.remove(name);
            }
            Some(value) => {
                saved.insert(name.clone(), value.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of owned names.
    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// A sealed vault writes its file sealed and reads it back; without the key, or with
    /// another, the file is broken and never written over.
    #[test]
    fn a_sealed_file_is_written_and_read_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let sealer = Arc::new(Sealer::for_tests(1));
        let mut vault = Vault::open(&path, Some(Arc::clone(&sealer)));
        vault
            .apply(&Change {
                global_password: Some("global-key".into()),
                ..Change::default()
            })
            .unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(sealing::is_sealed(&raw));
        assert!(!String::from_utf8_lossy(&raw).contains("global-key"));
        assert_eq!(Vault::open(&path, Some(sealer)).global_password(), "global-key");
        let mut plain = Vault::new(&path);
        assert!(plain.error.as_deref().unwrap().contains("SECRETS_KEY"));
        assert!(matches!(plain.apply(&Change::default()), Err(VaultError::Broken(_))));
        let other = Vault::open(&path, Some(Arc::new(Sealer::for_tests(2))));
        assert!(other.error.as_deref().unwrap().contains("another key"));
        assert_eq!(std::fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn changes_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let mut vault = Vault::new(&path);
        assert!(vault.error.is_none());
        let mut change = Change {
            global_password: Some("global-key".into()),
            notify_url: Some("https://ntfy.sh/x".into()),
            ..Change::default()
        };
        change.repos.insert("r1".into(), "own".into());
        change.plans.insert("p1".into(), Some("https://hc/1".into()));
        change.db_passwords.insert("p1".into(), Some("db-secret".into()));
        change.storages.insert(
            "m1".into(),
            StorageChange {
                values: [
                    ("token".to_string(), Some("t".to_string())),
                    ("user".to_string(), Some("u".to_string())),
                ]
                .into_iter()
                .collect(),
                keep: None,
            },
        );
        vault.apply(&change).unwrap();
        let read = Vault::new(&path);
        assert_eq!(read.key_of("r1", true), "own");
        assert_eq!(read.key_of("r1", false), "global-key");
        assert_eq!(read.healthcheck_url("p1"), "https://hc/1");
        assert_eq!(read.db_password("p1"), "db-secret");
        assert_eq!(read.db_password("p2"), "");
        // Kept when not given, removed when emptied; the health check stays.
        let mut kept = read.clone();
        let mut again = Change::default();
        again.db_passwords.insert("p1".into(), None);
        kept.apply(&again).unwrap();
        assert_eq!(kept.db_password("p1"), "db-secret");
        again.db_passwords.insert("p1".into(), Some(String::new()));
        kept.apply(&again).unwrap();
        assert_eq!((kept.db_password("p1"), kept.healthcheck_url("p1")), ("", "https://hc/1"));
        kept.apply(&change).unwrap();
        assert_eq!(read.notify_url(), "https://ntfy.sh/x");
        assert_eq!(read.storage_secrets("m1", &names(&["token", "x"])).len(), 1);
        // Recovery keys and the kit's fingerprint are kept apart from the keys.
        let mut read = read;
        let mut recovery = Change {
            kit_saved: Some("f1".into()),
            ..Change::default()
        };
        recovery.recovery.insert("r1".into(), "rec-1".into());
        recovery.recovery.insert("r2".into(), "rec-2".into());
        read.apply(&recovery).unwrap();
        let read = Vault::new(&path);
        assert_eq!(read.recovery_key("r1"), "rec-1");
        assert_eq!(read.recovery_key("r2"), "rec-2");
        assert_eq!(read.recovery_key("r3"), "");
        assert_eq!(read.key_of("r1", true), "own");
        assert_eq!(read.repo_password("r2"), "");
        assert_eq!(read.kit_saved(), "f1");
        let mut second = Change::default();
        second.storages.insert(
            "m1".into(),
            StorageChange {
                values: [("user".to_string(), Some(String::new()))].into_iter().collect(),
                keep: Some(names(&["user"])),
            },
        );
        second.drop_plans.push("p1".into());
        let preview = read.preview(&second);
        assert!(preview.storage_secrets("m1", &names(&["token", "user"])).is_empty());
        assert_eq!(
            read.storage_secrets("m1", &names(&["token", "user"])).len(),
            2,
            "a preview changes nothing"
        );
        assert_eq!(preview.healthcheck_url("p1"), "");
        let mut third = Change {
            drop_repos: names(&["r1"]),
            drop_storages: names(&["m1"]),
            ..Change::default()
        };
        assert!(!third.is_empty());
        third.plans.insert("p2".into(), None);
        let preview = read.preview(&third);
        assert_eq!(preview.repo_password("r1"), "");
        assert!(preview.storage_secrets("m1", &names(&["token"])).is_empty());
        assert!(Change::default().is_empty());
    }

    /// Two repositories that change place take each what is kept of the other, and why they did is in the file
    /// until the next change.
    #[test]
    fn repositories_that_change_place_take_the_keys_of_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let mut vault = Vault::new(&path);
        let mut change = Change::default();
        change.repos.insert("r1".into(), "own-1".into());
        change.recovery.insert("r1".into(), "rec-1".into());
        change.recovery.insert("r2".into(), "rec-2".into());
        vault.apply(&change).unwrap();
        let why = Swapped {
            plan: "r1".into(),
            copy: "r2".into(),
            storage: "s1".into(),
            path: "docs".into(),
        };
        let swap = |other: &str, swapped: Option<&Swapped>| Change {
            swap_repos: Some(("r1".into(), other.into())),
            swapped: swapped.cloned(),
            ..Change::default()
        };
        vault.apply(&swap("r2", Some(&why))).unwrap();
        let of = |vault: &Vault, id: &str| (vault.repo_password(id).to_string(), vault.recovery_key(id).to_string());
        let kept = |own: &str, recovery: &str| (own.to_string(), recovery.to_string());
        for vault in [&vault, &Vault::new(&path)] {
            assert_eq!(of(vault, "r1"), kept("", "rec-2"));
            assert_eq!(of(vault, "r2"), kept("own-1", "rec-1"));
            assert_eq!(vault.swapped(), Some(&why));
        }
        // With one of which nothing is kept: the other has nothing then.
        vault.apply(&swap("r3", None)).unwrap();
        for vault in [&vault, &Vault::new(&path)] {
            assert_eq!((of(vault, "r1"), of(vault, "r3")), (kept("", ""), kept("", "rec-2")));
            assert_eq!(vault.swapped(), None);
        }
    }

    #[test]
    fn a_broken_file_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, "{broken").unwrap();
        let mut vault = Vault::new(&path);
        assert!(vault.error.is_some());
        assert!(matches!(vault.apply(&Change::default()), Err(VaultError::Broken(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
        std::fs::write(&path, "[]").unwrap();
        assert!(Vault::new(&path).error.unwrap().contains("not a JSON object"));
        std::fs::write(
            &path,
            r#"{"repos": {"a": 1, "b": {"password": 2}}, "storages": {"s": {"X": "1", "Y": 2}}, "notify_url": 3}"#,
        )
        .unwrap();
        let lenient = Vault::new(&path);
        assert!(lenient.error.is_none());
        assert_eq!(lenient.repo_password("b"), "");
        assert_eq!(lenient.storage_secrets("s", &names(&["X", "Y"])).len(), 1);
        assert_eq!(lenient.notify_url(), "");
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut vault = Vault::new(&closed.join("secrets.json"));
        let change = Change {
            global_password: Some("k".into()),
            ..Change::default()
        };
        let result = vault.apply(&change);
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
        if nix::unistd::geteuid().is_root() {
            return; // root writes anyway
        }
        assert!(matches!(result, Err(VaultError::Io(_))));
        assert_eq!(vault.global_password(), "");
    }
}
