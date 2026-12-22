//! HTTPS for the web UI: the certificate, and one port that answers both HTTPS and plain HTTP.
//!
//! With ENABLE_TLS the web UI speaks TLS with TLS_CERT and TLS_KEY, or with a self-signed
//! certificate made at the first start in /config/web/tls (rcgen, in process: no program
//! is run). The port stays the same: a container publishes one port, and a browser that
//! still asks for http:// must get an answer, not a broken connection. So the listener
//! looks at the first byte of each connection: 0x16 opens a TLS handshake, anything else is
//! plain HTTP. Both go to the same router; with FORCE_HTTPS the gateway moves plain HTTP to
//! HTTPS.
//!
//! Before a byte is read, an address outside WEBUI_ALLOW is closed, and at most
//! MAX_CONNECTIONS_PER_ADDRESS connections of one address, MAX_CONNECTIONS in all, are open:
//! a client that opens thousands of silent connections is cut off before it runs the
//! gateway out of file descriptors. The headers of each request must come whole within
//! REQUEST_TIMEOUT of when the connection waits for them; the gateway reads bodies with a
//! deadline of its own.

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::procs::lock;
use crate::storage::write_atomic;

/// The folder of the self-signed pair, in the gateway's folder.
pub const TLS_DIR: &str = "tls";
/// The certificate.
pub const CERT_FILE: &str = "cert.pem";
/// The key.
pub const KEY_FILE: &str = "key.pem";
/// How long a self-signed certificate is valid.
pub const CERT_DAYS: i64 = 3650;
/// A certificate or key file larger than this is not one.
const MAX_PEM: u64 = 1024 * 1024;
/// The first byte of a TLS record that carries a handshake (the ClientHello).
pub const TLS_HANDSHAKE: u8 = 0x16;
/// A connection that sends nothing for this long is closed before it is told apart.
pub const SNIFF_TIMEOUT: Duration = Duration::from_secs(10);
/// The TLS handshake must end within this.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// The headers of a request must come whole within this.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Open connections of one address at most.
pub const MAX_CONNECTIONS_PER_ADDRESS: usize = 64;
/// Open connections in all at most.
pub const MAX_CONNECTIONS: usize = 512;

// ---------------------------
//   make_certificate
// ---------------------------
/// Make a self-signed certificate for this host, valid CERT_DAYS (ECDSA P-256). Blocking.
///
/// The names are the host name, localhost and 127.0.0.1; a browser warns once for a
/// self-signed certificate whatever its names, and the user can replace it with TLS_CERT
/// and TLS_KEY.
pub fn make_certificate(cert: &Path, key: &Path) -> Result<(), String> {
    let host = nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".into());
    let mut names = vec![host.clone(), "localhost".to_string(), "127.0.0.1".to_string()];
    names.dedup();
    let mut params = rcgen::CertificateParams::new(names).map_err(|err| format!("cannot make a certificate: {err}"))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, host);
    let (year, month, day) = crate::clock::utc_ymd(0);
    params.not_before = rcgen::date_time_ymd(year, month, day);
    let (year, month, day) = crate::clock::utc_ymd(CERT_DAYS);
    params.not_after = rcgen::date_time_ymd(year, month, day);
    let pair = rcgen::KeyPair::generate().map_err(|err| format!("cannot make a key: {err}"))?;
    let signed = params
        .self_signed(&pair)
        .map_err(|err| format!("cannot make a certificate: {err}"))?;
    if let Some(folder) = cert.parent() {
        fs::create_dir_all(folder).map_err(|err| format!("cannot make {}: {err}", folder.display()))?;
    }
    // The key first, mode 0600: a certificate is never left without its key.
    write_atomic(key, pair.serialize_pem().as_bytes()).map_err(|err| format!("cannot write {}: {err}", key.display()))?;
    write_atomic(cert, signed.pem().as_bytes()).map_err(|err| format!("cannot write {}: {err}", cert.display()))
}

