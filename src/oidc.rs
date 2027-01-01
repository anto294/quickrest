//! Single sign-on with OpenID Connect: people log in at the company's provider (Keycloak,
//! Authentik, Authelia, Entra ID, Okta, Google...), and their groups there give their roles here.
//!
//! The authorization code flow with PKCE, the gateway as a confidential client (a client
//! secret; a public client without one works too). The ID token comes straight from the
//! provider's token endpoint over TLS, and is checked anyway: its signature with the
//! provider's published keys (RS256/384/512, PS256/384/512, ES256/384, EdDSA; never "none"
//! nor a shared secret), its issuer, audience, time and the nonce of this login. The state
//! of a login is bound to the browser that started it by a short cookie, and used once.
//!
//! Roles come from rules: a group of the provider (the groups claim, read from the ID token,
//! else from the userinfo endpoint) or a person (by username or email) gives roles. Someone
//! no rule matches is refused: a provider shared with other applications lets nobody in
//! by default.
//!
//! A protected operation (a key, the people, the tokens) asks a person of the provider to
//! sign in there again (prompt=login, max_age=0): the session may do them for FRESH_FOR.
//!
//! The settings come from the environment (OIDC_ISSUER and the others: then the page shows
//! them and cannot change them) or from the page (oidc.json in the gateway's folder, its
//! client secret with it, readable by the gateway only).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aws_lc_rs::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, header};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::auth::{Identity, Kind};
use crate::consts::Env;
use crate::{certs, random, roles, storage, text};

/// The settings made in the page.
pub const OIDC_FILE: &str = "oidc.json";
/// Where a login starts (the page's button).
pub const START_PATH: &str = "/login/oidc";
/// Where the provider sends the browser back.
pub const CALLBACK_PATH: &str = "/login/oidc/callback";
/// The cookie that binds a login to the browser that started it.
pub const STATE_COOKIE: &str = "qr_oidc";
/// A session of single sign-on ends this long after the login: a person removed at the
/// provider is out within this long.
pub const SSO_SESSION_LIFETIME: Duration = Duration::from_secs(12 * 3600);
/// A person who signed in again may do protected operations for this long.
pub const FRESH_FOR: Duration = Duration::from_secs(300);
/// A login not finished within this long is dropped.
pub const PENDING_LIFETIME: Duration = Duration::from_secs(600);
/// Logins under way kept at most (the oldest goes first).
const MAX_PENDING: usize = 500;
/// Logins under way of one address at most.
const MAX_PENDING_PER_ADDRESS: usize = 10;
/// The longest wait for the provider.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest answer of the provider.
const MAX_ANSWER: usize = 1024 * 1024;
/// The provider's description is read again after this long.
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);
/// Its keys are read again after this long: a key it withdrew is then trusted no longer.
const JWKS_TTL: Duration = Duration::from_secs(3600);
/// Its keys are read again at most this often for a key ID not known (a rotation).
const JWKS_RETRY: Duration = Duration::from_secs(60);
/// The clocks of the provider and of this machine may differ by this much (seconds).
const LEEWAY: i64 = 120;
/// The most rules.
pub const MAX_RULES: usize = 100;
/// The longest address of the provider, or of the return to this server.
const MAX_ADDRESS: usize = 2048;
/// oidc.json larger than this is broken.
const MAX_FILE: u64 = 1024 * 1024;

// ---------------------------
//   Rule
// ---------------------------
/// A rule: a group of the provider, or a person by username or by email, and the roles it
/// gives. Exactly one of group, user and email is set: what a rule names says which claim
/// it is compared with, so an address written for an email is never taken as a username.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// A group (or empty).
    #[serde(default)]
    pub group: String,
    /// A person by username (the username claim) or subject (or empty).
    #[serde(default)]
    pub user: String,
    /// A person by an email the provider checked (or empty).
    #[serde(default)]
    pub email: String,
    /// The roles.
    pub roles: Vec<String>,
}

// ---------------------------
//   Rule impl
// ---------------------------
impl Rule {
    /// How many people the rule lets in at least: one for a username or an email, two for
    /// a group, which is taken to hold several (who is in it only the provider knows).
    pub fn people(&self) -> usize {
        if self.group.is_empty() { 1 } else { 2 }
    }

    /// What the rule names: its group, username or email, whichever is set.
    fn named(&self) -> &str {
        [&self.group, &self.user, &self.email]
            .into_iter()
            .find(|value| !value.is_empty())
            .map_or("", String::as_str)
    }
}

// ---------------------------
//   Settings
// ---------------------------
/// What the provider is and how its people get their roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The provider's name on the login page's button.
    pub name: String,
    /// The issuer: its address, as the provider writes it in its tokens.
    pub issuer: String,
    /// The client ID of QuickRest at the provider.
    pub client_id: String,
    /// The client secret; empty for a public client.
    #[serde(default)]
    pub client_secret: String,
    /// Where the provider sends the browser back: this page's address + CALLBACK_PATH.
    pub redirect_url: String,
    /// The scopes asked for, separated by spaces (openid among them).
    pub scopes: String,
    /// The claim of the username.
    pub username_claim: String,
    /// The claim of the groups.
    pub groups_claim: String,
    /// The rules.
    pub rules: Vec<Rule>,
    /// Certificates to trust besides the system's (a provider with a certificate of its own), PEM.
    #[serde(default)]
    pub ca: String,
    /// Whether passwords log in too.
    #[serde(default = "yes")]
    pub local_login: bool,
}

/// true, the default of local_login.
fn yes() -> bool {
    true
}

// ---------------------------
//   Discovery
// ---------------------------
/// What the provider's /.well-known/openid-configuration says.
#[derive(Debug, Clone)]
struct Discovery {
    /// Where the browser signs in.
    authorization: String,
    /// Where the code becomes tokens.
    token: String,
    /// Its keys.
    jwks: String,
    /// The userinfo endpoint, when it has one.
    userinfo: Option<String>,
    /// Whether the client secret goes in the body (client_secret_post) rather than a Basic header.
    secret_in_body: bool,
}

// ---------------------------
//   Pending
// ---------------------------
/// A login under way.
#[derive(Debug, Clone)]
struct Pending {
    /// The nonce the ID token must hold.
    nonce: String,
    /// The PKCE verifier.
    verifier: String,
    /// When it started.
    started: Instant,
    /// The Unix time it started (for auth_time).
    started_at: i64,
    /// For a sign-in again: the session it is for.
    session: Option<String>,
    /// The client that started it.
    address: String,
}

// ---------------------------
//   Finished
// ---------------------------
/// A login done: who, and for a sign-in again the session it was for.
#[derive(Debug)]
pub struct Finished {
    /// Who.
    pub who: Identity,
    /// The session of a sign-in again.
    pub session: Option<String>,
}

// ---------------------------
//   lock
// ---------------------------
/// Take a mutex; a poisoned one is used as it is.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   now
// ---------------------------
/// The Unix time in seconds.
fn now() -> i64 {
    crate::totp::now()
}

// ---------------------------
//   address_ok
// ---------------------------
/// Whether an address of the provider may be used: https, or http to this machine only (a
/// test provider), without user, query or fragment.
pub fn address_ok(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else {
        return false;
    };
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return false;
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    url.scheme() == "https" || (url.scheme() == "http" && loopback)
}

// ---------------------------
//   name_ok
// ---------------------------
/// Whether a claim or scope name is plain: letters, digits and _ : . / -.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '/' | '-'))
}

// ---------------------------
//   parse_rules
// ---------------------------
/// The rules of OIDC_ROLES: "group:admins=admin; user:anna=operator; email:bo@example.com=operator,restorer".
pub fn parse_rules(text: &str) -> Result<Vec<Rule>, String> {
    let mut found = Vec::new();
    for item in text.split(';').map(str::trim).filter(|i| !i.is_empty()) {
        let (who, list) = item.rsplit_once('=').ok_or_else(|| format!("{item:?} is not who=roles"))?;
        let roles = roles::parse(list.split(',')).ok_or_else(|| format!("{list:?} are not roles"))?;
        let rule = match who.trim().split_once(':') {
            Some(("group", group)) => Rule {
                group: group.trim().to_string(),
                roles,
                ..Rule::default()
            },
            Some(("user", user)) => Rule {
                user: user.trim().to_string(),
                roles,
                ..Rule::default()
            },
            Some(("email", email)) => Rule {
                email: email.trim().to_string(),
                roles,
                ..Rule::default()
            },
            _ => return Err(format!("{who:?} is not group:<name>, user:<name> or email:<address>")),
        };
        found.push(rule);
    }
    Ok(found)
}

