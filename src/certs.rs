//! Certificates of a storage: the certificate authority (or the self-signed certificate) of a
//! REST server, or of a server reached through rclone, that the system does not trust.
//!
//! The page sends PEM text (pasted, read from a file, or taken from the server after the user
//! checked its fingerprint); only CERTIFICATE blocks are kept, never a key. Each storage's
//! certificates are written to certs/<id>.pem in the configuration folder, given to restic with
//! --cacert and to rclone with RCLONE_CA_CERT. Both then trust only the files given, so the
//! system's bundle is always given too: a certificate added never takes away the public ones.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::Storage;

/// The most PEM text a storage keeps.
pub const MAX_PEM: usize = 64 * 1024;
/// The most certificates a storage keeps.
pub const MAX_CERTS: usize = 10;
/// The folder of the files, in the configuration folder.
pub const CERTS_DIR: &str = "certs";
/// How long the TLS handshake that takes or checks a server's certificate may take, once
/// connected (the connection has the limit of reach::Server::connect).
const TIMEOUT: Duration = Duration::from_secs(10);
/// Where the system's bundle of certificate authorities is, the first found (as Go looks).
const SYSTEM_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];
/// The object identifier of a common name (2.5.4.3), DER.
const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
/// The object identifier of an organization (2.5.4.10), DER.
const OID_O: &[u8] = &[0x55, 0x04, 0x0a];

// ---------------------------
//   CertInfo
// ---------------------------
/// What the page shows of a certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CertInfo {
    /// The subject's common name (or organization).
    pub subject: String,
    /// The issuer's common name (or organization).
    pub issuer: String,
    /// When it stops being valid, Unix seconds; 0 when it cannot be read.
    pub not_after: i64,
    /// The SHA-256 of the certificate, as pairs of hexadecimal digits with ':'.
    pub sha256: String,
    /// It signs itself (a self-signed certificate or a root authority).
    pub self_signed: bool,
}

// ---------------------------
//   parse
// ---------------------------
/// The certificates of PEM text, or the code of its problem: cert_invalid (no certificate, or
/// a block that cannot be read), cert_key (a private key: never kept), cert_too_many, cert_too_long.
pub fn parse(pem: &str) -> Result<Vec<CertificateDer<'static>>, &'static str> {
    if pem.len() > MAX_PEM {
        return Err("cert_too_long");
    }
    if pem.contains("PRIVATE KEY") {
        return Err("cert_key");
    }
    // Every block is a certificate: anything else is refused, not left out unseen.
    if pem
        .lines()
        .filter(|line| line.trim_start().starts_with("-----BEGIN "))
        .any(|line| line.trim() != "-----BEGIN CERTIFICATE-----")
    {
        return Err("cert_invalid");
    }
    let mut certs = Vec::new();
    for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
        let cert = cert.map_err(|_| "cert_invalid")?;
        if read(&cert).is_none() {
            return Err("cert_invalid");
        }
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err("cert_invalid");
    }
    if certs.len() > MAX_CERTS {
        return Err("cert_too_many");
    }
    Ok(certs)
}

// ---------------------------
//   to_pem
// ---------------------------
/// Certificates as PEM text, 64 characters a line: what a storage keeps.
pub fn to_pem(certs: &[CertificateDer<'_>]) -> String {
    let mut text = String::new();
    for cert in certs {
        let encoded = base64::engine::general_purpose::STANDARD.encode(cert.as_ref());
        text.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in encoded.as_bytes().chunks(64) {
            text.push_str(&String::from_utf8_lossy(line));
            text.push('\n');
        }
        text.push_str("-----END CERTIFICATE-----\n");
    }
    text
}

// ---------------------------
//   describe
// ---------------------------
/// What the page shows of each certificate of PEM text (none when it cannot be read).
pub fn describe(pem: &str) -> Vec<CertInfo> {
    parse(pem)
        .map(|certs| certs.iter().filter_map(|c| read(c)).collect())
        .unwrap_or_default()
}

// ---------------------------
//   fingerprint
// ---------------------------
/// The SHA-256 of a certificate, as AA:BB:...
pub fn fingerprint(cert: &[u8]) -> String {
    let mut text = String::new();
    for (i, byte) in Sha256::digest(cert).iter().enumerate() {
        if i > 0 {
            text.push(':');
        }
        let _ = write!(text, "{byte:02X}");
    }
    text
}

// ---------------------------
//   der
// ---------------------------
/// One DER element of data: its tag, its content and what follows it.
fn der(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let length = rest[..count].iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
        (length, &rest[count..])
    };
    if rest.len() < length {
        return None;
    }
    Some((tag, &rest[..length], &rest[length..]))
}

