//! Change encryption keys without ever leaving a repository that cannot be opened.
//!
//! The key a repository is opened with is kept in the vault: the global key, or the
//! repository's own (Repo.own_key). Changing a key in the vault alone would lock quickrest
//! out of every repository made with the old one, so a change here changes the key inside
//! each repository first (restic key passwd, an operation of the engine), and the vault
//! after, repository by repository:
//!
//! - the global key: every repository that uses it gets the new key. One that cannot be
//!   changed now (unreachable, never initialized) keeps the old key as its own key, and the
//!   report names it: it still opens, and its key can be moved to the global one later.
//! - a repository's key: its own new key, or the global one.
//!
//! Without a global key yet, setting one changes no repository.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::{MAX_SECRET, check_secret};
use crate::engine::{Engine, KEY, SubmitError};
use crate::history::SUCCESS;
use crate::random;
use crate::store::StoreError;

/// A key made by quickrest: 32 random characters of a URL-safe alphabet (192 bits).
pub const GENERATED_LENGTH: usize = 32;
/// The shortest key accepted from the page.
pub const MIN_KEY_LENGTH: usize = 12;
/// The phrase to type to change a global key that is already set (every repository on it changes).
pub const CHANGE_PHRASE: &str = "CHANGE THE GLOBAL KEY";

