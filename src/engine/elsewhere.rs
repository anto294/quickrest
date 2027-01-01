//! Backups of a plan that were not made here.
//!
//! A machine that is copied goes on as two: a container or a virtual machine that was cloned to try something, the old
//! server left on after a move. Both have the same plans, with their hours and their keys, and write into the same
//! repositories. The retention counts the snapshots of a plan whoever made them. Of two made in one night it keeps the
//! later; so the copy, with files of long ago or with none, takes the place of the good ones, and every backup of both
//! goes well.
//!
//! So each plan remembers when it made its snapshots, to the nanosecond: pinned, copied or repaired, a snapshot has
//! another ID, and this is still the same. Before its retention the repository is asked for those of the plan: one that
//! is not among them, and was made while QuickRest ran here, is of somebody else. The retention waits, and the backup
//! ends with a warning that says when it was made and by which machine, until such snapshots are deleted or somebody
//! saves the plan: then they are as good as its own.
//!
//! While QuickRest ran here (Here): a machine that is brought back to an earlier day, by a snapshot of its disk or by a
//! backup of all of it, finds in the repositories what it did after that day, and has forgotten it. Those are its own,
//! and no copy is there to be looked for.

use std::time::Instant;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::ahead::{made_at, newest_first};
use super::shown::PUT;
use super::{Arc, BACKUP, Engine, Mutex, Operation, Plan, Target, Value, json, local_time, lock};
use crate::history::{self, History};

/// The history's key of what a plan remembers of them, with its ID.
const MADE: &str = "made:";
/// The history's key of when QuickRest ran here.
const RAN: &str = "ran";
/// The last snapshots that are remembered: those of a year, once a day, or of four days, every quarter of an hour.
const KEPT: usize = 400;
/// The last times that are remembered in which it ran: those of a year, on a machine that is turned on every third day.
const TIMES: usize = 128;
/// By so many milliseconds the clock of the machine goes too far, or not far enough, when it slept, was brought back to
/// an earlier state or had its clock put right; and a stop that is shorter is none.
const JUMP: i64 = if cfg!(test) { 200 } else { 60_000 };
/// How many of them are named in the log.
const NAMED: usize = 10;

// ---------------------------
//   now_millis
// ---------------------------
/// Now, in milliseconds.
fn now_millis() -> i64 {
    Timestamp::now().as_millisecond()
}

// ---------------------------
//   exactly
// ---------------------------
/// A time in nanoseconds, as a snapshot has it; None for one of the year 2262, or later.
pub(super) fn exactly(at: Timestamp) -> Option<i64> {
    i64::try_from(at.as_nanosecond()).ok()
}

// ---------------------------
//   made_by
// ---------------------------
/// When the snapshot of a backup was made, from what restic says at its end.
pub(super) fn made_by(summary: &Value) -> Option<i64> {
    summary["backup_start"].as_str()?.parse().ok().and_then(exactly)
}

// ---------------------------
//   Here
// ---------------------------
/// When QuickRest ran here, with the history that it has.
#[derive(Debug)]
pub struct Here {
    /// From when to when, in milliseconds: the last time goes on.
    ran: Vec<(i64, i64)>,
    /// When it was last looked at, by a clock that only goes on, and by that of the machine.
    seen: (Instant, i64),
}

// ---------------------------
//   Here impl
// ---------------------------
impl Here {
    /// As the history has it, and from now on. Blocking.
    pub(super) fn of(history: &History) -> Self {
        let kept = history.get_meta(RAN).ok().flatten();
        let ran: Vec<(i64, i64)> = kept.and_then(|kept| serde_json::from_str(&kept).ok()).unwrap_or_default();
        let last = ran.last().map_or(0, |(_, to)| *to);
        let at = Instant::now();
        let mut here = Self { ran, seen: (at, last) };
        here.look(at, now_millis());
        here
    }

    /// It runs still, at a moment of both clocks. When they do not agree on how long it was, nobody knows what the
    /// machine did meanwhile, and another time begins.
    fn look(&mut self, at: Instant, now: i64) {
        let passed = at.saturating_duration_since(self.seen.0).as_millis();
        let went = now - self.seen.1 - i64::try_from(passed).unwrap_or(i64::MAX);
        match self.ran.last_mut() {
            Some((_, to)) if went.abs() < JUMP => *to = now.max(*to),
            _ => self.ran.push((now, now)),
        }
        self.ran.drain(..self.ran.len().saturating_sub(TIMES));
        self.seen = (at, now);
    }

