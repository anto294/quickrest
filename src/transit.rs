//! HashiCorp Vault's (or OpenBao's) transit engine: the key that seals the secrets at rest,
//! wrapped by a key that never leaves Vault.
//!
//! Vault is asked only at the start of the core: to unwrap the data key (decrypt), to wrap a
//! new one (encrypt), and to wrap it again with the newest version of its key (rewrap). The
//! data key then stays in the core's memory; a Vault that goes away later stops nothing
//! until the next start.
//!
//! The login is read from files, never from the environment: a token (VAULT_TOKEN_FILE), or
//! an AppRole's role (VAULT_ROLE_ID) and secret (VAULT_SECRET_ID_FILE), whose token is
//! revoked once the key is had. A file named without a leading / is one of the service's
//! systemd credentials ($CREDENTIALS_DIRECTORY), so the login can itself be sealed by the
//! TPM. Vault is reached over https (its certificate checked, with VAULT_CACERT for an
//! authority of one's own), or over http on this machine only.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, header};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::consts::{Env, env_text};
use crate::storage;

/// The longest one request takes, connection and TLS included.
const TIMEOUT: Duration = Duration::from_secs(15);
/// The largest answer read.
const MAX_ANSWER: usize = 64 * 1024;
/// The largest file of a login or a certificate.
const MAX_FILE: u64 = 64 * 1024;

// ---------------------------
//   Login
// ---------------------------
/// How the core logs in to Vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    /// A token, read from this file.
    TokenFile(PathBuf),
    /// An AppRole: its role ID, the file of its secret ID, the mount of the AppRole method.
    AppRole {
        /// The role ID (not a secret by itself).
        role_id: String,
        /// The file of the secret ID.
        secret_file: PathBuf,
        /// The mount of the AppRole method ("approle").
        mount: String,
    },
}

// ---------------------------
//   Settings
// ---------------------------
/// Where the transit key is, and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Vault's address (https://vault.example:8200).
    pub addr: String,
    /// The mount of the transit engine ("transit").
    pub mount: String,
    /// The name of the transit key ("quickrest").
    pub key: String,
    /// The namespace (Vault Enterprise), "" for none.
    pub namespace: String,
    /// The login.
    pub login: Login,
    /// A file of the certificates of an authority of one's own (PEM), when Vault's is signed by one.
    pub cacert: Option<PathBuf>,
}

// ---------------------------
//   credential_path
// ---------------------------
/// The path of a file named in the environment: an absolute path as it is, a bare name as
/// one of the service's systemd credentials.
pub fn credential_path(env: &Env, name: &str, what: &str) -> Result<PathBuf, String> {
    if name.starts_with('/') {
        return Ok(PathBuf::from(name));
    }
    let valid = !name.is_empty()
        && name.len() <= 255
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !name.starts_with('.');
    if !valid {
        return Err(format!(
            "{what} must be an absolute path or the name of a systemd credential, not {name}"
        ));
    }
    match env_text(env, "CREDENTIALS_DIRECTORY") {
        "" => Err(format!(
            "{what} names the systemd credential {name}, but the service has no credentials (LoadCredential=, LoadCredentialEncrypted=)"
        )),
        dir => Ok(Path::new(dir).join(name)),
    }
}

// ---------------------------
//   read_secret_file
// ---------------------------
/// The text of a small file of a secret, trimmed; an error naming it when it is missing or empty.
pub fn read_secret_file(path: &Path) -> Result<String, String> {
    let raw = storage::read_small(path, MAX_FILE)
        .map_err(|err| format!("{} cannot be read: {err}", path.display()))?
        .ok_or_else(|| format!("{} does not exist", path.display()))?;
    let text = String::from_utf8(raw).map_err(|_| format!("{} is not text", path.display()))?;
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(text)
}

// ---------------------------
//   name_problem
// ---------------------------
/// Whether a mount or a key name is one Vault takes as a path's part: letters, digits, - and
/// _ (and / between the parts of a mount).
fn name_problem(value: &str, slash: bool) -> bool {
    value.is_empty()
        || value.len() > 128
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains("//")
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || (slash && c == '/'))
}

