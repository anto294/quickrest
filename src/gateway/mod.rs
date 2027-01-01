//! The gateway: the only part of the web UI that the network reaches, run without privileges.
//!
//! The core runs as root, since it reads every file it backs up and writes the files it
//! restores. It only listens on a Unix socket that this gateway can open. The gateway,
//! started by the core as WEBUI_USER (`quickrest gateway`), holds everything a client
//! reaches before logging in:
//!
//! - the port, plain HTTP and HTTPS (tls.rs), and WEBUI_ALLOW, the networks allowed to
//!   connect (private ones by default);
//! - the login: sessions, the second factor (one-time codes, totp.rs), HTTP Basic
//!   credentials for scripts, the metrics token, the limit on wrong passwords, and the
//!   credentials themselves (auth.rs, in /config/web, which only this user can read);
//! - the first setup: without credentials nothing but the setup page answers, and creating
//!   them needs a one-time code that the gateway writes in the log of the container, so
//!   that only someone who can read that log can claim a new installation;
//! - FORCE_HTTPS, the security headers, the CSRF check and the static files (embedded).
//!
//! What it lets through goes to the core with the user and the client address
//! (HEADER_USER, HEADER_CLIENT); forward() builds the headers for the core from scratch
//! (FORWARD_HEADERS only), so a client cannot send its own. A bug before the login can
//! therefore reach this process only, which cannot read the files of the host, the
//! repository keys or the rest of /config.
//!
//! This file holds the filters, the middleware, the passing on to the core and the router;
//! logging in, the people and tokens, single sign-on and four eyes are in files of their own.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Version, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::api::error;
use crate::approvals::{self, Approvals, Gate};
use crate::assets;
use crate::auth::{AuthError, AuthStore, Code, Identity, Kind, SESSION_COOKIE, SESSION_LIFETIME};
use crate::consts::{
    APPROVAL_NOTICE_PATH, AUDIT_PREFIX, CORE_SOCKET_ENV, DEFAULT_PORT, Env, HEADER_APPROVER, HEADER_CLIENT, HEADER_PLANS,
    HEADER_REAUTH, HEADER_ROLES, HEADER_USER, REAUTH_PATTERN, RECOVERY_PATH, STATE_IMPORT_PATH, STATE_MAX_BODY, VERSION,
    WEB_DIR_ENV, env_flag, env_text,
};
use crate::oidc::{self, Sso};
use crate::procs::lock;
use crate::random;
use crate::roles;
use crate::tls::ClientInfo;
use crate::tokens::{TokenError, Tokens};
use crate::totp;

mod four_eyes;
mod login;
mod people;
mod sso;
mod terminal;
#[cfg(test)]
mod tests;

#[cfg(test)]
use self::four_eyes::admins;
use self::four_eyes::{admins_now, get_approval, get_approvals, post_approve, post_deny, put_four_eyes};
use self::login::{
    get_auth, post_login, post_logout, post_setup, post_totp, post_totp_confirm, post_totp_disable, put_auth, reauthenticate,
};
use self::people::{approval_gate, delete_token, delete_user, get_tokens, get_users, post_token, post_user, put_user};
use self::sso::{delete_oidc, get_oidc, post_oidc_test, put_oidc, sso_callback, sso_start};
pub use self::terminal::{PERSON, RECOVER_PATH, terminal_router};
use self::terminal::{Proved, Terminal};

/// The header a change of the page carries ("fetch"): a page of another site cannot send it without a preflight.
pub const CSRF_HEADER: &str = "x-requested-with";
/// A wrong password waits this long before its answer.
pub const AUTH_FAILURE_DELAY: Duration = Duration::from_secs(1);
/// Reachable without a login: the login page and what it loads, and /healthz. The icons too: a
/// browser or a phone asks for those of the manifest, and the iPhone's, without the login's cookie.
pub const PUBLIC_PATHS: &[&str] = &[
    "/healthz",
    "/login",
    "/api/v1/login",
    "/api/v1/setup",
    "/api/v1/auth",
    oidc::START_PATH,
    oidc::CALLBACK_PATH,
    "/static/sso-done.js",
    "/static/style.css",
    "/static/login.js",
    "/static/i18n.js",
    "/static/errors.js",
    "/static/icons.js",
    "/static/https.js",
    "/static/logo.svg",
    "/static/favicon.svg",
    "/static/icon-192.png",
    "/static/icon-512.png",
    "/static/icon-maskable-512.png",
    "/static/apple-touch-icon.png",
    "/static/manifest.webmanifest",
];
/// Reachable without a login: the translations.
pub const PUBLIC_PREFIXES: &[&str] = &["/static/i18n/"];
/// Wrong passwords (or setup codes) of one address within LOGIN_WINDOW before it is refused.
pub const LOGIN_MAX_FAILURES: usize = 10;
/// The window of the counts of wrong passwords.
pub const LOGIN_WINDOW: Duration = Duration::from_secs(900);
/// Addresses (and /64s) remembered at most.
pub const LOGIN_MAX_ADDRESSES: usize = 10_000;
/// Wrong passwords of all clients within LOGIN_WINDOW before the checks of clients that failed slow down.
pub const LOGIN_MAX_GLOBAL: usize = 100;
/// The first delay of a slowed check, in seconds.
pub const LOGIN_SLOW_BASE: f64 = 2.0;
/// The delay doubles every this many failures past the global limit.
pub const LOGIN_SLOW_STEP: usize = 25;
/// The longest delay of a check, in seconds.
pub const LOGIN_SLOW_MAX: f64 = 30.0;
/// How many global failures are remembered: enough for the delay to reach its maximum.
pub const LOGIN_GLOBAL_KEEP: usize = 1000;
/// Password checks of one client that wait for the one under way; one more is refused at once.
pub const LOGIN_MAX_WAITING: usize = 5;
/// How long a password check waits for those of the same client before it.
pub const LOGIN_TURN_WAIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// Sec-Fetch-Site values of a request sent by a page of another site: never served by the API.
pub const FOREIGN_SITES: &[&str] = &["same-site", "cross-site"];
/// What plain HTTP still serves with FORCE_HTTPS.
pub const HTTP_PATHS: &[&str] = &["/healthz", "/static/https.js", "/static/style.css"];
/// The networks allowed by default: loopback, private, link-local, carrier-grade NAT (VPNs) and unique local IPv6.
pub const DEFAULT_ALLOW: &[&str] = &[
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "100.64.0.0/10",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
];
/// The host names a browser may use without WEBUI_HOSTS: names of the LAN and of the usual routers and VPNs.
///
/// An Internet name can be pointed at the server by anyone (DNS rebinding): a page of theirs
/// would then talk to the web UI from the browser of someone on the LAN.
pub const LOCAL_SUFFIXES: &[&str] = &[
    ".local",
    ".lan",
    ".home.arpa",
    ".internal",
    ".localdomain",
    ".fritz.box",
    ".home",
    ".ts.net",
];
/// A Host header: a name or an IPv6 address in brackets, then maybe a port.
static HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\[(?P<v6>[0-9A-Fa-f:.]+)\]|(?P<name>[A-Za-z0-9.-]{1,253}))(?::[0-9]{1,5})?$").expect("valid")
});
/// The period of the cap on refusal lines.
pub const REFUSED_LOG_PERIOD: Duration = Duration::from_secs(3600);
/// Lines about refused addresses and host names in all, per REFUSED_LOG_PERIOD.
pub const REFUSED_LOG_MAX: usize = 20;
/// The endpoints the gateway answers itself.
pub const GATEWAY_API: &[&str] = &[
    "/api/v1/login",
    "/api/v1/logout",
    "/api/v1/setup",
    "/api/v1/auth",
    "/api/v1/auth/totp",
    "/api/v1/auth/totp/confirm",
    "/api/v1/auth/totp/disable",
    "/api/v1/users",
    "/api/v1/tokens",
];
/// The core must start answering, and keep sending, within this.
pub const CORE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long an answer that broke off is left with no end, for who speaks HTTP/1.0: a proxy gives up long before.
const HELD: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 2 * 3600 });
/// The largest request body.
pub const CLIENT_MAX_SIZE: usize = 64 * 1024;
/// A request body must come whole within this.
pub const BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// The key endpoints of the core: the request carries the password (and a code) in REAUTH_PASSWORD and REAUTH_CODE.
static REAUTH_PATHS: LazyLock<Regex> = LazyLock::new(|| Regex::new(REAUTH_PATTERN).expect("valid"));
/// The password of a key request, percent-encoded (see header_decoded).
pub const REAUTH_PASSWORD: &str = "x-reauth-password";
/// The one-time code of a key request, percent-encoded too.
pub const REAUTH_CODE: &str = "x-reauth-code";
/// Sent instead by a person of single sign-on who signed in at the provider again.
pub const REAUTH_SSO: &str = "x-reauth-sso";
/// With four eyes on, a protected request may say why, for the admin who approves it.
pub const APPROVAL_REASON: &str = "x-approval-reason";
/// The gateway's own paths of four-eyes approval: never forwarded to the core.
const APPROVALS_PREFIX: &str = "/api/v1/approvals";
/// Headers passed from the client to the core.
/// A download that broke off goes on from where it was (Range, If-Range).
pub const FORWARD_HEADERS: &[HeaderName] = &[header::CONTENT_TYPE, header::ACCEPT, header::RANGE, header::IF_RANGE];
/// Headers passed from the core back to the client.
pub const RETURN_HEADERS: &[HeaderName] = &[
    header::CONTENT_TYPE,
    header::CONTENT_DISPOSITION,
    header::CACHE_CONTROL,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
    header::ETAG,
];
/// Asks a reverse proxy before QuickRest (nginx reads it) to pass an answer on as it comes. By itself it puts what a
/// slow browser has not taken yet, up to a gigabyte of it, in a file on its own disk.
pub const HEADER_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");
/// The content security policy of every answer: no inline script or style, nothing from elsewhere,
/// and no form sent by the browser itself (the page's scripts send what is typed).
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; \
     connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";
