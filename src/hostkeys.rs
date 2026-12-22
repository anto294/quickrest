//! Host keys of an SFTP storage: the public keys its server proves itself with.
//!
//! They are kept in the storage itself, in rclone's own host_keys option ("type key" pairs
//! with commas between them): rclone then takes a connection only from a server that shows
//! one of them, and asks the server for those types of key only. Kept there, they are part of
//! the configuration: its copies, the recovery kit and the configuration as code carry them,
//! and a new install reaches the server without anything written by hand.
//!
//! The page sends text (lines of a known_hosts file, of a server's ssh_host_*_key.pub, or what
//! `ssh-keyscan` prints); only plain public keys are kept, written again. Or it asks for the
//! key of the server at a host and port (fetch): the start of an SSH connection, up to the
//! message in which the server shows its key, and no further. Nothing is trusted by that: the
//! page shows the key's fingerprint, and the user compares it with the server's own before
//! the key is kept. One key only is taken, the first of ed25519, ECDSA and RSA the server
//! has: one fingerprint to compare, and nothing trusted that was not compared.
//!
//! The server's signature of the exchange is not checked here: a key that is not the
//! server's own fails the comparison of the fingerprint, and one that is cannot be used by
//! anyone else afterwards, since rclone does check the signature at every connection.

use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The most keys a storage keeps (rclone's own limit).
pub const MAX_KEYS: usize = 16;
/// The longest text of keys read, and the longest value of the option.
pub const MAX_TEXT: usize = 16 * 1024;
/// rclone's option holding them.
pub const OPTION: &str = "host_keys";
/// The types of key kept: what rclone's SSH reads, without the certificates.
const TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];
/// What the server is asked for, one connection each, the first answered wins: an ed25519
/// key, an ECDSA key, an RSA key (whose signature algorithms are named, its type being ssh-rsa).
const FAMILIES: &[&[&str]] = &[
    &["ssh-ed25519"],
    &["ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"],
    &["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"],
];
/// How long the server may take to show its key, once connected.
const TIMEOUT: Duration = Duration::from_secs(10);
/// What this side calls itself to the server.
const BANNER: &[u8] = b"SSH-2.0-quickrest\r\n";
/// The key exchanges offered: the one every current server has.
const KEX: &str = "curve25519-sha256,curve25519-sha256@libssh.org";
/// The ciphers offered: never used, the connection ends before any is.
const CIPHERS: &str = "chacha20-poly1305@openssh.com,aes128-ctr,aes256-ctr,aes128-gcm@openssh.com,aes256-gcm@openssh.com";
/// The MACs offered: never used either.
const MACS: &str = "hmac-sha2-256,hmac-sha2-512,hmac-sha1";
/// The lines a server may send before its own banner, and the bytes of each.
const BANNER_LINES: usize = 64;
/// The longest line read before the banner, and the banner itself.
const BANNER_LINE: usize = 1024;
/// The largest packet read (RFC 4253 asks for 35000 at least).
const MAX_PACKET: usize = 256 * 1024;
/// The messages of the transport used here (RFC 4253, RFC 5656).
const MSG_DISCONNECT: u8 = 1;
/// The lists of algorithms of one side.
const MSG_KEXINIT: u8 = 20;
/// The client's half of the key exchange.
const MSG_KEX_ECDH_INIT: u8 = 30;
/// The server's half, with its host key.
const MSG_KEX_ECDH_REPLY: u8 = 31;
/// The bits of the smallest RSA key kept.
const RSA_MIN_BITS: usize = 1024;

// ---------------------------
//   HostKey
// ---------------------------
/// A server's public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    /// Its type, one of TYPES.
    pub kind: String,
    /// The key as SSH sends it (the type again, then its numbers).
    pub blob: Vec<u8>,
}

// ---------------------------
//   KeyInfo
// ---------------------------
/// What the page shows of a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyInfo {
    /// Its type.
    pub kind: String,
    /// Its fingerprint as OpenSSH prints it: "SHA256:" and the hash in base64 without padding.
    pub sha256: String,
}

