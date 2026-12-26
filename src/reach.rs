//! Reaching a server by its name. The addresses of a name are tried side by side, the same
//! for every connection QuickRest opens itself (dial, open). For a storage's server also the
//! limit, which rclone is given too, and the failure worded as the page words it (the name is
//! not found, nothing takes the connection, or nothing answers), with the address it was for.
//!
//! A server that is spoken to in HTTP is reached through the proxy of the environment, if there is
//! one for it (Server, proxy.rs): then it is the proxy that is reached here.

use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::task::JoinSet;

use crate::proxy::{self, Opened, Proxy, authority};

/// How long a connection may take: a server that has not answered by then is said not to.
/// rclone's test is given the same (rclone::TEST_CONNECT_TIMEOUT).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long an address is waited for before the next one of the same name is tried beside it.
/// A name often has an IPv6 address and an IPv4 one, and a network may drop the packets of one
/// of them: without this the whole limit went by on it, though the server answers on the other.
/// The same time restic and rclone give it (Go's dialer).
const HEAD_START: Duration = Duration::from_millis(300);

/// The page's code for a name that is not found.
pub const HOST_UNKNOWN: &str = "storage_host_unknown";

/// The page's code for a connection that nothing takes on that port.
pub const REFUSED: &str = "storage_refused";

/// The page's code for a server that does not answer: off, or its packets dropped on the way.
pub const NO_ANSWER: &str = "storage_no_answer";

// ---------------------------
//   connect
// ---------------------------
/// A TCP connection to host (a name or an address, IPv6 without brackets) and port, within
/// CONNECT_TIMEOUT. Err: the page's code (HOST_UNKNOWN, REFUSED or NO_ANSWER) and the
/// system's words.
pub async fn connect(host: &str, port: u16) -> Result<TcpStream, (String, String)> {
    connect_within(host, port, CONNECT_TIMEOUT).await
}

/// connect, within limit: the DNS and every address of the name together.
async fn connect_within(host: &str, port: u16, limit: Duration) -> Result<TcpStream, (String, String)> {
    let deadline = tokio::time::Instant::now() + limit;
    let addresses: Vec<SocketAddr> = match tokio::time::timeout_at(deadline, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(found)) => found.collect(),
        Ok(Err(err)) => return Err((HOST_UNKNOWN.into(), err.to_string())),
        Err(_) => {
            return Err((
                HOST_UNKNOWN.into(),
                format!("no answer from the DNS in {} s", limit.as_secs()),
            ));
        }
    };
    if addresses.is_empty() {
        return Err((HOST_UNKNOWN.into(), "the name has no address".into()));
    }
    match tokio::time::timeout_at(deadline, dial(addresses)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::ConnectionRefused => Err((REFUSED.into(), err.to_string())),
        Ok(Err(err)) => Err((NO_ANSWER.into(), err.to_string())),
        Err(_) => Err((NO_ANSWER.into(), format!("no answer in {} s", limit.as_secs()))),
    }
}

// ---------------------------
//   dial
// ---------------------------
/// A TCP connection to the first of addresses that takes one: tried in their order, each
/// HEAD_START after the one before, or as soon as one fails. It has no limit of its own: the
/// caller sets one. Err: a refusal when an address refused (a server is there), else the last
/// failure.
pub async fn dial(addresses: Vec<SocketAddr>) -> std::io::Result<TcpStream> {
    let mut waiting = addresses.into_iter();
    let mut tries = JoinSet::new();
    let mut failure: Option<std::io::Error> = None;
    loop {
        if let Some(address) = waiting.next() {
            tries.spawn(TcpStream::connect(address));
        }
        // With no address left, as long as those tried take; else only for the head start.
        let ended = if waiting.len() == 0 {
            tries.join_next().await
        } else if let Ok(ended) = tokio::time::timeout(HEAD_START, tries.join_next()).await {
            ended
        } else {
            continue;
        };
        match ended {
            Some(Ok(Ok(stream))) => return Ok(stream),
            Some(Ok(Err(err))) => {
                let refused = |err: &std::io::Error| err.kind() == std::io::ErrorKind::ConnectionRefused;
                if !failure.as_ref().is_some_and(refused) {
                    failure = Some(err);
                }
            }
            Some(Err(err)) => failure = Some(std::io::Error::other(err)),
            None => return Err(failure.unwrap_or_else(|| std::io::Error::other("the name has no address"))),
        }
    }
}