/// The browser features the page never uses.
pub const PERMISSIONS_POLICY: &str = "accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), \
     payment=(), usb=(), serial=(), bluetooth=(), hid=(), midi=(), interest-cohort=()";

/// Where the gateway logs.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

// ---------------------------
//   LimiterState
// ---------------------------
/// The counts of a LoginLimiter.
#[derive(Default)]
struct LimiterState {
    /// The failures of each client.
    failures: HashMap<String, Vec<Instant>>,
    /// The failures of each IPv6 /64, which only slow its addresses down.
    networks: HashMap<String, Vec<Instant>>,
    /// The failures of all clients.
    global: VecDeque<Instant>,
    /// The clients with a password check waiting or running.
    lines: HashMap<String, Line>,
}

// ---------------------------
//   Line
// ---------------------------
/// The password checks of one client, one after the other in the order they came.
struct Line {
    /// Held by the one under way.
    turn: Arc<Semaphore>,
    /// How many there are, the one under way included.
    checks: usize,
}

// ---------------------------
//   LoginLimiter
// ---------------------------
/// Count the wrong passwords of each address, IPv6 /64 and of all of them.
///
/// An address past its limit is refused; a /64 past it, or all clients past the global
/// limit, are slowed down only. The scrypt checks already run one at a time; this stops one
/// client from guessing for hours, and from keeping the checks busy for everyone else,
/// without letting a neighbour of the same /64 lock the owner out. Behind a reverse proxy
/// every client has the address of the proxy, unless it is one of WEBUI_TRUSTED_PROXIES:
/// then the address is the one its X-Forwarded-For names (real_client).
pub struct LoginLimiter {
    /// Failures of one client before it is refused.
    max: usize,
    /// Failures of all clients before the checks slow down.
    max_global: usize,
    /// How long a failure counts.
    window: Duration,
    /// The counts.
    state: Mutex<LimiterState>,
}

// ---------------------------
//   LoginLimiter impl
// ---------------------------
impl LoginLimiter {
    /// Allow max wrong passwords per client, and max_global in all, within window.
    pub fn new(max: usize, window: Duration, max_global: usize) -> Self {
        Self {
            max,
            max_global,
            window,
            state: Mutex::new(LimiterState::default()),
        }
    }

    /// The client an address belongs to: the address written one way (an IPv4 address mapped in IPv6 is the IPv4 one).
    pub fn client(address: &str) -> String {
        address
            .parse::<IpAddr>()
            .map_or_else(|_| address.to_string(), |ip| crate::tls::canonical(ip).to_string())
    }

    /// The IPv6 /64 of an address, or None (IPv4, IPv4-mapped, a name).
    pub fn network(address: &str) -> Option<String> {
        match address.parse::<IpAddr>().ok().map(crate::tls::canonical)? {
            IpAddr::V6(v6) => {
                let net = ipnet::Ipv6Net::new(v6, 64).ok()?.trunc();
                Some(net.to_string())
            }
            IpAddr::V4(_) => None,
        }
    }

    /// The failures of key in table within the window (an empty entry is dropped).
    fn recent(table: &mut HashMap<String, Vec<Instant>>, key: &str, window: Duration, now: Instant) -> usize {
        let Some(times) = table.get_mut(key) else { return 0 };
        times.retain(|t| now.duration_since(*t) < window);
        let count = times.len();
        if count == 0 {
            table.remove(key);
        }
        count
    }

    /// The failures of all clients within the window.
    fn recent_global(state: &mut LimiterState, window: Duration, now: Instant) -> usize {
        while state.global.front().is_some_and(|t| now.duration_since(*t) >= window) {
            state.global.pop_front();
        }
        while state.global.len() > LOGIN_GLOBAL_KEEP {
            state.global.pop_front();
        }
        state.global.len()
    }

    /// Put a password check in the line of the client of address, and give the turn it waits
    /// for; None when the client is blocked, or has LOGIN_MAX_WAITING waiting already.
    pub fn join(&self, address: &str) -> Option<Arc<Semaphore>> {
        if self.blocked(address) {
            return None;
        }
        let mut state = lock(&self.state);
        let line = state.lines.entry(Self::client(address)).or_insert_with(|| Line {
            turn: Arc::new(Semaphore::new(1)),
            checks: 0,
        });
        if line.checks > LOGIN_MAX_WAITING {
            return None;
        }
        line.checks += 1;
        Some(Arc::clone(&line.turn))
    }

    /// A password check of the client of address left its line: it is over, or it gave up.
    pub fn leave(&self, address: &str) {
        let key = Self::client(address);
        let mut state = lock(&self.state);
        if let Some(line) = state.lines.get_mut(&key) {
            line.checks -= 1;
            if line.checks == 0 {
                state.lines.remove(&key);
            }
        }
    }

    /// Whether the client of address sent too many wrong passwords lately.
    pub fn blocked(&self, address: &str) -> bool {
        let mut state = lock(&self.state);
        Self::recent(&mut state.failures, &Self::client(address), self.window, Instant::now()) >= self.max
    }

    /// How long the next password check of address waits: the longer of the global and the /64 delay.
    ///
    /// Global: none below the global limit or for a client without failures; past it, the
    /// delay doubles every LOGIN_SLOW_STEP failures, from LOGIN_SLOW_BASE to LOGIN_SLOW_MAX
    /// seconds. When the table of clients is full, a client it does not hold may have failed
    /// too: it waits like one that did. /64: once its addresses sent max wrong passwords,
    /// every address of it waits LOGIN_SLOW_BASE, doubled for every max more.
    pub fn delay(&self, address: &str) -> Duration {
        let now = Instant::now();
        let mut state = lock(&self.state);
        let mut wait: f64 = 0.0;
        let slow = |steps: usize| LOGIN_SLOW_MAX.min(LOGIN_SLOW_BASE * 2f64.powi(i32::try_from(steps.min(30)).unwrap_or(30)));
        if let Some(network) = Self::network(address) {
            let count = Self::recent(&mut state.networks, &network, self.window, now);
            if count >= self.max {
                wait = wait.max(slow((count - self.max) / self.max));
            }
        }
        let global = Self::recent_global(&mut state, self.window, now);
        let mine = Self::recent(&mut state.failures, &Self::client(address), self.window, now);
        if global >= self.max_global && (mine > 0 || state.failures.len() >= LOGIN_MAX_ADDRESSES) {
            wait = wait.max(slow((global - self.max_global) / LOGIN_SLOW_STEP));
        }
        Duration::from_secs_f64(wait)
    }

    /// Count a wrong password of address; true when it is the one that starts slowing down the checks.
    pub fn failed(&self, address: &str) -> bool {
        let now = Instant::now();
        let mut state = lock(&self.state);
        state.global.push_back(now);
        let stopped = Self::recent_global(&mut state, self.window, now) == self.max_global;
        if let Some(network) = Self::network(address) {
            self.count(&mut state.networks, &network, now);
        }
        self.count(&mut state.failures, &Self::client(address), now);
        stopped
    }

    /// Add a failure of key to table, unless the table is full of recent failures (the global count still holds it).
    fn count(&self, table: &mut HashMap<String, Vec<Instant>>, key: &str, now: Instant) {
        if !table.contains_key(key) && table.len() >= LOGIN_MAX_ADDRESSES {
            let keys: Vec<String> = table.keys().cloned().collect();
            for other in keys {
                Self::recent(table, &other, self.window, now);
            }
            if table.len() >= LOGIN_MAX_ADDRESSES {
                return;
            }
        }
        table.entry(key.to_string()).or_default().push(now);
    }

    /// Forget every failure: root has just let the owner back in (terminal::post_recover).
    pub fn forget(&self) {
        let mut state = lock(&self.state);
        state.failures.clear();
        state.networks.clear();
        state.global.clear();
    }

    /// Forget the failures of address after a right password; not those of its /64, which may hold a guesser.
    pub fn succeeded(&self, address: &str) {
        lock(&self.state).failures.remove(&Self::client(address));
    }
}

