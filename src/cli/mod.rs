//! The command line: what a person at the machine, or a script, asks of the service that runs.
//!
//! A command is a request to the core, on the socket it keeps for this (COMMAND_SOCKET in
//! CONFIG_DIR, open to root alone): the same API as the page, so the same queue, limits, history
//! and audit log, and no second way to do anything. The core decides what a command may do
//! (api::command_router), not this program. The words are the page's (web/i18n/en.json).
//!
//! What a command prints goes through Console, which writes by escape whatever could act on the
//! terminal: the names of files come from the backups, and who made a file chose its name.

mod show;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use self::show::{Names, clean, text};
use crate::consts::{COMMAND_SOCKET, CONFIG_FILE, DEFAULT_CONFIG_DIR, Env, HEADER_USER, VERSION, env_text};
use crate::history::{DONE, SUCCESS, WARNING};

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
/// The operations listed unless --limit says otherwise.
const OPERATIONS: u32 = 20;
/// The most operations the core gives at once.
const OPERATIONS_MAX: u32 = 500;
/// The last lines of the log shown under an operation that failed.
const LOG_TAIL: usize = 10;

// ---------------------------
//   Commands
// ---------------------------
/// An option of a command.
struct Choice {
    /// Its name, without the dashes.
    name: &'static str,
    /// What its value is called; "" for one that takes none.
    value: &'static str,
    /// What it does.
    does: &'static str,
}

/// A command.
struct Command {
    /// Its name.
    name: &'static str,
    /// Its title in the list, "" to go on under the one before.
    group: &'static str,
    /// What follows the name, as the usage writes it.
    takes: &'static str,
    /// How many words follow the name: at least, at most.
    words: (usize, usize),
    /// Its options.
    choices: &'static [&'static Choice],
    /// What it does, in the list.
    does: &'static str,
    /// What else there is to know, in its own help.
    more: &'static str,
}

/// --json.
const JSON: Choice = Choice {
    name: "json",
    value: "",
    does: "print the service's answer as JSON",
};
/// --no-wait.
const NO_WAIT: Choice = Choice {
    name: "no-wait",
    value: "",
    does: "queue it and leave, without waiting for the end",
};
/// --copy.
const COPY: Choice = Choice {
    name: "copy",
    value: "STORAGE",
    does: "the plan's copy on this storage (name or ID), not its own repository",
};
/// --snapshot.
const SNAPSHOT: Choice = Choice {
    name: "snapshot",
    value: "ID",
    does: "the snapshot, from quickrest snapshots (default: the newest)",
};
/// --to.
const TO: Choice = Choice {
    name: "to",
    value: "FOLDER",
    does: "the new folder: a name, or its whole path inside one of RESTORE_ROOTS",
};
/// --limit.
const LIMIT: Choice = Choice {
    name: "limit",
    value: "N",
    does: "how many, newest first (default 20, at most 500)",
};

