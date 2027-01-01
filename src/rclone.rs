//! rclone: write rclone.conf from the remotes of the configuration, and test a remote.
//!
//! restic reaches an "rclone:name:path" repository by starting rclone, which reads
//! rclone.conf (RCLONE_CONFIG in restic's environment). That file is quickrest's: it is
//! written whole from the configuration (config::Remote, the vault's secret values), root's,
//! mode 0600. Section names and option names come from fixed lists, and values are one
//! printable line each (config.rs), so none can open a section or add an option of its own.
//!
//! rclone refreshes OAuth tokens and writes the new one back into the file. A write of the
//! file keeps the token found there for a remote whose token was not changed in the page:
//! the vault's may be older, and an old refresh token can be refused.
//!
//! When the secrets at rest are sealed (sealing.rs), the file is encrypted the way rclone
//! itself does (`rclone config encryption`: XSalsa20-Poly1305, its key the SHA-256 of the
//! password), with a password derived from the data key and given to rclone and restic as
//! RCLONE_CONFIG_PASS: rclone reads it, and writes its refreshed tokens back encrypted.
//!
//! An sftp remote always has its server's key checked: against the keys of its storage
//! (rclone's host_keys option, see hostkeys.rs) when it has some, else against the known_hosts
//! of quickrest's home (known_hosts_file), as the installs from before the keys were kept in
//! the storage have it. With neither rclone would accept any host key, so one of the two is
//! always written, and pin_host_key (trust on first use) never is.
//!
//! A Jottacloud remote signs in with a single-use personal login token, which rclone takes
//! only in its own setup: jottacloud_login runs that setup in a file of its own, with the
//! token on stdin (never in a command line), and returns the OAuth token it got. Every
//! Jottacloud section gets configVersion 1, the version of that sign-in.
//!
//! A plan that backs up a folder of a storage has it brought into a local copy first
//! (sync_into): "rclone sync" one way only, from the remote into that copy, never back. rclone
//! deletes in the copy what the remote no longer has, after every transfer went well (its
//! default), so a failed run leaves the copy as complete as it was. What cannot be read there
//! stops nothing of the rest, and is told (Unread): then it goes through the folder once more
//! without that, for what was deleted there to go from the copy too (clear_away).
//!
//! While restic backs up, copies or restores through rclone, only rclone knows how fast that really goes: it is asked to
//! say it every other second (SAYS_HOW_FAST), and carried reads it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use base64::Engine as _;
use crypto_secretbox::aead::{Aead as _, KeyInit as _};
use jiff::Timestamp;
use nix::sys::signal::Signal;
use regex::Regex;
use serde_json::{Value, json};
use sha2::Digest as _;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::config::Remote;
use crate::consts::SOURCE_RCLONE;
use crate::procs::{Line, Lines, Running, new_session};
use crate::providers;
use crate::restic::{FileError, Redactor};
use crate::steps::{self, Level};
use crate::storage;

/// The variables that have rclone say how much it carries while it serves restic, in one line every other second.
pub const SAYS_HOW_FAST: [(&str, &str); 3] = [
    ("RCLONE_STATS", "2s"),
    ("RCLONE_STATS_LOG_LEVEL", "NOTICE"),
    ("RCLONE_STATS_ONE_LINE", "true"),
];
/// The variable that has rclone say all that it does while it serves restic: the new tries are among it (matters).
pub const SAYS_ALL: (&str, &str) = ("RCLONE_LOG_LEVEL", "DEBUG");
/// The commands of restic's during which it is asked to: those that say how fast they go.
pub const CARRYING: [&str; 3] = ["backup", "copy", "restore"];
/// The message_type of what it says, among those of restic's.
pub const CARRIED: &str = "carried";
/// The commands whose words have nothing secret: of any other only the name is said.
const PLAIN: [&str; 7] = ["about", "copy", "dedupe", "lsd", "lsf", "lsjson", "sync"];
/// The head of an encrypted rclone.conf, as rclone writes it.
const ENCRYPTED_HEAD: &str = "# Encrypted rclone configuration File\n\nRCLONE_ENCRYPT_V0:\n";
/// The mark of an encrypted rclone.conf's data.
const ENCRYPTED_MARK: &str = "RCLONE_ENCRYPT_V0:";
/// The bytes of a nonce of XSalsa20.
const XSALSA_NONCE: usize = 24;
/// A run of rclone takes at most this long.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// The code of one that took longer.
const TOO_LONG: &str = "rclone_timeout";
/// How long the test of a storage waits for its server to take the connection: one that
/// never answers (its packets dropped on the way) is said so in this long, not after
/// rclone's minute, which RUN_TIMEOUT would cut first. The limit of QuickRest's own
/// connections (reach::CONNECT_TIMEOUT).
pub(crate) const TEST_CONNECT_TIMEOUT: &str = "--contimeout=20s";
/// The password of an anonymous FTP login left without one: what FTP programs send there
/// (an address, by tradition), since some servers refuse an empty one.
const ANONYMOUS_PASSWORD: &str = "anonymous@";
/// What rclone says when it could not make the folder of a new repository, or the bucket it is in: nothing
/// was written there yet.
pub const NOT_MADE: &str = "Create repo failed to Mkdir";
/// The code of a folder that a login may not see (not_shown), the top of the storage more often than not.
pub const NOT_SHOWN: &str = "storage_not_shown";
/// The name of the OAuth token option.
pub const TOKEN: &str = "token";
/// The output of rclone kept at most.
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;
/// The page's option holding a Jottacloud personal login token: exchanged, never kept.
pub const LOGIN_TOKEN: &str = "login_token";
/// The rclone type that signs in with a login token.
pub const JOTTACLOUD: &str = "jottacloud";
/// The options a Jottacloud sign-in sets, kept from its section.
const LOGIN_KEPT: [&str; 3] = [TOKEN, "tokenURL", "client_id"];
/// The longest login token taken.
const LOGIN_TOKEN_LIMIT: usize = 8192;
/// How often a download reports its progress.
const STATS_EVERY: &str = "2s";
/// The longest line of a download's log read (longer ones are skipped).
const SYNC_LINE_LIMIT: usize = 256 * 1024;
/// The error lines of a download kept for its error message.
const SYNC_ERRORS_KEPT: usize = 10;
/// Two times of a file that are less than so many seconds from each other are the same: a disk with FAT keeps the even ones.
const SAME_TIME: i64 = 3;
/// A day, in seconds.
const DAY: i64 = 24 * 3600;
/// With a limit to the age of what is listed, which leaves nothing out, rclone asks for the times while it lists the folders,
/// several of them at once, and not one after the other once they are listed. An FTP server that does not have them in its
/// lists, as vsftpd, is asked for each file apart: ten thousand on a server that is far would take minutes at every backup.
const OF_ANY_AGE: &str = "--max-age=200y";
/// How many files of a listing are compared with those here at once.
const LOOKED_AT_ONCE: usize = 4096;
/// How many of the files that a download did not bring are kept by name; the others are counted.
const UNREAD_KEPT: usize = 1000;
/// The characters that mean something in a pattern of rclone's.
const OF_PATTERNS: [char; 7] = ['*', '?', '[', ']', '{', '}', '\\'];
/// What has rclone tell of what it leaves out of its listings without a word: the notebooks of OneNote, which nobody can
/// download from a OneDrive. They are among what a download did not bring, then.
const TELLS_ALL: [(&str, &str); 1] = [("RCLONE_ONEDRIVE_EXPOSE_ONENOTE_FILES", "true")];
/// What has it list a Google Drive folder by folder. It asks for many of them with one question otherwise, and may then lose
/// the error of a list that Google refused, or some of the folders: the list is short, or empty, and ends well (its defects
/// 10791 and 9810). A prune would take the snapshots that are not in it for gone, and delete what is theirs.
const BY_FOLDER: (&str, &str) = ("RCLONE_DISABLE", "ListR");
/// What has it ask an FTP server for its hidden files too (LIST -a): many leave them out of their lists, and say nothing.
const HIDDEN_TOO: (&str, &str) = ("RCLONE_FTP_FORCE_LIST_HIDDEN", "true");
/// The option of a storage that says so for good, or that it is not to be done.
const LIST_HIDDEN: &str = "force_list_hidden";
/// How rclone's message of a file that it could not bring begins, and that of a folder that it could not list.
const NOT_BROUGHT: [&str; 2] = ["Failed to copy: ", "error reading source directory: "];
/// What it says before the reason of the storage: it is what a file that cannot be read has in any case.
const NOT_OPENED: [&str; 2] = ["failed to open source object: ", "open file failed: "];
/// How an error of a file ends that names the copy here, and is of a name in the storage all the same: too long for a disk,
/// or that of a folder too.
const NAMED_SO: [&str; 4] = [
    ": file name too long",
    ": is a directory",
    ": not a directory",
    ": file exists",
];
/// How one begins that names it too, and is of a file that the storage does not give as it says it is.
const CORRUPTED: &str = "corrupted on transfer";
/// Its message of two with the same name in a folder, a file or a folder each, as Google Drive may have them: it brings the
/// first, and goes on as if that were all.
static TWICE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^Duplicate .+ found in source - ignoring$").expect("a valid pattern"));
/// Its message when it went through a folder and something was wrong: it does so again, or no more.
static AGAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Attempt \d+/\d+ failed with |^Can't retry any of the errors").expect("a valid pattern"));
/// What is said of the second.
const SAME_NAME: &str = "another one in the same folder has the same name";
/// The exit codes of a download with some files that did not come: an error of no kind of its own, a folder or a file that is
/// not there any more, one that may pass, one that would not with another try.
const SOME_LEFT: [i32; 5] = [1, 3, 4, 5, 6];

// ---------------------------
//   told_of
// ---------------------------
/// What rclone is told by a variable of every storage of a type, whoever starts it: QuickRest or restic.
#[must_use]
pub fn told_of(kind: &str) -> Option<(&'static str, &'static str)> {
    (kind == "drive").then_some(BY_FOLDER)
}

// ---------------------------
//   allows_twins
// ---------------------------
/// Whether a storage of a type lets two folders with one name be in the same place, and can put them together: rclone goes to
/// one of them alone.
#[must_use]
pub fn allows_twins(kind: &str) -> bool {
    ["drive", "gofile", "mega"].contains(&kind)
}

// ---------------------------
//   Bringing
// ---------------------------
/// A download: from where, into which folder, and how.
struct Bringing<'a> {
    /// The remote.
    remote: &'a Remote,
    /// Its folder, with the remote's name before it.
    from: &'a str,
    /// The folder here.
    dest: &'a Path,
    /// rclone's --bwlimit, "" for none.
    bwlimit: &'a str,
    /// Takes the secrets out of what is said.
    redact: &'a Redactor,
    /// What the backup leaves out, and is not missed.
    left_out: &'a (dyn Fn(&str) -> bool + Send + Sync),
    /// Whether the server is asked for what it hides (HIDDEN_TOO).
    hidden: bool,
    /// Stops it.
    cancel: &'a CancellationToken,
}

// ---------------------------
//   Bringing impl
// ---------------------------
impl Bringing<'_> {
    /// What rclone is told by variables.
    fn env(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        TELLS_ALL.into_iter().chain(self.hidden.then_some(HIDDEN_TOO))
    }
}

/// What there is in a folder of a storage, by its name: whether it is a folder, its size and its time.
type Entries = BTreeMap<String, (bool, i64, String)>;

// ---------------------------
//   Listed
// ---------------------------
/// A file as rclone lists it.
#[derive(Debug)]
struct Listed {
    /// Its path in the folder listed.
    path: String,
    /// Its size, -1 when it has none before it is read.
    size: i64,
    /// Its time.
    mod_time: Timestamp,
}

// ---------------------------
//   Listed impl
// ---------------------------
impl Listed {
    /// The one in a line of "rclone lsjson": an array of JSON, with one to a line.
    fn of(line: &str) -> Option<Self> {
        let one: Value = serde_json::from_str(line.trim().trim_end_matches(',')).ok()?;
        Some(Self {
            path: one["Path"].as_str()?.to_string(),
            size: one["Size"].as_i64()?,
            mod_time: one["ModTime"].as_str()?.parse().ok()?,
        })
    }

    /// Whether what is here of it, in dest, is as large and of another time. One that is of now, when the listing began, is of
    /// a service that has no time to tell; and one whose name is no path in dest is left alone. Blocking.
    fn is_other(&self, dest: &Path, began: Timestamp) -> bool {
        let inside = Path::new(&self.path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !inside || self.path.contains(['\n', '\r']) || apart(self.mod_time, began) < SAME_TIME || self.mod_time > began {
            return false;
        }
        std::fs::symlink_metadata(dest.join(&self.path)).is_ok_and(|here| {
            let time = here.modified().ok().and_then(|time| Timestamp::try_from(time).ok());
            here.is_file() && i64::try_from(here.len()) == Ok(self.size) && time.is_some_and(|time| !self.is_of(time))
        })
    }

    /// Whether it is of that time, as far as the service tells. Of what is older than half a year many an FTP server says the
    /// day alone, as ls does, and rclone takes it for the midnight of that day: each file there, when it gets so old, would be
    /// downloaded once more.
    fn is_of(&self, time: Timestamp) -> bool {
        let (here, there) = (time.as_second(), self.mod_time.as_second());
        let day_alone = there.rem_euclid(DAY) == 0;
        apart(time, self.mod_time) < SAME_TIME || day_alone && here.div_euclid(DAY) == there.div_euclid(DAY)
    }
}

/// How far two times are from each other, in seconds.
fn apart(one: Timestamp, other: Timestamp) -> i64 {
    (one.as_second() - other.as_second()).abs()
}

/// The statistics of a download with those of the one before it, of which it is the rest; null before the first.
fn with_those_before(stats: &Value, before: &Value) -> Value {
    let mut both = stats.clone();
    if before.is_null() {
        return both;
    }
    for key in [
        "bytes",
        "totalBytes",
        "transfers",
        "totalTransfers",
        "checks",
        "totalChecks",
        "deletes",
    ] {
        let sum = stats[key].as_u64().unwrap_or(0) + before[key].as_u64().unwrap_or(0);
        both[key] = json!(sum);
    }
    both
}

// ---------------------------
//   as_pattern
// ---------------------------
/// The pattern of rclone's, a line of its --exclude-from, that a path of a storage is and no other. What would end the line,
/// or be cut from its end, is any one character in it.
fn as_pattern(path: &str) -> String {
    let mut pattern = String::from("/");
    for (at, one) in path.char_indices() {
        let is_last = at + one.len_utf8() == path.len();
        if one.is_control() || is_last && one.is_whitespace() {
            pattern.push('?');
            continue;
        }
        if OF_PATTERNS.contains(&one) {
            pattern.push('\\');
        }
        pattern.push(one);
    }
    pattern
}

// ---------------------------
//   Unread
// ---------------------------
/// What a download did not bring while all the rest is here: files and folders of the storage that cannot be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unread {
    /// The first of them.
    pub items: Vec<FileError>,
    /// How many they are.
    pub count: u64,
    /// The first of all those that rclone ended with an error for, by their paths: also of what the backup leaves out, which
    /// is not missed. With one it deleted nothing here.
    closed: Vec<String>,
}