    /// What was done since a time could not be written down: it is as if QuickRest had not run.
    fn lost(&mut self, since: i64) {
        let now = self.seen.1;
        self.ran.retain(|(from, _)| *from < since);
        if let Some((_, to)) = self.ran.last_mut() {
            *to = (since - 1).min(*to);
        }
        self.ran.push((now, now));
    }
}

// ---------------------------
//   Made
// ---------------------------
/// What a plan remembers of the snapshots that it made here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    /// Since when, in milliseconds: those from before may be of anybody, and are taken as they are.
    since: i64,
    /// When each of them was made, in nanoseconds.
    times: Vec<i64>,
    /// Whether the last retention found others, and waits: who saves the plan then takes them for its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    told: bool,
}

// ---------------------------
//   Made impl
// ---------------------------
impl Made {
    /// What is remembered of a plan; None before its first backup here. Blocking.
    fn of(history: &History, plan: &str) -> Option<Self> {
        let kept = history.get_meta(&format!("{MADE}{plan}")).ok().flatten()?;
        serde_json::from_str(&kept).ok()
    }

    /// Write it down. Blocking.
    fn keep(&self, history: &History, plan: &str) -> rusqlite::Result<()> {
        history.set_meta(&format!("{MADE}{plan}"), &json!(self).to_string())
    }

    /// One more, of a backup that began then.
    fn add(&mut self, made: i64, began: i64) {
        if self.since == 0 {
            self.since = began;
        }
        if !self.times.contains(&made) {
            self.times.push(made);
        }
        let more = self.times.len().saturating_sub(KEPT);
        if let Some(last) = self.times.drain(..more).next_back() {
            self.since = self.since.max(last / 1_000_000);
        }
    }

    /// Whether a snapshot of a time is another one than its own, made since then.
    fn is_other(&self, at: Timestamp) -> bool {
        at.as_millisecond() > self.since && exactly(at).is_none_or(|made| !self.times.contains(&made))
    }
}

// ---------------------------
//   made_here
// ---------------------------
/// When each of the last snapshots of a plan was made here, in nanoseconds, in the order they were made in. Blocking.
pub fn made_here(history: &History, plan: &str) -> Vec<i64> {
    Made::of(history, plan).map(|made| made.times).unwrap_or_default()
}

// ---------------------------
//   Known
// ---------------------------
/// What is known of the snapshots of a plan: which of them were made here, and when one that is not among them was made
/// by somebody else.
#[derive(Debug, Clone, Default)]
pub struct Known {
    /// Those that were made here.
    made: Made,
    /// From when to when QuickRest ran here.
    ran: Vec<(i64, i64)>,
    /// From when to when each backup of the plan ran of which nobody knows what it made, in seconds: one that was cut
    /// short, that did not end well or that was tried again may have left a snapshot, and not have said so.
    unsure: Vec<(f64, f64)>,
}

// ---------------------------
//   Known impl
// ---------------------------
impl Known {
    /// Whether somebody else made a snapshot of the plan.
    pub fn is_elsewhere(&self, snapshot: &Value) -> bool {
        let Some(at) = made_at(snapshot) else { return false };
        let ran = |(from, to): &(i64, i64)| (*from..=*to).contains(&at.as_millisecond());
        #[allow(clippy::cast_precision_loss)]
        let second = at.as_millisecond() as f64 / 1000.0;
        // A start is written down just before restic's, maybe in the same millisecond.
        let unsure = |(from, to): &(f64, f64)| *from - 0.001 <= second && second <= *to;
        self.made.is_other(at) && self.ran.iter().any(ran) && !self.unsure.iter().any(unsure)
    }
}

impl Engine {
    /// QuickRest runs here still. The scheduler says it each minute, for a time in which the machine slept, or of which
    /// it has forgotten all, to be told from one in which it ran.
    pub fn runs_here(&self) {
        lock(&self.here).look(Instant::now(), now_millis());
    }

