//! Delayed deletions: with a delay set (settings.delete_delay, in hours, or DELETE_DELAY_HOURS
//! which the page cannot change), no snapshot is deleted at once. A deletion chosen in the
//! page, and each snapshot a plan's retention would remove, is written down here with the
//! time it is due; a notification says so, and anyone who may run the plan's operations can
//! keep the snapshot until then. The scheduler queues the deletions that are due; only then
//! does restic forget them (a prune frees their data later, as ever).
//!
//! A deletion of the retention is looked at again at each run of it: a snapshot the
//! retention no longer removes (it was changed, or the snapshot is gone) is dropped from the
//! list; one kept stays kept until then (the retention never removes it, a deletion chosen
//! in the page of that snapshot starts a new wait). It is kept in every repository of the plan
//! that has the same backup: gone from a copy alone, it would be copied there again by the next
//! backup, to wait and to go once more, with a notification each time. A deletion chosen in the
//! page that is kept is dropped.
//!
//! The list is deletions.json in the core's folder: it holds no secret. A file that cannot
//! be read is logged and set aside: the deletions it held do not happen (the retention
//! writes its own down again, with a new wait).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::clock::SLACK;
use crate::{random, storage};

/// The list, in the core's folder.
pub const DELETIONS_FILE: &str = "deletions.json";
/// The longest delay that may be set, in hours (30 days).
pub const MAX_DELAY_HOURS: i64 = 720;
/// A deletion that was queued and is still there is queued again after this long (seconds).
pub const RETRY_AFTER: i64 = 3600;
/// Deletions waiting at most: past it the retention writes down no more (until some are
/// done), and a deletion chosen in the page is refused.
pub const MAX_DELETIONS: usize = 10_000;
/// The longest file read.
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// The letters of an ID.
const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// The shortest snapshot ID compared (restic's short IDs).
pub const SHORT_ID: usize = 8;

// ---------------------------
//   Deletion
// ---------------------------
/// A snapshot that waits to be deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deletion {
    /// Its ID.
    pub id: String,
    /// The repository.
    pub repo: String,
    /// The plan whose retention removes it; None for a deletion chosen in the page.
    #[serde(default)]
    pub plan: Option<String>,
    /// The snapshot's ID.
    pub snapshot: String,
    /// When the snapshot was made, in nanoseconds: the same in the plan's repository and in its copies, where it has
    /// another ID. None for a deletion chosen in the page, or written down up to 0.3.16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<i64>,
    /// When it was written down (Unix seconds).
    pub asked: i64,
    /// When it is deleted, at the earliest.
    pub due: i64,
    /// Who asked for it, as the audit names them; "retention" for the plan's retention.
    pub by: String,
    /// Who kept it (a deletion of the retention that waits no more), else empty.
    #[serde(default)]
    pub kept_by: String,
    /// When its deletion was last queued.
    #[serde(default)]
    pub tried: i64,
}

// ---------------------------
//   Removed
// ---------------------------
/// A snapshot that a retention would remove: its ID, and when it was made (Deletion::made).
pub type Removed = (String, Option<i64>);

// ---------------------------
//   Failure
// ---------------------------
/// Why the list was not changed: a code for the page and a text for the log.
#[derive(Debug)]
pub struct Failure {
    /// deletions_full or save_failed.
    pub code: &'static str,
    /// What happened.
    pub text: String,
}

// ---------------------------
//   Failure From
// ---------------------------
impl From<io::Error> for Failure {
    /// A list that could not be written.
    fn from(err: io::Error) -> Self {
        Self {
            code: "save_failed",
            text: err.to_string(),
        }
    }
}

// ---------------------------
//   Marked
// ---------------------------
/// What a run of the retention found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Marked {
    /// The snapshots to delete now: their wait is over.
    pub now: Vec<String>,
    /// How many were written down by this run.
    pub added: usize,
    /// How many of the retention wait, these included.
    pub waiting: usize,
    /// When the first of those is due.
    pub next: Option<i64>,
}

// ---------------------------
//   Due
// ---------------------------
/// Deletions to queue: those chosen in a repository (plan None), or a plan's retention there.
#[derive(Debug, PartialEq, Eq)]
pub struct Due {
    /// The repository.
    pub repo: String,
    /// The plan, for its retention.
    pub plan: Option<String>,
    /// The snapshots (chosen ones only).
    pub snapshots: Vec<String>,
}