// ---------------------------
//   Attempt
// ---------------------------
/// What went wrong in one of the times that rclone goes through a folder: it goes three times when something did.
#[derive(Debug, Default)]
struct Attempt {
    /// What could not be read of the storage.
    unread: Unread,
    /// Whether there was an error at all.
    any: bool,
    /// Whether there was one of something else than a file or a folder of the storage: its connection, the folder
    /// asked for, the disk here.
    other: bool,
}

// ---------------------------
//   Attempt impl
// ---------------------------
impl Attempt {
    /// Hear an error, of an object (kind is what it is for rclone). dest is the copy here, and what is left_out of the
    /// backup is not missed.
    fn hear(&mut self, (object, kind): (&str, &str), said: &str, dest: &str, left_out: &dyn Fn(&str) -> bool) {
        // What comes of the others: with one that cannot be read it deletes nothing here.
        if said.starts_with("not deleting ") {
            return;
        }
        self.any = true;
        let why = NOT_BROUGHT.iter().find_map(|start| said.strip_prefix(start)).unwrap_or(said);
        // What cannot be written here is no fault of the storage's.
        let of_it = why.starts_with(CORRUPTED) || NAMED_SO.iter().any(|end| why.ends_with(end));
        if object.is_empty() || kind.ends_with("Fs") || why.contains(dest) && !of_it {
            self.other = true;
            return;
        }
        let why = NOT_OPENED
            .iter()
            .fold(why, |why, start| why.strip_prefix(start).unwrap_or(why));
        let closed = &mut self.unread.closed;
        if closed.len() <= UNREAD_KEPT && !closed.iter().any(|one| one == object) {
            closed.push(object.to_string());
        }
        self.lacks(object, why, left_out);
    }

    /// One that did not come, and why: once, though more is said of it.
    fn lacks(&mut self, object: &str, why: &str, left_out: &dyn Fn(&str) -> bool) {
        if left_out(object) || self.unread.items.iter().any(|one| one.item == object) {
            return;
        }
        self.unread.count += 1;
        if self.unread.items.len() < UNREAD_KEPT {
            self.unread.items.push(FileError {
                item: object.to_string(),
                why: why.to_string(),
            });
        }
    }
}

// ---------------------------
//   Heard
// ---------------------------
/// What rclone says of a download, line by line (--use-json-log).
#[derive(Debug, Default)]
struct Heard {
    /// The time that it goes through the folder now.
    now: Attempt,
    /// The one before, which ended with an error.
    last: Attempt,
    /// Whether any file of the storage was brought, or found to be here already.
    came: bool,
}

// ---------------------------
//   Heard impl
// ---------------------------
impl Heard {
    /// Hear a line of its log, with its message. dest is the copy here, and what is left_out of the backup is not missed.
    fn line(&mut self, entry: &Value, message: &str, dest: &str, left_out: &dyn Fn(&str) -> bool) {
        let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        let (object, level) = (text("object"), text("level"));
        if let Some(stats) = entry.get("stats") {
            self.came = ["transfers", "checks"].iter().any(|key| stats[*key].as_u64() > Some(0));
        } else if TWICE.is_match(message) {
            self.now.lacks(object, SAME_NAME, left_out);
        } else if is_error(level) && object.is_empty() && AGAIN.is_match(message) {
            self.last = std::mem::take(&mut self.now);
        } else if is_error(level) {
            self.now.hear((object, text("objectType")), message, dest, left_out);
        }
    }

    /// What could not be read, when rclone ended with this code and nothing else went wrong; None for a download that
    /// failed.
    fn unread(self, code: Option<i32>) -> Option<Unread> {
        match code? {
            0 => Some(Unread {
                closed: Vec::new(),
                ..self.now.unread
            }),
            code => (SOME_LEFT.contains(&code) && self.came && self.last.any && !self.last.other).then_some(self.last.unread),
        }
    }
}

// ---------------------------
//   started
// ---------------------------
/// Say in the extended log of an operation that rclone is started, with all that it is told for a command of PLAIN.
fn started(args: &[&str]) -> Option<steps::Started> {
    let name = args.first().copied().unwrap_or_default();
    let line = if PLAIN.contains(&name) {
        args.join(" ")
    } else {
        name.to_string()
    };
    steps::started(SOURCE_RCLONE, &format!("rclone {name}"), &format!("rclone {line}"), "")
}

// ---------------------------
//   is_error
// ---------------------------
/// Whether a line of rclone's log is of something that went wrong: "critical" is what ends it before it began, as when it
/// cannot connect.
fn is_error(level: &str) -> bool {
    ["error", "critical"].contains(&level)
}

/// Called with rclone's statistics during a download (its "stats" object).
pub type OnStats<'a> = &'a mut (dyn FnMut(&Value) + Send);
/// Called with each message of a download that is not statistics (redacted).
pub type OnMessage<'a> = &'a mut (dyn FnMut(&str) + Send);

// ---------------------------
//   RcloneError
// ---------------------------
/// rclone failed; code is error.<code> of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcloneError {
    /// What went wrong (it may hold a secret: redact it before logging).
    pub text: String,
    /// The page's code.
    pub code: &'static str,
    /// The values of the code's placeholders (the address a connection was for), or null.
    pub params: Value,
}

// ---------------------------
//   RcloneError impl
// ---------------------------
impl RcloneError {
    /// An error with a code.
    pub(crate) fn new(text: impl Into<String>, code: &'static str) -> Self {
        Self {
            text: text.into(),
            code,
            params: Value::Null,
        }
    }

    /// Whether a storage that was asked for a folder is not there to answer: it takes no connection, or no login, or has
    /// no such folder. One that was asked and is not done in time has much to list.
    pub fn is_away(&self) -> bool {
        self.code != TOO_LONG
    }
}

// ---------------------------
//   RcloneError Display
// ---------------------------
impl std::fmt::Display for RcloneError {
    /// The text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

// ---------------------------
//   Rclone
// ---------------------------
/// Run the rclone program with the environment of the core's restic runs.
pub struct Rclone {
    /// The program.
    binary: String,
    /// The arguments before every command ("rclone" for the engine).
    prefix: Vec<String>,
    /// The base environment (it names conf as RCLONE_CONFIG).
    env: BTreeMap<String, String>,
    /// rclone.conf.
    pub conf: PathBuf,
    /// The known_hosts every sftp remote checks host keys against.
    known_hosts: PathBuf,
    /// The configuration folder, where certs::file_of finds a remote's certificates.
    certs_dir: PathBuf,
    /// The password rclone.conf is encrypted with, when it is.
    conf_password: Option<String>,
    /// The password it was encrypted with before, to read its tokens once.
    old_password: Option<String>,
}

// ---------------------------
//   conf_key
// ---------------------------
/// The key of an encrypted rclone.conf: SHA-256 of "[password][rclone-config]", as rclone makes it.
fn conf_key(password: &str) -> crypto_secretbox::Key {
    let digest = sha2::Sha256::digest(format!("[{password}][rclone-config]").as_bytes());
    crypto_secretbox::Key::clone_from_slice(&digest)
}

// ---------------------------
//   encrypt_conf
// ---------------------------
/// The text of rclone.conf encrypted with password, as `rclone config encryption` writes it.
pub fn encrypt_conf(plain: &[u8], password: &str) -> Vec<u8> {
    let nonce = crate::random::bytes(XSALSA_NONCE);
    let sealed = crypto_secretbox::XSalsa20Poly1305::new(&conf_key(password))
        .encrypt(crypto_secretbox::Nonce::from_slice(&nonce), plain)
        .unwrap_or_default();
    let data = base64::engine::general_purpose::STANDARD.encode([nonce, sealed].concat());
    format!("{ENCRYPTED_HEAD}{data}\n").into_bytes()
}

// ---------------------------
//   decrypt_conf
// ---------------------------
/// The text of an encrypted rclone.conf, opened with password: None when it is not one, or
/// not of this password.
pub fn decrypt_conf(data: &[u8], password: &str) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    let (_, encoded) = text.split_once(ENCRYPTED_MARK)?;
    let encoded: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let boxed = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    if boxed.len() < XSALSA_NONCE {
        return None;
    }
    let (nonce, sealed) = boxed.split_at(XSALSA_NONCE);
    crypto_secretbox::XSalsa20Poly1305::new(&conf_key(password))
        .decrypt(crypto_secretbox::Nonce::from_slice(nonce), sealed)
        .ok()
}

// ---------------------------
//   is_encrypted_conf
// ---------------------------
/// Whether the text of rclone.conf is encrypted.
fn is_encrypted_conf(data: &[u8]) -> bool {
    String::from_utf8_lossy(data).lines().any(|l| l.trim() == ENCRYPTED_MARK)
}

// ---------------------------
//   connection_code
// ---------------------------
/// The page's code for a connection that failed, as Go (so rclone) words it, with the
/// address or the name it was for: storage_no_answer (nothing came back: the server is off,
/// its packets are dropped on the way, or there is no way to it), storage_refused (nothing
/// takes connections on that port), storage_host_unknown (the DNS does not know the name, or
/// cannot be asked); and of the proxy it goes through, whichever of the three it is, that it
/// cannot be reached, or wants a login. None when it says something else.
fn connection_code(text: &str) -> Option<(&'static str, String)> {
    static DIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"dial tcp (\S+): (?:connect: )?(i/o timeout|connection timed out|no route to host|network is unreachable|connection refused)",
        )
        .expect("valid")
    });
    // Whatever the DNS said, or did not: a connection that ends at the lookup of the name.
    static LOOKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"dial tcp: lookup (\S+?)(?: on \S+)?: |lookup (\S+?)(?: on \S+)?: no such host").expect("valid")
    });
    if text.contains("proxyconnect tcp: ") {
        return Some((crate::proxy::UNREACHABLE, crate::proxy::now().address()));
    }
    // Only a proxy answers so; some of rclone's kinds of storage tell the number alone.
    if text.contains("Proxy Authentication Required") || text.contains("StatusCode: 407") {
        return Some((crate::proxy::LOGIN, crate::proxy::now().address()));
    }
    if let Some(found) = DIAL.captures(text) {
        let code = if &found[2] == "connection refused" {
            "storage_refused"
        } else {
            "storage_no_answer"
        };
        return Some((code, found[1].to_string()));
    }
    let found = LOOKUP.captures(text)?;
    let name = found.get(1).or_else(|| found.get(2))?;
    Some(("storage_host_unknown", name.as_str().to_string()))
}

// ---------------------------
//   sftp_code
// ---------------------------
/// The page's code for what rclone says of an SFTP server, None when it says something else:
/// host_key_unknown (no key is kept for the server, in the storage or in known_hosts),
/// host_key_changed (the server shows another key than the one kept, or none of its type),
/// storage_auth (the server is the right one and refuses the login).
fn sftp_code(text: &str) -> Option<&'static str> {
    let unknown = [
        "knownhosts: key is unknown",
        "couldn't parse known_hosts_file",
        "no key is pinned",
    ];
    let changed = [
        "host key mismatch",
        "knownhosts: key mismatch",
        "no common algorithm for host key",
    ];
    // Message 51 is the server's "login failed", which rclone's SSH names so when it comes
    // in place of the answer it waited for.
    let refused = ["ssh: unable to authenticate", "ssh: unexpected message type 51"];
    if unknown.iter().any(|part| text.contains(part)) {
        Some("host_key_unknown")
    } else if changed.iter().any(|part| text.contains(part)) {
        Some("host_key_changed")
    } else if refused.iter().any(|part| text.contains(part)) {
        Some("storage_auth")
    } else {
        None
    }
}

// ---------------------------
//   carried
// ---------------------------
/// How many bytes a second rclone carries, by the line in which it says so (SAYS_HOW_FAST), as restic passes it on; None for
/// any other line.
///
/// ```text
/// rclone: 2026/12/31 12:39:31 NOTICE:    93.832 MiB / 118.052 MiB, 79%, 2.521 MiB/s, ETA 9s
/// ```
pub fn carried(line: &str) -> Option<u64> {
    static HOW_FAST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^rclone: [^A-Z]*NOTICE: +[^,]+ / [^,]+, [^,]+, (\d+(?:\.\d+)?) ([KMGTP]i)?B/s, ETA ")
            .expect("a valid pattern")
    });
    crate::counts::bytes_in(&HOW_FAST.captures(line)?)
}

// ---------------------------
//   aside
// ---------------------------
/// The words of a line that rclone says only when it is asked to say all (`SAYS_ALL`), as restic passes it on; None for any
/// other line. The one that is built into restic says some itself, with no name before.
///
/// ```text
/// rclone: 2027/01/01 18:33:47 DEBUG : pacer: low level retry 1/10 (error 429 Too Many Requests)
/// ```
pub fn aside(line: &str) -> Option<&str> {
    static ASIDE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:rclone: )?\d{4}/\d\d/\d\d \d\d:\d\d:\d\d (?:DEBUG|INFO) *: (.*)$").expect("a valid pattern")
    });
    ASIDE.captures(line)?.get(1).map(|words| words.as_str())
}

// ---------------------------
//   matters
// ---------------------------
/// How much one of those matters in the extended log of an operation: a new try, or a service that slows it down, always; a
/// request only where each is asked for. None for what is not said at all: that, and the variables that it was given.
pub fn matters(words: &str) -> Option<Level> {
    static TRIED: LazyLock<Regex> = LazyLock::new(|| {
        let what =
            "low level retry|rate limited|too many requests|quota|timed? ?out|connection reset|broken pipe|token expired";
        Regex::new(&format!("(?i){what}")).expect("a valid pattern")
    });
    if words.contains(" from environment variable ") {
        None
    } else if TRIED.is_match(words) {
        Some(Level::Warning)
    } else {
        steps::detail()?.then_some(Level::Detail)
    }
}

// ---------------------------
//   access_code
// ---------------------------
/// The page's code for a service that a person signed in to (signin.rs) and that lets rclone in no more,
/// None when it says something else: sign_in_again (the token was withdrawn, or it ended, or there is none),
/// drive_api_off (the project of a Google access has the Drive API off).
pub fn access_code(text: &str) -> Option<&'static str> {
    let ended = [
        "couldn't fetch token: invalid_grant",
        "maybe token expired?",
        "empty token found",
    ];
    let off = ["API has not been used in project", "accessNotConfigured"];
    if ended.iter().any(|part| text.contains(part)) {
        Some("sign_in_again")
    } else if off.iter().any(|part| text.contains(part)) {
        Some("drive_api_off")
    } else {
        None
    }
}

