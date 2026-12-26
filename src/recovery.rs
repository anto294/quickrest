//! The recovery kit: what opens every repository without quickrest's own files.
//!
//! Losing the keys means losing every backup, so the kit holds them all: the global key, the
//! own key of each repository that has one, the recovery key of each repository, and each
//! storage with its secret options (where the repositories are and how to reach them). The
//! page shows it after a re-authentication, for download or print, and asks to confirm it was
//! saved. The vault keeps the fingerprint of the kit confirmed: once a key, a repository or a
//! storage changes, the kit saved is out of date and the page says so. With its file a new
//! install finds the configuration by itself (read_kit).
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

use std::collections::BTreeMap;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{Config, Repo, Storage, check_repo_path};
use crate::random;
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
    // Only when some storage trusts one: without it a new install could not reach that storage.
    let certificates: serde_json::Map<String, Value> = config
        .storages
        .iter()
        .filter(|s| !s.ca_cert.is_empty())
        .map(|s| (s.id.clone(), json!(s.ca_cert)))
        .collect();
    if !certificates.is_empty() {
        kit["certificates"] = Value::Object(certificates);
    }
    kit["fingerprint"] = json!(fingerprint(&kit));
    kit
}

// ---------------------------
//   RepoKeys
// ---------------------------
/// The keys of a repository, as a kit has them or as somebody typed them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoKeys {
    /// Its ID.
    pub id: String,
    /// Its address, "" when it is not known.
    pub url: String,
    /// Its own key, "" for one that the global key opens.
    pub own: String,
    /// Its recovery key, "" for none.
    pub recovery: String,
}

// ---------------------------
//   Keys
// ---------------------------
/// The keys a configuration comes back with: its bundle holds none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keys {
    /// The global one, which opens the bundle.
    pub global: String,
    /// Those of the repositories.
    pub repos: Vec<RepoKeys>,
}

impl Keys {
    /// Those of a repository of the configuration: the ones for its address, else for its ID. A copy may have
    /// taken the place of the repository of its plan after the kit was saved, or before the configuration
    /// was: the two have each other's ID then, and a key opens what is at an address.
    pub fn of(&self, repo: &Repo) -> Option<&RepoKeys> {
        let there = self.repos.iter().find(|one| !one.url.is_empty() && one.url == repo.url);
        there.or_else(|| self.repos.iter().find(|one| one.id == repo.id))
    }
}

// ---------------------------
//   KitStorage
// ---------------------------
/// A storage of a kit whose repositories may hold the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KitStorage {
    /// The ID it had, which the addresses of its repositories name when it is one of rclone's.
    pub id: String,
    /// As the page sends one to save, with its secrets and the certificates it trusts.
    pub document: Value,
    /// The addresses of its repositories that the global key opens: no other holds it.
    pub urls: Vec<String>,
}

impl KitStorage {
    /// The folders of its repositories in it: storage is what it is here, under another ID (Storage::repo_url,
    /// the other way round).
    pub fn folders(&self, storage: &Storage) -> Vec<String> {
        let there = Storage {
            id: self.id.clone(),
            ..storage.clone()
        };
        let inside = there.repo_url("");
        let folders = self.urls.iter().filter_map(|url| url.strip_prefix(&inside));
        folders.filter_map(|path| check_repo_path(path).ok()).collect()
    }
}

