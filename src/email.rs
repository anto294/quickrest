//! Send a notification by email: a small SMTP client that never speaks in clear text.
//!
//! "tls" connects with TLS from the start (port 465); "starttls" connects in clear, asks
//! for STARTTLS and stops when the server does not offer it (port 587): the password and
//! the message never cross the network unencrypted. The server's certificate is checked
//! against the system's authorities. The connection goes through notify::connect, so the
//! same addresses are refused (the server itself, link-local).
//!
//! What a server sends before the TLS handshake is never trusted after it: anything left
//! in the buffer when STARTTLS is accepted ends the session (the old STARTTLS injection).
//! Addresses come checked from the settings (config::settings_from_json): no line break
//! can reach a command or a header; the subject and the text are sent in base64.

use std::net::IpAddr;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::config::Settings;
use crate::notify::{self, Given, NOTIFY_FAILED, NotifyError};
use crate::random;

/// The whole email (connection, TLS, every command) takes at most this long.
pub const EMAIL_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest line of an answer read.
const MAX_LINE: usize = 1024;
/// The most lines of one answer read.
const MAX_LINES: usize = 64;
/// The most characters of a subject.
const SUBJECT_LENGTH: usize = 130;
/// The most bytes of text in one encoded word of a header. A line that holds one may have 76
/// characters: 9 are "Subject: " on the first, 12 "=?UTF-8?B?" and "?=", the others four for
/// every three bytes.
const ENCODED_WORD: usize = 39;
/// The name the client gives in EHLO.
const CLIENT_NAME: &str = "quickrest.localdomain";

// ---------------------------
//   Email
// ---------------------------
/// Where and how to send: from the settings, with the password of the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    /// The server.
    pub host: String,
    /// Its port.
    pub port: u16,
    /// TLS from the start (true) or STARTTLS (false).
    pub implicit_tls: bool,
    /// The user name, empty to send without logging in.
    pub user: String,
    /// The password.
    pub password: String,
    /// The sender.
    pub from: String,
    /// The recipients.
    pub to: Vec<String>,
}

// ---------------------------
//   Email impl
// ---------------------------
impl Email {
    /// The email settings, or None when email is not the format or no server is set.
    pub fn of(settings: &Settings, password: &str) -> Option<Self> {
        if settings.notify_format != "email" || settings.email_host.is_empty() || settings.email_to.is_empty() {
            return None;
        }
        Some(Self {
            host: settings.email_host.clone(),
            port: u16::try_from(settings.email_port).unwrap_or(465),
            implicit_tls: settings.email_security != "starttls",
            user: settings.email_user.clone(),
            password: password.to_string(),
            from: settings.email_from.clone(),
            to: settings.email_to.clone(),
        })
    }
}

// ---------------------------
//   send
// ---------------------------
/// Send text by email within EMAIL_TIMEOUT; urgent marks the subject and the priority.
pub async fn send(email: &Email, text: &str, urgent: bool) -> Result<(), NotifyError> {
    send_with(email, text, urgent, notify::forbidden_ip).await
}

/// send, with the rule of the addresses refused (the tests reach a server on loopback).
async fn send_with(email: &Email, text: &str, urgent: bool, forbidden: fn(IpAddr) -> bool) -> Result<(), NotifyError> {
    let message = compose(email, text, urgent);
    let given = Given::default();
    let work = async {
        let (stream, name) = notify::connect(&email.host, email.port, forbidden).await?;
        if email.implicit_tls {
            let tls = notify::tls_over(stream, name).await?;
            let mut session = BufReader::new(tls);
            expect(&mut session, 220).await?;
            let features = ehlo(&mut session).await?;
            deliver(&mut session, email, &features, &message, &given).await
        } else {
            let mut plain = BufReader::new(stream);
            expect(&mut plain, 220).await?;
            starttls(&mut plain).await?;
            let tls = notify::tls_over(plain.into_inner(), name).await?;
            let mut session = BufReader::new(tls);
            let features = ehlo(&mut session).await?;
            deliver(&mut session, email, &features, &message, &given).await
        }
    };
    let where_ = format!("{}:{}", email.host, email.port);
    match tokio::time::timeout(EMAIL_TIMEOUT, work).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(given.error(&where_, &err.text, err.code)),
        Err(_) => {
            let text = format!("no answer in {} s", EMAIL_TIMEOUT.as_secs());
            Err(given.error(&where_, &text, NOTIFY_FAILED))
        }
    }
}

