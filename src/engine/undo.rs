//! The snapshots that a restore over the files can be undone from.
//!
//! A restore where the files were begins with a backup, unless somebody wants none: what was there can be had back when
//! the restore was not what one wanted. The retention counted that snapshot as any other. Of two made in one day it keeps
//! the later, so the next backup of that day took it away, and what was there before the restore was in no backup.
//!
//! So a plan remembers when it made each of them, to the nanosecond: copied or pinned, a snapshot has another ID, and this
//! is still the same (elsewhere.rs). Its retention leaves them for a week, whatever the counts say, in its repository and
//! in the copies. After that they are as any other.

use super::ahead::made_at;
use super::elsewhere::exactly;
use super::{Arc, Engine, Operation, Plan, SOURCE_QUICKREST, Value, json, lock, now_seconds};
use crate::clock::younger;
use crate::history::History;

/// The history's key, before the ID of a plan, of when it made them, in nanoseconds.
const UNDO: &str = "undo:";
/// For how long the retention leaves them, in seconds.
const LEFT_FOR: f64 = 7.0 * 86_400.0;
/// As many at most, the last ones: for who restores again and again.
const MOST: usize = 50;

// ---------------------------
//   left
// ---------------------------
/// When those of a plan were made that the retention leaves now, in nanoseconds. Blocking.
fn left(history: &History, plan: &str, now: i64) -> Vec<i64> {
    let kept = history.get_meta(&format!("{UNDO}{plan}")).ok().flatten();
    let times: Vec<i64> = kept.and_then(|kept| serde_json::from_str(&kept).ok()).unwrap_or_default();
    // A time in seconds fits an f64.
    #[allow(clippy::cast_precision_loss)]
    let is_left = |made: &i64| younger((made / 1_000_000_000) as f64, now as f64, LEFT_FOR);
    times.into_iter().filter(is_left).collect()
}

// ---------------------------
//   is_one
// ---------------------------
/// Whether a snapshot, as restic lists it, was made at one of these times.
pub fn is_one(snapshot: &Value, times: &[i64]) -> bool {
    let made = made_at(snapshot).and_then(exactly);
    made.is_some_and(|made| times.contains(&made))
}

impl Engine {
    /// Remember the snapshot that a backup has just made for a restore that waits for it.
    pub(super) async fn remember_undo(&self, op: &Operation, plan: &Plan) {
        if !op.is_for_restore() {
            return;
        }
        let Some(made) = lock(&op.state).made else { return };
        let (history, id) = (Arc::clone(&self.history), plan.id.clone());
        let keep = move || {
            let mut times = left(&history, &id, now_seconds());
            times.push(made);
            times.drain(..times.len().saturating_sub(MOST));
            history.set_meta(&format!("{UNDO}{id}"), &json!(times).to_string())
        };
        if !matches!(tokio::task::spawn_blocking(keep).await, Ok(Ok(()))) {
            let text = "The next retention may remove this snapshot: what it is for cannot be written down";
            self.log(op, text, SOURCE_QUICKREST);
        }
    }

    /// When the snapshots of a plan were made that its retention leaves now, for a restore to be undone.
    pub async fn undo_times(&self, plan: &str) -> Vec<i64> {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        tokio::task::spawn_blocking(move || left(&history, &plan, now_seconds()))
            .await
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// They are left for a week, by the time that the snapshot has; one dated later than now, by a clock that was wrong,
    /// is not left for years.
    #[test]
    fn for_a_week() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("history.db")).unwrap();
        let day = 86_400;
        let now = 100 * day;
        let at = |seconds: i64| seconds * 1_000_000_000 + 123_456_789;
        let times = [at(now - 8 * day), at(now - 7 * day + 60), at(now - 5), at(now + day)];
        assert!(left(&history, "one", now).is_empty());
        history.set_meta("undo:one", &json!(times).to_string()).unwrap();
        assert_eq!(left(&history, "one", now), times[1..3]);
        assert!(left(&history, "other", now).is_empty());
        let snapshot = |text: &str| json!({"time": text});
        let one = [made_at(&snapshot("2026-12-31T18:19:14.123456789+01:00"))
            .and_then(exactly)
            .unwrap()];
        // The same moment, whatever zone it is written in; and no other of that second.
        assert!(is_one(&snapshot("2026-12-31T17:19:14.123456789Z"), &one));
        assert!(!is_one(&snapshot("2026-12-31T17:19:14.123456788Z"), &one) && !is_one(&snapshot("?"), &one));
    }
}
