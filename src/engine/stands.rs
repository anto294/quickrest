//! What the folders of a plan stand on, from one backup to the next.
//!
//! A disk or a share that is not mounted leaves its folder there, empty. Backed up so, all would
//! seem to have been deleted, and the retention would keep that in the place of the good backups. A
//! folder like this is told from one that somebody emptied by what is not mounted there any more:
//! what was at the last whole backup, before the plan's own command, or what fstab wants there. It
//! is not backed up, and with nothing else to back up there is no backup.
//!
//! Of the others only the mounts are read, and whether a folder is empty. One that is not there, or
//! that restic can no longer read, is told by the backup itself: what is looked for here is whether
//! the older ones have it, so that the retention waits.
//!
//! What the last whole backup had is remembered in the history. A machine where the configuration was
//! brought back remembers nothing, and its folders may be empty still: there the repository is asked how
//! many files its newest snapshot of the plan has, and far fewer of them are told, night after night,
//! until they are back or somebody saves the plan as it is.
//!
//! A plan that never had a file is told as well: it may be a folder mounted by a name with a slip in it, for which
//! Docker makes an empty one, and each night would be a success of nothing.
//!
//! A share that is mounted and whose server is off is no empty folder: whoever looks into it waits for as long as that
//! takes. It is asked first whether it answers (alive.rs), and one that does not is left out as one that is not mounted.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::ahead::newest_first;
use super::{Arc, EXIT_OK, Engine, OpError, OpResult, Operation, Plan, SOURCE_QUICKREST, Target, Value, json};
use crate::alive;
use crate::config::within;
use crate::disks::Watch;
use crate::ground::Stand;
use crate::held::left_out;
use crate::history::History;
use crate::paths::{folder_is_empty, real_folder};
use crate::restoring::{Destination, Request};

/// The history's key of what is remembered of a plan, with its ID.
pub const STOOD: &str = "stood:";
/// From so many files on, fewer than half of them on another disk, or where some cannot be read, are
/// told.
const MANY_FILES: u64 = 10;
/// The code of a backup without a folder that is empty, and whose disk is not mounted.
const UNMOUNTED: &str = "part_unmounted";
/// That of one without a folder that does not answer (alive.rs).
pub(super) const PART_SILENT: &str = "part_silent";
/// That of a folder that is not on the disk it was on, and has other files.
const OTHER: &str = "other_disk";
/// That of a plan that has no file any more.
const NONE: &str = "no_files";
/// That of a plan that never had one.
const NEVER: &str = "never_files";
/// That of one with far fewer than its newest snapshot, where nothing is remembered of its backups.
const FEWER: &str = "fewer_files";
/// That of what could not be read, or was not there.
pub(super) const INCOMPLETE: &str = "backup_incomplete";

// ---------------------------
//   Stood
// ---------------------------
/// What a whole backup leaves to the next one: what each folder stood on, of those that were not
/// empty and of what was mounted in them, and how many files there were.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stood {
    /// The files.
    files: u64,
    /// The folders, each with what was mounted there.
    on: BTreeMap<String, Stand>,
    /// When the last backup had less than this one, and who saves the plan after it means it so: the
    /// folders to take as they are from then on, with the count of the files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    doubt: Option<Vec<String>>,
    /// Whether the last backup lacks something that the older ones may have: the retention waits,
    /// also when somebody asks for it.
    #[serde(default)]
    waits: bool,
    /// Whether the files are those of the newest snapshot of the repository, with nothing remembered of a
    /// backup made here that lacks nothing (Engine::compared_with).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    there: bool,
    /// Whether the last backup had no file at all. Once somebody saved the plan after it (doubt is None then), it is
    /// meant to have none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    none: bool,
}

// ---------------------------
//   Lack
// ---------------------------
/// What a backup lacks, beside the last whole one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Lack {
    /// The code of its warning.
    pub(super) code: &'static str,
    /// What is said of it.
    pub(super) words: String,
    /// Whether it is a whole folder, or its disk; else there are only fewer files.
    pub(super) folder: bool,
    /// What Stood::doubt is to be after it: None when a save of the plan as it is does not put it
    /// right.
    doubt: Option<Vec<String>>,
}

