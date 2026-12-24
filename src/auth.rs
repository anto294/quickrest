//! The people of the web UI, their passwords, second factors and roles, and the login
//! sessions (the gateway's).
//!
//! The main account is an admin. Its credentials come from WEBUI_USERNAME and
//! WEBUI_PASSWORD when the password variable is set; the web UI cannot change those.
//! Otherwise they are set in the web UI, and kept in auth.json (in the gateway's own folder)
//! as a scrypt hash, never as the password itself. Without either, the gateway asks for the
//! setup code of its log before anything else, and the credentials, once made, can be
//! changed but not removed.
//!
//! An admin adds more people in users.json: each with a password (scrypt too), roles
//! (roles.rs) and a second factor of their own. People of a single sign-on provider
//! (oidc.rs) and API tokens (tokens.rs) are not kept here: their sessions and requests
//! carry the same Identity.
//!
//! A login gives a random session token in an HttpOnly, SameSite=Strict cookie. Sessions
//! live in memory: a restart asks everyone to log in again. A session ends after
//! SESSION_IDLE without a request, or its lifetime after the login, and at once when an
//! admin changes the roles or the password of its person, or removes them. Scripts can
//! send HTTP Basic credentials instead, unless the person's second factor is on: a Basic
//! header cannot carry a one-time code.
//!
//! The main account's second factor lives in totp.json, so it works with credentials from
//! the environment too; the others' in users.json. It is turned on with the current password
//! and a first code; turning it off needs the password and a code (or a recovery code). An
//! admin can remove the second factor of another person, who lost the phone.
//! WEBUI_RESET_2FA=true removes the main account's at the start of the gateway, for whoever
//! can change the container's environment.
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
use crate::roles::{self, ADMIN};
use crate::{random, storage, text, totp};

/// The credentials made in the web UI.
pub const AUTH_FILE: &str = "auth.json";
/// The second factor.
pub const TOTP_FILE: &str = "totp.json";
/// The other people.
pub const USERS_FILE: &str = "users.json";
/// A pending second factor (shown, not yet confirmed with a code) is dropped after this long.
const TOTP_PENDING_LIFETIME: Duration = Duration::from_secs(600);
/// Wrong one-time codes of one account, after its right password, before its codes are refused.
pub const CODE_MAX_FAILURES: u32 = 5;
/// How long an account's one-time codes are refused the first time: twice as long each time
/// after, until a right code.
pub const CODE_LOCK: Duration = Duration::from_secs(15 * 60);
/// The longest an account's one-time codes are refused.
pub const CODE_LOCK_MAX: Duration = Duration::from_secs(24 * 3600);
/// The cost of a password's scrypt hash, as log2 of N (with r 8 and p 1): 128 MiB and a few
/// tenths of a second, the least OWASP asks of scrypt.
pub const SCRYPT_LOG_N: u8 = 17;
/// The cost of the hashes made before the cost was written next to them.
const SCRYPT_LOG_N_OLD: u8 = 14;
/// The cost of the hashes this build makes: SCRYPT_LOG_N, and little in the tests, which
/// hash hundreds of passwords.
const NEW_LOG_N: u8 = if cfg!(test) { 10 } else { SCRYPT_LOG_N };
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
/// The longest name of a person added by an admin.
pub const MAX_NAME: usize = 64;
/// People added at most.
pub const MAX_USERS: usize = 200;
/// Characters of a session token (6 bits each).
const SESSION_TOKEN_LENGTH: usize = 43;
/// A credentials file larger than this is broken.
const MAX_FILE: u64 = 64 * 1024;
/// users.json larger than this is broken.
const MAX_USERS_FILE: u64 = 4 * 1024 * 1024;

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
    /// A file could not be written.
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
//   Kind
// ---------------------------
/// Where an identity comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The main account (auth.json or the environment).
    Owner,
    /// A person of users.json.
    Local,
    /// A person of the single sign-on provider.
    Sso,
    /// An API token.
    Token,
    /// METRICS_TOKEN.
    Metrics,
}

// ---------------------------
//   Identity
// ---------------------------
/// Who sent a request: a name, where it comes from, the roles, and the plans a token is kept to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The name shown and audited.
    pub name: String,
    /// Where it comes from.
    pub kind: Kind,
    /// The roles (roles.rs).
    pub roles: Vec<String>,
    /// The plans a token is kept to; None: every plan.
    pub plans: Option<Vec<String>>,
    /// The provider's issuer and subject of a person of single sign-on, else empty.
    pub subject: String,
}

// ---------------------------
//   Identity impl
// ---------------------------
impl Identity {
    /// The main account.
    fn owner(name: &str) -> Self {
        Self {
            name: name.to_string(),
            kind: Kind::Owner,
            roles: vec![ADMIN.to_string()],
            plans: None,
            subject: String::new(),
        }
    }

    /// The name the core logs: a person of the provider or a token is marked, so it is never
    /// taken for a local person of the same name.
    pub fn audit_name(&self) -> String {
        match self.kind {
            Kind::Owner | Kind::Local => self.name.clone(),
            Kind::Sso => format!("sso:{}", self.name),
            Kind::Token => format!("token:{}", self.name),
            Kind::Metrics => "metrics".into(),
        }
    }

    /// Whether the identity may do what an admin does.
    pub fn is_admin(&self) -> bool {
        roles::allows(&self.roles, roles::Need::Admin)
    }

    /// Whether it has a password (and maybe a second factor) here.
    pub fn has_password(&self) -> bool {
        matches!(self.kind, Kind::Owner | Kind::Local)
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
    /// The cost the hash was made with (log2 of scrypt's N); absent in an older file.
    #[serde(default = "old_log_n")]
    log_n: u8,
}

/// The cost of a hash whose file does not say it.
fn old_log_n() -> u8 {
    SCRYPT_LOG_N_OLD
}

// ---------------------------
//   TotpData
// ---------------------------
/// A second factor: the secret, the counter of the last code used and the hashes of the unused recovery codes.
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
//   LocalUser
// ---------------------------
/// A person of users.json.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalUser {
    /// The name, to log in with.
    name: String,
    /// The roles.
    roles: Vec<String>,
    /// The salt, hex.
    salt: String,
    /// The scrypt hash of the password, hex.
    hash: String,
    /// The cost the hash was made with (log2 of scrypt's N); absent in an older file.
    #[serde(default = "old_log_n")]
    log_n: u8,
    /// The second factor, when it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    totp: Option<TotpData>,
    /// When the admin added them (Unix seconds).
    #[serde(default)]
    created: i64,
    /// Who added them.
    #[serde(default)]
    by: String,
}