// ---------------------------
//   Deletions
// ---------------------------
/// The list of deletions that wait.
pub struct Deletions {
    /// deletions.json.
    path: PathBuf,
    /// The deletions.
    items: Mutex<Vec<Deletion>>,
    /// One writer at a time, each writing the list as it is then.
    writing: tokio::sync::Mutex<()>,
}

// ---------------------------
//   lock
// ---------------------------
/// A mutex's value, even after a panic elsewhere.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   same_snapshot
// ---------------------------
/// Whether two snapshot IDs name the same snapshot (one may be a short ID of the other).
pub fn same_snapshot(a: &str, b: &str) -> bool {
    a.len() >= SHORT_ID && b.len() >= SHORT_ID && (a.starts_with(b) || b.starts_with(a))
}

// ---------------------------
//   now
// ---------------------------
/// The wall clock in whole seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// ---------------------------
//   local_time
// ---------------------------
/// A time (Unix seconds) as the host's local date and time, to the minute.
pub fn local_time(at: i64) -> String {
    crate::clock::local_text(at, "%Y-%m-%d %H:%M").unwrap_or_else(|| at.to_string())
}

// ---------------------------
//   Deletions impl
// ---------------------------
impl Deletions {
    /// The list in folder; a problem to log when its file could not be read (it is set aside
    /// as deletions.json.broken, and the list starts empty).
    pub fn open(folder: &Path) -> (Self, Option<String>) {
        let path = folder.join(DELETIONS_FILE);
        let (items, problem) = match storage::read_small(&path, MAX_FILE) {
            Ok(None) => (Vec::new(), None),
            Ok(Some(bytes)) => match serde_json::from_slice::<Vec<Deletion>>(&bytes) {
                Ok(items) => (items, None),
                Err(err) => (Vec::new(), Some(err.to_string())),
            },
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        if problem.is_some() {
            let _ = std::fs::rename(&path, folder.join(format!("{DELETIONS_FILE}.broken")));
        }
        let deletions = Self {
            path,
            items: Mutex::new(items),
            writing: tokio::sync::Mutex::new(()),
        };
        (deletions, problem)
    }

    /// Write the list as it is now.
    async fn save(&self) -> io::Result<()> {
        let _writing = self.writing.lock().await;
        let bytes = serde_json::to_vec_pretty(&*lock(&self.items)).map_err(io::Error::other)?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || storage::write_atomic(&path, &bytes))
            .await
            .map_err(io::Error::other)?
    }

    /// Every deletion, the first due first.
    pub fn list(&self) -> Vec<Deletion> {
        let mut items = lock(&self.items).clone();
        items.sort_by(|a, b| (a.due, &a.repo, &a.snapshot).cmp(&(b.due, &b.repo, &b.snapshot)));
        items
    }

    /// How many deletions wait (not kept), and when the first is due: for the page's banner.
    pub fn waiting(&self) -> (usize, Option<i64>) {
        let items = lock(&self.items);
        let waiting = items.iter().filter(|d| d.kept_by.is_empty());
        (waiting.clone().count(), waiting.map(|d| d.due).min())
    }

    /// Whether any deletion is of the repository.
    pub fn has(&self, repo: &str) -> bool {
        lock(&self.items).iter().any(|d| d.repo == repo)
    }

    /// Write down the deletion of snapshots chosen in the page, due delay hours from now: a
    /// snapshot already waiting keeps its time (one the retention waits for, or kept, starts
    /// a wait of its own). How many were added, and when they are due.
    pub async fn ask(
        &self,
        repo: &str,
        snapshots: &[String],
        by: &str,
        now: i64,
        delay: i64,
    ) -> Result<(usize, i64), Failure> {
        let due = now + delay * 3600;
        let added = {
            let mut items = lock(&self.items);
            let new: Vec<&String> = snapshots
                .iter()
                .filter(|s| {
                    !items
                        .iter()
                        .any(|d| d.repo == repo && d.plan.is_none() && same_snapshot(&d.snapshot, s))
                })
                .collect();
            if items.len() + new.len() > MAX_DELETIONS {
                return Err(Failure {
                    code: "deletions_full",
                    text: format!("{MAX_DELETIONS} deletions wait already"),
                });
            }
            items.retain(|d| !(d.repo == repo && d.plan.is_some() && new.iter().any(|s| same_snapshot(&d.snapshot, s))));
            for snapshot in &new {
                items.push(Deletion {
                    id: random::choice(ID_ALPHABET, 12),
                    repo: repo.to_string(),
                    plan: None,
                    snapshot: (*snapshot).clone(),
                    made: None,
                    asked: now,
                    due,
                    by: by.to_string(),
                    kept_by: String::new(),
                    tried: 0,
                });
            }
            new.len()
        };
        if added > 0 {
            self.save().await?;
        }
        Ok((added, due))
    }

