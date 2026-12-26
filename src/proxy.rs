//! The proxy to go through to the servers outside: HTTPS_PROXY, HTTP_PROXY and NO_PROXY of the
//! service's environment, as every program reads them.
//!
//! restic and rclone get the same three, and what QuickRest asks by itself (the test of a storage, the
//! notifications, the releases, single sign-on, Vault) goes the way they go: the rules are those of
//! their library (Go's httpproxy), down to the servers of this machine, which are never asked through a
//! proxy. A test that went another way than the backup would say nothing of it.
//!
//! An https address is reached through a tunnel (CONNECT): the proxy sees the name and the port of the
//! server, and the certificate is checked with the server itself. An http one is asked of the proxy,
//! which reads it all. A SOCKS proxy (socks5, socks5h) passes on both alike. The name of the server is
//! given to the proxy as it is: where the only way out is the proxy, often no DNS here knows it.
//!
//! What is not HTTP goes straight: SFTP and FTP storages have a proxy of their own among their options, and
//! email, syslog and Wake-on-LAN know of none.
//!
//! The login of a proxy (http://user:password@proxy:3128) is written nowhere: neither in the log, nor in
//! the page, nor in the words of restic and rclone (secrets, for the Redactor).

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hyper::header::{HeaderValue, PROXY_AUTHORIZATION};
use hyper::{Request, Uri};
use ipnet::{IpNet, Ipv4Net};
use percent_encoding::percent_decode_str;
use rustls_pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use url::{Host, Url};

use crate::consts::{Env, env_text};

/// The proxy of the https addresses.
const HTTPS_PROXY: &str = "HTTPS_PROXY";
/// The proxy of the http ones.
const HTTP_PROXY: &str = "HTTP_PROXY";
/// The servers that are reached without.
const NO_PROXY: &str = "NO_PROXY";
/// The page's code for a proxy that cannot be reached.
pub const UNREACHABLE: &str = "proxy_unreachable";
/// The page's code for a proxy that does not connect to the server.
pub const REFUSED: &str = "proxy_refused";
/// The page's code for a proxy that wants a login, or another one.
pub const LOGIN: &str = "proxy_login";
/// The most of a proxy's answer that is read before the tunnel.
const ANSWER_LIMIT: usize = 16 * 1024;
/// The longest reason of a proxy that is kept, in characters.
const REASON_LIMIT: usize = 100;

// ---------------------------
//   Stream
// ---------------------------
/// What a connection is, whatever it goes through.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
/// A connection to a server, or to the proxy that passes on to it.
pub type Stream = Box<dyn Io>;

// ---------------------------
//   Kind
// ---------------------------
/// How a proxy is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// http://
    Http,
    /// https://: the same, over TLS.
    Https,
    /// socks5:// and socks5h://
    Socks,
}

// ---------------------------
//   Proxy
// ---------------------------
/// A proxy. It shows itself without its login.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    /// How it is spoken to.
    kind: Kind,
    /// Its name or address, IPv6 without brackets.
    pub host: String,
    /// Its port.
    pub port: u16,
    /// Who logs in there, "" for nobody.
    user: String,
    /// The password.
    password: String,
    /// Its address as it was given, for restic and rclone.
    given: String,
}

// ---------------------------
//   Proxy Display, Debug
// ---------------------------
impl fmt::Display for Proxy {
    /// Its address without the login: http://proxy.example:3128.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = match self.kind {
            Kind::Http => "http",
            Kind::Https => "https",
            Kind::Socks => "socks5",
        };
        write!(f, "{scheme}://{}", authority(&self.host, self.port))
    }
}

impl fmt::Debug for Proxy {
    /// The same: a login never goes in the log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// ---------------------------
//   Proxy impl
// ---------------------------
impl Proxy {
    /// The proxy at an address, or at a host and port alone, which are those of an http one; None for one
    /// that cannot be used.
    fn parse(given: &str) -> Option<Self> {
        let whole = |text: &str| Url::parse(text).ok().filter(Url::has_host);
        let url = whole(given).or_else(|| whole(&format!("http://{given}")).filter(|_| !given.contains("://")))?;
        let (kind, port) = match url.scheme() {
            "http" => (Kind::Http, 80),
            "https" => (Kind::Https, 443),
            "socks5" | "socks5h" => (Kind::Socks, 1080),
            _ => return None,
        };
        let decoded = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
        let host = url.host_str()?.trim_matches(['[', ']']).to_string();
        let printable = |text: &str| crate::text::printable(text);
        let (user, password) = (decoded(url.username()), decoded(url.password().unwrap_or_default()));
        (!host.is_empty() && printable(&user) && printable(&password)).then(|| Self {
            kind,
            host,
            port: url.port().unwrap_or(port),
            user,
            password,
            given: url.to_string(),
        })
    }

    /// The value of the header that logs in, None for a proxy without a login.
    fn authorization(&self) -> Option<String> {
        let pair = format!("{}:{}", self.user, self.password);
        (!self.user.is_empty() || !self.password.is_empty()).then(|| format!("Basic {}", STANDARD.encode(pair)))
    }
}

// ---------------------------
//   authority
// ---------------------------
/// A host and a port as an address has them.
pub fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

// ---------------------------
//   Straight
// ---------------------------
/// A part of NO_PROXY: the servers it names, on one port alone when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Straight {
    /// *: every one.
    All,
    /// 10.0.0.0/8
    Network(IpNet),
    /// 10.0.0.7 or 10.0.0.7:8000
    Address(IpAddr, Option<u16>),
    /// example.com, with every name under it, or .example.com, only those.
    Name {
        /// The name, a dot before it.
        under: String,
        /// Whether it is meant itself too.
        itself: bool,
        /// The port.
        port: Option<u16>,
    },
}

