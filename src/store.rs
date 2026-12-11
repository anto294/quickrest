//! The configuration as the core keeps it: config.json, the vault and rclone.conf, changed one at a time.
//!
//! Every change goes through config.rs's checks with the roots of the environment and the
//! hooks present now, then the vault is written (secrets first: a configuration naming a
//! repository without its key would fail at the next run), then config.json, then
//! rclone.conf when a remote changed. A config.json that cannot be read is never written
//! over, like the vault.
//!
//! Tested ("collaudato"): each repository and remote shows whether it was tested with what it
//! is now. A test (or any operation that reached it) records an outcome with a fingerprint of
//! the configuration and secrets it used (a SHA-256, kept in history.db's meta); a later
//! change gives another fingerprint, so the item is untested again until the next test.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{
    self, Config, MAX_RCLONE_SECRET, MAX_SECRET, Plan, Problem, RCLONE_TYPES, Remote, Repo, Roots, Settings, backend_options,
    check_rclone_secret, check_secret, check_web_url,
};
use crate::history::{self, History};
use crate::paths;
use crate::rclone::{Rclone, RcloneError, TOKEN};
use crate::restic::Target;
use crate::storage;
use crate::vault::{Change, RemoteChange, RepoChange, Vault, VaultError};

/// Tested with what it is now, and it worked.
pub const TESTED_OK: &str = "ok";
/// Tested with what it is now, and it failed.
pub const TESTED_FAILED: &str = "failed";
/// Never tested, or changed since.
pub const UNTESTED: &str = "untested";
/// A config.json larger than this is broken.
const MAX_FILE: u64 = 16 * 1024 * 1024;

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
/// A repository uses the global key, and none is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyMissing;

// ---------------------------
//   State
// ---------------------------
/// The configuration and the vault, changed together.
struct State {
    /// The configuration.
    config: Arc<Config>,
    /// The secrets.
    vault: Vault,
}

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
    /// Why config.json cannot be read, when it cannot.
    error: Option<String>,
    /// What was dropped from config.json when it was read.
    pub load_problems: Vec<Problem>,
}

// ---------------------------
//   Store impl
// ---------------------------
impl Store {
    /// Read config.json and the vault.
    pub fn new(
        path: &Path,
        vault: Vault,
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
        Self {
            path: path.to_path_buf(),
            roots,
            hooks_dir,
            history,
            rclone,
            state: RwLock::new(State {
                config: Arc::new(config),
                vault,
            }),
            save_lock: tokio::sync::Mutex::new(()),
            error,
            load_problems,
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

    /// A copy of the vault in force.
    pub fn vault(&self) -> Vault {
        self.read().vault.clone()
    }

    /// Why nothing can be saved, or None.
    pub fn broken(&self) -> Option<String> {
        self.error.clone().or_else(|| self.read().vault.error.clone())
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
            return Err(KeyMissing);
        }
        Ok(Target {
            url: repo.url.clone(),
            password: password.to_string(),
            env: vault.repo_env(&repo.id, &repo.env_names),
            options: backend_options(&repo.url),
            limit_upload: repo.limit_upload,
            limit_download: repo.limit_download,
        })
    }

    /// A hash of what a repository or remote is now, with its secrets; "" when it does not exist.
    pub fn fingerprint(&self, kind: &str, id: &str) -> String {
        let state = self.read();
        fingerprint_of(&state.config, &state.vault, kind, id)
    }

    /// Record the outcome of a test of a repository or remote, with the fingerprint it was made with (blocking).
    pub fn record_test(&self, kind: &str, id: &str, ok: bool, code: &str, fingerprint: Option<String>) {
        let print = fingerprint.unwrap_or_else(|| self.fingerprint(kind, id));
        if !print.is_empty() {
            let value = json!({"fingerprint": print, "ok": ok, "at": history::now(), "code": code});
            let _ = self.history.set_meta(&format!("tested:{kind}:{id}"), &value.to_string());
        }
    }

    /// The test state of a repository or remote: ok, failed or untested, with when and why (blocking).
    pub fn tested(&self, kind: &str, id: &str) -> Value {
        let raw = self.history.get_meta(&format!("tested:{kind}:{id}")).ok().flatten();
        let value: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null);
        if value.get("fingerprint").and_then(Value::as_str) != Some(self.fingerprint(kind, id).as_str()) {
            return json!({"state": UNTESTED});
        }
        let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        json!({"state": if ok { TESTED_OK } else { TESTED_FAILED }, "at": value.get("at"), "code": value.get("code").and_then(Value::as_str).unwrap_or_default()})
    }

