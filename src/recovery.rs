//! The recovery kit: what opens every repository without quickrest's own files.
//!
//! Losing the keys means losing every backup, so the kit holds them all: the global key, the
//! own key of each repository that has one, the recovery key of each repository, and each
//! storage with its secret options (where the repositories are and how to reach them). The
//! page shows it after a re-authentication, for download or print, and asks to confirm it was
//! saved. The vault keeps the fingerprint of the kit confirmed: once a key, a repository or a
//! storage changes, the kit saved is out of date and the page says so.
//!
//! The configuration bundle is what a new install needs to bring every plan back: config.json,
//! the secret options of the storages, the notification and health check addresses. After each
//! backup it is saved, when it changed, as a snapshot (tag CONFIG_TAG) in each repository opened
//! with the global key, so restic encrypts it with that key. It never holds a key: not the
//! global one (the repository is opened with it), not the own keys nor the recovery keys (they
//! would let whoever has the global key into the repositories that do not use it). Those come
//! from the recovery kit.
//!
//! The bundle is sealed again before it is saved (AES-256-GCM, its key derived from the global
//! key with scrypt): its snapshot can be browsed and downloaded in the page like any other, and
//! the storages' secrets in it must not reach the page that way.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::random;

use crate::config::Config;
use crate::vault::Vault;

/// What the kit is, for a program that reads it back.
pub const KIT_FORMAT: &str = "quickrest-recovery-kit";
/// The version of its layout.
pub const KIT_VERSION: u64 = 1;
/// What a configuration bundle is.
pub const BUNDLE_FORMAT: &str = "quickrest-config";
/// The version of its layout.
pub const BUNDLE_VERSION: u64 = 1;
/// The file name of the bundle inside its snapshot.
pub const BUNDLE_FILE: &str = "quickrest-config.json";
/// What a sealed bundle is.
pub const SEALED_FORMAT: &str = "quickrest-config-sealed";
/// scrypt's cost (log2 of N) for the key of a sealed document; r 8, p 1 (32 MiB).
const SEAL_LOG_N: u8 = 15;
/// The highest cost accepted of a document to open (128 MiB): the cost is in the document,
/// which may come from a storage someone else writes to, and each step up doubles the
/// memory the core takes to try its key. Room for raising SEAL_LOG_N, not for a gigabyte.
const SEAL_LOG_N_MAX: u8 = 17;
/// The bytes of a sealed document's salt.
const SALT_LEN: usize = 16;

// ---------------------------
//   Seal
// ---------------------------
/// A kind of sealed document: its format outside, the data bound to it, the format inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seal {
    /// The format of the sealed document.
    pub format: &'static str,
    /// The additional data bound to it: a document of one kind never opens as another.
    pub aad: &'static [u8],
    /// The format of the document inside.
    pub inner: &'static str,
    /// The version of both.
    pub version: u64,
}

/// The configuration bundle saved in the repositories, sealed with the global key.
pub const CONFIG_SEAL: Seal = Seal {
    format: SEALED_FORMAT,
    aad: b"quickrest-config-sealed/1",
    inner: BUNDLE_FORMAT,
    version: BUNDLE_VERSION,
};

// ---------------------------
//   SealError
// ---------------------------
/// Why a sealed bundle cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// Not a sealed bundle of a known version.
    Format,
    /// The key is not the one it was sealed with (or the data changed).
    WrongKey,
}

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
//   bundle
// ---------------------------
/// The configuration bundle of a configuration and its vault (no key at all), with its fingerprint.
pub fn bundle(config: &Config, vault: &Vault, host: &str) -> Value {
    let storages: serde_json::Map<String, Value> = config
        .storages
        .iter()
        .map(|s| (s.id.clone(), json!(vault.storage_secrets(&s.id, &s.secret_names))))
        .collect();
    let healthchecks: serde_json::Map<String, Value> = config
        .plans
        .iter()
        .filter(|p| !vault.healthcheck_url(&p.id).is_empty())
        .map(|p| (p.id.clone(), json!(vault.healthcheck_url(&p.id))))
        .collect();
    let mut bundle = json!({
        "format": BUNDLE_FORMAT,
        "version": BUNDLE_VERSION,
        "host": host,
        "config": config.to_json(),
        "secrets": {
            "storages": storages,
            "notify_url": vault.notify_url(),
            "email_password": vault.email_password(),
            "healthchecks": healthchecks,
        },
    });
    // Only when some plan has one: the bundles of installs without databases stay as they were.
    let db_passwords: serde_json::Map<String, Value> = config
        .plans
        .iter()
        .filter(|p| !vault.db_password(&p.id).is_empty())
        .map(|p| (p.id.clone(), json!(vault.db_password(&p.id))))
        .collect();
    if !db_passwords.is_empty() {
        bundle["secrets"]["db_passwords"] = Value::Object(db_passwords);
    }
    bundle["fingerprint"] = json!(fingerprint(&bundle));
    bundle
}