/// Every command that talks to the service.
const COMMANDS: &[Command] = &[
    Command {
        name: "status",
        group: "Look",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "each plan's last and next backup, what runs now, what needs a look",
        more: "",
    },
    Command {
        name: "plans",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the plans, with their IDs",
        more: "",
    },
    Command {
        name: "storages",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the storages, and whether their last test went well",
        more: "",
    },
    Command {
        name: "operations",
        group: "",
        takes: "[PLAN]",
        words: (0, 1),
        choices: &[&LIMIT, &JSON],
        does: "what ran and what runs, newest first",
        more: "",
    },
    Command {
        name: "log",
        group: "",
        takes: "ID",
        words: (1, 1),
        choices: &[&JSON],
        does: "one operation: how it went, and its log",
        more: "ID is the number quickrest operations shows.",
    },
    Command {
        name: "backup",
        group: "Back up",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&NO_WAIT, &JSON],
        does: "back up a plan now, and wait for the end",
        more: "Ctrl+C leaves the backup going: quickrest cancel stops it. A plan already being backed up is\n\
               refused, since that backup may have read the files before you changed them.",
    },
    Command {
        name: "cancel",
        group: "",
        takes: "ID",
        words: (1, 1),
        choices: &[],
        does: "stop an operation that is queued or runs",
        more: "ID is the number quickrest status shows.",
    },
    Command {
        name: "snapshots",
        group: "Find and restore",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &JSON],
        does: "the snapshots of a plan, newest first",
        more: "",
    },
    Command {
        name: "ls",
        group: "",
        takes: "PLAN [PATH]",
        words: (1, 2),
        choices: &[&SNAPSHOT, &COPY, &JSON],
        does: "a folder of a snapshot",
        more: "",
    },
    Command {
        name: "find",
        group: "",
        takes: "PLAN NAME",
        words: (2, 2),
        choices: &[&COPY, &JSON],
        does: "a file by a part of its name, in every snapshot",
        more: "NAME may be a pattern in quotes: '*.pdf'.",
    },
    Command {
        name: "restore",
        group: "",
        takes: "PLAN PATH...",
        words: (2, 101),
        choices: &[&SNAPSHOT, &TO, &COPY, &NO_WAIT, &JSON],
        does: "restore files or folders into a new folder",
        more: "It never writes over a file: the new folder is made inside one of RESTORE_ROOTS, and what is\n\
               restored keeps its whole path in it. To put files back where they were, use the page.",
    },
    Command {
        name: "check",
        group: "Maintain",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "check the repository, and a part of its data",
        more: "",
    },
    Command {
        name: "verify",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "test a restore: a few files read back and compared",
        more: "",
    },
    Command {
        name: "retention",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&NO_WAIT, &JSON],
        does: "forget the snapshots the plan's retention does not keep",
        more: "",
    },
    Command {
        name: "prune",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "free the space of forgotten snapshots",
        more: "",
    },
    Command {
        name: "unlock",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "remove the locks a run that did not end left in the repository",
        more: "Only once nothing else works on that repository, from this machine or another.",
    },
];

/// The commands that do not talk to the service (main.rs), for the help.
const SETUP: &[(&str, &str)] = &[
    (
        "config check FILE",
        "check a file of configuration as code, and say what it would change",
    ),
    ("config export", "print the configuration as such a file"),
    (
        "update",
        "what the page's Update now runs: installs from the package repository",
    ),
    ("--version", "print the version"),
];

// ---------------------------
//   Asked
// ---------------------------
/// A command as it was written.
struct Asked {
    /// Which.
    command: &'static Command,
    /// The words after its name.
    words: Vec<String>,
    /// Its options, with their values ("" for one that takes none).
    choices: Vec<(&'static str, String)>,
}

// ---------------------------
//   Asked impl
// ---------------------------
impl Asked {
    /// Read a command: what it is, else what is wrong with it.
    fn read(arguments: &[String]) -> Result<Self, String> {
        let name = arguments.first().map_or("", String::as_str);
        let Some(command) = COMMANDS.iter().find(|c| c.name == name) else {
            return Err(format!("there is no command {name:?}: quickrest --help lists them"));
        };
        let mut asked = Self {
            command,
            words: Vec::new(),
            choices: Vec::new(),
        };
        let mut rest = arguments.iter().skip(1);
        let mut only_words = false;
        while let Some(argument) = rest.next() {
            if only_words || !argument.starts_with('-') || argument == "-" {
                asked.words.push(argument.clone());
                continue;
            }
            if argument == "--" {
                only_words = true;
                continue;
            }
            let (written, given) = argument
                .split_once('=')
                .map_or((argument.as_str(), None), |(name, value)| (name, Some(value.to_string())));
            let Some(choice) = command.choices.iter().find(|c| written.strip_prefix("--") == Some(c.name)) else {
                return Err(format!("quickrest {name} has no option {written}\n{}", usage(command)));
            };
            let value = match (choice.value, given) {
                ("", None) => String::new(),
                ("", Some(_)) => return Err(format!("--{} takes no value", choice.name)),
                (_, Some(value)) => value,
                (what, None) => rest
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("--{} needs a value: {what}", choice.name))?,
            };
            asked.choices.push((choice.name, value));
        }
        let (least, most) = command.words;
        if asked.words.len() < least || asked.words.len() > most {
            return Err(usage(command));
        }
        Ok(asked)
    }