    /// A run of a plan's retention on a repository, which would remove the snapshots remove:
    /// its deletions no longer in remove are dropped, those new are written down (due delay
    /// hours from now, up to MAX_DELETIONS), and those due and not kept are to be deleted now
    /// (a snapshot chosen in the page waits for its own time). One written down later than now, by a
    /// clock that was wrong, would wait for years: its wait starts again. One that is kept in another
    /// repository of the plan is kept here too.
    pub async fn retention(
        &self,
        repo: &str,
        plan: &str,
        remove: &[Removed],
        now: i64,
        delay: i64,
    ) -> Result<Marked, Failure> {
        let (marked, changed) = {
            let mut items = lock(&self.items);
            let before = items.len();
            let ours = |d: &Deletion| d.repo == repo && d.plan.as_deref() == Some(plan);
            let of_another_time = |d: &Deletion| d.kept_by.is_empty() && d.asked > now + SLACK;
            let removed = |d: &Deletion| remove.iter().any(|(s, _)| same_snapshot(&d.snapshot, s));
            items.retain(|d| !ours(d) || (removed(d) && !of_another_time(d)));
            let mut changed = items.len() != before;
            let mut marked = Marked::default();
            for (snapshot, made) in remove {
                let known = |d: &&mut Deletion| d.repo == repo && same_snapshot(&d.snapshot, snapshot);
                if let Some(known) = items.iter_mut().find(known) {
                    // Written down by a version that did not say when it was made.
                    if known.plan.is_some() && made.is_some() && known.made.is_none() {
                        known.made = *made;
                        changed = true;
                    }
                    continue;
                }
                if items.len() >= MAX_DELETIONS {
                    continue;
                }
                let kept = |d: &&Deletion| d.plan.as_deref() == Some(plan) && made.is_some() && d.made == *made;
                let kept_by = items
                    .iter()
                    .filter(kept)
                    .map(|d| d.kept_by.clone())
                    .find(|who| !who.is_empty());
                marked.added += usize::from(kept_by.is_none());
                items.push(Deletion {
                    id: random::choice(ID_ALPHABET, 12),
                    repo: repo.to_string(),
                    plan: Some(plan.to_string()),
                    snapshot: snapshot.clone(),
                    made: *made,
                    asked: now,
                    due: now + delay * 3600,
                    by: "retention".into(),
                    kept_by: kept_by.unwrap_or_default(),
                    tried: 0,
                });
                changed = true;
            }
            for d in items.iter().filter(|d| ours(d) && d.kept_by.is_empty()) {
                if d.due <= now {
                    marked.now.push(d.snapshot.clone());
                } else {
                    marked.waiting += 1;
                    marked.next = Some(marked.next.map_or(d.due, |next| next.min(d.due)));
                }
            }
            (marked, changed)
        };
        if changed {
            self.save().await?;
        }
        Ok(marked)
    }

    /// The snapshots chosen in the page in a repository whose wait is over and that are not kept.
    pub fn chosen_due(&self, repo: &str, now: i64) -> Vec<String> {
        lock(&self.items)
            .iter()
            .filter(|d| d.repo == repo && d.plan.is_none() && d.due <= now)
            .map(|d| d.snapshot.clone())
            .collect()
    }

    /// Two repositories take the place of each other: what waits in each is of the other from now on.
    pub async fn swap_repos(&self, one: &str, other: &str) -> io::Result<()> {
        let mut any = false;
        for deletion in lock(&self.items).iter_mut() {
            let to = [(one, other), (other, one)]
                .into_iter()
                .find(|(from, _)| deletion.repo == *from);
            if let Some((_, to)) = to {
                deletion.repo = to.to_string();
                any = true;
            }
        }
        if any { self.save().await } else { Ok(()) }
    }

    /// The snapshots of a repository that were deleted, or are gone: their deletions end.
    pub async fn done(&self, repo: &str, snapshots: &[String]) -> io::Result<()> {
        let changed = {
            let mut items = lock(&self.items);
            let before = items.len();
            items.retain(|d| !(d.repo == repo && snapshots.iter().any(|s| same_snapshot(&d.snapshot, s))));
            items.len() != before
        };
        if changed { self.save().await } else { Ok(()) }
    }

