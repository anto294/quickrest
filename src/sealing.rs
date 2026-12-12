//! Secrets at rest: secrets.json and the copies of the state sealed with a key that is not
//! kept beside them, chosen with SECRETS_KEY in the service's environment (never from the page).
//!
//! - systemd-creds: the service's systemd credential quickrest-secrets, which systemd decrypts
//!   at each start with the machine's TPM2 (and/or its host key): a copy of the disk, or of
//!   the configuration folder, opens on no other machine.
//! - file:/path: a key in a file (a Docker or Kubernetes secret, a mount of its own).
//! - vault: HashiCorp Vault's or OpenBao's transit engine (transit.rs), whose key never leaves it.
//! - none: unseal them, back to plain files.
//!
//! Unset, the files stay as they are: plain ones plain, sealed ones sealed by their own source.
//!
//! The files are sealed with a data key of 32 random bytes (AES-256-GCM, a new nonce at each
//! write). The data key is itself wrapped by the source, and the wrapped key goes in every
//! sealed file, with what the source was: changing the source wraps the same data key again,
//! and a copy sealed before opens after. rclone.conf is encrypted by rclone's own means
//! (RCLONE_CONFIG_PASS, a password derived from the data key), so that rclone still writes the
//! OAuth tokens it refreshes.
//!
//! The data key lives in the core's memory. This keeps the secrets from a copy of the files
//! (a backup of the machine, a disk thrown away, a snapshot taken elsewhere), not from root on
//! the running machine, who can ask the same source.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::hkdf;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::consts::{Env, SECRETS_FILE, env_text};
use crate::selfbackup::COPIES_DIR;
use crate::storage;
use crate::transit;

/// What a sealed file is.
pub const SEALED_FORMAT: &str = "quickrest-sealed";
/// The version of its layout.
pub const SEALED_VERSION: u64 = 1;
/// The name of the systemd credential of the key.
pub const CREDENTIAL: &str = "quickrest-secrets";
/// The kind of secrets.json in its sealed file.
pub const SECRETS_KIND: &str = "secrets";
/// The kind of a copy of the state.
pub const STATE_KIND: &str = "state";
/// The fewest bytes of a key's material (a credential, a file).
const MIN_MATERIAL: usize = 32;
/// The largest file read: a sealed one, or a key's material.
const MAX_FILE: u64 = 32 * 1024 * 1024;

// ---------------------------
//   Source
// ---------------------------
/// Where the key that wraps the data key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The systemd credential quickrest-secrets ($CREDENTIALS_DIRECTORY).
    Credential,
    /// A file.
    File(PathBuf),
    /// Vault's transit engine.
    Transit(transit::Settings),
}

// ---------------------------
//   Choice
// ---------------------------
/// What SECRETS_KEY asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Unset: keep the files as they are.
    Keep,
    /// none: unseal them.
    Plain,
    /// Seal them with this source.
    Seal(Source),
}

// ---------------------------
//   choice
// ---------------------------
/// What SECRETS_KEY (and VAULT_* for vault) asks, checked.
pub fn choice(env: &Env) -> Result<Choice, String> {
    match env_text(env, "SECRETS_KEY") {
        "" => Ok(Choice::Keep),
        "none" => Ok(Choice::Plain),
        "systemd-creds" => Ok(Choice::Seal(Source::Credential)),
        "vault" => Ok(Choice::Seal(Source::Transit(transit::Settings::from_env(env)?))),
        text => match text.strip_prefix("file:") {
            Some(path) if path.starts_with('/') && !path.ends_with('/') => Ok(Choice::Seal(Source::File(path.into()))),
            _ => Err(format!(
                "SECRETS_KEY must be systemd-creds, file:/path, vault or none, not {text}"
            )),
        },
    }
}