// ---------------------------
//   UsersFile
// ---------------------------
/// users.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UsersFile {
    /// The people.
    users: Vec<LocalUser>,
}

// ---------------------------
//   Accounts
// ---------------------------
/// What the files hold, under one lock: a check and the write it leads to are one step.
struct Accounts {
    /// The credentials of auth.json.
    file: Option<AuthFile>,
    /// The main account's second factor, None when it is off.
    totp: Option<TotpData>,
    /// The other people.
    users: Vec<LocalUser>,
    /// users.json could not be read: nobody of it logs in, and it is never written over.
    users_broken: bool,
    /// name -> (secret, when it was made) of a second factor shown and not yet confirmed.
    pending: HashMap<String, (String, Instant)>,
    /// name -> the wrong one-time codes since the last right one (in memory: a restart forgets them).
    codes: HashMap<String, CodeFailures>,
}

// ---------------------------
//   Code
// ---------------------------
/// What a one-time code was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Right (and used up).
    Right,
    /// Wrong.
    Wrong,
    /// Not checked: the account's one-time codes are refused for now (CodeFailures).
    Locked,
}

// ---------------------------
//   CodeFailures
// ---------------------------
/// The wrong one-time codes of one account since its last right one.
///
/// Whoever sends them has the password already: the limit by address (LoginLimiter) does
/// not stop someone who changes address, and a code has six digits. Every CODE_MAX_FAILURES
/// wrong codes, the account's codes of six digits are refused for a while, twice as long
/// each time (CODE_LOCK to CODE_LOCK_MAX): a few guesses a day at most. A recovery code is
/// too long to guess and is checked all the same, so the owner is never locked out.
#[derive(Debug, Clone, Copy, Default)]
struct CodeFailures {
    /// Wrong codes since the last right one.
    count: u32,
    /// The codes of six digits are refused until then.
    until: Option<Instant>,
    /// A lock started that take_code_lock has not told yet: how long it lasts.
    untold: Option<Duration>,
}