    /// Keep the snapshots of the deletions ids: one chosen in the page is dropped, one of the
    /// retention waits no more (kept by who), nor does the same backup in the other repositories
    /// of its plan. What was kept, each with its repository, its snapshot and whether it is one of ids.
    pub async fn keep(&self, ids: &[String], who: &str) -> io::Result<Vec<(String, String, bool)>> {
        let kept: Vec<(String, String, bool)> = {
            let mut items = lock(&self.items);
            let of_then = |d: &Deletion| Some((d.plan.clone()?, d.made?));
            let asked = |d: &Deletion| ids.contains(&d.id) && d.kept_by.is_empty();
            let backups: Vec<(String, i64)> = items.iter().filter(|d| asked(d)).filter_map(of_then).collect();
            let wanted = |d: &Deletion| {
                let same = || of_then(d).is_some_and(|one| backups.contains(&one));
                d.kept_by.is_empty() && (ids.contains(&d.id) || same())
            };
            let told = |d: &Deletion| (d.repo.clone(), d.snapshot.clone(), ids.contains(&d.id));
            let kept = items.iter().filter(|d| wanted(d)).map(told).collect();
            items.retain(|d| !(wanted(d) && d.plan.is_none()));
            for d in items.iter_mut().filter(|d| wanted(d)) {
                d.kept_by = who.to_string();
            }
            kept
        };
        if !kept.is_empty() {
            self.save().await?;
        }
        Ok(kept)
    }

