//! Send a notification to ntfy, Gotify, Discord, Slack, Telegram or any service that takes a JSON POST, and health check pings.
//!
//! The address and the format come from the settings (the vault's notify_url,
//! notify_format); the health check address of a plan gets a ping at the start, the end and
//! on failure of each backup. One request per message, with a short timeout: alerts are rare,
//! and a dead server must not hold anything up. Redirects are never followed (the message
//! would go wherever the server says).
//!
//! The request comes from the server's network, as root's process: it is never sent to the
//! server itself (loopback), to link-local addresses (169.254.0.0/16, the metadata service
//! of a cloud; fe80::/10), to unspecified or multicast ones, nor to IPv4 addresses mapped on
//! these (forbidden_ip). The check is made on the address the connection itself uses (each
//! resolved address is checked, then connected to as it is), so a DNS server that answers
//! differently the second time cannot slip past it. Private networks stay allowed: ntfy and
//! Gotify often run on the LAN.
//!
//! Where the environment has a proxy for the address (proxy.rs), it is the proxy that looks for the
//! name and connects. What can be told of the address here is still looked at first, and a name that
//! leads to a forbidden one is refused; where nobody here knows the name, the proxy alone decides.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use percent_encoding::percent_decode_str;
use rustls_pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use url::{Host, Url};

use crate::proxy::{Opened, To};
use crate::reach::Server;

/// The whole notification (connection, TLS, answer) takes at most this long.
pub const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
/// The most of a server's answer to a notification that is read before it is dropped.
const ANSWER_LIMIT: usize = 64 * 1024;
/// The title of every message: the program's name, as people read it.
const TITLE: &str = "QuickRest";
/// The name the requests give in User-Agent.
const AGENT: &str = "quickrest";
/// The code of a notification that could not be delivered.
pub const NOTIFY_FAILED: &str = "notify_failed";
/// The code of a notification the server was given whole, without a word of what came of it.
pub const NOTIFY_UNANSWERED: &str = "notify_unanswered";
/// The code of a notification to a forbidden address.
pub const NOTIFY_FORBIDDEN: &str = "notify_address_forbidden";
/// How long a name is looked for here before a proxy is given it: where the only way out is the proxy, the
/// DNS may never answer.
const LOOK_LIMIT: Duration = Duration::from_secs(2);
/// The longest text a health check ping carries.
const PING_TEXT: usize = 10_000;
/// The longest reason given to an Uptime Kuma push monitor, in characters: it goes in the address.
const PUSH_REASON: usize = 250;
/// The longest text of a Telegram message, in characters (the Bot API's limit).
const TELEGRAM_TEXT: usize = 4096;
/// The code of a Telegram address that names no chat.
pub const TELEGRAM_CHAT_MISSING: &str = "telegram_chat_missing";

// ---------------------------
//   NotifyError
// ---------------------------
/// The notification could not be delivered; code says why, for the page (error.<code>).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyError {
    /// A short reason for the log: never a token of the address.
    pub text: String,
    /// The page's code.
    pub code: &'static str,
}

// ---------------------------
//   NotifyError impl
// ---------------------------
impl NotifyError {
    /// A failure to deliver.
    pub fn failed(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            code: NOTIFY_FAILED,
        }
    }

    /// Whether trying again may help: not with an address that is not allowed, or incomplete;
    /// nor when it may have arrived (a service slower to answer than the time it has would get
    /// it again at each try).
    pub fn may_pass(&self) -> bool {
        ![NOTIFY_FORBIDDEN, TELEGRAM_CHAT_MISSING, NOTIFY_UNANSWERED].contains(&self.code)
    }

    /// A forbidden address.
    pub fn forbidden(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            code: NOTIFY_FORBIDDEN,
        }
    }
}

// ---------------------------
//   NotifyError Display
// ---------------------------
impl std::fmt::Display for NotifyError {
    /// The reason.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

// ---------------------------
//   Given
// ---------------------------
/// Whether a server has a whole message and has not said yet what comes of it: a failure in
/// between (no answer in time, a connection closed) does not mean that it did not arrive.
#[derive(Debug, Default)]
pub struct Given(AtomicBool);

// ---------------------------
//   Given impl
// ---------------------------
impl Given {
    /// It has it, or has answered.
    pub fn set(&self, waiting: bool) {
        self.0.store(waiting, Ordering::SeqCst);
    }

    /// The error of a message that failed at where_ for the reason text.
    pub fn error(&self, where_: &str, text: &str, code: &'static str) -> NotifyError {
        let (more, code) = if self.0.load(Ordering::SeqCst) {
            (" (it may have arrived: it is not sent again)", NOTIFY_UNANSWERED)
        } else {
            ("", code)
        };
        NotifyError {
            text: format!("{where_}: {text}{more}"),
            code,
        }
    }
}

// ---------------------------
//   forbidden_ip
// ---------------------------
/// Whether a notification may never go to ip: loopback, link-local, unspecified (0.0.0.0/8) or multicast; IPv4 mapped too.
pub fn forbidden_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local() || v4.is_multicast() || v4.octets()[0] == 0,
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || v6.is_unicast_link_local(),
    }
}

// ---------------------------
//   literal_ip
// ---------------------------
/// The IP address a host of a URL is written as (without an IPv6 zone), or None for a name.
///
/// The old ways to write IPv4 that the C library still takes (127.1, 2130706433, 0x7f.1)
/// count too.
pub fn literal_ip(host: &str) -> Option<IpAddr> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let bare = bare.split('%').next().unwrap_or(bare);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Some(ip);
    }
    if !bare.starts_with(|c: char| c.is_ascii_digit())
        || !bare
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == 'x' || c == 'X' || c == '.')
    {
        return None;
    }
    inet_aton(bare).map(IpAddr::V4)
}

