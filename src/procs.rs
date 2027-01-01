//! Child processes and the log buffer of the core.
//!
//! Every program quickrest runs (restic, rclone, hooks, the gateway) starts without a shell,
//! with an environment built from scratch, no stdin, and in a session of its own: it can
//! never reach a terminal the core was started from (TIOCSTI into a root shell), and a hook
//! can be stopped with its whole process group. A child dropped while it runs (a download
//! whose browser went away) gets SIGINT, then SIGKILL after STOP_TIMEOUT_S, and what it still
//! writes is read meanwhile: restic removes its lock on SIGINT.
//!
//! LogBuffer keeps the last lines of every part of the core for the Logs tab, and echoes
//! them to stdout (and to LOG_FILE, when set) from a thread of its own, so a stdout or a
//! disk nobody reads never blocks anything. The file is reopened when logrotate moves it.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::consts::{LOG_BUFFER_LINES, RESTART_DELAY_MAX, RESTART_DELAY_MIN, RESTART_RESET_AFTER, STOP_TIMEOUT_S};

/// Lines waiting for stdout at most; more are dropped from stdout (never from the buffer).
const ECHO_QUEUE: usize = 1000;
/// How often the log file's path is checked for a rotation.
const LOG_FILE_CHECK: Duration = Duration::from_secs(1);
/// Mode of the log file: its owner writes, the log readers' group reads.
const LOG_FILE_MODE: u32 = 0o640;
/// The group of the system's log readers, given the log file when it exists.
const LOG_GROUP: &str = "adm";
/// How long a child that was killed is waited for: it goes at once, unless the system has it wait for something.
const KILLED_WAIT: Duration = Duration::from_secs(10);
/// How long what runs on threads of their own has to end, once the program is over.
pub const LEFT_BEHIND: Duration = Duration::from_secs(5);

// ---------------------------
//   LogFile
// ---------------------------
/// The log file: appended to, reopened when its path no longer names the open file.
struct LogFile {
    /// Where it is.
    path: PathBuf,
    /// The open file and its (device, inode).
    open: Option<(std::fs::File, (u64, u64))>,
    /// When the path was last checked.
    checked: Option<Instant>,
    /// Whether the last open failed (reported once, until one works).
    failing: bool,
}

// ---------------------------
//   LogFile impl
// ---------------------------
impl LogFile {
    /// A log file at path, opened at the first line.
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            open: None,
            checked: None,
            failing: false,
        }
    }

    /// Open (or create) the file: never through a link, only a plain file, LOG_FILE_MODE, group LOG_GROUP.
    fn open(&self) -> std::io::Result<(std::fs::File, (u64, u64))> {
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(LOG_FILE_MODE)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(&self.path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::other("not a plain file"));
        }
        if meta.uid() == nix::unistd::geteuid().as_raw() {
            // The umask of quickrest (077) took the group's read away.
            if meta.mode() & 0o777 != LOG_FILE_MODE {
                file.set_permissions(std::fs::Permissions::from_mode(LOG_FILE_MODE))?;
            }
            if let Ok(Some(group)) = nix::unistd::Group::from_name(LOG_GROUP)
                && meta.gid() != group.gid.as_raw()
            {
                // Only root may give a file away; anyone else keeps their own group.
                let _ = nix::unistd::fchown(&file, None, Some(group.gid));
            }
        }
        Ok((file, (meta.dev(), meta.ino())))
    }

    /// Whether the open file is no longer the one at the path (moved or removed by logrotate).
    fn rotated(&self) -> bool {
        match (&self.open, std::fs::symlink_metadata(&self.path)) {
            (Some((_, id)), Ok(meta)) => *id != (meta.dev(), meta.ino()),
            _ => true,
        }
    }

    /// Append one line, stamped with its time; a failure loses the line, never blocks.
    fn write(&mut self, time: &str, line: &str) {
        let due = self.checked.is_none_or(|at| at.elapsed() >= LOG_FILE_CHECK);
        if self.open.is_none() || (due && self.rotated()) {
            self.checked = Some(Instant::now());
            match self.open() {
                Ok(opened) => {
                    self.open = Some(opened);
                    self.failing = false;
                }
                Err(err) => {
                    if !self.failing {
                        eprintln!("[quickrest] Cannot write the log file {}: {err}", self.path.display());
                    }
                    self.failing = true;
                    self.open = None;
                    return;
                }
            }
        } else if due {
            self.checked = Some(Instant::now());
        }
        if let Some((file, _)) = &mut self.open {
            let _ = writeln!(file, "{time} {line}");
        }
    }
}

// ---------------------------
//   lock
// ---------------------------
/// Take a mutex; a poisoned one is used as it is (every value inside stays whole).
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   LogLine
// ---------------------------
/// One line of the log buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// Its number: a client asks only for newer ones.
    pub seq: u64,
    /// When it came, ISO 8601 in UTC.
    pub time: String,
    /// The part of quickrest it comes from.
    pub source: String,
    /// The text.
    pub text: String,
}