    /// The deletions to queue now: those due, not kept, not queued within RETRY_AFTER, of a
    /// repository known (known); the others of a repository gone are dropped. Each is
    /// marked as queued now.
    pub async fn due(&self, now: i64, known: impl Fn(&str) -> bool) -> io::Result<Vec<Due>> {
        let (due, changed) = {
            let mut items = lock(&self.items);
            let before = items.len();
            items.retain(|d| known(&d.repo));
            let mut changed = items.len() != before;
            let mut due: Vec<Due> = Vec::new();
            for d in items
                .iter_mut()
                .filter(|d| d.kept_by.is_empty() && d.due <= now && !(-SLACK..RETRY_AFTER).contains(&(now - d.tried)))
            {
                d.tried = now;
                changed = true;
                match due.iter_mut().find(|q| q.repo == d.repo && q.plan == d.plan) {
                    Some(q) if d.plan.is_none() => q.snapshots.push(d.snapshot.clone()),
                    Some(_) => {}
                    None => due.push(Due {
                        repo: d.repo.clone(),
                        plan: d.plan.clone(),
                        snapshots: if d.plan.is_none() {
                            vec![d.snapshot.clone()]
                        } else {
                            Vec::new()
                        },
                    }),
                }
            }
            (due, changed)
        };
        if changed {
            self.save().await?;
        }
        Ok(due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaa11111111";
    const B: &str = "bbbbbbbb22222222";
    const C: &str = "cccccccc33333333";

    /// Snapshots that a retention would remove, made one after the other.
    fn removed(ids: &[&str]) -> Vec<Removed> {
        ids.iter()
            .zip(1..)
            .map(|(id, made)| ((*id).to_string(), Some(made)))
            .collect()
    }

    /// One that is kept in a repository is kept in the copies of its plan too, where it has another ID: when it waits
    /// there already, and when it is copied there again. Not another backup, nor that of another plan.
    #[tokio::test]
    async fn kept_in_every_repository_of_its_plan() {
        let dir = tempfile::tempdir().unwrap();
        let (list, _) = Deletions::open(dir.path());
        let of = |repo: &str| -> Vec<(String, String)> {
            let mine = list.list().into_iter().filter(|d| d.repo == repo);
            mine.map(|d| (d.snapshot, d.kept_by)).collect()
        };
        // Written down by a version before, and seen again since.
        let before = vec![(A.to_string(), None), (B.to_string(), None)];
        list.retention("main", "p1", &before, 0, 1).await.unwrap();
        list.retention("main", "p1", &removed(&[A, B]), 10, 1).await.unwrap();
        list.retention("copy", "p1", &removed(&["a-copied", "b-copied"]), 10, 1)
            .await
            .unwrap();
        list.retention("other", "p2", &removed(&["a-another"]), 10, 1).await.unwrap();
        let first = list.list().into_iter().find(|d| d.snapshot == A).unwrap().id;
        let kept = list.keep(&[first], "ann").await.unwrap();
        let told = |repo: &str, snapshot: &str, asked: bool| (repo.to_string(), snapshot.to_string(), asked);
        assert_eq!(kept, [told("main", A, true), told("copy", "a-copied", false)]);
        let who = |snapshot: &str, who: &str| (snapshot.to_string(), who.to_string());
        assert_eq!(of("copy"), [who("a-copied", "ann"), who("b-copied", "")]);
        assert_eq!(of("other"), [who("a-another", "")]);
        // Made again in the copy, under one more ID: nothing new waits.
        list.done("copy", &["a-copied".into(), "b-copied".into()]).await.unwrap();
        let marked = list.retention("copy", "p1", &removed(&["a-copied2"]), 20, 0).await.unwrap();
        assert_eq!(marked, Marked::default());
        assert_eq!(of("copy"), [who("a-copied2", "ann")]);
        // Of two whose times nobody knows, none is taken for the other.
        list.retention("main", "p3", &[(C.into(), None)], 0, 1).await.unwrap();
        let third = list.list().into_iter().find(|d| d.snapshot == C).unwrap().id;
        list.keep(&[third], "ann").await.unwrap();
        list.retention("last", "p3", &[("c-copied".into(), None)], 0, 1)
            .await
            .unwrap();
        assert_eq!(of("last"), [who("c-copied", "")]);
    }

    /// A deletion chosen in the page waits its time, is queued once within RETRY_AFTER, and
    /// a kept one is dropped; the list survives a restart, a broken one is set aside.
    #[tokio::test]
    async fn chosen_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let (list, problem) = Deletions::open(dir.path());
        assert!(problem.is_none() && list.list().is_empty() && !list.has("r1"));
        let (added, due) = list.ask("r1", &[A.into(), B.into()], "ann", 1000, 2).await.unwrap();
        assert_eq!((added, due), (2, 1000 + 7200));
        // The same snapshot again, by its short ID: it keeps its time.
        assert_eq!(list.ask("r1", &["aaaaaaaa".into()], "bob", 5000, 2).await.unwrap().0, 0);
        assert!(list.has("r1"));
        assert_eq!(list.waiting(), (2, Some(8200)));
        assert!(list.chosen_due("r1", 8199).is_empty());
        assert_eq!(list.chosen_due("r1", 8200), [A, B]);
        let known = |repo: &str| repo == "r1";
        assert!(list.due(8199, known).await.unwrap().is_empty());
        let due = list.due(8200, known).await.unwrap();
        assert_eq!(
            due,
            [Due {
                repo: "r1".into(),
                plan: None,
                snapshots: vec![A.into(), B.into()]
            }]
        );
        assert!(list.due(8300, known).await.unwrap().is_empty());
        assert_eq!(list.due(8200 + RETRY_AFTER, known).await.unwrap().len(), 1);
        let id = list.list().iter().find(|d| d.snapshot == B).unwrap().id.clone();
        assert_eq!(
            list.keep(&[id.clone(), "nope".into()], "carl").await.unwrap(),
            [("r1".to_string(), B.to_string(), true)]
        );
        assert!(list.keep(&[id], "carl").await.unwrap().is_empty());
        list.done("r1", &[A.into()]).await.unwrap();
        assert!(list.list().is_empty());
        list.ask("r1", &[C.into()], "ann", 0, 1).await.unwrap();
        let (again, _) = Deletions::open(dir.path());
        assert_eq!(again.list()[0].snapshot, C);
        // A repository that is gone takes its deletions along.
        assert!(again.due(10_000, |_| false).await.unwrap().is_empty());
        assert!(again.list().is_empty());
        std::fs::write(dir.path().join(DELETIONS_FILE), "{").unwrap();
        let (broken, problem) = Deletions::open(dir.path());
        assert!(problem.is_some() && broken.list().is_empty());
        assert!(dir.path().join("deletions.json.broken").exists());
    }

    /// What a clock ten years ahead wrote down does not wait for ten years once the clock is right: a
    /// deletion of the retention starts its wait again, unless it was kept, and one that was tried is
    /// tried again.
    #[tokio::test]
    async fn what_a_wrong_clock_wrote_down() {
        let dir = tempfile::tempdir().unwrap();
        let (list, _) = Deletions::open(dir.path());
        let years = 3650 * 86400;
        list.retention("r1", "p1", &removed(&[A, B]), years, 1).await.unwrap();
        let kept = list.list().into_iter().find(|d| d.snapshot == B).unwrap().id;
        list.keep(&[kept], "ann").await.unwrap();
        let marked = list.retention("r1", "p1", &removed(&[A, B]), 1000, 1).await.unwrap();
        assert_eq!((marked.added, marked.waiting, marked.next), (1, 1, Some(4600)));
        assert_eq!(
            list.list().iter().map(|d| (d.asked, d.kept_by.as_str())).collect::<Vec<_>>(),
            [(1000, ""), (years, "ann")]
        );
        // Written down a little later than now, by a clock that was put right since: it keeps its wait.
        let marked = list.retention("r1", "p1", &removed(&[A, B]), 1000 - SLACK, 1).await.unwrap();
        assert_eq!((marked.added, marked.next), (0, Some(4600)));
        // Queued by the clock of then, and not made.
        assert_eq!(list.due(years, |_| true).await.unwrap().len(), 1);
        assert!(list.due(4599, |_| true).await.unwrap().is_empty());
        assert_eq!(list.due(4600, |_| true).await.unwrap().len(), 1);
        assert!(list.due(4600 + RETRY_AFTER - 1, |_| true).await.unwrap().is_empty());
    }

    /// Two repositories that change place: what waits in each is of the other, after a restart too.
    #[tokio::test]
    async fn deletions_follow_their_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (list, _) = Deletions::open(dir.path());
        for (repo, snapshot) in [("r1", A), ("r2", B), ("r3", C)] {
            list.ask(repo, &[snapshot.into()], "ann", 1000, 2).await.unwrap();
        }
        list.swap_repos("r1", "r2").await.unwrap();
        for list in [list, Deletions::open(dir.path()).0] {
            let due = |repo: &str| list.chosen_due(repo, 9000);
            assert_eq!(
                (due("r1"), due("r2"), due("r3")),
                (vec![B.to_string()], vec![A.into()], vec![C.into()])
            );
        }
    }