    /// The configuration for the page: no secret, only whether each is set; problems and test state of each item (blocking).
    pub fn public(&self) -> Value {
        let config = self.config();
        let vault = self.vault();
        let hooks = self.hooks();
        let remote_names: Vec<String> = config.remotes.iter().map(|r| r.name.clone()).collect();
        let plans: Vec<Value> = config
            .plans
            .iter()
            .map(|plan| {
                let mut data = serde_json::to_value(plan).unwrap_or_default();
                let problems = config::plan_from_json(&data, &plan.id, Some(&self.roots), &config.repos, Some(&hooks))
                    .err()
                    .unwrap_or_default();
                data["problems"] = json!(problems);
                data["healthcheck_set"] = json!(!vault.healthcheck_url(&plan.id).is_empty());
                data
            })
            .collect();
        let repos: Vec<Value> = config
            .repos
            .iter()
            .map(|repo| {
                let mut data = serde_json::to_value(repo).unwrap_or_default();
                let problems = config::repo_from_json(&data, &repo.id, Some(&self.roots), Some(&remote_names))
                    .err()
                    .unwrap_or_default();
                data["problems"] = json!(problems);
                if let (Some(object), Some(status)) =
                    (data.as_object_mut(), vault.repo_status(&repo.id, &repo.env_names).as_object())
                {
                    object.extend(status.clone());
                }
                data["tested"] = self.tested("repo", &repo.id);
                data
            })
            .collect();
        let remotes: Vec<Value> = config
            .remotes
            .iter()
            .map(|remote| {
                let mut data = serde_json::to_value(remote).unwrap_or_default();
                data["secret_set"] = json!(
                    vault
                        .remote_secrets(&remote.id, &remote.secret_names)
                        .keys()
                        .collect::<Vec<_>>()
                );
                data["tested"] = self.tested("remote", &remote.id);
                data
            })
            .collect();
        let mut settings = serde_json::to_value(&config.settings).unwrap_or_default();
        settings["notify_set"] = json!(!vault.notify_url().is_empty());
        settings["global_key_set"] = json!(!vault.global_password().is_empty());
        let types: BTreeMap<&str, Value> = RCLONE_TYPES
            .iter()
            .map(|(name, plain, secret)| (*name, json!({"options": plain, "secrets": secret})))
            .collect();
        json!({"settings": settings, "repos": repos, "plans": plans, "remotes": remotes, "hooks": hooks, "rclone_types": types})
    }

    /// Write the vault, then config.json, then (when remotes changed) rclone.conf; then the new state is in force.
    async fn save(&self, config: Config, change: Change, remotes_changed: Option<BTreeSet<String>>) -> Result<(), StoreError> {
        if self.broken().is_some() {
            return Err(StoreError::Broken);
        }
        let mut vault = self.vault();
        if !change.is_empty() {
            vault = tokio::task::spawn_blocking(move || vault.apply(&change).map(|()| vault))
                .await
                .map_err(|err| StoreError::Io(io::Error::other(err)))??;
        }
        let text = serde_json::to_vec_pretty(&config.to_json()).unwrap_or_default();
        let path = self.path.clone();
        // The vault is written: it is in force even if config.json cannot be (its keys are still right).
        self.write().vault = vault;
        tokio::task::spawn_blocking(move || storage::write_atomic(&path, &text))
            .await
            .map_err(|err| StoreError::Io(io::Error::other(err)))?
            .map_err(StoreError::Io)?;
        self.write().config = Arc::new(config);
        if let Some(changed) = remotes_changed {
            self.write_rclone(&changed).await.map_err(StoreError::Rclone)?;
        }
        Ok(())
    }

