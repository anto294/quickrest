//! The extended log: what each operation did, step by step.
//!
//! The log of an operation in history.db is short, and says how it went. This one is for who wants to know why: each program
//! that was started and what it was told, how it ended and after how long, each new try (restic's, rclone's, QuickRest's own),
//! what was waited for; and, for a plan that asks for it, each request that rclone makes to its storage.
//!
//! It has a database of its own, steps.db, for nothing depends on it. What is said goes to a thread that writes it, and
//! nobody waits: a disk that is slow, or full, costs lines here, which are counted, and never a backup. One that is damaged is
//! begun again. It cleans itself: lines older than `KEEP_DAYS` go, and past `KEEP_LINES` the oldest. Of an operation that says
//! very much the last lines are kept, for they say how it ended; and its requests, which are the most, take no room from its
//! steps, nor those from what went wrong.
//!
//! Who starts a program does not know for which operation it does: that is kept with the task that works for it (`of`), where
//! `say` and `started` find it. Outside of an operation they say nothing. What the operations say of themselves comes by
//! `Engine::log`.

use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use regex::Regex;
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::consts::{SOURCE_RCLONE, SOURCE_RESTIC};
use crate::{history, text};

/// Lines older than this many days are dropped.
const KEEP_DAYS: f64 = 30.0;
/// Past this many lines, of all the operations together, the oldest are dropped.
const KEEP_LINES: i64 = 300_000;
/// The lines of one operation that are kept, by their kind (`Level::kind`): the requests, the steps, what went wrong. Past
/// them its oldest ones go.
const MOST: [u32; 3] = if cfg!(test) { [50, 30, 20] } else { [20_000, 5_000, 5_000] };
/// How many lines more than those there may be for a while: the oldest go so many at a time.
const MORE: u32 = if cfg!(test) { 10 } else { 1_000 };
/// The characters of a line that are kept, at most.
const LINE_MAX: usize = 4_000;
/// The lines that may wait to be written: past them they are lost, and counted.
const QUEUE: usize = 20_000;
/// What comes within this time is written at once.
const WRITE_EVERY: Duration = Duration::from_millis(300);
/// The lines written at once, at most.
const BATCH: usize = 2_000;
/// The longest page of them.
pub const PAGE_MAX: i64 = 1_000;

/// The tables.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS steps (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    op INTEGER NOT NULL,
    at REAL NOT NULL,
    source TEXT NOT NULL,
    level INTEGER NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS steps_op ON steps (op, id);
CREATE INDEX IF NOT EXISTS steps_at ON steps (at);
";

/// Words of something that went wrong, as the page finds them in a log.
static BAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:fail(?:ed|ure)?|errors?|fatal|refused|denied|panic|cannot|could not)\b").expect("a valid pattern")
});
/// Words of a new try, or of something to look at.
static AGAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:warn(?:ing)?|retry(?:ing)?|retries|trying again|try again|rate limit(?:ed)?|too many requests)\b")
        .expect("a valid pattern")
});

// ---------------------------
//   Level
// ---------------------------
/// How much a line matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// One of very many: a request to a storage.
    Detail,
    /// A step.
    Step,
    /// Something to look at: a new try, what was left out.
    Warning,
    /// Something went wrong.
    Error,
}

// ---------------------------
//   Level impl
// ---------------------------
impl Level {
    /// The names of them all, as the API has them.
    pub const NAMES: [&'static str; 4] = ["detail", "step", "warning", "error"];

    /// That of some words.
    #[must_use]
    pub fn of(words: &str) -> Self {
        if AGAIN.is_match(words) {
            Self::Warning
        } else if BAD.is_match(words) {
            Self::Error
        } else {
            Self::Step
        }
    }

    /// Which kind it is of, among those of `MOST`: a request, a step, something that went wrong.
    const fn kind(self) -> usize {
        match self {
            Self::Detail => 0,
            Self::Step => 1,
            Self::Warning | Self::Error => 2,
        }
    }

    /// The one with a name of NAMES.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        let all = [Self::Detail, Self::Step, Self::Warning, Self::Error];
        all.into_iter()
            .zip(Self::NAMES)
            .find_map(|(level, one)| (one == name).then_some(level))
    }
}

// ---------------------------
//   Step
// ---------------------------
/// A line, as the page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    /// Its number: a later one has a larger one.
    pub id: i64,
    /// When, in Unix time.
    pub at: f64,
    /// Who says it: quickrest, restic, rclone or hook.
    pub source: String,
    /// One of `Level::NAMES`.
    pub level: &'static str,
    /// The words.
    pub text: String,
}