// ---------------------------
//   Settings impl
// ---------------------------
impl Settings {
    /// The settings of the environment, when OIDC_ISSUER is set.
    pub fn from_env(env: &Env) -> Option<Result<Self, String>> {
        let get = |name: &str| env.get(name).map(|v| v.trim().to_string()).unwrap_or_default();
        let issuer = get("OIDC_ISSUER");
        if issuer.is_empty() {
            return None;
        }
        let or = |value: String, default: &str| if value.is_empty() { default.to_string() } else { value };
        let made = parse_rules(&get("OIDC_ROLES")).map(|rules| Self {
            name: or(get("OIDC_NAME"), "single sign-on"),
            issuer,
            client_id: get("OIDC_CLIENT_ID"),
            client_secret: get("OIDC_CLIENT_SECRET"),
            redirect_url: get("OIDC_REDIRECT_URL"),
            scopes: or(get("OIDC_SCOPES"), "openid profile email"),
            username_claim: or(get("OIDC_USERNAME_CLAIM"), "preferred_username"),
            groups_claim: or(get("OIDC_GROUPS_CLAIM"), "groups"),
            rules,
            ca: get("OIDC_CA"),
            local_login: !crate::consts::env_flag(env, "OIDC_ONLY", false),
        });
        Some(made.and_then(|settings| settings.check().map(|()| settings).map_err(str::to_string)))
    }

    /// Whether the settings can be used; the page's code of the first problem.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() || self.name.chars().count() > 64 || !text::printable(&self.name) {
            return Err("sso_name_invalid");
        }
        // url::Url::parse drops tabs and line breaks: they must not be in what is saved and logged.
        if !address_ok(&self.issuer)
            || !text::printable(&self.issuer)
            || self.issuer.len() > MAX_ADDRESS
            || url::Url::parse(&self.issuer).is_ok_and(|u| u.query().is_some())
        {
            return Err("sso_issuer_invalid");
        }
        if self.client_id.is_empty() || self.client_id.len() > 256 || !text::printable(&self.client_id) {
            return Err("sso_client_invalid");
        }
        if self.client_secret.len() > 1024 || !text::printable(&self.client_secret) {
            return Err("sso_secret_invalid");
        }
        let redirect = url::Url::parse(&self.redirect_url);
        if !text::printable(&self.redirect_url)
            || self.redirect_url.len() > MAX_ADDRESS
            || !redirect.as_ref().is_ok_and(|u| {
                matches!(u.scheme(), "https" | "http")
                    && u.path() == CALLBACK_PATH
                    && u.query().is_none()
                    && u.fragment().is_none()
            })
        {
            return Err("sso_redirect_invalid");
        }
        let scopes: Vec<&str> = self.scopes.split_whitespace().collect();
        if !scopes.contains(&"openid") || !scopes.iter().all(|s| name_ok(s)) {
            return Err("sso_scopes_invalid");
        }
        if !name_ok(&self.username_claim) || !name_ok(&self.groups_claim) {
            return Err("sso_claim_invalid");
        }
        if self.rules.is_empty() || self.rules.len() > MAX_RULES {
            return Err("sso_rules_invalid");
        }
        for rule in &self.rules {
            let value = rule.named();
            let set = [&rule.group, &rule.user, &rule.email]
                .into_iter()
                .filter(|value| !value.is_empty())
                .count();
            if set != 1
                || (!rule.email.is_empty() && !rule.email.contains('@'))
                || value.chars().count() > 256
                || !text::printable(value)
                || roles::parse(rule.roles.iter().map(String::as_str)).is_none()
            {
                return Err("sso_rules_invalid");
            }
        }
        if !self.ca.trim().is_empty() && certs::parse(&self.ca).is_err() {
            return Err("sso_ca_invalid");
        }
        Ok(())
    }

    /// Whether a login goes the same way with other: the same provider, trusted the same way,
    /// the same client, secret and way back, asked for the same things.
    fn same_login(&self, other: &Self) -> bool {
        self.issuer == other.issuer
            && self.ca == other.ca
            && self.client_id == other.client_id
            && self.client_secret == other.client_secret
            && self.redirect_url == other.redirect_url
            && self.scopes == other.scopes
    }

    /// What the settings are now, in a few letters: other ones as soon as anything changes.
    pub fn revision(&self) -> String {
        hex::encode(&Sha256::digest(serde_json::to_vec(self).unwrap_or_default())[..8])
    }

    /// For the page: everything but the secret, whether it is set, and the revision.
    pub fn public(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        value["client_secret"] = Value::Null;
        value["secret_set"] = json!(!self.client_secret.is_empty());
        value["rev"] = json!(self.revision());
        value
    }
}

/// A login that worked: with which settings, and the claims of who came in.
type CameIn = (Settings, Map<String, Value>);

// ---------------------------
//   Sso
// ---------------------------
/// Single sign-on: its settings, the provider's description and keys as last read, and the logins under way.
pub struct Sso {
    /// oidc.json.
    path: PathBuf,
    /// The settings; None when it is off.
    settings: Mutex<Option<Settings>>,
    /// Whether they come from the environment (the page cannot change them).
    from_env: bool,
    /// WEBUI_LOCAL_LOGIN: passwords log in whatever the settings say (a way back in when the provider fails).
    force_local: bool,
    /// What is wrong with the environment's settings or oidc.json, else empty.
    pub problem: String,
    /// The description, with when it was read.
    discovery: tokio::sync::Mutex<Option<(String, Discovery, Instant)>>,
    /// The keys (the JWK set), with when they were read.
    keys: tokio::sync::Mutex<Option<(String, Vec<Value>, Instant)>>,
    /// state -> the login under way.
    pending: Mutex<HashMap<String, Pending>>,
    /// The admins who came in since the start, by subject: with which settings the last time, and
    /// what the provider said of them (still_in).
    came_in: Mutex<HashMap<String, CameIn>>,
}

// ---------------------------
//   Sso impl
// ---------------------------
impl Sso {
    /// The settings of the environment, else of oidc.json in folder.
    pub fn new(folder: &Path, env: &Env) -> Self {
        let path = folder.join(OIDC_FILE);
        let (settings, from_env, problem) = match Settings::from_env(env) {
            Some(Ok(settings)) => (Some(settings), true, String::new()),
            Some(Err(problem)) => (None, true, format!("the OIDC_ variables are not valid: {problem}")),
            None => match storage::read_small(&path, MAX_FILE) {
                Ok(None) => (None, false, String::new()),
                Ok(Some(data)) => match serde_json::from_slice::<Settings>(&data) {
                    Ok(settings) if settings.check().is_ok() => (Some(settings), false, String::new()),
                    _ => (None, false, format!("{OIDC_FILE} is not valid: single sign-on is off")),
                },
                Err(err) => (None, false, format!("{OIDC_FILE} cannot be read: {err}")),
            },
        };
        Self {
            path,
            settings: Mutex::new(settings),
            from_env,
            force_local: crate::consts::env_flag(env, "WEBUI_LOCAL_LOGIN", false),
            problem,
            discovery: tokio::sync::Mutex::new(None),
            keys: tokio::sync::Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            came_in: Mutex::default(),
        }
    }

    /// The settings in force.
    pub fn settings(&self) -> Option<Settings> {
        lock(&self.settings).clone()
    }

    /// Whether single sign-on is on.
    pub fn enabled(&self) -> bool {
        lock(&self.settings).is_some()
    }

    /// Whether passwords log in: always without single sign-on, and with WEBUI_LOCAL_LOGIN.
    pub fn local_login(&self) -> bool {
        self.local_login_with(lock(&self.settings).as_ref())
    }

    /// Whether passwords would log in with these settings in force (None: no single sign-on).
    pub fn local_login_with(&self, settings: Option<&Settings>) -> bool {
        self.force_local || settings.is_none_or(|s| s.local_login)
    }