// ---------------------------
//   inet_aton
// ---------------------------
/// IPv4 as inet_aton(3) reads it: one to four parts, each decimal, octal (leading 0) or hex (0x).
fn inet_aton(text: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(parts.len());
    for part in &parts {
        let value = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            if hex.is_empty() {
                0
            } else {
                u64::from_str_radix(hex, 16).ok()?
            }
        } else if part.len() > 1 && part.starts_with('0') {
            u64::from_str_radix(&part[1..], 8).ok()?
        } else {
            part.parse::<u64>().ok()?
        };
        values.push(value);
    }
    let last = *values.last()?;
    let mut address: u64 = 0;
    for (index, value) in values[..values.len() - 1].iter().enumerate() {
        if *value > 255 {
            return None;
        }
        address |= value << (24 - 8 * index);
    }
    let room = 32 - 8 * (values.len() - 1);
    if room < 64 && last >= (1u64 << room) {
        return None;
    }
    Some(Ipv4Addr::from(u32::try_from(address | last).ok()?))
}

// ---------------------------
//   forbidden_host
// ---------------------------
/// Whether a host of a URL is known to be forbidden without a lookup: a forbidden_ip literal, or localhost.
pub fn forbidden_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    literal_ip(&host).is_some_and(forbidden_ip)
}

// ---------------------------
//   untitled
// ---------------------------
/// A text without the program's name it starts with, after the install's name when one is set
/// ("[nas] QuickRest: done" gives "[nas] done"): for where the name goes in front by itself.
pub fn untitled(text: &str) -> String {
    let prefix = format!("{TITLE}: ");
    match text.strip_prefix('[').and_then(|named| named.split_once("] ")) {
        Some((name, rest)) if rest.starts_with(&prefix) => format!("[{name}] {}", &rest[prefix.len()..]),
        _ => text.strip_prefix(&prefix).unwrap_or(text).to_string(),
    }
}

// ---------------------------
//   titled
// ---------------------------
/// A text with the program's name in front, once, whether it started with it or not.
pub fn titled(text: &str) -> String {
    format!("{TITLE}: {}", untitled(text))
}

// ---------------------------
//   send
// ---------------------------
/// Send message to url in the format fmt ("ntfy", "gotify", "discord", "slack", "telegram" or "json").
///
/// ntfy: the text as the body, with Title, Priority and Tags headers. gotify: JSON with
/// title, message and priority (the token goes in the URL). discord: JSON with content (a
/// webhook of a channel), mentioning nobody; slack: JSON with text. telegram: see
/// telegram(). json: JSON with title, message and level ("alert" or "ok"), for webhooks.
pub async fn send(url: &str, fmt: &str, message: &str, urgent: bool) -> Result<(), NotifyError> {
    if fmt == "telegram" {
        let (address, body) = telegram(url, message, urgent)?;
        return post(&address, body, "application/json", &[], forbidden_ip).await;
    }
    let (body, content_type, headers): (Vec<u8>, &str, Vec<(&str, &str)>) = match fmt {
        "ntfy" => (
            message.as_bytes().to_vec(),
            "text/plain; charset=utf-8",
            vec![
                ("Title", TITLE),
                ("Priority", if urgent { "high" } else { "default" }),
                ("Tags", if urgent { "warning" } else { "white_check_mark" }),
            ],
        ),
        "gotify" => (
            json_bytes(&json!({"title": TITLE, "message": message, "priority": if urgent { 8 } else { 4 }})),
            "application/json",
            vec![],
        ),
        "discord" => {
            let content: String = format!("**{TITLE}**: {}", untitled(message)).chars().take(2000).collect();
            (
                json_bytes(&json!({"content": content, "allowed_mentions": {"parse": []}})),
                "application/json",
                vec![],
            )
        }
        "slack" => (json_bytes(&json!({"text": titled(message)})), "application/json", vec![]),
        _ => (
            json_bytes(&json!({"title": TITLE, "message": message, "level": if urgent { "alert" } else { "ok" }})),
            "application/json",
            vec![],
        ),
    };
    post(url, body, content_type, &headers, forbidden_ip).await
}

// ---------------------------
//   telegram
// ---------------------------
/// The address and the JSON body of a Telegram message, from the bot's sendMessage address
/// with the chat in its query (https://api.telegram.org/bot<token>/sendMessage?chat_id=…,
/// and message_thread_id=… for a topic of a group).
///
/// The chat goes into the body and the query is dropped, so every parameter is sent one
/// way. The text is plain (no parse_mode): what a backup's error says is never read as
/// markup. It is cut at the Bot API's limit, and one that is not urgent makes no sound.
fn telegram(url: &str, message: &str, urgent: bool) -> Result<(String, Vec<u8>), NotifyError> {
    let mut address = Url::parse(url).map_err(|_| NotifyError::failed("not an address"))?;
    let pair = |name: &str| {
        address
            .query_pairs()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.to_string())
    };
    let Some(chat) = pair("chat_id") else {
        return Err(NotifyError {
            text: "no chat_id in the address".into(),
            code: TELEGRAM_CHAT_MISSING,
        });
    };
    let text: String = titled(message).chars().take(TELEGRAM_TEXT).collect();
    let mut body = json!({
        "chat_id": chat,
        "text": text,
        "disable_notification": !urgent,
        "link_preview_options": {"is_disabled": true},
    });
    if let Some(topic) = pair("message_thread_id").and_then(|t| t.parse::<i64>().ok()) {
        body["message_thread_id"] = json!(topic);
    }
    address.set_query(None);
    Ok((address.to_string(), json_bytes(&body)))
}