// ---------------------------
//   open
// ---------------------------
/// A TCP connection to host (a name or an address, IPv6 without brackets) and port, on
/// whichever of its addresses takes it (dial), for a caller with a limit and words of its own.
pub async fn open(host: &str, port: u16) -> std::io::Result<TcpStream> {
    dial(tokio::net::lookup_host((host, port)).await?.collect()).await
}

// ---------------------------
//   Server
// ---------------------------
/// A server that is spoken to in HTTP, in clear or over TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Whether it is spoken to over TLS.
    pub https: bool,
    /// Its name or address, IPv6 without brackets.
    pub host: String,
    /// Its port.
    pub port: u16,
}

// ---------------------------
//   Server impl
// ---------------------------
impl Server {
    /// The server of an http(s) address, on the port of its scheme when it names none. None when it is not
    /// an address.
    pub fn at(address: &str) -> Option<Self> {
        let url = url::Url::parse(address).ok()?;
        Some(Self {
            https: url.scheme() == "https",
            host: url.host_str()?.trim_matches(['[', ']']).to_string(),
            port: url.port_or_known_default()?,
        })
    }

    /// The proxy it is reached through, None when it is reached straight.
    pub fn proxy(&self) -> Option<Proxy> {
        proxy::now().of(self.https, &self.host, self.port).cloned()
    }

    /// A connection to it, within CONNECT_TIMEOUT. Err: the page's code (HOST_UNKNOWN, REFUSED, NO_ANSWER, or
    /// those of proxy.rs) and the reason.
    pub async fn connect(&self) -> Result<Opened, (String, String)> {
        self.connect_in(CONNECT_TIMEOUT).await
    }

    /// connect, within limit: the proxy and what it leads to together.
    async fn connect_in(&self, limit: Duration) -> Result<Opened, (String, String)> {
        let Some(proxy) = self.proxy() else {
            return connect_within(&self.host, self.port, limit).await.map(Opened::straight);
        };
        let deadline = tokio::time::Instant::now() + limit;
        let connection = connect_within(&proxy.host, proxy.port, limit)
            .await
            .map_err(|(_, text)| (proxy::UNREACHABLE.to_string(), format!("the proxy {proxy}: {text}")))?;
        let through = proxy::through(&proxy, connection, self.https, &self.host, self.port);
        let Ok(opened) = tokio::time::timeout_at(deadline, through).await else {
            let text = format!("no answer in {} s, through the proxy {proxy}", limit.as_secs());
            return Err((NO_ANSWER.into(), text));
        };
        opened.map_err(|failure| (failure.code.to_string(), failure.text))
    }

    /// A connection to it, for a caller with a limit and words of its own. Err: the reason.
    pub async fn open(&self) -> Result<Opened, String> {
        let Some(proxy) = self.proxy() else {
            let connection = open(&self.host, self.port).await;
            return connection.map(Opened::straight).map_err(|err| err.to_string());
        };
        let connection = open(&proxy.host, proxy.port)
            .await
            .map_err(|err| format!("the proxy {proxy} cannot be reached: {err}"))?;
        let through = proxy::through(&proxy, connection, self.https, &self.host, self.port).await;
        through.map_err(|failure| failure.text)
    }

    /// The values the page's text of a failure of connect takes: the address it was for, which is that of the
    /// proxy when that is what failed, with the server's beside it. Null for any other code.
    pub fn params(&self, code: &str) -> Value {
        match (code, self.proxy()) {
            (proxy::UNREACHABLE | proxy::REFUSED | proxy::LOGIN, Some(proxy)) => {
                json!({"address": authority(&proxy.host, proxy.port), "server": authority(&self.host, self.port)})
            }
            _ => params(code, &self.host, self.port),
        }
    }
}

