//! What the folders of a plan stand on, from one backup to the next.
//!
//! A disk or a share that is not mounted leaves its folder there, empty. Backed up so, all would
//! seem to have been deleted, and the retention would keep that in the place of the good backups. A
//! folder like this is told from one that somebody emptied by what is not mounted there any more:
//! what was at the last whole backup, before the plan's own command, or what fstab wants there. It
//! is not backed up, and with nothing else to back up there is no backup.
//!
//! Only the mounts are read, and whether a folder is empty: never what is on a share that was there
//! and still is.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Arc, BACKUP, Engine, Operation, Plan, SOURCE_QUICKREST, SUCCESS, WARNING, json, lock};
use crate::config::within;
use crate::containers::left_out;
use crate::disks::Watch;
use crate::ground::Stand;
use crate::history::History;
use crate::paths::{folder_is_empty, real_folder};

/// The history's key of what is remembered of a plan, with its ID.
pub const STOOD: &str = "stood:";
/// From so many files on, fewer than half of them on another disk are told.
const MANY_FILES: u64 = 10;
/// The codes of a backup of a folder that is not on the disk it was on, and has other files; and of
/// one that has no file.
const OTHER: &str = "other_disk";
const NONE: &str = "no_files";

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
}

// ---------------------------
//   Looked
// ---------------------------
/// The folders of a plan as a backup finds them.
#[derive(Debug, Clone, Default)]
pub(super) struct Looked {
    /// Those whose disk is not mounted, and that are empty: each with what is said of it.
    pub(super) absent: BTreeMap<String, String>,
    /// What is said of one that is not empty, and that nothing is mounted at or over any more, as it
    /// was at the last whole backup: what is there was under the disk, an older copy perhaps.
    under: Option<String>,
    /// One that has another disk than at the last whole backup, at the same point.
    moved: Option<String>,
    /// What was remembered of that backup.
    before: Stood,
    /// What is there now.
    now: BTreeMap<String, Stand>,
}

// ---------------------------
//   Looked impl
// ---------------------------
impl Looked {
    /// Look at the folders of a plan (present: those that are there), beside what stood where before
    /// its own command (command) and at its last whole backup (before). Blocking.
    pub(super) fn at(
        disks: &Watch,
        plan: &Plan,
        present: &[String],
        command: &BTreeMap<String, Stand>,
        before: Stood,
    ) -> Self {
        let mut looked = Self {
            now: standing(disks, plan, present),
            ..Self::default()
        };
        let fstab = disks.wanted_in(&plan.paths);
        let expected = [
            (command, "as it was before the command"),
            (&before.on, "as it was at the last backup"),
            (&fstab, "as fstab wants it"),
        ];
        let each = expected
            .iter()
            .flat_map(|(stands, who)| stands.iter().map(move |(folder, stand)| (folder.clone(), stand, *who)));
        for (folder, stand, who) in each {
            if looked.absent.contains_key(&folder) || !reached(plan, &folder) {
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
                looked.under.get_or_insert(words);
            }
        }
        looked.before = before;
        looked
    }

    /// What is said of the folders whose disk is not mounted.
    pub(super) fn words(&self) -> String {
        let said: Vec<&str> = self.absent.values().map(String::as_str).collect();
        said.join("; ")
    }

    /// What a backup of so many files lacks, beside the last whole one: a code, and words; None when it
    /// has all.
    fn lacks(&self, files: u64) -> Option<(&'static str, String)> {
        let had = self.before.files;
        if !self.absent.is_empty() {
            return Some(("part_unmounted", self.words()));
        }
        if let Some(words) = &self.under {
            return Some((OTHER, words.clone()));
        }
        if let Some(folder) = self.moved.as_ref().filter(|_| had >= MANY_FILES && files < had / 2) {
            let words = format!(
                "{folder} is on another disk than at the last backup, and there are {files} files where there were {had}"
            );
            return Some((OTHER, words));
        }
        let were = if had == 1 { "was" } else { "were" };
        let none = || {
            (
                NONE,
                format!("there is no file to back up, where there {were} {had} at the last backup"),
            )
        };
        (files == 0 && had > 0).then(none)
    }
}