// ---------------------------
//   Looked
// ---------------------------
/// The folders of a plan as a backup finds them.
#[derive(Debug, Clone, Default)]
pub(super) struct Looked {
    /// Those whose disk is not mounted, and that are empty: each with what is said of it.
    pub(super) absent: BTreeMap<String, String>,
    /// Those that do not answer, on a share whose server is off: none of them was looked into.
    silent: Vec<String>,
    /// Those that are not empty, and that nothing is mounted at or over any more, as it was at the
    /// last whole backup, each with what is said of it: what is there was under the disk, an older
    /// copy perhaps.
    under: BTreeMap<String, String>,
    /// One that has another disk than at the last whole backup, at the same point.
    moved: Option<String>,
    /// What was remembered of that backup.
    before: Stood,
    /// What is there now.
    now: BTreeMap<String, Stand>,
    /// Those whose files have no number of their own (Watch::unnumbered).
    unnumbered: BTreeSet<String>,
}

// ---------------------------
//   Looked impl
// ---------------------------
impl Looked {
    /// Look at the folders of a plan (present: those that are there), beside what stood where before
    /// its own command (command) and at its last whole backup (before). Not at silent, those that do not
    /// answer. Blocking.
    pub(super) fn at(
        disks: &Watch,
        plan: &Plan,
        present: &[String],
        command: &BTreeMap<String, Stand>,
        before: Stood,
        silent: &[String],
    ) -> Self {
        let (on_silent, reached) = (on_any(disks, silent), reaches(plan));
        let mut looked = Self {
            now: standing(disks, plan, present, silent),
            unnumbered: present.iter().filter(|folder| disks.unnumbered(folder)).cloned().collect(),
            silent: silent.iter().filter(|folder| reached(folder)).cloned().collect(),
            ..Self::default()
        };
        let fstab = disks.wanted_in(&plan.paths);
        let expected = [
            (command, "as it was before the command"),
            (&before.on, "as it was at the last good backup"),
            (&fstab, "as fstab wants it"),
        ];
        let each = expected
            .iter()
            .flat_map(|(stands, who)| stands.iter().map(move |(folder, stand)| (folder.clone(), stand, *who)));
        for (folder, stand, who) in each {
            if looked.absent.contains_key(&folder) || !reached(&folder) || on_silent(&folder) {
                continue;
            }
            // Of an automount that waits nobody can tell: a backup has it mounted.
            let Some(now) = disks.stands(&folder) else { continue };
            // Fstab may name a disk otherwise than the system does: what is at its point is it.
            let same = now.is(stand) || (fstab.get(&folder) == Some(stand) && now.point == stand.point);
            if same || !real_folder(&folder) {
                continue;
            }
            let empty = folder_is_empty(std::path::Path::new(&folder));
            let how = if empty { "is empty" } else { "is not empty" };
            let words = format!("{folder} {how}, and {} is not mounted there, {who}", stand.source);
            if empty {
                looked.absent.insert(folder, words);
            } else if before.on.get(&folder) != Some(stand) {
                // What the plan's command takes away, or fstab wants, may have been so for long.
            } else if within(&now.point, &[&stand.point]) && on_device(&now) == on_device(stand) {
                looked.moved.get_or_insert(folder);
            } else {
                looked.under.insert(folder, words);
            }
        }
        looked.before = before;
        looked
    }

    /// For a plan of a storage's folder, whose copy here stands on no disk of its own: how many files there are is
    /// compared, with those of the last backup that had all of them (before). Where that is known by the repository
    /// alone, only when some could not be read: a folder in a cloud may have been tidied since.
    pub(super) fn by_files(before: Stood, read: bool) -> Self {
        let there = before.there && !read;
        Self {
            before: Stood { there, ..before },
            ..Self::default()
        }
    }

    /// Whether none of these folders has files with a number of their own.
    pub(super) fn unnumbered(&self, folders: &[String]) -> bool {
        !folders.is_empty() && folders.iter().all(|folder| self.unnumbered.contains(folder))
    }

    /// The folders that held something at the last whole backup, and what was mounted in them.
    pub(super) fn known(&self) -> BTreeSet<String> {
        self.before.on.keys().cloned().collect()
    }

