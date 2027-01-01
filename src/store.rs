//! The configuration as the core keeps it: config.json, the vault and rclone.conf, changed one at a time.
//!
//! Every change goes through config.rs's checks with the roots of the environment and the
//! hooks present now, then the vault is written (secrets first: a configuration naming a
//! repository without its key would fail at the next run), then config.json, then
//! rclone.conf when a remote changed. A config.json that cannot be read is never written
//! over, like the vault.
//!
//! Tested ("collaudato"): each repository and storage shows whether it was tested with what it
//! is now. A test (or any operation that reached it) records an outcome with a fingerprint of
//! the configuration and secrets it used (a SHA-256, kept in history.db's meta); a later
//! change gives another fingerprint, so the item is untested again until the next test.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{
    self, Config, MAX_RCLONE_SECRET, MAX_SECRET, Plan, Problem, Repo, Roots, STORAGE_KINDS, Settings, Storage,
    check_rclone_secret, check_secret, check_web_url, secret_problem,
};
use crate::history::{self, History};
use crate::paths;
use crate::rclone::{Rclone, RcloneError, TOKEN};
use crate::recovery;
use crate::restic::Target;
use crate::selfbackup;
use crate::storage;
use crate::vault::{Change, StorageChange, Swapped, Vault, VaultError};

/// Tested with what it is now, and it worked.
pub const TESTED_OK: &str = "ok";
/// Tested with what it is now, and it failed.
pub const TESTED_FAILED: &str = "failed";
/// Never tested, or changed since.
pub const UNTESTED: &str = "untested";
/// A config.json larger than this is broken.
const MAX_FILE: u64 = 16 * 1024 * 1024;

// ---------------------------
//   minute_of_day
// ---------------------------
/// The minutes since midnight now, in the server's time zone.
fn minute_of_day() -> u32 {
    let now = crate::clock::now();
    // An hour and a minute of a day: never negative.
    u32::from(now.hour().unsigned_abs()) * 60 + u32::from(now.minute().unsigned_abs())
}

// ---------------------------
//   StoreError
// ---------------------------
/// A change that was not made.
#[derive(Debug)]
pub enum StoreError {
    /// Problems of the document, or a missing or busy item: (HTTP status, code, problems).
    Invalid(u16, &'static str, Vec<Problem>),
    /// config.json or secrets.json cannot be read: nothing is saved until it is fixed.
    Broken,
    /// A file could not be written.
    Io(io::Error),
    /// rclone could not write its file.
    Rclone(RcloneError),
}

// ---------------------------
//   StoreError impl
// ---------------------------
impl StoreError {
    /// Problems of the document: 400 invalid_config.
    fn problems(problems: Vec<Problem>) -> Self {
        Self::Invalid(400, "invalid_config", problems)
    }

    /// No such item.
    fn not_found() -> Self {
        Self::Invalid(404, "not_found", Vec::new())
    }

    /// It is no longer as who changes it read it (same_as_read).
    fn changed_elsewhere() -> Self {
        Self::Invalid(409, "changed_elsewhere", Vec::new())
    }
}

// ---------------------------
//   revision
// ---------------------------
/// What an item (a plan, a storage, the settings) or the whole configuration is now, in a few
/// letters: another one as soon as anything in it changes, the same again after a restart.
fn revision(item: &impl serde::Serialize) -> String {
    hex::encode(&Sha256::digest(serde_json::to_vec(item).unwrap_or_default())[..8])
}

// ---------------------------
//   same_as_read
// ---------------------------
/// Whether an item is still as the one who sends data read it: data says which revision that
/// was ("rev", as public() gives it). A page left open sends back the whole of what it read, and
/// would undo without a word what was changed elsewhere meanwhile. A document without "rev" is
/// written over whatever is there: a script says what it wants, not what it saw.
fn same_as_read(data: &Value, now: &impl serde::Serialize) -> Result<(), StoreError> {
    match data.get("rev") {
        None | Some(Value::Null) => Ok(()),
        Some(read) if *read == revision(now) => Ok(()),
        Some(_) => Err(StoreError::changed_elsewhere()),
    }
}

// ---------------------------
//   StoreError From
// ---------------------------
impl From<VaultError> for StoreError {
    /// A vault that cannot be read is a broken store.
    fn from(err: VaultError) -> Self {
        match err {
            VaultError::Broken(_) => Self::Broken,
            VaultError::Io(err) => Self::Io(err),
        }
    }
}

// ---------------------------
//   KeyMissing
// ---------------------------
/// Why the key of a repository is not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMissing {
    /// No global key is set.
    Global,
    /// It has a key of its own, and was brought back without it.
    Own,
    /// The secrets cannot be read (Vault::error): nobody can tell which there are.
    Unread,
}

// ---------------------------
//   KeyMissing impl
// ---------------------------
impl KeyMissing {
    /// Of a repository, whose key vault does not have; own: whether it is one of its own.
    pub fn of(vault: &Vault, own: bool) -> Self {
        if vault.error.is_some() {
            Self::Unread
        } else if own {
            Self::Own
        } else {
            Self::Global
        }
    }

    /// error.<code> of the page.
    pub fn code(self) -> &'static str {
        match self {
            Self::Global => "global_key_unset",
            Self::Own => "own_key_missing",
            Self::Unread => "config_broken",
        }
    }
}

// ---------------------------
//   State
// ---------------------------
/// The configuration and the vault, changed together.
struct State {
    /// The configuration.
    config: Arc<Config>,
    /// The secrets.
    vault: Vault,
    /// Why config.json cannot be read, when it cannot.
    error: Option<String>,
    /// What was dropped from config.json when it was read (none once the state is replaced).
    load_problems: Vec<Problem>,
}

/// The longest password of a database.
const MAX_DB_PASSWORD: usize = 1024;

// ---------------------------
//   Store
// ---------------------------
/// Hold the configuration and its secrets, and make every change to them.
pub struct Store {
    /// config.json.
    path: PathBuf,
    /// The roots of the environment.
    pub roots: Roots,
    /// HOOKS_DIR.
    pub hooks_dir: PathBuf,
    /// history.db (test states).
    pub history: Arc<History>,
    /// Writes rclone.conf.
    pub rclone: Arc<Rclone>,
    /// What is in force.
    state: RwLock<State>,
    /// One change at a time.
    save_lock: tokio::sync::Mutex<()>,
    /// Odd while save() puts a new vault, configuration and rclone.conf in force, one after
    /// the other: state_document reads them only while it is even and does not move.
    swaps: AtomicU64,
    /// The programs and mount table of filesystem snapshots, when not the system's (tests).
    snapshot_tools: std::sync::OnceLock<crate::fssnap::Tools>,
    /// The programs of database dumps, when not the system's (tests).
    dump_programs: std::sync::OnceLock<crate::dbdump::Programs>,
    /// Where Docker and Podman are asked, once told (set_sockets).
    sockets: std::sync::OnceLock<crate::containers::Sockets>,
}

// ---------------------------
//   Swap
// ---------------------------
/// Marks a save putting its parts in force: Store::swaps is odd from begin to drop,
/// whichever way the save ends.
struct Swap<'a>(&'a AtomicU64);

impl<'a> Swap<'a> {
    /// Start: the count goes odd.
    fn begin(swaps: &'a AtomicU64) -> Self {
        swaps.fetch_add(1, Ordering::SeqCst);
        Self(swaps)
    }
}

impl Drop for Swap<'_> {
    /// End: the count goes even again.
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

// ---------------------------
//   Store impl
// ---------------------------
impl Store {
    /// Read config.json and the vault. A copy that was taking the place of a repository when QuickRest
    /// stopped (use_copy) has, or has not: as config.json says.
    pub fn new(
        path: &Path,
        mut vault: Vault,
        roots: Roots,
        hooks_dir: PathBuf,
        history: Arc<History>,
        rclone: Arc<Rclone>,
    ) -> Self {
        let (config, error, load_problems) = match storage::read_small(path, MAX_FILE) {
            Ok(None) => (Config::default(), None, Vec::new()),
            Ok(Some(raw)) => match serde_json::from_slice::<Value>(&raw) {
                Ok(data) => {
                    let (config, problems) = config::from_json(&data);
                    (config, None, problems)
                }
                Err(err) => (
                    Config::default(),
                    Some(format!("{} cannot be read: {err}", path.display())),
                    Vec::new(),
                ),
            },
            Err(err) => (
                Config::default(),
                Some(format!("{} cannot be read: {err}", path.display())),
                Vec::new(),
            ),
        };
        if error.is_none()
            && let Some(swapped) = settle(&config, &mut vault)
        {
            // Whether the history had followed, nobody can tell: what was seen of the two says nothing.
            for id in [&swapped.plan, &swapped.copy] {
                let _ = crate::dashboard::repository_moved(&history, id, crate::history::now());
            }
        }
        Self {
            path: path.to_path_buf(),
            roots,
            hooks_dir,
            history,
            rclone,
            state: RwLock::new(State {
                config: Arc::new(config),
                vault,
                error,
                load_problems,
            }),
            save_lock: tokio::sync::Mutex::new(()),
            swaps: AtomicU64::new(0),
            snapshot_tools: std::sync::OnceLock::new(),
            dump_programs: std::sync::OnceLock::new(),
            sockets: std::sync::OnceLock::new(),
        }
    }