// ---------------------------
//   encoded_words
// ---------------------------
/// A header's text as RFC 2047 writes one that is not plain ASCII: words short enough for the
/// line of each (ENCODED_WORD), of whole characters, on a line of their own.
fn encoded_words(text: &str) -> String {
    let mut parts = vec![String::new()];
    for c in text.chars() {
        if parts.last().is_some_and(|part| part.len() + c.len_utf8() > ENCODED_WORD) {
            parts.push(String::new());
        }
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    let words: Vec<String> = parts
        .iter()
        .map(|part| format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(part)))
        .collect();
    words.join("\r\n ")
}

// ---------------------------
//   compose
// ---------------------------
/// The message: headers and the text in base64, lines ending in CRLF.
fn compose(email: &Email, text: &str, urgent: bool) -> String {
    // The subject is the first line, with the program's name in front, once (most texts start
    // with it, after the install's name when one is set): a mailbox can filter on it.
    let first = notify::titled(text.lines().next().unwrap_or_default());
    let subject: String = first.chars().take(SUBJECT_LENGTH).collect();
    let body = base64::engine::general_purpose::STANDARD.encode(text);
    let mut lines = vec![
        format!("From: QuickRest <{}>", email.from),
        format!("To: {}", email.to.join(",\r\n ")),
        format!("Subject: {}", encoded_words(&subject)),
        format!("Date: {}", crate::clock::mail_date()),
        format!("Message-ID: <{}@quickrest>", random::token(24)),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
        "Content-Transfer-Encoding: base64".to_string(),
        "Auto-Submitted: auto-generated".to_string(),
    ];
    if urgent {
        lines.push("X-Priority: 1".to_string());
        lines.push("Importance: high".to_string());
    }
    lines.push(String::new());
    // base64 has no dot: no line can need dot-stuffing.
    lines.extend(
        body.as_bytes()
            .chunks(76)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned()),
    );
    let mut message = lines.join("\r\n");
    message.push_str("\r\n");
    message
}

// ---------------------------
//   starttls
// ---------------------------
/// Ask a server spoken to in clear for STARTTLS: an error when it does not offer it.
async fn starttls<S>(session: &mut BufReader<S>) -> Result<(), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let features = ehlo(session).await?;
    if !features.iter().any(|f| f.eq_ignore_ascii_case("STARTTLS")) {
        return Err(NotifyError::failed(
            "the server does not offer STARTTLS: nothing is sent in clear",
        ));
    }
    command(session, "STARTTLS", 220).await?;
    if !session.buffer().is_empty() {
        return Err(NotifyError::failed("the server sent data before TLS started"));
    }
    Ok(())
}

// ---------------------------
//   ehlo
// ---------------------------
/// Greet the server; what it offers, one keyword line each (the first line, its name, left out).
async fn ehlo<S>(session: &mut BufReader<S>) -> Result<Vec<String>, NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let lines = command(session, &format!("EHLO {CLIENT_NAME}"), 250).await?;
    Ok(lines.into_iter().skip(1).collect())
}

// ---------------------------
//   deliver
// ---------------------------
/// Over TLS: log in when a user is set, then the envelope, the message and QUIT.
async fn deliver<S>(
    session: &mut BufReader<S>,
    email: &Email,
    features: &[String],
    message: &str,
    given: &Given,
) -> Result<(), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !email.user.is_empty() {
        login(session, email, features).await?;
    }
    command(session, &format!("MAIL FROM:<{}>", email.from), 250).await?;
    for to in &email.to {
        command(session, &format!("RCPT TO:<{to}>"), 250).await?;
    }
    command(session, "DATA", 354).await?;
    write(session, &format!("{message}.\r\n")).await?;
    given.set(true);
    let (code, _, shown) = answer(session).await?;
    given.set(false);
    wanted(code, 250, &shown)?;
    // The message is accepted: an error of QUIT changes nothing.
    let _ = command(session, "QUIT", 221).await;
    Ok(())
}

// ---------------------------
//   login
// ---------------------------
/// AUTH PLAIN, or AUTH LOGIN when the server offers only that.
async fn login<S>(session: &mut BufReader<S>, email: &Email, features: &[String]) -> Result<(), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let methods: Vec<String> = features
        .iter()
        .filter_map(|f| {
            f.get(..5)
                .filter(|p| p.eq_ignore_ascii_case("AUTH "))
                .map(|_| f[5..].to_ascii_uppercase())
        })
        .flat_map(|m| m.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect();
    let b64 = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
    if methods.iter().any(|m| m == "PLAIN") {
        let token = b64(&format!("\0{}\0{}", email.user, email.password));
        command(session, &format!("AUTH PLAIN {token}"), 235).await.map(|_| ())
    } else if methods.iter().any(|m| m == "LOGIN") {
        command(session, "AUTH LOGIN", 334).await?;
        command(session, &b64(&email.user), 334).await?;
        command(session, &b64(&email.password), 235).await.map(|_| ())
    } else {
        Err(NotifyError::failed(
            "the server offers no login this client knows (PLAIN, LOGIN)",
        ))
    }
}