    /// Write rclone.conf from the remotes now (also at start).
    pub async fn write_rclone(&self, changed_tokens: &BTreeSet<String>) -> Result<(), RcloneError> {
        let config = self.config();
        let vault = self.vault();
        let secrets = config
            .remotes
            .iter()
            .map(|r| (r.id.clone(), vault.remote_secrets(&r.id, &r.secret_names)))
            .collect();
        self.rclone.write(&config.remotes, &secrets, changed_tokens).await
    }

    /// Check a repository (new when id is None) and its secrets, without saving: it and its vault change.
    ///
    /// The caller checks that restic reaches it (with Vault::preview), then calls commit_repo. A
    /// repository's key source (own_key) is chosen when it is added: later, only a key change
    /// (keys.rs) moves it, since the key inside the repository must change with it.
    pub fn check_repo(&self, id: Option<&str>, data: &Value) -> Result<(Repo, Change), StoreError> {
        let config = self.config();
        let vault = self.vault();
        let old = match id {
            Some(id) => Some(config.repo(id).ok_or_else(StoreError::not_found)?.clone()),
            None => None,
        };
        let new_id = id.map_or_else(|| Self::free_id(&config), str::to_string);
        let remote_names: Vec<String> = config.remotes.iter().map(|r| r.name.clone()).collect();
        let (repo, mut problems) = match config::repo_from_json(data, &new_id, Some(&self.roots), Some(&remote_names)) {
            Ok(repo) => (Some(repo), Vec::new()),
            Err(problems) => (None, problems),
        };
        if let (Some(repo), Some(old)) = (&repo, &old) {
            if repo.own_key != old.own_key {
                problems.push(Problem::new("own_key", "key_change_needed", Value::Null));
            }
        }
        let (change, found) = repo_secrets(data, repo.as_ref(), &vault, old.is_none());
        problems.extend(found);
        if repo.as_ref().is_some_and(|r| !r.own_key) && vault.global_password().is_empty() {
            problems.push(Problem::new("own_key", "global_key_unset", Value::Null));
        }
        match repo {
            Some(repo) if problems.is_empty() => {
                let mut vault_change = Change::default();
                vault_change.repos.insert(repo.id.clone(), change);
                Ok((repo, vault_change))
            }
            _ => Err(StoreError::problems(problems)),
        }
    }