    /// The value of an option, the last one written; None when it is not there.
    fn choice(&self, choice: &Choice) -> Option<&str> {
        self.choices
            .iter()
            .rev()
            .find(|(n, _)| *n == choice.name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether the command takes an option.
    fn takes(&self, choice: &Choice) -> bool {
        self.command.choices.iter().any(|c| c.name == choice.name)
    }

    /// Whether an option is there.
    fn has(&self, choice: &Choice) -> bool {
        self.choice(choice).is_some()
    }

    /// A word after the name, "" when there is none.
    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }
}

// ---------------------------
//   Help
// ---------------------------
/// The usage line of a command.
fn usage(command: &Command) -> String {
    let mut line = format!("usage: quickrest {}", command.name);
    for choice in command.choices {
        let _ = match choice.value {
            "" => write!(line, " [--{}]", choice.name),
            value => write!(line, " [--{} {value}]", choice.name),
        };
    }
    if !command.takes.is_empty() {
        line.push(' ');
        line.push_str(command.takes);
    }
    line
}

/// The help of one command.
fn command_help(command: &Command) -> String {
    let mut text = format!("{}\n\n{}\n", usage(command), sentence(command.does));
    if !command.more.is_empty() {
        text.push_str(command.more);
        text.push('\n');
    }
    if command.takes.contains("PLAN") {
        text.push_str("PLAN is the name of a plan, or its ID.\n");
    }
    let rows: Vec<(String, &str)> = command
        .choices
        .iter()
        .map(|c| (format!("--{} {}", c.name, c.value).trim_end().to_string(), c.does))
        .collect();
    if !rows.is_empty() {
        text.push('\n');
        text.push_str(&columns(&rows));
    }
    text
}

/// The usage of a command of SETUP, "" for another.
fn setup_help(name: &str) -> String {
    let mut text = String::new();
    for (takes, does) in SETUP.iter().filter(|(takes, _)| takes.split(' ').next() == Some(name)) {
        let _ = writeln!(text, "usage: quickrest {takes}\n  {}", sentence(does));
    }
    text
}

/// The first letter in upper case, and a full stop.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map_or_else(String::new, |first| format!("{}{}.", first.to_uppercase(), letters.as_str()))
}

/// Two columns, the first as wide as its widest.
fn columns(rows: &[(String, &str)]) -> String {
    let width = rows.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let mut text = String::new();
    for (name, does) in rows {
        let _ = writeln!(text, "  {name:width$}  {does}");
    }
    text
}

