//! Signing in to the service of a storage through a browser, from the page or from the terminal (cli/signin.rs).
//!
//! Google Drive, Dropbox and others have no password to write down: a person signs in on their
//! page and approves, and the program gets a token. "rclone authorize" does it: it listens on a
//! port of this machine and names a page of the service; the service sends the browser back to
//! that port with a code, which rclone exchanges for the token. The browser is seldom on this
//! machine: it ends on an address that does not open, http://127.0.0.1:53682/, with the code in
//! it. So the page has that address pasted, and it is brought to rclone from here. Nothing is
//! installed on the computer of who signs in; a browser that is on this machine needs no pasting.
//!
//! The token never goes to the browser: it stays here, in memory, until the storage is saved with
//! the ID of the sign-in. rclone gets the client's secret on stdin, never in its command line,
//! which every local user can read.
//!
//! One at a time: rclone listens on the one port that the services know. A new one ends the one
//! before.
//!
//! OneDrive has one more question after the token, which drive it is: it is asked here, of the service
//! and not of the person (onedrive.rs).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use http_body_util::Empty;
use hyper::Request;
use hyper::body::Bytes;
use hyper::header::{HOST, LOCATION};
use hyper_util::rt::TokioIo;
use nix::sys::signal::Signal;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Lines};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::onedrive;
use crate::procs::{Running, read_start};
use crate::rclone::{Rclone, RcloneError, TOKEN};

/// How long rclone may take to name the service's page.
const START_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 20 });
/// How long a person may take to sign in.
const LIMIT: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 30 * 60 });
/// How long a token waits for its storage to be saved.
const KEPT: Duration = Duration::from_secs(60 * 60);
/// How long the exchange of a code may take, once it was brought to rclone.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(45);
/// How long rclone may take to answer on its port, and to leave it.
const LOCAL_LIMIT: Duration = Duration::from_secs(10);
/// The output of rclone kept: the token, and what it set beside it.
const OUTPUT_LIMIT: usize = 256 * 1024;
/// The last lines of what rclone says that are kept, for the reason of a failure.
const LINES_KEPT: usize = 20;
/// The longest address taken from who signs in.
const ADDRESS_LIMIT: usize = 16 * 1024;
/// What a token is given for: with another of these the storage is not what was signed in to.
const GIVEN: [&str; 7] = [
    onedrive::ACCESS,
    "auth_url",
    "client_id",
    "region",
    "scope",
    "tenant",
    "token_url",
];

// ---------------------------
//   Outcome
// ---------------------------
/// How a sign-in goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Somebody is signing in.
    Waiting,
    /// Done: the token, and the options that go with it.
    Done(BTreeMap<String, String>),
    /// It ended without: the page's code, and what was said.
    Failed(&'static str, String),
}

impl Outcome {
    /// For the page: never the token.
    pub fn shown(&self) -> Value {
        match self {
            Self::Waiting => json!({"state": "waiting"}),
            Self::Done(_) => json!({"state": "done"}),
            Self::Failed(code, text) => json!({"state": "failed", "code": code, "params": {"text": text}}),
        }
    }
}

// ---------------------------
//   SignIn
// ---------------------------
/// One sign-in.
pub struct SignIn {
    /// Its ID.
    pub id: String,
    /// The page of the service, for the browser.
    pub address: String,
    /// rclone's type.
    kind: String,
    /// What it was begun with, of GIVEN.
    given: BTreeMap<String, String>,
    /// Where the browser comes back to, as the service was told.
    pub back: String,
    /// Where rclone listens.
    port: Url,
    /// What tells this one from any other in the address that the browser comes back to.
    state: String,
    /// How it goes.
    outcome: watch::Receiver<Outcome>,
    /// Ends it, and forgets the token.
    over: CancellationToken,
}

impl Drop for SignIn {
    /// rclone does not go on listening for one that nobody follows.
    fn drop(&mut self) {
        self.over.cancel();
    }
}

impl SignIn {
    /// How it goes now.
    pub fn now(&self) -> Outcome {
        self.outcome.borrow().clone()
    }

