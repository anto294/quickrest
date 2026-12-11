//! Username and password of the web UI, the second factor and the login sessions (the gateway's).
//!
//! The credentials come from WEBUI_USERNAME and WEBUI_PASSWORD when the password variable is
//! set; the web UI cannot change those. Otherwise they are set in the web UI, and kept in
//! auth.json (in the gateway's own folder) as a scrypt hash, never as the password itself.
//! Without either, the gateway asks for the setup code of its log before anything else, and
//! the credentials, once made, can be changed but not removed.
//!
//! A login gives a random session token in an HttpOnly, SameSite=Strict cookie. Sessions
//! live in memory: a restart asks everyone to log in again. A session ends after
//! SESSION_IDLE without a request, or SESSION_LIFETIME after the login. Scripts can send
//! HTTP Basic credentials instead, unless the second factor is on: a Basic header cannot
//! carry a one-time code.
//!
//! The second factor lives in totp.json, so it works with credentials from the environment
//! too. It is turned on with the current password and a first code; turning it off needs
//! the password and a code (or a recovery code). WEBUI_RESET_2FA=true removes it at the
//! start of the gateway, for whoever can change the container's environment and lost the
//! phone and the recovery codes.
//!
//! METRICS_TOKEN, when set, lets a scraper read /metrics (GET only) with
//! "Authorization: Bearer <token>", and nothing else.
//!
//! The methods that hash (scrypt) or write a file block: call them with `spawn_blocking`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::consts::Env;
use crate::{random, storage, text, totp};

/// The credentials made in the web UI.
pub const AUTH_FILE: &str = "auth.json";
/// The second factor.
pub const TOTP_FILE: &str = "totp.json";
/// A pending second factor (shown, not yet confirmed with a code) is dropped after this long.
const TOTP_PENDING_LIFETIME: Duration = Duration::from_secs(600);
/// A shorter METRICS_TOKEN is no token: it would be guessed.
pub const MIN_METRICS_TOKEN: usize = 24;
/// The name of the session cookie.
pub const SESSION_COOKIE: &str = "qr_session";
/// A session ends this long after the login.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(7 * 86400);
/// An open page asks for the status every few seconds, so only a closed one goes idle.
const SESSION_IDLE: Duration = Duration::from_secs(12 * 3600);
/// Sessions kept at most; past it the oldest end.
const MAX_SESSIONS: usize = 1000;
/// The shortest password accepted.
const MIN_PASSWORD_LENGTH: usize = 8;
/// The longest username or password accepted.
const MAX_FIELD_LENGTH: usize = 256;
/// Characters of a session token (6 bits each).
const SESSION_TOKEN_LENGTH: usize = 43;
/// A credentials file larger than this is broken.
const MAX_FILE: u64 = 64 * 1024;

/// Credentials from the environment.
pub const SOURCE_ENV: &str = "environment";
/// Credentials from auth.json.
pub const SOURCE_FILE: &str = "file";
/// No credentials yet: the setup is needed.
pub const SOURCE_NONE: &str = "none";

// ---------------------------
//   AuthError
// ---------------------------
/// A change that cannot be made: a code the page translates, or a file that cannot be written.
#[derive(Debug)]
pub enum AuthError {
    /// The page's code.
    Code(&'static str),
    /// auth.json or totp.json could not be written.
    Io(io::Error),
}

// ---------------------------
//   AuthError From
// ---------------------------
impl From<io::Error> for AuthError {
    /// A failed write.
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

// ---------------------------
//   AuthFile
// ---------------------------
/// auth.json: the username and the scrypt hash of the password, with its salt (hex).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuthFile {
    /// The username.
    username: String,
    /// The salt, hex.
    salt: String,
    /// The hash, hex.
    hash: String,
}

// ---------------------------
//   TotpData
// ---------------------------
/// totp.json: the secret, the counter of the last code used and the hashes of the unused recovery codes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TotpData {
    /// The base32 secret; empty in a broken file (no code matches: the login fails closed).
    secret: String,
    /// The step counter of the last code accepted.
    last: i64,
    /// SHA-256 of each unused recovery code.
    recovery: Vec<String>,
}

// ---------------------------
//   hash_password
// ---------------------------
/// Hash a password with scrypt (N 2^14, r 8, p 1: about 50 ms and 16 MiB on a small CPU).
fn hash_password(password: &str, salt: &[u8]) -> [u8; 32] {
    let params = scrypt::Params::new(14, 8, 1).expect("fixed, valid scrypt parameters");
    let mut out = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut out).expect("32 bytes is a valid output length");
    out
}