// ---------------------------
//   LogBuffer
// ---------------------------
/// The last lines of every part, numbered, also echoed to stdout with their source.
pub struct LogBuffer {
    /// The lines kept and the number of the newest.
    inner: Mutex<(VecDeque<LogLine>, u64)>,
    /// Lines kept at most.
    capacity: usize,
    /// The queue of the echo thread (time, line), when echoing.
    echo: Option<SyncSender<(String, String)>>,
    /// Lines that did not fit the queue since the last one that did.
    dropped: Mutex<u64>,
    /// The queue of the audit's syslog server, when AUDIT_SYSLOG is set.
    audit: std::sync::OnceLock<crate::syslog::Queue>,
}

// ---------------------------
//   LogBuffer impl
// ---------------------------
impl LogBuffer {
    /// Keep at most capacity lines; with echo, write them to stdout too.
    pub fn new(capacity: usize, echo: bool) -> Arc<Self> {
        Self::with_file(capacity, echo, None)
    }

    /// Keep at most capacity lines; with echo, write them to stdout, and to file when given.
    pub fn with_file(capacity: usize, echo: bool, file: Option<PathBuf>) -> Arc<Self> {
        let sender = echo.then(|| {
            let (sender, receiver) = sync_channel::<(String, String)>(ECHO_QUEUE);
            let mut file = file.map(LogFile::new);
            std::thread::Builder::new()
                .name("log-echo".into())
                .spawn(move || {
                    let stdout = std::io::stdout();
                    for (time, line) in receiver {
                        // stdout gone or closed: the line stays in the buffer.
                        let _ = writeln!(stdout.lock(), "{line}");
                        if let Some(file) = &mut file {
                            file.write(&time, &line);
                        }
                    }
                })
                .expect("a thread for the log");
            sender
        });
        Arc::new(Self {
            inner: Mutex::new((VecDeque::with_capacity(capacity), 0)),
            capacity,
            echo: sender,
            dropped: Mutex::new(0),
            audit: std::sync::OnceLock::new(),
        })
    }

    /// Send each line of the audit to queue too (a syslog server), from now on.
    pub fn forward_audit(&self, queue: crate::syslog::Queue) {
        let _ = self.audit.set(queue);
    }

    /// The buffer of the core: LOG_BUFFER_LINES lines, echoed to stdout and to file, if any.
    ///
    /// Its lines are numbered from the milliseconds of the clock, not from 0: who follows the log
    /// asks for what is newer than the last line it has, and the lines of a core that started
    /// again are newer than those of the one before.
    pub fn standard(file: Option<PathBuf>) -> Arc<Self> {
        let logs = Self::with_file(LOG_BUFFER_LINES, true, file);
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        lock(&logs.inner).1 = since.map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        logs
    }

    /// Number of the newest line; before the first, the one the numbers start after.
    pub fn last_seq(&self) -> u64 {
        lock(&self.inner).1
    }

    /// Add a line. Safe from any thread, never waits for stdout.
    pub fn add(&self, source: &str, text: &str) {
        let text = crate::text::one_line(text.trim_end());
        let text = text.as_ref();
        let time = crate::clock::log_stamp();
        {
            let mut inner = lock(&self.inner);
            inner.1 += 1;
            let seq = inner.1;
            if inner.0.len() >= self.capacity {
                inner.0.pop_front();
            }
            inner.0.push_back(LogLine {
                seq,
                time: time.clone(),
                source: source.to_string(),
                text: text.to_string(),
            });
        }
        if source == crate::consts::SOURCE_AUDIT
            && let Some(queue) = self.audit.get()
        {
            queue.send(&time, text);
        }
        if let Some(sender) = &self.echo {
            let mut dropped = lock(&self.dropped);
            let mut line = format!("[{source}] {text}");
            if *dropped > 0 {
                let _ = write!(line, " ({} earlier lines were not echoed: stdout was too slow)", *dropped);
            }
            match sender.try_send((time, line)) {
                Ok(()) => *dropped = 0,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => *dropped += 1,
            }
        }
    }

    /// The lines newer than seq that are still kept.
    pub fn since(&self, seq: u64) -> Vec<LogLine> {
        lock(&self.inner).0.iter().filter(|l| l.seq > seq).cloned().collect()
    }
}

/// The niceness of a child started at low priority: the lowest. The kernel takes the I/O
/// priority of a process that asked for none from its niceness (best effort, level
/// (nice + 20) / 5: the last one here), so the disks give way too, without ioprio_set.
pub const LOW_NICE: i32 = 19;

// ---------------------------
//   new_session
// ---------------------------
/// Start the child in a session (and process group) of its own, with no stdin, killed by nothing but us.
pub fn new_session(command: &mut Command) -> &mut Command {
    new_session_at(command, false)
}