// ---------------------------
//   Source impl
// ---------------------------
impl Source {
    /// What the source is, as kept in a sealed file: never a secret.
    pub fn describe(&self) -> Value {
        match self {
            Self::Credential => json!({"kind": "systemd-creds", "credential": CREDENTIAL}),
            Self::File(path) => json!({"kind": "file", "path": path.to_string_lossy()}),
            Self::Transit(t) => json!({
                "kind": "vault",
                "addr": t.addr,
                "mount": t.mount,
                "key": t.key,
                "namespace": t.namespace,
            }),
        }
    }

    /// The source a sealed file names, with the login to Vault from the environment (and
    /// Vault's address there, when set: the same Vault may have moved).
    fn from_description(description: &Value, env: &Env) -> Result<Self, String> {
        match description["kind"].as_str() {
            Some("systemd-creds") => Ok(Self::Credential),
            Some("file") => match description["path"].as_str() {
                Some(path) if path.starts_with('/') => Ok(Self::File(path.into())),
                _ => Err("the sealed file names no key file".into()),
            },
            Some("vault") => {
                let mut env = env.clone();
                for (name, field) in [
                    ("VAULT_ADDR", "addr"),
                    ("VAULT_TRANSIT_MOUNT", "mount"),
                    ("VAULT_TRANSIT_KEY", "key"),
                    ("VAULT_NAMESPACE", "namespace"),
                ] {
                    let kept = description[field].as_str().unwrap_or_default();
                    if name != "VAULT_ADDR" || env_text(&env, name).is_empty() {
                        env.insert(name.into(), kept.into());
                    }
                }
                transit::Settings::from_env(&env).map(Self::Transit)
            }
            _ => Err("the sealed file names no source of its key".into()),
        }
    }

    /// The source in words, for the log.
    pub fn text(&self) -> String {
        match self {
            Self::Credential => format!("the systemd credential {CREDENTIAL}"),
            Self::File(path) => format!("the key file {}", path.display()),
            Self::Transit(t) => t.text(),
        }
    }

    /// The key that wraps the data key, from a credential or a file.
    fn local_key(&self, env: &Env) -> Result<LessSafeKey, String> {
        let path = match self {
            Self::Credential => transit::credential_path(env, CREDENTIAL, "SECRETS_KEY=systemd-creds")?,
            Self::File(path) => path.clone(),
            Self::Transit(_) => return Err("Vault's key is not local".into()),
        };
        let material = storage::read_small(&path, MAX_FILE)
            .map_err(|err| format!("{} cannot be read: {err}", path.display()))?
            .ok_or_else(|| format!("{} does not exist", path.display()))?;
        if material.len() < MIN_MATERIAL {
            return Err(format!(
                "{} holds {} bytes: a key needs at least {MIN_MATERIAL} random bytes",
                path.display(),
                material.len()
            ));
        }
        Ok(aead_key(&derive(&material, b"quickrest-sealed/1 wrapping key")))
    }

    /// The data key wrapped by this source.
    async fn wrap(&self, data_key: &[u8; 32], env: &Env) -> Result<String, String> {
        if let Self::Transit(settings) = self {
            return settings.encrypt(data_key).await;
        }
        let key = self.local_key(env)?;
        let nonce_bytes = crate::random::bytes(NONCE_LEN);
        let mut data = data_key.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).map_err(|_| "no nonce".to_string())?;
        key.seal_in_place_append_tag(nonce, Aad::from(KEY_AAD), &mut data)
            .map_err(|_| "the key cannot be wrapped".to_string())?;
        Ok(STANDARD.encode([nonce_bytes, data].concat()))
    }

    /// The data key a wrapped one holds.
    async fn unwrap(&self, wrapped: &str, env: &Env) -> Result<[u8; 32], String> {
        let plain = if let Self::Transit(settings) = self {
            settings.decrypt(wrapped).await?
        } else {
            let key = self.local_key(env)?;
            let mut data = STANDARD
                .decode(wrapped)
                .map_err(|_| "the wrapped key is not base64".to_string())?;
            if data.len() < NONCE_LEN {
                return Err("the wrapped key is too short".into());
            }
            let mut sealed = data.split_off(NONCE_LEN);
            let nonce = Nonce::try_assume_unique_for_key(&data).map_err(|_| "no nonce".to_string())?;
            key.open_in_place(nonce, Aad::from(KEY_AAD), &mut sealed)
                .map_err(|_| "it is not the key the files were sealed with".to_string())?
                .to_vec()
        };
        plain
            .try_into()
            .map_err(|_| "the wrapped key is not a key of 32 bytes".to_string())
    }
}