// ---------------------------
//   command
// ---------------------------
/// Send one command line and read its answer, which must have the code wanted; the answer's lines.
async fn command<S>(session: &mut BufReader<S>, line: &str, wanted: u16) -> Result<Vec<String>, NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    write(session, &format!("{line}\r\n")).await?;
    expect(session, wanted).await.map_err(|err| {
        // Never the arguments of a login in the log.
        let verb = line.split_whitespace().next().unwrap_or_default();
        let secret_line = wanted == 235 || (wanted == 334 && !line.contains(' '));
        let shown = if secret_line || verb.eq_ignore_ascii_case("AUTH") {
            "AUTH"
        } else {
            verb
        };
        NotifyError::failed(format!("{shown}: {}", err.text))
    })
}

// ---------------------------
//   write
// ---------------------------
/// Write and flush.
async fn write<S>(session: &mut BufReader<S>, text: &str) -> Result<(), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let stream = session.get_mut();
    stream
        .write_all(text.as_bytes())
        .await
        .map_err(|err| NotifyError::failed(format!("write: {err}")))?;
    stream
        .flush()
        .await
        .map_err(|err| NotifyError::failed(format!("write: {err}")))
}

// ---------------------------
//   expect
// ---------------------------
/// Read one answer: its lines; an error unless its code is the one asked for.
async fn expect<S>(session: &mut BufReader<S>, asked: u16) -> Result<Vec<String>, NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (code, lines, shown) = answer(session).await?;
    wanted(code, asked, &shown).map(|()| lines)
}

// ---------------------------
//   wanted
// ---------------------------
/// An error, with the line shown, unless an answer's code is the one asked for. 251 is as good
/// as 250: a recipient taken, whose mail goes on to another address.
fn wanted(code: u16, asked: u16, shown: &str) -> Result<(), NotifyError> {
    if code == asked || (code, asked) == (251, 250) {
        return Ok(());
    }
    Err(NotifyError::failed(format!("the server answered {shown}")))
}