    /// The name of the provider on the login page, when single sign-on is on.
    pub fn name(&self) -> Option<String> {
        lock(&self.settings).as_ref().map(|s| s.name.clone())
    }

    /// For the page: the settings without the secret, where they come from, and what is wrong.
    pub fn status(&self) -> Value {
        json!({
            "settings": self.settings().map(|s| s.public()),
            "from_env": self.from_env,
            "local_login": self.local_login(),
            "forced_local": self.force_local,
            "problem": self.problem,
            "callback": CALLBACK_PATH,
        })
    }

    /// Whether an admin of the provider would come in with other settings too, and as an admin, so
    /// that passwords can be off with them: they came in with this very login (another address,
    /// client or secret was tried by nobody yet), and its rules still make them one. Else the
    /// code of the refusal. keep_secret: the secret of settings is the one saved.
    pub fn still_in(&self, who: &Identity, settings: &Settings, keep_secret: bool) -> Result<(), &'static str> {
        let mut settings = settings.clone();
        if keep_secret && let Some(saved) = lock(&self.settings).as_ref() {
            settings.client_secret.clone_from(&saved.client_secret);
        }
        let came_in = lock(&self.came_in);
        let (_, claims) = came_in
            .get(&who.subject)
            .filter(|(with, _)| with.same_login(&settings))
            .ok_or("sso_untested")?;
        match identity_of(claims, &settings) {
            Ok(who) if who.is_admin() => Ok(()),
            _ => Err("sso_no_admin"),
        }
    }

    /// Save settings from the page; a secret sent as null keeps the one saved. read: the revision
    /// of those the page read, refused when others are saved since: rules changed elsewhere would
    /// come back as they were, and with them the roles they gave. Blocking (a write).
    pub fn save(&self, mut settings: Settings, keep_secret: bool, read: Option<&str>) -> Result<(), SsoError> {
        if self.from_env {
            return Err(SsoError::Code("sso_from_env"));
        }
        if read.is_some() && read != self.settings().map(|now| now.revision()).as_deref() {
            return Err(SsoError::Code("changed_elsewhere"));
        }
        if keep_secret && let Some(saved) = lock(&self.settings).as_ref() {
            // It is kept for the provider it was given for: another one gets one typed again.
            if !saved.client_secret.is_empty() && !crate::config::same_server(&saved.issuer, &settings.issuer) {
                return Err(SsoError::Code(crate::config::SECRET_SERVER_CHANGED));
            }
            settings.client_secret.clone_from(&saved.client_secret);
        }
        settings.check().map_err(SsoError::Code)?;
        storage::write_atomic(&self.path, &serde_json::to_vec(&settings).unwrap_or_default()).map_err(SsoError::Io)?;
        *lock(&self.settings) = Some(settings);
        self.forget();
        Ok(())
    }

    /// Turn single sign-on off (from the page). Blocking (a write).
    pub fn remove(&self) -> Result<(), SsoError> {
        if self.from_env {
            return Err(SsoError::Code("sso_from_env"));
        }
        match std::fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(SsoError::Io(err)),
            _ => {}
        }
        *lock(&self.settings) = None;
        lock(&self.came_in).clear();
        self.forget();
        Ok(())
    }

    /// Drop the description, the keys and the logins under way (the settings changed).
    fn forget(&self) {
        if let Ok(mut discovery) = self.discovery.try_lock() {
            *discovery = None;
        }
        if let Ok(mut keys) = self.keys.try_lock() {
            *keys = None;
        }
        lock(&self.pending).clear();
    }

    /// The provider's description, read again after DISCOVERY_TTL or when the issuer changed.
    async fn discovery(&self, settings: &Settings) -> Result<Discovery, String> {
        let mut cached = self.discovery.lock().await;
        if let Some((issuer, found, at)) = cached.as_ref()
            && *issuer == settings.issuer
            && at.elapsed() < DISCOVERY_TTL
        {
            return Ok(found.clone());
        }
        let found = discover(&settings.issuer, &settings.ca).await?;
        *cached = Some((settings.issuer.clone(), found.clone(), Instant::now()));
        Ok(found)
    }

    /// The provider's keys, read again after JWKS_TTL (a key the provider withdrew, one
    /// that leaked, is not trusted for as long as this process runs), and (at most every
    /// JWKS_RETRY) when none has the ID kid.
    async fn keys(&self, uri: &str, ca: &str, kid: &str) -> Result<Vec<Value>, String> {
        let mut cached = self.keys.lock().await;
        if let Some((from, keys, at)) = cached.as_ref()
            && from == uri
            && at.elapsed() < JWKS_TTL
            && (keys.iter().any(|k| k["kid"].as_str().unwrap_or_default() == kid) || at.elapsed() < JWKS_RETRY)
        {
            return Ok(keys.clone());
        }
        let (status, answer) = http(Method::GET, uri, None, None, ca).await?;
        if status != 200 {
            return Err(format!("the provider's keys answered HTTP {status}"));
        }
        let keys = answer["keys"]
            .as_array()
            .cloned()
            .ok_or("the provider's keys are not a JWK set")?;
        *cached = Some((uri.to_string(), keys.clone(), Instant::now()));
        Ok(keys)
    }

    /// Start a login of the client at address (or, with session, a sign-in again for that
    /// session): the address of the provider to send the browser to, and the state to bind to it.
    pub async fn start(&self, session: Option<String>, address: &str) -> Result<(String, String), String> {
        let settings = self.settings().ok_or("single sign-on is off")?;
        let found = self.discovery(&settings).await?;
        let (state, nonce, verifier) = (random::token(43), random::token(43), random::token(64));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = url::Url::parse(&found.authorization).map_err(|_| "the provider's sign-in address is not valid")?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &settings.client_id)
                .append_pair("redirect_uri", &settings.redirect_url)
                .append_pair("scope", &settings.scopes)
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            if session.is_some() {
                query.append_pair("prompt", "login").append_pair("max_age", "0");
            }
        }
        let mut pending = lock(&self.pending);
        pending.retain(|_, p| p.started.elapsed() < PENDING_LIFETIME);
        if pending.values().filter(|p| p.address == address).count() >= MAX_PENDING_PER_ADDRESS {
            return Err(format!("{address} has too many logins under way"));
        }
        if pending.len() >= MAX_PENDING
            && let Some(oldest) = pending.iter().min_by_key(|(_, p)| p.started).map(|(k, _)| k.clone())
        {
            pending.remove(&oldest);
        }
        pending.insert(
            state.clone(),
            Pending {
                nonce,
                verifier,
                started: Instant::now(),
                started_at: now(),
                session,
                address: address.to_string(),
            },
        );
        Ok((url.into(), state))
    }

    /// A login the provider ended without a code (the person cancelled, or was refused
    /// there): forgotten; whether it was a sign-in again, None when unknown.
    pub fn abandon(&self, state: &str) -> Option<bool> {
        lock(&self.pending).remove(state).map(|p| p.session.is_some())
    }

    /// Finish a login with the code the provider sent back for state: who it is, with their
    /// roles; else the page's code (sso_expired, sso_no_role, sso_failed) and what went
    /// wrong, for the log.
    pub async fn finish(&self, state: &str, code: &str) -> Result<Finished, (&'static str, String)> {
        let pending = lock(&self.pending)
            .remove(state)
            .filter(|p| p.started.elapsed() < PENDING_LIFETIME)
            .ok_or(("sso_expired", "the login is unknown or too old".to_string()))?;
        let session = pending.session.clone();
        let settings = self.settings().ok_or(("sso_failed", "single sign-on is off".to_string()))?;
        let claims = self
            .claims(&settings, pending, code)
            .await
            .map_err(|text| ("sso_failed", text))?;
        let who = identity_of(&claims, &settings).map_err(|text| ("sso_no_role", text))?;
        // Others were saved while the provider answered: these gave a role that may be gone.
        if self.settings().as_ref() != Some(&settings) {
            return Err(("sso_expired", "the settings changed during the login".to_string()));
        }
        if who.is_admin() {
            lock(&self.came_in).insert(who.subject.clone(), (settings, claims));
        }
        Ok(Finished { who, session })
    }

    /// The claims of the person a code is for: the ID token's, checked, with the userinfo's
    /// when the ID token has no groups.
    async fn claims(&self, settings: &Settings, pending: Pending, code: &str) -> Result<Map<String, Value>, String> {
        let found = self.discovery(settings).await?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", settings.redirect_url.as_str()),
            ("code_verifier", pending.verifier.as_str()),
            ("client_id", settings.client_id.as_str()),
        ];
        let basic = if settings.client_secret.is_empty() {
            None
        } else if found.secret_in_body {
            form.push(("client_secret", settings.client_secret.as_str()));
            None
        } else {
            // RFC 6749 2.3.1: each part form-encoded, then Basic.
            let encode = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
            Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!(
                    "{}:{}",
                    encode(&settings.client_id),
                    encode(&settings.client_secret)
                ))
            ))
        };
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let (status, answer) = http(Method::POST, &found.token, Some(body), basic.as_deref(), &settings.ca).await?;
        if status != 200 {
            let why = answer["error"].as_str().unwrap_or("no reason given");
            return Err(format!("the provider refused the code (HTTP {status}: {why})"));
        }
        let token = answer["id_token"].as_str().ok_or("the provider gave no ID token")?;
        let kid = header_of(token)?["kid"].as_str().unwrap_or_default().to_string();
        let keys = self.keys(&found.jwks, &settings.ca, &kid).await?;
        let mut claims = verify_id_token(token, &keys, &settings.issuer, &settings.client_id, &pending.nonce, now())?;
        if pending.session.is_some() {
            // A sign-in again must be a sign-in now, not a session the provider remembered.
            let at = seconds(claims.get("auth_time")).unwrap_or(0);
            if at < pending.started_at - LEEWAY {
                return Err("the provider did not ask to sign in again".into());
            }
        }
        if !claims.contains_key(&settings.groups_claim)
            && let (Some(uri), Some(access)) = (&found.userinfo, answer["access_token"].as_str())
        {
            let (status, info) = http(Method::GET, uri, None, Some(&format!("Bearer {access}")), &settings.ca).await?;
            // The userinfo of another subject is never mixed in.
            if status == 200 && info["sub"] == claims["sub"] {
                for (name, value) in info.as_object().into_iter().flatten() {
                    claims.entry(name.clone()).or_insert_with(|| value.clone());
                }
            }
        }
        Ok(claims)
    }

    /// Check an issuer as the page would use it: its description; the error in words.
    pub async fn test(issuer: &str, ca: &str) -> Result<Value, String> {
        if !address_ok(issuer) {
            return Err("the issuer must be an https address".into());
        }
        let found = discover(issuer, ca).await?;
        Ok(json!({"authorization": found.authorization, "token": found.token, "userinfo": found.userinfo}))
    }
}

