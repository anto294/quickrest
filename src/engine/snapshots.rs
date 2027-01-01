//! Removing snapshots (now or after a delay), pinning them and adopting those of an
//! imported repository.

use super::ahead::made_at;
use super::shown::made_of;
use super::undo::is_one;
use super::{
    ADOPT_CHUNK, ARCHIVE, CONFIG_TAG, EXIT_OK, Engine, OpError, OpResult, Operation, PIN_TAG, Plan, RESTORE, RETENTION_WAITS,
    Repo, SOURCE_QUICKREST, Target, UNLOCK, Value, config, first_id, has_tag, is_pinned, json, local_time, lock, now_seconds,
    same_snapshot, snapshot_id,
};
use crate::deletions::Removed;
use std::collections::HashSet;

// ---------------------------
//   snapshots_in
// ---------------------------
/// The snapshots that restic forget (with --json) says to "keep" or to "remove", of every group.
fn snapshots_in(stdout: &[u8], what: &str) -> Vec<Value> {
    let groups: Value = serde_json::from_slice(stdout).unwrap_or(Value::Null);
    let groups = groups.as_array().into_iter().flatten();
    let snapshots = groups.filter_map(|group| group.get(what).and_then(Value::as_array)).flatten();
    snapshots.cloned().collect()
}

// ---------------------------
//   ids_of
// ---------------------------
/// The IDs of some snapshots, as restic lists them.
fn ids_of(snapshots: &[Value]) -> Vec<String> {
    let ids = snapshots.iter().filter_map(|snapshot| snapshot["id"].as_str());
    ids.map(str::to_string).collect()
}

// ---------------------------
//   removed_of
// ---------------------------
/// A snapshot that is to be removed, as restic lists it.
fn removed_of(snapshot: &Value) -> Option<Removed> {
    Some((snapshot["id"].as_str()?.to_string(), made_of(snapshot)))
}

// ---------------------------
//   times_of
// ---------------------------
/// When some of them were made.
fn times_of<'a>(removed: impl IntoIterator<Item = &'a Removed>) -> Vec<i64> {
    removed.into_iter().filter_map(|(_, made)| *made).collect()
}

/// Why no snapshot is removed now, for the log.
const TAKEN_FROM: &str = "a restore of this plan, or a download from it, waits or runs";

impl Engine {
    /// Whether somebody takes files out of a plan's snapshots, from its repository or from a copy: a restore, or a
    /// file prepared for download, that is queued or runs, or a download straight from the page.
    fn is_taken_from(&self, plan: &str) -> bool {
        let config = self.store.config();
        let of_it = |op: &Operation| config.repo(&op.repo).is_some_and(|repo| repo.plan == plan);
        let takes = |op: &Operation| [RESTORE, ARCHIVE].contains(&op.kind.as_str());
        lock(&self.active).values().any(|op| takes(op) && of_it(op))
            || config
                .repos
                .iter()
                .any(|repo| repo.plan == plan && self.turns(&repo.id).is_downloaded())
    }

    /// Whether the deletion of snapshots that waited their time is left for later, which the log says: while
    /// somebody takes files out of the plan's snapshots, for one of them may be the one. They are asked for
    /// again within the hour.
    fn deletion_left(&self, op: &Operation, plan: &str) -> bool {
        let left = self.is_taken_from(plan);
        if left {
            self.start(op);
            self.log(op, &format!("Not deleted yet: {TAKEN_FROM}"), SOURCE_QUICKREST);
        }
        left
    }

    /// Whether a plan's retention is left to its next backup, which the log says: while somebody takes files out
    /// of its snapshots, for the one that they are of may be the next to go.
    pub(super) fn retention_left(&self, op: &Operation, plan: &str) -> bool {
        let left = self.is_taken_from(plan);
        if left {
            self.start(op);
            self.log(
                op,
                &format!("Retention left to the next backup: {TAKEN_FROM}"),
                SOURCE_QUICKREST,
            );
        }
        left
    }