// ---------------------------
//   telegram_chat
// ---------------------------
/// Whether a Telegram address names its chat (chat_id in the query), for the check at save.
pub fn telegram_chat(url: &str) -> bool {
    telegram(url, "", false).is_ok()
}

// ---------------------------
//   ping
// ---------------------------
/// Tell a health check address that a backup starts ("start"), went well ("success") or not
/// ("fail"): reason is why, on a line; log is the last lines of its log.
pub async fn ping(url: &str, event: &str, reason: &str, log: &str) -> Result<(), NotifyError> {
    match ping_request(url, event, reason, log)? {
        Some((Method::GET, address, _)) => request(&Method::GET, &address, Vec::new(), "", &[], forbidden_ip).await,
        Some((_, address, body)) => post(&address, body, "text/plain; charset=utf-8", &[], forbidden_ip).await,
        None => Ok(()),
    }
}

// ---------------------------
//   ping_request
// ---------------------------
/// The method, the address and the body that tell a health check of an event, or None when
/// its service has nothing to be told of it.
///
/// The format of healthchecks.io (and of the services that copy it): a POST to the address,
/// with /start after its path at the start and /fail at a failure (before the query, which
/// may hold create=1), and the log as the body, shown with the ping.
///
/// An Uptime Kuma push monitor (push_monitor) has one address for all, and reads how it went
/// from the query: status is up or down, msg is what it shows. Nothing is sent at the start:
/// any call without status=down would count as a success.
fn ping_request(url: &str, event: &str, reason: &str, log: &str) -> Result<Option<(Method, String, Vec<u8>)>, NotifyError> {
    let mut address = Url::parse(url).map_err(|_| NotifyError::failed("not an address"))?;
    if push_monitor(&address) {
        let reason: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let (status, message) = match event {
            "start" => return Ok(None),
            "fail" if reason.is_empty() => ("down", "Failed".to_string()),
            "fail" => ("down", reason.chars().take(PUSH_REASON).collect()),
            _ => ("up", "OK".to_string()),
        };
        let kept: Vec<(String, String)> = address
            .query_pairs()
            .filter(|(name, _)| name != "status" && name != "msg")
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        address
            .query_pairs_mut()
            .clear()
            .append_pair("status", status)
            .append_pair("msg", &message)
            .extend_pairs(kept);
        return Ok(Some((Method::GET, address.to_string(), Vec::new())));
    }
    let end = match event {
        "start" => "/start",
        "fail" => "/fail",
        _ => "",
    };
    let path = format!("{}{end}", address.path().trim_end_matches('/'));
    address.set_path(&path);
    let skip = log.chars().count().saturating_sub(PING_TEXT);
    let text: String = log.chars().skip(skip).collect();
    Ok(Some((Method::POST, address.to_string(), text.into_bytes())))
}

// ---------------------------
//   push_monitor
// ---------------------------
/// Whether an address is the one of an Uptime Kuma push monitor: its path ends with
/// /api/push/<token>, also below the path of a proxy.
fn push_monitor(address: &Url) -> bool {
    let parts: Vec<&str> = address
        .path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    matches!(parts.as_slice(), [.., "api", "push", _])
}

// ---------------------------
//   json_bytes
// ---------------------------
/// A JSON document as bytes.
fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

// ---------------------------
//   post
// ---------------------------
/// POST body to url (see request).
async fn post(
    url: &str,
    body: Vec<u8>,
    content_type: &str,
    headers: &[(&str, &str)],
    forbidden: fn(IpAddr) -> bool,
) -> Result<(), NotifyError> {
    request(&Method::POST, url, body, content_type, headers, forbidden).await
}

// ---------------------------
//   request
// ---------------------------
/// Send a request to url within NOTIFY_TIMEOUT, to an address forbidden does not refuse; an
/// answer of 300 or more is a failure. content_type is empty for one without a body.
async fn request(
    method: &Method,
    url: &str,
    body: Vec<u8>,
    content_type: &str,
    headers: &[(&str, &str)],
    forbidden: fn(IpAddr) -> bool,
) -> Result<(), NotifyError> {
    let parsed = Url::parse(url).map_err(|_| NotifyError::failed("not an address"))?;
    let where_ = where_of(&parsed);
    let given = Given::default();
    let sent = deliver(method, &parsed, body, content_type, headers, forbidden, &given);
    match tokio::time::timeout(NOTIFY_TIMEOUT, sent).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(given.error(&where_, &err.text, err.code)),
        Err(_) => {
            let text = format!("no answer in {} s", NOTIFY_TIMEOUT.as_secs());
            Err(given.error(&where_, &text, NOTIFY_FAILED))
        }
    }
}

// ---------------------------
//   deliver
// ---------------------------
/// Connect to an address of the URL's host that forbidden allows, over TLS for https, and send the request.
async fn deliver(
    method: &Method,
    url: &Url,
    body: Vec<u8>,
    content_type: &str,
    headers: &[(&str, &str)],
    forbidden: fn(IpAddr) -> bool,
    given: &Given,
) -> Result<(), NotifyError> {
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(NotifyError::failed("not an http or https address")),
    };
    let port = url.port_or_known_default().unwrap_or(if https { 443 } else { 80 });
    let host = match url.host() {
        Some(Host::Ipv4(ip)) => ip.to_string(),
        Some(Host::Ipv6(ip)) => ip.to_string(),
        Some(Host::Domain(name)) => name.to_string(),
        None => return Err(NotifyError::failed("no host")),
    };
    let (Opened { stream, to }, server_name) = connect_to(https, &host, port, forbidden).await?;
    if !https {
        return exchange(stream, &to, method, url, body, content_type, headers, given).await;
    }
    let tls = tls_over(stream, server_name).await?;
    exchange(tls, &to, method, url, body, content_type, headers, given).await
}