// ---------------------------
//   Asked
// ---------------------------
/// Which lines of an operation are wanted.
#[derive(Debug, Clone)]
pub struct Asked {
    /// The operation.
    pub op: i64,
    /// Those after a number, the first of them; without it the last ones.
    pub after: Option<i64>,
    /// The last ones before a number.
    pub before: Option<i64>,
    /// Those that matter as much as this, or more.
    pub least: Level,
    /// Those of one source.
    pub source: Option<String>,
    /// Those with some words in them, in any case.
    pub words: Option<String>,
    /// How many, at most.
    pub limit: i64,
}

// ---------------------------
//   Job
// ---------------------------
/// What the thread that writes is asked for.
enum Job {
    /// To write a line.
    Say {
        /// The operation.
        op: i64,
        /// When, in Unix time.
        at: f64,
        /// Who says it.
        source: String,
        /// How much it matters.
        level: Level,
        /// The words.
        text: String,
    },
    /// To leave an operation no more lines of a kind than there may be.
    Trim {
        /// The operation.
        op: i64,
        /// The kind.
        kind: usize,
    },
    /// To forget all of some operations.
    Forget(Vec<i64>),
    /// To drop what is old, as of a time.
    Purge(f64),
    /// To say when all that was asked before is done.
    Done(SyncSender<()>),
    /// To end.
    End,
}