/// The help: every command.
pub fn help() -> String {
    let mut text = format!(
        "QuickRest {}\n\nusage: quickrest COMMAND [OPTIONS]\n       quickrest COMMAND --help\n",
        *VERSION
    );
    let named = |command: &Command| format!("{} {}", command.name, command.takes).trim_end().to_string();
    let width = COMMANDS.iter().map(|c| named(c).len()).max().unwrap_or(0);
    for command in COMMANDS {
        if !command.group.is_empty() {
            let _ = writeln!(text, "\n{}", command.group);
        }
        let _ = writeln!(text, "  {:width$}  {}", named(command), command.does);
    }
    text.push_str("\nSet up\n");
    for (name, does) in SETUP {
        let _ = writeln!(text, "  {name:width$}  {does}");
    }
    text.push_str(
        "\nPLAN is the name of a plan, or its ID. The commands ask the service that runs on this machine: use\n\
         them as root. quickrest alone, without a command, is the service itself: systemctl starts it.\n",
    );
    text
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
    /// Whether that line is there now.
    shown: bool,
    /// Why what was asked for could not be written (a full disk), if it could not.
    lost: Option<String>,
}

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
            shown: false,
            lost: None,
        }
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

    /// Write to out. A reader that left (head) is not an error; anything else is kept in lost.
    fn write(&mut self, text: &str) {
        self.wipe();
        if let Err(err) = self.out.write_all(text.as_bytes()).and_then(|()| self.out.flush())
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            self.lost = Some(err.to_string());
        }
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
//   Service
// ---------------------------
/// The service that runs on this machine.
pub struct Service {
    /// COMMAND_SOCKET.
    pub socket: PathBuf,
    /// Who asks, for the audit log.
    pub who: String,
}

// ---------------------------
//   Service impl
// ---------------------------
impl Service {
    /// The service of this environment, asked by who runs this.
    pub fn of(env: &Env) -> Self {
        Self {
            socket: config_dir(env).join(COMMAND_SOCKET),
            who: who(env),
        }
    }

    /// Send a request: the status and the JSON of the answer.
    async fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Step<(u16, Value)> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|err| Halt::Failed(self.not_there(&err)))?;
        let broken = |err: String| Halt::Failed(format!("the service did not answer: {err}"));
        let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "core")
            .header("content-type", "application/json")
            .header(HEADER_USER, crate::text::header_name(&self.who))
            .body(Full::new(Bytes::from(body.map(Value::to_string).unwrap_or_default())))
            .map_err(|err| broken(err.to_string()))?;
        let answer = crate::gateway::request_on(stream, request).await.map_err(broken)?;
        let status = answer.status().as_u16();
        let body = tokio::time::timeout(BODY_TIME, answer.into_body().collect())
            .await
            .map_err(|_| broken("timeout".into()))?
            .map_err(|err| broken(err.to_string()))?
            .to_bytes();
        Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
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
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => format!(
                "the service does not run here (nothing answers on {}). To start it: systemctl start quickrest",
                self.socket.display()
            ),
            _ => format!("cannot reach the service on {}: {err}", self.socket.display()),
        }
    }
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