    /// Bring rclone the address that the browser came back to, as it was pasted, and wait for what comes of
    /// it. An address of something else is told as such, and the sign-in goes on.
    pub async fn answer(&self, pasted: &str) -> Result<Outcome, &'static str> {
        let query = code_of(pasted, &self.state)?;
        let mut outcome = self.outcome.clone();
        if *outcome.borrow() == Outcome::Waiting {
            let mut there = self.port.clone();
            there.set_path("/");
            there.set_query(Some(&query));
            // Its page is for a browser; what came of it is told when it ends.
            let _ = local(&there).await;
            let _ = tokio::time::timeout(EXCHANGE_LIMIT, outcome.wait_for(|now| *now != Outcome::Waiting)).await;
        }
        let now = outcome.borrow().clone();
        Ok(now)
    }

    /// The options that a storage gets from it, as it is saved: refused when it is another service's, or was
    /// given for another client or permission, and when it has not ended well.
    pub fn options(&self, kind: &str, options: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, &'static str> {
        if kind != self.kind || given(kind, options) != self.given {
            return Err("sign_in_changed");
        }
        match self.now() {
            Outcome::Done(found) => Ok(found),
            Outcome::Waiting => Err("sign_in_waiting"),
            Outcome::Failed(..) => Err("sign_in_over"),
        }
    }
}

// ---------------------------
//   SignIns
// ---------------------------
/// The sign-in under way, or that a storage has still to be saved with.
#[derive(Default)]
pub struct SignIns {
    /// It.
    current: Mutex<Option<Arc<SignIn>>>,
    /// Held while one begins: of two at once, the second ends the first.
    begins: tokio::sync::Mutex<()>,
    /// Held while rclone has the port.
    port: Arc<tokio::sync::Mutex<()>>,
}

/// The lock of a mutex; what panicked with it left it whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SignIns {
    /// Begin one with a service (rclone's type) and the options of its storage, secrets included. The one
    /// before ends.
    pub async fn begin(
        &self,
        rclone: &Rclone,
        kind: &str,
        options: &BTreeMap<String, String>,
    ) -> Result<Arc<SignIn>, RcloneError> {
        let _turn = self.begins.lock().await;
        self.end(|_| true);
        let Ok(port) = tokio::time::timeout(LOCAL_LIMIT, Arc::clone(&self.port).lock_owned()).await else {
            return Err(RcloneError::new("another sign-in is ending", "sign_in_busy"));
        };
        // What to ask for, in the form in which rclone takes it: with its token that of before is not sent.
        let asked: BTreeMap<&str, &str> = options
            .iter()
            .filter(|(name, _)| *name != TOKEN)
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let asked = STANDARD_NO_PAD.encode(json!(asked).to_string());
        let input = format!("{kind}\0{asked}\0");
        // No file: nothing of this is kept by rclone.
        let args = ["authorize", "--auth-no-open-browser", "--config=/dev/null"];
        let more = [("QR_ARGS_STDIN", "1"), ("RCLONE_CONFIG_PASS", "")];
        let mut running = rclone.start(&args, Some(input.into_bytes()), &more)?;
        let (Some(stdout), Some(stderr)) = (running.child().stdout.take(), running.child().stderr.take()) else {
            return Err(RcloneError::new("rclone has no output", "rclone_failed"));
        };
        let mut said = Said::default();
        let mut lines = BufReader::new(stderr).lines();
        let link = match tokio::time::timeout(START_LIMIT, said.link(&mut lines)).await {
            Ok(Some(link)) => link,
            Ok(None) => return Err(said.error()),
            Err(_) => return Err(RcloneError::new("rclone did not answer in time", "rclone_timeout")),
        };
        let page = local(&link).await.ok().and_then(|page| Url::parse(&page).ok());
        let Some(page) = page.filter(|page| page.scheme() == "https" || of_this_machine(page)) else {
            return Err(RcloneError::new("rclone named no page to sign in", "sign_in_failed"));
        };
        let told = |wanted: &str| {
            let mut pairs = page.query_pairs();
            pairs.find(|(name, _)| name == wanted).map(|(_, value)| value.into_owned())
        };
        let state = told("state").unwrap_or_default();
        // The same port has two names, and each service knows it by one of them.
        let back = told("redirect_uri").filter(|back| Url::parse(back).is_ok_and(|back| of_this_machine(&back)));
        let back = back.unwrap_or_else(|| link.origin().ascii_serialization() + "/");
        let (tell, outcome) = watch::channel(Outcome::Waiting);
        let over = CancellationToken::new();
        let sign_in = Arc::new(SignIn {
            id: crate::random::token(24),
            address: page.to_string(),
            kind: kind.to_string(),
            given: given(kind, options),
            back,
            port: link,
            state,
            outcome,
            over: over.clone(),
        });
        let asks_where = (kind == onedrive::KIND).then(|| options.clone());
        tokio::spawn(async move {
            let ended = tokio::select! {
                ended = said.end(&mut running, stdout, &mut lines) => ended,
                () = tokio::time::sleep(LIMIT) => Outcome::Failed("sign_in_late", String::new()),
                () = over.cancelled() => Outcome::Failed("sign_in_over", String::new()),
            };
            running.stop(Signal::SIGINT).await;
            drop(port);
            let ended = match (ended, asks_where) {
                (Outcome::Done(found), Some(options)) => tokio::select! {
                    ended = placed(&options, found) => ended,
                    () = over.cancelled() => Outcome::Failed("sign_in_over", String::new()),
                },
                (ended, _) => ended,
            };
            let _ = tell.send(ended);
            tokio::select! {
                () = tokio::time::sleep(KEPT) => {}
                () = over.cancelled() => {}
            }
            let _ = tell.send(Outcome::Failed("sign_in_over", String::new()));
        });
        *lock(&self.current) = Some(Arc::clone(&sign_in));
        Ok(sign_in)
    }

    /// The one with an ID, if it is not over.
    pub fn find(&self, id: &str) -> Option<Arc<SignIn>> {
        lock(&self.current).as_ref().filter(|one| one.id == id).cloned()
    }

    /// End the one with an ID, and forget its token: it was saved, or is given up.
    pub fn forget(&self, id: &str) {
        self.end(|one| one.id == id);
    }

    /// End the one there is, and wait for rclone to leave its port: the core stops, and it would go on
    /// listening for one that nobody can finish.
    pub async fn stop(&self) {
        self.end(|_| true);
        let _ = tokio::time::timeout(LOCAL_LIMIT, self.port.lock()).await;
    }

    /// End the one there is, if it is one of those: also while its answer is waited for.
    fn end(&self, which: impl Fn(&SignIn) -> bool) {
        let ended = lock(&self.current).take_if(|one| which(one));
        if let Some(one) = ended {
            one.over.cancel();
        }
    }
}