// ---------------------------
//   read_pem
// ---------------------------
/// A PEM file, at most MAX_PEM bytes (links are followed: a certificate is often one).
fn read_pem(path: &Path) -> Result<Vec<u8>, String> {
    let size = fs::metadata(path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?
        .len();
    if size > MAX_PEM {
        return Err(format!("{} is larger than {MAX_PEM} bytes", path.display()));
    }
    fs::read(path).map_err(|err| format!("cannot read {}: {err}", path.display()))
}

// ---------------------------
//   server_config
// ---------------------------
/// The TLS configuration: the given certificate and key, or the self-signed pair of web_dir/tls (made when missing). Blocking.
pub fn server_config(web_dir: &Path, cert: &str, key: &str) -> Result<Arc<ServerConfig>, String> {
    if cert.is_empty() != key.is_empty() {
        return Err("set both TLS_CERT and TLS_KEY, or neither".into());
    }
    let (cert_path, key_path) = if cert.is_empty() {
        let folder = web_dir.join(TLS_DIR);
        let pair = (folder.join(CERT_FILE), folder.join(KEY_FILE));
        if !pair.0.exists() || !pair.1.exists() {
            make_certificate(&pair.0, &pair.1)?;
        }
        pair
    } else {
        (Path::new(cert).to_path_buf(), Path::new(key).to_path_buf())
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&read_pem(&cert_path)?)
        .collect::<Result<_, _>>()
        .map_err(|err| format!("cannot read {}: {err}", cert_path.display()))?;
    if chain.is_empty() {
        return Err(format!("{} holds no certificate", cert_path.display()));
    }
    let private = PrivateKeyDer::from_pem_slice(&read_pem(&key_path)?)
        .map_err(|err| format!("cannot read {}: {err}", key_path.display()))?;
    // TLS 1.2 and 1.3 only, with aws-lc-rs (post-quantum key exchange first).
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("TLS: {err}"))?
        .with_no_client_auth()
        .with_single_cert(chain, private)
        .map_err(|err| format!("cannot load {} and {}: {err}", cert_path.display(), key_path.display()))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

// ---------------------------
//   ClientInfo
// ---------------------------
/// Who is at the other end of a connection: put in every request's extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientInfo {
    /// The client's address (an IPv4 address mapped in IPv6 is the IPv4 one).
    pub addr: IpAddr,
    /// Whether the connection is TLS.
    pub secure: bool,
}

// ---------------------------
//   canonical
// ---------------------------
/// An address written one way: an IPv4 address mapped in IPv6 (a dual-stack socket) is the IPv4 one.
pub fn canonical(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(addr, IpAddr::V4),
        IpAddr::V4(_) => addr,
    }
}

// ---------------------------
//   Places
// ---------------------------
/// The open connections of each address.
#[derive(Default)]
pub struct Places {
    /// Per address.
    open: Mutex<HashMap<IpAddr, usize>>,
}

// ---------------------------
//   Places impl
// ---------------------------
impl Places {
    /// A place for a new connection of addr; None when it or all of them are at their limit.
    /// An address many people come from (a trusted proxy) has no limit of its own.
    pub fn take(self: &Arc<Self>, addr: IpAddr, many: bool) -> Option<Place> {
        let mut open = lock(&self.open);
        let total: usize = open.values().sum();
        let mine = open.get(&addr).copied().unwrap_or(0);
        if (mine >= MAX_CONNECTIONS_PER_ADDRESS && !many) || total >= MAX_CONNECTIONS {
            return None;
        }
        open.insert(addr, mine + 1);
        Some(Place {
            places: Arc::clone(self),
            addr,
        })
    }

    /// How many connections are open now.
    pub fn count(&self) -> usize {
        lock(&self.open).values().sum()
    }
}

// ---------------------------
//   Place
// ---------------------------
/// A connection's place: given back when dropped.
pub struct Place {
    /// Where it was taken.
    places: Arc<Places>,
    /// Whose it is.
    addr: IpAddr,
}