    /// Write down until when it ran here. Blocking.
    fn keep_here(here: &Mutex<Here>, history: &History) -> rusqlite::Result<()> {
        let ran = {
            let mut here = lock(here);
            here.look(Instant::now(), now_millis());
            json!(here.ran).to_string()
        };
        history.set_meta(RAN, &ran)
    }

    /// QuickRest stops: until now it ran here.
    pub(super) async fn ran_here(&self) {
        let (here, history) = (Arc::clone(&self.here), Arc::clone(&self.history));
        let _ = tokio::task::spawn_blocking(move || Self::keep_here(&here, &history)).await;
    }

    /// The history of an earlier day was brought back: what was done since then is not in it.
    pub async fn history_replaced(&self) {
        let (here, history) = (Arc::clone(&self.here), Arc::clone(&self.history));
        let again = move || *lock(&here) = Here::of(&history);
        let _ = tokio::task::spawn_blocking(again).await;
    }

    /// Remember the snapshot that a try of a backup has just made; ended well, and with no word of one, all that there
    /// are now are taken as they are.
    pub(super) async fn remember_made(&self, op: &Operation, plan: &Plan, ended_well: bool) {
        let (made, began) = {
            let state = lock(&op.state);
            (state.made, state.row.started)
        };
        if made.is_none() && !ended_well {
            return;
        }
        let now = now_millis();
        // A wall clock in milliseconds fits an i64.
        #[allow(clippy::cast_possible_truncation)]
        let began = began.map_or(now, |began| (began * 1000.0).floor() as i64);
        let copies: Vec<String> = plan.replicas.iter().map(|copy| copy.id.clone()).collect();
        let (here, history, plan) = (Arc::clone(&self.here), Arc::clone(&self.history), plan.id.clone());
        if let Some(made) = made {
            self.remember_put(PUT, &op.repo, made).await;
        }
        let keep = move || {
            let mut known = Made::of(&history, &plan).unwrap_or_default();
            match made {
                Some(made) => known.add(made, began),
                None => known.since = now,
            }
            // What cannot be written down now is by the next backup: until then a copy looks as it did.
            let _ = crate::copies::made(&history, &plan, &copies, made.unwrap_or(now * 1_000_000));
            let kept = known.keep(&history, &plan).and_then(|()| Self::keep_here(&here, &history));
            if kept.is_err() {
                lock(&here).lost(began);
            }
        };
        let _ = tokio::task::spawn_blocking(keep).await;
    }

    /// When the last snapshot of a plan was made, in nanoseconds; now, when nobody knows.
    pub(super) async fn made_last(&self, plan: &Plan) -> i64 {
        let (history, plan) = (Arc::clone(&self.history), plan.id.clone());
        let last = tokio::task::spawn_blocking(move || made_here(&history, &plan).last().copied()).await;
        last.ok().flatten().unwrap_or(now_millis() * 1_000_000)
    }

    /// Whether a copy lacks one snapshot of its plan and no more, the one made at a time (made_last).
    pub(super) async fn lacks_one(&self, plan: &Plan, copy: &str, last: i64) -> bool {
        let (history, plan, copy) = (Arc::clone(&self.history), plan.id.clone(), copy.to_string());
        let lacks = move || crate::copies::lacks_one(&history, &plan, &copy, last);
        tokio::task::spawn_blocking(lacks).await.unwrap_or(false)
    }

    /// Remember that a copy has every snapshot of its plan, up to the one made at a time (made_last).
    pub(super) async fn remember_copied(&self, plan: &Plan, copy: &str, upto: i64) {
        let (history, plan, repo) = (Arc::clone(&self.history), plan.id.clone(), copy.to_string());
        let keep = move || {
            let made = made_here(&history, &plan);
            let _ = crate::copies::copied(&history, &repo, upto, &made);
            made.contains(&upto)
        };
        if tokio::task::spawn_blocking(keep).await.unwrap_or(false) {
            self.remember_put(PUT, copy, upto).await;
        }
    }

