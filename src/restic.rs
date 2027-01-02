//! Run restic: the only place a restic command line and its environment are built.
//!
//! Every run gets an environment made from scratch (base_env, then the secrets of the
//! repository's storage, names of config::REST_ENV only), never the core's. The repository and its
//! password go in RESTIC_REPOSITORY and RESTIC_PASSWORD, never on the command line (other
//! users of the host see command lines in /proc; only root reads a root process's
//! environment). Values from the user only ever come after "--" or as "--flag=value" in one
//! argument, so none is read as an option. No shell is involved.
//!
//! restic speaks JSON with --json: backup and restore send status lines (progress), error
//! lines (an unreadable file) and a summary line, handed to the caller one by one. Everything
//! restic writes is passed through Redactor first, so a password or a key in an error message
//! never reaches the log, the history or the page.
//!
//! Exit codes of restic (0.17 and later): 0 done, 1 failed, 3 a backup that could not read
//! every file (the snapshot exists, incomplete), 10 no repository at that address, 11 the
//! lock could not be taken, 12 wrong password, 130 interrupted.
//!
//! A run that is killed (a power cut) leaves its lock in the repository, and restic does not
//! take it away by itself: every later run would end with 11. So a run that ends with 11 has
//! the locks looked at, and goes once more without them when they were left (Restic::after).

use std::collections::{BTreeMap, VecDeque};
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use nix::sys::signal::Signal;
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, Chain};
use tokio::process::{ChildStderr, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::checked::{self, Checked};
use crate::config::REST_ENV;
use crate::consts::{SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC};
use crate::counts::{self, Counts, Told};
use crate::paths::free_space;
use crate::procs::{Line, Lines, Running, new_session, new_session_at};
use crate::rclone;
use crate::steps;
use crate::storage::read_small;

/// Done.
pub const EXIT_OK: i32 = 0;
/// A backup that could not read every file: the snapshot exists, incomplete.
pub const EXIT_INCOMPLETE: i32 = 3;
/// No repository at that address.
pub const EXIT_NO_REPO: i32 = 10;
/// The lock could not be taken.
pub const EXIT_LOCKED: i32 = 11;
/// Wrong password.
pub const EXIT_WRONG_PASSWORD: i32 = 12;
/// How many connections restic opens to a folder of this machine, when it is told nothing else.
const CONNECTIONS: u64 = 2;
/// How many to any other storage.
const CONNECTIONS_FAR: u64 = 5;
/// How large it makes a pack, in MiB, when it is told nothing else.
const PACK_SIZE: u64 = 16;
/// How long restic waits for a lock held by another run before it gives up.
const RETRY_LOCK: &str = "5m";
/// The same when somebody waits for the answer (Target::asked): well under the gateway's limit,
/// which would answer that it took too long and not that the repository is locked.
const RETRY_LOCK_ASKED: &str = "10s";
/// A lock older than this belongs to a run that is no more: restic's own measure (a run writes
/// its lock anew every 5 minutes, and stops by itself when it cannot).
const STALE_LOCK: jiff::SignedDuration = jiff::SignedDuration::from_mins(30);
/// Waited besides RETRY_LOCK before the locks are looked at again: a live run writes its lock anew
/// every 5 minutes too, and on a slow storage the new one takes a moment to be there.
const LOCK_MARGIN: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// With more locks than this in a repository none is looked at: each takes a run of restic.
const STALE_LOCKS: usize = 50;
/// The command that writes a file of a snapshot on stdout, with what keeps stdout to the file:
/// without --quiet, a restic that finds the repository locked writes there that it waits, and
/// the line would be the first of the file.
pub const DUMP: [&str; 2] = ["dump", "--quiet"];
/// What it says of a path that the snapshot does not hold.
pub const NOT_IN_SNAPSHOT: &str = "not found in snapshot";
/// The lines of stderr kept for the error message and the history.
const STDERR_LINES: usize = 40;
/// The end of what restic says that is kept while its output is taken as it comes, in bytes.
const SAID_KEPT: usize = 64 * 1024;
/// How much of that output is read first, in bytes.
const FIRST: usize = 64 * 1024;
/// With less than this free where restic's cache is, a run goes without it: as much as the largest file
/// that goes there (a plan's pack_size), so that one that did not fit does not stop the next run too.
const CACHE_ROOM: u64 = 128 * 1024 * 1024;
/// The version of a cache is a number: a file longer than this is not one.
const CACHE_VERSION_LIMIT: u64 = 64;
/// One line of restic is at most this long (ls of a file with a very long name).
pub const LINE_LIMIT: usize = 1024 * 1024;
/// The answers read whole (snapshots, stats, cat config) are at most this large.
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
/// The code of an answer that is larger than that.
pub const TOO_LARGE: &str = "restic_output_too_large";
/// What a secret becomes in any text.
const REDACTED: &str = "***";
/// The commands that only read a repository. Where no lock can be written, on a disk that is full or read-only or with
/// a login that may only read, they go without one: it is there that a restore is needed most. QuickRest removes nothing
/// while they read (turns.rs). Another machine that prunes meanwhile can make one fail, and damages nothing. Not check:
/// it would take what a prune of another machine removes for lost.
const READERS: [&str; 7] = ["snapshots", "ls", "dump", "find", "stats", "restore", "diff"];
/// What has a command go without a lock. For copy it is that of the repository it reads: it writes the other always.
const NO_LOCK: &str = "--no-lock";
/// For how long a repository in which no lock could be written is read without one, before one is tried again; and for
/// how long one in which it could is taken to be so.
const LOCK_KNOWN: (Duration, Duration) = (Duration::from_secs(120), Duration::from_secs(600));
/// After how many tries that failed no lock can be written, whatever the reason that is given: an SFTP server says
/// "Failure" of a disk that is read-only, and nothing else.
const LOCK_TRIES: u32 = 3;
/// For how long after its start a run is watched for that. restic writes its lock anew every five minutes: that one of
/// those fails is no reason to read everything again from the start, or to give up a disk that may come back.
const LOCK_WATCHED: Duration = Duration::from_secs(240);
/// The code of a run stopped because no lock could be written: nobody is told, it is made again without one.
const LOCK_REFUSED: &str = "lock_refused";
/// That of one that has to write, and cannot.
const STORAGE_READ_ONLY: &str = "storage_read_only";
/// The items a dry run could not read that are told of, at most (the engine sends no more).
const SCAN_UNREADABLE: usize = 20;

/// A snapshot ID as restic writes it (short or long), or "latest".
static SNAPSHOT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(?:[0-9a-f]{8,64}|latest)$").expect("a valid pattern"));
/// The name of a lock in a repository, as restic list writes it; and of a repository's cache.
static LOCK_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[0-9a-f]{64}$").expect("a valid pattern"));
/// user:password@ in an address restic prints back (rest:https://user:pass@host/).
static USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"://[^/@\s]+@").expect("a valid pattern"));

/// How long a dump may still run once restic ended.
const FEED_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What is said where there is no room left: by a disk, a quota, a server or a cloud, each in its words.
/// A limit of requests is not one of these: "quota exceeded" alone may be that.
static NO_ROOM: LazyLock<Regex> = LazyLock::new(|| {
    let words = [
        "no space left on device",
        "disk quota exceeded",
        "insufficient[ _-]?(storage|space)",
        "not enough (free |disk )?(space|storage)",
        "(storage|space)[ _-]?(quota|cap|limit)( has been|_)? ?exceeded",
        "quota ?limit ?reached",
        "over quota",
        "(disk|drive|storage|volume) (is|was) full",
        "storage_?full",
        "minimum free drive threshold",
    ];
    Regex::new(&format!("(?i){}", words.join("|"))).expect("a valid pattern")
});
/// What is said where nothing can be written though there is room: by a disk that is read-only, by a server or a cloud
/// that lets one only read.
static READ_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    let words = [
        "read-only file ?system",
        "permission denied",
        "operation not permitted",
        "access ?denied",
        "forbidden",
        "insufficient ?(file ?)?(permissions?|authentication scopes)",
        "sufficient permissions",
    ];
    Regex::new(&format!("(?i){}", words.join("|"))).expect("a valid pattern")
});
/// A path of this machine among those that restic and rclone name: a pack before it is sent (TMPDIR), what is
/// in restic's cache, rclone's configuration.
static OWN_FILE: LazyLock<Regex> = LazyLock::new(|| {
    let cached = r"/[0-9a-f]{64}/(version|data|index|snapshots)\b";
    Regex::new(&format!(r"restic-temp-pack-|CACHEDIR\.TAG|{cached}|/rclone\.conf")).expect("a valid pattern")
});
/// The second line of a call in the trace that restic adds to an error it did not expect; the first is the
/// name of the function.
static CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\t\S+\.(go|s):\d+$").expect("a valid pattern"));
/// How restic's check ends when it found something wrong: in the data, the index or the snapshots.
const ERRORS_FOUND: &str = "repository contains errors";
/// The page's code of that.
pub const DAMAGED: &str = "repo_damaged";
/// What restic says that has a code of the page: with a check, with "latest" where a plan has no
/// snapshot, with the ID of one that is not there, and in a restore over what became something else since:
/// a folder that is a file or a link now, a file that is a folder with something in it.
const SAID: &[(&str, &str)] = &[
    (ERRORS_FOUND, DAMAGED),
    ("no snapshot found", "no_snapshot"),
    ("no matching ID found", "snapshot_unknown"),
    ("not a directory", "in_the_way"),
    ("directory not empty", "in_the_way"),
];
/// What restic says of a folder that a snapshot does not have, asked to restore from there (`snapshot:folder`).
static NO_FOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bpath [^"\n]+: not found\b"#).expect("a valid pattern"));
/// What it says of a snapshot that is not there when it is asked for by its whole ID, as the page does: on
/// this machine and on a server. By a short one it says that nothing matches (SAID).
static NO_SNAPSHOT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"failed to load snapshot [0-9a-f]+: .*(no such file or directory|does not exist)").expect("a valid pattern")
});
/// What restic says of a snapshot that it could not load, the first letters of its ID and why.
static UNLOADED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"failed to load snapshot ([0-9a-f]{8,}): (.+)").expect("a valid pattern"));
/// Why, when its file is not as it was written, or the disk cannot read it.
static NOT_AS_WRITTEN: LazyLock<Regex> = LazyLock::new(|| {
    let words = "invalid data returned|input/output error|structure needs cleaning|bad message|too short";
    Regex::new(&format!("(?i){words}")).expect("a valid pattern")
});
/// The page's code of a snapshot whose file is not as it was written.
pub const SNAPSHOT_DAMAGED: &str = "snapshot_damaged";
/// What restic says of a file of the index that is in the list of the storage and is not there. It knows them by that list
/// alone: that one was deleted a moment ago, as by a prune, and the storage lists it for a while.
const INDEX_GONE: &str = r"<index/[0-9a-f]+>.*(?:does not exist|no such file or directory)";
/// The same, as a pattern.
static LISTED_GONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(INDEX_GONE).expect("a valid pattern"));
/// What restic says of the other files without which it does nothing at all, when one of them is not as it was written: of
/// the index, of a key, whoever's it is, and the one that is there once.
static DAMAGED_FILE: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"LoadRaw\(<index/[0-9a-f]+>\): invalid data returned", "index_damaged"),
        (INDEX_GONE, "index_gone"),
        (r"LoadRaw\(<key/[0-9a-f]+>\): invalid data returned", "key_damaged"),
        (
            r"config or key [0-9a-f]+ is damaged|config file has zero size",
            "repo_config_damaged",
        ),
    ]
    .map(|(words, code)| (Regex::new(words).expect("a valid pattern"), code))
    .into()
});
/// For how many seconds it is waited each time for the lists of a storage to be right: five minutes in all.
pub const LIST_WAITS: [u32; 7] = [5, 10, 15, 30, 60, 90, 90];
/// A second of them.
pub const LIST_SECOND: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 1000 });
/// The snapshots that are named to restic at once, when it cannot list them all.
const NAMED_AT_ONCE: usize = 500;
/// The snapshots that it cannot load, at most, for the others to be asked for.
const UNLOADED_MOST: usize = 20;
/// Where restic sends who has a damaged repository: to its own list of bugs. A disk or a server is what
/// damages one, and what to do is in the documentation.
static ASK_RESTIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r" ?Please open an issue at https://github\.com/restic/\S+ for further troubleshooting!")
        .expect("a valid pattern")
});

// ---------------------------
//   code_of
// ---------------------------
/// The page's code for a run of restic that failed: by its exit code, else by what it said (SAID, that
/// there was no room left, or that a service lets it in no more, or refuses the login); default for
/// anything else.
pub fn code_of(exit_code: i32, said: &str, default: &str) -> String {
    match exit_code {
        EXIT_NO_REPO => "repo_missing",
        EXIT_LOCKED => "repo_locked",
        EXIT_WRONG_PASSWORD => "repo_wrong_password",
        _ => {
            let known = || SAID.iter().find(|(words, _)| said.contains(words)).map(|(_, code)| *code);
            let known = || known().or_else(|| unloaded(said)?.damaged.then_some(SNAPSHOT_DAMAGED));
            let file = || {
                DAMAGED_FILE
                    .iter()
                    .find(|(words, _)| words.is_match(said))
                    .map(|(_, code)| *code)
            };
            let known = || known().or_else(file);
            let gone = || NO_SNAPSHOT.is_match(said).then_some("snapshot_unknown");
            let lacks = || NO_FOLDER.is_match(said).then_some("restore_nothing");
            let codes = no_room(said).or_else(known).or_else(gone).or_else(lacks);
            let codes = codes.or_else(|| crate::rclone::access_code(said));
            let refused = || crate::rclone::login_refused(crate::text::telling(said)).then_some("storage_auth");
            let codes = codes.or_else(refused);
            codes.unwrap_or(default)
        }
    }
    .to_string()
}

// ---------------------------
//   Unloaded
// ---------------------------
/// A snapshot that restic could not load. It lists none of the others then, compares no backup with them, and removes none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unloaded {
    /// The first letters of its ID.
    pub id: String,
    /// Whether its file is damaged; or else it was deleted, and the storage has it in its lists for a while.
    pub damaged: bool,
}

// ---------------------------
//   unloaded
// ---------------------------
/// The snapshot that could not be loaded, when that is what was said. None also for one that the storage did not give, as a
/// server that does not answer: the others are not given either.
pub fn unloaded(said: &str) -> Option<Unloaded> {
    let one = UNLOADED.captures(said)?;
    let damaged = NOT_AS_WRITTEN.is_match(&one[2]);
    (damaged || NO_SNAPSHOT.is_match(said)).then(|| Unloaded {
        id: one[1].to_string(),
        damaged,
    })
}

// ---------------------------
//   is_behind
// ---------------------------
/// Whether the list of the storage stopped a run, with a file that is not there any more: of the index, or a snapshot, when
/// the run was to look at all of them. One that is asked for by its name is not there; and what only reads the list, or
/// compares a backup, names the others then (Restic::snapshots).
fn is_behind(args: &[String], said: &[String]) -> bool {
    let all = ["forget", "copy"].contains(&command_of(args));
    let named = |one: &Unloaded| args.iter().any(|arg| arg.starts_with(&one.id));
    let gone = |line: &String| unloaded(line).is_some_and(|one| !one.damaged && !named(&one));
    said.iter().any(|line| LISTED_GONE.is_match(line) || all && gone(line))
}

// ---------------------------
//   Snapshots
// ---------------------------
/// The snapshots of a repository, as restic lists them.
#[derive(Debug, Default)]
pub struct Snapshots {
    /// Those that it could load.
    pub all: Vec<Value>,
    /// The first letters of the IDs of those whose file is damaged.
    pub damaged: Vec<String>,
    /// Whether it lists one that was deleted, and is not there any more.
    pub gone: bool,
}

// ---------------------------
//   no_room
// ---------------------------
/// The page's code when what was said is that there is no room left: on the disk of this machine where
/// the working files are, else in the storage.
fn no_room(said: &str) -> Option<&'static str> {
    let line = said.lines().find(|line| NO_ROOM.is_match(line))?;
    let own = OWN_FILE.is_match(line);
    Some(if own { "machine_full" } else { "storage_full" })
}

// ---------------------------
//   without_calls
// ---------------------------
/// What restic said, without the trace of its calls: it says nothing to who reads, and the last lines
/// of an error would be of it alone.
fn without_calls(said: &str) -> String {
    let mut words: Vec<&str> = Vec::new();
    for line in said.lines() {
        if CALL.is_match(line) {
            words.pop();
        } else {
            words.push(line);
        }
    }
    words.join("\n")
}

// ---------------------------
//   is_full
// ---------------------------
/// Whether what was said is that there is no room left where the files go.
pub fn is_full(said: &str) -> bool {
    NO_ROOM.is_match(said)
}

// ---------------------------
//   only_reads
// ---------------------------
/// Whether a command only reads the repository (READERS).
fn only_reads(args: &[String]) -> bool {
    READERS.contains(&command_of(args))
}

// ---------------------------
//   command_of
// ---------------------------
/// The command among the words given to restic, whose options are all written --name=value.
fn command_of(args: &[String]) -> &str {
    args.iter().find(|arg| !arg.starts_with('-')).map_or("", String::as_str)
}

// ---------------------------
//   without_lock
// ---------------------------
/// The words of a command that is to go without a lock.
fn without_lock(args: &[String]) -> Vec<String> {
    let mut args = args.to_vec();
    let command = args.iter().position(|arg| !arg.starts_with('-')).unwrap_or(0);
    args.insert((command + 1).min(args.len()), NO_LOCK.into());
    args
}

// ---------------------------
//   Refusal
// ---------------------------
/// What restic has said so far of a lock that it cannot write.
#[derive(Debug)]
struct Refusal {
    /// Whether the command only reads, and can go without.
    reads: bool,
    /// How many times it tried in vain.
    tries: u32,
    /// Whether it was said that nothing can be written: by rclone on a line of its own, before restic says the rest.
    why: bool,
    /// When the run began.
    began: std::time::Instant,
}

// ---------------------------
//   Refusal impl
// ---------------------------
impl Refusal {
    /// What to watch for in a run that begins now: nothing when it writes no lock.
    fn of(args: &[String]) -> Option<Self> {
        let locks = command_of(args) == "copy" || !args.iter().any(|arg| arg == NO_LOCK);
        locks.then(|| Self {
            reads: only_reads(args),
            tries: 0,
            why: false,
            began: std::time::Instant::now(),
        })
    }

    /// Hear a line of restic: the code with which the run is to be stopped, once it is known that no lock can be
    /// written. One that writes is stopped on a disk that is read-only, and nowhere else: what a server says may be
    /// otherwise a moment later, and where a disk is full restic gives up by itself.
    fn hears(&mut self, line: &str) -> Option<&'static str> {
        if self.began.elapsed() > LOCK_WATCHED {
            return None;
        }
        let tried = line.contains("Save(<lock/");
        if !self.reads {
            return (tried && line.contains("read-only file system")).then_some(STORAGE_READ_ONLY);
        }
        self.tries += u32::from(tried);
        self.why |= NO_ROOM.is_match(line) || READ_ONLY.is_match(line);
        // One that is held by another run is waited for: that is no refusal.
        let gave_up = line.contains("unable to create lock") && !line.contains("already locked");
        (gave_up || self.tries >= LOCK_TRIES || (self.tries > 0 && self.why)).then_some(LOCK_REFUSED)
    }
}

// ---------------------------
//   Reading
// ---------------------------
/// A restic whose output is taken as it comes (Restic::read).
pub struct Reading {
    /// restic; it is stopped when this is dropped.
    pub running: Running,
    /// What it writes, from the beginning.
    pub stdout: Chain<Cursor<Vec<u8>>, ChildStdout>,
    /// The end of what it says, once it is all said: it never waits for who reads it.
    pub said: JoinHandle<Vec<u8>>,
    /// Takes the passwords out of that.
    pub redact: Redactor,
}

// ---------------------------
//   Said
// ---------------------------
/// The end of what restic says while its output is taken as it comes: why it failed is there.
#[derive(Default)]
struct Said(Vec<u8>);

// ---------------------------
//   Said impl
// ---------------------------
impl Said {
    /// One line more.
    fn line(&mut self, text: &str) {
        self.0.extend_from_slice(text.as_bytes());
        self.0.push(b'\n');
        // From the front, and only now and then.
        if self.0.len() > 2 * SAID_KEPT {
            self.0.drain(..self.0.len() - SAID_KEPT);
        }
    }

    /// All the lines that there are still, to the last one.
    async fn heard_out(mut self, mut lines: Lines<ChildStderr>) -> Vec<u8> {
        while let Ok(Some(line)) = lines.next().await {
            if let Line::Text(text) = line {
                self.line(&text);
            }
        }
        self.0
    }
}

// ---------------------------
//   ResticError
// ---------------------------
/// restic failed; code is error.<code> of the page, text the (redacted) last lines restic wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResticError {
    /// The last lines of restic, redacted.
    pub text: String,
    /// Its exit code, when it ran.
    pub exit_code: Option<i32>,
    /// The page's code.
    pub code: String,
}

// ---------------------------
//   ResticError impl
// ---------------------------
impl ResticError {
    /// An error of a run that exited with exit_code.
    pub fn exited(text: &str, exit_code: i32, default: &str) -> Self {
        Self {
            text: without_calls(text.trim()),
            exit_code: Some(exit_code),
            code: code_of(exit_code, text, default),
        }
    }

    /// An error without an exit code.
    pub fn new(text: &str, code: &str) -> Self {
        Self {
            text: text.to_string(),
            exit_code: None,
            code: code.to_string(),
        }
    }

