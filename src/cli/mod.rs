//! The command line: what a person at the machine, or a script, asks of the service that runs.
//!
//! A command is a request to the core, on the socket it keeps for this (COMMAND_SOCKET in
//! CONFIG_DIR, open to root alone): the same API as the page, so the same queue, limits, history
//! and audit log, and no second way to do anything. The core decides what a command may do
//! (api::command_router), not this program. The words are the page's (web/i18n/en.json).
//!
//! What a command prints goes through Console, which writes by escape whatever could act on the
//! terminal: the names of files come from the backups, and who made a file chose its name.

mod allow;
mod fields;
mod items;
pub mod keyboard;
mod people;
mod person;
mod protected;
mod settings;
mod show;
mod signin;
mod table;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use self::allow::Place;
use self::fields::Kind;
use self::person::Person;
use self::show::Names;
pub use self::show::{check_text, clean, error_text, key_goes, problem_text, text};
use self::table::{
    ALL, Asked, BACKUP_FIRST, COMMANDS, CONFIG_APPLY, CONFIG_RECOVER, COPY, CREATE, Choice, DAYS_AHEAD, DAYS_BACK, EXISTING,
    FOLLOW, FULL, IN_PLACE, JSON, LEVEL, LIMIT, LINES, NO_WAIT, PREVIEW, SNAPSHOT, SOURCE, TO, WITHOUT_DISK, YES, ZIP,
    command_help, help, setup_help, usage,
};
use crate::api::{DECLARED_APPLY_PATH, DECLARED_CHECK_PATH};
use crate::consts::{
    COMMAND_SOCKET, CONFIG_FILE, DEFAULT_CONFIG_DIR, Env, HEADER_USER, SOURCE_ALERTS, SOURCE_AUDIT, SOURCE_GATEWAY,
    SOURCE_HOOK, SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC, SOURCE_SCHEDULER, WEB_DIR, env_text,
};
use crate::containers::Here;
use crate::engine::ahead::is_ahead;
use crate::errors;
use crate::gateway;
use crate::history::{DONE, SUCCESS, WARNING};
use crate::steps;

/// The folder of the configuration with the packages and the install script (CONFIG_DIR of the unit).
const INSTALLED_CONFIG_DIR: &str = "/var/lib/quickrest";
/// It was done.
pub const EXIT_OK: u8 = 0;
/// It was refused, it failed, or it was cancelled or interrupted.
pub const EXIT_FAILED: u8 = 1;
/// The command is not written as it should be: nothing was asked.
pub const EXIT_USAGE: u8 = 2;
/// It was done, with a warning (files that could not be read).
pub const EXIT_WARNING: u8 = 3;
/// Ctrl+C: this program left, what it was waiting for goes on.
pub const EXIT_LEFT: u8 = 130;
/// How often an operation that runs is asked how it goes.
const POLL: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });
/// How long the service may not answer (a restart) while an operation is waited for.
const LOST_FOR: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// How long the body of an answer may take.
const BODY_TIME: Duration = Duration::from_secs(120);
/// How long the configuration as code may take to be applied: each storage and each repository it
/// changes is tested, one plan after the other.
const APPLY_TIME: Duration = Duration::from_secs(3600);
/// How long each part of QuickRest has to say that it is well: both fit in the time that the image gives to its check.
const HEALTH_TIME: Duration = Duration::from_secs(7);
/// How long a command that is left waits for the service to give up what it had begun for it alone.
const LEAVE_TIME: Duration = Duration::from_secs(5);
/// The operations listed unless --limit says otherwise.
const OPERATIONS: u32 = 20;
/// The most operations the core gives at once.
const OPERATIONS_MAX: u32 = 500;
/// The last lines of the log shown under an operation that failed.
const LOG_TAIL: usize = 10;
/// The lines of the service's log shown unless --lines says otherwise.
const LINES_SHOWN: u32 = 50;
/// The most lines of its log the service keeps (LOG_BUFFER_LINES).
const LINES_MAX: u32 = 2000;
/// The days of the calendar unless --days says otherwise.
const CALENDAR_DAYS: u32 = 7;
/// The most days the calendar gives (dashboard::CALENDAR_SPAN).
const CALENDAR_DAYS_MAX: u32 = 62;
/// The days of the report unless --days says otherwise.
const REPORT_DAYS: u32 = 30;
/// The most days of a report (rpo::MAX_DAYS).
const REPORT_DAYS_MAX: u32 = 365;
/// The lines of an extended log read at once (steps::PAGE_MAX).
const STEPS_PAGE: usize = 1000;
/// The sources of the extended log of an operation.
const STEP_SOURCES: [&str; 4] = [SOURCE_QUICKREST, SOURCE_RESTIC, SOURCE_RCLONE, SOURCE_HOOK];
/// The sources of the service's log.
const LOG_SOURCES: [&str; 8] = [
    SOURCE_QUICKREST,
    SOURCE_SCHEDULER,
    SOURCE_RESTIC,
    SOURCE_RCLONE,
    SOURCE_HOOK,
    SOURCE_ALERTS,
    SOURCE_GATEWAY,
    SOURCE_AUDIT,
];

// ---------------------------
//   Reader
// ---------------------------
/// What became of who reads what a command writes.
enum Reader {
    /// There, as far as is known.
    There,
    /// It left, having read enough (head): not an error.
    Left,
    /// Nothing can be written any more, and why (a full disk).
    Lost(String),
}

// ---------------------------
//   Console
// ---------------------------
/// Where a command writes.
pub struct Console<'a> {
    /// What was asked for.
    out: &'a mut (dyn Write + Send),
    /// Errors, and how a wait goes.
    err: &'a mut (dyn Write + Send),
    /// Whether err is a terminal: a wait then shows how it goes, on a line written over.
    live: bool,
    /// Whether out is a terminal: the content of a file is not written there.
    screen: bool,
    /// Whether that line is there now.
    shown: bool,
    /// Who reads out.
    reader: Reader,
    /// Reads the standard input to its end; else why not.
    input: Input,
    /// Asks for a password where a person can answer; else why it cannot.
    secret: Secret,
    /// Puts the terminal right when what was asked is left without an answer.
    leave: fn(),
    /// The path of what the service began for this command alone, to be given up when it ends without: Ctrl+C included.
    begun: Option<String>,
}

/// What reads the standard input for a command that takes a value from there: at most so many bytes.
type Input = fn(u64) -> Result<String, String>;
/// What asks a question on the terminal, and does not show the answer (keyboard.rs).
type Secret = fn(&str) -> Result<String, String>;

// ---------------------------
//   Console impl
// ---------------------------
impl<'a> Console<'a> {
    /// Write to out and err; live when err is a terminal.
    pub fn new(out: &'a mut (dyn Write + Send), err: &'a mut (dyn Write + Send), live: bool) -> Self {
        Self {
            out,
            err,
            live,
            screen: false,
            shown: false,
            reader: Reader::There,
            input: |_| Err("there is no standard input to read".into()),
            secret: |_| Err("there is no terminal to ask it on".into()),
            leave: || {},
            begun: None,
        }
    }

    /// Say what asks for a password, and what puts the terminal right when the question is left.
    #[must_use]
    pub fn asking(mut self, secret: Secret, leave: fn()) -> Self {
        self.secret = secret;
        self.leave = leave;
        self
    }

    /// Ask for a password. In a thread of its own, which Ctrl+C does not wait for.
    async fn ask(&mut self, question: String) -> Result<String, String> {
        self.wipe();
        let (secret, (done, read)) = (self.secret, tokio::sync::oneshot::channel());
        std::thread::spawn(move || done.send(secret(&question)));
        read.await.unwrap_or_else(|_| Err("it cannot be asked".into()))
    }

    /// Say what reads the standard input.
    #[must_use]
    pub fn reading(mut self, input: Input) -> Self {
        self.input = input;
        self
    }