// ---------------------------
//   connect_to
// ---------------------------
/// connect, for a server that is spoken to in HTTP: through the proxy that the environment has for it, if
/// any. The proxy looks for the name by itself; here it is refused when it leads to an address that forbidden
/// does not allow, as far as can be told.
async fn connect_to(
    https: bool,
    host: &str,
    port: u16,
    forbidden: fn(IpAddr) -> bool,
) -> Result<(Opened, ServerName<'static>), NotifyError> {
    let bare = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let server = Server {
        https,
        host: bare.clone(),
        port,
    };
    if server.proxy().is_none() {
        let (stream, server_name) = connect(host, port, forbidden).await?;
        return Ok((Opened::straight(stream), server_name));
    }
    let server_name = ServerName::try_from(bare.clone()).map_err(|_| NotifyError::failed("not a host name"))?;
    let addresses: Vec<IpAddr> = match bare.parse::<IpAddr>() {
        Ok(address) => vec![address],
        Err(_) if forbidden_host(&bare) => vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        Err(_) => {
            let looked = tokio::time::timeout(LOOK_LIMIT, tokio::net::lookup_host((bare.as_str(), port))).await;
            let found = looked.ok().and_then(Result::ok);
            found.into_iter().flatten().map(|address| address.ip()).collect()
        }
    };
    if addresses.into_iter().any(forbidden) {
        return Err(NotifyError::forbidden(
            "it is (or resolves to) the server itself, or link-local",
        ));
    }
    let opened = server.open().await.map_err(NotifyError::failed)?;
    Ok((opened, server_name))
}

// ---------------------------
//   connect
// ---------------------------
/// A TCP connection to host (a name or an IP address) on port, to an address forbidden allows, and its name for TLS.
///
/// Every address the name resolves to is checked, and the one connected to is one of
/// those checked: a resolver that answers differently later cannot slip past. The allowed
/// ones are tried side by side (reach::dial).
pub async fn connect(
    host: &str,
    port: u16,
    forbidden: fn(IpAddr) -> bool,
) -> Result<(TcpStream, ServerName<'static>), NotifyError> {
    let (addresses, server_name) = if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        (vec![SocketAddr::new(ip, port)], ServerName::from(ip))
    } else {
        // localhost is the server itself, whatever the resolver says.
        if forbidden_host(host) && forbidden(IpAddr::V4(Ipv4Addr::LOCALHOST)) {
            return Err(NotifyError::forbidden(
                "a forbidden address (the server itself, or link-local)",
            ));
        }
        let found = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| NotifyError::failed("cannot resolve the name"))?;
        let server_name = ServerName::try_from(host.to_string()).map_err(|_| NotifyError::failed("not a host name"))?;
        (found.collect(), server_name)
    };
    let allowed: Vec<SocketAddr> = addresses.iter().copied().filter(|a| !forbidden(a.ip())).collect();
    if allowed.is_empty() {
        return Err(NotifyError::forbidden(
            "it is (or resolves only to) the server itself, or link-local",
        ));
    }
    match crate::reach::dial(allowed).await {
        Ok(stream) => Ok((stream, server_name)),
        Err(err) => Err(NotifyError::failed(format!("cannot connect: {err}"))),
    }
}

// ---------------------------
//   tls_over
// ---------------------------
/// TLS over a connection, checked against the system's certificate authorities for name.
pub async fn tls_over<S>(stream: S, name: ServerName<'static>) -> Result<tokio_rustls::client::TlsStream<S>, NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio_rustls::TlsConnector::from(Arc::clone(&TLS_CONFIG))
        .connect(name, stream)
        .await
        .map_err(|err| NotifyError::failed(format!("TLS: {err}")))
}

/// The TLS client settings: the system's certificate authorities.
pub static TLS_CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
});

// ---------------------------
//   exchange
// ---------------------------
/// Send the request over a connection made, for who reads it there (to), and check the status of the answer.
// A request in its parts: all needed, none worth a struct.
#[allow(clippy::too_many_arguments)]
async fn exchange<S>(
    stream: S,
    to: &To,
    method: &Method,
    url: &Url,
    body: Vec<u8>,
    content_type: &str,
    headers: &[(&str, &str)],
    given: &Given,
) -> Result<(), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|err| NotifyError::failed(format!("HTTP: {err}")))?;
    let driver = tokio::spawn(connection);
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, host_header(url))
        .header("User-Agent", AGENT);
    if !content_type.is_empty() {
        request = request.header(CONTENT_TYPE, content_type);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if !url.username().is_empty() {
        let user = percent_decode_str(url.username()).decode_utf8_lossy();
        let password = percent_decode_str(url.password().unwrap_or_default()).decode_utf8_lossy();
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        let value = HeaderValue::from_str(&format!("Basic {token}")).map_err(|_| NotifyError::failed("bad credentials"))?;
        request = request.header(AUTHORIZATION, value);
    }
    let mut request = request
        .body(Full::new(Bytes::from(body)))
        .map_err(|_| NotifyError::failed("bad request"))?;
    to.aim(&mut request, &host_header(url));
    given.set(true);
    let response = sender
        .send_request(request)
        .await
        .map_err(|err| NotifyError::failed(format!("HTTP: {err}")))?;
    given.set(false);
    let status = response.status();
    // Read (and drop) a short answer, so the server is not cut off mid-write: at most
    // ANSWER_LIMIT of it, whatever the server sends.
    let answer = http_body_util::Limited::new(response.into_body(), ANSWER_LIMIT);
    let _ = tokio::time::timeout(Duration::from_secs(2), answer.collect()).await;
    driver.abort();
    if status.as_u16() >= 300 {
        return Err(NotifyError::failed(format!("HTTP {}", status.as_u16())));
    }
    Ok(())
}

