//! What the page's dashboard and calendar show, computed from the configuration and the history.
//!
//! - the backups of each day (success, warning, failed, cancelled) and the success rate;
//! - the use of each storage over time: for each day, the sum of the last size measured of
//!   each plan's repository on it (engine.rs measures a repository after each backup);
//! - for each plan, its last RECENT backups (status, when) for the page's run strip;
//! - the state of each plan: ok, late (a scheduled run is overdue, by the schedule it had when
//!   the run was due), failing (its last backup failed), warned (it ended with a warning), never
//!   (never backed up), damaged (the last check, or restore test, of one of its repositories found
//!   something wrong), unproven (it could not be made), behind (a copy has lacked something for long),
//!   manual (no schedule) or off (disabled);
//! - the calendar: every scheduled run in a range of time, for every schedule, and the runs
//!   made in one.
//!
//! Pure functions of their inputs, so the API only reads the history and the clock.

use std::collections::BTreeMap;

use crate::clock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Config, Plan};
use crate::cron;
use crate::engine::shown::{PUT, PUT_CONFIG};
use crate::engine::{BACKUP, CHECK, PRUNE, VERIFY};
use crate::history::{CANCELLED, DONE, FAILED, History, LOOKED, Record, SUCCESS, WARNING};
use crate::scheduler::schedules_of;

/// The most days the dashboard looks back.
pub const MAX_DAYS: i64 = 365;
/// The longest range of the calendar, in seconds.
pub const CALENDAR_SPAN: i64 = 62 * 86400;
/// The most runs the calendar lists.
pub const CALENDAR_LIMIT: usize = 5000;
/// The backups of a plan in its run strip.
pub const RECENT: usize = 12;
/// A scheduled run is overdue this long after it was due (a queue, a slow storage).
pub const LATE_GRACE: i64 = 3 * 3600;
/// The most backups read for a summary.
const ROWS: i64 = 50_000;
/// The meta key, before the ID of a plan, of when its schedule was changed.
const SINCE: &str = "since:";
/// The meta key, before the ID of a repository, of when it was put in another place.
const MOVED: &str = "moved:";
/// What is kept of a repository from one operation to the next, before its ID: its last restore test,
/// its size, the slice checked last, the configuration saved in it, the last snapshots that were put there.
/// In another place, or made again in the same one, there is another repository.
const KEPT_OF_REPO: &[&str] = &[
    "verified:",
    "stats:",
    "check_slice:",
    crate::engine::CONFIG_SEALED,
    PUT,
    PUT_CONFIG,
];
/// The codes of a check that found errors, or no snapshot, and of a restore test that could not read a file back as it
/// was. With any other the look itself was not made: its storage did not answer, or was locked.
const DAMAGED: &[&str] = &[
    "repo_damaged",
    "snapshot_damaged",
    "index_damaged",
    "key_damaged",
    "repo_config_damaged",
    "check_no_snapshot",
    "restore_mismatch",
    "restore_test_failed",
];

// ---------------------------
//   Since
// ---------------------------
/// When the schedule of a plan was changed, and what the plan had to do by then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Since {
    /// When it was changed, in seconds: no run of the schedule it has now was due before.
    at: i64,
    /// The last run that was overdue by then if it was not made; None for a plan that had none
    /// to make (a new one, or without a schedule).
    due: Option<i64>,
}

// ---------------------------
//   Last
// ---------------------------
/// What the history says of a plan, for its state.
#[derive(Debug, Clone, Default)]
pub struct Last {
    /// Its last ended backup.
    pub ended: Option<Record>,
    /// Its last one that made a snapshot.
    pub made: Option<Record>,
    /// Its last good one (History::last_good).
    pub good: Option<Record>,
    /// When its schedule was changed, if it was.
    pub changed: Option<Since>,
    /// The checks and the restore tests that leave its backups in doubt (doubts).
    pub doubts: Vec<Record>,
    /// Whether one of its copies is behind (copies.rs).
    pub behind: bool,
}

// ---------------------------
//   schedule_changed
// ---------------------------
/// Keep that the schedule of a plan was changed now (blocking); before is the plan as it was,
/// None for a new one. The runs of the time before are those of the schedule of then: without
/// this a plan moved from 02:00 to 10:00 in the afternoon would be late until the next day.
pub fn schedule_changed(history: &History, id: &str, before: Option<&Plan>, now: i64) -> rusqlite::Result<()> {
    let due = match before.filter(|plan| plan.enabled) {
        Some(plan) => last_due(&plan.schedule, changed(history, id, now)?, now - LATE_GRACE),
        None => None,
    };
    history.set_meta(&format!("{SINCE}{id}"), &json!(Since { at: now, due }).to_string())
}

/// When the schedule of a plan was changed (blocking): None when it never was, or by a clock
/// that was ahead and was set back since.
fn changed(history: &History, id: &str, now: i64) -> rusqlite::Result<Option<Since>> {
    let kept = history.get_meta(&format!("{SINCE}{id}"))?;
    Ok(kept
        .and_then(|text| serde_json::from_str::<Since>(&text).ok())
        .filter(|since| since.at <= now))
}