// ---------------------------
//   Reader
// ---------------------------
/// Reads the fields of an SSH message.
struct Reader<'a> {
    /// What is left.
    data: &'a [u8],
}

// ---------------------------
//   Reader impl
// ---------------------------
impl<'a> Reader<'a> {
    /// The next field with its length before it ("string"), None when the data ends early.
    fn string(&mut self) -> Option<&'a [u8]> {
        let (head, rest) = self.data.split_at_checked(4)?;
        let len = u32::from_be_bytes(head.try_into().ok()?) as usize;
        let (value, rest) = rest.split_at_checked(len)?;
        self.data = rest;
        Some(value)
    }

    /// Nothing is left.
    fn done(&self) -> bool {
        self.data.is_empty()
    }
}

// ---------------------------
//   key_of
// ---------------------------
/// The key of a blob, when it is whole and of a type kept: an ed25519 key of 32 bytes, an
/// ECDSA point of its curve's size, an RSA exponent and modulus. A certificate is none.
fn key_of(blob: &[u8]) -> Option<HostKey> {
    let mut reader = Reader { data: blob };
    let kind = std::str::from_utf8(reader.string()?).ok()?;
    let whole = match kind {
        "ssh-ed25519" => reader.string()?.len() == 32,
        "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => {
            let curve = kind.trim_start_matches("ecdsa-sha2-");
            let size = match curve {
                "nistp256" => 32,
                "nistp384" => 48,
                _ => 66,
            };
            let named = reader.string()? == curve.as_bytes();
            let point = reader.string()?;
            named && point.len() == 1 + 2 * size && point[0] == 4
        }
        "ssh-rsa" => {
            let exponent = reader.string()?;
            let modulus = reader.string()?;
            let bits = modulus.iter().skip_while(|b| **b == 0).count() * 8;
            !exponent.is_empty() && exponent.len() <= 4 && (RSA_MIN_BITS..=16384).contains(&bits)
        }
        _ => false,
    };
    (whole && reader.done()).then(|| HostKey {
        kind: kind.to_string(),
        blob: blob.to_vec(),
    })
}

// ---------------------------
//   parse
// ---------------------------
/// The keys of text, or the code of its problem: host_key_invalid (a line with no key, a key
/// that is not whole, a certificate or a marked line), host_key_too_many.
///
/// A line is one of a known_hosts file ("host type key"), of a .pub file ("type key
/// comment") or rclone's own form ("type key" pairs with commas between): the key is the
/// word after a type's name, wherever the name stands. Empty lines and comments are skipped;
/// any other line without a key is refused, not left out unseen.
pub fn parse(text: &str) -> Result<Vec<HostKey>, &'static str> {
    if text.len() > MAX_TEXT {
        return Err("host_key_too_many");
    }
    let mut keys: Vec<HostKey> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // "@cert-authority" and "@revoked" mean something else than "trust this key".
        if line.starts_with('@') {
            return Err("host_key_invalid");
        }
        let words: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|w| !w.is_empty())
            .collect();
        let mut found = false;
        for pair in words.windows(2) {
            if !TYPES.contains(&pair[0]) {
                continue;
            }
            let key = base64::engine::general_purpose::STANDARD
                .decode(pair[1])
                .ok()
                .and_then(|blob| key_of(&blob))
                .filter(|key| key.kind == pair[0])
                .ok_or("host_key_invalid")?;
            found = true;
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        if !found {
            return Err("host_key_invalid");
        }
    }
    if keys.len() > MAX_KEYS || to_option(&keys).len() > MAX_TEXT {
        return Err("host_key_too_many");
    }
    Ok(keys)
}

// ---------------------------
//   to_option
// ---------------------------
/// The keys as rclone's host_keys option holds them: "type key" pairs with commas between.
pub fn to_option(keys: &[HostKey]) -> String {
    keys.iter()
        .map(|key| format!("{} {}", key.kind, base64::engine::general_purpose::STANDARD.encode(&key.blob)))
        .collect::<Vec<_>>()
        .join(",")
}

// ---------------------------
//   fingerprint
// ---------------------------
/// The fingerprint of a key as `ssh-keygen -l` prints it.
pub fn fingerprint(blob: &[u8]) -> String {
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(blob))
    )
}