// ---------------------------
//   read
// ---------------------------
/// The subject, issuer and end of a certificate (X.509, DER), with its fingerprint.
fn read(cert: &[u8]) -> Option<CertInfo> {
    let (0x30, body, _) = der(cert)? else { return None };
    let (0x30, tbs, _) = der(body)? else { return None };
    let mut rest = tbs;
    // [0] version, when there is one.
    if rest.first() == Some(&0xa0) {
        rest = der(rest)?.2;
    }
    let (_serial, _, rest) = der(rest)?;
    let (_algorithm, _, rest) = der(rest)?;
    let (0x30, issuer, rest) = der(rest)? else { return None };
    let (0x30, validity, rest) = der(rest)? else { return None };
    let (0x30, subject, _) = der(rest)? else { return None };
    let (_, _, after) = der(validity)?;
    let (tag, end, _) = der(after)?;
    Some(CertInfo {
        subject: name_of(subject),
        issuer: name_of(issuer),
        not_after: time_of(tag, end).unwrap_or(0),
        sha256: fingerprint(cert),
        self_signed: subject == issuer,
    })
}

/// The common name of an X.509 name (else its organization, else "").
fn name_of(name: &[u8]) -> String {
    let (mut common, mut organization) = (None, None);
    let mut sets = name;
    while let Some((_, set, next)) = der(sets) {
        sets = next;
        let mut pairs = set;
        while let Some((_, pair, next)) = der(pairs) {
            pairs = next;
            let Some((0x06, oid, value)) = der(pair) else { continue };
            let Some((_, text, _)) = der(value) else { continue };
            let text = String::from_utf8_lossy(text).into_owned();
            if oid == OID_CN {
                common = Some(text);
            } else if oid == OID_O {
                organization = Some(text);
            }
        }
    }
    common.or(organization).unwrap_or_default()
}

/// Unix seconds of an X.509 time: UTCTime (tag 0x17) or GeneralizedTime (0x18), in UTC.
fn time_of(tag: u8, value: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(value).ok()?.strip_suffix('Z')?;
    let full = match tag {
        // Two digits of year: 50 and over are 19xx (RFC 5280).
        0x17 if text.len() == 12 => format!("{}{text}", if text.get(..2)? >= "50" { "19" } else { "20" }),
        0x18 if text.len() == 14 => text.to_string(),
        _ => return None,
    };
    crate::clock::parse_utc_digits(&full)
}

// ---------------------------
//   file_of
// ---------------------------
/// The file of a storage's certificates in the configuration folder dir.
pub fn file_of(dir: &Path, storage: &str) -> PathBuf {
    dir.join(CERTS_DIR).join(format!("{storage}.pem"))
}

// ---------------------------
//   system_bundle
// ---------------------------
/// The system's bundle of certificate authorities: SSL_CERT_FILE when it is set, else the first
/// of SYSTEM_BUNDLES there is; None when there is none.
pub fn system_bundle() -> Option<String> {
    std::env::var("SSL_CERT_FILE")
        .ok()
        .filter(|f| !f.is_empty() && Path::new(f).is_file())
        .or_else(|| {
            SYSTEM_BUNDLES
                .iter()
                .find(|f| Path::new(f).is_file())
                .map(|f| (*f).to_string())
        })
}