    /// Save a repository checked by check_repo.
    pub async fn commit_repo(&self, repo: Repo, change: Change) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut config = (*self.config()).clone();
        match config.repos.iter_mut().find(|r| r.id == repo.id) {
            Some(slot) => *slot = repo,
            None => config.repos.push(repo),
        }
        self.save(config, change, None).await
    }

    /// Forget a repository (its data stays where it is); refused while a plan backs up to it.
    pub async fn delete_repo(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        if config.repo(id).is_none() {
            return Err(StoreError::not_found());
        }
        if config.plans.iter().any(|p| p.repo == id) {
            return Err(StoreError::Invalid(409, "repo_in_use", Vec::new()));
        }
        let change = Change {
            drop_repos: vec![id.to_string()],
            ..Change::default()
        };
        self.save(config.without_repo(id), change, None).await
    }

    /// After the key inside a repository was changed (keys.rs): its key source, and its own key (None drops it).
    pub async fn set_repo_key(&self, id: &str, own_key: bool, password: Option<&str>) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let mut config = (*self.config()).clone();
        let repo = config
            .repos
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(StoreError::not_found)?;
        repo.own_key = own_key;
        let mut change = Change::default();
        change.repos.insert(
            id.to_string(),
            RepoChange {
                password: Some(password.unwrap_or_default().to_string()),
                ..RepoChange::default()
            },
        );
        self.save(config, change, None).await
    }

    /// Set the global key (keys.rs rotated the repositories that use it first).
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

    /// Check and save an rclone remote (new when id is None), and write rclone.conf.
    pub async fn save_remote(&self, id: Option<&str>, data: &Value) -> Result<Remote, StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        let vault = self.vault();
        let old = match id {
            Some(id) => Some(config.remote(id).ok_or_else(StoreError::not_found)?.clone()),
            None => None,
        };
        let others: Vec<Remote> = config.remotes.iter().filter(|r| Some(r.id.as_str()) != id).cloned().collect();
        let new_id = id.map_or_else(|| Self::free_id(&config), str::to_string);
        let mut raw = data.clone();
        let mut problems = Vec::new();
        let mut values: BTreeMap<String, Option<String>> = BTreeMap::new();
        match data.get("secrets") {
            None | Some(Value::Null) => {}
            Some(Value::Object(sent)) => {
                for (name, value) in sent {
                    match value {
                        Value::Null => {
                            values.insert(name.clone(), None);
                        }
                        Value::String(text) if check_rclone_secret(text) => {
                            values.insert(name.clone(), Some(text.clone()));
                        }
                        _ => problems.push(Problem::new(
                            &format!("secrets.{}", crate::text::clip(name, 64)),
                            "secret_invalid",
                            json!({"limit": MAX_RCLONE_SECRET}),
                        )),
                    }
                }
            }
            Some(_) => problems.push(Problem::new("secrets", "invalid_document", Value::Null)),
        }
        let names: Vec<String> = values.keys().cloned().collect();
        let saved = id.map(|id| vault.remote_secrets(id, &names)).unwrap_or_default();
        // The secret options set: those sent with a value, and those saved and not cleared.
        let set: Vec<String> = values
            .iter()
            .filter(|(name, value)| {
                value.as_deref().is_some_and(|v| !v.is_empty()) || (value.is_none() && saved.contains_key(*name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if let Some(object) = raw.as_object_mut() {
            object.insert("secret_names".into(), json!(set));
        }
        let remote = match config::remote_from_json(&raw, &new_id, &others) {
            Ok(remote) => Some(remote),
            Err(found) => {
                problems.extend(found);
                None
            }
        };
        if let (Some(remote), Some(old)) = (&remote, &old) {
            if old.name != remote.name
                && config
                    .repos
                    .iter()
                    .any(|r| config::rclone_remote_of(&r.url) == Some(old.name.as_str()))
            {
                problems.push(Problem::new("name", "remote_in_use", Value::Null));
            }
        }
        let remote = match remote {
            Some(remote) if problems.is_empty() => remote,
            _ => return Err(StoreError::problems(problems)),
        };
        let mut next = (*config).clone();
        match next.remotes.iter_mut().find(|r| r.id == remote.id) {
            Some(slot) => *slot = remote.clone(),
            None => next.remotes.push(remote.clone()),
        }
        let kept: BTreeMap<String, Option<String>> = values
            .iter()
            .filter(|(name, value)| remote.secret_names.contains(name) || value.as_deref() == Some(""))
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        let token_changed = values.get(TOKEN).and_then(Option::as_deref).is_some_and(|v| !v.is_empty());
        let mut change = Change::default();
        change.remotes.insert(
            remote.id.clone(),
            RemoteChange {
                values: kept,
                keep: Some(remote.secret_names.clone()),
            },
        );
        let changed = if token_changed {
            [remote.id.clone()].into_iter().collect()
        } else {
            BTreeSet::new()
        };
        self.save(next, change, Some(changed)).await?;
        Ok(remote)
    }

    /// Remove an rclone remote; refused while a repository uses it.
    pub async fn delete_remote(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        let remote = config.remote(id).ok_or_else(StoreError::not_found)?;
        if config
            .repos
            .iter()
            .any(|r| config::rclone_remote_of(&r.url) == Some(remote.name.as_str()))
        {
            return Err(StoreError::Invalid(409, "remote_in_use", Vec::new()));
        }
        let mut next = (*config).clone();
        next.remotes.retain(|r| r.id != id);
        self.save(
            next,
            Change {
                drop_remotes: vec![id.to_string()],
                ..Change::default()
            },
            Some(BTreeSet::new()),
        )
        .await
    }

    /// Check and save a plan (new when id is None).
    pub async fn save_plan(&self, id: Option<&str>, data: &Value) -> Result<Plan, StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        if id.is_some_and(|id| config.plan(id).is_none()) {
            return Err(StoreError::not_found());
        }
        let new_id = id.map_or_else(|| Self::free_id(&config), str::to_string);
        let hooks = self.hooks();
        let (plan, mut problems) = match config::plan_from_json(data, &new_id, Some(&self.roots), &config.repos, Some(&hooks))
        {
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
        let plan = match plan {
            Some(plan) if problems.is_empty() => plan,
            _ => return Err(StoreError::problems(problems)),
        };
        let mut next = (*config).clone();
        match next.plans.iter_mut().find(|p| p.id == plan.id) {
            Some(slot) => *slot = plan.clone(),
            None => next.plans.push(plan.clone()),
        }
        let mut change = Change::default();
        if health.is_some() {
            change.plans.insert(plan.id.clone(), health);
        }
        self.save(next, change, None).await?;
        Ok(plan)
    }

    /// Remove a plan; its snapshots stay in the repository.
    pub async fn delete_plan(&self, id: &str) -> Result<(), StoreError> {
        let _guard = self.save_lock.lock().await;
        let config = self.config();
        if config.plan(id).is_none() {
            return Err(StoreError::not_found());
        }
        let mut next = (*config).clone();
        next.plans.retain(|p| p.id != id);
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
        let settings = match settings {
            Some(settings) if problems.is_empty() => settings,
            _ => return Err(StoreError::problems(problems)),
        };
        let mut next = (*self.config()).clone();
        next.settings = settings.clone();
        self.save(
            next,
            Change {
                notify_url: url,
                ..Change::default()
            },
            None,
        )
        .await?;
        Ok(settings)
    }

    /// A new ID that no repository, plan or remote has.
    fn free_id(config: &Config) -> String {
        loop {
            let candidate = config::new_id();
            let taken = config.repos.iter().any(|r| r.id == candidate)
                || config.plans.iter().any(|p| p.id == candidate)
                || config.remotes.iter().any(|r| r.id == candidate);
            if !taken {
                return candidate;
            }
        }
    }
}

// ---------------------------
//   fingerprint_of
// ---------------------------
/// A hash of what a repository or remote is in config, with its secrets in vault; "" when it does not exist.
pub fn fingerprint_of(config: &Config, vault: &Vault, kind: &str, id: &str) -> String {
    let data = match kind {
        "repo" => {
            let Some(repo) = config.repo(id) else { return String::new() };
            let mut parts = vec![
                json!(repo),
                json!(vault.key_of(&repo.id, repo.own_key)),
                json!(vault.repo_env(&repo.id, &repo.env_names)),
            ];
            // An rclone repository depends on its remote too.
            if let Some(remote) = config.remote_of_url(&repo.url) {
                parts.push(json!(fingerprint_of(config, vault, "remote", &remote.id)));
            }
            Value::Array(parts)
        }
        "remote" => {
            let Some(remote) = config.remote(id) else {
                return String::new();
            };
            json!([remote, vault.remote_secrets(&remote.id, &remote.secret_names)])
        }
        _ => return String::new(),
    };
    hex::encode(Sha256::digest(data.to_string().as_bytes()))
}

// ---------------------------
//   repo_secrets
// ---------------------------
/// The vault change of a repository's document: own key and env values (null keeps the saved one).
fn repo_secrets(data: &Value, repo: Option<&Repo>, vault: &Vault, new: bool) -> (RepoChange, Vec<Problem>) {
    let mut problems = Vec::new();
    let mut password = None;
    if repo.is_some_and(|r| r.own_key) {
        match data.get("password") {
            None | Some(Value::Null) => {
                if new {
                    problems.push(Problem::new("password", "required", Value::Null));
                }
            }
            Some(Value::String(text)) if !text.is_empty() && check_secret(text) => {
                // An existing repository's key changes only through keys.rs.
                if new {
                    password = Some(text.clone());
                }
            }
            Some(_) => problems.push(Problem::new("password", "secret_invalid", json!({"limit": MAX_SECRET}))),
        }
    }
    let names: Vec<String> = repo.map(|r| r.env_names.clone()).unwrap_or_default();
    let mut values: BTreeMap<String, Option<String>> = BTreeMap::new();
    match data.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(env)) => {
            for (name, value) in env {
                if !names.contains(name) {
                    continue;
                }
                match value {
                    Value::Null => {
                        values.insert(name.clone(), None);
                    }
                    Value::String(text) if check_secret(text) => {
                        values.insert(name.clone(), Some(text.clone()));
                    }
                    _ => problems.push(Problem::new(
                        &format!("env.{name}"),
                        "secret_invalid",
                        json!({"limit": MAX_SECRET}),
                    )),
                }
            }
        }
        Some(_) => problems.push(Problem::new("env", "invalid_document", Value::Null)),
    }
    if let Some(repo) = repo {
        let saved = if new {
            BTreeMap::new()
        } else {
            vault.repo_env(&repo.id, &names)
        };
        for name in &names {
            // Missing or null keeps the saved value; "" removes it.
            let given = values.get(name).cloned().flatten();
            let present = given.as_deref().is_some_and(|v| !v.is_empty()) || (given.is_none() && saved.contains_key(name));
            if !present {
                problems.push(Problem::new(&format!("env.{name}"), "required", Value::Null));
            }
        }
    }
    (
        RepoChange {
            password,
            env: values,
            keep_env: Some(names),
        },
        problems,
    )
}

