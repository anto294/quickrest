//! Start the scheduled operations: each plan's backup, each repository's prune and check, the
//! copies of quickrest's own state, the hourly housekeeping.
//!
//! Every minute (on the minute, local time, as cron), each schedule whose cron expression
//! matches that minute queues its operation. A minute the loop missed (a busy host) is
//! caught up, up to CATCH_UP minutes back. When a schedule queues, the time is kept in
//! history.db's meta ("ran:<key>"), so after a stop a plan with run_missed makes the run it
//! missed, once, however long ago it was due: the last one of its backup, and of the prune, the
//! check and the restore test of its repositories, which on a machine that is off at night would
//! never be made, without a word. Nor would the copy of QuickRest's own state, and the summary of
//! the week: these are made up whatever the plans say. A host that was suspended, or whose clock was set forward, is a
//! stop too: when more minutes went by than are caught up, the runs missed before them are made the
//! same way. A clock set back by more than CATCH_UP minutes is followed from the minute it shows;
//! set back by less, the loop waits for it to pass the minutes already ticked.
//!
//! The first time a schedule is seen nothing is made up: its time starts now, at the start or
//! at the first minute after it is set. A run that a stop refuses is not a run made: the next
//! start finds it missed. So is one refused while the state is replaced, or because the history
//! cannot be written (its disk is full), and the next minute looks for it: without a row in
//! the history no operation starts. That is notified, once until one starts again. The work on a
//! repository whose disk is not plugged in is missed too, and made when it is (made_up).
//!
//! A scheduled backup of a plan with start_delay waits a random time, up to that many minutes,
//! once queued (the engine waits, so the page shows it queued and when it starts). Prune,
//! check and restore tests of a plan never overlap its backup: the engine's lock of the
//! repository makes them wait for it, and the backups are queued first in a minute.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::consts::{HISTORY_DB, SOURCE_SCHEDULER};
use crate::cron;
use crate::engine::{BACKUP, CHECK, Engine, FORGET, Operation, PRUNE, SubmitError, VERIFY};
use crate::history::History;
use crate::procs::lock;
use crate::random::below as random_below;
use crate::selfbackup;

/// The minutes caught up after the loop fell behind.
pub const CATCH_UP: i64 = 10;
/// Seconds between two purges of the history.
pub const HOUSEKEEPING_PERIOD: i64 = 3600;
/// How often the plans' recovery point objectives are looked at, in seconds.
pub const OBJECTIVES_PERIOD: i64 = 300;
/// The copy of QuickRest's own state, by the name its time is kept under ("ran:state").
const STATE_COPY: &str = "state";
/// The summary of the week, by the name its time is kept under.
const SUMMARY: &str = "summary";

/// The wall clock, in seconds (tests replace it).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

// ---------------------------
//   Schedule
// ---------------------------
/// One active schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    /// The meta key: plan:<id>, prune:<id>, check:<id>.
    pub key: String,
    /// The cron expression.
    pub cron: String,
    /// backup, prune or check.
    pub kind: &'static str,
    /// The repository it runs on.
    pub repo: String,
    /// The plan, for a backup.
    pub plan: Option<String>,
    /// Whether a run missed while stopped is made at the start: as its plan says.
    pub run_missed: bool,
    /// The longest random delay of a scheduled run, in seconds.
    pub delay: i64,
}

// ---------------------------
//   schedules_of
// ---------------------------
/// Every active schedule of a configuration: the backups of the plans first, so that in a
/// minute they are queued before the prune, check and restore test of the same plan.
pub fn schedules_of(config: &Config) -> Vec<Schedule> {
    let mut result = Vec::new();
    for plan in config.plans.iter().filter(|p| p.enabled && !p.schedule.is_empty()) {
        result.push(Schedule {
            key: format!("plan:{}", plan.id),
            cron: plan.schedule.clone(),
            kind: BACKUP,
            repo: plan.id.clone(),
            plan: Some(plan.id.clone()),
            run_missed: plan.run_missed,
            delay: plan.start_delay * 60,
        });
    }
    for repo in &config.repos {
        let run_missed = config.plan(&repo.plan).is_some_and(|plan| plan.run_missed);
        for (kind, expression) in [
            (PRUNE, &repo.prune_schedule),
            (CHECK, &repo.check_schedule),
            (VERIFY, &repo.verify_schedule),
        ] {
            // A storage that refuses deletions is pruned by its own server, never from here.
            let kept = kind == PRUNE && config.storage(&repo.storage).is_some_and(|s| s.append_only);
            if !expression.is_empty() && !kept {
                result.push(Schedule {
                    key: format!("{kind}:{}", repo.id),
                    cron: expression.clone(),
                    kind,
                    repo: repo.id.clone(),
                    plan: None,
                    run_missed,
                    delay: 0,
                });
            }
        }
    }
    result
}

// ---------------------------
//   not_made
// ---------------------------
/// Whether what is done at the times of a cron expression was due at until or before, and not done since
/// (blocking): None when the time of the last one, kept under key, is not known yet. One that is later
/// than now was made: on a board without a battery the clock is behind until the network is there
/// (put_right is for one that stays so).
fn not_made(history: &History, key: &str, expression: &str, until: i64) -> Option<bool> {
    let kept = history.get_meta(&format!("ran:{key}")).ok().flatten()?;
    // Older versions kept a float; what cannot be read is never made up.
    let (Ok(last), Ok(cron)) = (kept.parse::<f64>(), cron::parse(expression)) else {
        return Some(false);
    };
    #[allow(clippy::cast_precision_loss)]
    let missed = cron.previous(until).is_some_and(|due| due as f64 > last);
    Some(missed)
}

// ---------------------------
//   missed_since
// ---------------------------
/// Whether a schedule that runs made up has one due at until or before that was not made (blocking):
/// None when its time is not known yet.
fn missed_since(history: &History, schedule: &Schedule, until: i64) -> Option<bool> {
    let missed = not_made(history, &schedule.key, &schedule.cron, until)?;
    Some(schedule.run_missed && missed)
}

// ---------------------------
//   made_up
// ---------------------------
/// Queue, for the disk of a storage just plugged in, the prune, the check and the restore test of its
/// repositories that were due while it was away: what was queued. Its backups are queued before.
pub async fn made_up(engine: &Arc<Engine>, storage: &str, now: i64) -> Vec<Arc<Operation>> {
    let config = engine.store.config();
    let mut queued = Vec::new();
    for schedule in schedules_of(&config) {
        let there = config.repo(&schedule.repo).is_some_and(|repo| repo.storage == storage);
        if !there || schedule.kind == BACKUP {
            continue;
        }
        let (history, of) = (Arc::clone(&engine.history), schedule.clone());
        let missed = tokio::task::spawn_blocking(move || missed_since(&history, &of, now)).await;
        if missed.ok().flatten() != Some(true) {
            continue;
        }
        if let Ok(op) = engine.submit(schedule.kind, &schedule.repo, None, "plug", Value::Null).await {
            let text = format!("{}: queued #{} (its disk is plugged in)", schedule.key, op.id);
            engine.logs.add(SOURCE_SCHEDULER, &text);
            let history = Arc::clone(&engine.history);
            let key = format!("ran:{}", schedule.key);
            let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &now.to_string())).await;
            queued.push(op);
        }
    }
    queued
}