// ---------------------------
//   SsoError
// ---------------------------
/// A change of the settings that cannot be made.
#[derive(Debug)]
pub enum SsoError {
    /// The page's code.
    Code(&'static str),
    /// oidc.json could not be written.
    Io(io::Error),
}

// ---------------------------
//   discover
// ---------------------------
/// Read the provider's description at <issuer>/.well-known/openid-configuration.
async fn discover(issuer: &str, ca: &str) -> Result<Discovery, String> {
    let uri = format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'));
    let (status, answer) = http(Method::GET, &uri, None, None, ca).await?;
    if status != 200 {
        return Err(format!("{uri} answered HTTP {status}"));
    }
    // OpenID Connect Discovery 4.3: the issuer it names must be the one asked.
    if answer["issuer"].as_str() != Some(issuer) {
        return Err(format!(
            "the provider calls itself {:?}, not {issuer:?}: use its issuer exactly",
            answer["issuer"].as_str().unwrap_or_default()
        ));
    }
    let address = |name: &str| -> Result<String, String> {
        answer[name]
            .as_str()
            .filter(|a| address_ok(a))
            .map(str::to_string)
            .ok_or_else(|| format!("the provider's {name} is missing or not https"))
    };
    let methods: Vec<&str> = answer["token_endpoint_auth_methods_supported"]
        .as_array()
        .map(|m| m.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    Ok(Discovery {
        authorization: address("authorization_endpoint")?,
        token: address("token_endpoint")?,
        jwks: address("jwks_uri")?,
        userinfo: address("userinfo_endpoint").ok(),
        // Basic is the default of the standard; the body only when the provider takes that alone.
        secret_in_body: !methods.is_empty()
            && !methods.contains(&"client_secret_basic")
            && methods.contains(&"client_secret_post"),
    })
}

// ---------------------------
//   http
// ---------------------------
/// One request to the provider: the status and the JSON answer ({} when it is not JSON).
/// A body is a form; authorization goes in its header.
async fn http(
    method: Method,
    uri: &str,
    body: Option<String>,
    authorization: Option<&str>,
    ca: &str,
) -> Result<(u16, Value), String> {
    if !address_ok(uri) {
        return Err(format!("{uri} is not an https address"));
    }
    let url = url::Url::parse(uri).map_err(|_| format!("{uri} is not an address"))?;
    let host = url.host_str().ok_or("no host")?.to_string();
    let bare = host.trim_matches(['[', ']']).to_string();
    let port = url.port_or_known_default().ok_or("no port")?;
    let authority = url.port().map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, authority)
        .header(header::USER_AGENT, "quickrest")
        .header(header::ACCEPT, "application/json");
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let request = request
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .map_err(|_| "a request to the provider cannot be made".to_string())?;
    let work = async {
        let server = crate::reach::Server {
            https: url.scheme() == "https",
            host: bare.clone(),
            port,
        };
        // http is for this machine alone (address_ok), which no proxy is asked for.
        let opened = server
            .open()
            .await
            .map_err(|err| format!("{host} cannot be reached: {err}"))?;
        let stream = opened.stream;
        if server.https {
            let server = ServerName::try_from(bare.clone()).map_err(|_| format!("{host} is not a name"))?;
            let config = certs::client_config(ca).map_err(|(_, text)| text)?;
            let stream = tokio_rustls::TlsConnector::from(config)
                .connect(server, stream)
                .await
                .map_err(|err| format!("TLS with {host} failed: {err}"))?;
            exchange(stream, request).await
        } else {
            exchange(stream, request).await
        }
    };
    tokio::time::timeout(HTTP_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err(format!("{host} gave no answer in {} s", HTTP_TIMEOUT.as_secs())))
}

// ---------------------------
//   exchange
// ---------------------------
/// Send one request over stream (HTTP/1.1): the status and the JSON of the answer.
async fn exchange<S>(stream: S, request: Request<Full<Bytes>>) -> Result<(u16, Value), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let failed = |err: hyper::Error| format!("HTTP with the provider: {err}");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(failed)?;
    let driver = tokio::spawn(connection);
    let answer = match sender.send_request(request).await {
        Ok(answer) => answer,
        Err(err) => {
            driver.abort();
            return Err(failed(err));
        }
    };
    let status = answer.status().as_u16();
    let body = Limited::new(answer.into_body(), MAX_ANSWER).collect().await;
    driver.abort();
    let body = body
        .map_err(|_| "the provider's answer is too long or cut".to_string())?
        .to_bytes();
    Ok((status, serde_json::from_slice(&body).unwrap_or_else(|_| json!({}))))
}

// ---------------------------
//   part
// ---------------------------
/// A part of a JWT (base64url, no padding) as JSON.
fn part(text: &str) -> Result<Map<String, Value>, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| "the ID token is not base64url")?;
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err("a part of the ID token is not a JSON object".into()),
    }
}

// ---------------------------
//   header_of
// ---------------------------
/// The header of a JWT.
fn header_of(token: &str) -> Result<Value, String> {
    let head = token.split('.').next().unwrap_or_default();
    part(head).map(Value::Object)
}

// ---------------------------
//   key_bytes
// ---------------------------
/// A base64url member of a JWK.
fn key_bytes(key: &Value, name: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(key[name].as_str().unwrap_or_default())
        .map_err(|_| format!("the provider's key has no valid {name}"))
}