// ---------------------------
//   repositories_swapped
// ---------------------------
/// Keep that a copy took the place of the repository of its plan, which has the plan's ID (blocking): what
/// ran on each and what was seen of it goes with it, or a copy with errors would be the plan's repository
/// and nobody would be told.
pub fn repositories_swapped(history: &History, plan: &str, copy: &str) -> rusqlite::Result<()> {
    let ran = [PRUNE, CHECK, VERIFY].map(|kind| format!("ran:{kind}:"));
    let ran = ran.iter().map(String::as_str);
    let kept: Vec<&str> = KEPT_OF_REPO
        .iter()
        .copied()
        .chain([
            MOVED,
            crate::recovery::OPENS,
            crate::api::CREATE_ON_PLUG,
            crate::engine::ahead::AHEAD,
        ])
        .chain(ran)
        .collect();
    history.swap_repos(plan, copy, &kept)?;
    crate::copies::swapped(
        history,
        copy,
        crate::engine::elsewhere::made_here(history, plan).last().copied(),
    )
}

// ---------------------------
//   repository_moved
// ---------------------------
/// Keep that a repository is in another place from now, or that it was made now (blocking): what was seen
/// of the one before says nothing of it.
pub fn repository_moved(history: &History, id: &str, now: f64) -> rusqlite::Result<()> {
    for kept in KEPT_OF_REPO {
        history.delete_meta(&format!("{kept}{id}"))?;
    }
    crate::copies::begun_again(history, id)?;
    history.set_meta(&format!("{MOVED}{id}"), &now.to_string())
}

// ---------------------------
//   damaged
// ---------------------------
/// Whether a check or a restore test that failed found something wrong (DAMAGED).
fn damaged(look: &Record) -> bool {
    look.row.error_code.as_deref().is_some_and(|code| DAMAGED.contains(&code))
}

// ---------------------------
//   doubts
// ---------------------------
/// The checks and the restore tests that leave the backups of a plan in doubt (blocking): each the last
/// of its kind on one of its repositories, and it failed. Those that found something wrong before those
/// that could not be made, then the newest first. None when the last of each went well.
pub fn doubts(config: &Config, history: &History, plan: &str) -> rusqlite::Result<Vec<Record>> {
    let mut found = Vec::new();
    for repo in config.repos.iter().filter(|repo| repo.plan == plan) {
        let moved = history.get_meta(&format!("{MOVED}{}", repo.id))?;
        let moved = moved.and_then(|at| at.parse::<f64>().ok());
        // By a clock that was ahead nothing would be in doubt for years.
        let moved = moved.filter(|at| *at <= crate::history::now()).unwrap_or(0.0);
        for kind in [CHECK, VERIFY] {
            let last = history.last(kind, None, Some(&repo.id), LOOKED)?;
            found.extend(last.filter(|last| last.row.status == FAILED && last.row.queued >= moved));
        }
    }
    found.sort_by_key(|look| std::cmp::Reverse((damaged(look), look.id)));
    Ok(found)
}

/// doubts for the page and the command line: each operation, with whether it found something wrong.
pub fn doubts_told(config: &Config, history: &History, plan: &str) -> rusqlite::Result<Value> {
    let told = |look: Record| {
        let mut operation = json!(look);
        operation["damaged"] = json!(damaged(&look));
        operation
    };
    Ok(doubts(config, history, plan)?.into_iter().map(told).collect())
}

// ---------------------------
//   last_due
// ---------------------------
/// The last run a plan had to make at a time or before: by its schedule or, before that was
/// changed, by the one it had then.
fn last_due(schedule: &str, changed: Option<Since>, at: i64) -> Option<i64> {
    let due = cron::parse(schedule).ok().and_then(|c| c.previous(at));
    match changed {
        Some(since) if due.is_none_or(|due| due < since.at) => since.due,
        _ => due,
    }
}

// ---------------------------
//   collect
// ---------------------------
/// The summary of the last days, read from the history (blocking): see summary.
pub fn collect(config: &Config, history: &History, now: f64, days: i64) -> rusqlite::Result<Value> {
    #[allow(clippy::cast_precision_loss)]
    let since = now - (days * 86400) as f64;
    let backups = history.ended_since(BACKUP, since, ROWS)?;
    let mut last = BTreeMap::new();
    for plan in &config.plans {
        // A wall clock in seconds fits an i64.
        #[allow(clippy::cast_possible_truncation)]
        let found = Last {
            ended: history.last(BACKUP, Some(&plan.id), None, DONE)?,
            made: history.last(BACKUP, Some(&plan.id), None, &[SUCCESS, WARNING])?,
            good: history.last_good(BACKUP, &plan.id)?,
            changed: changed(history, &plan.id, now as i64)?,
            doubts: doubts(config, history, &plan.id)?,
            behind: crate::copies::told(history, plan, now)?
                .iter()
                .any(|copy| copy["behind"] == true),
        };
        last.insert(plan.id.clone(), found);
    }
    Ok(summary(config, &backups, &last, now, days))
}

// ---------------------------
//   day_of
// ---------------------------
/// The local date of a timestamp, as "YYYY-MM-DD".
fn day_of(stamp: f64) -> String {
    // A timestamp in seconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    clock::local_text(stamp.floor() as i64, "%Y-%m-%d").unwrap_or_default()
}

