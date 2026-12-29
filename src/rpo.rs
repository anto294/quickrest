//! Recovery point objectives, and the compliance report.
//!
//! A plan's objective (rpo_hours) is the most changes it may lose: at any moment, its newest
//! good backup must have started at most that long ago. A backup's recovery point is when it
//! started (its snapshot holds the files as they were then), and a warning counts, as its
//! snapshot is there, unless it lacks something that the older ones have (history::LACKS).
//! Measured over a period, from the history:
//!
//! - the share of the time the plan was within its objective, from its first recovery point
//!   (before it, a new plan has nothing to lose yet);
//! - its breaches: each time the age of its newest point went past the objective;
//! - its worst gap between two points (or from the last one to the end of the period).
//!
//! The report adds, for each plan, its backups, restore tests and checks of the period, its
//! copies and how they are protected, and its retention: what an audit of backups asks for.
//! The watch notifies once when a plan breaks its objective, and once when it is back.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::{Config, Plan, Storage};
use crate::engine::{BACKUP, CHECK, VERIFY};
use crate::history::{History, SUCCESS, WARNING};

/// The longest period of a report, in days: as long as the history is kept.
pub const MAX_DAYS: i64 = 365;
/// The meta key prefix of a plan's last state for the watch: rpo:<plan> = "1" when breached.
pub const WATCH_KEY: &str = "rpo:";

// ---------------------------
//   Measure
// ---------------------------
/// How a plan kept its objective over a period.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    /// The share of the period within the objective, in percent; None without an objective
    /// or before its first recovery point.
    pub percent: Option<f64>,
    /// How many times the age of its newest point went past the objective in the period.
    pub breaches: u64,
    /// The longest time between two of its points in the period (or from the last one to its
    /// end), in seconds; 0 without points.
    pub worst_gap: f64,
    /// When its newest point is, None without points.
    pub last: Option<f64>,
    /// Whether it keeps its objective at the end of the period; None without an objective or
    /// a point.
    pub met: Option<bool>,
}

// ---------------------------
//   measure
// ---------------------------
/// How points (recovery points in seconds, oldest first; the first may be before from) kept
/// an objective of objective seconds (0 for none) from from to to.
pub fn measure(points: &[f64], objective: f64, from: f64, to: f64) -> Measure {
    let points: Vec<f64> = points.iter().copied().filter(|p| *p <= to).collect();
    let Some(&first) = points.first() else {
        return Measure {
            percent: None,
            breaches: 0,
            worst_gap: 0.0,
            last: None,
            met: None,
        };
    };
    let last = points[points.len() - 1];
    let start = from.max(first);
    let (mut outside, mut breaches, mut worst) = (0.0_f64, 0_u64, 0.0_f64);
    for (index, point) in points.iter().enumerate() {
        let next = points.get(index + 1).copied().unwrap_or(to);
        // Only the gaps that reach into the period count.
        if next <= start {
            continue;
        }
        worst = worst.max(next - point);
        if objective > 0.0 {
            let late_from = (point + objective).max(start);
            if next > late_from {
                outside += next - late_from;
                breaches += 1;
            }
        }
    }
    let span = to - start;
    let has_objective = objective > 0.0;
    Measure {
        percent: has_objective.then(|| {
            if span > 0.0 {
                (100.0 * (1.0 - outside / span)).clamp(0.0, 100.0)
            } else {
                100.0
            }
        }),
        breaches,
        worst_gap: worst,
        last: Some(last),
        met: has_objective.then_some(to - last <= objective),
    }
}

// ---------------------------
//   objective_of
// ---------------------------
/// A plan's objective in seconds, 0 for none.
fn objective_of(plan: &Plan) -> f64 {
    // At most MAX_RPO_HOURS: exact as an f64.
    #[allow(clippy::cast_precision_loss)]
    let hours = plan.rpo_hours as f64;
    hours * 3600.0
}