// ---------------------------
//   RefusalLog
// ---------------------------
/// The lines about refused addresses and host names, at most REFUSED_LOG_MAX per REFUSED_LOG_PERIOD in all.
///
/// Each address or name is logged once an hour already; random names or the addresses of
/// an IPv6 /64 would still give a line per request and push the audit out of the log. Past
/// the cap the lines are counted, and the count is logged with the first line of the next
/// period.
pub struct RefusalLog {
    /// Where the lines go.
    log: Log,
    /// (start of the period, lines written, lines skipped).
    state: Mutex<(Option<Instant>, usize, usize)>,
}

// ---------------------------
//   RefusalLog impl
// ---------------------------
impl RefusalLog {
    /// Write the lines through log.
    pub fn new(log: Log) -> Self {
        Self {
            log,
            state: Mutex::new((None, 0, 0)),
        }
    }

    /// Log one refusal, or count it when the period's lines are used up.
    pub fn write(&self, text: &str) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        if state.0.is_none_or(|start| now.duration_since(start) >= REFUSED_LOG_PERIOD) {
            if state.2 > 0 {
                (self.log)(&format!("{} more refused requests were not logged in the last hour", state.2));
            }
            *state = (Some(now), 0, 0);
        }
        if state.1 >= REFUSED_LOG_MAX {
            state.2 += 1;
            return;
        }
        state.1 += 1;
        (self.log)(text);
        if state.1 == REFUSED_LOG_MAX {
            (self.log)(&format!(
                "{REFUSED_LOG_MAX} refusals logged this hour: the next ones are counted, not logged"
            ));
        }
    }
}

// ---------------------------
//   SetupCode
// ---------------------------
/// The one-time code that creating the first credentials needs, while there are none.
///
/// It is made at the start of the gateway and written to its log only: the port may be
/// reached by anyone on the network, the log only by whoever runs the container. It ends
/// when the credentials are set.
pub struct SetupCode {
    /// The code, in groups of four hex digits; None once used.
    code: Mutex<Option<String>>,
}

// ---------------------------
//   SetupCode impl
// ---------------------------
impl SetupCode {
    /// A code of 16 hex digits (64 bits), in groups of four.
    pub fn new() -> Self {
        let raw = hex::encode(random::bytes(8));
        let groups: Vec<&str> = (0..4).map(|i| &raw[i * 4..i * 4 + 4]).collect();
        Self {
            code: Mutex::new(Some(groups.join("-"))),
        }
    }

    /// The code, for the log.
    pub fn code(&self) -> Option<String> {
        lock(&self.code).clone()
    }

    /// Whether the code given is this one (dashes, spaces and case do not matter). Constant time.
    pub fn check(&self, given: &str) -> bool {
        let Some(code) = lock(&self.code).clone() else { return false };
        let clean: String = given.to_lowercase().chars().filter(char::is_ascii_hexdigit).collect();
        let wanted = code.replace('-', "");
        subtle::ConstantTimeEq::ct_eq(clean.as_bytes(), wanted.as_bytes()).into()
    }

    /// The credentials are set: the code is over.
    pub fn used(&self) {
        lock(&self.code).take();
    }
}