// ---------------------------
//   Settings impl
// ---------------------------
impl Settings {
    /// The settings in the environment (VAULT_*), checked.
    pub fn from_env(env: &Env) -> Result<Self, String> {
        let addr = env_text(env, "VAULT_ADDR").trim_end_matches('/').to_string();
        address_problem(&addr)?;
        let mount = match env_text(env, "VAULT_TRANSIT_MOUNT") {
            "" => "transit".to_string(),
            text => text.to_string(),
        };
        if name_problem(&mount, true) {
            return Err(format!("VAULT_TRANSIT_MOUNT is not a mount's path: {mount}"));
        }
        let key = match env_text(env, "VAULT_TRANSIT_KEY") {
            "" => "quickrest".to_string(),
            text => text.to_string(),
        };
        if name_problem(&key, false) {
            return Err(format!("VAULT_TRANSIT_KEY is not a key's name: {key}"));
        }
        let namespace = env_text(env, "VAULT_NAMESPACE").trim_matches('/').to_string();
        if !namespace.is_empty() && name_problem(&namespace, true) {
            return Err(format!("VAULT_NAMESPACE is not a namespace: {namespace}"));
        }
        let login = match (
            env_text(env, "VAULT_TOKEN_FILE"),
            env_text(env, "VAULT_ROLE_ID"),
            env_text(env, "VAULT_SECRET_ID_FILE"),
        ) {
            (token, "", "") if !token.is_empty() => Login::TokenFile(credential_path(env, token, "VAULT_TOKEN_FILE")?),
            ("", role, secret) if !role.is_empty() && !secret.is_empty() => {
                if role.len() > 256 || !role.chars().all(|c| c.is_ascii_graphic()) {
                    return Err("VAULT_ROLE_ID is not a role ID".into());
                }
                let mount = match env_text(env, "VAULT_AUTH_MOUNT") {
                    "" => "approle".to_string(),
                    text => text.to_string(),
                };
                if name_problem(&mount, true) {
                    return Err(format!("VAULT_AUTH_MOUNT is not a mount's path: {mount}"));
                }
                Login::AppRole {
                    role_id: role.to_string(),
                    secret_file: credential_path(env, secret, "VAULT_SECRET_ID_FILE")?,
                    mount,
                }
            }
            _ => {
                return Err(
                    "Vault needs a login: VAULT_TOKEN_FILE, or VAULT_ROLE_ID with VAULT_SECRET_ID_FILE (not both)".into(),
                );
            }
        };
        let cacert = match env_text(env, "VAULT_CACERT") {
            "" => None,
            path if path.starts_with('/') => Some(PathBuf::from(path)),
            path => return Err(format!("VAULT_CACERT must be an absolute path, not {path}")),
        };
        Ok(Self {
            addr,
            mount,
            key,
            namespace,
            login,
            cacert,
        })
    }

    /// The key wrapped by the transit key: its ciphertext (vault:v1:…).
    pub async fn encrypt(&self, plain: &[u8]) -> Result<String, String> {
        let body = json!({"plaintext": STANDARD.encode(plain)});
        let answer = self.with_login(&format!("encrypt/{}", self.key), &body).await?;
        text_at(&answer, "ciphertext")
    }

    /// The key a ciphertext of the transit key holds.
    pub async fn decrypt(&self, ciphertext: &str) -> Result<Vec<u8>, String> {
        let body = json!({"ciphertext": ciphertext});
        let answer = self.with_login(&format!("decrypt/{}", self.key), &body).await?;
        STANDARD
            .decode(text_at(&answer, "plaintext")?)
            .map_err(|_| "Vault's answer is not base64".to_string())
    }

    /// The ciphertext wrapped again with the newest version of the transit key.
    pub async fn rewrap(&self, ciphertext: &str) -> Result<String, String> {
        let body = json!({"ciphertext": ciphertext});
        let answer = self.with_login(&format!("rewrap/{}", self.key), &body).await?;
        text_at(&answer, "ciphertext")
    }

