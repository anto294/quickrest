//! The containers of a plan stand still while a backup reads their files, or a restore in place writes them.
//!
//! An app that writes while its files are read may leave half of what it wrote in the backup: a database in
//! files, as SQLite is, may not open again. So a plan can have its containers stopped, or paused, for as long
//! as that takes, and they are down for no longer than they have to:
//!
//! - nothing is stopped before the backup has its turn and the repository has answered: one that cannot be
//!   reached is tried for a quarter of an hour;
//! - they go on as soon as the files are read, before the retention and the copies, and between one try and
//!   the next. From a snapshot of the filesystem they are read later: they go on once it is taken;
//! - the first backup of some folders may last for days. It is made while they run, and another one follows at
//!   once, with them stopped, that has only to read what changed since;
//! - after containers_minutes they go on whatever is left to read, and the backup says so.
//!
//! What stands still is written in history.db before anything is stopped, and taken away once it goes on:
//! QuickRest may be killed or the machine turned off in the middle, and Docker does not start by itself what
//! somebody stopped. What is found there and belongs to nobody any more is started, at the start of QuickRest
//! and each minute until it runs (start_left).
//!
//! Two plans may have the same container: it goes on when the last of them has read.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::json;

use super::{
    CancellationToken, Engine, History, OpError, OpResult, Operation, Plan, SOURCE_QUICKREST, Target, Value, config, ended,
    lock, now_seconds,
};
use crate::containers::still::{Now, Standing, Went, go_on, ranks, settled, stand_still};
use crate::containers::{Container, Own, Told, runtime_name, writers};
use crate::restoring::Request;
use crate::text::clip;

/// The key of history.db's meta with the containers that stand still: a list of Standing.
const STILL: &str = "containers_still";
/// In what a backup is asked with: that it follows the first one, which was made while the containers ran.
const FOLLOWS: &str = "follows";
/// How many times one that does not start is tried by who stopped it, and how long after.
const TRIES: usize = 3;
const TRY_AFTER: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 3000 });
/// The longest time between two tries of one that was left, in minutes: it begins with one.
const SELDOM: u32 = 32;
/// For how long one that its daemon does not start is tried. Where nobody answers it is tried for as long as it
/// takes.
const GIVEN_UP: Duration = Duration::from_secs(86_400);
/// How many letters of the names and of the reasons are told.
const TOLD: usize = 1000;
/// A minute, of those that a plan gives its containers to stand still.
const MINUTE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 60_000 });

// ---------------------------
//   One
// ---------------------------
/// A container that stands still.
#[derive(Debug, Clone)]
struct One {
    /// What it is.
    what: Standing,
    /// The operations that it stands still for.
    by: BTreeSet<i64>,
    /// Why it did not start, once it was to; "" before.
    why: String,
    /// When it did not start for the first time once it was left, how many times since, and when it is tried again.
    failed: Option<(Instant, u32, Instant)>,
}

// ---------------------------
//   One impl
// ---------------------------
impl One {
    /// One that stands still for some operations.
    fn new(what: Standing, by: BTreeSet<i64>) -> Self {
        Self {
            what,
            by,
            why: String::new(),
            failed: None,
        }
    }
}

/// What tells a container from the others: its daemon and its ID.
type Key = (String, String);
/// Let in one at a time to what stops a container and starts it again.
type Gate = Arc<tokio::sync::Mutex<()>>;

// ---------------------------
//   Still
// ---------------------------
/// The containers that stand still.
#[derive(Default)]
pub struct Still {
    /// Each by its key.
    ones: Mutex<BTreeMap<Key, One>>,
    /// The gate of each that was ever stopped.
    gates: Mutex<HashMap<Key, Gate>>,
    /// Held by who writes them down, for what is written last to be what is.
    writing: tokio::sync::Mutex<()>,
    /// Held by who starts what was left.
    starting: tokio::sync::Mutex<()>,
}

// ---------------------------
//   Still impl
// ---------------------------
impl Still {
    /// What the last run left in history.db.
    pub fn of(history: &History) -> Self {
        let text = history.get_meta(STILL).ok().flatten().unwrap_or_default();
        let left: Vec<Standing> = serde_json::from_str(&text).unwrap_or_default();
        let ones = left
            .into_iter()
            .filter(Standing::is_sound)
            .map(|what| (what.key(), One::new(what, BTreeSet::new())));
        Self {
            ones: Mutex::new(ones.collect()),
            ..Self::default()
        }
    }

    /// The gate of a container.
    fn gate(&self, key: &Key) -> Gate {
        Arc::clone(lock(&self.gates).entry(key.clone()).or_default())
    }

    /// Whether a container stands still.
    fn has(&self, one: &Container) -> bool {
        lock(&self.ones).contains_key(&(one.runtime.to_string(), one.id.clone()))
    }

    /// Have a container that stands still already do so for an operation too; whether it does.
    fn join(&self, key: &Key, op: i64) -> bool {
        lock(&self.ones).get_mut(key).is_some_and(|one| {
            one.by.insert(op);
            true
        })
    }

    /// An operation has no need of it any more: what it is when nobody else has.
    fn leave(&self, key: &Key, op: i64) -> Option<Standing> {
        let mut ones = lock(&self.ones);
        let one = ones.get_mut(key)?;
        one.by.remove(&op);
        one.by.is_empty().then(|| one.what.clone())
    }

    /// What stands still, for history.db.
    fn all(&self) -> Vec<Standing> {
        lock(&self.ones).values().map(|one| one.what.clone()).collect()
    }
}

// ---------------------------
//   Containers
// ---------------------------
/// What became of the containers of its plan in an operation.
#[derive(Debug, Clone, Default)]
pub(super) struct Containers {
    /// Those that stood still for it, for its end to look how they are.
    stood: Vec<Standing>,
    /// Whether another backup of the plan is to follow at once, with them stopped: this one, the first of some
    /// folders, is made while they run.
    is_first: bool,
}

// ---------------------------
//   Stopped
// ---------------------------
/// What stands still for an operation.
pub(super) struct Stopped {
    /// Those that do, each with how many are to run before it.
    ones: Vec<Standing>,
    /// Whether they are paused; else they are stopped.
    paused: bool,
    /// Those that run on though they should not, and why, in words.
    pub(super) running: Vec<String>,
    /// Since when.
    since: Instant,
}

/// Some words one after the other, for the log and for the reason of a warning.
fn told<T: std::borrow::Borrow<str>>(words: &[T], between: &str) -> String {
    clip(&words.join(between), TOLD)
}

impl Engine {
    /// Whether the containers of a plan stand still while its files are read.
    pub(super) fn stands_still(plan: &Plan) -> bool {
        plan.containers_meanwhile != config::RUN && !plan.containers.is_empty()
    }

    /// The socket of a daemon.
    fn daemon(&self, runtime: &str) -> Result<PathBuf, String> {
        let sockets = self.store.sockets();
        let path = sockets.path(runtime).map(std::path::Path::to_path_buf);
        path.ok_or_else(|| format!("root wants {} not asked", runtime_name(runtime)))
    }

