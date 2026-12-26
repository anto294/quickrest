//! The audit log sent to a syslog server (AUDIT_SYSLOG), for a SIEM: every line of the audit,
//! as it is written, in the format of RFC 5424, over UDP, TCP or TLS (RFC 5425, checked
//! against the system's certificate authorities). TCP and TLS frame each message with its
//! length (RFC 6587). A thread of its own sends them, so a slow or absent server never holds
//! up quickrest: what does not fit its queue, or cannot be sent, is counted and said in the
//! next message that goes, and the log says when the server cannot be reached.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::notify::TLS_CONFIG;
use crate::procs::lock;

/// Messages waiting to be sent at most.
const QUEUE: usize = 1000;
/// How long a connection, a read of its handshake or a write may take.
const TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// After a failed connection, the wait before the next try (messages meanwhile are counted lost).
const RETRY_AFTER: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 30_000 });
/// Facility authpriv (10), severity notice (5).
const PRIORITY: u8 = 10 * 8 + 5;
/// The longest message sent, in bytes: longer ones are cut (on a character boundary).
const MAX_MESSAGE: usize = 8192;
/// Reads of what a server says, before a message: it has nothing to say, so few are enough.
const MAX_READS: usize = 64;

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
//   Display for Destination
// ---------------------------
impl std::fmt::Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = match self.transport {
            Transport::Udp => "udp",
            Transport::Tcp => "tcp",
            Transport::Tls => "tls",
        };
        if self.host.contains(':') {
            write!(f, "{scheme}://[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{scheme}://{}:{}", self.host, self.port)
        }
    }
}