// ---------------------------
//   Scheduler
// ---------------------------
/// The minute loop.
pub struct Scheduler {
    /// Where operations are queued.
    engine: Arc<Engine>,
    /// The wall clock.
    clock: Clock,
    /// When the history was last purged.
    last_purge: AtomicI64,
    /// Since when the clock has gone on by itself: the start, or the last time that it was set or that the
    /// machine was suspended.
    steady: AtomicI64,
    /// Whether a run was refused: the next minute looks for the runs missed.
    refused: AtomicBool,
    /// Whether the history could not be written at the last run, and it was told.
    unwritten: AtomicBool,
    /// The keys of the schedules whose time is kept, so that each is looked up once.
    seen: Mutex<HashSet<String>>,
    /// Whether a summary of the week was missed: it goes once nothing runs any more.
    late_summary: AtomicBool,
    /// Where the summary of the week goes, once set.
    notifier: std::sync::OnceLock<Arc<crate::alerts::Notifier>>,
}

// ---------------------------
//   Scheduler impl
// ---------------------------
impl Scheduler {
    /// A scheduler queueing into engine; clock is the wall clock.
    pub fn new(engine: Arc<Engine>, clock: Option<Clock>) -> Arc<Self> {
        let clock = clock.unwrap_or_else(|| Arc::new(crate::history::now));
        let scheduler = Self {
            engine,
            clock,
            last_purge: AtomicI64::new(0),
            steady: AtomicI64::new(0),
            refused: AtomicBool::new(false),
            unwritten: AtomicBool::new(false),
            seen: Mutex::default(),
            late_summary: AtomicBool::new(false),
            notifier: std::sync::OnceLock::new(),
        };
        scheduler.steady.store(scheduler.now(), Ordering::SeqCst);
        Arc::new(scheduler)
    }

    /// Send the summary of the week through notifier, when settings.summary_schedule says so.
    pub fn set_notifier(&self, notifier: Arc<crate::alerts::Notifier>) {
        let _ = self.notifier.set(notifier);
    }

    /// The current time, in whole seconds.
    fn now(&self) -> i64 {
        // A wall clock in seconds fits an i64 for billions of years.
        #[allow(clippy::cast_possible_truncation)]
        let now = (self.clock)().floor() as i64;
        now
    }

    /// Every active schedule.
    pub fn schedules(&self) -> Vec<Schedule> {
        schedules_of(&self.engine.store.config())
    }

    /// Log a line of the scheduler.
    fn log(&self, text: &str) {
        self.engine.logs.add(SOURCE_SCHEDULER, text);
    }