// ---------------------------
//   new_session_at
// ---------------------------
/// new_session, and with low the child starts at LOW_NICE: it gives way to every other
/// program for the processors and the disks.
///
/// The niceness is set before the exec, so every thread the program starts has it (set
/// from outside afterwards, it would reach only the thread that was there). It is kept by
/// what the child starts in turn (the rclone of restic). Lowering one's own priority
/// needs no capability; where it is refused all the same the child runs as usual.
#[allow(unsafe_code)]
pub fn new_session_at(command: &mut Command, low: bool) -> &mut Command {
    command.stdin(std::process::Stdio::null()).kill_on_drop(false);
    // SAFETY: the closure runs in the child between fork and exec, where only
    // async-signal-safe calls are allowed: setsid(2) and setpriority(2) are system calls
    // made directly, and the closure allocates nothing and touches no lock.
    unsafe {
        command.pre_exec(move || {
            nix::unistd::setsid().map_err(std::io::Error::from)?;
            if low {
                let _ = rustix::process::setpriority_process(None, LOW_NICE);
            }
            Ok(())
        });
    }
    command
}

// ---------------------------
//   Running
// ---------------------------
/// A running child that is stopped when dropped: SIGINT (to its process group), then SIGKILL after STOP_TIMEOUT_S.
///
/// What it writes is read, and thrown away, until it has ended: who stops it reads no more, and
/// may be gone with its ends of the pipes. A child that writes to a pipe nobody holds is killed
/// by that (restic then leaves its lock in the repository, and the next prune or check waits for
/// it), and one that writes to a full one may wait there until the SIGKILL.
pub struct Running {
    /// The child, until it was waited for or handed to the reaper.
    child: Option<Child>,
    /// The ends its output is read from, held here too.
    pipes: Vec<OwnedFd>,
    /// What says how it ended, in the extended log of the operation that it runs for.
    told: Option<crate::steps::Started>,
}

// ---------------------------
//   Running impl
// ---------------------------
impl Running {
    /// Watch a child started by new_session.
    pub fn new(child: Child) -> Self {
        let stdout = child.stdout.as_ref().map(AsFd::as_fd);
        let stderr = child.stderr.as_ref().map(AsFd::as_fd);
        let held = |pipe: BorrowedFd<'_>| pipe.try_clone_to_owned().ok();
        let pipes = [stdout, stderr].into_iter().flatten().filter_map(held).collect();
        Self {
            child: Some(child),
            pipes,
            told: None,
        }
    }

    /// The same, whose end is said in the extended log of an operation.
    #[must_use]
    pub fn told(mut self, started: Option<crate::steps::Started>) -> Self {
        self.told = started;
        self
    }

    /// The child.
    pub fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("a child until stop or drop")
    }

    /// Wait for the child to exit by itself.
    pub async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child().wait().await?;
        self.child = None;
        if let Some(told) = self.told.take() {
            told.ended(status);
        }
        Ok(status)
    }

    /// Stop the child (signal to its group, SIGKILL after the timeout) and wait for it.
    pub async fn stop(&mut self, signal: Signal) -> Option<ExitStatus> {
        let mut child = self.child.take()?;
        let status = stop_reading(&mut child, signal, std::mem::take(&mut self.pipes)).await;
        self.told = None;
        status
    }
}

// ---------------------------
//   Running Drop
// ---------------------------
impl Drop for Running {
    /// A child still running is asked to stop, and killed later by a reaper task.
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if let Ok(Some(status)) = child.try_wait() {
            if let Some(told) = self.told.take() {
                told.ended(status);
            }
            return;
        }
        let pipes = std::mem::take(&mut self.pipes);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mut orphan = Orphan(child);
            handle.spawn(async move {
                stop_reading(&mut orphan.0, Signal::SIGINT, pipes).await;
            });
        } else if let Some(pid) = child.id() {
            let _ = killpg(Pid::from_raw(i32::try_from(pid).unwrap_or(0)), Signal::SIGKILL);
        }
    }
}

// ---------------------------
//   Orphan
// ---------------------------
/// A child that nobody watches any more, in the hands of its reaper task. The runtime may end before that task
/// begins: it is asked to stop all the same, or it would go on for good.
struct Orphan(Child);

impl Drop for Orphan {
    /// One that was waited for has no number any more.
    fn drop(&mut self) {
        if let Some(group) = self.0.id().and_then(|pid| i32::try_from(pid).ok()) {
            let _ = killpg(Pid::from_raw(group), Signal::SIGINT);
        }
    }
}

// ---------------------------
//   stop_reading
// ---------------------------
/// stop_child within STOP_TIMEOUT_S, what the child writes meanwhile read and thrown away.
async fn stop_reading(child: &mut Child, signal: Signal, pipes: Vec<OwnedFd>) -> Option<ExitStatus> {
    let read = futures_util::future::join_all(pipes.into_iter().map(|pipe| async move {
        if let Ok(mut pipe) = tokio::net::unix::pipe::Receiver::from_owned_fd(pipe) {
            let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
        }
    }));
    let mut stopped = std::pin::pin!(stop_child(child, signal, Duration::from_secs(STOP_TIMEOUT_S)));
    tokio::select! {
        // A child of the child may hold the pipes for longer: its end is not waited for.
        status = &mut stopped => status,
        _ = read => stopped.await,
    }
}

