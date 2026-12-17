//! What the page's dashboard and calendar show, computed from the configuration and the history.
//!
//! - the backups of each day (success, warning, failed, cancelled) and the success rate;
//! - the use of each storage over time: for each day, the sum of the last size measured of
//!   each plan's repository on it (engine.rs measures a repository after each backup);
//! - for each plan, its last RECENT backups (status, when) for the page's run strip;
//! - the state of each plan: ok, late (a scheduled run is overdue), failing (its last backup
//!   failed), never (never backed up), manual (no schedule) or off (disabled);
//! - the calendar: every scheduled run in a range of time, for every schedule, and the runs
//!   made in one.
//!
//! Pure functions of their inputs, so the API only reads the history and the clock.

use std::collections::BTreeMap;

use crate::clock;
use serde_json::{Value, json};

use crate::config::Config;
use crate::cron;
use crate::engine::{BACKUP, CHECK, PRUNE, VERIFY};
use crate::history::{CANCELLED, DONE, FAILED, History, Record, SUCCESS, WARNING};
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
        let ended = history.last(BACKUP, Some(&plan.id), None, DONE)?;
        let good = history.last(BACKUP, Some(&plan.id), None, &[SUCCESS, WARNING])?;
        last.insert(plan.id.clone(), (ended, good));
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
/// The dashboard over the last days, from the backups queued in them (oldest first) and,
/// for each plan, its last ended backup and last good one.
pub fn summary(
    config: &Config,
    backups: &[Record],
    last: &BTreeMap<String, (Option<Record>, Option<Record>)>,
    now: f64,
    days: i64,
) -> Value {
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
            good += u64::from(status == SUCCESS || status == WARNING);
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let rate = (counted > 0).then(|| good as f64 / counted as f64);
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
                let (ended, good) = last.get(&plan.id).cloned().unwrap_or_default();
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
                    .then(|| good.as_ref().map(|g| now - g.row.started.unwrap_or(g.row.queued) <= objective))
                    .flatten();
                json!({
                    "id": plan.id,
                    "rpo_met": rpo_met,
                    "state": plan_state(&plan.schedule, plan.enabled, ended.as_ref(), good.as_ref(), now),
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
/// off (disabled), failing (its last backup failed), never (never backed up), manual (no
/// schedule), late (a scheduled run is overdue by LATE_GRACE) or ok.
fn plan_state(schedule: &str, enabled: bool, ended: Option<&Record>, good: Option<&Record>, now: f64) -> &'static str {
    if !enabled {
        return "off";
    }
    if ended.is_some_and(|r| r.row.status == FAILED) {
        return "failing";
    }
    if ended.is_none() {
        return "never";
    }
    if schedule.is_empty() {
        return "manual";
    }
    // A wall clock in seconds fits an i64.
    #[allow(clippy::cast_possible_truncation)]
    let due = cron::parse(schedule).ok().and_then(|c| c.previous(now as i64 - LATE_GRACE));
    // A backup that was still running when the run was due covers it: that run would have
    // found the plan busy. So the end counts, not when the backup was queued.
    #[allow(clippy::cast_precision_loss)]
    let late = due.is_some_and(|due| good.is_none_or(|g| g.row.ended.unwrap_or(g.row.queued) < due as f64));
    if late { "late" } else { "ok" }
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
        assert_eq!(plan_state(daily, false, Some(&ok), Some(&ok), now), "off");
        assert_eq!(plan_state(daily, true, Some(&failed), Some(&old), now), "failing");
        assert_eq!(plan_state(daily, true, None, None, now), "never");
        assert_eq!(plan_state("", true, Some(&old), Some(&old), now), "manual");
        assert_eq!(plan_state(daily, true, Some(&ok), Some(&ok), now), "ok");
        assert_eq!(plan_state(daily, true, Some(&old), Some(&old), now), "late");
        let cancelled = backup("p", CANCELLED, at(2030, 5, 10, 3, 0), None);
        assert_eq!(plan_state(daily, true, Some(&cancelled), None, now), "late");
        // Due at 03:00, still within the grace at 05:00: yesterday's run is enough.
        let yesterday = backup("p", SUCCESS, at(2030, 5, 9, 3, 0), None);
        assert_eq!(
            plan_state(daily, true, Some(&yesterday), Some(&yesterday), at(2030, 5, 10, 5, 0)),
            "ok"
        );
        assert_eq!(
            plan_state(daily, true, Some(&yesterday), Some(&yesterday), at(2030, 5, 10, 6, 1)),
            "late"
        );
        // Queued before the run due at 03:00 and still running then: it covers it.
        let mut long = backup("p", SUCCESS, at(2030, 5, 10, 0, 4), None);
        long.row.ended = Some(at(2030, 5, 10, 7, 15));
        assert_eq!(plan_state(daily, true, Some(&long), Some(&long), now), "ok");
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
        last.insert(first.id.clone(), (Some(backups[4].clone()), Some(backups[3].clone())));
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