// ---------------------------
//   get_json
// ---------------------------
/// GET the JSON document at url (https, or http for a test), at most limit bytes, within NOTIFY_TIMEOUT.
///
/// For a fixed address of the program's own (a release's page): no address is refused,
/// redirects are not followed, and an answer of 300 or more is a failure.
pub async fn get_json(url: &str, limit: usize) -> Result<Value, NotifyError> {
    let parsed = Url::parse(url).map_err(|_| NotifyError::failed("not an address"))?;
    match in_time(&parsed, None, limit).await? {
        (status, _) if status >= 300 => Err(NotifyError::failed(format!("{}: HTTP {status}", where_of(&parsed)))),
        (_, value) => Ok(value),
    }
}

// ---------------------------
//   get_json_as
// ---------------------------
/// GET the JSON document at url as the person whose access this is (a bearer token), at most limit bytes, within
/// NOTIFY_TIMEOUT: the status, and what the server says, a refusal's reason too (null when it is no JSON).
///
/// The access goes over https, or to this very machine: never in clear through a network.
pub async fn get_json_as(url: &str, access: &str, limit: usize) -> Result<(u16, Value), NotifyError> {
    let parsed = Url::parse(url).map_err(|_| NotifyError::failed("not an address"))?;
    let here = match parsed.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if parsed.scheme() != "https" && !here {
        return Err(NotifyError::failed(format!("{}: not an https address", where_of(&parsed))));
    }
    in_time(&parsed, Some(access), limit).await
}

// ---------------------------
//   in_time
// ---------------------------
/// fetch, within NOTIFY_TIMEOUT; what goes wrong names the server.
async fn in_time(parsed: &Url, access: Option<&str>, limit: usize) -> Result<(u16, Value), NotifyError> {
    let where_ = where_of(parsed);
    match tokio::time::timeout(NOTIFY_TIMEOUT, fetch(parsed, access, limit)).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(err)) => Err(NotifyError {
            text: format!("{where_}: {}", err.text),
            code: err.code,
        }),
        Err(_) => Err(NotifyError::failed(format!(
            "{where_}: no answer in {} s",
            NOTIFY_TIMEOUT.as_secs()
        ))),
    }
}

// ---------------------------
//   fetch
// ---------------------------
/// Connect to the URL's host, over TLS for https, send the GET and read the answer: its status, and its JSON.
async fn fetch(url: &Url, access: Option<&str>, limit: usize) -> Result<(u16, Value), NotifyError> {
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(NotifyError::failed("not an http or https address")),
    };
    let port = url.port_or_known_default().unwrap_or(if https { 443 } else { 80 });
    let host = url.host_str().ok_or_else(|| NotifyError::failed("no host"))?.to_string();
    let (Opened { stream, to }, server_name) = connect_to(https, &host, port, |_| false).await?;
    if https {
        get_over(tls_over(stream, server_name).await?, &to, url, access, limit).await
    } else {
        get_over(stream, &to, url, access, limit).await
    }
}

// ---------------------------
//   get_over
// ---------------------------
/// Send the GET over a connection made and read its answer: its status, and JSON of at most limit bytes (null for a
/// refusal, of 300 or more, that is no JSON).
async fn get_over<S>(stream: S, to: &To, url: &Url, access: Option<&str>, limit: usize) -> Result<(u16, Value), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|err| NotifyError::failed(format!("HTTP: {err}")))?;
    let driver = tokio::spawn(connection);
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    let mut request = Request::get(path)
        .header(HOST, host_header(url))
        .header("User-Agent", AGENT)
        .header("Accept", "application/json");
    if let Some(access) = access {
        let mut value =
            HeaderValue::from_str(&format!("Bearer {access}")).map_err(|_| NotifyError::failed("bad credentials"))?;
        value.set_sensitive(true);
        request = request.header(AUTHORIZATION, value);
    }
    let mut request = request
        .body(Full::new(Bytes::new()))
        .map_err(|_| NotifyError::failed("bad request"))?;
    to.aim(&mut request, &host_header(url));
    let response = sender
        .send_request(request)
        .await
        .map_err(|err| NotifyError::failed(format!("HTTP: {err}")))?;
    let status = response.status().as_u16();
    let body = http_body_util::Limited::new(response.into_body(), limit).collect().await;
    driver.abort();
    if status >= 300 {
        let said = body.ok().and_then(|body| serde_json::from_slice(&body.to_bytes()).ok());
        return Ok((status, said.unwrap_or_default()));
    }
    let body = body.map_err(|_| NotifyError::failed("the answer is too long"))?.to_bytes();
    let value = serde_json::from_slice(&body).map_err(|_| NotifyError::failed("the answer is not JSON"))?;
    Ok((status, value))
}

// ---------------------------
//   host_header
// ---------------------------
/// The Host header of an address: its host, and its port when one is written.
fn host_header(url: &Url) -> String {
    match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_string(),
    }
}

