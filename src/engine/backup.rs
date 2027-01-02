//! Backups: their hooks, retries, the folder of a storage copied first, a database dump,
//! then the retention, the replicas, the size measured and the configuration saved in the
//! repository.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ahead::{newest_first, older};
use super::elsewhere::made_by;
use super::shown::{Need, PUT_CONFIG};
use super::stands::{INCOMPLETE, Looked, PART_SILENT, Stood};
use super::still::Stopped;
use super::{
    Arc, BACKUP, CANCELLED_HOOK_TIMEOUT, CONFIG_KEEP, CONFIG_TAG, CUTS, CancellationToken, Duration, EXIT_INCOMPLETE,
    EXIT_NO_REPO, EXIT_OK, EXIT_WRONG_PASSWORD, Engine, FILE_ERRORS_LOGGED, FileErrors, HOOK_TIMEOUT, MISSING_NAMED, OpError,
    OpResult, Operation, OwnedSemaphorePermit, PathBuf, Plan, QUEUED, RETENTION_WAITS, Redactor, Repo, SOURCE_QUICKREST,
    SOURCE_RCLONE, SUCCESS, Shared, Stage, Target, Value, WARNING, config, config_mark, download_progress,
    estimate_of_summary, history, json, lock, paths, pick, progress_of, recovery,
};
use crate::alive;
use crate::fssnap::Binds;
use crate::ground::{MadeUp, Stand};
use crate::history::LACKS;
use crate::restic::{FileError, OnJson, SNAPSHOT_DAMAGED, is_full, unloaded};
use crate::steps::Level;

/// The meta key, before the ID of a plan, of what its backups were made of (Before).
const BACKED_UP: &str = "backed_up:";
/// The history's key of the storage and the folder that the local copy of a plan is of, with the plan's ID.
const STAGED: &str = "staged:";
/// The sets of folders kept: more than the disks of a plan that come and go.
const SETS_KEPT: usize = 8;

/// What look_at_sources gives: the folders that are there, those that are links with where they
/// lead, what they stand on, where that can be told, and those that do not answer.
type Sources = (Vec<String>, Vec<(String, String)>, Option<Looked>, Vec<String>);

/// The copy here of a storage's folder that a plan backs up, and what of it could not be brought.
pub(super) struct Brought {
    /// The folder.
    folder: PathBuf,
    /// The files and the folders that could not be read there.
    unread: FileErrors,
    /// Whether it is another folder than the last backup had: how many files that one had says nothing of it.
    other: bool,
}

/// What a backup leaves out for no file of it is on a disk, in words; None when there is nothing of it.
fn told_made_up(places: &[MadeUp]) -> Option<String> {
    let named: Vec<&str> = places.iter().take(MISSING_NAMED).map(|place| place.path.as_str()).collect();
    let more = match places.len().saturating_sub(MISSING_NAMED) {
        0 => String::new(),
        more => format!(" (and {more} more)"),
    };
    (!named.is_empty()).then(|| format!("Left out, made up by the system: {}{more}", named.join(", ")))
}

/// The ID of the snapshot that a backup of folders is compared with: the last one of the same folders, or else the last one.
fn last_of<'a>(snapshots: &'a [Value], folders: &[String]) -> Option<&'a str> {
    let folders: BTreeSet<&str> = folders.iter().map(String::as_str).collect();
    let others = |one: &Value| {
        let of = one["paths"].as_array().into_iter().flatten().filter_map(Value::as_str);
        of.collect::<BTreeSet<&str>>() != folders
    };
    let last = snapshots.iter().min_by_key(|one| (others(one), newest_first(one)));
    last.and_then(|one| one["id"].as_str())
}

/// What is wrong with a plan, in words, with the folder that it is about.
fn wrong(problems: &[config::Problem]) -> String {
    let told = |problem: &config::Problem| {
        let words = crate::cli::problem_text(&json!(problem));
        let folder = problem.params.get("path").and_then(Value::as_str);
        folder.map_or_else(|| words.clone(), |folder| format!("{words} {folder}"))
    };
    problems.iter().map(told).collect::<Vec<_>>().join("; ")
}

/// Why a backup is not whole, in words: the folders of the plan that were not there, and what could
/// not be read.
fn incomplete(missing: &[String], unread: &[&FileErrors]) -> String {
    let mut said = Vec::new();
    if !missing.is_empty() {
        let named = missing.iter().take(MISSING_NAMED).cloned().collect::<Vec<_>>().join(", ");
        said.push(match missing.len().saturating_sub(MISSING_NAMED) {
            0 => format!("Missing: {named}"),
            more => format!("Missing: {named} (and {more} more)"),
        });
    }
    said.extend(unread.iter().map(|unread| unread.words()).filter(|words| !words.is_empty()));
    if said.is_empty() {
        return "Some files could not be read".into();
    }
    said.join(". ")
}

// ---------------------------
//   Before
// ---------------------------
/// What the backups of a plan were made of (the meta BACKED_UP): by which of them restic finds the one that
/// a new backup goes on from, and does not read again what did not change since.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Before {
    /// The name the machine had at the last one.
    host: String,
    /// The sets of folders they were made of, the last one at the end.
    sets: Vec<Vec<String>>,
}

// ---------------------------
//   Before impl
// ---------------------------
impl Before {
    /// Whether one of them has all these folders.
    fn covers(&self, folders: &[String]) -> bool {
        self.sets.iter().any(|set| folders.iter().all(|folder| set.contains(folder)))
    }

    /// What restic is to look for it by: None for its own way, the last one of this machine that has all
    /// these folders. Of any machine when its name is another one, as that of a container is at each
    /// update; and with a new folder, of which there is none yet, the last one of the plan.
    fn found_by(&self, host: &str, folders: &[String]) -> Option<&'static str> {
        if !self.sets.is_empty() && !self.covers(folders) {
            return Some("tags");
        }
        (self.host != host).then_some("paths")
    }
}

/// The turn of a backup: its places, and the repository shared.
type Turn = (Vec<OwnedSemaphorePermit>, Vec<Shared>);

impl Engine {
    // ---- backup ----

    /// The plan of a backup as it is now, checked again, with its repository.
    async fn planned(&self, op: &Operation) -> OpResult<(Plan, Repo, Target)> {
        let config = self.store.config();
        let plan = config
            .plan(op.plan.as_deref().unwrap_or_default())
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        let store = Arc::clone(&self.store);
        let hooks = tokio::task::spawn_blocking(move || store.hooks()).await.unwrap_or_default();
        let document = serde_json::to_value(&plan).unwrap_or_default();
        let others: Vec<Plan> = config.plans.iter().filter(|p| p.id != plan.id).cloned().collect();
        if let Err(problems) = config::plan_from_json(
            &document,
            &plan.id,
            Some(&self.store.roots),
            &config.storages,
            &others,
            Some(&hooks),
        ) {
            return Err(OpError::failed("plan_invalid", &wrong(&problems)));
        }
        let (repo, mut target) = self.repo_known(&plan.id)?;
        target.low_priority = plan.low_priority;
        lock(&op.state).places = vec![(repo.id.clone(), repo.url.clone())];
        Ok((plan, repo, target))
    }