    /// What a backup lacks, beside the last whole one; None when it has all. files is how many it has,
    /// read whether every file could be, and closed which folders that the older ones may have could not.
    pub(super) fn lacks(&self, files: u64, read: bool, closed: &[String]) -> Option<Lack> {
        let had = self.before.files;
        let all = |said: &BTreeMap<String, String>| said.values().map(String::as_str).collect::<Vec<_>>().join("; ");
        let folder = |code, words, doubt| {
            Some(Lack {
                code,
                words,
                folder: true,
                doubt,
            })
        };
        if !self.absent.is_empty() {
            return folder(UNMOUNTED, all(&self.absent), None);
        }
        if !self.silent.is_empty() {
            return folder(PART_SILENT, alive::words(&self.silent), None);
        }
        if !self.under.is_empty() {
            return folder(OTHER, all(&self.under), Some(self.under.keys().cloned().collect()));
        }
        if !closed.is_empty() {
            let words = format!("{} cannot be read any more", closed.join(", "));
            return folder(INCOMPLETE, words, None);
        }
        let fewer = had >= MANY_FILES && files < had / 2;
        let where_there_were = format!("there are {files} files where there were {had}");
        if let Some(moved) = self.moved.as_ref().filter(|_| fewer) {
            let words = format!("{moved} is on another disk than at the last good backup, and {where_there_were}");
            return folder(OTHER, words, Some(vec![moved.clone()]));
        }
        let count = |code, words| {
            Some(Lack {
                code,
                words,
                folder: false,
                doubt: Some(Vec::new()),
            })
        };
        let then = if self.before.there {
            "in the last backup that the repository has"
        } else {
            "at the last good backup"
        };
        if files == 0 && had > 0 {
            let were = if had == 1 { "was" } else { "were" };
            let words = format!("there is no file to back up, where there {were} {had} {then}");
            return count(NONE, words);
        }
        if fewer && !read {
            return count(INCOMPLETE, format!("{where_there_were} {then}, and not all could be read"));
        }
        if fewer && self.before.there {
            return count(FEWER, format!("{where_there_were} {then}"));
        }
        let meant = self.before.none && self.before.doubt.is_none();
        if files == 0 && !meant {
            return count(NEVER, "there is no file to back up, and there never was one".into());
        }
        None
    }

    /// What the next backup is to be compared with, after one of so many files that lacks this, or
    /// nothing; whole when every file was read, and every folder there, and waits when the
    /// retention does.
    pub(super) fn leaves(&self, files: u64, lack: Option<&Lack>, whole: bool, waits: bool) -> Stood {
        let before = self.before.clone();
        match lack {
            Some(lack) => Stood {
                doubt: lack.doubt.clone(),
                waits,
                none: files == 0,
                ..before
            },
            None if whole => Stood {
                files,
                on: self.now.clone(),
                doubt: None,
                waits,
                there: false,
                none: before.none && files == 0,
            },
            // What is not there, or could not be read, may still be: of a plan with a file that
            // nobody can read no backup is ever whole.
            None => Stood {
                files: files.max(before.files),
                on: before.on.into_iter().chain(self.now.clone()).collect(),
                doubt: None,
                waits,
                there: false,
                none: before.none && files == 0,
            },
        }
    }

    /// The same after a backup that was not made, as no folder has its disk: that somebody then saves
    /// the plan changes nothing of it.
    pub(super) fn leaves_unmade(&self) -> Stood {
        Stood {
            doubt: None,
            ..self.before.clone()
        }
    }
}

/// Whether a folder is on a disk, and not on a share: in a container its point is there all the same,
/// with what the machine had in its place.
fn on_device(stand: &Stand) -> bool {
    stand.source.starts_with("/dev/")
}

/// Whether a folder is on one of some others, as they really are.
fn on_any<'a>(disks: &'a Watch, others: &[String]) -> impl Fn(&str) -> bool + use<'a> {
    let others: Vec<String> = others.iter().map(|folder| disks.real(folder)).collect();
    move |folder| !others.is_empty() && within(&disks.real(folder), &others)
}