// ---------------------------
//   verify_signature
// ---------------------------
/// Whether signature is alg's signature of message by key (a JWK).
fn verify_signature(alg: &str, key: &Value, message: &[u8], sig: &[u8]) -> Result<(), String> {
    let kty = key["kty"].as_str().unwrap_or_default();
    let wrong = || format!("the provider's key does not fit {alg}");
    match alg {
        "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" => {
            if kty != "RSA" {
                return Err(wrong());
            }
            let params: &signature::RsaParameters = match alg {
                "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
                "RS384" => &signature::RSA_PKCS1_2048_8192_SHA384,
                "RS512" => &signature::RSA_PKCS1_2048_8192_SHA512,
                "PS256" => &signature::RSA_PSS_2048_8192_SHA256,
                "PS384" => &signature::RSA_PSS_2048_8192_SHA384,
                _ => &signature::RSA_PSS_2048_8192_SHA512,
            };
            // A JWK writes n without a leading zero (RFC 7518 6.3.1.1); some providers add one anyway.
            let trim = |bytes: Vec<u8>| {
                bytes
                    .iter()
                    .position(|b| *b != 0)
                    .map(|at| bytes[at..].to_vec())
                    .unwrap_or_default()
            };
            let components = RsaPublicKeyComponents {
                n: trim(key_bytes(key, "n")?),
                e: trim(key_bytes(key, "e")?),
            };
            components
                .verify(params, message, sig)
                .map_err(|_| "the ID token's signature is wrong".to_string())
        }
        "ES256" | "ES384" => {
            let (curve, params): (&str, &'static dyn signature::VerificationAlgorithm) = if alg == "ES256" {
                ("P-256", &signature::ECDSA_P256_SHA256_FIXED)
            } else {
                ("P-384", &signature::ECDSA_P384_SHA384_FIXED)
            };
            if kty != "EC" || key["crv"].as_str() != Some(curve) {
                return Err(wrong());
            }
            let mut point = vec![4u8];
            point.extend(key_bytes(key, "x")?);
            point.extend(key_bytes(key, "y")?);
            UnparsedPublicKey::new(params, point)
                .verify(message, sig)
                .map_err(|_| "the ID token's signature is wrong".to_string())
        }
        "EdDSA" => {
            if kty != "OKP" || key["crv"].as_str() != Some("Ed25519") {
                return Err(wrong());
            }
            UnparsedPublicKey::new(&signature::ED25519, key_bytes(key, "x")?)
                .verify(message, sig)
                .map_err(|_| "the ID token's signature is wrong".to_string())
        }
        // "none" and the HMACs (a secret shared with the client) are never accepted.
        _ => Err(format!("the ID token is signed with {alg:?}, which is not accepted")),
    }
}

// ---------------------------
//   verify_id_token
// ---------------------------
/// Check an ID token (OpenID Connect Core 3.1.3.7) and return its claims: signed by one of
/// keys, from issuer, for client_id, not ended, for this login's nonce.
pub fn verify_id_token(
    token: &str,
    keys: &[Value],
    issuer: &str,
    client_id: &str,
    nonce: &str,
    now: i64,
) -> Result<Map<String, Value>, String> {
    let parts: Vec<&str> = token.split('.').collect();
    let [head, body, sig] = parts[..] else {
        return Err("the ID token is not a signed JWT".into());
    };
    let header = part(head)?;
    let alg = header.get("alg").and_then(Value::as_str).unwrap_or_default();
    let kid = header.get("kid").and_then(Value::as_str);
    let sig = URL_SAFE_NO_PAD
        .decode(sig)
        .map_err(|_| "the ID token's signature is not base64url")?;
    let message = format!("{head}.{body}");
    // The key of that ID; without an ID, any of the provider's signing keys that fits.
    let candidates: Vec<&Value> = keys
        .iter()
        .filter(|k| kid.is_none_or(|id| k["kid"].as_str() == Some(id)))
        .filter(|k| k["use"].as_str().is_none_or(|u| u == "sig"))
        .collect();
    if candidates.is_empty() {
        return Err("no key of the provider has the ID token's key ID".into());
    }
    let mut failure = String::new();
    let signed = candidates
        .iter()
        .any(|key| match verify_signature(alg, key, message.as_bytes(), &sig) {
            Ok(()) => true,
            Err(err) => {
                failure = err;
                false
            }
        });
    if !signed {
        return Err(failure);
    }
    let claims = part(body)?;
    if claims.get("iss").and_then(Value::as_str) != Some(issuer) {
        return Err("the ID token is from another issuer".into());
    }
    let audience_ok = match claims.get("aud") {
        Some(Value::String(aud)) => aud == client_id,
        Some(Value::Array(list)) => {
            list.iter().any(|a| a.as_str() == Some(client_id))
                && (list.len() == 1 || claims.get("azp").and_then(Value::as_str) == Some(client_id))
        }
        _ => false,
    };
    if !audience_ok {
        return Err("the ID token is for another client".into());
    }
    let exp = seconds(claims.get("exp")).ok_or("the ID token has no end")?;
    if exp.saturating_add(LEEWAY) < now {
        return Err("the ID token has ended".into());
    }
    if seconds(claims.get("iat")).is_some_and(|iat| iat > now + LEEWAY) {
        return Err("the ID token was made in the future: check the clocks".into());
    }
    let given = claims.get("nonce").and_then(Value::as_str).unwrap_or_default();
    let same: bool = subtle::ConstantTimeEq::ct_eq(given.as_bytes(), nonce.as_bytes()).into();
    if nonce.is_empty() || !same {
        return Err("the ID token is not for this login (nonce)".into());
    }
    if claims.get("sub").and_then(Value::as_str).is_none_or(str::is_empty) {
        return Err("the ID token has no subject".into());
    }
    Ok(claims)
}

// ---------------------------
//   seconds
// ---------------------------
/// A time of a token, in whole seconds: the standard lets it have decimals (NumericDate, RFC 7519).
fn seconds(claim: Option<&Value>) -> Option<i64> {
    let claim = claim?;
    // One that is larger than any i64 is the largest.
    #[allow(clippy::cast_possible_truncation)]
    let whole = |at: f64| at.floor() as i64;
    claim.as_i64().or_else(|| claim.as_f64().map(whole))
}

