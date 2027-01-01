//! A prune: what no snapshot needs is deleted for good.
//!
//! restic's prune asks the storage which snapshots there are, and deletes the data that none of them needs. A storage whose
//! list is without some of them, and that says nothing of it, has it delete what is theirs; with an empty list, all there is:
//! and that is a success. So it was with a Google Drive that refused a list, for rclone lost the error (rclone::told_of).
//!
//! So the snapshots are counted first, and the prune is stopped when it goes by fewer. It says by how many it goes before it
//! looks for what to delete. And where there is none at all it does not begin: a folder that cannot be read, as by the
//! permissions of an FTP server, is not found for rclone, and that is an empty list too.

use tokio_util::sync::CancellationToken;

use super::{Engine, OpError, OpResult, Operation, PRUNE, Repo, SOURCE_QUICKREST, Target, Value, ended, snapshot_id};

/// The page's code of a prune that was stopped, for it did not see every snapshot.
const UNSEEN: &str = "prune_unseen";
/// The page's code of one that did not begin, for there is no snapshot.
const NONE: &str = "prune_no_snapshot";

// ---------------------------
//   prune_args
// ---------------------------
/// restic's words for a prune that rewrites at most budget GiB (0: no limit).
pub(super) fn prune_args(budget: i64) -> Vec<String> {
    let mut args = vec!["prune".to_string()];
    if budget > 0 {
        args.push(format!("--max-repack-size={budget}G"));
    }
    args
}

// ---------------------------
//   goes_by
// ---------------------------
/// How many snapshots a prune goes by, when this is the line that says so.
pub(super) fn goes_by(line: &str) -> Option<usize> {
    let count = line.strip_prefix("finding data that is still in use for ")?;
    count.strip_suffix(" snapshots")?.parse().ok()
}

// ---------------------------
//   Watched
// ---------------------------
/// A prune that is listened to while it runs.
#[derive(Debug)]
pub(super) struct Watched {
    /// How many snapshots there were a moment before.
    there: usize,
    /// By how many it went, when they were fewer.
    fewer: Option<usize>,
    /// Stops it, and is stopped with its operation.
    pub(super) stop: CancellationToken,
}

// ---------------------------
//   Watched impl
// ---------------------------
impl Watched {
    /// Hear a line of it, and stop it when it goes by fewer snapshots than there were.
    pub(super) fn hears(&mut self, line: &str) {
        if let Some(seen) = goes_by(line).filter(|seen| *seen < self.there) {
            self.fewer = Some(seen);
            self.stop.cancel();
        }
    }

    /// Whether it was let go to its end: the failure of one that was stopped.
    pub(super) fn went(&self) -> OpResult<()> {
        let Some(seen) = self.fewer else { return Ok(()) };
        let text = format!(
            "It saw {seen} of the {} snapshots that were there a moment before",
            self.there
        );
        Err(OpError::failed(UNSEEN, &text))
    }
}

impl Engine {
    /// How many snapshots the storage shows in a repository.
    pub(super) async fn snapshots_shown(&self, op: &Operation, target: &Target) -> OpResult<usize> {
        let mut there = 0;
        // What it says of the storage is no snapshot.
        let mut count = |line: &str| there += usize::from(snapshot_id(Some(line)).is_some());
        let list = ["list", "--no-lock", "snapshots"].map(str::to_string);
        let listed = self
            .restic
            .run(target, &list, None, Some(&mut count), None, false, &op.cancel);
        ended(&listed.await?)?;
        Ok(there)
    }

    /// What a prune of a repository, held alone, is listened to with. Without any snapshot there is none: all that is in the
    /// repository would go, as what a first backup has sent before it was interrupted.
    pub(super) async fn watched(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<Watched> {
        let there = self.snapshots_shown(op, target).await?;
        if there == 0 {
            // Its time comes also while the first backup is made, for days perhaps.
            if op.row().trigger != "manual" && self.never_written(repo).await {
                self.log(op, "Not made: there is no snapshot here yet", SOURCE_QUICKREST);
                return Err(OpError::Cancelled);
            }
            return Err(OpError::failed(NONE, ""));
        }
        Ok(Watched {
            there,
            fewer: None,
            stop: op.cancel.child_token(),
        })
    }

    /// A prune, rewriting at most the plan's budget (the rest waits for the next prune).
    pub(super) async fn prune(&self, op: &Operation) -> OpResult<()> {
        if let Some(code) = self.store.config().repo(&op.repo).and_then(|r| self.keeps_all(r)) {
            return Err(OpError::failed(code, ""));
        }
        let (repo, target) = self.repo(op, &op.repo).await?;
        {
            let (_slot, _alone) = self.slot_and_exclusive(op, PRUNE, &[&repo.storage], &repo.id).await?;
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            self.prune_held(op, &repo, &target).await?;
        }
        self.tested(&repo, true, "").await;
        Ok(())
    }

    /// restic prune on a repository that is held alone.
    pub(super) async fn prune_held(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<()> {
        let mut watched = self.watched(op, repo, target).await?;
        let (stop, mut heard) = (watched.stop.clone(), self.heard(op));
        let mut on_text = |line: &str| {
            heard(line);
            watched.hears(line);
        };
        let mut on_count = |count: &Value| op.counts(count, false);
        let args = prune_args(repo.prune_budget);
        let ran = self
            .restic
            .run(target, &args, Some(&mut on_count), Some(&mut on_text), None, false, &stop);
        let ran = ran.await;
        watched.went()?;
        ended(&ran?).map(drop)
    }
}