    /// The run was cancelled.
    pub fn cancelled() -> Self {
        Self::new("cancelled", "cancelled")
    }

    /// Whether the run was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.code == "cancelled"
    }
}

// ---------------------------
//   ResticError Display
// ---------------------------
impl std::fmt::Display for ResticError {
    /// The text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

// ---------------------------
//   Redactor
// ---------------------------
/// Hide the secrets of a run in any text: each value given, the login of the proxy, and the user and
/// password of an address.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// The values, longest first, so one that holds another is hidden whole.
    secrets: Vec<String>,
}

// ---------------------------
//   Redactor impl
// ---------------------------
impl Redactor {
    /// Hide these values; those under 4 characters stay (a region "eu" is no secret, and would blank every line).
    pub fn new<I: IntoIterator<Item = S>, S: AsRef<str>>(secrets: I) -> Self {
        let mut list: Vec<String> = secrets
            .into_iter()
            .map(|s| s.as_ref().to_string())
            .chain(crate::proxy::now().secrets())
            .filter(|s| s.chars().count() >= 4)
            .collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.len()));
        list.dedup();
        Self { secrets: list }
    }

    /// The text with the secrets replaced.
    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for secret in &self.secrets {
            out = out.replace(secret.as_str(), REDACTED);
        }
        USERINFO.replace_all(&out, format!("://{REDACTED}@").as_str()).into_owned()
    }
}

// ---------------------------
//   Target
// ---------------------------
/// How to reach one repository: its address, password, backend variables and the options of its backend.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
// Each says one thing of a run, whatever the others say.
#[allow(clippy::struct_excessive_bools)]
pub struct Target {
    /// RESTIC_REPOSITORY.
    pub url: String,
    /// RESTIC_PASSWORD.
    pub password: String,
    /// The backend variables that hold its secrets: a log hides their values.
    pub env: BTreeMap<String, String>,
    /// Those that hold none.
    pub plain: BTreeMap<String, String>,
    /// Extra "-o" options (sftp's ssh arguments), made by config::backend_options.
    pub options: Vec<String>,
    /// KiB/s, 0 for none.
    pub limit_upload: i64,
    /// KiB/s, 0 for none.
    pub limit_download: i64,
    /// The pack size in MiB, 0 for restic's own.
    pub pack_size: i64,
    /// The timetable rclone follows for its speed (RCLONE_BWLIMIT), "" for none: not a secret.
    pub bwlimit: String,
    /// The file of the certificates its storage trusts besides the system's, "" for none.
    pub ca_cert: String,
    /// restic starts at low priority (procs::LOW_NICE): the backups of a plan that asks for it.
    pub low_priority: bool,
    /// Somebody waits for the answer, a request of the page: a lock is waited for
    /// RETRY_LOCK_ASKED only, and one left by a run that is no more is told, not removed.
    pub asked: bool,
    /// What only reads goes without a lock: a check of QuickRest's own has locked the repository, and nobody can
    /// remove anything from it meanwhile (engine/turns.rs).
    pub unlocked: bool,
    /// What is deleted there is hidden instead (config::Storage::hides).
    pub hides: bool,
}

// ---------------------------
//   Target impl
// ---------------------------
impl Target {
    /// The file of its certificates when restic reads it itself (a REST server), else None.
    fn restic_cert(&self) -> Option<&str> {
        (!self.ca_cert.is_empty() && self.url.starts_with("rest:")).then_some(self.ca_cert.as_str())
    }

    /// The file of its certificates when rclone reads it (an rclone storage), else None.
    fn rclone_cert(&self) -> Option<&str> {
        (!self.ca_cert.is_empty() && self.url.starts_with("rclone:")).then_some(self.ca_cert.as_str())
    }

    /// How many bytes restic has under way there at once, a pack for each of its connections: so much it reads ahead of what
    /// a backup sends, and a restore fetches together.
    pub fn under_way(&self) -> u64 {
        let given = self.options.iter().find_map(|option| option.split_once(".connections="));
        let given = given.and_then(|(_, connections)| connections.parse::<u64>().ok());
        let far = ["rclone:", "rest:"].iter().any(|kind| self.url.starts_with(kind));
        let pack = u64::try_from(self.pack_size).ok().filter(|size| *size > 0);
        given.unwrap_or(if far { CONNECTIONS_FAR } else { CONNECTIONS }) * (pack.unwrap_or(PACK_SIZE) << 20)
    }

    /// The values a log must never show. Not the name of the user of a REST server: more often than not it is
    /// an everyday word ("backup"), that the paths of the files hold too, and nobody would read there what
    /// went wrong with which. Where it stands in an address it is hidden with its password (USERINFO).
    pub fn secrets(&self) -> Vec<String> {
        let kept = self.env.iter().filter(|(name, _)| *name != REST_ENV[0]);
        std::iter::once(self.password.clone())
            .chain(kept.map(|(_, value)| value.clone()))
            .collect()
    }
}

// ---------------------------
//   rclone_tells
// ---------------------------
/// Whether rclone is asked to say how much it carries during a command (rclone::SAYS_HOW_FAST): one that is told how fast it
/// goes, through one rclone. Of two at once, one for each side of a copy, nobody could tell which one says it.
fn rclone_tells(command: &str, target: &Target, source: Option<&Target>) -> bool {
    let sides = std::iter::once(target).chain(source);
    rclone::CARRYING.contains(&command) && sides.filter(|side| side.url.starts_with("rclone:")).count() == 1
}

// ---------------------------
//   After
// ---------------------------
/// What a run was made again for so far (Restic::after).
#[derive(Default)]
struct Tries {
    /// The locks that there were at the look before.
    locks: Vec<String>,
    /// How many times a file was listed that is not there.
    gone: usize,
}

/// What comes after a run that something stopped which may be over soon (Restic::after).
enum After {
    /// Nothing: how it ended stands.
    Stop,
    /// The run once more, then another look at the locks.
    Again,
    /// The locks are gone: the run for the last time.
    Last,
}

// ---------------------------
//   Outcome
// ---------------------------
/// The end of a run: its exit code, stdout when kept, and the last lines of stderr, redacted.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// restic's exit code (-1 when killed by a signal).
    pub exit_code: i32,
    /// stdout, when kept.
    pub stdout: Vec<u8>,
    /// The last STDERR_LINES lines of stderr.
    pub stderr: Vec<String>,
    /// What a dump gave it on its stdin.
    pub given: crate::dbdump::Given,
    /// What the storage did not give it, redacted, when nothing else was wrong (checked.rs).
    pub not_given: Option<String>,
}

// ---------------------------
//   Outcome impl
// ---------------------------
impl Outcome {
    /// The page's code for a run that failed (code_of). A check that the storage did not let look at all there is found
    /// nothing wrong with the repository, whatever restic says at its end.
    pub fn code(&self, default: &str) -> String {
        let code = code_of(self.exit_code, &self.stderr.join("\n"), default);
        if code == DAMAGED && self.not_given.is_some() {
            return checked::INCOMPLETE.into();
        }
        code
    }

    /// The last lines of stderr, for an error message: of such a check what the storage did not give, for they say how to
    /// repair what is whole.
    pub fn error_text(&self) -> String {
        let incomplete = self.not_given.as_ref().filter(|_| self.code("") == checked::INCOMPLETE);
        if let Some(refused) = incomplete {
            return refused.clone();
        }
        let start = self.stderr.len().saturating_sub(10);
        let lines: Vec<String> = self.stderr[start..].iter().map(|l| plain_error(l)).collect();
        let text = lines.join("\n");
        if text.is_empty() {
            format!("restic exited with code {}", self.exit_code)
        } else {
            text
        }
    }
}

// ---------------------------
//   plain_error
// ---------------------------
/// A line of restic's errors as a person reads it. Asked for JSON, restic writes them as objects:
/// one for each file it cannot read or write ({"message_type": "error", "error": {"message"}, ...}),
/// and the last one ({"message_type": "exit_error", "code", "message"}). Their message alone is
/// kept. Any other line is kept as it is.
fn plain_error(line: &str) -> String {
    let told = line
        .starts_with('{')
        .then(|| serde_json::from_str::<Value>(line).ok())
        .flatten();
    let message = |data: &Value| {
        let message = match data.get("message_type").and_then(Value::as_str) {
            Some("exit_error") => data.get("message"),
            Some("error") => data.pointer("/error/message"),
            _ => None,
        };
        message.and_then(Value::as_str).map(str::to_string)
    };
    let words = told.as_ref().and_then(message);
    words.map_or_else(|| line.to_string(), |words| without_calls(&words))
}

/// The attributes that the system gives to each file by itself: on a share of NFS the list of who may do what, on a machine with
/// SELinux the label. restic would take away one that the backup has not, and cannot.
const GIVEN_THERE: [&str; 2] = [" system.nfs4_acl", " security.selinux"];
/// What restic could not do of a file that it restored without its owner, its permissions, its attributes or its times, in words.
pub const BARE: &str = "restore all that goes with";
/// How the message of a file that is not there ends.
const NO_SUCH_FILE: &str = ": no such file or directory";
/// Why a disk or a share does not take one of these: it has nothing of the kind (the first three, which are also those of a link),
/// or not for who writes, or not as large.
const NOT_KEPT: [&str; 9] = [
    "operation not permitted",
    "operation not supported",
    "function not implemented",
    "permission denied",
    "invalid argument",
    "value too large for defined data type",
    "no space left on device",
    "numerical result out of range",
    "argument list too long",
];

// ---------------------------
//   FileError
// ---------------------------
/// What restic says of a file, or of a folder, that it could not read or write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    /// Its path.
    pub item: String,
    /// Why, without the path once more.
    pub why: String,
}

// ---------------------------
//   FileError impl
// ---------------------------
impl FileError {
    /// The one that an object of restic's tells of. None for any other object, and for what the look
    /// that counts the files in advance found ("scan"): what cannot be read then is told again.
    pub fn of(data: &Value) -> Option<Self> {
        let text = |place: &str| data.pointer(place).and_then(Value::as_str).unwrap_or_default();
        if text("/message_type") != "error" || text("/during") == "scan" {
            return None;
        }
        let (item, message) = (text("/item"), text("/error/message"));
        // A restore that may not make a file tries to give it other permissions, and says that there is no such file.
        let refused = message
            .strip_prefix("chmod ")
            .and_then(|rest| rest.strip_suffix(NO_SUCH_FILE));
        let refused = refused.map(|path| format!("open {path}: permission denied"));
        let message = refused.as_deref().unwrap_or(message);
        // "open /srv/a: permission denied", of /srv/a. A restore tells of a file by its path in the
        // backup, and says where it was to go: that stays.
        let after = message.rsplit_once(&format!(" {item}: ")).filter(|_| !item.is_empty());
        Some(Self {
            item: item.to_string(),
            why: after.map_or(message, |(_, why)| why).to_string(),
        })
    }

    /// Whether who reads may not; a disk that fails, or a share that dropped, says something else.
    pub fn denied(&self) -> bool {
        ["permission denied", "operation not permitted"].contains(&self.why.as_str())
    }

    /// What could not be done of a file that is restored, when all that it holds is there: to give it back all that goes
    /// with it (BARE), or to make a link or a device. A disk with FAT, and many shares, have nothing of the kind, or not for
    /// who writes there. None when it is the file itself that is not there, or not whole, or that nobody can tell: a mode that
    /// it does not take is what restic says of a file that it could not open to write, too.
    pub fn lacking(data: &Value) -> Option<&'static str> {
        let message = data.pointer("/error/message").and_then(Value::as_str).unwrap_or_default();
        let why = message.rsplit(": ").next().unwrap_or_default();
        let is = |starts: &[&str], reasons: &[&str]| {
            starts.iter().any(|start| message.starts_with(start)) && reasons.contains(&why)
        };
        if is(&["lchown ", "xattr.", "failed to restore timestamp of "], &NOT_KEPT) {
            Some(BARE)
        } else {
            is(&["symlink ", "mknod "], &NOT_KEPT[..3]).then_some("restore")
        }
    }

    /// Whether it is no error of a file that is restored: it has all that the backup has, and an attribute more, which the
    /// system gives to each file where it is now (GIVEN_THERE).
    pub fn has_more(data: &Value) -> bool {
        let message = data.pointer("/error/message").and_then(Value::as_str).unwrap_or_default();
        let taken_away = message.strip_prefix("xattr.LRemove ").and_then(|rest| rest.rsplit_once(": "));
        taken_away.is_some_and(|(of, _)| GIVEN_THERE.iter().any(|name| of.ends_with(name)))
    }

    /// Whether it is of what goes with a file or a folder that is restored, its owner, its permissions, its attributes or its
    /// times, whatever the reason.
    pub fn of_what_goes_with(data: &Value) -> bool {
        let message = data.pointer("/error/message").and_then(Value::as_str).unwrap_or_default();
        let starts = ["lchown ", "chmod ", "xattr.", "failed to restore timestamp of "];
        starts.iter().any(|start| message.starts_with(start))
    }

    /// Whether it is of the owner of a restored file, and there is no such file to give it to.
    pub fn of_no_file(data: &Value) -> bool {
        let message = data.pointer("/error/message").and_then(Value::as_str).unwrap_or_default();
        message.starts_with("lchown ") && message.ends_with(NO_SUCH_FILE)
    }

    /// Whether it is no error of the file: it was read, and stored once more, since the repository had
    /// lost parts of it.
    pub fn stored_again(&self) -> bool {
        self.why
            .ends_with("not found in the repository index; storing the file again")
    }
}

/// Called with each line restic writes that is not a JSON object (redacted).
pub type OnText<'a> = &'a mut (dyn FnMut(&str) + Send);
/// Called with each JSON object restic writes on stdout, and with those of the files it cannot read
/// or write (FileError), which it writes on stderr.
pub type OnJson<'a> = &'a mut (dyn FnMut(&Value) + Send);

// ---------------------------
//   with_bundle
// ---------------------------
/// The files of certificates given, each once, and the system's bundle after them; none when
/// none is given (restic and rclone then use the system's own).
fn with_bundle<'a>(files: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for file in files {
        if !list.iter().any(|f| f == file) {
            list.push(file.to_string());
        }
    }
    if !list.is_empty()
        && let Some(bundle) = crate::certs::system_bundle()
    {
        list.push(bundle);
    }
    list
}

// ---------------------------
//   Counted
// ---------------------------
/// What a dry run counted in one folder of a plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counted {
    /// The folder.
    pub path: String,
    /// The files a backup would take.
    pub files: u64,
    /// The folders, itself included.
    pub dirs: u64,
    /// What is neither (links, devices, sockets).
    pub others: u64,
    /// The size of the files.
    pub bytes: u64,
    /// The folder of the plan that this one is in, and that holds its files already, if any.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub inside: String,
    /// What of them the groups of patterns match, where the scan was given some.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub apart: Vec<Apart>,
}

// ---------------------------
//   Apart
// ---------------------------
/// The files of a folder that every one of some groups of patterns matches, and no other: whoever
/// leaves some of the groups out takes away each of these that names one of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Apart {
    /// The names of the groups.
    pub names: Vec<String>,
    /// How many files.
    pub files: u64,
    /// Their size.
    pub bytes: u64,
}

// ---------------------------
//   Unreadable
// ---------------------------
/// An item a dry run could not read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Unreadable {
    /// Its path.
    pub item: String,
    /// Why, as the system said it.
    pub error: String,
}

// ---------------------------
//   Scan
// ---------------------------
/// What a dry run found: each folder's counts, what could not be read, whether it was cut.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Scan {
    /// Each folder counted, in the order given (the last one as far as it got, when cut).
    pub folders: Vec<Counted>,
    /// How many items could not be read.
    pub errors: u64,
    /// The first of them.
    pub unreadable: Vec<Unreadable>,
    /// With --one-file-system, the folders of which nothing is taken, since what is there is on another disk.
    pub other_disks: Vec<String>,
    /// Whether the time ran out before the end.
    pub truncated: bool,
}

// ---------------------------
//   Restic
// ---------------------------
/// Build and run restic commands for the core.
pub struct Restic {
    /// The program.
    pub binary: String,
    /// The arguments before every command ("restic" for the engine).
    prefix: Vec<String>,
    /// The rclone.program option of rclone repositories (the engine itself), or empty.
    rclone_program: String,
    /// PATH, HOME, RESTIC_CACHE_DIR, RCLONE_CONFIG, TZ, LANG, TMPDIR: the start of every run's environment.
    pub base_env: BTreeMap<String, String>,
    /// With fewer bytes free than this where restic's cache is, a run goes without it.
    cache_room: u64,
    /// Where each command line goes (redacted).
    log: Arc<dyn Fn(&str) + Send + Sync>,
    /// Whether a lock could be written in each repository, by its address, and when that was seen.
    locks: std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, bool)>>,
}

// ---------------------------
//   Restic impl
// ---------------------------
impl Restic {
    /// Run binary with base_env; each command line is logged with log.
    pub fn new(binary: &str, base_env: BTreeMap<String, String>, log: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        Self {
            binary: binary.to_string(),
            prefix: Vec::new(),
            rclone_program: String::new(),
            base_env,
            cache_room: CACHE_ROOM,
            log,
            locks: std::sync::Mutex::default(),
        }
    }

    /// Whether a lock can be written in a repository, from what was seen in the last minutes.
    fn lock_known(&self, url: &str) -> Option<bool> {
        let locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (when, could) = *locks.get(url)?;
        let (without, with) = LOCK_KNOWN;
        (when.elapsed() < if could { with } else { without }).then_some(could)
    }

    /// Remember what a run that was to write a lock in a repository tells of it: that it could, or could not. After one
    /// that failed for something else nobody knows.
    fn lock_seen(&self, url: &str, ran: &Result<Outcome, ResticError>) {
        self.lock_is(
            url,
            match ran {
                Ok(outcome) if outcome.exit_code == EXIT_OK => Some(true),
                Err(err) if [LOCK_REFUSED, STORAGE_READ_ONLY].contains(&err.code.as_str()) => Some(false),
                Err(err) if err.is_cancelled() => return,
                _ => None,
            },
        );
    }

    /// Remember whether a lock can be written in a repository, or that it is not known any more.
    fn lock_is(&self, url: &str, could: Option<bool>) {
        let mut locks = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match could {
            Some(could) => locks.insert(url.to_string(), (std::time::Instant::now(), could)),
            None => locks.remove(url),
        };
    }

    /// Know whether a lock can be written in a repository, before a copy from it: restic does not say in which of the two
    /// it could not write one. By a short read, when nothing was seen lately; what else is wrong is for the copy to say.
    pub async fn settle_lock(&self, target: &Target, cancel: &CancellationToken) {
        if self.lock_known(&target.url).is_none() {
            let _ = self.json(target, &["snapshots", "--latest=1"], cancel).await;
        }
    }

    /// The words of a command, that have it go without a lock when it was seen that none can be written in the
    /// repository it reads, which is target, or the source of a copy, or when it is to go so (Target::unlocked).
    fn lock_or_not(&self, target: &Target, args: &[String], source: Option<&Target>) -> Vec<String> {
        let read = match (command_of(args), source) {
            ("copy", Some(source)) => source,
            _ if only_reads(args) => target,
            _ => return args.to_vec(),
        };
        let without = read.unlocked || self.lock_known(&read.url) == Some(false);
        if without && !args.iter().any(|arg| arg == NO_LOCK) {
            without_lock(args)
        } else {
            args.to_vec()
        }
    }

    /// Run restic through the engine binary: "<engine> restic ...", and rclone repositories
    /// through "<engine> rclone serve restic", never an rclone found on PATH.
    ///
    /// binary must hold no space nor quote: restic splits rclone.program like a shell would.
    #[must_use]
    pub fn engine(mut self) -> Self {
        self.prefix = vec!["restic".into()];
        self.rclone_program = format!("{} rclone", self.binary);
        self
    }