/// Whether a backup of a plan gets to a folder: one of its own, or one inside them that it does not
/// leave out, nor as another filesystem.
fn reaches(plan: &Plan) -> impl Fn(&str) -> bool {
    let left_out = left_out(&plan.into());
    move |folder| {
        let own = plan.paths.iter().any(|path| path == folder);
        let inside = !plan.one_file_system && within(folder, &plan.paths);
        (own || inside) && !left_out(folder)
    }
}

/// What the folders of a plan stand on, and what is mounted in them; of the folders that hold
/// something, and answer (silent are the others). Blocking.
fn standing(disks: &Watch, plan: &Plan, present: &[String], silent: &[String]) -> BTreeMap<String, Stand> {
    let (on_silent, reached) = (on_any(disks, silent), reaches(plan));
    let folders = present.iter().cloned().chain(disks.mounted_in(&plan.paths));
    let there = folders.filter(|folder| reached(folder) && !on_silent(folder) && real_folder(folder));
    let full = there.filter(|folder| !folder_is_empty(std::path::Path::new(folder)));
    full.filter_map(|folder| disks.stands(&folder).map(|stand| (folder, stand)))
        .collect()
}

/// What is remembered of the last whole backup of a plan, None when nothing is. Blocking.
fn remembered(history: &History, plan: &str) -> Option<Stood> {
    let kept = history.get_meta(&format!("{STOOD}{plan}")).ok().flatten()?;
    serde_json::from_str(&kept).ok()
}

/// Whether the last backup of a plan lacks something that the older ones may have. Blocking.
pub fn lacks(history: &History, plan: &str) -> bool {
    stood(history, plan).waits
}

/// The same, with nothing in it when nothing is. Blocking.
fn stood(history: &History, plan: &str) -> Stood {
    remembered(history, plan).unwrap_or_default()
}