// ---------------------------
//   seal_key
// ---------------------------
/// The AES-256 key of a sealed document: scrypt of the secret with salt. Blocking (~100 ms).
fn seal_key(secret: &str, salt: &[u8], log_n: u8) -> Result<LessSafeKey, SealError> {
    let params = scrypt::Params::new(log_n, 8, 1).map_err(|_| SealError::Format)?;
    let mut key = [0u8; 32];
    scrypt::scrypt(secret.as_bytes(), salt, &params, &mut key).map_err(|_| SealError::Format)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key).map_err(|_| SealError::Format)?;
    Ok(LessSafeKey::new(unbound))
}

// ---------------------------
//   seal
// ---------------------------
/// A bundle sealed with the global key: a new salt and nonce each time. Blocking.
pub fn seal(bundle: &Value, global_key: &str) -> Value {
    seal_as(&CONFIG_SEAL, bundle, global_key)
}

// ---------------------------
//   seal_as
// ---------------------------
/// A document sealed as kind with secret: a new salt and nonce each time. Blocking.
pub fn seal_as(kind: &Seal, document: &Value, secret: &str) -> Value {
    let salt = random::bytes(SALT_LEN);
    let nonce_bytes = random::bytes(NONCE_LEN);
    let mut data = document.to_string().into_bytes();
    let sealed = seal_key(secret, &salt, SEAL_LOG_N).and_then(|key| {
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).map_err(|_| SealError::Format)?;
        key.seal_in_place_append_tag(nonce, Aad::from(kind.aad), &mut data)
            .map_err(|_| SealError::Format)
    });
    // The parameters are fixed and valid: sealing cannot fail.
    assert!(sealed.is_ok(), "sealing with fixed parameters");
    json!({
        "format": kind.format,
        "version": kind.version,
        "kdf": {"name": "scrypt", "log_n": SEAL_LOG_N, "r": 8, "p": 1, "salt": hex::encode(&salt)},
        "nonce": hex::encode(&nonce_bytes),
        "data": STANDARD.encode(&data),
    })
}

// ---------------------------
//   unseal
// ---------------------------
/// The bundle inside a sealed one (the bytes of its file), opened with the global key. Blocking.
pub fn unseal(raw: &[u8], global_key: &str) -> Result<Value, SealError> {
    unseal_as(&CONFIG_SEAL, raw, global_key)
}

// ---------------------------
//   unseal_as
// ---------------------------
/// The document inside a sealed one of kind (the bytes of its file), opened with secret. Blocking.
pub fn unseal_as(kind: &Seal, raw: &[u8], secret: &str) -> Result<Value, SealError> {
    /// A text field, else Format.
    fn text(field: &Value) -> Result<&str, SealError> {
        field.as_str().ok_or(SealError::Format)
    }
    let sealed: Value = serde_json::from_slice(raw).map_err(|_| SealError::Format)?;
    if sealed["format"] != kind.format || sealed["version"] != kind.version || sealed["kdf"]["name"] != "scrypt" {
        return Err(SealError::Format);
    }
    let log_n = sealed["kdf"]["log_n"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .filter(|n| (10..=SEAL_LOG_N_MAX).contains(n))
        .ok_or(SealError::Format)?;
    let salt = hex::decode(text(&sealed["kdf"]["salt"])?).map_err(|_| SealError::Format)?;
    let nonce_bytes = hex::decode(text(&sealed["nonce"])?).map_err(|_| SealError::Format)?;
    let mut data = STANDARD.decode(text(&sealed["data"])?).map_err(|_| SealError::Format)?;
    let key = seal_key(secret, &salt, log_n)?;
    let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).map_err(|_| SealError::Format)?;
    let plain = key
        .open_in_place(nonce, Aad::from(kind.aad), &mut data)
        .map_err(|_| SealError::WrongKey)?;
    let document: Value = serde_json::from_slice(plain).map_err(|_| SealError::Format)?;
    if document["format"] != kind.inner || document["version"] != kind.version {
        return Err(SealError::Format);
    }
    Ok(document)
}