// ---------------------------
//   answer
// ---------------------------
/// Read one answer (its lines "250-..." up to "250 ..."): its code, its lines, and the last
/// one whole, as a message shows it.
async fn answer<S>(session: &mut BufReader<S>) -> Result<(u16, Vec<String>, String), NotifyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut lines = Vec::new();
    loop {
        let mut raw = Vec::new();
        let read = (&mut *session)
            .take(u64::try_from(MAX_LINE).unwrap_or(1024))
            .read_until(b'\n', &mut raw)
            .await
            .map_err(|err| NotifyError::failed(format!("read: {err}")))?;
        if read == 0 {
            return Err(NotifyError::failed("the server closed the connection"));
        }
        let line = String::from_utf8_lossy(&raw).trim_end().to_string();
        let code = line.get(..3).and_then(|c| c.parse::<u16>().ok());
        let Some(code) = code else {
            return Err(NotifyError::failed("not an SMTP answer"));
        };
        let last = line.as_bytes().get(3) != Some(&b'-');
        lines.push(line.get(4..).unwrap_or_default().to_string());
        if last {
            return Ok((code, lines, line.chars().take(200).collect()));
        }
        if lines.len() >= MAX_LINES {
            return Err(NotifyError::failed("an answer too long"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An email to a server on loopback.
    fn email(port: u16, user: &str) -> Email {
        Email {
            host: "127.0.0.1".into(),
            port,
            implicit_tls: false,
            user: user.into(),
            password: "pw".into(),
            from: "backup@example.com".into(),
            to: vec!["a@example.com".into(), "b@example.com".into()],
        }
    }

    /// Play a server: for each command read, the answer given; everything read is returned.
    async fn server<S>(mut stream: S, script: Vec<(&'static str, &'static str)>) -> String
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut seen = String::new();
        stream.write_all(b"220 mail ready\r\n").await.unwrap();
        for (until, answer) in script {
            let mut buffer = vec![0u8; 4096];
            loop {
                let n = stream.read(&mut buffer).await.unwrap();
                if n == 0 {
                    return seen;
                }
                seen.push_str(&String::from_utf8_lossy(&buffer[..n]));
                if seen.ends_with(until) {
                    break;
                }
            }
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
        seen
    }

    #[tokio::test]
    async fn a_whole_session_over_tls() {
        let (client, far) = tokio::io::duplex(65536);
        let script = vec![
            ("\r\n", "250-mail\r\n250-AUTH LOGIN PLAIN\r\n250 SIZE 1000\r\n"),
            ("\r\n", "235 ok\r\n"),
            ("\r\n", "250 ok\r\n"),
            ("\r\n", "250 ok\r\n"),
            ("\r\n", "550 nobody of that name\r\n"),
        ];
        let played = tokio::spawn(server(far, script));
        let mut session = BufReader::new(client);
        expect(&mut session, 220).await.unwrap();
        let features = ehlo(&mut session).await.unwrap();
        assert_eq!(features, ["AUTH LOGIN PLAIN", "SIZE 1000"]);
        // The second recipient is refused.
        let given = Given::default();
        let err = deliver(&mut session, &email(1, "me"), &features, "x\r\n", &given)
            .await
            .unwrap_err();
        assert!(err.text.contains("RCPT") && err.text.contains("550"), "{err}");
        let seen = played.await.unwrap();
        let token = base64::engine::general_purpose::STANDARD.encode("\0me\0pw");
        assert!(seen.contains(&format!("AUTH PLAIN {token}\r\n")), "{seen}");
        assert!(seen.contains("MAIL FROM:<backup@example.com>\r\nRCPT TO:<a@example.com>\r\nRCPT TO:<b@example.com>\r\n"));
    }

    #[tokio::test]
    async fn the_message_ends_with_a_dot() {
        let (client, far) = tokio::io::duplex(65536);
        let script = vec![
            ("\r\n", "250 mail\r\n"),
            ("\r\n", "250 ok\r\n"),
            ("\r\n", "250 ok\r\n"),
            ("\r\n", "251 taken, and forwarded\r\n"),
            ("DATA\r\n", "354 go\r\n"),
            ("\r\n.\r\n", "250 queued\r\n"),
            ("QUIT\r\n", "221 bye\r\n"),
        ];
        let played = tokio::spawn(server(far, script));
        let mut session = BufReader::new(client);
        expect(&mut session, 220).await.unwrap();
        let features = ehlo(&mut session).await.unwrap();
        let mail = email(1, "");
        let message = compose(&mail, "Backup of Photos failed\nsecond line", true);
        deliver(&mut session, &mail, &features, &message, &Given::default())
            .await
            .unwrap();
        let seen = played.await.unwrap();
        assert!(!seen.contains("AUTH"), "no login without a user");
        assert!(seen.contains("X-Priority: 1\r\n"));
        assert!(seen.contains("To: a@example.com,\r\n b@example.com\r\n"));
        let body = base64::engine::general_purpose::STANDARD.encode("Backup of Photos failed\nsecond line");
        assert!(seen.contains(&body));
        // The program's name is in the subject once, whether the text starts with it or not.
        let subject = |text: &str| {
            let message = compose(&mail, text, false);
            let (_, rest) = message.split_once("\r\nSubject: ").unwrap();
            let (header, _) = rest.split_once("\r\nDate: ").unwrap();
            for line in format!("Subject: {header}").split("\r\n") {
                assert!(line.len() <= 76, "{} characters: {line}", line.len());
            }
            // Each word is whole characters by itself.
            let words = header.split("\r\n ").map(|word| {
                let coded = word.strip_prefix("=?UTF-8?B?").and_then(|word| word.strip_suffix("?="));
                let text = base64::engine::general_purpose::STANDARD.decode(coded.unwrap()).unwrap();
                String::from_utf8(text).unwrap()
            });
            words.collect::<String>()
        };
        let long = "Copia di «Città e perché» non riuscita: ".repeat(6);
        assert_eq!(
            subject(&long),
            format!("QuickRest: {long}").chars().take(SUBJECT_LENGTH).collect::<String>()
        );
        assert_eq!(subject("Backup of Photos failed\nmore"), "QuickRest: Backup of Photos failed");
        assert_eq!(subject("QuickRest: test notification"), "QuickRest: test notification");
        assert_eq!(
            subject("[nas] QuickRest: test notification"),
            "QuickRest: [nas] test notification"
        );
        assert!(seen.ends_with("\r\n.\r\nQUIT\r\n"));
    }

    /// A server that goes away with the whole message may have kept it; one that refuses it did not.
    #[tokio::test]
    async fn a_message_that_may_have_arrived() {
        for (answer, code) in [(None, notify::NOTIFY_UNANSWERED), (Some("451 try later\r\n"), NOTIFY_FAILED)] {
            let (client, far) = tokio::io::duplex(65536);
            let mut script = vec![("\r\n", "250 ok\r\n"); 3];
            script.push(("DATA\r\n", "354 go\r\n"));
            script.push(("\r\n.\r\n", answer.unwrap_or_default()));
            let played = tokio::spawn(server(far, script));
            let mut session = BufReader::new(client);
            expect(&mut session, 220).await.unwrap();
            let (mail, given) = (email(1, ""), Given::default());
            let err = deliver(&mut session, &mail, &[], "x\r\n", &given).await.unwrap_err();
            let err = given.error("mail", &err.text, err.code);
            assert_eq!((err.code, err.may_pass()), (code, answer.is_some()), "{err}");
            assert!(played.await.unwrap().ends_with("\r\n.\r\n"));
        }
    }

    #[tokio::test]
    async fn starttls_is_required_and_clean() {
        // Not offered: nothing more is sent.
        let (client, far) = tokio::io::duplex(4096);
        let played = tokio::spawn(server(far, vec![("\r\n", "250-mail\r\n250 AUTH PLAIN\r\n")]));
        let mut session = BufReader::new(client);
        expect(&mut session, 220).await.unwrap();
        let err = starttls(&mut session).await.unwrap_err();
        assert!(err.text.contains("STARTTLS"));
        drop(session);
        assert!(!played.await.unwrap().contains("AUTH"));
        // Offered, but data comes with the go-ahead: refused.
        let (client, far) = tokio::io::duplex(4096);
        let script = vec![
            ("\r\n", "250-mail\r\n250 STARTTLS\r\n"),
            ("STARTTLS\r\n", "220 go\r\n250 injected\r\n"),
        ];
        tokio::spawn(server(far, script));
        let mut session = BufReader::new(client);
        expect(&mut session, 220).await.unwrap();
        let err = starttls(&mut session).await.unwrap_err();
        assert!(err.text.contains("before TLS"), "{err}");
    }

    #[tokio::test]
    async fn login_methods_and_bad_answers() {
        // LOGIN only.
        let (client, far) = tokio::io::duplex(4096);
        let script = vec![
            ("\r\n", "334 VXNlcm5hbWU6\r\n"),
            ("\r\n", "334 UGFzc3dvcmQ6\r\n"),
            ("\r\n", "535 no\r\n"),
        ];
        let played = tokio::spawn(server(far, script));
        let mut session = BufReader::new(client);
        expect(&mut session, 220).await.unwrap();
        let err = login(&mut session, &email(1, "me"), &["AUTH LOGIN".into()])
            .await
            .unwrap_err();
        assert!(!err.text.contains("pw") && err.text.contains("535"), "{err}");
        let seen = played.await.unwrap();
        assert!(seen.starts_with("AUTH LOGIN\r\nbWU=\r\ncHc=\r\n"), "{seen}");
        // No known method.
        let (client, _far) = tokio::io::duplex(64);
        let mut session = BufReader::new(client);
        assert!(login(&mut session, &email(1, "me"), &["AUTH CRAM-MD5".into()]).await.is_err());
        // Not SMTP, closed.
        let (client, mut far) = tokio::io::duplex(64);
        far.write_all(b"hello\r\n").await.unwrap();
        let mut session = BufReader::new(client);
        assert!(expect(&mut session, 220).await.unwrap_err().text.contains("not an SMTP"));
        drop(far);
        assert!(expect(&mut session, 220).await.unwrap_err().text.contains("closed"));
    }

    #[tokio::test]
    async fn settings_and_refused_addresses() {
        let mut settings = Settings::default();
        assert!(Email::of(&settings, "pw").is_none());
        settings.notify_format = "email".into();
        settings.email_host = "mail.example.com".into();
        settings.email_to = vec!["a@example.com".into()];
        settings.email_security = "starttls".into();
        settings.email_port = 587;
        let email_settings = Email::of(&settings, "pw").unwrap();
        assert!(!email_settings.implicit_tls);
        assert_eq!(email_settings.port, 587);
        // The server itself is refused before any connection.
        let err = send(&email(25, ""), "x", false).await.unwrap_err();
        assert_eq!(err.code, notify::NOTIFY_FORBIDDEN);
        // A server on loopback that offers no STARTTLS: refused, nothing sent in clear.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            server(stream, vec![("\r\n", "250 mail\r\n")]).await
        });
        let err = send_with(&email(port, "me"), "x", false, |_| false).await.unwrap_err();
        assert!(err.text.contains("STARTTLS"), "{err}");
        assert!(!accepted.await.unwrap().contains("AUTH"));
    }
}