// ---------------------------
//   identity_of
// ---------------------------
/// Who the claims are, with the roles the rules give; an error when no rule gives any.
/// A rule of a person names their username or their subject (the one name the provider
/// never gives to someone else), or else their email: each is compared with its own claim
/// only, so an address written for an email is never matched by someone whose username it
/// is. The email counts only when the provider says it checked it (`email_verified`): where
/// people type their own, anyone could take another's.
pub fn identity_of(claims: &Map<String, Value>, settings: &Settings) -> Result<Identity, String> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let sub = text("sub");
    let username = text(&settings.username_claim);
    let email = text("email");
    // Some providers send the flag as text.
    let verified = matches!(claims.get("email_verified"), Some(Value::Bool(true)))
        || claims.get("email_verified").and_then(Value::as_str) == Some("true");
    let by_email = settings.username_claim == "email";
    let name = [&username, &email, &sub]
        .into_iter()
        .find(|n| !n.is_empty())
        .cloned()
        .unwrap_or_default();
    if name.chars().count() > 256 || !text::printable(&name) {
        return Err("the username the provider gave cannot be shown".into());
    }
    let groups: Vec<String> = match claims.get(&settings.groups_claim) {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(group)) => vec![group.clone()],
        _ => Vec::new(),
    };
    let mut given: Vec<&str> = Vec::new();
    for rule in &settings.rules {
        let matches = if !rule.group.is_empty() {
            groups.contains(&rule.group)
        } else if !rule.email.is_empty() {
            verified && rule.email.eq_ignore_ascii_case(&email)
        } else {
            (rule.user == username && (verified || !by_email)) || (!sub.is_empty() && rule.user == sub)
        };
        if matches {
            given.extend(rule.roles.iter().map(String::as_str));
        }
    }
    let unverified = !verified && !email.is_empty() && settings.rules.iter().any(|r| r.email.eq_ignore_ascii_case(&email));
    // A rule of a username that holds their email: written for the email, most likely.
    let as_username = !email.is_empty()
        && settings
            .rules
            .iter()
            .any(|r| !r.user.is_empty() && r.user != username && r.user.eq_ignore_ascii_case(&email));
    let roles = roles::parse(given).ok_or_else(|| {
        format!(
            "{name:?} has no role here: no rule matches them (groups: {}){}",
            if groups.is_empty() {
                "none".to_string()
            } else {
                groups.join(", ")
            },
            if unverified {
                "; a rule names their email, but the provider does not say it checked it (email_verified): name their username or subject instead"
            } else if as_username {
                "; a rule names their email as a username: make it a rule of an email"
            } else {
                ""
            }
        )
    })?;
    Ok(Identity {
        name,
        kind: Kind::Sso,
        roles,
        plans: None,
        subject: format!("{} {sub}", settings.issuer),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair as _};
    use std::sync::Arc;

    /// A provider's signing key (ES256) and its JWK.
    pub(crate) struct Signer {
        /// The key.
        pair: EcdsaKeyPair,
        /// Its JWK.
        pub(crate) jwk: Value,
    }

    /// A new ES256 key with ID kid.
    pub(crate) fn signer(kid: &str) -> Signer {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new()).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let jwk = json!({"kty": "EC", "crv": "P-256", "kid": kid, "use": "sig",
                         "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65])});
        Signer { pair, jwk }
    }

    /// claims signed as a JWT by signer (header alg ES256 and its kid, or alg as given).
    pub(crate) fn sign(signer: &Signer, claims: &Value, alg: &str) -> String {
        let head = URL_SAFE_NO_PAD.encode(json!({"alg": alg, "kid": signer.jwk["kid"], "typ": "JWT"}).to_string());
        let body = URL_SAFE_NO_PAD.encode(claims.to_string());
        let message = format!("{head}.{body}");
        let sig = signer.pair.sign(&SystemRandom::new(), message.as_bytes()).unwrap();
        format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    /// Settings for a provider at issuer.
    pub(crate) fn settings(issuer: &str) -> Settings {
        Settings {
            name: "Keycloak".into(),
            issuer: issuer.into(),
            client_id: "quickrest".into(),
            client_secret: "client-secret".into(),
            redirect_url: format!("https://nas.lan{CALLBACK_PATH}"),
            scopes: "openid profile email".into(),
            username_claim: "preferred_username".into(),
            groups_claim: "groups".into(),
            rules: parse_rules("group:qr-admins=admin; group:qr-ops=operator; email:anna@example.com=restorer").unwrap(),
            ca: String::new(),
            local_login: true,
        }
    }

    /// The claims of a login of anna at issuer.
    fn claims(issuer: &str, nonce: &str, at: i64) -> Value {
        json!({"iss": issuer, "aud": "quickrest", "sub": "u-1", "exp": at + 300, "iat": at, "nonce": nonce,
               "preferred_username": "anna", "email": "Anna@example.com", "email_verified": true, "groups": ["qr-ops", "other"], "auth_time": at})
    }

    #[test]
    fn rules_and_settings() {
        assert_eq!(parse_rules("").unwrap(), vec![]);
        assert!(parse_rules("group:x").is_err());
        assert!(parse_rules("team:x=admin").is_err());
        assert!(parse_rules("group:x=root").is_err());
        let s = settings("https://id.example.com/realms/a");
        assert_eq!(s.check(), Ok(()));
        assert_eq!(s.public()["client_secret"], Value::Null);
        assert_eq!(s.public()["secret_set"], true);
        let bad = |change: fn(&mut Settings)| {
            let mut s = settings("https://id.example.com");
            change(&mut s);
            s.check().unwrap_err()
        };
        assert_eq!(bad(|s| s.issuer = "http://id.example.com".into()), "sso_issuer_invalid");
        // A line break the address parser would drop: never saved, never in a log line.
        assert_eq!(
            bad(|s| s.issuer = "https://id.example.com/\nAUDIT: forged".into()),
            "sso_issuer_invalid"
        );
        assert_eq!(
            bad(|s| s.redirect_url = "https://nas.lan/login/oidc/\tcallback".into()),
            "sso_redirect_invalid"
        );
        assert_eq!(
            bad(|s| s.redirect_url = "https://nas.lan/elsewhere".into()),
            "sso_redirect_invalid"
        );
        assert_eq!(bad(|s| s.scopes = "profile".into()), "sso_scopes_invalid");
        assert_eq!(bad(|s| s.rules.clear()), "sso_rules_invalid");
        assert_eq!(bad(|s| s.rules[0].user = "both".into()), "sso_rules_invalid");
        assert_eq!(bad(|s| s.groups_claim = "a b".into()), "sso_claim_invalid");
        assert_eq!(bad(|s| s.ca = "nope".into()), "sso_ca_invalid");
        assert!(address_ok("http://127.0.0.1:8080/realms/x"));
        assert!(!address_ok("https://user@id.example.com"));

        let env: Env = [
            ("OIDC_ISSUER", "https://id.example.com"),
            ("OIDC_CLIENT_ID", "qr"),
            ("OIDC_REDIRECT_URL", "https://nas.lan/login/oidc/callback"),
            ("OIDC_ROLES", "group:admins=admin"),
            ("OIDC_ONLY", "true"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        let from_env = Settings::from_env(&env).unwrap().unwrap();
        assert!(!from_env.local_login);
        assert_eq!(from_env.name, "single sign-on");
        let mut broken = env.clone();
        broken.insert("OIDC_ROLES".into(), "admins".into());
        assert!(Settings::from_env(&broken).unwrap().is_err());
        assert!(Settings::from_env(&Env::new()).is_none());
    }

    #[test]
    fn id_tokens_and_roles() {
        let issuer = "https://id.example.com";
        let key = signer("k1");
        let other = signer("k2");
        let keys = vec![key.jwk.clone(), other.jwk.clone()];
        let at = 1_800_000_000;
        let token = sign(&key, &claims(issuer, "n1", at), "ES256");
        let found = verify_id_token(&token, &keys, issuer, "quickrest", "n1", at).unwrap();
        assert_eq!(found["sub"], "u-1");
        let fails =
            |token: &str, nonce: &str, now: i64| verify_id_token(token, &keys, issuer, "quickrest", nonce, now).unwrap_err();
        assert!(fails(&token, "n2", at).contains("nonce"));
        assert!(fails(&token, "", at).contains("nonce"));
        assert!(fails(&token, "n1", at + 1000).contains("ended"));
        // The standard lets a time have decimals.
        let mut decimals = claims(issuer, "n1", at);
        (decimals["iat"], decimals["exp"]) = (json!(1_799_999_999.75), json!(1_800_000_300.5));
        let halves = sign(&key, &decimals, "ES256");
        assert!(verify_id_token(&halves, &keys, issuer, "quickrest", "n1", at).is_ok());
        assert!(fails(&halves, "n1", at + 1000).contains("ended"));
        decimals["iat"] = json!(1_800_000_200.5);
        assert!(fails(&sign(&key, &decimals, "ES256"), "n1", at).contains("in the future"));
        assert!(
            verify_id_token(&token, &keys, "https://evil", "quickrest", "n1", at)
                .unwrap_err()
                .contains("issuer")
        );
        assert!(
            verify_id_token(&token, &keys, issuer, "other", "n1", at)
                .unwrap_err()
                .contains("client")
        );
        // Signed by another key under the first one's ID.
        let mut forged = sign(&other, &claims(issuer, "n1", at), "ES256");
        let head = URL_SAFE_NO_PAD.encode(json!({"alg": "ES256", "kid": "k1"}).to_string());
        forged = format!("{head}{}", &forged[forged.find('.').unwrap()..]);
        assert!(fails(&forged, "n1", at).contains("signature"));
        // alg none, HS256 and a body changed after signing.
        let none = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"k1"}"#),
            URL_SAFE_NO_PAD.encode(claims(issuer, "n1", at).to_string())
        );
        assert!(fails(&none, "n1", at).contains("not base64url") || fails(&none, "n1", at).contains("not accepted"));
        assert!(fails(&sign(&key, &claims(issuer, "n1", at), "HS256"), "n1", at).contains("not accepted"));
        let parts: Vec<&str> = token.split('.').collect();
        let mut changed = claims(issuer, "n1", at);
        changed["groups"] = json!(["qr-admins"]);
        let tampered = format!("{}.{}.{}", parts[0], URL_SAFE_NO_PAD.encode(changed.to_string()), parts[2]);
        assert!(fails(&tampered, "n1", at).contains("signature"));
        assert!(fails("a.b", "n1", at).contains("JWT"));
        let mut aud = claims(issuer, "n1", at);
        aud["aud"] = json!(["quickrest", "other"]);
        assert!(fails(&sign(&key, &aud, "ES256"), "n1", at).contains("client"));
        aud["azp"] = json!("quickrest");
        assert!(verify_id_token(&sign(&key, &aud, "ES256"), &keys, issuer, "quickrest", "n1", at).is_ok());

        // Roles: her group gives operator, her email restorer.
        let s = settings(issuer);
        let who = identity_of(&found, &s).unwrap();
        assert_eq!(
            (who.name.as_str(), who.kind, who.roles.clone()),
            ("anna", Kind::Sso, vec!["operator".to_string(), "restorer".to_string()])
        );
        assert_eq!(who.subject, "https://id.example.com u-1");
        assert_eq!(who.audit_name(), "sso:anna");
        let mut nobody = found.clone();
        nobody.insert("groups".into(), json!(["other"]));
        nobody.insert("email".into(), json!("bob@example.com"));
        assert!(identity_of(&nobody, &s).unwrap_err().contains("no role"));
        // An email the provider did not check gives nothing; the subject does.
        let mut unchecked = found.clone();
        unchecked.insert("groups".into(), json!([]));
        assert_eq!(identity_of(&unchecked, &s).unwrap().roles, ["restorer"]);
        unchecked.insert("email_verified".into(), json!("true"));
        assert_eq!(identity_of(&unchecked, &s).unwrap().roles, ["restorer"]);
        for flag in [json!(false), json!("false"), Value::Null] {
            unchecked.insert("email_verified".into(), flag);
            assert!(identity_of(&unchecked, &s).unwrap_err().contains("email_verified"));
        }
        let mut by_email = settings(issuer);
        by_email.username_claim = "email".into();
        by_email.rules = parse_rules("user:Anna@example.com=viewer").unwrap();
        assert!(identity_of(&unchecked, &by_email).is_err(), "the email as the username");
        // A rule of an email is compared with the email only: someone whose username is
        // that address (where people choose their own) gets nothing from it.
        let mut squatter = found.clone();
        squatter.insert("groups".into(), json!([]));
        squatter.insert("preferred_username".into(), json!("anna@example.com"));
        squatter.insert("email".into(), json!("mallory@example.com"));
        assert!(identity_of(&squatter, &s).unwrap_err().contains("no role"));
        // And a rule of a username is not matched by an email: the refusal says what to change.
        let mut as_username = settings(issuer);
        as_username.rules = parse_rules("user:anna@example.com=viewer").unwrap();
        let mut anna = found.clone();
        anna.insert("groups".into(), json!([]));
        assert!(identity_of(&anna, &as_username).unwrap_err().contains("a rule of an email"));
        assert_eq!(identity_of(&squatter, &as_username).unwrap().roles, ["viewer"]);
        assert!(
            parse_rules("mail:a@example.com=viewer")
                .unwrap_err()
                .contains("email:<address>")
        );
        let mut both = settings(issuer);
        both.rules[0].email = "a@example.com".into();
        assert_eq!(both.check().unwrap_err(), "sso_rules_invalid");
        both.rules[0] = Rule {
            email: "not-an-address".into(),
            roles: vec!["viewer".into()],
            ..Rule::default()
        };
        assert_eq!(both.check().unwrap_err(), "sso_rules_invalid");
        let mut by_subject = settings(issuer);
        by_subject.rules = parse_rules("user:u-1=viewer").unwrap();
        assert_eq!(identity_of(&unchecked, &by_subject).unwrap().roles, ["viewer"]);
        let mut single = nobody.clone();
        single.insert("groups".into(), json!("qr-admins"));
        assert_eq!(identity_of(&single, &s).unwrap().roles, ["admin"]);
    }

    #[test]
    fn other_algorithms() {
        use aws_lc_rs::rsa::KeySize;
        use aws_lc_rs::signature::{Ed25519KeyPair, RsaKeyPair};
        /// One DER element at the start of der: its content and what follows.
        fn element(der: &[u8]) -> (&[u8], &[u8]) {
            let (length, start) = if der[1] < 0x80 {
                (usize::from(der[1]), 2)
            } else {
                let count = usize::from(der[1] & 0x7f);
                (der[2..2 + count].iter().fold(0, |n, b| n * 256 + usize::from(*b)), 2 + count)
            };
            (&der[start..start + length], &der[start + length..])
        }
        let rng = SystemRandom::new();
        let message = b"head.body";
        let rsa = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        // RSAPublicKey (RFC 8017): a SEQUENCE of the INTEGERs n and e.
        let (sequence, _) = element(rsa.public_key().as_ref());
        let (n, rest) = element(sequence);
        let (e, _) = element(rest);
        let jwk = json!({"kty": "RSA", "n": URL_SAFE_NO_PAD.encode(n), "e": URL_SAFE_NO_PAD.encode(e)});
        for (alg, padding) in [
            ("RS256", &signature::RSA_PKCS1_SHA256 as &dyn signature::RsaEncoding),
            ("PS256", &signature::RSA_PSS_SHA256),
            ("RS512", &signature::RSA_PKCS1_SHA512),
        ] {
            let mut sig = vec![0; rsa.public_modulus_len()];
            rsa.sign(padding, &rng, message, &mut sig).unwrap();
            assert_eq!(verify_signature(alg, &jwk, message, &sig), Ok(()), "{alg}");
            assert!(verify_signature(alg, &jwk, b"other", &sig).is_err());
        }
        assert!(
            verify_signature("ES256", &jwk, message, &[0; 64])
                .unwrap_err()
                .contains("does not fit")
        );
        let ed = Ed25519KeyPair::generate().unwrap();
        let point = ed.public_key().as_ref().to_vec();
        let jwk = json!({"kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(&point)});
        let sig = ed.sign(message);
        assert_eq!(verify_signature("EdDSA", &jwk, message, sig.as_ref()), Ok(()));
        assert!(verify_signature("RS256", &jwk, message, sig.as_ref()).is_err());
        assert!(verify_signature("EdDSA", &json!({"kty": "OKP", "crv": "Ed448"}), message, sig.as_ref()).is_err());
    }

    /// A provider on 127.0.0.1 that signs whatever claims are set for the next code: its
    /// issuer, the claims to give, and the requests it got (path, body).
    pub(crate) async fn fake_provider(signer: Signer) -> (String, Arc<Mutex<Value>>, Arc<Mutex<Vec<(String, String)>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://127.0.0.1:{}/realms/test", listener.local_addr().unwrap().port());
        let next = Arc::new(Mutex::new(json!({})));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (claims, kept, base) = (Arc::clone(&next), Arc::clone(&seen), issuer.clone());
        let signer = Arc::new(signer);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (claims, kept, base, signer) = (Arc::clone(&claims), Arc::clone(&kept), base.clone(), Arc::clone(&signer));
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| {
                                    l.strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if data.len() >= end + 4 + length {
                                break;
                            }
                        }
                        let read = stream.read(&mut buffer).await.unwrap_or(0);
                        if read == 0 {
                            break;
                        }
                        data.extend_from_slice(&buffer[..read]);
                    }
                    let text = String::from_utf8_lossy(&data).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_string();
                    lock(&kept).push((path.clone(), body.clone()));
                    let answer = if path.ends_with("/.well-known/openid-configuration") {
                        json!({"issuer": base, "authorization_endpoint": format!("{base}/auth"), "token_endpoint": format!("{base}/token"),
                               "jwks_uri": format!("{base}/keys"), "userinfo_endpoint": format!("{base}/userinfo")})
                    } else if path.ends_with("/keys") {
                        json!({"keys": [signer.jwk]})
                    } else if path.ends_with("/token") {
                        let claims = lock(&claims).clone();
                        json!({"id_token": sign(&signer, &claims, "ES256"), "access_token": "at", "token_type": "Bearer"})
                    } else if path.ends_with("/userinfo") {
                        json!({"sub": lock(&claims)["sub"], "groups": ["qr-admins"]})
                    } else {
                        json!({})
                    };
                    let body = answer.to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        (issuer, next, seen)
    }

    /// The provider's keys are kept, and read again once they are old: a key withdrawn
    /// there is not trusted for as long as the process runs.
    #[tokio::test]
    async fn keys_are_read_again_when_old() {
        let (issuer, _next, seen) = fake_provider(signer("k1")).await;
        let dir = tempfile::tempdir().unwrap();
        let sso = Sso::new(dir.path(), &Env::new());
        let uri = format!("{issuer}/keys");
        let asked = || lock(&seen).iter().filter(|(p, _)| p.ends_with("/keys")).count();
        for _ in 0..2 {
            assert_eq!(sso.keys(&uri, "", "k1").await.unwrap().len(), 1);
        }
        assert_eq!(asked(), 1);
        // A machine started less than JWKS_TTL ago has no such moment: nothing to try there.
        let Some(old) = Instant::now().checked_sub(JWKS_TTL + Duration::from_secs(1)) else {
            return;
        };
        sso.keys.lock().await.as_mut().unwrap().2 = old;
        assert_eq!(sso.keys(&uri, "", "k1").await.unwrap().len(), 1);
        assert_eq!(asked(), 2);
    }

    /// A provider out of reach but through the proxy is asked through it; one on this machine never is.
    #[tokio::test]
    async fn a_provider_behind_a_proxy() {
        use crate::proxy::tests::{https_behind, within};
        let issuer = "https://id.invalid";
        let at = |path: &str| format!("{issuer}/{path}");
        let answer = json!({"issuer": issuer, "authorization_endpoint": at("auth"), "token_endpoint": at("token"), "jwks_uri": at("keys")});
        let (proxy, pem, asked) = https_behind("id.invalid", answer).await;
        let told = within(&[("HTTPS_PROXY", proxy.as_str())], Sso::test(issuer, &pem))
            .await
            .unwrap();
        assert_eq!(told["token"], at("token"));
        assert_eq!(*asked.lock().unwrap(), ["CONNECT id.invalid:443 HTTP/1.1"]);
        let nobody = "http://127.0.0.1:1";
        let failed = within(&[("HTTPS_PROXY", nobody)], Sso::test(issuer, &pem)).await.unwrap_err();
        assert!(
            failed.contains("id.invalid cannot be reached: the proxy http://127.0.0.1:1 cannot be reached"),
            "{failed}"
        );
        let (here, _, _) = fake_provider(signer("k1")).await;
        let both = [("HTTPS_PROXY", nobody), ("HTTP_PROXY", nobody)];
        assert!(within(&both, Sso::test(&here, "")).await.is_ok());
    }

    #[tokio::test]
    async fn login_flow() {
        let (issuer, next, seen) = fake_provider(signer("k1")).await;
        let dir = tempfile::tempdir().unwrap();
        let sso = Sso::new(dir.path(), &Env::new());
        assert!(!sso.enabled() && sso.local_login());
        assert!(Sso::test("http://example.com", "").await.is_err());
        assert!(
            Sso::test(&issuer, "").await.unwrap()["token"]
                .as_str()
                .unwrap()
                .ends_with("/token")
        );
        assert!(
            Sso::test(&format!("{issuer}/"), "")
                .await
                .unwrap_err()
                .contains("calls itself")
        );
        sso.save(settings(&issuer), false, None).unwrap();
        assert!(Sso::new(dir.path(), &Env::new()).enabled());
        let mut changed = settings(&issuer);
        changed.client_secret = String::new();
        sso.save(changed, true, None).unwrap();
        assert_eq!(
            sso.settings().unwrap().client_secret,
            "client-secret",
            "a secret sent as null is kept"
        );
        let mut elsewhere = settings("https://id.example.net/realms/other");
        elsewhere.client_secret = String::new();
        assert!(
            matches!(sso.save(elsewhere, true, None), Err(SsoError::Code("secret_server_changed"))),
            "not for another provider"
        );
        assert_eq!(sso.settings().unwrap().issuer, issuer);

        let (url, state) = sso.start(None, "10.0.0.1").await.unwrap();
        let url = url::Url::parse(&url).unwrap();
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["state"], state);
        assert!(!query.contains_key("prompt"));
        *lock(&next) = claims(&issuer, &query["nonce"], now());
        let done = sso.finish(&state, "the-code").await.unwrap();
        assert_eq!(done.who.roles, ["operator", "restorer"]);
        assert!(done.session.is_none());
        let token_request = lock(&seen).iter().find(|(p, _)| p.ends_with("/token")).unwrap().1.clone();
        assert!(token_request.contains("code_verifier=") && token_request.contains("code=the-code"));
        assert!(!token_request.contains("client-secret"), "the secret goes in a Basic header");
        assert_eq!(
            sso.finish(&state, "the-code").await.unwrap_err().0,
            "sso_expired",
            "a state is used once"
        );

        // Groups from the userinfo endpoint when the ID token has none.
        let (_, state) = sso.start(None, "10.0.0.1").await.unwrap();
        let nonce = {
            let pending = lock(&sso.pending);
            pending[&state].nonce.clone()
        };
        let mut without = claims(&issuer, &nonce, now());
        without.as_object_mut().unwrap().remove("groups");
        without["email"] = json!("bob@example.com");
        *lock(&next) = without;
        assert_eq!(sso.finish(&state, "c").await.unwrap().who.roles, ["admin"]);

        // A sign-in again needs a fresh auth_time.
        let (url, state) = sso.start(Some("session-token".into()), "10.0.0.1").await.unwrap();
        assert!(url.contains("prompt=login") && url.contains("max_age=0"));
        let nonce = lock(&sso.pending)[&state].nonce.clone();
        let mut old = claims(&issuer, &nonce, now());
        old["auth_time"] = json!(now() - 3600);
        *lock(&next) = old;
        assert!(sso.finish(&state, "c").await.unwrap_err().1.contains("sign in again"));
        let (_, state) = sso.start(Some("session-token".into()), "10.0.0.1").await.unwrap();
        assert_eq!(sso.abandon(&state), Some(true));
        assert_eq!(sso.abandon(&state), None);
        // Nobody's rule: refused.
        let (_, state) = sso.start(None, "10.0.0.1").await.unwrap();
        let nonce = lock(&sso.pending)[&state].nonce.clone();
        let mut stranger = claims(&issuer, &nonce, now());
        stranger["groups"] = json!(["other"]);
        stranger["email"] = json!("eve@example.com");
        *lock(&next) = stranger;
        assert_eq!(sso.finish(&state, "c").await.unwrap_err().0, "sso_no_role");
        let (_, state) = sso.start(Some("session-token".into()), "10.0.0.1").await.unwrap();
        let nonce = lock(&sso.pending)[&state].nonce.clone();
        let mut fresh = claims(&issuer, &nonce, now());
        fresh["auth_time"] = json!(f64::from(u32::try_from(now()).unwrap()) + 0.5);
        *lock(&next) = fresh;
        assert_eq!(
            sso.finish(&state, "c").await.unwrap().session.as_deref(),
            Some("session-token")
        );
        // Settings saved while the provider answers: the roles of those before are given to nobody.
        let (_, state) = sso.start(None, "10.0.0.1").await.unwrap();
        let nonce = lock(&sso.pending)[&state].nonce.clone();
        *lock(&next) = claims(&issuer, &nonce, now());
        let asked = lock(&seen).len();
        let (ended, ()) = tokio::join!(sso.finish(&state, "c"), async {
            while !lock(&seen)[asked..].iter().any(|(path, _)| path.ends_with("/token")) {
                tokio::task::yield_now().await;
            }
            let mut fewer = sso.settings().unwrap();
            fewer.rules.truncate(1);
            sso.save(fewer, false, None).unwrap();
        });
        assert_eq!(
            ended.unwrap_err(),
            ("sso_expired", "the settings changed during the login".to_string())
        );

        // One address cannot fill the table.
        for _ in 0..MAX_PENDING_PER_ADDRESS {
            let _ = sso.start(None, "10.0.0.9").await;
        }
        assert!(sso.start(None, "10.0.0.9").await.unwrap_err().contains("too many"));
        assert!(sso.start(None, "10.0.0.8").await.is_ok());

        sso.remove().unwrap();
        assert!(!sso.enabled());
        assert!(sso.start(None, "10.0.0.1").await.is_err());
    }
}