// ---------------------------
//   KeyChangeError
// ---------------------------
/// A key change that could not start, or whose result could not be saved.
#[derive(Debug)]
pub enum KeyChangeError {
    /// error.<code> of the page.
    Code(&'static str),
    /// The vault could not be saved.
    Store(StoreError),
}

// ---------------------------
//   KeyChangeError From
// ---------------------------
impl From<StoreError> for KeyChangeError {
    /// A save that failed.
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

// ---------------------------
//   new_key
// ---------------------------
/// The new key: the one given, checked, or a generated one for "" or None.
pub fn new_key(given: Option<&str>) -> Result<String, KeyChangeError> {
    match given {
        None | Some("") => Ok(random::token(GENERATED_LENGTH)),
        Some(key) if check_secret(key) && (MIN_KEY_LENGTH..=MAX_SECRET).contains(&key.chars().count()) => Ok(key.to_string()),
        Some(_) => Err(KeyChangeError::Code("key_too_short")),
    }
}

// ---------------------------
//   rotate
// ---------------------------
/// Run the key change of one repository and wait for it: whether it worked, and the error code.
async fn rotate(engine: &Arc<Engine>, repo_id: &str, new: &str) -> (bool, String) {
    match engine.submit(KEY, repo_id, None, "manual", json!({"new": new})).await {
        Ok(op) => {
            op.finished().await;
            (op.status() == SUCCESS, op.error_code().unwrap_or_default())
        }
        Err(SubmitError::Duplicate(_)) => (false, "busy".to_string()),
        Err(SubmitError::ShuttingDown) => (false, "shutting_down".to_string()),
        Err(SubmitError::Held) => (false, "state_changing".to_string()),
        Err(SubmitError::Storage(_)) => (false, "internal_error".to_string()),
    }
}

// ---------------------------
//   change_global
// ---------------------------
/// Set a new global key and move every repository that uses it; the report of what happened.
pub async fn change_global(engine: &Arc<Engine>, given: Option<&str>) -> Result<Value, KeyChangeError> {
    let store = &engine.store;
    if store.broken().is_some() {
        return Err(KeyChangeError::Code("config_broken"));
    }
    let new = new_key(given)?;
    let old = store.vault().global_password().to_string();
    let mut report = Vec::new();
    let mut moved = Vec::new();
    if !old.is_empty() {
        let repos: Vec<String> = store
            .config()
            .repos
            .iter()
            .filter(|r| !r.own_key)
            .map(|r| r.id.clone())
            .collect();
        for repo_id in repos {
            let (ok, code) = rotate(engine, &repo_id, &new).await;
            // Meanwhile each repository opens with the key it has now: the new one as its own
            // once changed, the old one as its own when it could not be. At every moment the
            // vault holds the key of every repository, even if quickrest stops halfway.
            store.set_repo_key(&repo_id, true, Some(if ok { &new } else { &old })).await?;
            if ok {
                moved.push(repo_id.clone());
            }
            report.push(json!({"repo": repo_id, "ok": ok, "code": code}));
        }
    }
    store.set_global_key(&new).await?;
    for repo_id in moved {
        store.set_repo_key(&repo_id, false, None).await?;
    }
    Ok(json!({"repos": report, "generated": given.is_none_or(str::is_empty)}))
}

// ---------------------------
//   change_repo
// ---------------------------
/// Give a repository a new key of its own, or the global key; the vault changes only once the repository did.
pub async fn change_repo(
    engine: &Arc<Engine>,
    repo_id: &str,
    use_global: bool,
    given: Option<&str>,
) -> Result<Value, KeyChangeError> {
    let store = &engine.store;
    if store.broken().is_some() {
        return Err(KeyChangeError::Code("config_broken"));
    }
    let repo = store
        .config()
        .repo(repo_id)
        .cloned()
        .ok_or(KeyChangeError::Code("not_found"))?;
    let new = if use_global {
        let global = store.vault().global_password().to_string();
        if global.is_empty() {
            return Err(KeyChangeError::Code("global_key_unset"));
        }
        if !repo.own_key {
            return Ok(json!({"repos": [{"repo": repo_id, "ok": true, "code": ""}], "generated": false}));
        }
        global
    } else {
        new_key(given)?
    };
    let (ok, code) = rotate(engine, repo_id, &new).await;
    if ok {
        store
            .set_repo_key(repo_id, !use_global, (!use_global).then_some(new.as_str()))
            .await?;
    }
    Ok(
        json!({"repos": [{"repo": repo_id, "ok": ok, "code": code}], "generated": !use_global && given.is_none_or(str::is_empty)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procs::LogBuffer;
    use crate::restic::tests::fake_restic;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use tokio_util::sync::CancellationToken;

    /// An engine with two local repositories, a and b, made with the global key "global-key-123".
    async fn setup(dir: &std::path::Path) -> (Arc<Engine>, String, String) {
        let store = Arc::new(store_in(dir));
        store.set_global_key("global-key-123").await.unwrap();
        let (restic, _) = fake_restic(dir);
        let engine = Engine::new(
            Arc::clone(&store),
            Arc::new(restic),
            LogBuffer::new(100, false),
            "h",
            dir.join("tmp"),
            false,
        );
        let mut ids = Vec::new();
        let disk = local_storage(&store, dir, "disk").await;
        for name in ["a", "b"] {
            let plan = plan_on(&store, dir, &disk, name, json!({})).await;
            let repo = store.config().repo(&plan.id).unwrap().clone();
            let target = store.target(&repo, None).unwrap();
            engine
                .restic
                .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
                .await
                .unwrap();
            ids.push(repo.id);
        }
        (engine, ids[0].clone(), ids[1].clone())
    }

    /// Whether quickrest still opens a repository with the key the vault holds.
    async fn opens(engine: &Arc<Engine>, id: &str) -> bool {
        let repo = engine.store.config().repo(id).cloned().unwrap();
        let target = engine.store.target(&repo, None).unwrap();
        engine
            .restic
            .json(&target, &["snapshots"], &CancellationToken::new())
            .await
            .is_ok()
    }

    #[test]
    fn keys_given_or_generated() {
        assert_eq!(new_key(None).unwrap().len(), GENERATED_LENGTH);
        assert_eq!(new_key(Some("")).unwrap().len(), GENERATED_LENGTH);
        assert_eq!(new_key(Some("long-enough-key")).unwrap(), "long-enough-key");
        assert!(matches!(new_key(Some("short")), Err(KeyChangeError::Code("key_too_short"))));
        assert!(matches!(
            new_key(Some("long-enough\u{202e}key")),
            Err(KeyChangeError::Code("key_too_short"))
        ));
    }

    #[tokio::test]
    async fn global_key_moves_every_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, a, b) = setup(dir.path()).await;
        // b cannot be reached now: it keeps the old key as its own.
        std::fs::rename(dir.path().join("repos/disk/b"), dir.path().join("repos/disk/b-away")).unwrap();
        let report = change_global(&engine, Some("second-global-1")).await.unwrap();
        assert_eq!(report["repos"][0], json!({"repo": a, "ok": true, "code": ""}));
        assert_eq!(report["repos"][1]["ok"], false);
        assert_eq!(report["generated"], false);
        assert_eq!(engine.store.vault().global_password(), "second-global-1");
        let config = engine.store.config();
        assert!(!config.repo(&a).unwrap().own_key);
        assert!(config.repo(&b).unwrap().own_key);
        assert_eq!(engine.store.vault().repo_password(&b), "global-key-123");
        std::fs::rename(dir.path().join("repos/disk/b-away"), dir.path().join("repos/disk/b")).unwrap();
        assert!(opens(&engine, &a).await);
        assert!(opens(&engine, &b).await);
        // b moves back to the global key.
        let report = change_repo(&engine, &b, true, None).await.unwrap();
        assert_eq!(report["repos"][0]["ok"], true);
        assert!(!engine.store.config().repo(&b).unwrap().own_key);
        assert!(opens(&engine, &b).await);
        // Already on the global key: nothing to do.
        assert_eq!(change_repo(&engine, &b, true, None).await.unwrap()["repos"][0]["ok"], true);
    }

    #[tokio::test]
    async fn a_repository_gets_its_own_key() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, a, b) = setup(dir.path()).await;
        let report = change_repo(&engine, &a, false, None).await.unwrap();
        assert_eq!(report["generated"], true);
        assert!(engine.store.config().repo(&a).unwrap().own_key);
        assert_eq!(engine.store.vault().repo_password(&a).len(), GENERATED_LENGTH);
        assert!(opens(&engine, &a).await);
        assert!(opens(&engine, &b).await);
        // A repository with its own key is left alone by a global change.
        let report = change_global(&engine, None).await.unwrap();
        assert_eq!(report["repos"].as_array().unwrap().len(), 1);
        assert_eq!(report["generated"], true);
        assert!(opens(&engine, &a).await);
        assert!(opens(&engine, &b).await);
        // A failed change keeps the vault as it was.
        std::fs::rename(dir.path().join("repos/disk/a"), dir.path().join("repos/disk/a-away")).unwrap();
        let before = engine.store.vault().repo_password(&a).to_string();
        let report = change_repo(&engine, &a, false, Some("another-key-123")).await.unwrap();
        assert_eq!(report["repos"][0]["ok"], false);
        assert_eq!(engine.store.vault().repo_password(&a), before);
        assert!(matches!(
            change_repo(&engine, "zzzz9999", false, None).await,
            Err(KeyChangeError::Code("not_found"))
        ));
    }

    #[tokio::test]
    async fn first_global_key_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let (restic, _) = fake_restic(dir.path());
        let engine = Engine::new(
            Arc::clone(&store),
            Arc::new(restic),
            LogBuffer::new(100, false),
            "h",
            dir.path().join("tmp"),
            false,
        );
        let disk = local_storage(&store, dir.path(), "disk").await;
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let repo = store
            .save_plan(
                None,
                &json!({"name": "own", "storage": disk, "path": "own", "paths": [data], "own_key": true, "password": "repo-own-key-1"}),
            )
            .await
            .unwrap();
        assert!(matches!(
            change_repo(&engine, &repo.id, true, None).await,
            Err(KeyChangeError::Code("global_key_unset"))
        ));
        let report = change_global(&engine, Some("first-global-1")).await.unwrap();
        assert_eq!(report["repos"], json!([]));
        assert_eq!(store.vault().global_password(), "first-global-1");
        let err: KeyChangeError = StoreError::Broken.into();
        assert!(matches!(err, KeyChangeError::Store(StoreError::Broken)));
    }
}
