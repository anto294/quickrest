//! The other operations: waking a storage's machine, maintenance with a login typed
//! for it, the console, check, stats, restore, keys, the restore test, the recovery copy,
//! hooks and health check pings.

use super::ahead::newest_first;
use super::folders::Folder;
use super::shown;
use super::{
    Arc, BACKUP, BTreeMap, CANCELLED_HOOK_TIMEOUT, CHECK, COMMAND, CancellationToken, Command, DUMP, Duration, EXIT_OK,
    EXIT_WRONG_PASSWORD, Engine, FileErrors, FilesAlone, HOOK_LAST_WORDS, HOOK_TIMEOUT, KEY_WAIT, Line, Lines, Map, OpError,
    OpResult, Operation, PRUNE, Plan, RESTORE, RETENTION_WAITS, Redactor, Repo, Running, SAME_KEYS, SOURCE_HOOK,
    SOURCE_QUICKREST, SOURCE_RCLONE, SOURCE_RESTIC, SPACE_EVERY, SUCCESS, Shared, Signal, SubmitError, Target, VERIFY,
    VERIFY_FILES, VERIFY_MAX_SIZE, VERIFY_PART, Value, WAKE_FRESH, WARNING, config, config_mark, history, json, keys, lock,
    look, maintenance_target, new_session, notify, paths, pick, progress_of, random, recovery, unchanged_source_hash,
};
use crate::alive;
use crate::checked;
use crate::history::{Filter, Record};
use crate::restic::{BARE, DAMAGED, FileError};
use crate::restoring::{self, Request};
use crate::steps;
use crate::storage::PACKS_PREFIX;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Write as _;
use tokio::io::AsyncRead;

/// What restic says when the service behind rclone refuses something, whatever it was, and when rclone waits
/// for one that does not answer until restic waits for it no more.
const RELAYED: [&str; 2] = ["500 Internal Server Error", "error talking HTTP to rclone"];
/// How long a repository that a check found damaged is asked whether it is still there, at most.
const OPENS_WITHIN: Duration = Duration::from_secs(60);
/// The page's code of a check of a repository that shows none of the snapshots that were made there.
pub const NO_SNAPSHOT_LEFT: &str = "check_no_snapshot";
/// What restic says of a snapshot whose file is not as it was written: it lists none then.
const UNREADABLE_SNAPSHOT: &str = "failed to load snapshot";
/// The page's code of a restore with files that could not be written, all the others in their place.
const UNWRITTEN: &str = "restore_unwritten";
/// How often a restore in place looks at the backups of its plan that it waits for.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// Whether a backup, by its summary, made its copy to a repository.
fn copied_to(summary: &Value, repo: &str) -> bool {
    let to_it = |copy: &Value| copy["repo"] == repo && copy["ok"] == true && copy["waiting"].is_null();
    summary["replicas"].as_array().is_some_and(|copies| copies.iter().any(to_it))
}

impl Engine {
    /// Wake the machine of a repository's storage before the operation uses it (wake).
    pub(super) async fn wake_repo(&self, op: &Operation, repo_id: &str) {
        let storage = self.store.config().repo(repo_id).map(|r| r.storage.clone());
        if let Some(storage) = storage {
            self.wake(op, &storage).await;
        }
    }

    /// Wake the machine of a storage (Wake-on-LAN) before the operation uses it, when it has a
    /// MAC and was not woken in the last WAKE_FRESH, and wait until it answers (at most its
    /// wake_wait). A machine that does not answer is logged; the operation goes on and fails
    /// if it must. Every storage an operation uses is woken: its repository's, the one a plan
    /// reads its files from, and each replica's.
    pub(super) async fn wake(&self, op: &Operation, storage_id: &str) {
        let Some(storage) = self.store.config().storage(storage_id).cloned() else {
            return;
        };
        let Some(mac) = crate::wake::parse_mac(&storage.wake_mac) else {
            return;
        };
        if lock(&self.woken).get(&storage.id).is_some_and(|at| at.elapsed() < WAKE_FRESH) {
            return;
        }
        let broadcast = storage.wake_broadcast.parse().unwrap_or(std::net::Ipv4Addr::BROADCAST);
        if let Err(err) = crate::wake::send(mac, broadcast) {
            self.log(op, &format!("Cannot wake {}: {err}", storage.name), SOURCE_QUICKREST);
            return;
        }
        self.log(
            op,
            &format!("Waking {} ({})", storage.name, storage.wake_mac),
            SOURCE_QUICKREST,
        );
        let wait = Duration::from_secs(u64::try_from(storage.wake_wait).unwrap_or(0));
        if crate::wake::wait_for(storage.wake_address(), wait, &op.cancel).await {
            lock(&self.woken).insert(storage.id.clone(), std::time::Instant::now());
            self.log(op, &format!("{} is awake", storage.name), SOURCE_QUICKREST);
        } else {
            self.log(
                op,
                &format!("{} did not answer within {}s", storage.name, storage.wake_wait),
                SOURCE_QUICKREST,
            );
        }
    }