    /// Log in, ask the transit engine at path with body, then revoke a token of the AppRole.
    async fn with_login(&self, path: &str, body: &Value) -> Result<Value, String> {
        let (token, revoke) = match &self.login {
            Login::TokenFile(file) => (read_secret_file(file)?, false),
            Login::AppRole {
                role_id,
                secret_file,
                mount,
            } => {
                let secret_id = read_secret_file(secret_file)?;
                let answer = self
                    .call(
                        &format!("auth/{mount}/login"),
                        None,
                        &json!({"role_id": role_id, "secret_id": secret_id}),
                    )
                    .await?;
                let token = answer["auth"]["client_token"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .ok_or("Vault's AppRole login gave no token")?;
                (token.to_string(), true)
            }
        };
        let answer = self.call(&format!("{}/{path}", self.mount), Some(&token), body).await;
        if revoke {
            let _ = self.call("auth/token/revoke-self", Some(&token), &json!({})).await;
        }
        answer
    }

    /// POST body to /v1/<path>, with token: the JSON answer; Vault's own error when it refuses.
    async fn call(&self, path: &str, token: Option<&str>, body: &Value) -> Result<Value, String> {
        let url = url::Url::parse(&self.addr).map_err(|_| format!("VAULT_ADDR is not an address: {}", self.addr))?;
        let host = url.host_str().ok_or("VAULT_ADDR has no host")?.to_string();
        let bare = host.trim_matches(['[', ']']).to_string();
        let port = url.port_or_known_default().ok_or("VAULT_ADDR has no port")?;
        let authority = url.port().map_or_else(|| host.clone(), |p| format!("{host}:{p}"));
        let prefix = url.path().trim_end_matches('/');
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(format!("{prefix}/v1/{path}"))
            .header(header::HOST, authority)
            .header(header::USER_AGENT, "quickrest")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header("X-Vault-Token", token);
        }
        if !self.namespace.is_empty() {
            request = request.header("X-Vault-Namespace", self.namespace.as_str());
        }
        let request = request
            .body(Full::new(Bytes::from(body.to_string())))
            .map_err(|_| "a request to Vault cannot be made".to_string())?;
        let pem = match &self.cacert {
            Some(path) => String::from_utf8_lossy(
                &storage::read_small(path, MAX_FILE)
                    .map_err(|err| format!("{} cannot be read: {err}", path.display()))?
                    .ok_or_else(|| format!("{} does not exist", path.display()))?,
            )
            .into_owned(),
            None => String::new(),
        };
        let work = async {
            let server = crate::reach::Server {
                https: url.scheme() == "https",
                host: bare.clone(),
                port,
            };
            // http is for this machine alone (address_problem), which no proxy is asked for.
            let opened = server
                .open()
                .await
                .map_err(|err| format!("Vault at {} cannot be reached: {err}", self.addr))?;
            let stream = opened.stream;
            if server.https {
                let server = ServerName::try_from(bare.clone()).map_err(|_| "VAULT_ADDR's host is not a name".to_string())?;
                let config = crate::certs::client_config(&pem).map_err(|(_, text)| text)?;
                let stream = tokio_rustls::TlsConnector::from(config)
                    .connect(server, stream)
                    .await
                    .map_err(|err| format!("TLS with Vault at {} failed: {err}", self.addr))?;
                exchange(stream, request).await
            } else {
                exchange(stream, request).await
            }
        };
        let (status, answer) = tokio::time::timeout(TIMEOUT, work)
            .await
            .unwrap_or_else(|_| Err(format!("Vault at {} gave no answer in {} s", self.addr, TIMEOUT.as_secs())))?;
        if status >= 300 {
            let why = answer["errors"]
                .as_array()
                .and_then(|e| e.first())
                .and_then(Value::as_str)
                .map_or_else(String::new, |e| format!(": {}", e.chars().take(300).collect::<String>()));
            return Err(format!("Vault refused /v1/{path} (HTTP {status}){why}"));
        }
        Ok(answer)
    }