// ---------------------------
//   stop_child
// ---------------------------
/// Send signal to the child's process group, wait up to limit, then SIGKILL the group; its exit status.
pub async fn stop_child(child: &mut Child, signal: Signal, limit: Duration) -> Option<ExitStatus> {
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    let group = child.id().and_then(|pid| i32::try_from(pid).ok()).map(Pid::from_raw);
    if let Some(group) = group {
        // The group first (a hook's children); the child alone when it has none of its own.
        if killpg(group, signal).is_err() {
            let _ = kill(group, signal);
        }
    }
    if let Ok(Ok(status)) = tokio::time::timeout(limit, child.wait()).await {
        return Some(status);
    }
    if let Some(group) = group {
        let _ = killpg(group, Signal::SIGKILL);
    }
    let _ = child.start_kill();
    ended(child.wait(), KILLED_WAIT).await
}

/// How a child that was killed ended, when it does so within limit. One that waits for a share whose server is off may
/// not even die before that is back: it does nothing more, and nobody is to wait for it. The runtime reaps it then.
async fn ended(end: impl Future<Output = std::io::Result<ExitStatus>>, limit: Duration) -> Option<ExitStatus> {
    tokio::time::timeout(limit, end).await.ok()?.ok()
}

// ---------------------------
//   run_to_the_end
// ---------------------------
/// Run the whole program, on a runtime of its own. What it left on threads of their own at its end has so long to end
/// too: one that looks into a share whose server is off does once that is back, and the program would not before.
pub fn run_to_the_end<T>(program: impl Future<Output = T>, limit: Duration) -> std::io::Result<T> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let done = runtime.block_on(program);
    runtime.shutdown_timeout(limit);
    Ok(done)
}

// ---------------------------
//   signals_pass
// ---------------------------
/// Whether the system lets this program send a signal to one that it starts (the engine, asked for its version):
/// tried with a signal that nobody minds. One that cannot be started says nothing of it.
///
/// Podman gives a container, where AppArmor is on, a profile whose rules name that profile alone. With the option
/// no-new-privileges, and on some systems for what is started inside, a process has another beside it: the rules do
/// not match, every signal to it is refused, and nothing that runs can be stopped.
pub async fn signals_pass(program: &str) -> bool {
    let mut command = Command::new(program);
    command.args(["restic", "version"]).env_clear().kill_on_drop(true);
    let nothing = std::process::Stdio::null;
    let started = command.stdin(nothing()).stdout(nothing()).stderr(nothing()).spawn();
    let Ok(mut child) = started else { return true };
    let pid = child.id().and_then(|pid| i32::try_from(pid).ok()).map(Pid::from_raw);
    let refused = |answer| matches!(answer, Err(Errno::EACCES | Errno::EPERM));
    let passes = pid.is_none_or(|pid| !refused(kill(pid, Signal::SIGWINCH)));
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    passes
}

// ---------------------------
//   Line
// ---------------------------
/// What next_line read.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// A whole line, without its end, decoded (bad UTF-8 replaced).
    Text(String),
    /// A line longer than the limit: skipped, never the rest.
    TooLong,
}

// ---------------------------
//   read_start, read_end
// ---------------------------
/// The bytes read from a child's pipe at a time.
const PIPE_CHUNK: usize = 16 * 1024;

/// What a child said on a pipe, read to its end: the first limit bytes are kept, the rest is
/// read and dropped. A pipe read only up to a limit and then left makes the child wait
/// forever on a full pipe; one closed there ends it with a broken pipe. Neither here.
pub async fn read_start<R: AsyncRead + Unpin>(mut pipe: R, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = vec![0u8; PIPE_CHUNK];
    while let Ok(count) = pipe.read(&mut chunk).await {
        if count == 0 {
            break;
        }
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..count.min(room)]);
    }
    kept
}

/// Like read_start, but the last limit bytes are kept: a program says why it failed last.
pub async fn read_end<R: AsyncRead + Unpin>(mut pipe: R, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = vec![0u8; PIPE_CHUNK];
    while let Ok(count) = pipe.read(&mut chunk).await {
        if count == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..count]);
        // Dropped from the front only now and then, not at every read.
        if kept.len() > limit.saturating_mul(2).max(PIPE_CHUNK) {
            kept.drain(..kept.len() - limit);
        }
    }
    if kept.len() > limit {
        kept.drain(..kept.len() - limit);
    }
    kept
}

// ---------------------------
//   Lines
// ---------------------------
/// The lines of a stream, one at a time. What came of a line is kept here until its end
/// comes: a wait for the next one can be given up (a select!) and nothing of it is lost.
pub struct Lines<R> {
    /// The stream.
    reader: BufReader<R>,
    /// The bytes of a line kept at most: a longer one is skipped whole.
    limit: usize,
    /// What came of the line so far.
    line: Vec<u8>,
    /// Whether the line passed the limit.
    too_long: bool,
}

// ---------------------------
//   Lines impl
// ---------------------------
impl<R: AsyncRead + Unpin> Lines<R> {
    /// The lines of stream, of at most limit bytes each.
    pub fn new(stream: R, limit: usize) -> Self {
        Self {
            reader: BufReader::new(stream),
            limit,
            line: Vec::new(),
            too_long: false,
        }
    }