// ---------------------------
//   opened
// ---------------------------
/// The database at path, made when there is none.
fn opened(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    // Before the tables are made: what is dropped gives its room back.
    db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

// ---------------------------
//   begun
// ---------------------------
/// The same, begun again when the one that is there is damaged: nothing depends on what it has.
fn begun(path: &Path, damaged: bool) -> rusqlite::Result<Connection> {
    let made = if damaged { None } else { opened(path).ok() };
    made.map_or_else(
        || {
            for suffix in ["", "-wal", "-shm"] {
                let mut name = path.as_os_str().to_owned();
                name.push(suffix);
                let _ = std::fs::remove_file(PathBuf::from(name));
            }
            opened(path)
        },
        Ok,
    )
}

// ---------------------------
//   written
// ---------------------------
/// Do some jobs in one write.
fn written(db: &mut Connection, jobs: &[Job]) -> rusqlite::Result<()> {
    let all = db.transaction()?;
    for job in jobs {
        match job {
            Job::Say {
                op,
                at,
                source,
                level,
                text,
            } => {
                let sql = "INSERT INTO steps (op, at, source, level, text) VALUES (?1, ?2, ?3, ?4, ?5)";
                all.prepare_cached(sql)?
                    .execute(params![op, at, source, *level as i64, text])?;
            }
            Job::Trim { op, kind } => {
                let sql = "DELETE FROM steps WHERE op = ?1 AND MIN(level, 2) = ?2 AND id <= (SELECT id FROM steps \
                           WHERE op = ?1 AND MIN(level, 2) = ?2 ORDER BY id DESC LIMIT 1 OFFSET ?3)";
                let kind_of_all = u8::try_from(*kind).unwrap_or(0);
                all.execute(sql, params![op, kind_of_all, MOST[*kind]])?;
            }
            Job::Forget(ops) => {
                for op in ops {
                    all.execute("DELETE FROM steps WHERE op = ?1", params![op])?;
                }
            }
            Job::Purge(now) => {
                all.execute("DELETE FROM steps WHERE at < ?1", params![now - KEEP_DAYS * 86400.0])?;
                let sql = "DELETE FROM steps WHERE id <= (SELECT id FROM steps ORDER BY id DESC LIMIT 1 OFFSET ?1)";
                all.execute(sql, params![KEEP_LINES])?;
            }
            Job::Done(_) | Job::End => {}
        }
    }
    all.commit()?;
    if jobs.iter().any(|job| matches!(job, Job::Purge(_) | Job::Forget(_))) {
        db.execute_batch("PRAGMA incremental_vacuum")?;
    }
    Ok(())
}

// ---------------------------
//   done
// ---------------------------
/// Do some jobs; when they cannot be done, once more in the database opened again, or begun again where it is damaged. What
/// cannot be written then either is lost, and the next ones try again.
fn done(db: &mut Option<Connection>, path: &Path, jobs: &[Job]) {
    let damaged = match db.as_mut().map(|db| written(db, jobs)) {
        Some(Ok(())) => return,
        Some(Err(err)) => history::is_damaged(&err),
        None => false,
    };
    // Closed before another is made in its place: as it is closed it takes its journal away, by the name that the new one has.
    drop(db.take());
    *db = begun(path, damaged).ok();
    if let Some(db) = db {
        let _ = written(db, jobs);
    }
}

// ---------------------------
//   write
// ---------------------------
/// Write what is asked for until it is asked to end.
fn write(db: Connection, path: &Path, jobs: &Receiver<Job>) {
    let mut db = Some(db);
    let mut ends = false;
    while !ends && let Ok(first) = jobs.recv() {
        let until = Instant::now() + WRITE_EVERY;
        let mut batch = vec![first];
        while batch.len() < BATCH && !matches!(batch.last(), Some(Job::Done(_) | Job::End)) {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(next) = jobs.recv_timeout(left) else { break };
            batch.push(next);
        }
        done(&mut db, path, &batch);
        for job in batch {
            match job {
                Job::Done(told) => drop(told.send(())),
                Job::End => ends = true,
                _ => {}
            }
        }
    }
}

// ---------------------------
//   Book
// ---------------------------
/// The extended logs of all the operations.
pub struct Book {
    /// Where they are.
    path: PathBuf,
    /// What the thread that writes them is to do.
    jobs: SyncSender<Job>,
    /// That thread.
    writer: Option<JoinHandle<()>>,
}

// ---------------------------
//   Book impl
// ---------------------------
impl Book {
    /// Those in a file, made when there is none; and why they cannot be kept, when that is so: then nothing is. Blocking.
    pub fn open(path: &Path) -> (Arc<Self>, Option<String>) {
        let (jobs, asked) = sync_channel(QUEUE);
        let made = begun(path, false).map_err(|err| err.to_string()).and_then(|db| {
            let (thread, path) = (std::thread::Builder::new().name("steps".into()), path.to_path_buf());
            thread.spawn(move || write(db, &path, &asked)).map_err(|err| err.to_string())
        });
        let (writer, problem) = made.map_or_else(|err| (None, Some(err)), |writer| (Some(writer), None));
        let path = path.to_path_buf();
        (Arc::new(Self { path, jobs, writer }), problem)
    }

    /// What takes the steps of an operation that begins; detailed when each request of rclone is to be among them. Those that
    /// have its number already are of a history that is gone, as when an older copy of it was put back.
    pub fn begin(&self, op: i64, detailed: bool) -> Steps {
        self.forget(vec![op]);
        self.of(op, detailed)
    }

    /// What takes the steps of an operation.
    pub fn of(&self, op: i64, detailed: bool) -> Steps {
        Steps(Arc::new(Taken {
            op,
            detailed,
            jobs: self.jobs.clone(),
            said: Default::default(),
            lost: AtomicU64::new(0),
        }))
    }

    /// Forget those of some operations.
    pub fn forget(&self, ops: Vec<i64>) {
        let _ = self.jobs.try_send(Job::Forget(ops));
    }

    /// Drop those that are old.
    pub fn purge(&self, now: f64) {
        let _ = self.jobs.try_send(Job::Purge(now));
    }

    /// Wait until what was said before is written. Blocking.
    pub fn settle(&self) {
        let (told, done) = sync_channel(1);
        if self.jobs.send(Job::Done(told)).is_ok() {
            let _ = done.recv();
        }
    }

    /// A page of an operation's, the oldest first: {steps, more: whether there are others on the side that was read from,
    /// levels: how many there are in all, by level}. All that was said before is there. Blocking.
    pub fn page(&self, asked: &Asked) -> rusqlite::Result<Value> {
        self.settle();
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(2))?;
        let forward = asked.after.is_some();
        let (side, order, from) = match (asked.after, asked.before) {
            (Some(after), _) => (">", "ASC", after),
            (None, before) => ("<", "DESC", before.unwrap_or(i64::MAX)),
        };
        let limit = asked.limit.clamp(1, PAGE_MAX);
        let sql = format!(
            "SELECT id, at, source, level, text FROM steps WHERE op = ?1 AND id {side} ?2 AND level >= ?3 \
             AND (?4 IS NULL OR source = ?4) AND (?5 IS NULL OR instr(lower(text), lower(?5)) > 0) \
             ORDER BY id {order} LIMIT ?6"
        );
        let mut statement = db.prepare(&sql)?;
        let values = params![asked.op, from, asked.least as i64, asked.source, asked.words, limit + 1];
        let rows = statement.query_map(values, |row| {
            let level: u8 = row.get(3)?;
            Ok(Step {
                id: row.get(0)?,
                at: row.get(1)?,
                source: row.get(2)?,
                level: Level::NAMES.get(usize::from(level)).copied().unwrap_or("step"),
                text: row.get(4)?,
            })
        })?;
        let mut steps = rows.collect::<rusqlite::Result<Vec<Step>>>()?;
        let more = i64::try_from(steps.len()).unwrap_or(i64::MAX) > limit;
        steps.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        if !forward {
            steps.reverse();
        }
        let mut levels = [0_i64; Level::NAMES.len()];
        let mut counted = db.prepare("SELECT level, COUNT(*) FROM steps WHERE op = ?1 GROUP BY level")?;
        let counts = counted.query_map(params![asked.op], |row| Ok((row.get::<_, u8>(0)?, row.get::<_, i64>(1)?)))?;
        for count in counts {
            let (level, many) = count?;
            if let Some(place) = levels.get_mut(usize::from(level)) {
                *place = many;
            }
        }
        let levels: serde_json::Map<String, Value> = Level::NAMES
            .iter()
            .zip(levels)
            .map(|(name, many)| ((*name).to_string(), json!(many)))
            .collect();
        Ok(json!({"steps": steps, "more": more, "levels": levels}))
    }
}

