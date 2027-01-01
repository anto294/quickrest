//! Whether the disks have what a restore wrote.
//!
//! A program that writes to a share (NFS, SMB) is told that it went well as soon as this machine has the data. That the
//! server's disk is full, or that a quota is over, comes later, when the file is closed; and restic 0.20 does not hear it then
//! (its defect 22179). Of a disk of this machine that loses what it is given, as one that breaks, not even that says it. So a
//! restore onto a share that was full was a success, with files that had nothing in them.
//!
//! The system knows it all the same. It is asked before a restore to write what it still holds for the disks that the restore
//! goes to, and once more after it: then it says whether any of that was lost since the first time.

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use nix::errno::Errno;

use super::merged::place_of;
use super::{Engine, OpError, OpResult, Operation, lock, look};
use crate::config::within;
use crate::restoring::{Request, Run};
use crate::{alive, ground, paths};

/// The page's code when the disk where the files go is full.
const FULL: &str = "restore_full";
/// The page's code when it lost what it was given for any other reason.
const LOST: &str = "restore_lost";

// ---------------------------
//   disks_of
// ---------------------------
/// A folder on each disk that some runs of a restore may write on: those that restic starts from, and what is mounted where
/// they put something. mountinfo is /proc/self/mountinfo.
fn disks_of(runs: &[Run], asked: &[String], mountinfo: &str) -> Vec<String> {
    let mut folders = Vec::new();
    for run in runs {
        let mut places: Vec<String> = Vec::new();
        for path in run.asked(asked) {
            // The folder itself that it starts from has no place in itself.
            places.push(place_of(std::slice::from_ref(run), &path).unwrap_or_else(|| run.target.clone()));
        }
        let made_up = ground::made_up(mountinfo, Path::new(&run.target));
        let made_up: Vec<String> = made_up.into_iter().map(|place| place.path).collect();
        let goes_there = |point: &String| within(point, &places) || places.iter().any(|place| within(place, &[point]));
        let inside = paths::mounts_inside(&run.target, mountinfo).into_iter();
        let inside = inside.filter(|point| goes_there(point) && !within(point, &made_up));
        folders.push(run.target.clone());
        folders.extend(inside);
    }
    folders
}

// ---------------------------
//   failure
// ---------------------------
/// The failure of a restore of which the disk of a folder lost something.
fn failure(folder: &str, why: Errno) -> OpError {
    let is_full = [Errno::ENOSPC, Errno::EDQUOT].contains(&why);
    OpError::failed(if is_full { FULL } else { LOST }, &format!("{folder}: {}", why.desc()))
}

// ---------------------------
//   Disks
// ---------------------------
/// The disks that a restore goes to: a folder on each, held open since before it.
#[derive(Debug, Default)]
pub(super) struct Disks(Vec<(String, File)>);

// ---------------------------
//   Disks impl
// ---------------------------
impl Disks {
    /// Those that some folders are on, once what the system still holds for them is written: what was lost before is not the
    /// restore's. Blocking.
    fn before(folders: Vec<String>) -> Self {
        let mut seen = HashSet::new();
        let mut disks = Vec::new();
        for folder in folders {
            let Ok(open) = File::open(&folder) else { continue };
            if open.metadata().is_ok_and(|found| seen.insert(found.dev())) {
                let _ = nix::unistd::syncfs(&open);
                disks.push((folder, open));
            }
        }
        Self(disks)
    }

    /// The first that lost something of what was written since, once it is all written: its folder and why. Blocking.
    fn lost(&self) -> Option<(&str, Errno)> {
        let mut disks = self.0.iter();
        disks.find_map(|(folder, open)| Some((folder.as_str(), nix::unistd::syncfs(open).err()?)))
    }
}

impl Engine {
    /// The disks that the runs of a restore go to, but for a share that does not answer now. One that somebody else writes much
    /// to may take a while: the operation says what it waits for.
    pub(super) async fn disks_written(&self, op: &Operation, request: &Request, runs: &[Run]) -> OpResult<Disks> {
        let (runs, asked) = (runs.to_vec(), request.paths.clone());
        let folders = look(&op.cancel, move || {
            let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            disks_of(&runs, &asked, &mountinfo)
        });
        let mut folders = folders.await?;
        let silent = alive::silent_still(&folders, alive::BRIEF).await;
        folders.retain(|folder| !silent.contains(folder));
        let phase = lock(&op.state).phase.clone();
        op.phase("settles");
        let disks = look(&op.cancel, move || Disks::before(folders)).await;
        op.phase(&phase);
        disks
    }

