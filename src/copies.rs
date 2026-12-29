//! How far behind each copy of a plan is.
//!
//! A copy that fails makes the backup end with a warning, every night. One that waits for its disk does not: a disk
//! that is brought once a month is away on purpose, and nothing is wrong meanwhile. But it may not be brought for a
//! year: the plan is as green as ever, and on the day that the machine is lost the copy has the files of a year before.
//!
//! So the history remembers of each copy when the newest snapshot that it has was made, and the first one that it lacks
//! (Copy). One that has lacked some for longer than its plan allows (copy_days) is behind: the dashboard and the command
//! line say it, and a notification goes out, once for all the copies on one storage, and once when they are back.
//!
//! What counts is since when it lacks something, not how old what it has is: the copy of a plan that nobody runs is as
//! old as the plan's own repository, and lacks nothing.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Config, Plan};
use crate::history::History;

/// The history's key of what is known of a copy, with the ID of its repository.
const COPY: &str = "copy:";
/// The key of a copy that was told to be behind, with the same ID. Its value is the first snapshot that it lacked then.
const TOLD: &str = "copy_told:";
/// A day, in seconds.
const DAY: f64 = 86400.0;

// ---------------------------
//   Copy
// ---------------------------
/// What is known of a copy. The times are those of the snapshots, in nanoseconds, as the plan remembers them
/// (engine/elsewhere.rs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Copy {
    /// When the newest snapshot that it has was made; None when it has none, as far as anybody knows.
    has: Option<i64>,
    /// When the first one that it lacks was made; None when it has them all.
    lacks: Option<i64>,
}

// ---------------------------
//   Copy impl
// ---------------------------
impl Copy {
    /// What is known of a copy of a plan. Nothing was remembered up to 0.3.14: the backups that are in the history say
    /// it then, once. Blocking.
    fn of(history: &History, plan: &str, repo: &str) -> rusqlite::Result<Self> {
        let key = format!("{COPY}{repo}");
        let read = || -> rusqlite::Result<Option<Self>> {
            let kept = history.get_meta(&key)?;
            Ok(kept.map(|kept| serde_json::from_str(&kept).unwrap_or_default()))
        };
        if let Some(known) = read()? {
            return Ok(known);
        }
        let (has, lacks) = history.last_copied(plan, repo)?;
        let found = Self {
            has: has.map(nanoseconds),
            lacks: lacks.map(nanoseconds),
        };
        // A backup may have written what it did in the meantime: that stays. On a disk that is full nothing is written,
        // and the dashboard has to say so: it is looked for again the next time.
        let _ = history.add_meta(&key, &json!(found).to_string());
        Ok(read()?.unwrap_or(found))
    }

    /// Write it down. Blocking.
    fn keep(self, history: &History, repo: &str) -> rusqlite::Result<()> {
        history.set_meta(&format!("{COPY}{repo}"), &json!(self).to_string())
    }

    /// For how many seconds it has lacked something, 0 when it has all. A snapshot dated before the newest that it has,
    /// by a clock that was wrong, is taken for one made right after that.
    fn lacked_for(self, now: f64) -> f64 {
        let since = self.lacks.map(|lacks| lacks.max(self.has.unwrap_or(lacks)));
        since.map_or(0.0, |since| (now - seconds(since)).max(0.0))
    }
}

// ---------------------------
//   nanoseconds, seconds
// ---------------------------
/// A time of the history, in seconds, as that of a snapshot.
fn nanoseconds(seconds: f64) -> i64 {
    // A wall clock in microseconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    let micros = (seconds * 1e6).round() as i64;
    micros.saturating_mul(1000)
}

/// The time of a snapshot in seconds, as the history has the others.
fn seconds(nanoseconds: i64) -> f64 {
    // To the microsecond, which an f64 has room for.
    #[allow(clippy::cast_precision_loss)]
    let micros = (nanoseconds / 1000) as f64;
    micros / 1e6
}