// ---------------------------
//   describe
// ---------------------------
/// What the page shows of each key of text (none when it cannot be read).
pub fn describe(text: &str) -> Vec<KeyInfo> {
    parse(text)
        .unwrap_or_default()
        .iter()
        .map(|key| KeyInfo {
            kind: key.kind.clone(),
            sha256: fingerprint(&key.blob),
        })
        .collect()
}

// ---------------------------
//   packet
// ---------------------------
/// A message as it travels before any cipher is agreed: its length, the padding's, the
/// message, the padding (four bytes at least, to a multiple of eight).
fn packet(payload: &[u8]) -> Vec<u8> {
    let mut padding = 8 - (payload.len() + 5) % 8;
    if padding < 4 {
        padding += 8;
    }
    let length = u32::try_from(payload.len() + padding + 1).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(payload.len() + padding + 5);
    out.extend_from_slice(&length.to_be_bytes());
    out.push(u8::try_from(padding).unwrap_or(4));
    out.extend_from_slice(payload);
    out.resize(out.len() + padding, 0);
    out
}

// ---------------------------
//   field
// ---------------------------
/// Add a field with its length before it to a message.
fn field(message: &mut Vec<u8>, value: &[u8]) {
    message.extend_from_slice(&u32::try_from(value.len()).unwrap_or(u32::MAX).to_be_bytes());
    message.extend_from_slice(value);
}

// ---------------------------
//   hello
// ---------------------------
/// What this side sends after its banner: its lists of algorithms, asking for a host key of
/// one of types, and its half of the key exchange. That half is 32 random bytes: nothing is
/// ever derived from the exchange here, and any 32 bytes are a value the server computes with.
fn hello(types: &[&str]) -> Vec<u8> {
    let mut lists = vec![MSG_KEXINIT];
    lists.extend_from_slice(&crate::random::bytes(16));
    let wanted = types.join(",");
    for list in [KEX, &wanted, CIPHERS, CIPHERS, MACS, MACS, "none", "none", "", ""] {
        field(&mut lists, list.as_bytes());
    }
    // No guessed packet follows, and the reserved word.
    lists.extend_from_slice(&[0, 0, 0, 0, 0]);
    let mut half = vec![MSG_KEX_ECDH_INIT];
    field(&mut half, &crate::random::bytes(32));
    let mut out = packet(&lists);
    out.extend_from_slice(&packet(&half));
    out
}

// ---------------------------
//   read_banner
// ---------------------------
/// Read up to the server's banner ("SSH-2.0-..." or "SSH-1.99-..."): false when what answers
/// is not an SSH server of version 2, also when it ends the connection after another
/// protocol's words. An error when the connection ends before a word.
async fn read_banner(stream: &mut TcpStream) -> std::io::Result<bool> {
    let mut said = false;
    for _ in 0..BANNER_LINES {
        let mut line = Vec::new();
        loop {
            let byte = match stream.read_u8().await {
                Ok(byte) => byte,
                Err(_) if said => return Ok(false),
                Err(err) => return Err(err),
            };
            said = true;
            if byte == b'\n' {
                break;
            }
            line.push(byte);
            if line.len() > BANNER_LINE {
                return Ok(false);
            }
        }
        if line.starts_with(b"SSH-") {
            return Ok(line.starts_with(b"SSH-2.0-") || line.starts_with(b"SSH-1.99-"));
        }
    }
    Ok(false)
}

