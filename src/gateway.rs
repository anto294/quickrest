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

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::api::error;
use crate::approvals::{self, Approvals, Gate};
use crate::assets;
use crate::auth::{AuthError, AuthStore, Code, Identity, Kind, SESSION_COOKIE, SESSION_LIFETIME};
use crate::consts::{
    APPROVAL_NOTICE_PATH, AUDIT_PREFIX, CORE_SOCKET_ENV, DEFAULT_PORT, Env, HEADER_APPROVER, HEADER_CLIENT, HEADER_PLANS,
    HEADER_REAUTH, HEADER_ROLES, HEADER_USER, REAUTH_PATTERN, STATE_IMPORT_PATH, STATE_MAX_BODY, VERSION, WEB_DIR_ENV,
    env_flag, env_text,
};
use crate::oidc::{self, Sso};
use crate::procs::lock;
use crate::random;
use crate::roles;
use crate::tls::ClientInfo;
use crate::tokens::{TokenError, Tokens};
use crate::totp;

/// The header a change of the page carries ("fetch"): a page of another site cannot send it without a preflight.
pub const CSRF_HEADER: &str = "x-requested-with";
/// A wrong password waits this long before its answer.
pub const AUTH_FAILURE_DELAY: Duration = Duration::from_secs(1);
/// Reachable without a login: the login page and what it loads, and /healthz.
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
    "/static/icons.js",
    "/static/https.js",
    "/static/logo.svg",
    "/static/favicon.svg",
    "/static/icon-512.png",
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
pub const FORWARD_HEADERS: &[HeaderName] = &[header::CONTENT_TYPE, header::ACCEPT];
/// Headers passed from the core back to the client.
pub const RETURN_HEADERS: &[HeaderName] = &[header::CONTENT_TYPE, header::CONTENT_DISPOSITION, header::CACHE_CONTROL];
/// The content security policy of every answer: no inline script or style, nothing from elsewhere.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; \
     connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";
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
    busy: Vec<String>,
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

    /// Start a password check of the client of address; false when it is blocked or has one under way.
    pub fn begin(&self, address: &str) -> bool {
        let key = Self::client(address);
        if self.blocked(address) {
            return false;
        }
        let mut state = lock(&self.state);
        if state.busy.contains(&key) {
            return false;
        }
        state.busy.push(key);
        true
    }

    /// The password check of the client of address is over.
    pub fn end(&self, address: &str) {
        let key = Self::client(address);
        lock(&self.state).busy.retain(|k| *k != key);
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
    pub logins: LoginLimiter,
    /// The first setup's code.
    pub setup: SetupCode,
    /// One password check at a time.
    password_checks: Semaphore,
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

/// A client with a password check under way, or blocked.
#[derive(Debug)]
struct TooManyAttempts;

// ---------------------------
//   Busy
// ---------------------------
/// The mark of a password check under way: removed when dropped.
struct Busy<'a> {
    /// The limiter.
    logins: &'a LoginLimiter,
    /// The client.
    address: String,
}