impl Drop for Book {
    /// What was said is written before it is closed.
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = self.jobs.send(Job::End);
            let _ = writer.join();
        }
    }
}

// ---------------------------
//   Taken
// ---------------------------
/// What the steps of an operation go by.
struct Taken {
    /// The operation.
    op: i64,
    /// Whether each request of rclone is among them.
    detailed: bool,
    /// The thread that writes them.
    jobs: SyncSender<Job>,
    /// How many were said of each kind.
    said: [AtomicU64; MOST.len()],
    /// How many more there were that the thread did not take.
    lost: AtomicU64,
}

// ---------------------------
//   Steps
// ---------------------------
/// Takes the steps of one operation.
#[derive(Clone)]
pub struct Steps(Arc<Taken>);

// ---------------------------
//   Steps impl
// ---------------------------
impl Steps {
    /// Add one. Safe from any thread, it never waits.
    pub fn say(&self, source: &str, level: Level, words: &str) {
        if !self.told(source, level, words) {
            self.0.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let kind = level.kind();
        let said = self.0.said[kind].fetch_add(1, Ordering::Relaxed) + 1;
        let over = said.saturating_sub(MOST[kind].into());
        if over > 0 && over.is_multiple_of(MORE.into()) {
            self.trim(kind);
        }
    }

    /// Have the oldest of a kind go, past those that there may be.
    fn trim(&self, kind: usize) {
        let _ = self.0.jobs.try_send(Job::Trim { op: self.0.op, kind });
    }

    /// Whether the thread that writes took a line.
    fn told(&self, source: &str, level: Level, words: &str) -> bool {
        let words = text::one_line(words.trim_end());
        let asked = self.0.jobs.try_send(Job::Say {
            op: self.0.op,
            at: history::now(),
            source: source.to_string(),
            level,
            text: text::clip(&words, LINE_MAX),
        });
        // With nobody to write them there is no log to lack a line.
        !matches!(asked, Err(TrySendError::Full(_)))
    }

    /// Say how many were not kept, when some were not.
    pub fn end(&self, source: &str) {
        let mut gone = self.0.lost.swap(0, Ordering::Relaxed);
        for (kind, (said, most)) in self.0.said.iter().zip(MOST).enumerate() {
            let over = said.load(Ordering::Relaxed).saturating_sub(most.into());
            if over > 0 {
                said.fetch_sub(over, Ordering::Relaxed);
                self.trim(kind);
                gone += over;
            }
        }
        if gone > 0 {
            let words = format!("{gone} lines of this log were not kept, the oldest: there were too many");
            self.told(source, Level::Step, &words);
        }
    }
}

tokio::task_local! {
    /// What takes the steps of the operation that this task works for.
    static OF: Steps;
}

// ---------------------------
//   of
// ---------------------------
/// Do some work for an operation: what it starts is said among the steps of that one.
pub async fn of<W: Future>(steps: Steps, work: W) -> W::Output {
    OF.scope(steps, work).await
}

// ---------------------------
//   say
// ---------------------------
/// Add a step to the operation that this task works for; nothing outside of one.
pub fn say(source: &str, level: Level, words: &str) {
    let _ = OF.try_with(|steps| steps.say(source, level, words));
}

// ---------------------------
//   detail
// ---------------------------
/// Whether this task works for an operation, and then whether each request of rclone is to be said.
pub fn detail() -> Option<bool> {
    OF.try_with(|steps| steps.0.detailed).ok()
}

// ---------------------------
//   lasted
// ---------------------------
/// A time in words, for a line: "0.4 s", "12 min 4 s", "3 h 20 min".
#[must_use]
pub fn lasted(time: Duration) -> String {
    let seconds = time.as_secs();
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, 0..10) => format!("{:.1} s", time.as_secs_f64()),
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

// ---------------------------
//   meaning
// ---------------------------
/// What an exit code of restic's or of rclone's means, when it has a meaning of its own.
fn meaning(source: &str, code: i32) -> Option<&'static str> {
    Some(match (source, code) {
        (SOURCE_RESTIC, 3) => "some files could not be read or written",
        (SOURCE_RESTIC, 10) | (SOURCE_RCLONE, 3) => "there is nothing there",
        (SOURCE_RESTIC, 11) => "the repository is locked",
        (SOURCE_RESTIC, 12) => "the key does not open the repository",
        (SOURCE_RCLONE, 5) => "an error that may pass",
        (SOURCE_RCLONE, 7) => "an error that does not pass by itself",
        _ => return None,
    })
}