// ---------------------------
//   CodeFailures impl
// ---------------------------
impl CodeFailures {
    /// Whether the codes of six digits are refused at now.
    fn locked(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Count a wrong code at now: every CODE_MAX_FAILURES, a lock starts.
    fn failed(&mut self, now: Instant) {
        self.count = self.count.saturating_add(1);
        if self.count.is_multiple_of(CODE_MAX_FAILURES) {
            let doublings = (self.count / CODE_MAX_FAILURES - 1).min(16);
            let lock = CODE_LOCK.saturating_mul(1 << doublings).min(CODE_LOCK_MAX);
            self.until = Some(now + lock);
            self.untold = Some(lock);
        }
    }
}

// ---------------------------
//   Session
// ---------------------------
/// A login.
struct Session {
    /// The end of its lifetime.
    end: Instant,
    /// The last request.
    last: Instant,
    /// Who.
    who: Identity,
    /// Until when a person of the provider who signed in again may do a protected operation.
    fresh_until: Option<Instant>,
}

// ---------------------------
//   hash_password
// ---------------------------
/// Hash a password with scrypt at the cost log_n (N 2^log_n, r 8, p 1; 2^17 is 128 MiB and
/// a few tenths of a second). A cost no build ever made (a file changed by hand) is taken
/// as the nearest one that was: the hash then matches nothing.
fn hash_password(password: &str, salt: &[u8], log_n: u8) -> [u8; 32] {
    let log_n = log_n.clamp(10, SCRYPT_LOG_N);
    let params = scrypt::Params::new(log_n, 8, 1).expect("valid scrypt parameters");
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
//   password_matches
// ---------------------------
/// Whether password hashes to hash (hex) with salt (hex) at the cost log_n; false for a broken pair.
fn password_matches(password: &str, salt: &str, hash: &str, log_n: u8) -> bool {
    let (Ok(salt), Ok(expected)) = (hex::decode(salt), hex::decode(hash)) else {
        return false;
    };
    same(&hash_password(password, &salt, log_n), &expected)
}

// ---------------------------
//   new_hash
// ---------------------------
/// A new salt and the hash of password with it, both hex, at the cost of this build.
fn new_hash(password: &str) -> (String, String) {
    let salt = random::bytes(16);
    (hex::encode(&salt), hex::encode(hash_password(password, &salt, NEW_LOG_N)))
}

// ---------------------------
//   password_ok
// ---------------------------
/// Whether a new password is long enough, and not too long.
fn password_ok(password: &str) -> bool {
    (MIN_PASSWORD_LENGTH..=MAX_FIELD_LENGTH).contains(&password.chars().count())
}

// ---------------------------
//   password_lengths
// ---------------------------
/// How many characters a password may have, as the page's text of a refused one takes it.
pub fn password_lengths() -> Value {
    json!({"min": MIN_PASSWORD_LENGTH, "max": MAX_FIELD_LENGTH})
}

// ---------------------------
//   name_ok
// ---------------------------
/// Whether a name of a person added by an admin is valid: letters, digits, ".", "_", "@", "-".
/// Not "." nor "..": in the address of a person a browser takes them as steps of the path, and
/// whoever has such a name could not be changed nor removed from the page.
pub fn name_ok(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.chars().count() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-'))
}

// ---------------------------
//   AuthStore
// ---------------------------
/// Check credentials, keep sessions, and change the people, their credentials and second factors.
pub struct AuthStore {
    /// auth.json.
    path: PathBuf,
    /// totp.json.
    totp_path: PathBuf,
    /// users.json.
    users_path: PathBuf,
    /// WEBUI_USERNAME (default admin).
    env_user: String,
    /// Whether WEBUI_PASSWORD is set.
    env_password: bool,
    /// A random salt for the environment's password, checked through scrypt like a stored one.
    env_salt: Vec<u8>,
    /// The hash of WEBUI_PASSWORD.
    env_hash: [u8; 32],
    /// A salt for a name nobody has: its check takes as long as a real one.
    dummy_salt: Vec<u8>,
    /// token -> session.
    sessions: Mutex<HashMap<String, Session>>,
    /// The files.
    accounts: Mutex<Accounts>,
    /// METRICS_TOKEN, empty when unset or too short.
    metrics_token: Vec<u8>,
    /// Whether METRICS_TOKEN is set but too short (logged at the start).
    pub metrics_token_short: bool,
}

// ---------------------------
//   AuthStore impl
// ---------------------------
impl AuthStore {
    /// Read the credentials from the environment or from auth.json, the people and the second factor, in folder.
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
            hash_password(password, &env_salt, NEW_LOG_N)
        };
        let token = env.get("METRICS_TOKEN").map_or("", String::as_str);
        let metrics_token = if token.len() >= MIN_METRICS_TOKEN {
            token.as_bytes().to_vec()
        } else {
            Vec::new()
        };
        let path = folder.join(AUTH_FILE);
        let totp_path = folder.join(TOTP_FILE);
        let users_path = folder.join(USERS_FILE);
        let (users, users_broken) = Self::load_users(&users_path);
        Self {
            accounts: Mutex::new(Accounts {
                file: Self::load(&path),
                totp: Self::load_totp(&totp_path),
                users,
                users_broken,
                pending: HashMap::new(),
                codes: HashMap::new(),
            }),
            path,
            totp_path,
            users_path,
            env_user: user.to_string(),
            env_password: !password.is_empty(),
            env_salt,
            env_hash,
            dummy_salt: random::bytes(16),
            sessions: Mutex::new(HashMap::new()),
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

    /// Read users.json: the people, and whether it is broken (then nobody of it logs in).
    ///
    /// A person with a role that is not one (a file changed by hand) keeps only the known roles,
    /// and one without any known role cannot log in.
    fn load_users(path: &Path) -> (Vec<LocalUser>, bool) {
        match storage::read_small(path, MAX_USERS_FILE) {
            Ok(None) => (Vec::new(), false),
            Ok(Some(data)) => match serde_json::from_slice::<UsersFile>(&data) {
                Ok(file) => (
                    file.users
                        .into_iter()
                        .map(|mut user| {
                            user.roles = roles::parse(user.roles.iter().map(String::as_str)).unwrap_or_default();
                            user
                        })
                        .collect(),
                    false,
                ),
                Err(_) => (Vec::new(), true),
            },
            Err(_) => (Vec::new(), true),
        }
    }

    /// Where the credentials come from.
    pub fn source(&self) -> &'static str {
        if self.env_password {
            SOURCE_ENV
        } else if lock(&self.accounts).file.is_some() {
            SOURCE_FILE
        } else {
            SOURCE_NONE
        }
    }

    /// Whether a login is needed.
    pub fn enabled(&self) -> bool {
        self.source() != SOURCE_NONE
    }

    /// The main account's username, or an empty string before the setup.
    pub fn username(&self) -> String {
        self.owner_name(&lock(&self.accounts))
    }

    /// The main account's username, with the files already locked.
    fn owner_name(&self, accounts: &Accounts) -> String {
        if self.env_password {
            return self.env_user.clone();
        }
        accounts.file.as_ref().map(|f| f.username.clone()).unwrap_or_default()
    }

    /// Whether name is the main account's (or, empty, nobody's).
    fn is_owner(&self, accounts: &Accounts, name: &str) -> bool {
        let owner = self.owner_name(accounts);
        !owner.is_empty() && owner == name
    }

    /// Whether users.json could not be read.
    pub fn users_broken(&self) -> bool {
        lock(&self.accounts).users_broken
    }

    /// The identity of the main account or a person of users.json, as they are now.
    pub fn identity(&self, name: &str) -> Option<Identity> {
        let accounts = lock(&self.accounts);
        if self.is_owner(&accounts, name) {
            return Some(Identity::owner(name));
        }
        accounts
            .users
            .iter()
            .find(|u| u.name == name && !u.roles.is_empty())
            .map(|u| Identity {
                name: u.name.clone(),
                kind: Kind::Local,
                roles: u.roles.clone(),
                plans: None,
                subject: String::new(),
            })
    }

    /// Who these credentials are, or None. One scrypt hash at this build's cost whatever is
    /// wrong, so the time taken tells nothing. Blocking.
    ///
    /// A hash kept at another cost (an older file) is made again at this build's with the
    /// password just proved right, so every stored hash reaches the cost as its owner logs
    /// in; a wrong password for such a hash costs a second, empty one, to take as long.
    pub fn login(&self, username: &str, password: &str) -> Option<Identity> {
        let (stored, owner) = {
            let accounts = lock(&self.accounts);
            if self.is_owner(&accounts, username) {
                match (&accounts.file, self.env_password) {
                    (_, true) => (None, true),
                    (Some(file), false) => (Some((file.salt.clone(), file.hash.clone(), file.log_n)), true),
                    (None, false) => (None, false),
                }
            } else {
                match accounts.users.iter().find(|u| u.name == username && !u.roles.is_empty()) {
                    Some(user) => (Some((user.salt.clone(), user.hash.clone(), user.log_n)), false),
                    None => (None, false),
                }
            }
        };
        let right = match &stored {
            Some((salt, hash, log_n)) => {
                let right = password_matches(password, salt, hash, *log_n);
                if right && *log_n != NEW_LOG_N {
                    self.rehash(username, password, hash);
                } else if *log_n != NEW_LOG_N {
                    let _ = hash_password(password, &self.dummy_salt, NEW_LOG_N);
                }
                right
            }
            None if owner => same(&hash_password(password, &self.env_salt, NEW_LOG_N), &self.env_hash),
            None => {
                let _ = hash_password(password, &self.dummy_salt, NEW_LOG_N);
                false
            }
        };
        if right { self.identity(username) } else { None }
    }

    /// Keep name's password, just proved right, hashed at this build's cost, when the hash
    /// kept is still old (the one checked). A write that fails changes nothing: the next
    /// login tries again.
    fn rehash(&self, name: &str, password: &str, old: &str) {
        let (salt, hash) = new_hash(password);
        let mut accounts = lock(&self.accounts);
        if self.is_owner(&accounts, name) {
            let Some(file) = accounts.file.as_ref().filter(|file| file.hash == old) else {
                return;
            };
            let data = AuthFile {
                username: file.username.clone(),
                salt,
                hash,
                log_n: NEW_LOG_N,
            };
            if storage::write_atomic(&self.path, &serde_json::to_vec(&data).unwrap_or_default()).is_ok() {
                accounts.file = Some(data);
            }
            return;
        }
        let before = accounts.users.clone();
        let Some(user) = accounts.users.iter_mut().find(|u| u.name == name && u.hash == old) else {
            return;
        };
        (user.salt, user.hash, user.log_n) = (salt, hash, NEW_LOG_N);
        if self.save_users(&accounts).is_err() {
            accounts.users = before;
        }
    }

    /// Whether the credentials are right. Blocking (scrypt).
    pub fn check(&self, username: &str, password: &str) -> bool {
        self.login(username, password).is_some()
    }

    /// Who an "Authorization: Basic ..." header is; never someone whose second factor is on,
    /// nor credentials without the ":" between name and password (RFC 7617). Blocking.
    pub fn check_basic(&self, header: &str) -> Option<Identity> {
        let encoded = header.strip_prefix("Basic ")?;
        let decoded = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
        let text = String::from_utf8(decoded).ok()?;
        let (username, password) = text.split_once(':')?;
        let who = self.login(username, password)?;
        (!self.totp_enabled(&who.name)).then_some(who)
    }

    /// Whether name's login needs a one-time code too.
    pub fn totp_enabled(&self, name: &str) -> bool {
        let accounts = lock(&self.accounts);
        if self.is_owner(&accounts, name) {
            return accounts.totp.is_some();
        }
        accounts.users.iter().any(|u| u.name == name && u.totp.is_some())
    }

    /// The second factor of name, to read or change, with the files locked.
    fn totp_of<'a>(&self, accounts: &'a mut Accounts, name: &str) -> Option<&'a mut Option<TotpData>> {
        if self.is_owner(accounts, name) {
            return Some(&mut accounts.totp);
        }
        accounts.users.iter_mut().find(|u| u.name == name).map(|u| &mut u.totp)
    }

    /// Write the second factor of name (totp.json for the main account, users.json for the others).
    fn save_totp(&self, accounts: &Accounts, name: &str) -> io::Result<()> {
        if self.is_owner(accounts, name) {
            return match &accounts.totp {
                Some(data) => storage::write_atomic(&self.totp_path, &serde_json::to_vec(data).unwrap_or_default()),
                None => remove_file(&self.totp_path),
            };
        }
        self.save_users(accounts)
    }

    /// Write users.json; never over a broken one.
    fn save_users(&self, accounts: &Accounts) -> io::Result<()> {
        if accounts.users_broken {
            return Err(io::Error::other(format!("{USERS_FILE} is broken: fix or remove it by hand")));
        }
        let file = UsersFile {
            users: accounts.users.clone(),
        };
        storage::write_atomic(&self.users_path, &serde_json::to_vec(&file).unwrap_or_default())
    }

    /// Whether a one-time code (or an unused recovery code) of name is right; uses it up. Blocking (writes a file).
    ///
    /// Wrong, never an error, when the second factor is off: callers ask only when it is on.
    /// Call it only after the account's right password: its wrong codes are counted, and
    /// after CODE_MAX_FAILURES the codes of six digits are refused for a while (Locked),
    /// while a recovery code is still checked. take_code_lock tells when that starts.
    pub fn check_code(&self, name: &str, code: &str) -> io::Result<Code> {
        let now = Instant::now();
        let mut accounts = lock(&self.accounts);
        let timed = code.chars().filter(|c| !c.is_whitespace()).count() == totp::DIGITS;
        if timed && accounts.codes.get(name).is_some_and(|failures| failures.locked(now)) {
            return Ok(Code::Locked);
        }
        let Some(Some(data)) = self.totp_of(&mut accounts, name) else {
            return Ok(Code::Wrong);
        };
        if data.secret.is_empty() {
            return Ok(Code::Wrong);
        }
        let right = if let Some(counter) = totp::verify(&data.secret, code, data.last, totp::now()) {
            data.last = counter;
            true
        } else {
            let wanted = totp::recovery_hash(code);
            match data.recovery.iter().position(|h| same(h.as_bytes(), wanted.as_bytes())) {
                Some(index) if !code.trim().is_empty() => {
                    data.recovery.remove(index);
                    true
                }
                _ => false,
            }
        };
        if right {
            accounts.codes.remove(name);
            self.save_totp(&accounts, name)?;
            return Ok(Code::Right);
        }
        accounts.codes.entry(name.to_string()).or_default().failed(now);
        Ok(Code::Wrong)
    }

    /// How long name's one-time codes are refused from now, when the last wrong code started
    /// that: told once, for the audit.
    pub fn take_code_lock(&self, name: &str) -> Option<Duration> {
        lock(&self.accounts).codes.get_mut(name)?.untold.take()
    }

    /// Make a new secret for name to show (not yet in force), and return it.
    pub fn begin_totp(&self, name: &str) -> Result<String, AuthError> {
        if self.totp_enabled(name) {
            return Err(AuthError::Code("totp_already_on"));
        }
        let secret = totp::new_secret();
        lock(&self.accounts)
            .pending
            .insert(name.to_string(), (secret.clone(), Instant::now()));
        Ok(secret)
    }

    /// Turn name's second factor on with the secret shown: needs the password and a code of it. Blocking.
    ///
    /// Returns the recovery codes, shown once; only their hashes are kept.
    pub fn confirm_totp(&self, name: &str, current: &str, code: &str) -> Result<Vec<String>, AuthError> {
        if self.totp_enabled(name) {
            return Err(AuthError::Code("totp_already_on"));
        }
        if !self.check(name, current) {
            return Err(AuthError::Code("wrong_password"));
        }
        let mut accounts = lock(&self.accounts);
        let pending = accounts.pending.remove(name);
        let Some((secret, made)) = pending.filter(|(_, made)| made.elapsed() <= TOTP_PENDING_LIFETIME) else {
            return Err(AuthError::Code("totp_expired"));
        };
        let Some(counter) = totp::verify(&secret, code, -1, totp::now()) else {
            accounts.pending.insert(name.to_string(), (secret, made));
            return Err(AuthError::Code("wrong_code"));
        };
        let codes = totp::new_recovery_codes();
        let data = TotpData {
            secret,
            last: counter,
            recovery: codes.iter().map(|c| totp::recovery_hash(c)).collect(),
        };
        let Some(slot) = self.totp_of(&mut accounts, name) else {
            return Err(AuthError::Code("not_found"));
        };
        *slot = Some(data);
        if let Err(err) = self.save_totp(&accounts, name) {
            if let Some(slot) = self.totp_of(&mut accounts, name) {
                *slot = None;
            }
            return Err(err.into());
        }
        Ok(codes)
    }

    /// Turn name's second factor off: needs the password and a code (or a recovery code). Blocking.
    pub fn disable_totp(&self, name: &str, current: &str, code: &str) -> Result<Vec<String>, AuthError> {
        if !self.totp_enabled(name) {
            return Err(AuthError::Code("totp_off"));
        }
        if !self.check(name, current) {
            return Err(AuthError::Code("wrong_password"));
        }
        match self.check_code(name, code)? {
            Code::Right => {}
            Code::Wrong => return Err(AuthError::Code("wrong_code")),
            Code::Locked => return Err(AuthError::Code("code_locked")),
        }
        self.remove_totp(name)?;
        Ok(Vec::new())
    }

    /// Remove name's second factor (an admin's, for a lost phone; WEBUI_RESET_2FA for the main account); whether there was one.
    pub fn remove_totp(&self, name: &str) -> io::Result<bool> {
        let mut accounts = lock(&self.accounts);
        let Some(slot) = self.totp_of(&mut accounts, name) else {
            return Ok(false);
        };
        let had = slot.take();
        accounts.codes.remove(name);
        if let Err(err) = self.save_totp(&accounts, name) {
            if let Some(slot) = self.totp_of(&mut accounts, name) {
                *slot = had;
            }
            return Err(err);
        }
        Ok(had.is_some())
    }

    /// Remove the main account's second factor (WEBUI_RESET_2FA); whether there was one.
    pub fn reset_totp(&self) -> io::Result<bool> {
        let mut accounts = lock(&self.accounts);
        let had = accounts.totp.take().is_some();
        remove_file(&self.totp_path)?;
        accounts.pending.clear();
        Ok(had)
    }

    /// Check an "Authorization: Bearer ..." header against METRICS_TOKEN (constant time).
    pub fn check_metrics_token(&self, header: &str) -> bool {
        match header.strip_prefix("Bearer ") {
            Some(token) if !self.metrics_token.is_empty() => same(token.trim().as_bytes(), &self.metrics_token),
            _ => false,
        }
    }

    /// Open a session of who for lifetime (at most SESSION_LIFETIME) and return its token;
    /// past MAX_SESSIONS the oldest ones end.
    pub fn new_session(&self, who: Identity, lifetime: Duration) -> String {
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        sessions.retain(|_, s| s.end > now && now.duration_since(s.last) < SESSION_IDLE);
        while sessions.len() >= MAX_SESSIONS {
            let oldest = sessions.iter().min_by_key(|(_, s)| s.last).map(|(t, _)| t.clone());
            if let Some(token) = oldest {
                sessions.remove(&token);
            }
        }
        let token = random::token(SESSION_TOKEN_LENGTH);
        sessions.insert(
            token.clone(),
            Session {
                end: now + lifetime.min(SESSION_LIFETIME),
                last: now,
                who,
                fresh_until: None,
            },
        );
        token
    }

    /// Who a session token belongs to, when it is known and neither expired nor idle; it counts as used now.
    pub fn session(&self, token: Option<&str>) -> Option<Identity> {
        let token = token.filter(|t| !t.is_empty())?;
        let now = Instant::now();
        let mut sessions = lock(&self.sessions);
        match sessions.get_mut(token) {
            Some(session) if session.end > now && now.duration_since(session.last) < SESSION_IDLE => {
                session.last = now;
                Some(session.who.clone())
            }
            Some(_) => {
                sessions.remove(token);
                None
            }
            None => None,
        }
    }

    /// Whether a session token is known and neither expired nor idle; a valid one counts as used now.
    pub fn session_valid(&self, token: Option<&str>) -> bool {
        self.session(token).is_some()
    }

    /// Let the session do protected operations for a while (a person of the provider signed in again).
    pub fn set_fresh(&self, token: &str, until: Instant) -> bool {
        lock(&self.sessions).get_mut(token).is_some_and(|s| {
            s.fresh_until = Some(until);
            true
        })
    }

    /// Until when the session may do protected operations without signing in again (people of the provider).
    pub fn fresh_until(&self, token: Option<&str>) -> Option<Instant> {
        let token = token?;
        lock(&self.sessions)
            .get(token)
            .and_then(|s| s.fresh_until)
            .filter(|until| *until > Instant::now())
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

    /// Close the sessions of a person (of kind), but keep: their roles or password changed, or they were removed.
    pub fn end_sessions_of(&self, kind: Kind, name: &str, keep: Option<&str>) {
        lock(&self.sessions).retain(|token, s| Some(token.as_str()) == keep || s.who.kind != kind || s.who.name != name);
    }

    /// Close every session of these kinds, but keep: the provider or its rules changed, or passwords were turned off.
    pub fn end_sessions_of_kinds(&self, kinds: &[Kind], keep: Option<&str>) {
        lock(&self.sessions).retain(|token, s| Some(token.as_str()) == keep || !kinds.contains(&s.who.kind));
    }

    /// The open sessions: who, where from, since when and the last request (seconds ago).
    pub fn sessions(&self) -> Vec<Value> {
        let now = Instant::now();
        let mut list: Vec<Value> = lock(&self.sessions)
            .values()
            .filter(|s| s.end > now && now.duration_since(s.last) < SESSION_IDLE)
            .map(|s| json!({"name": s.who.name, "kind": s.who.kind, "idle": now.duration_since(s.last).as_secs()}))
            .collect();
        list.sort_by_key(|v| v["idle"].as_u64());
        list
    }

    /// Set or change the main account's credentials; an empty password keeps the current one (a
    /// new name alone). Blocking (scrypt, a write); the caller ends the sessions after.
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
        // The current one was just proved; at the first setup there is none, and it is empty.
        let password = if password.is_empty() { current } else { password };
        if !password_ok(password) {
            return Err(AuthError::Code("password_too_short"));
        }
        let (salt, hash) = new_hash(password);
        let data = AuthFile {
            username: username.to_string(),
            salt,
            hash,
            log_n: NEW_LOG_N,
        };
        let mut accounts = lock(&self.accounts);
        if accounts.users.iter().any(|u| u.name.eq_ignore_ascii_case(username)) {
            return Err(AuthError::Code("user_exists"));
        }
        storage::write_atomic(&self.path, &serde_json::to_vec(&data).unwrap_or_default())?;
        accounts.file = Some(data);
        Ok(Vec::new())
    }

    /// Give the main account another password, for root on this machine when the old one is lost
    /// (gateway/terminal.rs). Blocking (scrypt, a write); the caller ends the sessions after.
    pub fn recover_password(&self, password: &str) -> Result<(), AuthError> {
        if self.source() == SOURCE_ENV {
            return Err(AuthError::Code("auth_from_env"));
        }
        if !password_ok(password) {
            return Err(AuthError::Code("password_too_short"));
        }
        let (salt, hash) = new_hash(password);
        let mut accounts = lock(&self.accounts);
        let Some(username) = accounts.file.as_ref().map(|file| file.username.clone()) else {
            return Err(AuthError::Code("setup_required"));
        };
        let data = AuthFile {
            username,
            salt,
            hash,
            log_n: NEW_LOG_N,
        };
        storage::write_atomic(&self.path, &serde_json::to_vec(&data).unwrap_or_default())?;
        accounts.file = Some(data);
        Ok(())
    }

    /// Change the password of a person of users.json, who knows the current one. Blocking.
    pub fn set_password(&self, name: &str, current: &str, password: &str) -> Result<(), AuthError> {
        if !self.check(name, current) {
            return Err(AuthError::Code("wrong_password"));
        }
        self.change_user(name, None, Some(password))
    }

    /// The people of users.json, without any secret.
    pub fn users(&self) -> Vec<Value> {
        lock(&self.accounts)
            .users
            .iter()
            .map(|u| json!({"name": u.name, "roles": u.roles, "totp": u.totp.is_some(), "created": u.created, "by": u.by}))
            .collect()
    }

    /// Add a person with a first password and roles. Blocking (scrypt, a write).
    pub fn add_user(&self, name: &str, password: &str, roles: &[String], by: &str) -> Result<(), AuthError> {
        let name = name.trim();
        if !name_ok(name) {
            return Err(AuthError::Code("invalid_username"));
        }
        if !password_ok(password) {
            return Err(AuthError::Code("password_too_short"));
        }
        let roles = roles::parse(roles.iter().map(String::as_str)).ok_or(AuthError::Code("roles_invalid"))?;
        let (salt, hash) = new_hash(password);
        let user = LocalUser {
            name: name.to_string(),
            roles,
            salt,
            hash,
            log_n: NEW_LOG_N,
            totp: None,
            created: totp::now(),
            by: by.to_string(),
        };
        let mut accounts = lock(&self.accounts);
        if accounts.users_broken {
            return Err(AuthError::Code("users_file_broken"));
        }
        let owner = self.owner_name(&accounts);
        if owner.eq_ignore_ascii_case(name) || accounts.users.iter().any(|u| u.name.eq_ignore_ascii_case(name)) {
            return Err(AuthError::Code("user_exists"));
        }
        if accounts.users.len() >= MAX_USERS {
            return Err(AuthError::Code("too_many_users"));
        }
        accounts.users.push(user);
        if let Err(err) = self.save_users(&accounts) {
            accounts.users.pop();
            return Err(err.into());
        }
        Ok(())
    }

    /// Change the roles or the password of a person of users.json. Blocking (scrypt, a write);
    /// the caller ends their sessions after.
    pub fn change_user(&self, name: &str, roles: Option<&[String]>, password: Option<&str>) -> Result<(), AuthError> {
        let roles = match roles {
            Some(list) => Some(roles::parse(list.iter().map(String::as_str)).ok_or(AuthError::Code("roles_invalid"))?),
            None => None,
        };
        let hashed = match password {
            Some(password) if !password_ok(password) => return Err(AuthError::Code("password_too_short")),
            Some(password) => Some(new_hash(password)),
            None => None,
        };
        let mut accounts = lock(&self.accounts);
        if accounts.users_broken {
            return Err(AuthError::Code("users_file_broken"));
        }
        let before = accounts.users.clone();
        let Some(user) = accounts.users.iter_mut().find(|u| u.name == name) else {
            return Err(AuthError::Code("not_found"));
        };
        if let Some(roles) = roles {
            user.roles = roles;
        }
        if let Some((salt, hash)) = hashed {
            (user.salt, user.hash, user.log_n) = (salt, hash, NEW_LOG_N);
        }
        if let Err(err) = self.save_users(&accounts) {
            accounts.users = before;
            return Err(err.into());
        }
        Ok(())
    }

    /// Remove a person of users.json; the caller ends their sessions after.
    pub fn remove_user(&self, name: &str) -> Result<(), AuthError> {
        let mut accounts = lock(&self.accounts);
        if accounts.users_broken {
            return Err(AuthError::Code("users_file_broken"));
        }
        let before = accounts.users.clone();
        accounts.users.retain(|u| u.name != name);
        if accounts.users.len() == before.len() {
            return Err(AuthError::Code("not_found"));
        }
        if let Err(err) = self.save_users(&accounts) {
            accounts.users = before;
            return Err(err.into());
        }
        Ok(())
    }

    /// The state as JSON, without any secret: for who, their name, kind, roles and second factor.
    pub fn status(&self, who: Option<&Identity>) -> Value {
        let mut status = json!({"enabled": self.enabled(), "source": self.source(), "username": "", "totp": false});
        if let Some(who) = who {
            status["username"] = json!(who.name);
            status["kind"] = json!(who.kind);
            status["roles"] = json!(who.roles);
            status["totp"] = json!(who.has_password() && self.totp_enabled(&who.name));
        }
        status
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

    /// The main account as a session's identity.
    fn owner(name: &str) -> Identity {
        Identity::owner(name)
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
        assert_eq!(store.check_basic("Basic Ym9iOnNlY3JldC1wYXNz"), Some(owner("bob")));
        assert!(store.check_basic("Basic !!!").is_none());
        assert!(store.check_basic("Bearer x").is_none());
        // "bob" alone: no ":" and so no password, refused before any check.
        assert!(store.check_basic("Basic Ym9i").is_none());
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
        assert!(!store.check("", "x"));
        assert!(matches!(
            store.set_credentials("a:b", "longenough", ""),
            Err(AuthError::Code("invalid_username"))
        ));
        assert!(matches!(
            store.set_credentials("me", "short", ""),
            Err(AuthError::Code("password_too_short"))
        ));
        assert!(matches!(
            store.set_credentials("me", "", ""),
            Err(AuthError::Code("password_too_short")),
        ));
        assert!(matches!(
            store.set_credentials("me", &"x".repeat(257), ""),
            Err(AuthError::Code("password_too_short")),
        ));
        assert_eq!(password_lengths(), json!({"min": 8, "max": 256}));
        store.set_credentials(" you ", "longenough", "").unwrap();
        // A new name alone: the password stays.
        store.set_credentials(" me ", "", "longenough").unwrap();
        assert!(store.check("me", "longenough") && !store.check("you", "longenough"));
        assert_eq!(store.username(), "me");
        assert!(matches!(
            store.set_credentials("me", "another-one", "wrong"),
            Err(AuthError::Code("wrong_password"))
        ));
        let again = AuthStore::new(dir.path(), &env(&[]));
        assert!(again.check("me", "longenough"));
        let token = again.new_session(owner("me"), SESSION_LIFETIME);
        assert_eq!(again.session(Some(&token)), Some(owner("me")));
        assert!(!again.session_valid(Some("nope")));
        assert!(!again.session_valid(None));
        again.end_session(Some(&token));
        assert!(!again.session_valid(Some(&token)));
        let token = again.new_session(owner("me"), SESSION_LIFETIME);
        assert_eq!(again.sessions().len(), 1);
        assert!(again.fresh_until(Some(&token)).is_none());
        assert!(again.set_fresh(&token, Instant::now() + Duration::from_secs(60)));
        assert!(again.fresh_until(Some(&token)).is_some());
        again.end_all_sessions();
        assert!(!again.session_valid(Some(&token)));
        assert_eq!(again.status(None)["source"], "file");
        assert_eq!(again.status(None)["username"], "");
        assert_eq!(again.status(Some(&owner("me")))["roles"], json!(["admin"]));
    }

    #[test]
    fn people_and_roles() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        let viewer = vec!["viewer".to_string()];
        assert!(matches!(
            store.add_user("a b", "longenough", &viewer, "admin"),
            Err(AuthError::Code("invalid_username"))
        ));
        assert!(matches!(
            store.add_user("..", "longenough", &viewer, "admin"),
            Err(AuthError::Code("invalid_username"))
        ));
        assert!(!name_ok(".") && !name_ok("") && name_ok("a..b") && name_ok("anna.b"));
        assert!(matches!(
            store.add_user("Admin", "longenough", &viewer, "admin"),
            Err(AuthError::Code("user_exists"))
        ));
        assert!(matches!(
            store.add_user("anna", "longenough", &["root".to_string()], "admin"),
            Err(AuthError::Code("roles_invalid"))
        ));
        assert!(matches!(
            store.add_user("anna", "short", &viewer, "admin"),
            Err(AuthError::Code("password_too_short"))
        ));
        store.add_user("anna", "longenough", &viewer, "admin").unwrap();
        assert!(matches!(
            store.add_user("ANNA", "longenough", &viewer, "admin"),
            Err(AuthError::Code("user_exists"))
        ));
        let anna = store.login("anna", "longenough").unwrap();
        assert_eq!((anna.kind, anna.roles.clone()), (Kind::Local, viewer.clone()));
        assert!(!anna.is_admin());
        assert_eq!(anna.audit_name(), "anna");
        assert!(store.login("anna", "wrong-one").is_none());
        assert!(store.login("nobody", "longenough").is_none());
        // anna:longenough
        assert_eq!(
            store.check_basic("Basic YW5uYTpsb25nZW5vdWdo").map(|w| w.name),
            Some("anna".into())
        );

        let session = store.new_session(anna.clone(), SESSION_LIFETIME);
        let other = store.new_session(anna, SESSION_LIFETIME);
        store
            .change_user("anna", Some(&["operator".to_string(), "restorer".to_string()]), None)
            .unwrap();
        store.end_sessions_of(Kind::Local, "anna", Some(&other));
        assert!(!store.session_valid(Some(&session)));
        assert!(store.session_valid(Some(&other)));
        assert_eq!(store.identity("anna").unwrap().roles, ["operator", "restorer"]);
        assert!(matches!(
            store.change_user("anna", Some(&[]), None),
            Err(AuthError::Code("roles_invalid"))
        ));
        assert!(matches!(
            store.change_user("zed", None, Some("longenough")),
            Err(AuthError::Code("not_found"))
        ));
        assert!(matches!(
            store.set_password("anna", "wrong", "new-password"),
            Err(AuthError::Code("wrong_password"))
        ));
        store.set_password("anna", "longenough", "new-password").unwrap();

        // Her own second factor, removed by an admin.
        let secret = store.begin_totp("anna").unwrap();
        let code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
        store.confirm_totp("anna", "new-password", &code).unwrap();
        assert!(store.totp_enabled("anna"));
        assert!(!store.totp_enabled("admin"));
        assert!(store.check_basic("Basic YW5uYTpuZXctcGFzc3dvcmQ=").is_none());
        let reread = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(reread.totp_enabled("anna"));
        assert_eq!(reread.users()[0]["totp"], true);
        assert!(reread.remove_totp("anna").unwrap());
        assert!(!reread.totp_enabled("anna"));
        assert!(!reread.remove_totp("nobody").unwrap());

        reread.remove_user("anna").unwrap();
        assert!(matches!(reread.remove_user("anna"), Err(AuthError::Code("not_found"))));
        assert!(reread.identity("anna").is_none());

        // A broken file: nobody of it logs in, and it is never written over.
        std::fs::write(dir.path().join(USERS_FILE), "{broken").unwrap();
        let broken = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(broken.users_broken());
        assert!(matches!(
            broken.add_user("bo", "longenough", &viewer, "admin"),
            Err(AuthError::Code("users_file_broken"))
        ));
        assert_eq!(std::fs::read_to_string(dir.path().join(USERS_FILE)).unwrap(), "{broken");
    }

    #[test]
    fn second_factor() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert_eq!(store.check_code("admin", "123456").unwrap(), Code::Wrong);
        assert!(matches!(
            store.confirm_totp("admin", "pass-word", "000000"),
            Err(AuthError::Code("totp_expired"))
        ));
        let secret = store.begin_totp("admin").unwrap();
        let code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
        assert!(matches!(
            store.confirm_totp("admin", "bad", &code),
            Err(AuthError::Code("wrong_password"))
        ));
        assert!(matches!(
            store.confirm_totp("admin", "pass-word", "000000"),
            Err(AuthError::Code("wrong_code"))
        ));
        let recovery = store.confirm_totp("admin", "pass-word", &code).unwrap();
        assert!(store.totp_enabled("admin"));
        assert!(store.check_basic("Basic YWRtaW46cGFzcy13b3Jk").is_none());
        assert!(matches!(store.begin_totp("admin"), Err(AuthError::Code("totp_already_on"))));
        assert_eq!(store.check_code("admin", &code).unwrap(), Code::Wrong, "the same code twice");
        assert_eq!(store.check_code("admin", &recovery[0]).unwrap(), Code::Right);
        assert_eq!(
            store.check_code("admin", &recovery[0]).unwrap(),
            Code::Wrong,
            "a recovery code once"
        );
        let reread = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(reread.totp_enabled("admin"));
        // After CODE_MAX_FAILURES wrong codes the codes of six digits are refused, whoever
        // sends them, and it is told once; a recovery code is still checked, and ends it.
        for _ in 1..CODE_MAX_FAILURES {
            assert_eq!(reread.check_code("admin", "000000").unwrap(), Code::Wrong);
            assert_eq!(reread.take_code_lock("admin"), None);
        }
        assert_eq!(reread.check_code("admin", "000000").unwrap(), Code::Wrong);
        assert_eq!(reread.take_code_lock("admin"), Some(CODE_LOCK));
        assert_eq!(reread.take_code_lock("admin"), None);
        let now = totp::code_at(&secret, totp::now() / totp::STEP + 1).unwrap();
        assert_eq!(reread.check_code("admin", &now).unwrap(), Code::Locked);
        assert_eq!(reread.check_code("admin", " 000 000 ").unwrap(), Code::Locked);
        assert!(matches!(
            reread.disable_totp("admin", "pass-word", "000000"),
            Err(AuthError::Code("code_locked"))
        ));
        assert_eq!(reread.check_code("admin", "not-a-code").unwrap(), Code::Wrong);
        assert_eq!(reread.check_code("admin", &recovery[2]).unwrap(), Code::Right);
        assert_eq!(reread.check_code("admin", "000000").unwrap(), Code::Wrong);
        // Each lock lasts twice the one before, up to a day.
        let mut failures = CodeFailures::default();
        let start = Instant::now();
        let mut locks = Vec::new();
        for _ in 0..CODE_MAX_FAILURES * 9 {
            failures.failed(start);
            locks.extend(failures.untold.take());
        }
        assert_eq!(locks[..3], [CODE_LOCK, CODE_LOCK * 2, CODE_LOCK * 4]);
        assert_eq!(locks[8], CODE_LOCK_MAX);
        assert!(failures.locked(start + CODE_LOCK_MAX / 2));
        assert!(!failures.locked(start + CODE_LOCK_MAX));
        assert!(matches!(
            store.disable_totp("admin", "pass-word", "000000"),
            Err(AuthError::Code("wrong_code"))
        ));
        store.disable_totp("admin", "pass-word", &recovery[1]).unwrap();
        assert!(!store.totp_enabled("admin"));
        assert!(matches!(
            store.disable_totp("admin", "pass-word", "1"),
            Err(AuthError::Code("totp_off"))
        ));
        std::fs::write(dir.path().join(TOTP_FILE), "broken").unwrap();
        let broken = AuthStore::new(dir.path(), &env(&[("WEBUI_PASSWORD", "pass-word")]));
        assert!(broken.totp_enabled("admin"), "a broken file fails closed");
        assert_eq!(broken.check_code("admin", "123456").unwrap(), Code::Wrong);
        assert!(broken.reset_totp().unwrap());
        assert!(!broken.totp_enabled("admin"));
    }

    /// The hashes of an older file (made at the old cost, which the file does not say) still
    /// log in, and are made again at this build's cost by the first right password.
    #[test]
    fn old_hashes_are_made_again_at_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let old = |password: &str| {
            let salt = random::bytes(16);
            (
                hex::encode(&salt),
                hex::encode(hash_password(password, &salt, SCRYPT_LOG_N_OLD)),
            )
        };
        let (salt, hash) = old("owner-pass");
        std::fs::write(
            dir.path().join(AUTH_FILE),
            json!({"username": "me", "salt": salt, "hash": hash}).to_string(),
        )
        .unwrap();
        let (anna_salt, anna_hash) = old("anna-pass");
        std::fs::write(
            dir.path().join(USERS_FILE),
            json!({"users": [{"name": "anna", "roles": ["viewer"], "salt": anna_salt, "hash": anna_hash}]}).to_string(),
        )
        .unwrap();
        let store = AuthStore::new(dir.path(), &env(&[]));
        let kept = |file: &str| -> Value { serde_json::from_slice(&std::fs::read(dir.path().join(file)).unwrap()).unwrap() };
        // A wrong password changes nothing.
        assert!(store.login("me", "nope").is_none());
        assert!(store.login("anna", "nope").is_none());
        assert_eq!(kept(AUTH_FILE)["hash"], json!(hash));
        assert!(kept(AUTH_FILE).get("log_n").is_none());
        // A right one logs in, and the hash is kept at this build's cost from then on.
        assert_eq!(store.login("me", "owner-pass").unwrap().name, "me");
        assert_eq!(store.login("anna", "anna-pass").unwrap().roles, ["viewer"]);
        assert_eq!(kept(AUTH_FILE)["log_n"], json!(NEW_LOG_N));
        assert_ne!(kept(AUTH_FILE)["hash"], json!(hash));
        assert_eq!(kept(USERS_FILE)["users"][0]["log_n"], json!(NEW_LOG_N));
        assert_ne!(kept(USERS_FILE)["users"][0]["hash"], json!(anna_hash));
        let again = AuthStore::new(dir.path(), &env(&[]));
        assert!(again.login("me", "owner-pass").is_some());
        assert!(again.login("anna", "anna-pass").is_some());
        assert!(again.login("anna", "owner-pass").is_none());
        // What a release hashes with: OWASP's least for scrypt (N 2^17, r 8, p 1).
        assert_eq!(SCRYPT_LOG_N, 17);
        // A cost changed by hand in the file matches nothing, and asks for no more memory.
        let (salt, hash) = old("owner-pass");
        std::fs::write(
            dir.path().join(AUTH_FILE),
            json!({"username": "me", "salt": salt, "hash": hash, "log_n": 40}).to_string(),
        )
        .unwrap();
        assert!(AuthStore::new(dir.path(), &env(&[])).login("me", "owner-pass").is_none());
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
