//! Reaching a storage's server: a TCP connection within a limit of its own, and its failure
//! worded as the page words it (the name is not found, nothing takes the connection, or
//! nothing answers), with the address it was for. The same for every way QuickRest reaches
//! a server itself; rclone is given the same limit.

use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpStream;

/// How long a connection may take: a server that has not answered by then is said not to.
/// rclone's test is given the same (rclone::TEST_CONNECT_TIMEOUT).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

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

/// connect, within limit: the name's addresses are tried in turn, as long as time is left.
async fn connect_within(host: &str, port: u16, limit: Duration) -> Result<TcpStream, (String, String)> {
    let deadline = tokio::time::Instant::now() + limit;
    let addresses: Vec<std::net::SocketAddr> =
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host((host, port))).await {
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
    let mut last = None;
    for address in &addresses {
        match tokio::time::timeout_at(deadline, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last = Some(err),
            Err(_) => return Err((NO_ANSWER.into(), format!("no answer in {} s", limit.as_secs()))),
        }
    }
    Err(match last {
        Some(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => (REFUSED.into(), err.to_string()),
        Some(err) => (NO_ANSWER.into(), err.to_string()),
        None => (NO_ANSWER.into(), String::new()),
    })
}

// ---------------------------
//   params
// ---------------------------
/// The values the page's text of a failure of connect takes: the address it was for, the
/// name alone when it was not found. Null for any other code.
pub fn params(code: &str, host: &str, port: u16) -> Value {
    match code {
        HOST_UNKNOWN => json!({"address": host}),
        REFUSED | NO_ANSWER if host.contains(':') => json!({"address": format!("[{host}]:{port}")}),
        REFUSED | NO_ANSWER => json!({"address": format!("{host}:{port}")}),
        _ => Value::Null,
    }
}

// ---------------------------
//   host_and_port
// ---------------------------
/// The host (IPv6 without brackets) and port of an http(s) address, the port of its scheme
/// when it names none. None when it is not an address.
pub fn host_and_port(address: &str) -> Option<(String, u16)> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']).to_string();
    Some((host, url.port_or_known_default()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_and_why_there_is_none() {
        // A server that listens: connected.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(connect("127.0.0.1", port).await.is_ok());
        // A name of several addresses: each is tried in turn (::1 refuses, 127.0.0.1 takes it).
        assert!(connect("localhost", port).await.is_ok());
        // Nothing on the port: refused, at once.
        drop(listener);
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

    #[test]
    fn hosts_and_ports_of_addresses() {
        assert_eq!(host_and_port("http://nas.lan:8000/"), Some(("nas.lan".into(), 8000)));
        assert_eq!(
            host_and_port("https://backup.example.com/x/"),
            Some(("backup.example.com".into(), 443))
        );
        assert_eq!(host_and_port("http://[2001:db8::1]/"), Some(("2001:db8::1".into(), 80)));
        assert_eq!(host_and_port("not an address"), None);
    }

    #[test]
    fn rclone_has_the_same_limit() {
        assert_eq!(
            format!("--contimeout={}s", CONNECT_TIMEOUT.as_secs()),
            crate::rclone::TEST_CONNECT_TIMEOUT
        );
    }
}