// ---------------------------
//   same
// ---------------------------
/// Constant-time equality of two byte strings.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

// ---------------------------
//   lock
// ---------------------------
/// Take a mutex; a poisoned one (a panic while held) is used as it is: every value inside is whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   AuthStore
// ---------------------------
/// Check credentials, keep sessions, and change the stored credentials and the second factor.
pub struct AuthStore {
    /// auth.json.
    path: PathBuf,
    /// totp.json.
    totp_path: PathBuf,
    /// WEBUI_USERNAME (default admin).
    env_user: String,
    /// Whether WEBUI_PASSWORD is set.
    env_password: bool,
    /// A random salt for the environment's password, checked through scrypt like a stored one.
    env_salt: Vec<u8>,
    /// The hash of WEBUI_PASSWORD.
    env_hash: [u8; 32],
    /// token -> (end of its lifetime, last request).
    sessions: Mutex<HashMap<String, (Instant, Instant)>>,
    /// The credentials of auth.json.
    file: Mutex<Option<AuthFile>>,
    /// The second factor, None when it is off.
    totp: Mutex<Option<TotpData>>,
    /// (secret, when it was made) of a second factor shown and not yet confirmed.
    pending: Mutex<Option<(String, Instant)>>,
    /// METRICS_TOKEN, empty when unset or too short.
    metrics_token: Vec<u8>,
    /// Whether METRICS_TOKEN is set but too short (logged at the start).
    pub metrics_token_short: bool,
}

// ---------------------------
//   AuthStore impl
// ---------------------------
impl AuthStore {
    /// Read the credentials from the environment or from auth.json, and the second factor, in folder.
    pub fn new(folder: &Path, env: &Env) -> Self {
        let user = env
            .get("WEBUI_USERNAME")
            .filter(|u| !u.is_empty())
            .map_or("admin", String::as_str);
        let password = env.get("WEBUI_PASSWORD").map_or("", String::as_str);
        let env_salt = random::bytes(16);
        let env_hash = if password.is_empty() {
            [0u8; 32]
        } else {
            hash_password(password, &env_salt)
        };
        let token = env.get("METRICS_TOKEN").map_or("", String::as_str);
        let metrics_token = if token.len() >= MIN_METRICS_TOKEN {
            token.as_bytes().to_vec()
        } else {
            Vec::new()
        };
        let path = folder.join(AUTH_FILE);
        let totp_path = folder.join(TOTP_FILE);
        Self {
            file: Mutex::new(Self::load(&path)),
            totp: Mutex::new(Self::load_totp(&totp_path)),
            path,
            totp_path,
            env_user: user.to_string(),
            env_password: !password.is_empty(),
            env_salt,
            env_hash,
            sessions: Mutex::new(HashMap::new()),
            pending: Mutex::new(None),
            metrics_token_short: !token.is_empty() && metrics_token.is_empty(),
            metrics_token,
        }
    }

    /// Read auth.json, or None when it is missing or broken.
    fn load(path: &Path) -> Option<AuthFile> {
        let data = storage::read_small(path, MAX_FILE).ok()??;
        serde_json::from_slice(&data).ok()
    }

