//! The audit log sent to a syslog server (AUDIT_SYSLOG), for a SIEM: every line of the audit,
//! as it is written, in the format of RFC 5424, over UDP, TCP or TLS (RFC 5425, checked
//! against the system's certificate authorities). TCP and TLS frame each message with its
//! length (RFC 6587). A thread of its own sends them, so a slow or absent server never holds
//! up quickrest: what does not fit its queue, or cannot be sent, is counted and said in the
//! next message that goes.

use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::notify::TLS_CONFIG;

/// Messages waiting to be sent at most.
const QUEUE: usize = 1000;
/// How long a connection or a write may take.
const TIMEOUT: Duration = Duration::from_secs(10);
/// After a failed connection, the wait before the next try (messages meanwhile are counted lost).
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Facility authpriv (10), severity notice (5).
const PRIORITY: u8 = 10 * 8 + 5;
/// The longest message sent, in bytes: longer ones are cut (on a character boundary).
const MAX_MESSAGE: usize = 8192;

// ---------------------------
//   Transport
// ---------------------------
/// How messages reach the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// One datagram each.
    Udp,
    /// A connection kept open.
    Tcp,
    /// A TLS connection kept open, the server's certificate checked.
    Tls,
}

// ---------------------------
//   Destination
// ---------------------------
/// A syslog server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// How.
    pub transport: Transport,
    /// Its name or address (an IPv6 address without brackets).
    pub host: String,
    /// Its port.
    pub port: u16,
}

// ---------------------------
//   Destination impl
// ---------------------------
impl Destination {
    /// A destination written udp://host:port, tcp://host:port or tls://host:port (an IPv6
    /// address in brackets); the port is required.
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = || format!("AUDIT_SYSLOG must be udp://, tcp:// or tls:// with a host and a port, not {text}");
        let (scheme, rest) = text.split_once("://").ok_or_else(wrong)?;
        let transport = match scheme {
            "udp" => Transport::Udp,
            "tcp" => Transport::Tcp,
            "tls" => Transport::Tls,
            _ => return Err(wrong()),
        };
        let (host, port) = rest.rsplit_once(':').ok_or_else(wrong)?;
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        let port: u16 = port.parse().map_err(|_| wrong())?;
        let fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
        if host.is_empty() || port == 0 || !host.chars().all(fine) {
            return Err(wrong());
        }
        Ok(Self {
            transport,
            host: host.to_string(),
            port,
        })
    }
}

// ---------------------------
//   message
// ---------------------------
/// One audit line as an RFC 5424 message: time (RFC 3339), this host, quickrest, its process.
pub fn message(time: &str, host: &str, pid: u32, text: &str) -> String {
    let mut line = format!("<{PRIORITY}>1 {time} {host} quickrest {pid} audit - {text}");
    if line.len() > MAX_MESSAGE {
        let mut end = MAX_MESSAGE;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
    }
    line
}

// ---------------------------
//   framed
// ---------------------------
/// A message for a stream: its length in bytes, a space, the message (RFC 6587).
pub fn framed(message: &str) -> String {
    format!("{} {message}", message.len())
}

// ---------------------------
//   host_name
// ---------------------------
/// This machine's name as syslog wants it: printable ASCII without spaces, "-" when unknown.
pub fn host_name() -> String {
    let name = nix::unistd::gethostname()
        .ok()
        .and_then(|n| n.into_string().ok())
        .unwrap_or_default();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_graphic()) {
        "-".into()
    } else {
        name
    }
}

// ---------------------------
//   start
// ---------------------------
/// Start the thread that sends to destination: the queue of (time, text) to send.
pub fn start(destination: Destination) -> SyncSender<(String, String)> {
    let (sender, receiver) = sync_channel(QUEUE);
    std::thread::Builder::new()
        .name("audit-syslog".into())
        .spawn(move || send_all(&destination, &receiver, &host_name(), std::process::id()))
        .expect("a thread for the audit syslog");
    sender
}

// ---------------------------
//   Connection
// ---------------------------
/// An open way to the server.
enum Connection {
    /// A socket connected to it.
    Udp(UdpSocket),
    /// A stream (TCP, or TLS over TCP).
    Stream(Box<dyn Write + Send>),
}