/// The data bound to a wrapped data key.
const KEY_AAD: &[u8] = b"quickrest-sealed/1 key";

// ---------------------------
//   derive
// ---------------------------
/// 32 bytes derived from material for purpose (HKDF-SHA256).
fn derive(material: &[u8], purpose: &[u8]) -> [u8; 32] {
    /// A length of output for HKDF.
    struct Len;
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            32
        }
    }
    let mut out = [0u8; 32];
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"quickrest").extract(material);
    let filled = prk.expand(&[purpose], Len).and_then(|okm| okm.fill(&mut out));
    // 32 bytes of SHA-256's HKDF are always there.
    assert!(filled.is_ok(), "HKDF of 32 bytes");
    out
}

// ---------------------------
//   aead_key
// ---------------------------
/// An AES-256-GCM key of 32 bytes.
fn aead_key(bytes: &[u8; 32]) -> LessSafeKey {
    let unbound = UnboundKey::new(&AES_256_GCM, bytes);
    // A key of 32 bytes is always one of AES-256.
    LessSafeKey::new(unbound.expect("32 bytes"))
}

// ---------------------------
//   Sealer
// ---------------------------
/// The data key, with its source and its wrapped form: what seals and opens the files.
#[derive(Clone)]
pub struct Sealer {
    /// The data key.
    key: [u8; 32],
    /// The source, as describe() gives it.
    source: Value,
    /// The data key wrapped by the source.
    wrapped: String,
}

impl fmt::Debug for Sealer {
    /// The source only: never the key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sealer").field("source", &self.source).finish_non_exhaustive()
    }
}

// ---------------------------
//   is_sealed
// ---------------------------
/// Whether the bytes of a file are a sealed file.
pub fn is_sealed(raw: &[u8]) -> bool {
    raw.first() == Some(&b'{') && serde_json::from_slice::<Value>(raw).is_ok_and(|v| v["format"] == SEALED_FORMAT)
}

// ---------------------------
//   Sealer impl
// ---------------------------
impl Sealer {
    /// The source, as kept in the sealed files (for the page: never a secret).
    pub fn source(&self) -> &Value {
        &self.source
    }