    /// What is known of the snapshots of a plan, for one of its operations or for the list of them; None before its
    /// first backup here, when nobody can tell.
    pub async fn known(&self, plan: &str, op: Option<&Operation>) -> Option<Known> {
        self.runs_here();
        let ran = lock(&self.here).ran.clone();
        let now = history::now();
        // A backup that is under way may have made one just now; the one that asks has written its own down, but for
        // what it made at another try.
        let under_way = |one: &Arc<Operation>| {
            let state = lock(&one.state);
            let of_it = one.kind == BACKUP && one.plan.as_deref() == Some(plan);
            let sure = state.row.attempt == 1 && op.is_some_and(|op| op.id == one.id);
            state.row.started.filter(|_| of_it && !sure).map(|from| (from, now))
        };
        let mut unsure: Vec<(f64, f64)> = lock(&self.active).values().filter_map(under_way).collect();
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        let read = move || {
            let made = Made::of(&history, &plan)?;
            #[allow(clippy::cast_precision_loss)]
            let since = made.since as f64 / 1000.0;
            unsure.extend(history.unsure_backups(&plan, since).unwrap_or_default());
            Some(Known { made, ran, unsure })
        };
        tokio::task::spawn_blocking(read).await.ok().flatten()
    }

    /// The snapshots of a plan in a repository that somebody else made, in words; each of the last ones goes in the log.
    pub(super) async fn made_elsewhere(&self, op: &Operation, plan: &Plan, target: &Target) -> Option<String> {
        let known = self.known(&plan.id, Some(op)).await?;
        let asked = ["snapshots", "--no-lock", &format!("--tag={}", plan.tag())];
        let listed = self.restic.json(target, &asked, &op.cancel).await.ok()?;
        let all = listed.as_array().into_iter().flatten();
        let mut others: Vec<&Value> = all.filter(|one| known.is_elsewhere(one)).collect();
        others.sort_by_cached_key(|one| newest_first(one));
        let mut made = known.made;
        if made.told == others.is_empty() {
            made.told = !others.is_empty();
            let (history, id, made) = (Arc::clone(&self.history), plan.id.clone(), made.clone());
            let _ = tokio::task::spawn_blocking(move || made.keep(&history, &id)).await;
        }
        let when = |one: &Value| made_at(one).map(|at| local_time(at.as_second())).unwrap_or_default();
        let whose = |one: &Value| one["hostname"].as_str().unwrap_or("?").to_string();
        for one in others.iter().take(NAMED) {
            let id: String = one["id"].as_str().unwrap_or_default().chars().take(8).collect();
            let files = one["summary"]["total_files_processed"].as_u64();
            let files = files.map_or_else(String::new, |files| format!(", {files} files"));
            let line = format!("Not made here: {id} of {}, by {}{files}", when(one), whose(one));
            self.log(op, &line, crate::consts::SOURCE_QUICKREST);
        }
        let last = others.first()?;
        let were = if others.len() == 1 { "was" } else { "were" };
        Some(format!(
            "{} of the snapshots since {} {were} not made here, the last one on {} by {}",
            others.len(),
            local_time(made.since / 1000),
            when(last),
            whose(last)
        ))
    }

    /// A plan was saved by somebody. When its last retention waited for the snapshots of somebody else, they are taken as
    /// they are from now on.
    pub async fn accept_elsewhere(&self, plan: &str) {
        self.take_as_they_are(plan, true).await;
    }