// ---------------------------
//   params
// ---------------------------
/// The values the page's text of a failure of connect takes: the address it was for, the
/// name alone when it was not found. Null for any other code.
pub fn params(code: &str, host: &str, port: u16) -> Value {
    match code {
        HOST_UNKNOWN => json!({"address": host}),
        REFUSED | NO_ANSWER => json!({"address": authority(host, port)}),
        _ => Value::Null,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpSocket};

    /// An address that never answers, as where a firewall drops the packets: a listener whose
    /// queue is full, so that the kernel drops whoever asks for a connection. None where the
    /// address cannot be had (a machine without IPv6).
    pub(crate) struct Silent {
        /// The address, with the port it got.
        pub address: SocketAddr,
        /// The listener, which never takes a connection.
        _listener: TcpListener,
        /// The connections that fill its queue.
        _queued: Vec<TcpStream>,
    }

    /// An address that never answers, at address (port 0: any), as long as it is kept.
    pub(crate) async fn silent(address: &str) -> Option<Silent> {
        let address: SocketAddr = address.parse().unwrap();
        let socket = if address.is_ipv4() {
            TcpSocket::new_v4()
        } else {
            TcpSocket::new_v6()
        };
        let socket = socket.ok()?;
        socket.bind(address).ok()?;
        let listener = socket.listen(0).ok()?;
        let address = listener.local_addr().ok()?;
        let mut queued = Vec::new();
        while let Ok(taken) = tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(address)).await {
            queued.push(taken.unwrap());
            assert!(queued.len() < 16, "the queue of the listener never fills");
        }
        Some(Silent {
            address,
            _listener: listener,
            _queued: queued,
        })
    }

    /// localhost with an IPv6 address that never answers on port, beside whatever listens on
    /// 127.0.0.1 there: a name whose first address is lost on the way. None where localhost
    /// has no IPv6 address.
    pub(crate) async fn silent_beside(port: u16) -> Option<Silent> {
        let mut found = tokio::net::lookup_host(("localhost", port)).await.unwrap();
        found.any(|address| address.is_ipv6()).then_some(())?;
        silent(&format!("[::1]:{port}")).await
    }

    #[tokio::test]
    async fn an_address_that_never_answers_does_not_hide_the_next() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = listener.local_addr().unwrap();
        // As a name: ::1 comes first, and says nothing.
        let beside = silent_beside(there.port()).await;
        let started = std::time::Instant::now();
        let stream = connect_within("localhost", there.port(), Duration::from_secs(4))
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), there);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        drop(beside);
        // As addresses, wherever the one that answers stands.
        let mute = silent("127.0.0.1:0").await.unwrap();
        for addresses in [
            vec![mute.address, there],
            vec![there, mute.address],
            vec![mute.address, mute.address, there],
        ] {
            let stream = tokio::time::timeout(Duration::from_secs(3), dial(addresses)).await;
            assert_eq!(stream.unwrap().unwrap().peer_addr().unwrap(), there);
        }
        // None of them answers: as long as the caller waits, and no longer.
        let lost = tokio::time::timeout(Duration::from_secs(1), dial(vec![mute.address, mute.address])).await;
        assert!(lost.is_err());
    }

    #[tokio::test]
    async fn addresses_that_fail_are_passed_over_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = listener.local_addr().unwrap();
        // A port that refuses, kept taken so that no other test opens it meanwhile.
        let taken = TcpSocket::new_v4().unwrap();
        taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let refuses = taken.local_addr().unwrap();
        // No address can be connected to there: a failure that is not a refusal.
        let nowhere: SocketAddr = "255.255.255.255:9".parse().unwrap();
        let started = std::time::Instant::now();
        let many = vec![refuses, nowhere, refuses, nowhere, refuses, there];
        assert_eq!(dial(many).await.unwrap().peer_addr().unwrap(), there);
        assert!(started.elapsed() < HEAD_START, "{:?}", started.elapsed());
        // All fail: the refusal is said, whichever came last.
        let refused = std::io::ErrorKind::ConnectionRefused;
        assert_eq!(dial(vec![refuses, nowhere]).await.unwrap_err().kind(), refused);
        assert_eq!(dial(vec![nowhere, refuses]).await.unwrap_err().kind(), refused);
        assert_ne!(dial(vec![nowhere]).await.unwrap_err().kind(), refused);
        assert!(dial(Vec::new()).await.is_err());
        assert_eq!(open("127.0.0.1", refuses.port()).await.unwrap_err().kind(), refused);
        assert!(open("localhost", there.port()).await.is_ok());
    }

    #[tokio::test]
    async fn a_connection_and_why_there_is_none() {
        // A server that listens: connected.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(connect("127.0.0.1", port).await.is_ok());
        // A name of several addresses: each is tried in turn (::1 refuses, 127.0.0.1 takes it).
        assert!(connect("localhost", port).await.is_ok());
        // Nothing listens on the port, kept so that no other program takes it: refused, at once.
        let taken = TcpSocket::new_v4().unwrap();
        taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = taken.local_addr().unwrap().port();
        let (code, text) = connect("127.0.0.1", port).await.unwrap_err();
        assert_eq!(code, REFUSED, "{text}");
        assert_eq!(
            params(&code, "127.0.0.1", port),
            json!({"address": format!("127.0.0.1:{port}")})
        );
        // A name no DNS knows (.invalid never resolves).
        let (code, text) = connect("nothing-here.invalid", 8000).await.unwrap_err();
        assert_eq!(code, HOST_UNKNOWN, "{text}");
        assert_eq!(
            params(&code, "nothing-here.invalid", 8000),
            json!({"address": "nothing-here.invalid"})
        );
        // An address of the documentation's, which nobody answers: no answer, within the limit.
        let started = std::time::Instant::now();
        let (code, _) = connect_within("192.0.2.1", 8000, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(code, NO_ANSWER);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            params(NO_ANSWER, "2001:db8::1", 8000),
            json!({"address": "[2001:db8::1]:8000"})
        );
        assert_eq!(params("tls_failed", "nas.lan", 8000), Value::Null);
    }

    /// A server behind a proxy: the proxy is what is reached, and what fails says which of the two it was.
    #[tokio::test]
    async fn a_server_behind_a_proxy() {
        use crate::proxy::tests::{proxy_to, within};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (proxy, asked) = proxy_to(listener.local_addr().unwrap().port(), "200 OK").await;
        let (refuses, _) = proxy_to(1, "403 Forbidden").await;
        let (wants, _) = proxy_to(1, "407 Proxy Authentication Required").await;
        // Nothing listens there, and it is kept so that no other test does.
        let taken = TcpSocket::new_v4().unwrap();
        taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let nobody = taken.local_addr().unwrap().port();
        let server = Server::at("https://backup.example/x").unwrap();
        let limit = Duration::from_millis(600);
        let tried = async |proxy: u16| {
            let address = format!("http://127.0.0.1:{proxy}");
            within(&[("HTTPS_PROXY", &address)], async {
                let ended = server.connect_in(limit).await.map(drop);
                let opened = server.open().await.map(drop);
                (ended.map_err(|(code, _)| (server.params(&code), code)), opened)
            })
            .await
        };
        let (ended, opened) = tried(proxy).await;
        assert!(ended.is_ok() && opened.is_ok());
        assert_eq!(*asked.lock().unwrap(), ["CONNECT backup.example:443 HTTP/1.1"; 2]);
        for (proxy, code) in [(nobody, proxy::UNREACHABLE), (refuses, proxy::REFUSED), (wants, proxy::LOGIN)] {
            let (ended, opened) = tried(proxy).await;
            let address = format!("127.0.0.1:{proxy}");
            let params = json!({"address": address, "server": "backup.example:443"});
            assert_eq!(ended, Err((params, code.to_string())));
            assert!(opened.unwrap_err().contains(&format!("the proxy http://{address}")));
        }
        // A proxy that takes the connection, and then waits for a server that does not answer.
        let waits = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", waits.local_addr().unwrap());
        let ended = within(&[("HTTPS_PROXY", &address)], async {
            let (code, text) = server.connect_in(limit).await.err().unwrap();
            (server.params(&code), code, text)
        });
        let (params, code, text) = ended.await;
        assert_eq!((params, code.as_str()), (json!({"address": "backup.example:443"}), NO_ANSWER));
        assert!(text.ends_with(&format!("through the proxy {address}")), "{text}");
        // One that is reached without: straight, whatever the proxy is.
        let here = Server::at(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let straight = within(&[("HTTP_PROXY", "http://127.0.0.1:1")], async {
            here.connect().await.is_ok()
        });
        assert!(straight.await && here.proxy().is_none());
    }

    #[test]
    fn servers_of_addresses() {
        let server = |https: bool, host: &str, port: u16| {
            let host = host.to_string();
            Some(Server { https, host, port })
        };
        assert_eq!(Server::at("http://nas.lan:8000/"), server(false, "nas.lan", 8000));
        assert_eq!(
            Server::at("https://backup.example.com/x/"),
            server(true, "backup.example.com", 443)
        );
        assert_eq!(Server::at("http://[2001:db8::1]/"), server(false, "2001:db8::1", 80));
        assert_eq!(Server::at("not an address"), None);
    }

    #[test]
    fn rclone_has_the_same_limit() {
        assert_eq!(
            format!("--contimeout={}s", CONNECT_TIMEOUT.as_secs()),
            crate::rclone::TEST_CONNECT_TIMEOUT
        );
    }
}