    /// The retention writes its deletions down, deletes those due, drops those it no longer
    /// removes, never one kept; a deletion chosen in the page waits for its own time.
    #[tokio::test]
    async fn retention_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let (list, _) = Deletions::open(dir.path());
        let marked = list.retention("r1", "p1", &removed(&[A, B]), 0, 1).await.unwrap();
        assert_eq!(
            marked,
            Marked {
                now: Vec::new(),
                added: 2,
                waiting: 2,
                next: Some(3600)
            }
        );
        // Without a delay (it was turned off): written down and due at once.
        let marked = list.retention("r1", "p1", &removed(&[A, B, C]), 100, 0).await.unwrap();
        assert_eq!((marked.now, marked.added, marked.waiting), (vec![C.to_string()], 1, 2));
        let due = list.due(3600, |_| true).await.unwrap();
        assert_eq!(
            due,
            [Due {
                repo: "r1".into(),
                plan: Some("p1".into()),
                snapshots: Vec::new()
            }]
        );
        let a = list.list().into_iter().find(|d| d.snapshot == A).unwrap();
        assert_eq!(list.keep(&[a.id], "ann").await.unwrap().len(), 1);
        assert_eq!(list.list().iter().filter(|d| d.kept_by == "ann").count(), 1);
        // The retention no longer removes C; B is due; A is kept.
        let marked = list.retention("r1", "p1", &removed(&[A, B]), 3600, 1).await.unwrap();
        assert_eq!((marked.now, marked.added, marked.waiting), (vec![B.to_string()], 0, 0));
        assert!(list.list().iter().all(|d| d.snapshot != C));
        // Chosen in the page: its own wait, the retention's deletion gone.
        list.ask("r1", &[A.into()], "bob", 3600, 5).await.unwrap();
        let a = list.list().into_iter().find(|d| d.snapshot == A).unwrap();
        assert_eq!((a.plan, a.due, a.kept_by.as_str()), (None, 3600 + 5 * 3600, ""));
        let marked = list.retention("r1", "p1", &removed(&[A, B]), 3700, 1).await.unwrap();
        assert_eq!(marked.now, [B]);
        // The list is full: no more are written down, a choice is refused.
        let many: Vec<Removed> = (0..MAX_DELETIONS).map(|n| (format!("{n:016x}"), None)).collect();
        let marked = list.retention("r2", "p2", &many, 0, 1).await.unwrap();
        assert_eq!(marked.added, MAX_DELETIONS - 2);
        assert_eq!(
            list.ask("r3", &[C.into()], "x", 0, 1).await.unwrap_err().code,
            "deletions_full"
        );
    }
}