// ---------------------------
//   Busy Drop
// ---------------------------
impl Drop for Busy<'_> {
    /// The check is over.
    fn drop(&mut self) {
        self.logins.end(&self.address);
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
            logins: LoginLimiter::new(LOGIN_MAX_FAILURES, LOGIN_WINDOW, LOGIN_MAX_GLOBAL),
            setup: SetupCode::new(),
            password_checks: Semaphore::new(1),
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
    /// pushing the container past its memory limit, and slows guessing. A client has at
    /// most one check waiting or running: a burst of parallel guesses would otherwise all
    /// pass the limit before the first failure is counted. The limit is checked again once
    /// it is this check's turn.
    async fn password_work<T: Send + 'static>(
        &self,
        address: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, TooManyAttempts> {
        if !self.logins.begin(address) {
            return Err(TooManyAttempts);
        }
        let _busy = Busy {
            logins: &self.logins,
            address: address.to_string(),
        };
        let wait = self.logins.delay(address);
        if !wait.is_zero() {
            // Past the global limit: the slowed checks wait one after the other, outside the
            // queue of the checks, so a client without failures goes first.
            let _slow = self.slow_checks.lock().await;
            tokio::time::sleep(wait).await;
        }
        let _turn = self.password_checks.acquire().await.map_err(|_| TooManyAttempts)?;
        if self.logins.blocked(address) {
            return Err(TooManyAttempts);
        }
        tokio::task::spawn_blocking(work).await.map_err(|_| TooManyAttempts)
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
/// Host header, which the client sets. The API and /metrics answer 403 https_required. No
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
        let address = client_of(&request).addr.to_string();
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
        let address = client_of(&request).addr.to_string();
        if gateway.logins.blocked(&address) {
            return error(429, "too_many_attempts");
        }
        let checker = Arc::clone(auth);
        match gateway
            .password_work(&address, move || checker.check_basic(&authorization))
            .await
        {
            Err(TooManyAttempts) => return error(429, "too_many_attempts"),
            Ok(Some(who)) => {
                gateway.logins.succeeded(&address);
                request.extensions_mut().insert(who);
                return next.run(request).await;
            }
            Ok(None) => {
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
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|err| err.to_string())?;
    tokio::spawn(connection);
    tokio::time::timeout(CORE_TIMEOUT, sender.send_request(request))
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
//   post_login
// ---------------------------
/// Check the credentials and open a session.
async fn post_login(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(username), Some(password), Some(code)) = (
        field(&data, "username", false),
        field(&data, "password", false),
        field(&data, "code", true),
    ) else {
        return error(400, "invalid_document");
    };
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    let (auth, user, pass, code) = (
        Arc::clone(&gateway.auth),
        username.to_string(),
        password.to_string(),
        code.to_string(),
    );
    // The code is checked (and used up) only after a right password: a wrong guess of the
    // password must not burn the owner's current code. A right password with the second
    // factor on and no code yet asks for the code: the page shows its field only then.
    let checked = gateway
        .password_work(&address, move || -> std::io::Result<Login> {
            let Some(who) = auth.login(&user, &pass) else {
                return Ok(Login::Wrong);
            };
            if !auth.totp_enabled(&who.name) {
                return Ok(Login::Right(who));
            }
            if code.trim().is_empty() {
                return Ok(Login::CodeRequired);
            }
            Ok(match auth.check_code(&who.name, &code)? {
                Code::Right => Login::Right(who),
                Code::Wrong => Login::WrongCode(who),
                Code::Locked => Login::CodeLocked(who),
            })
        })
        .await;
    match checked {
        Err(TooManyAttempts) => error(429, "too_many_attempts"),
        Ok(Err(err)) => save_failed(&gateway, &err),
        Ok(Ok(Login::CodeRequired)) => error(401, "code_required"),
        Ok(Ok(Login::Wrong)) => {
            gateway.failed_login(&address);
            let shown: String = username.chars().take(64).collect();
            gateway.event(&address, &format!("Wrong login for {shown:?}"));
            tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            error(401, "wrong_credentials")
        }
        Ok(Ok(Login::WrongCode(who))) => {
            gateway
                .wrong_code(&who, &address, "Wrong code at the login, after the right password")
                .await;
            error(401, "wrong_code")
        }
        Ok(Ok(Login::CodeLocked(who))) => {
            gateway
                .wrong_code(&who, &address, "A code at the login while the codes are refused")
                .await;
            error(429, "code_locked")
        }
        Ok(Ok(Login::Right(who))) => {
            if !gateway.local_login() {
                // Single sign-on only: the password was right, but it is not the way in.
                return error(403, "local_login_off");
            }
            gateway.logins.succeeded(&address);
            gateway.audit(&who.audit_name(), &address, "Login");
            with_session(&gateway, who, json!({"ok": true}), secure)
        }
    }
}

/// What a login attempt gave.
enum Login {
    /// Wrong username or password.
    Wrong,
    /// Right password, the second factor is on and no code came: ask for it.
    CodeRequired,
    /// Right password, wrong one-time code.
    WrongCode(Identity),
    /// Right password, a one-time code not checked: the account's codes are refused for now.
    CodeLocked(Identity),
    /// Everything right: who logged in.
    Right(Identity),
}

// ---------------------------
//   post_logout
// ---------------------------
/// Close the session.
async fn post_logout(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    gateway.auth.end_session(cookie(request.headers()).as_deref());
    let mut response = axum::Json(json!({"ok": true})).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("qr_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict"),
    );
    response
}

// ---------------------------
//   get_auth
// ---------------------------
/// Whether credentials exist (else the setup is needed), where they come from, and the username for a session.
async fn get_auth(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let token = cookie(request.headers());
    // Before the login, nothing about the account.
    let who = gateway.auth.session(token.as_deref());
    let mut status = gateway.auth.status(who.as_ref());
    status["local_login"] = json!(gateway.local_login());
    status["sso"] = json!({"enabled": gateway.sso.enabled(), "name": gateway.sso.name()});
    status["four_eyes"] = json!(gateway.approvals.enabled());
    if let Some(who) = &who {
        status["approvals_waiting"] = json!(gateway.approvals.waiting(who));
    }
    if who.is_some() {
        status["fresh"] = json!(gateway.auth.fresh_until(token.as_deref()).is_some());
    }
    axum::Json(status).into_response()
}

/// The answer of a failed write of the credentials.
fn save_failed(gateway: &Gateway, err: &std::io::Error) -> Response {
    (gateway.log)(&format!("ERROR: cannot save the credentials: {err}"));
    error(500, "save_failed")
}

// ---------------------------
//   post_setup
// ---------------------------
/// Create the first credentials with the setup code from the log, and log in.
async fn post_setup(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if gateway.auth.enabled() {
        return error(409, "already_set_up");
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(code), Some(username), Some(password)) = (
        field(&data, "code", false),
        field(&data, "username", false),
        field(&data, "password", false),
    ) else {
        return error(400, "invalid_document");
    };
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    if !gateway.setup.check(code) {
        gateway.failed_login(&address);
        gateway.event(&address, "Wrong setup code");
        tokio::time::sleep(AUTH_FAILURE_DELAY).await;
        return error(401, "wrong_setup_code");
    }
    let (auth, user, pass) = (Arc::clone(&gateway.auth), username.to_string(), password.to_string());
    match gateway
        .password_work(&address, move || auth.set_credentials(&user, &pass, ""))
        .await
    {
        Err(TooManyAttempts) => error(429, "too_many_attempts"),
        Ok(Err(AuthError::Code(code))) => error(400, code),
        Ok(Err(AuthError::Io(err))) => save_failed(&gateway, &err),
        Ok(Ok(_)) => {
            gateway.auth.end_all_sessions();
            gateway.logins.succeeded(&address);
            gateway.setup.used();
            let Some(who) = gateway.auth.identity(&gateway.auth.username()) else {
                return error(500, "internal_error");
            };
            gateway.audit(&who.audit_name(), &address, "First setup done: credentials created");
            let status = gateway.auth.status(Some(&who));
            with_session(&gateway, who, status, secure)
        }
    }
}

// ---------------------------
//   put_auth
// ---------------------------
/// Change one's own password (and, for the main account, the username), with the current
/// password. The person's other sessions end; this one gets a new session.
async fn put_auth(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = gateway.auth.session(cookie(request.headers()).as_deref()) else {
        return error(401, "unauthorized");
    };
    if !who.has_password() {
        return error(409, "account_elsewhere");
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(username), Some(password), Some(current)) = (
        field(&data, "username", true),
        field(&data, "password", true),
        field(&data, "current", true),
    ) else {
        return error(400, "invalid_document");
    };
    // The current password is a password check like a login: a stolen session must not guess it freely.
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    let (auth, user, pass, current, name, owner) = (
        Arc::clone(&gateway.auth),
        username.to_string(),
        password.to_string(),
        current.to_string(),
        who.name.clone(),
        who.kind == Kind::Owner,
    );
    let work = move || {
        if owner {
            auth.set_credentials(&user, &pass, &current).map(|_| ())
        } else {
            auth.set_password(&name, &current, &pass)
        }
    };
    match gateway.password_work(&address, work).await {
        Err(TooManyAttempts) => error(429, "too_many_attempts"),
        Ok(Err(AuthError::Code(code))) => {
            if code == "wrong_password" {
                gateway.failed_login(&address);
                gateway.event(&address, "Wrong current password when changing the credentials");
                tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            }
            error(400, code)
        }
        Ok(Err(AuthError::Io(err))) => save_failed(&gateway, &err),
        Ok(Ok(())) => {
            gateway.auth.end_sessions_of(who.kind, &who.name, None);
            let now = if owner { gateway.auth.username() } else { who.name.clone() };
            let Some(after) = gateway.auth.identity(&now) else {
                return error(500, "internal_error");
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Own credentials changed, now for {now:?}; the other sessions ended"),
            );
            let status = gateway.auth.status(Some(&after));
            with_session(&gateway, after, status, secure)
        }
    }
}

/// The JSON object of a request that needs a session of someone with a password here, who
/// it is and the client; or the answer to give.
async fn session_object(
    gateway: &Gateway,
    request: Request,
) -> Result<(serde_json::Map<String, Value>, Identity, String, bool), Response> {
    let Some(who) = gateway.auth.session(cookie(request.headers()).as_deref()) else {
        return Err(error(401, "unauthorized"));
    };
    if !who.has_password() {
        return Err(error(409, "account_elsewhere"));
    }
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    Ok((read_object(request.into_body()).await?, who, address, secure))
}

// ---------------------------
//   post_totp
// ---------------------------
/// Make a secret for the second factor and show it (with a session); it is in force only once confirmed.
async fn post_totp(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let who = match session_object(&gateway, request).await {
        Ok((_, who, ..)) => who,
        Err(response) => return response,
    };
    match gateway.auth.begin_totp(&who.name) {
        Ok(secret) => axum::Json(json!({"uri": totp::uri(&secret, &who.name, "quickrest"), "secret": secret})).into_response(),
        Err(AuthError::Code(code)) => error(409, code),
        Err(AuthError::Io(err)) => save_failed(&gateway, &err),
    }
}

// ---------------------------
//   totp_change
// ---------------------------
/// Confirm (on) or disable the second factor with the current password and a code; every other session ends.
async fn totp_change(gateway: Arc<Gateway>, request: Request, on: bool) -> Response {
    let (data, who, address, secure) = match session_object(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let (Some(current), Some(code)) = (field(&data, "current", false), field(&data, "code", false)) else {
        return error(400, "invalid_document");
    };
    if gateway.logins.blocked(&address) {
        return error(429, "too_many_attempts");
    }
    let (auth, current, code, name) = (
        Arc::clone(&gateway.auth),
        current.to_string(),
        code.to_string(),
        who.name.clone(),
    );
    let work = move || {
        if on {
            auth.confirm_totp(&name, &current, &code)
        } else {
            auth.disable_totp(&name, &current, &code)
        }
    };
    match gateway.password_work(&address, work).await {
        Err(TooManyAttempts) => error(429, "too_many_attempts"),
        Ok(Err(AuthError::Code(code))) => {
            if code == "wrong_password" {
                gateway.failed_login(&address);
                gateway.event(&address, "Wrong password when changing the second factor");
                tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            } else if code == "wrong_code" || code == "code_locked" {
                gateway
                    .wrong_code(&who, &address, "Wrong code when changing the second factor")
                    .await;
            }
            error(if code == "code_locked" { 429 } else { 400 }, code)
        }
        Ok(Err(AuthError::Io(err))) => save_failed(&gateway, &err),
        Ok(Ok(recovery)) => {
            gateway.auth.end_sessions_of(who.kind, &who.name, None);
            let done = if on {
                "Own second factor turned on"
            } else {
                "Own second factor turned off"
            };
            gateway.audit(&who.audit_name(), &address, &format!("{done}; the other sessions ended"));
            let mut body = gateway.auth.status(Some(&who));
            if on {
                body["recovery"] = json!(recovery);
            }
            with_session(&gateway, who, body, secure)
        }
    }
}

// ---------------------------
//   post_totp_confirm
// ---------------------------
/// Turn the second factor on; the answer holds the recovery codes, shown this once.
async fn post_totp_confirm(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    totp_change(gateway, request, true).await
}

// ---------------------------
//   post_totp_disable
// ---------------------------
/// Turn the second factor off.
async fn post_totp_disable(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    totp_change(gateway, request, false).await
}

// ---------------------------
//   reauthenticate
// ---------------------------
/// Check that who is the one at the keyboard, for a protected request; None when so, else the answer to give.
///
/// Someone with a password here sends it again (and a code): counted like a login, wrong
/// ones go to the limiter and slow down. A person of single sign-on signs in again at the
/// provider, which makes the session fresh for a few minutes. A token never passes: a
/// script cannot do what needs a person.
async fn reauthenticate(gateway: &Gateway, who: &Identity, headers: &HeaderMap, address: &str) -> Option<Response> {
    match who.kind {
        Kind::Owner | Kind::Local => {}
        Kind::Sso => {
            return if gateway.auth.fresh_until(cookie(headers).as_deref()).is_some() {
                None
            } else {
                Some(error(403, "reauth_sso"))
            };
        }
        Kind::Token | Kind::Metrics => return Some(error(403, "reauth_impossible")),
    }
    let password = header_decoded(headers, REAUTH_PASSWORD);
    let code = header_decoded(headers, REAUTH_CODE);
    if password.is_empty() {
        return Some(error(403, "reauth_required"));
    }
    if gateway.logins.blocked(address) {
        return Some(error(429, "too_many_attempts"));
    }
    let (auth, name) = (Arc::clone(&gateway.auth), who.name.clone());
    // None: the password was wrong. Else what the code was (right without a second factor).
    let checked = gateway
        .password_work(address, move || -> std::io::Result<Option<Code>> {
            if !auth.check(&name, &password) {
                return Ok(None);
            }
            if auth.totp_enabled(&name) {
                auth.check_code(&name, &code).map(Some)
            } else {
                Ok(Some(Code::Right))
            }
        })
        .await;
    match checked {
        Err(TooManyAttempts) => Some(error(429, "too_many_attempts")),
        Ok(Err(err)) => Some(save_failed(gateway, &err)),
        Ok(Ok(Some(Code::Right))) => None,
        Ok(Ok(None)) => {
            gateway.failed_login(address);
            gateway.event(address, "Wrong password for a protected operation");
            tokio::time::sleep(AUTH_FAILURE_DELAY).await;
            Some(error(403, "reauth_wrong"))
        }
        Ok(Ok(Some(Code::Wrong))) => {
            gateway.wrong_code(who, address, "Wrong code for a protected operation").await;
            Some(error(403, "reauth_wrong"))
        }
        Ok(Ok(Some(Code::Locked))) => {
            gateway
                .wrong_code(who, address, "A code for a protected operation while the codes are refused")
                .await;
            Some(error(429, "code_locked"))
        }
    }
}

// ---------------------------
//   admin_request
// ---------------------------
/// For the gateway's own endpoints of the people (and tokens, and single sign-on): the admin
/// who sent the request, checked again as a protected operation, and the client; or the answer to give.
async fn admin_request(gateway: &Gateway, request: Request) -> Result<(Identity, String, Request), Response> {
    checked_request(gateway, request, true).await
}

/// admin_request, where approval says whether a change needs another admin's approval
/// when four eyes are on (not the approvals themselves, nor turning four eyes on).
async fn checked_request(
    gateway: &Gateway,
    request: Request,
    approval: bool,
) -> Result<(Identity, String, Request), Response> {
    let Some(who) = who_of(&request) else {
        return Err(error(401, "unauthorized"));
    };
    if !who.is_admin() {
        return Err(error(403, "role_forbidden"));
    }
    let address = client_of(&request).addr.to_string();
    if request.method() == Method::GET {
        return Ok((who, address, request));
    }
    if let Some(refused) = reauthenticate(gateway, &who, request.headers(), &address).await {
        return Err(refused);
    }
    if !approval || !gateway.approvals.enabled() {
        return Ok((who, address, request));
    }
    let (head, body) = request.into_parts();
    let body = read_body(body, CLIENT_MAX_SIZE).await?;
    let target = head.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    approval_gate(gateway, &who, &address, head.method.as_str(), &target, &body, &head.headers)?;
    Ok((who, address, Request::from_parts(head, Body::from(body))))
}

// ---------------------------
//   approval_gate
// ---------------------------
/// A protected request with four eyes on: who approved it (the approval now used, and
/// audited), or the answer that it waits for an approval (asked now: audited, and the
/// admins notified).
fn approval_gate(
    gateway: &Gateway,
    who: &Identity,
    address: &str,
    method: &str,
    target: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Result<String, Response> {
    // The page encodes the reason (a header carries ASCII only).
    let reason = percent_encoding::percent_decode_str(header_text(headers, APPROVAL_REASON)).decode_utf8_lossy();
    match gateway.approvals.gate(who, method, target, body, &reason) {
        Gate::Pass(id, approver) => {
            gateway.audit(
                &who.audit_name(),
                address,
                &format!("Approval {id} used: {method} {target}, approved by {approver:?}"),
            );
            Ok(approver)
        }
        Gate::Asked(approval, new) => {
            if new {
                let id = approval["id"].as_str().unwrap_or_default();
                gateway.audit(&who.audit_name(), address, &format!("Approval {id} asked: {method} {target}"));
                gateway.notice(
                    &who.audit_name(),
                    &format!("{method} {target}"),
                    approval["reason"].as_str().unwrap_or_default(),
                );
            }
            Err((
                StatusCode::FORBIDDEN,
                axum::Json(json!({"error": "approval_pending", "problems": [], "approval": approval})),
            )
                .into_response())
        }
        Gate::Refused(code) => Err(error(429, code)),
    }
}

// ---------------------------
//   get_users
// ---------------------------
/// The people (admins only): the main account, those of users.json, and the open sessions.
async fn get_users(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    let auth = &gateway.auth;
    axum::Json(json!({
        "owner": {"name": auth.username(), "source": auth.source(), "totp": auth.totp_enabled(&auth.username())},
        "users": auth.users(),
        "broken": auth.users_broken(),
        "sessions": auth.sessions(),
        "local_login": gateway.local_login(),
    }))
    .into_response()
}

/// The roles of a request's document: a list of texts.
fn roles_field(data: &serde_json::Map<String, Value>) -> Option<Vec<String>> {
    data.get("roles")?
        .as_array()?
        .iter()
        .map(|r| r.as_str().map(str::to_string))
        .collect()
}

/// The answer of a change of the people that could not be made.
fn change_failed(gateway: &Gateway, err: AuthError) -> Response {
    match err {
        AuthError::Code(code @ "not_found") => error(404, code),
        AuthError::Code(code @ ("user_exists" | "users_file_broken")) => error(409, code),
        AuthError::Code(code) => error(400, code),
        AuthError::Io(err) => save_failed(gateway, &err),
    }
}

// ---------------------------
//   post_user
// ---------------------------
/// Add a person: {name, password, roles}.
async fn post_user(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(name), Some(password), Some(roles)) = (
        field(&data, "name", false),
        field(&data, "password", false),
        roles_field(&data),
    ) else {
        return error(400, "invalid_document");
    };
    let (auth, name, password, by) = (
        Arc::clone(&gateway.auth),
        name.trim().to_string(),
        password.to_string(),
        who.audit_name(),
    );
    let added = name.clone();
    let shown = roles.join(", ");
    match tokio::task::spawn_blocking(move || auth.add_user(&name, &password, &roles, &by)).await {
        Ok(Ok(())) => {
            gateway.audit(&who.audit_name(), &address, &format!("Person {added:?} added ({shown})"));
            axum::Json(json!({"ok": true})).into_response()
        }
        Ok(Err(err)) => change_failed(&gateway, err),
        Err(_) => error(500, "internal_error"),
    }
}

// ---------------------------
//   put_user
// ---------------------------
/// Change a person: {roles?, password?, totp_off?}. Their sessions end.
async fn put_user(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let roles = match data.get("roles") {
        None | Some(Value::Null) => None,
        Some(_) => match roles_field(&data) {
            Some(roles) => Some(roles),
            None => return error(400, "invalid_document"),
        },
    };
    let password = match data.get("password") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return error(400, "invalid_document"),
    };
    let totp_off = data.get("totp_off").and_then(Value::as_bool).unwrap_or(false);
    if !gateway.auth.users().iter().any(|u| u["name"] == name.as_str()) {
        return error(404, "not_found");
    }
    if roles.as_ref().is_some_and(|r| !r.iter().any(|x| x == roles::ADMIN))
        && is_admin_user(&gateway, &name)
        && let Some(refused) = last_admin(&gateway, Some(&name), gateway.sso.settings().as_ref())
    {
        return refused;
    }
    let mut done = Vec::new();
    if roles.is_some() || password.is_some() {
        let (auth, person, roles_now, password_now) =
            (Arc::clone(&gateway.auth), name.clone(), roles.clone(), password.clone());
        let changed =
            tokio::task::spawn_blocking(move || auth.change_user(&person, roles_now.as_deref(), password_now.as_deref()))
                .await;
        match changed {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return change_failed(&gateway, err),
            Err(_) => return error(500, "internal_error"),
        }
        if let Some(roles) = &roles {
            done.push(format!("roles now {}", roles.join(", ")));
        }
        if password.is_some() {
            done.push("password set".into());
        }
    }
    if totp_off {
        match gateway.auth.remove_totp(&name) {
            Ok(true) => done.push("second factor removed".into()),
            Ok(false) => {}
            Err(err) => return save_failed(&gateway, &err),
        }
    }
    gateway.auth.end_sessions_of(Kind::Local, &name, None);
    gateway.audit(
        &who.audit_name(),
        &address,
        &format!("Person {name:?} changed: {}; their sessions ended", done.join(", ")),
    );
    axum::Json(json!({"ok": true})).into_response()
}

// ---------------------------
//   delete_user
// ---------------------------
/// Remove a person; their sessions end.
async fn delete_user(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if is_admin_user(&gateway, &name)
        && let Some(refused) = last_admin(&gateway, Some(&name), gateway.sso.settings().as_ref())
    {
        return refused;
    }
    match gateway.auth.remove_user(&name) {
        Ok(()) => {
            gateway.auth.end_sessions_of(Kind::Local, &name, None);
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Person {name:?} removed; their sessions ended"),
            );
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(err) => change_failed(&gateway, err),
    }
}

// ---------------------------
//   get_tokens
// ---------------------------
/// The API tokens (admins only), without their secrets.
async fn get_tokens(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    axum::Json(json!({"tokens": gateway.tokens.list(), "broken": gateway.tokens.broken()})).into_response()
}

/// The answer of a change of the tokens that could not be made.
fn token_failed(gateway: &Gateway, err: TokenError) -> Response {
    match err {
        TokenError::Code(code @ "not_found") => error(404, code),
        TokenError::Code(code @ ("tokens_file_broken" | "too_many_tokens")) => error(409, code),
        TokenError::Code(code) => error(400, code),
        TokenError::Io(err) => save_failed(gateway, &err),
    }
}

// ---------------------------
//   post_token
// ---------------------------
/// Make a token: {name, roles, plans: [ids] or null, days: n or null}. The answer holds it
/// whole, shown this once.
async fn post_token(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(name), Some(roles)) = (field(&data, "name", false), roles_field(&data)) else {
        return error(400, "invalid_document");
    };
    let plans = match data.get("plans") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => match items.iter().map(|p| p.as_str().map(str::to_string)).collect() {
            Some(plans) => Some(plans),
            None => return error(400, "invalid_document"),
        },
        Some(_) => return error(400, "invalid_document"),
    };
    let days = match data.get("days") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_i64() {
            Some(days) => Some(days),
            None => return error(400, "invalid_document"),
        },
    };
    let scope = plans.as_ref().map_or_else(
        || "every plan".to_string(),
        |p: &Vec<String>| format!("plans {}", p.join(", ")),
    );
    let end = days.map_or_else(|| "never ends".to_string(), |d| format!("ends in {d} days"));
    match gateway.tokens.create(name, &roles, plans, days, &who.audit_name()) {
        Ok((token, id)) => {
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("API token {name:?} ({id}) made: {}, {scope}, {end}", roles.join(", ")),
            );
            axum::Json(json!({"token": token, "id": id})).into_response()
        }
        Err(err) => token_failed(&gateway, err),
    }
}