// ---------------------------
//   message
// ---------------------------
/// One audit line as an RFC 5424 message: time (RFC 3339), this host, quickrest, its process,
/// the text and, when lost is not 0, how many lines before it could not be sent (said whole,
/// whatever is cut of a long text).
pub fn message(time: &str, host: &str, pid: u32, text: &str, lost: u64) -> String {
    let note = if lost == 0 {
        String::new()
    } else {
        format!(" ({lost} earlier audit lines could not be sent)")
    };
    let mut line = format!("<{PRIORITY}>1 {time} {host} quickrest {pid} audit - {text}");
    let mut end = MAX_MESSAGE - note.len();
    if line.len() > end {
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
    }
    line + &note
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
//   Line
// ---------------------------
/// An audit line on its way.
pub(crate) struct Line {
    /// When it was written, RFC 3339.
    time: String,
    /// The line.
    pub(crate) text: String,
    /// How many before it, since the last one in the queue, did not fit.
    dropped: u64,
}

// ---------------------------
//   Queue
// ---------------------------
/// The way in of the thread that sends.
pub struct Queue {
    /// The lines waiting.
    sender: SyncSender<Line>,
    /// How many did not fit since the last one that did.
    dropped: Mutex<u64>,
}

// ---------------------------
//   Queue impl
// ---------------------------
impl Queue {
    /// A queue of at most size lines, and the end they are taken from.
    pub(crate) fn new(size: usize) -> (Self, Receiver<Line>) {
        let (sender, receiver) = sync_channel(size);
        let dropped = Mutex::new(0);
        (Self { sender, dropped }, receiver)
    }

    /// Hand over a line, never waiting: one that does not fit is counted, and the next one
    /// that does carries the count.
    pub fn send(&self, time: &str, text: &str) {
        let mut dropped = lock(&self.dropped);
        let line = Line {
            time: time.to_string(),
            text: text.to_string(),
            dropped: *dropped,
        };
        *dropped = if self.sender.try_send(line).is_ok() { 0 } else { *dropped + 1 };
    }
}

// ---------------------------
//   start
// ---------------------------
/// Start the thread that sends to destination: the queue to put the lines in. say gets a line
/// for the log when the server cannot be reached, and when it is again.
pub fn start(destination: Destination, say: impl Fn(&str) + Send + 'static) -> Queue {
    let (queue, receiver) = Queue::new(QUEUE);
    std::thread::Builder::new()
        .name("audit-syslog".into())
        .spawn(move || send_all(&destination, &receiver, &host_name(), std::process::id(), &say))
        .expect("a thread for the audit syslog");
    queue
}

// ---------------------------
//   Connection
// ---------------------------
/// An open way to the server.
enum Connection {
    /// A socket connected to it.
    Udp(UdpSocket),
    /// A TCP connection.
    Tcp(TcpStream),
    /// TLS over one, its handshake done.
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

// ---------------------------
//   Connection impl
// ---------------------------
impl Connection {
    /// Send a message.
    fn send(&mut self, message: &str) -> std::io::Result<()> {
        match self {
            Self::Udp(socket) => socket.send(message.as_bytes()).map(|_| ()),
            Self::Tcp(stream) => stream.write_all(framed(message).as_bytes()),
            Self::Tls(stream) => {
                stream.write_all(framed(message).as_bytes())?;
                stream.flush()
            }
        }
    }

    /// Whether the server still holds the connection. One it closed (it was restarted) takes a
    /// message more without a word, and that message is lost: so it is asked before each.
    fn is_open(&mut self) -> bool {
        match self {
            Self::Udp(_) => true,
            Self::Tcp(stream) => {
                let open = stream.set_nonblocking(true).is_ok() && nothing_more(stream);
                stream.set_nonblocking(false).is_ok() && open
            }
            Self::Tls(stream) => {
                let open = stream.sock.set_nonblocking(true).is_ok() && nothing_more(&mut **stream);
                stream.sock.set_nonblocking(false).is_ok() && open
            }
        }
    }
}

// ---------------------------
//   nothing_more
// ---------------------------
/// Whether a stream that does not wait is open with nothing (more) to read: what the server
/// says is of no use here, its end and a failure are.
fn nothing_more(stream: &mut impl Read) -> bool {
    let mut unused = [0u8; 1024];
    for _ in 0..MAX_READS {
        match stream.read(&mut unused) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return err.kind() == ErrorKind::WouldBlock,
        }
    }
    true
}

// ---------------------------
//   connect
// ---------------------------
/// Open a way to the server, on the first of its addresses that takes it.
fn connect(destination: &Destination) -> std::io::Result<Connection> {
    let mut failure = std::io::Error::other("the name has no address");
    for address in (destination.host.as_str(), destination.port).to_socket_addrs()? {
        match connect_to(destination, address) {
            Ok(connection) => return Ok(connection),
            Err(err) => failure = err,
        }
    }
    Err(failure)
}

// ---------------------------
//   connect_to
// ---------------------------
/// Open a way to the server at one of its addresses, TLS's handshake included.
fn connect_to(destination: &Destination, address: SocketAddr) -> std::io::Result<Connection> {
    if destination.transport == Transport::Udp {
        let socket = UdpSocket::bind(if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        socket.connect(address)?;
        return Ok(Connection::Udp(socket));
    }
    let stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    if destination.transport == Transport::Tcp {
        return Ok(Connection::Tcp(stream));
    }
    secure(stream, &destination.host, Arc::clone(&TLS_CONFIG))
}

// ---------------------------
//   secure
// ---------------------------
/// TLS over a connection to host, its certificate checked by config: once the handshake is
/// done, so that a server that is not trusted is a failed connection, not a lost line.
fn secure(stream: TcpStream, host: &str, config: Arc<rustls::ClientConfig>) -> std::io::Result<Connection> {
    let name = rustls_pki_types::ServerName::try_from(host.to_string()).map_err(std::io::Error::other)?;
    let tls = rustls::ClientConnection::new(config, name).map_err(std::io::Error::other)?;
    let mut stream = rustls::StreamOwned::new(tls, stream);
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(Connection::Tls(Box::new(stream)))
}

// ---------------------------
//   send_all
// ---------------------------
/// Send every line of the queue until it closes, connecting again after a failure: say tells
/// the log about the first one, and when the server takes the lines again.
fn send_all(destination: &Destination, queue: &Receiver<Line>, host: &str, pid: u32, say: &dyn Fn(&str)) {
    let mut connection: Option<Connection> = None;
    let mut failed_at: Option<Instant> = None;
    let mut failing = false;
    let mut lost: u64 = 0;
    for line in queue {
        lost += line.dropped;
        if connection.as_mut().is_some_and(|open| !open.is_open()) {
            connection = None;
        }
        let mut failure = None;
        if connection.is_none() && failed_at.is_none_or(|at| at.elapsed() >= RETRY_AFTER) {
            match connect(destination) {
                Ok(open) => connection = Some(open),
                Err(err) => failure = Some(err),
            }
        }
        if let Some(open) = connection.as_mut() {
            match open.send(&message(&line.time, host, pid, &line.text, lost)) {
                Ok(()) => {
                    // A datagram that went proves nothing: only a stream says that it is back.
                    if failing && !matches!(open, Connection::Udp(_)) {
                        say(&format!(
                            "The syslog server {destination} takes the audit again ({lost} lines could not be sent)"
                        ));
                        failing = false;
                    }
                    failed_at = None;
                    lost = 0;
                    continue;
                }
                Err(err) => failure = Some(err),
            }
        }
        // Not sent: the server is tried again with a line that comes RETRY_AFTER from now.
        lost += 1;
        connection = None;
        if let Some(err) = failure {
            failed_at = Some(Instant::now());
            if !failing {
                say(&format!(
                    "ERROR: the audit cannot be sent to the syslog server {destination}: {err}. The next line that goes says how many were lost"
                ));
            }
            failing = true;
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
        let line = message("2026-12-12T10:00:00Z", "node", 42, "PUT /api/v1/plans/x by \"ann\": 200", 0);
        assert_eq!(
            line,
            "<85>1 2026-12-12T10:00:00Z node quickrest 42 audit - PUT /api/v1/plans/x by \"ann\": 200"
        );
        assert_eq!(framed("<85>1 x"), "7 <85>1 x");
        let long = message("t", "h", 1, &"é".repeat(MAX_MESSAGE), 0);
        assert!(long.len() <= MAX_MESSAGE && long.ends_with('é'));
        // The lines lost are said whole, even after a text that is cut.
        let after = message("t", "h", 1, &"é".repeat(MAX_MESSAGE), 12);
        assert!(after.len() <= MAX_MESSAGE && after.ends_with("é (12 earlier audit lines could not be sent)"));
        assert!(!host_name().contains(' '));
        for text in ["udp://10.0.0.1:514", "tcp://siem.lan:601", "tls://[fd00::1]:6514"] {
            assert_eq!(Destination::parse(text).unwrap().to_string(), text);
        }
    }

    /// The next message of a stream, without the length before it.
    fn next_message(stream: &mut impl Read) -> String {
        let mut length = String::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).unwrap();
            if byte[0] == b' ' {
                break;
            }
            length.push(char::from(byte[0]));
        }
        let mut text = vec![0u8; length.parse().unwrap()];
        stream.read_exact(&mut text).unwrap();
        String::from_utf8(text).unwrap()
    }

    /// A server of 127.0.0.1 and how AUDIT_SYSLOG names it.
    fn server() -> (std::net::TcpListener, Destination) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, Destination::parse(&format!("tcp://127.0.0.1:{port}")).unwrap())
    }

    /// Wait until something is so, for a few seconds.
    fn wait_until(what: &str, mut so: impl FnMut() -> bool) {
        let begun = Instant::now();
        while !so() {
            assert!(begun.elapsed() < Duration::from_secs(10), "not in time: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The next connection to a server: neither it nor its reads are waited for for ever.
    fn taken(listener: &std::net::TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let mut came = None;
        wait_until("a connection", || {
            came = listener.accept().ok();
            came.is_some()
        });
        let (stream, _) = came.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream
    }

    /// Close a connection, and wait until the other end knows: on a busy machine that takes a
    /// moment, and a line sent meanwhile is lost without a word.
    fn close(stream: &TcpStream) {
        let port = |at: SocketAddr| format!(":{:04X}", at.port());
        let (own, other) = (port(stream.local_addr().unwrap()), port(stream.peer_addr().unwrap()));
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        wait_until("the end of a connection told", || {
            let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
            table.lines().any(|line| {
                let fields: Vec<&str> = line.split_whitespace().take(4).collect();
                // 05 (FIN_WAIT2): the other end answered that it knows.
                matches!(fields[..], [_, from, to, "05"] if from.ends_with(&own) && to.ends_with(&other))
            })
        });
    }

    #[test]
    fn sends_over_udp_and_tcp() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let queue = start(Destination::parse(&format!("udp://127.0.0.1:{port}")).unwrap(), |_| {});
        queue.send("2026-12-12T10:00:00Z", "one");
        let mut buffer = [0u8; 512];
        let size = socket.recv(&mut buffer).unwrap();
        let got = String::from_utf8_lossy(&buffer[..size]).to_string();
        assert!(
            got.starts_with("<85>1 2026-12-12T10:00:00Z ") && got.ends_with(" audit - one"),
            "{got}"
        );

        let (listener, destination) = server();
        let queue = start(destination, |_| {});
        queue.send("t1", "first");
        queue.send("t2", "second");
        drop(queue);
        let mut stream = taken(&listener);
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let first = message("t1", &host_name(), std::process::id(), "first", 0);
        assert!(text.starts_with(&framed(&first)), "{text}");
        assert!(text.ends_with(" audit - second"), "{text}");
    }

    /// The server closes the connection, as one that is restarted does: the next line goes on
    /// a new one, none is lost.
    #[test]
    fn a_connection_the_server_closed_loses_no_line() {
        let (listener, destination) = server();
        let queue = start(destination, |_| {});
        for round in 0..3 {
            queue.send("t", &format!("line {round}"));
            let mut stream = taken(&listener);
            // What a server says has no use here, and does not hide that it closed.
            stream.write_all(b"hello").unwrap();
            let got = next_message(&mut stream);
            assert!(got.ends_with(&format!(" audit - line {round}")), "{got}");
            close(&stream);
        }
    }

    #[test]
    fn a_tls_connection_the_server_closed_is_noticed() {
        let (cert, key) = crate::certs::tests::self_signed("localhost");
        let pem = crate::certs::to_pem(std::slice::from_ref(&cert));
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let (listener, destination) = server();
        let address = SocketAddr::from(([127, 0, 0, 1], destination.port));
        let config = Arc::new(config);
        // One end with a goodbye, one without.
        for goodbye in [true, false] {
            let (closed, wait) = std::sync::mpsc::channel::<()>();
            let config = Arc::clone(&config);
            let listener = listener.try_clone().unwrap();
            let peer = std::thread::spawn(move || {
                let tls = rustls::ServerConnection::new(config).unwrap();
                let mut stream = rustls::StreamOwned::new(tls, taken(&listener));
                let got = next_message(&mut stream);
                wait.recv().unwrap();
                if goodbye {
                    stream.conn.send_close_notify();
                    stream.flush().unwrap();
                }
                got
            });
            let trusted = crate::certs::client_config(&pem).unwrap();
            let stream = TcpStream::connect(address).unwrap();
            let mut open = secure(stream, "localhost", trusted).unwrap();
            assert!(open.is_open());
            open.send("over TLS").unwrap();
            assert!(open.is_open());
            closed.send(()).unwrap();
            assert_eq!(peer.join().unwrap(), "over TLS");
            wait_until(&format!("the end noticed, goodbye: {goodbye}"), || !open.is_open());
        }
        // A server whose certificate nobody signed is not a connection.
        let own = std::thread::spawn(move || {
            let mut stream = taken(&listener);
            let _ = stream.read(&mut [0u8; 1024]);
        });
        let system = Destination {
            transport: Transport::Tls,
            ..destination
        };
        assert!(connect(&system).is_err());
        own.join().unwrap();
    }

    #[test]
    fn a_handshake_that_never_ends_is_given_up() {
        let (listener, destination) = server();
        let destination = Destination {
            transport: Transport::Tls,
            ..destination
        };
        let started = Instant::now();
        assert!(connect(&destination).is_err());
        // After TIMEOUT, and not when the server gives up; a busy machine takes its time.
        assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
        drop(listener);
    }

    /// Lines of a server that is away are counted, and the log says it once; one that comes
    /// after RETRY_AFTER finds the server back.
    #[tokio::test]
    async fn counts_what_it_cannot_send() {
        // Taken, and nothing listens on it yet.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let destination = Destination::parse(&format!("tcp://{}", socket.local_addr().unwrap())).unwrap();
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&said);
        let queue = start(destination.clone(), move |text| lock(&log).push(text.to_string()));
        queue.send("t", "lost");
        queue.send("t", "also lost");
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(200)).await;
        let listener = socket.listen(8).unwrap();
        queue.send("t", "back");
        let mut text = String::new();
        let (mut stream, _) = listener.accept().await.unwrap();
        drop(queue);
        tokio::io::AsyncReadExt::read_to_string(&mut stream, &mut text).await.unwrap();
        assert!(
            text.ends_with(" audit - back (2 earlier audit lines could not be sent)"),
            "{text}"
        );
        let said = lock(&said).clone();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(
            said[0].starts_with(&format!(
                "ERROR: the audit cannot be sent to the syslog server {destination}: "
            )),
            "{said:?}"
        );
        assert_eq!(
            said[1],
            format!("The syslog server {destination} takes the audit again (2 lines could not be sent)")
        );
        assert!(connect(&Destination::parse("tls://127.0.0.1:1").unwrap()).is_err());
    }

    /// A queue that is full: what does not fit is counted by the next line that does.
    #[test]
    fn counts_what_does_not_fit() {
        let (queue, waiting) = Queue::new(2);
        for n in 1..=5 {
            queue.send("t", &format!("line {n}"));
        }
        let first = waiting.recv().unwrap();
        assert_eq!((first.text.as_str(), first.dropped), ("line 1", 0));
        queue.send("t", "line 6");
        queue.send("t", "line 7");
        drop(queue);
        let (listener, destination) = server();
        let sent = std::thread::spawn(move || send_all(&destination, &waiting, "h", 1, &|_| {}));
        let mut stream = taken(&listener);
        assert!(next_message(&mut stream).ends_with(" audit - line 2"));
        let got = next_message(&mut stream);
        assert!(
            got.ends_with(" audit - line 6 (3 earlier audit lines could not be sent)"),
            "{got}"
        );
        sent.join().unwrap();
    }
}