#[cfg(test)]
pub mod tests {
    //! Tests, and a store in a temporary folder for the tests of other modules.
    use super::*;
    use crate::rclone::tests::fake_rclone;

    /// A store in folder, with roots data/, restore/, repos/ (made) and the fake rclone.
    pub fn store_in(folder: &Path) -> Store {
        for name in ["data", "restore", "repos", "hooks"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        let root = |name: &str| vec![folder.join(name).to_string_lossy().into_owned()];
        let roots = Roots {
            backup: root("data"),
            restore: root("restore"),
            repo: root("repos"),
        };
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

    /// The codes of an error of problems.
    fn codes(err: StoreError) -> Vec<String> {
        match err {
            StoreError::Invalid(_, code, problems) if problems.is_empty() => vec![code.to_string()],
            StoreError::Invalid(_, _, problems) => problems.into_iter().map(|p| p.code).collect(),
            other => vec![format!("{other:?}")],
        }
    }

    #[tokio::test]
    async fn repositories_need_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let url = dir.path().join("repos/one").to_string_lossy().into_owned();
        let err = store.check_repo(None, &json!({"name": "One", "url": url})).unwrap_err();
        assert_eq!(codes(err), vec!["global_key_unset"]);
        let err = store
            .check_repo(None, &json!({"name": "One", "url": url, "own_key": true}))
            .unwrap_err();
        assert_eq!(codes(err), vec!["required"]);
        store.set_global_key("global-key-123").await.unwrap();
        let (repo, change) = store.check_repo(None, &json!({"name": "One", "url": url, "env_names": ["AWS_ACCESS_KEY_ID"], "env": {"AWS_ACCESS_KEY_ID": "AKIA1234"}})).unwrap();
        store.commit_repo(repo.clone(), change).await.unwrap();
        let target = store.target(&repo, None).unwrap();
        assert_eq!(target.password, "global-key-123");
        assert_eq!(target.env["AWS_ACCESS_KEY_ID"], "AKIA1234");
        let err = store.check_repo(Some(&repo.id), &json!({"name": "One", "url": url, "own_key": true, "password": "x".repeat(20), "env_names": ["AWS_ACCESS_KEY_ID"]})).unwrap_err();
        assert_eq!(codes(err), vec!["key_change_needed"]);
        let (same, change) = store.check_repo(Some(&repo.id), &json!({"name": "Renamed", "url": url, "env_names": ["AWS_ACCESS_KEY_ID"], "env": {"AWS_ACCESS_KEY_ID": null}})).unwrap();
        store.commit_repo(same, change).await.unwrap();
        assert_eq!(
            store.vault().repo_env(&repo.id, &["AWS_ACCESS_KEY_ID".to_string()]).len(),
            1,
            "null keeps the value"
        );
        let err = store
            .check_repo(
                Some(&repo.id),
                &json!({"name": "One", "url": url, "env_names": ["AWS_ACCESS_KEY_ID"], "env": {"AWS_ACCESS_KEY_ID": ""}}),
            )
            .unwrap_err();
        assert_eq!(codes(err), vec!["required"]);
        assert_eq!(
            codes(store.check_repo(Some("zzzz9999"), &json!({})).unwrap_err()),
            vec!["not_found"]
        );
        assert_eq!(
            codes(
                store
                    .check_repo(
                        None,
                        &json!({"name": "x", "url": url, "env": 1, "own_key": true, "password": 5})
                    )
                    .unwrap_err()
            ),
            vec!["secret_invalid", "invalid_document"]
        );
        let reread = store_in(dir.path());
        assert_eq!(reread.config().repos[0].name, "Renamed");
        store.set_repo_key(&repo.id, true, Some("own-key-xyz")).await.unwrap();
        assert_eq!(store.target(&store.config().repos[0], None).unwrap().password, "own-key-xyz");
        assert_eq!(
            codes(store.set_repo_key("zzzz9999", true, None).await.unwrap_err()),
            vec!["not_found"]
        );
        assert_eq!(store.fingerprint("repo", &repo.id).len(), 64);
        assert_eq!(store.fingerprint("repo", "none"), "");
        assert_eq!(store.fingerprint("other", "x"), "");
    }

    #[tokio::test]
    async fn tested_states_follow_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        let url = dir.path().join("repos/one").to_string_lossy().into_owned();
        let (repo, change) = store.check_repo(None, &json!({"name": "One", "url": url})).unwrap();
        store.commit_repo(repo.clone(), change).await.unwrap();
        assert_eq!(store.tested("repo", &repo.id)["state"], UNTESTED);
        store.record_test("repo", &repo.id, true, "", None);
        assert_eq!(store.tested("repo", &repo.id)["state"], TESTED_OK);
        store.set_global_key("another-key-456").await.unwrap();
        assert_eq!(
            store.tested("repo", &repo.id)["state"],
            UNTESTED,
            "a new key makes it untested"
        );
        store.record_test("repo", &repo.id, false, "repo_missing", None);
        assert_eq!(store.tested("repo", &repo.id)["code"], "repo_missing");
        let public = store.public();
        assert_eq!(public["repos"][0]["tested"]["state"], TESTED_FAILED);
        assert_eq!(public["settings"]["global_key_set"], true);
        assert!(
            public["rclone_types"]["s3"]["secrets"]
                .as_array()
                .unwrap()
                .contains(&json!("secret_access_key"))
        );
    }

