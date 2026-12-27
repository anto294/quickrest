//! What restic takes out of a snapshot, piece by piece, for a download that goes to the browser as it comes: a file as
//! it is, or a folder as an archive. Its end is told only when restic ended well. When its size was told before its
//! last piece waits for that too: with less than there should be, or more, nobody takes it for whole.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::process::ChildStdout;
use tokio::task::JoinHandle;

use super::{AsyncReadExt, Bytes, DOWNLOAD_CHUNK, EXIT_OK, Redactor, Shared};
use crate::procs::{Running, read_end};

/// The end of what restic says on stderr that is kept, in bytes.
const SAID_KEPT: usize = 64 * 1024;
/// How long the second piece is waited for, before the answer begins: with it, or with none, more is known of the whole.
const SECOND: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 2000 });

// ---------------------------
//   Dump
// ---------------------------
/// One that is under way.
pub(super) struct Dump {
    /// restic; it is stopped when this is dropped.
    running: Running,
    /// What it writes.
    stdout: ChildStdout,
    /// What it says, read to its end: it never waits for it.
    said: JoinHandle<Vec<u8>>,
    /// Takes the passwords out of that.
    redact: Redactor,
    /// The share of the repository, until restic has ended.
    shared: Option<Shared>,
    /// The pieces read before the answer began.
    ahead: VecDeque<Bytes>,
    /// How much is still to come, when the size of the whole was told.
    left: Option<u64>,
    /// Whether restic has ended.
    over: bool,
}

impl Dump {
    /// One that was started, with its share of the repository; None when it has no output.
    pub(super) fn new(mut running: Running, redact: Redactor, shared: Shared) -> Option<Self> {
        let (stdout, stderr) = (running.child().stdout.take()?, running.child().stderr.take()?);
        Some(Self {
            running,
            stdout,
            said: tokio::spawn(read_end(stderr, SAID_KEPT)),
            redact,
            shared: Some(shared),
            ahead: VecDeque::new(),
            left: None,
            over: false,
        })
    }

    /// Wait for it to begin: the size of the whole, when that is here already; or how restic ended (its code) and what
    /// it said.
    pub(super) async fn begins(&mut self) -> Result<Option<u64>, (i32, String)> {
        while self.ahead.len() < 2 {
            let limit = if self.ahead.is_empty() { Duration::MAX } else { SECOND };
            let Ok(read) = tokio::time::timeout(limit, self.read()).await else {
                return Ok(None);
            };
            match read {
                Ok(Some(piece)) => self.ahead.push_back(piece),
                Ok(None) => {
                    self.end().await?;
                    return Ok(Some(self.size_ahead()));
                }
                Err(why) => return Err((-1, why)),
            }
        }
        Ok(None)
    }

    /// The bytes of the pieces that were read before.
    fn size_ahead(&self) -> u64 {
        self.ahead.iter().map(|piece| piece.len() as u64).sum()
    }

    /// Tell how large the whole is to be: what is believed of it, as far as it is known by now.
    pub(super) fn expect(&mut self, size: u64) -> Option<u64> {
        self.left = Some(size).filter(|size| *size >= self.size_ahead());
        self.left
    }

    /// The next piece, None at the end; or why it broke off, for the end of a sentence.
    pub(super) async fn next(&mut self) -> Result<Option<Bytes>, String> {
        let ended = |(code, text): (i32, String)| format!(" (exit {code}): {text}");
        let there = match self.ahead.pop_front() {
            None if self.over => return Ok(None),
            None => self.read().await?,
            there => there,
        };
        let Some(piece) = there else {
            self.end().await.map_err(ended)?;
            let less = |left| Err(format!(": it has {left} bytes less than its size in the snapshot"));
            return self.left.map_or(Ok(None), less);
        };
        if let Some(left) = self.left {
            let left = left.checked_sub(piece.len() as u64);
            if left == Some(0) && self.ahead.is_empty() && self.read().await?.is_none() {
                self.end().await.map_err(ended)?;
            } else if left.is_none_or(|left| left == 0) {
                return Err(": it is larger than its size in the snapshot".into());
            }
            self.left = left;
        }
        Ok(Some(piece))
    }

    /// Read a piece; None when there is no more.
    async fn read(&mut self) -> Result<Option<Bytes>, String> {
        let mut piece = vec![0u8; DOWNLOAD_CHUNK];
        let read = self.stdout.read(&mut piece).await.map_err(|err| format!(": {err}"))?;
        piece.truncate(read);
        Ok((read > 0).then(|| Bytes::from(piece)))
    }

    /// Wait for restic to end, and let the repository go; its code and what it said, when it did not end well.
    async fn end(&mut self) -> Result<(), (i32, String)> {
        let code = self.running.wait().await.ok().and_then(|status| status.code());
        self.shared = None;
        self.over = true;
        if code == Some(EXIT_OK) {
            return Ok(());
        }
        let said = (&mut self.said).await.unwrap_or_default();
        let text = self.redact.apply(&String::from_utf8_lossy(&said));
        Err((code.unwrap_or(-1), text.trim().to_string()))
    }
}