    /// Write down what stands still, for the next start of QuickRest.
    async fn write_still(&self) -> Result<(), String> {
        let _one = self.still.writing.lock().await;
        let (history, all) = (Arc::clone(&self.history), self.still.all());
        let written = tokio::task::spawn_blocking(move || {
            if all.is_empty() {
                history.delete_meta(STILL)
            } else {
                history.keep_meta(STILL, &json!(all).to_string())
            }
        });
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(err.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Whether the repository answers, with its key: one that does not is tried for a quarter of an hour,
    /// with the containers down for nothing.
    pub(super) async fn answers(&self, target: &Target, cancel: &CancellationToken) -> OpResult<()> {
        let args = ["cat", "--no-lock", "config"].map(str::to_string);
        let outcome = self.restic.run(target, &args, None, None, None, true, cancel).await?;
        ended(&outcome).map(|_| ())
    }

    /// Whether a backup is made while the containers of its plan run, though it says otherwise: some of its folders
    /// were in none yet, and to read all of them may last for days. Another one follows it then (follow_first).
    pub(super) async fn runs_at_first(&self, op: &Operation, plan: &Plan) -> bool {
        // That one stops them, and so does one that a restore waits for, which writes over the files next.
        if op.is_for_restore() || lock(&op.params)[FOLLOWS] == true {
            return false;
        }
        let silent = self.silent_in(plan).await;
        let paths: Vec<String> = plan.paths.iter().filter(|path| !silent.contains(path)).cloned().collect();
        let there = move || {
            paths
                .into_iter()
                .filter(|path| !crate::paths::nothing_at(path))
                .collect::<Vec<_>>()
        };
        let there = tokio::task::spawn_blocking(there).await.unwrap_or_default();
        if self.have_been_read(plan, &there).await {
            return false;
        }
        let text = "The first backup of these folders is made while the containers run, for it may last long: another one \
                    follows, with them stopped";
        self.log(op, text, SOURCE_QUICKREST);
        op.summary(|s| {
            s.insert("containers_next".into(), json!(true));
        });
        lock(&op.state).containers.is_first = true;
        true
    }

    /// Queue the backup that follows the first one of a plan, once.
    pub(super) async fn follow_first(self: &Arc<Self>, op: &Operation) {
        let is_first = std::mem::take(&mut lock(&op.state).containers.is_first);
        let Some(plan) = op.plan.as_deref().filter(|_| is_first) else {
            return;
        };
        // One refused, by a stop for example, is made at its hour.
        let _ = self.submit_with(plan, "auto", json!({FOLLOWS: true})).await;
    }

    /// Which containers are to stand still, and why some that should do not. over: their files are written over, and
    /// not read.
    fn chosen<'a>(
        &self,
        plan: &Plan,
        paths: &[String],
        (paused, over): (bool, bool),
        told: &'a Told,
    ) -> (Vec<&'a Container>, Vec<String>) {
        if self.store.sockets().no_stop {
            return (Vec::new(), vec!["root lets no plan stop one (STOP_CONTAINERS)".into()]);
        }
        let silent = told.runtimes.iter().filter(|(runtime, answer)| {
            let its = |name: &String| name.split_once(':').is_some_and(|(of, _)| of == **runtime);
            answer.state != "ok" && plan.containers.iter().any(its)
        });
        let mut why: Vec<String> = silent
            .map(|(runtime, answer)| format!("{} did not tell its containers: {}", runtime_name(runtime), answer.text))
            .collect();
        let its_network = match &told.own {
            Own::Unknown => {
                if why.is_empty() {
                    why.push("which of them is QuickRest's own cannot be told".into());
                }
                return (Vec::new(), why);
            }
            Own::None => "",
            Own::Known { network, .. } => network.as_deref().unwrap_or_default(),
        };
        // Those too that stand still for another plan, or did not start after the last backup; and one that somebody
        // paused, when its files are written over: it goes on one day with what it has in memory.
        let runs = |one: &Container| one.runs() || self.still.has(one) || over && one.state == "paused";
        let mut ones = writers(plan, paths, told, !paused, &runs);
        ones.retain(|one| {
            let refused = if one.is_called(its_network) {
                "QuickRest itself uses its network"
            } else if !paused && !one.ties.swarm.is_empty() {
                "it is of a swarm, which starts another one in its place"
            } else {
                return true;
            };
            why.push(format!("{}: {refused}", one.name));
            false
        });
        (ones, why)
    }

    /// Have the containers of a plan stand still for an operation, stopped or paused, those that may write to what it
    /// reads, or writes over (over, and paths as the plan writes them); one that cannot be stopped runs on, and is said.
    pub(super) async fn stand_still(
        &self,
        op: &Operation,
        plan: &Plan,
        paths: &[String],
        (paused, over): (bool, bool),
    ) -> Stopped {
        let mut stopped = Stopped {
            ones: Vec::new(),
            paused,
            running: Vec::new(),
            since: Instant::now(),
        };
        let Some(containers) = self.containers.get().cloned() else {
            return stopped;
        };
        op.phase("containers_stop");
        let mut seen = containers.look().await;
        containers.learn_networks(&mut seen).await;
        let (ones, why) = self.chosen(plan, paths, (paused, over), &seen);
        stopped.running = why;
        let (ranks, at) = (ranks(&ones), now_seconds());
        stopped.since = Instant::now();
        // Those that need others first: one that is stopped may still have something to write to a database.
        for rank in (0..=ranks.iter().copied().max().unwrap_or(0)).rev() {
            if op.cancel.is_cancelled() {
                break;
            }
            let of_it = ones.iter().zip(&ranks).filter(|(_, its)| **its == rank);
            let still = of_it.map(|(one, _)| Standing::new(one, paused, rank, at));
            let tried = join_all(still.map(|one| async {
                let result = self.stop_one(op, &one, over).await;
                (one, result)
            }));
            for (one, result) in tried.await {
                match result {
                    Ok(true) => stopped.ones.push(one),
                    Ok(false) => {}
                    Err(why) => stopped.running.push(format!("{}: {why}", one.name)),
                }
            }
        }
        lock(&op.state).containers.stood.clone_from(&stopped.ones);
        let names: Vec<&str> = stopped.ones.iter().map(|one| one.name.as_str()).collect();
        if !names.is_empty() {
            let what = if paused { "Paused" } else { "Stopped" };
            let text = format!("{what}, for their files not to change: {}", told(&names, ", "));
            self.log(op, &text, SOURCE_QUICKREST);
        }
        if !stopped.running.is_empty() {
            let what = if paused { "Not paused" } else { "Not stopped" };
            let text = format!("{what}: {}", told(&stopped.running, "; "));
            self.log(op, &text, SOURCE_QUICKREST);
        } else if names.is_empty() {
            let text = "No container is to be stopped: none that runs may write to these files";
            self.log(op, text, SOURCE_QUICKREST);
        }
        stopped
    }

    /// Have one container stand still for an operation; false when it does not run any more. One that is paused stands
    /// still for who reads its files; not for who writes them over (over), since it goes on with what it has in memory.
    async fn stop_one(&self, op: &Operation, one: &Standing, over: bool) -> Result<bool, String> {
        let key = one.key();
        let gate = self.still.gate(&key);
        let _gate = gate.lock().await;
        if over && lock(&self.still.ones).get(&key).is_some_and(|one| one.what.paused) {
            return Err("it is paused, for a backup that reads its files".into());
        }
        // For another plan, or since QuickRest was stopped in the middle.
        if self.still.join(&key, op.id) {
            return Ok(true);
        }
        let socket = self.daemon(&one.runtime)?;
        let now = match Now::of(&socket, &one.id).await? {
            Some(now) if now.runs && !now.paused => now,
            Some(now) if over && now.paused => return Err("somebody paused it".into()),
            _ => return Ok(false),
        };
        if now.is_removed && !one.paused {
            return Err("it is removed when it stops (--rm)".into());
        }
        let kept = One::new(one.clone(), BTreeSet::from([op.id]));
        lock(&self.still.ones).insert(key.clone(), kept);
        if let Err(why) = self.write_still().await {
            lock(&self.still.ones).remove(&key);
            return Err(format!("what is stopped cannot be written down: {why}"));
        }
        let Err(why) = stand_still(&socket, one, &now).await else {
            return Ok(true);
        };
        // It may have stopped all the same, or half of it: it goes on as the others do, and what is told is this.
        self.still.leave(&key, op.id);
        let _ = self.start_one(&key, one).await;
        Err(why)
    }

    /// Have one go on that nobody needs to stand still any more; its gate is held by who asks. One that does
    /// not start stays among those that stand still, for start_left.
    async fn start_one(&self, key: &Key, one: &Standing) -> Result<Went, String> {
        let mut tried = 1;
        let result = loop {
            let result = match self.daemon(&one.runtime) {
                Ok(socket) => go_on(&socket, one).await,
                Err(why) => Err(why),
            };
            if result.is_ok() || tried == TRIES {
                break result;
            }
            tried += 1;
            tokio::time::sleep(TRY_AFTER).await;
        };
        if let Err(why) = &result {
            if let Some(left) = lock(&self.still.ones).get_mut(key) {
                left.why.clone_from(why);
            }
            return result;
        }
        lock(&self.still.ones).remove(key);
        if let Err(why) = self.write_still().await {
            let text = format!("ERROR: that {} runs again cannot be written down: {why}", one.name);
            self.logs.add(SOURCE_QUICKREST, &text);
        }
        result
    }

    /// Stop the containers of a plan that may write where a restore puts files back in their place, when its backups have
    /// them stand still. Paused they would go on with what they had in memory, over the files of the backup: they are
    /// stopped. Nothing is written when one of them cannot be, or is paused already.
    pub(super) async fn still_for_restore(&self, op: &Operation, request: &Request, plan: &Plan) -> OpResult<Option<Stopped>> {
        if !Self::stands_still(plan) {
            return Ok(None);
        }
        let mut still = Some(self.stand_still(op, plan, &request.paths, (false, true)).await);
        let running = still.as_mut().map(|stopped| std::mem::take(&mut stopped.running));
        let Some(running) = running.filter(|running| !running.is_empty()) else {
            return Ok(still);
        };
        self.go_on(op, &mut still, false).await;
        Err(OpError::failed("containers_not_stopped", &told(&running, "; ")))
    }

    /// Have what stands still for an operation go on, and say so: early when its files are not all read yet. What did
    /// not stand still for all of it is a warning of the operation.
    pub(super) async fn go_on(&self, op: &Operation, still: &mut Option<Stopped>, early: bool) {
        let Some(stopped) = still.take() else { return };
        let mut ran = stopped.running;
        if !stopped.ones.is_empty() {
            if !early {
                op.phase("containers_start");
            }
            let last = stopped.ones.iter().map(|one| one.rank).max().unwrap_or(0);
            for rank in 0..=last {
                let of_it = stopped.ones.iter().filter(|one| one.rank == rank);
                let tried = join_all(of_it.map(|one| async move { (one, self.go_on_one(op, one, rank < last).await) }));
                for (one, result) in tried.await {
                    let name = &one.name;
                    match result {
                        Ok(Went::On) => {}
                        Ok(Went::Before) => ran.push(format!("{name}: somebody started it in the middle")),
                        Ok(Went::Gone) => self.log(op, &format!("{name} is not there any more"), SOURCE_QUICKREST),
                        Err(why) => {
                            let text = format!("ERROR: {name} does not start again, and is tried on each minute: {why}");
                            self.log(op, &text, SOURCE_QUICKREST);
                        }
                    }
                }
            }
            let seconds = stopped.since.elapsed().as_secs();
            let names: Vec<&str> = stopped.ones.iter().map(|one| one.name.as_str()).collect();
            let what = if stopped.paused { "Paused" } else { "Stopped" };
            self.log(
                op,
                &format!("{what} for {seconds} s: {}", told(&names, ", ")),
                SOURCE_QUICKREST,
            );
            let key = if stopped.paused {
                "containers_paused"
            } else {
                "containers_stopped"
            };
            op.summary(|s| {
                let before = s.get("containers_seconds").and_then(Value::as_u64).unwrap_or(0);
                s.insert("containers_seconds".into(), json!(before + seconds));
                s.insert(key.into(), json!(names));
            });
        }
        if !ran.is_empty() {
            op.warn("containers_ran", &told(&ran, "; "));
        }
    }

    /// Have one go on that stood still for an operation, unless another one needs it so. Others are to find it well,
    /// when some are started after it.
    async fn go_on_one(&self, op: &Operation, one: &Standing, is_needed: bool) -> Result<Went, String> {
        let key = one.key();
        let gate = self.still.gate(&key);
        let _gate = gate.lock().await;
        let Some(what) = self.still.leave(&key, op.id) else {
            return Ok(Went::On);
        };
        let went = self.start_one(&key, &what).await?;
        if is_needed
            && went == Went::On
            && let Ok(socket) = self.daemon(&one.runtime)
        {
            tokio::select! {
                () = settled(&socket, &one.id) => {}
                () = op.cancel.cancelled() => {}
            }
        }
        Ok(went)
    }

    /// Which of the containers that stood still for an operation do not run at its end, and why, in words: those that
    /// did not start, and those that ended by themselves since. None when all is well.
    pub(super) async fn who_is_down(&self, op: &Operation) -> Option<String> {
        let stood = std::mem::take(&mut lock(&op.state).containers.stood);
        let looked = join_all(stood.iter().map(|one| async move {
            let left = lock(&self.still.ones)
                .get(&one.key())
                .map(|left| (left.why.clone(), left.by.is_empty()));
            match left {
                Some((why, true)) if !why.is_empty() => return Some(format!("{}: {why}", one.name)),
                // For another operation.
                Some(_) => return None,
                None => {}
            }
            let socket = self.daemon(&one.runtime).ok()?;
            let code = Now::of(&socket, &one.id).await.ok()??.failed()?;
            Some(format!(
                "{}: it ended with the code {code} after it was started again",
                one.name
            ))
        }));
        let down: Vec<String> = looked.await.into_iter().flatten().collect();
        (!down.is_empty()).then(|| told(&down, "; "))
    }

    /// Have what reads the files of a plan go to its end. What stands still for it goes on then, or when the time that
    /// the plan gives it is over.
    pub(super) async fn read_still<T>(
        &self,
        op: &Operation,
        plan: &Plan,
        still: &mut Option<Stopped>,
        reads: impl Future<Output = T>,
    ) -> T {
        let mut reads = std::pin::pin!(reads);
        let minutes = u64::try_from(plan.containers_minutes).unwrap_or(0);
        let some = still.as_ref().is_some_and(|stopped| !stopped.ones.is_empty());
        tokio::select! {
            read = &mut reads => {
                self.go_on(op, still, false).await;
                return read;
            }
            () = tokio::time::sleep(MINUTE * u32::try_from(minutes).unwrap_or(u32::MAX)), if some && minutes > 0 => {}
        }
        let text = format!("Not all of the files were read in {minutes} min: the containers went on");
        self.log(op, &text, SOURCE_QUICKREST);
        // What restic says is read meanwhile, or it would wait.
        let (read, ()) = tokio::join!(reads, self.go_on(op, still, true));
        op.warn("containers_early", &text);
        read
    }

    /// Start what stands still for nobody any more: left by a stop of QuickRest or of the machine in the middle, by a
    /// fault of its own, or for it did not start when it should have. Asked at the start and each minute.
    pub async fn start_left(&self) {
        let Ok(_one) = self.still.starting.try_lock() else { return };
        let now = Instant::now();
        let mut left: Vec<Standing> = {
            let active = lock(&self.active);
            let mut ones = lock(&self.still.ones);
            for one in ones.values_mut() {
                one.by.retain(|op| active.contains_key(op));
            }
            let is_due = |one: &&One| one.by.is_empty() && one.failed.is_none_or(|(_, _, again)| again <= now);
            ones.values().filter(is_due).map(|one| one.what.clone()).collect()
        };
        left.sort_by_key(|one| one.rank);
        let mut given_up = false;
        for one in left {
            let (key, name) = (one.key(), &one.name);
            let gate = self.still.gate(&key);
            let _gate = gate.lock().await;
            // Taken meanwhile by a backup, or started.
            if lock(&self.still.ones).get(&key).is_none_or(|one| !one.by.is_empty()) {
                continue;
            }
            let went = self.start_one(&key, &one).await;
            let text = match went {
                Ok(Went::On) => format!("{name} had been stopped for its files to be read, and was left so: it runs again"),
                Ok(Went::Before) => format!("{name} had been stopped for its files to be read: it runs already"),
                Ok(Went::Gone) => format!("{name} had been stopped for its files to be read: it is not there any more"),
                Err(why) => {
                    let Some(text) = self.failed_again(&key, name, &why) else {
                        continue;
                    };
                    given_up |= lock(&self.still.ones).get(&key).is_none();
                    text
                }
            };
            self.logs.add(SOURCE_QUICKREST, &text);
        }
        // Not each minute, when there is nothing to say.
        if given_up && let Err(why) = self.write_still().await {
            let text = format!("ERROR: which containers stand still cannot be written down: {why}");
            self.logs.add(SOURCE_QUICKREST, &text);
        }
    }

    /// Note that one that was left did not start, and when it is tried again; what is to be said of it, the first time
    /// and when it is given up.
    fn failed_again(&self, key: &Key, name: &str, why: &str) -> Option<String> {
        let answers = self.store.sockets().answers(&key.0);
        let mut ones = lock(&self.still.ones);
        let one = ones.get_mut(key)?;
        let now = Instant::now();
        let (first, times, _) = one.failed.unwrap_or((now, 0, now));
        if answers && now.duration_since(first) > GIVEN_UP {
            ones.remove(key);
            return Some(format!(
                "ERROR: {name} does not start again, and is not tried any more: {why}"
            ));
        }
        let minutes = 1_u32.checked_shl(times).unwrap_or(SELDOM).min(SELDOM);
        one.failed = Some((first, times + 1, now + MINUTE * minutes));
        (times == 0).then(|| format!("ERROR: {name} does not start again, and is tried on: {why}"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{run, setup};
    use super::super::{BACKUP, CONTAINERS_DOWN, FAILED, RESTORE, SUCCESS, WARNING};
    use super::*;
    use crate::containers::daemon::tests::Fake;
    use crate::containers::tests::told as listed;
    use crate::containers::{Containers, Here, Sockets};
    use crate::disks::Watch;
    use crate::procs::LogBuffer;
    use std::path::Path;

    /// A machine with two containers of the project cloud, that write how they are in the folder of a plan, and with one
    /// that is of no plan.
    struct Cloud {
        /// Its files.
        dir: tempfile::TempDir,
        /// The engine.
        engine: Arc<Engine>,
        /// The repository and the plan.
        repo: String,
        plan: String,
        /// The daemon.
        fake: Fake,
    }

    impl Cloud {
        /// With a plan that has been backed up once, and has them stand still from now on.
        async fn new(meanwhile: &str) -> Self {
            let cloud = Self::unread(meanwhile).await;
            cloud
                .engine
                .store
                .save_plan(Some(&cloud.plan), &cloud.with(&json!({"containers_meanwhile": "run"})))
                .await
                .unwrap();
            assert_eq!(cloud.backup().await.status(), SUCCESS);
            cloud.change(&json!({"containers_meanwhile": meanwhile})).await;
            cloud
        }

        /// With a plan that was never backed up.
        async fn unread(meanwhile: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (engine, repo, plan) = setup(dir.path()).await;
            let docs = dir.path().join("data/docs");
            let at = docs.to_string_lossy().into_owned();
            let one = |last: char, name: &str, project: &str, after: &str| {
                let mut one = listed(last, name, "nginx", project, &[("bind", "", at.as_str(), "/x", true)]);
                one["Labels"]["com.docker.compose.service"] = json!(name);
                one["Labels"]["com.docker.compose.depends_on"] = json!(after);
                one
            };
            let list = json!([
                one('a', "app", "cloud", "db:service_started:false"),
                one('b', "db", "cloud", ""),
                one('c', "other", "", "")
            ]);
            let fake = Fake::start(dir.path(), "docker.sock", list);
            fake.set(|answers| {
                answers.acts = Some(docs);
                for name in ["app", "db", "other"] {
                    answers.is_now(name, "running");
                }
            });
            engine.store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
            engine.set_containers(looker(&engine, dir.path()));
            let cloud = Self {
                dir,
                engine,
                repo,
                plan,
                fake,
            };
            let docs = cloud.dir.path().join("data/docs");
            let document =
                json!({"paths": [docs], "containers": ["docker:cloud/*"], "containers_meanwhile": meanwhile, "retries": 0});
            cloud.change(&document).await;
            cloud
        }

        /// The plan's document with some changes.
        fn with(&self, changes: &Value) -> Value {
            let config = self.engine.store.config();
            let mut document = serde_json::to_value(config.plan(&self.plan).unwrap()).unwrap();
            document.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
            document
        }

        /// Change the plan.
        async fn change(&self, changes: &Value) {
            self.engine
                .store
                .save_plan(Some(&self.plan), &self.with(changes))
                .await
                .unwrap();
        }

        /// A backup of it, to its end; what the daemon did before is forgotten.
        async fn backup(&self) -> Arc<Operation> {
            self.fake.done();
            run(&self.engine, BACKUP, &self.repo, Some(&self.plan), Value::Null).await
        }

        /// A backup of it under way.
        async fn begin(&self) -> Arc<Operation> {
            self.fake.done();
            self.engine
                .submit(BACKUP, &self.repo, Some(&self.plan), "manual", Value::Null)
                .await
                .unwrap()
        }

        /// A backup of another plan of the same files under way, held in the middle, with this container of its own
        /// that stands still.
        async fn other_reads(&self, container: &str, meanwhile: &str) -> Arc<Operation> {
            let other =
                json!({"name": "Other", "path": "other", "containers": [container], "containers_meanwhile": meanwhile});
            let store = &self.engine.store;
            let other = store.save_plan(None, &self.with(&other)).await.unwrap().id;
            let target = store.target(store.config().repo(&other).unwrap(), None).unwrap();
            let (args, cancel) = (["init".to_string()], CancellationToken::new());
            let init = self.engine.restic.run(&target, &args, None, None, None, false, &cancel);
            assert_eq!(init.await.unwrap().exit_code, 0);
            // The first one is made while they run.
            run(&self.engine, BACKUP, &other, Some(&other), Value::Null).await;
            self.until_idle().await;
            self.restic("held-in", Some("/other"));
            let made = self.engine.submit(BACKUP, &other, Some(&other), "manual", Value::Null);
            made.await.unwrap()
        }

        /// How a container was when its files were read, as the snapshot of a backup has it.
        fn was(&self, op: &Operation, name: &str) -> String {
            let repo = self.engine.store.config().repo(&self.repo).unwrap().url.clone();
            self.was_in(&repo, op, name)
        }

        /// The same, in the repository at a path.
        fn was_in(&self, repo: &str, op: &Operation, name: &str) -> String {
            let snapshot = op.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
            let file = self.dir.path().join("data/docs").join(name);
            let kept = Path::new(repo)
                .join("data")
                .join(snapshot)
                .join(file.strip_prefix("/").unwrap());
            std::fs::read_to_string(kept).unwrap()
        }

        /// Wait until no operation is left.
        async fn until_idle(&self) {
            for _ in 0..1000 {
                if self.engine.active_count() == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("some operation does not end");
        }

        /// How a container is now.
        fn is(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.path().join("data/docs").join(name)).unwrap()
        }

        /// Wait for a container to be so.
        async fn until(&self, name: &str, state: &str) {
            for _ in 0..500 {
                if self.is(name) == state {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{name} is {}", self.is(name));
        }

        /// What history.db has of those that stand still.
        fn kept(&self) -> Option<Vec<String>> {
            let text = self.engine.history.get_meta(STILL).unwrap()?;
            let all: Vec<Standing> = serde_json::from_str(&text).unwrap();
            Some(all.into_iter().map(|one| one.name).collect())
        }

        /// Have the made-up restic do something, or no more.
        fn restic(&self, file: &str, text: Option<&str>) {
            let at = self.dir.path().join(file);
            match text {
                Some(text) => std::fs::write(at, text).unwrap(),
                None => std::fs::remove_file(at).unwrap(),
            }
        }
    }

    /// Who looks at the containers for an engine.
    fn looker(engine: &Engine, dir: &Path) -> Arc<Containers> {
        let disks = Arc::new(Watch::new(crate::disks::tests::paths_in(dir)));
        Arc::new(Containers::new(Arc::clone(&engine.store), disks, Here::Machine))
    }

    /// The status, the code and the reason of an operation.
    fn ended_as(op: &Operation) -> (String, String, String) {
        let told = op.with_log();
        let text = |key: &str| told[key].as_str().unwrap_or_default().to_string();
        (text("status"), text("error_code"), text("error"))
    }

    /// The containers of a plan are stopped just before their files are read, those that need others first, and
    /// started again in the other order as soon as they are, before the copies; the others are left alone.
    #[tokio::test]
    async fn the_files_are_read_while_the_containers_stand_still() {
        for (meanwhile, state) in [("stop", "exited"), ("pause", "paused")] {
            let cloud = Cloud::new(meanwhile).await;
            let far = crate::store::tests::local_storage(&cloud.engine.store, cloud.dir.path(), "far").await;
            cloud.change(&json!({"replicas": [{"storage": far, "path": "copy"}]})).await;
            let op = cloud.backup().await;
            let done = cloud.fake.done();
            let (stop, start) = if meanwhile == "stop" {
                ("stop", "start")
            } else {
                ("pause", "unpause")
            };
            assert_eq!(
                done,
                [
                    format!("{stop} app"),
                    format!("{stop} db"),
                    format!("{start} db"),
                    format!("{start} app")
                ]
            );
            assert_eq!(
                (cloud.was(&op, "app").as_str(), cloud.was(&op, "db").as_str()),
                (state, state)
            );
            assert_eq!(cloud.was(&op, "other"), "running");
            assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("running", "running"));
            let told = op.with_log();
            let summary = &told["summary"];
            let key = if meanwhile == "stop" {
                "containers_stopped"
            } else {
                "containers_paused"
            };
            assert_eq!(summary[key], json!(["app", "db"]), "{told}");
            let seconds = summary["containers_seconds"].as_u64().unwrap();
            let log = told["log"].to_string();
            let (went, copying) = (log.find(&format!(" for {seconds} s: app, db")), log.find("Copying to"));
            assert!(went.is_some() && copying.is_some() && went < copying, "{log}");
            assert_eq!(cloud.kept(), None);
        }
    }

    /// The first backup of a plan may last for days: it is made while its containers run, and the one that follows at
    /// once has them stopped. So it is with a folder added later, and never twice in a row.
    #[tokio::test]
    async fn the_first_backup_stops_nothing_and_another_one_follows() {
        for hook in [false, true] {
            let cloud = Cloud::unread("stop").await;
            if hook {
                let hooks = cloud.dir.path().join("hooks");
                std::fs::set_permissions(&hooks, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
                crate::procs::tests::program(&hooks.join("after.sh"), "#!/bin/sh\n");
                cloud.change(&json!({"hooks": {"after": "after.sh"}})).await;
            }
            let first = cloud.backup().await;
            assert_eq!(
                (first.status().as_str(), cloud.was(&first, "app").as_str()),
                (SUCCESS, "running")
            );
            assert_eq!(first.row().summary.unwrap()["containers_next"], true);
            cloud.until_idle().await;
            assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"], "{hook}");
            let next = cloud
                .engine
                .history
                .last(BACKUP, Some(&cloud.plan), None, &[SUCCESS])
                .unwrap()
                .unwrap();
            assert_eq!((next.id > first.id, next.row.trigger.as_str()), (true, "auto"));
            assert_eq!(next.row.summary.as_ref().unwrap()["containers_stopped"], json!(["app", "db"]));
            // From then on it is stopped at once, and none follows.
            let op = cloud.backup().await;
            cloud.until_idle().await;
            assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"]);
            assert!(op.row().summary.unwrap().get("containers_next").is_none());
            // One more folder; one that is not there says nothing.
            let at = |name: &str| cloud.dir.path().join("data").join(name).to_string_lossy().into_owned();
            cloud.change(&json!({"paths": [at("docs"), at("gone")]})).await;
            let op = cloud.backup().await;
            assert!(
                op.row().summary.unwrap().get("containers_next").is_none(),
                "{:?}",
                op.with_log()
            );
            std::fs::create_dir_all(at("gone")).unwrap();
            std::fs::write(at("gone/b.txt"), "x").unwrap();
            let op = cloud.backup().await;
            assert_eq!(op.row().summary.unwrap()["containers_next"], true);
            cloud.until_idle().await;
            // A part of what was read has been read too.
            std::fs::create_dir_all(at("docs/in")).unwrap();
            std::fs::write(at("docs/in/c.txt"), "x").unwrap();
            cloud.change(&json!({"paths": [at("docs/in")]})).await;
            let op = cloud.backup().await;
            assert!(
                op.row().summary.unwrap().get("containers_next").is_none(),
                "{:?}",
                op.with_log()
            );
        }
    }

    /// What cannot be stopped runs on, and the backup is made all the same and says it.
    #[tokio::test]
    async fn what_cannot_be_stopped_is_told() {
        let cloud = Cloud::new("stop").await;
        cloud.fake.set(|answers| {
            answers
                .whole
                .insert("app".into(), json!({"HostConfig": {"AutoRemove": true}}));
            answers.cannot.insert("stop db".into(), "device or resource busy".into());
        });
        let op = cloud.backup().await;
        let words = "app: it is removed when it stops (--rm); db: device or resource busy";
        assert_eq!(ended_as(&op), (WARNING.into(), "containers_ran".into(), words.into()));
        assert!(op.row().summary.unwrap()["snapshot_id"].is_string());
        assert_eq!(
            (cloud.is("app").as_str(), cloud.is("db").as_str(), cloud.kept()),
            ("running", "running", None)
        );
        // One that is removed when it stops can be paused.
        cloud.change(&json!({"containers_meanwhile": "pause"})).await;
        assert_eq!(cloud.backup().await.status(), SUCCESS);
        cloud.change(&json!({"containers_meanwhile": "stop"})).await;
        // Of a swarm another one would be started in its place.
        cloud.fake.set(|answers| {
            answers.whole.clear();
            answers.cannot.clear();
            for one in answers.list.as_array_mut().unwrap() {
                one["Labels"]["com.docker.swarm.service.name"] = one["Names"][0].as_str().unwrap()[1..].into();
            }
        });
        let op = cloud.backup().await;
        assert_eq!(ended_as(&op).1, "containers_ran");
        assert!(ended_as(&op).2.contains("app: it is of a swarm"), "{:?}", ended_as(&op));
        assert!(cloud.fake.done().is_empty());
        // Nobody answers: the backup is made all the same.
        cloud.fake.set(|answers| answers.refuses = Some(500));
        let op = cloud.backup().await;
        assert!(
            op.with_log()["log"]
                .to_string()
                .contains("Docker did not tell its containers: not today")
        );
        assert!(op.row().summary.unwrap()["snapshot_id"].is_string());
    }

    /// Root says whether a plan may have a container stopped: with STOP_CONTAINERS=false the page cannot ask for it, and
    /// a plan that did before is backed up while they run.
    #[tokio::test]
    async fn root_may_forbid_it() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
        let app = listed('a', "app", "nginx", "", &[("bind", "", docs.as_str(), "/x", true)]);
        let fake = Fake::start(dir.path(), "docker.sock", json!([app]));
        fake.set(|answers| answers.acts = Some(dir.path().join("data/docs")));
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["containers"] = json!(["docker:app"]);
        document["containers_meanwhile"] = json!("stop");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let env = |name: &str, value: &str| (name.to_string(), value.to_string());
        let env = [
            env("DOCKER_SOCKET", &fake.socket.to_string_lossy()),
            env("STOP_CONTAINERS", "false"),
        ];
        engine
            .store
            .set_sockets(Sockets::from_env(&env.into_iter().collect()).unwrap());
        engine.set_containers(looker(&engine, dir.path()));
        for _ in 0..2 {
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            assert!(op.row().summary.unwrap()["snapshot_id"].is_string());
            while engine.active_count() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let last = engine.history.last(BACKUP, Some(&plan), None, &[WARNING]).unwrap().unwrap();
        assert_eq!(
            last.row.error.as_deref(),
            Some("root lets no plan stop one (STOP_CONTAINERS)")
        );
        assert!(fake.done().is_empty());
        let refused = engine.store.save_plan(Some(&plan), &document).await.unwrap_err();
        assert!(format!("{refused:?}").contains("containers_stop_off"), "{refused:?}");
        document["containers_meanwhile"] = json!("run");
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
    }

    /// One that does not start again is what a backup says first of all, however it ended, and it is tried on until it
    /// runs.
    #[tokio::test]
    async fn one_that_does_not_start_is_told_and_tried_on() {
        let cloud = Cloud::new("stop").await;
        let why = "port is already allocated";
        cloud.fake.set(|answers| {
            answers.cannot.insert("start app".into(), why.into());
        });
        let words = format!("app: {why}");
        let op = cloud.backup().await;
        assert_eq!(ended_as(&op), (WARNING.into(), "containers_down".into(), words.clone()));
        assert_eq!(
            cloud.fake.done(),
            ["stop app", "stop db", "start db", "start app", "start app", "start app"]
        );
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("exited", "running"));
        assert_eq!(cloud.kept(), Some(vec!["app".to_string()]));
        // Nobody forgets of it when the backup itself fails, nor when it is cancelled.
        cloud.restic("says-backup", Some("Fatal: the storage is on fire"));
        let op = cloud.backup().await;
        let (status, code, error) = ended_as(&op);
        assert_eq!((status.as_str(), code.as_str()), (FAILED, "restic_failed"));
        assert!(error.contains("the storage is on fire") && !error.contains("app"), "{error}");
        assert_eq!(op.row().summary.unwrap()[CONTAINERS_DOWN], words);
        cloud.restic("says-backup", None);
        cloud.restic("backup-slow", Some("30"));
        let op = cloud.begin().await;
        cloud.until("db", "exited").await;
        cloud.engine.cancel(op.id).await;
        assert_eq!(ended_as(&op), (FAILED.into(), "containers_down".into(), words));
        cloud.restic("backup-slow", None);
        // It is said once, tried more and more seldom, and started when it can be.
        cloud.engine.start_left().await;
        cloud.engine.start_left().await;
        let said = |text: &str| {
            cloud
                .engine
                .logs
                .since(0)
                .iter()
                .filter(|line| format!("{line:?}").contains(text))
                .count()
        };
        assert_eq!(said("app does not start again, and is tried on: port"), 1);
        cloud.fake.set(|answers| answers.cannot.clear());
        cloud.fake.done();
        cloud.engine.start_left().await;
        assert!(cloud.fake.done().is_empty(), "not before its time");
        tokio::time::sleep(MINUTE * 2 + Duration::from_millis(50)).await;
        cloud.engine.start_left().await;
        assert_eq!((cloud.is("app").as_str(), cloud.kept()), ("running", None));
        assert_eq!(
            said("app had been stopped for its files to be read, and was left so: it runs again"),
            1
        );
    }

    /// One that ends by itself once it was started again is told; one that had done its work is not.
    #[tokio::test]
    async fn one_that_ends_after_it_was_started_is_told() {
        let cloud = Cloud::new("stop").await;
        cloud.fake.set(|answers| {
            answers.dies = [("app".to_string(), 1), ("db".to_string(), 0)].into();
        });
        let op = cloud.backup().await;
        let words = "app: it ended with the code 1 after it was started again";
        assert_eq!(ended_as(&op), (WARNING.into(), "containers_down".into(), words.into()));
        assert_eq!(cloud.kept(), None);
    }

    /// They stand still for no longer than the plan says, whatever is left to read.
    #[tokio::test]
    async fn they_go_on_when_their_time_is_over() {
        let cloud = Cloud::new("stop").await;
        cloud.change(&json!({"containers_minutes": 1})).await;
        cloud.restic("backup-slow", Some("2"));
        let op = cloud.begin().await;
        cloud.until("app", "exited").await;
        cloud.until("app", "running").await;
        assert_eq!(op.row().ended, None, "restic is still at work");
        op.finished().await;
        let words = "Not all of the files were read in 1 min: the containers went on";
        assert_eq!(ended_as(&op), (WARNING.into(), "containers_early".into(), words.into()));
        // For as long as it takes.
        cloud.change(&json!({"containers_minutes": 0})).await;
        cloud.restic("backup-slow", Some("1"));
        assert_eq!(cloud.backup().await.status(), SUCCESS);
        assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"]);
    }

    /// One that somebody starts in the middle wrote while its files were read.
    #[tokio::test]
    async fn one_that_somebody_starts_in_the_middle_is_told() {
        let cloud = Cloud::new("stop").await;
        cloud.restic("backup-slow", Some("1"));
        let op = cloud.begin().await;
        cloud.until("db", "exited").await;
        cloud.fake.set(|answers| answers.is_now("db", "running"));
        op.finished().await;
        let words = "db: somebody started it in the middle";
        assert_eq!(ended_as(&op), (WARNING.into(), "containers_ran".into(), words.into()));
        assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start app"]);
    }

    /// Of two plans with the same container the first to end does not start it: the other one still reads.
    #[tokio::test]
    async fn two_plans_with_the_same_container() {
        let cloud = Cloud::new("stop").await;
        let other = cloud.with(&json!({"name": "Other", "path": "other", "containers": ["docker:app"]}));
        let store = &cloud.engine.store;
        let other = store.save_plan(None, &other).await.unwrap().id;
        let repo = store.config().repo(&other).unwrap().clone();
        let target = store.target(&repo, None).unwrap();
        let (args, cancel) = (["init".to_string()], CancellationToken::new());
        let init = cloud.engine.restic.run(&target, &args, None, None, None, false, &cancel);
        assert_eq!(init.await.unwrap().exit_code, 0);
        run(&cloud.engine, BACKUP, &other, Some(&other), Value::Null).await;
        cloud.until_idle().await;
        cloud.restic("held-in", Some("/main"));
        let long = cloud.begin().await;
        cloud.until("db", "exited").await;
        let short = run(&cloud.engine, BACKUP, &other, Some(&other), Value::Null).await;
        assert_eq!((short.status().as_str(), cloud.is("app").as_str()), (SUCCESS, "exited"));
        assert_eq!(cloud.was_in(&repo.url, &short, "app"), "exited");
        assert_eq!(long.row().ended, None);
        cloud.restic("held-in", None);
        long.finished().await;
        assert_eq!((long.status().as_str(), cloud.is("app").as_str()), (SUCCESS, "running"));
        assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"]);
        // So it is when the one that stopped it is the first to end.
        cloud.restic("held-in", Some("/"));
        let first = cloud.begin().await;
        cloud.until("db", "exited").await;
        let second = cloud
            .engine
            .submit(BACKUP, &other, Some(&other), "manual", Value::Null)
            .await
            .unwrap();
        while !second.with_log()["log"]
            .to_string()
            .contains("for their files not to change: app")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cloud.restic("held-in", Some("/other"));
        first.finished().await;
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("exited", "running"));
        cloud.restic("held-in", None);
        second.finished().await;
        assert_eq!((second.status().as_str(), cloud.is("app").as_str()), (SUCCESS, "running"));
    }

    /// QuickRest killed in the middle, or the machine turned off: what was stopped is started at the next start.
    #[tokio::test]
    async fn what_was_left_stopped_is_started_at_the_next_start() {
        let cloud = Cloud::new("stop").await;
        cloud.restic("backup-slow", Some("30"));
        let op = cloud.begin().await;
        cloud.until("db", "exited").await;
        assert_eq!(cloud.kept(), Some(vec!["app".to_string(), "db".to_string()]));
        // The same state, read by another QuickRest.
        let old = &cloud.engine;
        let logs = LogBuffer::new(1000, false);
        let new = Engine::new(
            Arc::clone(&old.store),
            Arc::clone(&old.restic),
            logs,
            "h",
            cloud.dir.path().join("tmp"),
            false,
        );
        cloud.fake.done();
        // Docker comes up after QuickRest.
        cloud.fake.set(|answers| answers.refuses = Some(503));
        new.start_left().await;
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("exited", "exited"));
        cloud.fake.set(|answers| answers.refuses = None);
        tokio::time::sleep(MINUTE + Duration::from_millis(50)).await;
        cloud.fake.done();
        new.start_left().await;
        assert_eq!(cloud.fake.done(), ["start db", "start app"]);
        assert_eq!((cloud.is("app").as_str(), cloud.kept()), ("running", None));
        // Those of an operation that runs are its own.
        cloud.fake.set(|answers| answers.is_now("app", "exited"));
        old.start_left().await;
        assert_eq!(cloud.is("app"), "exited");
        old.cancel(op.id).await;
        // What is there and is no container of anybody is not asked for.
        let odd = json!([{"runtime": "docker", "id": "../../x", "name": "a/b", "paused": false, "rank": 0, "since": 0}]);
        old.history.set_meta(STILL, &odd.to_string()).unwrap();
        assert!(Still::of(&old.history).all().is_empty());
    }

    /// QuickRest in a container never stops itself, nor the one whose network it uses; and where it cannot tell which
    /// one it is, it stops none.
    #[tokio::test]
    async fn quickrest_does_not_stop_itself() {
        let own = |last: char| crate::containers::tests::id(last);
        for (here, words) in [
            (Some(own('a')), "db: QuickRest itself uses its network"),
            (None, "which of them is QuickRest's own cannot be told"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (engine, repo, plan) = setup(dir.path()).await;
            let docs = dir.path().join("data/docs");
            let at = docs.to_string_lossy().into_owned();
            let mounts = [("bind", "", at.as_str(), at.as_str(), true)];
            let mut itself = listed('a', "quickrest", "quickrest", "cloud", &mounts);
            itself["HostConfig"] = json!({"NetworkMode": format!("container:{}", own('b'))});
            let list = json!([
                itself,
                listed('b', "db", "nginx", "cloud", &mounts),
                listed('c', "app", "nginx", "cloud", &mounts)
            ]);
            let fake = Fake::start(dir.path(), "docker.sock", list);
            fake.set(|answers| answers.acts = Some(docs));
            engine.store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
            let disks = Arc::new(Watch::new(crate::disks::tests::paths_in(dir.path())));
            let is_known = here.is_some();
            let looker = Containers::new(Arc::clone(&engine.store), disks, Here::Container(here));
            engine.set_containers(Arc::new(looker));
            run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
            document["containers"] = json!(["docker:cloud/*"]);
            document["containers_meanwhile"] = json!("stop");
            engine.store.save_plan(Some(&plan), &document).await.unwrap();
            let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
            let log = op.with_log()["log"].to_string();
            assert!(log.contains(&format!("Not stopped: {words}")), "{log}");
            assert!(op.row().summary.unwrap()["snapshot_id"].is_string());
            assert_eq!(fake.done(), if is_known { vec!["stop app", "start app"] } else { vec![] });
        }
    }

    /// Nothing is stopped for a backup that cannot be made, nor while one that failed waits for its next try, and a
    /// backup that is cancelled leaves nothing stopped.
    #[tokio::test]
    async fn nothing_is_stopped_for_nothing() {
        let cloud = Cloud::new("stop").await;
        cloud.restic("says-cat", Some("Fatal: unable to open config file: dial tcp: i/o timeout"));
        let op = cloud.backup().await;
        assert_eq!(op.status(), FAILED);
        assert!(cloud.fake.done().is_empty());
        cloud.restic("says-cat", None);
        cloud.change(&json!({"retries": 1, "retry_delay": 5})).await;
        cloud.restic("says-backup", Some("Fatal: the storage is on fire"));
        let op = cloud.begin().await;
        while !op.waits_for_a_time() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"]);
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("running", "running"));
        cloud.engine.cancel(op.id).await;
        cloud.restic("says-backup", None);
        cloud.restic("backup-slow", Some("30"));
        let op = cloud.begin().await;
        cloud.until("db", "exited").await;
        cloud.engine.cancel(op.id).await;
        assert_eq!(op.status(), "cancelled", "{:?}", op.with_log());
        assert_eq!(
            (cloud.is("app").as_str(), cloud.is("db").as_str(), cloud.kept()),
            ("running", "running", None)
        );
    }

    /// A restore in place writes while they are stopped, also those of a plan that pauses them for its backups; and
    /// nothing when one of them cannot be.
    #[tokio::test]
    async fn a_restore_in_place_stops_them() {
        let cloud = Cloud::new("pause").await;
        let backup = cloud.backup().await;
        let snapshot = backup.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
        let file = cloud.dir.path().join("data/docs/a.txt");
        let request = json!({"snapshot": snapshot, "paths": [file], "into": "in_place", "existing": "replace"});
        std::fs::write(&file, "changed").unwrap();
        cloud.fake.done();
        let op = run(&cloud.engine, RESTORE, &cloud.repo, None, request.clone()).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        assert_eq!(cloud.fake.done(), ["stop app", "stop db", "start db", "start app"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
        assert_eq!(op.row().summary.unwrap()["containers_stopped"], json!(["app", "db"]));
        // Nothing is written over while one of them runs.
        std::fs::write(&file, "changed").unwrap();
        cloud.fake.set(|answers| {
            answers.cannot.insert("stop db".into(), "device or resource busy".into());
        });
        let op = run(&cloud.engine, RESTORE, &cloud.repo, None, request.clone()).await;
        let words = "db: device or resource busy";
        assert_eq!(ended_as(&op), (FAILED.into(), "containers_not_stopped".into(), words.into()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");
        assert_eq!(
            (cloud.is("app").as_str(), cloud.is("db").as_str(), cloud.kept()),
            ("running", "running", None)
        );
        // Nor while one is paused: it would go on with what it has in memory. By somebody, or for the backup of another
        // plan that reads its files, which goes on.
        cloud.fake.set(|answers| {
            answers.cannot.clear();
            answers.is_now("db", "paused");
        });
        let op = run(&cloud.engine, RESTORE, &cloud.repo, None, request.clone()).await;
        let words = "db: somebody paused it";
        assert_eq!(ended_as(&op), (FAILED.into(), "containers_not_stopped".into(), words.into()));
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("running", "paused"));
        // For a backup it stands still enough: that goes well, and leaves it so.
        let read = cloud.backup().await;
        assert_eq!((read.status().as_str(), cloud.is("db").as_str()), (SUCCESS, "paused"));
        cloud.fake.set(|answers| answers.is_now("db", "running"));
        let backup = cloud.other_reads("docker:app", "pause").await;
        cloud.until("app", "paused").await;
        let op = run(&cloud.engine, RESTORE, &cloud.repo, None, request.clone()).await;
        let words = "app: it is paused, for a backup that reads its files";
        assert_eq!(ended_as(&op), (FAILED.into(), "containers_not_stopped".into(), words.into()));
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("paused", "running"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");
        cloud.restic("held-in", None);
        backup.finished().await;
        assert_eq!((backup.status().as_str(), cloud.is("app").as_str()), (SUCCESS, "running"));
        // One that fails starts them again all the same.
        cloud.restic("says-restore", Some("Fatal: no such snapshot"));
        let op = run(&cloud.engine, RESTORE, &cloud.repo, None, request.clone()).await;
        assert_eq!(op.status(), FAILED);
        assert_eq!((cloud.is("app").as_str(), cloud.is("db").as_str()), ("running", "running"));
        cloud.restic("says-restore", None);
        // Of a plan that leaves them alone nobody touches them.
        cloud.change(&json!({"containers_meanwhile": "run"})).await;
        cloud.fake.done();
        assert_eq!(
            run(&cloud.engine, RESTORE, &cloud.repo, None, request).await.status(),
            SUCCESS
        );
        assert!(cloud.fake.done().is_empty());
    }
}