// ---------------------------
//   write_all
// ---------------------------
/// Write the file of each storage with certificates, and remove the others (blocking).
pub fn write_all(dir: &Path, storages: &[Storage]) -> std::io::Result<()> {
    let folder = dir.join(CERTS_DIR);
    let wanted: Vec<&Storage> = storages.iter().filter(|s| !s.ca_cert.is_empty()).collect();
    if wanted.is_empty() && !folder.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&folder)?;
    for storage in &wanted {
        let path = file_of(dir, &storage.id);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(storage.ca_cert.as_str()) {
            crate::storage::write_atomic(&path, storage.ca_cert.as_bytes())?;
        }
    }
    for entry in std::fs::read_dir(&folder)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kept = name.strip_suffix(".pem").is_some_and(|id| wanted.iter().any(|s| s.id == id));
        if !kept {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

// ---------------------------
//   Recorder
// ---------------------------
/// A verifier that trusts any certificate and keeps the chain the server shows: only to show it
/// to the user, who compares its fingerprint before trusting it. Signatures are still checked,
/// so the server holds the key of the certificate it shows.
#[derive(Debug)]
struct Recorder {
    /// The chain shown: the server's certificate first.
    chain: Mutex<Vec<CertificateDer<'static>>>,
    /// The signature algorithms.
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Recorder {
    /// Keep the chain; trust it, for this handshake only.
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let chain = std::iter::once(end_entity)
            .chain(intermediates)
            .map(|c| c.clone().into_owned())
            .collect();
        *self.chain.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = chain;
        Ok(ServerCertVerified::assertion())
    }

    /// A TLS 1.2 signature, checked.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// A TLS 1.3 signature, checked.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// The schemes the provider checks.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

// ---------------------------
//   PinnedVerifier
// ---------------------------
/// The system's authorities and the storage's certificates, as restic and rclone (Go) trust
/// them: also a server whose own certificate is one of the storage's, for its name and not
/// ended, even when it says it is an authority (as `openssl req -x509` makes it), which the
/// usual check refuses.
#[derive(Debug)]
struct PinnedVerifier {
    /// The usual check, with the storage's certificates as authorities.
    usual: Arc<rustls::client::WebPkiServerVerifier>,
    /// The storage's certificates.
    certs: Vec<CertificateDer<'static>>,
    /// The signature algorithms.
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    /// The usual check; else the server's certificate is one of the storage's, for its name, not ended.
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let refused = match self
            .usual
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Ok(verified) => return Ok(verified),
            Err(err) => err,
        };
        if !self.certs.iter().any(|c| c.as_ref() == end_entity.as_ref()) {
            return Err(refused);
        }
        let named = webpki::EndEntityCert::try_from(end_entity)
            .is_ok_and(|cert| cert.verify_is_valid_for_subject_name(server_name).is_ok());
        let current = read(end_entity).is_some_and(|info| info.not_after > i64::try_from(now.as_secs()).unwrap_or(i64::MAX));
        if named && current {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(refused)
        }
    }

    /// A TLS 1.2 signature, checked.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// A TLS 1.3 signature, checked.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// The schemes the provider checks.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

// ---------------------------
//   host_and_port
// ---------------------------
/// The host and port of an https address, or the code of its problem (cert_needs_https).
fn host_and_port(address: &str) -> Result<(String, u16), &'static str> {
    let url = url::Url::parse(address).map_err(|_| "location_invalid")?;
    if url.scheme() != "https" {
        return Err("cert_needs_https");
    }
    let host = url.host_str().ok_or("location_invalid")?.trim_matches(['[', ']']).to_string();
    Ok((host, url.port_or_known_default().unwrap_or(443)))
}