    /// The bytes of a sealed file of kind holding plain: a new nonce each time.
    pub fn seal(&self, kind: &str, plain: &[u8]) -> Vec<u8> {
        let nonce_bytes = crate::random::bytes(NONCE_LEN);
        let mut data = plain.to_vec();
        let aad = format!("{SEALED_FORMAT}/{SEALED_VERSION} {kind}");
        let sealed = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| ())
            .and_then(|nonce| {
                aead_key(&self.key)
                    .seal_in_place_append_tag(nonce, Aad::from(aad.as_bytes()), &mut data)
                    .map_err(|_| ())
            });
        // A nonce of NONCE_LEN bytes and a key of 32: sealing cannot fail.
        assert!(sealed.is_ok(), "sealing with a valid key and nonce");
        let document = json!({
            "format": SEALED_FORMAT,
            "version": SEALED_VERSION,
            "kind": kind,
            "source": self.source,
            "key": self.wrapped,
            "nonce": hex::encode(&nonce_bytes),
            "data": STANDARD.encode(&data),
        });
        let mut text = serde_json::to_vec_pretty(&document).unwrap_or_default();
        text.push(b'\n');
        text
    }

    /// What a sealed file of kind holds; why not when it is not one, or not of this key.
    pub fn open(&self, kind: &str, raw: &[u8]) -> Result<Vec<u8>, String> {
        let document: Value = serde_json::from_slice(raw).map_err(|_| "not a sealed file".to_string())?;
        if document["format"] != SEALED_FORMAT || document["version"] != SEALED_VERSION || document["kind"] != kind {
            return Err(format!("not a sealed file of {kind}"));
        }
        let nonce_bytes = document["nonce"]
            .as_str()
            .and_then(|n| hex::decode(n).ok())
            .ok_or("a sealed file without its nonce")?;
        let mut data = document["data"]
            .as_str()
            .and_then(|d| STANDARD.decode(d).ok())
            .ok_or("a sealed file without its data")?;
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).map_err(|_| "a sealed file with a wrong nonce")?;
        let aad = format!("{SEALED_FORMAT}/{SEALED_VERSION} {kind}");
        let plain = aead_key(&self.key)
            .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut data)
            .map_err(|_| "sealed with another key, or changed".to_string())?;
        Ok(plain.to_vec())
    }

    /// The password rclone encrypts rclone.conf with (RCLONE_CONFIG_PASS): derived from the data key.
    pub fn rclone_password(&self) -> String {
        hex::encode(derive(&self.key, b"quickrest-sealed/1 rclone.conf"))
    }

    /// A sealer with a data key, for the tests of the files that use one.
    #[cfg(test)]
    pub(crate) fn for_tests(byte: u8) -> Self {
        Self {
            key: [byte; 32],
            source: json!({"kind": "file", "path": "/test"}),
            wrapped: String::new(),
        }
    }
}

// ---------------------------
//   Settled
// ---------------------------
/// What the start found and made of the files.
#[derive(Debug, Default)]
pub struct Settled {
    /// The sealer of the files, when they are sealed.
    pub sealer: Option<Arc<Sealer>>,
    /// The password rclone.conf was encrypted with before, to read its tokens once.
    pub old_rclone_password: Option<String>,
}

// ---------------------------
//   settle
// ---------------------------
/// At the start: open the sealed files of dir with their source, then seal, wrap again or
/// unseal them as SECRETS_KEY asks. An error stops the core: without its key it has no secret.
pub async fn settle(env: &Env, dir: &Path, log: &(dyn Fn(&str) + Sync)) -> Result<Settled, String> {
    let wanted = choice(env)?;
    let path = dir.join(SECRETS_FILE);
    let raw = storage::read_small(&path, MAX_FILE).map_err(|err| format!("{} cannot be read: {err}", path.display()))?;
    let current = match &raw {
        Some(raw) if is_sealed(raw) => Some(open_current(raw, env, &path).await?),
        _ => None,
    };
    let target = match wanted {
        Choice::Keep => current.clone(),
        Choice::Plain => None,
        Choice::Seal(source) => Some(sealer_for(&source, current.as_ref(), env).await?),
    };
    let plain = match (&raw, &current) {
        (Some(raw), Some(current)) => Some(current.open(SECRETS_KIND, raw)?),
        (Some(raw), None) => Some(raw.clone()),
        (None, _) => None,
    };
    let same = match (&current, &target) {
        (Some(a), Some(b)) => a.wrapped == b.wrapped && a.source == b.source,
        (None, None) => true,
        _ => false,
    };
    match &target {
        Some(target) => {
            // secrets.json first: it holds the data key the copies are then sealed with.
            if !same || raw.is_none() {
                let text = plain.clone().unwrap_or_else(|| b"{}\n".to_vec());
                storage::write_atomic(&path, &target.seal(SECRETS_KIND, &text))
                    .map_err(|err| format!("{} cannot be written: {err}", path.display()))?;
            }
            let sealed = convert_copies(dir, current.as_ref(), Some(target), log);
            let source = Source::from_description(target.source(), env)
                .map(|s| s.text())
                .unwrap_or_default();
            if current.is_none() {
                log(&format!(
                    "Secrets sealed with {source}: secrets.json, {sealed} copies of the state, rclone.conf"
                ));
            } else if !same {
                log(&format!("Secrets now sealed with {source}"));
            } else {
                log(&format!("Secrets sealed with {source}"));
            }
        }
        None if current.is_some() => {
            // The copies first: secrets.json holds the data key until they are open.
            let opened = convert_copies(dir, current.as_ref(), None, log);
            if let Some(plain) = &plain {
                storage::write_atomic(&path, plain).map_err(|err| format!("{} cannot be written: {err}", path.display()))?;
            }
            log(&format!(
                "Secrets no longer sealed (SECRETS_KEY=none): secrets.json, {opened} copies of the state, rclone.conf"
            ));
        }
        None => {}
    }
    Ok(Settled {
        old_rclone_password: current.as_ref().map(Sealer::rclone_password),
        sealer: target.map(Arc::new),
    })
}