    /// Read totp.json, or None when it is missing; a broken one counts as on (a login is then impossible, never open).
    fn load_totp(path: &Path) -> Option<TotpData> {
        match storage::read_small(path, MAX_FILE) {
            Ok(None) => None,
            Ok(Some(data)) => {
                let value: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
                let Some(secret) = value.get("secret").and_then(Value::as_str) else {
                    return Some(TotpData::default());
                };
                let recovery = value
                    .get("recovery")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |items| {
                        items.iter().filter_map(Value::as_str).map(str::to_string).collect()
                    });
                Some(TotpData {
                    secret: secret.to_string(),
                    last: value.get("last").and_then(Value::as_i64).unwrap_or(0),
                    recovery,
                })
            }
            Err(_) => Some(TotpData::default()),
        }
    }

    /// Where the credentials come from.
    pub fn source(&self) -> &'static str {
        if self.env_password {
            SOURCE_ENV
        } else if lock(&self.file).is_some() {
            SOURCE_FILE
        } else {
            SOURCE_NONE
        }
    }

    /// Whether a login is needed.
    pub fn enabled(&self) -> bool {
        self.source() != SOURCE_NONE
    }

    /// The username, or an empty string before the setup.
    pub fn username(&self) -> String {
        if self.env_password {
            return self.env_user.clone();
        }
        lock(&self.file).as_ref().map(|f| f.username.clone()).unwrap_or_default()
    }

    /// Whether a login needs a one-time code too.
    pub fn totp_enabled(&self) -> bool {
        lock(&self.totp).is_some()
    }

    /// Whether the credentials are right. Takes the same time whichever part is wrong. Blocking (scrypt).
    pub fn check(&self, username: &str, password: &str) -> bool {
        if self.env_password {
            let user_ok = same(username.as_bytes(), self.env_user.as_bytes());
            let password_ok = same(&hash_password(password, &self.env_salt), &self.env_hash);
            return user_ok & password_ok;
        }
        let Some(file) = lock(&self.file).clone() else {
            return false;
        };
        let (Ok(salt), Ok(expected)) = (hex::decode(&file.salt), hex::decode(&file.hash)) else {
            return false;
        };
        let user_ok = same(username.as_bytes(), file.username.as_bytes());
        let password_ok = same(&hash_password(password, &salt), &expected);
        user_ok & password_ok
    }

    /// Check an "Authorization: Basic ..." header; always false with the second factor on. Blocking.
    pub fn check_basic(&self, header: &str) -> bool {
        if self.totp_enabled() {
            return false;
        }
        let Some(encoded) = header.strip_prefix("Basic ") else {
            return false;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
            return false;
        };
        let Ok(text) = String::from_utf8(decoded) else {
            return false;
        };
        let (username, password) = text.split_once(':').unwrap_or((&text, ""));
        self.check(username, password)
    }

    /// Whether a one-time code (or an unused recovery code) is right; uses it up. Blocking (writes totp.json).
    ///
    /// False, never an error, when the second factor is off: callers ask only when it is on.
    pub fn check_code(&self, code: &str) -> io::Result<bool> {
        let mut guard = lock(&self.totp);
        let Some(data) = guard.as_mut() else {
            return Ok(false);
        };
        if data.secret.is_empty() {
            return Ok(false);
        }
        if let Some(counter) = totp::verify(&data.secret, code, data.last, totp::now()) {
            data.last = counter;
            storage::write_atomic(&self.totp_path, &serde_json::to_vec(data).unwrap_or_default())?;
            return Ok(true);
        }
        let wanted = totp::recovery_hash(code);
        let found = data.recovery.iter().position(|h| same(h.as_bytes(), wanted.as_bytes()));
        match found {
            Some(index) if !code.trim().is_empty() => {
                data.recovery.remove(index);
                storage::write_atomic(&self.totp_path, &serde_json::to_vec(data).unwrap_or_default())?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Make a new secret to show (not yet in force), and return it.
    pub fn begin_totp(&self) -> Result<String, AuthError> {
        if self.totp_enabled() {
            return Err(AuthError::Code("totp_already_on"));
        }
        let secret = totp::new_secret();
        *lock(&self.pending) = Some((secret.clone(), Instant::now()));
        Ok(secret)
    }

    /// Turn the second factor on with the secret shown: needs the password and a code of it. Blocking.
    ///
    /// Returns the recovery codes, shown once; only their hashes are kept.
    pub fn confirm_totp(&self, current: &str, code: &str) -> Result<Vec<String>, AuthError> {
        if self.totp_enabled() {
            return Err(AuthError::Code("totp_already_on"));
        }
        if !self.check(&self.username(), current) {
            return Err(AuthError::Code("wrong_password"));
        }
        let pending = lock(&self.pending).clone();
        let Some((secret, made)) = pending.filter(|(_, made)| made.elapsed() <= TOTP_PENDING_LIFETIME) else {
            *lock(&self.pending) = None;
            return Err(AuthError::Code("totp_expired"));
        };
        let _ = made;
        let Some(counter) = totp::verify(&secret, code, -1, totp::now()) else {
            return Err(AuthError::Code("wrong_code"));
        };
        let codes = totp::new_recovery_codes();
        let data = TotpData {
            secret,
            last: counter,
            recovery: codes.iter().map(|c| totp::recovery_hash(c)).collect(),
        };
        storage::write_atomic(&self.totp_path, &serde_json::to_vec(&data).unwrap_or_default())?;
        *lock(&self.totp) = Some(data);
        *lock(&self.pending) = None;
        Ok(codes)
    }

    /// Turn the second factor off: needs the password and a code (or a recovery code). Blocking.
    pub fn disable_totp(&self, current: &str, code: &str) -> Result<Vec<String>, AuthError> {
        if !self.totp_enabled() {
            return Err(AuthError::Code("totp_off"));
        }
        if !self.check(&self.username(), current) {
            return Err(AuthError::Code("wrong_password"));
        }
        if !self.check_code(code)? {
            return Err(AuthError::Code("wrong_code"));
        }
        remove_file(&self.totp_path)?;
        *lock(&self.totp) = None;
        Ok(Vec::new())
    }

    /// Remove the second factor (WEBUI_RESET_2FA); whether there was one.
    pub fn reset_totp(&self) -> io::Result<bool> {
        let had = self.totp_enabled();
        remove_file(&self.totp_path)?;
        *lock(&self.totp) = None;
        Ok(had)
    }

    /// Check an "Authorization: Bearer ..." header against METRICS_TOKEN (constant time).
    pub fn check_metrics_token(&self, header: &str) -> bool {
        match header.strip_prefix("Bearer ") {
            Some(token) if !self.metrics_token.is_empty() => same(token.trim().as_bytes(), &self.metrics_token),
            _ => false,
        }
    }

    /// Open a session and return its token; past MAX_SESSIONS the oldest ones end.
    pub fn new_session(&self) -> String {
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        sessions.retain(|_, (end, last)| *end > now && now.duration_since(*last) < SESSION_IDLE);
        while sessions.len() >= MAX_SESSIONS {
            let oldest = sessions.iter().min_by_key(|(_, (_, last))| *last).map(|(t, _)| t.clone());
            if let Some(token) = oldest {
                sessions.remove(&token);
            }
        }
        let token = random::token(SESSION_TOKEN_LENGTH);
        sessions.insert(token.clone(), (now + SESSION_LIFETIME, now));
        token
    }

    /// Whether a session token is known and neither expired nor idle; a valid one counts as used now.
    pub fn session_valid(&self, token: Option<&str>) -> bool {
        let Some(token) = token.filter(|t| !t.is_empty()) else {
            return false;
        };
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        match sessions.get_mut(token) {
            Some((end, last)) if *end > now && now.duration_since(*last) < SESSION_IDLE => {
                *last = now;
                true
            }
            Some(_) => {
                sessions.remove(token);
                false
            }
            None => false,
        }
    }

    /// Close a session.
    pub fn end_session(&self, token: Option<&str>) {
        if let Some(token) = token {
            lock(&self.sessions).remove(token);
        }
    }

    /// Close every session.
    pub fn end_all_sessions(&self) {
        lock(&self.sessions).clear();
    }

    /// Set or change the stored credentials. Blocking (scrypt, a write); the caller ends the sessions after.
    pub fn set_credentials(&self, username: &str, password: &str, current: &str) -> Result<Vec<String>, AuthError> {
        if self.source() == SOURCE_ENV {
            return Err(AuthError::Code("auth_from_env"));
        }
        if self.enabled() && !self.check(&self.username(), current) {
            return Err(AuthError::Code("wrong_password"));
        }
        let username = username.trim();
        if username.is_empty()
            || username.chars().count() > MAX_FIELD_LENGTH
            || username.contains(':')
            || !text::printable(username)
        {
            return Err(AuthError::Code("invalid_username"));
        }
        let length = password.chars().count();
        if !(MIN_PASSWORD_LENGTH..=MAX_FIELD_LENGTH).contains(&length) {
            return Err(AuthError::Code("password_too_short"));
        }
        let salt = random::bytes(16);
        let data = AuthFile {
            username: username.to_string(),
            salt: hex::encode(&salt),
            hash: hex::encode(hash_password(password, &salt)),
        };
        storage::write_atomic(&self.path, &serde_json::to_vec(&data).unwrap_or_default())?;
        *lock(&self.file) = Some(data);
        Ok(Vec::new())
    }

    /// The state as JSON, without any secret.
    pub fn status(&self) -> Value {
        json!({"enabled": self.enabled(), "source": self.source(), "username": self.username(), "totp": self.totp_enabled()})
    }
}

// ---------------------------
//   remove_file
// ---------------------------
/// Remove a file; a missing one is fine.
fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An environment of these pairs.
    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn environment_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(
            dir.path(),
            &env(&[("WEBUI_USERNAME", "bob"), ("WEBUI_PASSWORD", "secret-pass")]),
        );
        assert_eq!(store.source(), SOURCE_ENV);
        assert!(store.check("bob", "secret-pass"));
        assert!(!store.check("bob", "wrong"));
        assert!(!store.check("alice", "secret-pass"));
        assert!(store.check_basic("Basic Ym9iOnNlY3JldC1wYXNz"));
        assert!(!store.check_basic("Basic !!!"));
        assert!(!store.check_basic("Bearer x"));
        assert!(matches!(
            store.set_credentials("x", "yyyyyyyy", ""),
            Err(AuthError::Code("auth_from_env"))
        ));
    }

    #[test]
    fn file_credentials_and_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(dir.path(), &env(&[]));
        assert!(!store.enabled());
        assert!(!store.check("admin", "x"));
        assert!(matches!(
            store.set_credentials("a:b", "longenough", ""),
            Err(AuthError::Code("invalid_username"))
        ));
        assert!(matches!(
            store.set_credentials("me", "short", ""),
            Err(AuthError::Code("password_too_short"))
        ));
        store.set_credentials(" me ", "longenough", "").unwrap();
        assert_eq!(store.username(), "me");
        assert!(matches!(
            store.set_credentials("me", "another-one", "wrong"),
            Err(AuthError::Code("wrong_password"))
        ));
        let again = AuthStore::new(dir.path(), &env(&[]));
        assert!(again.check("me", "longenough"));
        let token = again.new_session();
        assert!(again.session_valid(Some(&token)));
        assert!(!again.session_valid(Some("nope")));
        assert!(!again.session_valid(None));
        again.end_session(Some(&token));
        assert!(!again.session_valid(Some(&token)));
        let token = again.new_session();
        again.end_all_sessions();
        assert!(!again.session_valid(Some(&token)));
        assert_eq!(again.status()["source"], "file");
    }

    #[test]
    fn second_factor() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(!store.check_code("123456").unwrap());
        assert!(matches!(
            store.confirm_totp("pass-word", "000000"),
            Err(AuthError::Code("totp_expired"))
        ));
        let secret = store.begin_totp().unwrap();
        let code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
        assert!(matches!(
            store.confirm_totp("bad", &code),
            Err(AuthError::Code("wrong_password"))
        ));
        let recovery = store.confirm_totp("pass-word", &code).unwrap();
        assert!(store.totp_enabled());
        assert!(!store.check_basic("Basic YWRtaW46cGFzcy13b3Jk"));
        assert!(matches!(store.begin_totp(), Err(AuthError::Code("totp_already_on"))));
        assert!(!store.check_code(&code).unwrap(), "the same code twice");
        assert!(store.check_code(&recovery[0]).unwrap());
        assert!(!store.check_code(&recovery[0]).unwrap(), "a recovery code once");
        let reread = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(reread.totp_enabled());
        assert!(matches!(
            store.disable_totp("pass-word", "000000"),
            Err(AuthError::Code("wrong_code"))
        ));
        store.disable_totp("pass-word", &recovery[1]).unwrap();
        assert!(!store.totp_enabled());
        assert!(matches!(
            store.disable_totp("pass-word", "1"),
            Err(AuthError::Code("totp_off"))
        ));
        std::fs::write(dir.path().join(TOTP_FILE), "broken").unwrap();
        let broken = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(broken.totp_enabled(), "a broken file fails closed");
        assert!(!broken.check_code("123456").unwrap());
        assert!(broken.reset_totp().unwrap());
        assert!(!broken.totp_enabled());
    }

    #[test]
    fn metrics_token() {
        let dir = tempfile::tempdir().unwrap();
        let short = AuthStore::new(dir.path(), &env(&[("METRICS_TOKEN", "short")]));
        assert!(short.metrics_token_short);
        assert!(!short.check_metrics_token("Bearer short"));
        let token = "a".repeat(30);
        let store = AuthStore::new(dir.path(), &env(&[("METRICS_TOKEN", &token)]));
        assert!(store.check_metrics_token(&format!("Bearer {token}")));
        assert!(!store.check_metrics_token("Bearer nope"));
    }
}