    /// restic forget with the plan's retention, on its snapshots only; how many were removed.
    /// With deletions that wait (or some written down before), or a snapshot that is left for a restore to be
    /// undone (undo.rs), delayed_forget does it. None is, with a warning, while the newest snapshot is dated
    /// later than now (ahead.rs), or somebody else makes snapshots of the plan too (elsewhere.rs); nor while
    /// the plan is restored.
    pub(super) async fn forget(&self, op: &Operation, plan: &Plan, repo: &Repo, target: &Target) -> OpResult<u64> {
        if self.retention_left(op, &plan.id) {
            return Ok(0);
        }
        if let Some(words) = self.ahead(op, plan, repo, target).await {
            self.log(op, &format!("Retention not applied: {words}"), SOURCE_QUICKREST);
            op.warn("clock_wrong", &words);
            return Ok(0);
        }
        if let Some(words) = self.made_elsewhere(op, plan, target).await {
            self.log(op, &format!("Retention not applied: {words}"), SOURCE_QUICKREST);
            op.warn("made_elsewhere", &words);
            return Ok(0);
        }
        let (delay, undo) = (self.delete_delay(), self.undo_times(&plan.id).await);
        if delay > 0 || self.deletions.has(&repo.id) || !undo.is_empty() {
            return self.delayed_forget(op, plan, repo, target, (delay, &undo)).await;
        }
        let mut args = vec![
            "forget".to_string(),
            "--json".into(),
            format!("--tag={}", plan.tag()),
            "--group-by=".into(),
            // A pinned snapshot is kept, whatever the counts.
            format!("--keep-tag={PIN_TAG}"),
        ];
        args.extend(plan.retention.args());
        let mut on_text = self.heard(op);
        let outcome = self
            .restic
            .run(target, &args, None, Some(&mut on_text), None, true, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(&outcome.code("forget_failed"), &outcome.error_text()));
        }
        let removed = snapshots_in(&outcome.stdout, "remove");
        let times = removed.iter().filter_map(made_of).collect();
        self.not_waited_for(&repo.id, Some(times)).await;
        let removed = removed.len() as u64;
        self.log(op, &format!("Retention: {removed} snapshots removed"), SOURCE_QUICKREST);
        Ok(removed)
    }

    /// The IDs of the plan's snapshots that its retention keeps in a repository, asked without changing or
    /// locking anything there: the one just made is among them.
    pub(super) async fn kept_by_retention(&self, op: &Operation, plan: &Plan, target: &Target) -> OpResult<Vec<String>> {
        let mut args = vec![
            "forget".to_string(),
            "--json".into(),
            "--dry-run".into(),
            "--no-lock".into(),
            format!("--tag={}", plan.tag()),
            "--group-by=".into(),
            format!("--keep-tag={PIN_TAG}"),
        ];
        args.extend(plan.retention.args());
        let outcome = self.restic.run(target, &args, None, None, None, true, &op.cancel).await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(&outcome.code("forget_failed"), &outcome.error_text()));
        }
        let mut kept = snapshots_in(&outcome.stdout, "keep");
        // None would be every one of them for a copy.
        if kept.is_empty() {
            return Err(OpError::failed("no_snapshot", "the retention keeps nothing"));
        }
        let undo = self.undo_times(&plan.id).await;
        kept.extend(
            snapshots_in(&outcome.stdout, "remove")
                .into_iter()
                .filter(|one| is_one(one, &undo)),
        );
        Ok(ids_of(&kept))
    }

    /// The retention when deletions wait: what restic would remove (a dry run) is written
    /// down, due delay hours from now; only what waited its time, and was not kept, is
    /// forgotten. How many were removed; the summary says how many wait. Those made at one of the times undo are left
    /// (undo.rs).
    pub(super) async fn delayed_forget(
        &self,
        op: &Operation,
        plan: &Plan,
        repo: &Repo,
        target: &Target,
        (delay, undo): (i64, &[i64]),
    ) -> OpResult<u64> {
        let mut args = vec![
            "forget".to_string(),
            "--json".into(),
            "--dry-run".into(),
            format!("--tag={}", plan.tag()),
            "--group-by=".into(),
            // A pinned snapshot is kept, whatever the counts.
            format!("--keep-tag={PIN_TAG}"),
        ];
        args.extend(plan.retention.args());
        let outcome = self.restic.run(target, &args, None, None, None, true, &op.cancel).await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(&outcome.code("forget_failed"), &outcome.error_text()));
        }
        let (left, remove): (Vec<Value>, Vec<Value>) = snapshots_in(&outcome.stdout, "remove")
            .into_iter()
            .partition(|one| is_one(one, undo));
        for one in ids_of(&left) {
            let id: String = one.chars().take(8).collect();
            self.log(op, &format!("Left for a week, to undo a restore: {id}"), SOURCE_QUICKREST);
        }
        let stay = snapshots_in(&outcome.stdout, "keep").len();
        let remove: Vec<Removed> = remove.iter().filter_map(removed_of).collect();
        let now = now_seconds();
        let marked = self
            .deletions
            .retention(&repo.id, &plan.id, &remove, now, delay)
            .await
            .map_err(|failure| OpError::failed(failure.code, &failure.text))?;
        if !marked.now.is_empty() {
            let times = times_of(remove.iter().filter(|(id, _)| marked.now.contains(id)));
            self.not_waited_for(&repo.id, Some(times)).await;
            let mut args = vec!["forget".to_string(), "--".into()];
            args.extend(marked.now.iter().cloned());
            self.restic(op, target, &args, None, None).await?;
            if let Err(err) = self.deletions.done(&repo.id, &marked.now).await {
                self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_QUICKREST);
            }
        }
        let removed = marked.now.len() as u64;
        let text = match marked.next {
            Some(next) => format!(
                "Retention: {removed} snapshots removed, {} waiting to be deleted (the first after {})",
                marked.waiting,
                local_time(next)
            ),
            None => format!("Retention: {removed} snapshots removed"),
        };
        self.log(op, &text, SOURCE_QUICKREST);
        if marked.added > 0 && delay > 0 {
            // One at work removes no more than it keeps: each that goes has left its place to a newer one.
            self.delayed(repo, marked.added, now + delay * 3600, marked.added <= stay);
        }
        op.summary(|s| {
            s.insert("delayed".into(), json!(marked.waiting));
        });
        Ok(removed)
    }

    /// Of the snapshots ids that a queued deletion names, those still to delete: their wait
    /// is over, nobody kept them, and they are in the repository (the deletions of those
    /// gone end here).
    pub(super) async fn chosen_due(
        &self,
        op: &Operation,
        repo: &Repo,
        target: &Target,
        ids: &[String],
    ) -> OpResult<Vec<Removed>> {
        let due: Vec<String> = self
            .deletions
            .chosen_due(&repo.id, now_seconds())
            .into_iter()
            .filter(|d| ids.iter().any(|i| same_snapshot(d, i)))
            .collect();
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let listed = self.restic.json(target, &["snapshots"], &op.cancel).await?;
        // A pinned snapshot is not deleted: its deletion ends here, as that of one gone.
        let all = listed.as_array().into_iter().flatten().filter(|s| !is_pinned(s));
        let there: Vec<Removed> = all.filter_map(removed_of).collect();
        let (mut present, mut gone) = (Vec::new(), Vec::new());
        for id in due {
            match there.iter().find(|(one, _)| same_snapshot(&id, one)) {
                Some((_, made)) => present.push((id, *made)),
                None => gone.push(id),
            }
        }
        if !gone.is_empty() {
            self.log(
                op,
                &format!("{} snapshots to delete are no longer there, or are pinned", gone.len()),
                SOURCE_QUICKREST,
            );
            if let Err(err) = self.deletions.done(&repo.id, &gone).await {
                self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_QUICKREST);
            }
        }
        Ok(present)
    }

    // ---- other operations ----

    /// forget with a plan's retention, alone; or of the snapshots chosen in the page (params
    /// snapshots), at once, or when they waited their time (params delayed: those not kept).
    pub(super) async fn forget_op(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let params = lock(&op.params).clone();
        let chosen: Option<Vec<String>> = params
            .get("snapshots")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect());
        if let Some(ids) = chosen {
            let delayed = params.get("delayed").and_then(Value::as_bool).unwrap_or(false);
            // Deletions wait: one chosen in the page is written down first (the API does).
            if !delayed && self.delete_delay() > 0 {
                return Err(OpError::failed("deletions_delayed", ""));
            }
            let (repo, target) = self.repo(op, &op.repo).await?;
            if let Some(code) = self.keeps_all(&repo) {
                return Err(OpError::failed(code, ""));
            }
            // Before its turn too: a restore that has the repository may take hours, and who waits to have it
            // alone keeps the backups of the plan behind.
            if delayed && self.deletion_left(op, &repo.plan) {
                return Ok(());
            }
            let _alone = self.exclusive(op, &repo.id).await?;
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            if delayed && self.deletion_left(op, &repo.plan) {
                return Ok(());
            }
            let chosen: Vec<Removed> = if delayed {
                self.chosen_due(op, &repo, &target, &ids).await?
            } else {
                let listed = self.restic.json(&target, &["snapshots"], &op.cancel).await?;
                let all = listed.as_array().map(Vec::as_slice).unwrap_or_default();
                let found = |id: &str| {
                    all.iter()
                        .find(|one| one["id"].as_str().is_some_and(|one| same_snapshot(id, one)))
                };
                if ids.iter().filter_map(|id| found(id)).any(is_pinned) {
                    return Err(OpError::failed("snapshot_pinned", ""));
                }
                let made = ids.iter().map(|id| found(id).and_then(made_of)).collect::<Vec<_>>();
                ids.into_iter().zip(made).collect()
            };
            let ids: Vec<String> = chosen.iter().map(|(id, _)| id.clone()).collect();
            if !ids.is_empty() {
                self.not_waited_for(&repo.id, Some(times_of(&chosen))).await;
                let mut args = vec!["forget".to_string(), "--".into()];
                args.extend(ids.iter().cloned());
                self.restic(op, &target, &args, None, None).await?;
                if let Err(err) = self.deletions.done(&repo.id, &ids).await {
                    self.log(op, &format!("The list of deletions was not saved: {err}"), SOURCE_QUICKREST);
                }
            }
            op.summary(|s| {
                s.insert("forgot".into(), json!(ids.len()));
            });
            return Ok(());
        }
        let plan = self
            .store
            .config()
            .plan(op.plan.as_deref().unwrap_or_default())
            .cloned()
            .ok_or_else(|| OpError::failed("plan_unknown", ""))?;
        // A plan kept forever has counts saved for a change of mind, never to be applied.
        if !plan.forget {
            return Err(OpError::failed("retention_forever", ""));
        }
        if plan.retention.empty() {
            return Err(OpError::failed("retention_empty", ""));
        }
        if self.retention_waits(&plan.id).await {
            return Err(OpError::failed("retention_waits", RETENTION_WAITS));
        }
        let (repo, target) = self.repo(op, &op.repo).await?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        // Before its turn too, as a deletion that is due.
        if self.retention_left(op, &plan.id) {
            op.summary(|s| {
                s.insert("forgot".into(), json!(0));
            });
            return Ok(());
        }
        let _alone = self.exclusive(op, &repo.id).await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        let removed = self.forget(op, &plan, &repo, &target).await?;
        op.summary(|s| {
            s.insert("forgot".into(), json!(removed));
        });
        Ok(())
    }

    /// Pin or unpin a snapshot (params snapshot, pinned): the tag config::PIN_TAG is added
    /// to it, or taken away, in the repository asked and in the others of its plan, where
    /// the same backup was copied.
    ///
    /// restic writes a snapshot with another tag as a new one (a new ID, its first ID kept
    /// as "original") and removes the old; a copy keeps the first ID of its source the same
    /// way. So the same backup is found in each repository by that first ID. A replica left
    /// as it was would get the snapshot copied again at the next backup, as a second one.
    /// A repository that cannot be changed now (its storage refuses deletions, its disk is
    /// away, it does not answer) is a warning, never a failure of the one asked.
    pub(super) async fn pin(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let params = lock(&op.params).clone();
        let pinned = params.get("pinned").and_then(Value::as_bool).unwrap_or(true);
        let asked = snapshot_id(params.get("snapshot").and_then(Value::as_str))
            .filter(|id| id != "latest")
            .ok_or_else(|| OpError::failed("snapshot_invalid", ""))?;
        let (repo, target) = self.repo(op, &op.repo).await?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        let first = {
            let _alone = self.exclusive(op, &repo.id).await?;
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            let listed = self.restic.json(&target, &["snapshots"], &op.cancel).await?;
            let found = listed
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| {
                    s.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| same_snapshot(id, &asked))
                })
                .cloned()
                .ok_or_else(|| OpError::failed("snapshot_unknown", &asked))?;
            // The configuration's own snapshots are not a plan's: nothing to keep or let go.
            if has_tag(&found, CONFIG_TAG) {
                return Err(OpError::failed("snapshot_invalid", ""));
            }
            let first = first_id(&found).to_string();
            self.set_pin(op, &target, &[found], pinned).await?;
            first
        };
        let mut changed = 1;
        let others: Vec<Repo> = self
            .store
            .config()
            .repos
            .iter()
            .filter(|r| r.plan == repo.plan && r.id != repo.id)
            .cloned()
            .collect();
        for other in others {
            let result = async {
                if let Some(name) = self.waits_for_disk(&other.id) {
                    return Err(OpError::failed("disk_absent", &name));
                }
                if let Some(code) = self.keeps_all(&other) {
                    return Err(OpError::failed(code, ""));
                }
                // First: until it is awake, a share of its machine does not answer.
                self.wake_repo(op, &other.id).await;
                let (other, other_target) = self.repo(op, &other.id).await?;
                let _alone = self.exclusive(op, &other.id).await?;
                let other_target = self.with_key_now(&other_target, &other.id);
                let listed = self.restic.json(&other_target, &["snapshots"], &op.cancel).await?;
                let same: Vec<Value> = listed
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| first_id(s) == first && !has_tag(s, CONFIG_TAG))
                    .cloned()
                    .collect();
                self.set_pin(op, &other_target, &same, pinned).await?;
                Ok(same.len())
            }
            .await;
            match result {
                Ok(count) => changed += count,
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                Err(err) => {
                    self.log(
                        op,
                        &format!("Not done in {}: {} {}", other.name, err.code(), err.text()),
                        SOURCE_QUICKREST,
                    );
                    op.warn("pin_replica_failed", &other.name);
                }
            }
        }
        op.summary(|s| {
            s.insert("pinned".into(), json!(pinned));
            s.insert("snapshots".into(), json!(changed));
        });
        Ok(())
    }

    /// Make the plan's own the snapshots of its repository that it did not make (those of an
    /// imported repository): its tag is added to them, and the tag of another QuickRest
    /// plan taken away, so its retention counts them and its copies take them. Until then
    /// they are left alone: no retention removes them. How many, in the summary.
    ///
    /// restic writes each again with a new ID and removes the old, so nothing is adopted
    /// where nothing may be removed. The configuration's own snapshots are no plan's.
    ///
    /// A copy that has some of them already, from the plan that this one takes the place of, has them made the plan's
    /// too: else each would be copied there a second time, and the first would stay for good.
    pub(super) async fn adopt(&self, op: &Operation) -> OpResult<()> {
        if self.protect_snapshots {
            return Err(OpError::failed("snapshots_protected", ""));
        }
        let (repo, target) = self.repo(op, &op.repo).await?;
        if let Some(code) = self.keeps_all(&repo) {
            return Err(OpError::failed(code, ""));
        }
        let others = {
            let _alone = self.exclusive(op, &repo.id).await?;
            let target = self.with_key_now(&target, &repo.id);
            self.start(op);
            let others = self.not_of_plan(op, &target, &repo.plan).await?;
            self.make_of_plan(op, &target, &repo.plan, &others).await?;
            others
        };
        // Also those made since the plan has backups here, as by a script that went on until today.
        self.take_as_they_are(&repo.plan, false).await;
        self.log(
            op,
            &format!("{} snapshots are now the plan's", others.len()),
            SOURCE_QUICKREST,
        );
        op.summary(|s| {
            s.insert("adopted".into(), json!(others.len()));
        });
        // What is done to a copy is of that copy alone.
        let config = self.store.config();
        let copies = config.repos.iter().filter(|r| r.plan == repo.plan && r.id != repo.id);
        let copies: Vec<Repo> = copies
            .filter(|_| repo.id == repo.plan && !others.is_empty())
            .cloned()
            .collect();
        for copy in copies {
            match self.adopt_in_copy(op, &copy, &others).await {
                Ok(0) => {}
                Ok(count) => self.log(op, &format!("{count} of them in {} too", copy.name), SOURCE_QUICKREST),
                Err(OpError::Cancelled) => return Err(OpError::Cancelled),
                Err(err) => {
                    let why = format!("Not looked for in {}: {} {}", copy.name, err.code(), err.text());
                    self.log(op, &why, SOURCE_QUICKREST);
                }
            }
        }
        Ok(())
    }

    /// Of the snapshots of a repository that were made a plan's, those that a copy of it has make them the plan's there
    /// too: how many. The same are of the same moment, with the same contents.
    async fn adopt_in_copy(&self, op: &Operation, copy: &Repo, adopted: &[Value]) -> OpResult<usize> {
        if let Some(name) = self.waits_for_disk(&copy.id) {
            return Err(OpError::failed("disk_absent", &name));
        }
        // First: until it is awake, a share of its machine does not answer.
        self.wake_repo(op, &copy.id).await;
        let (copy, target) = self.repo(op, &copy.id).await?;
        let _alone = self.exclusive(op, &copy.id).await?;
        let target = self.with_key_now(&target, &copy.id);
        let same: HashSet<_> = adopted.iter().map(|one| (made_at(one), one["tree"].as_str())).collect();
        let mut there = self.not_of_plan(op, &target, &copy.plan).await?;
        there.retain(|one| made_at(one).is_some() && same.contains(&(made_at(one), one["tree"].as_str())));
        if there.is_empty() {
            return Ok(0);
        }
        if let Some(code) = self.keeps_all(&copy) {
            return Err(OpError::failed(code, ""));
        }
        self.make_of_plan(op, &target, &copy.plan, &there).await?;
        Ok(there.len())
    }

    /// The snapshots of a repository that are not a plan's: another's, or of restic alone.
    async fn not_of_plan(&self, op: &Operation, target: &Target, plan: &str) -> OpResult<Vec<Value>> {
        let tag = format!("{}{plan}", config::PLAN_TAG_PREFIX);
        let mut listed = self.restic.json(target, &["snapshots"], &op.cancel).await?;
        let mut others = listed.as_array_mut().map(std::mem::take).unwrap_or_default();
        others.retain(|s| !has_tag(s, CONFIG_TAG) && !has_tag(s, &tag));
        Ok(others)
    }

    /// Put a plan's tag on snapshots of a repository.
    async fn make_of_plan(&self, op: &Operation, target: &Target, plan: &str, others: &[Value]) -> OpResult<()> {
        // The tags of plans that are no more (another install's), taken away with it.
        let mut stale: Vec<&str> = others
            .iter()
            .filter_map(|s| s.get("tags").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .filter(|t| t.starts_with(config::PLAN_TAG_PREFIX))
            .collect();
        stale.sort_unstable();
        stale.dedup();
        let ids: Vec<&str> = others.iter().filter_map(|s| s.get("id").and_then(Value::as_str)).collect();
        for chunk in ids.chunks(ADOPT_CHUNK) {
            let mut args = vec!["tag".to_string(), format!("--add={}{plan}", config::PLAN_TAG_PREFIX)];
            args.extend(stale.iter().map(|t| format!("--remove={t}")));
            args.push("--".into());
            args.extend(chunk.iter().map(|id| (*id).to_string()));
            self.restic(op, target, &args, None, None).await?;
        }
        Ok(())
    }

    /// Add the pin tag to snapshots of a repository, or take it away; those that have it
    /// already (or not) are left as they are, so their IDs do not change for nothing.
    pub(super) async fn set_pin(&self, op: &Operation, target: &Target, snapshots: &[Value], pinned: bool) -> OpResult<()> {
        let ids: Vec<String> = snapshots
            .iter()
            .filter(|s| is_pinned(s) != pinned)
            .filter_map(|s| s.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "tag".to_string(),
            format!("--{}={PIN_TAG}", if pinned { "add" } else { "remove" }),
            "--".into(),
        ];
        args.extend(ids);
        self.restic(op, target, &args, None, None).await?;
        Ok(())
    }

    /// restic unlock, with the repository held alone.
    pub(super) async fn unlock(&self, op: &Operation) -> OpResult<()> {
        let (repo, target) = self.repo(op, &op.repo).await?;
        let (_slot, _alone) = self.slot_and_exclusive(op, UNLOCK, &[&repo.storage], &repo.id).await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        self.restic(op, &target, &["unlock".to_string()], None, None).await?;
        Ok(())
    }
}