impl Engine {
    /// What the folders of a plan stand on now, for one whose own command may take it away.
    pub(super) async fn standing(&self, plan: &Plan) -> BTreeMap<String, Stand> {
        let Some(disks) = self.disks.get().cloned() else {
            return BTreeMap::new();
        };
        let silent = self.silent_in(plan).await;
        let plan = plan.clone();
        let look = move || standing(&disks, &plan, &plan.paths, &silent);
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// The folders that a backup of a plan looks into: its own, and the shares mounted in them.
    pub(super) async fn looked_into(&self, plan: &Plan) -> Vec<String> {
        let mut folders = plan.paths.clone();
        folders.extend(self.shares_in(plan.into()).await);
        folders
    }

    /// Ask the folders of a plan whether they answer, and wait for those that do not yet: the server of a share that
    /// was off may be back. As a try of a backup begins, while nothing stands still for it; what does not answer in
    /// the end is told by the backup itself (silent_in). A cancel is not held up.
    pub(super) async fn call_on(&self, op: &Operation, plan: &Plan) -> OpResult<()> {
        let folders = self.looked_into(plan).await;
        tokio::select! {
            _ = alive::silent(&folders, alive::PATIENT) => Ok(()),
            () = op.cancel.cancelled() => Err(OpError::Cancelled),
        }
    }

    /// Those of the folders that a backup of a plan looks into that do not answer (alive.rs). One that was waited for
    /// already is not once more.
    pub(super) async fn silent_in(&self, plan: &Plan) -> Vec<String> {
        alive::silent_still(&self.looked_into(plan).await, alive::PATIENT).await
    }

    /// What a backup is to be compared with: what is remembered of the last whole one here, or else how many
    /// files the newest snapshot of the plan has in its repository or, when it has none, that of the same
    /// folders.
    pub(super) async fn compared_with(&self, op: &Operation, plan: &Plan, target: &Target) -> Stood {
        let (history, id) = (Arc::clone(&self.history), plan.id.clone());
        let kept = tokio::task::spawn_blocking(move || remembered(&history, &id)).await;
        if let Ok(Some(kept)) = kept {
            return kept;
        }
        let tag = format!("--tag={}", plan.tag());
        // The same folders, whatever plan they were of: on a machine that was set up again by its file
        // (declared.rs), or where the repository was imported, this plan is another one with another ID.
        let folders = |snapshot: &&Value| {
            let of: Option<BTreeSet<&str>> = snapshot["paths"].as_array()?.iter().map(Value::as_str).collect();
            Some(of? == plan.paths.iter().map(String::as_str).collect())
        };
        let mut last: Option<(u64, String)> = None;
        for own in [true, false] {
            // A lock is not waited for, nor taken away: that is the backup's, which says so; and it tells
            // why when nothing can be read.
            let asked = ["snapshots", "--no-lock", &tag];
            let asked = if own { &asked[..] } else { &asked[..2] };
            let listed = self.restic.json(target, asked, &op.cancel).await.unwrap_or_default();
            let all = listed.as_array().into_iter().flatten();
            let of_it = all.filter(|one| own || folders(one) == Some(true));
            let newest = of_it.min_by_key(|one| newest_first(one));
            last = newest.and_then(|snapshot| {
                let files = snapshot["summary"]["total_files_processed"].as_u64()?;
                Some((files, snapshot["id"].as_str().unwrap_or_default().to_string()))
            });
            if newest.is_some() {
                break;
            }
        }
        let files = match &last {
            Some((files, id)) => files.saturating_sub(self.left_out_now(op, plan, target, id).await),
            None => 0,
        };
        Stood {
            files,
            there: last.is_some(),
            ..Stood::default()
        }
    }

    /// How many files of a snapshot of a plan are of what its backups leave out by themselves: the repositories (held.rs)
    /// and what the system makes up (ground::made_up). Until 0.3.12 the first were in it, when they were among its folders,
    /// and until 0.3.13 the others: without them there are far fewer files, and nothing is missing.
    async fn left_out_now(&self, op: &Operation, plan: &Plan, target: &Target, snapshot: &str) -> u64 {
        let held = self.repositories_in(plan.into()).await;
        let mut held: Vec<String> = held.into_iter().filter(|held| held.left_out).map(|held| held.path).collect();
        held.extend(self.made_up_in(plan.into()).await.into_iter().map(|place| place.path));
        if held.is_empty() {
            return 0;
        }
        let mut args: Vec<String> = ["ls", "--json", "--no-lock", "--recursive", "--"].map(String::from).to_vec();
        args.push(snapshot.to_string());
        args.extend(held);
        let mut files = 0;
        let mut count = |item: &Value| files += u64::from(item["type"] == "file");
        let listed = self
            .restic
            .run(target, &args, Some(&mut count), None, None, false, &op.cancel)
            .await;
        // What cannot be listed is taken for files of the plan, as they were counted.
        if listed.is_ok_and(|listed| listed.exit_code == EXIT_OK) {
            files
        } else {
            0
        }
    }

    /// Remember, after a backup, what the next one is to be compared with (Looked::leaves).
    pub(super) async fn remember(&self, op: &Operation, plan: &Plan, looked: &Looked, stood: Stood) {
        if stood == looked.before {
            return;
        }
        let (history, key) = (Arc::clone(&self.history), format!("{STOOD}{}", plan.id));
        let kept = tokio::task::spawn_blocking(move || history.set_meta(&key, &json!(stood).to_string())).await;
        if !matches!(kept, Ok(Ok(()))) {
            self.log(op, "Cannot remember which disks this plan is on", SOURCE_QUICKREST);
        }
    }

    /// Whether an older backup of a plan, of those that are still there, has something of missing, its
    /// folders that are not there now: a disk that is not mounted takes away those inside it. present
    /// are the others, just backed up. When nobody can tell, it has.
    pub(super) async fn older_have(
        &self,
        op: &Operation,
        plan: &Plan,
        target: &Target,
        missing: &[String],
        present: &[String],
    ) -> bool {
        let tag = format!("--tag={}", plan.tag());
        let Ok(listed) = self.restic.json(target, &["snapshots", &tag], &op.cancel).await else {
            return true;
        };
        // One made of a folder over it, when the plan had that one, may have it too; one that the plan
        // still has is in each of them, and says nothing.
        let holds = |path: &str| {
            let of = |folder: &String| within(folder, &[path]) || within(path, &[folder]);
            present.iter().all(|other| other != path) && missing.iter().any(of)
        };
        let paths = |snapshot: &Value| snapshot["paths"].as_array().cloned().unwrap_or_default();
        let mut all = listed.as_array().into_iter().flatten().flat_map(paths);
        all.any(|path| path.as_str().is_some_and(holds))
    }

    /// What a restore would write in the place of, with its code and in words. A disk or a share that is not
    /// mounted: what fstab mounts there, or, in place, what the files were on at the last good backup of their
    /// plan; they would go on the disk under it, fill it perhaps, and be out of sight once it is mounted. Or
    /// nothing at all: the files of the container that QuickRest runs in, which go away with it (ground::inside).
    pub async fn restore_away(&self, request: &Request, plan: Option<&Plan>) -> Option<(&'static str, String)> {
        let (disks, history) = (self.disks.get().cloned()?, Arc::clone(&self.history));
        let (request, plan) = (request.clone(), plan.map(|plan| plan.id.clone()));
        let look = move || {
            let (folders, known) = match &request.destination {
                Destination::New { root, .. } => (vec![root.clone()], Stood::default()),
                Destination::Folder(folder) => (vec![folder.clone()], Stood::default()),
                Destination::InPlace => {
                    let known = plan.map(|plan| stood(&history, &plan)).unwrap_or_default();
                    (request.paths.clone(), known)
                }
            };
            let known: Vec<Stand> = known.on.into_values().collect();
            if let Some(away) = disks.away(&folders, &known, request.in_place()) {
                return Some((
                    "restore_unmounted",
                    format!("{} is not mounted at {}", away.source, away.point),
                ));
            }
            let inside = folders.into_iter().find(|folder| disks.inside(folder))?;
            Some(("restore_inside", format!("{inside} is inside the container")))
        };
        tokio::task::spawn_blocking(look).await.ok().flatten()
    }

    /// Whether the retention of a plan waits: its last backup lacks something that the older ones may
    /// have, and who asks for the retention would lose it.
    pub async fn retention_waits(&self, plan: &str) -> bool {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        tokio::task::spawn_blocking(move || lacks(&history, &plan))
            .await
            .unwrap_or_default()
    }

    /// A plan was saved with other folders, or other filters, than it had. Where nothing is remembered of its
    /// backups, how many files the repository has says nothing of the next one: it is as it is. Nor does that
    /// the ones before were meant to have none.
    pub async fn other_files(&self, plan: &str) {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        let keep = move || {
            let mut stood = match remembered(&history, &plan) {
                Some(stood) if !stood.none => return Ok(()),
                stood => stood.unwrap_or_default(),
            };
            stood.none = false;
            history.set_meta(&format!("{STOOD}{plan}"), &json!(stood).to_string())
        };
        let _ = tokio::task::spawn_blocking(keep).await;
    }

    /// A plan was saved by somebody. When its last backup said that a folder is on another disk, or
    /// that the files are fewer, or none, that is what it is now.
    pub async fn accept_stands(&self, plan: &str) {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        let accept = move || -> rusqlite::Result<()> {
            let mut stood = stood(&history, &plan);
            let Some(folders) = stood.doubt.take() else { return Ok(()) };
            stood.files = 0;
            stood.waits = false;
            stood.on.retain(|folder, _| !folders.contains(folder));
            history.set_meta(&format!("{STOOD}{plan}"), &json!(stood).to_string())
        };
        let _ = tokio::task::spawn_blocking(accept).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where nothing is remembered of a plan of a storage's folder, that it has far fewer files than the repository says
    /// something only when some could not be read: else it was tidied.
    #[test]
    fn a_folder_of_a_storage_may_have_been_tidied() {
        let before = Stood {
            files: 100,
            there: true,
            ..Stood::default()
        };
        assert_eq!(Looked::by_files(before.clone(), true).lacks(10, true, &[]), None);
        let lack = Looked::by_files(before.clone(), false).lacks(10, false, &[]);
        assert_eq!(lack.map(|lack| lack.code), Some(INCOMPLETE));
        assert_eq!(Looked::by_files(before, false).lacks(60, false, &[]), None);
    }
}