    /// The stream itself, for a reader that wants no lines.
    pub fn stream(&mut self) -> &mut BufReader<R> {
        &mut self.reader
    }

    /// The next line; None at the end.
    pub async fn next(&mut self) -> std::io::Result<Option<Line>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.line.is_empty() && !self.too_long {
                    return Ok(None);
                }
                break;
            }
            let (used, done) = match available.iter().position(|b| *b == b'\n') {
                Some(end) => (end + 1, true),
                None => (available.len(), false),
            };
            if !self.too_long {
                let take = if done { used - 1 } else { used };
                if self.line.len() + take > self.limit {
                    self.too_long = true;
                    self.line.clear();
                } else {
                    self.line.extend_from_slice(&available[..take]);
                }
            }
            self.reader.consume(used);
            if done {
                break;
            }
        }
        let mut line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.too_long) {
            return Ok(Some(Line::TooLong));
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(Some(Line::Text(String::from_utf8_lossy(&line).into_owned())))
    }
}

// ---------------------------
//   pump
// ---------------------------
/// Pass every line of a stream to the log under source, until it closes.
async fn pump<R: AsyncRead + Unpin>(stream: R, logs: &LogBuffer, source: &str) {
    let mut lines = Lines::new(stream, 64 * 1024);
    loop {
        match lines.next().await {
            Ok(Some(Line::Text(text))) => match text.strip_prefix(crate::consts::AUDIT_PREFIX) {
                // The gateway's audit lines (people, tokens, logins) join the core's audit.
                Some(rest) if source == crate::consts::SOURCE_GATEWAY => logs.add(crate::consts::SOURCE_AUDIT, rest),
                _ => logs.add(source, &text),
            },
            Ok(Some(Line::TooLong)) => logs.add(source, "(line too long, skipped)"),
            Ok(None) | Err(_) => return,
        }
    }
}

// ---------------------------
//   DaemonState
// ---------------------------
/// What the page and the log show of the daemon.
#[derive(Debug, Clone, Default)]
struct DaemonState {
    /// running, restarting, failed or stopped.
    state: &'static str,
    /// The process ID while it runs.
    pid: Option<u32>,
    /// Starts after the first.
    restarts: u32,
    /// The exit code of the last run.
    last_exit: Option<i32>,
}

// ---------------------------
//   Daemon
// ---------------------------
/// One long running program (the gateway), started again when it exits, with a delay that grows while it keeps failing.
pub struct Daemon {
    /// The name in the logs.
    name: String,
    /// The program.
    program: std::path::PathBuf,
    /// Its arguments.
    args: Vec<String>,
    /// Its whole environment.
    env: Vec<(String, String)>,
    /// (uid, gid) to run as, when not the current user.
    user: Option<(u32, u32)>,
    /// Where its output goes.
    logs: Arc<LogBuffer>,
    /// What the status shows.
    state: Arc<Mutex<DaemonState>>,
    /// Stops the loop.
    cancel: CancellationToken,
    /// The loop.
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

// ---------------------------
//   Daemon impl
// ---------------------------
impl Daemon {
    /// A program to run as user (uid, gid) with exactly env, its output logged under name.
    pub fn new(
        name: &str,
        program: std::path::PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
        user: Option<(u32, u32)>,
        logs: Arc<LogBuffer>,
    ) -> Self {
        Self {
            name: name.to_string(),
            program,
            args,
            env,
            user,
            logs,
            state: Arc::new(Mutex::new(DaemonState {
                state: "stopped",
                ..DaemonState::default()
            })),
            cancel: CancellationToken::new(),
            task: Mutex::new(None),
        }
    }