    /// The turn of a backup on its repository, with a place of its storage and one of the node: these are for
    /// those that nobody waits for.
    async fn turn(&self, op: &Operation, repo: &Repo) -> OpResult<Turn> {
        if op.is_for_restore() {
            return Ok((Vec::new(), vec![self.shared_first(op, &repo.id).await?]));
        }
        self.slot_and_shared(BACKUP, &[&repo.storage], &[&repo.id], &op.cancel).await
    }

    /// A backup with its hooks, retention and replicas.
    pub(super) async fn backup(self: &Arc<Self>, op: &Operation) -> OpResult<()> {
        let (plan, repo, _) = self.planned(op).await?;
        // Waits while a restore puts the plan's files back in place.
        let mut files = Some(self.files_shared(&plan.id, &op.cancel).await?);
        // And for its turn, before anything is done for it: the plan's own command may stop what uses the
        // files, which would stand still for as long as others are at work. Not when the files come from a
        // storage, with a place of that one: no place is held while another is waited for.
        let turn = if plan.source.is_empty() {
            Some(self.turn(op, &repo).await?)
        } else {
            None
        };
        // It may have been changed in the meantime, to one whose files come from a storage too.
        let (plan, repo, target) = self.planned(op).await?;
        let turn = turn.filter(|_| plan.source.is_empty());
        // Refused before anything is done for it. One that does not answer is for the tries, that wait for it.
        match self.look_at_place(op, &repo.url).await {
            Err(OpError::Failed { code, .. }) if code == alive::SILENT => {}
            looked => looked?,
        }
        self.prepare_backup(op, &plan).await;
        self.ping_start(op).await;
        let result = async {
            // Before the plan's own hook, which may take them away (docker compose down).
            let gaps = self.look_at_containers(&plan).await;
            // And what is mounted: the volumes of a container that is stopped are not any more.
            let mut stands = BTreeMap::new();
            if !plan.hooks.before.is_empty() {
                self.start(op);
                op.phase("before_hook");
                stands = self.standing(&plan).await;
                self.hook(op, &plan, &repo, &plan.hooks.before, "before", "", &op.cancel, HOOK_TIMEOUT)
                    .await?;
            }
            let backed = self.backup_with_retries(op, &plan, &repo, &target, &stands, turn).await;
            if !plan.source.is_empty() && !plan.source_keep {
                self.tidy_copies(Some(&plan.id)).await;
            }
            backed?;
            // They are read: the copies may go on for days, and neither a restore nor the next backup waits
            // for them, unless a command of the plan is to come, which may start what uses the files.
            let left = self.rest_left(op, &plan);
            if plan.hooks.after.is_empty() && plan.hooks.failure.is_empty() {
                files = None;
                lock(&op.state).stage = if left.is_some() { Stage::Over } else { Stage::Rest };
                self.follow_first(op).await;
            }
            for gap in &gaps {
                self.log(op, gap, SOURCE_QUICKREST);
            }
            if !gaps.is_empty() {
                op.warn("containers_uncovered", &gaps.join("; "));
            }
            self.tell_inside(op, &plan).await;
            if let Some(whom) = left {
                let text = format!("Its retention and its copies are left to {whom}");
                self.log(op, &text, SOURCE_QUICKREST);
                return Ok(());
            }
            self.rest(op, &plan, &repo, &target).await
        }
        .await;
        if let Err(err) = result {
            let err = op.ended_by(err);
            if !plan.hooks.failure.is_empty() {
                op.phase("failure_hook");
                // After a cancel the hook still runs, briefly, with a token of its own.
                let limit = if err == OpError::Cancelled {
                    CANCELLED_HOOK_TIMEOUT
                } else {
                    HOOK_TIMEOUT
                };
                let _ = self
                    .hook(
                        op,
                        &plan,
                        &repo,
                        &plan.hooks.failure,
                        "failure",
                        err.text(),
                        &CancellationToken::new(),
                        limit,
                    )
                    .await;
            }
            return Err(err);
        }
        if !plan.hooks.after.is_empty() {
            op.phase("after_hook");
            self.hook(op, &plan, &repo, &plan.hooks.after, "after", "", &op.cancel, HOOK_TIMEOUT)
                .await?;
        }
        Ok(())
    }

    /// Say that the repository of a plan, or that of a copy, goes away with the container that QuickRest runs in
    /// (ground::inside): the next update takes these backups too, and nobody would know.
    async fn tell_inside(&self, op: &Operation, plan: &Plan) {
        let Some(disks) = self.disks.get().cloned() else { return };
        let config = self.store.config();
        let of_it = config.repos.iter().filter(|repo| repo.plan == plan.id);
        let places: Vec<String> = of_it
            .map(|repo| repo.url.clone())
            .filter(|url| url.starts_with('/'))
            .collect();
        let look = move || places.into_iter().filter(|place| disks.inside(place)).collect::<Vec<_>>();
        let inside = tokio::task::spawn_blocking(look).await.unwrap_or_default();
        if !inside.is_empty() {
            let words = format!("Inside the container, to go away with it: {}", inside.join(", "));
            self.log(op, &words, SOURCE_QUICKREST);
            op.warn("repo_inside", &words);
        }
    }

    /// What comes after a backup, and once more when another one, made meanwhile, left its own to this (Stage).
    async fn rest(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        loop {
            // As it is now: a copy may have been added or taken away while the files were read.
            let now = self.store.config().plan(&plan.id).cloned();
            self.after_backup(op, now.as_ref().unwrap_or(plan), repo, target).await?;
            {
                let mut state = lock(&op.state);
                state.stage = match state.stage {
                    Stage::More => Stage::Last,
                    Stage::Reads => Stage::Reads,
                    Stage::Rest | Stage::Last | Stage::Over => Stage::Over,
                };
                if state.stage != Stage::Last {
                    return Ok(());
                }
            }
            self.log(op, "Once more, for the backups made meanwhile", SOURCE_QUICKREST);
        }
    }

    /// Whom a backup leaves its retention and its copies to: to an earlier one that is still at its own, and
    /// makes them once more, for two copies at once would send the same data twice; or to the next one, when
    /// that one does so already, or somebody waits for this. Each copies all that a copy lacks. None when it
    /// makes them itself. The older backups stay for that one too when this one lacks something of theirs.
    fn rest_left(&self, op: &Operation, plan: &Plan) -> Option<String> {
        let holds_old = lock(&op.state).holds_old;
        let takes = |one: &Arc<Operation>| {
            // Under its lock, or it could end in between.
            let mut state = lock(&one.state);
            let of_it = one.id != op.id && one.kind == BACKUP && one.plan.as_deref() == Some(&plan.id);
            match state.stage {
                Stage::Rest | Stage::More if of_it => {
                    state.stage = Stage::More;
                    state.holds_old |= holds_old;
                    Some(format!("operation {}, which is at its own", one.id))
                }
                Stage::Last if of_it => Some(format!("the next backup: operation {} is still at its own", one.id)),
                _ => None,
            }
        };
        let earlier = lock(&self.active).values().find_map(takes);
        earlier.or_else(|| op.is_for_restore().then(|| "the next backup: a restore waits".into()))
    }