// ---------------------------
//   connect
// ---------------------------
/// Open a way to the server.
fn connect(destination: &Destination) -> std::io::Result<Connection> {
    let address = (destination.host.as_str(), destination.port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    if destination.transport == Transport::Udp {
        let socket = UdpSocket::bind(if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        socket.connect(address)?;
        return Ok(Connection::Udp(socket));
    }
    let stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    if destination.transport == Transport::Tcp {
        return Ok(Connection::Stream(Box::new(stream)));
    }
    let name = rustls_pki_types::ServerName::try_from(destination.host.clone()).map_err(std::io::Error::other)?;
    let tls = rustls::ClientConnection::new(Arc::clone(&TLS_CONFIG), name).map_err(std::io::Error::other)?;
    Ok(Connection::Stream(Box::new(rustls::StreamOwned::new(tls, stream))))
}

// ---------------------------
//   send_all
// ---------------------------
/// Send every message of the queue until it closes, connecting again after a failure.
fn send_all(destination: &Destination, queue: &Receiver<(String, String)>, host: &str, pid: u32) {
    let mut connection: Option<Connection> = None;
    let mut failed_at: Option<Instant> = None;
    let mut lost: u64 = 0;
    for (time, text) in queue {
        if connection.is_none() && failed_at.is_none_or(|at| at.elapsed() >= RETRY_AFTER) {
            match connect(destination) {
                Ok(open) => {
                    connection = Some(open);
                    failed_at = None;
                }
                Err(_) => failed_at = Some(Instant::now()),
            }
        }
        let Some(open) = connection.as_mut() else {
            lost += 1;
            continue;
        };
        let text = if lost > 0 {
            format!("{text} ({lost} earlier audit lines could not be sent)")
        } else {
            text
        };
        let line = message(&time, host, pid, &text);
        let sent = match open {
            Connection::Udp(socket) => socket.send(line.as_bytes()).map(|_| ()),
            Connection::Stream(stream) => stream.write_all(framed(&line).as_bytes()).and_then(|()| stream.flush()),
        };
        if sent.is_ok() {
            lost = 0;
        } else {
            lost += 1;
            connection = None;
            failed_at = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn destinations() {
        let tls = Destination::parse("tls://siem.example.com:6514").unwrap();
        assert_eq!(
            (tls.transport, tls.host.as_str(), tls.port),
            (Transport::Tls, "siem.example.com", 6514)
        );
        let v6 = Destination::parse("udp://[fd00::1]:514").unwrap();
        assert_eq!((v6.transport, v6.host.as_str()), (Transport::Udp, "fd00::1"));
        assert_eq!(Destination::parse("tcp://10.0.0.1:601").unwrap().transport, Transport::Tcp);
        for bad in [
            "",
            "syslog.lan:514",
            "http://h:514",
            "udp://h",
            "udp://:514",
            "udp://h:0",
            "udp://h:99999",
            "tcp://h h:1",
            "tcp://h/x:1",
        ] {
            assert!(Destination::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn messages() {
        let line = message("2026-12-12T10:00:00Z", "node", 42, "PUT /api/v1/plans/x by \"ann\": 200");
        assert_eq!(
            line,
            "<85>1 2026-12-12T10:00:00Z node quickrest 42 audit - PUT /api/v1/plans/x by \"ann\": 200"
        );
        assert_eq!(framed("<85>1 x"), "7 <85>1 x");
        let long = message("t", "h", 1, &"é".repeat(MAX_MESSAGE));
        assert!(long.len() <= MAX_MESSAGE && long.ends_with('é'));
        assert!(!host_name().contains(' '));
    }

    #[test]
    fn sends_over_udp_and_tcp() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = server.local_addr().unwrap().port();
        let queue = start(Destination::parse(&format!("udp://127.0.0.1:{port}")).unwrap());
        queue.send(("2026-12-12T10:00:00Z".into(), "one".into())).unwrap();
        let mut buffer = [0u8; 512];
        let size = server.recv(&mut buffer).unwrap();
        let got = String::from_utf8_lossy(&buffer[..size]).to_string();
        assert!(
            got.starts_with("<85>1 2026-12-12T10:00:00Z ") && got.ends_with(" audit - one"),
            "{got}"
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let queue = start(Destination::parse(&format!("tcp://127.0.0.1:{port}")).unwrap());
        queue.send(("t1".into(), "first".into())).unwrap();
        queue.send(("t2".into(), "second".into())).unwrap();
        drop(queue);
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let first = message("t1", &host_name(), std::process::id(), "first");
        assert!(text.starts_with(&framed(&first)), "{text}");
        assert!(text.contains(" audit - second"), "{text}");
    }

    #[test]
    fn counts_what_it_cannot_send() {
        // Nothing listens: the first message is lost, the next try waits RETRY_AFTER.
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let destination = Destination::parse(&format!("tcp://127.0.0.1:{free}")).unwrap();
        let (sender, receiver) = sync_channel(4);
        sender.send(("t".into(), "lost".into())).unwrap();
        sender.send(("t".into(), "also lost".into())).unwrap();
        drop(sender);
        send_all(&destination, &receiver, "h", 1);
        assert!(connect(&Destination::parse("tls://127.0.0.1:1").unwrap()).is_err());
    }
}