    /// All the snapshots that a plan has now are taken as they are; or only when its retention waits for some (waits).
    pub(super) async fn take_as_they_are(&self, plan: &str, waits: bool) {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        let take = move || -> rusqlite::Result<()> {
            let Some(made) = Made::of(&history, &plan).filter(|made| made.told || !waits) else {
                return Ok(());
            };
            let taken = Made {
                since: now_millis(),
                told: false,
                ..made
            };
            taken.keep(&history, &plan)
        };
        let _ = tokio::task::spawn_blocking(take).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A time, so many seconds ago.
    fn ago(seconds: i64) -> Timestamp {
        Timestamp::from_millisecond(now_millis() - seconds * 1000).unwrap()
    }

    /// A snapshot of a time.
    fn snapshot(at: Timestamp) -> Value {
        json!({"id": "a".repeat(64), "time": at.to_string()})
    }

    /// Those made here since it is remembered are its own, whatever their ID is now; those from before, and those dated
    /// later than now, are of nobody that one can tell.
    #[test]
    fn who_made_a_snapshot() {
        let (first, second, began) = (ago(1000), ago(500), ago(1001).as_millisecond());
        let mut made = Made::default();
        for at in [first, second, second] {
            made.add(exactly(at).unwrap(), began);
        }
        assert_eq!((made.since, made.times.len()), (began, 2));
        let next = second.checked_add(jiff::SignedDuration::from_nanos(1)).unwrap();
        let known = Known {
            made,
            ran: vec![(0, now_millis())],
            ..Known::default()
        };
        for (at, elsewhere) in [
            (first, false),
            (second, false),
            (next, true),
            (ago(700), true),
            (ago(2000), false),
            (ago(-90_000), false),
        ] {
            assert_eq!(known.is_elsewhere(&snapshot(at)), elsewhere, "{at}");
        }
        assert!(!known.is_elsewhere(&json!({"time": "?"})));
    }

    /// The last ones alone are remembered, and nothing is said of what was made before them.
    #[test]
    fn the_last_ones_are_remembered() {
        let mut made = Made::default();
        let (dropped, last) = (ago(900), ago(800));
        made.add(exactly(dropped).unwrap(), ago(1000).as_millisecond());
        for n in 0..i64::try_from(KEPT).unwrap() {
            made.add(exactly(last).unwrap() + n, 0);
        }
        assert_eq!((made.times.len(), made.since), (KEPT, dropped.as_millisecond()));
        assert!(!made.is_other(ago(901)) && made.is_other(ago(850)));
    }

    /// One that was made while QuickRest did not run here, or while a backup ran of which nobody knows what it made, may
    /// be its own.
    #[test]
    fn what_may_be_its_own() {
        let mut made = Made::default();
        made.add(exactly(ago(1000)).unwrap(), ago(1001).as_millisecond());
        let ran = [(1100, 800), (600, 0)].map(|(from, to)| (ago(from).as_millisecond(), ago(to).as_millisecond()));
        #[allow(clippy::cast_precision_loss)]
        let unsure = vec![(ago(400).as_second() as f64, ago(300).as_second() as f64)];
        let known = Known {
            made,
            ran: ran.to_vec(),
            unsure,
        };
        for (at, elsewhere) in [
            (850, true),
            (700, false),
            (550, true),
            (390, false),
            (305, false),
            (200, true),
        ] {
            assert_eq!(known.is_elsewhere(&snapshot(ago(at))), elsewhere, "{at}");
        }
    }

    /// One time goes on while both clocks agree, and after a stop of a moment; another begins after a sleep, a longer
    /// stop, or a clock that was put right.
    #[test]
    fn when_it_ran_here() {
        let (start, now) = (Instant::now(), now_millis());
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut here = Here {
            ran: vec![(now - 9_000_000, now - JUMP / 2)],
            seen: (start, now - JUMP / 2),
        };
        here.look(start, now);
        assert_eq!(here.ran, [(now - 9_000_000, now)], "started again at once");
        // Two clocks are never quite the same.
        here.look(at(3600), now + 3_600_000 + JUMP / 4);
        here.look(at(3610), now + 3_610_000);
        assert_eq!(here.ran, [(now - 9_000_000, now + 3_610_000)]);
        // An hour of sleep, of which the clock that only goes on knows nothing.
        here.look(at(3670), now + 7_270_000);
        // The clock was an hour ahead.
        here.look(at(3730), now + 3_730_000);
        here.look(at(3790), now + 3_790_000);
        let times = [(-9_000_000, 3_610_000), (7_270_000, 7_270_000), (3_730_000, 3_790_000)];
        assert_eq!(here.ran, times.map(|(from, to)| (now + from, now + to)));
        // What could not be written down is as if it had not run, from the start of the backup on.
        here.lost(now + 3_700_000);
        let times = [(-9_000_000, 3_610_000), (3_790_000, 3_790_000)];
        assert_eq!(here.ran, times.map(|(from, to)| (now + from, now + to)));
        for n in 1..=2 * TIMES {
            here.look(at(3790), now + 3_790_000 + 90_000 * i64::try_from(n).unwrap());
        }
        assert_eq!(here.ran.len(), TIMES);
    }
}