// ---------------------------
//   summary
// ---------------------------
/// The dashboard over the last days, from the backups queued in them (oldest first) and
/// what the history says of each plan.
pub fn summary(config: &Config, backups: &[Record], last: &BTreeMap<String, Last>, now: f64, days: i64) -> Value {
    let mut per_day: BTreeMap<String, BTreeMap<&str, u64>> = BTreeMap::new();
    // A timestamp in seconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    for day in clock::last_days(&clock::zone(), now.floor() as i64, days) {
        per_day.insert(day, BTreeMap::new());
    }
    let (mut good, mut counted) = (0u64, 0u64);
    for backup in backups {
        let status = backup.row.status.as_str();
        if let Some(counts) = per_day.get_mut(&day_of(backup.row.queued)) {
            *counts.entry(status_key(status)).or_default() += 1;
        }
        if status != CANCELLED {
            counted += 1;
            good += u64::from(backup.row.good());
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let rate = (counted > 0).then_some(good as f64 / counted as f64);
    json!({
        "days": per_day
            .iter()
            .map(|(day, counts)| json!({"day": day, "counts": counts}))
            .collect::<Vec<_>>(),
        "success_rate": rate,
        "backups": counted,
        "sizes": sizes(config, backups, &per_day.keys().cloned().collect::<Vec<_>>()),
        "plans": config
            .plans
            .iter()
            .map(|plan| {
                let last = last.get(&plan.id).cloned().unwrap_or_default();
                let mine: Vec<&Record> = backups.iter().filter(|b| b.row.plan.as_deref() == Some(plan.id.as_str())).collect();
                // The worst outcome of each day, for the plan's row of squares.
                let mut worst: BTreeMap<String, &str> = BTreeMap::new();
                for backup in &mine {
                    let key = status_key(&backup.row.status);
                    let slot = worst.entry(day_of(backup.row.queued)).or_insert(key);
                    if rank(key) > rank(slot) {
                        *slot = key;
                    }
                }
                let plan_days: Vec<Value> = per_day.keys().map(|day| worst.get(day).map_or(Value::Null, |k| json!(k))).collect();
                let recent: Vec<Value> = mine[mine.len().saturating_sub(RECENT)..]
                    .iter()
                    .map(|b| json!({"id": b.id, "status": b.row.status, "at": b.row.queued}))
                    .collect();
                // Within its recovery point objective: its newest good backup started at most
                // that long ago (null without an objective or a backup).
                #[allow(clippy::cast_precision_loss)]
                let objective = plan.rpo_hours as f64 * 3600.0;
                let rpo_met = (objective > 0.0)
                    .then(|| {
                        let good = last.good.as_ref().map(|good| good.row.started.unwrap_or(good.row.queued));
                        good.map(|at| !clock::ahead(at, now) && now - at <= objective)
                    })
                    .flatten();
                json!({
                    "id": plan.id,
                    "rpo_met": rpo_met,
                    "state": plan_state(&plan.schedule, plan.enabled, &last, now),
                    "recent": recent,
                    "days": plan_days,
                })
            })
            .collect::<Vec<_>>(),
    })
}

// ---------------------------
//   status_key
// ---------------------------
/// The key a status is counted under.
fn status_key(status: &str) -> &'static str {
    match status {
        SUCCESS => "success",
        WARNING => "warning",
        FAILED => "failed",
        _ => "cancelled",
    }
}

// ---------------------------
//   rank
// ---------------------------
/// How bad a counted status is: a day shows the worst of its backups.
fn rank(key: &str) -> u8 {
    match key {
        "failed" => 3,
        "warning" => 2,
        "success" => 1,
        _ => 0,
    }
}

// ---------------------------
//   sizes
// ---------------------------
/// For each storage, its use at the end of each day: the sum of the last size measured of
/// each plan's repository on it (none before its first measure).
fn sizes(config: &Config, backups: &[Record], days: &[String]) -> Value {
    // plan -> (day, size) in order.
    let mut measured: BTreeMap<&str, Vec<(String, u64)>> = BTreeMap::new();
    for backup in backups {
        let size = backup
            .row
            .summary
            .as_ref()
            .and_then(|s| s.get("repo_size"))
            .and_then(Value::as_u64);
        if let (Some(plan), Some(size)) = (backup.row.plan.as_deref(), size) {
            measured
                .entry(plan)
                .or_default()
                .push((day_of(backup.row.ended.unwrap_or(backup.row.queued)), size));
        }
    }
    let mut result = serde_json::Map::new();
    for storage in &config.storages {
        let plans: Vec<&str> = config
            .plans
            .iter()
            .filter(|p| p.storage == storage.id)
            .map(|p| p.id.as_str())
            .collect();
        let points: Vec<Value> = days
            .iter()
            .map(|day| {
                let known: Vec<u64> = plans
                    .iter()
                    .filter_map(|plan| {
                        measured
                            .get(plan)
                            .and_then(|m| m.iter().filter(|(d, _)| d <= day).max_by_key(|(d, _)| d.clone()))
                            .map(|(_, size)| *size)
                    })
                    .collect();
                if known.is_empty() {
                    Value::Null
                } else {
                    json!(known.iter().sum::<u64>())
                }
            })
            .collect();
        result.insert(storage.id.clone(), Value::Array(points));
    }
    Value::Object(result)
}