// ---------------------------
//   open_current
// ---------------------------
/// The sealer of a sealed secrets.json, its data key unwrapped by the source it names.
async fn open_current(raw: &[u8], env: &Env, path: &Path) -> Result<Sealer, String> {
    let document: Value = serde_json::from_slice(raw).map_err(|_| format!("{} is not JSON", path.display()))?;
    let wrapped = document["key"].as_str().unwrap_or_default().to_string();
    let source = Source::from_description(&document["source"], env)
        .map_err(|err| format!("{} is sealed, and its key cannot be had: {err}", path.display()))?;
    let key = source
        .unwrap(&wrapped, env)
        .await
        .map_err(|err| format!("{} is sealed with {}: {err}", path.display(), source.text()))?;
    let sealer = Sealer {
        key,
        source: document["source"].clone(),
        wrapped,
    };
    sealer
        .open(SECRETS_KIND, raw)
        .map_err(|err| format!("{} cannot be opened: {err}", path.display()))?;
    Ok(sealer)
}

// ---------------------------
//   key_version
// ---------------------------
/// The version of the transit key a ciphertext of Vault was made with: "vault:v3" of
/// "vault:v3:…", the whole text when it is not written so.
fn key_version(ciphertext: &str) -> &str {
    let mut parts = ciphertext.splitn(3, ':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(vault), Some(version), Some(_)) => &ciphertext[..vault.len() + 1 + version.len()],
        _ => ciphertext,
    }
}

// ---------------------------
//   sealer_for
// ---------------------------
/// The sealer of source: the current one when it is the same source (wrapped again when
/// Vault has a newer version of its key), else the same data key (or a new one) wrapped by
/// source. Vault wraps to a different text each time, also with the same version of the key:
/// the text is taken only when the version changed, else every start would write
/// secrets.json again and say the sealing changed.
async fn sealer_for(source: &Source, current: Option<&Sealer>, env: &Env) -> Result<Sealer, String> {
    let description = source.describe();
    if let Some(current) = current.filter(|c| c.source == description) {
        let mut sealer = current.clone();
        if let Source::Transit(settings) = source
            && let Ok(newer) = settings.rewrap(&current.wrapped).await
            && key_version(&newer) != key_version(&current.wrapped)
        {
            sealer.wrapped = newer;
        }
        return Ok(sealer);
    }
    let key = current.map_or_else(
        || {
            let mut key = [0u8; 32];
            key.copy_from_slice(&crate::random::bytes(32));
            key
        },
        |c| c.key,
    );
    let wrapped = source
        .wrap(&key, env)
        .await
        .map_err(|err| format!("the secrets cannot be sealed with {}: {err}", source.text()))?;
    Ok(Sealer {
        key,
        source: description,
        wrapped,
    })
}