// ---------------------------
//   fingerprint
// ---------------------------
/// The SHA-256 of a kit's or bundle's content, in hex: without its fingerprint and date, nor the name of
/// the machine, which opens nothing and is another one at each update of a container.
pub fn fingerprint(kit: &Value) -> String {
    hashed(kit, &["fingerprint", "created", "host"])
}

/// The SHA-256 of a document without some of its fields, in hex.
fn hashed(document: &Value, without: &[&str]) -> String {
    let mut content = document.clone();
    if let Some(object) = content.as_object_mut() {
        for field in without {
            object.remove(*field);
        }
    }
    hex::encode(Sha256::digest(content.to_string().as_bytes()))
}

// ---------------------------
//   opens
// ---------------------------
/// The meta key, before the ID of a repository, of what its recovery key was seen to open (opens).
pub const OPENS: &str = "recovery_opens:";

/// What is kept of a recovery key that was seen to open the repository at a place: the SHA-256 of both, in
/// hex. Another place has another repository, which it does not open.
pub fn opens(url: &str, key: &str) -> String {
    hashed(&json!({"url": url, "recovery_key": key}), &[])
}

// ---------------------------
//   is_of
// ---------------------------
/// Whether a fingerprint is that of a kit: also as it was made up to version 0.3.12, with the name of the
/// machine, so that a kit saved then is not asked for again.
pub fn is_of(given: &str, kit: &Value) -> bool {
    kit["fingerprint"] == given || hashed(kit, &["fingerprint", "created"]) == given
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
    } else if is_of(saved, &kit(config, vault, host)) {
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
    async fn bundles_hold_no_key_and_are_sealed() {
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
        store.set_recovery_key(&plan.id, "recovery-key-1").await.unwrap();
        let made = bundle(&store.config(), &store.vault(), "h");
        let text = made.to_string();
        for secret in ["global-key-123", "own-key-123456", "recovery-key-1"] {
            assert!(!text.contains(secret), "{secret} in the bundle");
        }
        assert_eq!(made["config"]["plans"].as_array().unwrap().len(), 2);
        assert_eq!(made["config"]["plans"][1]["id"], own.id);
        assert_eq!(fingerprint(&made), made["fingerprint"]);
        // Sealed: nothing readable; opened only with the key.
        let sealed = seal(&made, "global-key-123");
        assert!(!sealed.to_string().contains(plan.id.as_str()));
        let raw = sealed.to_string().into_bytes();
        assert_eq!(unseal(&raw, "global-key-123").unwrap(), made);
        assert_eq!(unseal(&raw, "another-key-12"), Err(SealError::WrongKey));
        assert_ne!(seal(&made, "global-key-123")["nonce"], sealed["nonce"]);
        let mut changed = sealed.clone();
        for cost in [30, SEAL_LOG_N_MAX + 1, 9] {
            changed["kdf"]["log_n"] = json!(cost);
            assert_eq!(unseal(changed.to_string().as_bytes(), "k"), Err(SealError::Format));
        }
        let mut changed = sealed.clone();
        changed["format"] = json!("other");
        assert_eq!(unseal(changed.to_string().as_bytes(), "k"), Err(SealError::Format));
        let mut changed = sealed.clone();
        changed["nonce"] = json!("zz");
        assert_eq!(unseal(changed.to_string().as_bytes(), "k"), Err(SealError::Format));
        assert_eq!(unseal(b"not json", "k"), Err(SealError::Format));
        // A sealed document that is not a bundle inside.
        let other = seal(&json!({"format": "x"}), "k");
        assert_eq!(unseal(other.to_string().as_bytes(), "k"), Err(SealError::Format));
    }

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
        for repo in [&plan.id, &own.id] {
            store.set_recovery_key(repo, "").await.unwrap();
        }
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
        // On a machine of another name it is the same kit; and so is one saved by a version that counted
        // the name, while that is the same.
        assert_eq!(state(&store.config(), &store.vault(), "3f2a9c81d0be")["state"], "saved");
        let whole = kit(&store.config(), &store.vault(), "h");
        let older = hashed(&whole, &["fingerprint", "created"]);
        assert!(older != whole["fingerprint"] && is_of(&older, &whole));
        assert!(!is_of(&older, &kit(&store.config(), &store.vault(), "other")) && !is_of("", &whole));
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