    #[tokio::test]
    async fn remotes_plans_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        let remote = store
            .save_remote(
                None,
                &json!({"name": "gdrive", "type": "drive", "secrets": {"token": "{\"t\":1}", "client_secret": ""}}),
            )
            .await
            .unwrap();
        assert_eq!(remote.secret_names, vec!["token"]);
        assert!(std::fs::read_to_string(&store.rclone.conf).unwrap().contains("[gdrive]"));
        let same = store
            .save_remote(
                Some(&remote.id),
                &json!({"name": "gdrive", "type": "drive", "secrets": {"token": null}}),
            )
            .await
            .unwrap();
        assert_eq!(same.secret_names, vec!["token"], "null keeps a saved secret");
        assert_eq!(
            codes(
                store
                    .save_remote(None, &json!({"name": "x", "type": "drive", "secrets": {"token": "a\nb"}}))
                    .await
                    .unwrap_err()
            ),
            vec!["secret_invalid"]
        );
        assert_eq!(
            codes(
                store
                    .save_remote(None, &json!({"name": "x", "type": "drive", "secrets": 1}))
                    .await
                    .unwrap_err()
            ),
            vec!["invalid_document"]
        );
        let (repo, change) = store
            .check_repo(None, &json!({"name": "Cloud", "url": "rclone:gdrive:backups"}))
            .unwrap();
        store.commit_repo(repo.clone(), change).await.unwrap();
        assert_eq!(
            codes(
                store
                    .save_remote(Some(&remote.id), &json!({"name": "other", "type": "drive"}))
                    .await
                    .unwrap_err()
            ),
            vec!["remote_in_use"]
        );
        assert_eq!(
            codes(store.delete_remote(&remote.id).await.unwrap_err()),
            vec!["remote_in_use"]
        );
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let plan = store
            .save_plan(
                None,
                &json!({"name": "All", "repo": repo.id, "paths": [data], "healthcheck_url": "https://hc.example/1"}),
            )
            .await
            .unwrap();
        assert_eq!(store.vault().healthcheck_url(&plan.id), "https://hc.example/1");
        assert_eq!(
            codes(
                store
                    .save_plan(
                        None,
                        &json!({"name": "x", "repo": repo.id, "paths": [data], "healthcheck_url": "http://localhost/"})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["notify_address_forbidden"]
        );
        assert_eq!(
            codes(
                store
                    .save_plan(
                        None,
                        &json!({"name": "x", "repo": repo.id, "paths": [data], "healthcheck_url": 3})
                    )
                    .await
                    .unwrap_err()
            ),
            vec!["url_invalid"]
        );
        assert_eq!(
            codes(store.save_plan(Some("zzzz9999"), &json!({})).await.unwrap_err()),
            vec!["not_found"]
        );
        assert_eq!(codes(store.delete_repo(&repo.id).await.unwrap_err()), vec!["repo_in_use"]);
        store.delete_plan(&plan.id).await.unwrap();
        assert_eq!(codes(store.delete_plan(&plan.id).await.unwrap_err()), vec!["not_found"]);
        store.delete_repo(&repo.id).await.unwrap();
        assert_eq!(codes(store.delete_repo(&repo.id).await.unwrap_err()), vec!["not_found"]);
        store.delete_remote(&remote.id).await.unwrap();
        assert_eq!(codes(store.delete_remote(&remote.id).await.unwrap_err()), vec!["not_found"]);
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
    }

    #[tokio::test]
    async fn a_broken_file_blocks_every_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_some());
        assert!(matches!(store.set_global_key("k").await, Err(StoreError::Broken)));
        assert_eq!(std::fs::read_to_string(dir.path().join("config.json")).unwrap(), "{nope");
        std::fs::write(dir.path().join("config.json"), r#"{"repos": [{"id": "bad"}]}"#).unwrap();
        let store = store_in(dir.path());
        assert!(store.broken().is_none());
        assert_eq!(store.load_problems.len(), 1);
    }
}