/// Whether a folder is on a disk, and not on a share: in a container its point is there all the same,
/// with what the machine had in its place.
fn on_device(stand: &Stand) -> bool {
    stand.source.starts_with("/dev/")
}

/// Whether a backup of a plan gets to a folder: one of its own, or one inside them that it does not
/// leave out by name, nor as another filesystem.
fn reached(plan: &Plan, folder: &str) -> bool {
    let own = plan.paths.iter().any(|path| path == folder);
    let inside = !plan.one_file_system && within(folder, &plan.paths);
    (own || inside) && !left_out(plan, folder)
}

/// What the folders of a plan stand on, and what is mounted in them; of the folders that hold
/// something. Blocking.
fn standing(disks: &Watch, plan: &Plan, present: &[String]) -> BTreeMap<String, Stand> {
    let folders = present.iter().cloned().chain(disks.mounted_in(&plan.paths));
    let there = folders.filter(|folder| reached(plan, folder) && real_folder(folder));
    let full = there.filter(|folder| !folder_is_empty(std::path::Path::new(folder)));
    full.filter_map(|folder| disks.stands(&folder).map(|stand| (folder, stand)))
        .collect()
}

/// What is remembered of the last whole backup of a plan. Blocking.
pub(super) fn stood(history: &History, plan: &str) -> Stood {
    let kept = history.get_meta(&format!("{STOOD}{plan}")).ok().flatten();
    kept.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

impl Engine {
    /// What the folders of a plan stand on now, for one whose own command may take it away.
    pub(super) async fn standing(&self, plan: &Plan) -> BTreeMap<String, Stand> {
        let Some(disks) = self.disks.get().cloned() else {
            return BTreeMap::new();
        };
        let plan = plan.clone();
        let look = move || standing(&disks, &plan, &plan.paths);
        tokio::task::spawn_blocking(look).await.unwrap_or_default()
    }

    /// After a backup: say what it lacks, and have the retention wait; else remember what it was made
    /// of, when it was whole: every file read, and every folder there.
    pub(super) async fn settle(&self, op: &Operation, plan: &Plan, looked: &Looked, whole: bool) {
        let files = op.counted("total_files_processed");
        if let Some((code, words)) = looked.lacks(files) {
            self.log(op, &words, SOURCE_QUICKREST);
            op.warn(code, &words);
            lock(&op.state).holds_old = true;
            return;
        }
        if !whole {
            return;
        }
        let stood = Stood {
            files,
            on: looked.now.clone(),
        };
        let (history, key) = (Arc::clone(&self.history), format!("{STOOD}{}", plan.id));
        let kept = tokio::task::spawn_blocking(move || history.set_meta(&key, &json!(stood).to_string())).await;
        if !matches!(kept, Ok(Ok(()))) {
            self.log(op, "Cannot remember which disks this plan is on", SOURCE_QUICKREST);
        }
    }

    /// A plan was saved by somebody. When its last backup said that a folder is on another disk, or
    /// that there are no files, that is what it is now.
    pub async fn accept_stands(&self, plan: &str) {
        let (history, plan) = (Arc::clone(&self.history), plan.to_string());
        let accept = move || -> rusqlite::Result<()> {
            let last = history.last(BACKUP, Some(&plan), None, &[SUCCESS, WARNING])?;
            let code = last.and_then(|last| last.row.error_code).unwrap_or_default();
            if [OTHER, NONE].contains(&code.as_str()) {
                history.delete_meta(&format!("{STOOD}{plan}"))?;
            }
            Ok(())
        };
        let _ = tokio::task::spawn_blocking(accept).await;
    }
}