// ---------------------------
//   Place Drop
// ---------------------------
impl Drop for Place {
    /// Give the place back.
    fn drop(&mut self) {
        let mut open = lock(&self.places.open);
        match open.get(&self.addr).copied() {
            Some(n) if n > 1 => {
                open.insert(self.addr, n - 1);
            }
            _ => {
                open.remove(&self.addr);
            }
        }
    }
}

// ---------------------------
//   Admission
// ---------------------------
/// What an address that connects may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// Nothing: the connection is closed at once.
    Refused,
    /// Connect, as one client: its open connections are counted.
    Client,
    /// Connect, as a trusted proxy with many people behind its address: only the total is counted.
    Proxy,
}

/// Decides whether an address may connect at all, and as what.
pub type Admit = Arc<dyn Fn(IpAddr) -> Admission + Send + Sync>;

// ---------------------------
//   serve
// ---------------------------
/// Accept on listener until stop is cancelled; each connection goes to router over TLS or not, by its first byte.
pub async fn serve(
    listener: TcpListener,
    tls: Option<Arc<ServerConfig>>,
    admit: Admit,
    router: Router,
    stop: CancellationToken,
) {
    let places = Arc::new(Places::default());
    let acceptor = tls.map(TlsAcceptor::from);
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = stop.cancelled() => return,
        };
        let Ok((stream, peer)) = accepted else {
            // Out of file descriptors, for example: try again.
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        let addr = canonical(peer.ip());
        let admission = admit(addr);
        if admission == Admission::Refused {
            continue;
        }
        let Some(place) = places.take(addr, admission == Admission::Proxy) else {
            continue;
        };
        let (acceptor, router, stop) = (acceptor.clone(), router.clone(), stop.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = connection(stream, peer, acceptor, router, place) => {}
                () = stop.cancelled() => {}
            }
        });
    }
}

// ---------------------------
//   connection
// ---------------------------
/// Tell one connection apart by its first byte, then serve its requests; the place is given back at its end.
async fn connection(stream: TcpStream, peer: SocketAddr, acceptor: Option<TlsAcceptor>, router: Router, place: Place) {
    let mut first = [0u8; 1];
    match tokio::time::timeout(SNIFF_TIMEOUT, stream.peek(&mut first)).await {
        Ok(Ok(1)) => {}
        _ => return,
    }
    let addr = canonical(peer.ip());
    match acceptor.filter(|_| first[0] == TLS_HANDSHAKE) {
        Some(acceptor) => {
            // A browser that refuses the certificate ends here.
            if let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                http(TokioIo::new(tls), ClientInfo { addr, secure: true }, router).await;
            }
        }
        None => http(TokioIo::new(stream), ClientInfo { addr, secure: false }, router).await,
    }
    drop(place);
}

