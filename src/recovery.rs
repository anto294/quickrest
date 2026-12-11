//! The recovery kit: what opens every repository without quickrest's own files.
//!
//! Losing the keys means losing every backup, so the kit holds them all: the global key, the
//! own key of each repository that has one, the recovery key of each repository, and each
//! storage with its secret options (where the repositories are and how to reach them). The
//! page shows it after a re-authentication, for download or print, and asks to confirm it was
//! saved. The vault keeps the fingerprint of the kit confirmed: once a key, a repository or a
//! storage changes, the kit saved is out of date and the page says so.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::vault::Vault;

/// What the kit is, for a program that reads it back.
pub const KIT_FORMAT: &str = "quickrest-recovery-kit";
/// The version of its layout.
pub const KIT_VERSION: u64 = 1;

// ---------------------------
//   kit
// ---------------------------
/// The kit of a configuration and its vault, for host; with its fingerprint, without a date.
pub fn kit(config: &Config, vault: &Vault, host: &str) -> Value {
    let storages: Vec<Value> = config
        .storages
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "kind": s.kind,
                "location": s.location,
                "rclone_type": s.rclone_type,
                "options": s.options,
                "secrets": vault.storage_secrets(&s.id, &s.secret_names),
            })
        })
        .collect();
    let repositories: Vec<Value> = config
        .repos
        .iter()
        .map(|r| {
            let plan = config.plan(&r.plan).map_or("", |p| p.name.as_str());
            json!({
                "id": r.id,
                "plan": plan,
                "name": r.name,
                "storage": r.storage,
                "url": r.url,
                "key": if r.own_key { vault.repo_password(&r.id) } else { "global" },
                "recovery_key": vault.recovery_key(&r.id),
            })
        })
        .collect();
    let mut kit = json!({
        "format": KIT_FORMAT,
        "version": KIT_VERSION,
        "host": host,
        "global_key": vault.global_password(),
        "storages": storages,
        "repositories": repositories,
    });
    kit["fingerprint"] = json!(fingerprint(&kit));
    kit
}

// ---------------------------
//   fingerprint
// ---------------------------
/// The SHA-256 of a kit's content (without its fingerprint and date), in hex.
pub fn fingerprint(kit: &Value) -> String {
    let mut content = kit.clone();
    if let Some(object) = content.as_object_mut() {
        object.remove("fingerprint");
        object.remove("created");
    }
    hex::encode(Sha256::digest(content.to_string().as_bytes()))
}

// ---------------------------
//   state
// ---------------------------
/// For the page: whether the kit saved is the current one ("unsaved", "outdated" or "saved"),
/// and the repositories without a recovery key. Never a secret.
pub fn state(config: &Config, vault: &Vault, host: &str) -> Value {
    let saved = vault.kit_saved();
    let state = if saved.is_empty() {
        "unsaved"
    } else if kit(config, vault, host)["fingerprint"] == saved {
        "saved"
    } else {
        "outdated"
    };
    let missing: Vec<&str> = config
        .repos
        .iter()
        .filter(|r| vault.recovery_key(&r.id).is_empty())
        .map(|r| r.id.as_str())
        .collect();
    json!({"state": state, "missing_recovery_keys": missing})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{local_storage, plan_on, store_in};

    #[tokio::test]
    async fn kit_and_its_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let plan = plan_on(&store, dir.path(), &disk, "main", json!({})).await;
        let own = plan_on(
            &store,
            dir.path(),
            &disk,
            "own",
            json!({"name": "Own", "own_key": true, "password": "own-key-123456"}),
        )
        .await;
        let (config, vault) = (store.config(), store.vault());
        let made = kit(&config, &vault, "h");
        assert_eq!(made["format"], KIT_FORMAT);
        assert_eq!(made["global_key"], "global-key-123");
        assert_eq!(made["storages"][0]["id"], disk);
        let repo = |id: &str| {
            made["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(repo(&plan.id)["key"], "global");
        assert_eq!(repo(&own.id)["key"], "own-key-123456");
        assert_eq!(repo(&own.id)["plan"], "Own");
        assert_eq!(fingerprint(&made), made["fingerprint"]);
        let mut dated = made.clone();
        dated["created"] = json!(1.0);
        assert_eq!(fingerprint(&dated), made["fingerprint"]);
        let now = state(&config, &vault, "h");
        assert_eq!(now["state"], "unsaved");
        assert_eq!(now["missing_recovery_keys"].as_array().unwrap().len(), 2);
        // Saved, then a recovery key is added: out of date.
        store.set_kit_saved(made["fingerprint"].as_str().unwrap()).await.unwrap();
        assert_eq!(state(&store.config(), &store.vault(), "h")["state"], "saved");
        store.set_recovery_key(&plan.id, "recovery-key-1").await.unwrap();
        let after = state(&store.config(), &store.vault(), "h");
        assert_eq!(after["state"], "outdated");
        assert_eq!(after["missing_recovery_keys"], json!([own.id]));
        assert_eq!(
            kit(&store.config(), &store.vault(), "h")["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == plan.id.as_str())
                .unwrap()["recovery_key"],
            "recovery-key-1"
        );
        assert!(matches!(
            store.set_recovery_key("nope0000", "x").await,
            Err(crate::store::StoreError::Invalid(404, "not_found", _))
        ));
    }
}
