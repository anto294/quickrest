//! Append-only storages: whether a REST server refuses deletions, asked without deleting
//! anything. The question is the DELETE of a key that no repository holds (a random name of
//! 64 hex digits): a server started with --append-only refuses it (403) before it looks for
//! the file; any other deletes what is not there, and says so (404) or that it is done (200
//! or 204: restic's rest-server takes a file already gone as deleted).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use http_body_util::Empty;
use hyper::{Method, Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};

/// The longest the question takes, connection and TLS included.
const TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------
//   Login
// ---------------------------
/// The REST server's login (RESTIC_REST_USERNAME, RESTIC_REST_PASSWORD), or empty texts.
#[derive(Debug, Clone, Default)]
pub struct Login {
    /// The username, "" for none.
    pub user: String,
    /// The password.
    pub password: String,
}

// ---------------------------
//   probe
// ---------------------------
/// Whether the REST server at location (http or https, its certificates trusted as restic
/// does, with pem) is append-only: true when it refuses the deletion, false when it would
/// delete. The code and text of the failure otherwise: storage_auth for a wrong login,
/// append_only_unknown for any other answer.
pub async fn probe(location: &str, pem: &str, login: &Login) -> Result<bool, (String, String)> {
    let invalid = || ("location_invalid".to_string(), String::new());
    let url = url::Url::parse(location).map_err(|_| invalid())?;
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(invalid()),
    };
    let host = url.host_str().ok_or_else(invalid)?.to_string();
    let bare_host = host.trim_matches(['[', ']']).to_string();
    let port = url.port_or_known_default().ok_or_else(invalid)?;
    let authority = url.port().map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
    let name = hex::encode(crate::random::bytes(32));
    let path = format!("{}/keys/{name}", url.path().trim_end_matches('/'));
    // The login of the address itself when the storage has none of its own.
    let (user, password) = if login.user.is_empty() && !url.username().is_empty() {
        let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        (decode(url.username()), decode(url.password().unwrap_or_default()))
    } else {
        (login.user.clone(), login.password.clone())
    };
    let mut request = Request::builder()
        .method(Method::DELETE)
        .uri(path)
        .header(header::HOST, authority)
        .header(header::USER_AGENT, "quickrest");
    if !user.is_empty() {
        let pair = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        request = request.header(header::AUTHORIZATION, format!("Basic {pair}"));
    }
    let request = request.body(Empty::<bytes::Bytes>::new()).map_err(|_| invalid())?;
    let work = async {
        let stream = tokio::net::TcpStream::connect((bare_host.as_str(), port))
            .await
            .map_err(|err| ("storage_unreachable".to_string(), err.to_string()))?;
        if https {
            let server = ServerName::try_from(bare_host.clone()).map_err(|_| invalid())?;
            let config: Arc<rustls::ClientConfig> = crate::certs::client_config(pem)?;
            let stream = tokio_rustls::TlsConnector::from(config)
                .connect(server, stream)
                .await
                .map_err(|err| ("tls_failed".to_string(), err.to_string()))?;
            send(stream, request).await
        } else {
            send(stream, request).await
        }
    };
    let status = tokio::time::timeout(TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err(("test_timeout".into(), String::new())))?;
    match status {
        StatusCode::FORBIDDEN => Ok(true),
        StatusCode::NOT_FOUND | StatusCode::OK | StatusCode::NO_CONTENT => Ok(false),
        StatusCode::UNAUTHORIZED => Err(("storage_auth".into(), String::new())),
        other => Err(("append_only_unknown".into(), other.to_string())),
    }
}

// ---------------------------
//   send
// ---------------------------
/// Send one request over stream (HTTP/1.1): the status of the answer.
async fn send<S>(stream: S, request: Request<Empty<bytes::Bytes>>) -> Result<StatusCode, (String, String)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let failed = |err: hyper::Error| ("storage_unreachable".to_string(), err.to_string());
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(failed)?;
    let driver = tokio::spawn(connection);
    let answer = sender.send_request(request).await.map_err(failed);
    driver.abort();
    Ok(answer?.status())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server answering every request with status; the requests it got, as text.
    pub(crate) async fn server(status: u16) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                // The whole head, which may come in more than one read.
                let mut head = Vec::new();
                let mut buffer = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => head.extend_from_slice(&buffer[..read]),
                    }
                }
                kept.lock().unwrap().push(String::from_utf8_lossy(&head).into_owned());
                let answer = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (format!("http://127.0.0.1:{port}/backups/"), seen)
    }

    /// The answers of a server tell append-only from not, and its failures.
    #[tokio::test]
    async fn answers() {
        let login = Login {
            user: "me".into(),
            password: "secret".into(),
        };
        let (address, seen) = server(403).await;
        assert_eq!(probe(&address, "", &login).await, Ok(true));
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.starts_with("DELETE /backups/keys/"), "{request}");
        let name = request
            .split_whitespace()
            .nth(1)
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap()
            .to_string();
        assert_eq!(name.len(), 64);
        assert!(
            request.to_ascii_lowercase().contains("authorization: basic bwu6c2vjcmv0"),
            "{request}"
        );
        // A server that deletes: "not there", or "done" as restic's rest-server answers.
        for status in [404, 200, 204] {
            let (address, _) = server(status).await;
            assert_eq!(probe(&address, "", &Login::default()).await, Ok(false), "{status}");
        }
        let (address, _) = server(401).await;
        assert_eq!(probe(&address, "", &login).await.unwrap_err().0, "storage_auth");
        let (address, _) = server(500).await;
        assert_eq!(probe(&address, "", &login).await.unwrap_err().0, "append_only_unknown");
        // The login in the address, when the storage has none.
        let (address, seen) = server(403).await;
        let with_user = address.replace("http://", "http://you:p%40ss@");
        assert_eq!(probe(&with_user, "", &Login::default()).await, Ok(true));
        let request = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(request.contains("authorization: basic ew91onbac3m="), "{request}");
        assert_eq!(probe("ftp://x/", "", &login).await.unwrap_err().0, "location_invalid");
        assert_eq!(
            probe("http://127.0.0.1:1/", "", &login).await.unwrap_err().0,
            "storage_unreachable"
        );
    }

    /// Over https, with a certificate of the storage's own.
    #[tokio::test]
    async fn over_tls() {
        let (cert, key) = crate::certs::tests::self_signed("localhost");
        let pem = crate::certs::to_pem(std::slice::from_ref(&cert));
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
                if let Ok(mut tls) = acceptor.accept(stream).await {
                    let mut buffer = vec![0u8; 4096];
                    let _ = tls.read(&mut buffer).await;
                    let _ = tls
                        .write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    let _ = tls.shutdown().await;
                }
            }
        });
        let address = format!("https://localhost:{port}/");
        assert_eq!(probe(&address, &pem, &Login::default()).await, Ok(true));
        assert_eq!(probe(&address, "", &Login::default()).await.unwrap_err().0, "tls_failed");
    }
}