// ---------------------------
//   SetupCode Default
// ---------------------------
impl Default for SetupCode {
    /// A new code.
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------
//   parse_allow
// ---------------------------
/// The networks of WEBUI_ALLOW (CIDRs or addresses, by commas or spaces); empty means DEFAULT_ALLOW.
///
/// "private" stands for DEFAULT_ALLOW, so "private 2a02:…::/64" adds a network to them;
/// "all" is every address. An error names a value that is not a network.
pub fn parse_allow(text: &str) -> Result<Vec<IpNet>, String> {
    let replaced = text.replace(',', " ");
    let mut items: Vec<&str> = replaced.split_whitespace().collect();
    if items.is_empty() {
        items.push("private");
    }
    let mut networks = Vec::new();
    for item in items {
        match item.to_lowercase().as_str() {
            "all" => networks.extend(["0.0.0.0/0", "::/0"].iter().filter_map(|n| n.parse::<IpNet>().ok())),
            "private" => networks.extend(DEFAULT_ALLOW.iter().filter_map(|n| n.parse::<IpNet>().ok())),
            _ => {
                let net = item
                    .parse::<IpNet>()
                    .map(|n| n.trunc())
                    .or_else(|_| item.parse::<IpAddr>().map(IpNet::from))
                    .map_err(|_| format!("{item:?} is not a network"))?;
                networks.push(net);
            }
        }
    }
    Ok(networks)
}

// ---------------------------
//   parse_proxies
// ---------------------------
/// The reverse proxies of WEBUI_TRUSTED_PROXIES (addresses or CIDRs, by commas or spaces);
/// empty means none. No word stands for a set of networks here: whoever is trusted chooses
/// the address every limit and every audit line is about, so each one is written out, and
/// "every address" is refused.
pub fn parse_proxies(text: &str) -> Result<Vec<IpNet>, String> {
    let mut networks = Vec::new();
    for item in text.replace(',', " ").split_whitespace() {
        let net = item
            .parse::<IpNet>()
            .map(|n| n.trunc())
            .or_else(|_| item.parse::<IpAddr>().map(IpNet::from))
            .map_err(|_| format!("{item:?} is not an address or a network"))?;
        if net.prefix_len() == 0 {
            return Err(format!("{item:?} is every address"));
        }
        networks.push(net);
    }
    Ok(networks)
}

// ---------------------------
//   forwarded_client
// ---------------------------
/// The client of a request that came through the trusted proxies: the last address of
/// X-Forwarded-For that is not one of them. None when the header holds no address.
///
/// Each proxy adds, at the end, the address it got the request from. So the header is read
/// from its end: the addresses there were written by proxies we trust, up to the first that
/// is not one of them, which is the client; what comes before it was sent by that client and
/// proves nothing. When every address is a proxy's, the request began at the first of them.
/// An entry that is not an address ends the reading: the last address read stands.
pub fn forwarded_client(headers: &HeaderMap, proxies: &[IpNet]) -> Option<IpAddr> {
    let mut found = None;
    let values = headers.get_all("x-forwarded-for").iter().rev();
    for entry in values.flat_map(|value| value.to_str().unwrap_or_default().rsplit(',')) {
        let entry = entry.trim();
        // Some proxies write the port too: 203.0.113.7:1234, [2001:db8::1]:1234.
        let Some(addr) = entry
            .parse::<IpAddr>()
            .ok()
            .or_else(|| entry.parse::<std::net::SocketAddr>().ok().map(|socket| socket.ip()))
            .map(crate::tls::canonical)
        else {
            break;
        };
        found = Some(addr);
        if !proxies.iter().any(|net| net.contains(&addr)) {
            break;
        }
    }
    found
}

// ---------------------------
//   allowed
// ---------------------------
/// Whether a client address is loopback or in one of the networks.
pub fn allowed(addr: IpAddr, networks: &[IpNet]) -> bool {
    let addr = crate::tls::canonical(addr);
    // The machine itself always: the health check of the container comes from 127.0.0.1.
    addr.is_loopback() || networks.iter().any(|net| net.contains(&addr))
}

// ---------------------------
//   refused_hint
// ---------------------------
/// What to add to WEBUI_ALLOW for a refused address that may well be on the LAN: a global IPv6 one.
///
/// A LAN with IPv6 gives its hosts global addresses too, and a browser prefers them when
/// the server's name has an AAAA record. They cannot be allowed by default (they are
/// Internet addresses), so the log names the /64 to allow.
pub fn refused_hint(addr: IpAddr) -> String {
    match crate::tls::canonical(addr) {
        // Global unicast: 2000::/3.
        IpAddr::V6(v6) if (v6.segments()[0] & 0xe000) == 0x2000 => {
            let net = ipnet::Ipv6Net::new(v6, 64).map(|n| n.trunc().to_string()).unwrap_or_default();
            format!(" (a global IPv6 address: if it is your LAN's, set WEBUI_ALLOW=private {net})")
        }
        _ => String::new(),
    }
}

// ---------------------------
//   parse_hosts
// ---------------------------
/// The host names of WEBUI_HOSTS (by commas or spaces), lower case; "*.example.com" stands for its subdomains.
///
/// None ("any") turns the check off. An error names a value that is not a host name.
pub fn parse_hosts(text: &str) -> Result<Option<Vec<String>>, String> {
    let mut names = Vec::new();
    for item in text.replace(',', " ").split_whitespace() {
        let word = item.to_lowercase().trim_end_matches('.').to_string();
        if word == "any" {
            return Ok(None);
        }
        let bare = word.strip_prefix("*.").unwrap_or(&word);
        let is_name = HOST.captures(bare).is_some_and(|c| c.name("name").is_some()) && !bare.contains(':');
        if !is_name {
            return Err(format!("{item:?} is not a host name"));
        }
        names.push(word);
    }
    Ok(Some(names))
}

// ---------------------------
//   host_of
// ---------------------------
/// The host name or address of a Host header, lower case and without the port; None when it is not one.
pub fn host_of(header: &str) -> Option<String> {
    let found = HOST.captures(header.trim())?;
    if let Some(v6) = found.name("v6") {
        return v6.as_str().parse::<Ipv6Addr>().ok().map(|a| a.to_string());
    }
    let name = found.name("name")?.as_str().to_lowercase();
    let name = name.trim_end_matches('.');
    (!name.is_empty()).then(|| name.to_string())
}

// ---------------------------
//   host_allowed
// ---------------------------
/// Whether a browser may use this host name: an IP address, a name of the LAN, or one of WEBUI_HOSTS.
pub fn host_allowed(host: &str, names: Option<&[String]>) -> bool {
    let Some(names) = names else { return true };
    if host.parse::<IpAddr>().is_ok()
        || host == "localhost"
        || !host.contains('.')
        || LOCAL_SUFFIXES.iter().any(|s| host.ends_with(s))
    {
        return true;
    }
    names
        .iter()
        .any(|name| host == name || name.strip_prefix('*').is_some_and(|suffix| host.ends_with(suffix)))
}

// ---------------------------
//   Gateway
// ---------------------------
/// The state of the gateway.
pub struct Gateway {
    /// The credentials and sessions.
    pub auth: Arc<AuthStore>,
    /// The API tokens.
    pub tokens: Tokens,
    /// The counts of wrong passwords.
    pub logins: Arc<LoginLimiter>,
    /// The first setup's code.
    pub setup: SetupCode,
    /// One password check at a time.
    password_checks: Arc<Semaphore>,
    /// The slowed checks wait one after the other.
    slow_checks: tokio::sync::Mutex<()>,
    /// FORCE_HTTPS (off when HTTPS failed).
    pub force_https: bool,
    /// WEBUI_ALLOW.
    pub allow: Vec<IpNet>,
    /// WEBUI_TRUSTED_PROXIES: the reverse proxies whose X-Forwarded-For is believed.
    pub proxies: Vec<IpNet>,
    /// WEBUI_HOSTS; None: any.
    pub hosts: Option<Vec<String>>,
    /// Single sign-on.
    pub sso: Sso,
    /// Four-eyes approval.
    pub approvals: Approvals,
    /// The socket of the core.
    pub core: PathBuf,
    /// Where the gateway logs.
    log: Log,
    /// When each refused address was last logged.
    refused: Mutex<HashMap<IpAddr, Instant>>,
    /// When each refused host name was last logged.
    refused_hosts: Mutex<HashMap<String, Instant>>,
    /// The cap on refusal lines.
    refusal_log: RefusalLog,
}

/// A client that is blocked, or whose password checks before this one are too many or too slow.
#[derive(Debug)]
struct TooManyAttempts;

// ---------------------------
//   Turn
// ---------------------------
/// The place of a password check in the line of its client: left when dropped, for the next one.
struct Turn {
    /// The limiter.
    logins: Arc<LoginLimiter>,
    /// The client.
    address: String,
    /// The turn itself, once it came.
    held: Option<OwnedSemaphorePermit>,
}

// ---------------------------
//   Turn Drop
// ---------------------------
impl Drop for Turn {
    /// The check is over, or it gave up.
    fn drop(&mut self) {
        self.logins.leave(&self.address);
        drop(self.held.take());
    }
}

// ---------------------------
//   remember
// ---------------------------
/// Whether key was not logged within REFUSED_LOG_PERIOD (and mark it logged now).
fn remember<K: std::hash::Hash + Eq>(table: &Mutex<HashMap<K, Instant>>, key: K) -> bool {
    let now = Instant::now();
    let mut table = lock(table);
    if table.get(&key).is_some_and(|at| now.duration_since(*at) < REFUSED_LOG_PERIOD) {
        return false;
    }
    if table.len() > LOGIN_MAX_ADDRESSES {
        table.clear();
    }
    table.insert(key, now);
    true
}

// ---------------------------
//   Gateway impl
// ---------------------------
impl Gateway {
    /// A gateway around the core's socket.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        auth: AuthStore,
        tokens: Tokens,
        sso: Sso,
        approvals: Approvals,
        core: PathBuf,
        log: Log,
        force_https: bool,
        allow: Vec<IpNet>,
        proxies: Vec<IpNet>,
        hosts: Option<Vec<String>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            auth: Arc::new(auth),
            tokens,
            logins: Arc::new(LoginLimiter::new(LOGIN_MAX_FAILURES, LOGIN_WINDOW, LOGIN_MAX_GLOBAL)),
            setup: SetupCode::new(),
            password_checks: Arc::new(Semaphore::new(1)),
            slow_checks: tokio::sync::Mutex::new(()),
            force_https,
            allow,
            proxies,
            hosts,
            sso,
            approvals,
            core,
            refusal_log: RefusalLog::new(Arc::clone(&log)),
            log,
            refused: Mutex::new(HashMap::new()),
            refused_hosts: Mutex::new(HashMap::new()),
        })
    }

    /// Whether a connection comes from a reverse proxy of WEBUI_TRUSTED_PROXIES.
    pub fn trusted_proxy(&self, addr: IpAddr) -> bool {
        let addr = crate::tls::canonical(addr);
        self.proxies.iter().any(|net| net.contains(&addr))
    }

    /// What an address that connects may do: a trusted proxy connects whatever WEBUI_ALLOW
    /// says (the people behind it are checked one by one, by network_filter), with no limit
    /// of connections of its own; any other address as admit_address says.
    pub fn admit_connection(&self, addr: IpAddr) -> crate::tls::Admission {
        if self.trusted_proxy(addr) {
            crate::tls::Admission::Proxy
        } else if self.admit_address(addr) {
            crate::tls::Admission::Client
        } else {
            crate::tls::Admission::Refused
        }
    }

    /// Whether a client address is in WEBUI_ALLOW (or loopback); a refused one is logged once an hour.
    pub fn admit_address(&self, addr: IpAddr) -> bool {
        if allowed(addr, &self.allow) {
            return true;
        }
        let addr = crate::tls::canonical(addr);
        if remember(&self.refused, addr) {
            self.refusal_log
                .write(&format!("Refused {addr}: not in WEBUI_ALLOW{}", refused_hint(addr)));
        }
        false
    }

    /// Log a security event, with the client address.
    fn event(&self, address: &str, text: &str) {
        (self.log)(&format!("{text} (from {address})"));
    }

    /// Count a wrong password (or setup code) of address, and log when it starts slowing down the checks.
    fn failed_login(&self, address: &str) {
        if self.logins.failed(address) {
            (self.log)(&format!(
                "{LOGIN_MAX_GLOBAL} wrong passwords in {} minutes from all clients: the logins of clients that sent a wrong one are slowed down (open sessions go on)",
                LOGIN_WINDOW.as_secs() / 60
            ));
        }
    }

    /// A wrong one-time code of who, sent after the right password: counted for the address
    /// like a wrong password, logged, and slowed down. When it is the one that makes the
    /// account's codes refused for a while (auth::CodeFailures), that goes to the audit:
    /// someone has the password and is guessing codes, or the owner's clock is wrong.
    async fn wrong_code(&self, who: &Identity, address: &str, text: &str) {
        self.failed_login(address);
        self.event(address, &format!("{text} ({:?})", who.name));
        if let Some(lock) = self.auth.take_code_lock(&who.name) {
            self.audit(
                &who.audit_name(),
                address,
                &format!(
                    "Second factor: {} wrong codes after the right password; the one-time codes of this account are refused for {} minutes (a recovery code is still accepted)",
                    crate::auth::CODE_MAX_FAILURES,
                    lock.as_secs() / 60
                ),
            );
        }
        tokio::time::sleep(AUTH_FAILURE_DELAY).await;
    }

    /// Run a password check or change for the client of address off the event loop, one at a time.
    ///
    /// Each scrypt hash takes 128 MiB: one at a time keeps a burst of wrong logins from
    /// pushing the container past its memory limit, and slows guessing.
    ///
    /// The checks of one client go one after the other too, and only the first of them stands
    /// among those of the other clients. Two at the same moment are no attack (two people
    /// behind one address, two programs with a password): the second waits for its turn, up to
    /// LOGIN_TURN_WAIT, with at most LOGIN_MAX_WAITING of them. The turn comes back with the
    /// outcome, and who asked keeps it until a wrong password is counted: a burst of parallel
    /// guesses would otherwise pass the limit before its failures are. The limit is checked
    /// again once it is this check's turn.
    ///
    /// A check that began holds its turn to its end, even when who asked has gone and nobody
    /// waits for it any more: the hash is computed all the same, and a client that leaves at
    /// once and asks again would have as many computed together as it likes.
    async fn password_work<T: Send + 'static>(
        &self,
        address: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<(T, Turn), TooManyAttempts> {
        let line = self.logins.join(address).ok_or(TooManyAttempts)?;
        let mut mine = Turn {
            logins: Arc::clone(&self.logins),
            address: address.to_string(),
            held: None,
        };
        let came = tokio::time::timeout(LOGIN_TURN_WAIT, line.acquire_owned()).await;
        mine.held = came.ok().and_then(Result::ok);
        if mine.held.is_none() || self.logins.blocked(address) {
            return Err(TooManyAttempts);
        }
        let wait = self.logins.delay(address);
        if !wait.is_zero() {
            // Past the global limit: the slowed checks wait one after the other, outside the
            // queue of the checks, so a client without failures goes first.
            let _slow = self.slow_checks.lock().await;
            tokio::time::sleep(wait).await;
        }
        let turn = Arc::clone(&self.password_checks)
            .acquire_owned()
            .await
            .map_err(|_| TooManyAttempts)?;
        if self.logins.blocked(address) {
            return Err(TooManyAttempts);
        }
        let held = move || {
            let _until_the_end = turn;
            (work(), mine)
        };
        tokio::task::spawn_blocking(held).await.map_err(|_| TooManyAttempts)
    }

    /// Whether a password logs in (off with single sign-on only, unless WEBUI_LOCAL_LOGIN).
    pub fn local_login(&self) -> bool {
        self.sso.local_login()
    }

    /// A new session cookie of who for the client, for lifetime.
    pub fn session_cookie(&self, who: Identity, lifetime: Duration, secure: bool) -> HeaderValue {
        let lifetime = lifetime.min(SESSION_LIFETIME);
        let token = self.auth.new_session(who, lifetime);
        let secure = if secure { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{SESSION_COOKIE}={token}; Max-Age={}; Path=/; HttpOnly; SameSite=Strict{secure}",
            lifetime.as_secs()
        ))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
    }

    /// Ask the core to notify the admins that who waits for an approval of what. In the
    /// background: the answer to who does not wait for the notification.
    pub fn notice(&self, who: &str, what: &str, reason: &str) {
        let body = json!({"who": who, "what": what, "reason": reason}).to_string();
        let Ok(request) = hyper::Request::builder()
            .method(Method::POST)
            .uri(APPROVAL_NOTICE_PATH)
            .header(header::HOST, "core")
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                HEADER_USER,
                HeaderValue::from_str(&crate::text::header_name(who)).unwrap_or_else(|_| HeaderValue::from_static("?")),
            )
            .body(Full::new(Bytes::from(body)))
        else {
            return;
        };
        let (socket, log) = (self.core.clone(), Arc::clone(&self.log));
        tokio::spawn(async move {
            if let Err(err) = core_request(&socket, request).await {
                log(&format!("Cannot ask the core to notify a request for approval: {err}"));
            }
        });
    }

    /// Write a line in the audit log (through the core): what who did, from address.
    pub fn audit(&self, who: &str, address: &str, text: &str) {
        (self.log)(&format!("{AUDIT_PREFIX}{text} by {who:?} from {address:?}"));
    }
}