    /// A command of the program, its prefix arguments added.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command.args(&self.prefix);
        command
    }

    /// The environment of a run on target (and, for copy, from source).
    pub fn environment(&self, target: &Target, source: Option<&Target>) -> BTreeMap<String, String> {
        let mut env = self.base_env.clone();
        env.extend(target.env.clone());
        env.extend(target.plain.clone());
        env.insert("RESTIC_REPOSITORY".into(), target.url.clone());
        env.insert("RESTIC_PASSWORD".into(), target.password.clone());
        // rclone, started by restic, reads its timetable from the environment it inherits.
        if !target.bwlimit.is_empty() {
            env.insert("RCLONE_BWLIMIT".into(), target.bwlimit.clone());
        }
        // rclone trusts only the files it is given: the system's bundle goes with them.
        let rclone_certs = with_bundle(std::iter::once(target).chain(source).filter_map(Target::rclone_cert));
        if !rclone_certs.is_empty() {
            env.insert("RCLONE_CA_CERT".into(), rclone_certs.join(","));
        }
        if let Some(source) = source {
            env.extend(source.env.clone());
            env.extend(source.plain.clone());
            env.insert("RESTIC_FROM_REPOSITORY".into(), source.url.clone());
            env.insert("RESTIC_FROM_PASSWORD".into(), source.password.clone());
        }
        env
    }

    /// The options every command on target (and, for copy, from source) takes.
    pub fn global_args(&self, target: &Target, source: Option<&Target>) -> Vec<String> {
        let retry = if target.asked { RETRY_LOCK_ASKED } else { RETRY_LOCK };
        let mut args = vec![format!("--retry-lock={retry}")];
        args.extend(target.options.iter().map(|o| format!("--option={o}")));
        let rclone = std::iter::once(target).chain(source).any(|t| t.url.starts_with("rclone:"));
        if rclone && !self.rclone_program.is_empty() {
            args.push(format!("--option=rclone.program={}", self.rclone_program));
        }
        // restic starts rclone with these words and --b2-hard-delete, which no option of the storage undoes.
        if std::iter::once(target).chain(source).any(|t| t.hides) {
            args.push("--option=rclone.args=serve restic --stdio".into());
        }
        if target.limit_upload > 0 {
            args.push(format!("--limit-upload={}", target.limit_upload));
        }
        if target.limit_download > 0 {
            args.push(format!("--limit-download={}", target.limit_download));
        }
        if target.pack_size > 0 {
            args.push(format!("--pack-size={}", target.pack_size));
        }
        // restic too trusts only the files given: the system's bundle goes with them.
        let certs = with_bundle(std::iter::once(target).chain(source).filter_map(Target::restic_cert));
        args.extend(certs.iter().map(|file| format!("--cacert={file}")));
        args
    }

    /// What a run is told of restic's cache on this machine, once it was looked at: one that restic cannot
    /// open stops every run on its repository, a restore too, and nothing mends it.
    ///
    /// With little room left the run goes without: what there is, the history and the backups need. A
    /// version that is no number, as a full disk or a power cut leaves it, is removed: restic writes it
    /// again, and the rest of that cache is good. The caches that nothing used for 30 days, such as that of
    /// a plan deleted, are removed by restic, unless somebody waits for the answer (asked).
    fn cache_arg(&self, asked: bool) -> Option<&'static str> {
        let cache = Path::new(self.base_env.get("RESTIC_CACHE_DIR")?);
        if free_space(cache).is_some_and(|free| free < self.cache_room) {
            (self.log)(&format!(
                "WARNING: little room left at {}: this run goes without restic's cache",
                cache.display()
            ));
            return Some("--no-cache");
        }
        let kept = std::fs::read_dir(cache).into_iter().flatten().flatten();
        for folder in kept.filter(|folder| LOCK_ID.is_match(&folder.file_name().to_string_lossy())) {
            let version = folder.path().join("version");
            let number = |text: &[u8]| !text.is_empty() && text.iter().all(u8::is_ascii_digit);
            let broken = matches!(read_small(&version, CACHE_VERSION_LIMIT), Ok(Some(text)) if !number(&text));
            if broken && std::fs::remove_file(&version).is_ok() {
                (self.log)(&format!(
                    "WARNING: {} was left half written, by a full disk or a power cut: removed, for restic to open that cache",
                    version.display()
                ));
            }
        }
        (!asked).then_some("--cleanup-cache")
    }

    /// Start a command that only reads (READERS), whose output is taken as it comes, and wait for the first of it, or for
    /// the end when there is none. Where no lock can be written it is started again without one: only until then can it
    /// be, for what it wrote is gone.
    pub async fn read(&self, target: &Target, args: &[String], cancel: &CancellationToken) -> Result<Reading, ResticError> {
        let mut args = self.lock_or_not(target, args, None);
        'again: loop {
            let mut refusal = Refusal::of(&args);
            let (mut running, redact) = self
                .spawn_with(target, &args, None, false, Path::new("/"), None)
                .map_err(|err| not_started(&err, false))?;
            let mut stdout = running.child().stdout.take().expect("piped");
            let mut lines = Lines::new(running.child().stderr.take().expect("piped"), LINE_LIMIT);
            let (mut first, mut said) = (vec![0; FIRST], Said::default());
            let (mut writes, mut speaks) = (true, true);
            while writes || speaks {
                tokio::select! {
                    () = cancel.cancelled() => {
                        running.stop(Signal::SIGINT).await;
                        return Err(ResticError::cancelled());
                    }
                    read = stdout.read(&mut first), if writes => match read {
                        Ok(count) if count > 0 => {
                            first.truncate(count);
                            if refusal.is_some() {
                                self.lock_is(&target.url, Some(true));
                            }
                            break;
                        }
                        // It wrote nothing: why, it may be about to say.
                        _ => writes = false,
                    },
                    line = lines.next(), if speaks => match line {
                        Ok(Some(Line::Text(text))) => {
                            if refusal.as_mut().is_some_and(|refusal| refusal.hears(&text).is_some()) {
                                running.stop(Signal::SIGINT).await;
                                self.lock_is(&target.url, Some(false));
                                args = without_lock(&args);
                                continue 'again;
                            }
                            said.line(&text);
                        }
                        Ok(Some(Line::TooLong)) => {}
                        Ok(None) | Err(_) => speaks = false,
                    },
                }
            }
            if !writes {
                first.clear();
            }
            return Ok(Reading {
                running,
                stdout: Cursor::new(first).chain(stdout),
                said: tokio::spawn(said.heard_out(lines)),
                redact,
            });
        }
    }

    /// Start restic with args on target: the running child (stopped with SIGINT when dropped) and the redactor of its
    /// output. With a pipe to its stdin when input is true (else stdin is /dev/null), in folder dir, and in a mount
    /// namespace with binds when there are some.
    fn spawn_with(
        &self,
        target: &Target,
        args: &[String],
        source: Option<&Target>,
        input: bool,
        dir: &Path,
        binds: Option<&crate::fssnap::Binds>,
    ) -> std::io::Result<(Running, Redactor)> {
        let mut secrets = target.secrets();
        if let Some(source) = source {
            secrets.extend(source.secrets());
        }
        let redact = Redactor::new(secrets);
        let mut command_line = self.global_args(target, source);
        command_line.extend(self.cache_arg(target.asked).map(String::from));
        command_line.extend(args.iter().cloned());
        let line = redact.apply(&format!("restic {}", command_line.join(" ")));
        (self.log)(&line);
        let mut command = self.command();
        command
            .args(&command_line)
            .env_clear()
            .envs(self.environment(target, source))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(dir);
        if counts::is_asked(command_of(args)) {
            command.env(counts::ASKED.0, counts::ASKED.1);
        }
        if rclone_tells(command_of(args), target, source) {
            command.envs(rclone::SAYS_HOW_FAST);
        }
        let sides = || std::iter::once(target).chain(source);
        if steps::detail().is_some() && sides().any(|side| side.url.starts_with("rclone:")) {
            command.env(rclone::SAYS_ALL.0, rclone::SAYS_ALL.1);
        }
        new_session_at(&mut command, target.low_priority);
        if input {
            command.stdin(std::process::Stdio::piped());
        }
        if let Some(binds) = binds {
            binds.apply(command.as_std_mut());
        }
        let child = command.spawn()?;
        // What this one is to do, and apart what each is told.
        let places: Vec<&str> = sides().map(|side| side.url.as_str()).collect();
        let line = redact.apply(&format!("restic {} [repository: {}]", args.join(" "), places.join(", from ")));
        let usual = redact.apply(&command_line[..command_line.len() - args.len()].join(" "));
        let told = steps::started(SOURCE_RESTIC, &format!("restic {}", command_of(args)), &line, &usual);
        Ok((Running::new(child).told(told), redact))
    }

    /// restic dump of one file of a snapshot, read as it comes: its size and SHA-256. Nothing
    /// is kept; restic checks every piece it reads against the repository's own hashes. With part,
    /// those of so many bytes from its start: restic is stopped there.
    pub async fn dump_hash(
        &self,
        target: &Target,
        args: &[String],
        part: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<(u64, [u8; 32]), ResticError> {
        use sha2::{Digest, Sha256};
        let Reading {
            mut running,
            mut stdout,
            said,
            redact,
        } = self.read(target, args, cancel).await?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = tokio::select! {
                read = stdout.read(&mut buffer) => read,
                () = cancel.cancelled() => {
                    running.stop(Signal::SIGINT).await;
                    said.abort();
                    return Err(ResticError::cancelled());
                }
            };
            match read {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let left = part.map_or(u64::MAX, |part| part - size);
                    let count = count.min(usize::try_from(left).unwrap_or(usize::MAX));
                    hasher.update(&buffer[..count]);
                    size += count as u64;
                }
            }
            if part == Some(size) {
                running.stop(Signal::SIGINT).await;
                said.abort();
                return Ok((size, hasher.finalize().into()));
            }
        }
        let status = tokio::select! {
            status = running.wait() => status.map_err(|err| ResticError::new(&err.to_string(), "restic_failed"))?,
            () = cancel.cancelled() => {
                running.stop(Signal::SIGINT).await;
                return Err(ResticError::cancelled());
            }
        };
        let text = redact.apply(&String::from_utf8_lossy(&said.await.unwrap_or_default()));
        let code = status.code().unwrap_or(-1);
        if code != EXIT_OK {
            // What the storage did not give is no proof that it cannot be restored.
            let given = Checked::of(&text).not_given().is_none();
            let code_of_it = if given { "restore_test_failed" } else { "restic_failed" };
            return Err(ResticError::exited(&text, code, code_of_it));
        }
        Ok((size, hasher.finalize().into()))
    }

    /// Run restic with input on its stdin (backup --stdin), its stdout kept: like run.
    pub async fn run_input(
        &self,
        target: &Target,
        args: &[String],
        input: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let input: Arc<[u8]> = input.into();
        let (mut tries, mut last) = (Tries::default(), false);
        loop {
            let (mut running, redact) = self
                .spawn_with(target, args, None, true, Path::new("/"), None)
                .map_err(|err| not_started(&err, false))?;
            let mut stdin = running.child().stdin.take().expect("piped");
            let input = Arc::clone(&input);
            // A restic that stops reading closes the pipe: the write fails, and its exit code tells why.
            let writer = tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
            });
            let refusal = Refusal::of(args);
            let outcome = self.run_spawned(running, redact, None, None, true, refusal, cancel).await;
            writer.abort();
            let outcome = outcome?;
            if last {
                return Ok(outcome);
            }
            match self.after((args, &outcome), target, None, None, &mut tries, cancel).await? {
                After::Stop => return Ok(outcome),
                After::Again => {}
                After::Last => last = true,
            }
        }
    }

    /// Run restic to its end. Each JSON object goes to on_json, any other line (redacted) to on_text.
    ///
    /// With keep_stdout, stdout is kept whole (at most OUTPUT_LIMIT) instead. A cancel stops
    /// restic (SIGINT: it removes its lock) and gives ResticError::cancelled.
    // The parts of a run of restic: all needed, none worth a struct.
    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        &self,
        target: &Target,
        args: &[String],
        on_json: Option<OnJson<'_>>,
        on_text: Option<OnText<'_>>,
        source: Option<&Target>,
        keep_stdout: bool,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let root = Path::new("/");
        self.run_at(root, target, args, on_json, on_text, source, None, keep_stdout, cancel)
            .await
    }

    /// Run restic in folder dir, like run (stdout not kept, no source): a backup of "." there
    /// keeps what is inside dir at the top of the snapshot.
    pub async fn run_in(
        &self,
        dir: &Path,
        target: &Target,
        args: &[String],
        on_json: Option<OnJson<'_>>,
        on_text: Option<OnText<'_>>,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        self.run_at(dir, target, args, on_json, on_text, None, None, false, cancel)
            .await
    }

    /// Run restic like run (stdout not kept, no source) in a mount namespace of its own where
    /// binds put the snapshots of the filesystems over the folders they were taken of.
    pub async fn run_bound(
        &self,
        target: &Target,
        args: &[String],
        on_json: Option<OnJson<'_>>,
        on_text: Option<OnText<'_>>,
        binds: &crate::fssnap::Binds,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let root = Path::new("/");
        self.run_at(root, target, args, on_json, on_text, None, Some(binds), false, cancel)
            .await
    }

    /// What run, run_in and run_bound do: restic to its end, and once more when all that
    /// stopped it were locks left by runs that are no more.
    // The parts of a run of restic: all needed, none worth a struct.
    #[allow(clippy::too_many_arguments)]
    async fn run_at(
        &self,
        dir: &Path,
        target: &Target,
        args: &[String],
        mut on_json: Option<OnJson<'_>>,
        mut on_text: Option<OnText<'_>>,
        source: Option<&Target>,
        binds: Option<&crate::fssnap::Binds>,
        keep_stdout: bool,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let (mut tries, mut last) = (Tries::default(), false);
        let mut args = self.lock_or_not(target, args, source);
        loop {
            let refusal = Refusal::of(&args);
            let locks = refusal.is_some();
            let (running, redact) = self
                .spawn_with(target, &args, source, false, dir, binds)
                .map_err(|err| not_started(&err, binds.is_some()))?;
            let json = on_json.as_mut().map(|call| &mut **call as OnJson<'_>);
            let text = on_text.as_mut().map(|call| &mut **call as OnText<'_>);
            let ran = self
                .run_spawned(running, redact, json, text, keep_stdout, refusal, cancel)
                .await;
            if locks {
                self.lock_seen(&target.url, &ran);
            }
            let outcome = match ran {
                Err(err) if err.code == LOCK_REFUSED => {
                    if let Some(on_text) = on_text.as_mut() {
                        on_text("No lock can be written there: read without one");
                    }
                    args = without_lock(&args);
                    continue;
                }
                ran => ran?,
            };
            if last {
                return Ok(outcome);
            }
            let text = on_text.as_mut().map(|call| &mut **call as OnText<'_>);
            match self
                .after((&args, &outcome), target, source, text, &mut tries, cancel)
                .await?
            {
                After::Stop => return Ok(outcome),
                After::Again => {}
                After::Last => last = true,
            }
        }
    }

    /// What comes after a run: nothing, unless a file was listed that is not there (is_behind), or it could not take the
    /// lock (11).
    ///
    /// Of the first restic does nothing at all: the run goes again until the list is right, for five minutes at most. A
    /// person who waits for the answer is told at once.
    ///
    /// Of a lock, when every
    /// lock of the repository (and of the source) is old, the run goes again after LOCK_MARGIN,
    /// and waits RETRY_LOCK more; and when the locks are still the same after it, they were left by runs
    /// that are no more: they are removed (restic unlock), and the run goes for the last time.
    /// Not at the first look: the age is told by the clock of the machine that wrote the lock,
    /// and by this one's, and either may be wrong by hours. A live run writes its lock anew,
    /// under another name, in those minutes, whatever its clock says. Each step is said to on_text.
    async fn after(
        &self,
        (args, outcome): (&[String], &Outcome),
        target: &Target,
        source: Option<&Target>,
        on_text: Option<OnText<'_>>,
        tries: &mut Tries,
        cancel: &CancellationToken,
    ) -> Result<After, ResticError> {
        if target.asked {
            return Ok(After::Stop);
        }
        if outcome.exit_code != EXIT_OK && is_behind(args, &outcome.stderr) {
            let Some(wait) = LIST_WAITS.get(tries.gone) else {
                return Ok(After::Stop);
            };
            if tries.gone == 0 {
                let words = "The storage still lists a file that was deleted: trying again, for five minutes at most";
                match on_text {
                    Some(on_text) => on_text(words),
                    None => steps::say(SOURCE_QUICKREST, steps::Level::Step, words),
                }
            }
            tries.gone += 1;
            return tokio::select! {
                () = cancel.cancelled() => Err(ResticError::cancelled()),
                () = tokio::time::sleep(LIST_SECOND * *wait) => Ok(After::Again),
            };
        }
        if outcome.exit_code != EXIT_LOCKED {
            return Ok(After::Stop);
        }
        let mut found = Vec::new();
        for repo in std::iter::once(target).chain(source) {
            match self.old_locks(repo, cancel).await? {
                Some(names) if names.is_empty() => {}
                Some(names) => found.push((repo, names)),
                None => return Ok(After::Stop),
            }
        }
        let names: Vec<String> = found.iter().flat_map(|(_, names)| names.clone()).collect();
        let tell = |text: &str| {
            if let Some(on_text) = on_text {
                on_text(text);
            }
        };
        if names.is_empty() {
            return Ok(After::Stop);
        }
        if tries.locks.is_empty() {
            tries.locks = names;
            tell("The lock is over 30 minutes old: waiting 6 minutes more, to see that no live run renews it");
            return tokio::select! {
                () = cancel.cancelled() => Err(ResticError::cancelled()),
                () = tokio::time::sleep(LOCK_MARGIN) => Ok(After::Again),
            };
        }
        if !names.iter().all(|name| tries.locks.contains(name)) {
            return Ok(After::Stop);
        }
        for (repo, _) in found {
            if self.look(repo, &["unlock"], cancel).await?.exit_code != EXIT_OK {
                return Ok(After::Stop);
            }
        }
        tell("The lock was left by a run that did not end, over 30 minutes ago: removed, trying again");
        Ok(After::Last)
    }

    /// The names of the locks of a repository when all of them are older than STALE_LOCK (none
    /// when it has no lock that counts); None when one is not, or they cannot be read. One lock
    /// that is younger and none is touched: restic would remove it too if its process were not
    /// found here, which says little of a run on another machine of the same name, and it looks
    /// for the process by sending it a SIGHUP, which after a restart may reach another program
    /// that has the same number now.
    async fn old_locks(&self, target: &Target, cancel: &CancellationToken) -> Result<Option<Vec<String>>, ResticError> {
        let listed = self.look(target, &["list", "locks", "--no-lock"], cancel).await?;
        let names = listed
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| std::str::from_utf8(line).ok());
        let names: Vec<String> = names.filter(|name| LOCK_ID.is_match(name)).map(str::to_string).collect();
        if listed.exit_code != EXIT_OK || names.len() > STALE_LOCKS {
            return Ok(None);
        }
        let mut unread = 0;
        for name in &names {
            let read = self.look(target, &["cat", "lock", name, "--no-lock"], cancel).await?;
            match lock_time(&read) {
                Some(time) if jiff::Timestamp::now().duration_since(time) > STALE_LOCK => {}
                Some(_) => return Ok(None),
                // Broken (a file left empty), and restic takes no account of it; or gone, written
                // anew by a live run: then the look after this one finds another name.
                None => unread += 1,
            }
        }
        // None that counts: what is not removed is not looked for again either.
        Ok(Some(if unread == names.len() { Vec::new() } else { names }))
    }

    /// Run a short command about the locks, its stdout kept: never run again, whatever it says.
    async fn look(&self, target: &Target, args: &[&str], cancel: &CancellationToken) -> Result<Outcome, ResticError> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        let (running, redact) = self
            .spawn_with(target, &args, None, false, Path::new("/"), None)
            .map_err(|err| not_started(&err, false))?;
        self.run_spawned(running, redact, None, None, true, None, cancel).await
    }

    /// Run restic like run (stdout not kept, no source) with what dump writes on its stdin
    /// (backup --stdin). stdin is closed only after a dump that ended well; when the dump
    /// fails restic is stopped first, so it saves nothing, and the dump's error is given.
    pub async fn run_fed(
        &self,
        target: &Target,
        args: &[String],
        mut on_json: Option<OnJson<'_>>,
        mut on_text: Option<OnText<'_>>,
        dump: &crate::dbdump::Dump,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let (mut tries, mut last) = (Tries::default(), false);
        loop {
            let json = on_json.as_mut().map(|call| &mut **call as OnJson<'_>);
            let text = on_text.as_mut().map(|call| &mut **call as OnText<'_>);
            let outcome = self.feed(target, args, json, text, dump, cancel).await?;
            if last {
                return Ok(outcome);
            }
            let text = on_text.as_mut().map(|call| &mut **call as OnText<'_>);
            match self.after((args, &outcome), target, None, text, &mut tries, cancel).await? {
                After::Stop => return Ok(outcome),
                After::Again => {}
                After::Last => last = true,
            }
        }
    }

    /// One run of run_fed.
    async fn feed(
        &self,
        target: &Target,
        args: &[String],
        on_json: Option<OnJson<'_>>,
        on_text: Option<OnText<'_>>,
        dump: &crate::dbdump::Dump,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let (mut running, redact) = self
            .spawn_with(target, args, None, true, Path::new("/"), None)
            .map_err(|err| not_started(&err, false))?;
        let stdin = running.child().stdin.take().expect("piped");
        let abort = cancel.child_token();
        let stop = abort.clone();
        let dump = dump.clone();
        let (program, line) = dump.told();
        let told = steps::started(SOURCE_QUICKREST, &program, &redact.apply(&line), "");
        let mut feeder = tokio::spawn(async move {
            let fed = crate::dbdump::feed(&dump, stdin, told.as_ref()).await;
            if let Some(told) = told {
                told.went(fed.is_ok());
            }
            match fed {
                Ok((given, stdin)) => {
                    drop(stdin);
                    Ok(given)
                }
                Err((err, stdin)) => {
                    // restic is stopped while its stdin is still open: it never sees an end.
                    stop.cancel();
                    Err((err, stdin))
                }
            }
        });
        let refusal = Refusal::of(args);
        let outcome = self
            .run_spawned(running, redact, on_json, on_text, false, refusal, &abort)
            .await;
        // A dump that gives nothing more after restic ended is stopped (dropped, it is killed).
        let fed = if let Ok(Ok(fed)) = tokio::time::timeout(FEED_WAIT, &mut feeder).await {
            fed.map_err(|(err, _)| err)
        } else {
            feeder.abort();
            Err(crate::dbdump::DumpError {
                code: "dump_failed",
                text: "the dump did not end with restic".into(),
            })
        };
        // The dump's error when it is why restic stopped; restic's own when it ended by itself
        // (a wrong password: then the dump only saw restic stop reading).
        let stopped_for_dump = match &outcome {
            Err(err) => err.is_cancelled(),
            Ok(outcome) => outcome.exit_code == EXIT_OK,
        };
        match fed {
            Err(err) if stopped_for_dump && !cancel.is_cancelled() => Err(ResticError::new(&err.text, err.code)),
            fed => outcome.map(|outcome| Outcome {
                given: fed.unwrap_or_default(),
                ..outcome
            }),
        }
    }

    /// Follow a restic started by spawn to its end: see run. With a refusal to watch for, one that cannot write its lock
    /// is stopped at once: on a disk that is read-only it would try again for a quarter of an hour.
    // The parts of a run of restic: all needed, none worth a struct.
    #[allow(clippy::too_many_arguments)]
    async fn run_spawned(
        &self,
        mut running: Running,
        redact: Redactor,
        mut on_json: Option<OnJson<'_>>,
        mut on_text: Option<OnText<'_>>,
        keep_stdout: bool,
        mut refusal: Option<Refusal>,
        cancel: &CancellationToken,
    ) -> Result<Outcome, ResticError> {
        let stdout = running.child().stdout.take().expect("piped");
        let stderr = running.child().stderr.take().expect("piped");
        let (lines_tx, mut lines_rx) = mpsc::unbounded_channel::<String>();
        let errors = tokio::spawn(async move {
            let mut lines = Lines::new(stderr, LINE_LIMIT);
            while let Ok(Some(line)) = lines.next().await {
                if let Line::Text(text) = line
                    && lines_tx.send(text).is_err()
                {
                    break;
                }
            }
        });
        let mut kept: VecDeque<String> = VecDeque::with_capacity(STDERR_LINES);
        // Of a trace (without_calls) nothing is kept: it is longer than what is.
        let mut keep = |text: String| {
            if CALL.is_match(&text) {
                kept.pop_back();
                return;
            }
            if kept.len() >= STDERR_LINES {
                kept.pop_front();
            }
            kept.push_back(redact.apply(&text));
        };
        let mut output = Vec::new();
        let mut counts = Counts::default();
        let mut checked = Checked::default();
        // What restic writes on stdout: objects, words, and how far it is.
        let told = |one: Told<'_>, on_json: Option<&mut OnJson<'_>>, on_text: Option<&mut OnText<'_>>| match one {
            Told::Line(line) => {
                if let Some(words) = summary_words(line) {
                    steps::say(SOURCE_RESTIC, steps::Level::Step, &words);
                }
                dispatch(line, &redact, on_json, on_text);
            }
            Told::Count(count) => {
                if let Some(on_json) = on_json {
                    on_json(&count);
                }
            }
            Told::Over => {
                if let Some(on_json) = on_json {
                    on_json(&json!({"message_type": "counted"}));
                }
            }
        };
        let mut lines = Lines::new(stdout, LINE_LIMIT);
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut too_large = false;
        while stdout_open || stderr_open {
            tokio::select! {
                () = cancel.cancelled() => {
                    running.stop(Signal::SIGINT).await;
                    errors.abort();
                    return Err(ResticError::cancelled());
                }
                line = lines_rx.recv(), if stderr_open => match line {
                    Some(text) => {
                        // For the page alone: the log would be full of them.
                        if let Some(speed) = rclone::carried(&text) {
                            if let Some(on_json) = on_json.as_mut() {
                                on_json(&json!({"message_type": rclone::CARRIED, "bytes_per_second": speed}));
                            }
                            continue;
                        }
                        // What it says only when it is asked to say all: for the extended log.
                        if let Some(words) = rclone::aside(&text) {
                            if let Some(level) = rclone::matters(words) {
                                steps::say(SOURCE_RCLONE, level, &redact.apply(words));
                            }
                            continue;
                        }
                        let text = ASK_RESTIC.replace(&text, "").into_owned();
                        if let Some(code) = refusal.as_mut().and_then(|refusal| refusal.hears(&text)) {
                            running.stop(Signal::SIGINT).await;
                            errors.abort();
                            return Err(ResticError::new(&redact.apply(&text), code));
                        }
                        dispatch_error(&text, &redact, on_json.as_mut(), on_text.as_mut());
                        checked.hears(&text);
                        keep(text);
                    }
                    None => stderr_open = false,
                },
                read = read_part(&mut lines, keep_stdout, &mut output), if stdout_open => match read {
                    Ok(Some(line)) => {
                        // One that reads has its lock by now: what is said later is of the files.
                        refusal = refusal.filter(|refusal| !refusal.reads);
                        if let Line::Text(text) = line && !keep_stdout {
                            counts.hear(&text, &mut |one| told(one, on_json.as_mut(), on_text.as_mut()));
                        }
                    }
                    Ok(None) | Err(_) => stdout_open = false,
                },
            }
            if output.len() as u64 > OUTPUT_LIMIT {
                too_large = true;
                break;
            }
        }
        counts.end(&mut |one| told(one, on_json.as_mut(), on_text.as_mut()));
        if too_large {
            running.stop(Signal::SIGINT).await;
            errors.abort();
            return Err(ResticError::new("the answer of restic is too large", TOO_LARGE));
        }
        let status = tokio::select! {
            status = running.wait() => status.map_err(|err| ResticError::new(&err.to_string(), "restic_failed"))?,
            () = cancel.cancelled() => {
                running.stop(Signal::SIGINT).await;
                return Err(ResticError::cancelled());
            }
        };
        Ok(Outcome {
            exit_code: status.code().unwrap_or(-1),
            stdout: output,
            not_given: checked.not_given().map(|line| redact.apply(line)),
            stderr: kept.into_iter().collect(),
            ..Outcome::default()
        })
    }

    /// Run a command with --json whose whole answer is one JSON document, and return it.
    pub async fn json(&self, target: &Target, args: &[&str], cancel: &CancellationToken) -> Result<Value, ResticError> {
        let mut full = vec!["--json".to_string()];
        full.extend(args.iter().map(|a| (*a).to_string()));
        let outcome = self.run(target, &full, None, None, None, true, cancel).await?;
        if outcome.exit_code != EXIT_OK {
            return Err(ResticError::exited(&outcome.error_text(), outcome.exit_code, "restic_failed"));
        }
        if outcome.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&outcome.stdout)
            .map_err(|_| ResticError::new("restic did not answer JSON", "restic_bad_output"))
    }

    /// The snapshots of a repository, asked for with more of restic's words: --no-lock, how many, and one tag at most.
    ///
    /// One whose file is damaged, a few hundred bytes, and restic lists none: nobody could restore from the others. So they
    /// are named to it then, for it loads no other.
    pub async fn snapshots(
        &self,
        target: &Target,
        more: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Snapshots, ResticError> {
        let taken = |mut listed: Value| listed.as_array_mut().map(std::mem::take).unwrap_or_default();
        let mut without = match self.json(target, &[&["snapshots"], more].concat(), cancel).await {
            Ok(listed) => {
                let all = taken(listed);
                return Ok(Snapshots {
                    all,
                    ..Snapshots::default()
                });
            }
            Err(err) => match unloaded(&err.text) {
                Some(one) => vec![one],
                None => return Err(err),
            },
        };
        let mut ids: Vec<String> = Vec::new();
        let mut on_text = |line: &str| ids.extend(snapshot_id(Some(line)));
        let list = ["list", "--no-lock", "snapshots"].map(str::to_string);
        let outcome = self.run(target, &list, None, Some(&mut on_text), None, false, cancel).await?;
        if outcome.exit_code != EXIT_OK {
            return Err(ResticError::exited(&outcome.error_text(), outcome.exit_code, "restic_failed"));
        }
        // Of those that are named restic takes neither a tag nor how many.
        let tag = more.iter().find_map(|word| word.strip_prefix("--tag="));
        let more: Vec<&str> = more.iter().copied().filter(|word| !word.contains('=')).collect();
        let has = |one: &Value| {
            one["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|own| own.as_str() == tag))
        };
        let mut all = Vec::new();
        for some in ids.chunks(NAMED_AT_ONCE) {
            loop {
                let named = some.iter().filter(|id| !without.iter().any(|one| id.starts_with(&one.id)));
                let named: Vec<&str> = named.map(String::as_str).collect();
                if named.is_empty() {
                    break;
                }
                match self
                    .json(target, &[&["snapshots"], &more[..], &["--"], &named].concat(), cancel)
                    .await
                {
                    Ok(listed) => {
                        all.extend(taken(listed).into_iter().filter(|one| tag.is_none() || has(one)));
                        break;
                    }
                    Err(err) => match unloaded(&err.text).filter(|_| without.len() < UNLOADED_MOST) {
                        Some(one) => without.push(one),
                        None => return Err(err),
                    },
                }
            }
        }
        let (damaged, gone): (Vec<Unloaded>, Vec<Unloaded>) = without.into_iter().partition(|one| one.damaged);
        Ok(Snapshots {
            all,
            damaged: damaged.into_iter().map(|one| one.id).collect(),
            gone: !gone.is_empty(),
        })
    }

    /// The version restic reports.
    pub async fn version(&self) -> Result<String, ResticError> {
        let mut command = self.command();
        command
            .arg("version")
            .env_clear()
            .envs(self.base_env.clone())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        new_session(&mut command);
        let mut running = Running::new(
            command
                .spawn()
                .map_err(|err| ResticError::new(&err.to_string(), "restic_missing"))?,
        );
        let mut out = Vec::new();
        let mut stdout = running.child().stdout.take().expect("piped").take(65536);
        let read = tokio::time::timeout(Duration::from_secs(30), async {
            let _ = stdout.read_to_end(&mut out).await;
            running.wait().await
        })
        .await;
        let Ok(Ok(status)) = read else {
            return Err(ResticError::new("restic version did not answer", "restic_missing"));
        };
        let text = String::from_utf8_lossy(&out);
        let found = Regex::new(r"restic (\d+\.\d+\.\d+)")
            .expect("a valid pattern")
            .captures(&text)
            .map(|c| c[1].to_string());
        match found {
            Some(version) if status.success() => Ok(version),
            _ => Err(ResticError::new("restic version failed", "restic_missing")),
        }
    }

    /// What a backup of folders would hold, counted by the engine's scan program without a
    /// repository and without reading a file: args are the filters of the backup, the groups of
    /// patterns to count apart (--apart=NAME=PATTERN), "--" and the folders.
    ///
    /// It runs at the lowest priority and is stopped after limit: what it counted until
    /// then is given, marked as cut. A program without scan (a plain restic) is the error
    /// dry_run_unavailable.
    pub async fn scan(&self, args: &[String], limit: Duration) -> Result<Scan, ResticError> {
        // The groups counted apart leave nothing out, and are many: their names are not told.
        let told: Vec<&str> = args
            .iter()
            .map(String::as_str)
            .filter(|a| !a.starts_with("--apart="))
            .collect();
        (self.log)(&format!("scan {}", told.join(" ")));
        let mut command = Command::new(&self.binary);
        command
            .arg("scan")
            .args(args)
            .env_clear()
            .envs(self.base_env.clone())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .current_dir("/");
        new_session_at(&mut command, true);
        let mut running = Running::new(
            command
                .spawn()
                .map_err(|err| ResticError::new(&format!("cannot run the engine: {err}"), "restic_missing"))?,
        );
        let mut lines = Lines::new(running.child().stdout.take().expect("piped"), LINE_LIMIT);
        let mut scan = Scan::default();
        // The folder being counted, as far as the last line told.
        let mut partial: Option<Counted> = None;
        let mut ended = false;
        let reading = async {
            while let Ok(Some(line)) = lines.next().await {
                let Line::Text(line) = line else { continue };
                let Ok(data) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let number = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or(0);
                if let Some(path) = data.get("path").and_then(Value::as_str) {
                    let counted = Counted {
                        path: path.to_string(),
                        files: number("files"),
                        dirs: number("dirs"),
                        others: number("others"),
                        bytes: number("bytes"),
                        inside: String::new(),
                        apart: data
                            .get("apart")
                            .and_then(|lines| serde_json::from_value(lines.clone()).ok())
                            .unwrap_or_default(),
                    };
                    if data.get("progress").and_then(Value::as_bool) == Some(true) {
                        partial = Some(counted);
                    } else {
                        partial = None;
                        scan.folders.push(counted);
                    }
                } else if let Some(path) = data.get("other_disk").and_then(Value::as_str) {
                    scan.other_disks.push(path.to_string());
                } else if let Some(item) = data.get("item").and_then(Value::as_str) {
                    partial = None;
                    if scan.unreadable.len() < SCAN_UNREADABLE {
                        scan.unreadable.push(Unreadable {
                            item: crate::text::clip(item, 300),
                            error: crate::text::clip(data.get("error").and_then(Value::as_str).unwrap_or_default(), 300),
                        });
                    }
                } else if data.get("errors").is_some() {
                    scan.errors = number("errors");
                    ended = true;
                }
            }
        };
        if tokio::time::timeout(limit, reading).await.is_err() {
            running.stop(Signal::SIGINT).await;
            scan.folders.extend(partial);
            scan.errors = scan.errors.max(scan.unreadable.len() as u64);
            scan.truncated = true;
            return Ok(scan);
        }
        let status = running.wait().await.ok();
        if !ended || !status.is_some_and(|s| s.success()) {
            return Err(ResticError::new("the engine has no scan", "dry_run_unavailable"));
        }
        Ok(scan)
    }
}

// ---------------------------
//   not_started
// ---------------------------
/// The error of a restic that could not be started; bound: it was to run over snapshots.
fn not_started(err: &std::io::Error, bound: bool) -> ResticError {
    if !bound {
        return ResticError::new(&format!("cannot run restic: {err}"), "restic_missing");
    }
    // The namespace found another folder where a snapshot was (fssnap::Binds).
    if err.raw_os_error() == Some(nix::libc::ESTALE) {
        let text = "a snapshot is no longer the folder that was made: something else was put at its name";
        return ResticError::new(text, "snapshot_failed");
    }
    ResticError::new(&format!("cannot start restic: {err}"), "snapshot_failed")
}

// ---------------------------
//   lock_time
// ---------------------------
/// When a lock was last written, from what restic cat lock answered; None when it could not be read.
fn lock_time(read: &Outcome) -> Option<jiff::Timestamp> {
    let lock: Value = serde_json::from_slice(&read.stdout).ok()?;
    lock.get("time")?.as_str()?.parse().ok()
}

// ---------------------------
//   read_part
// ---------------------------
/// The next line of stdout, or (keeping it whole) the next chunk appended to output.
async fn read_part<R: AsyncRead + Unpin>(
    lines: &mut Lines<R>,
    whole: bool,
    output: &mut Vec<u8>,
) -> std::io::Result<Option<Line>> {
    if !whole {
        return lines.next().await;
    }
    let mut chunk = vec![0u8; 64 * 1024];
    let n = lines.stream().read(&mut chunk).await?;
    if n == 0 {
        return Ok(None);
    }
    output.extend_from_slice(&chunk[..n]);
    Ok(Some(Line::TooLong))
}

// ---------------------------
//   hide_secrets
// ---------------------------
/// Replace the secrets in every text of a JSON value.
fn hide_secrets(value: &mut Value, redact: &Redactor) {
    match value {
        Value::String(text) => *text = redact.apply(text),
        Value::Array(list) => list.iter_mut().for_each(|value| hide_secrets(value, redact)),
        Value::Object(fields) => fields.values_mut().for_each(|value| hide_secrets(value, redact)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

// ---------------------------
//   dispatch
// ---------------------------
/// Hand one line of stdout to on_json when it is a JSON object, else, redacted, to on_text.
///
/// The objects hold the names of files, handed over as they are: the user of a REST server is
/// often called as a folder is, and a file whose name had "***" in it could not be opened,
/// restored or tested. Of an error the words are redacted, which are for the log; not the name.
fn dispatch(line: &str, redact: &Redactor, on_json: Option<&mut OnJson<'_>>, on_text: Option<&mut OnText<'_>>) {
    if let Some(callback) = on_json
        && line.starts_with('{')
        && let Ok(mut value @ Value::Object(_)) = serde_json::from_str::<Value>(line)
    {
        let kind = value.get("message_type").and_then(Value::as_str).unwrap_or_default();
        if kind.ends_with("error") {
            let item = value.get("item").cloned();
            hide_secrets(&mut value, redact);
            if let Some(item) = item {
                value["item"] = item;
            }
        }
        callback(&value);
        return;
    }
    if let Some(callback) = on_text
        && !line.is_empty()
    {
        callback(&redact.apply(line));
    }
}

// ---------------------------
//   summary_words
// ---------------------------
/// The numbers of a summary of restic's in words, for the extended log, without those that are 0; None for any other line.
fn summary_words(line: &str) -> Option<String> {
    let data: Value = line.contains("\"summary\"").then(|| serde_json::from_str(line).ok())??;
    let numbers = data.as_object().filter(|_| data["message_type"] == "summary")?.iter();
    let words = numbers.filter_map(|(key, value)| {
        let number = value.as_u64().filter(|number| *number > 0)?;
        let is_size = key.contains("bytes") || key.starts_with("data_added");
        let number = if is_size {
            crate::text::size(number)
        } else {
            number.to_string()
        };
        Some(format!("{} {number}", key.replace('_', " ")))
    });
    Some(format!("Summary: {}", words.collect::<Vec<_>>().join(", ")))
}

// ---------------------------
//   dispatch_error
// ---------------------------
/// Hand one line of stderr to on_json when it is about a file (what restic cannot read or write is
/// told there, with --json, and not among the other objects); any other to on_text, in words, and to the extended log of the
/// operation when nobody else hears it.
fn dispatch_error(line: &str, redact: &Redactor, on_json: Option<&mut OnJson<'_>>, on_text: Option<&mut OnText<'_>>) {
    let about_a_file = || {
        let told = serde_json::from_str::<Value>(line).unwrap_or_default();
        told["message_type"] == "error" && told["item"].is_string()
    };
    if on_json.is_some() && line.starts_with('{') && about_a_file() {
        dispatch(line, redact, on_json, on_text);
    } else {
        let words = redact.apply(&plain_error(line));
        match on_text {
            Some(callback) => callback(&words),
            None => steps::say(SOURCE_RESTIC, steps::Level::of(&words), &words),
        }
    }
}

// ---------------------------
//   snapshot_id
// ---------------------------
/// A snapshot ID checked against SNAPSHOT_ID.
pub fn snapshot_id(value: Option<&str>) -> Option<String> {
    value.filter(|v| SNAPSHOT_ID.is_match(v)).map(str::to_string)
}

#[cfg(test)]
pub mod tests {
    //! Tests, and the helpers other modules' tests use to run the fake restic.
    use super::*;
    use std::path::PathBuf;

    /// The fake restic of the tests.
    pub fn fake() -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fakes/restic")
            .to_string_lossy()
            .into_owned()
    }

    /// A Restic running the fake with a state folder, and its log lines.
    pub fn fake_restic(state: &std::path::Path) -> (Restic, Arc<std::sync::Mutex<Vec<String>>>) {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&lines);
        let env: BTreeMap<String, String> = [
            ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
            ("FAKE_RESTIC_STATE".to_string(), state.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        (
            Restic::new(
                &fake(),
                env,
                Arc::new(move |t: &str| seen.lock().unwrap().push(t.to_string())),
            ),
            lines,
        )
    }

    /// A target of a local repository with a password.
    pub fn target(url: &str) -> Target {
        Target {
            url: url.into(),
            password: "secret-password".into(),
            ..Target::default()
        }
    }

    /// The user of a REST server may be called as a folder is: the names of the files stay as they are.
    #[test]
    fn the_name_of_a_user_is_not_hidden_in_the_paths() {
        let mut rest = target("rest:http://nas/x");
        rest.env = [(REST_ENV[0], "backup"), (REST_ENV[1], "hunter22")]
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .into_iter()
            .collect();
        let said = "cannot read /mnt/backup/a, nor hunter22 at rest:http://backup:hunter22@nas/x";
        let shown = "cannot read /mnt/backup/a, nor *** at rest:http://***@nas/x";
        assert_eq!(Redactor::new(rest.secrets()).apply(said), shown);
    }

    #[test]
    fn redaction() {
        let redact = Redactor::new(["secret-password", "eu", "secret"]);
        assert_eq!(
            redact.apply("bad secret-password and secret at rest:https://u:p@host/"),
            "bad *** and *** at rest:https://***@host/"
        );
        assert_eq!(code_of(12, "no space left on device", "x"), "repo_wrong_password");
        assert_eq!(code_of(1, "Fatal: no", "x"), "x");
        let found = "pack 8601c941: does not exist\nFatal: repository contains errors";
        assert_eq!(code_of(1, found, "x"), DAMAGED);
        for (said, code) in [
            (
                "Error loading snapshot eddf61e3: failed to load snapshot eddf61e3: LoadRaw(<snapshot/eddf61e373>): invalid data returned",
                SNAPSHOT_DAMAGED,
            ),
            ("LoadRaw(<index/23eff9dc33>): invalid data returned", "index_damaged"),
            ("Fatal: LoadRaw(<key/455d1414c1>): invalid data returned", "key_damaged"),
            (
                "Fatal: config or key 204808b0 is damaged: ciphertext verification failed",
                "repo_config_damaged",
            ),
            ("config file has zero size, invalid repository?", "repo_config_damaged"),
            // Gone since it was listed; and one that the server did not give says nothing of its file.
            (
                "failed to load snapshot 3780b7b9: <snapshot/3780b7b9d4> does not exist",
                "snapshot_unknown",
            ),
            (
                "failed to load snapshot 3780b7b9: unexpected HTTP response (500): 500 Internal Server Error",
                "x",
            ),
            ("LoadRaw(<data/28f878fed5>): invalid data returned", "x"),
        ] {
            assert_eq!(code_of(1, said, "x"), code, "{said}");
        }
        assert_eq!(code_of(1, &format!("no space left on device\n{found}"), "x"), "storage_full");
        let none = "Fatal: failed to find snapshot: snapshot filter (Paths:[] Tags:[[qr-plan-x]] Hosts:[]): no snapshot found";
        assert_eq!(code_of(1, none, "x"), "no_snapshot");
        let unknown = "Fatal: failed to find snapshot: no matching ID found for prefix \"deadbeef\"";
        assert_eq!(code_of(1, unknown, "x"), "snapshot_unknown");
        let whole = "Fatal: failed to find snapshot: failed to load snapshot 3be0c6cc: ";
        for why in [
            "<snapshot/3be0c6ccd6> does not exist",
            "open /r/snapshots/3be0: no such file or directory",
        ] {
            assert_eq!(code_of(1, &format!("{whole}{why}"), "x"), "snapshot_unknown", "{why}");
        }
        assert_eq!(code_of(1, &format!("{whole}ciphertext verification failed"), "x"), "x");
        // As a line of text, and as one of JSON.
        for said in [
            "path srv/docs: not found",
            r#"{"message_type":"exit_error","code":1,"message":"Fatal: path srv/docs: not found"}"#,
        ] {
            assert_eq!(code_of(1, said, "x"), "restore_nothing", "{said}");
        }
        assert_eq!(code_of(1, "exec: \"rclone\": executable file not found", "x"), "x");
        for words in [
            "lstat /srv/docs/a: not a directory",
            "remove /srv/docs/a: directory not empty",
        ] {
            assert_eq!(code_of(1, &format!("{words}\nFatal: There were 1 errors"), "x"), "in_the_way");
        }
        let ended = "rclone: couldn't fetch token: invalid_grant: maybe token expired?\nFatal: unable to open repository";
        assert_eq!(code_of(1, ended, "x"), "sign_in_again");
        // A login that is refused, by a server of restic's or through rclone; not a file called so.
        for said in [
            "Fatal: unable to open config file: unexpected HTTP response (401): 401 Unauthorized\nIs there a repository there?",
            "rclone: 2026/12/27 19:00:00 CRITICAL: Failed to create file system for \"x:a\": NewFs: couldn't connect SSH: ssh: \
             handshake failed: ssh: unexpected message type 51 (expected 60)\nFatal: unable to open repository: exit status 1",
            r#"{"message_type":"exit_error","code":1,"message":"Fatal: unexpected HTTP response (401): 401 Unauthorized"}"#,
        ] {
            assert_eq!(code_of(1, said, "x"), "storage_auth", "{said}");
        }
        let file = "open /srv/401 Unauthorized.txt: input/output error\nFatal: unable to save snapshot: broken pipe";
        assert_eq!(code_of(1, file, "x"), "x");
        assert_eq!(snapshot_id(Some("latest")).as_deref(), Some("latest"));
        assert_eq!(snapshot_id(Some("abc")), None);
        assert_eq!(snapshot_id(Some("--x")), None);
    }

    /// A file that is listed and gone stops what reads the index, and what looks at every snapshot: it goes again. One that is
    /// asked for by its name is not there, and one that is damaged stays so.
    #[test]
    fn a_list_that_is_behind() {
        let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        let snapshot = "failed to load snapshot 3780b7b9: <snapshot/3780b7b9d4> does not exist";
        let index = "Load(<index/f72745b085>, 0, 0) failed: <index/f72745b085> does not exist";
        let share = "Load(<index/f72745b085>, 0, 0) failed: open /mnt/r/index/f72745b085: no such file or directory";
        for (args, said, behind) in [
            ("forget --tag=x --keep-last=1", snapshot, true),
            ("copy --tag=x", snapshot, true),
            ("forget -- 3780b7b9d4aa", snapshot, false),
            ("copy -- 3780b7b9d4aa", snapshot, false),
            ("restore latest", snapshot, false),
            ("restore latest", index, true),
            ("check", share, true),
            ("backup", "LoadRaw(<index/23eff9dc33>): invalid data returned", false),
            ("check", "pack 8ee92878: does not exist", false),
        ] {
            assert_eq!(is_behind(&words(args), &[said.to_string()]), behind, "{args}: {said}");
        }
    }

    #[test]
    fn command_lines_and_environment() {
        let restic = Restic::new(
            "restic",
            [("PATH".to_string(), "/bin".to_string())].into_iter().collect(),
            Arc::new(|_: &str| {}),
        );
        let mut to = target("/r");
        to.options = vec!["sftp.args=-oBatchMode=yes".into()];
        to.limit_upload = 10;
        to.limit_download = 20;
        to.pack_size = 64;
        assert_eq!(
            restic.global_args(&to, None),
            vec![
                "--retry-lock=5m",
                "--option=sftp.args=-oBatchMode=yes",
                "--limit-upload=10",
                "--limit-download=20",
                "--pack-size=64"
            ]
        );
        // Through the engine, rclone repositories run its own rclone, never one on PATH.
        let engine = Restic::new("/opt/quickrest-engine", BTreeMap::new(), Arc::new(|_: &str| {})).engine();
        let cloud = target("rclone:box:repo");
        assert_eq!(engine.global_args(&to, None).len(), 5);
        assert!(
            engine
                .global_args(&to, Some(&cloud))
                .contains(&"--option=rclone.program=/opt/quickrest-engine rclone".to_string())
        );
        assert_eq!(restic.global_args(&cloud, None), vec!["--retry-lock=5m"]);
        let asked = Target {
            asked: true,
            ..cloud.clone()
        };
        assert_eq!(restic.global_args(&asked, None), vec!["--retry-lock=10s"]);
        let from = Target {
            url: "/s".into(),
            password: "p2".into(),
            env: [("A".to_string(), "1".to_string())].into_iter().collect(),
            plain: [("B".to_string(), "from-here".to_string())].into_iter().collect(),
            ..Target::default()
        };
        let env = restic.environment(&to, Some(&from));
        assert_eq!(env["RESTIC_REPOSITORY"], "/r");
        assert_eq!(env["RESTIC_FROM_PASSWORD"], "p2");
        assert_eq!((env["A"].as_str(), env["B"].as_str()), ("1", "from-here"));
        assert_eq!(restic.environment(&from, None)["B"], "from-here");
        assert_eq!(from.secrets(), ["p2", "1"]);
        assert_eq!(env["PATH"], "/bin");
        assert!(!env.contains_key("RCLONE_BWLIMIT"));
        // rclone's timetable goes in its environment, and is not hidden as a secret.
        let mut slowed = target("rclone:box:repo");
        slowed.bwlimit = "08:00,512K:off 23:00,off".into();
        assert_eq!(
            restic.environment(&slowed, None)["RCLONE_BWLIMIT"],
            "08:00,512K:off 23:00,off"
        );
        assert!(!slowed.secrets().contains(&slowed.bwlimit));
        // Where what is deleted is hidden, rclone is not told to delete it for good; so it is for a copy to there.
        let mut hides = target("rclone:b2:bucket/repo");
        hides.hides = true;
        let started = "--option=rclone.args=serve restic --stdio".to_string();
        assert_eq!(
            restic.global_args(&hides, None),
            ["--retry-lock=5m".to_string(), started.clone()]
        );
        assert!(restic.global_args(&hides, Some(&to)).contains(&started));
        assert!(!restic.global_args(&cloud, None).contains(&started));
        // A storage's certificates: to restic for a REST server, to rclone for an rclone
        // storage, each once, the system's bundle with them; nothing for the others.
        let bundle: Vec<String> = crate::certs::system_bundle().into_iter().collect();
        let mut nas = target("rest:https://nas.lan/r");
        nas.ca_cert = "/c/certs/nas.pem".into();
        let mut also = nas.clone();
        also.url = "rest:https://nas.lan/s".into();
        let mut wanted: Vec<String> = vec!["--retry-lock=5m".into(), "--cacert=/c/certs/nas.pem".into()];
        wanted.extend(bundle.iter().map(|b| format!("--cacert={b}")));
        assert_eq!(restic.global_args(&nas, Some(&also)), wanted);
        assert!(!restic.environment(&nas, None).contains_key("RCLONE_CA_CERT"));
        let mut dav = target("rclone:dav:repo");
        dav.ca_cert = "/c/certs/dav.pem".into();
        assert_eq!(restic.global_args(&dav, None), vec!["--retry-lock=5m"]);
        let mut files = vec!["/c/certs/dav.pem".to_string()];
        files.extend(bundle);
        assert_eq!(restic.environment(&dav, Some(&nas))["RCLONE_CA_CERT"], files.join(","));
        let mut local = target("/r");
        local.ca_cert = "/c/certs/x.pem".into();
        assert_eq!(restic.global_args(&local, None), vec!["--retry-lock=5m"]);
        assert!(!restic.environment(&local, None).contains_key("RCLONE_CA_CERT"));
        let outcome = Outcome {
            exit_code: 1,
            ..Outcome::default()
        };
        assert_eq!(outcome.error_text(), "restic exited with code 1");
        // restic's own errors, asked for JSON: their message alone; any other line as it is.
        let failed = Outcome {
            exit_code: 12,
            stdout: Vec::new(),
            stderr: vec![
                "unable to open the cache".into(),
                r#"{"message_type":"error","error":{"message":"open /x: read-only file system"},"during":"restore","item":"/x"}"#
                    .into(),
                r#"{"message_type":"exit_error","code":12,"message":"Fatal: wrong password or no key found"}"#.into(),
                r#"{"message_type":"error","item":"/x"}"#.into(),
                "{not json".into(),
            ],
            ..Outcome::default()
        };
        let words = [
            "unable to open the cache",
            "open /x: read-only file system",
            "Fatal: wrong password or no key found",
            r#"{"message_type":"error","item":"/x"}"#,
            "{not json",
        ];
        assert_eq!(failed.error_text(), words.join("\n"));
    }

    /// The reason of a failure is what restic said, without the trace of its calls, which is longer than
    /// what is kept: as lines, as the message of an object, as the text of a download.
    #[tokio::test]
    async fn the_calls_are_left_out() {
        let calls = "main.call\n\tgithub.com/restic/main.go:7\n".repeat(60);
        let said =
            format!("unable to open cache: no\nno\n{calls}readVersion\n{calls}runtime.goexit\n\truntime/asm_amd64.s:1264");
        let words = "unable to open cache: no\nno\nreadVersion";
        let dir = tempfile::tempdir().unwrap();
        let (restic, _) = fake_restic(dir.path());
        let (to, never) = (target("/r"), CancellationToken::new());
        let object = serde_json::json!({"message_type": "exit_error", "code": 1, "message": said}).to_string();
        for said in [&said, &object] {
            std::fs::write(dir.path().join("says-check"), said).unwrap();
            let outcome = restic
                .run(&to, &["check".to_string()], None, None, None, false, &never)
                .await
                .unwrap();
            assert_eq!((outcome.exit_code, outcome.error_text().as_str()), (1, words));
        }
        assert_eq!(ResticError::exited(&format!("{said}\n"), 1, "x").text, words);
    }

    /// A check that finds errors says so with a code of its own, and does not send to restic's list of
    /// bugs who has a disk that fails: neither in the log nor in the reason.
    #[tokio::test]
    async fn a_damaged_repository_is_told_as_such() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, _) = fake_restic(dir.path());
        let said = "pack 8601c941: does not exist\n\nDamaged pack files can be caused by hardware problems. Please open an \
                    issue at https://github.com/restic/restic/issues/new/choose for further troubleshooting!\n\
                    Fatal: repository contains errors";
        std::fs::write(dir.path().join("says-check"), said).unwrap();
        let mut log = Vec::new();
        let mut on_text = |line: &str| log.push(line.to_string());
        let (to, never) = (target("/r"), CancellationToken::new());
        let args = ["check".to_string()];
        let outcome = restic.run(&to, &args, None, Some(&mut on_text), None, false, &never).await;
        let outcome = outcome.unwrap();
        let words = "pack 8601c941: does not exist\n\nDamaged pack files can be caused by hardware problems.\n\
                     Fatal: repository contains errors";
        assert_eq!(
            (outcome.code("x").as_str(), outcome.error_text().as_str()),
            ("repo_damaged", words)
        );
        assert_eq!(log.join("\n"), words);
    }

    /// The cache stops no run. A version that is no number, as a full disk or a power cut leaves it, is
    /// removed, and no other; with little room left the run goes without; and restic is told to
    /// remove the old ones, unless somebody waits.
    #[tokio::test]
    async fn the_cache_stops_no_run() {
        let dir = tempfile::tempdir().unwrap();
        let (mut restic, log) = fake_restic(dir.path());
        let cache = dir.path().join("cache");
        let version = |name: &str| cache.join(name.repeat(64)).join("version");
        for (name, text) in [("a", ""), ("b", "1"), ("c", "\0"), ("d", "1\n")] {
            std::fs::create_dir_all(version(name).with_file_name("index")).unwrap();
            std::fs::write(version(name), text).unwrap();
        }
        // Not of a repository: whatever it is, it is not looked at.
        let other = cache.join("other").join("version");
        std::fs::create_dir(other.with_file_name("")).unwrap();
        std::fs::write(&other, "v1").unwrap();
        let mut to = target(&dir.path().join("repo").to_string_lossy());
        let never = CancellationToken::new();
        let args = ["snapshots".to_string(), "--json".into()];
        restic
            .run(&to, &["init".to_string()], None, None, None, false, &never)
            .await
            .unwrap();
        let ran = |line: &str| log.lock().unwrap().iter().any(|l| l == line);
        // Without a cache to look at nothing is told of it.
        assert!(ran("restic --retry-lock=5m init"), "{log:?}");

        let folder = cache.to_string_lossy().into_owned();
        restic.base_env.insert("RESTIC_CACHE_DIR".into(), folder.clone());
        restic.cache_room = u64::MAX;
        let outcome = restic.run(&to, &args, None, None, None, true, &never).await.unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK, "{}", outcome.error_text());
        assert!(ran("restic --retry-lock=5m --no-cache snapshots --json"), "{log:?}");
        let told = format!("WARNING: little room left at {folder}: this run goes without restic's cache");
        assert!(ran(&told), "{log:?}");

        restic.cache_room = CACHE_ROOM;
        let outcome = restic.run(&to, &args, None, None, None, true, &never).await.unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK, "{}", outcome.error_text());
        assert!(ran("restic --retry-lock=5m --cleanup-cache snapshots --json"), "{log:?}");
        let kept = ["a", "b", "c", "d"].map(|name| (version(name).exists(), version(name).with_file_name("index").exists()));
        assert_eq!(kept, [(false, true), (true, true), (false, true), (false, true)]);
        assert!(other.exists());
        let told = |name: &str| {
            ran(&format!(
                "WARNING: {} was left half written, by a full disk or a power cut: removed, for restic to open that cache",
                version(name).display()
            ))
        };
        assert_eq!(["a", "b", "c", "d"].map(told), [true, false, true, true]);

        to.asked = true;
        restic.run(&to, &args, None, None, None, true, &never).await.unwrap();
        assert!(ran("restic --retry-lock=10s snapshots --json"), "{log:?}");
    }

    /// Put a lock in a repository of the fake, last written minutes ago; its file.
    pub fn leave_lock(repo: &std::path::Path, name: char, minutes: i64) -> std::path::PathBuf {
        let time = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(minutes);
        let file = repo.join("locks").join(name.to_string().repeat(64));
        std::fs::create_dir_all(repo.join("locks")).unwrap();
        let lock = serde_json::json!({"time": time.to_string(), "exclusive": true, "hostname": "box", "pid": 4321});
        std::fs::write(&file, lock.to_string()).unwrap();
        file
    }

    /// Put a lock in a repository of the fake whose run ends while a run of command waits for it; its file.
    pub fn leave_lock_until(repo: &std::path::Path, command: &str) -> std::path::PathBuf {
        let file = leave_lock(repo, '9', 1);
        let mut lock: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        lock["until"] = command.into();
        std::fs::write(&file, lock.to_string()).unwrap();
        file
    }

    /// The locks of runs that are no more (over half an hour old) are removed, and what met them
    /// runs once more, however restic is run. A lock that may be of a live run stays, and with it
    /// every other: restic's unlock is not even called.
    #[tokio::test]
    async fn locks_left_behind_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, log) = fake_restic(dir.path());
        let (at, other) = (dir.path().join("repo"), dir.path().join("other"));
        let (repo, from) = (target(&at.to_string_lossy()), target(&other.to_string_lossy()));
        let never = CancellationToken::new();
        let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        let unlocks = || log.lock().unwrap().iter().filter(|l| l.ends_with(" unlock")).count();
        for made in [&repo, &from] {
            let init = restic.run(made, &words("init"), None, None, None, false, &never).await;
            assert_eq!(init.unwrap().exit_code, EXIT_OK);
        }

        // Read, with a broken lock beside it (restic takes no account of one), and told.
        let left = leave_lock(&at, 'a', 31);
        std::fs::write(at.join("locks").join("b".repeat(64)), "").unwrap();
        let mut told = Vec::new();
        let mut on_text = |text: &str| told.push((text.to_string(), std::time::Instant::now()));
        let outcome = restic
            .run(&repo, &words("snapshots"), None, Some(&mut on_text), None, true, &never)
            .await
            .unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK, "{}", outcome.error_text());
        assert!(!left.exists());
        // Looked at twice, with the wait of a run and a margin between: the clock that dated it
        // may be wrong.
        let steps: Vec<_> = told.iter().filter(|(line, _)| line.starts_with("The lock ")).collect();
        assert_eq!(steps.len(), 2, "{told:?}");
        assert!(steps[0].0.contains("waiting 6 minutes more") && steps[1].0.contains("removed, trying again"));
        assert!(steps[1].1 - steps[0].1 >= LOCK_MARGIN);
        assert_eq!(log.lock().unwrap().iter().filter(|l| l.ends_with(" snapshots")).count(), 3);
        assert_eq!(unlocks(), 1);
        // What is given on stdin is given again, whole.
        leave_lock(&at, 'a', 600);
        let args = words("backup --json --stdin --stdin-filename=x.json");
        let outcome = restic.run_input(&repo, &args, b"{}".to_vec(), &never).await.unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK, "{}", outcome.error_text());
        assert!(String::from_utf8_lossy(&outcome.stdout).contains("\"data_added\": 2,"));
        // A copy: the lock may be in the repository copied from.
        leave_lock(&other, 'c', 31);
        let copied = restic.run(&repo, &words("copy"), None, None, Some(&from), true, &never).await;
        assert_eq!(copied.unwrap().exit_code, EXIT_OK);
        assert_eq!(unlocks(), 3);

        // Stopped while it waits for the second look: it ends there, and the lock stays.
        let (left, stop) = (leave_lock(&at, 'a', 31), CancellationToken::new());
        let mut on_text = |text: &str| {
            if text.contains("waiting 6 minutes more") {
                stop.cancel();
            }
        };
        let stopped = restic
            .run(&repo, &words("snapshots"), None, Some(&mut on_text), None, true, &stop)
            .await;
        assert_eq!(stopped.unwrap_err().code, "cancelled");
        assert!(left.exists() && unlocks() == 3);

        // A run that is alive, or may be: nothing is removed, not even what is old.
        let (old, young) = (leave_lock(&at, 'a', 600), leave_lock(&at, 'd', 29));
        let err = restic.json(&repo, &["snapshots"], &never).await.unwrap_err();
        assert_eq!(err.code, "repo_locked");
        assert!(old.exists() && young.exists());
        assert_eq!(unlocks(), 3);
        std::fs::remove_file(young).unwrap();
        // One that its run writes anew while it is looked at.
        let renewed = leave_lock(&at, 'e', 31);
        let mut lock: Value = serde_json::from_slice(&std::fs::read(&renewed).unwrap()).unwrap();
        lock["renewed_as"] = Value::from("f".repeat(64));
        std::fs::write(&renewed, lock.to_string()).unwrap();
        let err = restic.json(&repo, &["snapshots"], &never).await.unwrap_err();
        assert_eq!((err.code.as_str(), unlocks()), ("repo_locked", 3));
        assert!(old.exists() && !renewed.exists());
        std::fs::remove_file(at.join("locks").join("f".repeat(64))).unwrap();
        // One of a run on a machine whose clock is two hours slow: it is alive, and writes it anew
        // while the runs wait.
        let slow = leave_lock(&at, '1', 120);
        let mut lock: Value = serde_json::from_slice(&std::fs::read(&slow).unwrap()).unwrap();
        lock["renewals"] = serde_json::json!(["2".repeat(64), "3".repeat(64), "4".repeat(64)]);
        std::fs::write(&slow, lock.to_string()).unwrap();
        let err = restic.json(&repo, &["snapshots"], &never).await.unwrap_err();
        assert_eq!((err.code.as_str(), unlocks()), ("repo_locked", 3));
        assert!(old.exists() && at.join("locks").join("3".repeat(64)).exists());
        std::fs::remove_file(at.join("locks").join("3".repeat(64))).unwrap();
        // So many that looking at each would take long: left to who can look.
        for name in 0..STALE_LOCKS {
            std::fs::copy(&old, at.join("locks").join(format!("{name:064}"))).unwrap();
        }
        let err = restic.json(&repo, &["snapshots"], &never).await.unwrap_err();
        assert_eq!((err.code.as_str(), unlocks()), ("repo_locked", 3));
    }

    /// What restic says of a lock that it cannot write, line by line: what only reads is stopped once it is certain, to
    /// go without one; what writes is stopped on a disk that is read-only, and nowhere else.
    #[test]
    fn a_lock_that_cannot_be_written_is_heard() {
        let heard = |command: &str, lines: &[&str]| {
            let mut refusal = Refusal::of(&[command.to_string()]).unwrap();
            let at = lines.iter().position(|line| refusal.hears(line).is_some());
            at.map(|at| at + 1)
        };
        let again = |why: &str| format!("Save(<lock/b1eac81554>) returned error, retrying after 605.659463ms: {why}");
        let read_only = again("open /mnt/disk/docs/locks/b1ea-tmp-1913367480: read-only file system");
        let failure = again("OpenFile /docs/locks/b1ea-restic-temp-0ce9: sftp: \"Failure\" (SSH_FX_FAILURE)");
        let server = again("server response unexpected: 500 Internal Server Error (500)");
        let quota = "rclone: 2026/12/29 17:00:00 ERROR : locks/b1ea: Post request rcat error: googleapi: Error 403: The \
                     user's Drive storage quota has been exceeded., storageQuotaExceeded";
        let full = "Save(<lock/b1eac81554>) failed: write /mnt/disk/docs/locks/b1ea-tmp-1913367480: no space left on device";
        let gave_up = "unable to create lock in backend: client.PutObject: not entitled";
        for (lines, read, write) in [
            (&[read_only.as_str()][..], Some(1), Some(1)),
            (&[full], Some(1), None),
            (&[quota, &server, &server], Some(2), None),
            (&[&again("client.PutObject: Access Denied.")], Some(1), None),
            (
                &[&again("googleapi: Error 403: Insufficient Permission, forbidden")],
                Some(1),
                None,
            ),
            // Words that nobody knows, and a server that only stumbled.
            (&[&failure, &failure, &failure], Some(3), None),
            (&[&server, &server], None, None),
            (
                &["Save(<lock/b1eac81554>) failed: client.PutObject: not entitled", gave_up],
                Some(2),
                None,
            ),
            // Held by another run; and what is said of other things than a lock.
            (
                &["unable to create lock in backend: repository is already locked by PID 7 on nas"],
                None,
                None,
            ),
            (
                &["rclone: Failed to save config after 10 tries: permission denied", quota],
                None,
                None,
            ),
            (
                &["Load(<data/8601c941>) returned error, retrying after 1s: read-only file system"; 4],
                None,
                None,
            ),
        ] {
            assert_eq!(heard("restore", lines), read, "read: {lines:?}");
            assert_eq!(heard("backup", lines), write, "write: {lines:?}");
        }
        assert_eq!(
            Refusal::of(&["cat".into()]).unwrap().hears(&read_only),
            Some(STORAGE_READ_ONLY)
        );
        // It writes its lock anew every five minutes: one that fails then stops nothing.
        for command in ["restore", "backup"] {
            let mut late = Refusal::of(&[command.to_string()]).unwrap();
            late.began = late
                .began
                .checked_sub(LOCK_WATCHED + std::time::Duration::from_secs(1))
                .unwrap();
            assert!((0..9).all(|_| late.hears(&read_only).is_none()), "{command}");
        }
        // Without a lock there is none to watch for, but for the one that a copy writes where it writes.
        let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(Refusal::of(&words("ls --no-lock --json")).is_none());
        assert!(Refusal::of(&words("copy --no-lock --tag=x")).is_some());
        assert_eq!(
            without_lock(&words("--quiet ls --json x")),
            words("--quiet ls --no-lock --json x")
        );
        assert_eq!(without_lock(&words("--quiet")), words("--quiet --no-lock"));
    }

    /// Where no lock can be written, what only reads goes on without one, at once, and says it: on a disk that is full, on
    /// one that is read-only, where restic would try again for a quarter of an hour, in a cloud with no room left, on a
    /// server that says only that it failed. The next ones do not try before some minutes are gone.
    #[tokio::test]
    async fn what_only_reads_goes_without_a_lock_that_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, log) = fake_restic(dir.path());
        let never = CancellationToken::new();
        let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        let run_since = |from: usize| -> Vec<String> {
            let lines = log.lock().unwrap();
            let words = lines[from..]
                .iter()
                .map(|line| line.split(' ').skip(2).collect::<Vec<_>>().join(" "));
            words.collect()
        };
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        std::fs::write(docs.join("letter"), "Dear all").unwrap();
        let backup = [words("backup --"), vec![docs.to_string_lossy().into_owned()]].concat();
        for (kind, tries) in [("full", 0), ("read-only", 1), ("cloud", 1), ("sftp", 3)] {
            let at = dir.path().join(kind);
            let repo = target(&at.to_string_lossy());
            restic
                .run(&repo, &words("init"), None, None, None, false, &never)
                .await
                .unwrap();
            restic.run(&repo, &backup, None, None, None, false, &never).await.unwrap();
            std::fs::write(at.join("nothing-written"), kind).unwrap();
            // Nothing is known of a new one but that it was made.
            restic.locks.lock().unwrap().clear();

            let (from, mut told) = (log.lock().unwrap().len(), Vec::new());
            let mut on_text = |text: &str| told.push(text.to_string());
            let args = words("snapshots --json");
            let read = restic.run(&repo, &args, None, Some(&mut on_text), None, true, &never);
            let read = tokio::time::timeout(std::time::Duration::from_secs(20), read).await;
            let read = read.expect("it goes on at once").unwrap();
            let listed: Value = serde_json::from_slice(&read.stdout).unwrap();
            assert_eq!((read.exit_code, listed.as_array().unwrap().len()), (EXIT_OK, 1), "{kind}");
            assert_eq!(run_since(from), ["snapshots --json", "snapshots --no-lock --json"], "{kind}");
            assert_eq!(told.last().unwrap(), "No lock can be written there: read without one");
            assert_eq!(told.iter().filter(|line| line.starts_with("No lock")).count(), 1, "{told:?}");
            let tried = std::fs::read_to_string(at.join("tries")).unwrap_or_default().lines().count();
            assert_eq!(tried, tries, "{kind}");

            // What comes next does not even try, however restic is run; and nothing is looked at before it.
            let from = log.lock().unwrap().len();
            restic.settle_lock(&repo, &never).await;
            restic.json(&repo, &["stats"], &never).await.unwrap();
            let mut dump = restic.read(&repo, &words("dump -- latest /a"), &never).await.unwrap();
            dump.running.wait().await.unwrap();
            assert_eq!(
                run_since(from),
                ["--json stats --no-lock", "dump --no-lock -- latest /a"],
                "{kind}"
            );

            // One whose output is taken as it comes, where a lock could be written a moment ago: it is started again,
            // and what comes of it is whole.
            restic.lock_is(&repo.url, Some(true));
            let (from, letter) = (log.lock().unwrap().len(), docs.join("letter"));
            let args = words(&format!("dump -- latest {}", letter.display()));
            let dump = tokio::time::timeout(Duration::from_secs(20), restic.read(&repo, &args, &never)).await;
            let mut dump = dump.expect("it goes on at once").unwrap();
            let mut all = String::new();
            dump.stdout.read_to_string(&mut all).await.unwrap();
            assert_eq!((all.as_str(), dump.said.await.unwrap().len()), ("Dear all", 0), "{kind}");
            let again = format!("dump --no-lock -- latest {}", letter.display());
            assert_eq!(run_since(from), [args.join(" "), again], "{kind}");
            assert_eq!(restic.lock_known(&repo.url), Some(false), "{kind}");

            // Some minutes later one is tried again.
            let past = std::time::Instant::now().checked_sub(LOCK_KNOWN.0).unwrap();
            restic.locks.lock().unwrap().insert(repo.url.clone(), (past, false));
            std::fs::remove_file(at.join("nothing-written")).unwrap();
            let from = log.lock().unwrap().len();
            restic.json(&repo, &["snapshots"], &never).await.unwrap();
            assert_eq!(run_since(from), ["--json snapshots"], "{kind}");
            restic.lock_is(&repo.url, None);
            let mut dump = restic.read(&repo, &args, &never).await.unwrap();
            dump.running.wait().await.unwrap();
            assert_eq!(restic.lock_known(&repo.url), Some(true), "{kind}");
        }
    }

    /// What has to write is told at once on a disk that is read-only, and fails as ever on one that is full; what reads after
    /// it knows what it was told. A copy leaves out the lock of the repository it reads, and never that of the other.
    #[tokio::test]
    async fn what_writes_is_told_where_no_lock_can_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, log) = fake_restic(dir.path());
        let never = CancellationToken::new();
        let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        let last = || {
            log.lock()
                .unwrap()
                .last()
                .unwrap()
                .split(' ')
                .skip(2)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let (at, other) = (dir.path().join("repo"), dir.path().join("other"));
        let (repo, copy) = (target(&at.to_string_lossy()), target(&other.to_string_lossy()));
        for made in [&repo, &copy] {
            restic
                .run(made, &words("init"), None, None, None, false, &never)
                .await
                .unwrap();
        }
        let docs = dir.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        std::fs::write(docs.join("letter"), "Dear all").unwrap();
        let backup = [words("backup --tag=x --"), vec![docs.to_string_lossy().into_owned()]].concat();
        let ran = restic.run(&repo, &backup, None, None, None, false, &never).await.unwrap();
        assert_eq!(ran.exit_code, EXIT_OK);
        assert_eq!(restic.lock_known(&repo.url), Some(true));

        // Full: it fails by itself, and nobody knows any more whether a lock can be written.
        std::fs::write(at.join("nothing-written"), "full").unwrap();
        let ran = restic.run(&repo, &backup, None, None, None, false, &never).await.unwrap();
        assert_eq!((ran.exit_code, ran.code("x").as_str()), (1, "storage_full"));
        assert_eq!(restic.lock_known(&repo.url), None);
        restic.settle_lock(&repo, &never).await;
        assert_eq!(
            (restic.lock_known(&repo.url), last()),
            (Some(false), "--json snapshots --no-lock --latest=1".into())
        );

        // Read-only: not after a quarter of an hour, and with no try of what reads next.
        std::fs::write(at.join("nothing-written"), "read-only").unwrap();
        restic.locks.lock().unwrap().clear();
        for with_input in [false, true] {
            let ran = async {
                if with_input {
                    let args = words("backup --stdin --stdin-filename=a");
                    return restic.run_input(&repo, &args, b"a".to_vec(), &never).await;
                }
                restic.run(&repo, &backup, None, None, None, false, &never).await
            };
            let ran = tokio::time::timeout(std::time::Duration::from_secs(20), ran).await;
            let err = ran.expect("it is told at once").unwrap_err();
            assert_eq!(err.code, STORAGE_READ_ONLY);
            assert!(err.text.contains("read-only file system"), "{}", err.text);
        }
        assert_eq!(restic.lock_known(&repo.url), Some(false));

        // Copied from there all the same; and not to there, whatever is known of it.
        let args = words("copy --tag=x");
        let ran = restic
            .run(&copy, &args, None, None, Some(&repo), false, &never)
            .await
            .unwrap();
        assert_eq!(
            (ran.exit_code, last()),
            (EXIT_OK, "copy --no-lock --tag=x".into()),
            "{}",
            ran.error_text()
        );
        assert_eq!(restic.lock_known(&copy.url), Some(true));
        let ran = restic.run(&repo, &args, None, None, Some(&copy), false, &never).await;
        assert_eq!(
            (ran.unwrap_err().code.as_str(), last()),
            (STORAGE_READ_ONLY, "copy --tag=x".into())
        );

        // A dump whose hash is taken cannot be made again: it is looked at before.
        restic.locks.lock().unwrap().clear();
        let dump = [
            words("dump -- latest"),
            vec![docs.join("letter").to_string_lossy().into_owned()],
        ]
        .concat();
        assert_eq!(restic.dump_hash(&repo, &dump, None, &never).await.unwrap().0, 8);
    }

    /// What restic says while its output is taken as it comes keeps nobody waiting, however much it is, and its last words
    /// are kept: why it failed.
    #[tokio::test]
    async fn the_last_words_of_a_stream_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, _) = fake_restic(dir.path());
        let repo = target(&dir.path().join("repo").to_string_lossy());
        let many: Vec<String> = (0..60_000).map(|n| format!("word {n}")).collect();
        let words = format!("{}\nFatal: the server went away", many.join("\n"));
        std::fs::write(dir.path().join("says-dump"), &words).unwrap();
        let args = ["dump", "--", "latest", "/a"].map(str::to_string);
        let never = CancellationToken::new();
        let read = tokio::time::timeout(Duration::from_secs(20), restic.read(&repo, &args, &never)).await;
        let mut read = read.expect("nobody waits").unwrap();
        let mut all = Vec::new();
        assert_eq!(read.stdout.read_to_end(&mut all).await.unwrap(), 0);
        assert_eq!(read.running.wait().await.unwrap().code(), Some(1));
        let said = String::from_utf8(read.said.await.unwrap()).unwrap();
        assert!(said.len() <= 2 * SAID_KEPT, "{}", said.len());
        // The first line that is kept may be cut.
        let kept: Vec<&str> = said.lines().skip(1).collect();
        let (why, before) = kept.split_last().unwrap();
        assert_eq!(*why, "Fatal: the server went away");
        assert!(before.len() > 1_000 && many.ends_with(&before.iter().map(ToString::to_string).collect::<Vec<_>>()));
    }

    #[tokio::test]
    async fn runs_the_fake() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, log) = fake_restic(dir.path());
        let repo = target(&dir.path().join("repo").to_string_lossy());
        let never = CancellationToken::new();
        assert_eq!(restic.version().await.unwrap(), "0.18.0");
        let missing = restic
            .run(&repo, &["cat".into(), "config".into()], None, None, None, true, &never)
            .await
            .unwrap();
        assert_eq!(missing.exit_code, EXIT_NO_REPO);
        let init = restic
            .run(&repo, &["init".into()], None, None, None, false, &never)
            .await
            .unwrap();
        assert_eq!(init.exit_code, EXIT_OK);
        // No shell between QuickRest and restic: what a shell would run is only words.
        let touched = dir.path().join("touched");
        let file = touched.to_string_lossy().into_owned();
        let words: Vec<String> = vec![
            "snapshots".into(),
            format!("x; touch {file}"),
            "&&".into(),
            "touch".into(),
            file.clone(),
            format!("$(touch {file})"),
            format!("`touch {file}`"),
            format!("| touch {file}"),
        ];
        restic.run(&repo, &words, None, None, None, false, &never).await.unwrap();
        assert!(!touched.exists(), "a word ran as a command");
        let config = restic.json(&repo, &["cat", "config"], &never).await.unwrap();
        assert!(config.get("id").is_some());
        let source = dir.path().join("src");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a.txt"), "hello").unwrap();
        let mut objects = Vec::new();
        let mut texts = Vec::new();
        let mut on_json = |v: &Value| objects.push(v.clone());
        let mut on_text = |t: &str| texts.push(t.to_string());
        let args = vec![
            "backup".to_string(),
            "--json".into(),
            "--".into(),
            source.to_string_lossy().into_owned(),
        ];
        let outcome = restic
            .run(&repo, &args, Some(&mut on_json), Some(&mut on_text), None, false, &never)
            .await
            .unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK);
        assert!(objects.iter().any(|o| o["message_type"] == "summary"));
        assert!(log.lock().unwrap().iter().all(|l| !l.contains("secret-password")));
        let wrong = Target {
            password: "wrong-password".into(),
            ..repo.clone()
        };
        let err = restic.json(&wrong, &["snapshots"], &never).await.unwrap_err();
        assert_eq!(err.code, "repo_wrong_password");
        assert!(!err.text.contains("wrong-password"), "{}", err.text);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = restic.json(&repo, &["snapshots"], &cancel).await.unwrap_err();
        assert!(err.is_cancelled());
        let absent = Restic::new("/nonexistent/restic", BTreeMap::new(), Arc::new(|_: &str| {}));
        assert_eq!(
            absent.json(&repo, &["snapshots"], &never).await.unwrap_err().code,
            "restic_missing"
        );
        assert_eq!(absent.version().await.unwrap_err().code, "restic_missing");
    }

    /// The password of a REST server is written as a folder is called: the folder and its files keep
    /// their names, or they could not be opened, restored and tested; the log hides it.
    #[tokio::test]
    async fn names_of_files_keep_what_a_secret_says() {
        let dir = tempfile::tempdir().unwrap();
        let (restic, log) = fake_restic(dir.path());
        let mut repo = target(&dir.path().join("repo").to_string_lossy());
        repo.env.insert(REST_ENV[1].into(), "photos".into());
        let never = CancellationToken::new();
        let source = dir.path().join("photos");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("old photos.txt"), "hello").unwrap();
        let folder = source.to_string_lossy().into_owned();
        let words = |list: &[&str]| list.iter().map(|word| (*word).to_string()).collect::<Vec<String>>();
        for args in [words(&["init"]), words(&["backup", "--json", "--", &folder])] {
            let outcome = restic.run(&repo, &args, None, None, None, false, &never).await.unwrap();
            assert_eq!(outcome.exit_code, EXIT_OK, "{:?}", outcome.stderr);
        }
        let mut seen = Vec::new();
        let mut on_json = |node: &Value| seen.push(node["path"].as_str().unwrap_or_default().to_string());
        let args = words(&["ls", "--json", "--", "latest", &folder]);
        let listed = restic.run(&repo, &args, Some(&mut on_json), None, None, false, &never).await;
        assert_eq!(listed.unwrap().exit_code, EXIT_OK);
        assert!(seen.contains(&folder), "{seen:?}");
        assert!(seen.contains(&format!("{folder}/old photos.txt")), "{seen:?}");
        let log = log.lock().unwrap();
        assert!(!log.is_empty() && log.iter().all(|line| !line.contains("photos")), "{log:?}");
    }

    /// What restic writes on its two streams comes whole, however it is cut on the way: half an
    /// object on stdout, a line on stderr, the other half. The words of an error are redacted.
    #[tokio::test]
    async fn a_line_cut_by_one_of_the_other_stream_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("restic");
        let said = r#"#!/bin/sh