// ---------------------------
//   read_kit
// ---------------------------
/// What a kit gives to bring the configuration back: the keys, and where to look for it. None for a
/// document that is no kit, or one of a version to come.
pub fn read_kit(kit: &Value) -> Option<(Keys, Vec<KitStorage>)> {
    if kit["format"] != KIT_FORMAT || kit["version"] != KIT_VERSION {
        return None;
    }
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let list = |name: &str| kit[name].as_array().map_or(&[][..], Vec::as_slice);
    let mut keys = Keys {
        global: text(&kit["global_key"]),
        repos: Vec::new(),
    };
    let mut urls: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for repository in list("repositories") {
        let global = repository["key"] == "global";
        let one = RepoKeys {
            id: text(&repository["id"]),
            url: text(&repository["url"]),
            own: if global { String::new() } else { text(&repository["key"]) },
            recovery: text(&repository["recovery_key"]),
        };
        if global {
            urls.entry(text(&repository["storage"])).or_default().push(one.url.clone());
        }
        keys.repos.push(one);
    }
    let storages = list("storages")
        .iter()
        .filter_map(|storage| {
            let id = text(&storage["id"]);
            let urls = urls.remove(&id)?;
            let mut document = storage.clone();
            document["ca_cert"] = kit["certificates"][&id].clone();
            Some(KitStorage { id, document, urls })
        })
        .collect();
    Some((keys, storages))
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
/// the machine, which opens nothing and is another one at each update of a container, nor the certificates,
/// which open nothing either and are renewed.
pub fn fingerprint(kit: &Value) -> String {
    hashed(kit, &["fingerprint", "created", "host", "certificates"])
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
    kit["fingerprint"] == given || hashed(kit, &["fingerprint", "created", "certificates"]) == given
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

    #[tokio::test]
    async fn a_kit_says_where_to_look_and_opens_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let plan = plan_on(&store, dir.path(), &disk, "main", json!({})).await;
        assert!(kit(&store.config(), &store.vault(), "h").get("certificates").is_none());
        let own_key = json!({"name": "Own", "own_key": true, "password": "own-key-123456"});
        let own = plan_on(&store, dir.path(), &disk, "own", own_key).await;
        store.set_recovery_key(&plan.id, "recovery-key-1").await.unwrap();
        let pem = rcgen::generate_simple_self_signed(vec!["nas.lan".to_string()])
            .unwrap()
            .cert
            .pem();
        let nas = json!({"name": "Nas", "kind": "rest", "location": "https://nas.lan:8000", "ca_cert": pem,
            "secrets": {"RESTIC_REST_USERNAME": "me", "RESTIC_REST_PASSWORD": "rest-pass"}});
        let nas = store.save_storage(None, &nas).await.unwrap();
        let on_nas = plan_on(&store, dir.path(), &nas.id, "far", json!({"name": "Far"})).await;
        // One that only a repository with a key of its own is on: the configuration is never there.
        let cloud = json!({"name": "Cloud", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "far.lan", "user": "me"},
            "secrets": {"pass": "sftp-pass"}});
        let cloud = store.save_storage(None, &cloud).await.unwrap();
        let far_key = json!({"name": "Cloudy", "own_key": true, "password": "own-key-654321"});
        plan_on(&store, dir.path(), &cloud.id, "cloudy", far_key).await;
        // One of rclone's, whose repositories are called by its ID.
        let drive = json!({"name": "Drive", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "drive.lan", "user": "me"},
            "secrets": {"pass": "sftp-pass"}});
        let drive = store.save_storage(None, &drive).await.unwrap();
        let on_drive = plan_on(&store, dir.path(), &drive.id, "a/deep", json!({"name": "Deep"})).await;
        let config = store.config();
        let made = kit(&config, &store.vault(), "h");
        assert_eq!(made["certificates"], json!({&nas.id: nas.ca_cert}));
        // As its file holds it, written and read again.
        let made: Value = serde_json::from_str(&format!("{made:#}")).unwrap();
        let (keys, storages) = read_kit(&made).unwrap();
        assert_eq!((keys.global.as_str(), keys.repos.len()), ("global-key-123", 5));
        let of = |id: &str| keys.of(config.repo(id).unwrap()).unwrap();
        assert_eq!(
            (of(&own.id).own.as_str(), of(&own.id).recovery.as_str()),
            ("own-key-123456", "a-recovery-key")
        );
        assert_eq!(
            (of(&plan.id).own.as_str(), of(&plan.id).recovery.as_str()),
            ("", "recovery-key-1")
        );
        // By the address first: the ID may be that of another repository by now. By the ID when no other is there.
        let mut moved = config.repo(&plan.id).unwrap().clone();
        moved.url.clone_from(&config.repo(&own.id).unwrap().url);
        assert_eq!(keys.of(&moved).unwrap().own, "own-key-123456");
        moved.url = "/elsewhere".into();
        assert_eq!(keys.of(&moved).unwrap().recovery, "recovery-key-1");
        moved.id = "nope0000".into();
        assert_eq!(keys.of(&moved), None);
        let looked: Vec<_> = storages.iter().map(|one| (one.id.as_str(), one.urls.as_slice())).collect();
        let url = |id: &str| vec![config.repo(id).unwrap().url.clone()];
        assert_eq!(
            looked,
            [
                (disk.as_str(), &url(&plan.id)[..]),
                (nas.id.as_str(), &url(&on_nas.id)[..]),
                (drive.id.as_str(), &url(&on_drive.id)[..])
            ]
        );
        // Each can be saved on a new install as it is, and is the same storage there, with the same folders in it.
        let other = store_in(&dir.path().join("other"));
        let drive_again = other.save_storage(None, &storages[2].document).await.unwrap();
        assert_ne!(drive_again.id, drive.id);
        assert_eq!(storages[2].folders(&drive_again), ["a/deep"]);
        let again = other.save_storage(None, &storages[1].document).await.unwrap();
        assert_eq!(storages[1].folders(&again), ["far"]);
        assert_eq!(storages[0].folders(&config.storages[0]), ["main"]);
        // An address that is of no folder of it is none of its own.
        assert!(storages[0].folders(&again).is_empty());
        assert_eq!((again.location, again.ca_cert), (nas.location.clone(), nas.ca_cert.clone()));
        assert_eq!(
            other.vault().storage_secrets(&again.id, &again.secret_names),
            store.vault().storage_secrets(&nas.id, &nas.secret_names)
        );
        // A certificate opens nothing: with it, without it or with the next one it is the same kit.
        let mut other = made.clone();
        other["certificates"][&nas.id] = json!("another");
        assert_eq!(fingerprint(&other), made["fingerprint"]);
        other.as_object_mut().unwrap().remove("certificates");
        assert_eq!(fingerprint(&other), made["fingerprint"]);
        assert!(is_of(&hashed(&other, &["fingerprint", "created"]), &made));
        // What is no kit, or one of a version to come; and one with nothing in it.
        for (field, value) in [("format", json!("quickrest-config")), ("version", json!(2))] {
            let mut other = made.clone();
            other[field] = value;
            assert_eq!(read_kit(&other), None);
        }
        assert!(read_kit(&json!([])).is_none() && read_kit(&json!("x")).is_none());
        let empty = json!({"format": KIT_FORMAT, "version": KIT_VERSION, "storages": [3, {"id": "x"}], "repositories": [{}]});
        let nothing = Keys {
            global: String::new(),
            repos: vec![RepoKeys::default()],
        };
        assert_eq!(read_kit(&empty), Some((nothing, Vec::new())));
    }
}