    /// Read a meta value off the event loop.
    async fn get_meta(&self, key: String) -> Option<String> {
        let history = Arc::clone(&self.engine.history);
        tokio::task::spawn_blocking(move || history.get_meta(&key))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    /// Write a meta value off the event loop; a failure is logged.
    async fn set_meta(&self, key: String, value: String) {
        let history = Arc::clone(&self.engine.history);
        let saved = tokio::task::spawn_blocking(move || history.set_meta(&key, &value)).await;
        if !matches!(saved, Ok(Ok(()))) {
            self.log("Cannot record a scheduled run");
        }
    }

    /// Keep the time of the schedules seen for the first time at minute (a new plan, a task just
    /// turned on), as if they last ran the minute before: a stop over their first run then
    /// leaves one that was missed, not one that nobody knows of.
    async fn see(&self, keys: impl Iterator<Item = &str>, minute: i64) {
        for name in keys {
            if lock(&self.seen).contains(name) {
                continue;
            }
            let key = format!("ran:{name}");
            if self.get_meta(key.clone()).await.is_none() {
                self.set_meta(key, (minute - 60).to_string()).await;
            }
            lock(&self.seen).insert(name.to_string());
        }
    }

    /// Take a time that is later than now for one of now, of the schedules (each by the name of its time): it is
    /// of a clock that was ahead, and no run that is missed would be made up until it comes. Not at once: on
    /// a board without a battery it is this clock that is behind, until the network is there, and every
    /// schedule would then be made up at each start.
    async fn put_right(&self, keys: impl Iterator<Item = &str>, minute: i64) {
        if minute - self.steady.load(Ordering::SeqCst) < HOUSEKEEPING_PERIOD {
            return;
        }
        for name in keys {
            let key = format!("ran:{name}");
            let kept = self.get_meta(key.clone()).await.and_then(|at| at.parse::<f64>().ok());
            #[allow(clippy::cast_precision_loss)]
            if kept.is_some_and(|at| crate::clock::ahead(at, minute as f64)) {
                self.log(&format!(
                    "{name}: its last run was dated later than now: taken for one of now"
                ));
                self.set_meta(key, minute.to_string()).await;
            }
        }
    }

    /// What is done here at a time and is no operation, each by its name with its cron expression, empty for
    /// never: the copy of QuickRest's own state, and the summary of the week.
    fn own(&self) -> [(&'static str, String); 2] {
        let settings = self.engine.store.config().settings.clone();
        let copies = if settings.state_copies > 0 {
            settings.state_copy_schedule
        } else {
            String::new()
        };
        [(STATE_COPY, copies), (SUMMARY, settings.summary_schedule)]
    }

    /// Do one of them, and keep that it was done at a time.
    async fn do_own(&self, name: &str, at: i64) {
        if name == SUMMARY {
            self.late_summary.store(false, Ordering::SeqCst);
            if let Some(notifier) = self.notifier.get() {
                notifier.summary(Arc::clone(&self.engine.history)).await;
            }
        } else if self.copy_state("schedule").await.is_err() {
            return;
        }
        self.set_meta(format!("ran:{name}"), at.to_string()).await;
    }

    /// Queue a scheduled operation and record when; an operation already queued or running is
    /// not doubled, and one that waits for its disk is made when it is plugged in. One refused
    /// (by a stop, or while the state is replaced) is not recorded: it is a missed run.
    async fn queue(&self, schedule: &Schedule, trigger: &str, at: i64) {
        if self.submit(schedule, trigger).await {
            self.set_meta(format!("ran:{}", schedule.key), at.to_string()).await;
        }
    }

    /// Queue a scheduled operation, and log what came of it: false when it was refused.
    async fn submit(&self, schedule: &Schedule, trigger: &str) -> bool {
        let key = &schedule.key;
        // A disk that is away: its plug runs the backups, never a failure each night. The work on
        // its repository is missed, and made up then (made_up).
        if let Some(name) = self.engine.waits_for_disk(&schedule.repo) {
            self.log(&format!("{key}: not queued ({name}: its disk is not plugged in)"));
            return schedule.kind == BACKUP;
        }
        let params = if schedule.delay > 0 && trigger == "schedule" {
            json!({"delay": random_below(u64::try_from(schedule.delay).unwrap_or(0) + 1)})
        } else {
            Value::Null
        };
        let answer = self
            .engine
            .submit(schedule.kind, &schedule.repo, schedule.plan.as_deref(), trigger, params)
            .await;
        if answer.is_ok() && self.unwritten.swap(false, Ordering::SeqCst) {
            self.log("The history can be written again");
        }
        if matches!(answer, Err(SubmitError::Held | SubmitError::Storage(_))) {
            self.refused.store(true, Ordering::SeqCst);
        }
        let (made, told) = match answer {
            Ok(op) => (true, format!("queued #{} ({trigger})", op.id)),
            Err(SubmitError::Duplicate(op)) => {
                (true, format!("#{} is still queued or running, this run is skipped", op["id"]))
            }
            Err(SubmitError::ShuttingDown) => (false, "not queued (shutting_down)".into()),
            Err(SubmitError::Held) => (false, "not queued (the state is being replaced)".into()),
            Err(SubmitError::Storage(err)) => {
                let told = self.unwritten.swap(true, Ordering::SeqCst);
                if !told && let Some(notifier) = self.notifier.get() {
                    notifier.unwritten(&err);
                }
                // Tried again every minute: said once for each run, not each time.
                if !told || trigger != "missed" {
                    self.log(&format!("ERROR: {key}: not queued, the history cannot be written ({err})"));
                }
                return false;
            }
        };
        self.log(&format!("{key}: {told}"));
        made
    }

    /// At the start: queue the runs missed while stopped (of plans with run_missed), once each.
    pub async fn missed(&self) {
        self.missed_until(self.now()).await;
    }

    /// Queue the runs of plans with run_missed that were due at until or before and were not
    /// made, once each: until is now at the start, and the last minute not caught up after a
    /// suspension (the minutes after it are ticked). So the copy of the state; and the summary of the
    /// week when they are over, or it would say that a plan is late whose backup is under way.
    pub async fn missed_until(&self, until: i64) {
        let now = self.now();
        for schedule in self.schedules() {
            let (history, of) = (Arc::clone(&self.engine.history), schedule.clone());
            let missed = tokio::task::spawn_blocking(move || missed_since(&history, &of, until)).await;
            match missed.ok().flatten() {
                None => self.set_meta(format!("ran:{}", schedule.key), now.to_string()).await,
                Some(true) => self.queue(&schedule, "missed", now).await,
                Some(false) => {}
            }
        }
        for (name, cron) in self.own() {
            let history = Arc::clone(&self.engine.history);
            let missed = tokio::task::spawn_blocking(move || not_made(&history, name, &cron, until)).await;
            match missed.ok().flatten() {
                None => self.set_meta(format!("ran:{name}"), now.to_string()).await,
                Some(true) if name == SUMMARY => self.late_summary.store(true, Ordering::SeqCst),
                Some(true) => self.do_own(name, now).await,
                Some(false) => {}
            }
        }
    }

    /// Make a copy of quickrest's own state, and keep only the newest of them; logged.
    pub async fn copy_state(&self, reason: &str) -> Result<String, String> {
        // A broken install runs on an empty state: its copy would push the good ones out.
        if let Some(broken) = self.engine.store.broken() {
            self.log(&format!("ERROR: no copy of the state while it cannot be read: {broken}"));
            return Err("config_broken".into());
        }
        // An import or a restore is replacing the state: a copy now could catch half of it.
        if self.engine.is_held() {
            self.log("No copy of the state now: it is being replaced");
            return Err("state_changing".into());
        }
        let settings = self.engine.store.config().settings.clone();
        let (store, history, host) = (
            Arc::clone(&self.engine.store),
            Arc::clone(&self.engine.history),
            self.engine.host.clone(),
        );
        let reason = reason.to_string();
        let keep = (reason == "schedule").then(|| usize::try_from(settings.state_copies).unwrap_or(0));
        let made = tokio::task::spawn_blocking(move || selfbackup::copy_state(&store, &history, &host, &reason, keep, None))
            .await
            .map_err(|err| err.to_string())
            .and_then(|made| made.map_err(|err| err.to_string()));
        match made {
            Ok((name, gone)) => {
                let pruned = if gone > 0 {
                    format!(", {gone} older removed")
                } else {
                    String::new()
                };
                self.log(&format!("State copied: {name}{pruned}"));
                Ok(name)
            }
            Err(err) => {
                self.log(&format!("ERROR: cannot copy the state: {err}"));
                Err(err)
            }
        }
    }

    /// Queue what is due at minute (a timestamp on the minute), copy the state when its
    /// schedule says so, and purge the history hourly.
    pub async fn tick(&self, minute: i64) {
        // One that was damaged at the start, when an operation was added, or in the hour before.
        if let Some(why) = self.engine.history.take_damage() {
            let kept = format!("{HISTORY_DB}{}", crate::history::BROKEN);
            self.log(&format!(
                "ERROR: {HISTORY_DB} was damaged ({why}): it is kept as {kept}, and a new one was begun"
            ));
            if let Some(notifier) = self.notifier.get() {
                notifier.damaged(&why);
            }
        }
        let (schedules, own) = (self.schedules(), self.own());
        let keys = schedules.iter().map(|schedule| schedule.key.as_str());
        self.see(keys.chain(own.iter().map(|(name, _)| *name)), minute).await;
        // What was refused in the minutes before, now that it may be taken.
        if self.refused.swap(false, Ordering::SeqCst) {
            self.missed_until(minute - 60).await;
        }
        for schedule in &schedules {
            if cron::parse(&schedule.cron).is_ok_and(|c| c.matches(minute)) {
                self.queue(schedule, "schedule", minute).await;
            }
        }
        for (name, cron) in &own {
            let late = *name == SUMMARY && self.late_summary.load(Ordering::SeqCst) && self.engine.active_count() == 0;
            if late || cron::parse(cron).is_ok_and(|c| c.matches(minute)) {
                self.do_own(name, minute).await;
            }
        }
        if minute % OBJECTIVES_PERIOD == 0 {
            self.watch_objectives(minute).await;
            self.watch_copies(minute).await;
        }
        // One whose configuration cannot be read has no plan at all: what waits for them is not thrown away.
        if self.engine.store.broken().is_none() {
            self.queue_deletions(minute).await;
        }
        #[allow(clippy::cast_precision_loss)]
        self.engine.expire_archives(minute as f64).await;
        // By itself: a daemon that does not answer holds nothing else up.
        let engine = Arc::clone(&self.engine);
        tokio::spawn(async move { engine.start_left().await });
        if minute - self.last_purge.load(Ordering::SeqCst) >= HOUSEKEEPING_PERIOD {
            self.last_purge.store(minute, Ordering::SeqCst);
            let keys = schedules.iter().map(|schedule| schedule.key.as_str());
            self.put_right(keys.chain(own.iter().map(|(name, _)| *name)), minute).await;
            let history = Arc::clone(&self.engine.history);
            #[allow(clippy::cast_precision_loss)]
            let now = minute as f64;
            self.engine.steps.purge(now);
            let gone = tokio::task::spawn_blocking(move || history.purge(now)).await;
            match gone {
                Ok(Ok(0)) => {}
                Ok(Ok(gone)) => self.log(&format!("History: {gone} old operations removed")),
                _ => self.log("ERROR: cannot purge the history"),
            }
        }
    }

    /// Queue the deletions whose wait is over (deletions.rs): those chosen in the page, by
    /// repository, and a plan's retention, which deletes what waited. On a storage that
    /// refuses deletions they wait for its next maintenance; a plan no longer kept by a
    /// retention (gone, or keeping everything) drops its own.
    async fn queue_deletions(&self, now: i64) {
        let engine = &self.engine;
        let config = engine.store.config();
        let due = match engine.deletions.due(now, |repo| config.repo(repo).is_some()).await {
            Ok(due) => due,
            Err(err) => {
                self.log(&format!("ERROR: the list of deletions was not saved: {err}"));
                return;
            }
        };
        for due in due {
            let Some(repo) = config.repo(&due.repo) else { continue };
            // A disk that is away: tried again within the hour.
            if engine.keeps_all(repo).is_some() || engine.waits_for_disk(&repo.id).is_some() {
                continue;
            }
            if let Some(plan) = &due.plan
                && !config.plan(plan).is_some_and(|p| p.forget && !p.retention.empty())
            {
                let _ = engine.deletions.retention(&repo.id, plan, &[], now, 0).await;
                self.log(&format!("{}: no retention any more, its deletions are dropped", repo.name));
                continue;
            }
            let params = if due.plan.is_none() {
                json!({"snapshots": due.snapshots, "delayed": true})
            } else {
                Value::Null
            };
            let what = format!("{}: deletions due", repo.name);
            match engine.submit(FORGET, &repo.id, due.plan.as_deref(), "delayed", params).await {
                Ok(op) => self.log(&format!("{what}, queued #{}", op.id)),
                Err(SubmitError::Duplicate(op)) => self.log(&format!("{what}, #{} is still queued or running", op["id"])),
                Err(err) => self.log(&format!("{what}, not queued ({err:?})")),
            }
        }
    }

    /// Log, and notify, each plan that broke its recovery point objective since the last look,
    /// or is back within it.
    async fn watch_objectives(&self, minute: i64) {
        let (config, history) = (self.engine.store.config(), Arc::clone(&self.engine.history));
        #[allow(clippy::cast_precision_loss)]
        let now = minute as f64;
        let found = tokio::task::spawn_blocking(move || crate::rpo::watch(&config, &history, now)).await;
        let Ok(Ok(changes)) = found else {
            self.log("ERROR: cannot read the history for the recovery point objectives");
            return;
        };
        let config = self.engine.store.config();
        for change in changes {
            let Some(plan) = config.plan(&change.plan) else {
                continue;
            };
            if change.breached {
                self.log(&format!(
                    "{}: no backup within its objective of {} h (the last one is {:.0} h old)",
                    plan.name,
                    plan.rpo_hours,
                    change.age / 3600.0
                ));
            } else {
                self.log(&format!("{}: back within its objective of {} h", plan.name, plan.rpo_hours));
            }
            if let Some(notifier) = self.notifier.get() {
                notifier.objective(&plan.name, plan.rpo_hours, &change);
            }
        }
    }

    /// Log, and notify, the storages whose copies are behind since the last look, or back (copies.rs).
    async fn watch_copies(&self, minute: i64) {
        let (config, history) = (self.engine.store.config(), Arc::clone(&self.engine.history));
        #[allow(clippy::cast_precision_loss)]
        let now = minute as f64;
        let found = tokio::task::spawn_blocking(move || crate::copies::watch(&config, &history, now)).await;
        let Ok(Ok(changes)) = found else {
            self.log("ERROR: cannot read the history for the copies of the plans");
            return;
        };
        for change in changes {
            let (storage, plans) = (&change.storage, change.plans.join(", "));
            if change.behind {
                let days = change.days;
                self.log(&format!(
                    "Copies behind on {storage}: {plans} (up to {days} days without a new one)"
                ));
            } else {
                self.log(&format!("Copies up to date again on {storage}: {plans}"));
            }
            if let Some(notifier) = self.notifier.get() {
                notifier.copies(&change);
            }
        }
    }

    /// The last minute that is not caught up after sleeping from last to now_minute: None
    /// unless more minutes went by than CATCH_UP (a suspended host, a clock set forward).
    pub fn skipped(last: i64, now_minute: i64) -> Option<i64> {
        let minutes = (now_minute - last) / 60;
        (minutes > CATCH_UP).then(|| last + (minutes - CATCH_UP) * 60)
    }

    /// Whether the clock was set back since the minute last ticked, by more than CATCH_UP
    /// minutes: the schedules then start again from now (a few minutes back are waited out
    /// instead, so that no minute is ticked twice).
    pub fn set_back(last: i64, now_minute: i64) -> bool {
        now_minute + CATCH_UP * 60 < last
    }

    /// The minutes to tick after sleeping from last to now_minute: at most CATCH_UP of them.
    pub fn due_minutes(last: i64, now_minute: i64) -> Vec<i64> {
        let minutes = (now_minute - last) / 60;
        ((minutes - CATCH_UP).max(0) + 1..=minutes)
            .map(|step| last + step * 60)
            .collect()
    }

    /// Run the loop until stop is cancelled.
    pub async fn run(self: Arc<Self>, stop: CancellationToken) {
        tokio::select! {
            () = self.missed() => {}
            () = stop.cancelled() => return,
        }
        let mut last = self.now() / 60 * 60;
        loop {
            // Never longer than a minute: a clock set back must not put the loop to sleep
            // until the time it had before.
            #[allow(clippy::cast_precision_loss)]
            let wait = ((last + 60) as f64 - (self.clock)() + 0.2).clamp(0.5, 60.5);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs_f64(wait)) => {}
                () = stop.cancelled() => return,
            }
            self.engine.runs_here();
            let now_minute = self.now() / 60 * 60;
            if Self::set_back(last, now_minute) {
                self.log("The clock was set back: the schedules follow it from this minute");
                self.steady.store(now_minute, Ordering::SeqCst);
                last = now_minute - 60;
            }
            // The runs due in the minutes that are not caught up are made as after a stop.
            if let Some(until) = Self::skipped(last, now_minute) {
                self.log("More minutes went by than are caught up (a suspended host?): looking for missed runs");
                self.steady.store(now_minute, Ordering::SeqCst);
                tokio::select! {
                    () = self.missed_until(until) => {}
                    () = stop.cancelled() => return,
                }
            }
            for minute in Self::due_minutes(last, now_minute) {
                tokio::select! {
                    () = self.tick(minute) => {}
                    () = stop.cancelled() => return,
                }
            }
            last = last.max(now_minute);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Filter, Record};
    use crate::procs::LogBuffer;
    use crate::restic::tests::fake_restic;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use serde_json::json;
    use std::sync::Mutex;

    /// An engine with one repository, a plan scheduled at 03:00 with run_missed, and a prune at 04:30.
    async fn setup(dir: &std::path::Path) -> (Arc<Engine>, String, String) {
        let store = Arc::new(store_in(dir));
        store.set_global_key("global-key-123").await.unwrap();
        let disk = local_storage(&store, dir, "disk").await;
        let plan = plan_on(
            &store,
            dir,
            &disk,
            "main",
            json!({"schedule": "0 3 * * *", "run_missed": true, "prune_schedule": "30 4 * * *"}),
        )
        .await;
        let (restic, _) = fake_restic(dir);
        let engine = Engine::new(
            store,
            Arc::new(restic),
            LogBuffer::new(1000, false),
            "h",
            dir.join("tmp"),
            false,
        );
        (engine, plan.id.clone(), plan.id)
    }

    /// A local time of today as a timestamp; of tomorrow, when the clock changes today: a time of this night may not be
    /// there then, or be there twice.
    fn at(hour: i8, minute: i8) -> i64 {
        use crate::clock::{day_after, local_stamp, now, zone};
        let (zone, today) = (zone(), now().date());
        let begins = |day| local_stamp(&zone, day, 0, 0).unwrap();
        let changes = begins(day_after(today)) - begins(today) != 86400;
        let day = if changes { day_after(today) } else { today };
        local_stamp(&zone, day, hour, minute).unwrap()
    }

    /// The operations that an engine was given, in order: also those that are over, as one may be by the time
    /// that a busy machine looks.
    fn given(engine: &Engine) -> Vec<Record> {
        let mut all = engine.history.list(&Filter::default(), None, 100).unwrap();
        all.reverse();
        all
    }

    /// The same as (kind, trigger).
    fn told(engine: &Engine) -> Vec<(String, String)> {
        given(engine).into_iter().map(|op| (op.row.kind, op.row.trigger)).collect()
    }

    /// What told gives for the backup and the prune of setup, both missed.
    fn both_missed() -> Vec<(String, String)> {
        [BACKUP, PRUNE].map(|kind| (kind.to_string(), "missed".to_string())).to_vec()
    }

    /// A clock that tests move.
    fn clock(start: i64) -> (Clock, Arc<Mutex<i64>>) {
        let now = Arc::new(Mutex::new(start));
        let read = Arc::clone(&now);
        #[allow(clippy::cast_precision_loss)]
        let clock: Clock = Arc::new(move || *read.lock().unwrap() as f64);
        (clock, now)
    }

    #[tokio::test]
    async fn lists_and_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let (clock, _) = clock(at(3, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        let schedules = scheduler.schedules();
        assert_eq!(schedules.len(), 3);
        assert_eq!(schedules[0].key, format!("plan:{plan}"));
        assert_eq!(schedules[1].key, format!("prune:{repo}"));
        assert_eq!(schedules[2].key, format!("verify:{repo}"), "restore tests are on by default");
        let store = Arc::clone(&engine.store);
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["verify_schedule"] = json!("");
        document["start_delay"] = json!(30);
        store.save_plan(Some(&plan), &document).await.unwrap();
        assert_eq!(scheduler.schedules().len(), 2);
        assert_eq!(scheduler.schedules()[0].delay, 1800);
        scheduler.tick(at(3, 1)).await;
        assert_eq!(engine.active_count(), 0);
        scheduler.tick(at(3, 0)).await;
        scheduler.tick(at(3, 0)).await;
        let ops = engine.status("");
        assert_eq!(ops.len(), 1, "the second tick is skipped while the first is queued");
        assert_eq!(ops[0]["trigger"], "schedule");
        // Waiting its random delay (0 to 30 minutes), still queued: the page sees when it starts.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let ops = engine.status("");
        if let Some(starts) = ops[0]["progress"]["starts_at"].as_f64() {
            let now = crate::history::now();
            assert!(starts > now - 1.0 && starts <= now + 1800.0, "{starts}");
            assert_eq!(ops[0]["status"], "queued");
        }
        assert_eq!(
            engine.history.get_meta(&format!("ran:plan:{plan}")).unwrap(),
            Some(at(3, 0).to_string())
        );
        engine.stop().await;
        let logs: Vec<String> = engine.logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(logs.iter().any(|l| l.contains("still queued or running")), "{logs:?}");
        scheduler.tick(at(4, 30)).await;
        assert!(engine.logs.since(0).iter().any(|l| l.text.contains("shutting_down")));
    }

    /// A run refused because the history cannot be written (its disk is full) is told once, and
    /// made as soon as it can be.
    #[tokio::test]
    async fn a_run_the_history_refuses_is_told_and_made_later() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let mut settings = serde_json::to_value(&engine.store.config().settings).unwrap();
        settings["notify_format"] = json!("json");
        settings["notify_url"] = json!("https://notify.invalid/hook");
        engine.store.save_settings(&settings).await.unwrap();
        let notifier = crate::alerts::Notifier::start(Arc::clone(&engine.store), Arc::clone(&engine.logs));
        let (clock, now) = clock(at(2, 59));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.set_notifier(Arc::clone(&notifier));
        scheduler.tick(at(2, 59)).await;
        let db = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER full BEFORE INSERT ON operations BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END",
        )
        .unwrap();
        for minute in 0..5 {
            *now.lock().unwrap() = at(3, minute);
            scheduler.tick(at(3, minute)).await;
        }
        assert_eq!(engine.active_count(), 0);
        db.execute_batch("DROP TRIGGER full").unwrap();
        *now.lock().unwrap() = at(3, 5);
        scheduler.tick(at(3, 5)).await;
        let ops = given(&engine);
        assert_eq!(ops.len(), 1, "{ops:?}");
        assert_eq!(
            (ops[0].row.plan.as_deref(), ops[0].row.trigger.as_str()),
            (Some(plan.as_str()), "missed")
        );
        scheduler.tick(at(3, 6)).await;
        assert_eq!(given(&engine).len(), 1, "made once");
        notifier.stop().await;
        let count = |text: &str| engine.logs.since(0).iter().filter(|l| l.text.contains(text)).count();
        assert_eq!(
            count("not queued, the history cannot be written (database or disk is full)"),
            1
        );
        assert_eq!(count("The history can be written again"), 1);
        assert_eq!(count("Cannot send a notification"), 1, "{:?}", engine.logs.since(0));
        engine.stop().await;
    }