// ---------------------------
//   limit
// ---------------------------
/// For how many seconds a copy of a plan may lack something before it is behind; None when nobody wants to know, or the
/// plan is paused.
fn limit(plan: &Plan) -> Option<f64> {
    // At most MAX_COPY_DAYS: exact as an f64.
    #[allow(clippy::cast_precision_loss)]
    let days = plan.copy_days as f64;
    (plan.enabled && plan.copy_days > 0).then_some(days * DAY)
}

// ---------------------------
//   made
// ---------------------------
/// A plan has a new snapshot, made at a time, that none of its copies has yet. Blocking.
pub fn made(history: &History, plan: &str, copies: &[String], at: i64) -> rusqlite::Result<()> {
    for repo in copies {
        let known = Copy::of(history, plan, repo)?;
        // The first one stays, unless a clock that was ahead dated it.
        let lacks = known.lacks.map_or(at, |lacks| lacks.min(at));
        Copy {
            lacks: Some(lacks),
            ..known
        }
        .keep(history, repo)?;
    }
    Ok(())
}

// ---------------------------
//   copied
// ---------------------------
/// A copy has every snapshot of its plan up to the one made at a time; made are those that the plan remembers, in the
/// order they were made in: one that came while the copy was at work is not there yet. Blocking.
pub fn copied(history: &History, repo: &str, upto: i64, made: &[i64]) -> rusqlite::Result<()> {
    let after = match made.iter().position(|at| *at == upto) {
        Some(last) => made.get(last + 1),
        None => made.iter().find(|at| **at > upto),
    };
    Copy {
        has: Some(upto),
        lacks: after.copied(),
    }
    .keep(history, repo)
}

// ---------------------------
//   begun_again
// ---------------------------
/// A repository is in another place from now on, or was made again: as a copy it has nothing. Blocking.
pub fn begun_again(history: &History, repo: &str) -> rusqlite::Result<()> {
    // What was told was of the one of before: this one is not back.
    history.delete_meta(&format!("{TOLD}{repo}"))?;
    Copy::default().keep(history, repo)
}

// ---------------------------
//   swapped
// ---------------------------
/// The repository of a plan is from now on one of its copies, under the ID of that one: it has all that the plan made,
/// the last at a time. Blocking.
pub fn swapped(history: &History, repo: &str, last: Option<i64>) -> rusqlite::Result<()> {
    history.delete_meta(&format!("{TOLD}{repo}"))?;
    Copy { has: last, lacks: None }.keep(history, repo)
}

// ---------------------------
//   told
// ---------------------------
/// The copies of a plan for the page and the command line: when the newest snapshot of each was made (has), and the first
/// one that it lacks (lacks), both null for none; and whether it is behind. Blocking.
pub fn told(history: &History, plan: &Plan, now: f64) -> rusqlite::Result<Vec<Value>> {
    let each = plan.replicas.iter().map(|copy| {
        let known = Copy::of(history, &plan.id, &copy.id)?;
        let behind = limit(plan).is_some_and(|limit| known.lacked_for(now) > limit);
        Ok(json!({
            "repo": copy.id, "has": known.has.map(seconds), "lacks": known.lacks.map(seconds), "behind": behind,
        }))
    });
    each.collect()
}

// ---------------------------
//   lacks_one
// ---------------------------
/// Whether a copy lacks one snapshot of its plan and no more, the last one, made at a time. Not of one that has none yet:
/// what there is to copy to it is not known, as when a plan that has gone on for years gets a copy. Blocking.
pub fn lacks_one(history: &History, plan: &str, repo: &str, last: i64) -> bool {
    Copy::of(history, plan, repo).is_ok_and(|known| known.has.is_some() && known.lacks == Some(last))
}

// ---------------------------
//   whole
// ---------------------------
/// Whether a copy of a plan has all that the plan made; not when nobody can tell. Blocking.
pub fn whole(history: &History, plan: &str, repo: &str) -> bool {
    Copy::of(history, plan, repo).is_ok_and(|known| known.lacks.is_none())
}