// ---------------------------
//   Said
// ---------------------------
/// What rclone says while it waits, its last lines.
#[derive(Default)]
struct Said(VecDeque<String>);

impl Said {
    /// Keep a line.
    fn add(&mut self, line: &str) {
        if !line.trim().is_empty() {
            self.0.push_back(crate::text::clip(line.trim(), 2000));
            if self.0.len() > LINES_KEPT {
                self.0.pop_front();
            }
        }
    }

    /// Read until rclone names the address, on this machine, that leads to the service's page.
    async fn link<R: AsyncRead + Unpin>(&mut self, lines: &mut Lines<BufReader<R>>) -> Option<Url> {
        while let Ok(Some(line)) = lines.next_line().await {
            let link = line.split_once("link: ").and_then(|(_, link)| Url::parse(link.trim()).ok());
            if let Some(link) = link.filter(of_this_machine) {
                return Some(link);
            }
            self.add(&line);
        }
        None
    }

    /// Wait for rclone to end: the token that it prints, or why there is none.
    async fn end<R, W>(&mut self, running: &mut Running, stdout: W, lines: &mut Lines<BufReader<R>>) -> Outcome
    where
        R: AsyncRead + Unpin,
        W: AsyncRead + Unpin,
    {
        let (out, ()) = tokio::join!(read_start(stdout, OUTPUT_LIMIT), async {
            while let Ok(Some(line)) = lines.next_line().await {
                self.add(&line);
            }
        });
        let ended = running.wait().await;
        match printed(&String::from_utf8_lossy(&out)) {
            Some(found) if ended.is_ok_and(|status| status.success()) => Outcome::Done(found),
            _ => {
                let err = self.error();
                Outcome::Failed(err.code, err.text)
            }
        }
    }

    /// Why it failed, in rclone's words, and the page's code for it.
    fn error(&self) -> RcloneError {
        let all = self.0.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
        let code = if all.contains("access_denied") {
            "sign_in_refused"
        } else if all.contains("invalid_client") || all.contains("unauthorized_client") {
            "sign_in_client"
        } else if all.contains("invalid_grant") {
            "sign_in_code"
        } else if all.contains("address already in use") {
            "sign_in_busy"
        } else {
            "sign_in_failed"
        };
        let words = |line: &&String| !["Help:", "Code:"].contains(&line.as_str());
        let last = self.0.iter().rev().find(words).map(String::as_str).unwrap_or_default();
        let text = last.rsplit_once("Fatal error: ").map_or(last, |(_, text)| text);
        RcloneError::new(text.trim_start_matches("Description: "), code)
    }
}