// ---------------------------
//   cookie
// ---------------------------
/// The session cookie of a request.
fn cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| {
            pair.trim()
                .strip_prefix(SESSION_COOKIE)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::to_string)
        })
}

/// The client of a request.
fn client_of(request: &Request) -> ClientInfo {
    request.extensions().get::<ClientInfo>().copied().unwrap_or(ClientInfo {
        addr: IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        secure: false,
    })
}

/// What the limits, the log and the audit call the client of a request: its address, or the
/// command line's name (terminal.rs).
fn address_of(request: &Request) -> String {
    if request.extensions().get::<Terminal>().is_some() {
        return crate::consts::COMMAND_CLIENT.into();
    }
    client_of(request).addr.to_string()
}

/// Whether the browser reached the web UI over HTTPS, directly or through a reverse proxy (X-Forwarded-Proto).
///
/// Trusting the proxy's header only decides whether the session cookie is marked Secure
/// and whether FORCE_HTTPS lets the request in: a client that fakes it gets a cookie its
/// own browser does not send back over HTTP.
fn is_https(request: &Request) -> bool {
    let forwarded = request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    client_of(request).secure
        || forwarded
            .split(',')
            .next()
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

/// A header's value as text.
fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

/// The text of a header the page sends percent-encoded (REAUTH_PASSWORD, REAUTH_CODE): a
/// header carries visible ASCII only, and a password with an accent would not get through.
/// Empty when the header is absent or is not the encoding of a text.
fn header_decoded(headers: &HeaderMap, name: &str) -> String {
    percent_encoding::percent_decode_str(header_text(headers, name))
        .decode_utf8()
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default()
}

/// A plain answer.
fn plain(status: u16, text: &'static str) -> Response {
    (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), text).into_response()
}

/// A redirect to a path of this server.
fn found(path: &'static str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, path)]).into_response()
}

/// Whether a path is the API or the metrics (programs, not pages).
fn is_program(path: &str) -> bool {
    path.starts_with("/api/") || path == "/metrics"
}

// ---------------------------
//   real_client
// ---------------------------
/// Behind a reverse proxy of WEBUI_TRUSTED_PROXIES, make the client of the request the one
/// its X-Forwarded-For names (forwarded_client), for everything after: WEBUI_ALLOW, the
/// limit of wrong logins, the audit. A request that does not come from such a proxy keeps
/// the address it connected from, whatever its headers say.
async fn real_client(State(gateway): State<Arc<Gateway>>, mut request: Request, next: Next) -> Response {
    let info = client_of(&request);
    if gateway.trusted_proxy(info.addr)
        && let Some(addr) = forwarded_client(request.headers(), &gateway.proxies)
    {
        request.extensions_mut().insert(ClientInfo {
            addr,
            secure: info.secure,
        });
    }
    next.run(request).await
}

// ---------------------------
//   network_filter
// ---------------------------
/// Answer only the addresses of WEBUI_ALLOW: the listener already closes the others at accept; this is the same rule again.
async fn network_filter(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if gateway.admit_address(client_of(&request).addr) {
        next.run(request).await
    } else {
        plain(403, "Forbidden")
    }
}

// ---------------------------
//   host_check
// ---------------------------
/// Answer only the host names of host_allowed: a bare 403 for others (logged once an hour per name), 400 without one.
///
/// Against DNS rebinding: a page of a site whose name was pointed at the server reaches it
/// from the browser with that name in the Host header. /healthz answers whatever the name.
async fn host_check(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if request.uri().path() == "/healthz" {
        return next.run(request).await;
    }
    let Some(host) = host_of(header_text(request.headers(), "host")) else {
        return plain(400, "Bad Request");
    };
    if host_allowed(&host, gateway.hosts.as_deref()) {
        return next.run(request).await;
    }
    let short: String = host.chars().take(100).collect();
    if remember(&gateway.refused_hosts, host) {
        gateway.refusal_log.write(&format!(
            "Refused the host name {short:?}: not a name of the LAN (if it is yours, set WEBUI_HOSTS={short})"
        ));
    }
    plain(403, "Forbidden")
}