// ---------------------------
//   Started
// ---------------------------
/// A program that was started for an operation: how it ended is said once it has, or that it was stopped.
pub struct Started {
    /// Where that is said.
    steps: Steps,
    /// Who says it.
    source: &'static str,
    /// What was started, in a word or two.
    what: String,
    /// When.
    since: Instant,
}

// ---------------------------
//   started
// ---------------------------
/// Say that a program is started, with what it is told (without a secret), for the operation that this task works for; and, as
/// a detail, what each one is told (usual, if anything). None outside of one.
pub fn started(source: &'static str, what: &str, line: &str, usual: &str) -> Option<Started> {
    let steps = OF.try_with(Clone::clone).ok()?;
    steps.say(source, Level::Step, &format!("Start: {line}"));
    if !usual.is_empty() {
        steps.say(source, Level::Detail, &format!("Told as always: {usual}"));
    }
    drop(steps);
    running(source, what)
}

// ---------------------------
//   running
// ---------------------------
/// The same for a program whose start is said already: its end is what there is to say.
pub fn running(source: &'static str, what: &str) -> Option<Started> {
    Some(Started {
        steps: OF.try_with(Clone::clone).ok()?,
        source,
        what: what.to_string(),
        since: Instant::now(),
    })
}

// ---------------------------
//   Started impl
// ---------------------------
impl Started {
    /// It ended by itself.
    pub fn ended(self, status: ExitStatus) {
        let (level, how) = match status.code() {
            Some(0) => (Level::Step, "ended well".to_string()),
            Some(code) => {
                let why = meaning(self.source, code).map_or_else(String::new, |why| format!(" ({why})"));
                (Level::Warning, format!("ended with code {code}{why}"))
            }
            None => (Level::Warning, "was killed".to_string()),
        };
        self.over(level, &how);
    }

    /// The same where only what came of it is known.
    pub fn went(self, well: bool) {
        let (level, how) = if well {
            (Level::Step, "ended well")
        } else {
            (Level::Warning, "failed")
        };
        self.over(level, how);
    }

    /// Say how it ended.
    fn over(mut self, level: Level, how: &str) {
        let after = lasted(self.since.elapsed());
        let what = std::mem::take(&mut self.what);
        self.steps
            .say(self.source, level, &format!("End: {what} {how}, after {after}"));
    }

    /// Say what it said itself, a line each.
    pub fn said(&self, words: &str) {
        for line in words.lines().filter(|line| !line.trim().is_empty()) {
            self.steps
                .say(self.source, Level::of(line), &format!("[{}] {line}", self.what));
        }
    }
}