// ---------------------------
//   delete_token
// ---------------------------
/// Revoke a token: it no longer logs in.
async fn delete_token(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    match gateway.tokens.revoke(&id) {
        Ok(name) => {
            gateway.audit(&who.audit_name(), &address, &format!("API token {name:?} ({id}) revoked"));
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(err) => token_failed(&gateway, err),
    }
}

// ---------------------------
//   forward
// ---------------------------
/// Pass a request that got through the login to the core, with who sent it, and its answer back.
///
/// No limit on the whole answer (a download of a large file takes as long as it takes), but
/// the core must start answering, and keep sending, within CORE_TIMEOUT. An answer that
/// breaks halfway breaks the connection: the browser must see a broken download, never a
/// complete-looking one.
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
    let address = client_of(&request).addr.to_string();
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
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
    let protected =
        REAUTH_PATHS.is_match(&path) || head.headers.contains_key(REAUTH_PASSWORD) || head.headers.contains_key(REAUTH_SSO);
    if protected {
        if let Some(refused) = reauthenticate(&gateway, &who, &head.headers, &address).await {
            return refused;
        }
        outgoing = outgoing.header(HEADER_REAUTH, "1");
    }
    // A sealed state is larger than any other request; it comes after the password was checked.
    let limit = if path == STATE_IMPORT_PATH {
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
    let stream = futures_util::stream::unfold(Some(incoming), |state| async move {
        let mut incoming = state?;
        loop {
            return match tokio::time::timeout(CORE_TIMEOUT, incoming.frame()).await {
                Ok(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => Some((Ok::<Bytes, std::io::Error>(data), Some(incoming))),
                    Err(_) => continue,
                },
                Ok(None) => None,
                Ok(Some(Err(err))) => Some((Err(std::io::Error::other(err)), None)),
                Err(_) => Some((Err(std::io::Error::other("the core stopped sending")), None)),
            };
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = parts.status;
    for name in RETURN_HEADERS {
        if let Some(value) = parts.headers.get(name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

// ---------------------------
//   state_cookie
// ---------------------------
/// The cookie that binds a login at the provider to this browser (empty and ended: removed).
///
/// SameSite=Lax: the provider sends the browser back with a navigation of its own site,
/// which a Strict cookie would miss. Only the two paths of single sign-on see it.
fn state_cookie(state: &str, secure: bool) -> HeaderValue {
    let age = if state.is_empty() {
        0
    } else {
        oidc::PENDING_LIFETIME.as_secs()
    };
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{}={state}; Max-Age={age}; Path={}; HttpOnly; SameSite=Lax{secure}",
        oidc::STATE_COOKIE,
        oidc::START_PATH
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// The state cookie of a request.
fn state_of(headers: &HeaderMap) -> String {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == oidc::STATE_COOKIE)
        .map(|(_, value)| value.to_string())
        .unwrap_or_default()
}

/// Back to the login page with a single sign-on error code, the state cookie removed.
fn sso_back(code: &str, secure: bool) -> Response {
    let location =
        HeaderValue::from_str(&format!("/login?sso_error={code}")).unwrap_or_else(|_| HeaderValue::from_static("/login"));
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, location),
            (header::SET_COOKIE, state_cookie("", secure)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response()
}

/// An embedded page that ends a trip to the provider, the state cookie removed.
fn sso_page(name: &str, secure: bool) -> Response {
    let mut response = asset(name, None);
    let headers = response.headers_mut();
    headers.remove(header::ETAG);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.append(header::SET_COOKIE, state_cookie("", secure));
    response
}

// ---------------------------
//   sso_start
// ---------------------------
/// Send the browser to the provider to log in; with ?reauth=1 and a session of the
/// provider, to sign in again there (the page opens it in a window of its own).
async fn sso_start(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let reauth = request.uri().query().is_some_and(|q| q.split('&').any(|p| p == "reauth=1"));
    if !gateway.auth.enabled() {
        return found("/login");
    }
    if !gateway.sso.enabled() {
        return sso_back("sso_off", secure);
    }
    let session = if reauth {
        let token = cookie(request.headers());
        match gateway.auth.session(token.as_deref()) {
            Some(who) if who.kind == Kind::Sso => token,
            _ => return sso_back("sso_expired", secure),
        }
    } else {
        None
    };
    match gateway.sso.start(session, &address).await {
        Ok((url, state)) => {
            let Ok(location) = HeaderValue::from_str(&url) else {
                return sso_back("sso_unavailable", secure);
            };
            (
                StatusCode::FOUND,
                [
                    (header::LOCATION, location),
                    (header::SET_COOKIE, state_cookie(&state, secure)),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
            )
                .into_response()
        }
        Err(err) => {
            (gateway.log)(&format!("ERROR: single sign-on cannot start: {err}"));
            sso_back("sso_unavailable", secure)
        }
    }
}

// ---------------------------
//   sso_callback
// ---------------------------
/// The provider sends the browser back: check that this browser started the login (the
/// state cookie), turn the code into who it is, and open a session (or, for a sign-in
/// again, let the session do protected operations for a few minutes).
async fn sso_callback(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (address, secure) = (client_of(&request).addr.to_string(), is_https(&request));
    let query: HashMap<String, String> = url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect();
    let state = query.get("state").cloned().unwrap_or_default();
    let bound = state_of(request.headers());
    let same: bool = subtle::ConstantTimeEq::ct_eq(state.as_bytes(), bound.as_bytes()).into();
    if state.is_empty() || !same {
        // Not this browser's login: a link someone sent, or the cookie ended.
        gateway.event(
            &address,
            "Single sign-on: a return from the provider without this browser's login",
        );
        return sso_back("sso_expired", secure);
    }
    if let Some(problem) = query.get("error") {
        let reauth = gateway.sso.abandon(&state);
        let said = query
            .get("error_description")
            .map(|d| crate::text::clip(d, 200))
            .unwrap_or_default();
        gateway.event(
            &address,
            &format!(
                "Single sign-on: the provider ended the login: {:?} {said:?}",
                crate::text::clip(problem, 64)
            ),
        );
        return if reauth == Some(true) {
            sso_page("sso-done.html", secure)
        } else {
            sso_back("sso_cancelled", secure)
        };
    }
    let code = query.get("code").cloned().unwrap_or_default();
    match gateway.sso.finish(&state, &code).await {
        Err((code, text)) => {
            gateway.event(&address, &format!("Single sign-on refused: {text}"));
            sso_back(code, secure)
        }
        Ok(oidc::Finished { who, session: None }) => {
            gateway.logins.succeeded(&address);
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Login (single sign-on, {})", who.roles.join(", ")),
            );
            let mut response = sso_page("sso-in.html", secure);
            response.headers_mut().append(
                header::SET_COOKIE,
                gateway.session_cookie(who, oidc::SSO_SESSION_LIFETIME, secure),
            );
            response
        }
        Ok(oidc::Finished {
            who,
            session: Some(token),
        }) => match gateway.auth.session(Some(&token)) {
            // The same person of the same provider: not whoever is signed in at the provider now.
            Some(current) if current.subject == who.subject => {
                gateway.auth.set_fresh(&token, Instant::now() + oidc::FRESH_FOR);
                gateway.audit(&who.audit_name(), &address, "Signed in again at the provider");
                sso_page("sso-done.html", secure)
            }
            Some(current) => {
                gateway.event(
                    &address,
                    &format!(
                        "Single sign-on: {:?} signed in again as {:?}, another person",
                        current.audit_name(),
                        who.audit_name()
                    ),
                );
                sso_back("sso_other_person", secure)
            }
            None => sso_back("sso_expired", secure),
        },
    }
}

// ---------------------------
//   get_oidc
// ---------------------------
/// The settings of single sign-on (admins only), without the client secret.
async fn get_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    if let Err(response) = admin_request(&gateway, request).await {
        return response;
    }
    axum::Json(gateway.sso.status()).into_response()
}

/// The answer of a change of single sign-on that could not be made.
fn sso_failed(gateway: &Gateway, err: oidc::SsoError) -> Response {
    match err {
        oidc::SsoError::Code(code) => error(if code == "sso_from_env" { 409 } else { 400 }, code),
        oidc::SsoError::Io(err) => {
            (gateway.log)(&format!("ERROR: cannot save {}: {err}", oidc::OIDC_FILE));
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   put_oidc
// ---------------------------
/// Set single sign-on (a protected operation). A client secret sent as null keeps the one
/// saved. Passwords can be turned off only from a session of the provider: proof that its
/// login works. The sessions of the provider end (its rules may have changed), but the caller's.
async fn put_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, request) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let token = cookie(request.headers());
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let keep_secret = data.get("client_secret").is_none_or(Value::is_null);
    let mut data = Value::Object(data);
    if keep_secret {
        data["client_secret"] = json!("");
    }
    let Ok(settings) = serde_json::from_value::<oidc::Settings>(data) else {
        return error(400, "invalid_document");
    };
    if !settings.local_login && who.kind != Kind::Sso {
        return error(409, "sso_untested");
    }
    if let Some(refused) = last_admin(&gateway, None, Some(&settings)) {
        return refused;
    }
    let (issuer, rules, local) = (settings.issuer.clone(), settings.rules.len(), settings.local_login);
    let worker = Arc::clone(&gateway);
    match tokio::task::spawn_blocking(move || worker.sso.save(settings, keep_secret)).await {
        Ok(Ok(())) => {
            let mut ended = vec![Kind::Sso];
            if !gateway.local_login() {
                ended.extend([Kind::Owner, Kind::Local]);
            }
            gateway.auth.end_sessions_of_kinds(&ended, token.as_deref());
            let passwords = if local {
                "passwords log in too"
            } else {
                "passwords do not log in"
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!("Single sign-on set: {issuer}, {rules} rules, {passwords}"),
            );
            axum::Json(gateway.sso.status()).into_response()
        }
        Ok(Err(err)) => sso_failed(&gateway, err),
        Err(_) => error(500, "save_failed"),
    }
}

// ---------------------------
//   delete_oidc
// ---------------------------
/// Turn single sign-on off (a protected operation): passwords log in again, and the
/// sessions of the provider end.
async fn delete_oidc(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (who, address, _) = match admin_request(&gateway, request).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if let Some(refused) = last_admin(&gateway, None, None) {
        return refused;
    }
    let worker = Arc::clone(&gateway);
    match tokio::task::spawn_blocking(move || worker.sso.remove()).await {
        Ok(Ok(())) => {
            gateway.auth.end_sessions_of_kinds(&[Kind::Sso], None);
            gateway.audit(&who.audit_name(), &address, "Single sign-on removed");
            axum::Json(gateway.sso.status()).into_response()
        }
        Ok(Err(err)) => sso_failed(&gateway, err),
        Err(_) => error(500, "save_failed"),
    }
}

// ---------------------------
//   post_oidc_test
// ---------------------------
/// Check a provider before saving it (admins only): its description, or what is wrong in words.
async fn post_oidc_test(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    if !who.is_admin() {
        return error(403, "role_forbidden");
    }
    let data = match read_object(request.into_body()).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let (Some(issuer), Some(ca)) = (field(&data, "issuer", false), field(&data, "ca", true)) else {
        return error(400, "invalid_document");
    };
    let ca = if ca.trim().is_empty() {
        gateway.sso.settings().map(|s| s.ca).unwrap_or_default()
    } else {
        ca.to_string()
    };
    match Sso::test(issuer.trim(), &ca).await {
        Ok(found) => axum::Json(json!({"ok": true, "provider": found})).into_response(),
        Err(text) => axum::Json(json!({"ok": false, "detail": text})).into_response(),
    }
}

// ---------------------------
//   admins
// ---------------------------
/// How many admins can log in, and so approve, with these single sign-on settings (None:
/// without single sign-on). Those with a password, the main account and the people with the
/// admin role but leaving (removed, or no longer admin), count only while passwords log in:
/// with the provider alone they cannot come in. The provider's people count by the rules
/// that give admin: one for each username or email, two for a group (Rule::people).
fn admins(gateway: &Gateway, leaving: Option<&str>, sso: Option<&oidc::Settings>) -> usize {
    let local = if gateway.sso.local_login_with(sso) {
        1 + gateway
            .auth
            .users()
            .iter()
            .filter(|u| u["name"].as_str() != leaving)
            .filter(|u| u["roles"].as_array().is_some_and(|r| r.iter().any(|x| x == roles::ADMIN)))
            .count()
    } else {
        0
    };
    let provider: usize = sso.map_or(0, |s| {
        s.rules
            .iter()
            .filter(|r| r.roles.iter().any(|x| x == roles::ADMIN))
            .map(oidc::Rule::people)
            .sum()
    });
    local + provider
}

/// How many admins can log in now (admins, with the settings in force).
fn admins_now(gateway: &Gateway) -> usize {
    admins(gateway, None, gateway.sso.settings().as_ref())
}

/// With four eyes on, the refusal of a change that would leave a single admin (nobody could approve).
fn last_admin(gateway: &Gateway, leaving: Option<&str>, sso: Option<&oidc::Settings>) -> Option<Response> {
    (gateway.approvals.enabled() && admins(gateway, leaving, sso) < 2).then(|| error(409, "four_eyes_last_admin"))
}

/// Whether name is a person with the admin role.
fn is_admin_user(gateway: &Gateway, name: &str) -> bool {
    gateway
        .auth
        .users()
        .iter()
        .any(|u| u["name"] == name && u["roles"].as_array().is_some_and(|r| r.iter().any(|x| x == roles::ADMIN)))
}

// ---------------------------
//   get_approvals
// ---------------------------
/// The requests for approval one may see (an admin all, anyone else their own), whether
/// four eyes are on, and how many admins can approve.
async fn get_approvals(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    axum::Json(json!({
        "enabled": gateway.approvals.enabled(),
        "forced": gateway.approvals.forced(),
        "admins": admins_now(&gateway),
        "approvals": gateway.approvals.list(&who),
    }))
    .into_response()
}

// ---------------------------
//   get_approval
// ---------------------------
/// One request for approval (the page of who asked waits on it).
async fn get_approval(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    gateway
        .approvals
        .get(&id, &who)
        .map_or_else(|| error(404, "not_found"), |found| axum::Json(found).into_response())
}

/// The note of an approval's decision: {note} or an empty body.
async fn note_of(body: Body) -> Result<String, Response> {
    let bytes = read_body(body, CLIENT_MAX_SIZE).await?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(String::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(data)) => Ok(data.get("note").and_then(Value::as_str).unwrap_or_default().to_string()),
        _ => Err(error(400, "invalid_json")),
    }
}

/// The answer of an approval that cannot be decided.
fn decision_failed(code: &'static str) -> Response {
    error(if code == "not_found" { 404 } else { 409 }, code)
}

// ---------------------------
//   post_approve
// ---------------------------
/// Approve a request (an admin who is not who asked, with their password or a sign-in
/// again): who asked may then send it, once, within an hour.
async fn post_approve(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let (who, address, request) = match checked_request(&gateway, request, false).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let note = match note_of(request.into_body()).await {
        Ok(note) => note,
        Err(response) => return response,
    };
    match gateway.approvals.approve(&id, &who, &note) {
        Ok(done) => {
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!(
                    "Approval {id} approved: {} {}, asked by {:?}",
                    done.method, done.path, done.asked_by
                ),
            );
            axum::Json(done.public()).into_response()
        }
        Err(code) => decision_failed(code),
    }
}

// ---------------------------
//   post_deny
// ---------------------------
/// Deny a request (an admin), or withdraw one's own.
async fn post_deny(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: Request,
) -> Response {
    let Some(who) = who_of(&request) else {
        return error(401, "unauthorized");
    };
    let address = client_of(&request).addr.to_string();
    let note = match note_of(request.into_body()).await {
        Ok(note) => note,
        Err(response) => return response,
    };
    match gateway.approvals.deny(&id, &who, &note) {
        Ok(done) => {
            let what = if done.status == approvals::Status::Cancelled {
                "withdrawn"
            } else {
                "denied"
            };
            gateway.audit(
                &who.audit_name(),
                &address,
                &format!(
                    "Approval {id} {what}: {} {}, asked by {:?}",
                    done.method, done.path, done.asked_by
                ),
            );
            axum::Json(done.public()).into_response()
        }
        Err(code) => decision_failed(code),
    }
}

// ---------------------------
//   put_four_eyes
// ---------------------------
/// Turn four eyes on (with the password again, and two admins at least) or off (which
/// itself needs another admin's approval).
async fn put_four_eyes(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let bytes = match read_body(body, CLIENT_MAX_SIZE).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let Some(on) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["enabled"].as_bool())
    else {
        return error(400, "invalid_document");
    };
    let request = Request::from_parts(head, Body::from(bytes));
    let (who, address, _) = match checked_request(&gateway, request, !on).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if on && admins_now(&gateway) < 2 {
        return error(409, "four_eyes_one_admin");
    }
    match gateway.approvals.set_enabled(on) {
        Ok(()) => {
            let state = if on { "on" } else { "off" };
            gateway.audit(&who.audit_name(), &address, &format!("Four-eyes approval turned {state}"));
            axum::Json(json!({"enabled": gateway.approvals.enabled()})).into_response()
        }
        Err(approvals::ApprovalError::Code(code)) => error(409, code),
        Err(approvals::ApprovalError::Io(err)) => {
            (gateway.log)(&format!("ERROR: cannot save {}: {err}", approvals::SETTINGS_FILE));
            error(500, "save_failed")
        }
    }
}

// ---------------------------
//   router
// ---------------------------
/// The gateway's router, with its middlewares (outermost first: network, host, headers, HTTPS, login, CSRF).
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
        text => text.to_string(),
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
    log(&format!(
        "quickrest {}: listening on port {port} ({scheme}{moved}) as uid {}",
        *VERSION,
        nix::unistd::getuid()
    ));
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
    })
}

// ---------------------------
//   run
// ---------------------------
/// Run the gateway as started by the core until stop: the socket of the core and the web folder come in env.
pub async fn run(env: &Env, log: &Log, stop: tokio_util::sync::CancellationToken) -> Result<(), String> {
    let built = build(env, log)?;
    let listener = tokio::net::TcpListener::bind((built.host.as_str(), built.port))
        .await
        .map_err(|err| format!("cannot listen on {}:{}: {err}", built.host, built.port))?;
    let admitting = Arc::clone(&built.gateway);
    let admit: crate::tls::Admit = Arc::new(move |addr| admitting.admit_connection(addr));
    crate::tls::serve(listener, built.tls, admit, router(&built.gateway), stop).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests::{Core, start};
    use tower::ServiceExt;

    /// A gateway in front of a test core, its log, and the core.
    async fn setup(dir: &std::path::Path, env: &[(&str, &str)]) -> (Arc<Gateway>, Router, Arc<Mutex<Vec<String>>>, Core) {
        let core = start(&dir.join("core"), None, false).await;
        let web = dir.join("web");
        std::fs::create_dir_all(&web).unwrap();
        let mut environment: Env = env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        environment.insert(CORE_SOCKET_ENV.into(), core.socket.to_string_lossy().into_owned());
        environment.insert(WEB_DIR_ENV.into(), web.to_string_lossy().into_owned());
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let log: Log = Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string()));
        let built = build(&environment, &log).unwrap();
        let router = router(&built.gateway);
        (built.gateway, router, lines, core)
    }

    /// An answer: (status, headers, body).
    async fn send(
        router: &Router,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
        from: &str,
    ) -> (u16, HeaderMap, String) {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "nas.local");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request.extensions_mut().insert(ClientInfo {
            addr: from.parse().unwrap(),
            secure: false,
        });
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The session cookie of a Set-Cookie header.
    fn session_of(headers: &HeaderMap) -> String {
        let value = headers[header::SET_COOKIE].to_str().unwrap();
        value.split(';').next().unwrap().to_string()
    }

    const FETCH: (&str, &str) = (CSRF_HEADER, "fetch");
    const LAN: &str = "192.168.1.5";

    #[test]
    fn networks_and_hosts() {
        let private = parse_allow("").unwrap();
        assert_eq!(private.len(), DEFAULT_ALLOW.len());
        assert_eq!(parse_allow("private, 2a02:1::5/64").unwrap().len(), DEFAULT_ALLOW.len() + 1);
        assert_eq!(parse_allow("all").unwrap().len(), 2);
        assert_eq!(parse_allow("10.1.2.3").unwrap()[0].to_string(), "10.1.2.3/32");
        assert!(parse_allow("nope").is_err());
        assert!(allowed("192.168.1.1".parse().unwrap(), &private));
        assert!(allowed("::ffff:10.0.0.1".parse().unwrap(), &private));
        assert!(allowed("127.0.0.1".parse().unwrap(), &[]));
        assert!(!allowed("8.8.8.8".parse().unwrap(), &private));
        assert!(refused_hint("2a02:1:2:3::5".parse().unwrap()).contains("2a02:1:2:3::/64"));
        // The trusted proxies: written out one by one, never every address.
        assert!(parse_proxies("").unwrap().is_empty());
        let proxies = parse_proxies("127.0.0.1, 10.0.0.0/24 ::1").unwrap();
        assert_eq!(proxies.len(), 3);
        for bad in ["all", "private", "0.0.0.0/0", "::/0", "proxy.lan"] {
            assert!(parse_proxies(bad).is_err(), "{bad}");
        }
        // The client is the last address of X-Forwarded-For that is not a proxy's.
        let client = |lines: &[&str]| {
            let mut headers = HeaderMap::new();
            for line in lines {
                headers.append("x-forwarded-for", HeaderValue::from_str(line).unwrap());
            }
            forwarded_client(&headers, &proxies).map(|addr| addr.to_string())
        };
        assert_eq!(client(&[]), None);
        assert_eq!(client(&["203.0.113.7"]).as_deref(), Some("203.0.113.7"));
        // What the client itself sent comes first, and counts for nothing.
        assert_eq!(
            client(&["127.0.0.1, 192.168.1.1, 203.0.113.7"]).as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(client(&["1.2.3.4, 203.0.113.7, 10.0.0.9"]).as_deref(), Some("203.0.113.7"));
        assert_eq!(
            client(&["1.2.3.4", "203.0.113.7", "10.0.0.9, ::1"]).as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(client(&["203.0.113.7:4711, [::1]:80"]).as_deref(), Some("203.0.113.7"));
        assert_eq!(client(&["::ffff:203.0.113.7"]).as_deref(), Some("203.0.113.7"));
        assert_eq!(client(&["10.0.0.8, 10.0.0.9"]).as_deref(), Some("10.0.0.8"));
        assert_eq!(client(&["unknown, 10.0.0.9"]).as_deref(), Some("10.0.0.9"));
        assert_eq!(client(&["unknown"]), None);
        assert_eq!(refused_hint("8.8.8.8".parse().unwrap()), "");
        assert_eq!(parse_hosts("").unwrap(), Some(vec![]));
        assert_eq!(parse_hosts("any").unwrap(), None);
        assert_eq!(
            parse_hosts("NAS.example.com., *.x.org").unwrap(),
            Some(vec!["nas.example.com".into(), "*.x.org".into()])
        );
        assert!(parse_hosts("a/b").is_err());
        assert_eq!(host_of("NAS.local:8080").as_deref(), Some("nas.local"));
        assert_eq!(host_of("[::1]:80").as_deref(), Some("::1"));
        assert_eq!(host_of("[zz]").as_deref(), None);
        assert_eq!(host_of("a b"), None);
        let names = vec!["nas.example.com".to_string(), "*.x.org".to_string()];
        assert!(host_allowed("10.0.0.1", Some(&names)));
        assert!(host_allowed("nas", Some(&names)));
        assert!(host_allowed("box.fritz.box", Some(&names)));
        assert!(host_allowed("nas.example.com", Some(&names)));
        assert!(host_allowed("a.x.org", Some(&names)));
        assert!(!host_allowed("evil.com", Some(&names)));
        assert!(host_allowed("evil.com", None));
    }

    #[test]
    fn limits_wrong_passwords() {
        let limiter = LoginLimiter::new(3, Duration::from_secs(60), 8);
        assert!(limiter.begin("10.0.0.1"));
        assert!(!limiter.begin("::ffff:10.0.0.1"), "one check at a time per client");
        limiter.end("10.0.0.1");
        for _ in 0..3 {
            limiter.failed("10.0.0.1");
        }
        assert!(limiter.blocked("10.0.0.1"));
        assert!(!limiter.begin("10.0.0.1"));
        limiter.succeeded("10.0.0.1");
        assert!(!limiter.blocked("10.0.0.1"));
        // A /64 is slowed down, never refused.
        for i in 0..3 {
            limiter.failed(&format!("2a02::{i}"));
        }
        assert!(!limiter.blocked("2a02::9"));
        assert_eq!(limiter.delay("2a02::9"), Duration::from_secs(2));
        // Past the global limit, only clients that failed are slowed.
        assert!(!limiter.failed("10.0.0.2"));
        assert!(limiter.failed("10.0.0.3"));
        assert!(limiter.delay("10.0.0.3") > Duration::ZERO);
        assert_eq!(limiter.delay("10.0.0.9"), Duration::ZERO);
        assert_eq!(LoginLimiter::network("10.0.0.1"), None);
        assert_eq!(LoginLimiter::client("name"), "name");
    }

    #[test]
    fn setup_codes_and_refusals() {
        let setup = SetupCode::default();
        let code = setup.code().unwrap();
        assert_eq!(code.len(), 19);
        assert!(setup.check(&code.to_uppercase().replace('-', " ")));
        assert!(!setup.check("0000"));
        setup.used();
        assert!(!setup.check(&code));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let refusals = RefusalLog::new(Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string())));
        for i in 0..30 {
            refusals.write(&format!("r{i}"));
        }
        assert_eq!(lines.lock().unwrap().len(), REFUSED_LOG_MAX + 1);
        // What the gateway logs is one line: a text cannot start an audit line of its own.
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let plain: Log = Arc::new(move |t: &str| kept.lock().unwrap().push(t.to_string()));
        one_line_log(&plain)(&format!("Single sign-on refused: a\n{AUDIT_PREFIX}Login by \"root\""));
        assert_eq!(
            *lines.lock().unwrap(),
            vec![format!("Single sign-on refused: a\\n{AUDIT_PREFIX}Login by \"root\"")]
        );
    }

    #[tokio::test]
    async fn first_setup_login_and_forward() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, router, lines, core) = setup(dir.path(), &[]).await;
        let code = gateway.setup.code().unwrap();
        assert!(lines.lock().unwrap().iter().any(|l| l.contains(&code)));
        // Before the setup: only the setup.
        assert_eq!(send(&router, "GET", "/api/v1/status", &[], "", LAN).await.0, 401);
        assert_eq!(send(&router, "GET", "/", &[], "", LAN).await.0, 302);
        assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.2, "ok");
        assert_eq!(
            send(&router, "POST", "/api/v1/setup", &[], "{}", LAN).await.0,
            403,
            "no CSRF header"
        );
        let (status, _, _) = send(
            &router,
            "POST",
            "/api/v1/setup",
            &[FETCH],
            &json!({"code": "1234", "username": "ann", "password": "a-long-password"}).to_string(),
            LAN,
        )
        .await;
        assert_eq!(status, 401);
        assert_eq!(
            send(&router, "POST", "/api/v1/setup", &[FETCH], "{\"code\": 1}", LAN).await.0,
            400
        );
        let (status, headers, _) = send(
            &router,
            "POST",
            "/api/v1/setup",
            &[FETCH],
            &json!({"code": code, "username": "ann", "password": "a-long-password"}).to_string(),
            LAN,
        )
        .await;
        assert_eq!(status, 200);
        let session = session_of(&headers);
        assert_eq!(send(&router, "POST", "/api/v1/setup", &[FETCH], "{}", LAN).await.0, 409);
        // A session reaches the core, with the user and client set by the gateway.
        let cookie = ("cookie", session.as_str());
        let (status, headers, body) =
            send(&router, "GET", "/api/v1/status", &[cookie, (HEADER_USER, "mallory")], "", LAN).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers[header::SERVER], "quickrest");
        assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
        assert_eq!(
            send(
                &router,
                "PUT",
                "/api/v1/settings",
                &[cookie, FETCH],
                "{\"max_concurrent\": 2}",
                LAN
            )
            .await
            .0,
            200
        );
        let audit: Vec<String> = core.parts.logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(
            audit.iter().any(|l| l.contains("by \"ann\" from \"192.168.1.5\"")),
            "{audit:?}"
        );
        // Login, logout, wrong passwords.
        let login = |password: &str| json!({"username": "ann", "password": password}).to_string();
        let (status, headers, _) = send(&router, "POST", "/api/v1/login", &[FETCH], &login("a-long-password"), LAN).await;
        assert_eq!(status, 200);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("HttpOnly; SameSite=Strict")
        );
        assert_eq!(
            send(&router, "POST", "/api/v1/login", &[FETCH], &login("wrong"), LAN).await.0,
            401
        );
        assert_eq!(send(&router, "POST", "/api/v1/login", &[FETCH], "[]", LAN).await.0, 400);
        assert_eq!(send(&router, "POST", "/api/v1/login", &[FETCH], "{", LAN).await.0, 400);
        let (_, auth_status, body) = send(&router, "GET", "/api/v1/auth", &[], "", LAN).await;
        assert!(auth_status.contains_key(header::CONTENT_SECURITY_POLICY));
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["username"], "");
        let (_, _, body) = send(&router, "GET", "/api/v1/auth", &[cookie], "", LAN).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["username"], "ann");
        // Basic credentials, for scripts.
        let basic = format!(
            "Basic {}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "ann:a-long-password")
        );
        assert_eq!(
            send(&router, "GET", "/api/v1/status", &[("authorization", &basic)], "", LAN)
                .await
                .0,
            200
        );
        assert_eq!(
            send(&router, "GET", "/api/v1/status", &[("authorization", "Basic eDp5")], "", LAN)
                .await
                .0,
            401
        );
        // Key endpoints need the password again.
        assert_eq!(
            send(&router, "POST", "/api/v1/key/reveal", &[cookie, FETCH], "{}", LAN)
                .await
                .0,
            403
        );
        assert_eq!(
            send(
                &router,
                "POST",
                "/api/v1/key/reveal",
                &[cookie, FETCH, (REAUTH_PASSWORD, "nope")],
                "{}",
                LAN
            )
            .await
            .0,
            403
        );
        let (status, _, body) = send(
            &router,
            "POST",
            "/api/v1/key/reveal",
            &[cookie, FETCH, (REAUTH_PASSWORD, "a-long-password")],
            "{}",
            LAN,
        )
        .await;
        assert_eq!(
            (status, serde_json::from_str::<Value>(&body).unwrap()["key"].clone()),
            (200, json!("global-key-123"))
        );
        // Any request may bring the password: it is checked then too (a plan's change that
        // removes more snapshots), and a wrong one never reaches the core.
        assert_eq!(
            send(
                &router,
                "PUT",
                "/api/v1/plans/abcd1234",
                &[cookie, FETCH, (REAUTH_PASSWORD, "nope")],
                "{}",
                LAN
            )
            .await
            .0,
            403
        );
        // So do the console's commands that change a repository, and deleting snapshots.
        assert_eq!(
            send(
                &router,
                "POST",
                "/api/v1/repos/abcd1234/snapshots/forget",
                &[cookie, FETCH],
                "{}",
                LAN
            )
            .await
            .0,
            403
        );
        assert_eq!(
            send(
                &router,
                "POST",
                "/api/v1/plans/abcd1234/command/write",
                &[cookie, FETCH],
                "{}",
                LAN
            )
            .await
            .0,
            403
        );
        // An escaped key path never gets past the check by being decoded later.
        assert_eq!(
            send(&router, "POST", "/api/v1/%6Bey/reveal", &[cookie, FETCH], "{}", LAN)
                .await
                .0,
            400
        );
        // CSRF.
        assert_eq!(send(&router, "PUT", "/api/v1/settings", &[cookie], "{}", LAN).await.0, 403);
        assert_eq!(
            send(
                &router,
                "PUT",
                "/api/v1/settings",
                &[cookie, FETCH, ("origin", "http://evil.com")],
                "{}",
                LAN
            )
            .await
            .0,
            403
        );
        assert_eq!(
            send(
                &router,
                "PUT",
                "/api/v1/settings",
                &[cookie, FETCH, ("origin", "http://nas.local")],
                "{}",
                LAN
            )
            .await
            .0,
            200
        );
        assert_eq!(
            send(
                &router,
                "GET",
                "/api/v1/status",
                &[cookie, ("sec-fetch-site", "cross-site")],
                "",
                LAN
            )
            .await
            .0,
            403
        );
        // Paths and methods.
        assert_eq!(send(&router, "GET", "/static/i18n/../x.js", &[], "", LAN).await.0, 404);
        assert_eq!(send(&router, "GET", "/static/i18n/%2e%2e/x.js", &[], "", LAN).await.0, 404);
        assert_eq!(send(&router, "GET", "/other", &[cookie], "", LAN).await.0, 404);
        assert_eq!(
            send(&router, "DELETE", "/api/v1/login", &[cookie, FETCH], "", LAN).await.0,
            405
        );
        let (status, headers, _) = send(&router, "GET", "/static/i18n/en.json", &[], "", LAN).await;
        assert_eq!(status, 200);
        let tag = headers[header::ETAG].to_str().unwrap().to_string();
        assert_eq!(
            send(&router, "GET", "/static/i18n/en.json", &[("if-none-match", &tag)], "", LAN)
                .await
                .0,
            304
        );
        assert_eq!(send(&router, "GET", "/login", &[cookie], "", LAN).await.0, 302);
        // Networks and host names.
        assert_eq!(send(&router, "GET", "/healthz", &[], "", "8.8.8.8").await.0, 403);
        let mut request = axum::http::Request::builder()
            .uri("/login")
            .header("host", "evil.com")
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ClientInfo {
            addr: LAN.parse().unwrap(),
            secure: false,
        });
        assert_eq!(router.clone().oneshot(request).await.unwrap().status(), 403);
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("Refused the host name \"evil.com\""))
        );
        // Change the credentials: every session ends, the caller gets a new one.
        let change = json!({"username": "bob", "password": "another-password", "current": "wrong"}).to_string();
        assert_eq!(
            send(&router, "PUT", "/api/v1/auth", &[cookie, FETCH], &change, LAN).await.0,
            400
        );
        let change = json!({"username": "bob", "password": "another-password", "current": "a-long-password"}).to_string();
        let (status, headers, _) = send(&router, "PUT", "/api/v1/auth", &[cookie, FETCH], &change, LAN).await;
        assert_eq!(status, 200);
        assert_eq!(send(&router, "GET", "/api/v1/status", &[cookie], "", LAN).await.0, 401);
        let session = session_of(&headers);
        let cookie = ("cookie", session.as_str());
        // The second factor.
        let (status, _, body) = send(&router, "POST", "/api/v1/auth/totp", &[cookie, FETCH], "{}", LAN).await;
        assert_eq!(status, 200);
        let secret = serde_json::from_str::<Value>(&body).unwrap()["secret"]
            .as_str()
            .unwrap()
            .to_string();
        let now_code = totp::code_at(&secret, totp::now() / totp::STEP).unwrap();
        let confirm = json!({"current": "another-password", "code": now_code}).to_string();
        let (status, headers, body) =
            send(&router, "POST", "/api/v1/auth/totp/confirm", &[cookie, FETCH], &confirm, LAN).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["recovery"]
                .as_array()
                .unwrap()
                .len(),
            totp::RECOVERY_CODES
        );
        let recovery_body = body;
        // With the second factor on, the code is asked only after a right password.
        let two = |code: &str| json!({"username": "bob", "password": "another-password", "code": code}).to_string();
        let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two(""), LAN).await;
        assert_eq!(
            (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
            (401, json!("code_required"))
        );
        let wrong = json!({"username": "bob", "password": "nope", "code": ""}).to_string();
        let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &wrong, LAN).await;
        assert_eq!(
            (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
            (401, json!("wrong_credentials"))
        );
        let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two("000000"), LAN).await;
        assert_eq!(
            (status, serde_json::from_str::<Value>(&body).unwrap()["error"].clone()),
            (401, json!("wrong_code"))
        );
        let session = session_of(&headers);
        let cookie = ("cookie", session.as_str());
        let (status, _, _) = send(
            &router,
            "POST",
            "/api/v1/auth/totp/disable",
            &[cookie, FETCH],
            &json!({"current": "another-password", "code": "000000"}).to_string(),
            LAN,
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(
            send(&router, "POST", "/api/v1/auth/totp/disable", &[cookie, FETCH], "{}", LAN)
                .await
                .0,
            400
        );
        assert_eq!(send(&router, "POST", "/api/v1/auth/totp", &[FETCH], "{}", LAN).await.0, 401);
        assert_eq!(
            send(&router, "POST", "/api/v1/logout", &[cookie, FETCH], "", LAN).await.0,
            200
        );
        assert_eq!(send(&router, "GET", "/api/v1/status", &[cookie], "", LAN).await.0, 401);
        // Wrong codes after the right password count for the account, whatever the address:
        // after CODE_MAX_FAILURES (two above), its codes are refused from a new address
        // too, the audit says so once, and a recovery code still logs in.
        for last in 6..9 {
            let (status, _, body) = send(
                &router,
                "POST",
                "/api/v1/login",
                &[FETCH],
                &two("000000"),
                &format!("192.168.1.{last}"),
            )
            .await;
            assert_eq!((status, body.contains("wrong_code")), (401, true), "{body}");
        }
        let (status, _, body) = send(&router, "POST", "/api/v1/login", &[FETCH], &two("000000"), "192.168.1.9").await;
        assert_eq!((status, body.contains("code_locked")), (429, true), "{body}");
        let logged = lines.lock().unwrap().join("\n");
        assert_eq!(logged.matches("AUDIT: Second factor: 5 wrong codes").count(), 1, "{logged}");
        assert!(logged.contains("refused for 15 minutes"), "{logged}");
        let recovery = serde_json::from_str::<Value>(&recovery_body).unwrap()["recovery"][0]
            .as_str()
            .unwrap()
            .to_string();
        let (status, _, _) = send(&router, "POST", "/api/v1/login", &[FETCH], &two(&recovery), "192.168.1.10").await;
        assert_eq!(status, 200);
        core.stop.cancel();
        // The core gone: 502, and an unhealthy check.
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::remove_file(&core.socket).unwrap();
        assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.0, 503);
    }

    /// Behind a trusted reverse proxy the client is the one its X-Forwarded-For names: for
    /// WEBUI_ALLOW, for the wrong logins and in the log. From anyone else the header is nothing.
    #[tokio::test]
    async fn behind_a_trusted_proxy() {
        use crate::tls::Admission;
        let dir = tempfile::tempdir().unwrap();
        let (gateway, router, lines, core) = setup(
            dir.path(),
            &[
                ("WEBUI_USERNAME", "me"),
                ("WEBUI_PASSWORD", "a-long-password"),
                ("WEBUI_ALLOW", "192.168.1.0/24"),
                ("WEBUI_TRUSTED_PROXIES", "10.9.9.9"),
            ],
        )
        .await;
        let proxy = "10.9.9.9";
        assert!(lines.lock().unwrap().join("\n").contains("Trusted proxies: 10.9.9.9/32"));
        // The proxy connects though WEBUI_ALLOW does not hold it; a stranger does not.
        assert_eq!(gateway.admit_connection(proxy.parse().unwrap()), Admission::Proxy);
        assert_eq!(gateway.admit_connection(LAN.parse().unwrap()), Admission::Client);
        assert_eq!(gateway.admit_connection("8.8.8.8".parse().unwrap()), Admission::Refused);
        // Through the proxy, WEBUI_ALLOW is about the person, not the proxy.
        let from = |client: &'static str| [("x-forwarded-for", client)];
        assert_eq!(send(&router, "GET", "/login", &from("192.168.1.50"), "", proxy).await.0, 200);
        assert_eq!(send(&router, "GET", "/login", &from("8.8.8.8"), "", proxy).await.0, 403);
        assert_eq!(
            send(&router, "GET", "/login", &from("192.168.1.50, 8.8.8.8"), "", proxy)
                .await
                .0,
            403
        );
        // Without the header the proxy speaks for itself, and it is not in WEBUI_ALLOW.
        assert_eq!(send(&router, "GET", "/login", &[], "", proxy).await.0, 403);
        // Someone who is not the proxy cannot name another address.
        assert_eq!(send(&router, "GET", "/login", &from("8.8.8.8"), "", LAN).await.0, 200);
        // A wrong login through the proxy is the person's, and the log says from where.
        let wrong = json!({"username": "me", "password": "nope", "code": ""}).to_string();
        let (status, _, _) = send(
            &router,
            "POST",
            "/api/v1/login",
            &[FETCH, ("x-forwarded-for", "192.168.1.50")],
            &wrong,
            proxy,
        )
        .await;
        assert_eq!(status, 401);
        let logged = lines.lock().unwrap().join("\n");
        assert!(logged.contains("Wrong login for \"me\" (from 192.168.1.50)"), "{logged}");
        assert!(!gateway.logins.blocked("192.168.1.50") && !gateway.logins.blocked(proxy));
        // A setting that is not a list of addresses trusts nobody.
        let second = tempfile::tempdir().unwrap();
        let (gateway, _, lines, other) = setup(second.path(), &[("WEBUI_TRUSTED_PROXIES", "all")]).await;
        assert!(gateway.proxies.is_empty());
        assert!(
            lines
                .lock()
                .unwrap()
                .join("\n")
                .contains("WEBUI_TRUSTED_PROXIES is not valid")
        );
        other.stop.cancel();
        core.stop.cancel();
    }

    #[tokio::test]
    async fn https_only_and_bad_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, router, lines, core) = setup(
            dir.path(),
            &[
                ("FORCE_HTTPS", "1"),
                ("WEBUI_ALLOW", "nope"),
                ("WEBUI_HOSTS", "a/b"),
                ("METRICS_TOKEN", "short"),
                ("WEBUI_RESET_2FA", "1"),
            ],
        )
        .await;
        assert!(gateway.force_https);
        let logged = lines.lock().unwrap().join("\n");
        assert!(logged.contains("WEBUI_ALLOW is not valid"));
        assert!(logged.contains("WEBUI_HOSTS is not valid"));
        assert!(logged.contains("METRICS_TOKEN is shorter"));
        assert_eq!(
            send(&router, "GET", "/api/v1/status", &[], "", LAN).await.2,
            "{\"error\":\"https_required\",\"problems\":[]}"
        );
        let (status, headers, _) = send(&router, "GET", "/login", &[], "", LAN).await;
        assert_eq!((status, headers[header::CACHE_CONTROL].to_str().unwrap()), (200, "no-store"));
        let (status, _, _) = send(&router, "GET", "/login", &[("x-forwarded-proto", "https")], "", LAN).await;
        assert_eq!(status, 200);
        assert_eq!(send(&router, "GET", "/healthz", &[], "", LAN).await.0, 200);
        core.stop.cancel();
        // Missing environment, bad port, a half TLS pair.
        let log: Log = Arc::new(|_: &str| {});
        assert!(build(&Env::new(), &log).is_err());
        let mut env: Env = [
            (CORE_SOCKET_ENV, "/s"),
            (WEB_DIR_ENV, dir.path().to_str().unwrap()),
            ("WEBUI_PORT", "x"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        assert!(build(&env, &log).is_err());
        env.insert("WEBUI_PORT".into(), "8080".into());
        env.insert("TLS_CERT".into(), "/c".into());
        env.insert("ENABLE_TLS".into(), "1".into());
        let built = build(&env, &log).unwrap();
        assert!(built.tls.is_none());
        assert_eq!((built.host.as_str(), built.port), ("0.0.0.0", 8080));
        // run listens until stopped; a port in use is an error.
        env.insert("WEBUI_HOST".into(), "127.0.0.1".into());
        env.insert("WEBUI_PORT".into(), "0".into());
        let stop = tokio_util::sync::CancellationToken::new();
        stop.cancel();
        run(&env, &log, stop).await.unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        env.insert("WEBUI_PORT".into(), taken.local_addr().unwrap().port().to_string());
        assert!(run(&env, &log, tokio_util::sync::CancellationToken::new()).await.is_err());
    }

    /// People added by an admin: their roles reach the core, a viewer cannot add anyone, the
    /// changes are audited and need the admin's password again, and a change of a person ends
    /// their sessions.
    #[tokio::test]
    async fn people_and_roles() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
        let json_type = ("content-type", "application/json");
        let login = |user: &str, pass: &str| json!({"username": user, "password": pass}).to_string();
        let (status, headers, _) = send(
            &app,
            "POST",
            "/api/v1/login",
            &[FETCH, json_type],
            &login("admin", "admin-pass"),
            LAN,
        )
        .await;
        assert_eq!(status, 200);
        let admin = session_of(&headers);
        let as_admin = [FETCH, json_type, ("cookie", admin.as_str())];
        let anna = json!({"name": "anna", "password": "anna-pass", "roles": ["viewer"]}).to_string();

        // Adding someone needs the password again.
        let (status, _, body) = send(&app, "POST", "/api/v1/users", &as_admin, &anna, LAN).await;
        assert_eq!((status, body.contains("reauth_required")), (403, true));
        let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
        let (status, _, body) = send(&app, "POST", "/api/v1/users", &reauth, &anna, LAN).await;
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = send(&app, "POST", "/api/v1/users", &reauth, &anna, LAN).await;
        assert_eq!((status, body.contains("user_exists")), (409, true));
        let (status, _, body) = send(&app, "GET", "/api/v1/users", &as_admin, "", LAN).await;
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listed["users"][0]["roles"], json!(["viewer"]));
        assert_eq!(listed["owner"]["name"], "admin");

        // anna logs in: a viewer reads, and the core refuses her changes.
        let (status, headers, _) = send(
            &app,
            "POST",
            "/api/v1/login",
            &[FETCH, json_type],
            &login("anna", "anna-pass"),
            LAN,
        )
        .await;
        assert_eq!(status, 200);
        let anna_session = session_of(&headers);
        let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
        let (status, _, body) = send(&app, "GET", "/api/v1/auth", &as_anna, "", LAN).await;
        assert_eq!(status, 200);
        let me: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (me["username"].clone(), me["kind"].clone(), me["roles"].clone()),
            (json!("anna"), json!("local"), json!(["viewer"]))
        );
        assert_eq!(send(&app, "GET", "/api/v1/status", &as_anna, "", LAN).await.0, 200);
        let (status, _, body) = send(&app, "PUT", "/api/v1/settings", &as_anna, "{}", LAN).await;
        assert_eq!((status, body.contains("role_forbidden")), (403, true));
        assert_eq!(send(&app, "GET", "/api/v1/users", &as_anna, "", LAN).await.0, 403);
        let (status, _, body) = send(&app, "POST", "/api/v1/users", &as_anna, &anna, LAN).await;
        assert_eq!((status, body.contains("role_forbidden")), (403, true));
        // Her own password, and her own second factor.
        let change = json!({"username": "ignored", "password": "anna-new-pass", "current": "anna-pass"}).to_string();
        let (status, headers, _) = send(&app, "PUT", "/api/v1/auth", &as_anna, &change, LAN).await;
        assert_eq!(status, 200);
        let anna_session = session_of(&headers);
        let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
        // A password with accents confirms a protected operation: the header carries it
        // percent-encoded (the core then refuses a viewer, the gateway let her through).
        let change = json!({"username": "ignored", "password": "pàss wörd 100% €", "current": "anna-new-pass"}).to_string();
        let (status, headers, _) = send(&app, "PUT", "/api/v1/auth", &as_anna, &change, LAN).await;
        assert_eq!(status, 200);
        let anna_session = session_of(&headers);
        let as_anna = [FETCH, json_type, ("cookie", anna_session.as_str())];
        for (sent, answer) in [
            ("p%C3%A0ss%20w%C3%B6rd%20100%25%20%E2%82%AC", "role_forbidden"),
            ("p%C3%A0ss%20w%C3%B6rd%20100%25", "reauth_wrong"),
            ("p%E0ss", "reauth_required"),
        ] {
            let with_password = [as_anna[0], as_anna[1], as_anna[2], (REAUTH_PASSWORD, sent)];
            let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &with_password, "{}", LAN).await;
            assert_eq!((status, body.contains(answer)), (403, true), "{sent}: {body}");
        }
        let (status, _, body) = send(&app, "POST", "/api/v1/auth/totp", &as_anna, "{}", LAN).await;
        assert_eq!(status, 200);
        assert!(body.contains("anna"));

        // An admin makes her an operator: her session ends.
        let change = json!({"roles": ["operator"], "totp_off": true}).to_string();
        let (status, _, body) = send(&app, "PUT", "/api/v1/users/anna", &reauth, &change, LAN).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(send(&app, "GET", "/api/v1/status", &as_anna, "", LAN).await.0, 401);
        let (status, headers, _) = send(
            &app,
            "POST",
            "/api/v1/login",
            &[FETCH, json_type],
            &login("anna", "pàss wörd 100% €"),
            LAN,
        )
        .await;
        assert_eq!(status, 200);
        let anna_session = session_of(&headers);
        let (status, _, body) = send(
            &app,
            "GET",
            "/api/v1/auth",
            &[FETCH, ("cookie", anna_session.as_str())],
            "",
            LAN,
        )
        .await;
        assert_eq!(status, 200);
        assert!(body.contains("\"operator\""));
        assert_eq!(send(&app, "PUT", "/api/v1/users/nobody", &reauth, &change, LAN).await.0, 404);
        let (status, _, body) = send(&app, "PUT", "/api/v1/users/anna", &reauth, r#"{"roles": ["root"]}"#, LAN).await;
        assert_eq!((status, body.contains("roles_invalid")), (400, true));

        // Removed: gone, with her session.
        assert_eq!(send(&app, "DELETE", "/api/v1/users/anna", &reauth, "", LAN).await.0, 200);
        assert_eq!(
            send(
                &app,
                "GET",
                "/api/v1/status",
                &[FETCH, ("cookie", anna_session.as_str())],
                "",
                LAN
            )
            .await
            .0,
            401
        );
        assert_eq!(send(&app, "DELETE", "/api/v1/users/anna", &reauth, "", LAN).await.0, 404);

        let lines = lines.lock().unwrap().clone();
        for wanted in [
            "AUDIT: Person \"anna\" added (viewer) by \"admin\"",
            "AUDIT: Login by \"anna\"",
            "AUDIT: Person \"anna\" changed: roles now operator; their sessions ended by \"admin\"",
            "AUDIT: Person \"anna\" removed; their sessions ended by \"admin\"",
        ] {
            assert!(lines.iter().any(|l| l.starts_with(wanted)), "{wanted} in {lines:?}");
        }
        drop((gateway, core));
    }

    /// API tokens: made by an admin with the password again and shown once; a token kept to a
    /// plan runs that plan without the page's header, nothing else; it never passes a
    /// protected operation; revoked, it no longer logs in.
    #[tokio::test]
    async fn api_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let (_gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
        let json_type = ("content-type", "application/json");
        let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
        let (_, headers, _) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
        let admin = session_of(&headers);
        let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
        crate::store::tests::local_storage(&core.parts.store, &dir.path().join("core"), "Here").await;
        let storage = core.parts.store.config().storages[0].id.clone();
        let data = dir.path().join("core/data");
        std::fs::create_dir_all(&data).unwrap();
        let mut plans = Vec::new();
        for name in ["One", "Two"] {
            let plan = json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
            let (status, _, body) = send(
                &app,
                "POST",
                "/api/v1/plans",
                &[FETCH, json_type, ("cookie", admin.as_str())],
                &plan,
                LAN,
            )
            .await;
            assert_eq!(status, 201, "{body}");
            plans.push(
                serde_json::from_str::<Value>(&body).unwrap()["plan"]["id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        }
        let wanted = json!({"name": "ci", "roles": ["operator"], "plans": [plans[0]], "days": 30}).to_string();
        let (status, _, body) = send(
            &app,
            "POST",
            "/api/v1/tokens",
            &[FETCH, json_type, ("cookie", admin.as_str())],
            &wanted,
            LAN,
        )
        .await;
        assert_eq!((status, body.contains("reauth_required")), (403, true));
        let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &reauth, &wanted, LAN).await;
        assert_eq!(status, 200, "{body}");
        let made: Value = serde_json::from_str(&body).unwrap();
        let bearer = format!("Bearer {}", made["token"].as_str().unwrap());
        let (status, _, body) = send(&app, "GET", "/api/v1/tokens", &[FETCH, ("cookie", admin.as_str())], "", LAN).await;
        assert_eq!(status, 200);
        assert!(!body.contains(made["token"].as_str().unwrap()));
        assert!(body.contains("\"ci\""));

        // The script: no page header, no cookie.
        let token = [("authorization", bearer.as_str())];
        let (status, _, body) = send(&app, "POST", &format!("/api/v1/plans/{}/run", plans[0]), &token, "", LAN).await;
        assert_eq!(status, 202, "{body}");
        let op = serde_json::from_str::<Value>(&body).unwrap()["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, "GET", &format!("/api/v1/operations/{op}"), &token, "", LAN)
                .await
                .0,
            200
        );
        let (status, _, body) = send(&app, "POST", &format!("/api/v1/plans/{}/run", plans[1]), &token, "", LAN).await;
        assert_eq!((status, body.contains("token_out_of_scope")), (403, true));
        assert_eq!(send(&app, "GET", "/api/v1/status", &token, "", LAN).await.0, 403);
        let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &[token[0], json_type], "{}", LAN).await;
        assert_eq!((status, body.contains("reauth_impossible")), (403, true));
        let (status, _, body) = send(
            &app,
            "POST",
            "/api/v1/tokens",
            &[token[0], json_type, (REAUTH_PASSWORD, "admin-pass")],
            &wanted,
            LAN,
        )
        .await;
        assert_eq!(status, 403, "{body}");
        assert_eq!(
            send(
                &app,
                "POST",
                "/api/v1/plans/x/run",
                &[("authorization", "Bearer qrt_nope_nope")],
                "",
                LAN
            )
            .await
            .0,
            401
        );

        let id = made["id"].as_str().unwrap();
        assert_eq!(
            send(&app, "DELETE", &format!("/api/v1/tokens/{id}"), &reauth, "", LAN)
                .await
                .0,
            200
        );
        assert_eq!(
            send(&app, "GET", &format!("/api/v1/operations/{op}"), &token, "", LAN)
                .await
                .0,
            401
        );
        assert_eq!(
            send(&app, "DELETE", &format!("/api/v1/tokens/{id}"), &reauth, "", LAN)
                .await
                .0,
            404
        );

        let lines = lines.lock().unwrap().clone();
        assert!(
            lines.iter().any(|l| l.starts_with(&format!(
                "AUDIT: API token \"ci\" ({id}) made: operator, plans {}, ends in 30 days by \"admin\"",
                plans[0]
            ))),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with(&format!("AUDIT: API token \"ci\" ({id}) revoked"))),
            "{lines:?}"
        );
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == crate::consts::SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(audit.iter().any(|l| l.contains("/run by \"token:ci\"")), "{audit:?}");
    }

    /// The state and nonce of a login started at the gateway: from its redirect to the provider.
    fn started(headers: &HeaderMap) -> (String, String, String) {
        let location = url::Url::parse(headers[header::LOCATION].to_str().unwrap()).unwrap();
        let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
        let cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        (query["state"].clone(), query["nonce"].clone(), cookie)
    }

    #[tokio::test]
    async fn single_sign_on() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, app, lines, _core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
        let (issuer, next, _) = crate::oidc::tests::fake_provider(crate::oidc::tests::signer("k1")).await;
        let json_type = ("content-type", "application/json");
        let login = json!({"username": "admin", "password": "admin-pass"}).to_string();
        let (_, headers, _) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
        let admin = session_of(&headers);
        let reauth = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
        let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH], "", LAN).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["sso"]["enabled"], false);
        let (status, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
        assert_eq!(
            (status, headers[header::LOCATION].to_str().unwrap()),
            (302, "/login?sso_error=sso_off")
        );

        // Set it up: passwords stay on until someone logs in through the provider.
        let mut settings = serde_json::to_value(crate::oidc::tests::settings(&issuer)).unwrap();
        settings["redirect_url"] = json!(format!("https://nas.local{}", oidc::CALLBACK_PATH));
        settings["local_login"] = json!(false);
        let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &reauth, &settings.to_string(), LAN).await;
        assert_eq!((status, body.contains("sso_untested")), (409, true));
        settings["local_login"] = json!(true);
        let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &reauth, &settings.to_string(), LAN).await;
        assert_eq!(status, 200, "{body}");
        let saved: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (
                saved["settings"]["client_secret"].clone(),
                saved["settings"]["secret_set"].clone()
            ),
            (Value::Null, json!(true))
        );
        let as_admin = [FETCH, json_type, ("cookie", admin.as_str())];
        let (_, _, body) = send(
            &app,
            "POST",
            "/api/v1/oidc/test",
            &as_admin,
            &json!({"issuer": issuer}).to_string(),
            LAN,
        )
        .await;
        assert!(body.contains(r#""ok":true"#), "{body}");
        let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH], "", LAN).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["sso"]["name"], "Keycloak");

        // A login: to the provider and back, with this browser's state only.
        let (status, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
        assert_eq!(status, 302);
        let (state, nonce, bound) = started(&headers);
        assert!(bound.starts_with("qr_oidc="));
        let back = format!("{}?code=the-code&state={state}", oidc::CALLBACK_PATH);
        let (status, headers, _) = send(&app, "GET", &back, &[], "", LAN).await;
        assert_eq!(
            (status, headers[header::LOCATION].to_str().unwrap()),
            (302, "/login?sso_error=sso_expired")
        );
        let mut claims = json!({"iss": issuer, "aud": "quickrest", "sub": "u-1", "exp": totp::now() + 300, "iat": totp::now(),
            "nonce": nonce, "preferred_username": "anna", "email": "anna@example.com", "email_verified": true, "groups": ["qr-ops"], "auth_time": totp::now()});
        *lock(&next) = claims.clone();
        let (status, headers, body) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(status, 200);
        assert!(body.contains("http-equiv=\"refresh\""));
        let anna = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
            .find(|c| c.starts_with("qr_session="))
            .unwrap();
        let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
        let me: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (me["kind"].clone(), me["roles"].clone()),
            (json!("sso"), json!(["operator", "restorer"]))
        );
        let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
        assert_eq!(status, 403);
        // The same code again: the state was used.
        let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_expired");

        // Cancelled at the provider, and someone no rule names.
        let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
        let (state, _, bound) = started(&headers);
        let cancelled = format!("{}?error=access_denied&state={state}", oidc::CALLBACK_PATH);
        let (_, headers, _) = send(&app, "GET", &cancelled, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_cancelled");
        let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
        let (state, nonce, bound) = started(&headers);
        claims["nonce"] = json!(nonce);
        claims["groups"] = json!(["guests"]);
        claims["email"] = json!("eve@example.com");
        *lock(&next) = claims.clone();
        let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
        let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(headers[header::LOCATION].to_str().unwrap(), "/login?sso_error=sso_no_role");

        // An admin of the provider: a protected operation needs a sign-in again there.
        let (_, headers, _) = send(&app, "GET", oidc::START_PATH, &[], "", LAN).await;
        let (state, nonce, bound) = started(&headers);
        claims["nonce"] = json!(nonce);
        claims["groups"] = json!(["qr-admins"]);
        claims["sub"] = json!("u-2");
        *lock(&next) = claims.clone();
        let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
        let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        let boss = session_of(&headers);
        let boss = if boss.starts_with("qr_oidc=") {
            headers
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
                .find(|c| c.starts_with("qr_session="))
                .unwrap()
        } else {
            boss
        };
        settings["local_login"] = json!(false);
        let as_boss = [FETCH, json_type, ("cookie", boss.as_str()), (REAUTH_SSO, "1")];
        let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
        assert_eq!((status, body.contains("reauth_sso")), (403, true));
        let again = format!("{}?reauth=1", oidc::START_PATH);
        let (_, headers, _) = send(&app, "GET", &again, &[("cookie", boss.as_str())], "", LAN).await;
        assert!(headers[header::LOCATION].to_str().unwrap().contains("prompt=login"));
        let (state, nonce, bound) = started(&headers);
        // Signed in again as another person: refused.
        claims["nonce"] = json!(nonce);
        claims["sub"] = json!("u-3");
        *lock(&next) = claims.clone();
        let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
        let (_, headers, _) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(
            headers[header::LOCATION].to_str().unwrap(),
            "/login?sso_error=sso_other_person"
        );
        let (_, headers, _) = send(&app, "GET", &again, &[("cookie", boss.as_str())], "", LAN).await;
        let (state, nonce, bound) = started(&headers);
        claims["nonce"] = json!(nonce);
        claims["sub"] = json!("u-2");
        claims["auth_time"] = json!(totp::now());
        *lock(&next) = claims.clone();
        let back = format!("{}?code=c&state={state}", oidc::CALLBACK_PATH);
        let (status, _, body) = send(&app, "GET", &back, &[("cookie", bound.as_str())], "", LAN).await;
        assert_eq!(status, 200);
        assert!(body.contains("sso-done.js"));
        let (status, _, body) = send(&app, "PUT", "/api/v1/oidc", &as_boss, &settings.to_string(), LAN).await;
        assert_eq!(status, 200, "{body}");

        // Passwords are off: the main account's session ended, and its password no longer logs in.
        assert!(!gateway.local_login());
        let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &as_admin, "", LAN).await;
        assert_eq!(status, 401);
        let (status, _, body) = send(&app, "POST", "/api/v1/login", &[FETCH, json_type], &login, LAN).await;
        assert_eq!((status, body.contains("local_login_off")), (403, true));
        let (status, _, _) = send(
            &app,
            "GET",
            "/api/v1/status",
            &[("authorization", "Basic YWRtaW46YWRtaW4tcGFzcw==")],
            "",
            LAN,
        )
        .await;
        assert_eq!(status, 401);

        // Off again: the provider's sessions end.
        let (status, _, _) = send(&app, "DELETE", "/api/v1/oidc", &as_boss, "", LAN).await;
        assert_eq!(status, 200);
        assert!(gateway.local_login());
        let (status, _, _) = send(&app, "GET", "/api/v1/oidc", &[FETCH, ("cookie", boss.as_str())], "", LAN).await;
        assert_eq!(status, 401);
        let log = lines.lock().unwrap().join("\n");
        for line in [
            "AUDIT: Login (single sign-on, operator, restorer) by \"sso:anna\"",
            "AUDIT: Signed in again at the provider by \"sso:anna\"",
            "Single sign-on refused: \"anna\" has no role",
            "AUDIT: Single sign-on set:",
            "AUDIT: Single sign-on removed",
            "signed in again as \"sso:anna\", another person",
        ] {
            assert!(log.contains(line), "{line} not in {log}");
        }
    }

    /// Who can approve is who can log in: with the provider alone, nobody with a password;
    /// of the provider's people, one for a rule of a person, two for a rule of a group.
    #[tokio::test]
    async fn admins_are_those_who_can_log_in() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, _app, _lines, _core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
        let sso = |local: bool, rules: Value| -> oidc::Settings {
            serde_json::from_value(json!({
                "name": "IdP", "issuer": "https://idp.test", "client_id": "quickrest",
                "redirect_url": "https://quickrest.test/api/v1/oidc/callback", "scopes": "openid",
                "username_claim": "preferred_username", "groups_claim": "groups",
                "rules": rules, "local_login": local,
            }))
            .unwrap()
        };
        let group = json!([{"group": "backup-admins", "roles": ["admin"]}]);
        let person = json!([{"user": "anna", "roles": ["admin"]}, {"group": "staff", "roles": ["viewer"]}]);
        let people = json!([{"user": "anna", "roles": ["admin"]}, {"email": "bo@idp.test", "roles": ["admin"]}]);
        // Passwords log in: the main account, and the provider's.
        assert_eq!(admins(&gateway, None, None), 1);
        assert_eq!(admins(&gateway, None, Some(&sso(true, person.clone()))), 2);
        assert_eq!(admins(&gateway, None, Some(&sso(true, group.clone()))), 3);
        // The provider alone: the main account cannot come in, so it cannot approve.
        assert_eq!(admins(&gateway, None, Some(&sso(false, person))), 1);
        assert_eq!(admins(&gateway, None, Some(&sso(false, people))), 2);
        assert_eq!(admins(&gateway, None, Some(&sso(false, group))), 2);
        assert_eq!(admins(&gateway, None, Some(&sso(false, json!([])))), 0);
        assert_eq!(admins_now(&gateway), 1);
    }

    #[tokio::test]
    async fn four_eyes() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, app, lines, core) = setup(dir.path(), &[("WEBUI_PASSWORD", "admin-pass")]).await;
        let json_type = ("content-type", "application/json");
        let login = |user: &str, pass: &str| json!({"username": user, "password": pass}).to_string();
        let (_, headers, _) = send(
            &app,
            "POST",
            "/api/v1/login",
            &[FETCH, json_type],
            &login("admin", "admin-pass"),
            LAN,
        )
        .await;
        let admin = session_of(&headers);
        let as_admin = [FETCH, json_type, ("cookie", admin.as_str()), (REAUTH_PASSWORD, "admin-pass")];
        let on = json!({"enabled": true}).to_string();
        let off = json!({"enabled": false}).to_string();

        // One admin cannot turn it on: nobody could approve.
        let (status, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &on, LAN).await;
        assert_eq!((status, body.contains("four_eyes_one_admin")), (409, true));
        let anna = json!({"name": "anna", "password": "anna-pass", "roles": ["admin"]}).to_string();
        assert_eq!(send(&app, "POST", "/api/v1/users", &as_admin, &anna, LAN).await.0, 200);
        let (status, _, _) = send(
            &app,
            "PUT",
            "/api/v1/approvals/settings",
            &[FETCH, json_type, ("cookie", admin.as_str())],
            &on,
            LAN,
        )
        .await;
        assert_eq!(status, 403, "with the password again");
        assert_eq!(
            send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &on, LAN).await.0,
            200
        );
        let (_, headers, _) = send(
            &app,
            "POST",
            "/api/v1/login",
            &[FETCH, json_type],
            &login("anna", "anna-pass"),
            LAN,
        )
        .await;
        let anna = session_of(&headers);
        let as_anna = [FETCH, json_type, ("cookie", anna.as_str()), (REAUTH_PASSWORD, "anna-pass")];
        let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
        let me: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (me["four_eyes"].clone(), me["approvals_waiting"].clone()),
            (json!(true), json!(0))
        );

        // A token waits for anna's approval; the same request again is the same request.
        let token = json!({"name": "ci", "roles": ["operator"], "days": 30}).to_string();
        let asked = [
            FETCH,
            json_type,
            ("cookie", admin.as_str()),
            (REAUTH_PASSWORD, "admin-pass"),
            (APPROVAL_REASON, "the%20nightly%20job"),
        ];
        let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &asked, &token, LAN).await;
        assert_eq!((status, body.contains("approval_pending")), (403, true), "{body}");
        let first: Value = serde_json::from_str(&body).unwrap();
        let id = first["approval"]["id"].as_str().unwrap().to_string();
        assert_eq!(first["approval"]["reason"], "the nightly job");
        let (_, _, body) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"], id.as_str());
        let (_, _, body) = send(&app, "GET", "/api/v1/auth", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["approvals_waiting"], 1);
        let (_, _, body) = send(&app, "GET", "/api/v1/approvals", &[FETCH, ("cookie", anna.as_str())], "", LAN).await;
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (listed["approvals"][0]["mine"].clone(), listed["admins"].clone()),
            (json!(false), json!(2))
        );
        let approve = format!("/api/v1/approvals/{id}/approve");
        let (status, _, body) = send(&app, "POST", &approve, &as_admin, "", LAN).await;
        assert_eq!((status, body.contains("approval_own")), (409, true));
        let (status, _, _) = send(
            &app,
            "POST",
            &approve,
            &[FETCH, json_type, ("cookie", anna.as_str())],
            "",
            LAN,
        )
        .await;
        assert_eq!(status, 403, "approving needs the approver's password");
        let (status, _, body) = send(&app, "POST", &approve, &as_anna, r#"{"note": "fine"}"#, LAN).await;
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
        assert_eq!(status, 200, "{body}");
        let (status, _, _) = send(&app, "POST", "/api/v1/tokens", &as_admin, &token, LAN).await;
        assert_eq!(status, 403, "an approval is used once");

        // Through the core: the approver is in the core's audit line.
        let (status, _, body) = send(&app, "POST", "/api/v1/key/reveal", &as_admin, "{}", LAN).await;
        assert_eq!(status, 403);
        let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
                .await
                .0,
            200
        );
        let (status, _, _) = send(&app, "POST", "/api/v1/key/reveal", &as_admin, "{}", LAN).await;
        assert_ne!(status, 403);
        for path in [APPROVAL_NOTICE_PATH, "/api/v1/approvals/notice/x"] {
            let (status, _, _) = send(&app, "POST", path, &as_admin, "{}", LAN).await;
            assert!(
                matches!(status, 404 | 405),
                "the core's notice is the gateway's alone: {path} {status}"
            );
        }

        // Denied, withdrawn; the last other admin cannot be removed.
        let (_, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
        let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let (status, _, body) = send(
            &app,
            "POST",
            &format!("/api/v1/approvals/{id}/deny"),
            &[FETCH, ("cookie", anna.as_str())],
            r#"{"note": "no"}"#,
            LAN,
        )
        .await;
        assert_eq!((status, body.contains("denied")), (200, true));
        let (_, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
        let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(id, "", "denied is not approved: asked again");
        assert_eq!(
            send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
                .await
                .0,
            200
        );
        let (status, _, body) = send(&app, "DELETE", "/api/v1/users/anna", &as_admin, "", LAN).await;
        assert_eq!((status, body.contains("four_eyes_last_admin")), (409, true));
        let (_, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await;
        let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let (status, _, body) = send(
            &app,
            "POST",
            &format!("/api/v1/approvals/{id}/deny"),
            &[FETCH, ("cookie", admin.as_str())],
            "",
            LAN,
        )
        .await;
        assert_eq!((status, body.contains("cancelled")), (200, true));

        // Off, with anna's approval.
        let (_, _, body) = send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await;
        let id = serde_json::from_str::<Value>(&body).unwrap()["approval"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            send(&app, "POST", &format!("/api/v1/approvals/{id}/approve"), &as_anna, "", LAN)
                .await
                .0,
            200
        );
        assert_eq!(
            send(&app, "PUT", "/api/v1/approvals/settings", &as_admin, &off, LAN).await.0,
            200
        );
        assert!(!gateway.approvals.enabled());

        let log = lines.lock().unwrap().join("\n");
        for line in [
            "AUDIT: Four-eyes approval turned on by \"admin\"",
            "asked: POST /api/v1/tokens by \"admin\"",
            "approved: POST /api/v1/tokens, asked by \"admin\" by \"anna\"",
            "used: POST /api/v1/tokens, approved by \"anna\" by \"admin\"",
            "denied: DELETE /api/v1/users/anna, asked by \"admin\" by \"anna\"",
            "withdrawn: PUT /api/v1/approvals/settings",
            "AUDIT: Four-eyes approval turned off by \"admin\"",
        ] {
            assert!(log.contains(line), "{line} not in {log}");
        }
        let audit: Vec<String> = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == crate::consts::SOURCE_AUDIT)
            .map(|l| l.text)
            .collect();
        assert!(
            audit
                .iter()
                .any(|l| l.contains("POST /api/v1/key/reveal by \"admin\", approved by \"anna\"")),
            "{audit:?}"
        );
    }
}