// ---------------------------
//   security_headers
// ---------------------------
/// Forbid framing, inline scripts, content sniffing and cross-origin use on every answer.
async fn security_headers(request: Request, next: Next) -> Response {
    let program = is_program(request.uri().path());
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let defaults: [(HeaderName, &'static str); 8] = [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
        (HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
        (HeaderName::from_static("permissions-policy"), PERMISSIONS_POLICY),
        // Pages and static files are kept but asked for every time (a cheap 304): after an
        // update the browser must not run the old script.
        (header::CACHE_CONTROL, if program { "no-store" } else { "no-cache" }),
    ];
    for (name, value) in defaults {
        headers.entry(name).or_insert(HeaderValue::from_static(value));
    }
    // No name or version of the server software for a scanner.
    headers.insert(header::SERVER, HeaderValue::from_static("quickrest"));
    response
}

// ---------------------------
//   https_only
// ---------------------------
/// With FORCE_HTTPS, keep everything but HTTP_PATHS off plain HTTP.
///
/// A page gets https.html, whose script sends the browser to the same address over HTTPS,
/// built from the browser's own location: the server never builds a redirect from the
/// Host header, which the client sets; a browser already on HTTPS (a proxy that does not
/// send X-Forwarded-Proto) is told so and stays. The API and /metrics answer 403 https_required. No
/// Strict-Transport-Security: with a self-signed certificate it would turn the warning a
/// browser lets you pass into an error it does not.
async fn https_only(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if !gateway.force_https || is_https(&request) || HTTP_PATHS.contains(&path) {
        return next.run(request).await;
    }
    if is_program(path) || request.method() != Method::GET {
        return error(403, "https_required");
    }
    let mut response = asset("https.html", None);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ---------------------------
//   authentication
// ---------------------------
/// Let a request through with a session or Basic credentials; without credentials, only the setup.
///
/// A path with a "." or ".." part (also written %2e) gets a 404: the public paths are
/// matched as written, so /static/i18n/../app.js would pass as a translation.
async fn authentication(State(gateway): State<Arc<Gateway>>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let decoded = percent_encoding::percent_decode_str(&path).decode_utf8_lossy().into_owned();
    if [&path, &decoded]
        .iter()
        .any(|p| p.split('/').any(|part| part == "." || part == "..") || p.contains('\\'))
    {
        return error(404, "not_found");
    }
    if PUBLIC_PATHS.contains(&path.as_str()) || PUBLIC_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return next.run(request).await;
    }
    let auth = &gateway.auth;
    if !auth.enabled() {
        // First start: nothing but the setup page until the credentials are made.
        return if is_program(&path) {
            error(401, "setup_required")
        } else {
            found("/login")
        };
    }
    if let Some(who) = auth.session(cookie(request.headers()).as_deref()) {
        request.extensions_mut().insert(who);
        return next.run(request).await;
    }
    let authorization = header_text(request.headers(), "authorization").to_string();
    if authorization.starts_with(&format!("Bearer {}", crate::tokens::PREFIX)) {
        let address = address_of(&request);
        if gateway.logins.blocked(&address) {
            return error(429, "too_many_attempts");
        }
        if let Some(who) = gateway.tokens.check(&authorization) {
            request.extensions_mut().insert(who);
            return next.run(request).await;
        }
        // A guessed token counts like a wrong password.
        gateway.failed_login(&address);
        gateway.event(&address, "Wrong or ended API token");
        tokio::time::sleep(AUTH_FAILURE_DELAY).await;
        return error(401, "unauthorized");
    }
    if path == "/metrics" && request.method() == Method::GET && auth.check_metrics_token(&authorization) {
        request.extensions_mut().insert(Identity {
            name: "metrics".into(),
            kind: Kind::Metrics,
            roles: vec![roles::VIEWER.into()],
            plans: None,
            subject: String::new(),
        });
        return next.run(request).await;
    }
    if authorization.starts_with("Basic ") && gateway.local_login() {
        let address = address_of(&request);
        if gateway.logins.blocked(&address) {
            return error(429, "too_many_attempts");
        }
        let checker = Arc::clone(auth);
        match gateway
            .password_work(&address, move || checker.check_basic(&authorization))
            .await
        {
            Err(TooManyAttempts) => return error(429, "too_many_attempts"),
            Ok((Some(who), turn)) => {
                gateway.logins.succeeded(&address);
                // The next check goes on now: what is asked may take long, and check a password itself.
                drop(turn);
                request.extensions_mut().insert(who);
                return next.run(request).await;
            }
            Ok((None, _turn)) => {
                gateway.failed_login(&address);
                gateway.event(&address, "Wrong HTTP Basic credentials");
                tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            }
        }
    }
    // Programs (the API, a Prometheus scraper) get 401; a browser goes to the login page.
    if is_program(&path) {
        error(401, "unauthorized")
    } else {
        found("/login")
    }
}

// ---------------------------
//   csrf
// ---------------------------
/// Refuse a change that a page of another site could have sent.
///
/// A change needs the X-Requested-With header, which a page of another site cannot send
/// without a CORS preflight (never accepted here), and, when the browser sends one, an
/// Origin that matches the host. The API and /metrics also refuse any request, a GET too,
/// that the browser marks as sent by another site (Sec-Fetch-Site same-site or cross-site):
/// SameSite=Strict counts sites, not ports, so a page of another app of the server could
/// otherwise start a backup with a GET it may embed.
async fn csrf(request: Request, next: Next) -> Response {
    let headers = request.headers();
    if is_program(request.uri().path()) && FOREIGN_SITES.contains(&header_text(headers, "sec-fetch-site")) {
        return error(403, "csrf");
    }
    if [Method::GET, Method::HEAD, Method::OPTIONS].contains(request.method()) {
        return next.run(request).await;
    }
    // A token is sent by its script, never added by a browser on its own: no other site can use it.
    if request
        .extensions()
        .get::<Identity>()
        .is_some_and(|who| who.kind == Kind::Token)
    {
        return next.run(request).await;
    }
    if header_text(headers, CSRF_HEADER) != "fetch" {
        return error(403, "csrf");
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let netloc = origin
            .to_str()
            .ok()
            .and_then(|o| o.split_once("://"))
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        if !netloc.eq_ignore_ascii_case(header_text(headers, "host")) {
            return error(403, "csrf");
        }
    }
    next.run(request).await
}

// ---------------------------
//   content_type
// ---------------------------
/// The media type of an embedded file, by its extension.
fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

// ---------------------------
//   asset
// ---------------------------
/// An embedded file, or 304 when the browser has it (If-None-Match), or 404.
fn asset(name: &str, if_none_match: Option<&HeaderValue>) -> Response {
    let Some((bytes, tag)) = assets::get(name) else {
        return error(404, "not_found");
    };
    if if_none_match
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == tag))
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)]).into_response();
    }
    ([(header::CONTENT_TYPE, content_type(name)), (header::ETAG, tag)], bytes).into_response()
}

// ---------------------------
//   static_file
// ---------------------------
/// Serve a file of /static/ from the embedded ones.
async fn static_file(request: Request) -> Response {
    let name = request.uri().path().trim_start_matches("/static/");
    asset(name, request.headers().get(header::IF_NONE_MATCH))
}

// ---------------------------
//   index
// ---------------------------
/// Serve the page.
async fn index(request: Request) -> Response {
    asset("index.html", request.headers().get(header::IF_NONE_MATCH))
}

// ---------------------------
//   login_page
// ---------------------------
/// Serve the login page (also the first setup), or the main page with a session.
async fn login_page(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let failed_sso = request.uri().query().is_some_and(|q| q.contains("sso_error="));
    if gateway.auth.enabled() && !failed_sso && gateway.auth.session_valid(cookie(request.headers()).as_deref()) {
        return found("/");
    }
    asset("login.html", request.headers().get(header::IF_NONE_MATCH))
}

// ---------------------------
//   core_request
// ---------------------------
/// Send one request to the core over its socket: the answer, with its body still coming.
async fn core_request(
    socket: &std::path::Path,
    request: hyper::Request<Full<Bytes>>,
) -> Result<hyper::Response<hyper::body::Incoming>, String> {
    let stream = tokio::net::UnixStream::connect(socket).await.map_err(|err| err.to_string())?;
    request_on(stream, request, CORE_TIMEOUT).await
}

/// Send one request to the core over a connection to one of its sockets (the command line's
/// too), which must start answering within limit.
pub(crate) async fn request_on(
    stream: tokio::net::UnixStream,
    request: hyper::Request<Full<Bytes>>,
    limit: Duration,
) -> Result<hyper::Response<hyper::body::Incoming>, String> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|err| err.to_string())?;
    tokio::spawn(connection);
    tokio::time::timeout(limit, sender.send_request(request))
        .await
        .map_err(|_| "timeout".to_string())?
        .map_err(|err| err.to_string())
}

// ---------------------------
//   healthz
// ---------------------------
/// Answer the health check of Docker: ok when the core answers too. No login.
async fn healthz(State(gateway): State<Arc<Gateway>>) -> Response {
    let request = hyper::Request::builder()
        .uri("/healthz")
        .header(header::HOST, "core")
        .body(Full::new(Bytes::new()));
    let healthy = match request {
        Ok(request) => {
            matches!(tokio::time::timeout(Duration::from_secs(10), core_request(&gateway.core, request)).await, Ok(Ok(r)) if r.status() == StatusCode::OK)
        }
        Err(_) => false,
    };
    if healthy {
        plain(200, "ok")
    } else {
        plain(503, "core not answering")
    }
}

// ---------------------------
//   read_body
// ---------------------------
/// The body of a request: at most limit bytes, whole within BODY_TIMEOUT.
async fn read_body(body: Body, limit: usize) -> Result<Bytes, Response> {
    match tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(error(413, "too_large")),
        Err(_) => Err(error(408, "timeout")),
    }
}

// ---------------------------
//   read_object
// ---------------------------
/// The JSON object of a request body, or the answer to give.
async fn read_object(body: Body) -> Result<serde_json::Map<String, Value>, Response> {
    let bytes = read_body(body, CLIENT_MAX_SIZE).await?;
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(error(400, "invalid_document")),
        Err(_) => Err(error(400, "invalid_json")),
    }
}

/// A text field of a JSON object: Some("") when missing and default_empty, None when not a string.
fn field<'a>(data: &'a serde_json::Map<String, Value>, name: &str, default_empty: bool) -> Option<&'a str> {
    match data.get(name) {
        None if default_empty => Some(""),
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

/// A JSON answer that opens a new session of who.
fn with_session(gateway: &Gateway, who: Identity, body: Value, secure: bool) -> Response {
    let mut response = axum::Json(body).into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, gateway.session_cookie(who, SESSION_LIFETIME, secure));
    response
}

/// Who sent a request that got through the login (the authentication middleware set it).
fn who_of(request: &Request) -> Option<Identity> {
    request.extensions().get::<Identity>().cloned()
}