// ---------------------------
//   plain
// ---------------------------
/// A network of IPv4 addresses that is written as one of IPv6 (::ffff:10.0.0.0/104), as what it is.
fn plain(network: IpNet) -> IpNet {
    let IpNet::V6(mapped) = network else { return network };
    let bits = mapped.prefix_len().checked_sub(96);
    let inner = mapped.network().to_ipv4_mapped().zip(bits);
    inner
        .and_then(|(address, bits)| Ipv4Net::new(address, bits).ok())
        .map_or(network, IpNet::V4)
}

// ---------------------------
//   Straight impl
// ---------------------------
impl Straight {
    /// One part, None for one that names nothing: it is passed over, as every program does.
    fn parse(given: &str) -> Option<Self> {
        let given = given.trim().to_lowercase();
        if given == "*" {
            return Some(Self::All);
        }
        if let Ok(network) = given.parse::<IpNet>() {
            return Some(Self::Network(plain(network)));
        }
        let (host, on) = match given.strip_prefix('[').map(|rest| rest.split_once("]:")) {
            Some(Some((host, on))) => (host, on),
            // In brackets an address is one with its port only: alone it is written without.
            Some(None) => return None,
            None if given.matches(':').count() == 1 => given.split_once(':')?,
            None => (given.as_str(), ""),
        };
        let port = (!on.is_empty()).then(|| on.parse::<u16>()).transpose().ok()?;
        if let Ok(address) = host.parse::<IpAddr>() {
            return Some(Self::Address(address.to_canonical(), port));
        }
        let host = host.strip_prefix('*').filter(|rest| rest.starts_with('.')).unwrap_or(host);
        let (itself, name) = host.strip_prefix('.').map_or((true, host), |rest| (false, rest));
        // As a name is asked for: without the letters that are not ASCII.
        let Ok(Host::Domain(name)) = Host::parse(name) else {
            return None;
        };
        Some(Self::Name {
            under: format!(".{name}"),
            itself,
            port,
        })
    }

    /// Whether it names a server: host in small letters, address when host is one.
    fn names(&self, host: &str, address: Option<IpAddr>, on: u16) -> bool {
        match self {
            Self::All => true,
            Self::Network(network) => address.is_some_and(|address| network.contains(&address)),
            Self::Address(named, port) => address == Some(*named) && port.is_none_or(|port| port == on),
            Self::Name { under, itself, port } => {
                address.is_none()
                    && port.is_none_or(|port| port == on)
                    && (host.ends_with(under.as_str()) || *itself && host == &under[1..])
            }
        }
    }
}

// ---------------------------
//   Proxies
// ---------------------------
/// The proxies of an environment, and who is reached without.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proxies {
    /// That of the https addresses.
    https: Option<Proxy>,
    /// That of the http ones.
    http: Option<Proxy>,
    /// The servers that are reached without.
    straight: Vec<Straight>,
    /// NO_PROXY as it was given.
    given: String,
}

/// Those of the service, once it has started.
static SERVICE: OnceLock<Arc<Proxies>> = OnceLock::new();

#[cfg(test)]
tokio::task_local! {
    /// Those of a test, in place of the service's.
    static TESTED: Arc<Proxies>;
}

// ---------------------------
//   settle
// ---------------------------
/// Read the proxies of the environment, for everything that this process asks from now on. Err: what is
/// wrong in them. A proxy that cannot be used stops the start: going straight in its place is what whoever
/// set it does not want.
pub fn settle(env: &Env) -> Result<(), String> {
    let read = Arc::new(Proxies::from_env(env)?);
    let _ = SERVICE.set(read);
    Ok(())
}

// ---------------------------
//   now
// ---------------------------
/// The proxies in force: none before settle.
pub fn now() -> Arc<Proxies> {
    #[cfg(test)]
    if let Ok(tested) = TESTED.try_with(Arc::clone) {
        return tested;
    }
    SERVICE.get().cloned().unwrap_or_default()
}

// ---------------------------
//   Proxies impl
// ---------------------------
impl Proxies {
    /// Those of an environment. The names in capitals are read first, then those in small letters.
    pub fn from_env(env: &Env) -> Result<Self, String> {
        let given = |name: &str| match env_text(env, name) {
            "" => env_text(env, &name.to_lowercase()).to_string(),
            text => text.to_string(),
        };
        let proxy = |name: &str| {
            match given(name).as_str() {
            "" => Ok(None),
            // Not the value: a password may be in it.
            text => Proxy::parse(text).map(Some).ok_or_else(|| {
                format!(
                    "{name} is not the address of a proxy: write it as http://proxy.example:3128 (https, socks5 and socks5h are \
                     taken too)"
                )
            }),
        }
        };
        let straight = given(NO_PROXY);
        Ok(Self {
            https: proxy(HTTPS_PROXY)?,
            http: proxy(HTTP_PROXY)?,
            straight: straight.split(',').filter_map(Straight::parse).collect(),
            given: straight,
        })
    }

    /// The proxy to go through to a server (IPv6 with or without brackets), None to go straight.
    pub fn of(&self, https: bool, host: &str, port: u16) -> Option<&Proxy> {
        let proxy = if https { &self.https } else { &self.http }.as_ref()?;
        let host = host.trim_matches(['[', ']']).to_lowercase();
        let address = host.parse::<IpAddr>().ok().map(|address| address.to_canonical());
        // This machine, always.
        let here = host == "localhost" || address.is_some_and(|address| address.is_loopback());
        let straight = here || self.straight.iter().any(|part| part.names(&host, address, port));
        (!straight).then_some(proxy)
    }

