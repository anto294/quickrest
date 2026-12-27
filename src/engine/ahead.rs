//! A snapshot dated later than now: the clock was wrong when it was made, or it is now.
//!
//! restic goes by the dates. One of the year 2036 is the newest for ten years: a retention that keeps the
//! last snapshot keeps that one, and removes each new backup as soon as it is made; and each of them ended
//! well. On a machine whose clock went back, as with a dead battery, all that was made before is later than
//! now, and it is the same. There the retention waits, and the backup ends with a warning that says it,
//! until the clock is right and no snapshot is dated so.

use std::cmp::Reverse;

use jiff::Timestamp;

use super::{Arc, BACKUP, Engine, Operation, Plan, Repo, Target, Value, history, local_time, now_seconds};
use crate::clock::SLACK;

/// The history's key, before the ID of a repository, of one that had such a snapshot when it was last asked.
pub const AHEAD: &str = "ahead:";

// ---------------------------
//   made_at
// ---------------------------
/// When a snapshot was made, as restic lists it. Not its text: that is in the time zone of the machine that
/// made it, and two of the hour that comes twice when the daylight saving time ends, or of machines in two
/// zones, have texts in another order.
pub fn made_at(snapshot: &Value) -> Option<Timestamp> {
    snapshot["time"].as_str()?.parse().ok()
}

// ---------------------------
//   is_ahead
// ---------------------------
/// Whether a snapshot is dated later than now.
pub fn is_ahead(snapshot: &Value) -> bool {
    made_at(snapshot).is_some_and(|at| at.as_second() > now_seconds() + SLACK)
}

// ---------------------------
//   newest_first
// ---------------------------
/// The key that puts snapshots in their order, the newest first; and after them those dated later than now,
/// of which nobody knows when they were made.
pub fn newest_first(snapshot: &Value) -> Reverse<(bool, Option<Timestamp>)> {
    Reverse((!is_ahead(snapshot), made_at(snapshot)))
}

// ---------------------------
//   older
// ---------------------------
/// The IDs of the snapshots that are not among the newest (newest_first), as many as keep says.
pub(super) fn older(mut snapshots: Vec<Value>, keep: usize) -> Vec<String> {
    snapshots.sort_by_cached_key(newest_first);
    let old = snapshots.iter().skip(keep);
    old.filter_map(|snapshot| snapshot["id"].as_str().map(str::to_string))
        .collect()
}

impl Engine {
    /// The newest snapshot of a plan in a repository when it is dated later than now, in words.
    ///
    /// The repository is asked only when there is a reason to: the history has a backup of the plan that began
    /// later than now, or none at all (a new machine), or there was such a snapshot the last time.
    pub(super) async fn ahead(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> Option<String> {
        let now = now_seconds();
        let (history, id) = (Arc::clone(&self.history), plan.id.clone());
        // A copy may have the one that was in the repository of its plan.
        let marks = [&repo.id, &plan.id].map(|repo| format!("{AHEAD}{repo}"));
        let mark = marks[0].clone();
        let suspect = move || -> rusqlite::Result<bool> {
            for mark in &marks {
                if history.get_meta(mark)?.is_some() {
                    return Ok(true);
                }
            }
            let known = history.last(BACKUP, Some(&id), None, history::DONE)?.is_some();
            Ok(!known || history.began_after(BACKUP, &id, now + SLACK)?)
        };
        if let Ok(Ok(false)) = tokio::task::spawn_blocking(suspect).await {
            return None;
        }
        let tag = format!("--tag={}", plan.tag());
        let asked = ["snapshots", "--latest=1", "--no-lock", &tag];
        let listed = self.restic.json(target, &asked, &op.cancel).await.ok()?;
        let newest = listed.as_array()?.iter().max_by_key(|snapshot| made_at(snapshot));
        let later = newest.filter(|one| is_ahead(one)).and_then(made_at).map(Timestamp::as_second);
        let history = Arc::clone(&self.history);
        let keep = move || match later {
            Some(at) => history.set_meta(&mark, &at.to_string()),
            None => history.delete_meta(&mark),
        };
        let _ = tokio::task::spawn_blocking(keep).await;
        later.map(|at| {
            format!(
                "the newest snapshot in {} is dated {}, and now it is {}",
                repo.name,
                local_time(at),
                local_time(now)
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The newest first, and those later than now after all the others.
    #[test]
    fn those_of_the_future_come_last() {
        let at = |seconds: i64| json!({"time": Timestamp::from_second(now_seconds() + seconds).unwrap().to_string()});
        // A few minutes later is of a clock that is not quite the same.
        let mut all = [at(-86400), at(300), json!({}), at(86400 * 3650), at(-5), at(1200), at(-3600)];
        let sorted = [at(300), at(-5), at(-3600), at(-86400), json!({}), at(86400 * 3650), at(1200)];
        all.sort_by_cached_key(newest_first);
        assert_eq!(all, sorted);
        assert_eq!(
            sorted.map(|one| is_ahead(&one)),
            [false, false, false, false, false, true, true]
        );
    }
}
