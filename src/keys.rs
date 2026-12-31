//! Change encryption keys without ever leaving a repository that cannot be opened.
//!
//! The key a repository is opened with is kept in the vault: the global key, or the
//! repository's own (Repo.own_key). Changing a key in the vault alone would lock quickrest
//! out of every repository made with the old one, so a change here goes repository by
//! repository, each in an operation of the engine (Engine::key) that adds the new key inside
//! it, saves it in the vault, and only then removes the old one:
//!
//! - the global key: every repository that uses it gets the new key, as its own until all are
//!   done, then the new key is the global one and they use it. One that cannot be changed now
//!   (unreachable, busy, never initialized) keeps the old key as its own, and the report names
//!   it: it still opens, and its key can be moved to the global one later.
//! - a repository's key: its own new key, or the global one.
//!
//! Without a global key yet, setting one changes no repository. One change of keys goes on at
//! a time, and none while the state is replaced (Engine::change_keys).

use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::{MAX_SECRET, check_secret};
use crate::consts::SOURCE_QUICKREST;
use crate::engine::{Engine, KEY, SubmitError};
use crate::history::{SUCCESS, WARNING};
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
//   begin
// ---------------------------
/// Start a change of keys: refused while another one is under way, or while the state is replaced.
fn begin(engine: &Engine) -> Result<tokio::sync::OwnedMutexGuard<()>, KeyChangeError> {
    engine
        .change_keys()
        .ok_or_else(|| KeyChangeError::Code(if engine.is_held() { "state_changing" } else { "key_changing" }))
}

// ---------------------------
//   rotate
// ---------------------------
/// Run the key change of one repository and wait for it: whether the new key is in force there
/// (and in the vault, as its own with own, else as the global one), and the code of what went wrong.
/// global: its own only until every repository on the global key has it.
async fn rotate(engine: &Arc<Engine>, repo_id: &str, new: &str, (own, global): (bool, bool)) -> (bool, String) {
    match engine
        .submit(
            KEY,
            repo_id,
            None,
            "manual",
            json!({"new": new, "own": own, "global": global}),
        )
        .await
    {
        Ok(op) => {
            op.finished().await;
            // A warning: the new key is in force, the old one could not be removed.
            (
                [SUCCESS, WARNING].contains(&op.status().as_str()),
                op.error_code().unwrap_or_default(),
            )
        }
        Err(SubmitError::Duplicate(_)) => (false, "already_queued".to_string()),
        Err(SubmitError::ShuttingDown) => (false, "shutting_down".to_string()),
        Err(SubmitError::Held) => (false, "state_changing".to_string()),
        Err(SubmitError::Storage(_)) => (false, "internal_error".to_string()),
    }
}

// ---------------------------
//   change_global
// ---------------------------
/// Set a new global key and move every repository that uses it; the report of what happened:
/// repos (each with whether it has the new key), generated, and then key, to show it once.
pub async fn change_global(engine: &Arc<Engine>, given: Option<&str>) -> Result<Value, KeyChangeError> {
    let store = &engine.store;
    if store.broken().is_some() {
        return Err(KeyChangeError::Code("config_broken"));
    }
    let new = new_key(given)?;
    let _changing = begin(engine)?;
    let old = store.vault().global_password().to_string();
    let mut report = Vec::new();
    if old.is_empty() {
        store.set_global_key(&new).await?;
    } else {
        let repos: Vec<String> = store
            .config()
            .repos
            .iter()
            .filter(|r| !r.own_key)
            .map(|r| r.id.clone())
            .collect();
        let mut moved = Vec::new();
        for repo_id in repos {
            // At every moment the vault holds the key of every repository, even if quickrest
            // stops halfway: the new one as its own once changed, else still the global one.
            let (ok, code) = rotate(engine, &repo_id, &new, (true, true)).await;
            if ok {
                moved.push(repo_id.clone());
            }
            report.push(json!({"repo": repo_id, "ok": ok, "code": code}));
        }
        // Those that keep the old key, some perhaps of a plan saved while the others were changed.
        for repo_id in store.finish_global_key(&new, &old, &moved).await? {
            if !report.iter().any(|r| r["repo"] == repo_id.as_str()) {
                report.push(json!({"repo": repo_id, "ok": false, "code": "key_changing"}));
            }
        }
    }
    let kept = report.iter().filter(|r| r["ok"] == false).count();
    engine.logs.add(
        SOURCE_QUICKREST,
        &format!(
            "The global key was set: {} repositories moved to it, {kept} keep the old one as their own",
            report.len() - kept
        ),
    );
    let generated = given.is_none_or(str::is_empty);
    let mut report = json!({"repos": report, "generated": generated});
    if generated {
        report["key"] = json!(new);
    }
    Ok(report)
}