    /// The state, to read.
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The state, to change.
    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The configuration in force.
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.read().config)
    }

    /// Change the configuration in force without its checks or a save: for the tests of what
    /// the checks would refuse to make (a folder marked append-only).
    #[cfg(test)]
    pub(crate) fn edit_config(&self, edit: impl FnOnce(&mut Config)) {
        let mut state = self.write();
        let mut config = (*state.config).clone();
        edit(&mut config);
        state.config = Arc::new(config);
    }

    /// The copies of the state, sealed as the vault is.
    pub fn copies(&self) -> crate::selfbackup::Copies {
        crate::selfbackup::Copies::new(&self.dir()).sealed(self.read().vault.sealer())
    }

    /// A copy of the vault in force.
    pub fn vault(&self) -> Vault {
        self.read().vault.clone()
    }

    /// The configuration and a copy of the vault of the same moment. Read one after the other,
    /// a key change between the two would pair a repository with the key of another moment.
    pub fn config_and_vault(&self) -> (Arc<Config>, Vault) {
        let state = self.read();
        (Arc::clone(&state.config), state.vault.clone())
    }

    /// The key a repository is opened with now; None when it is gone, or has none.
    pub fn key_now(&self, id: &str) -> Option<String> {
        let state = self.read();
        let repo = state.config.repo(id)?;
        let key = state.vault.key_of(&repo.id, repo.own_key);
        (!key.is_empty()).then(|| key.to_string())
    }

    /// What was dropped from config.json when it was read.
    pub fn load_problems(&self) -> Vec<Problem> {
        self.read().load_problems.clone()
    }

    /// Why nothing can be saved, or None.
    pub fn broken(&self) -> Option<String> {
        let state = self.read();
        state.error.clone().or_else(|| state.vault.error.clone())
    }

    /// The hook programs present now (blocking).
    pub fn hooks(&self) -> Vec<String> {
        paths::list_hooks(&self.hooks_dir)
    }

    /// How restic reaches a repository, with its secrets from vault (the one in force when None).
    pub fn target(&self, repo: &Repo, vault: Option<&Vault>) -> Result<Target, KeyMissing> {
        let saved;
        let vault = if let Some(vault) = vault {
            vault
        } else {
            saved = self.vault();
            &saved
        };
        let password = vault.key_of(&repo.id, repo.own_key);
        if password.is_empty() {
            return Err(KeyMissing::of(vault, repo.own_key));
        }
        Ok(self.target_opened(repo, vault, password))
    }

    /// How to reach a repository at an address in a storage, one that no plan has yet, for an answer that somebody waits for.
    pub fn target_in(&self, storage: &Storage, url: String, password: &str) -> Target {
        let told = crate::rclone::told_of(&storage.rclone_type);
        Target {
            url,
            password: password.to_string(),
            env: self.vault().storage_secrets(&storage.id, &storage.env_names()),
            plain: told.map(|(name, value)| (name.into(), value.into())).into_iter().collect(),
            limit_upload: storage.limit_upload,
            limit_download: storage.limit_download,
            ca_cert: self.ca_file(storage),
            asked: true,
            hides: storage.hides(),
            ..Target::default()
        }
    }

    /// target, opened with this key: one not known here yet.
    pub fn target_opened(&self, repo: &Repo, vault: &Vault, password: &str) -> Target {
        let limits = config::limits_now(repo, minute_of_day());
        let config = self.config();
        let storage = config.storage(&repo.storage);
        let told = storage.and_then(|storage| crate::rclone::told_of(&storage.rclone_type));
        Target {
            url: repo.url.clone(),
            password: password.to_string(),
            env: vault.storage_secrets(&repo.storage, &repo.env_names),
            plain: told.map(|(name, value)| (name.into(), value.into())).into_iter().collect(),
            options: config::connections_option(&repo.url, repo.connections).into_iter().collect(),
            limit_upload: limits.upload,
            limit_download: limits.download,
            pack_size: repo.pack_size,
            bwlimit: limits.rclone,
            ca_cert: storage.map(|s| self.ca_file(s)).unwrap_or_default(),
            low_priority: false,
            asked: false,
            unlocked: false,
            hides: storage.is_some_and(config::Storage::hides),
        }
    }

    /// The programs and mount table filesystem snapshots are taken with.
    pub fn snapshot_tools(&self) -> crate::fssnap::Tools {
        self.snapshot_tools
            .get()
            .cloned()
            .unwrap_or_else(crate::fssnap::Tools::system)
    }

    /// Take snapshots with other programs and another mount table (tests).
    pub fn set_snapshot_tools(&self, tools: crate::fssnap::Tools) {
        let _ = self.snapshot_tools.set(tools);
    }

    /// The programs database dumps run.
    pub fn dump_programs(&self) -> crate::dbdump::Programs {
        self.dump_programs
            .get()
            .cloned()
            .unwrap_or_else(crate::dbdump::Programs::system)
    }

    /// Dump databases with other programs (tests).
    pub fn set_dump_programs(&self, programs: crate::dbdump::Programs) {
        let _ = self.dump_programs.set(programs);
    }

    /// Where Docker and Podman are asked; nobody is until set_sockets.
    pub fn sockets(&self) -> crate::containers::Sockets {
        self.sockets.get().cloned().unwrap_or_default()
    }

    /// Ask Docker and Podman at these sockets: what the environment says.
    pub fn set_sockets(&self, sockets: crate::containers::Sockets) {
        let _ = self.sockets.set(sockets);
    }

    /// The file of the certificates a storage trusts besides the system's, "" for none.
    pub fn ca_file(&self, storage: &config::Storage) -> String {
        if storage.ca_cert.is_empty() {
            return String::new();
        }
        crate::certs::file_of(&self.dir(), &storage.id).to_string_lossy().into_owned()
    }

    /// Write the file of each storage's certificates, and remove those of no storage (blocking).
    pub fn write_certs(&self) -> io::Result<()> {
        crate::certs::write_all(&self.dir(), &self.config().storages)
    }

    /// A hash of what a repository or storage is now, with its secrets; "" when it does not exist.
    pub fn fingerprint(&self, kind: &str, id: &str) -> String {
        let state = self.read();
        fingerprint_of(&state.config, &state.vault, kind, id)
    }

    /// Record the outcome of a test of a repository or storage, with the values of its code's
    /// placeholders (params, null for none) and the fingerprint it was made with (blocking).
    pub fn record_test(&self, kind: &str, id: &str, ok: bool, code: &str, params: &Value, fingerprint: Option<String>) {
        let print = fingerprint.unwrap_or_else(|| self.fingerprint(kind, id));
        if !print.is_empty() {
            let mut value = json!({"fingerprint": print, "ok": ok, "at": history::now(), "code": code});
            if params.is_object() {
                value["params"] = params.clone();
            }
            let _ = self.history.set_meta(&format!("tested:{kind}:{id}"), &value.to_string());
        }
    }

    /// The test state of a repository or storage: ok, failed or untested, with when and why
    /// (its code, and the values of the code's placeholders when it has some) (blocking).
    pub fn tested(&self, kind: &str, id: &str) -> Value {
        let raw = self.history.get_meta(&format!("tested:{kind}:{id}")).ok().flatten();
        let value: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null);
        if value.get("fingerprint").and_then(Value::as_str) != Some(self.fingerprint(kind, id).as_str()) {
            return json!({"state": UNTESTED});
        }
        let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let mut state = json!({"state": if ok { TESTED_OK } else { TESTED_FAILED }, "at": value.get("at"), "code": value.get("code").and_then(Value::as_str).unwrap_or_default()});
        if let Some(params) = value.get("params").filter(|p| p.is_object()) {
            state["params"] = params.clone();
        }
        state
    }

    /// The revision of the whole configuration: a page reads it again when it is another one.
    pub fn revision(&self) -> String {
        revision(&self.config().to_json())
    }

    /// The configuration for the page: no secret, only whether each is set; problems, revision
    /// and test state of each item (blocking).
    pub fn public(&self) -> Value {
        let config = self.config();
        let vault = self.vault();
        let hooks = self.hooks();
        let storages: Vec<Value> = config
            .storages
            .iter()
            .map(|storage| {
                let mut data = serde_json::to_value(storage).unwrap_or_default();
                let problems = config::storage_from_json(&data, &storage.id, Some(&self.roots))
                    .err()
                    .unwrap_or_default();
                data["problems"] = json!(problems);
                data["secret_set"] = json!(
                    vault
                        .storage_secrets(&storage.id, &storage.secret_names)
                        .keys()
                        .collect::<Vec<_>>()
                );
                data["tested"] = self.tested("storage", &storage.id);
                data["ca_certs"] = json!(crate::certs::describe(&storage.ca_cert));
                let host_keys = storage.options.get(crate::hostkeys::OPTION).map_or("", String::as_str);
                data["host_key_list"] = json!(crate::hostkeys::describe(host_keys));
                data["plans"] = json!(config.repos.iter().filter(|r| r.storage == storage.id).count());
                data["first_folder"] = json!(storage.first_folder());
                data["rev"] = json!(revision(storage));
                data
            })
            .collect();
        let plans: Vec<Value> = config
            .plans
            .iter()
            .map(|plan| {
                let mut data = serde_json::to_value(plan).unwrap_or_default();
                let others: Vec<Plan> = config.plans.iter().filter(|p| p.id != plan.id).cloned().collect();
                let problems =
                    config::plan_from_json(&data, &plan.id, Some(&self.roots), &config.storages, &others, Some(&hooks))
                        .err()
                        .unwrap_or_default();
                data["problems"] = json!(problems);
                data["healthcheck_set"] = json!(!vault.healthcheck_url(&plan.id).is_empty());
                data["db_password_set"] = json!(!vault.db_password(&plan.id).is_empty());
                data["rev"] = json!(revision(plan));
                data
            })
            .collect();
        let repos: Vec<Value> = config
            .repos
            .iter()
            .map(|repo| {
                let mut data = serde_json::to_value(repo).unwrap_or_default();
                data["password_set"] = json!(!vault.repo_password(&repo.id).is_empty());
                data["tested"] = self.tested("repo", &repo.id);
                data
            })
            .collect();
        let mut settings = serde_json::to_value(&config.settings).unwrap_or_default();
        settings["notify_set"] = json!(!vault.notify_url().is_empty());
        settings["email_password_set"] = json!(!vault.email_password().is_empty());
        // Where the key of the secrets at rest comes from (never the key), null when not sealed.
        settings["sealed_with"] = vault.sealer().map_or(Value::Null, |s| s.source().clone());
        settings["global_key_set"] = json!(!vault.global_password().is_empty());
        settings["rev"] = json!(revision(&config.settings));
        json!({
            "rev": revision(&config.to_json()),
            "settings": settings,
            "storages": storages,
            "plans": plans,
            "repos": repos,
            "hooks": hooks,
            "storage_kinds": STORAGE_KINDS,
            "rest_secrets": config::REST_ENV,
        })
    }

    /// Write the vault, then config.json, the storages' certificates, then (when storages changed)
    /// rclone.conf; then the new state is in force.
    async fn save(
        &self,
        mut config: Config,
        mut change: Change,
        remotes_changed: Option<BTreeSet<String>>,
    ) -> Result<(), StoreError> {
        if self.broken().is_some() {
            return Err(StoreError::Broken);
        }
        keep_logins_apart(&mut config, &mut change);
        let mut vault = self.vault();
        if !change.is_empty() {
            vault = tokio::task::spawn_blocking(move || vault.apply(&change).map(|()| vault))
                .await
                .map_err(|err| StoreError::Io(io::Error::other(err)))??;
        }
        let text = serde_json::to_vec_pretty(&config.to_json()).unwrap_or_default();
        let path = self.path.clone();
        let _swap = Swap::begin(&self.swaps);
        // The vault is written: it is in force even if config.json cannot be (its keys are still right).
        self.write().vault = vault;
        tokio::task::spawn_blocking(move || storage::write_atomic(&path, &text))
            .await
            .map_err(|err| StoreError::Io(io::Error::other(err)))?
            .map_err(StoreError::Io)?;
        self.write().config = Arc::new(config);
        let dir = self.dir();
        let storages = self.config().storages.clone();
        tokio::task::spawn_blocking(move || crate::certs::write_all(&dir, &storages))
            .await
            .map_err(|err| StoreError::Io(io::Error::other(err)))?
            .map_err(StoreError::Io)?;
        if let Some(changed) = remotes_changed {
            self.write_rclone(&changed).await.map_err(StoreError::Rclone)?;
        }
        Ok(())
    }

    /// Take the logins out of the addresses, of servers and proxies, of the storages saved by a
    /// QuickRest that left them there (up to 0.3.9), at start: the names of those storages.
    pub async fn move_logins(&self) -> Result<Vec<String>, StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        let found: Vec<String> = config
            .storages
            .iter()
            .filter(|s| config::take_logins(&mut (*s).clone()).is_some())
            .map(|s| s.name.clone())
            .collect();
        if !found.is_empty() {
            self.save((*config).clone(), Change::default(), None).await?;
        }
        Ok(found)
    }

    /// Write rclone.conf from the rclone storages now (also at start).
    pub async fn write_rclone(&self, changed_tokens: &BTreeSet<String>) -> Result<(), RcloneError> {
        let config = self.config();
        let vault = self.vault();
        let secrets = config
            .remotes
            .iter()
            .map(|r| (r.id.clone(), vault.storage_secrets(&r.id, &r.secret_names)))
            .collect();
        self.rclone.write(&config.remotes, &secrets, changed_tokens).await
    }

    /// Check and save a storage (new when id is None), and write rclone.conf.
    ///
    /// Its kind cannot change while a plan uses it: its repositories would be elsewhere.
    pub async fn save_storage(&self, id: Option<&str>, data: &Value) -> Result<Storage, StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        let (storage, values, _) = self.checked_storage(&config, &self.vault(), id, data)?;
        self.keep_storage(&config, storage, &values).await
    }

    /// What rclone signs in with to the service of a storage: its type and its options, with the secrets
    /// typed and those saved. The document is that of a storage about to be saved, and is checked as such.
    pub fn sign_in_options(&self, id: Option<&str>, data: &Value) -> Result<(String, BTreeMap<String, String>), StoreError> {
        let (config, vault) = self.config_and_vault();
        let (storage, values, saved) = self.checked_storage(&config, &vault, id, data)?;
        let mut options = storage.options;
        for name in storage.secret_names {
            let value = values.get(&name).cloned().flatten().or_else(|| saved.get(&name).cloned());
            if let Some(value) = value {
                options.insert(name, value);
            }
        }
        Ok((storage.rclone_type, options))
    }

    /// The storage of a document as it would be saved (id: the one that it changes), the secrets sent with
    /// it (none for one that stays as it is) and those saved: checked, and nothing written.
    fn checked_storage(
        &self,
        config: &Config,
        vault: &Vault,
        id: Option<&str>,
        data: &Value,
    ) -> Result<CheckedStorage, StoreError> {
        let old = match id {
            Some(id) => Some(config.storage(id).ok_or_else(StoreError::not_found)?.clone()),
            None => None,
        };
        old.as_ref().map_or(Ok(()), |old| same_as_read(data, old))?;
        let new_id = id.map_or_else(|| Self::free_id(config), str::to_string);
        let rclone_type = (data.get("kind").and_then(Value::as_str) == Some("rclone"))
            .then(|| data.get("rclone_type").and_then(Value::as_str).unwrap_or_default());
        let (values, mut problems) = secret_values(data, rclone_type);
        let names: Vec<String> = values.keys().cloned().collect();
        let saved = id.map(|id| vault.storage_secrets(id, &names)).unwrap_or_default();
        // The secret options set: those sent with a value, and those saved and not cleared.
        let set: Vec<String> = values
            .iter()
            .filter(|(name, value)| {
                value.as_deref().is_some_and(|v| !v.is_empty()) || (value.is_none() && saved.contains_key(*name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        let mut raw = data.clone();
        if let Some(object) = raw.as_object_mut() {
            object.insert("secret_names".into(), json!(set));
            object.remove("secrets");
        }
        let storage = match config::storage_from_json(&raw, &new_id, Some(&self.roots)) {
            Ok(storage) => Some(storage),
            Err(found) => {
                problems.extend(found);
                None
            }
        };
        if let (Some(storage), Some(old)) = (&storage, &old)
            && storage.kind != old.kind
            && (config.repos.iter().any(|r| r.storage == old.id) || config.plans.iter().any(|p| p.source == old.id))
        {
            problems.push(Problem::new("kind", "storage_in_use", Value::Null));
        }
        // A secret is kept for the server it was given for: with another one it is typed again,
        // in its field or in the new address.
        if let (Some(storage), Some(old)) = (&storage, &old)
            && !config::same_storage_server(old, storage)
        {
            let typed = config::take_logins(&mut storage.clone()).unwrap_or_default();
            for name in values.iter().filter(|(_, value)| value.is_none()).map(|(name, _)| name) {
                if saved.contains_key(name) && storage.secret_names.contains(name) && !typed.contains_key(name) {
                    problems.push(Problem::new(
                        &format!("secrets.{name}"),
                        config::SECRET_SERVER_CHANGED,
                        Value::Null,
                    ));
                }
            }
        }
        match storage {
            Some(storage) if problems.is_empty() => Ok((storage, values, saved)),
            _ => Err(StoreError::problems(problems)),
        }
    }

    /// Write a storage that was checked, with the secrets sent with it (checked_storage).
    async fn keep_storage(
        &self,
        config: &Config,
        storage: Storage,
        values: &BTreeMap<String, Option<String>>,
    ) -> Result<Storage, StoreError> {
        let mut next = config.clone();
        match next.storages.iter_mut().find(|s| s.id == storage.id) {
            Some(slot) => *slot = storage.clone(),
            None => next.storages.push(storage.clone()),
        }
        next.derive();
        let kept: BTreeMap<String, Option<String>> = values
            .iter()
            .filter(|(name, value)| storage.secret_names.contains(name) || value.as_deref() == Some(""))
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        let token_changed = values.get(TOKEN).and_then(Option::as_deref).is_some_and(|v| !v.is_empty());
        let mut change = Change::default();
        change.storages.insert(
            storage.id.clone(),
            StorageChange {
                values: kept,
                keep: Some(storage.secret_names.clone()),
            },
        );
        let changed = if token_changed {
            [storage.id.clone()].into_iter().collect()
        } else {
            BTreeSet::new()
        };
        self.save(next, change, Some(changed)).await?;
        // As it is kept: a login in its address is among its secrets now.
        Ok(self.config().storage(&storage.id).cloned().unwrap_or(storage))
    }

    /// Remove a storage; refused while a plan uses it, for a repository or as the storage it
    /// backs up from. The data in it stays.
    pub async fn delete_storage(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        if config.storage(id).is_none() {
            return Err(StoreError::not_found());
        }
        if config.repos.iter().any(|r| r.storage == id) || config.plans.iter().any(|p| p.source == id) {
            return Err(StoreError::Invalid(409, "storage_in_use", Vec::new()));
        }
        let mut next = (*config).clone();
        next.storages.retain(|s| s.id != id);
        next.derive();
        self.save(
            next,
            Change {
                drop_storages: vec![id.to_string()],
                ..Change::default()
            },
            Some(BTreeSet::new()),
        )
        .await
    }

    /// Give a repository its own key (Some), or the global one (None), which must be inside it
    /// already: the key operation of the engine puts it there first.
    ///
    /// Two files are written, one after the other, and a stop between them leaves the vault
    /// with a key that opens the repository: save writes a new key before the configuration
    /// says to use it, and one no longer used is dropped only once the configuration says so.
    pub async fn set_repo_key(&self, id: &str, own: Option<&str>) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut config = (*self.config()).clone();
        if !set_key_source(&mut config, id, own.is_some()) {
            return Err(StoreError::not_found());
        }
        config.derive();
        let mut change = Change::default();
        if let Some(key) = own {
            change.repos.insert(id.to_string(), key.to_string());
        }
        self.save(config, change, None).await?;
        if own.is_none() {
            self.drop_own_keys(&[id.to_string()]).await;
        }
        Ok(())
    }

    /// Drop from the vault the own keys of repositories that now use the global key. One that
    /// stays because the vault cannot be written opens nothing the global key does not, and
    /// is not used: no reason to fail a change that is in force.
    async fn drop_own_keys(&self, repos: &[String]) {
        let mut change = Change::default();
        for id in repos {
            change.repos.insert(id.clone(), String::new());
        }
        let config = (*self.config()).clone();
        let _ = self.save(config, change, None).await;
    }

    /// The end of a change of the global key (keys.rs): new is the global key from now on, and
    /// the repositories of moved, which hold it already as their own key, use it. Any other
    /// still on the global key (it could not be changed, or its plan was saved meanwhile with
    /// the old one in force) keeps old as a key of its own; the IDs of those.
    ///
    /// In three saves, each of which leaves every repository with a key that opens it: a stop
    /// between two of them loses nothing.
    pub async fn finish_global_key(&self, new: &str, old: &str, moved: &[String]) -> Result<Vec<String>, StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut config = (*self.config()).clone();
        let kept: Vec<String> = config.repos.iter().filter(|r| !r.own_key).map(|r| r.id.clone()).collect();
        if !kept.is_empty() {
            let mut change = Change::default();
            for id in &kept {
                set_key_source(&mut config, id, true);
                change.repos.insert(id.clone(), old.to_string());
            }
            config.derive();
            self.save(config.clone(), change, None).await?;
        }
        // One whose plan was deleted meanwhile is not there any more: nothing to move.
        let moved: Vec<String> = moved
            .iter()
            .filter(|id| set_key_source(&mut config, id, false))
            .cloned()
            .collect();
        config.derive();
        let change = Change {
            global_password: Some(new.to_string()),
            ..Change::default()
        };
        self.save(config, change, None).await?;
        self.drop_own_keys(&moved).await;
        Ok(kept)
    }

    /// The configuration as it is once each repository that has the key new for its own uses it as the global one: a change
    /// of the global key gives it to one after the other first (finish_global_key).
    pub fn once_global(&self, new: &str) -> Config {
        let (config, vault) = self.config_and_vault();
        let mut config = (*config).clone();
        let has_it = |repo: &&Repo| repo.own_key && vault.repo_password(&repo.id) == new;
        let moved: Vec<String> = config.repos.iter().filter(has_it).map(|repo| repo.id.clone()).collect();
        for id in moved {
            set_key_source(&mut config, &id, false);
        }
        config.derive();
        config
    }

    /// After restic added a recovery key to a repository: save it.
    pub async fn set_recovery_key(&self, id: &str, key: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = (*self.config()).clone();
        if config.repo(id).is_none() {
            return Err(StoreError::not_found());
        }
        let mut change = Change::default();
        change.recovery.insert(id.to_string(), key.to_string());
        self.save(config, change, None).await
    }

    /// Bring back a configuration bundle (recovery.rs) on an install without plans: its
    /// configuration replaces this one, the global key is the one it was opened with, and the
    /// other keys given (from the recovery kit) go to their repositories. With paused, every
    /// plan comes back with its schedule off (a trial beside the install that still runs, or a
    /// machine whose folders are to be looked at first). Of logins each is a storage of the bundle and one that is here,
    /// whose login it takes: that one lets one in now. What it holds, and what is still missing.
    pub async fn restore_bundle(
        &self,
        bundle: &Value,
        keys: &recovery::Keys,
        paused: bool,
        logins: &[(String, String)],
    ) -> Result<Value, StoreError> {
        let _guard = self.save_lock.lock().await;
        let current = self.config();
        if !current.plans.is_empty() {
            return Err(StoreError::Invalid(409, "config_not_empty", Vec::new()));
        }
        let (mut restored, problems) = config::from_json(&bundle["config"]);
        // Its secrets come in whole: checked as the page checks each one, nothing saved otherwise.
        let mut refused = brought_secrets_problems(&restored, &bundle["secrets"]);
        if !check_secret(&keys.global) {
            refused.push(secret_problem("key", Some(&keys.global), MAX_SECRET));
        }
        for repo in &keys.repos {
            for key in [&repo.own, &repo.recovery].into_iter().filter(|key| !check_secret(key)) {
                let field = format!("keys.{}", crate::text::clip(&repo.id, 64));
                refused.push(secret_problem(&field, Some(key), MAX_SECRET));
            }
        }
        if !refused.is_empty() {
            return Err(StoreError::problems(refused));
        }
        if paused {
            for plan in &mut restored.plans {
                plan.enabled = false;
            }
        }
        // As rclone has them by now: some services take each but once.
        let (vault, tokens) = (self.vault(), self.rclone.tokens());
        let mut of_now = BTreeMap::new();
        for (id, here) in logins {
            let back = restored.storages.iter_mut().find(|storage| storage.id == *id);
            let (Some(back), Some(here)) = (back, current.storage(here)) else {
                continue;
            };
            back.take_login(here);
            let mut secrets = vault.storage_secrets(&here.id, &here.secret_names);
            if let (Some(token), Some(renewed)) = (secrets.get_mut(TOKEN), tokens.get(&here.id)) {
                token.clone_from(renewed);
            }
            of_now.insert(id.clone(), secrets);
        }
        restored.derive();
        let secrets = &bundle["secrets"];
        let mut change = Change {
            global_password: Some(keys.global.clone()),
            notify_url: Some(secrets["notify_url"].as_str().unwrap_or_default().to_string()),
            email_password: Some(secrets["email_password"].as_str().unwrap_or_default().to_string()),
            drop_storages: current
                .storages
                .iter()
                .filter(|s| restored.storage(&s.id).is_none())
                .map(|s| s.id.clone())
                .collect(),
            ..Change::default()
        };
        for storage in &restored.storages {
            let saved = |name: &String| secrets["storages"][&storage.id][name].as_str().map(str::to_string);
            let of_now = of_now.get(&storage.id);
            let secret = |name: &String| of_now.map_or_else(|| saved(name), |secrets| secrets.get(name).cloned());
            let names = storage.secret_names.iter();
            let values = names.filter_map(|name| Some((name.clone(), Some(secret(name)?)))).collect();
            change.storages.insert(
                storage.id.clone(),
                StorageChange {
                    values,
                    keep: Some(storage.secret_names.clone()),
                },
            );
        }
        for plan in &restored.plans {
            if let Some(url) = secrets["healthchecks"][&plan.id].as_str() {
                change.plans.insert(plan.id.clone(), Some(url.to_string()));
            }
            if let Some(password) = secrets["db_passwords"][&plan.id].as_str() {
                change.db_passwords.insert(plan.id.clone(), Some(password.to_string()));
            }
        }
        let mut missing = Vec::new();
        for repo in &restored.repos {
            let (own, recovery) = keys.of(repo).map_or(("", ""), |one| (&one.own, &one.recovery));
            if repo.own_key && own.is_empty() {
                missing.push(repo.id.clone());
            } else if repo.own_key {
                change.repos.insert(repo.id.clone(), own.to_string());
            }
            // It still opens its repository: the kit that it comes from stays good.
            if !recovery.is_empty() {
                change.recovery.insert(repo.id.clone(), recovery.to_string());
            }
        }
        let summary = json!({
            "storages": restored.storages.len(),
            "plans": restored.plans.len(),
            "problems": problems,
            "own_keys_missing": missing,
            "paused": paused,
        });
        self.save(restored, change, Some(BTreeSet::new())).await?;
        Ok(summary)
    }

    /// Replace the whole configuration and every secret by those of a state document
    /// (selfbackup): what it holds, and what was dropped from its configuration. rclone.conf
    /// is written again, the tokens from the state; but that of a storage which is here as it was
    /// then stays as it is now. rclone has renewed it since, and some services take each but once:
    /// the one of the state would let nobody in, and be the only one left.
    pub async fn replace_state(&self, document: &Value) -> Result<Value, StoreError> {
        let _guard = self.save_lock.lock().await;
        let (restored, secrets, problems) =
            selfbackup::read_document(document).map_err(|code| StoreError::Invalid(400, code, Vec::new()))?;
        // Its secrets come in whole: checked as the page checks each one, nothing saved otherwise.
        let refused = brought_secrets_problems(&restored, &secrets);
        if !refused.is_empty() {
            return Err(StoreError::problems(refused));
        }
        let summary = json!({
            "storages": restored.storages.len(),
            "plans": restored.plans.len(),
            "problems": problems,
        });
        let here = self.rclone.sections();
        let is_here = |remote: &config::Remote| {
            here.get(&remote.name).is_some_and(|now| {
                let same = |(name, value): (&String, &String)| now.get(name) == Some(value);
                now.contains_key(TOKEN) && now.get("type") == Some(&remote.kind) && remote.options.iter().all(same)
            })
        };
        let others = restored.remotes.iter().filter(|remote| !is_here(remote));
        let tokens = others.map(|remote| remote.id.clone()).collect();
        let change = Change {
            replace: Some(secrets),
            ..Change::default()
        };
        // A broken install is what a copy is for: both files are replaced whole, so what
        // could not be read stops mattering. It is kept aside first, never lost.
        let was = {
            let state = self.read();
            (state.error.clone(), state.vault.error.clone())
        };
        if was.0.is_some() || was.1.is_some() {
            let files = [self.path.clone(), self.read().vault.path().to_path_buf()];
            tokio::task::spawn_blocking(move || keep_aside(&files))
                .await
                .map_err(|err| StoreError::Io(io::Error::other(err)))?
                .map_err(StoreError::Io)?;
            let mut state = self.write();
            state.error = None;
            state.vault.error = None;
        }
        if let Err(err) = self.save(restored, change, Some(tokens)).await {
            // Not replaced after all: what could not be read still cannot, and the install
            // stays broken (nothing saved over it, no copy of its empty state).
            let mut state = self.write();
            if was.0.is_some() {
                state.error = was.0;
            }
            if was.1.is_some() {
                state.vault.error = was.1;
            }
            return Err(err);
        }
        // What was dropped when config.json was read is no longer in force.
        self.write().load_problems.clear();
        Ok(summary)
    }

    /// The state document of now (selfbackup), made for reason: the OAuth tokens as rclone
    /// keeps them in rclone.conf, which it refreshes. Blocking (reads rclone.conf).
    ///
    /// The configuration, the vault and the tokens are read together, never halfway through
    /// a save that puts new ones in force (an import): a copy could pair the old
    /// configuration with the new keys. Blocking: it waits for such a save to end.
    pub fn state_document(&self, host: &str, reason: &str) -> Value {
        let (config, vault, tokens) = loop {
            let before = self.swaps.load(Ordering::SeqCst);
            if before.is_multiple_of(2) {
                let (config, vault) = {
                    let state = self.read();
                    (Arc::clone(&state.config), state.vault.clone())
                };
                let tokens = self.rclone.tokens();
                if self.swaps.load(Ordering::SeqCst) == before {
                    break (config, vault, tokens);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let mut document = selfbackup::document(&config, &vault, host, reason);
        for remote in &config.remotes {
            let saved = document
                .get_mut("secrets")
                .and_then(|s| s.get_mut("storages"))
                .and_then(|s| s.get_mut(&remote.id))
                .and_then(Value::as_object_mut);
            if let (Some(token), Some(object)) = (tokens.get(&remote.name), saved)
                && object.contains_key(TOKEN)
            {
                object.insert(TOKEN.into(), json!(token));
            }
        }
        document
    }

    /// The configuration folder (where config.json is).
    pub fn dir(&self) -> PathBuf {
        self.path.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    }

    /// Note that the recovery kit with this fingerprint was saved.
    pub async fn set_kit_saved(&self, fingerprint: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = (*self.config()).clone();
        self.save(
            config,
            Change {
                kit_saved: Some(fingerprint.to_string()),
                ..Change::default()
            },
            None,
        )
        .await
    }

    /// Set the first global key: no repository uses it yet (finish_global_key ends a change of one).
    pub async fn set_global_key(&self, password: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = (*self.config()).clone();
        self.save(
            config,
            Change {
                global_password: Some(password.to_string()),
                ..Change::default()
            },
            None,
        )
        .await
    }

    /// Check and save a plan (new when id is None), with the keys of its new repositories.
    ///
    /// A repository's key source (own_key) is chosen when it is added: later, only a key change
    /// (keys.rs) moves it, since the key inside the repository must change with it. A new
    /// repository with its own key takes it from "password" (the plan's) or
    /// "replicas.N.password". The caller then tests (and creates) the repositories.
    pub async fn save_plan(&self, id: Option<&str>, data: &Value) -> Result<Plan, StoreError> {
        self.save_plan_as(id, data, true).await
    }

    /// Add or change a plan as save_plan does; a change that may remove snapshots the plan
    /// kept (config::removes_more) only when reauthenticated, else reauth_required.
    pub async fn save_plan_as(&self, id: Option<&str>, data: &Value, reauthenticated: bool) -> Result<Plan, StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        let vault = self.vault();
        let old = match id {
            Some(id) => Some(config.plan(id).ok_or_else(StoreError::not_found)?.clone()),
            None => None,
        };
        old.as_ref().map_or(Ok(()), |old| same_as_read(data, old))?;
        let new_id = id.map_or_else(|| Self::free_id(&config), str::to_string);
        let hooks = self.hooks();
        let others: Vec<Plan> = config.plans.iter().filter(|p| Some(p.id.as_str()) != id).cloned().collect();
        let (plan, mut problems) =
            match config::plan_from_json(data, &new_id, Some(&self.roots), &config.storages, &others, Some(&hooks)) {
                Ok(plan) => (Some(plan), Vec::new()),
                Err(problems) => (None, problems),
            };
        let health = match data.get("healthcheck_url") {
            None | Some(Value::Null) => None,
            Some(Value::String(url)) => {
                if let Some(code) = check_web_url(url) {
                    problems.push(Problem::new("healthcheck_url", code, Value::Null));
                }
                Some(url.clone())
            }
            Some(_) => {
                problems.push(Problem::new("healthcheck_url", "url_invalid", Value::Null));
                None
            }
        };
        // restic refuses each backup for a pattern that it cannot read: said now, not at the first one.
        if let Some(plan) = &plan {
            problems.extend(config::unread_patterns(&plan.excludes, &plan.iexcludes));
        }
        // A snapshot is taken of ZFS and btrfs only: said now, not at the first backup.
        // Nor where this install cannot take or use one (the service's sandbox).
        if let Some(plan) = plan.as_ref().filter(|p| p.fs_snapshot) {
            let tools = self.snapshot_tools();
            let mut filesystems = Vec::new();
            for path in &plan.paths {
                let found = crate::fssnap::filesystem_of(&tools, Path::new(path));
                if matches!(found.as_str(), "zfs" | "btrfs") {
                    filesystems.push(found);
                } else {
                    problems.push(Problem::new(
                        "fs_snapshot",
                        "snapshot_unsupported",
                        json!({"text": format!("{path}: {}", if found.is_empty() { "?" } else { found.as_str() })}),
                    ));
                }
            }
            let problem = crate::fssnap::problem(&tools, &filesystems);
            if !problem.is_empty() {
                problems.push(Problem::new("fs_snapshot", problem, Value::Null));
            }
        }
        // What root does not let a plan do.
        let stops = |plan: &Plan| plan.containers_meanwhile != config::RUN;
        if plan.as_ref().is_some_and(stops) && self.sockets().no_stop {
            problems.push(Problem::new("containers_meanwhile", "containers_stop_off", Value::Null));
        }
        // A dump inside a Podman container needs what the service's sandbox may forbid: said
        // now, not at the first backup.
        if plan.as_ref().is_some_and(|p| p.database.runtime == "podman") {
            let problem = crate::dbdump::podman_problem(&self.sockets(), true);
            if !problem.is_empty() {
                problems.push(Problem::new("database.runtime", problem, Value::Null));
            }
        }
        // The database's password: null or missing keeps it, "" removes it; none for a plan
        // without a database.
        let db_password = match data.get("db_password") {
            _ if plan.as_ref().is_some_and(|p| !p.database.is_set()) => Some(String::new()),
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if text.chars().count() <= MAX_DB_PASSWORD && crate::text::printable(text) => {
                Some(text.clone())
            }
            Some(_) => {
                problems.push(Problem::new("db_password", "text_invalid", json!({"limit": MAX_DB_PASSWORD})));
                None
            }
        };
        if let (Some(plan), Some(old)) = (&plan, &old)
            && db_password.is_none()
            && !vault.db_password(&old.id).is_empty()
            && !old.database.same_server(&plan.database)
        {
            problems.push(Problem::new("db_password", config::SECRET_SERVER_CHANGED, Value::Null));
        }
        let mut change = Change::default();
        if let Some(plan) = &plan {
            let (keys, found) = plan_keys(plan, old.as_ref(), data, &vault);
            change.repos = keys;
            problems.extend(found);
        }
        let plan = match plan {
            Some(plan) if problems.is_empty() => plan,
            _ => return Err(StoreError::problems(problems)),
        };
        if !reauthenticated && old.as_ref().is_some_and(|old| config::removes_more(old, &plan)) {
            return Err(StoreError::Invalid(403, "reauth_required", Vec::new()));
        }
        let mut next = (*config).clone();
        match next.plans.iter_mut().find(|p| p.id == plan.id) {
            Some(slot) => *slot = plan.clone(),
            None => next.plans.push(plan.clone()),
        }
        next.derive();
        if health.is_some() {
            change.plans.insert(plan.id.clone(), health);
        }
        change.db_passwords.insert(plan.id.clone(), db_password);
        self.save(next, change, None).await?;
        Ok(plan)
    }

    /// Let a copy of a plan take the place of the plan's repository, which has the plan's ID: the place and
    /// the key of each go to the other. With keep the repository of before stays, as a copy; else it is left
    /// out of the plan, and its keys stay in the vault as those of a copy that is taken away do. The plan as
    /// it is now. What the history keeps of the two is the caller's to follow (dashboard::repositories_swapped).
    ///
    /// seen is the plan as the caller looked at it, and at what is in the copy: with its repositories in other
    /// places by now, another change came first and nothing is exchanged.
    pub async fn use_copy(&self, seen: &Plan, copy: &str, keep: bool) -> Result<Plan, StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut next = (*self.config()).clone();
        let of_it = |replica: &config::Replica| replica.id == copy;
        let plan = next.plans.iter_mut().find(|plan| plan.id == seen.id);
        let Some(plan) = plan.filter(|plan| plan.replicas.iter().any(of_it)) else {
            return Err(StoreError::not_found());
        };
        if plan.places() != seen.places() {
            return Err(StoreError::changed_elsewhere());
        }
        for replica in plan.replicas.iter_mut().filter(|replica| of_it(replica)) {
            std::mem::swap(&mut plan.storage, &mut replica.storage);
            std::mem::swap(&mut plan.path, &mut replica.path);
            std::mem::swap(&mut plan.own_key, &mut replica.own_key);
        }
        plan.replicas.retain(|replica| keep || !of_it(replica));
        let plan = plan.clone();
        next.derive();
        let swap_repos = Some((plan.id.clone(), copy.to_string()));
        let swapped = Swapped {
            plan: plan.id.clone(),
            copy: copy.to_string(),
            storage: plan.storage.clone(),
            path: plan.path.clone(),
        };
        let change = Change {
            swap_repos: swap_repos.clone(),
            swapped: Some(swapped),
            ..Change::default()
        };
        let saved = self.save(next, change, None).await;
        let done = self.config().plan(&plan.id) == Some(&plan);
        let mut vault = self.vault();
        if vault.swapped().is_some() {
            // Both files say the same now, and the mark goes; or the second was not written, and the keys go back.
            let follow = Change {
                swap_repos: swap_repos.filter(|_| !done),
                ..Change::default()
            };
            // In force even if it cannot be written: the mark stays in the file, and the next start does it.
            self.write().vault = vault.preview(&follow);
            let _ = tokio::task::spawn_blocking(move || vault.apply(&follow)).await;
        }
        if done { Ok(plan) } else { saved.map(|()| plan) }
    }

    /// Pause a plan, or let its schedule run again: the plan, and whether that changed it.
    ///
    /// Nothing else of it is looked at: one that could not be saved any more (its hook is gone,
    /// its folder is no longer in BACKUP_ROOTS) fails every night, and is the one to pause.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(Plan, bool), StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut next = (*self.config()).clone();
        let Some(plan) = next.plans.iter_mut().find(|p| p.id == id) else {
            return Err(StoreError::not_found());
        };
        let changed = plan.enabled != enabled;
        plan.enabled = enabled;
        let plan = plan.clone();
        if changed {
            self.save(next, Change::default(), None).await?;
        }
        Ok((plan, changed))
    }

    /// Remove a plan; its snapshots stay in its repositories, and so do their own keys in the vault.
    pub async fn delete_plan(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        if config.plan(id).is_none() {
            return Err(StoreError::not_found());
        }
        let mut next = (*config).clone();
        next.plans.retain(|p| p.id != id);
        next.derive();
        self.save(
            next,
            Change {
                drop_plans: vec![id.to_string()],
                ..Change::default()
            },
            None,
        )
        .await
    }

    /// Check and save the settings, and the notification address when one is sent.
    pub async fn save_settings(&self, data: &Value) -> Result<Settings, StoreError> {
        let _guard = self.save_lock.lock().await;
        same_as_read(data, &self.config().settings)?;
        let (settings, mut problems) = match config::settings_from_json(data) {
            Ok(settings) => (Some(settings), Vec::new()),
            Err(problems) => (None, problems),
        };
        let url = match data.get("notify_url") {
            None | Some(Value::Null) => None,
            Some(Value::String(url)) => {
                if let Some(code) = check_web_url(url) {
                    problems.push(Problem::new("notify_url", code, Value::Null));
                }
                Some(url.clone())
            }
            Some(_) => {
                problems.push(Problem::new("notify_url", "url_invalid", Value::Null));
                None
            }
        };
        // Telegram's address names the chat too: the address sent, or the one kept.
        if let Some(settings) = &settings
            && settings.notify_format == "telegram"
            && !problems.iter().any(|p| p.field == "notify_url")
        {
            let address = url.clone().unwrap_or_else(|| self.vault().notify_url().to_string());
            if !address.is_empty() && !crate::notify::telegram_chat(&address) {
                problems.push(Problem::new("notify_url", crate::notify::TELEGRAM_CHAT_MISSING, Value::Null));
            }
        }
        // The email password: null or missing keeps it, "" removes it.
        let email_password = match data.get("email_password") {
            None | Some(Value::Null) => None,
            Some(Value::String(password)) if check_secret(password) => Some(password.clone()),
            Some(other) => {
                problems.push(secret_problem("email_password", other.as_str(), MAX_SECRET));
                None
            }
        };
        if let Some(settings) = &settings
            && data.get("email_password").is_none_or(Value::is_null)
            && !self.vault().email_password().is_empty()
            && !self.config().settings.same_mail_server(settings)
        {
            problems.push(Problem::new("email_password", config::SECRET_SERVER_CHANGED, Value::Null));
        }
        let settings = match settings {
            Some(settings) if problems.is_empty() => settings,
            _ => return Err(StoreError::problems(problems)),
        };
        let mut next = (*self.config()).clone();
        // Whether notifications go somewhere else from now: that they did not get through is of before.
        let goes = |settings: &Settings| {
            let told = serde_json::to_value(settings).unwrap_or_default();
            let where_to = |name: &str| name == "notify_format" || name.starts_with("email_");
            let fields = told.as_object().cloned().unwrap_or_default().into_iter();
            fields.filter(|(name, _)| where_to(name)).collect::<Vec<_>>()
        };
        let elsewhere = url.is_some() || email_password.is_some() || goes(&next.settings) != goes(&settings);
        next.settings = settings.clone();
        self.save(
            next,
            Change {
                notify_url: url,
                email_password,
                ..Change::default()
            },
            None,
        )
        .await?;
        if elsewhere {
            let history = Arc::clone(&self.history);
            let _ = tokio::task::spawn_blocking(move || history.delete_meta(crate::alerts::UNDELIVERED)).await;
        }
        Ok(settings)
    }

    /// A new ID that no storage, plan or repository has.
    fn free_id(config: &Config) -> String {
        loop {
            let candidate = config::new_id();
            if !config.taken(&candidate) {
                return candidate;
            }
        }
    }
}

// ---------------------------
//   fingerprint_of
// ---------------------------
/// A hash of what a repository or storage is in config, with its secrets in vault; "" when it does not exist.
pub fn fingerprint_of(config: &Config, vault: &Vault, kind: &str, id: &str) -> String {
    let data = match kind {
        "repo" => {
            let Some(repo) = config.repo(id) else { return String::new() };
            json!([
                repo,
                vault.key_of(&repo.id, repo.own_key),
                fingerprint_of(config, vault, "storage", &repo.storage)
            ])
        }
        "storage" => {
            let Some(storage) = config.storage(id) else {
                return String::new();
            };
            json!([storage, vault.storage_secrets(&storage.id, &storage.secret_names)])
        }
        _ => return String::new(),
    };
    hex::encode(Sha256::digest(data.to_string().as_bytes()))
}

// ---------------------------
//   brought_secrets_problems
// ---------------------------
/// The problems of the secrets that come in whole, from an imported state or a copy
/// (secrets.json's own form: Vault::export) or from the configuration's backup in a
/// repository (the bundle's form: recovery::bundle). They are checked as the page checks
/// each one it is sent: a value of more than one line would be more than one line of
/// rclone.conf, where a line the page never offers (an option that runs a program) would
/// be in force for root. So every text must be printable and within its limit, the
/// secrets of an rclone storage within rclone's, and the addresses be ones the page takes.
fn brought_secrets_problems(config: &Config, secrets: &Value) -> Vec<Problem> {
    let mut problems = Vec::new();
    // Every text, wherever it is: none may hold a line break or another control character.
    let mut waiting = vec![(String::from("secrets"), secrets)];
    while let Some((at, value)) = waiting.pop() {
        match value {
            Value::String(text) if !check_rclone_secret(text) => {
                problems.push(secret_problem(&crate::text::clip(&at, 200), Some(text), MAX_RCLONE_SECRET));
            }
            Value::Object(map) => waiting.extend(map.iter().map(|(key, inner)| (format!("{at}.{key}"), inner))),
            Value::Array(items) => waiting.extend(items.iter().map(|inner| (format!("{at}[]"), inner))),
            _ => {}
        }
    }
    // The secrets of a storage that is not rclone's, as the page: MAX_SECRET (those refused
    // above are not said twice).
    for (id, values) in secrets["storages"].as_object().into_iter().flatten() {
        let rclone = config.storage(id).is_none_or(|s| s.kind == "rclone");
        for (name, value) in values.as_object().into_iter().flatten() {
            if value
                .as_str()
                .is_some_and(|text| !rclone && check_rclone_secret(text) && !check_secret(text))
            {
                problems.push(Problem::new(
                    &format!(
                        "secrets.storages.{}.{}",
                        crate::text::clip(id, 64),
                        crate::text::clip(name, 64)
                    ),
                    "secret_invalid",
                    json!({"limit": MAX_SECRET}),
                ));
            }
        }
    }
    // The addresses: those the page would take (no other scheme, no address of this machine).
    let mut addresses: Vec<(String, &str)> = Vec::new();
    addresses.extend(
        secrets["notify_url"]
            .as_str()
            .map(|url| ("secrets.notify_url".to_string(), url)),
    );
    for (plan, kept) in secrets["plans"].as_object().into_iter().flatten() {
        addresses.extend(
            kept["healthcheck_url"]
                .as_str()
                .map(|url| (format!("secrets.plans.{plan}.healthcheck_url"), url)),
        );
    }
    for (plan, url) in secrets["healthchecks"].as_object().into_iter().flatten() {
        addresses.extend(url.as_str().map(|url| (format!("secrets.healthchecks.{plan}"), url)));
    }
    for (at, url) in addresses {
        if let Some(code) = check_web_url(url) {
            problems.push(Problem::new(&crate::text::clip(&at, 200), code, Value::Null));
        }
    }
    problems
}

// ---------------------------
//   keep_logins_apart
// ---------------------------
/// The login written in the address of a REST or WebDAV server, or of a proxy, goes where logins
/// are kept: in the vault, out of config.json and of what everyone who logs in reads. That of a
/// REST server wins over the one saved, as it does for restic, not over one typed apart in the
/// same change; of a WebDAV server, see config::take_logins.
fn keep_logins_apart(config: &mut Config, change: &mut Change) {
    let mut moved = false;
    for storage in &mut config.storages {
        let Some(login) = config::take_logins(storage) else {
            continue;
        };
        moved = true;
        if login.is_empty() {
            continue;
        }
        let secrets = change.storages.entry(storage.id.clone()).or_default();
        for (name, value) in login {
            if !storage.secret_names.contains(&name) {
                storage.secret_names.push(name.clone());
                storage.secret_names.sort();
            }
            if let Some(keep) = secrets.keep.as_mut().filter(|keep| !keep.contains(&name)) {
                keep.push(name.clone());
            }
            let typed = secrets.values.get(&name).and_then(Option::as_deref).unwrap_or_default();
            if typed.is_empty() {
                secrets.values.insert(name, Some(value));
            }
        }
    }
    if moved {
        config.derive();
    }
}

/// A storage that was checked, the secrets sent with it (none for one that stays as it is), and those saved.
type CheckedStorage = (Storage, BTreeMap<String, Option<String>>, BTreeMap<String, String>);

// ---------------------------
//   secret_values
// ---------------------------
/// The secret values of a storage's document ("secrets": name -> value, null keeps the saved
/// one), as they are kept, and their problems. Those of an rclone backend (rclone_type) are
/// kept as rclone reads them: an SFTP key pasted on its lines goes on one.
fn secret_values(data: &Value, rclone_type: Option<&str>) -> (BTreeMap<String, Option<String>>, Vec<Problem>) {
    let mut values = BTreeMap::new();
    let mut problems = Vec::new();
    match data.get("secrets") {
        None | Some(Value::Null) => {}
        Some(Value::Object(sent)) => {
            for (name, value) in sent {
                let text = match (value, rclone_type) {
                    (Value::Null, _) => {
                        values.insert(name.clone(), None);
                        continue;
                    }
                    (Value::String(text), Some(kind)) => Some(config::rclone_secret_value(kind, name, text)),
                    (Value::String(text), None) => Some(text.clone()),
                    _ => None,
                };
                let (ok, limit) = match (&text, rclone_type) {
                    (Some(text), Some(_)) => (check_rclone_secret(text), MAX_RCLONE_SECRET),
                    (Some(text), None) => (check_secret(text), MAX_SECRET),
                    (None, _) => (false, MAX_SECRET),
                };
                if ok {
                    values.insert(name.clone(), text);
                } else {
                    problems.push(secret_problem(
                        &format!("secrets.{}", crate::text::clip(name, 64)),
                        text.as_deref(),
                        limit,
                    ));
                }
            }
        }
        Some(_) => problems.push(Problem::new("secrets", "invalid_document", Value::Null)),
    }
    (values, problems)
}

// ---------------------------
//   plan_keys
// ---------------------------
/// The own keys of a plan's new repositories (repository ID -> key), and the problems of its keys.
fn plan_keys(plan: &Plan, old: Option<&Plan>, data: &Value, vault: &Vault) -> (BTreeMap<String, String>, Vec<Problem>) {
    let old_places: BTreeMap<&str, bool> = old
        .map(|o| o.places().into_iter().map(|(id, _, _, own)| (id, own)).collect())
        .unwrap_or_default();
    let mut keys = BTreeMap::new();
    let mut problems = Vec::new();
    for (index, (repo_id, _, _, own_key)) in plan.places().into_iter().enumerate() {
        let (prefix, document) = if index == 0 {
            (String::new(), Some(data))
        } else {
            (
                format!("replicas.{}.", index - 1),
                data.get("replicas").and_then(|r| r.get(index - 1)),
            )
        };
        match old_places.get(repo_id) {
            Some(was) if *was != own_key => {
                problems.push(Problem::new(&format!("{prefix}own_key"), "key_change_needed", Value::Null));
            }
            None if own_key => match document.and_then(|d| d.get("password")) {
                Some(Value::String(text)) if !text.is_empty() && check_secret(text) => {
                    keys.insert(repo_id.to_string(), text.clone());
                }
                None | Some(Value::Null) => problems.push(Problem::new(&format!("{prefix}password"), "required", Value::Null)),
                Some(other) => problems.push(secret_problem(&format!("{prefix}password"), other.as_str(), MAX_SECRET)),
            },
            Some(_) | None => {}
        }
        if !own_key && vault.global_password().is_empty() {
            problems.push(Problem::new(&format!("{prefix}own_key"), "global_key_unset", Value::Null));
        }
    }
    (keys, problems)
}

// ---------------------------
//   set_key_source
// ---------------------------
/// Say in a configuration whether a repository (a plan's, or a copy's) has its own key or uses
/// the global one; false when there is no such repository. The caller derives the rest again.
fn set_key_source(config: &mut Config, id: &str, own_key: bool) -> bool {
    let mut found = false;
    for plan in &mut config.plans {
        if plan.id == id {
            plan.own_key = own_key;
            found = true;
        }
        for replica in plan.replicas.iter_mut().filter(|r| r.id == id) {
            replica.own_key = own_key;
            found = true;
        }
    }
    found
}

// ---------------------------
//   settle
// ---------------------------
/// End what a stop left halfway while a copy took the place of a repository (use_copy; blocking): with
/// config.json not written yet, the keys go back to where they were. What it was, when there was one.
fn settle(config: &Config, vault: &mut Vault) -> Option<Swapped> {
    let swapped = vault.swapped().cloned()?;
    let written = config
        .plan(&swapped.plan)
        .is_some_and(|plan| plan.storage == swapped.storage && plan.path == swapped.path);
    let change = Change {
        swap_repos: (!written).then(|| (swapped.plan.clone(), swapped.copy.clone())),
        ..Change::default()
    };
    // In force even if it cannot be written: the mark stays in the file, for the next start.
    let settled = vault.preview(&change);
    if vault.apply(&change).is_err() {
        *vault = settled;
    }
    Some(swapped)
}

// ---------------------------
//   keep_aside
// ---------------------------
/// Copy each regular file that exists to <name>.broken (blocking), so a restore over a broken
/// install never destroys what someone may still want to read by hand.
fn keep_aside(files: &[PathBuf]) -> io::Result<()> {
    for file in files {
        if file.is_file() {
            let mut aside = file.as_os_str().to_owned();
            aside.push(".broken");
            std::fs::copy(file, PathBuf::from(aside))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    //! Tests, and a store in a temporary folder for the tests of other modules.
    use super::*;
    use crate::rclone::tests::fake_rclone;

    /// A store in folder, with roots data/, restore/, repos/ (made) and the fake rclone.
    pub fn store_in(folder: &Path) -> Store {
        for name in ["data", "restore", "inplace", "repos", "hooks"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        let root = |name: &str| vec![folder.join(name).to_string_lossy().into_owned()];
        let roots = Roots {
            backup: root("data"),
            restore: root("restore"),
            // The tests put files back where a plan reads them, and into a folder of their own.
            inplace: [root("data"), root("inplace")].concat(),
            repo: root("repos"),
        };
        store_with(folder, roots)
    }

    /// A store in folder, with these roots and the fake rclone.
    pub fn store_with(folder: &Path, roots: Roots) -> Store {
        let history = Arc::new(History::open(&folder.join("history.db")).unwrap());
        Store::new(
            &folder.join("config.json"),
            Vault::new(&folder.join("secrets.json")),
            roots,
            folder.join("hooks"),
            history,
            Arc::new(fake_rclone(folder)),
        )
    }

    /// As if a repository had been given its recovery key when it was made, and that was seen to open it: a
    /// backup asks for no other one.
    pub async fn has_recovery_key(store: &Store, repo: &str) {
        store.set_recovery_key(repo, "a-recovery-key").await.unwrap();
        let opens = crate::recovery::opens(&store.config().repo(repo).unwrap().url, "a-recovery-key");
        let mark = format!("{}{repo}", crate::recovery::OPENS);
        store.history.set_meta(&mark, &opens).unwrap();
    }

    /// A local storage in folder/repos/<name> (made); its ID.
    pub async fn local_storage(store: &Store, folder: &Path, name: &str) -> String {
        let location = folder.join("repos").join(name);
        std::fs::create_dir_all(&location).unwrap();
        store
            .save_storage(
                None,
                &json!({"name": name, "kind": "local", "location": location.to_string_lossy()}),
            )
            .await
            .unwrap()
            .id
    }

    /// A plan backing up folder/data to path in storage, with the fields of extra; the global key is set first,
    /// and each repository has the recovery key that one gets when it is made (has_recovery_key).
    pub async fn plan_on(store: &Store, folder: &Path, storage: &str, path: &str, extra: Value) -> Plan {
        if store.vault().global_password().is_empty() {
            store.set_global_key("global-key-123").await.unwrap();
        }
        let data = folder.join("data").to_string_lossy().into_owned();
        let mut document = json!({"name": "Data", "storage": storage, "path": path, "paths": [data]});
        if let (Some(object), Some(more)) = (document.as_object_mut(), extra.as_object()) {
            object.extend(more.clone());
        }
        let plan = store.save_plan(None, &document).await.unwrap();
        for repo in store.config().repos.iter().filter(|repo| repo.plan == plan.id) {
            has_recovery_key(store, &repo.id).await;
        }
        plan
    }

    /// The codes of an error of problems.
    fn codes(err: StoreError) -> Vec<String> {
        match err {
            StoreError::Invalid(_, code, problems) if problems.is_empty() => vec![code.to_string()],
            StoreError::Invalid(_, _, problems) => problems.into_iter().map(|p| p.code).collect(),
            other => vec![format!("{other:?}")],
        }
    }

    #[tokio::test]
    async fn bundles_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir.path().join("a"));
        let disk = local_storage(&store, &dir.path().join("a"), "disk").await;
        let shared = plan_on(&store, &dir.path().join("a"), &disk, "one", json!({})).await;
        let before = crate::recovery::bundle(&store.config(), &store.vault(), "h");
        assert!(before["secrets"].get("db_passwords").is_none());
        let db = plan_on(
            &store,
            &dir.path().join("a"),
            &disk,
            "db",
            json!({"name": "Db", "database": {"kind": "postgresql"}, "db_password": "db-pw"}),
        )
        .await;
        let own = plan_on(
            &store,
            &dir.path().join("a"),
            &disk,
            "two",
            json!({"name": "Two", "own_key": true, "password": "own-key-123456", "replicas": [{"storage": disk, "path": "three", "own_key": true, "password": "replica-key-1234"}]}),
        )
        .await;
        let bundle = crate::recovery::bundle(&store.config(), &store.vault(), "h");
        // A new install, with a storage of its own made to reach the old one.
        let fresh = store_in(&dir.path().join("b"));
        let temporary = local_storage(&fresh, &dir.path().join("b"), "tmp").await;
        let of = |id: &str, own: &str, recovery: &str| recovery::RepoKeys {
            id: id.into(),
            own: own.into(),
            recovery: recovery.into(),
            ..recovery::RepoKeys::default()
        };
        let keys = recovery::Keys {
            global: "global-key-123".into(),
            repos: vec![
                of(&own.id, "own-key-123456", ""),
                of(&shared.id, "", "recovery-key-1"),
                of(&db.id, "", ""),
                of("a-plan-of-before", "", "recovery-key-2"),
            ],
        };
        let summary = fresh.restore_bundle(&bundle, &keys, false, &[]).await.unwrap();
        assert_eq!(summary["plans"], 3);
        assert!(fresh.config().plans.iter().all(|plan| plan.enabled) && summary["paused"] == false);
        assert_eq!(summary["own_keys_missing"], json!([own.replicas[0].id]));
        assert_eq!(fresh.vault().db_password(&db.id), "db-pw");
        let config = fresh.config();
        assert!(config.storage(&temporary).is_none());
        assert!(config.plan(&shared.id).is_some());
        let vault = fresh.vault();
        assert_eq!(vault.global_password(), "global-key-123");
        assert_eq!(vault.key_of(&own.id, true), "own-key-123456");
        assert_eq!(vault.key_of(&own.replicas[0].id, true), "");
        // The recovery keys go to the repositories that came back, and to no other.
        let recovery_keys = [&shared.id, &db.id, &own.id, "a-plan-of-before"].map(|id| vault.recovery_key(id));
        assert_eq!(recovery_keys, ["recovery-key-1", "", "", ""]);
        // Once it has plans, never again.
        assert!(matches!(
            fresh.restore_bundle(&bundle, &keys, false, &[]).await,
            Err(StoreError::Invalid(409, "config_not_empty", _))
        ));
        // Paused: every plan comes back with its schedule off, the rest the same.
        let trial = store_in(&dir.path().join("c"));
        let summary = trial.restore_bundle(&bundle, &keys, true, &[]).await.unwrap();
        assert_eq!((summary["plans"].clone(), summary["paused"].clone()), (json!(3), json!(true)));
        let config = trial.config();
        assert!(config.plans.len() == 3 && config.plans.iter().all(|plan| !plan.enabled));
        assert_eq!(trial.vault().db_password(&db.id), "db-pw");
    }

    #[tokio::test]
    async fn plans_need_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let document = |extra: Value| {
            let mut d = json!({"name": "One", "storage": disk, "path": "one", "paths": [data]});
            d.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            d
        };
        let err = store.save_plan(None, &document(json!({}))).await.unwrap_err();
        assert_eq!(codes(err), vec!["global_key_unset"]);
        let err = store.save_plan(None, &document(json!({"own_key": true}))).await.unwrap_err();
        assert_eq!(codes(err), vec!["required"]);
        let err = store
            .save_plan(None, &document(json!({"own_key": true, "password": 5})))
            .await
            .unwrap_err();
        assert_eq!(codes(err), vec!["secret_invalid"]);
        let plan = store
            .save_plan(None, &document(json!({"own_key": true, "password": "own-key-xyz"})))
            .await
            .unwrap();
        let repo = store.config().repo(&plan.id).unwrap().clone();
        assert_eq!(store.target(&repo, None).unwrap().password, "own-key-xyz");
        let err = store
            .save_plan(Some(&plan.id), &document(json!({"own_key": false})))
            .await
            .unwrap_err();
        assert_eq!(codes(err), vec!["key_change_needed", "global_key_unset"]);
        store.set_global_key("global-key-123").await.unwrap();
        let with_replica = store
            .save_plan(
                Some(&plan.id),
                &document(json!({"own_key": true, "name": "Renamed", "replicas": [{"storage": disk, "path": "copy"}]})),
            )
            .await
            .unwrap();
        let replica = with_replica.replicas[0].id.clone();
        assert_eq!(
            store.target(store.config().repo(&replica).unwrap(), None).unwrap().password,
            "global-key-123"
        );
        let reread = store_in(dir.path());
        assert_eq!(reread.config().plans[0].name, "Renamed");
        assert_eq!(reread.config().repos.len(), 2);
        store.set_repo_key(&replica, Some("replica-key")).await.unwrap();
        assert_eq!(
            store.target(store.config().repo(&replica).unwrap(), None).unwrap().password,
            "replica-key"
        );
        store.set_repo_key(&plan.id, None).await.unwrap();
        assert_eq!(
            store.target(store.config().repo(&plan.id).unwrap(), None).unwrap().password,
            "global-key-123"
        );
        assert_eq!(
            codes(store.set_repo_key("zzzz9999", None).await.unwrap_err()),
            vec!["not_found"]
        );
        assert_eq!(store.fingerprint("repo", &plan.id).len(), 64);
        assert_eq!(store.fingerprint("repo", "none"), "");
        assert_eq!(store.fingerprint("storage", "none"), "");
        assert_eq!(store.fingerprint("other", "x"), "");
        let without = store.save_plan(None, &json!({"name": "Two"})).await.unwrap_err();
        assert!(codes(without).contains(&"storage_unknown".to_string()));
    }

    #[tokio::test]
    async fn tested_states_follow_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let plan = plan_on(&store, dir.path(), &disk, "one", json!({})).await;
        assert_eq!(store.tested("repo", &plan.id)["state"], UNTESTED);
        store.record_test("repo", &plan.id, true, "", &Value::Null, None);
        store.record_test("storage", &disk, true, "", &Value::Null, None);
        assert_eq!(store.tested("repo", &plan.id)["state"], TESTED_OK);
        store.set_global_key("another-key-456").await.unwrap();
        assert_eq!(
            store.tested("repo", &plan.id)["state"],
            UNTESTED,
            "a new key makes it untested"
        );
        assert_eq!(
            store.tested("storage", &disk)["state"],
            TESTED_OK,
            "the storage does not depend on keys"
        );
        store.record_test("repo", &plan.id, false, "repo_missing", &Value::Null, None);
        assert_eq!(store.tested("repo", &plan.id)["code"], "repo_missing");
        assert!(store.tested("repo", &plan.id).get("params").is_none());
        // The values of a failure's words are kept with it, and only with it.
        let address = json!({"address": "192.0.2.1:22"});
        store.record_test("storage", &disk, false, "storage_no_answer", &address, None);
        let tested = store.tested("storage", &disk);
        assert_eq!(
            (tested["state"].clone(), tested["code"].clone(), tested["params"].clone()),
            (json!(TESTED_FAILED), json!("storage_no_answer"), address)
        );
        assert_eq!(store.public()["storages"][0]["tested"]["params"]["address"], "192.0.2.1:22");
        store.record_test("storage", &disk, true, "", &Value::Null, None);
        assert!(store.tested("storage", &disk).get("params").is_none());
        let public = store.public();
        assert_eq!(public["repos"][0]["tested"]["state"], TESTED_FAILED);
        assert_eq!(public["storages"][0]["tested"]["state"], TESTED_OK);
        assert_eq!(public["storages"][0]["plans"], 1);
        assert_eq!(public["plans"][0]["problems"], json!([]));
        assert_eq!(public["settings"]["global_key_set"], true);
        store
            .save_storage(Some(&disk), &json!({"name": "disk", "kind": "local", "location": dir.path().join("repos").to_string_lossy(), "max_concurrent": 2}))
            .await
            .unwrap();
        assert_eq!(
            store.tested("storage", &disk)["state"],
            UNTESTED,
            "a changed storage is untested"
        );
        assert_eq!(
            store.tested("repo", &plan.id)["state"],
            UNTESTED,
            "and so are its repositories"
        );
    }

    #[tokio::test]
    async fn storages_plans_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let cloud = store
            .save_storage(
                None,
                &json!({"name": "Drive", "kind": "rclone", "rclone_type": "drive", "secrets": {"token": "{\"t\":1}", "client_secret": ""}}),
            )
            .await
            .unwrap();
        assert_eq!(cloud.secret_names, vec!["token"]);
        assert!(
            std::fs::read_to_string(&store.rclone.conf)
                .unwrap()
                .contains(&format!("[{}]", cloud.id))
        );
        let same = store
            .save_storage(
                Some(&cloud.id),
                &json!({"name": "Drive", "kind": "rclone", "rclone_type": "drive", "secrets": {"token": null}}),
            )
            .await
            .unwrap();
        assert_eq!(same.secret_names, vec!["token"], "null keeps a saved secret");
        let rest = store
            .save_storage(
                None,
                &json!({"name": "Rest", "kind": "rest", "location": "https://b.lan:8000", "secrets": {"RESTIC_REST_USERNAME": "u", "RESTIC_REST_PASSWORD": "p"}}),
            )
            .await
            .unwrap();
        assert_eq!(rest.secret_names.len(), 2);
        assert_eq!(
            codes(
                store
                    .save_storage(
                        None,
                        &json!({"name": "x", "kind": "rclone", "rclone_type": "drive", "secrets": {"token": "a\nb"}})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["secret_multiline"]
        );
        assert_eq!(
            codes(
                store
                    .save_storage(
                        None,
                        &json!({"name": "x", "kind": "rest", "location": "https://b.lan", "secrets": 1})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["invalid_document"]
        );
        assert_eq!(
            codes(store.save_storage(Some("zzzz9999"), &json!({})).await.unwrap_err()),
            vec!["not_found"]
        );
        let plan = plan_on(
            &store,
            dir.path(),
            &cloud.id,
            "backups",
            json!({"healthcheck_url": "https://hc.example/1"}),
        )
        .await;
        assert_eq!(store.vault().healthcheck_url(&plan.id), "https://hc.example/1");
        assert_eq!(
            store.config().repo(&plan.id).unwrap().url,
            format!("rclone:{}:backups", cloud.id)
        );
        let rest_plan = plan_on(&store, dir.path(), &rest.id, "a", json!({})).await;
        let target = store.target(store.config().repo(&rest_plan.id).unwrap(), None).unwrap();
        assert_eq!(target.env["RESTIC_REST_USERNAME"], "u");
        assert_eq!(
            codes(
                store
                    .save_storage(
                        Some(&cloud.id),
                        &json!({"name": "Drive", "kind": "rest", "location": "https://x.lan"})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["storage_in_use"]
        );
        assert_eq!(
            codes(store.delete_storage(&cloud.id).await.unwrap_err()),
            vec!["storage_in_use"]
        );
        // A storage a plan only backs up from is in use too.
        let source = store
            .save_storage(None, &json!({"name": "Source", "kind": "rclone", "rclone_type": "b2"}))
            .await
            .unwrap();
        plan_on(
            &store,
            dir.path(),
            &rest.id,
            "from",
            json!({"source": source.id, "source_path": "x"}),
        )
        .await;
        assert_eq!(
            codes(store.delete_storage(&source.id).await.unwrap_err()),
            vec!["storage_in_use"]
        );
        assert_eq!(
            codes(
                store
                    .save_storage(
                        Some(&source.id),
                        &json!({"name": "Source", "kind": "rest", "location": "https://y.lan"})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["storage_in_use"]
        );
        let data = dir.path().join("data").to_string_lossy().into_owned();
        for (url, code) in [
            (json!("http://localhost/"), "notify_address_forbidden"),
            (json!(3), "url_invalid"),
        ] {
            assert_eq!(
                codes(
                    store
                        .save_plan(
                            None,
                            &json!({"name": "x", "storage": cloud.id, "path": "other", "paths": [data], "healthcheck_url": url})
                        )
                        .await
                        .unwrap_err()
                ),
                vec![code]
            );
        }
        assert_eq!(
            codes(store.save_plan(Some("zzzz9999"), &json!({})).await.unwrap_err()),
            vec!["not_found"]
        );
        store.delete_plan(&plan.id).await.unwrap();
        assert_eq!(codes(store.delete_plan(&plan.id).await.unwrap_err()), vec!["not_found"]);
        store.delete_storage(&cloud.id).await.unwrap();
        assert_eq!(codes(store.delete_storage(&cloud.id).await.unwrap_err()), vec!["not_found"]);
        assert!(store.vault().storage_secrets(&cloud.id, &["token".to_string()]).is_empty());
        let settings = store
            .save_settings(&json!({"notify_format": "gotify", "notify_url": "https://push.example/message?token=x"}))
            .await
            .unwrap();
        assert_eq!(settings.notify_format, "gotify");
        assert_eq!(store.vault().notify_url(), "https://push.example/message?token=x");
        assert_eq!(
            codes(store.save_settings(&json!({"notify_url": "ftp://x"})).await.unwrap_err()),
            vec!["url_invalid"]
        );
        assert_eq!(
            codes(store.save_settings(&json!({"notify_url": 1})).await.unwrap_err()),
            vec!["url_invalid"]
        );
        // Telegram: the address kept (Gotify's) names no chat, nor does one sent without it.
        assert_eq!(
            codes(store.save_settings(&json!({"notify_format": "telegram"})).await.unwrap_err()),
            vec!["telegram_chat_missing"]
        );
        let bot = "https://api.telegram.org/bot1:x/sendMessage";
        assert_eq!(
            codes(
                store
                    .save_settings(&json!({"notify_format": "telegram", "notify_url": bot}))
                    .await
                    .unwrap_err()
            ),
            vec!["telegram_chat_missing"]
        );
        store
            .save_settings(&json!({"notify_format": "telegram", "notify_url": format!("{bot}?chat_id=42")}))
            .await
            .unwrap();
        store.save_settings(&json!({"notify_format": "telegram"})).await.unwrap();
        // The email password: kept apart, kept when not sent, removed by "".
        let email = json!({"notify_format": "email", "email_host": "mail.example.com", "email_from": "q@example.com", "email_to": ["me@example.com"]});
        let mut with_password = email.clone();
        with_password["email_password"] = json!("smtp-secret");
        store.save_settings(&with_password).await.unwrap();
        assert_eq!(store.vault().email_password(), "smtp-secret");
        assert_eq!(store.public()["settings"]["email_password_set"], true);
        store.save_settings(&email).await.unwrap();
        assert_eq!(store.vault().email_password(), "smtp-secret");
        with_password["email_password"] = json!(5);
        assert_eq!(
            codes(store.save_settings(&with_password).await.unwrap_err()),
            vec!["secret_invalid"]
        );
        with_password["email_password"] = json!("");
        store.save_settings(&with_password).await.unwrap();
        assert_eq!(store.vault().email_password(), "");
    }

    /// A repository on a Google Drive is listed folder by folder (rclone::told_of); on another cloud as rclone does by itself.
    #[tokio::test]
    async fn a_google_drive_is_listed_by_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        for (kind, told) in [("drive", Some("ListR")), ("b2", None)] {
            let document = json!({"name": kind, "kind": "rclone", "rclone_type": kind});
            let storage = store.save_storage(None, &document).await.unwrap().id;
            let plan = plan_on(&store, dir.path(), &storage, "box/main", json!({})).await;
            let target = store.target(store.config().repo(&plan.id).unwrap(), None).unwrap();
            assert_eq!(target.plain.get("RCLONE_DISABLE").map(String::as_str), told, "{kind}");
            // So is one that no plan has yet, as when a lost machine comes back.
            let (config, url) = (store.config(), format!("rclone:{storage}:box/other"));
            let target = store.target_in(config.storage(&storage).unwrap(), url.clone(), "its-key");
            assert_eq!((target.url, target.password.as_str(), target.asked), (url, "its-key", true));
            assert_eq!(target.plain.get("RCLONE_DISABLE").map(String::as_str), told, "{kind}");
        }
    }

    /// A login typed inside the address of a REST server is kept as logins are: config.json and
    /// the page, which everyone who logs in reads, say only the address.
    #[tokio::test]
    async fn a_login_in_a_rest_address_goes_among_the_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let with_login = "https://me:first-pw@b.lan:8000/";
        let made = store
            .save_storage(None, &json!({"name": "Rest", "kind": "rest", "location": with_login}))
            .await
            .unwrap();
        assert_eq!(made.location, "https://b.lan:8000/");
        assert_eq!(made.secret_names, ["RESTIC_REST_PASSWORD", "RESTIC_REST_USERNAME"]);
        let plan = plan_on(&store, dir.path(), &made.id, "docs", json!({})).await;
        // What restic is given; and no password where it can be read.
        let given = |password: &str| {
            let target = store.target(store.config().repo(&plan.id).unwrap(), None).unwrap();
            assert_eq!(target.url, "rest:https://b.lan:8000/docs");
            assert_eq!(target.env["RESTIC_REST_USERNAME"], "me");
            assert_eq!(target.env["RESTIC_REST_PASSWORD"], password);
            let seen = store.public().to_string() + &std::fs::read_to_string(&store.path).unwrap();
            assert!(!seen.contains(password), "{seen}");
        };
        given("first-pw");
        // The address' login wins over the one saved, as it does for restic, not over one typed apart.
        for (secrets, password) in [
            (
                json!({"RESTIC_REST_USERNAME": null, "RESTIC_REST_PASSWORD": null}),
                "second-pw",
            ),
            (
                json!({"RESTIC_REST_USERNAME": null, "RESTIC_REST_PASSWORD": "typed-apart"}),
                "typed-apart",
            ),
        ] {
            let data =
                json!({"name": "Rest", "kind": "rest", "location": "https://me:second-pw@b.lan:8000/", "secrets": secrets});
            store.save_storage(Some(&made.id), &data).await.unwrap();
            given(password);
        }
        // Left there by an older QuickRest, or brought in with a state of one.
        let older = |config: &mut Config| {
            config.storages[0].location = with_login.into();
            config.storages[0].secret_names.clear();
            config.derive();
        };
        store.edit_config(older);
        assert_eq!(store.move_logins().await.unwrap(), ["Rest"]);
        given("first-pw");
        assert!(store.move_logins().await.unwrap().is_empty());
        store.edit_config(older);
        let state = store.state_document("h", "manual");
        assert!(state["config"].to_string().contains("first-pw"));
        store.replace_state(&state).await.unwrap();
        given("first-pw");
    }

    /// A proxy with a login is kept whole among the secrets, one without where it can be read.
    #[tokio::test]
    async fn the_login_of_a_proxy_goes_among_the_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let sftp = |proxy: Value, secrets: Value| {
            let mut options = json!({"host": "nas.lan", "user": "me"});
            if !proxy.is_null() {
                options["socks_proxy"] = proxy;
            }
            json!({"name": "Sftp", "kind": "rclone", "rclone_type": "sftp", "options": options, "secrets": secrets})
        };
        let with_login = "me:proxy-pw@proxy.lan:1080";
        let made = store.save_storage(None, &sftp(json!(with_login), json!({}))).await.unwrap();
        assert_eq!(made.secret_names, ["socks_proxy"]);
        assert!(!made.options.contains_key("socks_proxy"));
        let written = || std::fs::read_to_string(&store.rclone.conf).unwrap();
        let clear = || store.public().to_string() + &std::fs::read_to_string(&store.path).unwrap();
        assert!(!clear().contains("proxy-pw"));
        assert!(written().contains(&format!("socks_proxy = {with_login}")), "{}", written());
        // Kept as it is, then given without a login: shown, and the one saved is gone.
        store
            .save_storage(Some(&made.id), &sftp(Value::Null, json!({"socks_proxy": null})))
            .await
            .unwrap();
        assert!(written().contains(with_login));
        let bare = store
            .save_storage(Some(&made.id), &sftp(json!("proxy.lan:1080"), json!({"socks_proxy": null})))
            .await
            .unwrap();
        assert_eq!(bare.options["socks_proxy"], "proxy.lan:1080");
        assert!(bare.secret_names.is_empty() && !written().contains("proxy-pw"));
        // Left there by an older QuickRest.
        store.edit_config(|config| {
            config.storages[0]
                .options
                .insert("socks_proxy".into(), with_login.to_string());
            config.derive();
        });
        assert_eq!(store.move_logins().await.unwrap(), ["Sftp"]);
        store.write_rclone(&BTreeSet::new()).await.unwrap();
        assert!(!clear().contains("proxy-pw") && written().contains(with_login));
        assert!(store.move_logins().await.unwrap().is_empty());
    }

    /// What was shown as any other option up to 0.3.10 is a secret, however it comes: in its own
    /// field, in clear from a file or a script, or left there by an older QuickRest.
    #[tokio::test]
    async fn an_option_that_was_not_a_secret_goes_among_the_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let written = || std::fs::read_to_string(&store.rclone.conf).unwrap();
        let clear = || store.public().to_string() + &std::fs::read_to_string(&store.path).unwrap();
        for (kind, name) in [
            ("iclouddrive", "_auth_session"),
            ("internxt", "2fa_code"),
            ("internxt", "mnemonic"),
            ("jottacloud", "auth_code"),
            ("mega", "session_id"),
        ] {
            let (first, second) = (format!("first-{kind}-{name}"), format!("second-{kind}-{name}"));
            let data = |options: Value, secrets: Value| {
                json!({"name": format!("{kind} {name}"), "kind": "rclone", "rclone_type": kind,
                    "options": options, "secrets": secrets})
            };
            let made = store
                .save_storage(None, &data(json!({name: first}), json!({})))
                .await
                .unwrap();
            let kept = || store.vault().storage_secrets(&made.id, &[name.into()]).remove(name);
            assert_eq!(made.secret_names, [name]);
            assert!(made.options.is_empty(), "{:?}", made.options);
            assert_eq!(kept(), Some(first.clone()));
            assert!(!clear().contains(&first) && written().contains(&format!("{name} = {first}\n")));
            // Typed in its field, and kept as it is.
            for value in [json!(second), Value::Null] {
                store
                    .save_storage(Some(&made.id), &data(json!({}), json!({name: value})))
                    .await
                    .unwrap();
                assert_eq!(kept(), Some(second.clone()));
                assert!(!clear().contains(&second) && written().contains(&format!("{name} = {second}\n")));
            }
            // Left there by an older QuickRest.
            store.edit_config(|config| {
                let storage = config.storages.iter_mut().find(|s| s.id == made.id).unwrap();
                storage.options.insert(name.into(), first.clone());
                storage.secret_names.clear();
                config.derive();
            });
            assert!(clear().contains(&first));
            assert_eq!(store.move_logins().await.unwrap(), [format!("{kind} {name}")]);
            assert_eq!(kept(), Some(first.clone()));
            assert!(!clear().contains(&first));
            assert!(store.move_logins().await.unwrap().is_empty());
        }
    }

    /// The login in the address of a WebDAV server is kept as one typed in its fields is; one
    /// that rclone does not use is not kept at all.
    #[tokio::test]
    async fn the_login_in_a_webdav_address_goes_among_the_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let webdav = |url: &str, user: &str, secrets: Value| {
            json!({"name": "Dav", "kind": "rclone", "rclone_type": "webdav",
                "options": {"url": url, "user": user, "vendor": "other"}, "secrets": secrets})
        };
        let with_login = "https://me:dav-pw@dav.lan/files/";
        let made = store.save_storage(None, &webdav(with_login, "", json!({}))).await.unwrap();
        let seen = || store.public().to_string() + &std::fs::read_to_string(&store.path).unwrap();
        let kept = || store.vault().storage_secrets(&made.id, &["pass".into()]).remove("pass");
        let in_conf = || {
            let text = std::fs::read_to_string(&store.rclone.conf).unwrap();
            assert!(
                text.contains("url = https://dav.lan/files/\n") && text.contains("user = me\n"),
                "{text}"
            );
            assert!(text.contains("\npass = ") && !text.contains("dav-pw"), "{text}");
        };
        assert_eq!(
            (
                made.options["url"].as_str(),
                made.options["user"].as_str(),
                &made.secret_names
            ),
            ("https://dav.lan/files/", "me", &vec!["pass".to_string()])
        );
        assert_eq!(kept().as_deref(), Some("dav-pw"));
        assert!(!seen().contains("dav-pw"));
        in_conf();
        // With a password saved rclone does not look at the one in the address: it goes away.
        let other = webdav("https://you:not-used@dav.lan/files/", "me", json!({"pass": null}));
        let again = store.save_storage(Some(&made.id), &other).await.unwrap();
        assert_eq!(again.options, made.options);
        assert_eq!(kept().as_deref(), Some("dav-pw"));
        assert!(!seen().contains("not-used"));
        in_conf();
        // Left there by an older QuickRest, with the password in its field too or without.
        for secrets in [vec!["pass".to_string()], Vec::new()] {
            store.edit_config(|config| {
                config.storages[0].options.insert("url".into(), with_login.into());
                config.storages[0].secret_names.clone_from(&secrets);
                config.derive();
            });
            assert_eq!(store.move_logins().await.unwrap(), ["Dav"]);
            store.write_rclone(&BTreeSet::new()).await.unwrap();
            assert_eq!(kept().as_deref(), Some("dav-pw"));
            assert!(!seen().contains("dav-pw"));
            in_conf();
            assert!(store.move_logins().await.unwrap().is_empty());
        }
    }

    /// A password saved is sent only to the server it was given for: with another one it is
    /// typed again, or taken away.
    #[tokio::test]
    async fn a_secret_is_asked_again_for_another_server() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let changed = |err: StoreError| match err {
            StoreError::Invalid(_, _, problems) => problems.into_iter().map(|p| (p.field, p.code)).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        let asked = |fields: &[&str]| {
            fields
                .iter()
                .map(|field| ((*field).to_string(), "secret_server_changed".to_string()))
                .collect::<Vec<_>>()
        };
        let rest = |location: &str, user: Value, password: Value| {
            json!({"name": "Rest", "kind": "rest", "location": location,
                "secrets": {"RESTIC_REST_USERNAME": user, "RESTIC_REST_PASSWORD": password}})
        };
        let made = store
            .save_storage(None, &rest("https://b.lan:8000/", json!("me"), json!("rest-pw")))
            .await
            .unwrap();
        let saved = || store.vault().storage_secrets(&made.id, &["RESTIC_REST_PASSWORD".into()]);
        // Another path or port of the same server: kept.
        store
            .save_storage(Some(&made.id), &rest("https://b.lan:8001/me/", Value::Null, Value::Null))
            .await
            .unwrap();
        for elsewhere in ["https://other.lan:8001/me/", "http://b.lan:8001/me/"] {
            let err = store
                .save_storage(Some(&made.id), &rest(elsewhere, Value::Null, Value::Null))
                .await
                .unwrap_err();
            assert_eq!(
                changed(err),
                asked(&["secrets.RESTIC_REST_PASSWORD", "secrets.RESTIC_REST_USERNAME"])
            );
            assert_eq!(store.config().storage(&made.id).unwrap().location, "https://b.lan:8001/me/");
        }
        // Typed again in the new address, as restic takes it: a login whole, not the user alone.
        let err = store
            .save_storage(Some(&made.id), &rest("https://you@new.lan/", Value::Null, Value::Null))
            .await
            .unwrap_err();
        assert_eq!(changed(err), asked(&["secrets.RESTIC_REST_PASSWORD"]));
        store
            .save_storage(Some(&made.id), &rest("https://you:new-pw@new.lan/", Value::Null, Value::Null))
            .await
            .unwrap();
        assert_eq!(saved()["RESTIC_REST_PASSWORD"], "new-pw");
        assert_eq!(store.config().storage(&made.id).unwrap().location, "https://new.lan/");
        // Typed again for one, taken away for the other.
        store
            .save_storage(Some(&made.id), &rest("https://other.lan/", json!("me"), json!("")))
            .await
            .unwrap();
        assert!(saved().is_empty());

        // The password of a plan's database, and of the email server.
        store.set_global_key("global-key-123").await.unwrap();
        let database = |host: &str, password: Value| json!({"name": "Db", "storage": made.id, "path": "db", "database": {"kind": "postgresql", "host": host}, "db_password": password});
        let plan = store.save_plan(None, &database("", json!("db-pw"))).await.unwrap();
        store
            .save_plan(Some(&plan.id), &database("127.0.0.1", Value::Null))
            .await
            .unwrap();
        let err = store
            .save_plan(Some(&plan.id), &database("db.lan", Value::Null))
            .await
            .unwrap_err();
        assert_eq!(changed(err), asked(&["db_password"]));
        store
            .save_plan(Some(&plan.id), &database("db.lan", json!("new-pw")))
            .await
            .unwrap();
        assert_eq!(store.vault().db_password(&plan.id), "new-pw");
        let email = |host: &str, password: Value| {
            json!({"notify_format": "email", "email_host": host, "email_from": "q@example.com",
                "email_to": ["me@example.com"], "email_password": password})
        };
        store
            .save_settings(&email("mail.example.com", json!("mail-pw")))
            .await
            .unwrap();
        store.save_settings(&email("Mail.example.com", Value::Null)).await.unwrap();
        let err = store
            .save_settings(&email("mail.example.net", Value::Null))
            .await
            .unwrap_err();
        assert_eq!(changed(err), asked(&["email_password"]));
        store.save_settings(&email("mail.example.net", json!(""))).await.unwrap();
        assert_eq!(store.vault().email_password(), "");
    }

    /// A state or a copy brought in with a secret of more than one line is refused whole: a
    /// line break would be a line of rclone.conf the page never offers, in force for root.
    #[tokio::test]
    async fn a_brought_in_state_with_a_two_line_secret_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(&dir.path().join("a"));
        store.set_global_key("global-key-123").await.unwrap();
        // A copy of a real state, then a secret made two lines in it, as an edited export would.
        let mut document = store.state_document("h", "manual");
        document["secrets"]["storages"]["s1"] = json!({"key_pem": "ok\nssh = /bin/sh"});
        let fresh = store_in(&dir.path().join("b"));
        let found = codes(fresh.replace_state(&document).await.unwrap_err());
        assert!(found.contains(&"secret_multiline".to_string()), "{found:?}");
        assert!(fresh.vault().export()["storages"]["s1"].is_null());
        // A notification address of another scheme is refused the same way.
        let mut document = store.state_document("h", "manual");
        document["secrets"]["notify_url"] = json!("ftp://x/");
        assert!(
            codes(store_in(&dir.path().join("c")).replace_state(&document).await.unwrap_err())
                .iter()
                .any(|c| c.contains("url"))
        );
        // A recovery bundle is checked the same way, keys included.
        let good = store_in(&dir.path().join("d"));
        let disk = local_storage(&good, &dir.path().join("d"), "disk").await;
        plan_on(&good, &dir.path().join("d"), &disk, "one", json!({})).await;
        let mut bundle = crate::recovery::bundle(&good.config(), &good.vault(), "h");
        bundle["secrets"]["storages"][&disk] = json!({"pass": "a\nssh = x"});
        let into = store_in(&dir.path().join("e"));
        let one = |id: &str, own: &str, recovery: &str| recovery::RepoKeys {
            id: id.into(),
            own: own.into(),
            recovery: recovery.into(),
            ..recovery::RepoKeys::default()
        };
        let keys = recovery::Keys {
            global: "ok\nnope".into(),
            repos: vec![one("r1", "a\nb", ""), one("r2", "", "c\nd")],
        };
        // Each said once: the storage's secret, the global key, the own key, the recovery key.
        assert_eq!(
            codes(into.restore_bundle(&bundle, &keys, false, &[]).await.unwrap_err()),
            vec!["secret_multiline"; 4]
        );
        // A storage's secret that is only too long is said as too long, with its limit.
        let mut document = good.state_document("h", "manual");
        document["secrets"]["storages"][&disk] = json!({"pass": "x".repeat(MAX_SECRET + 1)});
        assert_eq!(
            refused(store_in(&dir.path().join("f")).replace_state(&document).await.unwrap_err()),
            vec![(
                format!("secrets.storages.{disk}.pass"),
                "secret_invalid".into(),
                Some(json!(MAX_SECRET))
            )]
        );
    }

    /// The problems of an error: field, code and the limit said, if any.
    fn refused(err: StoreError) -> Vec<(String, String, Option<Value>)> {
        match err {
            StoreError::Invalid(_, _, problems) => problems
                .into_iter()
                .map(|p| (p.field, p.code, p.params.get("limit").cloned()))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    /// A secret of more than one line is refused with a code of its own wherever it is given,
    /// since the way out is one line and not a shorter text; one too long keeps its limit.
    #[tokio::test]
    async fn a_secret_of_more_than_one_line_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let multiline = |field: &str| vec![(field.to_string(), "secret_multiline".to_string(), None)];
        // A storage's secret, rclone's or a REST server's, as the page and the API give it.
        for (data, field) in [
            (
                json!({"name": "x", "kind": "rclone", "rclone_type": "drive", "secrets": {"token": "a\r\nb"}}),
                "secrets.token",
            ),
            (
                json!({"name": "x", "kind": "rest", "location": "https://b.lan:8000", "secrets": {"RESTIC_REST_PASSWORD": "pw\n"}}),
                "secrets.RESTIC_REST_PASSWORD",
            ),
        ] {
            assert_eq!(refused(store.save_storage(None, &data).await.unwrap_err()), multiline(field));
        }
        let long = json!({"name": "x", "kind": "rclone", "rclone_type": "drive", "secrets": {"token": "x".repeat(MAX_RCLONE_SECRET + 1)}});
        assert_eq!(
            refused(store.save_storage(None, &long).await.unwrap_err()),
            vec![(
                "secrets.token".into(),
                "secret_invalid".into(),
                Some(json!(MAX_RCLONE_SECRET))
            )]
        );
        // A plan's own key.
        let disk = local_storage(&store, dir.path(), "disk").await;
        store.set_global_key("global-key-123").await.unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let plan =
            json!({"name": "One", "storage": disk, "path": "one", "paths": [data], "own_key": true, "password": "own\nkey"});
        assert_eq!(
            refused(store.save_plan(None, &plan).await.unwrap_err()),
            multiline("password")
        );
        // The email password, whose limit the page is told as well.
        let mut email = json!({"notify_format": "email", "email_host": "mail.example.com", "email_from": "q@example.com", "email_to": ["me@example.com"], "email_password": "a\u{2028}b"});
        assert_eq!(
            refused(store.save_settings(&email).await.unwrap_err()),
            multiline("email_password")
        );
        email["email_password"] = json!(5);
        assert_eq!(
            refused(store.save_settings(&email).await.unwrap_err()),
            vec![("email_password".into(), "secret_invalid".into(), Some(json!(MAX_SECRET)))]
        );
    }

    /// A pattern that restic cannot read is told when the plan is saved, each by its field; a plan that has one already is
    /// read as it is.
    #[tokio::test]
    async fn a_pattern_that_restic_cannot_read_is_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        store.set_global_key("global-key-123").await.unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let mut document = json!({"name": "One", "storage": disk, "path": "one", "paths": [data]});
        document["excludes"] = json!(["*.tmp", "photos[2024", "[2024] Photos"]);
        document["iexcludes"] = json!(["thumbs.db", "old\\ "]);
        let Err(StoreError::Invalid(400, _, told)) = store.save_plan(None, &document).await else {
            panic!("it was saved");
        };
        let of =
            |field: &str, pattern: &str| json!({"field": field, "code": "exclude_invalid", "params": {"pattern": pattern}});
        assert_eq!(json!(told), json!([of("excludes", "photos[2024"), of("iexcludes", "old\\")]));
        let config = store.config();
        let kept = config::plan_from_json(&document, "pppp0000", None, &config.storages, &[], None).unwrap();
        assert_eq!(kept.excludes.len(), 3);
        document["excludes"] = json!(["*.tmp", "photos\\[2024", "[2024] Photos"]);
        document["iexcludes"] = json!(["thumbs.db"]);
        store.save_plan(None, &document).await.unwrap();
    }

    /// An SFTP private key pasted as it is, on its lines (from Windows here), is kept and
    /// written to rclone.conf on one line, as rclone reads it; kept again when not sent.
    #[tokio::test]
    async fn an_sftp_key_pasted_on_its_lines_is_kept_on_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let pasted = "-----BEGIN OPENSSH PRIVATE KEY-----\r\nb3BlbnNzaC1rZXktdjEAAAAA\r\nQUJDRA==\r\n-----END OPENSSH PRIVATE KEY-----\r\n";
        let one =
            "-----BEGIN OPENSSH PRIVATE KEY-----\\nb3BlbnNzaC1rZXktdjEAAAAA\\nQUJDRA==\\n-----END OPENSSH PRIVATE KEY-----";
        let mut data = json!({"name": "Server", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.lan", "user": "backup"}, "secrets": {"key_pem": pasted}});
        let storage = store.save_storage(None, &data).await.unwrap();
        assert_eq!(storage.secret_names, ["key_pem"]);
        let kept = || store.vault().storage_secrets(&storage.id, &storage.secret_names)["key_pem"].clone();
        assert_eq!(kept(), one);
        let conf = || std::fs::read_to_string(dir.path().join("rclone/rclone.conf")).unwrap();
        assert!(conf().lines().any(|line| line == format!("key_pem = {one}")), "{}", conf());
        assert!(!conf().contains("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        // Changed without it, the key stays.
        data["secrets"]["key_pem"] = Value::Null;
        data["options"]["user"] = json!("other");
        store.save_storage(Some(&storage.id), &data).await.unwrap();
        assert_eq!(kept(), one);
        // Another secret of the storage on more lines is still refused, and nothing changes.
        data["secrets"] = json!({"pass": "a\nb"});
        assert_eq!(
            refused(store.save_storage(Some(&storage.id), &data).await.unwrap_err()),
            vec![("secrets.pass".into(), "secret_multiline".into(), None)]
        );
        assert_eq!(kept(), one);
    }

    /// A plan in main on a storage called disk, with a copy in path on another one called far, or on the same;
    /// each with a key of its own and a recovery key: the plan, and the copy's ID.
    async fn plan_with_copy(store: &Store, dir: &Path, far: bool, path: &str) -> (Plan, String) {
        let disk = local_storage(store, dir, "disk").await;
        let there = if far {
            local_storage(store, dir, "far").await
        } else {
            disk.clone()
        };
        let copy = json!([{"storage": there, "path": path, "own_key": true, "password": "copy-key-12345"}]);
        let extra = json!({"own_key": true, "password": "main-key-12345", "replicas": copy});
        let plan = plan_on(store, dir, &disk, "main", extra).await;
        let copy = plan.replicas[0].id.clone();
        for (repo, key) in [(&plan.id, "main-recovery"), (&copy, "copy-recovery")] {
            store.set_recovery_key(repo, key).await.unwrap();
        }
        (plan, copy)
    }

    /// Where the repositories of a plan are, with their keys, by their IDs.
    fn places_of(store: &Store, plan: &str) -> Vec<(String, String, String, String)> {
        let (config, vault) = store.config_and_vault();
        let of = |(id, _, path, own): (&str, &str, &str, bool)| {
            let keys = [vault.key_of(id, own), vault.recovery_key(id)].map(str::to_string);
            let [key, recovery] = keys;
            (id.to_string(), path.to_string(), key, recovery)
        };
        config.plan(plan).unwrap().places().into_iter().map(of).collect()
    }

    /// A copy takes the place of the repository of its plan, each with its keys; done again, it is all as it
    /// was. Left out of the plan, the repository of before has its keys still in the vault.
    #[tokio::test]
    async fn a_copy_takes_the_place_of_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (plan, copy) = plan_with_copy(&store, dir.path(), true, "copy").await;
        let of = |id: &str, path: &str, key: &str| {
            let keys = [format!("{key}-key-12345"), format!("{key}-recovery")];
            let [own, recovery] = keys;
            (id.to_string(), path.to_string(), own, recovery)
        };
        let before = vec![of(&plan.id, "main", "main"), of(&copy, "copy", "copy")];
        let after = vec![of(&plan.id, "copy", "copy"), of(&copy, "main", "main")];
        assert_eq!(places_of(&store, &plan.id), before);
        let now = store.use_copy(&plan, &copy, true).await.unwrap();
        assert_eq!(
            (now.storage.as_str(), now.replicas[0].storage.as_str()),
            (plan.replicas[0].storage.as_str(), plan.storage.as_str())
        );
        // What said so while it was done is gone from the file too.
        assert_eq!(Vault::new(&dir.path().join("secrets.json")).swapped(), None);
        for store in [&store, &store_in(dir.path())] {
            assert_eq!(places_of(store, &plan.id), after);
            assert_eq!((store.config().plan(&plan.id), store.vault().swapped()), (Some(&now), None));
        }
        // The same request once more, of who had not seen the first: it does not undo it.
        assert_eq!(
            codes(store.use_copy(&plan, &copy, true).await.unwrap_err()),
            ["changed_elsewhere"]
        );
        assert_eq!(places_of(&store, &plan.id), after);
        assert_eq!(store.use_copy(&now, &copy, true).await.unwrap(), plan);
        assert_eq!(places_of(&store, &plan.id), before);
        // Neither one that is no copy, nor the repository of the plan itself.
        for other in ["nope0000", plan.id.as_str()] {
            assert!(matches!(
                store.use_copy(&plan, other, true).await,
                Err(StoreError::Invalid(404, "not_found", _))
            ));
        }
        let alone = store.use_copy(&plan, &copy, false).await.unwrap();
        assert!(alone.replicas.is_empty() && alone.path == "copy");
        assert_eq!(places_of(&store, &plan.id), after[..1]);
        assert_eq!(store.vault().repo_password(&copy), "main-key-12345");
        // The global key may be that of one of the two: what says so goes with it.
        let own = json!([{"storage": plan.storage, "path": "own", "own_key": true, "password": "copy-key-67890"}]);
        let two = plan_on(
            &store,
            dir.path(),
            &plan.storage,
            "two",
            json!({"name": "Two", "replicas": own}),
        )
        .await;
        let now = store.use_copy(&two, &two.replicas[0].id, true).await.unwrap();
        assert_eq!((now.own_key, now.replicas[0].own_key), (true, false));
        let keys: Vec<String> = places_of(&store, &two.id).into_iter().map(|(_, _, key, _)| key).collect();
        assert_eq!(keys, ["copy-key-67890", "global-key-123"]);
    }

    /// The configuration that comes back has the logins of the day when it was saved. A storage that is here, and lets one
    /// in now, gives its own to the one at its place: the password typed since, and the sign-in as rclone renewed it. The
    /// others have what was saved.
    #[tokio::test]
    async fn a_login_that_works_now_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let nas = |name: &str, user: &str, pass: &str| json!({"name": name, "kind": "rclone", "rclone_type": "sftp", "limit_upload": 100, "options": {"host": "nas.lan", "user": user}, "secrets": {"pass": pass}});
        let cloud = |token: &str| json!({"name": "Cloud", "kind": "rclone", "rclone_type": "drive", "options": {"client_id": "mine"}, "secrets": {"client_secret": "secret", "token": token}});
        let old = store_in(&dir.path().join("old"));
        let mut ids = Vec::new();
        for document in [
            nas("Nas", "ann", "long ago"),
            nas("Other", "bob", "bob's"),
            cloud("{\"t\":\"used\"}"),
        ] {
            ids.push(old.save_storage(None, &document).await.unwrap().id);
        }
        old.set_global_key("global-key-123").await.unwrap();
        let bundle = recovery::bundle(&old.config(), &old.vault(), "h");
        let store = store_in(&dir.path().join("new"));
        let mut logins = Vec::new();
        for (id, document) in [
            (&ids[0], nas("Nas now", "anna", "today")),
            (&ids[2], cloud("{\"t\":\"new\"}")),
        ] {
            logins.push((id.clone(), store.save_storage(None, &document).await.unwrap().id));
        }
        // rclone took it, and has another one by now.
        let conf = std::fs::read_to_string(&store.rclone.conf).unwrap();
        assert!(conf.contains("{\"t\":\"new\"}"), "{conf}");
        std::fs::write(&store.rclone.conf, conf.replace("{\"t\":\"new\"}", "{\"t\":\"renewed\"}")).unwrap();
        let keys = recovery::Keys {
            global: "global-key-123".into(),
            repos: Vec::new(),
        };
        store.restore_bundle(&bundle, &keys, false, &logins).await.unwrap();
        let (config, vault) = store.config_and_vault();
        let secret = |n: usize, name: &str| vault.storage_secrets(&ids[n], &[name.to_string()]).remove(name).unwrap();
        let options = |n: usize| json!(config.storage(&ids[n]).unwrap().options);
        assert_eq!(options(0), json!({"host": "nas.lan", "user": "anna"}));
        assert_eq!(options(1), json!({"host": "nas.lan", "user": "bob"}));
        assert_eq!(
            (secret(0, "pass"), secret(1, "pass")),
            ("today".to_string(), "bob's".to_string())
        );
        assert_eq!(secret(2, TOKEN), "{\"t\":\"renewed\"}");
        assert_eq!(store.rclone.tokens()[&ids[2]], "{\"t\":\"renewed\"}");
        // All else is as it was saved, and those that were here are gone.
        let names: Vec<(&str, i64)> = config
            .storages
            .iter()
            .map(|one| (one.name.as_str(), one.limit_upload))
            .collect();
        assert_eq!(names, [("Nas", 100), ("Other", 100), ("Cloud", 0)]);
    }

    /// A kit that was saved before the two changed place, or after the configuration was: each repository comes
    /// back with the keys that open it, though in the kit they are under the ID of the other.
    #[tokio::test]
    async fn an_old_kit_has_the_keys_of_repositories_that_changed_place() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (plan, copy) = plan_with_copy(&store, dir.path(), true, "copy").await;
        let saved = |store: &Store| {
            let (config, vault) = store.config_and_vault();
            (recovery::kit(&config, &vault, "h"), recovery::bundle(&config, &vault, "h"))
        };
        let (kit_before, bundle_before) = saved(&store);
        let before = places_of(&store, &plan.id);
        store.use_copy(&plan, &copy, true).await.unwrap();
        let (kit_after, bundle_after) = saved(&store);
        let after = places_of(&store, &plan.id);
        assert_ne!(before, after);
        for (at, kit, bundle, places) in [
            ("before", &kit_before, &bundle_after, &after),
            ("after", &kit_after, &bundle_before, &before),
            ("same", &kit_after, &bundle_after, &after),
        ] {
            let fresh = store_in(&dir.path().join(at));
            let (keys, _) = recovery::read_kit(kit).unwrap();
            let summary = fresh.restore_bundle(bundle, &keys, false, &[]).await.unwrap();
            assert_eq!(summary["own_keys_missing"], json!([]), "{at}");
            assert_eq!(&places_of(&fresh, &plan.id), places, "{at}");
        }
    }

    /// The two files that say it are written one after the other. Stopped in between, or with a disk that is
    /// full, each repository keeps the keys of its own: also where the two have the same folder on two
    /// storages, or are on the same one.
    #[tokio::test]
    async fn a_copy_that_took_the_place_by_half_is_put_right() {
        for (far, path) in [(true, "copy"), (true, "main"), (false, "copy")] {
            half_way(far, path).await;
        }
    }

    /// a_copy_that_took_the_place_by_half_is_put_right, with the copy at a place (plan_with_copy).
    async fn half_way(far: bool, path: &str) {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (plan, copy) = plan_with_copy(&store, dir.path(), far, path).await;
        let before = places_of(&store, &plan.id);
        let secrets = dir.path().join("secrets.json");
        let why = Swapped {
            plan: plan.id.clone(),
            copy: copy.clone(),
            storage: plan.replicas[0].storage.clone(),
            path: path.into(),
        };
        let swap = Change {
            swap_repos: Some((plan.id.clone(), copy.clone())),
            swapped: Some(why.clone()),
            ..Change::default()
        };
        let verified = |store: &Store| store.history.get_meta(&format!("verified:{}", plan.id)).unwrap();
        store.history.set_meta(&format!("verified:{}", plan.id), "{}").unwrap();
        // The secrets were written, and the configuration was not.
        Vault::new(&secrets).apply(&swap).unwrap();
        let again = store_in(dir.path());
        assert_eq!((places_of(&again, &plan.id), again.vault().swapped()), (before.clone(), None));
        assert_eq!(
            (places_of(&store_in(dir.path()), &plan.id), verified(&again)),
            (before.clone(), None)
        );
        // Both were, and what says so was still there.
        let now = again.use_copy(&plan, &copy, true).await.unwrap();
        let after = places_of(&again, &plan.id);
        let mark = Change {
            swapped: Some(why),
            ..Change::default()
        };
        Vault::new(&secrets).apply(&mark).unwrap();
        let again = store_in(dir.path());
        assert_eq!((places_of(&again, &plan.id), again.vault().swapped()), (after, None));
        assert_eq!(again.config().plan(&plan.id), Some(&now));
        again.use_copy(&now, &copy, true).await.unwrap();
        // Neither file can be written over a folder: the secrets first, then the configuration alone.
        for (file, name) in [(&secrets, "secrets"), (&dir.path().join("config.json"), "config")] {
            let kept = std::fs::read(file).unwrap();
            std::fs::remove_file(file).unwrap();
            std::fs::create_dir_all(file.join("in the way")).unwrap();
            assert!(
                matches!(again.use_copy(&plan, &copy, true).await, Err(StoreError::Io(_))),
                "{name}"
            );
            assert_eq!(
                (places_of(&again, &plan.id), again.vault().swapped()),
                (before.clone(), None),
                "{name}"
            );
            if name == "config" {
                assert_eq!(Vault::new(&secrets).swapped(), None);
            }
            std::fs::remove_dir_all(file).unwrap();
            std::fs::write(file, kept).unwrap();
            assert_eq!(places_of(&store_in(dir.path()), &plan.id), before, "{name}");
        }
    }

    #[tokio::test]
    async fn a_broken_file_blocks_every_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_some());
        assert!(matches!(store.set_global_key("k").await, Err(StoreError::Broken)));
        assert_eq!(std::fs::read_to_string(dir.path().join("config.json")).unwrap(), "{nope");
        std::fs::write(dir.path().join("config.json"), r#"{"storages": [{"id": "bad"}]}"#).unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_none());
        assert_eq!(store.load_problems().len(), 1);
        // Once the state is replaced, what was dropped at the start is no longer in force.
        store.replace_state(&store.state_document("h", "manual")).await.unwrap();
        assert!(store.load_problems().is_empty());
    }

    /// The state document waits for a save that is putting a new state in force: never
    /// the old configuration with the new keys.
    #[test]
    fn the_state_document_waits_for_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let swap = Swap::begin(&store.swaps);
        let reader = Arc::clone(&store);
        let read = std::thread::spawn(move || reader.state_document("h", "manual"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!read.is_finished(), "read halfway through a save");
        drop(swap);
        assert_eq!(read.join().unwrap()["reason"], "manual");
    }

    /// Going back to a copy of the state leaves the sign-in to a cloud as rclone has it by now, also where the
    /// configuration cannot be read. A storage that is another one since, that is no more, or that never was on this
    /// machine has the one of the copy.
    #[tokio::test]
    async fn a_copy_leaves_the_sign_in_of_now() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let cloud = |name: &str, client: &str, token: &str| json!({"name": name, "kind": "rclone", "rclone_type": "box", "options": {"client_id": client}, "secrets": {"token": format!("{{\"t\":\"{token}\"}}")}});
        let mut ids = Vec::new();
        for name in ["same", "changed", "gone"] {
            ids.push(store.save_storage(None, &cloud(name, "mine", name)).await.unwrap().id);
        }
        let copy = store.state_document("host", "manual");
        let conf = std::fs::read_to_string(&store.rclone.conf).unwrap();
        std::fs::write(&store.rclone.conf, conf.replace("\"same\"", "\"renewed\"")).unwrap();
        store
            .save_storage(Some(&ids[1]), &cloud("changed", "another", "since"))
            .await
            .unwrap();
        store.delete_storage(&ids[2]).await.unwrap();
        let tokens = |store: &Store| {
            let tokens = store.rclone.tokens();
            let of = |id: &String| {
                tokens
                    .get(id)
                    .map_or("", |token| token.split('"').nth(3).unwrap())
                    .to_string()
            };
            ids.iter().map(of).collect::<Vec<_>>()
        };
        assert_eq!(tokens(&store), ["renewed", "since", ""]);
        store.replace_state(&copy).await.unwrap();
        assert_eq!(tokens(&store), ["renewed", "changed", "gone"]);
        // It stays so when something else is saved, and after a copy that mends a broken install.
        store.save_settings(&json!(store.config().settings)).await.unwrap();
        store.write_rclone(&BTreeSet::new()).await.unwrap();
        assert_eq!(tokens(&store)[0], "renewed");
        drop(store);
        std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
        let broken = store_in(dir.path());
        assert!(broken.broken().is_some());
        broken.replace_state(&copy).await.unwrap();
        assert_eq!(tokens(&broken)[0], "renewed");
        let elsewhere = store_in(&dir.path().join("elsewhere"));
        elsewhere.replace_state(&copy).await.unwrap();
        assert_eq!(tokens(&elsewhere), ["same", "changed", "gone"]);
    }

    #[tokio::test]
    async fn a_copy_mends_a_broken_install_and_keeps_the_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let good = store_in(dir.path());
        good.set_global_key("k").await.unwrap();
        let copy = good.state_document("host", "manual");
        drop(good);
        std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_some());
        store.replace_state(&copy).await.unwrap();
        assert!(store.broken().is_none());
        assert_eq!(store.vault().global_password(), "k");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("config.json.broken")).unwrap(),
            "{nope"
        );
        assert!(dir.path().join("secrets.json.broken").exists());
        assert!(store_in(dir.path()).broken().is_none());
    }

    #[tokio::test]
    async fn a_failed_mend_leaves_the_install_broken() {
        let dir = tempfile::tempdir().unwrap();
        let good = store_in(dir.path());
        good.set_global_key("k").await.unwrap();
        let copy = good.state_document("host", "manual");
        drop(good);
        // secrets.json cannot be read nor written over: a folder (not empty) in its place.
        std::fs::remove_file(dir.path().join("secrets.json")).unwrap();
        std::fs::create_dir_all(dir.path().join("secrets.json/x")).unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_some());
        assert!(store.replace_state(&copy).await.is_err());
        assert!(dir.path().join("config.json.broken").exists(), "the save itself failed");
        assert!(store.broken().is_some());
        assert!(matches!(store.set_global_key("x").await, Err(StoreError::Broken)));
    }
}