// ---------------------------
//   plan_state
// ---------------------------
/// off (disabled), never (never backed up), damaged (the last check or restore test found something
/// wrong), failing (its last backup failed), late (a scheduled run is overdue by LATE_GRACE), unproven
/// (the last check or restore test could not be made), behind (one of its copies is), warned (its last
/// backup ended with a warning), manual (no schedule) or ok: the worst first.
fn plan_state(schedule: &str, enabled: bool, last: &Last, now: f64) -> &'static str {
    if !enabled {
        return "off";
    }
    let Some(ended) = &last.ended else {
        return "never";
    };
    if last.doubts.iter().any(damaged) {
        return "damaged";
    }
    if ended.row.status == FAILED {
        return "failing";
    }
    let said = if !last.doubts.is_empty() {
        Some("unproven")
    } else if last.behind {
        Some("behind")
    } else {
        (ended.row.status == WARNING).then_some("warned")
    };
    if schedule.is_empty() {
        return said.unwrap_or("manual");
    }
    // A wall clock in seconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    let due = last_due(schedule, last.changed, now as i64 - LATE_GRACE);
    // A backup that was still running when the run was due covers it: that run would have
    // found the plan busy. So the end counts, not when the backup was queued. One that ended
    // later than now, by a clock that was wrong, covers none: the plan would not be late for years.
    #[allow(clippy::cast_precision_loss)]
    let late = due.is_some_and(|due| {
        let ended = last.made.as_ref().map(|made| made.row.ended.unwrap_or(made.row.queued));
        ended.is_none_or(|ended| ended < due as f64 || clock::ahead(ended, now))
    });
    if late {
        "late"
    } else if last.made.is_none() {
        // Only cancelled so far, and none was due yet.
        "never"
    } else {
        said.unwrap_or("ok")
    }
}

// ---------------------------
//   calendar
// ---------------------------
/// Every scheduled run from from to to (seconds, at most CALENDAR_SPAN apart), at most
/// CALENDAR_LIMIT: {at, kind, plan, repo}, in order of time.
pub fn calendar(config: &Config, from: i64, to: i64) -> Value {
    let to = to.min(from + CALENDAR_SPAN);
    let mut runs: Vec<(i64, Value)> = Vec::new();
    for schedule in schedules_of(config) {
        let Ok(cron) = cron::parse(&schedule.cron) else { continue };
        let plan = schedule
            .plan
            .clone()
            .or_else(|| config.repo(&schedule.repo).map(|r| r.plan.clone()));
        for at in cron.runs_between(from, to, CALENDAR_LIMIT + 1) {
            runs.push((
                at,
                json!({"at": at, "kind": schedule.kind, "plan": plan, "repo": schedule.repo}),
            ));
        }
    }
    runs.sort_by_key(|(at, _)| *at);
    let truncated = runs.len() > CALENDAR_LIMIT;
    runs.truncate(CALENDAR_LIMIT);
    json!({"from": from, "to": to, "runs": runs.into_iter().map(|(_, run)| run).collect::<Vec<_>>(), "truncated": truncated})
}