impl Drop for Started {
    /// One whose end was not seen was stopped.
    fn drop(&mut self) {
        if !self.what.is_empty() {
            let after = lasted(self.since.elapsed());
            let words = format!("End: {} was stopped, after {after}", self.what);
            self.steps.say(self.source, Level::Warning, &words);
        }
    }
}

#[cfg(test)]
pub mod tests {
    //! Tests, and the helpers with which other modules' tests read an extended log.
    use super::*;
    use crate::consts::{SOURCE_HOOK, SOURCE_QUICKREST};

    /// The words of an operation's steps, each with its source and its level, once all is written.
    pub fn told(book: &Book, op: i64) -> Vec<(String, &'static str, String)> {
        book.settle();
        let page = book.page(&all_of(op)).unwrap();
        let step = |one: &Value| {
            let text = |key: &str| one[key].as_str().unwrap().to_string();
            let level = Level::NAMES.into_iter().find(|level| one["level"] == *level).unwrap();
            (text("source"), level, text("text"))
        };
        page["steps"].as_array().unwrap().iter().map(step).collect()
    }

    /// What asks for all that an operation said.
    pub fn all_of(op: i64) -> Asked {
        Asked {
            op,
            after: None,
            before: None,
            least: Level::Detail,
            source: None,
            words: None,
            limit: PAGE_MAX,
        }
    }

    /// A book in a folder.
    fn book_in(dir: &Path) -> Arc<Book> {
        let (book, problem) = Book::open(&dir.join("steps.db"));
        assert_eq!(problem, None);
        book
    }