// ---------------------------
//   typed_alone
// ---------------------------
/// Whether `quickrest` without a command was typed by a person who wants to know what it does,
/// and not started as the service: from a terminal, not by systemd, with no CONFIG_DIR given and
/// no folder at the default place (the container's). It would else start a second QuickRest,
/// with a configuration of its own in that folder, beside the one that runs.
pub fn typed_alone(env: &Env, terminal: bool, default_dir: &Path) -> bool {
    let started = ["CONFIG_DIR", "INVOCATION_ID"]
        .iter()
        .any(|name| !env_text(env, name).is_empty());
    terminal && !started && !default_dir.exists()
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
    if let Some(err) = console.lost.take() {
        console.complain(&format!("cannot write the answer: {err}"));
        // An answer cut short is no answer. A backup that was made stays one.
        if !asked.takes(&NO_WAIT) {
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
        "plans" | "storages" => {
            let names = names(service).await?;
            match (json, asked.command.name) {
                (true, list) => console.say_json(&names.config[list]),
                (false, "plans") => console.say(&show::plans(&names)),
                (false, _) => console.say(&show::storages(&names)),
            }
        }
        "operations" => {
            let limit = match asked.choice(&LIMIT).map(str::parse::<u32>) {
                None => OPERATIONS,
                Some(Ok(limit)) if (1..=OPERATIONS_MAX).contains(&limit) => limit,
                Some(_) => return Err(Halt::Usage(format!("--limit is a number from 1 to {OPERATIONS_MAX}"))),
            };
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
        "log" => {
            let id = operation_id(asked.word(0))?;
            let op = match service.send("GET", &format!("/api/v1/operations/{id}"), None).await? {
                (200, op) => op,
                (404, _) => return Err(Halt::Failed(format!("there is no operation #{id}"))),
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
            let (_, repo) = place(&names, asked)?;
            let list = service.ask("GET", &format!("/api/v1/repos/{repo}/snapshots"), None).await?;
            if json {
                console.say_json(&list);
            } else {
                console.say(&show::snapshots(&list));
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
        "restore" => return restore(asked, service, console, stop).await,
        name => {
            let names = names(service).await?;
            let (plan, repo) = place(&names, asked)?;
            let path = match name {
                "backup" => format!("/api/v1/plans/{plan}/run"),
                "retention" => format!("/api/v1/plans/{plan}/forget"),
                _ => format!("/api/v1/repos/{repo}/{name}"),
            };
            return operate(asked, service, console, stop, &names, &path, None).await;
        }
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   restore
// ---------------------------
/// Restore paths of a snapshot into a new folder of RESTORE_ROOTS. Where it may go is the
/// core's to say: this only finds the folder's name when none is given.
async fn restore(asked: &Asked, service: &Service, console: &mut Console<'_>, stop: &CancellationToken) -> Step<u8> {
    let names = names(service).await?;
    let (plan, repo) = place(&names, asked)?;
    let roots: Vec<&str> = names.config["roots"]["restore"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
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
    let snapshot = asked.choice(&SNAPSHOT).unwrap_or("latest");
    let paths = &asked.words[1..];
    let body = json!({"snapshot": snapshot, "paths": paths, "into": "new", "root": root, "name": name});
    if !asked.has(&JSON) {
        console.note(&format!("Into {root}/{name}"));
    }
    let path = format!("/api/v1/repos/{repo}/restore");
    operate(asked, service, console, stop, &names, &path, Some(&body)).await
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
    let queued = match service.send("POST", path, body).await? {
        (202, op) => op,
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
    let mut lost: Option<Instant> = None;
    loop {
        match service.send("GET", &path, None).await {
            Ok((200, op)) => {
                lost = None;
                if DONE.contains(&op["status"].as_str().unwrap_or_default()) {
                    console.wipe();
                    return Ok(op);
                }
                console.progress(&show::progress(&op, names));
            }
            Ok((_, data)) => return Err(Halt::Failed(show::error_text(&data))),
            // The service restarts, for an update: it answers again soon.
            Err(Halt::Failed(why)) => {
                if lost.get_or_insert_with(Instant::now).elapsed() > LOST_FOR {
                    return Err(Halt::Failed(format!("{why}\nHow #{id} went is in quickrest log {id}")));
                }
                console.progress("The service does not answer: waiting for it...");
            }
            Err(halt) => return Err(halt),
        }
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = stop.cancelled() => {
                console.note(&format!(
                    "#{id} goes on. How it goes: quickrest log {id}. To stop it: quickrest cancel {id}"
                ));
                return Err(Halt::Left);
            }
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

/// The ID of the plan a word names: by its ID, by its name, or by its name in other cases of the letters.
fn plan(names: &Names, word: &str) -> Step<String> {
    names.find("plans", word).map_err(|found| {
        let mut why = if found.is_empty() {
            format!("there is no plan {word:?}.")
        } else {
            format!("more than one plan is named {word:?}: use its ID.")
        };
        let shown = if found.is_empty() { names.list("plans") } else { found };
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
    let Some(typed) = asked.choice(&COPY) else {
        return Ok((plan.clone(), plan));
    };
    let copies = names.copies(&plan);
    let on: Vec<&(String, String, String)> = copies
        .iter()
        .filter(|(repo, storage, name)| typed == repo || typed == storage || name.eq_ignore_ascii_case(typed))
        .collect();
    if let [(repo, ..)] = on.as_slice() {
        return Ok((plan, repo.clone()));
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