// ---------------------------
//   handshake
// ---------------------------
/// Make a TLS handshake with the server of address under config: the code and text of its
/// failure (that of reach::Server::connect when there is no connection).
async fn handshake(address: &str, config: Arc<rustls::ClientConfig>) -> Result<(), (String, String)> {
    let (host, port) = host_and_port(address).map_err(|code| (code.to_string(), String::new()))?;
    let name = ServerName::try_from(host.clone()).map_err(|_| ("location_invalid".to_string(), String::new()))?;
    let server = crate::reach::Server { https: true, host, port };
    let opened = server.connect().await?;
    let work = tokio_rustls::TlsConnector::from(config).connect(name, opened.stream);
    match tokio::time::timeout(TIMEOUT, work).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => {
            let text = err.to_string();
            let code = if text.contains("certificate") {
                "cert_untrusted"
            } else {
                "tls_failed"
            };
            Err((code.to_string(), text))
        }
        Err(_) => Err(("test_timeout".into(), String::new())),
    }
}

// ---------------------------
//   fetch
// ---------------------------
/// The chain of certificates an https server shows, as PEM text: for the user to check its
/// fingerprint, then trust it. The code and text of the failure when there is none.
pub async fn fetch(address: &str) -> Result<String, (String, String)> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let recorder = Arc::new(Recorder {
        chain: Mutex::new(Vec::new()),
        provider: Arc::clone(&provider),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| ("tls_failed".to_string(), err.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::clone(&recorder) as Arc<dyn ServerCertVerifier>)
        .with_no_client_auth();
    handshake(address, Arc::new(config)).await?;
    let chain = recorder
        .chain
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let kept: Vec<CertificateDer<'static>> = chain.into_iter().take(MAX_CERTS).collect();
    if kept.is_empty() {
        return Err(("cert_invalid".into(), String::new()));
    }
    Ok(to_pem(&kept))
}

// ---------------------------
//   check
// ---------------------------
/// Make a TLS handshake with the server of address, trusting the system's authorities and the
/// certificates of pem as restic does (PinnedVerifier): the code and text of the failure
/// (cert_untrusted when the server's certificate is not trusted, or not for its name).
pub async fn check(address: &str, pem: &str) -> Result<(), (String, String)> {
    handshake(address, client_config(pem)?).await
}

// ---------------------------
//   client_config
// ---------------------------
/// A TLS client that trusts what restic would: the system's authorities, and a server whose
/// own certificate is one of pem (PinnedVerifier). The code and text of its failure.
pub fn client_config(pem: &str) -> Result<Arc<rustls::ClientConfig>, (String, String)> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    let pinned = parse(pem).unwrap_or_default();
    for cert in &pinned {
        let _ = roots.add(cert.clone());
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let usual = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
        .build()
        .map_err(|err| ("tls_failed".to_string(), err.to_string()))?;
    let verifier = Arc::new(PinnedVerifier {
        usual,
        certs: pinned,
        provider: Arc::clone(&provider),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| ("tls_failed".to_string(), err.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A self-signed certificate for name and its key (DER).
    pub(crate) fn self_signed(name: &str) -> (CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>) {
        made(name, false, 2040)
    }

    /// A self-signed certificate for name, an authority or not, ending on Jan 2 of year.
    fn made(name: &str, authority: bool, year: i32) -> (CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>) {
        let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).unwrap();
        if authority {
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        }
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.distinguished_name.push(rcgen::DnType::CommonName, "Test server");
        params.distinguished_name.push(rcgen::DnType::OrganizationName, "Home");
        params.not_after = rcgen::date_time_ymd(year, 1, 2);
        let pair = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&pair).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::try_from(pair.serialize_der()).unwrap();
        (cert.der().clone(), key)
    }

    /// An https server on localhost with cert: its address; it answers one handshake at a time.
    pub(crate) async fn server(cert: CertificateDer<'static>, key: rustls::pki_types::PrivateKeyDer<'static>) -> String {
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let _ = acceptor.accept(stream).await;
            }
        });
        format!("https://localhost:{port}/")
    }

    #[test]
    fn parse_and_describe() {
        let (cert, _) = self_signed("localhost");
        let pem = to_pem(std::slice::from_ref(&cert));
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(pem.lines().all(|l| l.len() <= 64 || l.starts_with("-----")));
        assert_eq!(parse(&pem).unwrap(), vec![cert.clone()]);
        // Text around the blocks (as a file of openssl has) is left out of what is kept.
        assert_eq!(parse(&format!("subject=CN = x\n{pem}\n")).unwrap().len(), 1);
        let info = describe(&pem);
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].subject, "Test server");
        assert_eq!(info[0].issuer, "Test server");
        assert!(info[0].self_signed);
        assert_eq!(info[0].not_after, 2_209_075_200); // 2040-01-02 00:00:00 UTC
        assert_eq!(info[0].sha256, fingerprint(&cert));
        assert_eq!(info[0].sha256.len(), 32 * 3 - 1);

        assert_eq!(parse(""), Err("cert_invalid"));
        assert_eq!(parse("hello"), Err("cert_invalid"));
        assert_eq!(
            parse("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"),
            Err("cert_invalid")
        );
        assert_eq!(
            parse(&format!("{pem}-----BEGIN PRIVATE KEY-----\nAA\n-----END PRIVATE KEY-----\n")),
            Err("cert_key")
        );
        assert_eq!(
            parse(&format!("{pem}-----BEGIN X509 CRL-----\nAA\n-----END X509 CRL-----\n")),
            Err("cert_invalid")
        );
        assert_eq!(parse(&pem.repeat(MAX_CERTS + 1)), Err("cert_too_many"));
        assert_eq!(parse(&"x".repeat(MAX_PEM + 1)), Err("cert_too_long"));
        assert!(describe("nothing").is_empty());
    }

    #[test]
    fn der_and_times() {
        assert_eq!(der(&[0x30, 0x02, 1, 2, 9]), Some((0x30, &[1u8, 2][..], &[9u8][..])));
        assert_eq!(der(&[0x30, 0x81, 0x01, 7]), Some((0x30, &[7u8][..], &[][..])));
        assert_eq!(der(&[0x30, 0x05, 1]), None);
        assert_eq!(der(&[0x30, 0x80]), None);
        assert_eq!(der(&[0x30, 0x85, 1, 1, 1, 1, 1]), None);
        assert_eq!(der(&[0x30]), None);
        assert_eq!(time_of(0x17, b"700101000000Z"), Some(0));
        assert_eq!(time_of(0x17, b"000101000000Z"), Some(946_684_800));
        assert_eq!(time_of(0x18, b"20000101000000Z"), Some(946_684_800));
        assert_eq!(time_of(0x18, b"2000010100000Z"), None);
        assert_eq!(time_of(0x17, b"700101000000"), None);
        // A server may write there what it likes, a letter of three bytes across the year too.
        assert_eq!(time_of(0x17, "1€01000000Z".as_bytes()), None);
        assert_eq!(time_of(0x02, b"700101000000Z"), None);
        assert!(read(&[0x30, 0x00]).is_none());
        assert!(name_of(&[0x31, 0x00]).is_empty());
    }

    #[test]
    fn write_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let make = |id: &str| {
            let data = serde_json::json!({"name": "Nas", "kind": "rest", "location": "https://nas.lan/"});
            crate::config::storage_from_json(&data, id, None).unwrap()
        };
        let mut a = make("aaaaaaaa");
        a.ca_cert = "A\n".into();
        let b = make("bbbbbbbb");
        // Nothing to write, no folder made.
        write_all(dir.path(), std::slice::from_ref(&b)).unwrap();
        assert!(!dir.path().join(CERTS_DIR).exists());
        std::fs::create_dir_all(dir.path().join(CERTS_DIR)).unwrap();
        std::fs::write(file_of(dir.path(), "zzzzzzzz"), "old").unwrap();
        write_all(dir.path(), &[a.clone(), b.clone()]).unwrap();
        assert_eq!(std::fs::read_to_string(file_of(dir.path(), "aaaaaaaa")).unwrap(), "A\n");
        assert!(!file_of(dir.path(), "bbbbbbbb").exists());
        assert!(!file_of(dir.path(), "zzzzzzzz").exists());
        // Unchanged: not written again; removed with its storage.
        write_all(dir.path(), std::slice::from_ref(&a)).unwrap();
        write_all(dir.path(), &[b]).unwrap();
        assert!(!file_of(dir.path(), "aaaaaaaa").exists());
        assert!(system_bundle().is_none_or(|f| Path::new(&f).is_file()));
    }

    /// The certificate of a server behind a proxy is the server's own, whose name the proxy alone may know.
    #[tokio::test]
    async fn a_certificate_through_a_proxy() {
        use crate::proxy::tests::{https_behind, within};
        let (proxy, pem, asked) = https_behind("backup.invalid", serde_json::json!({})).await;
        let proxies = [("HTTPS_PROXY", proxy.as_str())];
        let address = "https://backup.invalid:8443/";
        assert_eq!(within(&proxies, fetch(address)).await.unwrap(), pem);
        within(&proxies, check(address, &pem)).await.unwrap();
        assert_eq!(within(&proxies, check(address, "")).await.unwrap_err().0, "cert_untrusted");
        assert_eq!(*asked.lock().unwrap(), ["CONNECT backup.invalid:8443 HTTP/1.1"; 3]);
        assert_eq!(check(address, &pem).await.unwrap_err().0, crate::reach::HOST_UNKNOWN);
    }

    #[tokio::test]
    async fn fetch_and_check() {
        let (cert, key) = self_signed("localhost");
        let address = server(cert.clone(), key).await;
        // Not trusted by the system; trusted once its certificate is given.
        let (code, text) = check(&address, "").await.unwrap_err();
        assert_eq!(code, "cert_untrusted", "{text}");
        let pem = fetch(&address).await.unwrap();
        assert_eq!(parse(&pem).unwrap(), vec![cert]);
        check(&address, &pem).await.unwrap();
        // Another server's certificate does not make it trusted.
        let (other, _) = self_signed("localhost");
        assert_eq!(check(&address, &to_pem(&[other])).await.unwrap_err().0, "cert_untrusted");
        // Given for another name, it does not hold.
        let (named, key) = self_signed("nas.example");
        let address = server(named.clone(), key).await;
        assert_eq!(check(&address, &to_pem(&[named])).await.unwrap_err().0, "cert_untrusted");

        // An authority that is the server's own certificate (openssl req -x509): trusted as
        // restic trusts it, for its name and until its end only.
        let (authority, key) = made("localhost", true, 2040);
        let address = server(authority.clone(), key).await;
        assert_eq!(check(&address, "").await.unwrap_err().0, "cert_untrusted");
        check(&address, &to_pem(std::slice::from_ref(&authority))).await.unwrap();
        let (elsewhere, key) = made("nas.example", true, 2040);
        let address = server(elsewhere.clone(), key).await;
        assert_eq!(check(&address, &to_pem(&[elsewhere])).await.unwrap_err().0, "cert_untrusted");
        let (ended, key) = made("localhost", true, 2021);
        let address = server(ended.clone(), key).await;
        assert_eq!(check(&address, &to_pem(&[ended])).await.unwrap_err().0, "cert_untrusted");

        assert_eq!(fetch("http://localhost:1/").await.unwrap_err().0, "cert_needs_https");
        assert_eq!(fetch("nothing").await.unwrap_err().0, "location_invalid");
        assert_eq!(check("https://127.0.0.1:1/", "").await.unwrap_err().0, crate::reach::REFUSED);
    }
}