// ---------------------------
//   placed
// ---------------------------
/// A sign-in to OneDrive with what rclone wants beside the token: where the storage with these options is.
async fn placed(options: &BTreeMap<String, String>, mut found: BTreeMap<String, String>) -> Outcome {
    match onedrive::place(options, found.get(TOKEN).map_or("", String::as_str)).await {
        Ok(place) => {
            found.extend(place);
            Outcome::Done(found)
        }
        Err((code, said)) => Outcome::Failed(code, said),
    }
}

// ---------------------------
//   given
// ---------------------------
/// What a token is given for, of the options of a storage of a kind; and what of it was looked at with the token.
fn given(kind: &str, options: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let place: &[&str] = if kind == onedrive::KIND { &onedrive::PLACE } else { &[] };
    let kept = |(name, value): &(&String, &String)| {
        (GIVEN.contains(&name.as_str()) || place.contains(&name.as_str())) && !value.is_empty()
    };
    options
        .iter()
        .filter(kept)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

// ---------------------------
//   printed
// ---------------------------
/// The options that rclone prints once somebody signed in, the token among them: base64 of their JSON,
/// between two lines for who would copy it.
fn printed(out: &str) -> Option<BTreeMap<String, String>> {
    let blob = out.split_once("--->")?.1.split_once("<---")?.0.trim();
    let text = STANDARD_NO_PAD
        .decode(blob.trim_end_matches('='))
        .or_else(|_| STANDARD.decode(blob))
        .ok()?;
    let found: BTreeMap<String, String> = serde_json::from_slice(&text).ok()?;
    found.get(TOKEN).is_some_and(|token| token.starts_with('{')).then_some(found)
}

// ---------------------------
//   code_of
// ---------------------------
/// The query of an address that the browser came back to, as it was pasted: sign_in_address when it is none,
/// sign_in_other when it is that of another sign-in. The browser may leave its http:// out.
fn code_of(pasted: &str, state: &str) -> Result<String, &'static str> {
    let pasted = pasted.trim();
    if pasted.len() > ADDRESS_LIMIT || pasted.contains(char::is_whitespace) {
        return Err("sign_in_address");
    }
    let query = pasted.split_once('?').map(|(_, query)| query).unwrap_or_default();
    let query = query.split('#').next().unwrap_or_default();
    let has = |wanted: &str| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| value.into_owned())
            .filter(|value| !value.is_empty())
    };
    // The service's own page, copied before it was left, has a state and neither of these.
    if has("code").is_none() && has("error").is_none() {
        return Err("sign_in_address");
    }
    match has("state") {
        Some(found) if found == state => Ok(query.to_string()),
        Some(_) => Err("sign_in_other"),
        None => Err("sign_in_address"),
    }
}

// ---------------------------
//   of_this_machine
// ---------------------------
/// Whether an address is one of this machine, that only what runs here can listen on.
fn of_this_machine(address: &Url) -> bool {
    address.scheme() == "http" && ["127.0.0.1", "localhost"].contains(&address.host_str().unwrap_or_default())
}