// ---------------------------
//   http
// ---------------------------
/// Serve the HTTP/1.1 requests of a connection with router.
async fn http<I>(io: I, info: ClientInfo, router: Router)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |request: hyper::Request<Incoming>| {
        let mut request = request.map(Body::new);
        request.extensions_mut().insert(info);
        router.clone().oneshot(request)
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(REQUEST_TIMEOUT)
        .max_buf_size(64 * 1024)
        .serve_connection(io, service)
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn makes_and_loads_a_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let config = server_config(dir.path(), "", "").unwrap();
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
        let key = dir.path().join(TLS_DIR).join(KEY_FILE);
        assert_eq!(fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
        // Made once: the same pair at the next start.
        let before = fs::read(&key).unwrap();
        server_config(dir.path(), "", "").unwrap();
        assert_eq!(fs::read(&key).unwrap(), before);
        let cert = dir.path().join(TLS_DIR).join(CERT_FILE);
        let (c, k) = (cert.to_str().unwrap(), key.to_str().unwrap());
        assert!(server_config(dir.path(), c, k).is_ok());
        assert!(server_config(dir.path(), c, "").unwrap_err().contains("both"));
        assert!(server_config(dir.path(), c, c).unwrap_err().contains("cannot read"));
        assert!(
            server_config(dir.path(), "/nonexistent/c", "/nonexistent/k")
                .unwrap_err()
                .contains("cannot read")
        );
        let empty = dir.path().join("empty.pem");
        fs::write(&empty, "").unwrap();
        assert!(
            server_config(dir.path(), empty.to_str().unwrap(), k)
                .unwrap_err()
                .contains("no certificate")
        );
    }

    #[test]
    fn counts_places() {
        let places = Arc::new(Places::default());
        let a = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let held: Vec<Place> = (0..MAX_CONNECTIONS_PER_ADDRESS)
            .map(|_| places.take(a, false).unwrap())
            .collect();
        assert!(places.take(a, false).is_none());
        assert_eq!(places.count(), MAX_CONNECTIONS_PER_ADDRESS);
        // A trusted proxy has many people behind its address: only the total limits it.
        let more = places.take(a, true).unwrap();
        assert_eq!(places.count(), MAX_CONNECTIONS_PER_ADDRESS + 1);
        drop(more);
        drop(held);
        assert_eq!(places.count(), 0);
        let mapped = IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped());
        assert_eq!(canonical(mapped), a);
        assert_eq!(canonical(IpAddr::V6(Ipv6Addr::LOCALHOST)), IpAddr::V6(Ipv6Addr::LOCALHOST));
    }

    /// A raw request to port, over TLS or not; the answer as text.
    async fn ask(port: u16, tls: bool) -> String {
        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let request = b"GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let mut answer = Vec::new();
        if tls {
            #[derive(Debug)]
            struct AnyCert;
            impl rustls::client::danger::ServerCertVerifier for AnyCert {
                fn verify_server_cert(
                    &self,
                    _: &CertificateDer<'_>,
                    _: &[CertificateDer<'_>],
                    _: &rustls_pki_types::ServerName<'_>,
                    _: &[u8],
                    _: rustls_pki_types::UnixTime,
                ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
                    Ok(rustls::client::danger::ServerCertVerified::assertion())
                }
                fn verify_tls12_signature(
                    &self,
                    _: &[u8],
                    _: &CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
                }
                fn verify_tls13_signature(
                    &self,
                    _: &[u8],
                    _: &CertificateDer<'_>,
                    _: &rustls::DigitallySignedStruct,
                ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
                }
                fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                    rustls::crypto::aws_lc_rs::default_provider()
                        .signature_verification_algorithms
                        .supported_schemes()
                }
            }
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AnyCert))
                .with_no_client_auth();
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            let mut tls = connector
                .connect(rustls_pki_types::ServerName::try_from("localhost").unwrap(), stream)
                .await
                .unwrap();
            tls.write_all(request).await.unwrap();
            let _ = tls.read_to_end(&mut answer).await;
        } else {
            let mut stream = stream;
            stream.write_all(request).await.unwrap();
            let _ = stream.read_to_end(&mut answer).await;
        }
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[tokio::test]
    async fn one_port_for_both() {
        let dir = tempfile::tempdir().unwrap();
        let config = server_config(dir.path(), "", "").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = Router::new().route(
            "/who",
            get(|axum::Extension(info): axum::Extension<ClientInfo>| async move { format!("secure={}", info.secure) }),
        );
        let stop = CancellationToken::new();
        let admit: Admit = Arc::new(|_| Admission::Client);
        tokio::spawn(serve(listener, Some(config), admit, router.clone(), stop.clone()));
        assert!(ask(port, false).await.ends_with("secure=false"));
        assert!(ask(port, true).await.ends_with("secure=true"));
        stop.cancel();
        // Refused addresses are closed at once, without an answer.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refuse: Admit = Arc::new(|_| Admission::Refused);
        let stop = CancellationToken::new();
        tokio::spawn(serve(listener, None, refuse, router, stop.clone()));
        assert_eq!(ask(port, false).await, "");
        stop.cancel();
    }
}