printf '{"message_type":"summary","files_'
sleep 0.3
echo "a warning" >&2
sleep 0.3
echo 'new":3}'
echo '{"message_type":"error","error":{"message":"no way to secret-password"},"item":"/a"}'
echo 'words with secret-password'
"#;
        crate::procs::tests::program(&script, said);
        let restic = Restic::new(&script.to_string_lossy(), BTreeMap::new(), Arc::new(|_: &str| {}));
        let mut objects = Vec::new();
        let mut texts = Vec::new();
        let mut on_json = |value: &Value| objects.push(value.clone());
        let mut on_text = |text: &str| texts.push(text.to_string());
        let never = CancellationToken::new();
        let ran = restic
            .run(
                &target("/r"),
                &[],
                Some(&mut on_json),
                Some(&mut on_text),
                None,
                false,
                &never,
            )
            .await;
        assert_eq!(ran.unwrap().stderr, vec!["a warning"]);
        assert_eq!(objects.len(), 2, "{objects:?} {texts:?}");
        assert_eq!(objects[0], serde_json::json!({"message_type": "summary", "files_new": 3}));
        assert_eq!(objects[1]["error"]["message"], "no way to ***");
        assert_eq!(texts, vec!["a warning", "words with ***"]);
    }

    /// No room left, as each kind of storage says it: the storage is full, unless it is a file that restic
    /// makes on this machine. A limit of requests, or a refusal, is not that.
    #[test]
    fn no_room_left_has_a_code() {
        let id = "0a".repeat(32);
        for (said, code) in [
            (
                "Save(<data/aa>) failed: write /repo/data/64/aa-tmp-596: no space left on device\nFatal: unable to save snapshot",
                "storage_full",
            ),
            (
                "Fatal: unable to save snapshot: sftp: no space left on device",
                "storage_full",
            ),
            ("write /srv/aa-restic-temp-9f: disk quota exceeded", "storage_full"),
            ("unexpected HTTP response (507): 507 Insufficient Storage", "storage_full"),
            (
                "rclone: googleapi: Error 403: The user's Drive storage quota has been exceeded., storageQuotaExceeded",
                "storage_full",
            ),
            ("rclone: quotaLimitReached: Insufficient space available", "storage_full"),
            ("rclone: upload failed: path/insufficient_space/..", "storage_full"),
            ("rclone: storage cap exceeded: 403 storage_cap_exceeded", "storage_full"),
            (
                "XMinioStorageFull: Storage backend has reached its minimum free drive threshold.",
                "storage_full",
            ),
            ("rclone: error 2008: User is over quota.", "storage_full"),
            (
                "rclone: response error: An operation failed because the disk was full.",
                "storage_full",
            ),
            (
                "write /var/lib/quickrest/tmp/restic-temp-pack-12: no space left on device",
                "machine_full",
            ),
            (
                "unable to open cache: write /c/cache/CACHEDIR.TAG: no space left on device",
                "machine_full",
            ),
            (
                &format!("Copy: write /c/{id}/index/ab/tmp-12: no space left on device"),
                "machine_full",
            ),
            (&format!("mkdir /c/{id}/data: no space left on device"), "machine_full"),
            (
                "rclone: Failed to save config: open /c/rclone/rclone.conf12: no space left on device",
                "machine_full",
            ),
            // A pack is named as a repository is, and so is a volume of Docker: neither is the cache.
            (
                &format!("write /repo/data/ab/{id}-tmp-12: no space left on device"),
                "storage_full",
            ),
            (
                &format!("write /v/{id}/_data/index/x: no space left on device"),
                "storage_full",
            ),
            (
                "rclone: googleapi: Error 403: User rate limit exceeded., userRateLimitExceeded",
                "x",
            ),
            (
                "rclone: Quota exceeded for quota metric 'Queries' and limit 'Queries per minute'",
                "x",
            ),
            ("open /repo/locks/aa-tmp: permission denied", "x"),
            ("", "x"),
        ] {
            assert_eq!(code_of(1, said, "x"), code, "{said}");
            assert_eq!(is_full(said), code != "x", "{said}");
        }
    }

    /// What restic cannot read it tells on stderr, with --json too: that is an object like the others,
    /// the name of the file as it is and what is said of it redacted. Any other line there is words.
    #[tokio::test]
    async fn the_errors_of_files_are_objects() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("restic");
        let said = r#"#!/bin/sh
{
echo '{"message_type":"error","error":{"message":"open /srv/a: permission denied"},"during":"scan","item":"/srv/a"}'
echo '{"message_type":"error","error":{"message":"open /srv/a: permission denied"},"during":"archival","item":"/srv/a"}'
echo '{"message_type":"error","error":{"message":"no way to secret-password"},"during":"archival","item":"/secret-password"}'
echo '{"message_type":"error","message":"of no file"}'
echo '{"message_type":"exit_error","code":3,"message":"Warning: at least one source file could not be read"}'
echo 'words with secret-password'
} >&2
exit 3
"#;
        crate::procs::tests::program(&script, said);
        let restic = Restic::new(&script.to_string_lossy(), BTreeMap::new(), Arc::new(|_: &str| {}));
        let never = CancellationToken::new();
        let (mut objects, mut texts) = (Vec::new(), Vec::new());
        let mut on_json = |value: &Value| objects.push(value.clone());
        let mut on_text = |text: &str| texts.push(text.to_string());
        let ran = restic
            .run(
                &target("/r"),
                &[],
                Some(&mut on_json),
                Some(&mut on_text),
                None,
                false,
                &never,
            )
            .await
            .unwrap();
        assert_eq!((ran.exit_code, ran.stderr.len()), (EXIT_INCOMPLETE, 6));
        let files: Vec<Option<FileError>> = objects.iter().map(FileError::of).collect();
        let error = |item: &str, why: &str| {
            Some(FileError {
                item: item.into(),
                why: why.into(),
            })
        };
        // What the look in advance found is told again by the backup.
        assert_eq!(
            files,
            [
                None,
                error("/srv/a", "permission denied"),
                error("/secret-password", "no way to ***")
            ]
        );
        let rest = [
            r#"{"message_type":"error","message":"of no file"}"#,
            "Warning: at least one source file could not be read",
            "words with ***",
        ];
        assert_eq!(texts, rest);
        // Nobody to hand the objects to: words, all of them.
        texts.clear();
        let mut on_text = |text: &str| texts.push(text.to_string());
        restic
            .run(&target("/r"), &[], None, Some(&mut on_text), None, false, &never)
            .await
            .unwrap();
        assert_eq!(
            texts[..3],
            [
                "open /srv/a: permission denied",
                "open /srv/a: permission denied",
                "no way to ***"
            ]
        );
        // Another object, and an error without a path or without words.
        assert_eq!(FileError::of(&serde_json::json!({"message_type": "status"})), None);
        let bare = serde_json::json!({"message_type": "error", "error": {"message": "a: b"}, "item": ""});
        assert_eq!(FileError::of(&bare), error("", "a: b"));
        assert_eq!(
            FileError::of(&serde_json::json!({"message_type": "error", "item": "/x"})),
            error("/x", "")
        );
        // One of a restore: the path in the backup, and where it was to go.
        let there = "open /restore/docs/a.txt: permission denied";
        let of_restore = serde_json::json!({"message_type": "error", "error": {"message": there}, "during": "restore", "item": "/docs/a.txt"});
        assert_eq!(FileError::of(&of_restore), error("/docs/a.txt", there));
    }

    #[tokio::test]
    async fn scans_what_a_backup_would_hold() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("sub/cache")).unwrap();
        std::fs::write(data.join("a.txt"), "12345").unwrap();
        std::fs::write(data.join("sub/b.log"), "123").unwrap();
        std::fs::write(data.join("sub/cache/c.bin"), "1234567").unwrap();
        let folder = data.to_string_lossy().into_owned();
        let (restic, lines) = fake_restic(dir.path());
        std::fs::write(dir.path().join("priorities"), "").unwrap();
        let args = |filters: &[&str]| -> Vec<String> {
            filters
                .iter()
                .map(|f| (*f).to_string())
                .chain(["--".to_string(), folder.clone(), format!("{folder}/gone")])
                .collect()
        };
        // Everything, then what the filters leave: counted, never read; a folder that is not there is told.
        let all = restic.scan(&args(&[]), Duration::from_secs(30)).await.unwrap();
        assert_eq!(all.folders.len(), 1);
        assert_eq!((all.folders[0].files, all.folders[0].dirs, all.folders[0].bytes), (3, 3, 15));
        assert_eq!((all.errors, all.unreadable.len(), all.truncated), (1, 1, false));
        assert!(all.unreadable[0].item.ends_with("/gone"));
        let some = restic
            .scan(&args(&["--exclude=cache", "--exclude=*.log"]), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(
            (some.folders[0].files, some.folders[0].dirs, some.folders[0].bytes),
            (1, 2, 5)
        );
        // At the lowest priority, the command line in the log.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("priorities")).unwrap(),
            "scan 19\nscan 19\n"
        );
        assert!(lines.lock().unwrap().iter().any(|l| l.starts_with("scan --exclude=cache ")));
        let apart = restic
            .scan(&args(&["--exclude=cache", "--apart=logs=*.log"]), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!((apart.folders[0].files, apart.folders[0].apart[0].files), (2, 1));
        assert_eq!(
            *lines.lock().unwrap().last().unwrap(),
            format!("scan --exclude=cache -- {folder} {folder}/gone")
        );
        // Out of time: what was counted until then, marked as cut.
        std::fs::write(dir.path().join("scan-slow"), "").unwrap();
        let cut = restic.scan(&args(&[]), Duration::from_millis(1500)).await.unwrap();
        assert!(cut.truncated);
        assert_eq!((cut.folders.len(), cut.folders[0].files), (1, 3));
        std::fs::remove_file(dir.path().join("scan-slow")).unwrap();
        // A program without scan (a plain restic).
        let mut env = restic.base_env.clone();
        env.insert("FAKE_RESTIC_FAIL".into(), "scan".into());
        let plain = Restic::new(&fake(), env, Arc::new(|_: &str| {}));
        let err = plain.scan(&args(&[]), Duration::from_secs(30)).await.unwrap_err();
        assert_eq!(err.code, "dry_run_unavailable");
    }

    /// What is on another disk than its folder is left out by the real engine when it stays on one, and the folder
    /// where it is is told, whether the folder that is counted is its own or not; else nothing is.
    async fn counts_one_disk(restic: &Restic) {
        let count = async |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let counted = restic.scan(&args, Duration::from_secs(30)).await.unwrap();
            (
                counted.other_disks,
                counted.folders.iter().map(|folder| folder.others).sum::<u64>(),
            )
        };
        // Of every machine, and never empty: it has ptmx.
        let pts = "/dev/pts".to_string();
        let (told, less) = count(&["--one-file-system", "--", "/dev"]).await;
        let (none, all) = count(&["--", "/dev"]).await;
        assert!(
            told.contains(&pts) && !told.contains(&"/dev".to_string()) && none.is_empty(),
            "{told:?} {none:?}"
        );
        assert!(less < all, "{less} of {all}");
        let (told, _) = count(&["--one-file-system", "--", "/dev", "/dev/pts"]).await;
        assert!(!told.contains(&pts), "{told:?}");
        let (told, _) = count(&["--one-file-system", "--exclude=/dev/pts", "--", "/dev"]).await;
        assert!(!told.contains(&pts), "{told:?}");
    }

    /// The groups of patterns counted apart by the real engine say what leaving out some of them
    /// leaves, as leaving them out does: whichever they are, one inside another too.
    async fn counts_apart(restic: &Restic, data: &Path) {
        let tree = data.join("tree");
        for (path, size) in [
            ("a/note.txt", 10),
            ("a/.cache/x.bin", 100),
            ("a/.cache/x.tmp", 1000),
            ("a/.cache/node_modules/m.js", 7),
            ("p/node_modules/lib/.cache/c", 70),
            ("p/node_modules/a.tmp", 700),
            ("p/.cachet/y", 3),
            ("w/.cargo/registry/src/l.rs", 13),
            ("w/.cargo/bin/tool", 17),
        ] {
            let file = tree.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, vec![b'x'; size]).unwrap();
        }
        let groups: [(&str, &[&str]); 3] = [
            ("caches", &["**/.cache", "**/__pycache__"]),
            ("packages", &["**/node_modules", "**/.cargo/registry"]),
            ("temporary", &["*.tmp"]),
        ];
        // The folder of a cache too: a folder that is asked for is taken, and what is in it matches.
        for folder in [tree.clone(), tree.join("a/.cache")] {
            let scan = |filters: Vec<String>| {
                let mut args = filters;
                args.extend(["--".to_string(), folder.to_string_lossy().into_owned()]);
                async move { restic.scan(&args, Duration::from_secs(60)).await.unwrap().folders.remove(0) }
            };
            let of = |flag: &str, chosen: usize| -> Vec<String> {
                let chosen = groups.iter().enumerate().filter(|(i, _)| chosen & (1 << i) != 0);
                chosen
                    .flat_map(|(_, (name, patterns))| patterns.iter().map(move |p| (name, p)))
                    .map(|(name, p)| {
                        if flag == "apart" {
                            format!("--apart={name}={p}")
                        } else {
                            format!("--exclude={p}")
                        }
                    })
                    .collect()
            };
            let all = scan(of("apart", 0b111)).await;
            for chosen in 0..8 {
                let left_out = |counted: &&Apart| {
                    let names = groups.iter().enumerate().filter(|(i, _)| chosen & (1 << i) != 0);
                    names
                        .into_iter()
                        .any(|(_, (name, _))| counted.names.iter().any(|n| n == name))
                };
                let gone: Vec<&Apart> = all.apart.iter().filter(left_out).collect();
                let real = scan(of("exclude", chosen)).await;
                assert_eq!(
                    (
                        all.files - gone.iter().map(|c| c.files).sum::<u64>(),
                        all.bytes - gone.iter().map(|c| c.bytes).sum::<u64>()
                    ),
                    (real.files, real.bytes),
                    "{} {chosen:03b}: {:?}",
                    folder.display(),
                    all.apart
                );
            }
        }
        // What the system makes up is an empty folder for a backup, and a file of it is not there.
        let place = |path: &str, closed: bool| {
            let path = tree.join(path).to_string_lossy().into_owned();
            format!("--exclude={}", crate::ground::MadeUp { path, closed }.pattern())
        };
        let count = async |filters: &[String]| {
            let args = [filters, &["--".to_string(), tree.to_string_lossy().into_owned()]].concat();
            let one = restic.scan(&args, Duration::from_secs(60)).await.unwrap().folders.remove(0);
            (one.files, one.dirs)
        };
        let (files, dirs) = count(&[]).await;
        let left = count(&[place("a/.cache", false), place("w/.cargo/bin/tool", true)]).await;
        assert_eq!(left, (files - 4, dirs - 1), "three files and a folder of one, and the other");
        // What makes no sense is refused, not counted as something else.
        for odd in ["--apart=caches", "--apart=caches=!x", "--apart=caches=["] {
            let args = [odd.to_string(), "--".into(), tree.to_string_lossy().into_owned()];
            assert!(restic.scan(&args, Duration::from_secs(60)).await.is_err(), "{odd}");
        }
        std::fs::remove_dir_all(tree).unwrap();
    }

    /// What the real engine says of a file and of a folder that it cannot read: each with its path and
    /// why, once by the backup. Not for root, who reads them.
    async fn unreadable(restic: &Restic, to: &Target, folder: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let _ = std::fs::create_dir_all(folder.join("inner"));
        for name in ["open.txt", "closed.txt"] {
            std::fs::write(folder.join(name), name).unwrap();
        }
        let closed = |mode: u32| {
            for name in ["closed.txt", "inner"] {
                std::fs::set_permissions(folder.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        closed(0);
        let (mut files, mut objects) = (Vec::new(), 0);
        let mut on_json = |line: &Value| {
            objects += usize::from(line["message_type"] == "error");
            files.extend(FileError::of(line));
        };
        let args = ["--json", "backup", &folder.to_string_lossy()].map(str::to_string);
        let mut texts = Vec::new();
        let mut on_text = |text: &str| texts.push(text.to_string());
        let never = CancellationToken::new();
        restic.json(to, &["init"], &never).await.unwrap();
        let ran = restic.run(to, &args, Some(&mut on_json), Some(&mut on_text), None, false, &never);
        assert_eq!(ran.await.unwrap().exit_code, EXIT_INCOMPLETE);
        closed(0o755);
        files.sort_by(|a, b| a.item.cmp(&b.item));
        let error = |name: &str| FileError {
            item: folder.join(name).to_string_lossy().into_owned(),
            why: "permission denied".into(),
        };
        assert_eq!(files, [error("closed.txt"), error("inner")]);
        assert!(objects > 2, "the look in advance tells of the folder too: {objects}");
        assert!(texts.iter().all(|text| !text.starts_with('{')), "{texts:?}");
    }

    /// The real restic opens a repository whose cache here was left half made, a restore's first step too;
    /// and it removes the cache that nothing used for more than 30 days, and that one alone.
    async fn opens_its_cache(restic: &Restic, to: &Target) {
        let cache = std::path::Path::new(&restic.base_env["RESTIC_CACHE_DIR"]);
        let folders = || std::fs::read_dir(cache).unwrap().map(|folder| folder.unwrap().path());
        let versions: Vec<_> = folders()
            .map(|folder| folder.join("version"))
            .filter(|v| v.exists())
            .collect();
        assert!(!versions.is_empty());
        let day = Duration::from_secs(24 * 3600);
        for (name, days) in [("0", 31), ("1", 29)] {
            std::fs::create_dir(cache.join(name.repeat(64))).unwrap();
            let folder = std::fs::File::open(cache.join(name.repeat(64))).unwrap();
            folder.set_modified(std::time::SystemTime::now() - day * days).unwrap();
        }
        for version in &versions {
            std::fs::write(version, "").unwrap();
        }
        let snapshots = restic.json(to, &["snapshots"], &CancellationToken::new()).await.unwrap();
        assert!(!snapshots.as_array().unwrap().is_empty());
        let there = ["0", "1"].map(|name| cache.join(name.repeat(64)).exists());
        assert_eq!(there, [false, true]);
        let id = restic.json(to, &["cat", "config"], &CancellationToken::new()).await.unwrap();
        let own = cache.join(id["id"].as_str().unwrap()).join("version");
        assert_eq!(std::fs::read_to_string(own).unwrap(), "1");
    }

    /// A file with holes, as the thin disk of a virtual machine, takes on the disk what it took before,
    /// restored anew and over one that is there; and it is the same.
    async fn a_thin_disk(restic: &Restic, to: &Target, dir: &Path) {
        use std::os::unix::fs::{FileExt as _, MetadataExt as _};
        let (data, back) = (dir.join("thin-data"), dir.join("thin-back"));
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&back).unwrap();
        let disk = std::fs::File::create(data.join("disk.img")).unwrap();
        disk.set_len(256 << 20).unwrap();
        disk.write_all_at(&crate::random::bytes(300_000), 100 << 20).unwrap();
        disk.sync_all().unwrap();
        let taken = |path: &Path| path.metadata().unwrap().blocks() * 512;
        if taken(&data.join("disk.img")) > 16 << 20 {
            return; // A filesystem without holes.
        }
        let never = CancellationToken::new();
        restic.json(to, &["init"], &never).await.unwrap();
        let at = data.to_string_lossy().into_owned();
        let run = crate::restoring::Run {
            target: back.to_string_lossy().into_owned(),
            subfolder: at.clone(),
            ..Default::default()
        };
        for args in [
            vec!["backup".to_string(), "--tag=qr-plan-p".into(), at],
            run.args("latest", "p", false),
        ] {
            let ran = restic.run(to, &args, None, None, None, false, &never).await.unwrap();
            assert_eq!(ran.exit_code, EXIT_OK, "{:?}", ran.stderr);
        }
        let restored = back.join("disk.img");
        assert!(taken(&restored) < 16 << 20, "{} bytes on the disk", taken(&restored));
        let same = std::process::Command::new("cmp")
            .arg(&restored)
            .arg(data.join("disk.img"))
            .status();
        assert!(same.unwrap().success());
    }

    /// Names that are not UTF-8, as old shares have them: the engine tells of them with U+FFFD, does not
    /// find them by that name, and a restore takes what was shown and nothing that looks like it.
    async fn named_otherwise(restic: &Restic, to: &Target, dir: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let name = |bytes: &'static [u8]| Path::new(std::ffi::OsStr::from_bytes(bytes)).to_path_buf();
        let (data, back) = (dir.join("named"), dir.join("named-back"));
        let (file, inner) = (name(b"caf\xe9.txt"), name(b"cart\xe8lla").join("in.txt"));
        std::fs::create_dir_all(data.join(&inner).parent().unwrap()).unwrap();
        std::fs::create_dir(&back).unwrap();
        for one in [&file, &inner, &name(b"cafe.txt"), &name("caf\u{e9}.txt".as_bytes())] {
            std::fs::write(data.join(one), "x").unwrap();
        }
        let never = CancellationToken::new();
        let at = data.to_string_lossy().into_owned();
        restic.json(to, &["init"], &never).await.unwrap();
        for args in [
            vec!["backup".to_string(), "--tag=qr-plan-p".into(), at.clone()],
            vec![
                "ls".into(),
                "--json".into(),
                "--recursive".into(),
                "latest".into(),
                at.clone(),
            ],
        ] {
            let ran = restic.run(to, &args, None, None, None, true, &never).await.unwrap();
            assert_eq!(ran.exit_code, EXIT_OK, "{:?}", ran.stderr);
            if args[0] == "ls" {
                let told = String::from_utf8(ran.stdout).unwrap();
                let shown = format!("\"path\":\"{at}/cart\u{fffd}lla/in.txt\"").replace('\u{fffd}', "\\ufffd");
                assert!(
                    told.contains(&shown) || told.contains(&shown.replace("\\ufffd", "\u{fffd}")),
                    "{told}"
                );
            }
        }
        let shown = [format!("{at}/caf\u{fffd}.txt"), format!("{at}/cart\u{fffd}lla/in.txt")];
        let dump = ["dump".to_string(), "latest".into(), shown[0].clone()];
        let err = restic.dump_hash(to, &dump, None, &never).await.unwrap_err();
        assert!(err.text.contains(NOT_IN_SNAPSHOT), "{err}");
        let asked = serde_json::json!({"snapshot": "latest", "paths": shown, "root": back, "name": "r"});
        let asked = crate::restoring::Request::parse(&asked).unwrap();
        let roots = crate::config::Roots {
            restore: vec![back.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let runs = crate::restoring::runs(&asked, None, &roots, &[], true).unwrap();
        let args = runs[0].args("latest", "p", false);
        let ran = restic.run(to, &args, None, None, None, false, &never).await.unwrap();
        assert_eq!(ran.exit_code, EXIT_OK, "{:?}", ran.stderr);
        let there = back.join("r").join(at.trim_start_matches('/'));
        let mut found: Vec<_> = std::fs::read_dir(&there)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        found.sort();
        assert_eq!(found, [file.as_os_str(), inner.parent().unwrap().as_os_str()]);
        assert!(there.join(&inner).is_file());
    }

    /// What the backup of a FAT asks the real engine for (ground::unnumbered): a file that is only another
    /// one by its number is not read again, as it is otherwise; one written since is.
    async fn not_by_number(restic: &Restic, dir: &std::path::Path) {
        let (card, never) = (dir.join("card"), CancellationToken::new());
        let (file, other) = (card.join("photo.jpg"), dir.join("other"));
        std::fs::create_dir(&card).unwrap();
        std::fs::write(&file, "first").unwrap();
        let to = target(&dir.join("card-repo").to_string_lossy());
        restic.json(&to, &["init"], &never).await.unwrap();
        let backup = async |more: &[&str]| {
            let mut found = Value::Null;
            let mut on_json = |line: &Value| {
                if line["message_type"] == "summary" {
                    found = line.clone();
                }
            };
            let mut args: Vec<String> = ["backup", "--json"].iter().chain(more).map(ToString::to_string).collect();
            args.push(card.to_string_lossy().into_owned());
            let ran = restic.run(&to, &args, Some(&mut on_json), None, None, false, &never);
            assert_eq!(ran.await.unwrap().exit_code, EXIT_OK);
            ["files_new", "files_changed", "files_unmodified"].map(|key| found[key].as_u64().unwrap())
        };
        // The same file with another number, as after another mount.
        let mounted_again = || {
            let written = std::fs::metadata(&file).unwrap().modified().unwrap();
            std::fs::copy(&file, &other).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&other)
                .unwrap()
                .set_modified(written)
                .unwrap();
            std::fs::rename(&other, &file).unwrap();
        };
        assert_eq!(backup(&[]).await, [1, 0, 0]);
        mounted_again();
        assert_eq!(backup(&["--ignore-inode"]).await, [0, 0, 1]);
        mounted_again();
        assert_eq!(backup(&[]).await, [0, 1, 0]);
        std::fs::write(&file, "other").unwrap();
        assert_eq!(backup(&["--ignore-inode"]).await, [0, 1, 0]);
    }

    /// How much restic has under way to a storage at once: by its connections and the size of its packs.
    #[test]
    fn under_way_at_once() {
        let of = |url: &str, options: &[&str], pack_size: i64| {
            let options = options.iter().map(|option| (*option).to_string()).collect();
            let to = Target {
                options,
                pack_size,
                ..target(url)
            };
            to.under_way() >> 20
        };
        assert_eq!((of("/r", &[], 0), of("rest:https://nas.lan/r", &[], 0)), (32, 80));
        assert_eq!((of("rclone:box:r", &[], 0), of("rclone:box:r", &[], 128)), (80, 640));
        assert_eq!(of("rclone:box:r", &["x=1", "rclone.connections=8"], 128), 1024);
        assert_eq!(of("/r", &["local.connections=4"], 4), 16);
    }

    /// Rclone is asked how much it carries by what says how fast it goes, where one alone would say it.
    #[test]
    fn when_rclone_tells() {
        let (cloud, disk) = (target("rclone:box:r"), target("/r"));
        for command in ["backup", "restore"] {
            assert!(
                rclone_tells(command, &cloud, None) && !rclone_tells(command, &disk, None),
                "{command}"
            );
        }
        assert!(rclone_tells("copy", &cloud, Some(&disk)) && rclone_tells("copy", &disk, Some(&cloud)));
        assert!(!rclone_tells("copy", &cloud, Some(&cloud)) && !rclone_tells("copy", &disk, Some(&disk)));
        assert!(!rclone_tells("snapshots", &cloud, None) && !rclone_tells("prune", &cloud, None));
    }

    /// The engine's own rclone says how much it carries while restic backs up through it, in the words that rclone::carried
    /// knows, and none of them is in the log. Skipped as real_engine is.
    #[tokio::test]
    async fn real_engine_says_how_much_it_carries() {
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::create_dir(folder("data")).unwrap();
        let mut noise = vec![0; 6 << 20];
        getrandom::fill(&mut noise).unwrap();
        std::fs::write(dir.path().join("data/noise"), noise).unwrap();
        std::fs::write(folder("rclone.conf"), "[box]\ntype = local\n").unwrap();
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
            ("RCLONE_CONFIG", folder("rclone.conf")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into();
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        let (mut to, never) = (target(&format!("rclone:box:{}", folder("remote"))), CancellationToken::new());
        restic.json(&to, &["init"], &never).await.unwrap();
        // Six seconds, at a MiB a second.
        (to.bwlimit, to.pack_size) = ("1M".into(), 4);
        let args = ["--json".to_string(), "backup".into(), folder("data")];
        let (mut speeds, mut texts) = (Vec::new(), Vec::new());
        let mut on_json = |line: &Value| {
            if line["message_type"] == rclone::CARRIED {
                speeds.push(line["bytes_per_second"].as_u64().unwrap());
            }
        };
        let mut on_text = |text: &str| texts.push(text.to_string());
        let ran = restic
            .run(&to, &args, Some(&mut on_json), Some(&mut on_text), None, false, &never)
            .await
            .unwrap();
        assert_eq!((ran.exit_code, ran.stderr.len(), texts.len()), (EXIT_OK, 0, 0), "{texts:?}");
        let near = |speed: &u64| (300_000..4_000_000).contains(speed);
        assert!(speeds.len() >= 2 && speeds.iter().any(near), "{speeds:?}");
    }

    /// A storage that refuses some requests is asked again by the engine's rclone: each new try is in the extended log of the
    /// operation, and each request too where that is asked for; the other log has nothing of either. Skipped as real_engine is.
    #[tokio::test]
    async fn real_engine_says_each_new_try() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        // A server that is asked too much three times, and then has nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let place = listener.local_addr().unwrap();
        let busy = Arc::new(std::sync::atomic::AtomicI64::new(3));
        let left = Arc::clone(&busy);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (mut head, mut byte) = (Vec::new(), [0_u8]);
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).await.is_ok_and(|read| read > 0) {
                    head.extend(byte);
                }
                let refused = left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) > 0;
                let status = if refused { "429 Too Many Requests" } else { "404 Not Found" };
                let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        let conf = format!("[box]\ntype = webdav\nurl = http://{place}/\nvendor = other\n");
        std::fs::write(folder("rclone.conf"), conf).unwrap();
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
            ("RCLONE_CONFIG", folder("rclone.conf")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into();
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        let (book, problem) = steps::Book::open(&dir.path().join("steps.db"));
        assert_eq!(problem, None);
        for (op, detailed) in [(1, false), (2, true)] {
            busy.store(3, std::sync::atomic::Ordering::SeqCst);
            let (mut texts, never) = (Vec::new(), CancellationToken::new());
            let mut on_text = |text: &str| texts.push(text.to_string());
            let (to, args) = (target("rclone:box:r"), ["snapshots".to_string()]);
            let run = restic.run(&to, &args, None, Some(&mut on_text), None, false, &never);
            let ran = steps::of(book.of(op, detailed), run).await.unwrap();
            assert_eq!(ran.exit_code, EXIT_NO_REPO, "{texts:?}");
            assert!(
                !texts.iter().any(|text| text.contains("DEBUG") || text.contains("retry")),
                "{texts:?}"
            );
            let told = steps::tests::told(&book, op);
            let of_rclone = |level: &str| {
                let one = |(source, of, text): &(String, &str, String)| {
                    (source == SOURCE_RCLONE && *of == level).then(|| text.clone())
                };
                told.iter().filter_map(one).collect::<Vec<_>>()
            };
            let tries = of_rclone("warning");
            let tried = tries.iter().filter(|text| text.contains("low level retry"));
            assert_eq!(tried.filter(|text| text.contains("429")).count(), 3, "{told:?}");
            assert_eq!(of_rclone("detail").is_empty(), !detailed, "{told:?}");
            assert!(
                !told.iter().any(|(.., text)| text.contains("environment variable")),
                "{told:?}"
            );
        }
    }

    /// The real restic says how far a copy, a check and a prune are, once a second, in the words that crate::counts knows;
    /// of what a copy has already it says nothing that is told. Skipped as real_engine is.
    #[tokio::test]
    async fn real_engine_says_how_far_it_is() {
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into_iter().collect();
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        let never = CancellationToken::new();
        let words = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        let (from, mut to) = (target(&folder("counts-from")), target(&folder("counts-to")));
        for repo in [&from, &to] {
            restic.json(repo, &["init"], &never).await.unwrap();
        }
        let big = dir.path().join("big");
        std::fs::create_dir(&big).unwrap();
        std::fs::write(big.join("random"), crate::random::bytes(4 << 20)).unwrap();
        let backup = [words("backup --json --tag=x --"), vec![big.to_string_lossy().into_owned()]].concat();
        let made = restic.run(&from, &backup, None, None, None, false, &never).await.unwrap();
        assert_eq!(made.exit_code, EXIT_OK, "{}", made.error_text());
        // It counts the packs that it reads: some seconds of that, for a line or two in the middle.
        to.limit_download = 1024;
        let run = async |repo: &Target, line: &str, source: Option<&Target>| {
            let (mut counts, mut texts) = (Vec::new(), Vec::new());
            let mut on_json = |count: &Value| counts.push(count.clone());
            let mut on_text = |text: &str| texts.push(text.to_string());
            let args = words(line);
            let ran = restic.run(repo, &args, Some(&mut on_json), Some(&mut on_text), source, false, &never);
            let ran = ran.await.unwrap();
            assert_eq!(ran.exit_code, EXIT_OK, "{line}: {}", ran.error_text());
            (counts, texts)
        };
        let (counts, texts) = run(&to, "copy --verbose --tag=x", Some(&from)).await;
        to.limit_download = 0;
        let packs: Vec<&Value> = counts.iter().filter(|count| count["what"] == "packs copied").collect();
        let last = packs.last().expect("it counts packs");
        assert!(last["done"] == last["total"] && last["done"].as_u64() > Some(0), "{counts:?}");
        assert!(
            last["bytes"]
                .as_u64()
                .is_some_and(|bytes| (4 << 20..5 << 20).contains(&bytes)),
            "{counts:?}"
        );
        assert!(
            packs.iter().any(|count| count["done"].as_u64() < count["total"].as_u64()),
            "{counts:?}"
        );
        assert_eq!(counts.last().unwrap()["message_type"], "counted", "{counts:?}");
        assert_eq!(
            texts.iter().filter(|text| text.contains("packs copied")).count(),
            1,
            "{texts:?}"
        );
        let (counts, texts) = run(&to, "copy --verbose --tag=x", Some(&from)).await;
        assert!(
            counts.is_empty() && texts.is_empty(),
            "it is there already: {counts:?} {texts:?}"
        );
        for (line, wanted) in [
            ("check --read-data", &["snapshots", "packs"][..]),
            ("prune", &["snapshots", "packs processed"]),
            ("forget --tag=x --keep-last=1 --prune", &[]),
        ] {
            let (counts, texts) = run(&to, line, None).await;
            for what in wanted {
                let all = |count: &Value| count["what"] == *what && count["done"] == count["total"];
                assert!(counts.iter().any(all), "{line}, {what}: {counts:?} {texts:?}");
            }
            // Every line that looks like a count is one, or this restic counts in other words.
            let counted = texts.iter().filter(|text| text.starts_with('[')).count();
            assert_eq!(
                counted,
                counts.iter().filter(|count| count["message_type"] == "counted").count(),
                "{texts:?}"
            );
        }
    }

    /// With one damaged file of the index, of the keys, of the snapshots, or the one of the configuration, the real restic
    /// begins no backup, and says it in the words that the codes go by: also of one with nothing in it, as after a power cut.
    /// Skipped as real_engine is.
    #[tokio::test]
    async fn real_engine_names_the_damaged_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into();
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        let (to, never) = (target(&folder("repo")), CancellationToken::new());
        std::fs::create_dir(folder("data")).unwrap();
        std::fs::write(folder("data/a.txt"), "hello").unwrap();
        let run = async |args: &[&str]| {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            let _ = std::fs::remove_dir_all(folder("cache"));
            let ran = restic.run(&to, &args, None, None, None, false, &never).await.unwrap();
            if ran.exit_code == EXIT_OK {
                String::new()
            } else {
                ran.code("?")
            }
        };
        let data = folder("data");
        for args in [&["init"][..], &["backup", &data]] {
            assert_eq!(run(args).await, "");
        }
        for (place, code) in [
            ("repo/index", "index_damaged"),
            ("repo/keys", "key_damaged"),
            ("repo/snapshots", SNAPSHOT_DAMAGED),
            ("repo", "repo_config_damaged"),
        ] {
            let mut files = std::fs::read_dir(folder(place)).unwrap().map(|one| one.unwrap().path());
            let file = files.find(|file| file.is_file()).unwrap();
            let whole = std::fs::read(&file).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let mut wrong = whole.clone();
            wrong[40] ^= 1;
            for damaged in [Vec::new(), wrong] {
                std::fs::write(&file, damaged).unwrap();
                assert_eq!(run(&["backup", &data]).await, code, "{place}");
            }
            std::fs::write(&file, whole).unwrap();
        }
        assert_eq!(run(&["check"]).await, "");
    }

    /// A plan is not saved with a pattern for which the real restic would refuse each of its backups: of all those that can
    /// be written with a few signs, it refuses none that is readable here. One that it finds wrong only when it comes to
    /// it, after a "*", it takes. Skipped as real_engine is.
    #[tokio::test]
    async fn real_engine_reads_what_is_readable() {
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into();
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        let (to, never) = (target(&folder("repo")), CancellationToken::new());
        restic.json(&to, &["init"], &never).await.unwrap();
        std::fs::create_dir(folder("data")).unwrap();
        let mut patterns = vec![String::new()];
        for from in [0, 1, 9, 73] {
            let longer = patterns[from..]
                .iter()
                .flat_map(|start| r"[]^-\*!a".chars().map(move |sign| format!("{start}{sign}")));
            patterns.extend(longer.collect::<Vec<_>>());
        }
        patterns.retain(|pattern| !pattern.is_empty());
        assert_eq!(patterns.len(), 8 + 64 + 512 + 4096);
        let mut args = vec!["backup".to_string(), "--dry-run".into()];
        args.extend(patterns.iter().map(|pattern| format!("--exclude={pattern}")));
        args.push(folder("data"));
        let mut refused = Vec::new();
        let mut on_text = |line: &str| refused.push(line.to_string());
        let ran = restic
            .run(&to, &args, None, Some(&mut on_text), None, false, &never)
            .await
            .unwrap();
        assert!(
            ran.exit_code != EXIT_OK && refused[0].ends_with("invalid pattern(s) provided:"),
            "{refused:?}"
        );
        let refused: std::collections::BTreeSet<&str> = refused[1..].iter().map(String::as_str).collect();
        assert!(refused.len() > 1000, "{}", refused.len());
        for pattern in &patterns {
            let taken = !refused.contains(pattern.as_str());
            let readable = crate::restoring::readable(pattern);
            assert!(readable == taken || (taken && pattern.contains('*')), "{pattern}");
        }
    }

    /// The real engine, when QUICKREST_TEST_ENGINE names one (engine/build.sh makes it): a
    /// backup to a local repository and to one through the engine's own rclone. Skipped otherwise.
    #[tokio::test]
    async fn real_engine() {
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("f.txt"), "content").unwrap();
        let conf = dir.path().join("rclone.conf");
        std::fs::write(&conf, "[box]\ntype = local\n").unwrap();
        let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let env: BTreeMap<String, String> = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", folder("home")),
            ("RESTIC_CACHE_DIR", folder("cache")),
            ("RCLONE_CONFIG", conf.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let rclone = crate::rclone::Rclone::new(&binary, env.clone(), conf.clone(), dir.path().join("known_hosts")).engine();
        assert!(rclone.version().await.unwrap().starts_with("v1."));
        let restic = Restic::new(&binary, env, Arc::new(|_: &str| {})).engine();
        assert!(restic.version().await.unwrap().starts_with("0."));
        // A dry run counts with restic's own scanner and filters: the file, less what is left out.
        std::fs::write(data.join("skipped.tmp"), "left out").unwrap();
        let scan_args = [
            "--exclude=*.tmp".to_string(),
            "--".into(),
            data.to_string_lossy().into_owned(),
        ];
        let scan = restic.scan(&scan_args, Duration::from_secs(60)).await.unwrap();
        assert_eq!((scan.folders[0].files, scan.folders[0].bytes, scan.errors), (1, 7, 0));
        assert_eq!(scan.folders[0].apart, []);
        counts_apart(&restic, &data).await;
        counts_one_disk(&restic).await;
        not_by_number(&restic, dir.path()).await;
        std::fs::remove_file(data.join("skipped.tmp")).unwrap();
        let cancel = CancellationToken::new();
        for url in [folder("local"), format!("rclone:box:{}", folder("remote"))] {
            let to = target(&url);
            restic.json(&to, &["init"], &cancel).await.unwrap();
            let mut summaries = 0;
            let mut on_json = |line: &Value| summaries += usize::from(line["message_type"] == "summary");
            let args = vec![
                "--json".to_string(),
                "backup".to_string(),
                data.to_string_lossy().into_owned(),
            ];
            let outcome = restic
                .run(&to, &args, Some(&mut on_json), None, None, false, &cancel)
                .await
                .unwrap();
            assert_eq!((outcome.exit_code, summaries), (EXIT_OK, 1), "{url}: {:?}", outcome.stderr);
            let snapshots = restic.json(&to, &["snapshots"], &cancel).await.unwrap();
            assert_eq!(snapshots.as_array().unwrap().len(), 1, "{url}");
            // A restore test compares restic's time of a file with the file's own.
            let ls = ["ls".to_string(), "--json".into(), "latest".into()];
            let listed = restic.run(&to, &ls, None, None, None, true, &cancel).await.unwrap();
            let text = String::from_utf8_lossy(&listed.stdout).into_owned();
            let node: Value = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .find(|n| n["name"] == "f.txt")
                .unwrap();
            let actual = std::fs::metadata(data.join("f.txt")).unwrap().modified().unwrap();
            assert!(crate::clock::same_instant(node["mtime"].as_str().unwrap(), actual), "{url}");
            let mut dump = DUMP.map(String::from).to_vec();
            dump.extend(["--".into(), "latest".into(), node["path"].as_str().unwrap().to_string()]);
            let (size, hash) = restic.dump_hash(&to, &dump, None, &cancel).await.unwrap();
            assert_eq!(size, 7);
            assert_eq!(
                hex::encode(hash),
                "ed7002b439e9ac845f22357d822bac1444730fbdb6016d3ec9432297b9ec9f73"
            );
            // The start alone: "con", of "content". It leaves no lock behind.
            let (size, hash) = restic.dump_hash(&to, &dump, Some(3), &cancel).await.unwrap();
            let start = <sha2::Sha256 as sha2::Digest>::digest(&std::fs::read(data.join("f.txt")).unwrap()[..3]);
            assert_eq!((size, hash.as_slice()), (3, start.as_slice()));
            let locks = ["list".to_string(), "locks".into(), "--no-lock".into()];
            let locks = restic.run(&to, &locks, None, None, None, true, &cancel).await.unwrap();
            assert!(locks.stdout.iter().all(u8::is_ascii_whitespace), "{url}");
            // What the configuration's snapshots need: stdin, a tag filter, dump, forget by tag.
            let args: Vec<String> = ["backup", "--stdin", "--stdin-filename=c.json", "--tag=qr-config"]
                .map(str::to_string)
                .to_vec();
            let outcome = restic.run_input(&to, &args, b"{\"a\": 1}".to_vec(), &cancel).await.unwrap();
            assert_eq!(outcome.exit_code, EXIT_OK, "{url}: {:?}", outcome.stderr);
            let found = restic
                .json(&to, &["snapshots", "--tag=qr-config", "--latest=1"], &cancel)
                .await
                .unwrap();
            let id = found[0]["id"].as_str().unwrap().to_string();
            assert_eq!(found.as_array().unwrap().len(), 1);
            let dump = ["dump".to_string(), id, "/c.json".into()];
            let outcome = restic.run(&to, &dump, None, None, None, true, &cancel).await.unwrap();
            assert_eq!(outcome.stdout, b"{\"a\": 1}", "{url}: {:?}", outcome.stderr);
            // One that is not there, and the latest of a plan that has none: each has its code.
            let whole = "deadbeef".repeat(8);
            for (asked, code) in [
                (["ls", "--json", "deadbeef"], "snapshot_unknown"),
                (["ls", "--json", &whole], "snapshot_unknown"),
                (["ls", "--tag=qr-plan-none", "latest"], "no_snapshot"),
                (["restore", "--target=/nonexistent", "deadbeef"], "snapshot_unknown"),
                (["restore", "--target=/nonexistent", &whole], "snapshot_unknown"),
                (["restore", "--target=/nonexistent", "latest:/nowhere"], "restore_nothing"),
            ] {
                let failed = restic.json(&to, &asked, &cancel).await.unwrap_err();
                assert_eq!(failed.code, code, "{asked:?}: {failed:?}");
            }
            // "latest" with the plan's tag is not the configuration's snapshot.
            let ls = ["ls".to_string(), "--json".into(), "--tag=qr-config".into(), "latest".into()];
            let listed = restic.run(&to, &ls, None, None, None, true, &cancel).await.unwrap();
            assert!(String::from_utf8_lossy(&listed.stdout).contains("c.json"));
            let forget = ["forget", "--tag=qr-config", "--group-by=", "--keep-last=1"].map(str::to_string);
            let outcome = restic.run(&to, &forget, None, None, None, true, &cancel).await.unwrap();
            assert_eq!(outcome.exit_code, EXIT_OK, "{url}: {:?}", outcome.stderr);
            let key = dir.path().join("recovery-key");
            std::fs::write(&key, "recovery-key-1").unwrap();
            let add = [
                "key".to_string(),
                "add".into(),
                "--user=recovery".into(),
                format!("--new-password-file={}", key.display()),
            ];
            let outcome = restic.run(&to, &add, None, None, None, true, &cancel).await.unwrap();
            assert_eq!(outcome.exit_code, EXIT_OK, "{url}: {:?}", outcome.stderr);
            let mut by_recovery = to.clone();
            by_recovery.password = "recovery-key-1".into();
            restic.json(&by_recovery, &["snapshots"], &cancel).await.unwrap();
        }
        unreadable(&restic, &target(&folder("apart")), &dir.path().join("closed")).await;
        named_otherwise(&restic, &target(&folder("names")), dir.path()).await;
        a_thin_disk(&restic, &target(&folder("thin")), dir.path()).await;
        opens_its_cache(&restic, &target(&folder("local"))).await;
        // Read while another run holds the repository alone: restic waits, and what it says of
        // it is not in the file. The lock is that of a check stopped as soon as it is there.
        let (locks, to) = (dir.path().join("local/locks"), target(&folder("local")));
        let held = || {
            let files = std::fs::read_dir(&locks).unwrap().map(|file| file.unwrap().path());
            files.into_iter().find(|file| file.file_name().unwrap().len() == 64)
        };
        for _ in 0..100 {
            let mut check = std::process::Command::new(&binary)
                .args(["restic", "check", "--no-cache"])
                .env_clear()
                .envs([("RESTIC_REPOSITORY", &to.url), ("RESTIC_PASSWORD", &to.password)])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            while held().is_none() && check.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = check.kill();
            check.wait().unwrap();
            if held().is_some() {
                break;
            }
        }
        let lock = held().expect("a check stopped with its lock in place");
        let gone = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            std::fs::remove_file(lock).unwrap();
        });
        let (mut dump, started) = (DUMP.map(String::from).to_vec(), std::time::Instant::now());
        dump.extend([
            "--".into(),
            "latest".into(),
            data.join("f.txt").to_string_lossy().into_owned(),
        ]);
        dump.insert(2, format!("--path={}", data.display()));
        let outcome = restic.run(&to, &dump, None, None, None, true, &cancel).await.unwrap();
        assert_eq!(outcome.exit_code, EXIT_OK, "{:?}", outcome.stderr);
        assert!(started.elapsed() >= Duration::from_secs(2), "it did not wait");
        assert_eq!(outcome.stdout, std::fs::read(data.join("f.txt")).unwrap());
        gone.join().unwrap();
    }
}