// ---------------------------
//   report
// ---------------------------
/// The compliance report of the last days up to now (blocking: it reads the history). offsite
/// tells whether a storage is off this machine.
pub fn report(
    config: &Config,
    history: &History,
    offsite: &dyn Fn(&Storage) -> bool,
    now: f64,
    days: i64,
) -> rusqlite::Result<Value> {
    let days = days.clamp(1, MAX_DAYS);
    #[allow(clippy::cast_precision_loss)]
    let from = now - (days * 86400) as f64;
    let mut plans = Vec::new();
    let (mut with_objective, mut meeting, mut percents) = (0_u64, 0_u64, Vec::new());
    for plan in &config.plans {
        let objective = objective_of(plan);
        let points = history.recovery_points(BACKUP, &plan.id, from)?;
        let measured = measure(&points, objective, from, now);
        let repos: Vec<String> = config
            .repos
            .iter()
            .filter(|r| r.plan == plan.id)
            .map(|r| r.id.clone())
            .collect();
        let (backups_ok, backups_failed) = history.outcomes_since(BACKUP, std::slice::from_ref(&plan.id), from)?;
        let (verify_ok, verify_failed) = history.outcomes_since(VERIFY, &repos, from)?;
        let (check_ok, check_failed) = history.outcomes_since(CHECK, &repos, from)?;
        let mut last_verify = None;
        let mut last_check = None;
        for repo in &repos {
            let ended = |kind: &str| -> rusqlite::Result<Option<f64>> {
                Ok(history
                    .last(kind, None, Some(repo), &[SUCCESS, WARNING])?
                    .and_then(|r| r.row.ended))
            };
            last_verify = later(last_verify, ended(VERIFY)?);
            last_check = later(last_check, ended(CHECK)?);
        }
        let told = crate::copies::told(history, plan, now)?;
        let copies: Vec<Value> = config
            .repos
            .iter()
            .filter(|r| r.plan == plan.id)
            .map(|repo| {
                let storage = config.storage(&repo.storage);
                let known = told.iter().find(|copy| copy["repo"] == repo.id.as_str());
                json!({
                    "repo": repo.id,
                    "main": repo.id == plan.id,
                    // Of a copy alone: the newest snapshot that it has, and whether it is behind.
                    "has": known.map(|copy| &copy["has"]),
                    "behind": known.map(|copy| &copy["behind"]),
                    "storage": storage.map_or(repo.storage.as_str(), |s| s.name.as_str()),
                    "kind": storage.map_or("", |s| s.kind.as_str()),
                    "rclone_type": storage.map_or("", |s| s.rclone_type.as_str()),
                    "offsite": storage.is_some_and(offsite),
                    "append_only": storage.is_some_and(|s| s.append_only),
                    "own_key": repo.own_key,
                })
            })
            .collect();
        if objective > 0.0 && plan.enabled {
            with_objective += 1;
            meeting += u64::from(measured.met == Some(true));
            if let Some(percent) = measured.percent {
                percents.push(percent);
            }
        }
        plans.push(json!({
            "id": plan.id,
            "name": plan.name,
            "enabled": plan.enabled,
            "schedule": plan.schedule,
            "rpo_hours": plan.rpo_hours,
            "last_point": measured.last,
            "age": measured.last.map(|last| now - last),
            "met": measured.met,
            "percent": measured.percent,
            "breaches": measured.breaches,
            "worst_gap": measured.worst_gap,
            "backups": {"good": backups_ok, "failed": backups_failed},
            "restore_tests": {"good": verify_ok, "failed": verify_failed, "last_good": last_verify},
            "checks": {"good": check_ok, "failed": check_failed, "last_good": last_check},
            "copies": copies,
            "retention": plan.retention,
            "forget": plan.forget,
        }));
    }
    #[allow(clippy::cast_precision_loss)]
    let average = (!percents.is_empty()).then(|| percents.iter().sum::<f64>() / percents.len() as f64);
    Ok(json!({
        "generated": now,
        "from": from,
        "to": now,
        "days": days,
        "instance": config.settings.instance_name,
        "version": env!("CARGO_PKG_VERSION"),
        "plans": plans,
        "totals": {
            "plans": config.plans.len(),
            "with_objective": with_objective,
            "meeting": meeting,
            "average_percent": average,
        },
    }))
}