// ---------------------------
//   past
// ---------------------------
/// The operations of the kinds a schedule makes that ran from from to to (seconds, at most
/// CALENDAR_SPAN apart), newest first, at most CALENDAR_LIMIT: {id, at, kind, plan, repo, status}.
pub fn past(history: &History, from: i64, to: i64) -> rusqlite::Result<Value> {
    let to = to.min(from + CALENDAR_SPAN);
    let mut runs = history.ran_between(&[BACKUP, PRUNE, CHECK, VERIFY], from, to, CALENDAR_LIMIT + 1)?;
    let truncated = runs.len() > CALENDAR_LIMIT;
    if truncated {
        // The oldest that did not fail goes.
        let gone = runs.iter().rposition(|r| r.status != FAILED).unwrap_or(CALENDAR_LIMIT);
        runs.remove(gone);
    }
    Ok(json!({"from": from, "to": to, "runs": runs, "truncated": truncated}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::OpRow;
    use crate::store::tests::{local_storage, plan_on, store_in};

    /// A local time as a timestamp.
    fn at(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> f64 {
        let day = jiff::civil::Date::new(y, mo, d).unwrap();
        #[allow(clippy::cast_precision_loss)]
        let stamp = clock::local_stamp(&clock::zone(), day, h, mi).unwrap() as f64;
        stamp
    }

    /// An ended backup of a plan.
    fn backup(plan: &str, status: &str, queued: f64, size: Option<u64>) -> Record {
        Record {
            id: 1,
            row: OpRow {
                kind: "backup".into(),
                plan: Some(plan.into()),
                repo: Some(plan.into()),
                status: status.into(),
                queued,
                ended: Some(queued + 60.0),
                summary: size.map(|s| json!({"repo_size": s})),
                ..OpRow::default()
            },
            progress: None,
            log: None,
        }
    }

    #[test]
    fn states_of_plans() {
        let now = at(2030, 5, 10, 12, 0);
        let ok = backup("p", SUCCESS, at(2030, 5, 10, 3, 0), None);
        let old = backup("p", SUCCESS, at(2030, 5, 8, 3, 0), None);
        let failed = backup("p", FAILED, at(2030, 5, 10, 3, 0), None);
        let daily = "0 3 * * *";
        let state = |schedule: &str, enabled: bool, ended: Option<&Record>, good: Option<&Record>, now: f64| {
            let last = Last {
                ended: ended.cloned(),
                made: good.cloned(),
                good: good.cloned(),
                ..Last::default()
            };
            plan_state(schedule, enabled, &last, now)
        };
        assert_eq!(state(daily, false, Some(&ok), Some(&ok), now), "off");
        assert_eq!(state(daily, true, Some(&failed), Some(&old), now), "failing");
        assert_eq!(state(daily, true, None, None, now), "never");
        assert_eq!(state("", true, Some(&old), Some(&old), now), "manual");
        assert_eq!(state(daily, true, Some(&ok), Some(&ok), now), "ok");
        assert_eq!(state(daily, true, Some(&old), Some(&old), now), "late");
        // With a warning, on time or without a schedule; one that is overdue is late first.
        let warned = backup("p", WARNING, at(2030, 5, 10, 3, 0), None);
        assert_eq!(state(daily, true, Some(&warned), Some(&warned), now), "warned");
        assert_eq!(state("", true, Some(&warned), Some(&warned), now), "warned");
        assert_eq!(state(daily, false, Some(&warned), Some(&warned), now), "off");
        let before = backup("p", WARNING, at(2030, 5, 8, 3, 0), None);
        assert_eq!(state(daily, true, Some(&before), Some(&before), now), "late");
        // One dated ten years later, by a clock that was wrong, is not the one that was due.
        let ahead = backup("p", SUCCESS, at(2040, 5, 10, 3, 0), None);
        assert_eq!(state(daily, true, Some(&ahead), Some(&ahead), now), "late");
        // One made on time that is not to go back to (it lacks a disk) is on time.
        let last = Last {
            ended: Some(warned.clone()),
            made: Some(warned.clone()),
            good: Some(before),
            ..Last::default()
        };
        assert_eq!(plan_state(daily, true, &last, now), "warned");
        let cancelled = backup("p", CANCELLED, at(2030, 5, 10, 3, 0), None);
        assert_eq!(state(daily, true, Some(&cancelled), None, now), "late");
        // Due at 03:00, still within the grace at 05:00: yesterday's run is enough.
        let yesterday = backup("p", SUCCESS, at(2030, 5, 9, 3, 0), None);
        assert_eq!(
            state(daily, true, Some(&yesterday), Some(&yesterday), at(2030, 5, 10, 5, 0)),
            "ok"
        );
        assert_eq!(
            state(daily, true, Some(&yesterday), Some(&yesterday), at(2030, 5, 10, 6, 1)),
            "late"
        );
        // A check or a restore test that failed: the plan is not on time and nothing else. With errors
        // found it is the worst there is; one that could not be made comes after a plan that is late.
        let look = |code: &str| Record {
            row: OpRow {
                kind: CHECK.into(),
                status: FAILED.into(),
                error_code: Some(code.into()),
                ..OpRow::default()
            },
            ..backup("p", FAILED, now, None)
        };
        let doubted = |schedule: &str, ended: Option<&Record>, codes: &[&str]| {
            let last = Last {
                ended: ended.cloned(),
                made: ended.cloned(),
                doubts: codes.iter().map(|code| look(code)).collect(),
                ..Last::default()
            };
            plan_state(schedule, true, &last, now)
        };
        for ended in [&ok, &old, &failed, &warned] {
            for code in DAMAGED {
                assert_eq!(doubted(daily, Some(ended), &["repo_locked", code]), "damaged", "{code}");
                assert_eq!(doubted("", Some(ended), &[code]), "damaged", "{code}");
            }
        }
        for (ended, state) in [(&ok, "unproven"), (&warned, "unproven"), (&old, "late"), (&failed, "failing")] {
            assert_eq!(doubted(daily, Some(ended), &["restic_failed"]), state);
        }
        assert_eq!(doubted("", Some(&ok), &["repo_locked"]), "unproven");
        assert_eq!(doubted(daily, None, &["repo_damaged"]), "never");
        // With a copy that is behind the backups are there, in one place less: after what is late or in doubt.
        let behind = |schedule: &str, ended: &Record, doubts: Vec<Record>| {
            let last = Last {
                ended: Some(ended.clone()),
                made: Some(ended.clone()),
                doubts,
                behind: true,
                ..Last::default()
            };
            plan_state(schedule, true, &last, now)
        };
        for (ended, state) in [(&ok, "behind"), (&warned, "behind"), (&old, "late"), (&failed, "failing")] {
            assert_eq!(behind(daily, ended, vec![]), state);
        }
        assert_eq!(behind("", &ok, vec![]), "behind");
        assert_eq!(behind(daily, &ok, vec![look("restic_failed")]), "unproven");
        // Queued before the run due at 03:00 and still running then: it covers it.
        let mut long = backup("p", SUCCESS, at(2030, 5, 10, 0, 4), None);
        long.row.ended = Some(at(2030, 5, 10, 7, 15));
        assert_eq!(state(daily, true, Some(&long), Some(&long), now), "ok");
    }

    /// A copy that took the place of the repository of its plan takes with it all that is kept of it by its ID,
    /// and the other what is kept of that one; what is kept of the plan, whose ID is the same, stays.
    #[test]
    fn what_is_kept_of_a_repository_goes_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let of_repo = [
            "verified:",
            "stats:",
            "check_slice:",
            "config_sealed:",
            "put:",
            "put_config:",
            "moved:",
            "recovery_opens:",
            "create_on_plug:",
            "ahead:",
            "ran:prune:",
            "ran:check:",
            "ran:verify:",
        ];
        for prefix in of_repo {
            history.set_meta(&format!("{prefix}plan"), "main").unwrap();
            history.set_meta(&format!("{prefix}copy"), "copy").unwrap();
        }
        let of_plan = ["ran:plan:plan", "since:plan", "stood:plan", "backed_up:plan"];
        for key in of_plan {
            history.set_meta(key, "the plan's").unwrap();
        }
        history
            .set_meta("made:plan", r#"{"since": 1, "times": [5, 9000000000]}"#)
            .unwrap();
        history.set_meta("copy:copy", r#"{"has": 1, "lacks": 2}"#).unwrap();
        repositories_swapped(&history, "plan", "copy").unwrap();
        // The one of before, as a copy, has all that the plan made.
        let copy = history.get_meta("copy:copy").unwrap().unwrap();
        assert_eq!(copy, r#"{"has":9000000000,"lacks":null}"#);
        for prefix in of_repo {
            let kept = ["plan", "copy"].map(|id| history.get_meta(&format!("{prefix}{id}")).unwrap().unwrap());
            assert_eq!(kept, ["copy", "main"], "{prefix}");
        }
        for key in of_plan {
            assert_eq!(history.get_meta(key).unwrap().as_deref(), Some("the plan's"), "{key}");
        }
    }

    /// The last check and the last restore test of each repository of a plan, its copies' too: those that
    /// failed leave it in doubt, until the same goes well there, or the repository is another one.
    #[tokio::test]
    async fn what_was_not_proven_leaves_a_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let copy = json!({"replicas": [{"storage": disk, "path": "copy"}]});
        let plan = plan_on(&store, dir.path(), &disk, "one", copy).await;
        let other = plan_on(&store, dir.path(), &disk, "two", json!({})).await;
        let (config, history) = (store.config(), History::open(&dir.path().join("h.db")).unwrap());
        let (main, copy) = (plan.id.as_str(), plan.replicas[0].id.as_str());
        let add = |kind: &str, repo: &str, status: &str, code: &str, at: f64| {
            let row = OpRow {
                kind: kind.into(),
                repo: Some(repo.into()),
                status: status.into(),
                queued: at,
                ended: Some(at + 60.0),
                error_code: (!code.is_empty()).then(|| code.to_string()),
                ..OpRow::default()
            };
            let id = history.add(&row).unwrap();
            history.update(id, &row, None).unwrap();
            id
        };
        let told = |id: &str| -> Vec<(i64, bool)> {
            let told = doubts_told(&config, &history, id).unwrap();
            let of = |look: &Value| (look["id"].as_i64().unwrap(), look["damaged"] == true);
            told.as_array().unwrap().iter().map(of).collect()
        };
        assert_eq!(told(main), []);
        add(CHECK, main, SUCCESS, "", 1.0);
        let unread = add(VERIFY, main, FAILED, "restic_failed", 2.0);
        let found = add(CHECK, copy, FAILED, "repo_damaged", 3.0);
        let locked = add(CHECK, main, FAILED, "repo_locked", 4.0);
        assert_eq!(told(main), [(found, true), (locked, false), (unread, false)]);
        // Somebody, or a stop, that ended one says nothing; nor does a prune, nor another plan's.
        add(CHECK, main, CANCELLED, "cancelled", 5.0);
        add(CHECK, copy, crate::history::INTERRUPTED, "", 5.0);
        add(PRUNE, main, FAILED, "restic_failed", 6.0);
        assert_eq!((told(main).len(), told(&other.id).len()), (3, 0));
        // Each goes away when the same goes well, in the same repository.
        add(VERIFY, copy, SUCCESS, "", 7.0);
        add(CHECK, main, SUCCESS, "", 7.0);
        assert_eq!(told(main), [(found, true), (unread, false)]);
        // Or when the repository is in another place: nothing that was seen of the first one stays.
        for kept in KEPT_OF_REPO {
            history.set_meta(&format!("{kept}{copy}"), "{}").unwrap();
            history.set_meta(&format!("{kept}{main}"), "{}").unwrap();
        }
        let reach = format!("copy:{copy}");
        history.set_meta(&reach, r#"{"has":1000000000,"lacks":null}"#).unwrap();
        repository_moved(&history, copy, 8.0).unwrap();
        assert_eq!(told(main), [(unread, false)]);
        // As a copy it has nothing there yet.
        let there = history.get_meta(&reach).unwrap().unwrap();
        assert_eq!(there, r#"{"has":null,"lacks":null}"#);
        for kept in KEPT_OF_REPO {
            assert_eq!(history.get_meta(&format!("{kept}{copy}")).unwrap(), None, "{kept}");
            assert!(history.get_meta(&format!("{kept}{main}")).unwrap().is_some(), "{kept}");
        }
        let again = add(CHECK, copy, FAILED, "repo_damaged", 9.0);
        assert_eq!(told(main), [(again, true), (unread, false)]);
        // Nor does it hide what comes after it when it was done by a clock ten years ahead.
        repository_moved(&history, copy, crate::history::now() + 86400.0 * 3650.0).unwrap();
        assert_eq!(told(main), [(again, true), (unread, false)]);
        let state = collect(&config, &history, 10.0, 1).unwrap();
        assert_eq!(
            state["plans"][0]["state"], "never",
            "with no backup there is nothing to doubt of"
        );
    }

    /// A plan whose schedule was changed owes the runs of the schedule it had then, and not the
    /// ones the new one would have had.
    #[tokio::test]
    async fn a_changed_schedule_owes_what_the_one_before_did() {
        #[allow(clippy::cast_possible_truncation)]
        let time = |d: i8, h: i8, mi: i8| at(2030, 5, d, h, mi) as i64;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let old = plan_on(&store, dir.path(), &disk, "one", json!({"schedule": "0 3 * * *"})).await;
        let history = History::open(&dir.path().join("h.db")).unwrap();
        // The state with a schedule at a time, the last good backup that of 03:00 of a day.
        let state = |schedule: &str, good: Option<i8>, (d, h, mi): (i8, i8, i8)| {
            let good = good.map(|day| backup("p", SUCCESS, at(2030, 5, day, 3, 0), None));
            let last = Last {
                ended: good
                    .clone()
                    .or_else(|| Some(backup("p", CANCELLED, at(2030, 5, 10, 13, 0), None))),
                made: good.clone(),
                good,
                changed: changed(&history, &old.id, time(d, h, mi)).unwrap(),
                ..Last::default()
            };
            plan_state(schedule, true, &last, at(2030, 5, d, h, mi))
        };
        let (eight, ten) = ("0 8 * * *", "0 10 * * *");
        assert_eq!(state(eight, Some(10), (10, 14, 0)), "late", "not known to be changed");
        // Moved at 14:00 to 08:00, which had gone by: its first run is the day after.
        schedule_changed(&history, &old.id, Some(&old), time(10, 14, 0)).unwrap();
        assert_eq!(state(eight, Some(10), (10, 14, 0)), "ok");
        assert_eq!(state(eight, Some(10), (11, 10, 59)), "ok", "within the grace");
        assert_eq!(state(eight, Some(10), (11, 11, 0)), "late");
        assert_eq!(state(eight, Some(11), (11, 11, 0)), "late", "before the run of 08:00");
        // It was late already: it still is, until it is backed up.
        assert_eq!(state(eight, Some(8), (10, 14, 0)), "late");
        assert_eq!(state(eight, Some(8), (11, 7, 0)), "late");
        // Changed once more before a run of its own: the first schedule is the one that counts.
        let mut moved = old.clone();
        moved.schedule = eight.into();
        schedule_changed(&history, &old.id, Some(&moved), time(10, 14, 5)).unwrap();
        assert_eq!(state(ten, Some(10), (10, 14, 6)), "ok");
        assert_eq!(state(ten, Some(8), (10, 14, 6)), "late");
        assert_eq!(state(ten, Some(10), (11, 13, 0)), "late");
        // Changed two hours after a run that may still wait for its turn: it is not overdue yet.
        history.delete_meta_prefix(SINCE).unwrap();
        schedule_changed(&history, &old.id, Some(&old), time(10, 5, 0)).unwrap();
        assert_eq!(state(eight, Some(9), (10, 5, 1)), "ok");
        assert_eq!(state(eight, Some(8), (10, 5, 1)), "late");
        // Paused, without a schedule or new: it had none to make. Never backed up is never told as on time.
        let (mut paused, mut manual) = (old.clone(), old.clone());
        paused.enabled = false;
        manual.schedule = String::new();
        for before in [Some(&paused), Some(&manual), None] {
            history.delete_meta_prefix(SINCE).unwrap();
            schedule_changed(&history, &old.id, before, time(10, 14, 0)).unwrap();
            assert_eq!(state(eight, Some(8), (10, 14, 0)), "ok", "{before:?}");
            assert_eq!(state(eight, None, (10, 14, 0)), "never", "{before:?}");
            assert_eq!(state(eight, None, (11, 11, 0)), "late", "{before:?}");
            // The day before, on a clock set back since: a change yet to come is not believed.
            assert_eq!(state(eight, Some(8), (9, 14, 0)), "late", "{before:?}");
        }
    }

    #[tokio::test]
    async fn days_rate_sizes_and_calendar() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir.path(), "disk").await;
        let first = plan_on(&store, dir.path(), &disk, "one", json!({"schedule": "0 3 * * *"})).await;
        let second = plan_on(&store, dir.path(), &disk, "two", json!({"schedule": ""})).await;
        let config = store.config();
        let now = at(2030, 5, 10, 12, 0);
        let backups = vec![
            backup(&first.id, SUCCESS, at(2030, 5, 8, 3, 0), Some(100)),
            backup(&first.id, FAILED, at(2030, 5, 9, 3, 0), None),
            backup(&second.id, WARNING, at(2030, 5, 9, 9, 0), Some(50)),
            backup(&first.id, SUCCESS, at(2030, 5, 10, 3, 0), Some(120)),
            backup(&first.id, CANCELLED, at(2030, 5, 10, 4, 0), None),
        ];
        let mut last = BTreeMap::new();
        let known = Last {
            ended: Some(backups[4].clone()),
            made: Some(backups[3].clone()),
            good: Some(backups[3].clone()),
            ..Last::default()
        };
        last.insert(first.id.clone(), known);
        let found = summary(&config, &backups, &last, now, 3);
        let days = found["days"].as_array().unwrap();
        assert_eq!(days.len(), 3);
        assert_eq!(days[0], json!({"day": "2030-05-08", "counts": {"success": 1}}));
        assert_eq!(days[1]["counts"], json!({"failed": 1, "warning": 1}));
        assert_eq!(days[2]["counts"], json!({"success": 1, "cancelled": 1}));
        // 3 good of 4 counted (the cancel is not).
        assert_eq!(found["backups"], 4);
        assert!((found["success_rate"].as_f64().unwrap() - 0.75).abs() < 1e-9);
        assert_eq!(found["sizes"][&disk], json!([100, 150, 170]));
        assert_eq!(found["plans"][0]["state"], "ok");
        assert_eq!(found["plans"][0]["recent"].as_array().unwrap().len(), 4);
        assert_eq!(found["plans"][0]["recent"][3]["status"], CANCELLED);
        assert_eq!(found["plans"][1]["state"], "never");
        // One that lacks something is no good one, for the rate nor for the objective of its plan.
        let mut lacking = backups.clone();
        lacking[3].row.status = WARNING.into();
        lacking[3].row.summary = Some(json!({"lacks": true}));
        let mut config = Config::clone(&config);
        config.plans[0].rpo_hours = 24;
        let rate = |backups: &[Record], good: usize| {
            let known = Last {
                ended: Some(backups[3].clone()),
                made: Some(backups[3].clone()),
                good: Some(backups[good].clone()),
                ..Last::default()
            };
            let last = BTreeMap::from([(first.id.clone(), known)]);
            let found = summary(&config, backups, &last, now, 3);
            (found["success_rate"].as_f64().unwrap(), found["plans"][0]["rpo_met"].clone())
        };
        assert_eq!(rate(&backups, 3), (0.75, json!(true)));
        assert_eq!(rate(&lacking, 0), (0.5, json!(false)));
        // Nor is one dated a year later, by a clock that was wrong.
        let mut ahead = backups.clone();
        ahead[3].row.queued = now + 365.0 * 86400.0;
        assert_eq!(rate(&ahead, 3).1, json!(false));
        // A day shows the worst of its backups; one with none is null.
        assert_eq!(found["plans"][0]["days"], json!(["success", "failed", "success"]));
        assert_eq!(found["plans"][1]["days"], json!([null, "warning", null]));
        assert!(rank("failed") > rank("warning") && rank("warning") > rank("success") && rank("success") > rank("cancelled"));
        assert_eq!(summary(&config, &[], &BTreeMap::new(), now, 1)["success_rate"], Value::Null);
        // The calendar: the daily backup, and each plan's weekly restore test.
        #[allow(clippy::cast_possible_truncation)]
        let from = at(2030, 5, 6, 0, 0) as i64;
        let week = calendar(&config, from, from + 7 * 86400 - 1);
        let runs = week["runs"].as_array().unwrap();
        assert_eq!(runs.iter().filter(|r| r["kind"] == "backup").count(), 7);
        assert_eq!(runs.iter().filter(|r| r["kind"] == "verify").count(), 2);
        assert!(runs.windows(2).all(|w| w[0]["at"].as_i64() <= w[1]["at"].as_i64()));
        assert_eq!(runs[0]["plan"], json!(first.id));
        assert!(runs.iter().any(|r| r["kind"] == "verify" && r["plan"] == json!(second.id)));
        assert_eq!(calendar(&config, from, from + 400 * 86400)["to"], json!(from + CALENDAR_SPAN));
        let every_minute = plan_on(&store, dir.path(), &disk, "three", json!({"schedule": "* * * * *"})).await;
        let crowded = calendar(&store.config(), from, from + 10 * 86400);
        assert_eq!(crowded["truncated"], true);
        assert_eq!(crowded["runs"].as_array().unwrap().len(), CALENDAR_LIMIT);
        assert!(!every_minute.id.is_empty());
    }

    #[test]
    fn the_past_of_the_calendar_goes_beyond_the_last_operations() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(&dir.path().join("h.db")).unwrap();
        let add = |kind: &str, status: &str, queued: f64| {
            let row = OpRow {
                kind: kind.into(),
                status: status.into(),
                queued,
                ..OpRow::default()
            };
            history.add(&row).unwrap()
        };
        // A failed backup and a restore, then more backups than the calendar lists.
        let failed = add("backup", FAILED, 1000.0);
        add("restore", SUCCESS, 1001.0);
        for _ in 0..CALENDAR_LIMIT {
            add("backup", SUCCESS, 2000.0);
        }
        let found = past(&history, 1000, 2000).unwrap();
        let runs = found["runs"].as_array().unwrap();
        assert_eq!((runs.len(), found["truncated"].clone()), (CALENDAR_LIMIT, json!(true)));
        // The oldest is the failed one: it is there, the good one before it is not.
        assert_eq!(runs.last().unwrap()["id"], failed);
        assert_eq!(runs[runs.len() - 2]["id"], failed + 3);
        let early = past(&history, 1000, 1999).unwrap();
        assert_eq!(early["truncated"], false);
        assert_eq!(
            early["runs"],
            json!([{"id": failed, "at": 1000.0, "kind": "backup", "plan": null, "repo": null, "status": "failed"}])
        );
        assert_eq!(past(&history, 1000, 1000 + 400 * 86400).unwrap()["to"], 1000 + CALENDAR_SPAN);
    }
}