    /// Wait until the disks have all that a restore wrote: its failure when one of them lost any of it.
    pub(super) async fn settled(&self, op: &Operation, disks: Disks) -> OpResult<()> {
        op.phase("settles");
        let kept = move || disks.lost().map_or(Ok(()), |(folder, why)| Err(failure(folder, why)));
        look(&op.cancel, kept).await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A folder on the disk of each place that is written to: what is mounted inside it, or on the way to it, and not beside
    /// it, nor what the system makes up.
    #[test]
    fn each_disk_that_is_written_on() {
        let mounts = [
            ("/", "ext4"),
            ("/srv", "ext4"),
            ("/srv/docs/nas", "nfs4"),
            ("/srv/docs/proc", "proc"),
            ("/srv/docs/proc/more", "proc"),
            ("/srv/other", "xfs"),
        ];
        let line =
            |(at, (point, kind)): (usize, &(&str, &str))| format!("{} 1 8:{at} / {point} rw - {kind} none rw\n", at + 30);
        let mountinfo: String = mounts.iter().enumerate().map(line).collect();
        let run = |target: &str, subfolder: &str, includes: &[&str]| Run {
            target: target.into(),
            subfolder: subfolder.into(),
            includes: includes.iter().map(ToString::to_string).collect(),
            ..Run::default()
        };
        for (run, asked, folders) in [
            (run("/srv", "/srv", &["/docs"]), "/srv/docs", &["/srv", "/srv/docs/nas"][..]),
            (run("/srv", "/srv", &["/a.txt"]), "/srv/a.txt", &["/srv"]),
            (
                run("/srv", "/srv", &["/docs/nas/a"]),
                "/srv/docs/nas/a",
                &["/srv", "/srv/docs/nas"],
            ),
            (run("/srv", "/srv", &[]), "/srv", &["/srv", "/srv/docs/nas", "/srv/other"]),
            (run("/mnt/back", "", &["/srv"]), "/srv", &["/mnt/back"]),
        ] {
            assert_eq!(disks_of(&[run], &[asked.to_string()], &mountinfo), folders, "{asked}");
        }
    }

    /// A disk that is full, or a quota that is over, is told as such; any other reason as that of the disk.
    #[test]
    fn why_it_was_lost() {
        for (why, code, text) in [
            (Errno::ENOSPC, "restore_full", "/mnt/nas: No space left on device"),
            (Errno::EDQUOT, "restore_full", "/mnt/nas: Quota exceeded"),
            (Errno::EIO, "restore_lost", "/mnt/nas: I/O error"),
        ] {
            assert_eq!(failure("/mnt/nas", why), OpError::failed(code, text));
        }
    }

    /// A disk that has all that it was given says nothing. One that is full, or breaks, says it once: it is that of what was
    /// written since. QUICKREST_TEST_LOSES names a folder on a disk that takes what it is given and loses it (CONTRIBUTING.md).
    #[test]
    fn real_loser_says_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |path: &Path| path.to_string_lossy().into_owned();
        let plain = Disks::before(vec![folder(dir.path()), folder(dir.path()), "/nonexistent".into()]);
        std::fs::write(dir.path().join("a"), "x").unwrap();
        assert_eq!((plain.0.len(), plain.lost()), (1, None));
        let Ok(loses) = std::env::var("QUICKREST_TEST_LOSES") else {
            println!("QUICKREST_TEST_LOSES is not set: no disk that loses what it is given to test with");
            return;
        };
        let dir = tempfile::tempdir_in(loses).unwrap();
        let fill = || {
            let mut file = File::create(dir.path().join("large")).unwrap();
            file.write_all(&crate::random::bytes(40 << 20)).unwrap();
        };
        fill();
        // What was lost before is not told of what comes after.
        let disks = Disks::before(vec![folder(dir.path())]);
        assert_eq!(disks.lost(), None);
        fill();
        let (place, why) = disks.lost().unwrap();
        assert!(
            Path::new(place) == dir.path() && [Errno::ENOSPC, Errno::EIO].contains(&why),
            "{why}"
        );
        assert_eq!(disks.lost(), None);
    }
}