// ---------------------------
//   change_repo
// ---------------------------
/// Give a repository a new key of its own, or the global key; the report, as change_global's. One whose
/// own key is not here takes the one that opens it.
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
    let (config, vault) = store.config_and_vault();
    let Some(repo) = config.repo(repo_id) else {
        return Err(KeyChangeError::Code("not_found"));
    };
    // Its own key is not here (it was brought back without it): the one given is that one, and not a new
    // one, whatever it looks like.
    let own = if use_global {
        None
    } else if repo.own_key && vault.key_of(repo_id, true).is_empty() {
        let given = given.filter(|key| !key.is_empty() && check_secret(key));
        Some(given.ok_or(KeyChangeError::Code("own_key_missing"))?.to_string())
    } else {
        Some(new_key(given)?)
    };
    let _changing = begin(engine)?;
    let new = match &own {
        Some(new) => new.clone(),
        None => store.vault().global_password().to_string(),
    };
    if new.is_empty() {
        return Err(KeyChangeError::Code("global_key_unset"));
    }
    // The key it has already is tried too: one that opens it no longer is put back in it.
    let (ok, code) = rotate(engine, repo_id, &new, (own.is_some(), false)).await;
    let generated = own.is_some() && given.is_none_or(str::is_empty);
    let mut report = json!({"repos": [{"repo": repo_id, "ok": ok, "code": code}], "generated": generated});
    // A key that was not set opens nothing: it is not shown as if it did.
    if generated && ok {
        report["key"] = json!(new);
    }
    Ok(report)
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

    /// While the global key changes: no other change of keys nor a replacement of the state
    /// starts, and a plan saved meanwhile, made with the old key, keeps it as its own.
    #[tokio::test]
    async fn a_plan_saved_during_a_global_change_opens_too() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, a, b) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        std::fs::write(dir.path().join("key-slow"), "0.5").unwrap();
        let changing = Arc::clone(&engine);
        let change = tokio::spawn(async move { change_global(&changing, Some("second-global-1")).await });
        while engine.active_count() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        for refused in [
            change_global(&engine, Some("third-global-12")).await,
            change_repo(&engine, &b, false, None).await,
        ] {
            assert!(matches!(refused, Err(KeyChangeError::Code("key_changing"))), "{refused:?}");
        }
        assert!(engine.hold().await.is_none(), "keys are being changed");
        let disk = store.config().storages[0].id.clone();
        let late = plan_on(&store, dir.path(), &disk, "late", json!({"name": "Late"})).await;
        let target = store.target(store.config().repo(&late.id).unwrap(), None).unwrap();
        let made = engine
            .restic
            .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(made.exit_code, 0);
        let report = change.await.unwrap().unwrap();
        let told = |id: &str| {
            report["repos"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["repo"] == id)
                .cloned()
                .unwrap()
        };
        assert_eq!((told(&a)["ok"].clone(), told(&b)["ok"].clone()), (json!(true), json!(true)));
        assert_eq!(told(&late.id), json!({"repo": late.id, "ok": false, "code": "key_changing"}));
        assert_eq!(store.vault().global_password(), "second-global-1");
        assert_eq!(store.vault().repo_password(&late.id), "global-key-123");
        for id in [&a, &b, &late.id] {
            assert!(opens(&engine, id).await, "{id}");
        }
        // Moved: on the global key, with none of their own left in the vault.
        assert!(!store.config().repo(&a).unwrap().own_key);
        assert_eq!(store.vault().repo_password(&a), "");
        // While the state is replaced no key changes.
        let hold = engine.hold().await.unwrap();
        let refused = change_global(&engine, Some("third-global-12")).await;
        assert!(matches!(refused, Err(KeyChangeError::Code("state_changing"))), "{refused:?}");
        drop(hold);
        assert_eq!(store.vault().global_password(), "second-global-1");
    }

    /// The configuration saved in a repository is sealed with the key that opens it: a change of the
    /// global key saves it again at once, though it did not change, as it is once all have the key;
    /// so does a repository that goes to the global key. The next backup finds it as it should be.
    #[tokio::test]
    async fn the_saved_configuration_follows_the_key() {
        use crate::config::CONFIG_TAG;
        use crate::engine::BACKUP;
        use crate::recovery;
        let dir = tempfile::tempdir().unwrap();
        let (engine, a, _) = setup(dir.path()).await;
        let saved = async |key: &str| {
            let target = engine.store.target(engine.store.config().repo(&a).unwrap(), None).unwrap();
            let tag = format!("--tag={CONFIG_TAG}");
            let cancel = CancellationToken::new();
            let found = engine.restic.json(&target, &["snapshots", &tag], &cancel).await.unwrap();
            let found = found.as_array().unwrap();
            let Some(last) = found.last() else { return (0, None) };
            let id = last["id"].as_str().unwrap();
            let args = ["dump".to_string(), id.into(), format!("/{}", recovery::BUNDLE_FILE)];
            let dumped = engine
                .restic
                .run(&target, &args, None, None, None, true, &cancel)
                .await
                .unwrap();
            (
                found.len(),
                recovery::unseal(&dumped.stdout, key)
                    .ok()
                    .map(|bundle| bundle["config"].clone()),
            )
        };
        let backup = async || {
            let op = engine.submit(BACKUP, &a, Some(&a), "manual", json!({})).await.unwrap();
            op.finished().await;
            assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        };
        let now = || Some(engine.store.config().to_json());
        backup().await;
        backup().await;
        assert_eq!(saved("global-key-123").await, (1, now()), "saved once");
        change_global(&engine, Some("second-global-1")).await.unwrap();
        assert_eq!(saved("global-key-123").await, (2, None), "no more with the key of before");
        assert_eq!(saved("second-global-1").await, (2, now()), "and as it is with the new one");
        backup().await;
        assert_eq!(saved("second-global-1").await.0, 2, "which the next backup finds there");
        // With a key of its own it is not saved there, and it is again once the global one opens it.
        change_repo(&engine, &a, false, Some("a-key-of-its-own")).await.unwrap();
        backup().await;
        assert_eq!(saved("a-key-of-its-own").await, (2, None));
        change_repo(&engine, &a, true, None).await.unwrap();
        assert_eq!(saved("second-global-1").await, (3, now()));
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