// ---------------------------
//   convert_copies
// ---------------------------
/// Seal (target) or open (no target) the copies of the state in dir: how many changed. A copy
/// that cannot be read or written is left as it is, and logged.
fn convert_copies(dir: &Path, current: Option<&Sealer>, target: Option<&Sealer>, log: &(dyn Fn(&str) + Sync)) -> usize {
    let Ok(entries) = std::fs::read_dir(dir.join(COPIES_DIR)) else {
        return 0;
    };
    let mut changed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(Some(raw)) = storage::read_small(&path, MAX_FILE) else {
            continue;
        };
        let sealed = is_sealed(&raw);
        let new = match (sealed, target, current) {
            (false, Some(target), _) => target.seal(STATE_KIND, &raw),
            (true, None, Some(current)) => match current.open(STATE_KIND, &raw) {
                Ok(plain) => plain,
                Err(err) => {
                    log(&format!("ERROR: {} cannot be opened: {err}", path.display()));
                    continue;
                }
            },
            _ => continue,
        };
        match storage::write_atomic(&path, &new) {
            Ok(()) => changed += 1,
            Err(err) => log(&format!("ERROR: {} cannot be written: {err}", path.display())),
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transit::tests::{env_of, fake_vault};
    use std::sync::Mutex;

    /// A log that keeps its lines.
    fn logger() -> (Arc<Mutex<Vec<String>>>, impl Fn(&str) + Sync) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        (lines, move |text: &str| kept.lock().unwrap().push(text.to_string()))
    }

    /// SECRETS_KEY is read and checked.
    #[test]
    fn reads_the_choice() {
        assert_eq!(choice(&env_of(&[])).unwrap(), Choice::Keep);
        assert_eq!(choice(&env_of(&[("SECRETS_KEY", "none")])).unwrap(), Choice::Plain);
        assert_eq!(
            choice(&env_of(&[("SECRETS_KEY", "systemd-creds")])).unwrap(),
            Choice::Seal(Source::Credential)
        );
        assert_eq!(
            choice(&env_of(&[("SECRETS_KEY", "file:/run/secrets/key")])).unwrap(),
            Choice::Seal(Source::File("/run/secrets/key".into()))
        );
        for wrong in ["tpm", "file:key", "file:/dir/", "vault"] {
            assert!(choice(&env_of(&[("SECRETS_KEY", wrong)])).is_err(), "{wrong}");
        }
    }

    /// A sealed file opens with its key only, as its kind only, and never twice the same.
    #[test]
    fn seals_and_opens() {
        let sealer = Sealer::for_tests(7);
        let sealed = sealer.seal(SECRETS_KIND, b"{\"a\":1}");
        assert!(is_sealed(&sealed));
        assert!(!is_sealed(b"{\"a\":1}"));
        assert!(!String::from_utf8_lossy(&sealed).contains("\"a\""));
        assert_ne!(sealed, sealer.seal(SECRETS_KIND, b"{\"a\":1}"));
        assert_eq!(sealer.open(SECRETS_KIND, &sealed).unwrap(), b"{\"a\":1}");
        assert!(sealer.open(STATE_KIND, &sealed).is_err());
        assert!(Sealer::for_tests(8).open(SECRETS_KIND, &sealed).is_err());
        let mut changed: Value = serde_json::from_slice(&sealed).unwrap();
        changed["nonce"] = json!(hex::encode([0u8; NONCE_LEN]));
        assert!(sealer.open(SECRETS_KIND, changed.to_string().as_bytes()).is_err());
        assert_eq!(sealer.rclone_password().len(), 64);
        assert_ne!(sealer.rclone_password(), Sealer::for_tests(8).rclone_password());
        assert!(!format!("{sealer:?}").contains("7, 7"));
    }

    /// Plain files are sealed by a key file, kept with it, moved to systemd-creds with the same
    /// data key, then unsealed; a wrong or short key stops the start.
    #[tokio::test]
    async fn seals_moves_and_unseals_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let creds = dir.path().join("creds");
        std::fs::create_dir_all(config.join(COPIES_DIR)).unwrap();
        std::fs::create_dir_all(&creds).unwrap();
        std::fs::write(config.join(SECRETS_FILE), b"{\"global_password\":\"g\"}").unwrap();
        std::fs::write(
            config.join(COPIES_DIR).join("state-1.json"),
            b"{\"format\":\"quickrest-state\"}",
        )
        .unwrap();
        let key_file = dir.path().join("key");
        std::fs::write(&key_file, [3u8; 40]).unwrap();
        std::fs::write(creds.join(CREDENTIAL), [4u8; 32]).unwrap();
        let (lines, log) = logger();

        // Unset: plain files stay plain.
        let settled = settle(&env_of(&[]), &config, &log).await.unwrap();
        assert!(settled.sealer.is_none() && settled.old_rclone_password.is_none());
        assert!(lines.lock().unwrap().is_empty());

        // Sealed with a key file.
        let file_env = env_of(&[("SECRETS_KEY", &format!("file:{}", key_file.display()))]);
        let settled = settle(&file_env, &config, &log).await.unwrap();
        let sealer = settled.sealer.unwrap();
        let raw = std::fs::read(config.join(SECRETS_FILE)).unwrap();
        assert!(is_sealed(&raw));
        assert_eq!(sealer.open(SECRETS_KIND, &raw).unwrap(), b"{\"global_password\":\"g\"}");
        let copy = std::fs::read(config.join(COPIES_DIR).join("state-1.json")).unwrap();
        assert_eq!(sealer.open(STATE_KIND, &copy).unwrap(), b"{\"format\":\"quickrest-state\"}");
        assert!(lines.lock().unwrap().last().unwrap().contains("1 copies"), "{lines:?}");

        // The same source again, or unset: kept as it is, the same data key.
        let again = settle(&file_env, &config, &log).await.unwrap().sealer.unwrap();
        assert_eq!(again.rclone_password(), sealer.rclone_password());
        assert_eq!(std::fs::read(config.join(SECRETS_FILE)).unwrap(), raw);
        let kept = settle(&env_of(&[]), &config, &log).await.unwrap();
        assert_eq!(kept.sealer.unwrap().rclone_password(), sealer.rclone_password());

        // A wrong key file, or a short one, stops the start; so does a credential missing.
        std::fs::write(&key_file, [9u8; 40]).unwrap();
        assert!(settle(&env_of(&[]), &config, &log).await.unwrap_err().contains("not the key"));
        std::fs::write(&key_file, [3u8; 8]).unwrap();
        assert!(settle(&env_of(&[]), &config, &log).await.unwrap_err().contains("at least 32"));
        std::fs::write(&key_file, [3u8; 40]).unwrap();
        let creds_text = creds.to_string_lossy().into_owned();
        assert!(
            settle(&env_of(&[("SECRETS_KEY", "systemd-creds")]), &config, &log)
                .await
                .unwrap_err()
                .contains("no credentials")
        );

        // Moved to systemd-creds: the same data key, wrapped by the credential.
        let creds_env = env_of(&[("SECRETS_KEY", "systemd-creds"), ("CREDENTIALS_DIRECTORY", &creds_text)]);
        let moved = settle(&creds_env, &config, &log).await.unwrap();
        assert_eq!(moved.sealer.as_ref().unwrap().rclone_password(), sealer.rclone_password());
        assert_eq!(moved.sealer.unwrap().source()["kind"], "systemd-creds");
        std::fs::remove_file(&key_file).unwrap();
        assert!(settle(&creds_env, &config, &log).await.is_ok());
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("now sealed with the systemd credential"))
        );

        // Unsealed: plain again, the old rclone password given to read its tokens once.
        let plain = settle(
            &env_of(&[("SECRETS_KEY", "none"), ("CREDENTIALS_DIRECTORY", &creds_text)]),
            &config,
            &log,
        )
        .await
        .unwrap();
        assert!(plain.sealer.is_none());
        assert_eq!(plain.old_rclone_password, Some(sealer.rclone_password()));
        assert_eq!(
            std::fs::read(config.join(SECRETS_FILE)).unwrap(),
            b"{\"global_password\":\"g\"}"
        );
        assert_eq!(
            std::fs::read(config.join(COPIES_DIR).join("state-1.json")).unwrap(),
            b"{\"format\":\"quickrest-state\"}"
        );
    }

    /// A first start sealed writes a sealed secrets.json at once: the data key must be kept.
    #[tokio::test]
    async fn seals_a_first_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key"), [5u8; 32]).unwrap();
        let env = env_of(&[("SECRETS_KEY", &format!("file:{}", dir.path().join("key").display()))]);
        let (_, log) = logger();
        let first = settle(&env, dir.path(), &log).await.unwrap().sealer.unwrap();
        let raw = std::fs::read(dir.path().join(SECRETS_FILE)).unwrap();
        assert_eq!(first.open(SECRETS_KIND, &raw).unwrap(), b"{}\n");
        let second = settle(&env, dir.path(), &log).await.unwrap().sealer.unwrap();
        assert_eq!(first.rclone_password(), second.rclone_password());
    }

    /// Vault wraps the data key; a start wraps it again with the newest version of its key.
    #[tokio::test]
    async fn seals_with_vault() {
        let (addr, seen) = fake_vault().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token"), "root-token").unwrap();
        std::fs::write(dir.path().join(SECRETS_FILE), b"{\"notify_url\":\"x\"}").unwrap();
        let token = dir.path().join("token").to_string_lossy().into_owned();
        let env = env_of(&[("SECRETS_KEY", "vault"), ("VAULT_ADDR", &addr), ("VAULT_TOKEN_FILE", &token)]);
        let (_, log) = logger();
        let first = settle(&env, dir.path(), &log).await.unwrap().sealer.unwrap();
        let document: Value = serde_json::from_slice(&std::fs::read(dir.path().join(SECRETS_FILE)).unwrap()).unwrap();
        assert!(document["key"].as_str().unwrap().starts_with("vault:v1:"));
        assert_eq!(document["source"]["kind"], "vault");
        assert!(document["source"].get("token").is_none());
        let second = settle(&env, dir.path(), &log).await.unwrap().sealer.unwrap();
        assert_eq!(first.rclone_password(), second.rclone_password());
        let document: Value = serde_json::from_slice(&std::fs::read(dir.path().join(SECRETS_FILE)).unwrap()).unwrap();
        assert!(document["key"].as_str().unwrap().starts_with("vault:v2:"));
        // The same version of the key: Vault wraps to another text each time, but the file
        // is not written again, and nothing says the sealing changed.
        let before = std::fs::read(dir.path().join(SECRETS_FILE)).unwrap();
        let (lines, quiet) = logger();
        settle(&env, dir.path(), &quiet).await.unwrap();
        assert_eq!(std::fs::read(dir.path().join(SECRETS_FILE)).unwrap(), before);
        assert!(!lines.lock().unwrap().iter().any(|l| l.contains("now sealed")));
        assert_eq!(key_version("vault:v12:abc:def"), "vault:v12");
        assert_eq!(key_version("not-vault"), "not-vault");
        // Unset, the file opens with the Vault it names and the login of the environment.
        let unset = env_of(&[("VAULT_TOKEN_FILE", &token)]);
        assert!(settle(&unset, dir.path(), &log).await.unwrap().sealer.is_some());
        assert!(
            settle(&env_of(&[]), dir.path(), &log)
                .await
                .unwrap_err()
                .contains("needs a login")
        );
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|(p, _, _)| p == "/v1/transit/rewrap/quickrest")
        );
    }
}