// ---------------------------
//   forward
// ---------------------------
/// Pass a request that got through the login to the core, with who sent it, and its answer back.
///
/// No limit on the whole answer (a download of a large file takes as long as it takes), but
/// the core must start answering, and keep sending, within CORE_TIMEOUT. An answer that
/// breaks halfway breaks the connection: the browser must see a broken download, never a
/// complete-looking one. In HTTP/1.0, which nginx speaks up to 1.29.6 unless it is told
/// otherwise, the end of the connection is the end of an answer whose length is not told: such
/// a one is given no end, until the proxy takes it for broken by itself.
async fn forward(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    if !is_program(&path) {
        return error(404, "not_found");
    }
    // No path of the API holds an escaped character; one that does could hide a key path
    // from REAUTH_PATHS and still reach it once the router decodes it.
    if path.contains('%') {
        return error(400, "bad_request");
    }
    if GATEWAY_API.contains(&path.as_str()) {
        // The gateway's own endpoints, with a method they do not take: never the core's.
        return error(405, "method_not_allowed");
    }
    if path == APPROVALS_PREFIX || path.starts_with(&format!("{APPROVALS_PREFIX}/")) {
        // Four eyes are the gateway's: a browser never reaches the core's notice.
        return error(404, "not_found");
    }
    let address = address_of(&request);
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    let old = request.version() == Version::HTTP_10;
    let (head, body) = request.into_parts();
    let mut outgoing = hyper::Request::builder()
        .method(head.method.clone())
        .uri(head.uri.path_and_query().map_or("/", |p| p.as_str()))
        .header(header::HOST, "core");
    for name in FORWARD_HEADERS {
        if let Some(value) = head.headers.get(name) {
            outgoing = outgoing.header(name, value);
        }
    }
    outgoing = outgoing.header(
        HEADER_USER,
        HeaderValue::from_str(&crate::text::header_name(&who.audit_name())).unwrap_or_else(|_| HeaderValue::from_static("?")),
    );
    outgoing = outgoing.header(HEADER_CLIENT, address.as_str());
    // Built here, never the client's: the core decides by them.
    outgoing = outgoing.header(HEADER_ROLES, who.roles.join(","));
    if let Some(plans) = &who.plans {
        outgoing = outgoing.header(HEADER_PLANS, plans.join(","));
    }
    // The key paths always need the password again; any other request may bring it (a
    // plan's change that removes more snapshots, which the core asks it for), or say that
    // the person signed in at the provider again.
    let proved = head.extensions.get::<Proved>().is_some();
    let protected = proved
        || REAUTH_PATHS.is_match(&path)
        || head.headers.contains_key(REAUTH_PASSWORD)
        || head.headers.contains_key(REAUTH_SSO);
    if protected {
        if !proved && let Some(refused) = reauthenticate(&gateway, &who, &head.headers, &address).await {
            return refused;
        }
        outgoing = outgoing.header(HEADER_REAUTH, "1");
    }
    // A sealed state and a recovery kit are larger than any other request; they come after the password
    // was checked.
    let limit = if [STATE_IMPORT_PATH, RECOVERY_PATH].contains(&path.as_str()) {
        STATE_MAX_BODY
    } else {
        CLIENT_MAX_SIZE
    };
    let body = match read_body(body, limit).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    // Four eyes: a protected request runs only with another admin's approval of this very request.
    if protected && gateway.approvals.enabled() {
        let target = head.uri.path_and_query().map_or(path.as_str(), |p| p.as_str());
        match approval_gate(&gateway, &who, &address, head.method.as_str(), target, &body, &head.headers) {
            Ok(approver) => {
                outgoing = outgoing.header(
                    HEADER_APPROVER,
                    HeaderValue::from_str(&crate::text::header_name(&approver))
                        .unwrap_or_else(|_| HeaderValue::from_static("?")),
                );
            }
            Err(response) => return response,
        }
    }
    let Ok(outgoing) = outgoing.body(Full::new(body)) else {
        return error(400, "bad_request");
    };
    let answer = match core_request(&gateway.core, outgoing).await {
        Ok(answer) => answer,
        Err(err) => {
            // Not the path: it comes from the client, and must not write lines of its own in the log.
            (gateway.log)(&format!("The core did not answer a request: {err}"));
            return error(502, "core_unavailable");
        }
    };
    let (parts, incoming) = answer.into_parts();
    let by_the_end = old && !parts.headers.contains_key(header::CONTENT_LENGTH);
    let stream = futures_util::stream::unfold(Some(incoming), move |state| async move {
        let mut incoming = state?;
        let why = loop {
            match tokio::time::timeout(CORE_TIMEOUT, incoming.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        return Some((Ok::<Bytes, std::io::Error>(data), Some(incoming)));
                    }
                }
                Ok(None) => return None,
                Ok(Some(Err(err))) => break std::io::Error::other(err),
                Err(_) => break std::io::Error::other("the core stopped sending"),
            }
        };
        drop(incoming);
        if by_the_end {
            tokio::time::sleep(HELD).await;
        }
        Some((Err(why), None))
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = parts.status;
    for name in RETURN_HEADERS {
        if let Some(value) = parts.headers.get(name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    // It may be a file that the backups keep sealed, or a key: not for a disk on the way.
    response
        .headers_mut()
        .insert(HEADER_BUFFERING, HeaderValue::from_static("no"));
    response
}

// ---------------------------
//   finished
// ---------------------------
/// Run a change of the gateway's own (people, credentials, tokens, single sign-on, approvals)
/// to its end, in a task of its own.
///
/// When the browser goes away the server drops the answer's future wherever it waits. A
/// password already changed would leave the sessions it ends open, and have no line in the
/// audit log. What goes to the core is not run so: the core finishes its changes itself, and
/// must see who asked go away for what only looks.
async fn finished(request: Request, next: Next) -> Response {
    if [Method::GET, Method::HEAD].contains(request.method()) {
        return next.run(request).await;
    }
    tokio::spawn(next.run(request))
        .await
        .unwrap_or_else(|_| error(500, "internal_error"))
}

// ---------------------------
//   router
// ---------------------------
/// The gateway's router, with its middlewares (outermost first: network, host, headers, HTTPS,
/// login, CSRF; innermost, for its own endpoints alone, finished).
pub fn router(gateway: &Arc<Gateway>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/login", get(login_page))
        .route("/healthz", get(healthz))
        .route("/api/v1/login", post(post_login))
        .route("/api/v1/logout", post(post_logout))
        .route("/api/v1/setup", post(post_setup))
        .route("/api/v1/auth", get(get_auth).put(put_auth))
        .route("/api/v1/auth/totp", post(post_totp))
        .route("/api/v1/auth/totp/confirm", post(post_totp_confirm))
        .route("/api/v1/auth/totp/disable", post(post_totp_disable))
        .route("/api/v1/users", get(get_users).post(post_user))
        .route("/api/v1/users/{name}", axum::routing::put(put_user).delete(delete_user))
        .route("/api/v1/tokens", get(get_tokens).post(post_token))
        .route("/api/v1/tokens/{id}", axum::routing::delete(delete_token))
        .route(oidc::START_PATH, get(sso_start))
        .route(oidc::CALLBACK_PATH, get(sso_callback))
        .route("/api/v1/oidc", get(get_oidc).put(put_oidc).delete(delete_oidc))
        .route("/api/v1/oidc/test", post(post_oidc_test))
        .route(APPROVALS_PREFIX, get(get_approvals))
        .route("/api/v1/approvals/settings", axum::routing::put(put_four_eyes))
        .route("/api/v1/approvals/{id}", get(get_approval))
        .route("/api/v1/approvals/{id}/approve", post(post_approve))
        .route("/api/v1/approvals/{id}/deny", post(post_deny))
        .route("/static/{*path}", get(static_file))
        .route_layer(middleware::from_fn(finished))
        .fallback(any(forward))
        .layer(middleware::from_fn(csrf))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), authentication))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), https_only))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), host_check))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), network_filter))
        .layer(middleware::from_fn_with_state(Arc::clone(gateway), real_client))
        .with_state(Arc::clone(gateway))
}

// ---------------------------
//   Built
// ---------------------------
/// The gateway as its environment asks for it.
pub struct Built {
    /// The state.
    pub gateway: Arc<Gateway>,
    /// Where to listen.
    pub host: String,
    /// The port.
    pub port: u16,
    /// The TLS configuration, when HTTPS is on.
    pub tls: Option<Arc<rustls::ServerConfig>>,
    /// How: over HTTP alone or HTTPS too, for the log.
    pub scheme: String,
}

// ---------------------------
//   one_line_log
// ---------------------------
/// The log that writes every text as one line. The core reads the gateway's output line by
/// line, and a line starting with AUDIT_PREFIX joins the audit: a line break inside a text
/// (an address of the provider, a group's name it sent) must never start such a line.
fn one_line_log(log: &Log) -> Log {
    let inner = Arc::clone(log);
    Arc::new(move |text: &str| inner(&crate::text::one_line(text)))
}