    /// A history that could not be read is a new one, and that is said once, in the log and where the
    /// notifications go; the backup due that very minute is made.
    #[tokio::test]
    async fn a_damaged_history_is_told_and_stops_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("history.db"), "what a power cut left of a database").unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let mut settings = serde_json::to_value(&engine.store.config().settings).unwrap();
        settings["notify_format"] = json!("json");
        settings["notify_url"] = json!("https://notify.invalid/hook");
        engine.store.save_settings(&settings).await.unwrap();
        let notifier = crate::alerts::Notifier::start(Arc::clone(&engine.store), Arc::clone(&engine.logs));
        let (clock, _) = clock(at(3, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.set_notifier(Arc::clone(&notifier));
        scheduler.tick(at(3, 0)).await;
        scheduler.tick(at(3, 1)).await;
        assert_eq!(told(&engine), [(BACKUP.to_string(), "schedule".to_string())]);
        notifier.stop().await;
        let count = |text: &str| engine.logs.since(0).iter().filter(|l| l.text.contains(text)).count();
        assert_eq!(
            count("history.db was damaged (file is not a database): it is kept as history.db.broken"),
            1
        );
        assert_eq!(count("Cannot send a notification"), 1, "{:?}", engine.logs.since(0));
        engine.stop().await;
    }

    /// A run refused while the state is replaced, which takes a moment, is made the minute after.
    #[tokio::test]
    async fn a_run_due_while_the_state_is_replaced_is_made_after() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let (clock, now) = clock(at(2, 59));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.tick(at(2, 59)).await;
        let hold = engine.hold().await.unwrap();
        *now.lock().unwrap() = at(3, 0);
        scheduler.tick(at(3, 0)).await;
        assert_eq!(engine.active_count(), 0);
        drop(hold);
        *now.lock().unwrap() = at(3, 1);
        scheduler.tick(at(3, 1)).await;
        let ops = given(&engine);
        assert_eq!(ops.len(), 1, "{ops:?}");
        assert_eq!(
            (ops[0].row.plan.as_deref(), ops[0].row.trigger.as_str()),
            (Some(plan.as_str()), "missed")
        );
        engine.stop().await;
    }

    /// The deletions whose wait is over are queued, once within RETRY_AFTER; those of a plan
    /// without a retention any more are dropped.
    #[tokio::test]
    async fn queues_the_deletions_due() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let scheduler = Scheduler::new(Arc::clone(&engine), None);
        let deletions = &engine.deletions;
        deletions.ask(&repo, &["aaaaaaaa11111111".into()], "ann", 0, 0).await.unwrap();
        deletions
            .retention(&repo, &plan, &[("bbbbbbbb22222222".into(), None)], 0, 0)
            .await
            .unwrap();
        deletions
            .retention(&repo, "gone0000", &[("cccccccc33333333".into(), None)], 0, 0)
            .await
            .unwrap();
        scheduler.tick(at(5, 7)).await;
        let queued = |engine: &Engine| {
            engine
                .logs
                .since(0)
                .iter()
                .filter(|l| l.text.contains("deletions due"))
                .count()
        };
        assert_eq!(queued(&engine), 2);
        let logs: Vec<String> = engine.logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(logs.iter().any(|l| l.contains("no retention any more")), "{logs:?}");
        assert!(deletions.list().iter().all(|d| d.plan.as_deref() != Some("gone0000")));
        scheduler.tick(at(5, 8)).await;
        assert_eq!(queued(&engine), 2, "queued once within RETRY_AFTER");
        engine.stop().await;
    }

    /// Every OBJECTIVES_PERIOD, a plan that broke its recovery point objective is logged once.
    #[tokio::test]
    async fn watches_objectives() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["rpo_hours"] = json!(1);
        store.save_plan(Some(&plan), &document).await.unwrap();
        let minute = at(2, 5);
        #[allow(clippy::cast_precision_loss)]
        let started = (minute - 3 * 3600) as f64;
        engine
            .history
            .add(&crate::history::OpRow {
                kind: BACKUP.into(),
                plan: Some(plan.clone()),
                repo: Some(plan.clone()),
                trigger: "schedule".into(),
                status: crate::history::SUCCESS.into(),
                queued: started,
                started: Some(started),
                ended: Some(started + 60.0),
                attempt: 1,
                ..crate::history::OpRow::default()
            })
            .unwrap();
        let (clock, _) = clock(minute);
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.tick(minute + 60).await;
        scheduler.tick(minute).await;
        scheduler.tick(minute + OBJECTIVES_PERIOD).await;
        let lines: Vec<String> = engine
            .logs
            .since(0)
            .into_iter()
            .map(|l| l.text)
            .filter(|l| l.contains("objective"))
            .collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("no backup within its objective of 1 h (the last one is 3 h old)"),
            "{lines:?}"
        );
    }

    /// As often, the copies on a storage that have lacked the backups for longer than their plans allow are logged,
    /// once, and once when they are up to date again.
    #[tokio::test]
    async fn watches_copies() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let store = Arc::clone(&engine.store);
        let far = local_storage(&store, dir.path(), "far").await;
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["replicas"] = json!([{"storage": far, "path": "copy"}]);
        let copy = store.save_plan(Some(&plan), &document).await.unwrap().replicas[0].id.clone();
        let minute = at(2, 5);
        let lacks = |since: Option<i64>| {
            let known = json!({"has": 1, "lacks": since.map(|since| since * 1_000_000_000)});
            engine.history.set_meta(&format!("copy:{copy}"), &known.to_string()).unwrap();
        };
        let told = || -> Vec<String> {
            let lines = engine.logs.since(0).into_iter().map(|line| line.text);
            lines.filter(|line| line.starts_with("Copies ")).collect()
        };
        let (clock, _) = clock(minute);
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        lacks(Some(minute - 36 * 86400));
        scheduler.tick(minute + 60).await;
        assert!(told().is_empty(), "{:?}", told());
        scheduler.tick(minute).await;
        scheduler.tick(minute + OBJECTIVES_PERIOD).await;
        let behind = "Copies behind on far: Data (up to 36 days without a new one)";
        assert_eq!(told(), [behind]);
        lacks(None);
        scheduler.tick(minute + 2 * OBJECTIVES_PERIOD).await;
        assert_eq!(told(), [behind, "Copies up to date again on far: Data"]);
    }

    #[tokio::test]
    async fn copies_the_state_on_its_schedule() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let (clock, _) = clock(at(0, 15));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        let copies = crate::selfbackup::Copies::new(dir.path());
        scheduler.tick(at(0, 14)).await;
        assert!(copies.list().is_empty());
        // Every night at 00:15 by default, the newest two kept here.
        let mut settings = serde_json::to_value(&engine.store.config().settings).unwrap();
        settings["state_copies"] = json!(2);
        // The summary of the week on the same minute, where the notifications go.
        settings["summary_schedule"] = json!("15 0 * * *");
        settings["notify_format"] = json!("json");
        settings["notify_url"] = json!("https://notify.invalid/hook");
        engine.store.save_settings(&settings).await.unwrap();
        let notifier = crate::alerts::Notifier::start(Arc::clone(&engine.store), Arc::clone(&engine.logs));
        scheduler.set_notifier(Arc::clone(&notifier));
        for _ in 0..3 {
            scheduler.tick(at(0, 15)).await;
        }
        let list = copies.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["reason"], "schedule");
        assert_eq!(scheduler.copy_state("manual").await.map(|_| ()), Ok(()));
        assert_eq!(copies.list().len(), 3, "a copy by hand removes none");
        // 0 makes none.
        settings["state_copies"] = json!(0);
        engine.store.save_settings(&settings).await.unwrap();
        scheduler.tick(at(0, 15)).await;
        assert_eq!(copies.list().len(), 3);
        // A copy that cannot be made is logged.
        std::fs::remove_dir_all(copies.dir()).unwrap();
        std::fs::write(copies.dir(), "not a folder").unwrap();
        assert!(scheduler.copy_state("manual").await.is_err());
        let logs: Vec<String> = engine.logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(logs.iter().any(|l| l.contains("older removed")), "{logs:?}");
        assert!(logs.iter().any(|l| l.contains("cannot copy the state")), "{logs:?}");
        assert!(logs.iter().any(|l| l == "Summary of the week sent"), "{logs:?}");
        notifier.stop().await;
        engine.stop().await;
    }

    /// On a machine that is off at night the copy of the state is made at the next start, once. So is the
    /// summary of the week, and when what was missed with it is over: a plan whose backup is under way
    /// would be late in it.
    #[tokio::test]
    async fn makes_up_the_copy_of_the_state_and_the_summary() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let (store, hooks) = (Arc::clone(&engine.store), dir.path().join("hooks"));
        std::fs::set_permissions(&hooks, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // The backup goes on until the test says so.
        let go = dir.path().join("go");
        let script = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", go.display());
        crate::procs::tests::program(&hooks.join("wait.sh"), &script);
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["hooks"] = json!({"before": "wait.sh"});
        store.save_plan(Some(&plan), &document).await.unwrap();
        let mut settings = serde_json::to_value(&store.config().settings).unwrap();
        settings["summary_schedule"] = json!("0 8 * * *");
        settings["notify_format"] = json!("json");
        settings["notify_url"] = json!("https://notify.invalid/hook");
        store.save_settings(&settings).await.unwrap();
        let notifier = crate::alerts::Notifier::start(Arc::clone(&store), Arc::clone(&engine.logs));
        let copies = crate::selfbackup::Copies::new(dir.path());
        let summaries = || {
            let logs = engine.logs.since(0);
            logs.iter().filter(|line| line.text == "Summary of the week sent").count()
        };
        let (clock, now) = clock(at(0, 5));
        let started = || {
            let scheduler = Scheduler::new(Arc::clone(&engine), Some(Arc::clone(&clock)));
            scheduler.set_notifier(Arc::clone(&notifier));
            scheduler
        };
        started().missed().await;
        assert_eq!((copies.list().len(), summaries()), (0, 0), "seen for the first time");
        // Off over 00:15, the runs of the night and 08:00.
        *now.lock().unwrap() = at(9, 0);
        let scheduler = started();
        scheduler.missed().await;
        scheduler.tick(at(9, 1)).await;
        assert_eq!(told(&engine), both_missed());
        assert_eq!((copies.list().len(), summaries()), (1, 0), "the backup is under way");
        std::fs::write(&go, "").unwrap();
        while engine.active_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for minute in 2..5 {
            scheduler.tick(at(9, minute)).await;
        }
        assert_eq!((copies.list().len(), summaries()), (1, 1));
        started().missed().await;
        scheduler.tick(at(9, 5)).await;
        assert_eq!((copies.list().len(), summaries()), (1, 1), "each once");
        // Turned off, they are not missed.
        settings["summary_schedule"] = json!("");
        settings["state_copies"] = json!(0);
        store.save_settings(&settings).await.unwrap();
        *now.lock().unwrap() = at(9, 0) + 86400;
        scheduler.missed().await;
        scheduler.tick(at(9, 1) + 86400).await;
        assert_eq!((copies.list().len(), summaries()), (1, 1));
        notifier.stop().await;
        engine.stop().await;
    }

    #[tokio::test]
    async fn no_copy_while_the_state_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let (clock, _) = clock(at(0, 15));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        let hold = engine.hold().await.unwrap();
        scheduler.tick(at(0, 15)).await;
        assert!(crate::selfbackup::Copies::new(dir.path()).list().is_empty());
        drop(hold);
        scheduler.tick(at(0, 15)).await;
        assert_eq!(crate::selfbackup::Copies::new(dir.path()).list().len(), 1);
        engine.stop().await;
    }

    /// An engine in a folder whose configuration cannot be read.
    fn broken_engine(dir: &std::path::Path) -> Arc<Engine> {
        std::fs::write(dir.join("config.json"), "{nope").unwrap();
        let (restic, _) = fake_restic(dir);
        let engine = Engine::new(
            Arc::new(store_in(dir)),
            Arc::new(restic),
            LogBuffer::new(1000, false),
            "h",
            dir.join("tmp"),
            false,
        );
        assert!(engine.store.broken().is_some());
        engine
    }

    /// With a configuration that cannot be read no plan is there, as far as QuickRest can tell: the deletions
    /// that wait, with those that somebody said to keep, and the files that are ready stay for when it is. A
    /// file goes when its time is over in any case.
    #[tokio::test]
    async fn nothing_is_thrown_away_while_the_configuration_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let engine = broken_engine(dir.path());
        let archives = Arc::new(crate::archives::Archives::new(dir.path().join("downloads")));
        engine.set_archives(Arc::clone(&archives));
        #[allow(clippy::cast_precision_loss)]
        let midnight = at(0, 0) as f64;
        crate::archives::tests::made(&archives, "rrrr0000", b"a file", midnight);
        let snapshots = ["aaaaaaaa11111111", "bbbbbbbb22222222"].map(|id| (id.to_string(), None));
        let deletions = &engine.deletions;
        deletions
            .retention("rrrr0000", "pppp0000", &snapshots, at(0, 0), 1)
            .await
            .unwrap();
        let first = deletions.list()[0].id.clone();
        assert_eq!(deletions.keep(&[first], "ann").await.unwrap().len(), 1);
        let (clock, _) = clock(at(2, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        let kept = || deletions.list().iter().filter(|one| one.kept_by == "ann").count();
        for minute in [at(2, 0), at(2, 0) + 6 * 86400] {
            scheduler.tick(minute).await;
            assert_eq!((deletions.list().len(), kept(), archives.all().len()), (2, 1, 1));
            assert_eq!(engine.active_count(), 0);
        }
        scheduler.tick(at(2, 0) + 7 * 86400).await;
        assert_eq!((deletions.list().len(), archives.all().len()), (2, 0));
        engine.stop().await;
    }

    #[tokio::test]
    async fn no_copy_of_a_state_that_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let engine = broken_engine(dir.path());
        let (clock, _) = clock(at(0, 15));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.tick(at(0, 15)).await;
        assert!(scheduler.copy_state("manual").await.is_err());
        assert!(crate::selfbackup::Copies::new(dir.path()).list().is_empty());
        let logs: Vec<String> = engine.logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(logs.iter().any(|l| l.contains("no copy of the state")), "{logs:?}");
        engine.stop().await;
    }

    #[tokio::test]
    async fn makes_a_missed_run_once() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let (clock, now) = clock(at(2, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        // First seen: nothing made up.
        scheduler.missed().await;
        assert_eq!(engine.active_count(), 0);
        // Stopped over 03:00 and 04:30, back at 05:00: the backup and the prune are made once.
        *now.lock().unwrap() = at(5, 0);
        scheduler.missed().await;
        assert_eq!(told(&engine), both_missed());
        assert_eq!(given(&engine)[0].row.plan.as_ref(), Some(&plan));
        engine.stop().await;
        // Recorded: no second run.
        let before = engine.history.list(&Filter::default(), None, 100).unwrap().len();
        scheduler.missed().await;
        assert_eq!(engine.history.list(&Filter::default(), None, 100).unwrap().len(), before);
        // A broken value is ignored.
        engine.history.set_meta(&format!("ran:plan:{plan}"), "x").unwrap();
        scheduler.missed().await;
    }

    /// A run made by a clock that was years ahead does not keep those of the years before from being made up,
    /// once the clock has gone on for an hour. Before that nothing is done of it: on a board without a battery
    /// the clock is behind at each start, until the network is there, and what ran was not missed.
    #[tokio::test]
    async fn a_run_of_the_future_is_not_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        // Without the restore test: on a Saturday it is one more that is due the day after.
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["verify_schedule"] = json!("");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let (clock, now) = clock(at(5, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        let keys = [
            format!("ran:plan:{plan}"),
            format!("ran:prune:{repo}"),
            format!("ran:{STATE_COPY}"),
        ];
        let ran = || keys.clone().map(|key| engine.history.get_meta(&key).unwrap().unwrap());
        let dated = |at: i64| {
            for key in &keys {
                engine.history.set_meta(key, &at.to_string()).unwrap();
            }
            keys.clone().map(|_| at.to_string())
        };
        // Behind by hours at the start, then right: the runs of this night are not missed.
        let night = dated(at(4, 45));
        *now.lock().unwrap() = at(2, 0);
        scheduler.missed().await;
        scheduler.tick(at(2, 0)).await;
        *now.lock().unwrap() = at(5, 10);
        scheduler.missed_until(at(5, 0)).await;
        assert_eq!((ran(), engine.active_count()), (night, 0));
        // Ahead by years when they ran.
        let years = dated(at(5, 0) + 86400 * 3650);
        scheduler.missed().await;
        scheduler.tick(at(5, 10)).await;
        assert_eq!(ran(), years);
        scheduler.tick(at(6, 10)).await;
        assert_eq!(ran(), keys.clone().map(|_| at(6, 10).to_string()));
        assert_eq!(engine.active_count(), 0);
        *now.lock().unwrap() = at(6, 10) + 86400;
        scheduler.missed().await;
        assert_eq!(told(&engine), both_missed());
        engine.stop().await;
    }

    /// The run of a night when QuickRest was stopping is made at the next start, and so is the
    /// first one of a plan made the evening before.
    #[tokio::test]
    async fn makes_the_run_a_stop_refused() {
        for first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (engine, _, plan) = setup(dir.path()).await;
            let (clock, now) = clock(at(2, 0));
            let scheduler = Scheduler::new(Arc::clone(&engine), Some(Arc::clone(&clock)));
            let kept = || engine.history.get_meta(&format!("ran:plan:{plan}")).unwrap();
            if first {
                // Off from 02:01 to 05:00: the plan was only ever seen by the minutes ticked.
                scheduler.tick(at(2, 0)).await;
                assert_eq!(kept(), Some(at(1, 59).to_string()));
                scheduler.tick(at(2, 1)).await;
                assert_eq!(kept(), Some(at(1, 59).to_string()), "kept once");
            } else {
                scheduler.missed().await;
                let hold = engine.hold().await.unwrap();
                scheduler.tick(at(3, 0)).await;
                assert_eq!(kept(), Some(at(2, 0).to_string()), "a run refused is not one made");
                drop(hold);
            }
            assert_eq!(engine.active_count(), 0);
            *now.lock().unwrap() = at(5, 0);
            let again = Scheduler::new(Arc::clone(&engine), Some(clock));
            again.missed().await;
            assert_eq!(told(&engine), both_missed());
            assert_eq!(given(&engine)[0].row.plan.as_ref(), Some(&plan));
            assert_eq!(kept(), Some(at(5, 0).to_string()));
            engine.stop().await;
        }
    }

    /// A machine that is off at night, or for the holidays: the last run of each schedule is made at the
    /// next start however long ago it was due, the prune, the check and the restore test as the
    /// backup, once; and none of a plan that does not want it, nor what was not due.
    #[tokio::test]
    async fn makes_what_was_missed_long_ago() {
        for wanted in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (engine, _, plan) = setup(dir.path()).await;
            let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
            // Each on the first of the month, and a check that is not due.
            for (field, cron) in [
                ("schedule", "0 3 1 * *"),
                ("prune_schedule", "0 4 1 * *"),
                ("verify_schedule", "0 6 1 * *"),
                ("check_schedule", "0 5 1 1 *"),
            ] {
                document[field] = json!(cron);
            }
            document["run_missed"] = json!(wanted);
            engine.store.save_plan(Some(&plan), &document).await.unwrap();
            let day = |month: i8, day: i8| {
                let date = jiff::civil::Date::new(2030, month, day).unwrap();
                crate::clock::local_stamp(&crate::clock::zone(), date, 9, 0).unwrap()
            };
            let (clock, now) = clock(day(5, 20));
            let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
            scheduler.missed().await;
            assert_eq!(told(&engine), []);
            // Off from the 20th of May to the 28th of July.
            *now.lock().unwrap() = day(7, 28);
            scheduler.missed().await;
            let made: Vec<String> = told(&engine).into_iter().map(|(kind, _)| kind).collect();
            assert_eq!(made, if wanted { vec![BACKUP, PRUNE, VERIFY] } else { vec![] });
            engine.stop().await;
            let before = engine.history.list(&Filter::default(), None, 100).unwrap().len();
            scheduler.missed().await;
            assert_eq!(engine.history.list(&Filter::default(), None, 100).unwrap().len(), before);
        }
    }

    #[tokio::test]
    async fn makes_the_run_missed_while_suspended() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, plan) = setup(dir.path()).await;
        let (clock, now) = clock(at(2, 0));
        let scheduler = Scheduler::new(Arc::clone(&engine), Some(clock));
        scheduler.missed().await;
        // Suspended at 02:00, awake at 03:05: 03:00 is one of the minutes caught up, so it is
        // left to its tick.
        *now.lock().unwrap() = at(3, 5);
        let until = Scheduler::skipped(at(2, 0), at(3, 5)).unwrap();
        assert_eq!(until, at(2, 55));
        assert_eq!(Scheduler::due_minutes(at(2, 0), at(3, 5))[0], at(2, 56));
        scheduler.missed_until(until).await;
        assert_eq!(engine.active_count(), 0);
        // Awake at 05:00 only: 03:00 is before the minutes caught up, and the run is made once.
        *now.lock().unwrap() = at(5, 0);
        let until = Scheduler::skipped(at(2, 0), at(5, 0)).unwrap();
        assert_eq!(until, at(4, 50));
        scheduler.missed_until(until).await;
        assert_eq!(told(&engine), both_missed());
        assert_eq!(given(&engine)[0].row.plan.as_ref(), Some(&plan));
        engine.stop().await;
        let before = engine.history.list(&Filter::default(), None, 100).unwrap().len();
        scheduler.missed_until(until).await;
        assert_eq!(engine.history.list(&Filter::default(), None, 100).unwrap().len(), before);
        // A minute or ten late is no suspension.
        assert_eq!(Scheduler::skipped(600, 660), None);
        assert_eq!(Scheduler::skipped(0, 600), None);
        assert_eq!(Scheduler::skipped(0, 660), Some(60));
    }

    #[test]
    fn a_clock_set_back_is_followed() {
        // Two hours back: the loop starts again from now, and ticks this minute.
        assert!(Scheduler::set_back(7200, 0));
        assert_eq!(Scheduler::due_minutes(-60, 0), vec![0]);
        // A few minutes back are waited out: nothing is due until the clock is past them.
        assert!(!Scheduler::set_back(600, 0));
        assert!(!Scheduler::set_back(600, 540));
        assert!(Scheduler::due_minutes(600, 540).is_empty());
        assert!(!Scheduler::set_back(600, 660));
    }

    #[test]
    fn catches_up_ten_minutes_at_most() {
        assert_eq!(Scheduler::due_minutes(600, 660), vec![660]);
        assert_eq!(Scheduler::due_minutes(600, 600), Vec::<i64>::new());
        let many = Scheduler::due_minutes(0, 60 * 100);
        assert_eq!(many.len(), 10);
        assert_eq!(many[0], 60 * 91);
        assert_eq!(*many.last().unwrap(), 6000);
    }

    #[tokio::test]
    async fn runs_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _, _) = setup(dir.path()).await;
        let scheduler = Scheduler::new(Arc::clone(&engine), None);
        let stop = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&scheduler).run(stop.clone()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    }
}