    /// The variables that say the same to another program: those that are set, by their names.
    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let address = |proxy: &Option<Proxy>| proxy.as_ref().map_or_else(String::new, |proxy| proxy.given.clone());
        let all = [
            (HTTPS_PROXY, address(&self.https)),
            (HTTP_PROXY, address(&self.http)),
            (NO_PROXY, self.given.clone()),
        ];
        // Without a proxy there is nobody to go around.
        let any = self.https.is_some() || self.http.is_some();
        all.into_iter().filter(|(_, value)| any && !value.is_empty()).collect()
    }

    /// The same for a program that asks https addresses alone.
    pub fn of_https(&self) -> impl Iterator<Item = (String, String)> {
        let https = Self {
            http: None,
            ..self.clone()
        };
        https.environment().into_iter().map(|(name, value)| (name.to_string(), value))
    }

    /// The passwords in them, as a program may write them.
    pub fn secrets(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        for proxy in [&self.https, &self.http].into_iter().flatten() {
            let written = Url::parse(&proxy.given).ok();
            let written = written.and_then(|url| url.password().map(str::to_string));
            secrets.extend(
                [Some(proxy.password.clone()), written, proxy.authorization()]
                    .into_iter()
                    .flatten(),
            );
        }
        secrets.retain(|secret| !secret.is_empty());
        secrets
    }

    /// What the log says of them at the start, None when there is none.
    pub fn words(&self) -> Option<String> {
        let ways = match (&self.https, &self.http) {
            (None, None) => return None,
            (Some(https), Some(http)) if https == http => format!("through {https}"),
            (Some(https), Some(http)) => format!("by https through {https}, by http through {http}"),
            (Some(https), None) => format!("by https through {https}"),
            (None, Some(http)) => format!("by http through {http}"),
        };
        let but = if self.given.is_empty() {
            String::new()
        } else {
            format!("; straight: {}", self.given)
        };
        Some(format!("Servers are reached {ways}{but}"))
    }

    /// The address of the one of https, or of the other: for a failure that does not say which.
    pub fn address(&self) -> String {
        let proxy = self.https.as_ref().or(self.http.as_ref());
        proxy.map_or_else(String::new, |proxy| authority(&proxy.host, proxy.port))
    }

    /// What the page and the terminal show of them, without the logins; null when there is none.
    pub fn told(&self) -> Value {
        if self.https.is_none() && self.http.is_none() {
            return Value::Null;
        }
        let shown = |proxy: &Option<Proxy>| proxy.as_ref().map(ToString::to_string);
        json!({"https": shown(&self.https), "http": shown(&self.http), "straight": self.given})
    }
}

// ---------------------------
//   Failure
// ---------------------------
/// Why a proxy does not lead to a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The page's code.
    pub code: &'static str,
    /// The reason, for the log.
    pub text: String,
}

// ---------------------------
//   Failure impl
// ---------------------------
impl Failure {
    /// The proxy cannot be reached.
    fn unreachable(proxy: &Proxy, why: impl fmt::Display) -> Self {
        Self {
            code: UNREACHABLE,
            text: format!("the proxy {proxy} cannot be reached: {why}"),
        }
    }

    /// The proxy does not connect to the server.
    fn refused(proxy: &Proxy, server: &str, why: &str) -> Self {
        let why: String = why.chars().filter(|c| !c.is_control()).take(REASON_LIMIT).collect();
        Self {
            code: REFUSED,
            text: format!("the proxy {proxy} does not connect to {server}: {why}"),
        }
    }

    /// The connection to the proxy ended before it said anything of the server.
    fn lost(proxy: &Proxy, server: &str, err: &std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::UnexpectedEof => Self::refused(proxy, server, "it closed the connection"),
            _ => Self::refused(proxy, server, &err.to_string()),
        }
    }

    /// The proxy wants a login, or another one.
    fn login(proxy: &Proxy) -> Self {
        Self {
            code: LOGIN,
            text: format!("the proxy {proxy} refuses the login, or asks for one"),
        }
    }
}

// ---------------------------
//   Opened
// ---------------------------
/// A connection on which a server can be spoken to.
pub struct Opened {
    /// The connection.
    pub stream: Stream,
    /// Who is at its other end.
    pub to: To,
}

// ---------------------------
//   Opened impl
// ---------------------------
impl Opened {
    /// A connection to the server itself.
    pub fn straight(stream: TcpStream) -> Self {
        Self {
            stream: Box::new(stream),
            to: To(None),
        }
    }
}

// ---------------------------
//   To
// ---------------------------
/// Who reads what is sent on a connection: the server, also at the end of a tunnel, or the http proxy that
/// asks an http server in our place.
#[derive(Debug, Clone)]
pub struct To(Option<Proxy>);

// ---------------------------
//   To impl
// ---------------------------
impl To {
    /// Whether it is a proxy, which may answer in the server's place.
    pub fn is_proxy(&self) -> bool {
        self.0.is_some()
    }

    /// Write a request for who reads it: a proxy is asked for the whole address, with its login, a server for
    /// the path. authority is the host of the address, with its port when one is written.
    pub fn aim<B>(&self, request: &mut Request<B>, authority: &str) {
        let Some(proxy) = &self.0 else { return };
        let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
        if let Ok(whole) = format!("http://{authority}{path}").parse::<Uri>() {
            *request.uri_mut() = whole;
        }
        if let Some(login) = proxy.authorization().and_then(|login| HeaderValue::from_str(&login).ok()) {
            request.headers_mut().insert(PROXY_AUTHORIZATION, login);
        }
    }
}

