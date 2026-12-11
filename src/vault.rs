//! The secrets of the configuration: secrets.json, root's, mode 0600.
//!
//! The global encryption key, the keys of the repositories that have their own, the values
//! of their backend variables, the secret options of the rclone remotes, the notification
//! address and the health check addresses of the plans. None of them ever leaves the core
//! but by the re-authenticated reveal: the API takes them write-only (a value sent replaces
//! the saved one, null keeps it, "" removes it) and answers only whether each is set.
//!
//! A broken file is never written over: the secrets in it would be lost, and with them the
//! way into the repositories. Changes are refused until it is fixed by hand.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
    /// The values of its backend variables.
    env: BTreeMap<String, String>,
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
    /// Per rclone remote: option -> value.
    remotes: BTreeMap<String, BTreeMap<String, String>>,
    /// Where notifications go.
    notify_url: String,
    /// The key of every repository without its own.
    global_password: String,
}

// ---------------------------
//   RepoChange
// ---------------------------
/// A change of a repository's secrets: None keeps a value, "" removes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoChange {
    /// Its own key.
    pub password: Option<String>,
    /// Backend variables.
    pub env: BTreeMap<String, Option<String>>,
    /// When set, the variables not listed are dropped.
    pub keep_env: Option<Vec<String>>,
}

