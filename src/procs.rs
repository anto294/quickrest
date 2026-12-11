//! Child processes and the log buffer of the core.
//!
//! Every program quickrest runs (restic, rclone, hooks, the gateway) starts without a shell,
//! with an environment built from scratch, no stdin, and in a session of its own: it can
//! never reach a terminal the core was started from (TIOCSTI into a root shell), and a hook
//! can be stopped with its whole process group. A child dropped while it runs (a download
//! whose browser went away) gets SIGINT, then SIGKILL after STOP_TIMEOUT_S: restic removes
//! its lock on SIGINT.
//!
//! LogBuffer keeps the last lines of every part of the core for the Logs tab, and echoes
//! them to stdout from a thread of its own, so a stdout nobody reads never blocks anything.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::ExitStatus;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::consts::{LOG_BUFFER_LINES, RESTART_DELAY_MAX, RESTART_DELAY_MIN, RESTART_RESET_AFTER, STOP_TIMEOUT_S};

/// Lines waiting for stdout at most; more are dropped from stdout (never from the buffer).
const ECHO_QUEUE: usize = 1000;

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
    /// The queue of the echo thread, when echoing.
    echo: Option<SyncSender<String>>,
    /// Lines that did not fit the queue since the last one that did.
    dropped: Mutex<u64>,
}

// ---------------------------
//   LogBuffer impl
// ---------------------------
impl LogBuffer {
    /// Keep at most capacity lines; with echo, write them to stdout too.
    pub fn new(capacity: usize, echo: bool) -> Arc<Self> {
        let sender = echo.then(|| {
            let (sender, receiver) = sync_channel::<String>(ECHO_QUEUE);
            std::thread::Builder::new()
                .name("log-echo".into())
                .spawn(move || {
                    let stdout = std::io::stdout();
                    for line in receiver {
                        // stdout gone or closed: the line stays in the buffer.
                        let _ = writeln!(stdout.lock(), "{line}");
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
        })
    }

    /// The buffer of the core: LOG_BUFFER_LINES lines, echoed.
    pub fn standard() -> Arc<Self> {
        Self::new(LOG_BUFFER_LINES, true)
    }

    /// Number of the newest line, 0 before the first.
    pub fn last_seq(&self) -> u64 {
        lock(&self.inner).1
    }

    /// Add a line. Safe from any thread, never waits for stdout.
    pub fn add(&self, source: &str, text: &str) {
        let text = text.trim_end();
        {
            let mut inner = lock(&self.inner);
            inner.1 += 1;
            let seq = inner.1;
            if inner.0.len() >= self.capacity {
                inner.0.pop_front();
            }
            let time = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
            inner.0.push_back(LogLine {
                seq,
                time,
                source: source.to_string(),
                text: text.to_string(),
            });
        }
        if let Some(sender) = &self.echo {
            let mut dropped = lock(&self.dropped);
            let mut line = format!("[{source}] {text}");
            if *dropped > 0 {
                let _ = write!(line, " ({} earlier lines were not echoed: stdout was too slow)", *dropped);
            }
            match sender.try_send(line) {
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

// ---------------------------
//   new_session
// ---------------------------
/// Start the child in a session (and process group) of its own, with no stdin, killed by nothing but us.
#[allow(unsafe_code)]
pub fn new_session(command: &mut Command) -> &mut Command {
    command.stdin(std::process::Stdio::null()).kill_on_drop(false);
    // SAFETY: the closure runs in the child between fork and exec, where only
    // async-signal-safe calls are allowed: setsid(2) is one, and the closure allocates
    // nothing and touches no lock.
    unsafe {
        command.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(std::io::Error::from));
    }
    command
}

// ---------------------------
//   Running
// ---------------------------
/// A running child that is stopped when dropped: SIGINT (to its process group), then SIGKILL after STOP_TIMEOUT_S.
pub struct Running {
    /// The child, until it was waited for or handed to the reaper.
    child: Option<Child>,
}

// ---------------------------
//   Running impl
// ---------------------------
impl Running {
    /// Watch a child started by new_session.
    pub fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    /// The child.
    pub fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("a child until stop or drop")
    }

    /// Wait for the child to exit by itself.
    pub async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child().wait().await?;
        self.child = None;
        Ok(status)
    }

    /// Stop the child (signal to its group, SIGKILL after the timeout) and wait for it.
    pub async fn stop(&mut self, signal: Signal) -> Option<ExitStatus> {
        let mut child = self.child.take()?;
        stop_child(&mut child, signal, Duration::from_secs(STOP_TIMEOUT_S)).await
    }
}

// ---------------------------
//   Running Drop
// ---------------------------
impl Drop for Running {
    /// A child still running is asked to stop, and killed later by a reaper task.
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                stop_child(&mut child, Signal::SIGINT, Duration::from_secs(STOP_TIMEOUT_S)).await;
            });
        } else if let Some(pid) = child.id() {
            let _ = killpg(Pid::from_raw(i32::try_from(pid).unwrap_or(0)), Signal::SIGKILL);
        }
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
    child.wait().await.ok()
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
//   next_line
// ---------------------------
/// The next line of reader, keeping at most limit bytes of it; None at the end.
pub async fn next_line<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> std::io::Result<Option<Line>> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if line.is_empty() && !too_long {
                return Ok(None);
            }
            break;
        }
        let (used, done) = match available.iter().position(|b| *b == b'\n') {
            Some(end) => (end + 1, true),
            None => (available.len(), false),
        };
        if !too_long {
            let take = if done { used - 1 } else { used };
            if line.len() + take > limit {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(used);
        if done {
            break;
        }
    }
    if too_long {
        return Ok(Some(Line::TooLong));
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(Some(Line::Text(String::from_utf8_lossy(&line).into_owned())))
}

// ---------------------------
//   pump
// ---------------------------
/// Pass every line of a stream to the log under source, until it closes.
async fn pump<R: AsyncRead + Unpin>(stream: R, logs: &LogBuffer, source: &str) {
    let mut reader = BufReader::new(stream);
    loop {
        match next_line(&mut reader, 64 * 1024).await {
            Ok(Some(Line::Text(text))) => logs.add(source, &text),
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let echoed = LogBuffer::new(10, true);
        echoed.add("x", "to stdout");
        assert_eq!(echoed.since(0).len(), 1);
    }

    #[tokio::test]
    async fn lines_are_capped() {
        let data: &[u8] = b"short\r\nwaaaaaaaaaaaaaaay too long\nnext\nlast";
        let mut reader = BufReader::with_capacity(4, data);
        assert_eq!(next_line(&mut reader, 10).await.unwrap(), Some(Line::Text("short".into())));
        assert_eq!(next_line(&mut reader, 10).await.unwrap(), Some(Line::TooLong));
        assert_eq!(next_line(&mut reader, 10).await.unwrap(), Some(Line::Text("next".into())));
        assert_eq!(next_line(&mut reader, 10).await.unwrap(), Some(Line::Text("last".into())));
        assert_eq!(next_line(&mut reader, 10).await.unwrap(), None);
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