    /// What the containers a plan was made for keep that no plan backs up, a volume added since for
    /// example, and those that are gone, in words. The backup is made all the same, and ends with a
    /// warning: what is written in the plan is backed up, and nobody would look otherwise.
    async fn look_at_containers(&self, plan: &Plan) -> Vec<String> {
        let Some(containers) = self.containers.get().filter(|_| !plan.containers.is_empty()) else {
            return Vec::new();
        };
        let told = containers.look().await;
        let gaps = crate::containers::uncovered(plan, &self.store.config(), &told);
        gaps.iter().map(crate::containers::Gap::text).collect()
    }

    /// Before a backup: note a resumed one in its log and summary, and set the estimate of the
    /// totals (from the interrupted run's scan, else from the last backup that ended).
    pub(super) async fn prepare_backup(&self, op: &Operation, plan: &Plan) {
        let (resumes, cuts, resumed_from, estimate) = {
            let params = lock(&op.params);
            (
                params.get("resumes").and_then(Value::as_u64),
                params.get(CUTS).and_then(Value::as_u64).unwrap_or(0),
                params.get("resumed_from").and_then(Value::as_i64),
                params.get("estimate").and_then(Value::as_object).cloned(),
            )
        };
        if let (Some(resumes), Some(from)) = (resumes, resumed_from) {
            op.summary(|s| {
                s.insert("resumes".into(), json!(resumes));
                s.insert(CUTS.into(), json!(cuts));
                s.insert("resumed_from".into(), json!(from));
            });
            self.log(
                op,
                &format!("Resuming the backup #{from}, interrupted by a stop"),
                SOURCE_QUICKREST,
            );
            // Written down now, not in some seconds: it may be this one that brings the host down at once.
            self.record(op).await;
        }
        let estimate = if estimate.is_some() {
            estimate
        } else {
            let history = Arc::clone(&self.history);
            let id = plan.id.clone();
            tokio::task::spawn_blocking(move || history.last(BACKUP, Some(&id), None, &[SUCCESS, WARNING]))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|r| r.row.summary)
                .as_ref()
                .and_then(estimate_of_summary)
        };
        if let Some(estimate) = estimate {
            lock(&op.state).extra = estimate;
        }
    }

    /// restic backup, tried again after retry_delay minutes while it fails in a way that may pass; not the
    /// one that a restore waits for, and somebody with it. stands is what the plan's folders stood on
    /// before its own command, turn is that of the first try.
    pub(super) async fn backup_with_retries(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        target: &Target,
        stands: &BTreeMap<String, Stand>,
        mut turn: Option<Turn>,
    ) -> OpResult<()> {
        loop {
            let attempt = async {
                // Asked at each try: the server of a share that was off may be back.
                self.look_at_place(op, &repo.url).await?;
                let copy = if plan.source.is_empty() {
                    self.call_on(op, plan).await?;
                    None
                } else {
                    Some(self.download(op, plan).await?)
                };
                let _turn = match turn.take() {
                    Some(turn) => turn,
                    None => self.turn(op, repo).await?,
                };
                let target = self.with_key_now(target, &repo.id);
                self.start(op);
                op.phase("backup");
                let backed = self.backup_once(op, plan, repo, &target, copy, stands).await;
                self.remember_made(op, plan, backed.is_ok()).await;
                self.remember_undo(op, plan).await;
                backed
            }
            .await;
            match attempt {
                Ok(()) => {
                    self.tested(repo, true, "").await;
                    return Ok(());
                }
                Err(err @ OpError::Failed { .. }) => {
                    let OpError::Failed { code, text, retry } = self.explained(op, &repo.id, err).await else {
                        return Err(OpError::Cancelled);
                    };
                    if code == "repo_missing" || code == "repo_wrong_password" {
                        self.tested(repo, false, &code).await;
                    }
                    let attempt = lock(&op.state).row.attempt;
                    if !retry || op.is_for_restore() || attempt > plan.retries {
                        return Err(OpError::Failed { code, text, retry });
                    }
                    let wait = u64::try_from(plan.retry_delay * 60).unwrap_or(60);
                    self.log(
                        op,
                        &format!("Failed ({text}); trying again in {} min", plan.retry_delay),
                        SOURCE_QUICKREST,
                    );
                    {
                        let mut state = lock(&op.state);
                        state.progress =
                            json!({"retry_at": history::now() + f64::from(u32::try_from(wait).unwrap_or(u32::MAX))})
                                .as_object()
                                .cloned()
                                .unwrap_or_default();
                        state.row.status = QUEUED.to_string();
                    }
                    self.record(op).await;
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(wait)) => {}
                        () = op.cancel.cancelled() => return Err(OpError::Cancelled),
                    }
                    let mut state = lock(&op.state);
                    state.progress.clear();
                    state.row.attempt += 1;
                    let words = format!("Attempt {} of {}", state.row.attempt, plan.retries + 1);
                    drop(state);
                    op.steps.say(SOURCE_QUICKREST, Level::Warning, &words);
                }
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
            }
        }
    }

    /// Bring the folder of the plan's source storage into its local copy: the folder restic backs up. What cannot be read
    /// there stops nothing of the rest, less what the plan leaves out anyway; but it fails when the storage does not
    /// answer any more, for then it is not a matter of some files.
    pub(super) async fn download(&self, op: &Operation, plan: &Plan) -> OpResult<Brought> {
        let (rclone, staging) = self
            .sources
            .get()
            .cloned()
            .ok_or_else(|| OpError::failed("staging_invalid", "no folder for local copies"))?;
        let config = self.store.config();
        let (Some(storage), Some(remote)) = (config.storage(&plan.source).cloned(), config.remote(&plan.source).cloned())
        else {
            return Err(OpError::failed("source_storage_invalid", &plan.source));
        };
        let folder = [staging.to_string_lossy().into_owned()];
        self.reach(op, &folder, &folder).await?;
        let id = plan.id.clone();
        let copy = tokio::task::spawn_blocking(move || paths::staging_copy(&staging, &id))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))??;
        let _slot = self.slot(BACKUP, &[&storage.id], &op.cancel).await?;
        self.wake(op, &storage.id).await;
        self.start(op);
        op.phase("download");
        self.log(
            op,
            &format!("Downloading {}:/{} into {}", storage.name, plan.source_path, copy.display()),
            SOURCE_RCLONE,
        );
        let secrets: Vec<String> = self
            .store
            .vault()
            .storage_secrets(&storage.id, &storage.secret_names)
            .into_values()
            .collect();
        let redact = Redactor::new(secrets);
        let mut last = Value::Null;
        let mut on_stats = |stats: &Value| {
            op.progress(download_progress(stats));
            last = stats.clone();
        };
        let mut messages: u64 = 0;
        let mut on_message = |text: &str| {
            messages += 1;
            if messages <= FILE_ERRORS_LOGGED {
                self.log(op, text, SOURCE_RCLONE);
            }
        };
        let _works = op.works_in(vec![copy.to_string_lossy().into_owned()]);
        let (excluded, top) = (crate::held::left_out(&plan.into()), copy.to_string_lossy().into_owned());
        let of = format!("{}:{}", plan.source, plan.source_path);
        let was = self.staged(&plan.id, None).await;
        let other = was.as_ref().is_some_and(|was| *was != of);
        let outcome = rclone
            .sync_into(
                &remote,
                &plan.source_path,
                &copy,
                &config::download_limit(&storage),
                &redact,
                &|path| excluded(&format!("{top}/{path}")),
                other,
                &mut on_stats,
                &mut on_message,
                &op.cancel,
            )
            .await;
        let unread = match outcome {
            Ok(unread) => unread,
            Err(err) if err.code == "cancelled" => return Err(OpError::Cancelled),
            Err(err) => {
                return Err(OpError::Failed {
                    // Written on this machine, from the storage.
                    code: if is_full(&err.text) { "machine_full" } else { err.code }.to_string(),
                    text: err.text,
                    retry: err.code != "rclone_missing",
                });
            }
        };
        let mut unbrought = FileErrors::default();
        if unread.count > 0 {
            let answers = tokio::select! {
                answers = rclone.test(&remote, &plan.source_path) => answers,
                () = op.cancel.cancelled() => return Err(OpError::Cancelled),
            };
            if let Some(away) = answers.err().filter(crate::rclone::RcloneError::is_away) {
                return Err(OpError::Failed {
                    code: "download_failed".into(),
                    text: away.text,
                    retry: true,
                });
            }
            for error in unread.items {
                unbrought.tell(self, op, "download", error);
            }
            unbrought.count = unread.count;
            unbrought.end(self, op, "download");
        }
        if was.as_ref() != Some(&of) {
            self.staged(&plan.id, Some(of)).await;
        }
        let files = last.get("transfers").and_then(Value::as_u64).unwrap_or(0);
        let size = last.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let deleted = last.get("deletes").and_then(Value::as_u64).unwrap_or(0);
        op.summary(|s| {
            s.insert("downloaded_files".into(), json!(files));
            s.insert("downloaded_bytes".into(), json!(size));
            s.insert("downloaded_deleted".into(), json!(deleted));
        });
        self.log(
            op,
            &format!("Downloaded {files} changed files ({size} bytes), {deleted} removed"),
            SOURCE_RCLONE,
        );
        let checked = copy.clone();
        if tokio::task::spawn_blocking(move || paths::folder_is_empty(&checked))
            .await
            .unwrap_or(true)
        {
            return Err(OpError::Failed {
                code: "source_empty".into(),
                text: format!("{}:/{} is empty", storage.name, plan.source_path),
                retry: false,
            });
        }
        Ok(Brought {
            folder: copy,
            unread: unbrought,
            other,
        })
    }

    /// Which storage and which folder of it the local copy of a plan is of, None when nobody wrote it down; now is what
    /// it is of from now on.
    async fn staged(&self, plan: &str, now: Option<String>) -> Option<String> {
        let (history, key) = (Arc::clone(&self.history), format!("{STAGED}{plan}"));
        let kept = tokio::task::spawn_blocking(move || match now {
            Some(now) => history.set_meta(&key, &now).map(|()| None),
            None => history.get_meta(&key),
        });
        kept.await.ok().and_then(Result::ok).flatten()
    }

    /// One run of restic backup: of the plan's folders, or of its local copy when it backs up a storage. Its
    /// containers stand still for it when the plan says so (still.rs), and go on whatever comes of it.
    pub(super) async fn backup_once(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        target: &Target,
        copy: Option<Brought>,
        stands: &BTreeMap<String, Stand>,
    ) -> OpResult<()> {
        if plan.database.is_set() {
            return self.backup_dump(op, plan, repo, target).await;
        }
        if copy.is_some() || !Self::stands_still(plan) {
            return self.backup_files(op, plan, repo, target, copy, stands, &mut None).await;
        }
        self.answers(target, &op.cancel).await?;
        if !plan.fs_snapshot && self.runs_at_first(op, plan).await {
            return self.backup_files(op, plan, repo, target, copy, stands, &mut None).await;
        }
        // What is mounted only while they run, as the volume of a container on a share, is not there any more.
        let stood = if stands.is_empty() {
            self.standing(plan).await
        } else {
            stands.clone()
        };
        let paused = plan.containers_meanwhile == config::PAUSE;
        let mut still = Some(self.stand_still(op, plan, &plan.paths, (paused, false)).await);
        op.phase("backup");
        let backed = self.backup_files(op, plan, repo, target, copy, &stood, &mut still).await;
        self.go_on(op, &mut still, false).await;
        backed
    }

    /// The backup of the folders of a plan that is there to be read, or of a local copy. still are the containers
    /// that stand still for it: they go on as soon as the files are read, or are in a snapshot.
    // What one run needs, all of it.
    #[allow(clippy::too_many_arguments)]
    async fn backup_files(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        target: &Target,
        copy: Option<Brought>,
        stands: &BTreeMap<String, Stand>,
        still: &mut Option<Stopped>,
    ) -> OpResult<()> {
        let before = match &copy {
            Some(copy) if copy.other => Stood::default(),
            _ => self.compared_with(op, plan, target).await,
        };
        let (copy, unbrought) = copy.map(|copy| (copy.folder, copy.unread)).unzip();
        let unbrought = unbrought.unwrap_or_default();
        // A local copy is backed up as "." from inside it: its content is at the top of the
        // snapshot, as it is in the storage, whatever STAGING_DIR is.
        let (mut present, links, looked, silent) = if copy.is_some() {
            let looked = Looked::by_files(before, unbrought.count == 0);
            (vec![".".to_string()], Vec::new(), Some(looked), Vec::new())
        } else {
            self.look_at_sources(plan, stands, before).await?
        };
        let missing: Vec<String> = if copy.is_some() {
            Vec::new()
        } else {
            let gone = plan.paths.iter().filter(|p| !present.contains(p) && !silent.contains(p));
            gone.cloned().collect()
        };
        for path in &missing {
            self.log(op, &format!("Missing, left out: {path}"), SOURCE_QUICKREST);
        }
        // An empty folder in the place of a disk is not what the plan is for.
        if let Some(looked) = &looked {
            present.retain(|path| !looked.absent.contains_key(path));
            if let Some(lack) = looked.lacks(0, true, &[]).filter(|_| present.is_empty()) {
                self.remember(op, plan, looked, looked.leaves_unmade()).await;
                let code = if lack.code == PART_SILENT {
                    alive::SILENT
                } else {
                    "paths_unmounted"
                };
                return Err(OpError::Failed {
                    code: code.into(),
                    text: lack.words,
                    retry: true,
                });
            }
        }
        let links: Vec<String> = links
            .iter()
            .map(|(path, to)| format!("{path} is a link to {to}, which is not backed up"))
            .collect();
        for link in &links {
            self.log(op, link, SOURCE_QUICKREST);
        }
        let mut args = vec![
            "backup".to_string(),
            "--json".into(),
            format!("--host={}", self.host),
            format!("--tag={}", plan.tag()),
            format!("--compression={}", repo.compression),
        ];
        args.extend(plan.tags.iter().map(|t| format!("--tag={t}")));
        // What did not change since the last backup is not read again.
        let before = self.backed_up(plan).await;
        args.extend(before.found_by(&self.host, &present).map(|by| format!("--group-by={by}")));
        // On a FAT or an exFAT the size and the time of the last write tell it: restic would look at two
        // things more, which are others at each mount.
        if looked.as_ref().is_some_and(|looked| looked.unnumbered(&present)) {
            args.push("--ignore-inode".into());
        }
        args.extend(plan.sources().filter_args());
        // restic would wait for a share that does not answer, and never end.
        args.extend(
            silent
                .iter()
                .map(|path| format!("--exclude={}", crate::restoring::literal(path))),
        );
        // Nor what somebody has ready to download: it comes from the backups.
        for path in self.downloads_in(plan.into()).await {
            args.push(format!("--exclude={}", crate::restoring::literal(&path)));
        }
        // Not its own repository, nor one that grows with it.
        for held in self
            .repositories_in(plan.into())
            .await
            .iter()
            .filter(|held| held.left_out && copy.is_none())
        {
            args.push(format!("--exclude={}", crate::restoring::literal(&held.path)));
            let whose = if held.plan == plan.id {
                "the repository of this plan"
            } else {
                "a repository that holds this plan's"
            };
            self.log(op, &format!("Left out, {whose}: {}", held.path), SOURCE_QUICKREST);
        }
        let made_up = self.made_up_in(plan.into()).await;
        args.extend(made_up.iter().map(|place| format!("--exclude={}", place.pattern())));
        if let Some(words) = told_made_up(&made_up) {
            self.log(op, &words, SOURCE_QUICKREST);
        }
        // The folders read from snapshots of their filesystems, taken now (not for a local copy).
        let taken = if plan.fs_snapshot && copy.is_none() {
            op.phase("snapshot");
            let tools = self.store.snapshot_tools();
            let taken = crate::fssnap::take(&tools, &present, &silent, &plan.id, op.id, !plan.one_file_system)
                .await
                .map_err(|err| OpError::failed(err.code, &err.text))?;
            for line in &taken.described {
                self.log(op, line, SOURCE_QUICKREST);
            }
            self.go_on(op, still, false).await;
            op.phase("backup");
            args.extend(taken.excludes.iter().map(|p| format!("--exclude={p}")));
            Some(taken)
        } else {
            None
        };
        args.push("--".into());
        args.extend(present.iter().cloned());
        // What cannot be read; and which folders among it the older backups may have: those that held
        // something at the last good one, and those of the plan whose disk fails, known or not.
        let (mut unread, mut closed) = (FileErrors::default(), Vec::new());
        let known = looked.as_ref().map(Looked::known).unwrap_or_default();
        let had = |error: &FileError| known.contains(&error.item) || !error.denied() && plan.paths.contains(&error.item);
        op.sends(target);
        let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
            Some("status") => op.progress(progress_of(data)),
            Some(crate::rclone::CARRIED) => op.carried(data),
            Some("error") => closed.extend(unread.add(self, op, "read", data).filter(had).map(|error| error.item)),
            Some("summary") => op.backed_up(data),
            _ => {}
        };
        let mut read = match &copy {
            Some(copy) => vec![copy.to_string_lossy().into_owned()],
            None => self.looked_into(plan).await,
        };
        read.retain(|folder| !silent.contains(folder));
        let works = op.works_in(read);
        let (exit_code, damaged) = if let Some(taken) = taken {
            let ran = self.restic_backup(op, plan, target, &args, (None, Some(&taken.binds)), &mut on_json);
            let ran = ran.await;
            // Removed whatever restic did, even after a cancel.
            let failed = taken.release().await;
            if failed.is_empty() {
                self.log(op, "Snapshots removed", SOURCE_QUICKREST);
            }
            for text in failed {
                self.log(op, &format!("Cannot remove a snapshot: {text}"), SOURCE_QUICKREST);
            }
            ran?
        } else {
            let reads = self.restic_backup(op, plan, target, &args, (copy.as_deref(), None), &mut on_json);
            self.read_still(op, plan, still, reads).await?
        };
        drop(works);
        unread.end(self, op, "read");
        self.keep_backed_up(plan, before, &present).await;
        op.summary(|summary| {
            if unread.count + unbrought.count > 0 {
                summary.insert("file_errors".into(), json!(unread.count + unbrought.count));
            }
            if unread.again > 0 {
                summary.insert("files_again".into(), json!(unread.again));
            }
            if !missing.is_empty() {
                summary.insert("missing_paths".into(), json!(missing.len()));
            }
        });
        let read = unbrought.count == 0 && (exit_code != EXIT_INCOMPLETE || unread.count == 0 && unread.again > 0);
        let files = op.counted("total_files_processed");
        let lack = looked.as_ref().and_then(|looked| looked.lacks(files, read, &closed));
        if let Some(lack) = &lack {
            self.log(op, &lack.words, SOURCE_QUICKREST);
        }
        // One reason is told, the first: a folder that is not as it was, then what says where the files
        // went, then what is so at each backup perhaps.
        if let Some(lack) = lack.as_ref().filter(|lack| lack.folder) {
            op.warn(lack.code, &lack.words);
        }
        if !links.is_empty() {
            op.warn("paths_are_links", &links.join("; "));
        }
        if let Some(lack) = &lack {
            op.warn(lack.code, &lack.words);
        }
        if !read || !missing.is_empty() {
            op.warn(INCOMPLETE, &incomplete(&missing, &[&unbrought, &unread]));
        }
        // What was lost of files that are still here is there again; what was lost with it, a check says.
        if unread.again > 0 {
            op.warn("backup_mended", &format!("Files stored again: {}", unread.again));
        }
        if let Some(text) = damaged {
            op.warn(SNAPSHOT_DAMAGED, &text);
        }
        let gone = !missing.is_empty();
        let waits = lack.is_some() || gone && self.older_have(op, plan, target, &missing, &present).await;
        lock(&op.state).holds_old = waits;
        if waits {
            op.summary(|summary| {
                summary.insert(LACKS.into(), json!(true));
            });
        }
        if let Some(looked) = &looked {
            let whole = read && missing.is_empty();
            let stood = looked.leaves(files, lack.as_ref(), whole, waits);
            self.remember(op, plan, looked, stood).await;
        }
        Ok(())
    }

    /// restic's backup of folders, run in folder dir or with binds over them: its exit code.
    ///
    /// It looks among all the snapshots for the last one, to read only what changed since, and does not begin when it cannot
    /// load one of them. So it is run again then, with the name of the one to compare with. What it said the first time comes
    /// too, when that was of a damaged one.
    async fn restic_backup(
        &self,
        op: &Operation,
        plan: &Plan,
        target: &Target,
        args: &[String],
        (dir, binds): (Option<&Path>, Option<&Binds>),
        on_json: OnJson<'_>,
    ) -> OpResult<(i32, Option<String>)> {
        let run = async |args: &[String], on_json: OnJson<'_>| match binds {
            Some(binds) => self.restic_bound(op, target, args, on_json, binds).await,
            None => self.restic_in(op, dir, target, args, Some(on_json), None).await,
        };
        let refused = match run(args, &mut *on_json).await {
            Err(err) => err,
            ran => return ran.map(|code| (code, None)),
        };
        let Some(one) = unloaded(refused.text()) else {
            return Err(refused);
        };
        let tag = format!("--tag={}", plan.tag());
        let there = self.restic.snapshots(target, &["--no-lock", &tag], &op.cancel).await?.all;
        let folders = args.iter().position(|arg| arg == "--").map_or(&[][..], |at| &args[at + 1..]);
        let last = last_of(&there, folders);
        let named = last.map_or_else(|| "--force".to_string(), |id| format!("--parent={id}"));
        let text = last.map_or("none".to_string(), |id| id.chars().take(8).collect());
        self.log(
            op,
            &format!("Begun again, compared with the snapshot {text}"),
            SOURCE_QUICKREST,
        );
        let args: Vec<String> = args[..1]
            .iter()
            .cloned()
            .chain([named])
            .chain(args[1..].iter().cloned())
            .collect();
        let code = run(&args, on_json).await?;
        Ok((code, one.damaged.then(|| refused.text().to_string())))
    }

    /// What the backups of a plan were made of: nothing when nobody knows.
    async fn backed_up(&self, plan: &Plan) -> Before {
        let (history, key) = (Arc::clone(&self.history), format!("{BACKED_UP}{}", plan.id));
        let kept = tokio::task::spawn_blocking(move || history.get_meta(&key)).await;
        let text = kept.ok().and_then(Result::ok).flatten().unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Whether each of these folders was in some backup of a plan, by itself or in another one: only what changed since
    /// is read of it.
    pub(super) async fn have_been_read(&self, plan: &Plan, folders: &[String]) -> bool {
        let sets = self.backed_up(plan).await.sets;
        let known: Vec<&String> = sets.iter().flatten().collect();
        !sets.is_empty()
            && folders
                .iter()
                .all(|folder| known.iter().any(|one| config::within(folder, &[one])))
    }

    /// Add to it a backup just made of these folders, in the place of the sets with some of them alone. When
    /// it cannot be written a later backup reads what it had not to.
    async fn keep_backed_up(&self, plan: &Plan, mut before: Before, folders: &[String]) {
        if before.host == self.host && before.covers(folders) {
            return;
        }
        before.host.clone_from(&self.host);
        if !before.covers(folders) {
            before.sets.retain(|set| !set.iter().all(|folder| folders.contains(folder)));
            before.sets.push(folders.to_vec());
            before.sets.drain(..before.sets.len().saturating_sub(SETS_KEPT));
        }
        let (history, key) = (Arc::clone(&self.history), format!("{BACKED_UP}{}", plan.id));
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &json!(before).to_string())).await;
    }

    /// The folders of a plan that are there, those among them that are links, what they stand on, beside
    /// what a backup is compared with (before), and those that do not answer, which nobody looks into.
    async fn look_at_sources(&self, plan: &Plan, stands: &BTreeMap<String, Stand>, before: Stood) -> OpResult<Sources> {
        let silent = self.silent_in(plan).await;
        let own: Vec<String> = plan.paths.iter().filter(|path| !silent.contains(path)).cloned().collect();
        let missing = incomplete(&own, &[]);
        let (plan, roots, stands) = (plan.clone(), self.store.roots.backup.clone(), stands.clone());
        let disks = self.disks.get().cloned();
        let look = move || {
            // With none that answers there is nothing to look for.
            let present = if own.is_empty() && !silent.is_empty() {
                Vec::new()
            } else {
                paths::check_sources(&own, &roots)?
            };
            let links = paths::links_alone(&present);
            let looked = disks.map(|disks| Looked::at(&disks, &plan, &present, &stands, before, &silent));
            Ok((present, links, looked, silent))
        };
        let looked = tokio::task::spawn_blocking(look).await;
        let looked = looked.map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
        looked.map_err(|err: paths::PathError| match err.code {
            // The folders inside a disk that is not mounted: it may be there ten minutes later.
            "paths_missing" => OpError::Failed {
                code: err.code.into(),
                text: missing,
                retry: true,
            },
            _ => err.into(),
        })
    }

    /// One run of restic backup of a plan's database: its dump, streamed into the repository
    /// as one file (Database::file_name). A dump that fails saves nothing.
    pub(super) async fn backup_dump(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        let db = &plan.database;
        let password = self.store.vault().db_password(&plan.id).to_string();
        let redact = Redactor::new(vec![password.clone()]);
        let dump = crate::dbdump::dump(db, &password, &self.store.dump_programs(), &self.store.sockets())
            .map_err(|err| OpError::failed(err.code, &err.text))?;
        let what = if db.name.is_empty() {
            "every database".to_string()
        } else {
            db.name.clone()
        };
        let place = if db.container.is_empty() {
            String::new()
        } else {
            format!(" in {}", db.container)
        };
        self.log(
            op,
            &format!("Dumping {what} ({}{place}) into {}", db.kind, db.file_name()),
            SOURCE_QUICKREST,
        );
        let mut args = vec![
            "backup".to_string(),
            "--json".into(),
            format!("--host={}", self.host),
            format!("--tag={}", plan.tag()),
            format!("--compression={}", repo.compression),
        ];
        args.extend(plan.tags.iter().map(|t| format!("--tag={t}")));
        args.extend(["--stdin".to_string(), format!("--stdin-filename={}", db.file_name())]);
        let mut unread = FileErrors::default();
        op.sends(target);
        let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
            Some("status") => op.progress(progress_of(data)),
            Some(crate::rclone::CARRIED) => op.carried(data),
            Some("error") => {
                unread.add(self, op, "read", data);
            }
            Some("summary") => op.backed_up(data),
            _ => {}
        };
        let mut on_text = self.heard(op);
        let outcome = self
            .restic
            .run_fed(target, &args, Some(&mut on_json), Some(&mut on_text), &dump, &op.cancel)
            .await
            .map_err(|err| {
                if err.code.starts_with("dump_") {
                    // A database that does not answer may answer at the next try.
                    OpError::Failed {
                        code: err.code.clone(),
                        text: redact.apply(&err.text),
                        retry: err.code == "dump_failed",
                    }
                } else {
                    OpError::from(err)
                }
            })?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::Failed {
                code: outcome.code("restic_failed"),
                text: outcome.error_text(),
                retry: outcome.exit_code != EXIT_NO_REPO && outcome.exit_code != EXIT_WRONG_PASSWORD,
            });
        }
        if db.name.is_empty() && db.kind != "postgresql" && !outcome.given.servers_own {
            let who = if db.user.is_empty() { "its user" } else { &db.user };
            op.warn("dump_not_all", &format!("In the dump are the databases that {who} may see"));
        }
        Ok(())
    }

    /// Retention on the repository, then copy to each replica and retention there; a replica's failure is a warning.
    ///
    /// A retention that fails is the end's failure, not the end: the snapshot of this backup is
    /// there, and its copies are made first.
    pub(super) async fn after_backup(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<()> {
        let held = lock(&op.state).holds_old;
        if held && plan.forget {
            self.log(op, RETENTION_WAITS, SOURCE_QUICKREST);
        }
        let forget = plan.forget && !self.protect_snapshots && !held;
        let mut end = Ok(());
        if forget && self.keeps_all(repo).is_some() {
            self.log(
                op,
                &format!("Retention not applied in {}: its storage is append-only", repo.name),
                SOURCE_QUICKREST,
            );
        } else if forget && !self.retention_left(op, &plan.id) {
            let _alone = self.exclusive(op, &repo.id).await?;
            let target = self.with_key_now(target, &repo.id);
            op.phase("retention");
            match self.forget(op, plan, repo, &target).await {
                Ok(removed) => op.summary(|s| {
                    s.insert("forgot".into(), json!(removed));
                }),
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                // The backup is there, and so is that of each night until somebody takes the damaged one away.
                Err(err) if err.code() == SNAPSHOT_DAMAGED => {
                    self.log(op, &format!("Retention not applied: {}", err.text()), SOURCE_QUICKREST);
                    op.warn(SNAPSHOT_DAMAGED, err.text());
                }
                Err(err) => {
                    self.log(op, &format!("Retention failed: {}", err.text()), SOURCE_QUICKREST);
                    end = Err(err);
                }
            }
        }
        self.save_config(op, repo, target).await?;
        self.measure(op, repo, target).await?;
        let mut replicas = Vec::new();
        for replica_id in plan.replicas.iter().map(|r| &r.id) {
            // Taken away from the plan in the meantime.
            if self.store.config().repo(replica_id).is_none() {
                continue;
            }
            // A copy on a disk that is away waits for it to be plugged in: not a failure.
            if let Some(name) = self.waits_for_disk(replica_id) {
                self.log(
                    op,
                    &format!("Not copied to {name}: its disk is not plugged in"),
                    SOURCE_QUICKREST,
                );
                replicas.push(json!({"repo": replica_id, "ok": true, "waiting": "disk_absent"}));
                continue;
            }
            let made = async {
                if let Some(name) = self.disk_not_mounted(replica_id).await {
                    return Err(OpError::failed("disk_not_mounted", &name));
                }
                // First: until it is awake, a share of its machine does not answer.
                self.wake_repo(op, replica_id).await;
                let (replica, mut replica_target) = self.repo(op, replica_id).await?;
                {
                    let mut state = lock(&op.state);
                    state.places.truncate(1);
                    state.places.push((replica.id.clone(), replica.url.clone()));
                }
                replica_target.low_priority = plan.low_priority;
                {
                    let (_slot, _shared) = self
                        .slot_and_shared(
                            BACKUP,
                            &[&repo.storage, &replica.storage],
                            &[&repo.id, &replica.id],
                            &op.cancel,
                        )
                        .await?;
                    let (source, replica_target) = (
                        self.with_key_now(target, &repo.id),
                        self.with_key_now(&replica_target, &replica.id),
                    );
                    let conflict: Vec<&String> = replica_target
                        .env
                        .iter()
                        .filter(|(n, v)| target.env.get(*n).is_some_and(|w| w != *v))
                        .map(|(n, _)| n)
                        .collect();
                    if !conflict.is_empty() {
                        let names: Vec<&str> = conflict.iter().map(|n| n.as_str()).collect();
                        return Err(OpError::failed("replica_env_conflict", &names.join(", ")));
                    }
                    op.phase("replicas");
                    self.log(op, &format!("Copying to {}", replica.name), SOURCE_QUICKREST);
                    // A repository that lets nothing go has every snapshot there was: those that the
                    // copy has forgotten would go there again each night, to be forgotten again. With one
                    // dated later than now the retention would keep that, and the one just made would not
                    // be copied; it waits in the copy too. So it does with some that were not made here.
                    let chosen = forget && self.keeps_all(repo).is_some() && self.keeps_all(&replica).is_none();
                    // Those that there are now: one that is made while these are copied may not be among them.
                    let upto = self.made_last(plan).await;
                    let shown = self.shown(op, repo, &source, Need::Last).await?;
                    let wanted = if chosen
                        && self.ahead(op, plan, repo, &source).await.is_none()
                        && self.made_elsewhere(op, plan, &source).await.is_none()
                    {
                        Some(self.kept_by_retention(op, plan, &source).await?)
                    } else {
                        None
                    };
                    let to = (&replica_target, replica.name.as_str());
                    let damaged = shown.listed.damaged.clone();
                    let which = match self.to_copy(op, plan, wanted, shown.listed, to).await? {
                        Some(ids) => ["--".to_string()].into_iter().chain(ids).collect(),
                        None => vec![format!("--tag={}", plan.tag())],
                    };
                    // With --verbose it says how many bytes there are to copy.
                    let args: Vec<String> = ["copy", "--verbose"].map(str::to_string).into_iter().chain(which).collect();
                    // The backup may have filled the disk that is copied from.
                    self.restic.settle_lock(&source, &op.cancel).await;
                    // Of the last copy alone, when it lacks this snapshot and no other, the time left is all there is.
                    let last = plan.replicas.last().is_some_and(|copy| copy.id == replica.id);
                    let whole = last && self.lacks_one(plan, &replica.id, upto).await;
                    let mut on_count = |count: &Value| op.counts(count, whole);
                    self.restic(op, &replica_target, &args, Some(&mut on_count), Some(&source))
                        .await?;
                    if let Some(when) = shown.lacks {
                        let text =
                            format!("The storage of the plan does not show the snapshot of {when}: the copy is without it");
                        return Err(match damaged.first() {
                            Some(id) => OpError::failed(SNAPSHOT_DAMAGED, &format!("{text}. Damaged there is {id}")),
                            None => OpError::failed("copy_unseen", &text),
                        });
                    }
                    self.remember_copied(plan, &replica.id, upto).await;
                }
                if forget && self.keeps_all(&replica).is_none() && !self.retention_left(op, &plan.id) {
                    let _alone = self.exclusive(op, &replica.id).await?;
                    let replica_target = self.with_key_now(&replica_target, &replica.id);
                    self.forget(op, plan, &replica, &replica_target).await?;
                }
                self.save_config(op, &replica, &replica_target).await?;
                self.tested(&replica, true, "").await;
                Ok(())
            };
            // Cut off for good in the middle: the other copies are made, and this one the next time.
            let result = tokio::select! {
                result = made => result,
                gone = self.cut_off(op, replica_id) => Err(match gone {
                    // By somebody who stopped it already.
                    _ if op.cancel.is_cancelled() => OpError::Cancelled,
                    gone => gone.error(),
                }),
            };
            // Restic may give up before that: why is the same.
            let out = self.waits_for_disk(replica_id);
            let result = match (result, &out) {
                (Err(OpError::Failed { .. }), Some(name)) => Err(OpError::failed("disk_unplugged", name)),
                (result, _) => result,
            };
            match result {
                Ok(()) => replicas.push(json!({"repo": replica_id, "ok": true})),
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                Err(err) => {
                    let err = self.explained(op, replica_id, err).await;
                    self.log(op, &format!("Replica {replica_id} failed: {}", err.text()), SOURCE_QUICKREST);
                    replicas.push(json!({"repo": replica_id, "ok": false, "code": err.code()}));
                    let unplugged = err.code() == "disk_unplugged";
                    op.warn(if unplugged { "copy_unplugged" } else { "replica_failed" }, err.text());
                }
            }
        }
        if !replicas.is_empty() {
            op.summary(|s| {
                s.insert("replicas".into(), Value::Array(replicas));
            });
        }
        end
    }

    /// The size of the repository after a backup (restic stats --mode raw-data, which reads the
    /// index only), in the summary (repo_size, repo_uncompressed) and in history.db's meta
    /// "stats:<repo>": the page draws the use of each storage over time from it. Only a cancel
    /// is an error; a failure is logged.
    pub(super) async fn measure(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<()> {
        op.phase("size");
        let found = {
            let _shared = self.shared(&[&repo.id], &op.cancel).await?;
            let target = self.with_key_now(target, &repo.id);
            self.restic.json(&target, &["stats", "--mode=raw-data"], &op.cancel).await
        };
        match found {
            Ok(data) => {
                let mut stored = pick(
                    &data,
                    &[
                        "total_size",
                        "total_uncompressed_size",
                        "snapshots_count",
                        "compression_ratio",
                    ],
                );
                stored.insert("at".into(), json!(history::now()));
                op.summary(|s| {
                    s.insert("repo_size".into(), data.get("total_size").cloned().unwrap_or(Value::Null));
                    s.insert(
                        "repo_uncompressed".into(),
                        data.get("total_uncompressed_size").cloned().unwrap_or(Value::Null),
                    );
                });
                let history = Arc::clone(&self.history);
                let key = format!("stats:{}", repo.id);
                let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(stored).to_string())).await;
                Ok(())
            }
            Err(err) if err.is_cancelled() => Err(OpError::Cancelled),
            Err(err) => {
                self.log(op, &format!("Cannot measure the repository: {}", err.text), SOURCE_QUICKREST);
                Ok(())
            }
        }
    }

    /// Save the configuration bundle in a repository opened with the global key, when it changed
    /// since the last one saved there or the key did, and keep the last CONFIG_KEEP. Only a
    /// cancel is an error; a failure is a warning.
    pub(super) async fn save_config(&self, op: &Operation, repo: &Repo, target: &Target) -> OpResult<()> {
        // As it is now, not when the backup started: a key change may have given it another key.
        let on_global = || {
            let config = self.store.config();
            config.repo(&repo.id).is_some_and(|r| !r.own_key).then_some(config)
        };
        self.save_config_of(op, repo, target, on_global).await
    }

    /// Save a configuration in a repository, the one that now gives, as long as it gives one (save_config).
    pub(super) async fn save_config_of(
        &self,
        op: &Operation,
        repo: &Repo,
        target: &Target,
        now: impl Fn() -> Option<Arc<config::Config>> + Send + Sync,
    ) -> OpResult<()> {
        let Some(config) = now() else { return Ok(()) };
        let bundle = recovery::bundle(&config, &self.store.vault(), &self.host);
        let fingerprint = bundle["fingerprint"].as_str().unwrap_or_default().to_string();
        let mark = config_mark(&repo.id);
        let history = Arc::clone(&self.history);
        let lookup = mark.clone();
        let saved = tokio::task::spawn_blocking(move || history.get_meta(&lookup))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        if saved.as_deref() == Some(fingerprint.as_str()) {
            return Ok(());
        }
        op.phase("configuration");
        let result = async {
            {
                let _shared = self.shared(&[&repo.id], &op.cancel).await?;
                if now().is_none() {
                    return Ok(false);
                }
                // Sealed with the key that opens the repository: whoever has the one has the other.
                let target = self.with_key_now(target, &repo.id);
                let key = target.password.clone();
                let sealed = tokio::task::spawn_blocking(move || recovery::seal(&bundle, &key).to_string())
                    .await
                    .map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
                let args = vec![
                    "backup".to_string(),
                    "--stdin".into(),
                    format!("--stdin-filename={}", recovery::BUNDLE_FILE),
                    "--json".into(),
                    format!("--tag={CONFIG_TAG}"),
                    format!("--host={}", self.host),
                ];
                let outcome = self.restic.run_input(&target, &args, sealed.into_bytes(), &op.cancel).await?;
                if outcome.exit_code != EXIT_OK {
                    return Err(OpError::failed(&outcome.code("config_backup_failed"), &outcome.error_text()));
                }
                let told = outcome.stdout.split(|byte| *byte == b'\n');
                let mut told = told.filter_map(|line| serde_json::from_slice::<Value>(line).ok());
                if let Some(made) = told.find_map(|line| made_by(&line)) {
                    self.remember_put(PUT_CONFIG, &repo.id, made).await;
                }
                // Noted before the repository is let go: a key change that comes next takes the
                // note away, and it must find it.
                let history = Arc::clone(&self.history);
                let stored = tokio::task::spawn_blocking(move || history.set_meta(&mark, &fingerprint)).await;
                if !matches!(stored, Ok(Ok(()))) {
                    self.logs
                        .add(SOURCE_QUICKREST, &format!("#{} cannot note the configuration saved", op.id));
                }
            }
            // The old ones can wait for the next to be saved: a long restore may be using the repository.
            if self.keeps_all(repo).is_none()
                && let Some(_alone) = self.turns(&repo.id).try_alone(op.id)
            {
                let target = self.with_key_now(target, &repo.id);
                // Not by a count of restic's, which goes by the dates: those of a clock that was ahead would
                // take the place of each new one.
                let asked = [&*format!("--tag={CONFIG_TAG}")];
                let all = self.restic.snapshots(&target, &asked, &op.cancel).await?;
                let old = older(all.all, CONFIG_KEEP);
                if !old.is_empty() {
                    let args: Vec<String> = ["forget", "--"].map(str::to_string).into_iter().chain(old).collect();
                    let outcome = self.restic.run(&target, &args, None, None, None, true, &op.cancel).await?;
                    if outcome.exit_code != EXIT_OK {
                        return Err(OpError::failed(&outcome.code("config_backup_failed"), &outcome.error_text()));
                    }
                }
            }
            Ok(true)
        }
        .await;
        match result {
            Ok(saved) => {
                if saved {
                    self.log(op, &format!("Configuration saved in {}", repo.name), SOURCE_QUICKREST);
                }
                Ok(())
            }
            Err(OpError::Cancelled) => Err(OpError::Cancelled),
            Err(err) => {
                self.log(
                    op,
                    &format!("Configuration not saved in {}: {}", repo.name, err.text()),
                    SOURCE_QUICKREST,
                );
                op.warn("config_backup_failed", err.text());
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last one of the same folders, in whatever order they are, is before a later one of others; without any, the last.
    #[test]
    fn what_a_backup_is_compared_with() {
        let one = |id: &str, day: u32, paths: &[&str]| json!({"id": id, "time": format!("2026-12-{day:02}T03:00:00Z"), "paths": paths});
        let all = [
            one("old", 1, &["/srv", "/home"]),
            one("last", 2, &["/home", "/srv"]),
            one("other", 3, &["/srv"]),
            one("older", 1, &["/srv"]),
        ];
        let folders = ["/srv", "/home"].map(String::from);
        assert_eq!(last_of(&all, &folders), Some("last"));
        assert_eq!(last_of(&all, &folders[..1]), Some("other"));
        assert_eq!(last_of(&all, &["/opt".to_string()]), Some("other"));
        assert_eq!(last_of(&[], &folders), None);
    }
}