// ---------------------------
//   where_of
// ---------------------------
/// The host and port of an address, for the log: never its user, password, path or query (tokens live there).
fn where_of(url: &Url) -> String {
    let host = match url.host() {
        Some(Host::Ipv6(ip)) => format!("[{ip}]"),
        Some(host) => host.to_string(),
        None => "?".to_string(),
    };
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::tests::{proxy_to, within};

    /// Where the environment has a proxy, a notification goes through it, with the login of the proxy for the proxy
    /// alone; what leads to this machine, or to a cloud's metadata, is refused all the same.
    #[tokio::test]
    async fn a_notification_through_a_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = Arc::clone(&got);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = vec![0u8; 4096];
                let read = stream.read(&mut request).await.unwrap_or(0);
                kept.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request[..read]).into_owned());
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}").await;
            }
        });
        let (proxy, asked) = proxy_to(port, "200 OK").await;
        let address = format!("http://me:hunter2@127.0.0.1:{proxy}");
        let send = |url: &'static str| {
            let sent = post(url, b"x".to_vec(), "text/plain", &[], forbidden_ip);
            within(&[("HTTP_PROXY", &address), ("NO_PROXY", "straight.invalid")], sent)
        };
        send("http://ntfy.invalid:8080/topic?a=1").await.unwrap();
        let first = asked.lock().unwrap().remove(0);
        assert!(
            first.starts_with("POST http://ntfy.invalid:8080/topic?a=1 HTTP/1.1 | "),
            "{first}"
        );
        assert!(got.lock().unwrap()[0].starts_with("POST /topic?a=1 HTTP/1.1\r\n"));
        let read = within(&[("HTTP_PROXY", &address)], get_json("http://api.invalid/latest", 100)).await;
        assert_eq!(read.unwrap(), json!({}));
        assert!(
            asked
                .lock()
                .unwrap()
                .remove(0)
                .starts_with("GET http://api.invalid/latest HTTP/1.1")
        );
        for (url, code) in [
            ("http://169.254.169.254/latest", NOTIFY_FORBIDDEN),
            ("http://a.localhost/x", NOTIFY_FORBIDDEN),
            ("http://localhost/x", NOTIFY_FORBIDDEN),
            // One that is reached without the proxy, and is not there.
            ("http://straight.invalid/x", NOTIFY_FAILED),
        ] {
            assert_eq!(send(url).await.unwrap_err().code, code, "{url}");
        }
        assert!(asked.lock().unwrap().is_empty());
        let (refuses, _) = proxy_to(port, "407 Proxy Authentication Required").await;
        let address = format!("http://me:hunter2@127.0.0.1:{refuses}");
        let sent = post("https://ntfy.invalid/topic", Vec::new(), "", &[], forbidden_ip);
        let failure = within(&[("HTTPS_PROXY", &address)], sent).await.unwrap_err();
        assert!(failure.text.contains("refuses the login, or asks for one") && !failure.text.contains("hunter2"));
        assert_eq!((failure.code, failure.may_pass()), (NOTIFY_FAILED, true));
    }

    #[test]
    fn forbidden_addresses() {
        for host in [
            "127.0.0.1",
            "127.1",
            "2130706433",
            "0x7f.1",
            "0.0.0.0",
            "169.254.169.254",
            "[::1]",
            "::ffff:127.0.0.1",
            "fe80::1",
            "localhost",
            "a.localhost.",
            "224.0.0.1",
            "017700000001",
        ] {
            assert!(forbidden_host(host), "{host}");
        }
        for host in ["192.168.1.10", "10.0.0.1", "ntfy.sh", "8.8.8.8", "2001:db8::1", "1.2.3.256"] {
            assert!(!forbidden_host(host), "{host}");
        }
        assert_eq!(literal_ip("10.1"), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert_eq!(literal_ip("ntfy.sh"), None);
        assert_eq!(literal_ip("1.2.3.4.5"), None);
    }

    #[test]
    fn where_never_shows_secrets() {
        let url = Url::parse("https://user:pass@ntfy.example:8443/topic?token=x").unwrap();
        assert_eq!(where_of(&url), "ntfy.example:8443");
        assert_eq!(where_of(&Url::parse("http://[2001:db8::1]/x").unwrap()), "[2001:db8::1]");
    }

    /// Serve one request on a local port: (port, a receiver of the request's head and body).
    async fn one_shot(status: u16) -> (u16, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 65536];
            let mut seen = Vec::new();
            loop {
                let n = stream.read(&mut buffer).await.unwrap();
                seen.extend_from_slice(&buffer[..n]);
                let text = String::from_utf8_lossy(&seen).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length: usize = text
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if seen.len() >= head_end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let answer = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\n\r\n");
            stream.write_all(answer.as_bytes()).await.unwrap();
            let _ = tx.send(String::from_utf8_lossy(&seen).to_string());
        });
        (port, rx)
    }

    #[tokio::test]
    async fn delivers_each_format() {
        for (fmt, expected) in [
            ("ntfy", "priority: high"),
            ("gotify", "\"priority\":8"),
            ("discord", "allowed_mentions"),
            ("slack", "\"text\":\"quickrest: hello\""),
            ("slack-agent", "user-agent: quickrest\r\n"),
            ("json", "\"level\":\"alert\""),
        ] {
            let (port, seen) = one_shot(200).await;
            let url = format!("http://u%40x:p@127.0.0.1:{port}/topic?k=v");
            let (body, kind, headers): (Vec<u8>, &str, Vec<(&str, &str)>) = match fmt {
                "ntfy" => (b"hello".to_vec(), "text/plain", vec![("Priority", "high")]),
                "gotify" => (json_bytes(&json!({"priority": 8})), "application/json", vec![]),
                "discord" => (json_bytes(&json!({"allowed_mentions": {}})), "application/json", vec![]),
                "slack" => (json_bytes(&json!({"text": "quickrest: hello"})), "application/json", vec![]),
                _ => (json_bytes(&json!({"level": "alert"})), "application/json", vec![]),
            };
            post(&url, body, kind, &headers, |_| false).await.unwrap();
            let request = seen.await.unwrap().to_ascii_lowercase();
            assert!(request.starts_with("post /topic?k=v http/1.1"), "{request}");
            assert!(request.contains(expected), "{fmt}: {request}");
            assert!(
                request.contains("authorization: basic dub4onA=".to_ascii_lowercase().as_str()),
                "{request}"
            );
        }
        let (port, _seen) = one_shot(500).await;
        let err = post(&format!("http://127.0.0.1:{port}/"), Vec::new(), "text/plain", &[], |_| false)
            .await
            .unwrap_err();
        assert!(err.text.ends_with("HTTP 500"), "{}", err.text);
        let err = post("http://127.0.0.1:1/", Vec::new(), "text/plain", &[], |_| false)
            .await
            .unwrap_err();
        assert!(err.text.contains("cannot connect"), "{}", err.text);
        let err = post("https://127.0.0.1:1/", Vec::new(), "text/plain", &[], |_| false)
            .await
            .unwrap_err();
        assert!(err.text.contains("cannot connect"), "{}", err.text);
    }

    #[test]
    fn pings_of_healthchecks() {
        let sent = |url: &str, event: &str| {
            let (method, address, body) = ping_request(url, event, "the reason", "the log").unwrap().unwrap();
            assert_eq!((method, body), (Method::POST, b"the log".to_vec()), "{url} {event}");
            address
        };
        for (url, start, success, fail) in [
            (
                "https://hc-ping.com/5a1c",
                "https://hc-ping.com/5a1c/start",
                "https://hc-ping.com/5a1c",
                "https://hc-ping.com/5a1c/fail",
            ),
            (
                "https://hc-ping.com/5a1c/",
                "https://hc-ping.com/5a1c/start",
                "https://hc-ping.com/5a1c",
                "https://hc-ping.com/5a1c/fail",
            ),
            // A check named by its slug, made at the first ping: the query stays at the end.
            (
                "https://hc-ping.com/key/nas-docs?create=1",
                "https://hc-ping.com/key/nas-docs/start?create=1",
                "https://hc-ping.com/key/nas-docs?create=1",
                "https://hc-ping.com/key/nas-docs/fail?create=1",
            ),
            (
                "http://u:p@hc.lan:8000/ping/a%20b",
                "http://u:p@hc.lan:8000/ping/a%20b/start",
                "http://u:p@hc.lan:8000/ping/a%20b",
                "http://u:p@hc.lan:8000/ping/a%20b/fail",
            ),
        ] {
            assert_eq!(sent(url, "start"), start);
            assert_eq!(sent(url, "success"), success);
            assert_eq!(sent(url, "fail"), fail);
        }
        // Only the end of a long log is sent.
        let log = format!("{}{}", "a".repeat(PING_TEXT), "é".repeat(PING_TEXT));
        let (_, _, body) = ping_request("https://hc-ping.com/5a1c", "fail", "", &log).unwrap().unwrap();
        assert_eq!(String::from_utf8(body).unwrap(), "é".repeat(PING_TEXT));
        assert!(ping_request("not an address", "fail", "", "").is_err());
    }

    #[test]
    fn pings_of_uptime_kuma() {
        let sent = |url: &str, event: &str, reason: &str| {
            ping_request(url, event, reason, "the log")
                .unwrap()
                .map(|(method, address, body)| (method, address, body.len()))
        };
        // As Uptime Kuma gives it, with a query that says up: a failure must not say so too.
        let url = "https://kuma.lan/api/push/t0ken?status=up&msg=OK&ping=";
        assert_eq!(sent(url, "start", ""), None);
        assert_eq!(
            sent(url, "success", ""),
            Some((
                Method::GET,
                "https://kuma.lan/api/push/t0ken?status=up&msg=OK&ping=".to_string(),
                0
            ))
        );
        assert_eq!(
            sent(url, "fail", "Fatal: no space\n  left & more"),
            Some((
                Method::GET,
                "https://kuma.lan/api/push/t0ken?status=down&msg=Fatal%3A+no+space+left+%26+more&ping=".to_string(),
                0
            ))
        );
        // Without its query, below a proxy's path, and with no reason to give.
        assert_eq!(
            sent("http://10.0.0.5:3001/kuma/api/push/t0ken", "fail", " "),
            Some((
                Method::GET,
                "http://10.0.0.5:3001/kuma/api/push/t0ken?status=down&msg=Failed".to_string(),
                0
            ))
        );
        // A long reason is cut: it goes in the address.
        let (_, address, _) = sent(url, "fail", &"é".repeat(5000)).unwrap();
        let address = Url::parse(&address).unwrap();
        let message = address.query_pairs().find(|(name, _)| name == "msg").unwrap().1.into_owned();
        assert_eq!(message, "é".repeat(PUSH_REASON));
        // Not one: a path that only looks like it.
        for other in [
            "https://hc.example/api/push",
            "https://hc.example/api/push/a/b",
            "https://hc.example/push/a",
        ] {
            assert!(!push_monitor(&Url::parse(other).unwrap()), "{other}");
        }
    }

    #[tokio::test]
    async fn a_request_without_a_body() {
        let (port, seen) = one_shot(200).await;
        let url = format!("http://127.0.0.1:{port}/api/push/t0ken?status=down&msg=a+b");
        request(&Method::GET, &url, Vec::new(), "", &[], |_| false).await.unwrap();
        let head = seen.await.unwrap().to_ascii_lowercase();
        assert!(
            head.starts_with("get /api/push/t0ken?status=down&msg=a+b http/1.1\r\n"),
            "{head}"
        );
        assert!(!head.contains("content-type"), "{head}");
        // The monitor is gone, or paused.
        let (port, _seen) = one_shot(404).await;
        let url = format!("http://127.0.0.1:{port}/api/push/t0ken");
        let err = request(&Method::GET, &url, Vec::new(), "", &[], |_| false).await.unwrap_err();
        assert_eq!(err.text, format!("127.0.0.1:{port}: HTTP 404"));
    }

    #[test]
    fn the_name_once_in_front() {
        assert_eq!(titled("Backup of Docs failed"), "QuickRest: Backup of Docs failed");
        assert_eq!(titled("QuickRest: Backup of Docs failed"), "QuickRest: Backup of Docs failed");
        // After the install's name, which stays with the text.
        assert_eq!(titled("[nas] QuickRest: done\nmore"), "QuickRest: [nas] done\nmore");
        assert_eq!(untitled("[nas] QuickRest: done"), "[nas] done");
        assert_eq!(untitled("[nas] done"), "[nas] done");
        // A name with a bracket of its own: only the first one is read as the install's.
        assert_eq!(untitled("[a] b] QuickRest: done"), "[a] b] QuickRest: done");
        assert_eq!(untitled("the QuickRest: in the middle"), "the QuickRest: in the middle");
    }

    #[test]
    fn telegram_messages() {
        let (address, body) = telegram(
            "https://api.telegram.org/bot12:AB-c/sendMessage?chat_id=-1001234&message_thread_id=7",
            "Backup of Docs failed",
            true,
        )
        .unwrap();
        // The token stays in the path, the chat moves into the body.
        assert_eq!(address, "https://api.telegram.org/bot12:AB-c/sendMessage");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["chat_id"], "-1001234");
        assert_eq!(body["text"], "QuickRest: Backup of Docs failed");
        assert_eq!(body["disable_notification"], false);
        assert_eq!(body["message_thread_id"], 7);
        assert!(body.get("parse_mode").is_none());
        // A long text is cut at the limit; a topic that is no number is left out.
        let long = "è".repeat(5000);
        let (_, body) = telegram(
            "https://api.telegram.org/botX/sendMessage?chat_id=@news&message_thread_id=x",
            &long,
            false,
        )
        .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["chat_id"], "@news");
        assert_eq!(body["text"].as_str().unwrap().chars().count(), TELEGRAM_TEXT);
        assert_eq!(body["disable_notification"], true);
        assert!(body.get("message_thread_id").is_none());
        // No chat, no message.
        for url in [
            "https://api.telegram.org/botX/sendMessage",
            "https://api.telegram.org/botX/sendMessage?chat_id=",
        ] {
            assert_eq!(telegram(url, "hi", false).unwrap_err().code, TELEGRAM_CHAT_MISSING);
            assert!(!telegram_chat(url));
        }
        assert!(telegram_chat("https://api.telegram.org/botX/sendMessage?chat_id=5"));
        assert_eq!(telegram("not a url", "hi", false).unwrap_err().code, NOTIFY_FAILED);
    }

    /// A server that takes a message and does not say what came of it: it may have arrived, and
    /// is not sent again, as one it refuses is.
    #[tokio::test]
    async fn a_message_that_may_have_arrived() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
        let server = async {
            // One that closes, then one that never answers.
            let mut buffer = vec![0u8; 4096];
            let (mut closes, _) = listener.accept().await.unwrap();
            assert!(closes.read(&mut buffer).await.unwrap() > 0);
            drop(closes);
            let (mut silent, _) = listener.accept().await.unwrap();
            while silent.read(&mut buffer).await.unwrap() > 0 {}
        };
        let client = async {
            for why in ["HTTP", "no answer in"] {
                let err = post(&url, b"hi".to_vec(), "text/plain", &[], |_| false).await.unwrap_err();
                assert_eq!((err.code, err.may_pass()), (NOTIFY_UNANSWERED, false), "{err}");
                assert!(err.text.contains(why) && err.text.contains("may have arrived"), "{err}");
            }
        };
        tokio::join!(server, client);
        let (port, _seen) = one_shot(503).await;
        let err = post(&format!("http://127.0.0.1:{port}/x"), Vec::new(), "", &[], |_| false)
            .await
            .unwrap_err();
        assert_eq!((err.code, err.may_pass()), (NOTIFY_FAILED, true), "{err}");
    }

    #[tokio::test]
    async fn refused_without_connecting() {
        let err = send("http://127.0.0.1:9/x", "ntfy", "hi", false).await.unwrap_err();
        assert_eq!(err.code, NOTIFY_FORBIDDEN);
        let err = send("http://localhost:9/x", "json", "hi", true).await.unwrap_err();
        assert_eq!(err.code, NOTIFY_FORBIDDEN);
        let err = ping("ftp://example.com/x", "start", "", "").await.unwrap_err();
        assert_eq!(err.code, NOTIFY_FAILED);
        let err = ping("not a url", "fail", "", "").await.unwrap_err();
        assert_eq!(err.code, NOTIFY_FAILED);
    }
}