    /// The transit key in words, for the log and the page.
    pub fn text(&self) -> String {
        format!("Vault's transit key {}/{} at {}", self.mount, self.key, self.addr)
    }
}

// ---------------------------
//   address_problem
// ---------------------------
/// Whether VAULT_ADDR is an address Vault is reached at: https, or http to this machine only
/// (the token would cross the network in clear).
fn address_problem(addr: &str) -> Result<(), String> {
    if addr.is_empty() {
        return Err("SECRETS_KEY=vault needs VAULT_ADDR".into());
    }
    let url = url::Url::parse(addr).map_err(|_| format!("VAULT_ADDR is not an address: {addr}"))?;
    if url.host_str().is_none() || !url.username().is_empty() || url.query().is_some() || url.fragment().is_some() {
        return Err(format!("VAULT_ADDR must be scheme://host[:port], not {addr}"));
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(format!("VAULT_ADDR must be https (http only to this machine), not {addr}")),
    }
}

// ---------------------------
//   text_at
// ---------------------------
/// The text at data.<name> of an answer of Vault.
fn text_at(answer: &Value, name: &str) -> Result<String, String> {
    answer["data"][name]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("Vault's answer has no {name}"))
}

// ---------------------------
//   exchange
// ---------------------------
/// Send one request over stream (HTTP/1.1): the status and the JSON of the answer ({} when it has none).
async fn exchange<S>(stream: S, request: Request<Full<Bytes>>) -> Result<(u16, Value), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let failed = |err: hyper::Error| format!("HTTP with Vault: {err}");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(failed)?;
    let driver = tokio::spawn(connection);
    let answer = sender.send_request(request).await.map_err(failed);
    let answer = match answer {
        Ok(answer) => answer,
        Err(err) => {
            driver.abort();
            return Err(err);
        }
    };
    let status = answer.status().as_u16();
    let body = Limited::new(answer.into_body(), MAX_ANSWER).collect().await;
    driver.abort();
    let body = body.map_err(|_| "Vault's answer is too long or cut".to_string())?.to_bytes();
    let value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body).map_err(|_| format!("Vault's answer (HTTP {status}) is not JSON"))?
    };
    Ok((status, value))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A fake Vault on 127.0.0.1: an AppRole login, a token, and a transit key that "wraps" by
    /// reversing base64 text (enough to see it travel). Its requests: (path, token, body).
    pub(crate) async fn fake_vault() -> (String, Arc<Mutex<Vec<(String, String, Value)>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                // The head, then as many bytes of body as content-length says.
                loop {
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if data.len() >= end + 4 + length {
                            break;
                        }
                    }
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => data.extend_from_slice(&buffer[..read]),
                    }
                }
                let text = String::from_utf8_lossy(&data).into_owned();
                let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let token = head
                    .lines()
                    .find_map(|l| l.strip_prefix("x-vault-token: "))
                    .unwrap_or("")
                    .to_string();
                let body: Value = serde_json::from_str(body).unwrap_or(json!({}));
                kept.lock().unwrap().push((path.clone(), token.clone(), body.clone()));
                let reverse = |t: &str| t.chars().rev().collect::<String>();
                let (status, answer) = if path == "/v1/auth/approle/login" {
                    if body["secret_id"] == "secret-id" {
                        (200, json!({"auth": {"client_token": "role-token"}}))
                    } else {
                        (400, json!({"errors": ["invalid secret id"]}))
                    }
                } else if token != "root-token" && token != "role-token" {
                    (403, json!({"errors": ["permission denied"]}))
                } else if path == "/v1/transit/encrypt/quickrest" {
                    let plain = body["plaintext"].as_str().unwrap_or("");
                    (200, json!({"data": {"ciphertext": format!("vault:v1:{}", reverse(plain))}}))
                } else if path == "/v1/transit/decrypt/quickrest" {
                    let cipher = body["ciphertext"].as_str().unwrap_or("");
                    match cipher.strip_prefix("vault:v1:").or_else(|| cipher.strip_prefix("vault:v2:")) {
                        Some(inner) => (200, json!({"data": {"plaintext": reverse(inner.trim_end_matches('~'))}})),
                        None => (400, json!({"errors": ["invalid ciphertext"]})),
                    }
                } else if path == "/v1/transit/rewrap/quickrest" {
                    // Like Vault: the newest version of the key, and another text each time.
                    let cipher = body["ciphertext"].as_str().unwrap_or("");
                    let newer = if cipher.starts_with("vault:v2:") {
                        format!("{cipher}~")
                    } else {
                        cipher.replacen("vault:v1:", "vault:v2:", 1)
                    };
                    (200, json!({"data": {"ciphertext": newer}}))
                } else if path == "/v1/auth/token/revoke-self" {
                    (204, Value::Null)
                } else {
                    (404, json!({"errors": []}))
                };
                let body = if answer.is_null() { String::new() } else { answer.to_string() };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    /// An environment of strings.
    pub(crate) fn env_of(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    /// The settings are read and checked from the environment.
    #[test]
    fn reads_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().to_string_lossy().into_owned();
        let settings = Settings::from_env(&env_of(&[
            ("VAULT_ADDR", "https://vault.example:8200/"),
            ("VAULT_TOKEN_FILE", "vault-token"),
            ("CREDENTIALS_DIRECTORY", &creds),
        ]))
        .unwrap();
        assert_eq!(settings.addr, "https://vault.example:8200");
        assert_eq!((settings.mount.as_str(), settings.key.as_str()), ("transit", "quickrest"));
        assert_eq!(settings.login, Login::TokenFile(dir.path().join("vault-token")));
        let role = Settings::from_env(&env_of(&[
            ("VAULT_ADDR", "http://127.0.0.1:8200"),
            ("VAULT_ROLE_ID", "role"),
            ("VAULT_SECRET_ID_FILE", "/etc/quickrest/secret-id"),
            ("VAULT_TRANSIT_MOUNT", "kms/transit"),
            ("VAULT_TRANSIT_KEY", "backup-host"),
            ("VAULT_NAMESPACE", "/team/"),
            ("VAULT_CACERT", "/etc/ssl/ca.pem"),
        ]))
        .unwrap();
        assert_eq!(role.mount, "kms/transit");
        assert_eq!(role.namespace, "team");
        assert!(matches!(role.login, Login::AppRole { ref mount, .. } if mount == "approle"));
        assert_eq!(role.cacert, Some(PathBuf::from("/etc/ssl/ca.pem")));
        assert!(role.text().contains("kms/transit/backup-host"));
        for wrong in [
            vec![("VAULT_TOKEN_FILE", "/t")],
            vec![("VAULT_ADDR", "http://vault.example:8200"), ("VAULT_TOKEN_FILE", "/t")],
            vec![("VAULT_ADDR", "ftp://vault.example"), ("VAULT_TOKEN_FILE", "/t")],
            vec![("VAULT_ADDR", "https://u:p@vault.example"), ("VAULT_TOKEN_FILE", "/t")],
            vec![("VAULT_ADDR", "https://vault.example")],
            vec![
                ("VAULT_ADDR", "https://vault.example"),
                ("VAULT_TOKEN_FILE", "/t"),
                ("VAULT_ROLE_ID", "r"),
            ],
            vec![("VAULT_ADDR", "https://vault.example"), ("VAULT_TOKEN_FILE", "token")],
            vec![
                ("VAULT_ADDR", "https://vault.example"),
                ("VAULT_TOKEN_FILE", "/t"),
                ("VAULT_TRANSIT_KEY", "a/b"),
            ],
            vec![
                ("VAULT_ADDR", "https://vault.example"),
                ("VAULT_TOKEN_FILE", "/t"),
                ("VAULT_TRANSIT_MOUNT", "../x"),
            ],
            vec![
                ("VAULT_ADDR", "https://vault.example"),
                ("VAULT_TOKEN_FILE", "/t"),
                ("VAULT_CACERT", "ca.pem"),
            ],
            vec![("VAULT_ADDR", "https://vault.example"), ("VAULT_TOKEN_FILE", "../t")],
        ] {
            assert!(Settings::from_env(&env_of(&wrong)).is_err(), "{wrong:?}");
        }
    }

    /// A Vault that only the proxy reaches is asked through it.
    #[tokio::test]
    async fn a_vault_behind_a_proxy() {
        use crate::proxy::tests::{https_behind, within};
        let answer = json!({"data": {"ciphertext": "vault:v1:abc"}});
        let (proxy, pem, asked) = https_behind("vault.invalid", answer).await;
        let dir = tempfile::tempdir().unwrap();
        let (token, authority) = (dir.path().join("token"), dir.path().join("ca.pem"));
        std::fs::write(&token, "root-token").unwrap();
        std::fs::write(&authority, pem).unwrap();
        let settings = Settings::from_env(&env_of(&[
            ("VAULT_ADDR", "https://vault.invalid:8200"),
            ("VAULT_TOKEN_FILE", &token.to_string_lossy()),
            ("VAULT_CACERT", &authority.to_string_lossy()),
        ]));
        let settings = settings.unwrap();
        let wrapped = within(&[("HTTPS_PROXY", proxy.as_str())], settings.encrypt(b"key")).await;
        assert_eq!(wrapped.unwrap(), "vault:v1:abc");
        assert_eq!(*asked.lock().unwrap(), ["CONNECT vault.invalid:8200 HTTP/1.1"]);
        assert!(settings.encrypt(b"key").await.unwrap_err().contains("cannot be reached"));
    }

    /// A key travels to Vault and back, with a token file or an AppRole whose token is revoked.
    #[tokio::test]
    async fn wraps_and_unwraps_with_vault() {
        let (addr, seen) = fake_vault().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token"), "root-token\n").unwrap();
        std::fs::write(dir.path().join("secret"), "secret-id").unwrap();
        std::fs::write(dir.path().join("wrong"), "nope").unwrap();
        let token = Settings::from_env(&env_of(&[
            ("VAULT_ADDR", &addr),
            ("VAULT_TOKEN_FILE", &dir.path().join("token").to_string_lossy()),
        ]))
        .unwrap();
        let wrapped = token.encrypt(b"0123456789abcdef").await.unwrap();
        assert!(wrapped.starts_with("vault:v1:"));
        assert_eq!(token.decrypt(&wrapped).await.unwrap(), b"0123456789abcdef");
        let newer = token.rewrap(&wrapped).await.unwrap();
        assert!(newer.starts_with("vault:v2:"));
        assert_eq!(token.decrypt(&newer).await.unwrap(), b"0123456789abcdef");
        assert!(token.decrypt("garbage").await.unwrap_err().contains("invalid ciphertext"));
        let role = Settings::from_env(&env_of(&[
            ("VAULT_ADDR", &addr),
            ("VAULT_ROLE_ID", "role"),
            ("VAULT_SECRET_ID_FILE", &dir.path().join("secret").to_string_lossy()),
        ]))
        .unwrap();
        assert_eq!(role.decrypt(&wrapped).await.unwrap(), b"0123456789abcdef");
        let paths: Vec<String> = seen.lock().unwrap().iter().map(|(p, _, _)| p.clone()).collect();
        assert_eq!(
            paths[paths.len() - 3..],
            [
                "/v1/auth/approle/login",
                "/v1/transit/decrypt/quickrest",
                "/v1/auth/token/revoke-self"
            ]
        );
        let wrong = Settings {
            login: Login::AppRole {
                role_id: "role".into(),
                secret_file: dir.path().join("wrong"),
                mount: "approle".into(),
            },
            ..role.clone()
        };
        assert!(wrong.decrypt(&wrapped).await.unwrap_err().contains("invalid secret id"));
        let missing = Settings {
            login: Login::TokenFile(dir.path().join("missing")),
            ..role.clone()
        };
        assert!(missing.decrypt(&wrapped).await.unwrap_err().contains("does not exist"));
        let gone = Settings {
            addr: "http://127.0.0.1:1".into(),
            ..token.clone()
        };
        assert!(gone.encrypt(b"x").await.unwrap_err().contains("cannot be reached"));
    }
}