    /// The standard input, to its end, at most so many bytes. In a thread of its own, which Ctrl+C does not
    /// wait for.
    async fn read_input(&self, most: u64) -> Result<String, String> {
        let (input, (done, read)) = (self.input, tokio::sync::oneshot::channel());
        std::thread::spawn(move || done.send(input(most)));
        let text = read
            .await
            .unwrap_or_else(|_| Err("the standard input cannot be read".into()))?;
        Ok(fields::one_text(text))
    }

    /// Say whether out is a terminal.
    #[must_use]
    pub fn on_screen(mut self, screen: bool) -> Self {
        self.screen = screen;
        self
    }

    /// Text for a terminal, its lines kept.
    fn safe(text: &str) -> String {
        text.split('\n').map(clean).collect::<Vec<_>>().join("\n")
    }

    /// Print what was asked for.
    fn say(&mut self, text: &str) {
        self.write(&Self::safe(text));
    }

    /// Print an answer as JSON.
    fn say_json(&mut self, value: &Value) {
        self.write(&show::json_text(value));
    }

    /// Write text to out.
    fn write(&mut self, text: &str) {
        self.wipe();
        self.pass(text.as_bytes());
    }

    /// Write to out as it is: whether more can be written.
    fn pass(&mut self, bytes: &[u8]) -> bool {
        match self.out.write_all(bytes).and_then(|()| self.out.flush()) {
            Ok(()) => return true,
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => self.reader = Reader::Left,
            Err(err) => self.reader = Reader::Lost(err.to_string()),
        }
        false
    }

    /// Say an error.
    fn complain(&mut self, text: &str) {
        self.wipe();
        let name = if text.starts_with("usage: ") { "" } else { "quickrest: " };
        let _ = writeln!(self.err, "{name}{}", Self::safe(text.trim_end()));
    }

    /// Say something about the wait, on a line that stays.
    fn note(&mut self, text: &str) {
        self.wipe();
        let _ = writeln!(self.err, "{}", Self::safe(text));
    }

    /// Show how the wait goes, over what was shown before; nothing where nobody looks.
    fn progress(&mut self, text: &str) {
        if self.live {
            let _ = write!(self.err, "\r\x1b[K{}", clean(text));
            let _ = self.err.flush();
            self.shown = true;
        }
    }

    /// Take the line of the wait away.
    fn wipe(&mut self) {
        if self.shown {
            let _ = write!(self.err, "\r\x1b[K");
            let _ = self.err.flush();
            self.shown = false;
        }
    }
}

// ---------------------------
//   Halt
// ---------------------------
/// Why a command stops before its end.
enum Halt {
    /// It is not written as it should be.
    Usage(String),
    /// It was refused, or the service does not answer.
    Failed(String),
    /// Ctrl+C.
    Left,
}

/// What most of the commands' steps give.
type Step<T> = Result<T, Halt>;

// ---------------------------
//   plan_as_command
// ---------------------------
/// The command that makes the plan with an ID, from the configuration as the API gives it, and the secrets that are not in
/// it; None when there is no such plan.
pub fn plan_as_command(config: Value, id: &str) -> Option<(String, Vec<&'static str>)> {
    let names = Names { config };
    let plan = names.config["plans"].as_array()?.iter().find(|plan| plan["id"] == id)?;
    Some((fields::command_of(plan, &names), fields::secrets_of(plan)))
}

// ---------------------------
//   comes_of
// ---------------------------
/// What comes of a change of a plan (before, now), a sentence each, as `quickrest change-plan` says it; config is the
/// configuration that its storages have their names in.
pub fn comes_of(before: &Value, now: &Value, config: Value) -> Vec<String> {
    let told = show::comes_of(before, now, &Names { config });
    told.into_iter()
        .map(|line| line.trim_start_matches("! ").to_string())
        .collect()
}

// ---------------------------
//   Service
// ---------------------------
/// The service that runs on this machine.
pub struct Service {
    /// COMMAND_SOCKET.
    pub socket: PathBuf,
    /// The gateway's, for what it alone answers (gateway/terminal.rs).
    pub gateway: PathBuf,
    /// Who asks, for the audit log.
    pub who: String,
    /// Where its settings are, and what starts it again.
    pub place: Place,
}

// ---------------------------
//   Service impl
// ---------------------------
impl Service {
    /// The service of this environment, asked by who runs this.
    pub fn of(env: &Env) -> Self {
        Self {
            socket: config_dir(env).join(COMMAND_SOCKET),
            gateway: config_dir(env).join(WEB_DIR).join(COMMAND_SOCKET),
            who: who(env),
            place: Place::here(),
        }
    }

    /// Send a request: the answer, its body still to be read.
    async fn open(&self, method: &str, path: &str, body: Option<&Value>) -> Step<hyper::Response<Incoming>> {
        self.open_within(gateway::CORE_TIMEOUT, method, path, body).await
    }

    /// open, for an answer that may take as long as limit to come.
    async fn open_within(
        &self,
        limit: Duration,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Step<hyper::Response<Incoming>> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|err| Halt::Failed(self.not_there(&err)))?;
        self.request(stream, limit, &[], method, path, body).await
    }

    /// Send a request over a connection, with some headers more.
    async fn request(
        &self,
        stream: tokio::net::UnixStream,
        limit: Duration,
        headers: &[(&str, String)],
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Step<hyper::Response<Incoming>> {
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "core")
            .header("content-type", "application/json")
            .header(HEADER_USER, crate::text::header_name(&self.who));
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(Bytes::from(body.map(Value::to_string).unwrap_or_default())))
            .map_err(|err| broken(&err.to_string()))?;
        gateway::request_on(stream, request, limit).await.map_err(|err| broken(&err))
    }

    /// Send a request to the gateway, for a person (none for what root needs no password for): the
    /// status and the JSON of the answer.
    async fn send_to_gateway(
        &self,
        person: Option<&Person>,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Step<(u16, Value)> {
        let Ok(stream) = tokio::net::UnixStream::connect(&self.gateway).await else {
            // The service's own answer first: when it does not run, that is what there is to say.
            self.ask("GET", "/api/v1/status", None).await?;
            return Err(Halt::Failed(
                "nothing was done: the part of QuickRest that checks the passwords does not answer: quickrest log --source gateway \
                 says why"
                    .into(),
            ));
        };
        let headers = person.map_or_else(Vec::new, Person::headers);
        // It passes the request on to the core, and gives up a moment later than that.
        let limit = gateway::CORE_TIMEOUT + Duration::from_secs(5);
        let answer = self.request(stream, limit, &headers, method, path, body).await?;
        Ok((answer.status().as_u16(), read_json(answer).await?))
    }

    /// Send a request: the status and the JSON of the answer.
    async fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Step<(u16, Value)> {
        let answer = self.open(method, path, body).await?;
        Ok((answer.status().as_u16(), read_json(answer).await?))
    }

    /// Ask for something: the JSON of an answer that went well, else why not.
    async fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Step<Value> {
        match self.send(method, path, body).await? {
            (200..=299, data) => Ok(data),
            (_, data) => Err(Halt::Failed(show::error_text(&data))),
        }
    }

    /// Why the socket did not open.
    fn not_there(&self, err: &std::io::Error) -> String {
        match err.kind() {
            std::io::ErrorKind::PermissionDenied => "only root may do this: sudo quickrest ...".into(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                let contained = matches!(Here::look(Path::new("/"), ""), Here::Container(_));
                let how = if contained {
                    "Ask in the container that runs it: docker exec NAME quickrest ..."
                } else {
                    "To start it: systemctl start quickrest"
                };
                format!(
                    "the service does not run here (nothing answers on {}). {how}",
                    self.socket.display()
                )
            }
            _ => format!("cannot reach the service on {}: {err}", self.socket.display()),
        }
    }
}

// ---------------------------
//   Answers
// ---------------------------
/// The service was reached, and gave no answer.
fn broken(why: &str) -> Halt {
    Halt::Failed(format!("the service did not answer: {why}"))
}