// ---------------------------
//   local
// ---------------------------
/// Ask for an address of this machine: where it leads, "" when nowhere. No proxy is asked for it.
async fn local(address: &Url) -> Result<String, String> {
    let work = async {
        let port = address.port_or_known_default().unwrap_or(80);
        let stream = TcpStream::connect(("127.0.0.1", port)).await.map_err(|err| err.to_string())?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|err| err.to_string())?;
        let driver = tokio::spawn(connection);
        let path = format!("{}?{}", address.path(), address.query().unwrap_or_default());
        let request = Request::get(path)
            .header(HOST, format!("127.0.0.1:{port}"))
            .body(Empty::<Bytes>::new())
            .map_err(|err| err.to_string())?;
        let answer = sender.send_request(request).await.map_err(|err| err.to_string());
        driver.abort();
        let answer = answer?;
        let leads = answer.headers().get(LOCATION).and_then(|to| to.to_str().ok());
        Ok(leads.unwrap_or_default().to_string())
    };
    tokio::time::timeout(LOCAL_LIMIT, work)
        .await
        .unwrap_or_else(|_| Err("no answer".to_string()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rclone::tests::fake_rclone;

    /// Some options.
    fn options(of: &[(&str, &str)]) -> BTreeMap<String, String> {
        of.iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    /// The address that a browser comes back to with something said by the service, as it stands in its bar.
    pub(crate) fn back_with(address: &str, back: &str, said: &str) -> String {
        let page = Url::parse(address).unwrap();
        let state = page.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();
        format!("{back}?state={state}&{said}&scope=x")
    }

    /// From the page of the service to the token: the browser is elsewhere, and its address is pasted.
    #[tokio::test]
    async fn signs_in_with_the_address_pasted() {
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all) = (fake_rclone(dir.path()), SignIns::default());
        let mine = options(&[
            ("client_id", "me"),
            ("client_secret", "s3cret"),
            ("scope", "drive.file"),
            ("use_trash", "false"),
            ("token", "{\"old\":1}"),
        ]);
        let one = all.begin(&rclone, "drive", &mine).await.unwrap();
        let page = Url::parse(&one.address).unwrap();
        let asked: BTreeMap<String, String> = page.query_pairs().into_owned().collect();
        assert_eq!(page.host_str(), Some("accounts.example.com"));
        assert_eq!((asked["client_id"].as_str(), asked["scope"].as_str()), ("me", "drive.file"));
        assert_eq!(asked["redirect_uri"], one.back);
        assert_eq!(one.now().shown(), json!({"state": "waiting"}));
        assert_eq!(one.options("drive", &mine), Err("sign_in_waiting"));
        // What is no answer of the service, or is that of another sign-in: it goes on.
        for (pasted, code) in [
            ("", "sign_in_address"),
            ("4/0AbCd", "sign_in_address"),
            ("http://127.0.0.1:53682/?code=4%2Fabc", "sign_in_address"),
            (one.address.as_str(), "sign_in_address"),
            ("http://127.0.0.1:53682/?state=another&code=4%2Fabc", "sign_in_other"),
            ("http://127.0.0.1:53682/?state=a b&code=1", "sign_in_address"),
        ] {
            assert_eq!(one.answer(pasted).await, Err(code), "{pasted}");
        }
        // A browser may leave its http:// out of what is copied.
        let pasted = back_with(&one.address, &one.back, "code=4%2Fabc");
        let done = one.answer(&format!("  {}\n", &pasted["http://".len()..])).await.unwrap();
        let Outcome::Done(found) = &done else { panic!("{done:?}") };
        assert_eq!(found.len(), 1);
        assert!(
            found[TOKEN].contains("at-4/abc") && found[TOKEN].contains("rt-me"),
            "{found:?}"
        );
        // The page is told that it is done, and nothing of the token.
        assert_eq!(done.shown(), json!({"state": "done"}));
        // Pasted twice, it is the same.
        assert_eq!(one.answer(&pasted).await.unwrap(), done);
        // The token is for what was signed in to, and for nothing else.
        assert_eq!(one.options("drive", &mine).unwrap(), *found);
        assert_eq!(one.options("dropbox", &mine), Err("sign_in_changed"));
        for (name, value) in [("client_id", "other"), ("scope", "drive"), ("scope", "")] {
            let mut other = mine.clone();
            other.insert(name.into(), value.into());
            assert_eq!(one.options("drive", &other), Err("sign_in_changed"), "{name}");
        }
        // Another option may change meanwhile.
        let mut other = mine.clone();
        other.insert("use_trash".into(), "true".into());
        assert!(one.options("drive", &other).is_ok());
        assert_eq!(all.find(&one.id).map(|found| found.id.clone()), Some(one.id.clone()));
        assert!(all.find("another").is_none());
        // Saved: the token is no longer kept.
        all.forget("another");
        assert!(all.find(&one.id).is_some());
        all.forget(&one.id);
        assert!(all.find(&one.id).is_none());
        let mut outcome = one.outcome.clone();
        let over = |now: &Outcome| matches!(now, Outcome::Failed("sign_in_over", _));
        tokio::time::timeout(Duration::from_secs(5), outcome.wait_for(over))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(one.options("drive", &mine), Err("sign_in_over"));
    }

    /// A browser on this machine reaches rclone by itself, and what a service sets beside the token is kept.
    #[tokio::test]
    async fn signs_in_by_itself_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all) = (fake_rclone(dir.path()), SignIns::default());
        let one = all.begin(&rclone, "pcloud", &BTreeMap::new()).await.unwrap();
        // What is told is what the browser shows: some services know this machine by its name.
        assert!(one.back.starts_with("http://localhost:"), "{}", one.back);
        let there = Url::parse(&back_with(&one.address, &one.back, "code=1")).unwrap();
        local(&there).await.unwrap();
        let mut outcome = one.outcome.clone();
        let ended = outcome.wait_for(|now| *now != Outcome::Waiting);
        let ended = tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .unwrap()
            .unwrap()
            .clone();
        let Outcome::Done(found) = ended else { panic!("{ended:?}") };
        assert_eq!(found["hostname"], "eapi.pcloud.com");
        assert!(found[TOKEN].contains("rt-shared"));
        // One is sent on from a page elsewhere: it is here that it ends.
        let one = all.begin(&rclone, "sharefile", &BTreeMap::new()).await.unwrap();
        assert!(one.address.contains("oauth.rclone.org"), "{}", one.address);
        assert!(one.back.starts_with("http://127.0.0.1:"), "{}", one.back);
    }

    /// Of OneDrive it is found which drive it is, and which folder, before it is done: the storage is saved with them, and
    /// with no others. The browser comes back to this machine by its other name.
    #[tokio::test]
    async fn signs_in_to_onedrive_and_finds_the_drive() {
        use crate::onedrive::tests::{folder, made_up_graph};
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all) = (fake_rclone(dir.path()), SignIns::default());
        let (graph, asked) = made_up_graph(vec![(200, folder("F!1", "D1", "personal"))]).await;
        let mine = options(&[("access_scopes", onedrive::OWN_FOLDER), ("tenant_url", &graph)]);
        let one = all.begin(&rclone, onedrive::KIND, &mine).await.unwrap();
        assert!(one.back.starts_with("http://localhost:"), "{}", one.back);
        assert!(one.address.contains("AppFolder"), "{}", one.address);
        assert!(asked.lock().unwrap().is_empty());
        let done = one.answer(&back_with(&one.address, &one.back, "code=1")).await.unwrap();
        let Outcome::Done(found) = &done else { panic!("{done:?}") };
        let place = [("drive_id", "D1"), ("drive_type", "personal"), ("root_folder_id", "F!1")];
        for (name, value) in place {
            assert_eq!(found[name], value);
        }
        assert_eq!((found.len(), done.shown()), (4, json!({"state": "done"})));
        assert_eq!(asked.lock().unwrap()[0].1, "Bearer at-1");
        assert_eq!(one.options(onedrive::KIND, &mine).unwrap(), *found);
        // Another permission, or another place, is not what was signed in to.
        for (name, value) in [
            ("access_scopes", ""),
            ("access_scopes", "Files.ReadWrite"),
            ("drive_id", "D2"),
            ("root_folder_id", "F!2"),
            ("tenant", "a-company"),
        ] {
            let mut other = mine.clone();
            other.insert(name.into(), value.into());
            assert_eq!(one.options(onedrive::KIND, &other), Err("sign_in_changed"), "{name}");
        }
        // A folder that another service begins from has nothing to do with its token.
        let one = all.begin(&rclone, "drive", &options(&[])).await.unwrap();
        one.answer(&back_with(&one.address, &one.back, "code=1")).await.unwrap();
        assert!(one.options("drive", &options(&[("root_folder_id", "F!2")])).is_ok());
        assert_eq!(asked.lock().unwrap().len(), 1);

        // Signed in with an account that has no such folder: it is not done, and says so.
        let denied = json!({"error": {"code": "accessDenied", "message": "Access denied"}});
        let (graph, _) = made_up_graph(vec![(403, denied)]).await;
        let mine = options(&[("access_scopes", onedrive::OWN_FOLDER), ("tenant_url", &graph)]);
        let one = all.begin(&rclone, onedrive::KIND, &mine).await.unwrap();
        let ended = one.answer(&back_with(&one.address, &one.back, "code=1")).await.unwrap();
        let said = "127.0.0.1: HTTP 403 Access denied".to_string();
        assert_eq!(ended, Outcome::Failed("onedrive_no_folder", said));
        assert_eq!(one.options(onedrive::KIND, &mine), Err("sign_in_over"));
        // The service itself says no: nothing is asked of the drive.
        let (graph, asked) = made_up_graph(vec![(200, json!({}))]).await;
        let mine = options(&[("tenant_url", &graph)]);
        let one = all.begin(&rclone, onedrive::KIND, &mine).await.unwrap();
        let ended = one
            .answer(&back_with(&one.address, &one.back, "error=access_denied"))
            .await
            .unwrap();
        assert!(matches!(ended, Outcome::Failed("sign_in_refused", _)), "{ended:?}");
        assert!(asked.lock().unwrap().is_empty());
    }

    /// Each way in which it does not go well has a code of its own.
    #[tokio::test]
    async fn says_why_there_is_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all) = (fake_rclone(dir.path()), SignIns::default());
        for (given, said, code, words) in [
            (options(&[]), "error=access_denied", "sign_in_refused", "access_denied"),
            (options(&[]), "code=bad", "sign_in_code", "invalid_grant"),
            (
                options(&[("client_id", "me"), ("client_secret", "wrong")]),
                "code=1",
                "sign_in_client",
                "Not that one.",
            ),
        ] {
            let one = all.begin(&rclone, "drive", &given).await.unwrap();
            let ended = one.answer(&back_with(&one.address, &one.back, said)).await.unwrap();
            let Outcome::Failed(found, text) = &ended else {
                panic!("{ended:?}")
            };
            assert_eq!(*found, code, "{text}");
            assert!(text.contains(words) && !text.contains("Fatal"), "{text}");
            assert_eq!(ended.shown()["code"], code);
            assert_eq!(one.options("drive", &given), Err("sign_in_over"));
        }
        for (client, code) in [
            ("busy", "sign_in_busy"),
            ("silent", "rclone_timeout"),
            ("lost", "sign_in_failed"),
            // What is typed there would go through the network as it is.
            ("plain", "sign_in_failed"),
        ] {
            let refused = all.begin(&rclone, "drive", &options(&[("client_id", client)])).await;
            assert_eq!(refused.err().map(|err| err.code), Some(code), "{client}");
        }
    }

    /// A service made up here, that gives this token to whoever brings a code, or refuses the client; what it
    /// was asked.
    async fn made_up_service(answer: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listens = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let place = format!("http://{}", listens.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listens.accept().await {
                let seen = Arc::clone(&seen);
                let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
                    let seen = Arc::clone(&seen);
                    async move {
                        let login = request.headers().get("authorization").cloned();
                        let login = login.and_then(|login| login.to_str().ok().map(str::to_string));
                        let body = http_body_util::BodyExt::collect(request.into_body()).await?.to_bytes();
                        let body = String::from_utf8_lossy(&body).into_owned();
                        lock(&seen).push(format!("{body} {}", login.unwrap_or_default()));
                        let refused = answer.contains("error");
                        let answer = http_body_util::Full::new(Bytes::from(answer));
                        let answer = hyper::Response::builder()
                            .status(if refused { 401 } else { 200 })
                            .header("Content-Type", "application/json")
                            .body(answer);
                        Ok::<_, hyper::Error>(answer.unwrap())
                    }
                });
                tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service));
            }
        });
        (place, asked)
    }

    /// The rclone of the engine, when QUICKREST_TEST_ENGINE names one, with a service made up here: how it
    /// names its page, what it says when it goes wrong and how it prints a token are what all this stands on.
    #[tokio::test]
    async fn real_engine_signs_in() {
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("rclone.conf");
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", dir.path().to_string_lossy().into_owned()),
            ("RCLONE_CONFIG", conf.to_string_lossy().into_owned()),
        ];
        let env = env.into_iter().map(|(name, value)| (name.to_string(), value)).collect();
        let rclone = Rclone::new(&binary, env, conf.clone(), dir.path().join("known_hosts")).engine();
        let all = SignIns::default();
        let token = r#"{"access_token": "at-1", "token_type": "Bearer", "refresh_token": "rt-1", "expires_in": 3599}"#;
        let (place, asked) = made_up_service(token).await;
        let mine = |place: &str| {
            options(&[
                ("client_id", "me"),
                ("client_secret", "s3cret"),
                ("scope", "drive.file"),
                ("auth_url", &format!("{place}/auth")),
                ("token_url", &format!("{place}/token")),
            ])
        };
        let one = all.begin(&rclone, "drive", &mine(&place)).await.unwrap();
        assert!(one.address.starts_with(&format!("{place}/auth?")), "{}", one.address);
        assert!(one.address.contains("client_id=me") && one.address.contains("drive.file"));
        assert_eq!(one.back, "http://127.0.0.1:53682/");
        let done = one.answer(&back_with(&one.address, &one.back, "code=4%2Fabc")).await.unwrap();
        let Outcome::Done(found) = &done else { panic!("{done:?}") };
        let kept: Value = serde_json::from_str(&found[TOKEN]).unwrap();
        assert_eq!(
            (&kept["access_token"], &kept["refresh_token"]),
            (&json!("at-1"), &json!("rt-1"))
        );
        assert!(kept["expiry"].is_string(), "{kept}");
        // The code, and the client with its secret, reached the service.
        let login = format!("Basic {}", STANDARD.encode("me:s3cret"));
        let sent = lock(&asked).join("\n");
        assert!(sent.contains("code=4%2Fabc") && sent.contains(&login), "{sent}");
        assert!(!conf.exists(), "nothing of it is written");

        let one = all.begin(&rclone, "drive", &mine(&place)).await.unwrap();
        let said = one
            .answer(&back_with(&one.address, &one.back, "error=access_denied"))
            .await
            .unwrap();
        assert!(matches!(said, Outcome::Failed("sign_in_refused", _)), "{said:?}");
        let (place, _) = made_up_service(r#"{"error": "invalid_client", "error_description": "Not that one."}"#).await;
        let one = all.begin(&rclone, "drive", &mine(&place)).await.unwrap();
        // Another one on this machine, of another program: the port is taken.
        let busy = SignIns::default().begin(&rclone, "dropbox", &BTreeMap::new()).await;
        assert_eq!(busy.err().map(|err| err.code), Some("sign_in_busy"));
        let said = one.answer(&back_with(&one.address, &one.back, "code=1")).await.unwrap();
        assert!(
            matches!(&said, Outcome::Failed("sign_in_client", text) if text.contains("Not that one.")),
            "{said:?}"
        );
        // Each service that the page offers it for names a page of its own.
        let mut named = Vec::new();
        for kind in crate::providers::kinds() {
            if crate::providers::find(kind).is_some_and(|provider| provider.sign_in) {
                let one = all.begin(&rclone, kind, &BTreeMap::new()).await;
                let one = one.unwrap_or_else(|err| panic!("{kind}: {err}"));
                assert!(
                    one.address.starts_with("https://") && !one.state.is_empty(),
                    "{kind}: {}",
                    one.address
                );
                // Each knows this machine by one of its two names, and the browser shows that one.
                let page = Url::parse(&one.address).unwrap();
                let told = page.query_pairs().find(|(name, _)| name == "redirect_uri").unwrap().1;
                let by_name = told == "http://localhost:53682/";
                assert_eq!(one.back.contains("localhost"), by_name, "{kind}: {told}");
                assert!(by_name || one.back == "http://127.0.0.1:53682/", "{kind}: {}", one.back);
                // One goes by a page of rclone's own, that sends it on to this machine.
                assert!(told == one.back || told == "https://oauth.rclone.org/", "{kind}: {told}");
                by_name.then(|| named.push(kind));
            }
        }
        println!("by name: {named:?}");
        assert!(["dropbox", "onedrive"].iter().all(|kind| named.contains(kind)) && !named.contains(&"drive"));
        // The core stops: the port is free again, for any other program.
        let (port, state) = where_it_listens(&all);
        assert!(it_answers(&port, &state).await);
        all.stop().await;
        assert!(!it_answers(&port, &state).await);
    }

    /// Where the rclone of the sign-in under way listens, and what tells it from another.
    fn where_it_listens(all: &SignIns) -> (String, String) {
        let current = lock(&all.current);
        let one = current.as_ref().unwrap();
        (format!("127.0.0.1:{}", one.port.port().unwrap()), one.state.clone())
    }

    /// Whether that one answers there: once it has gone, another program may have its port.
    async fn it_answers(port: &str, state: &str) -> bool {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let Ok(mut stream) = TcpStream::connect(port).await else {
            return false;
        };
        let mut told = String::new();
        let ask = async {
            stream
                .write_all(format!("GET /auth?state={state} HTTP/1.0\r\n\r\n").as_bytes())
                .await?;
            stream.read_to_string(&mut told).await
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), ask).await;
        told.contains(state)
    }

    /// Stopped with one under way, nothing goes on listening for it.
    #[tokio::test]
    async fn stops_with_the_core() {
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all) = (fake_rclone(dir.path()), SignIns::default());
        let one = all.begin(&rclone, "drive", &BTreeMap::new()).await.unwrap();
        let (port, state) = where_it_listens(&all);
        assert!(it_answers(&port, &state).await);
        all.stop().await;
        assert!(!it_answers(&port, &state).await);
        assert!(all.find(&one.id).is_none());
        // With none under way there is nothing to wait for.
        all.stop().await;
    }

    /// A new one ends that before, whose port it needs, also when two are begun at once.
    #[tokio::test]
    async fn one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let (rclone, all, none) = (fake_rclone(dir.path()), SignIns::default(), BTreeMap::new());
        let first = all.begin(&rclone, "box", &none).await.unwrap();
        let (second, third) = tokio::join!(all.begin(&rclone, "box", &none), all.begin(&rclone, "yandex", &none));
        let (second, third) = (second.unwrap(), third.unwrap());
        assert!(all.find(&first.id).is_none());
        let left = [&second, &third].map(|one| all.find(&one.id).is_some());
        assert_eq!(left.iter().filter(|left| **left).count(), 1, "{left:?}");
        for one in [&first, if left[0] { &third } else { &second }] {
            assert!(matches!(one.now(), Outcome::Failed("sign_in_over", _)), "{:?}", one.now());
        }
    }
}