    /// A page is the last lines, or those before or after a number; with the source and the level that are asked for. It says
    /// whether there are others, and how many there are of each level.
    #[test]
    fn a_page_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let book = book_in(dir.path());
        let (one, other) = (book.of(7, false), book.of(8, false));
        for (n, level) in [Level::Detail, Level::Step, Level::Warning, Level::Error, Level::Step]
            .into_iter()
            .enumerate()
        {
            one.say(if n == 1 { SOURCE_HOOK } else { SOURCE_RESTIC }, level, &format!("line {n}"));
        }
        other.say(SOURCE_RESTIC, Level::Step, "of another");
        book.settle();
        let read = |asked: Asked| {
            let page = book.page(&asked).unwrap();
            let steps = page["steps"].as_array().unwrap();
            let texts: Vec<String> = steps
                .iter()
                .map(|one| one["text"].as_str().unwrap().replace("line ", ""))
                .collect();
            (
                texts.concat(),
                page["more"].as_bool().unwrap(),
                steps.iter().filter_map(|one| one["id"].as_i64()).collect::<Vec<_>>(),
                page,
            )
        };
        let (texts, more, ids, page) = read(all_of(7));
        assert_eq!((texts.as_str(), more), ("01234", false));
        assert_eq!(page["levels"], json!({"detail": 1, "step": 2, "warning": 1, "error": 1}));
        assert!(ids.is_sorted() && page["steps"][0]["at"].as_f64().unwrap() > 1.7e9);
        let with = |change: &dyn Fn(&mut Asked)| {
            let mut asked = all_of(7);
            change(&mut asked);
            let (texts, more, ..) = read(asked);
            (texts, more)
        };
        assert_eq!(with(&|asked| asked.limit = 2), ("34".into(), true));
        assert_eq!(
            with(&|asked| (asked.limit, asked.before) = (2, Some(ids[3]))),
            ("12".into(), true)
        );
        assert_eq!(
            with(&|asked| (asked.limit, asked.before) = (2, Some(ids[2]))),
            ("01".into(), false)
        );
        assert_eq!(
            with(&|asked| (asked.limit, asked.after) = (2, Some(ids[0]))),
            ("12".into(), true)
        );
        assert_eq!(with(&|asked| asked.after = Some(ids[4])), (String::new(), false));
        assert_eq!(with(&|asked| asked.least = Level::Warning), ("23".into(), false));
        assert_eq!(with(&|asked| asked.source = Some(SOURCE_HOOK.into())), ("1".into(), false));
        assert_eq!(with(&|asked| asked.words = Some("LINE 3".into())), ("3".into(), false));
        // Removed from the history with their operation; the others stay.
        book.forget(vec![7]);
        book.settle();
        assert_eq!(
            read(all_of(7)).3,
            json!({"steps": [], "more": false, "levels": {"detail": 0, "step": 0, "warning": 0, "error": 0}})
        );
        assert_eq!(read(all_of(8)).0, "of another");
    }

    /// Of an operation that says too much the last lines are kept, and its requests take no room from its steps, nor those from
    /// what went wrong: each of its programs is there, and why it failed. How many lines are gone is said, once.
    #[test]
    fn one_that_says_too_much() {
        let dir = tempfile::tempdir().unwrap();
        let book = book_in(dir.path());
        let steps = book.of(1, true);
        steps.say(SOURCE_RESTIC, Level::Step, "Start: restic backup");
        steps.say(SOURCE_RCLONE, Level::Warning, "tried again");
        for n in 0..1000 {
            steps.say(SOURCE_RCLONE, Level::Detail, &format!("request {n}"));
        }
        // While it goes on it has some more than it may keep.
        let requests = |told: &[(String, &str, String)]| {
            let those = told.iter().filter(|one| one.1 == "detail");
            those
                .map(|one| one.2["request ".len()..].parse().unwrap())
                .collect::<Vec<u32>>()
        };
        let so_far = requests(&told(&book, 1));
        assert!(
            (MOST[0] as usize..(MOST[0] + MORE) as usize).contains(&so_far.len()),
            "{}",
            so_far.len()
        );
        assert_eq!(so_far.last(), Some(&999));
        steps.say(SOURCE_RESTIC, Level::Step, "End: restic backup");
        steps.end(SOURCE_QUICKREST);
        steps.end(SOURCE_QUICKREST);
        steps.say(SOURCE_QUICKREST, Level::Error, "Failed");
        let all = told(&book, 1);
        assert_eq!(requests(&all), (1000 - MOST[0]..1000).collect::<Vec<_>>());
        let others: Vec<&str> = all.iter().filter(|one| one.1 != "detail").map(|one| one.2.as_str()).collect();
        let gone = "950 lines of this log were not kept, the oldest: there were too many";
        assert_eq!(
            others,
            ["Start: restic backup", "tried again", "End: restic backup", gone, "Failed"]
        );
        // So it is with as many steps, and as many new tries; another operation's are its own.
        let steps = book.of(3, false);
        book.of(4, false).say(SOURCE_RESTIC, Level::Step, "of another");
        for n in 0..100 {
            steps.say(
                SOURCE_RESTIC,
                [Level::Step, Level::Warning, Level::Error, Level::Step][n % 4],
                &n.to_string(),
            );
        }
        steps.end(SOURCE_QUICKREST);
        let all = told(&book, 3);
        let of = |levels: &[&str]| all.iter().filter(|one| levels.contains(&one.1)).count();
        assert_eq!((of(&["step"]), of(&["warning", "error"])), (30 + 1, 20));
        assert_eq!(
            all.last().unwrap().2,
            "50 lines of this log were not kept, the oldest: there were too many"
        );
        assert_eq!(told(&book, 4).len(), 1);
        // A very long line is cut, and one of many is one.
        let other = book.of(2, false);
        other.say(SOURCE_RESTIC, Level::Step, &format!("a\nb{}", "x".repeat(LINE_MAX)));
        let told = self::told(&book, 2);
        assert!(
            told[0].2.starts_with("a\\nbxx") && told[0].2.len() == LINE_MAX,
            "{}",
            told[0].2.len()
        );
    }

    /// Lines that are old go, and those of an operation that had the number of one that begins: that history was lost. A file
    /// that cannot be read as a database is thrown away; where none can be made nothing is kept, and nothing fails.
    #[test]
    fn what_is_old_or_broken_goes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.db");
        let book = book_in(dir.path());
        for op in [3, 4] {
            book.of(op, false).say(SOURCE_RESTIC, Level::Step, "x");
        }
        book.purge(history::now() + (KEEP_DAYS - 1.0) * 86400.0);
        assert_eq!((told(&book, 3).len(), told(&book, 4).len()), (1, 1));
        drop(book);
        let book = book_in(dir.path());
        assert_eq!((told(&book, 3).len(), told(&book, 4).len()), (1, 1));
        book.begin(4, false).say(SOURCE_RESTIC, Level::Step, "another");
        assert_eq!(
            (told(&book, 3).len(), told(&book, 4).len(), told(&book, 4)[0].2.as_str()),
            (1, 1, "another")
        );
        book.purge(history::now() + (KEEP_DAYS + 1.0) * 86400.0);
        assert!(told(&book, 3).is_empty());
        drop(book);
        std::fs::write(&path, "what a power cut left").unwrap();
        let book = book_in(dir.path());
        book.of(5, false).say(SOURCE_RESTIC, Level::Step, "begun again");
        assert_eq!(told(&book, 5).len(), 1);
        // One whose lines cannot be read while it is open, as on a disk that fails: the head, and the names of the tables, are
        // what they were.
        for n in 0..200 {
            book.of(6, false).say(SOURCE_RESTIC, Level::Step, &"y".repeat(100 + n));
        }
        assert_eq!(told(&book, 6).len(), 200);
        drop(book);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[4096..].fill(0xff);
        std::fs::write(&path, bytes).unwrap();
        let book = book_in(dir.path());
        for words in ["what finds it", "the next"] {
            book.of(7, false).say(SOURCE_RESTIC, Level::Step, words);
            book.settle();
        }
        let of_it: Vec<String> = told(&book, 7).into_iter().map(|(.., text)| text).collect();
        assert_eq!(
            (of_it.join(", ").as_str(), told(&book, 6).len()),
            ("what finds it, the next", 0)
        );
        let (book, problem) = Book::open(&dir.path().join("gone/steps.db"));
        assert!(problem.unwrap().contains("unable to open"), "said once");
        book.of(1, false).say(SOURCE_RESTIC, Level::Step, "nobody hears it");
        book.settle();
        assert!(book.page(&all_of(1)).is_err());
    }

    /// What a program is started for is known by the task: outside of an operation nothing is said. How it ended is said with
    /// what its code means, and one that nobody waited for was stopped.
    #[tokio::test]
    async fn a_program_that_was_started() {
        use std::os::unix::process::ExitStatusExt as _;
        let dir = tempfile::tempdir().unwrap();
        let book = book_in(dir.path());
        assert!(started(SOURCE_RESTIC, "restic check", "restic check", "").is_none() && detail().is_none());
        say(SOURCE_RESTIC, Level::Step, "to nobody");
        of(book.of(1, true), async {
            assert_eq!(detail(), Some(true));
            for (source, status) in [
                (SOURCE_RESTIC, 0),
                (SOURCE_RESTIC, 11 << 8),
                (SOURCE_RCLONE, 1 << 8),
                (SOURCE_RCLONE, 9),
            ] {
                let started = started(source, "it", "it --now", "").unwrap();
                started.ended(ExitStatus::from_raw(status));
            }
            drop(started(SOURCE_RESTIC, "restic prune", "restic prune", "--json"));
            say(
                SOURCE_QUICKREST,
                Level::of("Failed (no route); trying again in 5 min"),
                "again",
            );
        })
        .await;
        let told = told(&book, 1);
        let told: Vec<(&str, &str)> = told.iter().map(|(_, level, text)| (*level, text.as_str())).collect();
        assert_eq!(told[0], ("step", "Start: it --now"));
        assert_eq!(told[9], ("detail", "Told as always: --json"));
        let ends = [told[1], told[3], told[5], told[7], told[10], told[11]];
        let wanted = [
            ("step", "End: it ended well, after 0."),
            ("warning", "End: it ended with code 11 (the repository is locked), after 0."),
            ("warning", "End: it ended with code 1, after 0."),
            ("warning", "End: it was killed, after 0."),
            ("warning", "End: restic prune was stopped, after 0."),
            ("warning", "again"),
        ];
        for ((level, text), (wanted, begins)) in ends.into_iter().zip(wanted) {
            assert!(level == wanted && text.starts_with(begins), "{text}");
        }
    }

    /// How much some words matter, and a time in words.
    #[test]
    fn words() {
        for (words, level) in [
            ("Load(<data/1a>) returned error, retrying after 1.2s: EOF", Level::Warning),
            ("Failed (no route); trying again in 5 min", Level::Warning),
            ("Fatal: unable to open config file", Level::Error),
            ("Cannot read /srv/a: permission denied", Level::Error),
            ("Started backup", Level::Step),
            ("unfailing terrors", Level::Step),
        ] {
            assert_eq!(Level::of(words), level, "{words}");
        }
        assert!(Level::named("warning") == Some(Level::Warning) && Level::named("odd").is_none());
        let times = [
            (0, "0.0 s"),
            (9, "9.0 s"),
            (59, "59 s"),
            (724, "12 min 4 s"),
            (12_060, "3 h 21 min"),
        ];
        for (seconds, words) in times {
            assert_eq!(lasted(Duration::from_secs(seconds)), words);
        }
    }
}