/// The later of two times, either of them maybe missing.
fn later(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

// ---------------------------
//   Change
// ---------------------------
/// A plan whose objective changed state since the last watch.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The plan's ID.
    pub plan: String,
    /// True when it broke its objective, false when it is back within it.
    pub breached: bool,
    /// The age of its newest point, in seconds.
    pub age: f64,
}

// ---------------------------
//   watch
// ---------------------------
/// The plans whose objective changed state since the last watch (blocking: it reads and
/// writes the history's meta). A plan never backed up, paused or without an objective is not
/// watched, and its state is forgotten.
pub fn watch(config: &Config, history: &Arc<History>, now: f64) -> rusqlite::Result<Vec<Change>> {
    let mut changes = Vec::new();
    for plan in &config.plans {
        let key = format!("{WATCH_KEY}{}", plan.id);
        let objective = objective_of(plan);
        let last = if objective > 0.0 && plan.enabled {
            history.recovery_points(BACKUP, &plan.id, now)?.last().copied()
        } else {
            None
        };
        let Some(last) = last else {
            history.delete_meta(&key)?;
            continue;
        };
        let age = now - last;
        let breached = age > objective;
        let was = history.get_meta(&key)?;
        let state = if breached { "1" } else { "0" };
        if was.as_deref() != Some(state) {
            history.set_meta(&key, state)?;
            // A breach is news; being within it is, only after a breach (not at a first look).
            if breached || was.as_deref() == Some("1") {
                changes.push(Change {
                    plan: plan.id.clone(),
                    breached,
                    age,
                });
            }
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f64 = 3600.0;

    /// An ended operation in history.
    fn add(history: &History, kind: &str, plan: &str, repo: &str, status: &str, started: f64) {
        history
            .add(&crate::history::OpRow {
                kind: kind.into(),
                plan: Some(plan.into()),
                repo: Some(repo.into()),
                trigger: "schedule".into(),
                status: status.into(),
                queued: started - 1.0,
                started: Some(started),
                ended: Some(started + 60.0),
                attempt: 1,
                ..crate::history::OpRow::default()
            })
            .unwrap();
    }

    /// The report of a plan with an objective, and the watch that notifies its breaches once.
    #[tokio::test]
    async fn reports_and_watches() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::tests::store_in(dir.path());
        let disk = crate::store::tests::local_storage(&store, dir.path(), "disk").await;
        let plan = crate::store::tests::plan_on(&store, dir.path(), &disk, "main", json!({"rpo_hours": 24})).await;
        let other = crate::store::tests::plan_on(
            &store,
            dir.path(),
            &disk,
            "other",
            json!({"name": "Other", "paths": [dir.path().join("data/other").to_string_lossy()]}),
        )
        .await;
        let history = Arc::new(History::open(&dir.path().join("history.db")).unwrap());
        let now = 1_000.0 * 86400.0;
        // Daily backups for 10 days, then none for the last 2.
        for day in 1..=10 {
            add(
                &history,
                BACKUP,
                &plan.id,
                &plan.id,
                SUCCESS,
                now - f64::from(12 - day) * 86400.0,
            );
        }
        add(&history, BACKUP, &plan.id, &plan.id, crate::history::FAILED, now - 3600.0);
        add(&history, VERIFY, &plan.id, &plan.id, SUCCESS, now - 5.0 * 86400.0);
        add(
            &history,
            CHECK,
            &plan.id,
            &plan.id,
            crate::history::FAILED,
            now - 4.0 * 86400.0,
        );
        let config = store.config();
        let report = report(&config, &history, &|_| false, now, 30).unwrap();
        let mine = report["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == plan.id.as_str())
            .unwrap()
            .clone();
        assert_eq!(mine["rpo_hours"], 24);
        assert_eq!(mine["met"], false);
        assert_eq!(mine["breaches"], 1);
        assert_eq!(mine["backups"], json!({"good": 10, "failed": 1}));
        assert_eq!(mine["restore_tests"]["good"], 1);
        assert_eq!(mine["checks"], json!({"good": 0, "failed": 1, "last_good": null}));
        assert_eq!(mine["copies"][0]["offsite"], false);
        assert!(mine["percent"].as_f64().unwrap() < 100.0);
        let theirs = report["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == other.id.as_str())
            .unwrap()
            .clone();
        assert_eq!((theirs["met"].clone(), theirs["percent"].clone()), (Value::Null, Value::Null));
        assert_eq!(report["totals"]["with_objective"], 1);
        assert_eq!(report["totals"]["meeting"], 0);
        assert_eq!(report["days"], 30);
        // The watch tells the breach once, then that it is back once.
        let changes = watch(&config, &history, now).unwrap();
        assert_eq!(changes.len(), 1);
        assert!(changes[0].breached && changes[0].plan == plan.id);
        assert!(watch(&config, &history, now).unwrap().is_empty());
        add(&history, BACKUP, &plan.id, &plan.id, WARNING, now + 60.0);
        let changes = watch(&config, &history, now + 120.0).unwrap();
        assert_eq!(changes.len(), 1);
        assert!(!changes[0].breached);
        assert!(watch(&config, &history, now + 180.0).unwrap().is_empty());
        // A first look that finds it within: nothing to say.
        history.delete_meta(&format!("{WATCH_KEY}{}", plan.id)).unwrap();
        assert!(watch(&config, &history, now + 180.0).unwrap().is_empty());
    }

    /// The share within the objective, the breaches and the worst gap over a period.
    #[test]
    fn measures_a_period() {
        // Backups every 24 h, objective 26 h: always within it.
        let daily: Vec<f64> = (0..10).map(|d| f64::from(d) * 24.0 * H).collect();
        let m = measure(&daily, 26.0 * H, 0.0, 9.5 * 24.0 * H);
        assert_eq!((m.percent, m.breaches, m.met), (Some(100.0), 0, Some(true)));
        assert!((m.worst_gap - 24.0 * H).abs() < 1.0);
        // A gap of 72 h with an objective of 24 h: 48 h outside, one breach.
        let points = [0.0, 24.0 * H, 96.0 * H];
        let m = measure(&points, 24.0 * H, 0.0, 120.0 * H);
        assert_eq!(m.breaches, 1);
        assert!((m.percent.unwrap() - 60.0).abs() < 0.01, "{m:?}");
        assert!((m.worst_gap - 72.0 * H).abs() < 1.0);
        assert_eq!(m.met, Some(true));
        // The time to the end counts: no backup for the last 30 h.
        let m = measure(&[0.0, 10.0 * H], 24.0 * H, 0.0, 40.0 * H);
        assert_eq!((m.breaches, m.met), (1, Some(false)));
        assert!((m.percent.unwrap() - 85.0).abs() < 0.01, "{m:?}");
        // Measured from the first point: a new plan is not late before it.
        let m = measure(&[100.0 * H], 24.0 * H, 0.0, 110.0 * H);
        assert_eq!((m.percent, m.breaches), (Some(100.0), 0));
        // A point before the period carries into it; its gap counts from the period's start.
        let m = measure(&[-48.0 * H, 12.0 * H], 24.0 * H, 0.0, 24.0 * H);
        assert_eq!(m.breaches, 1);
        assert!((m.percent.unwrap() - 50.0).abs() < 0.01, "{m:?}");
        // A gap that ended before the period does not count.
        let m = measure(&[-100.0 * H, -60.0 * H, -H], 24.0 * H, 0.0, 10.0 * H);
        assert_eq!((m.breaches, m.percent), (0, Some(100.0)));
        // Without an objective: only the gaps.
        let m = measure(&points, 0.0, 0.0, 120.0 * H);
        assert_eq!((m.percent, m.met, m.breaches), (None, None, 0));
        // Without points: nothing measured.
        assert_eq!(measure(&[], 24.0 * H, 0.0, 10.0 * H).last, None);
        // Points after the end are left out; an empty period is within.
        let m = measure(&[5.0 * H, 50.0 * H], 24.0 * H, 5.0 * H, 5.0 * H);
        assert_eq!((m.percent, m.last), (Some(100.0), Some(5.0 * H)));
    }
}