// ---------------------------
//   through
// ---------------------------
/// A connection to a server through a proxy, made over connection, the one to the proxy itself. It has no limit
/// of its own: the caller sets one.
pub async fn through(proxy: &Proxy, connection: TcpStream, https: bool, host: &str, port: u16) -> Result<Opened, Failure> {
    let server = authority(host.trim_matches(['[', ']']), port);
    let mut stream: Stream = Box::new(connection);
    if proxy.kind == Kind::Https {
        let name = ServerName::try_from(proxy.host.clone()).map_err(|err| Failure::unreachable(proxy, err))?;
        let tls = crate::notify::tls_over(stream, name).await;
        stream = Box::new(tls.map_err(|err| Failure::unreachable(proxy, err))?);
    }
    match proxy.kind {
        Kind::Socks => socks(proxy, &mut stream, host.trim_matches(['[', ']']), port, &server).await?,
        Kind::Http | Kind::Https if https => tunnel(proxy, &mut stream, &server).await?,
        Kind::Http | Kind::Https => {
            let to = To(Some(proxy.clone()));
            return Ok(Opened { stream, to });
        }
    }
    Ok(Opened { stream, to: To(None) })
}

// ---------------------------
//   tunnel
// ---------------------------
/// Ask an http proxy for a tunnel to a server (CONNECT).
async fn tunnel(proxy: &Proxy, stream: &mut Stream, server: &str) -> Result<(), Failure> {
    let login = proxy
        .authorization()
        .map_or_else(String::new, |login| format!("Proxy-Authorization: {login}\r\n"));
    let request = format!("CONNECT {server} HTTP/1.1\r\nHost: {server}\r\nUser-Agent: quickrest\r\n{login}\r\n");
    let lost = |err: std::io::Error| Failure::lost(proxy, server, &err);
    stream.write_all(request.as_bytes()).await.map_err(lost)?;
    stream.flush().await.map_err(lost)?;
    // One byte at a time: what comes after the answer is the server's.
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() == ANSWER_LIMIT {
            return Err(Failure::refused(proxy, server, "its answer is too long"));
        }
        answer.push(stream.read_u8().await.map_err(lost)?);
    }
    let head = String::from_utf8_lossy(&answer);
    let status = head.lines().next().unwrap_or_default();
    let said = status.strip_prefix("HTTP/1.").and_then(|rest| rest.split_once(' '));
    match said.map(|(_, said)| (said.get(..3).unwrap_or_default().parse::<u16>().unwrap_or(0), said)) {
        Some((200..=299, _)) => Ok(()),
        Some((407, _)) => Err(Failure::login(proxy)),
        Some((_, said)) => Err(Failure::refused(proxy, server, said)),
        None => Err(Failure::refused(proxy, server, "what answers there is no HTTP proxy")),
    }
}

