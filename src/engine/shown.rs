//! A storage that does not show at once what it was given.
//!
//! Most have a file in their lists as soon as they took it. Some have it later, and say nothing of that: the lists of a cloud
//! may come from another machine than the one that took the file, and a server that looks into each file for a virus first,
//! as ownCloud Infinite Scale and OpenCloud can, shows it when that is done.
//!
//! restic's prune deletes the data of every snapshot that it does not see, and is a success. One that waited for the backup
//! begins the moment after its snapshot was written: there it took the newest backup away. To count the snapshots a moment
//! before (pruning.rs) tells nothing of it, for both lists are without that one.
//!
//! So it is written down, of each repository, when the last snapshots were made that were put there: one of the plan and one
//! of the configuration. A prune waits until the storage shows them, and does not begin without. So does a copy for the one
//! of the plan, or it would be without the backup that it follows. A check too, for what is not shown is damage to restic;
//! and it says when they are not there after all.

use std::collections::HashSet;
use std::time::Duration;

use super::ahead::made_at;
use super::elsewhere::exactly;
use super::{Arc, Engine, OpError, OpResult, Operation, Repo, SOURCE_QUICKREST, Target, Value, local_time};

/// The history's key, before the ID of a repository, of when the last snapshot of its plan was made that was put there, in
/// nanoseconds.
pub const PUT: &str = "put:";
/// The same of the configuration's.
pub const PUT_CONFIG: &str = "put_config:";
/// Both of them.
pub(super) const ALL: [&str; 2] = [PUT, PUT_CONFIG];

/// For how many seconds it is waited after each look: five minutes in all.
const WAITS: [u32; 7] = [5, 10, 15, 30, 60, 90, 90];
/// A second of them.
const SECOND: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 1000 });

// ---------------------------
//   Shown
// ---------------------------
/// What a storage shows of a repository.
#[derive(Debug)]
pub(super) struct Shown {
    /// How many snapshots there are.
    pub(super) there: usize,
    /// When the one was made that was put there last and is not among them, in words.
    pub(super) lacks: Option<String>,
}

// ---------------------------
//   made_of
// ---------------------------
/// When a snapshot was made, as restic lists it, in nanoseconds.
pub(super) fn made_of(snapshot: &Value) -> Option<i64> {
    made_at(snapshot).and_then(exactly)
}

impl Engine {
    /// Write down when the last snapshot was made that was put in a repository, by one of the keys (PUT, PUT_CONFIG).
    pub(super) async fn remember_put(&self, key: &str, repo: &str, made: i64) {
        let (history, key) = (Arc::clone(&self.history), format!("{key}{repo}"));
        // What cannot be written down is not waited for.
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &made.to_string())).await;
    }

    /// Snapshots are deleted from a repository: those made at these times, or any for None. They are not waited for there any
    /// more.
    pub(super) async fn not_waited_for(&self, repo: &str, times: Option<Vec<i64>>) {
        let (history, keys) = (Arc::clone(&self.history), ALL.map(|key| format!("{key}{repo}")));
        let drop = move || {
            for key in keys {
                let put = history.get_meta(&key)?.and_then(|made| made.parse().ok());
                if put.is_some_and(|put| times.as_ref().is_none_or(|times| times.contains(&put))) {
                    history.delete_meta(&key)?;
                }
            }
            Ok::<_, rusqlite::Error>(())
        };
        let _ = tokio::task::spawn_blocking(drop).await;
    }

    /// The snapshots that the storage shows in a repository, as soon as the last ones that were put there are among them, by
    /// these keys (PUT, PUT_CONFIG); or those that there are when it was waited for them in vain.
    pub(super) async fn shown(&self, op: &Operation, repo: &Repo, target: &Target, keys: &[&str]) -> OpResult<Shown> {
        let history = Arc::clone(&self.history);
        let keys: Vec<String> = keys.iter().map(|key| format!("{key}{}", repo.id)).collect();
        let read = move || -> Vec<i64> {
            let kept = keys.iter().filter_map(|key| history.get_meta(key).ok().flatten());
            kept.filter_map(|made| made.parse().ok()).collect()
        };
        let put = tokio::task::spawn_blocking(read).await.unwrap_or_default();
        let mut waits = WAITS.iter();
        loop {
            let listed = self.restic.json(target, &["snapshots", "--no-lock"], &op.cancel).await?;
            let all = listed.as_array().map(Vec::as_slice).unwrap_or_default();
            let made: HashSet<i64> = all.iter().filter_map(made_of).collect();
            let lacks = put.iter().find(|put| !made.contains(put));
            let lacks = lacks.map(|put| local_time(put / 1_000_000_000));
            let first = waits.len() == WAITS.len();
            let (Some(when), Some(wait)) = (&lacks, waits.next()) else {
                if !first && lacks.is_none() {
                    self.log(op, "The storage shows it now", SOURCE_QUICKREST);
                }
                return Ok(Shown { there: all.len(), lacks });
            };
            if first {
                let text = format!(
                    "The storage does not show the snapshot of {when}, the last one that was put there: waiting for it, five \
                     minutes at most"
                );
                self.log(op, &text, SOURCE_QUICKREST);
            }
            tokio::select! {
                () = tokio::time::sleep(SECOND * *wait) => {}
                () = op.cancel.cancelled() => return Err(OpError::Cancelled),
            }
        }
    }
}