    /// The maintenance of a repository on an append-only storage: the plan's retention and a
    /// prune, through a login that may delete, typed in the page and kept in memory only. A
    /// REST server is reached at the maintenance address (a second server without
    /// --append-only) with that login; an rclone storage with the options typed over its own
    /// (RCLONE_CONFIG_<REMOTE>_<OPTION>, which rclone reads before rclone.conf).
    pub(super) async fn maintain(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, mut target) = self.repo(op, &op.repo).await?;
        let config = self.store.config();
        let storage = config
            .storage(&repo.storage)
            .cloned()
            .ok_or_else(|| OpError::failed("storage_unknown", ""))?;
        let plan = config
            .plan(&repo.plan)
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        let params = lock(&op.params).clone();
        let login: BTreeMap<String, String> = params
            .get("login")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let login = self.maintenance_login(&storage, login).await?;
        maintenance_target(
            &storage,
            &repo,
            &mut target,
            params.get("address").and_then(Value::as_str),
            &login,
        )?;
        let retention =
            params.get("retention").and_then(Value::as_bool).unwrap_or(false) && plan.forget && !plan.retention.empty();
        let prune = params.get("prune").and_then(Value::as_bool).unwrap_or(false);
        let (_slot, _alone) = self.slot_and_exclusive(op, PRUNE, &[&repo.storage], &repo.id).await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        self.log(
            op,
            &format!("Maintenance of {} with a login typed now", repo.name),
            SOURCE_QUICKREST,
        );
        if retention && self.retention_waits(&plan.id).await {
            self.log(op, RETENTION_WAITS, SOURCE_QUICKREST);
            op.warn("retention_waits", RETENTION_WAITS);
        } else if retention {
            op.phase("retention");
            let removed = self.forget(op, &plan, &repo, &target).await?;
            op.summary(|s| {
                s.insert("forgot".into(), json!(removed));
            });
        }
        if prune {
            op.phase("prune");
            self.prune_held(op, &repo, &target).await?;
        }
        Ok(())
    }

    /// The login typed for a maintenance as the storage's programs want it: for an rclone
    /// storage, each option rclone keeps obscured (its passwords: SFTP's, WebDAV's, SMB's)
    /// is obscured. rclone reveals such a value wherever it reads it, its environment
    /// included: given as typed, the login would never work.
    pub(super) async fn maintenance_login(
        &self,
        storage: &crate::config::Storage,
        mut login: BTreeMap<String, String>,
    ) -> OpResult<BTreeMap<String, String>> {
        if storage.kind != "rclone" {
            return Ok(login);
        }
        for (name, value) in &mut login {
            if value.is_empty() || !crate::providers::obscured(&storage.rclone_type, name) {
                continue;
            }
            let (rclone, _) = self
                .sources
                .get()
                .ok_or_else(|| OpError::failed("rclone_failed", "rclone is not set"))?;
            *value = rclone
                .obscure(value)
                .await
                .map_err(|err| OpError::failed(err.code, "rclone cannot obscure the password typed"))?;
        }
        Ok(login)
    }

    /// A command of the restic console on a repository, alone on it. The words are checked
    /// again here, whoever queued them. Its output goes to the operation's log only (the
    /// last LOG_LINES lines), not to QuickRest's log: a listing can be long. One that writes packs
    /// where it runs has a folder of its own, that goes with it: what could be read of them is in
    /// the repository again by then.
    pub(super) async fn command(&self, op: &Operation) -> OpResult<()> {
        let words: Vec<String> = lock(&op.params)
            .get("args")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let (args, writes) = crate::console::check_command(&words).map_err(|code| OpError::failed(code, ""))?;
        // PROTECT_SNAPSHOTS: nothing from the console changes the snapshots either.
        if writes && self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, target) = self.repo(op, &op.repo).await?;
        if writes && let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        // Deletions wait: the console deletes no snapshot, it would not wait.
        if crate::console::deletes_snapshots(&args) && self.delete_delay() > 0 {
            return Err(OpError::failed("deletions_delayed", ""));
        }
        // A prune or a check typed here keeps to the storage's places, as a queued one does.
        let heavy = if crate::console::is_heavy(&args) { PRUNE } else { COMMAND };
        let (_slot, _alone) = self.slot_and_exclusive(op, heavy, &[&repo.storage], &repo.id).await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        self.log(op, &format!("$ restic {}", args.join(" ")), SOURCE_RESTIC);
        // One that is typed here is listened to as the plan's own.
        let prunes = args.first().is_some_and(|name| name == "prune");
        let mut watched = if prunes {
            Some(self.watched(op, &repo, &target).await?)
        } else {
            None
        };
        if crate::console::deletes_snapshots(&args) {
            self.not_waited_for(&repo.id, None).await;
        }
        let stop = watched.as_ref().map_or_else(|| op.cancel.clone(), |one| one.stop.clone());
        let mut on_text = |text: &str| {
            lock(&op.state).push_log(text, true);
            if let Some(watched) = &mut watched {
                watched.hears(text);
            }
        };
        let mut on_count = |count: &Value| op.counts(count, false);
        let outcome = if crate::console::writes_packs(&args) {
            let failed = |err: std::io::Error| OpError::failed("save_failed", &err.to_string());
            std::fs::create_dir_all(&self.tmp_dir).map_err(failed)?;
            let packs = tempfile::Builder::new()
                .prefix(PACKS_PREFIX)
                .tempdir_in(&self.tmp_dir)
                .map_err(failed)?;
            self.restic
                .run_in(
                    packs.path(),
                    &target,
                    &args,
                    Some(&mut on_count),
                    Some(&mut on_text),
                    &op.cancel,
                )
                .await
        } else {
            self.restic
                .run(&target, &args, Some(&mut on_count), Some(&mut on_text), None, false, &stop)
                .await
        };
        if let Some(watched) = &watched {
            watched.went()?;
        }
        let outcome = outcome?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::Failed {
                code: outcome.code("restic_failed"),
                text: outcome.error_text(),
                retry: false,
            });
        }
        Ok(())
    }

    /// restic check, reading the share of the data the repository asks for; with "*/m", the
    /// slice after the last one checked whole (history.db's meta "check_slice:<repo>").
    pub(super) async fn check(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(op, &op.repo).await?;
        let mut args = vec!["check".to_string()];
        let mut slice = None;
        if let Some(slices) = repo.check_subset.strip_prefix("*/").and_then(|m| m.parse::<u64>().ok()) {
            let history = Arc::clone(&self.history);
            let key = format!("check_slice:{}", repo.id);
            let last = tokio::task::spawn_blocking(move || history.get_meta(&key))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
            let next = last % slices + 1;
            slice = Some(next);
            args.push(format!("--read-data-subset={next}/{slices}"));
            op.summary(|s| {
                s.insert("slice".into(), json!(format!("{next}/{slices}")));
            });
        } else if !repo.check_subset.is_empty() {
            args.push(format!("--read-data-subset={}", repo.check_subset));
        }
        {
            let (_slot, alone) = self.slot_and_exclusive(op, CHECK, &[&repo.storage], &repo.id).await?;
            // It reads all of it for hours, perhaps, and writes nothing.
            alone.lets_read();
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            // First: what the storage does not show yet restic would say not to exist. Of a snapshot that cannot be read,
            // and of no other then, the check tells.
            let shown = match self.shown(op, &repo, &target, &shown::ALL).await {
                Err(err) if err.text().contains(UNREADABLE_SNAPSHOT) => None,
                shown => Some(shown?),
            };
            if let Err(err) = self.restic(op, &target, &args, None, None).await {
                return Err(self.found_wrong(op, &target, err).await);
            }
            // restic finds no error where it sees no snapshot, as in a folder that nobody may read any more; nor where it does
            // not see one of them.
            if let Some(shown) = shown {
                if shown.there == 0 && !self.never_written(&repo).await {
                    return Err(OpError::failed(NO_SNAPSHOT_LEFT, ""));
                }
                if let Some(when) = shown.lacks {
                    let text = format!("The snapshot of {when} is not there, the last one that was put there");
                    op.warn("check_unseen", &text);
                }
            }
        }
        if let Some(next) = slice {
            let history = Arc::clone(&self.history);
            let key = format!("check_slice:{}", repo.id);
            let saved = tokio::task::spawn_blocking(move || history.set_meta(&key, &next.to_string())).await;
            if !matches!(saved, Ok(Ok(()))) {
                self.logs
                    .add(SOURCE_QUICKREST, &format!("#{} cannot save the slice checked", op.id));
            }
        }
        self.tested(&repo, true, "").await;
        Ok(())
    }

    /// Why a check failed, as it is told. What the storage did not give is not damage, whatever restic says of it and of how to
    /// repair it: the log says that after its words. Nor is a repository damaged that is not there any more at the end, as on a
    /// server whose proxy has no such place while it starts again: all its files are missing then.
    async fn found_wrong(&self, op: &Operation, target: &Target, err: OpError) -> OpError {
        if err.code() == checked::INCOMPLETE {
            let text =
                "What is said above to be damaged, or not to be there, is what the storage did not give: do not repair it";
            self.log(op, text, SOURCE_QUICKREST);
        }
        if err.code() != DAMAGED {
            return err;
        }
        // Of one that does not answer in that time nobody can tell.
        let opens = tokio::time::timeout(OPENS_WITHIN, self.answers(target, &op.cancel)).await;
        match opens {
            Ok(Err(gone)) if gone.code() == "repo_missing" => gone,
            _ => err,
        }
    }

    /// restic stats in raw-data mode: the size the repository takes.
    pub(super) async fn stats(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(op, &op.repo).await?;
        let data = {
            let _shared = self.shared(&[&repo.id], &op.cancel).await?;
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            self.restic.json(&target, &["stats", "--mode=raw-data"], &op.cancel).await?
        };
        let summary = pick(
            &data,
            &[
                "total_size",
                "total_uncompressed_size",
                "snapshots_count",
                "compression_ratio",
                "total_blob_count",
            ],
        );
        let mut stored = summary.clone();
        stored.insert("at".into(), json!(history::now()));
        op.summary(|s| *s = summary);
        let history = Arc::clone(&self.history);
        let key = format!("stats:{}", repo.id);
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(stored).to_string())).await;
        self.measure_space(&repo.storage).await;
        Ok(())
    }

    /// A failure on a repository, with what its storage says for itself where restic does not know: for all
    /// that goes wrong with a server of S3, rclone tells it "500 Internal Server Error", and restic tries again
    /// for a quarter of an hour. So a key that is taken no more, or a server that is off, is told as it is.
    pub(super) async fn explained(&self, op: &Operation, repo: &str, err: OpError) -> OpError {
        let (text, retry) = match &err {
            OpError::Failed { code, text, retry }
                if ["restic_failed", checked::INCOMPLETE].contains(&code.as_str())
                    && RELAYED.iter().any(|said| text.contains(said)) =>
            {
                (text.clone(), *retry)
            }
            _ => return err,
        };
        let config = self.store.config();
        let storage = config.repo(repo).and_then(|repo| config.storage(&repo.storage));
        let (Some((rclone, _)), Some(storage)) = (self.sources.get(), storage) else {
            return err;
        };
        let Some(remote) = config.remote(&storage.id) else {
            return err;
        };
        let asked = tokio::select! {
            asked = rclone.test(remote, "") => asked,
            () = op.cancel.cancelled() => return err,
        };
        // Of a top that is not shown, or that cannot be read for a reason nobody knows, nothing is learned.
        let Some(said) = asked
            .err()
            .filter(|said| ![crate::rclone::NOT_SHOWN, "storage_missing", "rclone_failed"].contains(&said.code))
        else {
            return err;
        };
        let secrets = self.store.vault().storage_secrets(&storage.id, &storage.secret_names);
        let words = Redactor::new(secrets.into_values()).apply(&said.text);
        self.log(op, &format!("{} says: {words}", storage.name), SOURCE_RCLONE);
        // The address that does not answer is in the words: an operation keeps no values of its code.
        let code = if said.params.is_null() {
            said.code
        } else {
            "storage_unreachable"
        };
        OpError::Failed {
            code: code.into(),
            text: format!("{words}\n{text}"),
            retry,
        }
    }

    /// Ask an rclone storage how much room it has (rclone about), at most every SPACE_EVERY,
    /// for the forecast of when it is full: kept in history.db as space:<storage>, with when.
    /// A backend that cannot tell, or a failure, leaves the last measure as it is.
    pub(super) async fn measure_space(&self, storage: &str) {
        let Some((rclone, _)) = self.sources.get().cloned() else {
            return;
        };
        let Some(remote) = self.store.config().remote(storage).cloned() else {
            return;
        };
        let key = format!("space:{storage}");
        let history = Arc::clone(&self.history);
        let read = key.clone();
        let last = tokio::task::spawn_blocking(move || history.get_meta(&read))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if last
            .and_then(|l| l.get("at").and_then(Value::as_f64))
            .is_some_and(|at| crate::clock::younger(at, history::now(), SPACE_EVERY))
        {
            return;
        }
        let Ok(mut space) = rclone.about(&remote).await else {
            return;
        };
        space.insert("at".into(), json!(history::now()));
        let history = Arc::clone(&self.history);
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&key, &Value::Object(space).to_string())).await;
    }

    /// A restore (restoring.rs): into a new folder, into a folder chosen, or in place.
    ///
    /// In place it may first back up the plan (so the restore can be undone), keeps the
    /// plan's backups waiting while it writes, and runs the plan's restore hooks around it:
    /// the one after runs however the restore ended, so what the one before stopped is
    /// started again. So it is with the containers of a plan that has them stand still.
    pub(super) async fn restore(self: &Arc<Self>, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(op, &op.repo).await?;
        let params = lock(&op.params).clone();
        let request = Request::parse(&params).map_err(|code| OpError::failed(code, ""))?;
        let plan = self.store.config().plan(&repo.plan).cloned();
        op.summary(|s| {
            s.insert("target".into(), json!(request.shown()));
            s.insert("into".into(), params.get("into").cloned().unwrap_or_else(|| json!("new")));
            if request.writes_over() {
                s.insert("existing".into(), json!(request.existing.name()));
            }
            if let Some(by) = params.get("by") {
                s.insert("by".into(), by.clone());
            }
        });
        if !request.in_place() {
            return self.restore_runs(op, &request, plan.as_ref(), (&repo, &target), None).await;
        }
        let plan = plan.ok_or_else(|| OpError::failed("restore_in_place_unsupported", ""))?;
        // Refused before the backup and the hooks when it cannot run at all; a hook may mount what is away.
        self.restore_plan(op, &request, Some(&plan), false).await?;
        if plan.hooks.restore_before.is_empty() && !request.without_disk {
            self.refuse_away(op, &request, Some(&plan)).await?;
        }
        self.start(op);
        let mut gave_way = Vec::new();
        let result = self.restore_alone(op, &request, &plan, (&repo, &target), &mut gave_way).await;
        // Once, whatever came of the restore.
        if let Some(trigger) = gave_way.first() {
            let _ = self.submit_again(&plan.id, trigger).await;
        }
        result
    }

    /// A restore in place, with the plan's files for itself: the backup first, the plan's commands around it.
    /// The backups that gave way go to gave_way (Engine::give_way).
    async fn restore_alone(
        self: &Arc<Self>,
        op: &Operation,
        request: &Request,
        plan: &Plan,
        (repo, target): (&Repo, &Target),
        gave_way: &mut Vec<String>,
    ) -> OpResult<()> {
        let mut target = target.clone();
        if request.backup_first {
            self.backup_before(op, plan, gave_way).await?;
        }
        let _alone = self.files_for(op, &plan.id, gave_way).await?;
        // Its turn on the repository before the plan's command, which may stop what uses the files, and before its
        // containers are stopped: a prune that is under way there may go on for hours.
        let turn = if plan.hooks.restore_before.is_empty() && !Self::stands_still(plan) {
            None
        } else {
            Some(self.reads_first(op, &repo.id, &mut target).await?)
        };
        let result = async {
            if !plan.hooks.restore_before.is_empty() {
                op.phase("before_hook");
                let name = &plan.hooks.restore_before;
                self.hook(op, plan, repo, name, "restore_before", "", &op.cancel, HOOK_TIMEOUT)
                    .await?;
            }
            let mut still = self.still_for_restore(op, request, plan).await?;
            op.phase("restore");
            let restored = self.restore_runs(op, request, Some(plan), (repo, &target), turn).await;
            self.go_on(op, &mut still, false).await;
            restored
        }
        .await;
        if plan.hooks.restore_after.is_empty() {
            return result;
        }
        op.phase("after_hook");
        // After a cancel the hook still runs, briefly, with a token of its own.
        let (error, limit) = match &result {
            Ok(()) => ("", HOOK_TIMEOUT),
            Err(OpError::Cancelled) => ("cancelled", CANCELLED_HOOK_TIMEOUT),
            Err(err) => (err.text(), HOOK_TIMEOUT),
        };
        let name = &plan.hooks.restore_after;
        let hooked = self
            .hook(op, plan, repo, name, "restore_after", error, &CancellationToken::new(), limit)
            .await;
        // The restore's own failure is the one to tell; the hook's is in the log.
        result.and(hooked)
    }

    /// Have the files of a plan for a restore alone. The backups that read none of them yet give way; one
    /// that reads them is waited for, days perhaps when it is the first, as is another restore that writes
    /// them, and this one says which.
    async fn files_for(&self, op: &Operation, plan: &str, gave_way: &mut Vec<String>) -> OpResult<FilesAlone> {
        let mut files = std::pin::pin!(self.files_alone(plan, &op.cancel));
        let mut told = false;
        loop {
            tokio::select! {
                files = &mut files => return files,
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
            gave_way.extend(self.give_way(plan).await);
            // The first of them: the others wait too.
            let uses = |one: &&Arc<Operation>| one.id != op.id && (one.reads(plan) || self.restores_over(one, plan));
            let other = lock(&self.active).values().find(uses).cloned();
            if let Some(other) = other.filter(|_| !told) {
                op.phase("waits_plan");
                let text = format!("Waiting for operation {} ({}) of the plan to end", other.id, other.kind);
                self.log(op, &text, SOURCE_QUICKREST);
                told = true;
            }
        }
    }

    /// Whether an operation is a restore of a plan in place.
    fn restores_over(&self, op: &Operation, plan: &str) -> bool {
        op.kind == RESTORE
            && lock(&op.params)["into"] == "in_place"
            && self.store.config().repo(&op.repo).is_some_and(|repo| repo.plan == plan)
    }

    /// Refuse a restore that would write in the place of a disk or a share that is not mounted, or in the
    /// container itself, unless it was asked so: then its log says it.
    async fn refuse_away(&self, op: &Operation, request: &Request, plan: Option<&Plan>) -> OpResult<()> {
        let Some((code, words)) = self.restore_away(request, plan).await else {
            return Ok(());
        };
        if !request.without_disk {
            return Err(OpError::failed(code, &words));
        }
        self.log(
            op,
            &format!("{words}: written there all the same, as asked"),
            SOURCE_QUICKREST,
        );
        Ok(())
    }

    /// The folders of this machine that a restore writes in, and in place the shares that are mounted in them too: not
    /// one that the plan leaves out, of which there is nothing to put back.
    pub async fn written_by(&self, request: &Request, plan: Option<&Plan>) -> Vec<String> {
        let mut folders = request.places();
        if let Some(plan) = plan.filter(|_| request.in_place()) {
            let files = crate::held::Files {
                folders: folders.clone(),
                ..plan.into()
            };
            folders.extend(self.shares_in(files).await);
        }
        folders
    }

    /// The runs of restic a restore needs (restoring::runs, off the async threads), once the folders that it writes in
    /// answer.
    async fn restore_plan(
        &self,
        op: &Operation,
        request: &Request,
        plan: Option<&Plan>,
        make: bool,
    ) -> OpResult<Vec<restoring::Run>> {
        let (folders, roots) = (self.written_by(request, plan).await, self.store.roots.clone());
        let writes = [roots.restore.clone(), roots.inplace.clone()].concat();
        self.reach(op, &folders, &writes).await?;
        let (request, plan) = (request.clone(), plan.cloned());
        let held = self.in_use().await?;
        let runs = tokio::task::spawn_blocking(move || restoring::runs(&request, plan.as_ref(), &roots, &held, make))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))??;
        Ok(runs)
    }

    /// Whether none of the folders of a plan is there. Of one that does not answer nobody can tell.
    pub async fn nothing_there(&self, plan: &Plan) -> bool {
        let folders = plan.paths.clone();
        if !alive::silent_still(&folders, alive::BRIEF).await.is_empty() {
            return false;
        }
        let look = move || folders.iter().all(|folder| paths::nothing_at(folder));
        tokio::task::spawn_blocking(look).await.unwrap_or(false)
    }

    /// Back up plan and wait for it, before a restore in place writes over its files. Its snapshot goes
    /// to the restore's summary: restoring that one in place undoes the restore. So it is one that begins
    /// now: what a backup under way has read may have changed since.
    ///
    /// Not with none of the folders there, as after one was deleted by mistake, nor when all that is there
    /// is the empty folder of a disk that is away: the restore can take nothing away then.
    async fn backup_before(self: &Arc<Self>, op: &Operation, plan: &Plan, gave_way: &mut Vec<String>) -> OpResult<()> {
        let nothing = |why: &str| self.log(op, &format!("Nothing to back up first: {why}"), SOURCE_QUICKREST);
        if self.nothing_there(plan).await {
            nothing("none of the plan's folders is there");
            return Ok(());
        }
        let failed = |text: &str| OpError::failed("restore_backup_failed", text);
        let backup = loop {
            drop(self.files_for(op, &plan.id, gave_way).await?);
            match self.submit_backup(&plan.id).await {
                Ok(backup) => break backup,
                // Another one was queued in the meantime.
                Err(SubmitError::Duplicate(_)) => {}
                Err(_) => return Err(failed("the backup could not be queued")),
            }
        };
        op.phase("backup_first");
        self.log(
            op,
            &format!("Waiting for a backup of the plan first (operation {})", backup.id),
            SOURCE_QUICKREST,
        );
        tokio::select! {
            () = backup.finished() => {}
            () = op.cancel.cancelled() => return Err(OpError::Cancelled),
        }
        let (status, code, error, snapshot) = {
            let state = lock(&backup.state);
            (
                state.row.status.clone(),
                state.row.error_code.clone().unwrap_or_default(),
                state.row.error.clone().unwrap_or_default(),
                state.summary.get("snapshot_id").cloned(),
            )
        };
        if code == "paths_unmounted" {
            nothing(&error);
            return Ok(());
        }
        // A warning is a snapshot without what could not be read: said, and gone on with.
        if status != SUCCESS && status != WARNING {
            return Err(failed(&error));
        }
        op.summary(|s| {
            s.insert("backup_operation".into(), json!(backup.id));
            if let Some(snapshot) = snapshot {
                s.insert("backup_snapshot".into(), snapshot);
            }
        });
        Ok(())
    }

    /// Run restic for each run of a restore, the destination made first; the totals of the
    /// runs go to the summary. A restore that found nothing of what was asked fails: restic
    /// itself ends well on a path the snapshot does not hold. turn is its share of the repository,
    /// when it has it already.
    async fn restore_runs(
        &self,
        op: &Operation,
        request: &Request,
        plan: Option<&Plan>,
        (repo, target): (&Repo, &Target),
        turn: Option<Shared>,
    ) -> OpResult<()> {
        self.refuse_away(op, request, plan).await?;
        let runs = self.restore_plan(op, request, plan, true).await?;
        let untouched: Vec<&String> = runs.iter().flat_map(|run| &run.apart).collect();
        for repo in &untouched {
            self.log(op, &format!("Not touched, since QuickRest uses it: {repo}"), SOURCE_QUICKREST);
        }
        if !untouched.is_empty() {
            op.summary(|s| {
                s.insert("untouched".into(), json!(untouched));
            });
        }
        let mut target = target.clone();
        let _shared = match turn {
            Some(shared) => shared,
            None => self.reads_first(op, &repo.id, &mut target).await?,
        };
        let target = &self.with_key_now(&target, &repo.id);
        self.start(op);
        let _works = op.works_in(self.written_by(request, plan).await);
        let keeps = self.keeps_what_is_there(target, &repo.plan, request, &runs, &op.cancel);
        let keeps = keeps.await?;
        for name in keeps.first.iter().flat_map(|run| &run.includes) {
            let text = format!("Restored by itself, for it is another name of a file that is kept as it is here: {name}");
            self.log(op, &text, SOURCE_QUICKREST);
        }
        let themselves = restoring::themselves(request, &runs);
        let runs = [keeps.first, runs, themselves].concat();
        let disks = self.disks_written(op, request, &runs).await?;
        let folders = self.folders_there(op, keeps.folders).await?;
        // Set aside last, once nothing is left to wait for: the file is away from its place
        // only while restic writes the one of the backup.
        let mut kept: Vec<(String, String)> = Vec::new();
        let mut refused = None;
        if request.keep_current {
            let (wanted, roots) = (request.paths.clone(), self.store.roots.inplace.clone());
            let stamp = crate::clock::utc_text("%Y%m%dT%H%M%SZ", 0);
            (kept, refused) = tokio::task::spawn_blocking(move || {
                let mut kept = Vec::new();
                for path in wanted {
                    match paths::set_aside(&path, &stamp, &roots) {
                        Ok(Some(aside)) => kept.push((path, aside)),
                        Ok(None) => {}
                        // Those set aside already are told too: they go back to their place.
                        Err(err) => return (kept, Some(err)),
                    }
                }
                (kept, None)
            })
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
            for (_, aside) in &kept {
                self.log(op, &format!("The file in place is kept as {aside}"), SOURCE_QUICKREST);
            }
        }
        let result = if let Some(err) = refused {
            Err(err.into())
        } else {
            let restored = self.restore_restic(op, request, (repo, target), &runs, &folders).await;
            let lacking = self.folders_back(op, request, folders).await;
            match restored {
                Ok(()) => {
                    if let Some(folder) = lacking {
                        op.warn("restore_folders", &folder);
                    }
                    self.settled(op, disks).await
                }
                err => err,
            }
        };
        // A restore that failed and left nothing where a file was set aside: the file goes
        // back to its place (never over what restic wrote), unless nobody answers there any more.
        let answers = async || alive::silent_still(&request.paths, alive::PATIENT).await.is_empty();
        if result.is_err() && !kept.is_empty() && answers().await {
            let (back, beside) = tokio::task::spawn_blocking(move || {
                kept.into_iter()
                    .partition::<Vec<_>, _>(|(path, aside)| paths::put_back_aside(aside, path))
            })
            .await
            .unwrap_or_default();
            for (path, _) in &back {
                self.log(
                    op,
                    &format!("Nothing was restored: {path} is back in its place"),
                    SOURCE_QUICKREST,
                );
            }
            kept = beside;
        }
        if !kept.is_empty() {
            let names: Vec<&String> = kept.iter().map(|(_, aside)| aside).collect();
            op.summary(|s| {
                s.insert("kept".into(), json!(names));
            });
        }
        result
    }

    /// Run restic for each run of a restore, its numbers summed in the summary; a restore
    /// that found nothing to write, leave or delete is a failure.
    ///
    /// A file that cannot be written keeps nothing else from being restored: not the rest of its folder, as
    /// restic does by itself, nor the folders after it, unless the disk is full. The restore failed all the
    /// same. It is a warning when all the files are there, and only something that goes with them is not
    /// (`FileError::lacking`); and nothing when they have more than in the backup (`FileError::has_more`).
    ///
    /// Of the folders given, which are there and stay as they are, it does not matter what restic could not change, and it
    /// counts them as restored: they are not.
    async fn restore_restic(
        &self,
        op: &Operation,
        request: &Request,
        (repo, target): (&Repo, &Target),
        runs: &[restoring::Run],
        folders: &[Folder],
    ) -> OpResult<()> {
        let mut totals: Map<String, Value> = Map::new();
        // The files that are not there, or not whole, and those without something that goes with them.
        let (mut unwritten, mut bare) = (FileErrors::default(), FileErrors::default());
        let (mut failed, mut stopped) = (None, Ok(()));
        // Those with an attribute that the system gives to each where they are now; the folders that stay, counted by each run
        // that goes through them, and those of them that restic could not change.
        let (mut more, mut stayed, mut unchanged) = (0_u64, 0_u64, 0_u64);
        // A folder to go back to that had nothing in it.
        let mut not_gone_back = None;
        let stay: HashSet<Cow<'_, str>> = folders.iter().map(Folder::told).collect();
        for run in runs {
            let run = match self.sparing(op, request, repo, target, run).await {
                Ok(run) => run,
                Err(err) => {
                    stopped = Err(err);
                    break;
                }
            };
            let args = run.args(&request.snapshot, &repo.plan, false);
            op.fetches(target);
            let told = (unwritten.count, bare.count + more + unchanged);
            stayed += stay.iter().filter(|folder| run.goes_through(folder)).count() as u64;
            let stays = |data: &Value| {
                let place = || {
                    format!(
                        "{}{}",
                        run.target.trim_end_matches('/'),
                        data["item"].as_str().unwrap_or_default()
                    )
                };
                !stay.is_empty() && FileError::of_what_goes_with(data) && stay.contains(place().as_str())
            };
            // restic went through all of it: it says so by its numbers, whatever it could not write. Of each file that
            // it could not make it tells again, at the end, that there is none to give an owner to.
            let (mut through, mut again, mut passed) = (false, 0_u64, 0_u64);
            let mut on_json = |data: &Value| match data.get("message_type").and_then(Value::as_str) {
                Some("status") => op.progress(progress_of(data)),
                Some(crate::rclone::CARRIED) => op.carried(data),
                Some("error") if stays(data) => unchanged += 1,
                Some("error") if FileError::has_more(data) => more += 1,
                Some("error") => match (FileError::lacking(data), FileError::of_no_file(data)) {
                    (Some(verb), _) => drop(bare.add(self, op, verb, data)),
                    (None, true) if again > 0 => again -= 1,
                    (None, of_no_file) => {
                        again += u64::from(!of_no_file);
                        unwritten.add(self, op, "restore", data);
                    }
                },
                Some("summary") => {
                    (through, passed) = (true, restoring::passed(data));
                    for (key, value) in data.as_object().into_iter().flatten() {
                        if let Some(count) = value.as_u64() {
                            let sum = totals.get(key).and_then(Value::as_u64).unwrap_or(0).saturating_add(count);
                            totals.insert(key.clone(), json!(sum));
                        }
                    }
                }
                _ => {}
            };
            let ran = self.restic(op, target, &args, Some(&mut on_json), None).await;
            match ran {
                Ok(_) => {}
                Err(OpError::Failed { code, retry, .. }) if unwritten.count > told.0 => {
                    let full = code == "storage_full";
                    let code = match code.as_str() {
                        // It is the disk where they go that is full, not the storage.
                        "storage_full" => "restore_full".into(),
                        "restic_failed" if through => UNWRITTEN.to_string(),
                        _ => code,
                    };
                    // What ends it, whatever was wrong before: the others are not in their place then.
                    if full || !through {
                        failed = Some((code, retry));
                        break;
                    }
                    failed.get_or_insert((code, retry));
                }
                Err(OpError::Failed { .. }) if through && bare.count + more + unchanged > told.1 => {}
                Err(err) => {
                    stopped = Err(err);
                    break;
                }
            }
            let one = run.clone();
            if through && look(&op.cancel, move || restoring::was_empty(&one, passed)).await? {
                not_gone_back.get_or_insert(run.target);
            }
        }
        unwritten.end(self, op, "restore");
        bare.end(self, op, BARE);
        stopped?;
        // The first file says why; the last lines are often what came of it. No numbers: restic counts what it
        // could not write as written.
        if let Some((code, retry)) = failed {
            let text = unwritten.words();
            return Err(OpError::Failed { code, text, retry });
        }
        if let Some(folder) = not_gone_back {
            return Err(OpError::failed(restoring::ROLLBACK_EMPTY, &folder));
        }
        let count = |key: &str| totals.get(key).and_then(Value::as_u64).unwrap_or(0);
        let counted = ["files_restored", "files_skipped", "files_deleted"].map(count);
        let nothing = counted.iter().sum::<u64>() + more + unchanged == 0;
        // Not among them those that it could not change.
        let written = counted[0].saturating_sub(stayed.saturating_sub(unchanged));
        totals.insert("files_restored".into(), json!(written));
        op.summary(|s| s.extend(totals));
        // A link that the disk does not take, asked for alone: what was made are the folders on the way to it.
        if bare.count > 0 && (nothing || !self.is_any_there(op, request, runs).await?) {
            return Err(OpError::failed(UNWRITTEN, &bare.words()));
        }
        if nothing {
            return Err(OpError::failed("restore_nothing", &request.paths.join(", ")));
        }
        if more > 0 {
            let text = format!("Left to each of {more} files and folders: the attribute that the system gives them there");
            self.log(op, &text, SOURCE_QUICKREST);
        }
        if unchanged > 0 {
            let text = format!(
                "Left as they were: {unchanged} folders, of which restic could not change the owner or the permissions"
            );
            self.log(op, &text, SOURCE_QUICKREST);
        }
        // What is not there before what goes with that which is.
        if let Some(merged) = self.merged(op, request, (repo, target), runs).await? {
            op.warn("restore_merged", &merged);
        }
        if bare.count > 0 {
            op.warn("restore_bare", &bare.words());
        }
        Ok(())
    }

    /// A run that deletes, told to keep what the plan's backups leave out wherever it is:
    /// restic is asked what it would delete (a dry run, nothing written), and what of that
    /// the backups never held stays, with the folder restic would have deleted around it. So does,
    /// on a disk that merges names, what the snapshot has with other capital letters (names_to_keep).
    /// Asked again until nothing of it is left to delete; any other run as it is.
    async fn sparing(
        &self,
        op: &Operation,
        request: &Request,
        repo: &Repo,
        target: &Target,
        run: &restoring::Run,
    ) -> OpResult<restoring::Run> {
        let mut run = run.clone();
        let of = (request.snapshot.as_str(), repo.plan.as_str());
        let names = self.names_to_keep(target, of, &run, &op.cancel).await?;
        let Some(mut spared) = restoring::Spared::of(&run, names) else {
            return Ok(run);
        };
        let refused = || OpError::failed("restore_rollback_filters", &run.target);
        let told = run.excludes.len();
        for pass in 0.. {
            if pass == restoring::SPARE_PASSES {
                return Err(refused());
            }
            spared.pass();
            run.excludes.truncate(told);
            run.excludes.extend(spared.excludes());
            let args = run.deletions_args(&request.snapshot, &repo.plan);
            let mut on_json = |data: &Value| spared.line(data);
            self.restic(op, target, &args, Some(&mut on_json), None).await?;
            if !spared.grew() {
                break;
            }
        }
        let kept = spared.paths();
        if kept.len() > restoring::SPARED_MAX {
            return Err(refused());
        }
        let (same, kept): (Vec<String>, Vec<String>) = kept.into_iter().partition(|path| spared.is_named(path));
        for path in &same {
            let text = format!("Not deleted, for the snapshot has it with other capital letters: {path}");
            self.log(op, &text, SOURCE_QUICKREST);
        }
        for path in &kept {
            self.log(
                op,
                &format!("Kept though the snapshot does not hold it, with what the plan's backups leave out: {path}"),
                SOURCE_QUICKREST,
            );
        }
        if !kept.is_empty() {
            op.summary(|s| {
                let mut all: Vec<Value> = s.get("spared").and_then(Value::as_array).cloned().unwrap_or_default();
                all.extend(kept.iter().map(|path| json!(path)));
                s.insert("spared".into(), json!(all));
            });
        }
        Ok(run)
    }

    /// Change the key of a repository (params new, and own: a key of its own, or the global
    /// one), and save it in the vault before the repository is let go.
    ///
    /// At no moment the vault is without a key that opens the repository, whatever fails or
    /// stops: the new key is added beside the old one, then saved, and only then the old one
    /// is removed. What goes wrong before the save leaves the old key in force. After it the
    /// new one is, and an old key that cannot be removed (the storage refuses deletions) is a
    /// warning: it still opens the repository.
    pub(super) async fn key(&self, op: &Operation) -> OpResult<()> {
        let params = std::mem::take(&mut *lock(&op.params));
        let own = params.get("own").and_then(Value::as_bool).unwrap_or(true);
        // Its own only until all of them have it.
        let to_be_global = params.get("global").and_then(Value::as_bool).unwrap_or(false);
        let new = params.get("new").and_then(Value::as_str).unwrap_or_default().to_string();
        let (repo, _) = self.repo_opened(op, &new).await?;
        if new.is_empty() {
            return Err(OpError::failed("internal_error", "no new key"));
        }
        let alone = tokio::time::timeout(KEY_WAIT, self.exclusive(op, &repo.id))
            .await
            .map_err(|_| OpError::failed("repo_not_free", ""))??;
        let (repo, old) = self.repo_opened(op, &new).await?;
        self.start(op);
        // The key it has already (only where it is from may change, own or global): nothing to
        // add, once it is seen to open it.
        let same = new == old.password;
        let tried = if same {
            let listed = self.restic.json(&old, &["key", "list"], &op.cancel).await;
            listed.map(|_| ()).map_err(OpError::from)
        } else {
            self.add_key(op, &old, &new, None).await
        };
        let (opened, added) = match tried {
            Err(err) if err.code() == "repo_wrong_password" => {
                // The vault lost the key of this repository (up to 0.3.9 a key change whose page
                // was closed did that): its recovery key, when it has one, opens it all the same.
                let recovery = self.store.vault().recovery_key(&repo.id).to_string();
                if recovery.is_empty() {
                    return Err(err);
                }
                let target = Target {
                    password: recovery,
                    ..old.clone()
                };
                let added = new != target.password;
                if added {
                    self.add_key(op, &target, &new, None).await?;
                }
                self.log(
                    op,
                    "The key saved here no longer opened it: opened with the recovery key",
                    SOURCE_QUICKREST,
                );
                (target, added)
            }
            tried => {
                tried?;
                (old.clone(), !same)
            }
        };
        let now = Target {
            password: new.clone(),
            ..old.clone()
        };
        if let Err(err) = self.save_key(&repo.id, own.then_some(&new)).await {
            // Nothing knows the new key: it does not stay in the repository either.
            if added {
                let _ = self.remove_key(op, &now, &opened).await;
            }
            return Err(err);
        }
        self.log(op, "The new key opens the repository, and is saved", SOURCE_QUICKREST);
        // From here on the change is made: nothing below may say that it failed.
        if !same && let Err(err) = self.retire_key(op, &repo, &old, &now).await {
            self.log(
                op,
                &format!("The old key still opens the repository, it was not removed: {}", err.text()),
                SOURCE_QUICKREST,
            );
            op.warn("key_old_kept", err.text());
        }
        drop(alone);
        // The configuration that is there is sealed with the key of before. Without a new one, a machine that is lost
        // until the next backup would not come back with the kit of now.
        let _ = if to_be_global {
            let has_it = || self.store.vault().repo_password(&repo.id) == new;
            let once_all_have_it = || has_it().then(|| Arc::new(self.store.once_global(&new)));
            self.save_config_of(op, &repo, &now, once_all_have_it).await
        } else {
            self.save_config(op, &repo, &now).await
        };
        Ok(())
    }

    /// The repository of a change of its key (Engine::repo). When its own key is not here, since it was
    /// brought back without it, the one given is taken for it: it opens the repository or it is not.
    async fn repo_opened(&self, op: &Operation, given: &str) -> OpResult<(Repo, Target)> {
        let err = match self.repo(op, &op.repo).await {
            Err(err) if err.code() == "own_key_missing" => err,
            done => return done,
        };
        let (config, vault) = self.store.config_and_vault();
        let repo = config.repo(&op.repo).cloned().ok_or(err)?;
        self.look_at_place(op, &repo.url).await?;
        let target = self.store.target_opened(&repo, &vault, given);
        Ok((repo, target))
    }

    /// Save the key of a repository (own: its own, None: the global one), which holds it by
    /// now. The configuration saved there is sealed with the key: it is not as good as saved any more.
    async fn save_key(&self, repo: &str, own: Option<&String>) -> OpResult<()> {
        let history = Arc::clone(&self.history);
        let mark = config_mark(repo);
        let forgotten = tokio::task::spawn_blocking(move || history.delete_meta(&mark)).await;
        if !matches!(forgotten, Ok(Ok(()))) {
            return Err(OpError::failed("save_failed", "history.db cannot be written"));
        }
        self.store
            .set_repo_key(repo, own.map(String::as_str))
            .await
            .map_err(|err| OpError::failed("save_failed", &format!("{err:?}")))
    }

    /// Add a key to a repository (restic key add), beside the one target opens it with. restic
    /// opens it with the new one before it says that it is there.
    async fn add_key(&self, op: &Operation, target: &Target, key: &str, user: Option<&str>) -> OpResult<()> {
        let failed = |err: std::io::Error| OpError::failed("save_failed", &err.to_string());
        std::fs::create_dir_all(&self.tmp_dir).map_err(failed)?;
        // A new file with a random name, mode 0600, removed when this ends (the drop).
        let mut file = tempfile::Builder::new()
            .prefix(".key-")
            .tempfile_in(&self.tmp_dir)
            .map_err(failed)?;
        file.write_all(key.as_bytes()).and_then(|()| file.flush()).map_err(failed)?;
        let mut args = vec!["key".to_string(), "add".into(), format!("--host={}", self.host)];
        args.extend(user.map(|user| format!("--user={user}")));
        args.push(format!("--new-password-file={}", file.path().display()));
        self.restic(op, target, &args, None, None).await.map(|_| ())
    }

    /// Take the old key away from a repository, opening it with the new one, until the old one
    /// opens it no longer: the same password may be there more than once. A failure when it
    /// must stay, or cannot be removed.
    async fn retire_key(&self, op: &Operation, repo: &Repo, old: &Target, now: &Target) -> OpResult<()> {
        let (config, vault) = self.store.config_and_vault();
        if config.storage(&repo.storage).is_some_and(|s| s.append_only) {
            return Err(OpError::failed("storage_append_only", "the storage refuses deletions"));
        }
        if old.password == vault.recovery_key(&repo.id) {
            return Err(OpError::failed("key_old_kept", "it is also the repository's recovery key"));
        }
        for _ in 0..SAME_KEYS {
            if !self.remove_key(op, old, now).await? {
                return Ok(());
            }
        }
        Err(OpError::failed("key_old_kept", "it is there more times than expected"))
    }

    /// Remove from a repository the key that old opens it with (restic key remove), opening it
    /// with another; false when old does not open it.
    async fn remove_key(&self, op: &Operation, old: &Target, with: &Target) -> OpResult<bool> {
        let keys = match self.restic.json(old, &["key", "list"], &op.cancel).await {
            Ok(keys) => keys,
            Err(err) if err.exit_code == Some(EXIT_WRONG_PASSWORD) => return Ok(false),
            Err(err) => return Err(err.into()),
        };
        let used = keys
            .as_array()
            .into_iter()
            .flatten()
            .find(|key| key.get("current").and_then(Value::as_bool) == Some(true))
            .and_then(|key| key.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| OpError::failed("restic_bad_output", "restic does not say which key it used"))?;
        let args = ["key", "remove", "--", used].map(str::to_string);
        self.restic(op, with, &args, None, None).await?;
        Ok(true)
    }

    /// A restore test of the plan's newest snapshot in a repository: see the module's notes.
    pub(super) async fn verify(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(op, &op.repo).await?;
        let (_slot, _shared) = self
            .slot_and_shared(VERIFY, &[&repo.storage], &[&repo.id], &op.cancel)
            .await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        let tag = format!("--tag={}{}", config::PLAN_TAG_PREFIX, repo.plan);
        // Not the one that restic calls the latest, which a clock that was wrong may have dated years ahead.
        let found = self.restic.json(&target, &["snapshots", &tag], &op.cancel).await?;
        let newest = found.as_array().into_iter().flatten().min_by_key(|one| newest_first(one));
        let Some(snapshot) = newest.and_then(|one| one["id"].as_str()).map(str::to_string) else {
            // Its time comes also while the first backup is made, or the first copy, for days perhaps.
            if op.row().trigger != "manual" && self.never_written(&repo).await {
                self.log(op, "Not made: there is no backup to test here yet", SOURCE_QUICKREST);
                return Err(OpError::Cancelled);
            }
            return Err(OpError::failed("no_snapshot", ""));
        };
        // Choose VERIFY_FILES files at random as restic lists them (reservoir sampling). Those with a
        // name that is not UTF-8 cannot be asked for one by one: a restore finds them, this does not.
        let (mut seen, mut untold): (u64, u64) = (0, 0);
        let mut chosen: Vec<Value> = Vec::new();
        let mut on_json = |node: &Value| {
            if node.get("type").and_then(Value::as_str) != Some("file") {
                return;
            }
            if node.get("path").and_then(Value::as_str).is_some_and(restoring::untold) {
                untold += 1;
                return;
            }
            seen += 1;
            if chosen.len() < VERIFY_FILES {
                chosen.push(node.clone());
            } else {
                let pick = u64::from_le_bytes(random::bytes(8).try_into().unwrap_or_default()) % seen;
                if let Some(slot) = usize::try_from(pick).ok().and_then(|i| chosen.get_mut(i)) {
                    *slot = node.clone();
                }
            }
        };
        let args = vec!["ls".to_string(), "--json".into(), "--".into(), snapshot.clone()];
        let listed = self
            .restic
            .run(&target, &args, Some(&mut on_json), None, None, false, &op.cancel)
            .await?;
        if listed.exit_code != EXIT_OK {
            // What the storage did not give is no proof that it cannot be restored.
            let given = listed.not_given.is_none();
            let code = listed.code(if given { "restore_test_failed" } else { "restic_failed" });
            return Err(OpError::failed(&code, &listed.error_text()));
        }
        // Nothing is proved by reading nothing: said, though nothing is known to be wrong with them.
        if chosen.is_empty() && untold > 0 {
            op.warn("restore_test_untold", &format!("Files with such a name: {untold}"));
            return Ok(());
        }
        if chosen.is_empty() {
            return Err(OpError::failed("restore_test_empty", "the newest snapshot has no file"));
        }
        let roots = self.store.roots.backup.clone();
        let (mut compared, mut in_part) = (0, 0);
        for (index, node) in chosen.iter().enumerate() {
            let path = node.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            let size = node.get("size").and_then(Value::as_u64).unwrap_or(0);
            op.progress(
                json!({"files_done": index, "total_files": chosen.len(), "current": path})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            );
            let mut args = DUMP.map(String::from).to_vec();
            args.extend(["--".into(), snapshot.clone(), path.clone()]);
            // Of a large one, the start.
            let part = (size > VERIFY_MAX_SIZE).then_some(VERIFY_PART);
            in_part += usize::from(part.is_some());
            let wanted = part.unwrap_or(size);
            let (read, hash) = self.restic.dump_hash(&target, &args, part, &op.cancel).await?;
            if read != wanted {
                return Err(OpError::failed(
                    "restore_mismatch",
                    &format!("{path}: {read} bytes read back, {wanted} in the snapshot"),
                ));
            }
            let mtime = node.get("mtime").and_then(Value::as_str).unwrap_or_default().to_string();
            let source = (path.clone(), roots.clone());
            // On a share whose server is off there is nothing to compare it with now.
            let answers = !config::within(&path, &roots) || alive::answers_still(&path, alive::PATIENT).await;
            let live = if answers {
                let _works = op.works_in(vec![path.clone()]);
                let read = move || unchanged_source_hash(&source.0, &source.1, size, &mtime, part);
                tokio::select! {
                    read = tokio::task::spawn_blocking(read) => {
                        read.map_err(|err| OpError::failed("internal_error", &err.to_string()))?
                    }
                    () = op.cancel.cancelled() => return Err(OpError::Cancelled),
                }
            } else {
                None
            };
            if let Some(live) = live {
                if live != hash {
                    return Err(OpError::failed(
                        "restore_mismatch",
                        &format!("{path}: what was read back differs from the unchanged source"),
                    ));
                }
                compared += 1;
            }
        }
        let outcome = json!({
            "time": history::now(),
            "snapshot": snapshot,
            "files": chosen.len(),
            "compared": compared,
        });
        let summary = outcome.clone();
        op.summary(|s| {
            s.extend(summary.as_object().cloned().unwrap_or_default());
        });
        let large = if in_part > 0 {
            let mib = |size: u64| size / (1024 * 1024);
            format!(
                " (of {in_part} over {} MiB, the first {})",
                mib(VERIFY_MAX_SIZE),
                mib(VERIFY_PART)
            )
        } else {
            String::new()
        };
        let read = match chosen.len() {
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        self.log(
            op,
            &format!("Restore test: {read} read back{large}, {compared} compared with the source"),
            SOURCE_QUICKREST,
        );
        let history = Arc::clone(&self.history);
        let key = format!("verified:{}", repo.id);
        let stored = tokio::task::spawn_blocking(move || history.set_meta(&key, &outcome.to_string())).await;
        if !matches!(stored, Ok(Ok(()))) {
            self.logs
                .add(SOURCE_QUICKREST, &format!("#{} cannot record the restore test", op.id));
        }
        Ok(())
    }

    /// Add a recovery key to a repository that has none (restic key add), then save it in the
    /// vault. A key added whose save failed is a random one nobody knows: it opens nothing.
    ///
    /// One that is kept is tried: with the plan moved to another storage, or the repository made again
    /// where it was lost, it is of the one before, and the recovery kit would have a key that opens nothing.
    pub(super) async fn recovery(&self, op: &Operation) -> OpResult<()> {
        let repo = self.store.config().repo(&op.repo).cloned();
        let repo = repo.ok_or_else(|| OpError::failed("repo_unknown", ""))?;
        let _shared = self.shared(&[&repo.id], &op.cancel).await?;
        // Opened with the key in force once the lock is held: a key change may have ended meanwhile.
        let (repo, target) = self.repo(op, &op.repo).await?;
        self.start(op);
        let mut key = self.store.vault().recovery_key(&repo.id).to_string();
        let added = key.is_empty() || !self.is_opened_by(op, &target, &key).await?;
        if added {
            if !key.is_empty() {
                let text = "The recovery key kept for it does not open it: it was of the repository before this one";
                self.log(op, text, SOURCE_QUICKREST);
            }
            key = random::token(keys::GENERATED_LENGTH);
            self.add_key(op, &target, &key, Some("recovery")).await?;
            self.store
                .set_recovery_key(&repo.id, &key)
                .await
                .map_err(|err| OpError::failed("save_failed", &format!("{err:?}")))?;
            self.log(op, "Recovery key added", SOURCE_QUICKREST);
        }
        let (history, mark) = (Arc::clone(&self.history), format!("{}{}", recovery::OPENS, repo.id));
        let opens = recovery::opens(&repo.url, &key);
        // Not kept, it is only tried again after the next backup.
        let _ = tokio::task::spawn_blocking(move || history.set_meta(&mark, &opens)).await;
        op.summary(|s| {
            s.insert("added".into(), json!(added));
        });
        Ok(())
    }

    /// Whether a key opens a repository. An error when nobody can tell: it does not answer.
    async fn is_opened_by(&self, op: &Operation, target: &Target, key: &str) -> OpResult<bool> {
        let with = Target {
            password: key.to_string(),
            ..target.clone()
        };
        match self.restic.json(&with, &["cat", "config", "--no-lock"], &op.cancel).await {
            Ok(_) => Ok(true),
            Err(err) if err.exit_code == Some(EXIT_WRONG_PASSWORD) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// Whether no backup was put in a repository yet, as far as the history knows: the first of its plan, or the
    /// first copy to it, has not ended.
    pub(super) async fn never_written(&self, repo: &Repo) -> bool {
        let (history, repo) = (Arc::clone(&self.history), repo.clone());
        let look = move || {
            let filter = Filter {
                kind: Some(BACKUP.into()),
                plan: Some(repo.plan.clone()),
                ..Filter::default()
            };
            let backups = history.list(&filter, None, i64::MAX)?;
            let of_it = |old: &Record| {
                let went = [SUCCESS, WARNING].contains(&old.row.status.as_str());
                went && (repo.id == repo.plan || old.row.summary.as_ref().is_some_and(|told| copied_to(told, &repo.id)))
            };
            Ok::<_, rusqlite::Error>(!backups.iter().any(of_it))
        };
        matches!(tokio::task::spawn_blocking(look).await, Ok(Ok(true)))
    }

    /// After a backup, queue the recovery key of each repository that it wrote and that has none, as one that
    /// was imported, or whose kept one was never seen to open it (recovery::opens).
    pub(super) async fn try_recovery_keys(self: &Arc<Self>, op: &Operation) {
        let summary = op.row().summary.unwrap_or_default();
        let written = |repo: &str| repo == op.repo || copied_to(&summary, repo);
        let (config, vault) = self.store.config_and_vault();
        for repo in config.repos.iter().filter(|repo| written(&repo.id)) {
            let key = vault.recovery_key(&repo.id);
            let (history, mark) = (Arc::clone(&self.history), format!("{}{}", recovery::OPENS, repo.id));
            let seen = tokio::task::spawn_blocking(move || history.get_meta(&mark)).await;
            let seen = seen.ok().and_then(Result::ok).flatten();
            if key.is_empty() || seen.as_deref() != Some(recovery::opens(&repo.url, key).as_str()) {
                // Already queued, or refused by a stop: the next backup asks again.
                let _ = self.submit_recovery(&repo.id).await;
            }
        }
    }

    // ---- hooks and pings ----

    /// Run a hook program, without a shell, with what it may want to know in its environment.
    ///
    /// It never gets a secret: no key, no backend variable, no address of the vault.
    // The hook, what it runs for, and how it may be stopped: all needed, none worth a struct.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn hook(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        name: &str,
        event: &str,
        error: &str,
        cancel: &CancellationToken,
        limit: Duration,
    ) -> OpResult<()> {
        let (folder, hook_name) = (self.store.hooks_dir.clone(), name.to_string());
        let path = tokio::task::spawn_blocking(move || paths::hook(&folder, &hook_name))
            .await
            .map_err(|err| OpError::failed("internal_error", &err.to_string()))?
            .map_err(|err| OpError::failed(err.code, name))?;
        let secrets = self.store.target(repo, None).map(|t| t.secrets()).unwrap_or_default();
        let error: String = Redactor::new(secrets).apply(error).chars().take(2000).collect();
        let (status, snapshot) = {
            let state = lock(&op.state);
            (
                if state.warned {
                    WARNING.into()
                } else {
                    state.row.status.clone()
                },
                state
                    .summary
                    .get("snapshot_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        let env = [
            (
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/sbin:/usr/bin:/sbin:/bin".into()),
            ),
            ("LANG", "C.UTF-8".into()),
            ("QUICKREST_EVENT", event.into()),
            ("QUICKREST_PLAN_ID", plan.id.clone()),
            ("QUICKREST_PLAN_NAME", plan.name.clone()),
            ("QUICKREST_REPO_NAME", repo.name.clone()),
            ("QUICKREST_OPERATION_ID", op.id.to_string()),
            ("QUICKREST_STATUS", status),
            ("QUICKREST_SNAPSHOT_ID", snapshot),
            ("QUICKREST_ERROR", error),
        ];
        self.log(op, &format!("Running the {event} hook {name}"), SOURCE_HOOK);
        let mut command = Command::new(&path);
        command
            .env_clear()
            .envs(env)
            .current_dir("/")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        new_session(&mut command);
        let mut child = command
            .spawn()
            .map_err(|err| OpError::failed("hook_failed", &format!("{name}: {err}")))?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let mut running = Running::new(child).told(steps::running(SOURCE_HOOK, &format!("the {event} hook {name}")));
        let read = async {
            let output = async { tokio::join!(self.hook_lines(op, name, stdout), self.hook_lines(op, name, stderr)) };
            tokio::pin!(output);
            tokio::select! {
                _ = &mut output => running.wait().await,
                // The end of the hook is its own. What it started in the background may hold its
                // output open for as long as it runs: it is left alone, and not waited for.
                status = running.wait() => {
                    if tokio::time::timeout(HOOK_LAST_WORDS, output).await.is_err() {
                        self.log(op, &format!("[{name}] ended; what it started goes on by itself"), SOURCE_HOOK);
                    }
                    status
                }
            }
        };
        let status = tokio::select! {
            status = tokio::time::timeout(limit, read) => status,
            () = cancel.cancelled() => {
                running.stop(Signal::SIGTERM).await;
                return Err(OpError::Cancelled);
            }
        };
        match status {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(OpError::failed(
                "hook_failed",
                &format!("{name} exited with code {}", status.code().unwrap_or(-1)),
            )),
            Ok(Err(err)) => Err(OpError::failed("hook_failed", &format!("{name}: {err}"))),
            Err(_) => {
                running.stop(Signal::SIGKILL).await;
                Err(OpError::failed("hook_timeout", name))
            }
        }
    }

    /// Log what a hook writes on one of its streams, line by line as it comes, to its end.
    async fn hook_lines<R: AsyncRead + Unpin>(&self, op: &Operation, name: &str, stream: Option<R>) {
        let Some(stream) = stream else { return };
        let mut lines = Lines::new(stream, 64 * 1024);
        while let Ok(Some(line)) = lines.next().await {
            let text = match &line {
                Line::Text(text) => text,
                Line::TooLong => "(line too long, skipped)",
            };
            self.log(op, &format!("[{name}] {text}"), SOURCE_HOOK);
        }
    }

    /// Tell the health check of a backup's plan that it starts; a failure to reach it is
    /// logged, never raised.
    pub(super) async fn ping_start(&self, op: &Operation) {
        self.ping(op, "start", "").await;
    }

    /// Tell the health check of a backup's plan how it ended: a warning, a cancel and a
    /// backup that could not start are failures too.
    pub(super) async fn ping_end(&self, op: &Operation, result: &OpResult<()>) {
        let warned = {
            let state = lock(&op.state);
            state.warned.then(|| state.row.error.clone().unwrap_or_default())
        };
        let (event, reason) = match (result, warned) {
            (Err(err), _) => ("fail", err.text().to_string()),
            (Ok(()), Some(reason)) => ("fail", reason),
            (Ok(()), None) => ("success", String::new()),
        };
        self.ping(op, event, &reason).await;
    }

    /// Ping the health check address of a backup's plan, when it has one, with its log so far.
    async fn ping(&self, op: &Operation, event: &str, reason: &str) {
        let plan = op.plan.as_deref().unwrap_or_default();
        let url = self.store.vault().healthcheck_url(plan).to_string();
        if url.is_empty() {
            return;
        }
        let mut log: Vec<String> = lock(&op.state).log.iter().cloned().collect();
        // The line that says why it failed is logged only after this ping.
        if !log.iter().any(|line| line.contains(reason)) {
            log.push(reason.to_string());
        }
        if let Err(err) = notify::ping(&url, event, reason, &log.join("\n")).await {
            self.log(op, &format!("Health check ping failed ({event}): {err}"), SOURCE_QUICKREST);
        }
    }
}