// ---------------------------
//   login_refused
// ---------------------------
/// Whether a service refused the login, whatever the kind of storage: each says so in words of its own. rclone
/// says them where it lists a folder, and restic when it opens a repository there.
pub fn login_refused(text: &str) -> bool {
    static FTP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"FTP connection to "[^"]*": 530 "#).expect("valid"));
    let refused = [
        // S3, and what speaks as it does; Garage tells these two as it tells any other refusal.
        "api error InvalidAccessKeyId",
        "api error SignatureDoesNotMatch",
        "api error Unauthorized",
        "AccessDenied: Forbidden: Invalid signature",
        "AccessDenied: Forbidden: No such key",
        // WebDAV and all that answers over HTTP; Nextcloud says more, and that first.
        "401 Unauthorized",
        "Username or password was incorrect",
        // Backblaze B2, Azure, Swift, and a share of Windows or of Samba.
        "(401 unauthorized)",
        "(401 bad_auth_token)",
        "AuthenticationFailed",
        "Authorization Failed",
        "The attempted logon is invalid",
        // SFTP (sftp_code).
        "ssh: unable to authenticate",
        "ssh: unexpected message type 51",
    ];
    refused.iter().any(|part| text.contains(part)) || FTP.is_match(text)
}

// ---------------------------
//   not_there
// ---------------------------
/// Whether what was asked for is not there: a folder, a bucket, a share.
fn not_there(text: &str) -> bool {
    ["directory not found", "{Network Name Not Found}"]
        .iter()
        .any(|part| text.contains(part))
}

// ---------------------------
//   not_shown
// ---------------------------
/// Whether a service lets the login in and does not show it what was asked for: so does a key that
/// is made for one bucket with the list of all of them.
fn not_shown(text: &str) -> bool {
    [
        "api error AccessDenied",
        "api error Forbidden",
        "storage.buckets.list",
        "without project number",
        "AuthorizationFailure",
        "AuthorizationPermissionMismatch",
        "403 Forbidden",
        "permission denied",
        "Permission denied",
    ]
    .iter()
    .any(|part| text.contains(part))
}

// ---------------------------
//   unlisted
// ---------------------------
/// The error of a folder of a remote that rclone could not list: exit is how it ended, said all that
/// it wrote. Its text is the line that says why; Google's and Azure's answers go on for some more.
fn unlisted(remote: &Remote, exit: i32, said: &str) -> RcloneError {
    let line = crate::text::telling(said);
    let known = if remote.kind == "sftp" {
        sftp_code(line)
    } else {
        access_code(said)
    };
    let (code, params) = match (known, connection_code(line)) {
        (Some(code), _) => (code, Value::Null),
        (None, Some((code, address))) => (code, json!({"address": address})),
        (None, None) if login_refused(said) => ("storage_auth", Value::Null),
        (None, None) if not_there(line) => ("storage_missing", Value::Null),
        (None, None) if not_shown(said) => (NOT_SHOWN, Value::Null),
        (None, None) => ("rclone_failed", Value::Null),
    };
    let text = if line.is_empty() {
        format!("rclone exited with code {exit}")
    } else {
        line.to_string()
    };
    RcloneError { text, code, params }
}

// ---------------------------
//   Rclone impl
// ---------------------------
impl Rclone {
    /// Run binary with env; conf is rclone.conf, known_hosts the file of the sftp remotes.
    pub fn new(binary: &str, env: BTreeMap<String, String>, conf: PathBuf, known_hosts: PathBuf) -> Self {
        Self {
            binary: binary.to_string(),
            prefix: Vec::new(),
            env,
            conf,
            known_hosts,
            certs_dir: PathBuf::new(),
            conf_password: None,
            old_password: None,
        }
    }

    /// Encrypt rclone.conf with password (rclone and restic get it as RCLONE_CONFIG_PASS in
    /// their environment); read it once with old, the password of before, when it changed.
    #[must_use]
    pub fn conf_passwords(mut self, password: Option<String>, old: Option<String>) -> Self {
        self.conf_password = password;
        self.old_password = old;
        self
    }

    /// Find the certificates of the remotes that have some in dir (the configuration folder).
    #[must_use]
    pub fn certs(mut self, dir: PathBuf) -> Self {
        self.certs_dir = dir;
        self
    }

    /// The environment for a remote: what rclone is told of its type (told_of), and what makes it trust its certificates,
    /// with the system's (rclone trusts only the files it is given), when it has some.
    fn env_on(&self, remote: &Remote) -> Vec<(String, String)> {
        let told = told_of(&remote.kind).map(|(name, value)| (name.to_string(), value.to_string()));
        let mut env: Vec<(String, String)> = told.into_iter().collect();
        if remote.ca_cert && !self.certs_dir.as_os_str().is_empty() {
            let file = crate::certs::file_of(&self.certs_dir, &remote.id);
            let mut files = vec![file.to_string_lossy().into_owned()];
            files.extend(crate::certs::system_bundle());
            env.push(("RCLONE_CA_CERT".to_string(), files.join(",")));
        }
        env
    }

    /// Run rclone on remote: with its certificates.
    async fn run_on(&self, remote: &Remote, args: &[&str]) -> Result<(i32, String, String), RcloneError> {
        let env = self.env_on(remote);
        let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.run_with(args, None, &pairs).await
    }

    /// Run rclone through the engine binary: "<engine> rclone ...".
    #[must_use]
    pub fn engine(mut self) -> Self {
        self.prefix = vec!["rclone".into()];
        self
    }

    /// Run rclone: its exit code, stdout and stderr.
    async fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<(i32, String, String), RcloneError> {
        self.run_with(args, stdin, &[]).await
    }

    /// Start rclone in a session of its own, with more environment variables (an empty one takes the variable
    /// away), its output to be read by the caller; what goes to stdin is written beside.
    pub(crate) fn start(
        &self,
        args: &[&str],
        stdin: Option<Vec<u8>>,
        more_env: &[(&str, &str)],
    ) -> Result<Running, RcloneError> {
        let mut command = Command::new(&self.binary);
        command
            .args(&self.prefix)
            .args(args)
            .env_clear()
            .envs(self.env.clone())
            .envs(more_env.iter().copied())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir("/");
        // An empty value takes the variable away.
        for (name, _) in more_env.iter().filter(|(_, v)| v.is_empty()) {
            command.env_remove(name);
        }
        new_session(&mut command);
        if stdin.is_some() {
            command.stdin(std::process::Stdio::piped());
        }
        let child = command.spawn();
        let child = child.map_err(|err| RcloneError::new(format!("cannot run rclone: {err}"), "rclone_missing"))?;
        let mut running = Running::new(child).told(started(args));
        if let (Some(mut pipe), Some(data)) = (running.child().stdin.take(), stdin) {
            tokio::spawn(async move {
                let _ = pipe.write_all(&data).await;
            });
        }
        Ok(running)
    }

    /// Run rclone with more environment variables: its exit code, stdout and stderr.
    async fn run_with(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        more_env: &[(&str, &str)],
    ) -> Result<(i32, String, String), RcloneError> {
        let mut running = self.start(args, stdin.map(<[u8]>::to_vec), more_env)?;
        let stdout = running.child().stdout.take().expect("piped");
        let stderr = running.child().stderr.take().expect("piped");
        let limit = usize::try_from(OUTPUT_LIMIT).unwrap_or(usize::MAX);
        let work = async {
            let (out, err) = tokio::join!(
                crate::procs::read_start(stdout, limit),
                crate::procs::read_start(stderr, limit)
            );
            let status = running.wait().await;
            (status, out, err)
        };
        match tokio::time::timeout(RUN_TIMEOUT, work).await {
            Ok((Ok(status), out, err)) => Ok((
                status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out).into_owned(),
                String::from_utf8_lossy(&err).into_owned(),
            )),
            Ok((Err(err), _, _)) => Err(RcloneError::new(err.to_string(), "rclone_failed")),
            Err(_) => Err(RcloneError::new("rclone did not answer in time", TOO_LONG)),
        }
    }

    /// The value as rclone wants a password in its file ("rclone obscure"), read from stdin, never the command line.
    pub async fn obscure(&self, value: &str) -> Result<String, RcloneError> {
        let (code, out, _) = self.run(&["obscure", "-"], Some(value.as_bytes())).await?;
        let out = out.trim();
        if code != 0 || out.is_empty() {
            return Err(RcloneError::new("rclone obscure failed", "rclone_failed"));
        }
        Ok(out.to_string())
    }

    /// Write rclone.conf for remotes; secrets: remote ID -> secret option -> value; changed_tokens: remote IDs whose token the page set.
    pub async fn write(
        &self,
        remotes: &[Remote],
        secrets: &BTreeMap<String, BTreeMap<String, String>>,
        changed_tokens: &BTreeSet<String>,
    ) -> Result<(), RcloneError> {
        let mut sections: Vec<(&Remote, BTreeMap<String, String>)> = Vec::new();
        for remote in remotes {
            let mut section: BTreeMap<String, String> = remote.options.clone();
            section.insert("type".into(), remote.kind.clone());
            for (name, value) in secrets.get(&remote.id).into_iter().flatten() {
                let value = if providers::obscured(&remote.kind, name) {
                    self.obscure(value).await?
                } else {
                    value.clone()
                };
                section.insert(name.clone(), value);
            }
            if remote.kind == "ftp" && !section.contains_key("pass") {
                // rclone's FTP reveals its password even when there is none, and an empty one
                // cannot be revealed ("input too short"). An account without a password gets
                // the empty one, obscured; the anonymous login gets ANONYMOUS_PASSWORD.
                let anonymous = section
                    .get("user")
                    .is_some_and(|user| user.trim().eq_ignore_ascii_case("anonymous"));
                let pass = if anonymous { ANONYMOUS_PASSWORD } else { "" };
                section.insert("pass".into(), self.obscure(pass).await?);
            }
            if remote.kind == "sftp" {
                // Never trust on first use, whatever an older configuration says.
                section.remove("pin_host_key");
                // rclone checks the server against the storage's own keys only when no
                // known_hosts file is named; a storage without keys keeps the file.
                if !section.contains_key(crate::hostkeys::OPTION) {
                    section.insert("known_hosts_file".into(), self.known_hosts.to_string_lossy().into_owned());
                }
            }
            if remote.kind == JOTTACLOUD {
                section.insert("configVersion".into(), "1".into());
            }
            sections.push((remote, section));
        }
        // Read last: a program run for each password takes its time, and a backup that goes on meanwhile may have its
        // token renewed in it. The one of before would be written over that, and some services take each but once.
        let kept = self.tokens();
        for (remote, section) in &mut sections {
            if !changed_tokens.contains(&remote.id)
                && section.contains_key(TOKEN)
                && let Some(token) = kept.get(&remote.name)
            {
                section.insert(TOKEN.into(), token.clone());
            }
        }
        let mut text = String::new();
        // A value of more than one line would be more lines of the file, an option the page
        // never offers among them: never written. Every way in refuses one, so only a vault
        // filled before it did can hold one; the file is written without it, and then said.
        let mut left_out: Vec<String> = Vec::new();
        for (remote, section) in sections {
            let _ = writeln!(text, "[{}]", remote.name);
            for (key, value) in section {
                if !crate::text::printable(&key) || !crate::text::printable(&value) {
                    left_out.push(format!("{} {key}", remote.name));
                    continue;
                }
                let _ = writeln!(text, "{key} = {value}");
            }
            text.push('\n');
        }
        let bytes = match &self.conf_password {
            Some(password) => encrypt_conf(text.as_bytes(), password),
            None => text.into_bytes(),
        };
        let conf = self.conf.clone();
        tokio::task::spawn_blocking(move || storage::write_atomic(&conf, &bytes))
            .await
            .map_err(|err| RcloneError::new(err.to_string(), "save_failed"))?
            .map_err(|err| RcloneError::new(err.to_string(), "save_failed"))?;
        if left_out.is_empty() {
            Ok(())
        } else {
            Err(RcloneError::new(
                format!(
                    "values of more than one line left out of rclone.conf: {}",
                    left_out.join(", ")
                ),
                "secret_invalid",
            ))
        }
    }

    /// The OAuth token of each remote in the current file (rclone may have refreshed them).
    pub fn tokens(&self) -> BTreeMap<String, String> {
        let token = |mut section: BTreeMap<String, String>| section.remove(TOKEN).filter(|token| !token.is_empty());
        let sections = self.sections().into_iter();
        sections.filter_map(|(name, section)| Some((name, token(section)?))).collect()
    }

    /// The remotes of the current file, by their names: the options of each, as rclone has them.
    pub fn sections(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let Ok(Some(mut data)) = storage::read_small(&self.conf, OUTPUT_LIMIT) else {
            return BTreeMap::new();
        };
        if is_encrypted_conf(&data) {
            let Some(plain) = [&self.conf_password, &self.old_password]
                .into_iter()
                .flatten()
                .find_map(|password| decrypt_conf(&data, password))
            else {
                return BTreeMap::new();
            };
            data = plain;
        }
        let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut section = None;
        for line in String::from_utf8_lossy(&data).lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = Some(sections.entry(name.to_string()).or_default());
            } else if let (Some(section), Some((key, value))) = (section.as_mut(), line.split_once('=')) {
                section.insert(key.trim().to_string(), value.trim().to_string());
            }
        }
        sections
    }

    /// List a folder of a remote, "" for its top: an error when rclone cannot. A server that does not
    /// take the connection is given up after TEST_CONNECT_TIMEOUT; the error says why the
    /// connection failed, and to which address (connection_code), or that the login was refused, that
    /// the folder is not there, that the login may not see it (NOT_SHOWN).
    pub async fn test(&self, remote: &Remote, folder: &str) -> Result<(), RcloneError> {
        let target = format!("{}:{folder}", remote.name);
        let (code, _, err) = self
            .run_on(
                remote,
                &[
                    "lsjson",
                    "--max-depth=1",
                    "--dirs-only",
                    "--low-level-retries=1",
                    "--retries=1",
                    TEST_CONNECT_TIMEOUT,
                    &target,
                ],
            )
            .await?;
        if code == 0 {
            Ok(())
        } else {
            Err(unlisted(remote, code, &err))
        }
    }

    /// The space of a remote as its backend tells it: total, used and free bytes, each only
    /// when the backend gives it (some give only what is used).
    pub async fn about(&self, remote: &Remote) -> Result<serde_json::Map<String, serde_json::Value>, RcloneError> {
        let target = format!("{}:", remote.name);
        let (code, out, err) = self
            .run_on(remote, &["about", "--json", "--low-level-retries=1", "--retries=1", &target])
            .await?;
        if code != 0 {
            return Err(RcloneError::new(crate::text::telling(&err), "rclone_failed"));
        }
        let data: serde_json::Value =
            serde_json::from_str(&out).map_err(|_| RcloneError::new("rclone about gave no JSON", "rclone_failed"))?;
        Ok(["total", "used", "free"]
            .into_iter()
            .filter_map(|key| data.get(key).filter(|v| v.is_u64()).map(|v| (key.to_string(), v.clone())))
            .collect())
    }

    /// The folders of a repository of restic's, by its path in a remote, that are there more than once: it has none below the
    /// second level.
    pub async fn twins(&self, remote: &Remote, path: &str) -> Result<Vec<String>, RcloneError> {
        let target = format!("{}:{path}", remote.name);
        let args = [
            "lsjson",
            "--recursive",
            "--max-depth=2",
            "--dirs-only",
            "--no-mimetype",
            "--no-modtime",
            "--",
            &target,
        ];
        let (code, out, err) = self.run_on(remote, &args).await?;
        let listed: Vec<Value> = match serde_json::from_str(&out) {
            Ok(listed) if code == 0 => listed,
            _ => return Err(RcloneError::new(crate::text::telling(&err), "rclone_failed")),
        };
        let (mut seen, mut twins) = (BTreeSet::new(), BTreeSet::new());
        for folder in listed.iter().filter_map(|folder| folder["Path"].as_str()) {
            if !seen.insert(folder) {
                twins.insert(folder.to_string());
            }
        }
        Ok(twins.into_iter().collect())
    }

    /// Put together the folders that are there more than once, in a folder of a remote: what is in them is moved into one, in the
    /// cloud. Of two files with one name that are the same one stays.
    pub async fn join_twins(&self, remote: &Remote, path: &str, cancel: &CancellationToken) -> Result<(), RcloneError> {
        let (target, env) = (format!("{}:{path}", remote.name), self.env_on(remote));
        let env: Vec<(&str, &str)> = env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        let mut running = self.start(&["dedupe", "--dedupe-mode=skip", "--", &target], None, &env)?;
        let stdout = running.child().stdout.take().expect("piped");
        let stderr = running.child().stderr.take().expect("piped");
        let limit = usize::try_from(OUTPUT_LIMIT).unwrap_or(usize::MAX);
        let (_, said) = tokio::select! {
            said = async { tokio::join!(crate::procs::read_start(stdout, limit), crate::procs::read_start(stderr, limit)) } => said,
            () = cancel.cancelled() => {
                running.stop(Signal::SIGINT).await;
                return Err(RcloneError::new("cancelled", "cancelled"));
            }
        };
        let status = running.wait().await;
        if status.is_ok_and(|status| status.success()) {
            return Ok(());
        }
        Err(RcloneError::new(
            crate::text::telling(&String::from_utf8_lossy(&said)),
            "rclone_failed",
        ))
    }

    /// What is directly in path (clean, relative) of a remote: (name, is a folder), at most
    /// limit; true with them when there were more.
    pub async fn list(&self, remote: &Remote, path: &str, limit: usize) -> Result<(Vec<(String, bool)>, bool), RcloneError> {
        let target = format!("{}:{path}", remote.name);
        let (code, out, err) = self
            .run_on(
                remote,
                &[
                    "lsjson",
                    "--max-depth=1",
                    "--no-mimetype",
                    "--no-modtime",
                    "--low-level-retries=1",
                    "--retries=1",
                    &target,
                ],
            )
            .await?;
        if code != 0 {
            return Err(unlisted(remote, code, &err));
        }
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&out).map_err(|_| RcloneError::new("too many entries to list", "browse_too_large"))?;
        let mut found: Vec<(String, bool)> = entries
            .iter()
            .filter_map(|e| Some((e.get("Name")?.as_str()?.to_string(), e.get("IsDir")?.as_bool()?)))
            .collect();
        let more = found.len() > limit;
        found.truncate(limit);
        Ok((found, more))
    }

    /// Bring path (clean, relative) of remote into dest, a folder of this machine, as it is
    /// there: new and changed files downloaded, those gone from the remote deleted from dest.
    /// bwlimit is rclone's --bwlimit ("" for none): a speed or a timetable. Statistics go to on_stats, other messages (redacted) to
    /// on_message. A cancel stops rclone and gives the code "cancelled".
    ///
    /// Files and folders of the storage that cannot be read, a link that leads nowhere or a document that is too large to be
    /// exported, stop none of the others: they are what it gives (Unread), with the second of two of one name, less those
    /// left_out of the backup. What was here of them stays as it is (clear_away), unless all that is here is of another folder
    /// (other). It is an error when nothing came at all, or when something else went wrong too.
    ///
    /// Of some services rclone compares no time (providers::compares_times): a file that changed and is as large as before
    /// it leaves as it was here, and the backups would have the old one for good. Those are looked for, and downloaded again.
    // The parts of a download: all needed, none worth a struct for who asks.
    #[allow(clippy::too_many_arguments)]
    pub async fn sync_into(
        &self,
        remote: &Remote,
        path: &str,
        dest: &Path,
        bwlimit: &str,
        redact: &Redactor,
        left_out: &(dyn Fn(&str) -> bool + Send + Sync),
        other: bool,
        on_stats: OnStats<'_>,
        on_message: OnMessage<'_>,
        cancel: &CancellationToken,
    ) -> Result<Unread, RcloneError> {
        let from = format!("{}:{path}", remote.name);
        let mut bringing = Bringing {
            remote,
            from: &from,
            dest,
            bwlimit,
            redact,
            left_out,
            hidden: false,
            cancel,
        };
        if remote.kind == "ftp" && !remote.options.contains_key(LIST_HIDDEN) {
            let (asks, hides) = tokio::select! {
                found = self.asks_for_hidden(&bringing) => found.unwrap_or_default(),
                () = cancel.cancelled() => return Err(RcloneError::new("cancelled", "cancelled")),
            };
            if hides {
                on_message("The server hides some files from its lists: it is asked for them too");
            }
            bringing.hidden = asks;
        }
        let mut done = Value::Null;
        let mut args = vec!["sync".to_string(), "--create-empty-src-dirs".into()];
        if other {
            args.push("--ignore-errors".into());
        }
        let mut unread = self.bring(&bringing, &args, (&mut done, on_stats), on_message).await?;
        if !other && !unread.closed.is_empty() {
            self.clear_away(&bringing, &unread.closed, (&mut done, on_stats), on_message)
                .await?;
        }
        if providers::compares_times(&remote.kind, &remote.options) {
            return Ok(unread);
        }
        let changed = self.changed_alike(&bringing, !unread.closed.is_empty()).await?;
        if changed.is_empty() {
            return Ok(unread);
        }
        on_message(&format!(
            "Downloaded again, for they are as large as before and of another time: {}",
            changed.len()
        ));
        let list = self.list_of(&changed)?;
        let args = [
            "copy".to_string(),
            "--ignore-times".into(),
            format!("--files-from-raw={}", list.path().display()),
        ];
        let again = self.bring(&bringing, &args, (&mut done, on_stats), on_message).await?;
        for one in again.items {
            if unread.items.iter().all(|known| known.item != one.item) {
                unread.count += 1;
                unread.items.push(one);
            }
        }
        Ok(unread)
    }

    /// Whether an FTP server is to be asked for what it hides too, and whether it hides something; None when it does not say.
    ///
    /// vsftpd, for one, leaves out of its lists all that begins with a dot, and a web site would be backed up without its
    /// .htaccess, night after night. So the folder to bring, and one of those in it, are listed in both ways. It is asked where
    /// nothing is lost by it: a server that does not take the question as it is meant may show less, and one that knows its
    /// times to the second (MLSD) tells minutes then, for which each file would be downloaded once more.
    async fn asks_for_hidden(&self, bringing: &Bringing<'_>) -> Option<(bool, bool)> {
        let (mut folder, mut hides, mut alike) = (bringing.from.to_string(), false, true);
        for _ in 0..2 {
            let (shown, all) = (
                self.entries(bringing.remote, &folder, false).await?,
                self.entries(bringing.remote, &folder, true).await?,
            );
            if shown.keys().any(|name| !all.contains_key(name)) {
                return None;
            }
            hides |= all.len() > shown.len();
            alike &= shown.iter().all(|(name, one)| all.get(name) == Some(one));
            // One with a space in its name first: a server may take the question for half of it.
            let inner = shown.iter().filter(|(_, (is_folder, ..))| *is_folder);
            let Some((inner, _)) = inner.max_by_key(|(name, _)| name.contains(' ')) else {
                break;
            };
            folder = if folder.ends_with(':') {
                format!("{folder}{inner}")
            } else {
                format!("{folder}/{inner}")
            };
        }
        Some((hides || alike, hides))
    }

    /// What there is in a folder of an FTP server (with the remote's name before it), with what it hides or not; None when it
    /// cannot be listed.
    async fn entries(&self, remote: &Remote, folder: &str, hidden: bool) -> Option<Entries> {
        let args = [
            "lsjson",
            "--max-depth=1",
            "--no-mimetype",
            "--low-level-retries=1",
            "--retries=1",
            "--",
            folder,
        ];
        let certs = self.env_on(remote);
        let env = certs.iter().map(|(name, value)| (name.as_str(), value.as_str()));
        let env: Vec<(&str, &str)> = env.chain(hidden.then_some(HIDDEN_TOO)).collect();
        let (code, out, _) = self.run_with(&args, None, &env).await.ok()?;
        let listed: Vec<Value> = serde_json::from_str(&out).ok().filter(|_| code == 0)?;
        let entry = |one: &Value| {
            let time = one["ModTime"].as_str()?.to_string();
            let about = (one["IsDir"].as_bool()?, one["Size"].as_i64()?, time);
            Some((one["Name"].as_str()?.to_string(), about))
        };
        Some(listed.iter().filter_map(entry).collect())
    }

    /// A file for rclone with some names, one to a line, which is there for as long as it is held.
    fn list_of(&self, names: &[String]) -> Result<tempfile::NamedTempFile, RcloneError> {
        let failed = |err: std::io::Error| RcloneError::new(err.to_string(), "download_failed");
        let folder = self.conf.parent().unwrap_or_else(|| Path::new("/"));
        let list = tempfile::Builder::new().prefix("names-").tempfile_in(folder);
        let mut list = list.map_err(failed)?;
        std::io::Write::write_all(&mut list, names.join("\n").as_bytes()).map_err(failed)?;
        Ok(list)
    }

    /// Delete here what is no more in the storage beside some files and folders that could not be read there (closed).
    ///
    /// After an error rclone deletes nothing. Beside a file that can never be read, all that is deleted in the storage from then
    /// on would stay here, and be in every backup, until the disk is full. So it goes through the folder once more without
    /// those: what is here of them stays as it was. With too many of them something larger is wrong there, and all is left as
    /// it is; so it is when this goes wrong, for all that could be brought is here.
    async fn clear_away(
        &self,
        bringing: &Bringing<'_>,
        closed: &[String],
        counted: (&mut Value, OnStats<'_>),
        on_message: OnMessage<'_>,
    ) -> Result<(), RcloneError> {
        if closed.len() > UNREAD_KEPT {
            return Ok(());
        }
        let both = |path: &String| {
            let itself = as_pattern(path);
            [format!("{itself}/**"), itself]
        };
        let list = self.list_of(&closed.iter().flat_map(both).collect::<Vec<_>>())?;
        let args = [
            "sync".to_string(),
            "--create-empty-src-dirs".into(),
            "--retries=1".into(),
            format!("--exclude-from={}", list.path().display()),
        ];
        on_message("Once more without what cannot be read, to delete here what is no more there");
        match self.bring(bringing, &args, counted, on_message).await {
            Err(err) if err.code == "cancelled" => Err(err),
            Err(err) => {
                on_message(&format!("What is no more there stays here until the next time: {}", err.text));
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    /// Run the command of rclone that args begin, from a folder of a remote into one here. done is what those before it did,
    /// and what all of them did when it ends: its statistics are told so.
    async fn bring(
        &self,
        bringing: &Bringing<'_>,
        args: &[String],
        (done, on_stats): (&mut Value, OnStats<'_>),
        on_message: OnMessage<'_>,
    ) -> Result<Unread, RcloneError> {
        let before = done.clone();
        let mut args = args.to_vec();
        args.extend([
            "--use-json-log".to_string(),
            format!("--stats={STATS_EVERY}"),
            "--stats-log-level=NOTICE".into(),
        ]);
        if !bringing.bwlimit.is_empty() {
            args.push(format!("--bwlimit={}", bringing.bwlimit));
        }
        if steps::detail() == Some(true) {
            args.push("--log-level=DEBUG".into());
        }
        let here = bringing.dest.to_string_lossy();
        // After "--" neither address is read as an option.
        args.extend(["--".to_string(), bringing.from.to_string(), here.to_string()]);
        let mut command = Command::new(&self.binary);
        command
            .args(&self.prefix)
            .args(&args)
            .env_clear()
            .envs(self.env.clone())
            .envs(bringing.env())
            .envs(self.env_on(bringing.remote))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .current_dir("/");
        new_session(&mut command);
        let child = command.spawn();
        let child = child.map_err(|err| RcloneError::new(format!("cannot run rclone: {err}"), "rclone_missing"))?;
        let told: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut running = Running::new(child).told(started(&told));
        let mut lines = Lines::new(running.child().stderr.take().expect("piped"), SYNC_LINE_LIMIT);
        let mut errors: Vec<String> = Vec::new();
        let mut heard = Heard::default();
        loop {
            let line = tokio::select! {
                line = lines.next() => line,
                () = bringing.cancel.cancelled() => {
                    running.stop(Signal::SIGINT).await;
                    return Err(RcloneError::new("cancelled", "cancelled"));
                }
            };
            let Ok(Some(line)) = line else { break };
            let Line::Text(text) = line else { continue };
            let entry: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let message = entry.get("msg").and_then(Value::as_str).map_or(text.as_str(), str::trim);
            let message = bringing.redact.apply(message);
            let level = entry.get("level").and_then(Value::as_str).unwrap_or_default();
            // What it says only because it was asked for all.
            if steps::detail() == Some(true) && ["debug", "info"].contains(&level) {
                if let Some(level) = matters(&message) {
                    let of = entry.get("object").and_then(Value::as_str).unwrap_or_default();
                    let words = bringing.redact.apply(&format!("{of}: {message}"));
                    steps::say(SOURCE_RCLONE, level, words.trim_start_matches(": "));
                }
                continue;
            }
            heard.line(&entry, &message, &here, bringing.left_out);
            if let Some(stats) = entry.get("stats").filter(|s| s.is_object()) {
                *done = with_those_before(stats, &before);
                on_stats(done);
                continue;
            }
            let object = entry.get("object").and_then(Value::as_str).unwrap_or_default();
            let message = if object.is_empty() {
                message
            } else {
                bringing.redact.apply(&format!("{object}: {message}"))
            };
            if is_error(entry.get("level").and_then(Value::as_str).unwrap_or_default()) {
                if errors.len() >= SYNC_ERRORS_KEPT {
                    errors.remove(0);
                }
                errors.push(message.clone());
            }
            on_message(&message);
        }
        let status = tokio::select! {
            status = running.wait() => status.map_err(|err| RcloneError::new(err.to_string(), "download_failed"))?,
            () = bringing.cancel.cancelled() => {
                running.stop(Signal::SIGINT).await;
                return Err(RcloneError::new("cancelled", "cancelled"));
            }
        };
        heard.unread(status.code()).ok_or_else(|| {
            let ended = || format!("rclone exited with code {}", status.code().unwrap_or(-1));
            RcloneError::new(errors.last().cloned().unwrap_or_else(ended), "download_failed")
        })
    }

    /// The files of a folder of a remote that are as large as what is here of them, and of another time. some_unread: some of
    /// them could not be read already, and are told or not missed; else each has to be listed.
    async fn changed_alike(&self, bringing: &Bringing<'_>, some_unread: bool) -> Result<Vec<String>, RcloneError> {
        let args = [
            "lsjson",
            "--recursive",
            "--files-only",
            "--no-mimetype",
            OF_ANY_AGE,
            "--",
            bringing.from,
        ];
        let env = self.env_on(bringing.remote);
        let mut pairs: Vec<(&str, &str)> = bringing.env().collect();
        pairs.extend(env.iter().map(|(name, value)| (name.as_str(), value.as_str())));
        let began = Timestamp::now();
        let mut running = self.start(&args, None, &pairs)?;
        let mut lines = Lines::new(running.child().stdout.take().expect("piped"), SYNC_LINE_LIMIT);
        let stderr = running.child().stderr.take().expect("piped");
        let said = tokio::spawn(async move {
            crate::procs::read_start(stderr, usize::try_from(OUTPUT_LIMIT).unwrap_or(usize::MAX)).await
        });
        let (mut changed, mut listed) = (Vec::new(), Vec::new());
        loop {
            let line = tokio::select! {
                line = lines.next() => line,
                () = bringing.cancel.cancelled() => {
                    running.stop(Signal::SIGINT).await;
                    return Err(RcloneError::new("cancelled", "cancelled"));
                }
            };
            let ended = !matches!(line, Ok(Some(_)));
            if let Ok(Some(Line::Text(text))) = line {
                listed.extend(Listed::of(&text));
            }
            if ended || listed.len() >= LOOKED_AT_ONCE {
                let (dest, some) = (bringing.dest.to_path_buf(), std::mem::take(&mut listed));
                let look = move || {
                    let other = some.into_iter().filter(|one| one.is_other(&dest, began));
                    other.map(|one| one.path).collect::<Vec<_>>()
                };
                changed.extend(tokio::task::spawn_blocking(look).await.unwrap_or_default());
            }
            if ended {
                break;
            }
        }
        let status = running.wait().await;
        if some_unread || matches!(status, Ok(status) if status.success()) {
            return Ok(changed);
        }
        let said = said.await.unwrap_or_default();
        let said = bringing.redact.apply(crate::text::telling(&String::from_utf8_lossy(&said)));
        Err(RcloneError::new(said, "download_failed"))
    }

    /// Sign in to Jottacloud with a personal login token: the options of the remote (TOKEN,
    /// tokenURL, client_id). The token goes to rclone on stdin; the setup's file is removed.
    pub async fn jottacloud_login(&self, login_token: &str) -> Result<BTreeMap<String, String>, RcloneError> {
        let login_token = login_token.trim();
        let valid = |c: char| c.is_ascii_alphanumeric() || "+/=_-".contains(c);
        if login_token.is_empty() || login_token.len() > LOGIN_TOKEN_LIMIT || !login_token.chars().all(valid) {
            return Err(RcloneError::new("not a login token", "login_token_invalid"));
        }
        let folder = self.conf.parent().map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let file = folder.join(format!("login-{}.conf", crate::random::token(16)));
        let file_text = file.to_string_lossy().into_owned();
        let answer = format!("config_login_token={login_token}\0");
        let _ = tokio::fs::create_dir_all(&folder).await;
        let ran = self
            .run_with(
                &[
                    "config",
                    "create",
                    "quickrest-login",
                    JOTTACLOUD,
                    "config_type=standard",
                    "--non-interactive",
                    "--config",
                    &file_text,
                ],
                Some(answer.as_bytes()),
                // A file of its own, read back here: never encrypted.
                &[("QR_ARGS_STDIN", "1"), ("RCLONE_CONFIG_PASS", "")],
            )
            .await;
        let read = tokio::fs::read_to_string(&file).await.unwrap_or_default();
        let _ = tokio::fs::remove_file(&file).await;
        let (code, _, err) = ran?;
        let found: BTreeMap<String, String> = read
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .filter(|(key, value)| LOGIN_KEPT.contains(&key.as_str()) && !value.is_empty())
            .collect();
        if found.get(TOKEN).is_some_and(|t| t.starts_with('{')) {
            return Ok(found);
        }
        let last = err
            .trim()
            .lines()
            .last()
            .map_or_else(|| format!("rclone exited with code {code}"), str::to_string);
        Err(RcloneError::new(last, "login_failed"))
    }

    /// The version of rclone.
    pub async fn version(&self) -> Result<String, RcloneError> {
        let (code, out, _) = self.run(&["version"], None).await?;
        let mut words = out.split_whitespace();
        match (code, words.next(), words.next()) {
            (0, Some(_), Some(version)) => Ok(version.to_string()),
            _ => Err(RcloneError::new("rclone version failed", "rclone_missing")),
        }
    }
}

#[cfg(test)]
pub mod tests {
    //! Tests, and the helper other modules' tests use to run the fake rclone.
    use super::*;

    /// Asked to say all, rclone says each request and each new try: the words of those, and of no line that it says anyway. A new
    /// try always matters, a request only to an operation that asks for each, and what it was given by variables to none.
    #[tokio::test]
    async fn what_it_says_when_asked_for_all() {
        let line = |level: &str, words: &str| format!("rclone: 2027/01/01 18:33:47 {level}: {words}");
        let tried = "pacer: low level retry 2/10 (error googleapi: Error 403: Rate Limit Exceeded)";
        assert_eq!(aside(&line("DEBUG ", tried)), Some(tried));
        assert_eq!(aside(&line("INFO  ", "x: Copied (new)")), Some("x: Copied (new)"));
        assert_eq!(aside(&line("DEBUG ", tried)["rclone: ".len()..]), Some(tried));
        let others = [
            line("NOTICE", tried),
            line("ERROR ", tried),
            format!("rclone: {tried}"),
            tried.to_string(),
        ];
        assert!(others.iter().all(|line| aside(line).is_none()));
        let request = "data/1a/1ab2: size = 1597 OK";
        let given = "Setting --log-level \"DEBUG\" from environment variable RCLONE_LOG_LEVEL=\"DEBUG\"";
        assert_eq!([tried, request, given].map(matters), [Some(Level::Warning), None, None]);
        let dir = tempfile::tempdir().unwrap();
        let (book, _) = steps::Book::open(&dir.path().join("steps.db"));
        for (detailed, of_a_request) in [(false, None), (true, Some(Level::Detail))] {
            let matters = steps::of(book.of(1, detailed), async { [tried, request, given].map(matters) }).await;
            assert_eq!(matters, [Some(Level::Warning), of_a_request, None]);
        }
    }

    /// What rclone says that it carries, in bytes a second; any other line is one for the log.
    #[test]
    fn what_it_carries() {
        let line = |words: &str| format!("rclone: 2026/12/31 12:39:31 NOTICE:    93.832 MiB / 118.052 MiB, 79%, {words}");
        for (words, bytes) in [
            ("2.500 MiB/s, ETA 9s", 2_621_440),
            ("512 KiB/s, ETA 1h2m9s (xfr#3/5)", 524_288),
            ("1.250 GiB/s, ETA 0s", 1_342_177_280),
            ("12 B/s, ETA -", 12),
            ("0 B/s, ETA -", 0),
        ] {
            assert_eq!(carried(&line(words)), Some(bytes), "{words}");
        }
        // Before the first pack.
        let nothing = "rclone: 2026/12/31 12:38:57 NOTICE:           0 B / 0 B, -, 0 B/s, ETA -";
        assert_eq!(carried(nothing), Some(0));
        for other in [
            "rclone: 2026/12/31 12:39:31 ERROR : data/ab: 9 MiB / 18 MiB, 50%, 2.500 MiB/s, ETA 9s",
            "rclone: 2026/12/31 12:39:31 NOTICE: Config file not found - using defaults",
            &line("2.500 MiB/s, ETA 9s")["rclone: ".len()..],
            "Load(<data/ab>) returned error, retrying after 1s: 2.500 MiB/s, ETA 9s",
        ] {
            assert_eq!(carried(other), None, "{other}");
        }
    }

    /// An Rclone running the fake, writing its file in folder.
    pub fn fake_rclone(folder: &std::path::Path) -> Rclone {
        let conf = folder.join("rclone/rclone.conf");
        let env: BTreeMap<String, String> = [
            ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
            ("RCLONE_CONFIG".to_string(), conf.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fakes/rclone");
        Rclone::new(&binary.to_string_lossy(), env, conf, folder.join("known_hosts"))
    }

    /// The fake rclone of fake_rclone, its remotes reading their folders inside root.
    pub fn fake_rclone_reading(folder: &std::path::Path, root: &std::path::Path) -> Rclone {
        let mut rclone = fake_rclone(folder);
        rclone
            .env
            .insert("FAKE_RCLONE_ROOT".into(), root.to_string_lossy().into_owned());
        rclone
    }

    /// A remote of a type.
    fn remote(id: &str, name: &str, kind: &str) -> Remote {
        Remote {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            options: BTreeMap::new(),
            secret_names: Vec::new(),
            ca_cert: false,
        }
    }

    #[test]
    fn sftp_failures_have_codes_of_their_own() {
        for text in [
            "couldn't connect SSH: ssh: handshake failed: knownhosts: key is unknown",
            "couldn't parse known_hosts_file: open /config/home/.ssh/known_hosts: no such file or directory",
            "sftp: server offered ssh-rsa key with fingerprint SHA256:x but no key is pinned for this algorithm in host_keys",
        ] {
            assert_eq!(sftp_code(text), Some("host_key_unknown"), "{text}");
        }
        for text in [
            "sftp: host key mismatch for nas.lan: server offered ssh-ed25519 key with fingerprint SHA256:x",
            "ssh: handshake failed: knownhosts: key mismatch",
            "ssh: handshake failed: ssh: no common algorithm for host key; we offered: [ssh-ed25519]",
        ] {
            assert_eq!(sftp_code(text), Some("host_key_changed"), "{text}");
        }
        assert_eq!(
            sftp_code("ssh: handshake failed: ssh: unable to authenticate, attempted methods [none password]"),
            Some("storage_auth")
        );
        assert_eq!(
            sftp_code("ssh: handshake failed: ssh: unexpected message type 51 (expected 60)"),
            Some("storage_auth")
        );
        assert_eq!(sftp_code("dial tcp 192.168.1.5:22: connect: connection refused"), None);
    }

    /// A sign-in that is over, and an access of Google's half made, say so: as rclone 1.76 and Google word them.
    #[test]
    fn accesses_that_ended_have_codes_of_their_own() {
        for text in [
            "couldn't find root directory ID: Get \"https://www.googleapis.com/drive/v3/files/root\": couldn't fetch token: invalid_grant: maybe token expired? - try refreshing with \"rclone config reconnect g:\"",
            "failed to configure Dropbox: empty token found - please run \"rclone config reconnect d:\"",
        ] {
            assert_eq!(access_code(text), Some("sign_in_again"), "{text}");
        }
        let off = "googleapi: Error 403: Google Drive API has not been used in project 1 before or it is disabled.\nDetails:\n[]\n, accessNotConfigured";
        assert_eq!(access_code(off), Some("drive_api_off"));
        assert_eq!(
            access_code("googleapi: Error 403: Rate Limit Exceeded, rateLimitExceeded"),
            None
        );
    }

    /// What goes wrong at the proxy is told of the proxy, with its address, and not of the storage.
    #[tokio::test]
    async fn failures_at_the_proxy() {
        // As rclone 1.76 printed them behind a squid.
        let down = "Failed to lsjson: Get \"https://a.invalid/\": proxyconnect tcp: dial tcp 10.0.0.7:3128: connect: connection refused";
        let xml = "operation error S3: ListBuckets, https response error StatusCode: 407, RequestID: , XML syntax error";
        let dav = "read metadata failed: Proxy Authentication Required: 407 Proxy Authentication Required";
        let told = async { [down, xml, dav].map(connection_code) };
        let told = crate::proxy::tests::within(&[("HTTPS_PROXY", "http://me:pw@proxy.example:3128")], told).await;
        let at = |code: &'static str| Some((code, "proxy.example:3128".to_string()));
        let login = at(crate::proxy::LOGIN);
        assert_eq!(told, [at(crate::proxy::UNREACHABLE), login.clone(), login]);
    }

    /// A connection that failed says why, and the address it was for, from rclone's words.
    #[test]
    fn connection_failures_say_why_and_where() {
        let said = connection_code;
        // As rclone 1.76 printed them in the test machine.
        let ssh = "CRITICAL: Failed to create file system for \"x:\": NewFs: couldn't connect SSH:";
        assert_eq!(
            said(&format!("{ssh} dial tcp 192.0.2.1:22: i/o timeout")),
            Some(("storage_no_answer", "192.0.2.1:22".to_string()))
        );
        assert_eq!(
            said(&format!("{ssh} dial tcp 127.0.0.1:1: connect: connection refused")),
            Some(("storage_refused", "127.0.0.1:1".to_string()))
        );
        assert_eq!(
            said(&format!("{ssh} dial tcp 10.0.0.9:2222: connect: no route to host")),
            Some(("storage_no_answer", "10.0.0.9:2222".to_string()))
        );
        assert_eq!(
            said(&format!("{ssh} dial tcp 10.0.0.9:22: connect: connection timed out")),
            Some(("storage_no_answer", "10.0.0.9:22".to_string()))
        );
        assert_eq!(
            said("Propfind \"https://[2001:db8::1]:8443/dav/\": dial tcp [2001:db8::1]:8443: i/o timeout"),
            Some(("storage_no_answer", "[2001:db8::1]:8443".to_string()))
        );
        assert_eq!(
            said(&format!("{ssh} dial tcp: lookup nas.lan on 127.0.0.53:53: no such host")),
            Some(("storage_host_unknown", "nas.lan".to_string()))
        );
        assert_eq!(
            said(&format!("{ssh} dial tcp 192.0.2.7:22: connect: network is unreachable")),
            Some(("storage_no_answer", "192.0.2.7:22".to_string()))
        );
        // The DNS says no, says something else, refuses, is silent, or cannot be reached.
        for answer in [
            ": no such host",
            " on 127.0.0.53:53: server misbehaving",
            " on 127.0.0.9:53: read udp 127.0.0.1:44963->127.0.0.9:53: read: connection refused",
            " on 192.0.2.53:53: read udp 192.0.2.7:40939->192.0.2.53:53: i/o timeout",
            " on 192.0.2.1:53: dial udp 192.0.2.1:53: connect: network is unreachable",
            " on [::1]:53: read udp [::1]:37187->[::1]:53: read: connection refused",
        ] {
            assert_eq!(
                said(&format!("{ssh} dial tcp: lookup nas.lan{answer}")),
                Some(("storage_host_unknown", "nas.lan".to_string())),
                "{answer}"
            );
        }
        assert_eq!(
            said("cannot list: lookup nas.lan: no such host"),
            Some(("storage_host_unknown", "nas.lan".to_string()))
        );
        // Anything else is not a connection that failed.
        for text in [
            "ssh: handshake failed: ssh: unable to authenticate, attempted methods [none password]",
            "couldn't list files: 403 Forbidden",
            "net/http: TLS handshake timeout",
            "",
        ] {
            assert_eq!(said(text), None, "{text}");
        }
    }

    /// What a server says when a folder cannot be listed, in the words of each kind of storage (all but the
    /// clouds' as real servers gave them), has a code that tells the person what to do.
    #[test]
    fn a_folder_that_cannot_be_listed_has_a_code() {
        let listing = |why: &str| {
            format!("2026/12/27 12:00:00 NOTICE: Failed to lsjson with 2 errors: last error was: error in ListJSON: {why}")
        };
        let s3 = |why: &str| {
            listing(&format!(
                "operation error S3: ListBuckets, https response error StatusCode: 403, RequestID: , HostID: , api error {why}"
            ))
        };
        let opening = |why: &str| format!("2026/12/27 12:00:00 CRITICAL: Failed to create file system for \"x:\": {why}");
        for (kind, said, code) in [
            ("s3", s3("InvalidAccessKeyId: The key is not valid"), "storage_auth"),
            ("s3", s3("SignatureDoesNotMatch: Check your key"), "storage_auth"),
            ("s3", s3("AccessDenied: Forbidden: Invalid signature"), "storage_auth"),
            ("s3", s3("AccessDenied: Forbidden: No such key: GK1"), "storage_auth"),
            ("s3", s3("AccessDenied: Access Denied"), NOT_SHOWN),
            ("s3", listing("directory not found"), "storage_missing"),
            (
                "webdav",
                listing("couldn't list files: 401 Unauthorized: 401 Unauthorized"),
                "storage_auth",
            ),
            (
                "webdav",
                listing("couldn't list files: No public access to this resource., Username or password was incorrect, No"),
                "storage_auth",
            ),
            ("webdav", listing("couldn't list files: Forbidden: 403 Forbidden"), NOT_SHOWN),
            (
                "ftp",
                opening("NewFs: failed to make FTP connection to \"nas.lan:21\": 530 \"Incorrect password, not logged in\""),
                "storage_auth",
            ),
            (
                "ftp",
                opening("NewFs: failed to make FTP connection to \"nas.lan:21\": 421 \"Too many connections\""),
                "rclone_failed",
            ),
            (
                "smb",
                listing(
                    "couldn't connect SMB: response error: The attempted logon is invalid. This is either due to a bad username",
                ),
                "storage_auth",
            ),
            (
                "smb",
                listing(
                    "couldn't initialize SMB: response error: {Network Name Not Found} The specified share name cannot be found",
                ),
                "storage_missing",
            ),
            (
                "b2",
                opening("failed to authorize account: failed to authenticate:  (401 unauthorized)"),
                "storage_auth",
            ),
            (
                "azureblob",
                format!(
                    "{}\nERROR CODE: AuthenticationFailed\n----\n<?xml?>",
                    listing("RESPONSE 403: 403 Server failed")
                ),
                "storage_auth",
            ),
            (
                "gcs",
                listing("googleapi: Error 403: me does not have storage.buckets.list access to the project., forbidden"),
                NOT_SHOWN,
            ),
            (
                "sftp",
                listing("error listing \"\": List failed: permission denied"),
                NOT_SHOWN,
            ),
            // What had a code of its own keeps it.
            (
                "drive",
                opening("couldn't fetch token: invalid_grant: maybe token expired?"),
                "sign_in_again",
            ),
            (
                "webdav",
                listing("Propfind \"http://nas/\": dial tcp 10.0.0.9:80: connect: connection refused"),
                "storage_refused",
            ),
            ("webdav", listing("something else went wrong"), "rclone_failed"),
        ] {
            let failure = unlisted(&remote("x", "x", kind), 1, &said);
            assert_eq!(failure.code, code, "{kind}: {said}");
            assert_eq!(failure.text, said.lines().next().unwrap());
        }
        assert_eq!(unlisted(&remote("x", "x", "s3"), 7, "").text, "rclone exited with code 7");
    }

    /// The test of a remote gives up a server that does not answer in TEST_CONNECT_TIMEOUT,
    /// and says why it could not connect, and where.
    #[tokio::test]
    async fn a_remote_that_cannot_be_reached_says_why_and_where() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(dir.path());
        let at = |id: &str, host: &str| {
            let mut sftp = remote(id, id, "sftp");
            sftp.options = [
                ("host".to_string(), host.to_string()),
                ("port".to_string(), "2222".to_string()),
            ]
            .into_iter()
            .collect();
            sftp
        };
        let remotes = [
            at("aaaa0001", "noanswer.lan"),
            at("aaaa0002", "refused.lan"),
            at("aaaa0003", "nohost.lan"),
        ];
        rclone.write(&remotes, &BTreeMap::new(), &BTreeSet::new()).await.unwrap();
        let mut said = Vec::new();
        for remote in &remotes {
            let err = rclone.test(remote, "").await.unwrap_err();
            said.push((err.code, err.params));
        }
        assert_eq!(
            said,
            vec![
                ("storage_no_answer", json!({"address": "noanswer.lan:2222"})),
                ("storage_refused", json!({"address": "refused.lan:2222"})),
                ("storage_host_unknown", json!({"address": "nohost.lan"})),
            ]
        );
        // Another failure has no values.
        let bad = at("aaaa0004", "bad.lan");
        rclone
            .write(std::slice::from_ref(&bad), &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        let err = rclone.test(&bad, "").await.unwrap_err();
        assert_eq!((err.code, err.params), ("rclone_failed", Value::Null));
        assert_eq!(TEST_CONNECT_TIMEOUT, "--contimeout=20s");
    }

    #[test]
    fn certificates_of_a_remote() {
        let dir = tempfile::tempdir().unwrap();
        let mut dav = remote("dav00000", "dav00000", "webdav");
        // None without certificates, or without the folder they are in.
        assert!(fake_rclone(dir.path()).env_on(&dav).is_empty());
        dav.ca_cert = true;
        assert!(fake_rclone(dir.path()).env_on(&dav).is_empty());
        let rclone = fake_rclone(dir.path()).certs(dir.path().to_path_buf());
        let env = rclone.env_on(&dav);
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "RCLONE_CA_CERT");
        let file = crate::certs::file_of(dir.path(), "dav00000").to_string_lossy().into_owned();
        let mut files = vec![file];
        files.extend(crate::certs::system_bundle());
        assert_eq!(env[0].1, files.join(","));
        // A Google Drive is listed folder by folder: with its certificates, and without any.
        let mut drive = remote("drive000", "drive000", "drive");
        let listed = ("RCLONE_DISABLE".to_string(), "ListR".to_string());
        assert_eq!(rclone.env_on(&drive), std::slice::from_ref(&listed));
        drive.ca_cert = true;
        let env = rclone.env_on(&drive);
        assert_eq!((env.len(), &env[0], env[1].0.as_str()), (2, &listed, "RCLONE_CA_CERT"));
    }

    /// rclone.conf encrypted as rclone does: a file rclone 1.76 encrypted opens, ours open
    /// with their password only.
    #[test]
    fn encrypts_as_rclone_does() {
        let by_rclone = b"# Encrypted rclone configuration File\n\nRCLONE_ENCRYPT_V0:\nVDKVTHCbB2Xr7YjtgD1U/KdW3gBqKJtY4AJCsgVOkc8IX9petguZv9QcSu0c65shV0HZJiidRKGK+aY9SQ==\n";
        assert!(is_encrypted_conf(by_rclone));
        assert_eq!(decrypt_conf(by_rclone, "test-pass").unwrap(), b"[mem]\ntype = memory\n\n");
        assert!(decrypt_conf(by_rclone, "wrong").is_none());
        let ours = encrypt_conf(b"[a]\ntype = local\n", "p");
        assert!(ours.starts_with(ENCRYPTED_HEAD.as_bytes()));
        assert_ne!(ours, encrypt_conf(b"[a]\ntype = local\n", "p"));
        assert_eq!(decrypt_conf(&ours, "p").unwrap(), b"[a]\ntype = local\n");
        assert!(decrypt_conf(&ours, "q").is_none());
        assert!(!is_encrypted_conf(b"[a]\ntype = local\n"));
        assert!(decrypt_conf(b"RCLONE_ENCRYPT_V0:\nAAAA\n", "p").is_none());
    }

    /// An encrypted file is written encrypted; its tokens are read with the password, or the
    /// old one once, and the file of before (plain) still gives its tokens.
    #[tokio::test]
    async fn writes_an_encrypted_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut drive = remote("drive000", "drive000", "drive");
        drive.secret_names = vec![TOKEN.into()];
        let secrets: BTreeMap<String, BTreeMap<String, String>> = [(
            "drive000".to_string(),
            [(TOKEN.to_string(), "{\"t\":1}".to_string())].into_iter().collect(),
        )]
        .into_iter()
        .collect();
        let plain = fake_rclone(dir.path());
        plain
            .write(std::slice::from_ref(&drive), &secrets, &BTreeSet::new())
            .await
            .unwrap();
        let sealed = fake_rclone(dir.path()).conf_passwords(Some("new".into()), None);
        assert_eq!(sealed.tokens()["drive000"], "{\"t\":1}");
        sealed
            .write(std::slice::from_ref(&drive), &secrets, &BTreeSet::new())
            .await
            .unwrap();
        let raw = std::fs::read(&sealed.conf).unwrap();
        assert!(is_encrypted_conf(&raw) && !String::from_utf8_lossy(&raw).contains("drive"));
        assert_eq!(sealed.tokens()["drive000"], "{\"t\":1}");
        assert!(plain.tokens().is_empty());
        let moved = fake_rclone(dir.path()).conf_passwords(None, Some("new".into()));
        assert_eq!(moved.tokens()["drive000"], "{\"t\":1}");
    }

    #[tokio::test]
    async fn writes_the_file_and_tests() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(dir.path());
        assert_eq!(rclone.version().await.unwrap(), "v1.68.2");
        let mut drive = remote("aaaa1111", "gdrive", "drive");
        drive.options.insert("scope".into(), "drive".into());
        let box_ = remote("cccc3333", "bad_box", "box");
        let sftp = remote("bbbb2222", "nas", "sftp");
        let mut secrets = BTreeMap::new();
        secrets.insert(
            "aaaa1111".to_string(),
            [("token".to_string(), "{\"a\":1}".to_string())].into_iter().collect(),
        );
        secrets.insert(
            "bbbb2222".to_string(),
            [("pass".to_string(), "hunter2".to_string())].into_iter().collect(),
        );
        let remotes = vec![drive.clone(), sftp, box_.clone()];
        rclone.write(&remotes, &secrets, &BTreeSet::new()).await.unwrap();
        let text = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(
            text.contains("[gdrive]\nscope = drive\ntoken = {\"a\":1}\ntype = drive\n"),
            "{text}"
        );
        assert!(text.contains("pass = obscured-2retnuh"), "{text}");
        assert!(text.contains("known_hosts_file = "), "{text}");
        // An FTP account without a password: the empty one, obscured, which rclone can read;
        // the anonymous login, what FTP programs send there; with a password, that one.
        let mut ftp = remote("eeee5555", "ftp", "ftp");
        for (user, written) in [
            (None, "[ftp]\npass = obscured-\ntype = ftp\n\n"),
            (Some("backup"), "[ftp]\npass = obscured-\ntype = ftp\nuser = backup\n\n"),
            (
                Some("Anonymous"),
                "[ftp]\npass = obscured-@suomynona\ntype = ftp\nuser = Anonymous\n\n",
            ),
            (
                Some("anonymous"),
                "[ftp]\npass = obscured-@suomynona\ntype = ftp\nuser = anonymous\n\n",
            ),
        ] {
            if let Some(user) = user {
                ftp.options.insert("user".into(), user.into());
            }
            rclone
                .write(&[ftp.clone()], &BTreeMap::new(), &BTreeSet::new())
                .await
                .unwrap();
            assert_eq!(std::fs::read_to_string(&rclone.conf).unwrap(), written);
        }
        let mut its_own = BTreeMap::new();
        its_own.insert(
            "eeee5555".to_string(),
            [("pass".to_string(), "hunter2".to_string())].into_iter().collect(),
        );
        rclone.write(&[ftp], &its_own, &BTreeSet::new()).await.unwrap();
        let closed = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(
            closed.contains("pass = obscured-2retnuh\n") && closed.matches("pass").count() == 1,
            "{closed}"
        );
        // An SFTP storage with keys of its own is checked against them, not against the file;
        // and trust on first use is never written, whatever its options say.
        let mut pinned = remote("dddd4444", "pinned", "sftp");
        pinned.options.insert("host_keys".into(), "ssh-ed25519 AAAA".into());
        pinned.options.insert("pin_host_key".into(), "true".into());
        rclone.write(&[pinned], &BTreeMap::new(), &BTreeSet::new()).await.unwrap();
        let own = std::fs::read_to_string(&rclone.conf).unwrap();
        assert_eq!(own, "[pinned]\nhost_keys = ssh-ed25519 AAAA\ntype = sftp\n\n");
        // A value of more than one line (a vault filled before the checks) is left out of the
        // file, and the write says so: never a line of rclone.conf the page does not offer.
        let mut sneaky = BTreeMap::new();
        sneaky.insert(
            "bbbb2222".to_string(),
            [("key_pem".to_string(), "ok\nssh = /bin/sh".to_string())]
                .into_iter()
                .collect(),
        );
        let err = rclone
            .write(&[remote("bbbb2222", "nas", "sftp")], &sneaky, &BTreeSet::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, "secret_invalid");
        let written = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(!written.contains("ssh ="), "{written}");
        // rclone refreshed the token: a write keeps it unless the page set a new one.
        std::fs::write(&rclone.conf, text.replace("{\"a\":1}", "{\"a\":2}")).unwrap();
        rclone.write(&remotes, &secrets, &BTreeSet::new()).await.unwrap();
        assert!(std::fs::read_to_string(&rclone.conf).unwrap().contains("{\"a\":2}"));
        // One that is renewed while the file is being written, by a backup that goes on, is kept too.
        let mut meanwhile = secrets.clone();
        meanwhile
            .get_mut("bbbb2222")
            .unwrap()
            .insert("pass".into(), "token renewed".into());
        rclone.write(&remotes, &meanwhile, &BTreeSet::new()).await.unwrap();
        let written = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(
            written.contains("token = {\"a\":2,\"renewed\":true}\n") && written.contains("pass = obscured-dewener nekot\n"),
            "{written}"
        );
        rclone
            .write(&remotes, &secrets, &["aaaa1111".to_string()].into_iter().collect())
            .await
            .unwrap();
        assert!(std::fs::read_to_string(&rclone.conf).unwrap().contains("{\"a\":1}"));
        rclone.test(&drive, "").await.unwrap();
        let root = dir.path().join("remote");
        std::fs::create_dir_all(root.join("a/repo/keys")).unwrap();
        std::fs::write(root.join("a/repo/config"), "x").unwrap();
        std::fs::create_dir_all(root.join("a/other")).unwrap();
        let mut listing = fake_rclone(dir.path());
        listing
            .env
            .insert("FAKE_RCLONE_ROOT".into(), root.to_string_lossy().into_owned());
        let (entries, more) = listing.list(&drive, "a", 10).await.unwrap();
        assert_eq!(entries, vec![("other".to_string(), true), ("repo".to_string(), true)]);
        assert!(!more);
        let (entries, more) = listing.list(&drive, "a/repo", 1).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert!(more);
        assert_eq!(listing.list(&box_, "", 10).await.unwrap_err().code, "rclone_failed");
        // The space, only what the backend gives (not the trash).
        let space = rclone.about(&drive).await.unwrap();
        assert_eq!(
            serde_json::Value::Object(space),
            serde_json::json!({"total": 1000, "used": 400, "free": 600})
        );
        assert_eq!(rclone.about(&box_).await.unwrap_err().code, "rclone_failed");
        let err = rclone.test(&box_, "").await.unwrap_err();
        assert!(err.text.contains("access denied"), "{}", err.text);
        let absent = Rclone::new(
            "/nonexistent/rclone",
            BTreeMap::new(),
            dir.path().join("x"),
            dir.path().join("k"),
        );
        let missing = absent.version().await.unwrap_err();
        assert!(missing.code == "rclone_missing" && missing.is_away());
        assert!(!RcloneError::new("rclone did not answer in time", "rclone_timeout").is_away());
        assert_eq!(absent.obscure("x").await.unwrap_err().code, "rclone_missing");
    }

    /// A download mirrors the remote folder into the local copy, one way, with statistics.
    #[tokio::test]
    async fn downloads_a_folder_into_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut rclone = fake_rclone(dir.path());
        let cloud = remote("cccc0000", "cccc0000", "b2");
        rclone
            .write(std::slice::from_ref(&cloud), &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        let root = dir.path().join("remote");
        std::fs::create_dir_all(root.join("Photos/2024")).unwrap();
        std::fs::write(root.join("Photos/a.jpg"), "a").unwrap();
        std::fs::write(root.join("Photos/2024/b.jpg"), "b").unwrap();
        rclone
            .env
            .insert("FAKE_RCLONE_ROOT".into(), root.to_string_lossy().into_owned());
        let copy = dir.path().join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join("stale.txt"), "old").unwrap();
        let (mut stats, mut messages) = (Vec::new(), Vec::new());
        let redact = Redactor::new(["secret-token"]);
        let cancel = CancellationToken::new();
        rclone
            .sync_into(
                &cloud,
                "Photos",
                &copy,
                "512K",
                &redact,
                &|_| false,
                false,
                &mut |s| stats.push(s.clone()),
                &mut |m| messages.push(m.to_string()),
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(copy.join("2024/b.jpg")).unwrap(), "b");
        assert!(!copy.join("stale.txt").exists());
        assert_eq!(stats.last().unwrap()["transfers"], 2);
        assert!(messages.iter().any(|m| m == "a.jpg: Copied (new)"), "{messages:?}");
        // The remote is only read: nothing is written there.
        assert!(!root.join("Photos/stale.txt").exists());
        // For an operation that asks for each request these lines are in its extended log, and not in the other one.
        std::fs::write(root.join("Photos/c.jpg"), "c").unwrap();
        let (book, _) = steps::Book::open(&dir.path().join("steps.db"));
        let (said, nothing) = (messages.len(), |_: &str| false);
        let (mut of_stats, mut of_messages) = (|_: &Value| {}, |m: &str| messages.push(m.to_string()));
        let (stats, words): (OnStats<'_>, OnMessage<'_>) = (&mut of_stats, &mut of_messages);
        let again = rclone.sync_into(&cloud, "Photos", &copy, "", &redact, &nothing, false, stats, words, &cancel);
        steps::of(book.of(1, true), again).await.unwrap();
        let told = steps::tests::told(&book, 1);
        let copied = |one: &(String, &str, String)| one.1 == "detail" && one.2.contains("c.jpg: Copied (new)");
        assert!(
            told.iter().any(copied)
                && told[0].2.starts_with("Start: rclone sync ")
                && told[0].2.contains(" --log-level=DEBUG "),
            "{told:?}"
        );
        assert_eq!(messages.len(), said, "{messages:?}");
        let err = rclone
            .sync_into(
                &cloud,
                "Missing",
                &copy,
                "",
                &redact,
                &|_| false,
                false,
                &mut |_| {},
                &mut |_| {},
                &cancel,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "download_failed");
        assert!(err.text.contains("directory not found"), "{}", err.text);
        // With its server off it says so, and not the code that rclone ended with.
        let off = rclone
            .sync_into(
                &cloud,
                "Off",
                &copy,
                "",
                &redact,
                &|_| false,
                false,
                &mut |_| {},
                &mut |_| {},
                &cancel,
            )
            .await
            .unwrap_err();
        assert!(
            off.code == "download_failed" && off.text.ends_with("connection refused"),
            "{}",
            off.text
        );
        let absent = Rclone::new(
            "/nonexistent/rclone",
            BTreeMap::new(),
            dir.path().join("x"),
            dir.path().join("k"),
        );
        let err = absent
            .sync_into(
                &cloud,
                "",
                &copy,
                "",
                &redact,
                &|_| false,
                false,
                &mut |_| {},
                &mut |_| {},
                &cancel,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "rclone_missing");
    }

    /// Of a service of which rclone compares no time, a file that changed and is as large as before is brought all the same,
    /// newer or older; not one that is as it was, nor one of now, and it is all told as one download.
    #[tokio::test]
    async fn a_change_that_keeps_the_size_is_brought() {
        let dir = tempfile::tempdir().unwrap();
        let mut rclone = fake_rclone(dir.path());
        let (mega, b2) = (remote("cccc0000", "cccc0000", "mega"), remote("dddd0000", "dddd0000", "b2"));
        rclone
            .write(&[mega.clone(), b2.clone()], &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        let (root, copy) = (dir.path().join("remote"), dir.path().join("copy"));
        for folder in [&root.join("Docs/sub"), &copy] {
            std::fs::create_dir_all(folder).unwrap();
        }
        rclone
            .env
            .insert("FAKE_RCLONE_ROOT".into(), root.to_string_lossy().into_owned());
        let now = std::time::SystemTime::now();
        // Written so many hours ago.
        let write = |name: &str, text: &str, hours: u64| {
            let file = root.join("Docs").join(name);
            std::fs::write(&file, text).unwrap();
            let file = std::fs::File::open(&file).unwrap();
            file.set_modified(now - Duration::from_secs(hours * 3600)).unwrap();
        };
        let bring = async |from: &Remote| {
            let (mut stats, mut messages) = (Value::Null, Vec::new());
            let (redact, cancel) = (Redactor::new([""; 0]), CancellationToken::new());
            let (mut on_stats, mut on_message) = (|s: &Value| stats = s.clone(), |m: &str| messages.push(m.to_string()));
            let brought = rclone.sync_into(
                from,
                "Docs",
                &copy,
                "",
                &redact,
                &|path| path.starts_with("closed"),
                false,
                &mut on_stats,
                &mut on_message,
                &cancel,
            );
            let unread = brought.await.unwrap();
            assert!(unread.items.is_empty() && unread.count == 0, "{unread:?}");
            let said = messages.into_iter().find(|said| said.contains("as large as before"));
            (stats["transfers"].as_u64().unwrap(), said)
        };
        let held = |name: &str| std::fs::read_to_string(copy.join(name)).unwrap();
        for (name, hours) in [("newer", 9), ("sub/older", 9), ("same", 9), ("untimed", 9)] {
            write(name, "one", hours);
        }
        assert_eq!(bring(&mega).await, (4, None));
        assert_eq!(bring(&mega).await, (0, None));
        write("newer", "two", 1);
        write("sub/older", "two", 90);
        write("same", "two", 9);
        write("untimed", "two", 9);
        write("longer", "as new", 1);
        let said = "Downloaded again, for they are as large as before and of another time: 2";
        assert_eq!(bring(&mega).await, (3, Some(said.to_string())));
        assert_eq!(
            ["newer", "sub/older", "same", "untimed"].map(held),
            ["two", "two", "one", "one"]
        );
        assert_eq!(bring(&mega).await, (0, None));
        // A server that is asked for the time of each file is asked for several together.
        assert_eq!(std::fs::read_to_string(dir.path().join("remote.times")).unwrap(), "at once");
        // So it is beside a folder that cannot be listed, which the backup leaves out.
        std::fs::create_dir(root.join("Docs/closed")).unwrap();
        write("same", "six", 2);
        assert_eq!(bring(&mega).await, (1, Some(said.replace('2', "1"))));
        assert_eq!(held("same"), "six");
        std::fs::remove_dir(root.join("Docs/closed")).unwrap();
        // Nobody lists one more time what rclone compares by itself: the server is off for a listing.
        write("newer", "six", 1);
        std::fs::write(root.join("away"), "").unwrap();
        assert_eq!(bring(&b2).await, (2, None));
        assert!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with("names-"))
        );
    }

    /// What is no more in the storage goes from the copy also beside what cannot be read there, be it left out of the backup or
    /// not. What the copy has of that stays as it was.
    #[tokio::test]
    async fn what_is_gone_goes_beside_what_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (root, copy) = (dir.path().join("remote"), dir.path().join("copy"));
        let rclone = fake_rclone_reading(dir.path(), &root);
        let cloud = remote("cccc0000", "cccc0000", "b2");
        rclone
            .write(std::slice::from_ref(&cloud), &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        let write = |file: PathBuf, text: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let closed = ["closed [1]*{a,b}?.txt", "closed-folder/inside"];
        for name in ["stays", closed[0], closed[1]] {
            write(root.join("Docs").join(name), "new");
        }
        for (nobody_misses, missing) in [(false, 2), (true, 0)] {
            for name in ["gone", "gone-folder/inside", closed[0], closed[1]] {
                write(copy.join(name), "as it was");
            }
            let (mut stats, mut messages) = (Value::Null, Vec::new());
            let (redact, cancel) = (Redactor::new([""; 0]), CancellationToken::new());
            let brought = rclone
                .sync_into(
                    &cloud,
                    "Docs",
                    &copy,
                    "",
                    &redact,
                    &|path| nobody_misses && path.starts_with("closed"),
                    false,
                    &mut |s| stats = s.clone(),
                    &mut |m| messages.push(m.to_string()),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(brought.count, missing, "{messages:?}");
            let held = |name: &str| std::fs::read_to_string(copy.join(name)).unwrap_or_default();
            assert_eq!(["stays", closed[0], closed[1]].map(held), ["new", "as it was", "as it was"]);
            assert!(
                !copy.join("gone").exists() && !copy.join("gone-folder").exists(),
                "{messages:?}"
            );
            // It is told as one download.
            assert_eq!(stats["transfers"], json!(u64::from(!nobody_misses)), "{stats}");
        }
        // With one more than are known by their names it is not a matter of some files: nothing goes.
        for n in 2..=UNREAD_KEPT {
            write(root.join("Docs").join(format!("closed-{n}")), "");
        }
        write(copy.join("gone"), "as it was");
        let (redact, cancel) = (Redactor::new([""; 0]), CancellationToken::new());
        let brought = rclone
            .sync_into(
                &cloud,
                "Docs",
                &copy,
                "",
                &redact,
                &|_| false,
                false,
                &mut |_| {},
                &mut |_| {},
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!((brought.count, brought.items.len()), (1001, UNREAD_KEPT));
        assert!(copy.join("gone").exists());
    }

    /// The notebooks of OneNote, which rclone cannot download and says nothing of by itself, are among what is told not to have
    /// come.
    #[tokio::test]
    async fn the_notebooks_of_onenote_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("remote");
        let rclone = fake_rclone_reading(dir.path(), &root);
        let drive = remote("cccc0000", "cccc0000", "onedrive");
        rclone
            .write(std::slice::from_ref(&drive), &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        std::fs::create_dir_all(root.join("Documents")).unwrap();
        for name in ["letter.docx", "Notes.one"] {
            std::fs::write(root.join("Documents").join(name), "x").unwrap();
        }
        let (redact, cancel) = (Redactor::new([""; 0]), CancellationToken::new());
        let copy = dir.path().join("copy");
        let brought = rclone
            .sync_into(
                &drive,
                "",
                &copy,
                "",
                &redact,
                &|_| false,
                false,
                &mut |_| {},
                &mut |_| {},
                &cancel,
            )
            .await
            .unwrap();
        let told: Vec<String> = brought.items.iter().map(|one| format!("{}: {}", one.item, one.why)).collect();
        assert_eq!(told, ["Documents/Notes.one: can't open a OneNote file"]);
        assert!(copy.join("Documents/letter.docx").exists());
    }

    /// What an FTP server hides comes too, wherever it is in the folder, and the server is asked for it only where nothing is
    /// lost so: not one that shows all of it with exact times, nor one that does not take the question as it is meant.
    #[tokio::test]
    async fn what_an_ftp_server_hides_comes_too() {
        const ALL: [&str; 10] = [
            "index.html",
            ".htaccess",
            ".env",
            ".user.ini",
            "sub/page.html",
            "sub/.env",
            "sub/deeper/.env",
            ".profile",
            "two words/page.html",
            "two words/.env",
        ];
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("remote");
        let rclone = fake_rclone_reading(dir.path(), &root);
        let write = |file: &str, text: &str, seconds: u64| {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            let file = std::fs::File::open(&file).unwrap();
            file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_027 + seconds))
                .unwrap();
        };
        for (folder, files) in [
            ("top", &ALL[..6]),
            ("deep", &["index.html", "sub/page.html", "sub/deeper/.env"]),
            ("bare", &ALL[7..8]),
            ("words", &[ALL[0], ALL[4], ALL[8], ALL[9]]),
        ] {
            for file in files {
                write(&format!("{folder}/{file}"), "x", 0);
            }
        }
        let bring = async |host: &str, option: &str, folder: &str, copy: &Path| {
            let mut server = remote("cccc0000", "cccc0000", "ftp");
            server.options.insert("host".into(), host.into());
            if !option.is_empty() {
                server.options.insert("force_list_hidden".into(), option.into());
            }
            rclone
                .write(std::slice::from_ref(&server), &BTreeMap::new(), &BTreeSet::new())
                .await
                .unwrap();
            let (redact, cancel, mut said) = (Redactor::new([""; 0]), CancellationToken::new(), Vec::new());
            let brought = rclone
                .sync_into(
                    &server,
                    folder,
                    copy,
                    "",
                    &redact,
                    &|_| false,
                    false,
                    &mut |_| {},
                    &mut |m| said.push(m.to_string()),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(brought, Unread::default());
            let held: Vec<&str> = ALL.into_iter().filter(|file| copy.join(file).exists()).collect();
            let has = |words: &str| said.iter().any(|said| said.contains(words));
            (held, has("asked for what is hidden"), has("hides some files"))
        };
        let shown = [ALL[0], ALL[4]];
        for (host, option, folder, held, asked, told) in [
            ("nas.lan", "", "top", &ALL[..6], true, true),
            ("nas.lan", "", "deep", &[ALL[0], ALL[4], ALL[6]], true, false),
            ("nas.lan", "", "bare", &ALL[7..8], true, true),
            ("nas.lan", "", "words", &[ALL[0], ALL[4], ALL[8], ALL[9]], true, true),
            // By the option of the storage.
            ("nas.lan", "false", "top", &shown, false, false),
            ("nas.lan", "true", "top", &ALL[..6], true, false),
            ("exact.lan", "", "top", &ALL[..6], false, false),
            ("odd.lan", "", "top", &shown, false, false),
            ("half.lan", "", "top", &shown, false, false),
            ("top.lan", "", "top", &shown, false, false),
            ("words.lan", "", "top", &ALL[..6], true, true),
            ("words.lan", "", "words", &[ALL[0], ALL[4], ALL[8]], false, false),
        ] {
            let copy = tempfile::tempdir().unwrap();
            let brought = bring(host, option, folder, copy.path()).await;
            assert_eq!(brought, (held.to_vec(), asked, told), "{host} {option} {folder}");
        }
        // One of them that changed and is as large as before is brought again, as any other.
        let copy = tempfile::tempdir().unwrap();
        bring("nas.lan", "", "top", copy.path()).await;
        write("top/.htaccess", "y", 600);
        bring("nas.lan", "", "top", copy.path()).await;
        assert_eq!(std::fs::read_to_string(copy.path().join(".htaccess")).unwrap(), "y");
    }

    /// A path is a pattern of rclone's for itself alone.
    #[test]
    fn a_path_as_a_pattern() {
        for (path, pattern) in [
            ("a b/c.txt", "/a b/c.txt"),
            ("lost+found", "/lost+found"),
            ("[1]*{a,b}?\\d", "/\\[1\\]\\*\\{a,b\\}\\?\\\\d"),
            ("two\nlines", "/two?lines"),
            ("ends with one ", "/ends with one?"),
        ] {
            assert_eq!(as_pattern(path), pattern);
        }
    }

    /// The rclone of the engine, when QUICKREST_TEST_ENGINE names one, brings all that it can from a folder in which some
    /// cannot be read. Those are told by their names, and stay in the copy as they were, whatever characters they have; what
    /// is no more there goes from it.
    #[tokio::test]
    async fn real_engine_brings_what_it_can() {
        use std::os::unix::fs::PermissionsExt as _;
        let Ok(binary) = std::env::var("QUICKREST_TEST_ENGINE") else {
            return;
        };
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("rclone/rclone.conf");
        let env = [
            ("PATH", "/nonexistent".to_string()),
            ("HOME", dir.path().to_string_lossy().into_owned()),
            ("RCLONE_CONFIG", conf.to_string_lossy().into_owned()),
        ];
        let env = env.into_iter().map(|(name, value)| (name.to_string(), value)).collect();
        let rclone = Rclone::new(&binary, env, conf, dir.path().join("known_hosts")).engine();
        let disk = remote("cccc0000", "cccc0000", "local");
        rclone
            .write(std::slice::from_ref(&disk), &BTreeMap::new(), &BTreeSet::new())
            .await
            .unwrap();
        let (root, copy) = (dir.path().join("disk"), dir.path().join("copy"));
        std::fs::create_dir_all(root.join("gone-folder")).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        let files = ["a[1]*{b,c}?\\d.txt", "(x)+^$.|", "ends with one ", "two\nlines", "{{.*}}"];
        let folders = ["lost+found", "[a-z]*", "in/{one,two}"];
        for name in files.iter().chain(&["stays", "gone", "gone-folder/x"]) {
            std::fs::write(root.join(name), "one").unwrap();
        }
        for name in folders {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("inside"), "one").unwrap();
        }
        let from = root.to_string_lossy().into_owned();
        let bring = async || {
            let mut said = Vec::new();
            let (redact, cancel) = (Redactor::new([""; 0]), CancellationToken::new());
            let brought = rclone
                .sync_into(
                    &disk,
                    &from,
                    &copy,
                    "",
                    &redact,
                    &|path| path == "lost+found",
                    false,
                    &mut |_| {},
                    &mut |m| said.push(m.to_string()),
                    &cancel,
                )
                .await
                .unwrap();
            let mut named: Vec<String> = brought.items.into_iter().map(|one| one.item).collect();
            named.sort();
            (named, said)
        };
        let held = |name: &str| std::fs::read_to_string(copy.join(name)).unwrap_or_default();
        assert_eq!(bring().await.0, [""; 0]);
        assert_eq!(
            (held(files[0]), held("lost+found/inside")),
            ("one".to_string(), "one".to_string())
        );
        for name in files.iter().chain(&["stays"]) {
            std::fs::write(root.join(name), "two, and longer").unwrap();
        }
        std::fs::remove_file(root.join("gone")).unwrap();
        std::fs::remove_dir_all(root.join("gone-folder")).unwrap();
        let mode = |mode: u32| {
            for name in files.iter().chain(&folders) {
                std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        mode(0);
        let (named, said) = bring().await;
        mode(0o755);
        // rclone has a sign of its own for the end of a line.
        let of_rclone = |name: &&str| name.replace('\n', "\u{240a}");
        let mut told: Vec<String> = files.iter().chain(&folders[1..]).map(of_rclone).collect();
        told.sort_unstable();
        assert_eq!(named, told, "{said:?}");
        assert_eq!(held("stays"), "two, and longer");
        assert!(!copy.join("gone").exists() && !copy.join("gone-folder").exists(), "{said:?}");
        for name in files {
            assert_eq!(held(name), "one", "{name:?} {said:?}");
        }
        for name in folders {
            assert_eq!(held(&format!("{name}/inside")), "one", "{name:?} {said:?}");
        }
    }

    /// Which files of a listing are looked at one more time: those that are here as large and of another time, by a name that is
    /// one in the copy.
    #[test]
    fn what_is_as_large_and_of_another_time() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        let began: Timestamp = "2026-12-31T22:00:00Z".parse().unwrap();
        let made: Timestamp = "2026-12-30T10:00:00Z".parse().unwrap();
        let made = u64::try_from(made.as_second()).unwrap();
        for file in [copy.join("a"), copy.join("b\nc"), dir.path().join("outside")] {
            std::fs::write(&file, "12345").unwrap();
            let file = std::fs::File::open(&file).unwrap();
            file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(made))
                .unwrap();
        }
        let other = |path: &str, size: i64, time: &str| {
            let line = format!(
                " {},\n",
                json!({"Path": path, "Name": "x", "Size": size, "ModTime": time, "IsDir": false})
            );
            Listed::of(&line).unwrap().is_other(&copy, began)
        };
        for (path, size, time, is) in [
            ("a", 5, "2026-12-31T10:00:00+01:00", true),
            ("a", 5, "2026-12-29T10:00:00.5Z", true),
            ("a", 5, "2026-12-30T10:00:02Z", false),
            // The day alone, as of a file that is old: that one, the one before and the one after; and no midnight.
            ("a", 5, "2026-12-30T00:00:00Z", false),
            ("a", 5, "2026-12-29T00:00:00Z", true),
            ("a", 5, "2026-12-31T00:00:00Z", true),
            ("a", 5, "2026-12-30T00:01:00Z", true),
            ("a", 4, "2026-12-31T10:00:00Z", false),
            ("a", -1, "2026-12-31T10:00:00Z", false),
            // Of now, or of a clock that is ahead.
            ("a", 5, "2026-12-31T21:59:59Z", false),
            ("a", 5, "2027-01-01T10:00:00Z", false),
            ("gone", 5, "2026-12-31T10:00:00Z", false),
            ("../outside", 5, "2026-12-31T10:00:00Z", false),
            ("b\nc", 5, "2026-12-31T10:00:00Z", false),
        ] {
            assert_eq!(other(path, size, time), is, "{path} {size} {time}");
        }
        assert!(
            ["[", "]", "", "{}", r#"{"Path": "a", "Size": 5}"#]
                .iter()
                .all(|line| Listed::of(line).is_none())
        );
    }

    /// Files that cannot be read are told from a download that failed, by the lines of the real rclone.
    #[test]
    fn what_a_download_lacks() {
        type Said<'a> = (&'a str, &'a str, &'a str);
        const HERE: &str = "/var/lib/quickrest/staging/abcd1234";
        let heard = |code: i32, came: u64, lines: &[Said<'_>]| {
            let mut heard = Heard::default();
            for (object, kind, message) in lines {
                let level = if message.ends_with(" - ignoring") { "notice" } else { "error" };
                let entry = json!({"level": level, "msg": message, "object": object, "objectType": kind});
                heard.line(&entry, message, HERE, &|path| path == "lost+found");
            }
            heard.line(
                &json!({"level": "notice", "stats": {"transfers": 0, "checks": came}}),
                "",
                HERE,
                &|_| false,
            );
            let told = |one: FileError| format!("{}: {}", one.item, one.why);
            let unread = heard.unread(Some(code))?;
            assert_eq!(unread.count, unread.items.len() as u64);
            Some(unread.items.into_iter().map(told).collect::<Vec<_>>())
        };
        let again: Said<'_> = (
            "",
            "",
            "Attempt 1/3 failed with 2 errors and: error listing \"sub\": permission denied",
        );
        let kept: Said<'_> = (
            "Local file system at /var/lib",
            "*local.Fs",
            "not deleting files as there were IO errors",
        );
        let secret: Said<'_> = (
            "secret",
            "*sftp.Object",
            "Failed to copy: failed to open source object: Open failed: permission denied",
        );
        let sub: Said<'_> = (
            "sub",
            "string",
            "error reading source directory: error listing \"sub\": permission denied",
        );
        let lost: Said<'_> = (
            "lost+found",
            "string",
            "error reading source directory: error listing \"lost+found\": permission denied",
        );
        // The last time through it says what there is to say; one that passed is not in it, nor is what the plan leaves out.
        let both = [
            "sub: error listing \"sub\": permission denied",
            "secret: Open failed: permission denied",
        ];
        assert_eq!(
            heard(
                1,
                9,
                &[
                    secret,
                    sub,
                    ("gone", "*sftp.Object", "Failed to copy: object not found"),
                    kept,
                    again,
                    sub,
                    lost,
                    secret,
                    kept,
                    again
                ]
            )
            .unwrap(),
            both
        );
        assert_eq!(heard(1, 9, &[lost, kept, again]).unwrap(), [""; 0]);
        assert_eq!(
            heard(0, 9, &[secret, kept, again, ("", "", "Attempt 2/3 succeeded")]).unwrap(),
            [""; 0]
        );
        // One that no other try would bring; more is said of it, and it is one.
        let large = "failed to open source object: open file failed: googleapi: Error 403: This file is too large to be exported., exportSizeLimitExceeded";
        let large = [
            ("Book.docx", "*drive.Object", "stat of it failed"),
            ("Book.docx", "*drive.Object", large),
            ("", "", "Can't retry any of the errors - not attempting retries"),
        ];
        assert_eq!(heard(6, 9, &large).unwrap(), ["Book.docx: stat of it failed"]);
        assert_eq!(
            heard(6, 9, &large[1..]).unwrap(),
            ["Book.docx: googleapi: Error 403: This file is too large to be exported., exportSizeLimitExceeded"]
        );
        // Of two with one name it says so, and that all went well.
        let twice = [("Photos", "string", "Duplicate directory found in source - ignoring")];
        assert_eq!(
            heard(0, 9, &twice).unwrap(),
            ["Photos: another one in the same folder has the same name"]
        );
        // The copy here is in the words, and the fault is of the file.
        let long = format!("Failed to copy: open {HERE}/name.1a2b3c4d.partial: file name too long");
        let other =
            format!("Failed to copy: corrupted on transfer: sizes differ src(x) 9 vs dst(Local file system at {HERE}) 8");
        for said in [&long, &other] {
            assert_eq!(
                heard(1, 9, &[("a", "*webdav.Object", said), again]).unwrap().len(),
                1,
                "{said}"
            );
        }
        // The copy cannot be written, the folder asked for is not there, the account was closed, nothing at all came.
        let closed = format!("Failed to copy: open {HERE}/a.1a2b3c4d.partial: permission denied");
        assert_eq!(heard(1, 9, &[secret, ("a", "*sftp.Object", &closed), again]), None);
        let root = (
            "sftp://user@nas:22//x",
            "*sftp.Fs",
            "error reading source root directory: directory not found",
        );
        assert_eq!(heard(3, 9, &[root, kept, again]), None);
        assert_eq!(heard(7, 9, &[secret, again]), None);
        assert_eq!(
            heard(1, 9, &[secret, ("", "", "Fatal error received - not attempting retries")]),
            None
        );
        assert_eq!(heard(1, 0, &[secret, again]), None);
    }

    #[tokio::test]
    async fn signs_in_to_jottacloud_with_a_login_token() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(dir.path());
        let found = rclone.jottacloud_login(" Zm9vYmFy== ").await.unwrap();
        assert_eq!(found["client_id"], "jottacli");
        assert_eq!(found["tokenURL"], "https://id.example/token");
        assert!(found[TOKEN].starts_with('{') && found[TOKEN].contains("Zm9vYmFy=="));
        assert!(!found.contains_key("configVersion") && !found.contains_key("type"));
        // The setup's own file is gone.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("rclone")).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
        let refused = rclone.jottacloud_login("bad-token").await.unwrap_err();
        assert_eq!(refused.code, "login_failed");
        assert!(refused.text.contains("invalid_grant"));
        for wrong in ["", "has space", "x;rm", &"a".repeat(LOGIN_TOKEN_LIMIT + 1)] {
            assert_eq!(rclone.jottacloud_login(wrong).await.unwrap_err().code, "login_token_invalid");
        }
        // Every Jottacloud section says which sign-in made it.
        let mut remote = remote("aaaa2222", "jotta", JOTTACLOUD);
        remote.secret_names = vec![TOKEN.into()];
        let secrets = [(
            "aaaa2222".to_string(),
            [(TOKEN.to_string(), "{}".to_string())].into_iter().collect(),
        )]
        .into_iter()
        .collect();
        rclone.write(&[remote], &secrets, &BTreeSet::new()).await.unwrap();
        let text = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(text.contains("configVersion = 1\n"), "{text}");
    }
}