// ---------------------------
//   read_packet
// ---------------------------
/// The next message the server sends, None when its packet is not one.
async fn read_packet(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let length = stream.read_u32().await? as usize;
    if !(2..=MAX_PACKET).contains(&length) {
        return Ok(None);
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await?;
    let padding = usize::from(body[0]);
    if padding + 2 > length {
        return Ok(None);
    }
    Ok(Some(body[1..length - padding].to_vec()))
}

// ---------------------------
//   ask
// ---------------------------
/// The key of one of types the server at the other end of stream shows; None when it has none
/// of them (it then ends the connection, with or without a word). An error when the connection
/// is lost before the server says what it is, of kind InvalidData when it is no SSH server.
async fn ask(mut stream: TcpStream, types: &[&str]) -> std::io::Result<Option<HostKey>> {
    stream.write_all(BANNER).await?;
    if !read_banner(&mut stream).await? {
        let kind = std::io::ErrorKind::InvalidData;
        return Err(std::io::Error::new(kind, "no SSH server of version 2 answers there"));
    }
    stream.write_all(&hello(types)).await?;
    // The server's own lists, perhaps a few messages to ignore, then its half with its key.
    for _ in 0..16 {
        let Ok(Some(message)) = read_packet(&mut stream).await else {
            return Ok(None);
        };
        match message.first() {
            Some(&MSG_DISCONNECT) => return Ok(None),
            Some(&MSG_KEX_ECDH_REPLY) => {
                let mut reader = Reader { data: &message[1..] };
                return Ok(reader.string().and_then(key_of));
            }
            _ => {}
        }
    }
    Ok(None)
}

// ---------------------------
//   fetch
// ---------------------------
/// The key the SSH server at host and port shows: an ed25519 key when it has one, else an
/// ECDSA key, else an RSA key. For the user to compare its fingerprint, then trust it. The
/// code and text of the failure when there is none: those of reach::connect for a server that
/// cannot be reached or says nothing, host_key_not_ssh when something else answers there,
/// host_key_none when it has no key of these types.
pub async fn fetch(host: &str, port: u16) -> Result<HostKey, (String, String)> {
    for types in FAMILIES {
        let stream = crate::reach::connect(host, port).await?;
        match tokio::time::timeout(TIMEOUT, ask(stream, types)).await {
            Ok(Ok(Some(key))) => return Ok(key),
            Ok(Ok(None)) => {}
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::InvalidData => {
                return Err(("host_key_not_ssh".into(), err.to_string()));
            }
            Ok(Err(err)) => return Err((crate::reach::NO_ANSWER.into(), err.to_string())),
            Err(_) => {
                let text = format!("connected, then nothing in {} s", TIMEOUT.as_secs());
                return Err((crate::reach::NO_ANSWER.into(), text));
            }
        }
    }
    Err(("host_key_none".into(), String::new()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A key of a type, made of counted bytes: whole, though no server holds its other half.
    pub fn sample(kind: &str) -> HostKey {
        let mut blob = Vec::new();
        field(&mut blob, kind.as_bytes());
        match kind {
            "ssh-ed25519" => field(&mut blob, &[7u8; 32]),
            "ssh-rsa" => {
                field(&mut blob, &[1, 0, 1]);
                let mut modulus = vec![0u8];
                modulus.extend_from_slice(&[0xc3; 256]);
                field(&mut blob, &modulus);
            }
            _ => {
                let curve = kind.trim_start_matches("ecdsa-sha2-");
                let size = match curve {
                    "nistp256" => 32,
                    "nistp384" => 48,
                    _ => 66,
                };
                field(&mut blob, curve.as_bytes());
                let mut point = vec![4u8];
                point.resize(1 + 2 * size, 9);
                field(&mut blob, &point);
            }
        }
        HostKey {
            kind: kind.to_string(),
            blob,
        }
    }

    /// A server that speaks the start of SSH and shows the keys it was given, on a port of
    /// this machine: it answers each connection with the key of the first type asked that it has.
    pub async fn server(keys: Vec<HostKey>) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let keys = keys.clone();
                tokio::spawn(async move {
                    let _ = stream.write_all(b"Welcome\r\nSSH-2.0-test\r\n").await;
                    if !read_banner(&mut stream).await.unwrap_or(false) {
                        return;
                    }
                    let mut own = vec![MSG_KEXINIT];
                    own.extend_from_slice(&[0u8; 16]);
                    let _ = stream.write_all(&packet(&own)).await;
                    let Ok(Some(lists)) = read_packet(&mut stream).await else {
                        return;
                    };
                    let mut reader = Reader { data: &lists[17..] };
                    let _kex = reader.string();
                    let asked = String::from_utf8_lossy(reader.string().unwrap_or_default()).into_owned();
                    let Ok(Some(half)) = read_packet(&mut stream).await else {
                        return;
                    };
                    assert_eq!(half[0], MSG_KEX_ECDH_INIT);
                    let shown = keys.iter().find(|key| {
                        asked
                            .split(',')
                            .any(|name| name == key.kind || (key.kind == "ssh-rsa" && name.starts_with("rsa-sha2-")))
                    });
                    let answer = match shown {
                        Some(key) => {
                            let mut reply = vec![MSG_KEX_ECDH_REPLY];
                            field(&mut reply, &key.blob);
                            field(&mut reply, &[1u8; 32]);
                            field(&mut reply, b"signature");
                            reply
                        }
                        None => vec![MSG_DISCONNECT, 0, 0, 0, 3],
                    };
                    // A message to ignore first, as servers may send.
                    let _ = stream.write_all(&packet(&[2, 0, 0, 0, 0])).await;
                    let _ = stream.write_all(&packet(&answer)).await;
                });
            }
        });
        port
    }

    #[test]
    fn reads_keys_however_they_are_written() {
        let ed = sample("ssh-ed25519");
        let rsa = sample("ssh-rsa");
        let ec = sample("ecdsa-sha2-nistp256");
        let b64 = |key: &HostKey| base64::engine::general_purpose::STANDARD.encode(&key.blob);
        // A known_hosts line (hosts with commas, a port), a .pub line, rclone's form, a hashed host.
        let text = format!(
            "# the NAS\n\n[nas.lan]:2222,192.168.1.5 ssh-ed25519 {}\nssh-rsa {} root@nas\n|1|abc=|def= ecdsa-sha2-nistp256 {}\n",
            b64(&ed),
            b64(&rsa),
            b64(&ec)
        );
        let keys = parse(&text).unwrap();
        assert_eq!(keys, vec![ed.clone(), rsa.clone(), ec.clone()]);
        let option = to_option(&keys);
        assert!(!option.contains('\n') && option.starts_with("ssh-ed25519 AAAA"));
        // Its own form reads back the same, and twice the same key is one.
        assert_eq!(parse(&option).unwrap(), keys);
        assert_eq!(parse(&format!("{option}\n{option}")).unwrap(), keys);
        assert!(parse("").unwrap().is_empty() && parse("# nothing\n").unwrap().is_empty());
        for kind in TYPES {
            assert_eq!(parse(&to_option(&[sample(kind)])).unwrap(), vec![sample(kind)], "{kind}");
        }
        let shown = describe(&option);
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[0].kind, "ssh-ed25519");
        assert!(shown[0].sha256.starts_with("SHA256:") && shown[0].sha256.len() == 50 && !shown[0].sha256.ends_with('='));
        assert!(describe("nothing").is_empty());
    }

    #[test]
    fn refuses_what_is_not_a_plain_key() {
        let ed = sample("ssh-ed25519");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&ed.blob);
        let invalid = [
            "nas.lan".to_string(),
            "hello world".to_string(),
            "ssh-ed25519".to_string(),
            "ssh-ed25519 not-base64!".to_string(),
            // The key cut short, another type's name before it, bytes after it.
            format!("ssh-ed25519 {}", &b64[..b64.len() - 8]),
            format!("ssh-rsa {b64}"),
            format!(
                "ssh-ed25519 {}",
                base64::engine::general_purpose::STANDARD.encode([ed.blob.as_slice(), &[0]].concat())
            ),
            // A certificate authority, a revoked key, a certificate, a type not kept.
            format!("@cert-authority *.lan ssh-ed25519 {b64}"),
            format!("@revoked nas.lan ssh-ed25519 {b64}"),
            format!("ssh-ed25519-cert-v01@openssh.com {b64}"),
            format!("ssh-dss {b64}"),
            // A good line does not carry a bad one.
            format!("ssh-ed25519 {b64}\nsomething else"),
        ];
        for text in invalid {
            assert_eq!(parse(&text), Err("host_key_invalid"), "{text}");
        }
        // An RSA key too small, an ECDSA point of another curve's size.
        let mut small = Vec::new();
        field(&mut small, b"ssh-rsa");
        field(&mut small, &[1, 0, 1]);
        field(&mut small, &[0xc3; 64]);
        assert!(key_of(&small).is_none());
        let mut point = Vec::new();
        field(&mut point, b"ecdsa-sha2-nistp384");
        field(&mut point, b"nistp384");
        field(&mut point, &[4u8; 65]);
        assert!(key_of(&point).is_none());
        // More than rclone takes.
        let many: Vec<HostKey> = (0..=MAX_KEYS)
            .map(|index| {
                let mut key = sample("ssh-ed25519");
                let last = key.blob.len() - 1;
                key.blob[last] = u8::try_from(index).unwrap();
                key
            })
            .collect();
        assert_eq!(parse(&to_option(&many)), Err("host_key_too_many"));
        assert_eq!(parse(&to_option(&many[..MAX_KEYS])).unwrap().len(), MAX_KEYS);
        assert_eq!(parse(&"#".repeat(MAX_TEXT + 1)), Err("host_key_too_many"));
    }

    #[test]
    fn packets_are_padded_to_eight() {
        for len in 0..40 {
            let sent = packet(&vec![5u8; len]);
            assert_eq!(sent.len() % 8, 0, "{len}");
            let padding = usize::from(sent[4]);
            assert!(padding >= 4 && sent.len() == 5 + len + padding, "{len}");
            assert_eq!(u32::from_be_bytes(sent[..4].try_into().unwrap()) as usize, sent.len() - 4);
        }
    }

    #[tokio::test]
    async fn takes_the_key_a_server_shows() {
        // The best type the server has: ed25519 before ECDSA before RSA.
        let all = vec![sample("ssh-rsa"), sample("ecdsa-sha2-nistp384"), sample("ssh-ed25519")];
        let port = server(all).await;
        assert_eq!(fetch("127.0.0.1", port).await.unwrap(), sample("ssh-ed25519"));
        let port = server(vec![sample("ssh-rsa"), sample("ecdsa-sha2-nistp384")]).await;
        assert_eq!(fetch("127.0.0.1", port).await.unwrap(), sample("ecdsa-sha2-nistp384"));
        let port = server(vec![sample("ssh-rsa")]).await;
        assert_eq!(fetch("127.0.0.1", port).await.unwrap(), sample("ssh-rsa"));
        // A server with no key of a type kept, one that shows half a key.
        let port = server(Vec::new()).await;
        assert_eq!(fetch("127.0.0.1", port).await.unwrap_err().0, "host_key_none");
        let mut cut = sample("ssh-ed25519");
        cut.blob.truncate(30);
        let port = server(vec![cut]).await;
        assert_eq!(fetch("127.0.0.1", port).await.unwrap_err().0, "host_key_none");
        // Nothing listens, nothing answers, the name is not found, and something that is not SSH.
        let taken = tokio::net::TcpSocket::new_v4().unwrap();
        taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let closed = taken.local_addr().unwrap().port();
        assert_eq!(fetch("127.0.0.1", closed).await.unwrap_err().0, crate::reach::REFUSED);
        let unknown = fetch("nothing-here.invalid", 22).await.unwrap_err();
        assert_eq!(unknown.0, crate::reach::HOST_UNKNOWN);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closes = listener.local_addr().unwrap().port();
        tokio::spawn(async move { while listener.accept().await.is_ok() {} });
        assert_eq!(fetch("127.0.0.1", closes).await.unwrap_err().0, crate::reach::NO_ANSWER);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
            }
        });
        assert_eq!(fetch("127.0.0.1", web).await.unwrap_err().0, "host_key_not_ssh");
    }

    /// The first address of the name says nothing: the key comes from the other, at once.
    #[tokio::test]
    async fn takes_the_key_on_the_address_that_answers() {
        let port = server(vec![sample("ssh-ed25519")]).await;
        let _silent = crate::reach::tests::silent_beside(port).await;
        let shown = tokio::time::timeout(Duration::from_secs(5), fetch("localhost", port)).await;
        assert_eq!(shown.unwrap().unwrap(), sample("ssh-ed25519"));
    }
}