    /// Start the loop.
    pub fn start(&self) {
        let (name, program, args, env, user, logs, state, cancel) = (
            self.name.clone(),
            self.program.clone(),
            self.args.clone(),
            self.env.clone(),
            self.user,
            Arc::clone(&self.logs),
            Arc::clone(&self.state),
            self.cancel.clone(),
        );
        let task = tokio::spawn(async move {
            let mut delay = RESTART_DELAY_MIN;
            loop {
                let began = Instant::now();
                logs.add(&name, &format!("Starting: {} {}", program.display(), args.join(" ")));
                let mut command = Command::new(&program);
                command
                    .args(&args)
                    .env_clear()
                    .envs(env.iter().cloned())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .current_dir("/");
                if let Some((uid, gid)) = user {
                    // std drops every supplementary group when root sets the uid.
                    command.uid(uid).gid(gid);
                }
                new_session(&mut command);
                match command.spawn() {
                    Err(err) => {
                        logs.add(&name, &format!("Cannot start {}: {err}", program.display()));
                        lock(&state).state = "failed";
                    }
                    Ok(mut child) => {
                        {
                            let mut s = lock(&state);
                            s.state = "running";
                            s.pid = child.id();
                        }
                        let out = child.stdout.take().map(|s| pump(s, &logs, &name));
                        let err = child.stderr.take().map(|s| pump(s, &logs, &name));
                        let mut running = Running::new(child);
                        let finished = async {
                            tokio::join!(
                                async {
                                    if let Some(f) = out {
                                        f.await;
                                    }
                                },
                                async {
                                    if let Some(f) = err {
                                        f.await;
                                    }
                                }
                            );
                            running.wait().await
                        };
                        let status = tokio::select! {
                            status = finished => status.ok(),
                            () = cancel.cancelled() => {
                                running.stop(Signal::SIGTERM).await;
                                lock(&state).pid = None;
                                return;
                            }
                        };
                        let code = status.and_then(|s| s.code());
                        let mut s = lock(&state);
                        s.pid = None;
                        s.last_exit = code;
                        s.state = "restarting";
                        drop(s);
                        logs.add(
                            &name,
                            &format!("Exited with code {}", code.map_or_else(|| "?".to_string(), |c| c.to_string())),
                        );
                    }
                }
                if began.elapsed().as_secs_f64() >= RESTART_RESET_AFTER {
                    delay = RESTART_DELAY_MIN;
                }
                logs.add(&name, &format!("Starting again in {delay} s"));
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs_f64(delay)) => {}
                    () = cancel.cancelled() => return,
                }
                lock(&state).restarts += 1;
                delay = (delay * 2.0).min(RESTART_DELAY_MAX);
            }
        });
        *lock(&self.task) = Some(task);
    }

    /// Stop the program and wait until it has exited.
    pub async fn stop(&self) {
        self.cancel.cancel();
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        let mut state = lock(&self.state);
        state.state = "stopped";
        state.pid = None;
    }

    /// The state of the program, for the page.
    pub fn status(&self) -> Value {
        let state = lock(&self.state).clone();
        json!({"state": state.state, "pid": state.pid, "restarts": state.restarts, "last_exit": state.last_exit})
    }
}

/// Used by the tests of the other modules too.
#[cfg(test)]
pub mod tests {
    use super::*;

    /// Write a program for a test, that can be run at once.
    ///
    /// Another process writes it. A file written here stays open, for an instant, in what a test
    /// beside this one starts at that moment, and the system runs no program that somebody may
    /// still be writing ("Text file busy").
    pub fn program(path: &std::path::Path, text: &str) {
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writer.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(writer.wait().unwrap().success(), "{}", path.display());
    }