// ---------------------------
//   socks
// ---------------------------
/// Ask a SOCKS proxy to connect to a server (RFC 1928), with its login if it has one (RFC 1929).
async fn socks(proxy: &Proxy, stream: &mut Stream, host: &str, port: u16, server: &str) -> Result<(), Failure> {
    /// The words of the standard for what a proxy answers.
    const ANSWERS: [&str; 9] = [
        "connected",
        "it failed",
        "its rules do not allow it",
        "the network is unreachable",
        "the host is unreachable",
        "the server refused the connection",
        "it took too long",
        "it cannot connect to servers",
        "it does not take such an address",
    ];
    let lost = |err: std::io::Error| Failure::lost(proxy, server, &err);
    let refused = |why: &str| Failure::refused(proxy, server, why);
    let has_login = !proxy.user.is_empty() || !proxy.password.is_empty();
    // Without a login; with one, that way too.
    let hello: &[u8] = if has_login { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    stream.write_all(hello).await.map_err(lost)?;
    let mut chosen = [0u8; 2];
    stream.read_exact(&mut chosen).await.map_err(lost)?;
    match chosen {
        [5, 0] => {}
        [5, 2] if has_login => {
            let mut login = vec![1u8];
            for text in [&proxy.user, &proxy.password] {
                login.push(u8::try_from(text.len()).map_err(|_| Failure::login(proxy))?);
                login.extend_from_slice(text.as_bytes());
            }
            stream.write_all(&login).await.map_err(lost)?;
            let mut taken = [0u8; 2];
            stream.read_exact(&mut taken).await.map_err(lost)?;
            if taken[1] != 0 {
                return Err(Failure::login(proxy));
            }
        }
        [5, _] => return Err(Failure::login(proxy)),
        _ => return Err(refused("what answers there is no SOCKS proxy")),
    }
    let mut request = vec![5u8, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            request.push(1);
            request.extend_from_slice(&address.octets());
        }
        Ok(IpAddr::V6(address)) => {
            request.push(4);
            request.extend_from_slice(&address.octets());
        }
        Err(_) => {
            request.push(3);
            request.push(u8::try_from(host.len()).map_err(|_| refused("its name is too long"))?);
            request.extend_from_slice(host.as_bytes());
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await.map_err(lost)?;
    let mut answer = [0u8; 4];
    stream.read_exact(&mut answer).await.map_err(lost)?;
    if answer[0] != 5 || answer[1] != 0 {
        return Err(refused(ANSWERS.get(usize::from(answer[1])).copied().unwrap_or("it failed")));
    }
    // The address it connected from, which says nothing here.
    let length = match answer[3] {
        1 => 4,
        4 => 16,
        3 => usize::from(stream.read_u8().await.map_err(lost)?),
        _ => return Err(refused("its answer cannot be read")),
    };
    let mut rest = vec![0u8; length + 2];
    stream.read_exact(&mut rest).await.map_err(lost)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    /// An environment of strings.
    fn env_of(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    /// Run work with these proxies in force, for it alone.
    pub(crate) fn within<F: Future>(proxies: &[(&str, &str)], work: F) -> impl Future<Output = F::Output> + use<F> {
        let proxies = Proxies::from_env(&env_of(proxies)).unwrap();
        TESTED.scope(Arc::new(proxies), work)
    }

    /// What a proxy of the tests was asked: its first line, or a SOCKS request in words, and the login.
    pub(crate) type Asked = Arc<Mutex<Vec<String>>>;

    /// A proxy on this machine, http or SOCKS as whoever comes speaks to it: it says answer, "200 OK" to connect,
    /// and whatever server it is asked for, it leads to the port to of this machine. It has no TLS, and says so
    /// in clear, as a real one. Its port.
    pub(crate) async fn proxy_to(to: u16, answer: &'static str) -> (u16, Asked) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Asked::default();
        let kept = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = Arc::clone(&kept);
                tokio::spawn(async move {
                    let first = stream.read_u8().await.unwrap_or(0);
                    match first {
                        5 => socks_side(&mut stream, to, answer, &kept).await,
                        // The first byte of a TLS handshake.
                        0x16 => drop(stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await),
                        _ => http_side(&mut stream, first, to, answer, &kept).await,
                    }
                });
            }
        });
        (port, asked)
    }

    /// proxy_to, for who speaks HTTP to it.
    async fn http_side(stream: &mut TcpStream, first: u8, to: u16, answer: &str, asked: &Asked) {
        let mut head = vec![first];
        while !head.ends_with(b"\r\n\r\n") {
            let Ok(byte) = stream.read_u8().await else { return };
            head.push(byte);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let login = text
            .lines()
            .find(|line| line.to_lowercase().starts_with("proxy-authorization:"));
        let line = text.lines().next().unwrap().to_string();
        asked
            .lock()
            .unwrap()
            .push(login.map_or(line.clone(), |login| format!("{line} | {login}")));
        if answer != "200 OK" {
            let _ = stream.write_all(format!("HTTP/1.1 {answer}\r\n\r\n").as_bytes()).await;
            return;
        }
        let mut server = TcpStream::connect(("127.0.0.1", to)).await.unwrap();
        if line.starts_with("CONNECT ") {
            let _ = stream
                .write_all(b"HTTP/1.1 200 Connection established\r\nVia: test\r\n\r\n")
                .await;
        } else {
            // As a proxy does: the server is asked for the path.
            let rest = text.replacen("http://", "", 1);
            let (method, rest) = rest.split_once(' ').unwrap();
            let path = &rest[rest.find('/').unwrap()..];
            let _ = server.write_all(format!("{method} {path}").as_bytes()).await;
        }
        let _ = tokio::io::copy_bidirectional(stream, &mut server).await;
    }

    /// proxy_to, for who speaks SOCKS to it: with an answer that is a login, that one is asked for.
    async fn socks_side(stream: &mut TcpStream, to: u16, answer: &str, asked: &Asked) {
        let ways = usize::from(stream.read_u8().await.unwrap());
        let mut offered = vec![0u8; ways];
        stream.read_exact(&mut offered).await.unwrap();
        let mut said = String::new();
        if offered.contains(&2) {
            stream.write_all(&[5, 2]).await.unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), 1);
            for end in [":", " "] {
                let mut text = vec![0u8; usize::from(stream.read_u8().await.unwrap())];
                stream.read_exact(&mut text).await.unwrap();
                said.push_str(&String::from_utf8(text).unwrap());
                said.push_str(end);
            }
            let wrong = u8::from(answer == "login");
            stream.write_all(&[1, wrong]).await.unwrap();
        } else {
            let way = if answer == "login" { 0xff } else { 0 };
            stream.write_all(&[5, way]).await.unwrap();
        }
        let mut request = [0u8; 4];
        if stream.read_exact(&mut request).await.is_err() {
            return;
        }
        let length = match request[3] {
            1 => 4,
            4 => 16,
            _ => usize::from(stream.read_u8().await.unwrap()),
        };
        let mut host = vec![0u8; length];
        stream.read_exact(&mut host).await.unwrap();
        let port = stream.read_u16().await.unwrap();
        let host = match request[3] {
            1 => IpAddr::from(<[u8; 4]>::try_from(host).unwrap()).to_string(),
            4 => IpAddr::from(<[u8; 16]>::try_from(host).unwrap()).to_string(),
            _ => String::from_utf8(host).unwrap(),
        };
        asked.lock().unwrap().push(format!("{said}{host} {port}"));
        if let Ok(code) = answer.parse::<u8>() {
            let _ = stream.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return;
        }
        let mut server = TcpStream::connect(("127.0.0.1", to)).await.unwrap();
        // It says where it connected from by a name.
        stream.write_all(&[5, 0, 0, 3, 2, b'm', b'e', 0, 9]).await.unwrap();
        let _ = tokio::io::copy_bidirectional(stream, &mut server).await;
    }

    /// A server on this machine that says "hello" to who connects, then all that it is sent. Its port.
    async fn echo() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = stream.write_all(b"hello").await;
                    let (mut read, mut write) = stream.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        port
    }

    /// The TLS side of a server of this name, with a certificate that it signed itself: that one, too.
    fn tls_server(name: &str) -> (tokio_rustls::TlsAcceptor, String) {
        let (cert, key) = crate::certs::tests::self_signed(name);
        let pem = crate::certs::to_pem(std::slice::from_ref(&cert));
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        (tokio_rustls::TlsAcceptor::from(Arc::new(config)), pem)
    }

    /// An https server of this name behind a proxy, which gives answer (a JSON document) to each request: the
    /// address of the proxy, the server's certificate, and what the proxy was asked.
    pub(crate) async fn https_behind(name: &str, answer: Value) -> (String, String, Asked) {
        let (acceptor, pem) = tls_server(name);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (proxy, asked) = proxy_to(listener.local_addr().unwrap().port(), "200 OK").await;
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    continue;
                };
                let mut request = vec![0u8; 4096];
                let _ = tls.read(&mut request).await;
                let body = answer.to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = tls.write_all(format!("{head}{body}").as_bytes()).await;
                let _ = tls.shutdown().await;
            }
        });
        (format!("http://127.0.0.1:{proxy}"), pem, asked)
    }

    /// A connection to a server through the proxy at an address, made on this machine.
    async fn open(address: &str, https: bool, host: &str, port: u16) -> Result<Opened, Failure> {
        let proxy = Proxy::parse(address).unwrap();
        let connection = TcpStream::connect((proxy.host.as_str(), proxy.port)).await.unwrap();
        through(&proxy, connection, https, host, port).await
    }

    /// Whether a connection leads to echo.
    async fn leads(mut opened: Opened) -> bool {
        opened.stream.write_all(b" you").await.unwrap();
        let mut said = [0u8; 9];
        opened.stream.read_exact(&mut said).await.unwrap();
        &said == b"hello you"
    }

    /// The address of a proxy: as a whole one, or as a host and a port; its login shows nowhere.
    #[test]
    fn addresses_of_proxies() {
        for (given, shown, login) in [
            ("http://proxy.example:3128", "http://proxy.example:3128", None),
            ("proxy.example:3128", "http://proxy.example:3128", None),
            ("proxy.example", "http://proxy.example:80", None),
            ("10.0.0.7:8080", "http://10.0.0.7:8080", None),
            ("[2001:db8::7]:8080", "http://[2001:db8::7]:8080", None),
            ("https://proxy.example/", "https://proxy.example:443", None),
            ("socks5://proxy.example", "socks5://proxy.example:1080", None),
            ("socks5h://[::1]:9050", "socks5://[::1]:9050", None),
            (
                "http://me:p%40ss@proxy.example:3128",
                "http://proxy.example:3128",
                Some("me:p@ss"),
            ),
            ("me:pass@proxy.example:3128", "http://proxy.example:3128", Some("me:pass")),
            ("http://me@proxy.example", "http://proxy.example:80", Some("me:")),
        ] {
            let proxy = Proxy::parse(given).unwrap_or_else(|| panic!("{given}"));
            assert_eq!((format!("{proxy}"), format!("{proxy:?}")), (shown.into(), shown.into()));
            let header = login.map(|login| format!("Basic {}", STANDARD.encode(login)));
            assert_eq!(proxy.authorization(), header, "{given}");
        }
        for wrong in [
            "ftp://proxy.example",
            "http://",
            "http://proxy.example:99999",
            "://",
            "a b",
            "file:///etc/passwd",
            "http://me:a%0Ab@proxy.example",
        ] {
            assert!(Proxy::parse(wrong).is_none(), "{wrong}");
        }
    }

    /// Which servers a proxy is asked for: the rules are those of restic's and rclone's library.
    #[test]
    fn who_is_reached_without() {
        let through = |straight: &str, https: bool, host: &str, port: u16| {
            let env = [
                ("HTTPS_PROXY", "http://s:1"),
                ("HTTP_PROXY", "http://h:1"),
                ("NO_PROXY", straight),
            ];
            let proxies = Proxies::from_env(&env_of(&env)).unwrap();
            proxies.of(https, host, port).map(|proxy| proxy.host.clone())
        };
        assert_eq!(through("", true, "example.com", 443).as_deref(), Some("s"));
        assert_eq!(through("", false, "example.com", 80).as_deref(), Some("h"));
        // This machine, whatever the list says.
        for host in [
            "localhost",
            "LocalHost",
            "127.0.0.1",
            "127.8.9.1",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
        ] {
            assert_eq!(through("", true, host, 443), None, "{host}");
        }
        assert!(through("", true, "localhost.example", 443).is_some());
        let list = "nas.lan, .only.example ,*.star.example,10.0.0.0/8,192.168.1.7,2001:db8::7,port.example:8000,\
                    172.16.0.1:9,[2001:db8::8]:9,2001:db8:1::/48,bücher.example,, :80,http://x,UPPER.example,\
                    [2001:db8::6],::ffff:198.51.100.0/120,any.example:,word.example:http";
        for (host, port, straight) in [
            ("nas.lan", 443, true),
            ("a.nas.lan", 443, true),
            ("NAS.lan", 443, true),
            ("othernas.lan", 443, false),
            ("only.example", 443, false),
            ("a.only.example", 443, true),
            ("star.example", 443, false),
            ("a.b.star.example", 443, true),
            ("10.1.2.3", 443, true),
            ("11.1.2.3", 443, false),
            ("::ffff:10.1.2.3", 443, true),
            ("192.168.1.7", 8000, true),
            ("192.168.1.8", 8000, false),
            ("[2001:db8::7]", 443, true),
            ("2001:db8:0::7", 443, true),
            ("2001:db8::9", 443, false),
            ("2001:db8:1:2::3", 443, true),
            ("port.example", 8000, true),
            ("a.port.example", 8000, true),
            ("port.example", 443, false),
            ("172.16.0.1", 9, true),
            ("172.16.0.1", 443, false),
            ("2001:db8::8", 9, true),
            ("2001:db8::8", 443, false),
            ("xn--bcher-kva.example", 443, true),
            ("upper.example", 443, true),
            ("x", 443, false),
            // As their library has it: an address in brackets only with a port, an empty port for any.
            ("2001:db8::6", 443, false),
            ("198.51.100.7", 443, true),
            ("198.51.101.7", 443, false),
            ("any.example", 9, true),
            ("word.example", 80, false),
        ] {
            assert_eq!(through(list, true, host, port).is_none(), straight, "{host} {port}");
        }
        assert_eq!(through("nas.lan,*", false, "example.com", 80), None);
    }

    /// The names in small letters are read too; what cannot be used is said without what it is.
    #[test]
    fn the_environment_and_what_is_told_of_it() {
        let none = Proxies::from_env(&env_of(&[("NO_PROXY", "nas.lan"), ("HTTPS_PROXY", " ")])).unwrap();
        assert_eq!(
            (none.environment(), none.told(), none.words()),
            (Vec::new(), Value::Null, None)
        );
        assert!(none.secrets().is_empty() && none.address().is_empty() && none.of(true, "a.example", 443).is_none());
        let env = [
            ("https_proxy", "http://small.example:1"),
            ("HTTPS_PROXY", "me:se%2Fcret@proxy.example:3128"),
            ("http_proxy", "socks5h://other.example"),
            ("no_proxy", "nas.lan,.example.org"),
        ];
        let both = Proxies::from_env(&env_of(&env)).unwrap();
        assert_eq!(
            both.environment(),
            [
                ("HTTPS_PROXY", "http://me:se%2Fcret@proxy.example:3128/".to_string()),
                ("HTTP_PROXY", "socks5h://other.example".into()),
                ("NO_PROXY", "nas.lan,.example.org".into())
            ]
        );
        assert_eq!(
            both.of_https().map(|(name, _)| name).collect::<Vec<_>>(),
            ["HTTPS_PROXY", "NO_PROXY"]
        );
        assert_eq!(
            both.told(),
            json!({"https": "http://proxy.example:3128", "http": "socks5://other.example:1080", "straight": "nas.lan,.example.org"})
        );
        assert_eq!(
            both.words().unwrap(),
            "Servers are reached by https through http://proxy.example:3128, by http through socks5://other.example:1080; \
             straight: nas.lan,.example.org"
        );
        let same = Proxies::from_env(&env_of(&[("HTTPS_PROXY", "p.example:8"), ("HTTP_PROXY", "p.example:8")])).unwrap();
        assert_eq!(same.words().unwrap(), "Servers are reached through http://p.example:8");
        assert_eq!(both.address(), "proxy.example:3128");
        let login = format!("Basic {}", STANDARD.encode("me:se/cret"));
        assert_eq!(both.secrets(), ["se/cret".to_string(), "se%2Fcret".into(), login]);
        let http = Proxies::from_env(&env_of(&[("HTTP_PROXY", "h.example:8")])).unwrap();
        assert_eq!(
            (http.told()["https"].clone(), http.address()),
            (Value::Null, "h.example:8".into())
        );
        assert_eq!(http.of_https().count(), 0);
        let wrong = Proxies::from_env(&env_of(&[("HTTPS_PROXY", "ftp://me:hunter2@proxy.example")])).unwrap_err();
        assert!(
            wrong.starts_with("HTTPS_PROXY is not the address of a proxy") && !wrong.contains("hunter2"),
            "{wrong}"
        );
    }

    /// The words of restic and rclone never show the login of the proxy.
    #[tokio::test]
    async fn the_login_is_hidden_from_what_the_programs_say() {
        let said = "proxyconnect: http://me:se%2Fcret@proxy.example:3128 with se/cret";
        let hidden = within(&[("HTTPS_PROXY", "http://me:se%2Fcret@proxy.example:3128")], async {
            crate::restic::Redactor::new(["another"]).apply(said)
        });
        let hidden = hidden.await;
        assert!(!hidden.contains("cret"), "{hidden}");
    }

    /// An https server is reached through a tunnel, with the login of the proxy.
    #[tokio::test]
    async fn a_tunnel_to_an_https_server() {
        let (proxy, asked) = proxy_to(echo().await, "200 OK").await;
        for (address, host) in [
            (format!("http://127.0.0.1:{proxy}"), "backup.example"),
            (format!("http://me:p%40ss@127.0.0.1:{proxy}"), "[2001:db8::7]"),
        ] {
            assert!(leads(open(&address, true, host, 8443).await.unwrap()).await);
        }
        let login = STANDARD.encode("me:p@ss");
        assert_eq!(
            *asked.lock().unwrap(),
            [
                "CONNECT backup.example:8443 HTTP/1.1".to_string(),
                format!("CONNECT [2001:db8::7]:8443 HTTP/1.1 | Proxy-Authorization: Basic {login}")
            ]
        );
    }

    /// A proxy that does not connect says why; one that wants a login is told as such; and what is no proxy.
    #[tokio::test]
    async fn a_proxy_that_does_not_connect() {
        let port = echo().await;
        for (answer, code, says) in [
            (
                "403 Forbidden",
                REFUSED,
                "does not connect to backup.example:443: 403 Forbidden",
            ),
            ("503 \u{1b}[31mNo", REFUSED, "backup.example:443: 503 [31mNo"),
            (
                "407 Proxy Authentication Required",
                LOGIN,
                "refuses the login, or asks for one",
            ),
        ] {
            let (proxy, _) = proxy_to(port, answer).await;
            let failure = open(&format!("127.0.0.1:{proxy}"), true, "backup.example", 443)
                .await
                .err()
                .unwrap();
            assert_eq!(failure.code, code);
            assert!(
                failure.text.contains(says) && failure.text.contains(&format!("127.0.0.1:{proxy}")),
                "{failure:?}"
            );
        }
        // It says hello, and then what it is sent.
        let failure = open(&format!("127.0.0.1:{port}"), true, "backup.example", 443)
            .await
            .err()
            .unwrap();
        assert_eq!(failure.code, REFUSED);
        assert!(failure.text.ends_with("what answers there is no HTTP proxy"), "{failure:?}");
        // One that talks for ever, and one that closes.
        for (says, times, why) in [
            ("x", ANSWER_LIMIT + 9, "its answer is too long"),
            ("HTTP/1.1 2", 1, "443: it closed the connection"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut asked = [0u8; 1024];
                let _ = stream.read(&mut asked).await;
                let _ = stream.write_all(says.repeat(times).as_bytes()).await;
            });
            let failure = open(&format!("127.0.0.1:{port}"), true, "backup.example", 443)
                .await
                .err()
                .unwrap();
            assert!(failure.code == REFUSED && failure.text.contains(why), "{failure:?}");
        }
    }

    /// A proxy that is spoken to over TLS: one that does not is not taken for it, nor given the login in clear.
    #[tokio::test]
    async fn a_proxy_over_tls() {
        let (plain, asked) = proxy_to(echo().await, "200 OK").await;
        let (acceptor, _) = tls_server("localhost");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unknown = listener.local_addr().unwrap().port();
        // Whether somebody went on with it, for each who came.
        let trusted = tokio::spawn(async move {
            let mut trusted = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                trusted.push(acceptor.accept(stream).await.is_ok());
            }
            trusted
        });
        for (proxy, says) in [(plain, "corrupt message"), (unknown, "invalid peer certificate")] {
            for https in [true, false] {
                let address = format!("https://me:pw@localhost:{proxy}");
                let failure = open(&address, https, "backup.example", 443).await.err().unwrap();
                assert_eq!(failure.code, UNREACHABLE);
                assert!(
                    failure.text.contains("cannot be reached: TLS: ") && failure.text.contains(says),
                    "{failure:?}"
                );
            }
        }
        assert!(asked.lock().unwrap().is_empty());
        assert_eq!(trusted.await.unwrap(), [false, false]);
    }

    /// An http server is asked of the proxy: the whole address, and the login of the proxy, are for it.
    #[tokio::test]
    async fn an_http_server_is_asked_of_the_proxy() {
        let request = || Request::get("/x?y=1").header("host", "nas.example:8000").body(()).unwrap();
        let (proxy, asked) = proxy_to(echo().await, "200 OK").await;
        let opened = open(&format!("http://me:pw@127.0.0.1:{proxy}"), false, "nas.example", 8000)
            .await
            .unwrap();
        let mut aimed = request();
        opened.to.aim(&mut aimed, "nas.example:8000");
        assert_eq!(aimed.uri(), "http://nas.example:8000/x?y=1");
        assert_eq!(
            aimed.headers()[PROXY_AUTHORIZATION],
            format!("Basic {}", STANDARD.encode("me:pw"))
        );
        assert!(asked.lock().unwrap().is_empty(), "nothing is said before the request");
        // At the end of a tunnel, or straight, it is the server that reads it.
        let tunnel = open(&format!("http://me:pw@127.0.0.1:{proxy}"), true, "nas.example", 8000)
            .await
            .unwrap();
        let straight = Opened::straight(TcpStream::connect(("127.0.0.1", proxy)).await.unwrap());
        for opened in [tunnel, straight] {
            let mut aimed = request();
            opened.to.aim(&mut aimed, "nas.example:8000");
            assert_eq!((aimed.uri().to_string().as_str(), aimed.headers().len()), ("/x?y=1", 1));
        }
    }

    /// A SOCKS proxy is given the server as it is, a name as a name, and leads to http and https alike.
    #[tokio::test]
    async fn a_socks_proxy() {
        let port = echo().await;
        let (proxy, asked) = proxy_to(port, "200 OK").await;
        for (login, https, host) in [
            ("", true, "backup.example"),
            ("", false, "192.0.2.7"),
            ("me:p%40ss@", true, "[2001:db8::7]"),
        ] {
            let opened = open(&format!("socks5h://{login}127.0.0.1:{proxy}"), https, host, 8000)
                .await
                .unwrap();
            assert!(leads(opened).await, "{host}");
        }
        assert_eq!(
            *asked.lock().unwrap(),
            ["backup.example 8000", "192.0.2.7 8000", "me:p@ss 2001:db8::7 8000"]
        );
        for (address, answer, code, says) in [
            ("socks5://", "2", REFUSED, "its rules do not allow it"),
            ("socks5://", "5", REFUSED, "the server refused the connection"),
            ("socks5://", "77", REFUSED, "it failed"),
            ("socks5://", "login", LOGIN, "refuses the login"),
            ("socks5://me:pw@", "login", LOGIN, "refuses the login"),
        ] {
            let (proxy, _) = proxy_to(port, answer).await;
            let failure = open(&format!("{address}127.0.0.1:{proxy}"), true, "backup.example", 443)
                .await
                .err()
                .unwrap();
            assert!(failure.code == code && failure.text.contains(says), "{answer}: {failure:?}");
        }
        // What answers there is another thing, and a name that is too long for it.
        let failure = open(&format!("socks5://127.0.0.1:{port}"), true, "backup.example", 443)
            .await
            .err()
            .unwrap();
        assert!(failure.text.ends_with("what answers there is no SOCKS proxy"), "{failure:?}");
        let failure = open(&format!("socks5://127.0.0.1:{proxy}"), true, &"a".repeat(256), 443)
            .await
            .err()
            .unwrap();
        assert!(failure.text.ends_with("its name is too long"), "{failure:?}");
    }
}