// ---------------------------
//   Change
// ---------------------------
/// The copies on a storage that are behind since the last look, or back.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The storage, by its name.
    pub storage: String,
    /// The plans whose copies they are, by their names.
    pub plans: Vec<String>,
    /// True when they are behind, false when they are back.
    pub behind: bool,
    /// For how many days the one that is the furthest behind has lacked something.
    pub days: i64,
}

// ---------------------------
//   watch
// ---------------------------
/// The storages whose copies are behind since the last look, or back (blocking: it reads and writes the history's meta).
///
/// The plans with a copy on one disk are behind together, but for the hour of their backups: once one of them is, those
/// that will be within a day are told with it. They are back once each of those that were told has got something. One
/// that is not behind any more because its plan allows more was never brought up to date: nothing is told of it, and it
/// is news again when it lacks that much too.
pub fn watch(config: &Config, history: &History, now: f64) -> rusqlite::Result<Vec<Change>> {
    let mut changes = Vec::new();
    for storage in &config.storages {
        // Of each copy there: its key, its plan, what it lacks and for how long it has; for how long it may.
        let (mut told, mut others) = (Vec::new(), Vec::new());
        let soon = |lacked: f64, limit: f64| lacked > (limit - DAY).max(0.0);
        for plan in &config.plans {
            for copy in plan.replicas.iter().filter(|copy| copy.storage == storage.id) {
                let key = format!("{TOLD}{}", copy.id);
                let Some(limit) = limit(plan) else {
                    history.delete_meta(&key)?;
                    continue;
                };
                let known = Copy::of(history, &plan.id, &copy.id)?;
                let (lacks, lacked) = (known.lacks.unwrap_or_default().to_string(), known.lacked_for(now));
                let mut was = history.get_meta(&key)?;
                if was.as_ref() == Some(&lacks) && !soon(lacked, limit) {
                    history.delete_meta(&key)?;
                    was = None;
                }
                let one = (key, plan.name.clone(), lacks, lacked, limit);
                if was.is_some() { &mut told } else { &mut others }.push(one);
            }
        }
        if others.iter().any(|(.., lacked, limit)| lacked > limit) {
            others.retain(|(.., lacked, limit)| soon(*lacked, *limit));
            for (key, _, lacks, ..) in &others {
                history.set_meta(key, lacks)?;
            }
            let longest = others.iter().map(|(.., lacked, _)| *lacked).fold(0.0, f64::max);
            changes.push(Change {
                storage: storage.name.clone(),
                plans: others.into_iter().map(|(_, plan, ..)| plan).collect(),
                behind: true,
                // Days of a clock fit an i64.
                #[allow(clippy::cast_possible_truncation)]
                days: (longest / DAY).floor() as i64,
            });
        } else if !told.is_empty() && !told.iter().any(|(.., lacked, limit)| soon(*lacked, *limit)) {
            for (key, ..) in &told {
                history.delete_meta(key)?;
            }
            changes.push(Change {
                storage: storage.name.clone(),
                plans: told.into_iter().map(|(_, plan, ..)| plan).collect(),
                behind: false,
                days: 0,
            });
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{FAILED, OpRow, SUCCESS, WARNING};
    use crate::store::Store;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use std::path::Path;

    /// A second, in nanoseconds.
    const SECOND: i64 = 1_000_000_000;

    /// A history of its own.
    fn history(dir: &Path) -> History {
        History::open(&dir.join("h.db")).unwrap()
    }

    /// A plan with a copy on another storage, by its name, and the fields of extra.
    async fn plan_copied(store: &Store, dir: &Path, path: &str, far: &str, extra: Value) -> Plan {
        let near = store.config().storages[0].id.clone();
        let mut fields = json!({"name": path, "replicas": [{"storage": far, "path": format!("copies/{path}")}]});
        fields.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        plan_on(store, dir, &near, path, fields).await
    }

    /// What is told of the one copy of a plan: (has, lacks, behind).
    fn of(history: &History, plan: &Plan, now: f64) -> (Option<f64>, Option<f64>, bool) {
        let copy = &told(history, plan, now).unwrap()[0];
        assert_eq!(copy["repo"], json!(plan.replicas[0].id));
        (copy["has"].as_f64(), copy["lacks"].as_f64(), copy["behind"] == true)
    }

    /// From one backup to the next: what a copy has, the first thing that it lacks, and when it is behind for that.
    #[tokio::test]
    async fn what_a_copy_has_and_what_it_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        local_storage(&store, dir.path(), "near").await;
        let far = local_storage(&store, dir.path(), "far").await;
        let plan = plan_copied(&store, dir.path(), "docs", &far, json!({"copy_days": 10})).await;
        let (history, repo) = (history(dir.path()), plan.replicas[0].id.clone());
        let copies = std::slice::from_ref(&repo);
        let day = |n: i64| 1000 * 86400 * SECOND + n * 86400 * SECOND;
        let at = |n: i64| seconds(day(n));
        // A new one has nothing, and lacks nothing yet: the next backup copies all there is.
        assert_eq!(of(&history, &plan, at(500)), (None, None, false));
        made(&history, &plan.id, copies, day(1)).unwrap();
        assert_eq!(of(&history, &plan, at(2)), (None, Some(at(1)), false));
        assert!(
            !lacks_one(&history, &plan.id, &repo, day(1)),
            "what was there before the plan is not known"
        );
        // One that was made while the first was being copied is not there.
        made(&history, &plan.id, copies, day(2)).unwrap();
        copied(&history, &repo, day(1), &[day(1), day(2)]).unwrap();
        assert_eq!(of(&history, &plan, at(2)), (Some(at(1)), Some(at(2)), false));
        assert!(lacks_one(&history, &plan.id, &repo, day(2)));
        copied(&history, &repo, day(2), &[day(1), day(2)]).unwrap();
        assert_eq!(
            of(&history, &plan, at(900)),
            (Some(at(2)), None, false),
            "old, and it lacks nothing"
        );
        // Its disk is away: since the first one that it lacks, not the last.
        for n in 3..=14 {
            made(&history, &plan.id, copies, day(n)).unwrap();
        }
        assert!(!lacks_one(&history, &plan.id, &repo, day(14)), "it lacks twelve");
        assert_eq!(of(&history, &plan, at(13)), (Some(at(2)), Some(at(3)), false));
        assert_eq!(of(&history, &plan, at(13) + 1.0), (Some(at(2)), Some(at(3)), true));
        // Paused, or with nobody who wants to know, it is not behind.
        for (field, value) in [("enabled", json!(false)), ("copy_days", json!(0))] {
            let mut document = serde_json::to_value(&plan).unwrap();
            document[field] = value;
            let other = store.save_plan(Some(&plan.id), &document).await.unwrap();
            assert!(!of(&history, &other, at(300)).2, "{field}");
        }
        // The plan remembers so many alone: the first of them is the first that is lacking.
        copied(&history, &repo, day(3), &[day(8), day(9)]).unwrap();
        assert_eq!(of(&history, &plan, at(9)), (Some(at(3)), Some(at(8)), false));
        // In another place it has nothing; the repository of before, as a copy, has all.
        begun_again(&history, &repo).unwrap();
        assert_eq!(of(&history, &plan, at(500)), (None, None, false));
        swapped(&history, &repo, Some(day(14))).unwrap();
        assert_eq!(of(&history, &plan, at(500)), (Some(at(14)), None, false));
    }

    /// A clock that was wrong once does not make a copy behind for years, nor keeps it from being so.
    #[tokio::test]
    async fn by_a_clock_that_was_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        local_storage(&store, dir.path(), "near").await;
        let far = local_storage(&store, dir.path(), "far").await;
        let plan = plan_copied(&store, dir.path(), "docs", &far, json!({"copy_days": 10})).await;
        let (history, repo) = (history(dir.path()), plan.replicas[0].id.clone());
        let copies = std::slice::from_ref(&repo);
        let (now, days) = (20_000 * 86400 * SECOND, |n: i64| n * 86400 * SECOND);
        copied(&history, &repo, now, &[now]).unwrap();
        // Ten years ago by a board without a battery: it lacks something since the last one that it has.
        made(&history, &plan.id, copies, now - days(3650)).unwrap();
        assert!(!of(&history, &plan, seconds(now + days(9))).2);
        assert!(of(&history, &plan, seconds(now + days(11))).2);
        // Ten years ahead: the next one takes its place.
        copied(&history, &repo, now, &[now]).unwrap();
        made(&history, &plan.id, copies, now + days(3650)).unwrap();
        made(&history, &plan.id, copies, now + days(1)).unwrap();
        assert!(of(&history, &plan, seconds(now + days(12))).2);
        // One of those among the snapshots that are there already is not lacking.
        copied(&history, &repo, now + days(1), &[now, now + days(3650), now + days(1)]).unwrap();
        assert_eq!(of(&history, &plan, seconds(now)).1, None);
    }

    /// Of the copies made by an older version the history says it, once: what was remembered since stays.
    #[tokio::test]
    async fn what_the_history_says_of_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        local_storage(&store, dir.path(), "near").await;
        let far = local_storage(&store, dir.path(), "far").await;
        let plan = plan_copied(&store, dir.path(), "docs", &far, json!({})).await;
        let (history, repo) = (history(dir.path()), plan.replicas[0].id.clone());
        let add = |plan: &str, status: &str, at: f64, summary: Value| {
            let row = OpRow {
                kind: "backup".into(),
                plan: Some(plan.into()),
                status: status.into(),
                queued: at,
                started: Some(at),
                ended: Some(at + 60.0),
                summary: Some(summary),
                ..OpRow::default()
            };
            let id = history.add(&row).unwrap();
            history.update(id, &row, None).unwrap();
            id
        };
        let copy = |outcome: Value| {
            let mut one = outcome;
            one["repo"] = json!(repo);
            json!({"replicas": [{"repo": "another1", "ok": true}, one]})
        };
        add(&plan.id, SUCCESS, 100.0, copy(json!({"ok": true})));
        let last = add(&plan.id, FAILED, 200.0, copy(json!({"ok": true})));
        // One that left its copies to another says nothing of them.
        add(&plan.id, SUCCESS, 250.0, json!({"files_new": 1}));
        add(&plan.id, SUCCESS, 300.0, copy(json!({"ok": true, "waiting": "disk_absent"})));
        add(&plan.id, WARNING, 400.0, copy(json!({"ok": false, "code": "restic_failed"})));
        add("another2", SUCCESS, 500.0, copy(json!({"ok": true})));
        assert_eq!(history.last_copied(&plan.id, &repo).unwrap(), (Some(200.0), Some(300.0)));
        assert_eq!(history.last_copied(&plan.id, "nothing1").unwrap(), (None, None));
        assert_eq!(of(&history, &plan, 1000.0), (Some(200.0), Some(300.0), false));
        history.remove(&[last]).unwrap();
        assert_eq!(of(&history, &plan, 1000.0), (Some(200.0), Some(300.0), false), "read once");
        // What a backup writes meanwhile is not written over by what was read before it.
        let key = format!("{COPY}{repo}");
        history.add_meta(&key, "{}").unwrap();
        assert_eq!(of(&history, &plan, 1000.0).0, Some(200.0));
        // Never copied since the oldest one that says so; and it is said also when nothing can be written.
        history.delete_meta(&key).unwrap();
        history.remove(&[1]).unwrap();
        let full = rusqlite::Connection::open(dir.path().join("h.db")).unwrap();
        full.execute_batch("CREATE TRIGGER full BEFORE INSERT ON meta BEGIN SELECT RAISE(ABORT, 'full'); END")
            .unwrap();
        assert_eq!(of(&history, &plan, 1000.0), (None, Some(300.0), false));
        assert_eq!(history.get_meta(&key).unwrap(), None);
        full.execute_batch("DROP TRIGGER full").unwrap();
        assert_eq!(of(&history, &plan, 1000.0), (None, Some(300.0), false));
        // What cannot be read says nothing.
        history.set_meta(&key, "?").unwrap();
        assert_eq!(of(&history, &plan, 1000.0), (None, None, false));
    }

    /// The plans that copy to one disk are told together, once, and once when all of them are back.
    #[tokio::test]
    async fn told_once_for_each_storage() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        local_storage(&store, dir.path(), "near").await;
        let (usb, nas) = (
            local_storage(&store, dir.path(), "Usb").await,
            local_storage(&store, dir.path(), "Nas").await,
        );
        let ten = json!({"copy_days": 10});
        let mut plans = Vec::new();
        for (path, far) in [("docs", &usb), ("mail", &usb), ("late", &usb), ("music", &nas)] {
            plans.push(plan_copied(&store, dir.path(), path, far, ten.clone()).await);
        }
        let (history, day) = (history(dir.path()), 86400 * SECOND);
        let lacks = |plan: &Plan, since: i64| {
            begun_again(&history, &plan.replicas[0].id).unwrap();
            made(&history, &plan.id, std::slice::from_ref(&plan.replicas[0].id), since).unwrap();
        };
        let look = |at: i64| watch(&store.config(), &history, seconds(at)).unwrap();
        let start = 1000 * day;
        // Two at the same night, some hours apart; one days later; one on another storage, that has all.
        lacks(&plans[0], start);
        lacks(&plans[1], start + day / 8);
        lacks(&plans[2], start + 5 * day);
        assert_eq!(look(start + 10 * day), []);
        let told = |storage: &str, plans: &[&str], behind: bool, days: i64| Change {
            storage: storage.into(),
            plans: plans.iter().map(ToString::to_string).collect(),
            behind,
            days,
        };
        assert_eq!(look(start + 10 * day + SECOND), [told("Usb", &["docs", "mail"], true, 10)]);
        assert_eq!(look(start + 11 * day), [], "told once");
        assert_eq!(look(start + 16 * day), [told("Usb", &["late"], true, 11)]);
        // The disk is back: one by one, and the last one says it.
        let bring = |plan: &Plan| copied(&history, &plan.replicas[0].id, start + 16 * day, &[]).unwrap();
        bring(&plans[0]);
        bring(&plans[2]);
        assert_eq!(look(start + 17 * day), []);
        bring(&plans[1]);
        assert_eq!(look(start + 17 * day), [told("Usb", &["docs", "mail", "late"], false, 0)]);
        assert_eq!(look(start + 18 * day), []);
        // Paused, or allowed more, one that was told is forgotten, and is news when it goes on, or lacks that much too.
        // Nobody brought it up to date meanwhile, and nobody is told so.
        lacks(&plans[3], start);
        assert_eq!(look(start + 20 * day), [told("Nas", &["music"], true, 20)]);
        let mut document = serde_json::to_value(&plans[3]).unwrap();
        for (field, value, at, days) in [
            ("enabled", json!(false), 21, None),
            ("enabled", json!(true), 21, Some(21)),
            ("copy_days", json!(40), 22, None),
            ("copy_days", json!(40), 41, Some(41)),
        ] {
            document[field] = value;
            store.save_plan(Some(&plans[3].id), &document).await.unwrap();
            let changes: Vec<Change> = days.into_iter().map(|days| told("Nas", &["music"], true, days)).collect();
            assert_eq!(look(start + at * day), changes, "{field} {at}");
        }
        // Nor of one that is in another place since then, or is where the plan's own repository was.
        let repo = &plans[3].replicas[0].id;
        begun_again(&history, repo).unwrap();
        assert_eq!(look(start + 42 * day), []);
        lacks(&plans[3], start);
        assert_eq!(look(start + 43 * day), [told("Nas", &["music"], true, 43)]);
        swapped(&history, repo, Some(start + 42 * day)).unwrap();
        assert_eq!(look(start + 44 * day), []);
    }
}