    /// A program just written runs, whatever else is being started at that moment.
    #[test]
    fn a_program_just_written_runs() {
        let dir = tempfile::tempdir().unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        let run = |path: &std::path::Path| std::process::Command::new(path).status();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = run(std::path::Path::new("/bin/true"));
                    }
                });
            }
            let ran: Vec<_> = (0..200)
                .map(|n| {
                    let path = dir.path().join(format!("{n}.sh"));
                    program(&path, "#!/bin/sh\nexit 0\n");
                    run(&path).map(|status| status.success()).map_err(|err| err.to_string())
                })
                .collect();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(ran, vec![Ok(true); 200]);
        });
    }

    /// A pipe is read to its end whatever the limit: the start or the end of it is kept.
    #[tokio::test]
    async fn pipes_are_read_to_their_end() {
        let said: Vec<u8> = (0..100_000u32).flat_map(|n| format!("{n}\n").into_bytes()).collect();
        let start = read_start(&said[..], 10).await;
        assert_eq!(start, b"0\n1\n2\n3\n4\n");
        let end = read_end(&said[..], 12).await;
        assert_eq!(end, b"99998\n99999\n");
        assert_eq!(read_end(&b"short"[..], 100).await, b"short");
        assert_eq!(read_start(&b"short"[..], 100).await, b"short");
        assert!(read_end(&said[..], 0).await.is_empty() && read_start(&said[..], 0).await.is_empty());
    }

    /// A child that is stopped ends as it wants to, however much it still writes: with its reader
    /// gone, or there and reading no more.
    #[tokio::test]
    async fn a_child_that_writes_ends_well_when_stopped() {
        // As restic, whose own process writes: printf is the shell itself. At the signal it goes on
        // writing for a while, and then cleans up.
        let script = r#"
            trap 'i=0; while [ $i -lt 3000 ]; do printf %0100d 0; i=$((i+1)); done; : > "$0"; exit 130' INT
            while :; do printf %0100d 0; done"#;
        for gone in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let cleaned = dir.path().join("cleaned");
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]).arg(&cleaned);
            command
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut running = Running::new(new_session(&mut command).spawn().unwrap());
            let mut stdout = running.child().stdout.take().unwrap();
            assert_eq!(stdout.read(&mut [0; 100]).await.unwrap(), 100);
            if gone {
                drop(stdout);
                drop(running);
            } else {
                let stopped = tokio::time::timeout(Duration::from_secs(10), running.stop(Signal::SIGINT));
                assert_eq!(stopped.await.expect("in time").unwrap().code(), Some(130));
            }
            for _ in 0..500 {
                if cleaned.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(cleaned.exists(), "gone: {gone}");
        }
    }

    #[test]
    fn the_buffer_keeps_the_last_lines() {
        let logs = LogBuffer::new(3, false);
        for n in 0..5 {
            logs.add("x", &format!("line {n}  "));
        }
        assert_eq!(logs.last_seq(), 5);
        let lines = logs.since(0);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "line 2");
        assert_eq!(logs.since(4).len(), 1);
        // A text is one line, whatever is in it.
        logs.add("x", "one\n[audit] two\u{1b}[2J");
        assert_eq!(logs.since(5)[0].text, "one\\n[audit] two\\u{1b}[2J");
        assert_eq!(logs.last_seq(), 6);
        let echoed = LogBuffer::new(10, true);
        echoed.add("x", "to stdout");
        assert_eq!(echoed.since(0).len(), 1);
        // Only the audit goes to the syslog queue, from when it is set.
        let (queue, sent) = crate::syslog::Queue::new(4);
        logs.add(crate::consts::SOURCE_AUDIT, "before");
        logs.forward_audit(queue);
        logs.add("x", "not audit");
        logs.add(crate::consts::SOURCE_AUDIT, "PUT /x: 200 ");
        let got: Vec<String> = sent.try_iter().map(|line| line.text).collect();
        assert_eq!(got, vec!["PUT /x: 200"]);
    }

    /// Who follows the log of a core that starts again misses no line of the new one.
    #[test]
    fn the_numbers_of_the_lines_go_on_after_a_restart() {
        let before = LogBuffer::standard(None);
        for n in 0..5 {
            before.add("x", &format!("line {n}"));
        }
        std::thread::sleep(Duration::from_millis(50));
        let after = LogBuffer::standard(None);
        after.add("x", "started again");
        let newer: Vec<String> = after.since(before.last_seq()).into_iter().map(|l| l.text).collect();
        assert_eq!(newer, ["started again"]);
        // A page reads the number as JavaScript does: whole up to 2^53.
        assert!(after.last_seq() < 1 << 53);
    }

    #[test]
    fn the_log_file_is_written_and_reopened_after_a_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quickrest.log");
        let mut file = LogFile::new(path.clone());
        file.write("T1", "[x] first");
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.mode() & 0o777, LOG_FILE_MODE);
        // logrotate moves the file away: the next check opens a new one.
        let rotated = dir.path().join("quickrest.log.1");
        std::fs::rename(&path, &rotated).unwrap();
        file.checked = None;
        file.write("T2", "[x] second");
        assert_eq!(std::fs::read_to_string(&rotated).unwrap(), "T1 [x] first\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "T2 [x] second\n");
        // Within LOG_FILE_CHECK the path is not looked at again.
        std::fs::remove_file(&path).unwrap();
        file.write("T3", "[x] third");
        assert!(!path.exists());
    }

    #[test]
    fn the_log_file_is_never_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "").unwrap();
        let path = dir.path().join("quickrest.log");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let mut file = LogFile::new(path.clone());
        file.write("T", "[x] line");
        assert!(file.failing && file.open.is_none());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
        // A folder in its place is refused too, and a later fix is picked up.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        file.write("T", "[x] line");
        assert!(file.failing);
        std::fs::remove_dir(&path).unwrap();
        file.write("T", "[x] back");
        assert!(!file.failing);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "T [x] back\n");
    }

    #[test]
    fn the_core_buffer_echoes_to_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.log");
        let logs = LogBuffer::standard(Some(path.clone()));
        logs.add("quickrest", "started");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&path).map_or(true, |t| t.is_empty()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with(" [quickrest] started\n"), "{text}");
        assert!(text.starts_with(&logs.since(0)[0].time));
    }

    #[tokio::test]
    async fn lines_are_capped() {
        let data: &[u8] = b"short\r\nwaaaaaaaaaaaaaaay too long\nnext\nlast";
        let mut lines = Lines::new(data, 10);
        lines.reader = BufReader::with_capacity(4, data);
        assert_eq!(lines.next().await.unwrap(), Some(Line::Text("short".into())));
        assert_eq!(lines.next().await.unwrap(), Some(Line::TooLong));
        assert_eq!(lines.next().await.unwrap(), Some(Line::Text("next".into())));
        assert_eq!(lines.next().await.unwrap(), Some(Line::Text("last".into())));
        assert_eq!(lines.next().await.unwrap(), None);
    }

    /// A line that comes in two halves, its reader called away between them: whole.
    #[tokio::test]
    async fn a_line_half_read_is_not_lost() {
        let (mut from, to) = tokio::io::duplex(1024);
        let mut lines = Lines::new(to, 10);
        for (first, second, whole) in [
            ("one ", "line\n", Line::Text("one line".into())),
            ("far too long ", "a line\n", Line::TooLong),
            ("last", "", Line::Text("last".into())),
        ] {
            tokio::io::AsyncWriteExt::write_all(&mut from, first.as_bytes())
                .await
                .unwrap();
            let waited = tokio::time::timeout(Duration::from_millis(20), lines.next()).await;
            assert!(waited.is_err(), "{waited:?}");
            tokio::io::AsyncWriteExt::write_all(&mut from, second.as_bytes())
                .await
                .unwrap();
            if second.is_empty() {
                tokio::io::AsyncWriteExt::shutdown(&mut from).await.unwrap();
            }
            assert_eq!(lines.next().await.unwrap(), Some(whole));
        }
        assert_eq!(lines.next().await.unwrap(), None);
    }

    #[tokio::test]
    async fn low_priority_is_kept_by_what_the_child_starts() {
        let own = rustix::process::getpriority_process(None).unwrap();
        for (low, expected) in [(true, LOW_NICE), (false, own)] {
            let mut command = Command::new("sh");
            // The shell's niceness, then that of a program it starts.
            command.args(["-c", "nice; sh -c nice"]).stdout(std::process::Stdio::piped());
            new_session_at(&mut command, low);
            let output = command.spawn().unwrap().wait_with_output().await.unwrap();
            let said = String::from_utf8_lossy(&output.stdout).to_string();
            assert_eq!(said, format!("{expected}\n{expected}\n"), "low {low}");
        }
    }

    #[tokio::test]
    async fn children_are_stopped() {
        let mut command = Command::new("sleep");
        command.arg("30");
        new_session(&mut command);
        let mut running = Running::new(command.spawn().unwrap());
        let status = running.stop(Signal::SIGINT).await.unwrap();
        assert!(!status.success());
        assert!(running.stop(Signal::SIGINT).await.is_none());
        let mut command = Command::new("sh");
        command.args(["-c", "trap '' INT; sleep 30"]);
        new_session(&mut command);
        let mut child = command.spawn().unwrap();
        let status = stop_child(&mut child, Signal::SIGINT, Duration::from_millis(200))
            .await
            .unwrap();
        assert!(!status.success());
        let mut command = Command::new("sleep");
        command.arg("30");
        new_session(&mut command);
        let child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        drop(Running::new(child));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            kill(Pid::from_raw(i32::try_from(pid).unwrap()), None).is_err(),
            "a dropped child is stopped"
        );
        // One that not even a kill ends, as it waits for a share whose server is off, holds nobody up.
        let waits = tokio::time::timeout(
            Duration::from_secs(5),
            ended(std::future::pending(), Duration::from_millis(20)),
        );
        assert!(waits.await.expect("not for ever").is_none());
    }

    /// What was left on a thread at the end has the time to end, and no more: the program does not wait for a look into a
    /// share whose server is off.
    #[test]
    fn the_program_ends_beside_a_thread_that_does_not() {
        let (wrote, written) = std::sync::mpsc::channel();
        let (_held, waits) = std::sync::mpsc::channel::<()>();
        let limit = Duration::from_secs(1);
        let begun = Instant::now();
        let program = async move {
            let (begins, mut both) = tokio::sync::mpsc::unbounded_channel();
            let too = begins.clone();
            tokio::task::spawn_blocking(move || {
                begins.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
                wrote.send("written").unwrap();
            });
            tokio::task::spawn_blocking(move || {
                too.send(()).unwrap();
                waits.recv()
            });
            // One that had not begun would never run.
            assert!(both.recv().await.is_some() && both.recv().await.is_some());
            7
        };
        assert_eq!(run_to_the_end(program, limit).unwrap(), 7);
        assert_eq!(written.try_recv(), Ok("written"));
        let took = begun.elapsed();
        assert!(took >= limit && took < limit * 20, "{took:?}");
    }

    /// The runtime may end before the task that stops a child begins, or with one still in the hands of a task: they
    /// are asked to stop all the same.
    #[test]
    fn no_child_outlives_the_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let pids = runtime.block_on(async {
            let [left, held] = ["30", "31"].map(|seconds| {
                let mut command = Command::new("sleep");
                Running::new(new_session(command.arg(seconds)).spawn().unwrap())
            });
            let pids = [&left, &held].map(|running| running.child.as_ref().unwrap().id().unwrap());
            tokio::spawn(async move {
                let _held = held;
                std::future::pending::<()>().await;
            });
            tokio::task::yield_now().await;
            drop(left);
            pids
        });
        drop(runtime);
        // One that ended and that nobody waited for is still in the list, as a zombie.
        let goes_on = |pid: &u32| {
            let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            state
                .rsplit(") ")
                .next()
                .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('Z'))
        };
        for _ in 0..100 {
            if !pids.iter().any(goes_on) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("one of {pids:?} goes on");
    }

    #[tokio::test]
    async fn the_daemon_restarts_and_stops() {
        let logs = LogBuffer::new(100, false);
        let daemon = Daemon::new(
            "d",
            "/bin/sh".into(),
            vec!["-c".into(), "echo hello; exit 3".into()],
            vec![("PATH".into(), "/usr/bin:/bin".into())],
            None,
            Arc::clone(&logs),
        );
        daemon.start();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(daemon.status()["last_exit"], 3);
        daemon.stop().await;
        assert_eq!(daemon.status()["state"], "stopped");
        let texts: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(texts.contains(&"hello".to_string()), "{texts:?}");
        let missing = Daemon::new("m", "/nonexistent".into(), vec![], vec![], None, Arc::clone(&logs));
        missing.start();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(missing.status()["state"], "failed");
        missing.stop().await;
        let long = Daemon::new("l", "/bin/sleep".into(), vec!["30".into()], vec![], None, logs);
        long.start();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(long.status()["state"], "running");
        long.stop().await;
    }
}