// ---------------------------
//   build
// ---------------------------
/// Build the gateway from its environment (as the core gives it).
///
/// A WEBUI_ALLOW that is not valid falls back to the private networks, and a certificate
/// that cannot be read or made leaves HTTPS (and the move to it) off: either way with an
/// error in the log, never a port open wider.
pub fn build(env: &Env, log: &Log) -> Result<Built, String> {
    let log = &one_line_log(log);
    let socket = PathBuf::from(env_text(env, CORE_SOCKET_ENV));
    let web_dir = PathBuf::from(env_text(env, WEB_DIR_ENV));
    if socket.as_os_str().is_empty() || web_dir.as_os_str().is_empty() {
        return Err(format!(
            "{CORE_SOCKET_ENV} and {WEB_DIR_ENV} must be set: the gateway is started by the core"
        ));
    }
    let port = match env_text(env, "WEBUI_PORT") {
        "" => DEFAULT_PORT,
        text => text
            .parse::<u16>()
            .map_err(|_| format!("WEBUI_PORT {text:?} is not a port"))?,
    };
    let host = match env_text(env, "WEBUI_HOST") {
        "" => "0.0.0.0".to_string(),
        // Most systems have that of IPv6 first, and a proxy asks for the other one.
        "localhost" => "127.0.0.1".to_string(),
        // An address of IPv6 is often written as a URL has it.
        text => text
            .strip_prefix('[')
            .and_then(|text| text.strip_suffix(']'))
            .unwrap_or(text)
            .to_string(),
    };
    let allow = parse_allow(env_text(env, "WEBUI_ALLOW")).unwrap_or_else(|err| {
        log(&format!(
            "ERROR: WEBUI_ALLOW is not valid ({err}); only the private networks are allowed"
        ));
        parse_allow("").unwrap_or_default()
    });
    let proxies = parse_proxies(env_text(env, "WEBUI_TRUSTED_PROXIES")).unwrap_or_else(|err| {
        log(&format!(
            "ERROR: WEBUI_TRUSTED_PROXIES is not valid ({err}); no proxy is trusted: every client has the address it connects from"
        ));
        Vec::new()
    });
    if !proxies.is_empty() {
        let list: Vec<String> = proxies.iter().map(ToString::to_string).collect();
        log(&format!(
            "Trusted proxies: {}. The client's address is taken from their X-Forwarded-For",
            list.join(", ")
        ));
    }
    let hosts = parse_hosts(env_text(env, "WEBUI_HOSTS")).unwrap_or_else(|err| {
        log(&format!(
            "ERROR: WEBUI_HOSTS is not valid ({err}); only the names of the LAN are allowed"
        ));
        Some(Vec::new())
    });
    let (tls, tls_error) = if env_flag(env, "ENABLE_TLS", true) {
        match crate::tls::server_config(&web_dir, env_text(env, "TLS_CERT").trim(), env_text(env, "TLS_KEY").trim()) {
            Ok(config) => (Some(config), String::new()),
            Err(err) => (None, err),
        }
    } else {
        (None, String::new())
    };
    // Moving browsers to an HTTPS that failed would lock everyone out.
    let force_https = env_flag(env, "FORCE_HTTPS", false) && tls.is_some();
    let auth = AuthStore::new(&web_dir, env);
    if env_flag(env, "WEBUI_RESET_2FA", false) {
        match auth.reset_totp() {
            Ok(true) => log("WARNING: WEBUI_RESET_2FA is set: the second factor was removed. Unset it, and turn it on again"),
            Ok(false) => {}
            Err(err) => log(&format!("ERROR: WEBUI_RESET_2FA: cannot remove the second factor: {err}")),
        }
    }
    if auth.metrics_token_short {
        log("ERROR: METRICS_TOKEN is shorter than 24 characters: it is ignored");
    }
    let tokens = Tokens::new(&web_dir);
    if tokens.broken() {
        log(&format!(
            "ERROR: {} cannot be read: no API token logs in until it is fixed or removed",
            crate::tokens::TOKENS_FILE
        ));
    }
    if auth.users_broken() {
        log(&format!(
            "ERROR: {} cannot be read: none of its people logs in until it is fixed or removed",
            crate::auth::USERS_FILE
        ));
    }
    let sso = Sso::new(&web_dir, env);
    if !sso.problem.is_empty() {
        log(&format!("ERROR: single sign-on is off: {}", sso.problem));
    }
    if let Some(settings) = sso.settings() {
        let passwords = if sso.local_login() {
            "passwords log in too"
        } else {
            "passwords do not log in"
        };
        log(&format!("Single sign-on with {} ({passwords})", settings.issuer));
    }
    let approvals = Approvals::new(&web_dir, env);
    if !approvals.problem.is_empty() {
        log(&format!("ERROR: {}", approvals.problem));
    }
    let gateway = Gateway::new(
        auth,
        tokens,
        sso,
        approvals,
        socket,
        Arc::clone(log),
        force_https,
        allow,
        proxies,
        hosts,
    );
    if gateway.approvals.enabled() {
        log("Four-eyes approval is on: protected operations wait for another admin's approval");
        if admins_now(&gateway) < 2 {
            log(
                "WARNING: four-eyes approval is on but only one admin can log in: nobody can approve. Add an admin, or start with FOUR_EYES=false",
            );
        }
    }
    let scheme = if tls.is_some() { "HTTPS and HTTP" } else { "HTTP" };
    let moved = if force_https { ", HTTP moved to HTTPS" } else { "" };
    let networks: Vec<String> = gateway.allow.iter().map(ToString::to_string).collect();
    log(&format!("Allowed networks: {}", networks.join(", ")));
    if !tls_error.is_empty() {
        log(&format!("ERROR: HTTPS is off: {tls_error}"));
    }
    if !gateway.auth.enabled() {
        log(&format!(
            "FIRST SETUP: no username and password are set. Open the web UI and enter this setup code: {} (a new one at every start)",
            gateway.setup.code().unwrap_or_default()
        ));
    }
    Ok(Built {
        gateway,
        host,
        port,
        tls,
        scheme: format!("{scheme}{moved}"),
    })
}

// ---------------------------
//   follow_parent
// ---------------------------
/// How often the gateway looks whether the core that started it is still there.
const PARENT_CHECK: Duration = Duration::from_secs(2);

/// Stop the gateway once its parent is gone (it is then adopted): a core killed without a word leaves no gateway behind holding the port.
async fn follow_parent(parent: u32, log: Log, stop: tokio_util::sync::CancellationToken) {
    let mut ticks = tokio::time::interval(PARENT_CHECK);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = ticks.tick() => {
                if std::os::unix::process::parent_id() != parent {
                    stop.cancel();
                    log("the core that started the gateway is gone: stopping");
                    return;
                }
            }
        }
    }
}

// ---------------------------
//   run
// ---------------------------
/// Answer the command line on a socket in the gateway's folder until stop (terminal.rs): root, and
/// the gateway's own user, whose files these are. Where it cannot be made the log says so, and the
/// page goes on without it.
fn follow_terminal(env: &Env, gateway: &Arc<Gateway>, log: &Log, stop: &tokio_util::sync::CancellationToken) {
    let folder = PathBuf::from(env_text(env, WEB_DIR_ENV));
    match crate::privsep::command_socket(&folder) {
        Ok((listener, _)) => {
            let router = terminal_router(gateway, vec![0, nix::unistd::geteuid().as_raw()]);
            tokio::spawn(crate::api::serve(listener, router, stop.clone()));
        }
        Err(err) => log(&format!(
            "The commands that ask for a password do not work: cannot listen in {}: {err}",
            folder.display()
        )),
    }
}

/// Run the gateway as started by the core until stop: the socket of the core and the web folder come in env.
pub async fn run(env: &Env, log: &Log, stop: tokio_util::sync::CancellationToken) -> Result<(), String> {
    crate::proxy::settle(env)?;
    let built = build(env, log)?;
    tokio::spawn(follow_parent(
        std::os::unix::process::parent_id(),
        Arc::clone(log),
        stop.clone(),
    ));
    let listener = tokio::net::TcpListener::bind((built.host.as_str(), built.port))
        .await
        .map_err(|err| format!("cannot listen on {}:{}: {err}", built.host, built.port))?;
    // Of one address alone it says which: nobody else gets an answer.
    let one = listener.local_addr().ok().filter(|at| !at.ip().is_unspecified());
    log(&format!(
        "quickrest {}: listening on port {}{} ({}) as uid {}",
        *VERSION,
        built.port,
        one.map_or_else(String::new, |at| format!(" of {}", at.ip())),
        built.scheme,
        nix::unistd::getuid()
    ));
    follow_terminal(env, &built.gateway, log, &stop);
    let admitting = Arc::clone(&built.gateway);
    let admit: crate::tls::Admit = Arc::new(move |addr| admitting.admit_connection(addr));
    crate::tls::serve(listener, built.tls, admit, router(&built.gateway), stop).await;
    Ok(())
}