/// The JSON of an answer, null for anything else.
async fn read_json(answer: hyper::Response<Incoming>) -> Step<Value> {
    let body = tokio::time::timeout(BODY_TIME, answer.into_body().collect())
        .await
        .map_err(|_| broken("timeout"))?
        .map_err(|err| broken(&err.to_string()))?
        .to_bytes();
    Ok(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

// ---------------------------
//   config_dir
// ---------------------------
/// The folder of the configuration: CONFIG_DIR; when unset, the packages' one if QuickRest is
/// installed there, else the container's.
pub fn config_dir(env: &Env) -> PathBuf {
    let installed = Path::new(INSTALLED_CONFIG_DIR);
    match env_text(env, "CONFIG_DIR") {
        "" if [CONFIG_FILE, COMMAND_SOCKET].iter().any(|name| installed.join(name).exists()) => installed.into(),
        "" => DEFAULT_CONFIG_DIR.into(),
        dir => dir.into(),
    }
}

/// Which of the standard input, output and error are a terminal, in this order.
pub type Terminals = [bool; 3];

// ---------------------------
//   by_systemd
// ---------------------------
/// Whether systemd started this program, as a service. INVOCATION_ID alone does not say it: up to systemd 256 (Debian 12,
/// Ubuntu 24.04) a shell at the console of the machine has it too, from the unit of its login. A service has no terminal.
fn by_systemd(env: &Env, terminals: Terminals) -> bool {
    !env_text(env, "INVOCATION_ID").is_empty() && !terminals.contains(&true)
}

// ---------------------------
//   typed_alone
// ---------------------------
/// Whether `quickrest` without a command was typed by a person who wants to know what it does,
/// and not started as the service: not by systemd, with no CONFIG_DIR given; where a unit of systemd starts it (has_unit),
/// or from a terminal with no folder at the default place (the container's). It would else start a second QuickRest,
/// with a configuration of its own in that folder, beside the one that runs.
///
/// In a container CONFIG_DIR is always given: there, and wherever it is, single::taken tells.
pub fn typed_alone(env: &Env, terminals: Terminals, default_dir: &Path, has_unit: bool) -> bool {
    let started = !env_text(env, "CONFIG_DIR").is_empty() || by_systemd(env, terminals);
    let [input, output, _] = terminals;
    !started && (has_unit || (input && output && !default_dir.exists()))
}

// ---------------------------
//   by_hand
// ---------------------------
/// Whether a person started this program, and reads what it says: not systemd, nor a container whose first program it is.
pub fn by_hand(env: &Env, terminals: Terminals, pid: u32) -> bool {
    pid != 1 && !by_systemd(env, terminals)
}

// ---------------------------
//   who
// ---------------------------
/// Who runs a command, for the audit log: the user, and with sudo the one who used it.
fn who(env: &Env) -> String {
    let user = nix::unistd::User::from_uid(nix::unistd::geteuid())
        .ok()
        .flatten()
        .map_or_else(|| nix::unistd::geteuid().to_string(), |user| user.name);
    match env_text(env, "SUDO_USER") {
        "" => user,
        by if by == user => user,
        by => format!("{user} (sudo, {by})"),
    }
}

// ---------------------------
//   run
// ---------------------------
/// Run a command: its exit code.
pub async fn run(arguments: &[String], service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> u8 {
    // A command with a name of two words ("config apply"), also after "help".
    let joined: Vec<String>;
    let at = usize::from(arguments.first().is_some_and(|first| first == "help"));
    let two = arguments.get(at..at + 2).map(|words| words.join(" "));
    let arguments = match two.filter(|two| COMMANDS.iter().any(|command| command.name == two)) {
        Some(name) => {
            joined = [&arguments[..at], &[name], &arguments[at + 2..]].concat();
            joined.as_slice()
        }
        None => arguments,
    };
    let first = arguments.first().map_or("", String::as_str);
    let asks_help = |argument: &String| argument == "--help" || argument == "-h";
    if asks_help(&first.to_string()) || (first == "help" && arguments.len() == 1) {
        console.say(&help());
        return EXIT_OK;
    }
    // "quickrest help backup", or "quickrest backup --help" (a file may be named --help: after "--" it is one).
    let own = if first == "help" {
        arguments.get(1).map(String::as_str)
    } else {
        arguments
            .iter()
            .take_while(|argument| *argument != "--")
            .any(asks_help)
            .then_some(first)
    };
    if let Some(command) = own.and_then(|name| COMMANDS.iter().find(|c| c.name == name)) {
        console.say(&command_help(command));
        return EXIT_OK;
    }
    // A command of main.rs that is not written as main.rs takes it, or its help.
    let setup = setup_help(own.unwrap_or(first));
    if !setup.is_empty() {
        if own.is_some() {
            console.say(&setup);
            return EXIT_OK;
        }
        console.complain(&setup);
        return EXIT_USAGE;
    }
    let asked = match Asked::read(arguments) {
        Ok(asked) => asked,
        Err(text) => {
            console.complain(&text);
            return EXIT_USAGE;
        }
    };
    let done = tokio::select! {
        // The command first: one that waits for an operation says itself how it leaves it.
        biased;
        done = command(&asked, service, console, stop) => done,
        () = stop.cancelled() => Err(Halt::Left),
    };
    if let Some(path) = console.begun.take() {
        let _ = tokio::time::timeout(LEAVE_TIME, service.send("DELETE", &path, None)).await;
    }
    if let Reader::Lost(err) = std::mem::replace(&mut console.reader, Reader::There) {
        console.complain(&format!("cannot write the answer: {err}"));
        // An answer cut short is no answer. A backup that was made stays one.
        if !asked.takes(&NO_WAIT) || asked.has(&PREVIEW) {
            return EXIT_FAILED;
        }
    }
    match done {
        Ok(code) => code,
        Err(Halt::Left) => {
            console.wipe();
            EXIT_LEFT
        }
        Err(Halt::Failed(text)) => {
            console.complain(&text);
            EXIT_FAILED
        }
        Err(Halt::Usage(text)) => {
            console.complain(&text);
            EXIT_USAGE
        }
    }
}

// ---------------------------
//   answers
// ---------------------------
/// Whether both parts of QuickRest answer, each in so long; else which does not. The service first: without it nothing
/// else is there either. Then the part that has the page, and through that the service again.
async fn answers(service: &Service, limit: Duration) -> Step<()> {
    let late = |part: &str| Halt::Failed(format!("{part} did not answer in {} seconds", limit.as_secs()));
    tokio::time::timeout(limit, service.ask("GET", "/healthz", None))
        .await
        .map_err(|_| late("the service"))??;
    let page = "the part of QuickRest that has the page";
    let asked = async {
        if tokio::net::UnixStream::connect(&service.gateway).await.is_err() {
            return Err(Halt::Failed(format!(
                "{page} does not answer: quickrest log --source gateway says why"
            )));
        }
        service.send_to_gateway(None, "GET", "/healthz", None).await
    };
    match tokio::time::timeout(limit, asked).await.map_err(|_| late(page))?? {
        (200, _) => Ok(()),
        _ => Err(Halt::Failed(format!("the service does not answer {page}"))),
    }
}

// ---------------------------
//   command
// ---------------------------
/// Do what was asked.
async fn command(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    let json = asked.has(&JSON);
    match asked.command.name {
        "status" => {
            let status = service.ask("GET", "/api/v1/status", None).await?;
            if json {
                console.say_json(&status);
            } else {
                let names = names(service).await?;
                console.say(&show::status(&status, &names));
            }
        }
        "explain" => {
            let asked = asked.word(0);
            let error = errors::find(asked).ok_or_else(|| Halt::Failed(format!("there is no error {asked:?}")))?;
            if json {
                console.say_json(&json!({"number": error.code(), "error": error.name, "text": error.words(),
                    "explained": error.explained(), "see": error.address()}));
            } else {
                console.say(&show::explained(error));
            }
        }
        "plans" | "storages" => {
            let names = names(service).await?;
            match (json, asked.command.name) {
                (true, list) => console.say_json(&names.config[list]),
                (false, "plans") => console.say(&show::plans(&names)),
                (false, _) => console.say(&show::storages(&names)),
            }
        }
        "containers" => {
            let told = service.ask("GET", "/api/v1/containers", None).await?;
            if json {
                console.say_json(&told);
            } else {
                console.say(&show::containers(&told, &names(service).await?));
            }
            let mut left = told["uncovered"].as_object().into_iter().flatten();
            let whole = left.all(|(_, gaps)| gaps.as_array().is_none_or(Vec::is_empty));
            return Ok(if whole { EXIT_OK } else { EXIT_WARNING });
        }
        "operations" => {
            let limit = number(asked, &LIMIT, OPERATIONS, OPERATIONS_MAX)?;
            let names = names(service).await?;
            let mut path = format!("/api/v1/operations?limit={limit}");
            if !asked.words.is_empty() {
                let _ = write!(path, "&plan={}", plan(&names, asked.word(0))?);
            }
            let list = service.ask("GET", &path, None).await?;
            if json {
                console.say_json(&list);
            } else {
                console.say(&show::operations(&list, &names));
            }
        }
        "log" if asked.words.is_empty() => return service_log(asked, service, console).await,
        "log" if asked.has(&FULL) => return steps_log(asked, service, console).await,
        "log" => {
            if let Some(choice) = [LEVEL, LINES, SOURCE, FOLLOW].iter().find(|c| asked.has(c)) {
                return Err(Halt::Usage(format!(
                    "--{} is for the extended log of an operation: add --full",
                    choice.name
                )));
            }
            let id = logged(asked.word(0), service).await?;
            let op = match service.send("GET", &format!("/api/v1/operations/{id}"), None).await? {
                (200, op) => op,
                (404, _) => return Err(no_operation(id)),
                (_, data) => return Err(Halt::Failed(show::error_text(&data))),
            };
            if json {
                console.say_json(&op);
            } else {
                let names = names(service).await?;
                console.say(&show::operation(&op, &names));
            }
        }
        "cancel" => {
            let id = operation_id(asked.word(0))?;
            match service.send("POST", &format!("/api/v1/operations/{id}/cancel"), None).await? {
                (200, _) => console.say(&format!("#{id} is being stopped.\n")),
                (404, _) => return Err(Halt::Failed(format!("#{id} is not queued and does not run"))),
                (_, data) => return Err(Halt::Failed(show::error_text(&data))),
            }
        }
        "snapshots" => {
            let names = names(service).await?;
            let (plan, repo) = place(&names, asked)?;
            let list = service
                .ask("GET", &format!("/api/v1/repos/{repo}/snapshots?meta=1"), None)
                .await?;
            if json {
                console.say_json(&list["snapshots"]);
            } else {
                console.say(&show::snapshots(&list["snapshots"], &plan));
            }
            if let Some(words) = show::damaged(&list["damaged"]) {
                console.note(&words);
            }
        }
        "ls" => {
            let names = names(service).await?;
            let (_, repo) = place(&names, asked)?;
            let path = Some(asked.word(1)).filter(|p| !p.is_empty()).unwrap_or("/");
            let snapshot = asked.choice(&SNAPSHOT).unwrap_or("latest");
            let query = format!(
                "/api/v1/repos/{repo}/ls?snapshot={}&path={}",
                escaped(snapshot),
                escaped(path)
            );
            let list = service.ask("GET", &query, None).await?;
            if json {
                console.say_json(&list);
            } else {
                console.say(&show::folder(&list));
            }
        }
        "find" => {
            let names = names(service).await?;
            let (_, repo) = place(&names, asked)?;
            let query = format!("/api/v1/repos/{repo}/find?pattern={}", escaped(asked.word(1)));
            let found = service.ask("GET", &query, None).await?;
            if json {
                console.say_json(&found);
            } else {
                console.say(&show::found(&found));
            }
        }
        "calendar" => {
            let days = number(asked, &DAYS_AHEAD, CALENDAR_DAYS, CALENDAR_DAYS_MAX)?;
            let names = names(service).await?;
            let only = (!asked.words.is_empty()).then(|| plan(&names, asked.word(0))).transpose()?;
            let from = jiff::Timestamp::now().as_second();
            let to = from + i64::from(days) * 86400;
            let mut runs = service
                .ask("GET", &format!("/api/v1/calendar?from={from}&to={to}"), None)
                .await?;
            if let (Some(only), Some(runs)) = (only, runs["runs"].as_array_mut()) {
                runs.retain(|run| run["plan"] == only.as_str());
            }
            if json {
                console.say_json(&runs);
            } else {
                console.say(&show::calendar(&runs, &names, days));
            }
        }
        "report" => {
            let days = number(asked, &DAYS_BACK, REPORT_DAYS, REPORT_DAYS_MAX)?;
            let report = service.ask("GET", &format!("/api/v1/report?days={days}"), None).await?;
            if json {
                console.say_json(&report);
            } else {
                console.say(&show::report(&report));
            }
        }
        "system" => {
            let system = service.ask("GET", "/api/v1/system", None).await?;
            if json {
                console.say_json(&system);
            } else {
                console.say(&show::system(&system));
            }
        }
        "health" => {
            answers(service, HEALTH_TIME).await?;
            console.say("QuickRest answers.\n");
        }
        "deletions" => {
            let waiting = service.ask("GET", "/api/v1/deletions", None).await?;
            if json {
                console.say_json(&waiting);
            } else {
                let names = names(service).await?;
                console.say(&show::deletions(&waiting, &names));
            }
        }
        "pause" | "resume" => {
            let id = plan(&names(service).await?, asked.word(0))?;
            let path = format!("/api/v1/plans/{id}/{}", asked.command.name);
            let answer = service.ask("POST", &path, None).await?;
            if json {
                console.say_json(&answer);
            } else {
                console.say(&show::enabled(&answer));
            }
        }
        "people" => return people::people(asked, service, console).await,
        "add-person" => return people::add_person(asked, service, console).await,
        "change-person" => return people::change_person(asked, service, console).await,
        "delete-person" => return people::delete_person(asked, service, console).await,
        "tokens" => return people::tokens(asked, service, console).await,
        "add-token" => return people::add_token(asked, service, console).await,
        "delete-token" => return people::delete_token(asked, service, console).await,
        "approvals" => return people::approvals(asked, service, console).await,
        "approve" | "deny" => return people::decide(asked, service, console).await,
        "allow" => return allow::allow(asked, service, console).await,
        "folders" => return items::folders(asked, service, console).await,
        "repository" => return items::repository(asked, service, console).await,
        "check-update" => return settings::check_update(asked, service, console).await,
        "delete-operations" => return delete_operations(asked, service, console).await,
        "reset-password" => return people::reset_password(asked, service, console).await,
        "reset-2fa" => return people::reset_second_factor(asked, service, console).await,
        "settings" => return settings::show_all(asked, service, console).await,
        "change-settings" => return settings::change(asked, service, console, stop).await,
        "test-notification" => return settings::test_notification(asked, service, console).await,
        "config copies" => return settings::copies(asked, service, console).await,
        "config copy" => return settings::copy(asked, service, console).await,
        "dry-run" => return items::dry_run(asked, service, console).await,
        CONFIG_APPLY => return config_apply(asked, service, console, stop).await,
        "plan" => return items::one(Kind::Plan, asked, service, console).await,
        "storage" => return items::one(Kind::Storage, asked, service, console).await,
        "add-plan" => return items::add(Kind::Plan, asked, service, console, stop).await,
        "add-storage" => return items::add(Kind::Storage, asked, service, console, stop).await,
        "change-plan" => return items::change(Kind::Plan, asked, service, console, stop).await,
        "change-storage" => return items::change(Kind::Storage, asked, service, console, stop).await,
        "delete-plan" => return items::delete(Kind::Plan, asked, service, console).await,
        "use-copy" => return items::use_copy(asked, service, console).await,
        "delete-storage" => return items::delete(Kind::Storage, asked, service, console).await,
        "keep" => return keep(asked, service, console).await,
        "diff" => return diff(asked, service, console).await,
        "cat" => return cat(asked, service, console).await,
        "test" | "test-storage" => return test(asked, service, console).await,
        "pin" | "unpin" => {
            let names = names(service).await?;
            let (_, repo) = place(&names, asked)?;
            let path = format!("/api/v1/repos/{repo}/snapshots/{}", asked.command.name);
            let body = json!({"snapshot": asked.word(1)});
            return operate(asked, service, console, stop, &names, &path, Some(&body)).await;
        }
        "delete-snapshots" => {
            let names = names(service).await?;
            let (_, repo) = place(&names, asked)?;
            let path = format!("/api/v1/repos/{repo}/snapshots/forget");
            let body = json!({"snapshots": asked.words[1..]});
            if let Some(elsewhere) = show::deleted_here_alone(&names, &repo) {
                console.note(&elsewhere);
            }
            return operate(asked, service, console, stop, &names, &path, Some(&body)).await;
        }
        "adopt" => {
            let names = names(service).await?;
            let (plan, repo) = place(&names, asked)?;
            let path = format!("/api/v1/repos/{repo}/snapshots");
            let all = service.ask("GET", &path, None).await?;
            if let Some(after) = show::adopted(&plan, &all, &names) {
                console.note(&after);
            }
            return operate(asked, service, console, stop, &names, &format!("{path}/adopt"), None).await;
        }
        "maintain" => return protected::maintain(asked, service, console, stop).await,
        "restic" => return protected::restic(asked, service, console, stop).await,
        "key" => return protected::key(asked, service, console).await,
        "change-key" => return protected::change_key(asked, service, console).await,
        "recovery-kit" => return protected::recovery_kit(asked, service, console).await,
        "config seal" => return protected::seal(asked, service, console).await,
        "config import" => return protected::import(asked, service, console).await,
        "config restore" => return protected::restore_copy(asked, service, console).await,
        CONFIG_RECOVER => return protected::recover(asked, service, console).await,
        "config delete-copy" => return protected::delete_copy(asked, service, console).await,
        "install-update" => return protected::install_update(asked, service, console).await,
        "restore" => return restore(asked, service, console, stop).await,
        name => {
            let names = names(service).await?;
            let (plan, repo) = place(&names, asked)?;
            let path = match name {
                "backup" => format!("/api/v1/plans/{plan}/run"),
                "retention" => format!("/api/v1/plans/{plan}/forget"),
                "size" => format!("/api/v1/repos/{repo}/stats"),
                _ => format!("/api/v1/repos/{repo}/{name}"),
            };
            return operate(asked, service, console, stop, &names, &path, None).await;
        }
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   config_check
// ---------------------------
/// What the service says of a file of configuration as code (`quickrest config check`, main.rs):
/// the changes it would make, and its problems. None when no service answers here, or one that
/// does not know the question (of a version before).
pub async fn config_check(service: &Service, file: &Path, document: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let body = declared_body(file, document);
    let (200, status) = service.send("POST", DECLARED_CHECK_PATH, Some(&body)).await.ok()? else {
        return None;
    };
    let texts = |key: &str| {
        let lines = status[key].as_array()?.iter();
        Some(lines.filter_map(Value::as_str).map(clean).collect())
    };
    Some((texts("changes")?, texts("problems")?))
}

/// What the service is told of a file of configuration as code read here.
fn declared_body(file: &Path, document: &Value) -> Value {
    json!({
        "file": file.to_string_lossy(),
        "document": document,
        "open": crate::declared::open_to_others(file),
    })
}

// ---------------------------
//   config_apply
// ---------------------------
/// Have the configuration as code applied: the file the service takes it from, or once another
/// one, which is read here (the service may not see it: its /tmp is its own) and sent. A failure
/// unless all of it is in force at the end; a warning when something of it cannot be used now.
async fn config_apply(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    let mut body = json!({});
    if !asked.words.is_empty() {
        let status = service.ask("GET", "/api/v1/status", None).await?;
        let own = status["declared"]["file"].as_str().map(std::fs::canonicalize);
        let file = std::path::absolute(asked.word(0)).map_err(|err| Halt::Failed(format!("{}: {err}", asked.word(0))))?;
        // The service's own file, named all the same, is read by the service.
        if !matches!((own, std::fs::canonicalize(&file)), (Some(Ok(own)), Ok(this)) if own == this) {
            let document = crate::declared::read_file(&file).map_err(Halt::Failed)?;
            body = declared_body(&file, &document);
        }
    }
    console.progress("Applying...");
    let applied = tokio::select! {
        biased;
        answer = service.open_within(APPLY_TIME, "POST", DECLARED_APPLY_PATH, Some(&body)) => answer?,
        () = stop.cancelled() => {
            console.note("The service goes on with it. What came of it: quickrest log");
            return Err(Halt::Left);
        }
    };
    let went_well = applied.status().is_success();
    let status = read_json(applied).await?;
    if !went_well {
        return Err(Halt::Failed(show::error_text(&status)));
    }
    let in_force = matches!(status["state"].as_str(), Some("applied" | "unchanged"));
    let failing = show::declared_failing(&status);
    let code = match (in_force, failing.is_empty()) {
        (false, _) => EXIT_FAILED,
        (true, true) => EXIT_OK,
        (true, false) => EXIT_WARNING,
    };
    if asked.has(&JSON) {
        console.say_json(&status);
        return Ok(code);
    }
    console.say(&show::declared_changes(&status));
    console.say(&failing);
    let told = show::declared(&status);
    if !in_force {
        return Err(Halt::Failed(told));
    }
    console.say(&format!("{told}\n"));
    Ok(code)
}

// ---------------------------
//   service_log
// ---------------------------
/// Print the service's log: its last lines, and with --follow those that come after them.
async fn service_log(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    if let Some(choice) = [FULL, LEVEL].iter().find(|c| asked.has(c)) {
        let words = "is for an operation, or the newest of a plan: quickrest log ID --full";
        return Err(Halt::Usage(format!("--{} {words}", choice.name)));
    }
    let most = number(asked, &LINES, LINES_SHOWN, LINES_MAX)? as usize;
    let source = one_of(asked, &SOURCE, &LOG_SOURCES)?;
    follows_words(asked)?;
    // The lines of the source, and the number of the last of any.
    let read = async |since: u64| -> Step<(Vec<Value>, u64)> {
        let mut lines = match service.ask("GET", &format!("/api/v1/logs?since={since}"), None).await? {
            Value::Array(lines) => lines,
            _ => Vec::new(),
        };
        let last = lines.iter().filter_map(|line| line["seq"].as_u64()).max().unwrap_or(since);
        lines.retain(|line| source.is_none_or(|source| line["source"] == source));
        Ok((lines, last))
    };
    let (mut lines, mut last) = read(0).await?;
    lines.drain(..lines.len().saturating_sub(most));
    if asked.has(&JSON) {
        console.say_json(&Value::Array(lines));
        return Ok(EXIT_OK);
    }
    if lines.is_empty() {
        console.note("Nothing since the service started.");
    }
    console.say(&show::log_lines(&lines));
    let mut patience = Patience::default();
    while asked.has(&FOLLOW) && matches!(console.reader, Reader::There) {
        tokio::time::sleep(POLL).await;
        match read(last).await {
            Ok((lines, newest)) => {
                patience.answered();
                last = newest;
                if !lines.is_empty() {
                    console.say(&show::log_lines(&lines));
                }
            }
            Err(halt) => patience.wait(halt, console)?,
        }
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   steps_log
// ---------------------------
/// Print the extended log of an operation: all of it or its last lines, and with --follow those that come until it ends.
async fn steps_log(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let most = match asked.choice(&LINES) {
        Some(_) => number(asked, &LINES, LINES_SHOWN, LINES_MAX)? as usize,
        None => usize::MAX,
    };
    let mut chosen = String::new();
    for (choice, all) in [(SOURCE, &STEP_SOURCES), (LEVEL, &steps::Level::NAMES)] {
        if let Some(value) = one_of(asked, &choice, all)? {
            let _ = write!(chosen, "&{}={value}", choice.name);
        }
    }
    follows_words(asked)?;
    let id = logged(asked.word(0), service).await?;
    let about = format!("/api/v1/operations/{id}");
    let read = async |side: &str, limit: usize| -> Step<(Vec<Value>, bool)> {
        let path = format!("{about}/steps?limit={limit}{chosen}{side}");
        let mut page = match service.send("GET", &path, None).await? {
            (200, page) => page,
            (404, _) => return Err(no_operation(id)),
            (_, data) => return Err(Halt::Failed(show::error_text(&data))),
        };
        let more = page["more"] == true;
        let Value::Array(lines) = page["steps"].take() else {
            return Ok((Vec::new(), false));
        };
        Ok((lines, more))
    };
    // The last ones first, then those before them.
    let (mut lines, mut more) = read("", most.min(STEPS_PAGE)).await?;
    while more && lines.len() < most {
        let side = format!("&before={}", lines[0]["id"]);
        let (older, others) = read(&side, (most - lines.len()).min(STEPS_PAGE)).await?;
        more = others && !older.is_empty();
        lines.splice(..0, older);
    }
    if asked.has(&JSON) {
        console.say_json(&Value::Array(lines));
        return Ok(EXIT_OK);
    }
    if lines.is_empty() && !asked.has(&FOLLOW) {
        let chosen = !chosen.is_empty();
        console.note(&show::text(if chosen { "steps.none_shown" } else { "steps.none" }, &[]));
    }
    console.say(&show::steps(&lines));
    let mut last = lines.last().map_or(0, |line| line["id"].as_i64().unwrap_or_default());
    let mut patience = Patience::default();
    while asked.has(&FOLLOW) && matches!(console.reader, Reader::There) {
        // First whether it has ended, then its lines: none comes after those.
        let next = async {
            let op = service.ask("GET", &about, None).await?;
            let (lines, more) = read(&format!("&after={last}"), STEPS_PAGE).await?;
            Ok((DONE.contains(&op["status"].as_str().unwrap_or_default()), lines, more))
        };
        match next.await {
            Ok((ended, lines, more)) => {
                patience.answered();
                last = lines.last().map_or(last, |line| line["id"].as_i64().unwrap_or(last));
                console.say(&show::steps(&lines));
                match (more, ended) {
                    (true, _) => continue,
                    (false, true) => break,
                    (false, false) => {}
                }
            }
            Err(halt) => patience.wait(halt, console)?,
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   diff
// ---------------------------
/// Print what changed between two snapshots: unless they are given, the one before the newest
/// and the newest (compared).
async fn diff(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let (plan, repo) = place(&names, asked)?;
    // Newest first.
    let list = service.ask("GET", &format!("/api/v1/repos/{repo}/snapshots"), None).await?;
    let all = list.as_array().map(Vec::as_slice).unwrap_or_default();
    let known = |at: usize| all[at]["id"].as_str().map(str::to_string);
    let given = |word: usize| Some(asked.word(word)).filter(|id| !id.is_empty() && *id != "latest");
    let (newest, before) = compared(all, &plan).unzip();
    let newest = newest
        .and_then(known)
        .ok_or_else(|| Halt::Failed("there is no snapshot.".into()))?;
    let to = given(2).map_or_else(|| newest.clone(), str::to_string);
    let from = match (given(1), asked.word(1)) {
        (Some(id), _) => id.to_string(),
        (None, "") => before.flatten().and_then(known).ok_or_else(|| {
            Halt::Failed(if all.len() == 1 {
                "there is only one snapshot: nothing to compare it with.".into()
            } else {
                "no older snapshot is of the same plan, or of the same folders. To compare two others: quickrest diff PLAN FROM TO"
                    .into()
            })
        })?,
        (None, _) => newest,
    };
    let path = format!("/api/v1/repos/{repo}/diff?from={}&to={}", escaped(&from), escaped(&to));
    let changes = service.ask("GET", &path, None).await?;
    if asked.has(&JSON) {
        console.say_json(&changes);
    } else {
        console.say(&show::diff(&changes, &list, &from, &to));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   compared
// ---------------------------
/// Which two snapshots are compared unless they are given, by their places in the list (the newest first): the newest of
/// the plan, or of all when it has none, and the one before it of the same plan or, for the first of a plan and for one
/// that no plan made, of the same folders, as on the page (previous, in web/views/plan.js). Several jobs may have written
/// into one repository, each its own.
fn compared(list: &[Value], plan: &str) -> Option<(usize, Option<usize>)> {
    let first = (!list.is_empty()).then_some(0);
    let newest = list.iter().position(|one| one["plan"] == plan).or(first)?;
    let one = &list[newest];
    let older = || list.iter().enumerate().skip(newest + 1);
    let of_plan = older().find(|(_, other)| one["plan"].is_string() && other["plan"] == one["plan"]);
    let before = of_plan.or_else(|| older().find(|(_, other)| other["paths"] == one["paths"]));
    Some((newest, before.map(|(at, _)| at)))
}

// ---------------------------
//   cat
// ---------------------------
/// Write a file of a snapshot, or a folder as an archive, as it is. Never on a terminal, where
/// its bytes would act; and one that the service could not read to its end is a failure.
async fn cat(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    if console.screen {
        return Err(Halt::Usage(
            "a file is not written on a terminal: send it to a file (> FILE) or to a program (| PROGRAM)".into(),
        ));
    }
    let names = names(service).await?;
    let (_, repo) = place(&names, asked)?;
    let query = format!(
        "/api/v1/repos/{repo}/download?snapshot={}&path={}&archive={}",
        escaped(asked.choice(&SNAPSHOT).unwrap_or("latest")),
        escaped(asked.word(1)),
        if asked.has(&ZIP) { "zip" } else { "" }
    );
    let mut answer = service.open("GET", &query, None).await?;
    if !answer.status().is_success() {
        return Err(Halt::Failed(show::error_text(&read_json(answer).await?)));
    }
    while let Some(part) = answer.body_mut().frame().await {
        let part = part.map_err(|_| {
            Halt::Failed("this is not the whole of it: reading it from the backup broke off. quickrest log says why".into())
        })?;
        if part.data_ref().is_some_and(|bytes| !console.pass(bytes)) {
            break;
        }
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   test
// ---------------------------
/// Test a storage, or the repository of a plan (--create: made when there is none there): a
/// failure when it cannot be used now.
async fn test(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let names = names(service).await?;
    let (path, name, fine) = if asked.command.name == "test-storage" {
        let id = item(&names, "storages", asked.word(0))?;
        let name = names.name("storages", &id);
        (format!("/api/v1/storages/{id}/test"), name, "storage.test_ok")
    } else {
        let (_, repo) = place(&names, asked)?;
        let name = names.name("repos", &repo);
        (format!("/api/v1/repos/{repo}/test"), name, "tested.ok")
    };
    console.progress("Testing...");
    let create = asked.has(&CREATE).then(|| json!({"create": true}));
    let tested = service.ask("POST", &path, create.as_ref()).await?;
    let why = show::test_failure(&tested);
    let fine = if tested["code"] == crate::api::IS_NEW {
        "storage.test_new"
    } else {
        fine
    };
    if asked.has(&JSON) {
        console.say_json(&tested);
        return Ok(if why.is_none() { EXIT_OK } else { EXIT_FAILED });
    }
    match why {
        None => console.say(&format!("{}: {}\n", clean(&name), text(fine, &[]))),
        Some(why) => return Err(Halt::Failed(format!("{}: {why}", clean(&name)))),
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   keep
// ---------------------------
/// Keep snapshots that wait to be deleted: those named, or with --all every one.
async fn keep(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    if asked.has(&ALL) != asked.words.is_empty() {
        return Err(Halt::Usage(usage(asked.command)));
    }
    let mut ids = asked.words.clone();
    if asked.has(&ALL) {
        ids = show::waiting(&service.ask("GET", "/api/v1/deletions", None).await?);
        if ids.is_empty() {
            console.say(&format!("{}\n", text("deletions.none", &[])));
            return Ok(EXIT_OK);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let kept = match service
        .send("POST", "/api/v1/deletions/keep", Some(&json!({"ids": ids})))
        .await?
    {
        (200, answer) => answer["kept"].as_u64().unwrap_or_default(),
        (404, _) => 0,
        (_, data) => return Err(Halt::Failed(show::error_text(&data))),
    };
    if kept > 0 {
        console.say(&format!("{}\n", text("deletions.kept", &[("count", kept.to_string())])));
    }
    match ids.len() as u64 - kept {
        0 => Ok(EXIT_OK),
        others => Err(Halt::Failed(format!(
            "{others} of those asked did not wait to be deleted: quickrest deletions lists those that do"
        ))),
    }
}

// ---------------------------
//   restore
// ---------------------------
/// Restore paths of a snapshot into a new folder of RESTORE_ROOTS. Where it may go is the
/// core's to say: this only finds the folder's name when none is given.
async fn restore(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    if asked.has(&PREVIEW) && asked.has(&NO_WAIT) {
        return Err(Halt::Usage("--preview goes without --no-wait: nothing is queued".into()));
    }
    let names = names(service).await?;
    let (plan, repo) = place(&names, asked)?;
    let roots: Vec<&str> = names.config["roots"]["restore"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if asked.has(&IN_PLACE) {
        return protected::restore_in_place(asked, service, console, stop, &names, (&plan, &repo)).await;
    }
    if let Some(choice) = [&EXISTING, &BACKUP_FIRST].into_iter().find(|choice| asked.has(choice)) {
        return Err(Halt::Usage(format!("--{} goes with --in-place", choice.name)));
    }
    let Some(first) = roots.first() else {
        return Err(Halt::Failed(text("error.restore_roots_unset", &[])));
    };
    let to = asked.choice(&TO).map(|to| to.trim_end_matches('/'));
    let (root, name) = match to.map(|to| (to, to.rsplit_once('/'))) {
        None => ((*first).to_string(), show::restore_name(&names.plan_name(&plan))),
        Some((name, None)) => ((*first).to_string(), name.to_string()),
        Some((_, Some((root, name)))) => (if root.is_empty() { "/" } else { root }.to_string(), name.to_string()),
    };
    if !roots.contains(&root.as_str()) {
        return Err(Halt::Failed(format!(
            "--to is a new folder right inside one of RESTORE_ROOTS: {}",
            roots.join(", ")
        )));
    }
    let snapshot = restored_from(asked, service, (&plan, &repo)).await?;
    let paths = &asked.words[1..];
    let without = asked.has(&WITHOUT_DISK);
    let body =
        json!({"snapshot": snapshot, "paths": paths, "into": "new", "root": root, "name": name, "without_disk": without});
    if !asked.has(&JSON) {
        console.note(&format!("Into {root}/{name}"));
    }
    let path = format!("/api/v1/repos/{repo}/restore");
    if asked.has(&PREVIEW) {
        return preview(asked, service, console, &path, &body).await;
    }
    operate(asked, service, console, stop, &names, &path, Some(&body)).await
}

/// The snapshot to restore from: the one asked for, or the newest. Not the newest unseen when its backup
/// lacked something that the older ones may have, a disk or all of the files: a restore of what is
/// not in it writes nothing, and ends well. Nor one dated later than now, by a clock that was wrong: the
/// last one made may be another.
async fn restored_from(asked: &Asked, service: &Service, (plan, repo): (&str, &str)) -> Step<String> {
    if let Some(snapshot) = asked.choice(&SNAPSHOT) {
        return Ok(snapshot.to_string());
    }
    let status = service.ask("GET", "/api/v1/status", None).await?;
    let now = status["plans"].as_array().into_iter().flatten().find(|one| one["id"] == plan);
    let doubt = if let Some(now) = now.filter(|now| now["lacks"] == true) {
        let why = now["last"]["error"]
            .as_str()
            .map_or_else(String::new, |why| format!(" ({})", clean(why)));
        format!("the newest snapshot lacks something that the older ones may have{why}")
    } else {
        // What cannot be listed cannot be restored either, which says why.
        let listed = service.send("GET", &format!("/api/v1/repos/{repo}/snapshots"), None).await?.1;
        let newest = &listed[0];
        if !is_ahead(newest) {
            return Ok("latest".into());
        }
        format!(
            "the newest snapshot is dated {}, later than now: the clock was wrong when it was made, or it is now, and \
             the last one made may be another",
            show::when_text(&newest["time"])
        )
    };
    let name = asked.word(0);
    Err(Halt::Failed(format!(
        "{doubt}.\n\
         Choose one of quickrest snapshots {name}, and name it: --snapshot ID (or --snapshot latest, to take the newest)"
    )))
}

/// Say what a restore would write, and write nothing.
async fn preview(asked: &Asked, service: &Service, console: &mut Console<'_>, path: &str, body: &Value) -> Step<u8> {
    console.progress(&text("restore.previewing", &[]));
    let seen = service.ask("POST", &format!("{path}/preview"), Some(body)).await?;
    if asked.has(&JSON) {
        console.say_json(&seen);
    } else {
        console.say(&show::preview(&seen));
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   delete_operations
// ---------------------------
/// Take operations that ended out of the history: with --yes, else say what goes and what stays.
async fn delete_operations(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let ids = asked
        .words
        .iter()
        .map(|word| operation_id(word))
        .collect::<Step<Vec<i64>>>()?;
    if !asked.has(&YES) {
        return Err(Halt::Usage(format!(
            "this takes them out of the history, with their logs. The backups stay.\nTo do it: quickrest delete-operations {} --yes",
            asked.words.join(" ")
        )));
    }
    let answer = service
        .ask("POST", "/api/v1/operations/remove", Some(&json!({"ids": ids})))
        .await?;
    let removed = answer["removed"].as_array().map_or(0, Vec::len);
    if asked.has(&JSON) {
        console.say_json(&answer);
    } else {
        console.say(&format!("Taken out of the history: {removed} of {}\n", ids.len()));
    }
    // One that runs, or that is not there, stays as it is.
    Ok(if removed == ids.len() { EXIT_OK } else { EXIT_FAILED })
}

// ---------------------------
//   operate
// ---------------------------
/// Queue an operation, wait for its end (unless --no-wait) and say how it went.
async fn operate(
    asked: &Asked,
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
    names: &Names,
    path: &str,
    body: Option<&Value>,
) -> Step<u8> {
    let json = asked.has(&JSON);
    let queued = match person::send(asked, service, console, protected::why(asked), "POST", path, body).await? {
        (202, op) => op,
        // Snapshots whose deletion waits: nothing runs yet.
        (200, data) if data["delayed"].is_number() => {
            if json {
                console.say_json(&data);
            } else {
                console.say(&show::delayed(&data));
            }
            return Ok(EXIT_OK);
        }
        (_, data) => {
            let mut why = show::error_text(&data);
            // Told, not waited for: it may have started before what this one was asked for.
            if let Some(id) = data["operation"]["id"].as_i64() {
                let _ = write!(why, " It is #{id}: quickrest log {id}");
            }
            return Err(Halt::Failed(why));
        }
    };
    let id = queued["id"].as_i64().unwrap_or_default();
    if asked.has(&NO_WAIT) {
        if json {
            console.say_json(&queued);
        } else {
            console.say(&format!(
                "{} is queued. How it goes: quickrest log {id}\n",
                names.title(&queued)
            ));
        }
        return Ok(EXIT_OK);
    }
    let op = follow(service, console, stop, names, id).await?;
    let status = op["status"].as_str().unwrap_or_default();
    if json {
        console.say_json(&op);
    } else if status == SUCCESS && asked.command.name == "restic" {
        // What restic said is the answer.
        console.say(&show::said(&op));
    } else if status == SUCCESS || status == WARNING {
        console.say(&show::outcome(&op, names));
    } else {
        console.note(&show::outcome(&op, names));
        console.note(&show::log_tail(&op, LOG_TAIL));
    }
    Ok(match status {
        SUCCESS => EXIT_OK,
        WARNING => EXIT_WARNING,
        _ => EXIT_FAILED,
    })
}

// ---------------------------
//   Patience
// ---------------------------
/// The wait for a service that does not answer: it restarts, for an update, and answers again soon.
#[derive(Default)]
struct Patience {
    /// Since when it does not.
    since: Option<Instant>,
}

// ---------------------------
//   Patience impl
// ---------------------------
impl Patience {
    /// It answered.
    fn answered(&mut self) {
        self.since = None;
    }

    /// It did not: say that it is waited for, or give up after LOST_FOR.
    fn wait(&mut self, halt: Halt, console: &mut Console<'_>) -> Step<()> {
        if !matches!(halt, Halt::Failed(_)) || self.since.get_or_insert_with(Instant::now).elapsed() > LOST_FOR {
            return Err(halt);
        }
        console.progress("The service does not answer: waiting for it...");
        Ok(())
    }
}

// ---------------------------
//   follow
// ---------------------------
/// Wait for the end of an operation, showing how it goes: the operation as it ended.
async fn follow(
    service: &Service,
    console: &mut Console<'_>,
    stop: &CancellationToken,
    names: &Names,
    id: i64,
) -> Step<Value> {
    let path = format!("/api/v1/operations/{id}");
    let mut patience = Patience::default();
    let leave = |console: &mut Console<'_>| {
        console.note(&format!(
            "#{id} goes on. How it goes: quickrest log {id}. To stop it: quickrest cancel {id}"
        ));
        Err(Halt::Left)
    };
    loop {
        // Ctrl+C may come while an answer is waited for too.
        let answer = tokio::select! {
            biased;
            () = stop.cancelled() => return leave(console),
            answer = service.send("GET", &path, None) => answer,
        };
        match answer {
            Ok((200, op)) => {
                patience.answered();
                if DONE.contains(&op["status"].as_str().unwrap_or_default()) {
                    console.wipe();
                    return Ok(op);
                }
                console.progress(&show::progress(&op, names));
            }
            Ok((_, data)) => return Err(Halt::Failed(show::error_text(&data))),
            Err(halt) => patience.wait(halt, console).map_err(|halt| match halt {
                Halt::Failed(why) => Halt::Failed(format!("{why}\nHow #{id} went is in quickrest log {id}")),
                halt => halt,
            })?,
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = stop.cancelled() => return leave(console),
        }
    }
}

// ---------------------------
//   Names
// ---------------------------
/// The configuration, for the names in it.
async fn names(service: &Service) -> Step<Names> {
    let config = service.ask("GET", "/api/v1/config", None).await?;
    Ok(Names { config })
}

/// The ID of the plan a word names.
fn plan(names: &Names, word: &str) -> Step<String> {
    item(names, "plans", word)
}

/// The ID of what a word names in a list ("plans", "storages"): by its ID, by its name, or by its
/// name in other cases of the letters.
fn item(names: &Names, kind: &str, word: &str) -> Step<String> {
    names.find(kind, word).map_err(|found| {
        let one = kind.trim_end_matches('s');
        let mut why = if found.is_empty() {
            format!("there is no {one} {word:?}.")
        } else {
            format!("more than one {one} is named {word:?}: use its ID.")
        };
        let shown = if found.is_empty() { names.list(kind) } else { found };
        for (id, name) in shown {
            let _ = write!(why, "\n  {id}  {}", clean(&name));
        }
        Halt::Failed(why)
    })
}

/// The plan of a command, and the repository it is about: the plan's own, or with --copy that
/// of its copy on a storage.
fn place(names: &Names, asked: &Asked) -> Step<(String, String)> {
    let plan = plan(names, asked.word(0))?;
    let repo = match asked.choice(&COPY) {
        Some(typed) => copy_on(names, &plan, typed)?,
        None => plan.clone(),
    };
    Ok((plan, repo))
}

/// The copy of a plan on a storage: its repository.
fn copy_on(names: &Names, plan: &str, typed: &str) -> Step<String> {
    let copies = names.copies(plan);
    let on: Vec<&(String, String, String)> = copies
        .iter()
        .filter(|(repo, storage, name)| typed == repo || typed == storage || name.eq_ignore_ascii_case(typed))
        .collect();
    if let [(repo, ..)] = on.as_slice() {
        return Ok(repo.clone());
    }
    let mut why = match (copies.is_empty(), on.is_empty()) {
        (true, _) => "this plan has no copies.".to_string(),
        (false, true) => format!("this plan has no copy on {typed:?}. Its copies:"),
        (false, false) => format!("this plan has more than one copy on {typed:?}: use the ID of one."),
    };
    for (repo, _, name) in &copies {
        let _ = write!(why, "\n  {repo}  {}", clean(name));
    }
    Err(Halt::Failed(why))
}

/// The value of an option that is a number from 1 to most, what it is unless it is written.
fn number(asked: &Asked, choice: &Choice, unless: u32, most: u32) -> Step<u32> {
    match asked.choice(choice).map(str::parse::<u32>) {
        None => Ok(unless),
        Some(Ok(number)) if (1..=most).contains(&number) => Ok(number),
        Some(_) => Err(Halt::Usage(format!("--{} is a number from 1 to {most}", choice.name))),
    }
}

/// The value of an option that is one of some words, None unless it is written.
fn one_of<'a>(asked: &'a Asked, choice: &Choice, all: &[&str]) -> Step<Option<&'a str>> {
    let value = asked.choice(choice);
    if value.is_some_and(|value| !all.contains(&value)) {
        return Err(Halt::Usage(format!("--{} is one of: {}", choice.name, all.join(", "))));
    }
    Ok(value)
}

/// Refuse lines that go on coming as the one document that JSON is.
fn follows_words(asked: &Asked) -> Step<()> {
    if asked.has(&FOLLOW) && asked.has(&JSON) {
        return Err(Halt::Usage("--follow goes without --json".into()));
    }
    Ok(())
}

/// The operation whose log a word asks for: the one of that number, or the newest of a plan and of its repositories.
async fn logged(word: &str, service: &Service) -> Step<i64> {
    if let Ok(id) = operation_id(word) {
        return Ok(id);
    }
    let plan = plan(&names(service).await?, word)?;
    let path = format!("/api/v1/operations?plan={plan}&all=1&limit=1");
    let newest = service.ask("GET", &path, None).await?;
    newest[0]["id"]
        .as_i64()
        .ok_or_else(|| Halt::Failed("nothing ran for this plan so far.".into()))
}

/// That there is no operation of a number.
fn no_operation(id: i64) -> Halt {
    Halt::Failed(format!("there is no operation #{id}"))
}

/// The number of an operation, with or without its #.
fn operation_id(word: &str) -> Step<i64> {
    word.trim_start_matches('#')
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            Halt::Usage(format!(
                "{word:?} is not the number of an operation: quickrest operations lists them"
            ))
        })
}

/// A value of a query.
fn escaped(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}