// ---------------------------
//   RemoteChange
// ---------------------------
/// A change of a remote's secret options: None keeps a value, "" removes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteChange {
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
    /// Per repository.
    pub repos: BTreeMap<String, RepoChange>,
    /// Per plan: the health check address (None keeps it).
    pub plans: BTreeMap<String, Option<String>>,
    /// Per remote.
    pub remotes: BTreeMap<String, RemoteChange>,
    /// The notification address (None keeps it).
    pub notify_url: Option<String>,
    /// The global key (None keeps it).
    pub global_password: Option<String>,
    /// Repositories forgotten.
    pub drop_repos: Vec<String>,
    /// Plans removed.
    pub drop_plans: Vec<String>,
    /// Remotes removed.
    pub drop_remotes: Vec<String>,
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
//   Vault impl
// ---------------------------
impl Vault {
    /// Read the file; a missing one is empty, a broken one sets error.
    pub fn new(path: &Path) -> Self {
        let mut vault = Self {
            path: path.to_path_buf(),
            error: None,
            data: Data::default(),
        };
        let raw = match storage::read_small(path, MAX_FILE) {
            Ok(None) => return vault,
            Ok(Some(raw)) => raw,
            Err(err) => {
                vault.error = Some(format!("{} cannot be read: {err}", path.display()));
                return vault;
            }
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
        let objects = |key: &str| value.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
        vault.data = Data {
            repos: objects("repos")
                .into_iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| {
                    (
                        k,
                        RepoSecrets {
                            password: text_of(&v, "password"),
                            env: strings(v.get("env")),
                        },
                    )
                })
                .collect(),
            plans: objects("plans")
                .into_iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| (k, strings(Some(&v))))
                .collect(),
            remotes: objects("remotes")
                .into_iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| (k, strings(Some(&v))))
                .collect(),
            notify_url: text_of(&value, "notify_url"),
            global_password: text_of(&value, "global_password"),
        };
        vault
    }

    /// The own key of a repository, empty when none is saved.
    pub fn repo_password(&self, repo_id: &str) -> &str {
        self.data.repos.get(repo_id).map_or("", |r| r.password.as_str())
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

    /// The saved values of a remote's secret options, only those of names that are set.
    pub fn remote_secrets(&self, remote_id: &str, names: &[String]) -> BTreeMap<String, String> {
        let saved = self.data.remotes.get(remote_id);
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

    /// The saved values of a repository's backend variables, only those of names.
    pub fn repo_env(&self, repo_id: &str, names: &[String]) -> BTreeMap<String, String> {
        let saved = self.data.repos.get(repo_id);
        names
            .iter()
            .filter_map(|n| saved.and_then(|s| s.env.get(n)).map(|v| (n.clone(), v.clone())))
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

    /// The notification address, empty for none.
    pub fn notify_url(&self) -> &str {
        &self.data.notify_url
    }

    /// Which secrets of a repository are set, for the page: never a value.
    pub fn repo_status(&self, repo_id: &str, names: &[String]) -> Value {
        let saved = self.data.repos.get(repo_id);
        let env_set: Vec<&String> = names
            .iter()
            .filter(|n| saved.and_then(|s| s.env.get(*n)).is_some_and(|v| !v.is_empty()))
            .collect();
        json!({"password_set": saved.is_some_and(|s| !s.password.is_empty()), "env_set": env_set})
    }

    /// A copy with the change applied, not saved: what a check of a new repository uses.
    #[must_use]
    pub fn preview(&self, change: &Change) -> Self {
        let mut copy = self.clone();
        copy.apply_in_memory(change);
        copy
    }

    /// Apply a change and save it. Blocking.
    pub fn apply(&mut self, change: &Change) -> Result<(), VaultError> {
        if let Some(error) = &self.error {
            return Err(VaultError::Broken(error.clone()));
        }
        let backup = self.data.clone();
        self.apply_in_memory(change);
        let text = serde_json::to_vec_pretty(&self.data).unwrap_or_default();
        if let Err(err) = storage::write_atomic(&self.path, &text) {
            self.data = backup;
            return Err(VaultError::Io(err));
        }
        Ok(())
    }

    /// Apply a change in memory.
    fn apply_in_memory(&mut self, change: &Change) {
        for (repo_id, repo) in &change.repos {
            let entry = self.data.repos.entry(repo_id.clone()).or_default();
            if let Some(password) = &repo.password {
                entry.password.clone_from(password);
            }
            if let Some(keep) = &repo.keep_env {
                entry.env.retain(|name, _| keep.contains(name));
            }
            apply_values(&mut entry.env, &repo.env);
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
        for (remote_id, remote) in &change.remotes {
            let entry = self.data.remotes.entry(remote_id.clone()).or_default();
            if let Some(keep) = &remote.keep {
                entry.retain(|name, _| keep.contains(name));
            }
            apply_values(entry, &remote.values);
        }
        if let Some(url) = &change.notify_url {
            self.data.notify_url.clone_from(url);
        }
        if let Some(password) = &change.global_password {
            self.data.global_password.clone_from(password);
        }
        for id in &change.drop_remotes {
            self.data.remotes.remove(id);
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
        change.repos.insert(
            "r1".into(),
            RepoChange {
                password: Some("own".into()),
                env: [
                    ("A".to_string(), Some("1".to_string())),
                    ("B".to_string(), Some("2".to_string())),
                ]
                .into_iter()
                .collect(),
                keep_env: None,
            },
        );
        change.plans.insert("p1".into(), Some("https://hc/1".into()));
        change.remotes.insert(
            "m1".into(),
            RemoteChange {
                values: [("token".to_string(), Some("t".to_string()))].into_iter().collect(),
                keep: None,
            },
        );
        vault.apply(&change).unwrap();
        let read = Vault::new(&path);
        assert_eq!(read.key_of("r1", true), "own");
        assert_eq!(read.key_of("r1", false), "global-key");
        assert_eq!(read.repo_env("r1", &names(&["A", "C"])).len(), 1);
        assert_eq!(read.healthcheck_url("p1"), "https://hc/1");
        assert_eq!(read.notify_url(), "https://ntfy.sh/x");
        assert_eq!(
            read.remote_secrets("m1", &names(&["token", "x"]))
                .get("token")
                .map(String::as_str),
            Some("t")
        );
        assert_eq!(
            read.repo_status("r1", &names(&["A", "B", "C"])),
            json!({"password_set": true, "env_set": ["A", "B"]})
        );
        let mut second = Change::default();
        second.repos.insert(
            "r1".into(),
            RepoChange {
                password: None,
                env: [("A".to_string(), Some(String::new()))].into_iter().collect(),
                keep_env: Some(names(&["A"])),
            },
        );
        second.remotes.insert(
            "m1".into(),
            RemoteChange {
                values: BTreeMap::new(),
                keep: Some(Vec::new()),
            },
        );
        second.drop_plans.push("p1".into());
        let preview = read.preview(&second);
        assert!(preview.repo_env("r1", &names(&["A", "B"])).is_empty());
        assert_eq!(read.repo_env("r1", &names(&["A", "B"])).len(), 2, "a preview changes nothing");
        assert!(preview.remote_secrets("m1", &names(&["token"])).is_empty());
        assert_eq!(preview.healthcheck_url("p1"), "");
        let mut third = Change {
            drop_repos: names(&["r1"]),
            drop_remotes: names(&["m1"]),
            ..Change::default()
        };
        assert!(!third.is_empty());
        third.plans.insert("p2".into(), None);
        let preview = read.preview(&third);
        assert_eq!(preview.repo_password("r1"), "");
        assert!(Change::default().is_empty());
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
            r#"{"repos": {"a": 1, "b": {"password": 2, "env": {"X": "1", "Y": 2}}}, "notify_url": 3}"#,
        )
        .unwrap();
        let lenient = Vault::new(&path);
        assert!(lenient.error.is_none());
        assert_eq!(lenient.repo_env("b", &names(&["X", "Y"])).len(), 1);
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
