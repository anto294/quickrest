//! A restore that keeps what is there.
//!
//! Told to keep a file that is there, or one that is newer, restic leaves it as it is. Three things it does all the same. It
//! gives the folders that are there what they had in the backup: of that is `folders`. Where the backup has a folder it
//! takes away what stands in its place, a file or a link, to make it. And of a file with more than one name (hard links),
//! whose first name is kept, it makes the others into links to that one: they have the content that is there now and not
//! that of the backup, and the one that was to be kept gets the owner, the mode and the time of it.
//!
//! So before such a restore what the snapshot has is gone through. With something in the place of a folder it does not begin,
//! nor does its preview, and the place is named. The names of such a file are restored by themselves before all the rest,
//! which then finds them there.
//!
//! restic does not say how many names a file has. So those that have more than one are found by going through the snapshot
//! once, and only for them it is gone through again: what is remembered of every other file is a number.

use std::collections::HashSet;
use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use tokio_util::sync::CancellationToken;

use super::folders::Names;
use super::merged::place_of;
use super::{Engine, OpError, OpResult, Operation, Target, Value, look};
use crate::config::within;
use crate::restoring::{Request, Run};

/// The page's code when something of another kind stands where the backup has a folder.
const IN_THE_WAY: &str = "in_the_way";
/// The page's code when more files than ALONE_MAX would have to be restored by themselves.
const LINKED: &str = "restore_linked";
/// The files that one run restores by themselves, at most: restic tries the pattern of each on every name.
const ALONE_MAX: usize = 500;
/// The bits of a mode that say who may read, write and run a file.
const MODE_BITS: u32 = 0o777;

// ---------------------------
//   Looks
// ---------------------------
/// What a file looks like without reading it, in the backup and on the disk.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Looks {
    /// Its bytes.
    size: u64,
    /// When it was changed, in nanoseconds since 1970.
    time: i128,
    /// Its user and its group.
    owner: (u64, u64),
    /// Who may read it, write it and run it.
    mode: u64,
}

// ---------------------------
//   Looks impl
// ---------------------------
impl Looks {
    /// Of one of a snapshot, by its line of restic ls.
    fn backed_up(node: &Value) -> Option<Self> {
        let number = |key: &str| node[key].as_u64().unwrap_or(0);
        let time: Timestamp = node["mtime"].as_str()?.parse().ok()?;
        Some(Self {
            size: number("size"),
            time: time.as_nanosecond(),
            owner: (number("uid"), number("gid")),
            mode: number("mode") & u64::from(MODE_BITS),
        })
    }

    /// Of one on the disk.
    fn there(found: &Metadata) -> Self {
        Self {
            size: found.len(),
            time: i128::from(found.mtime()) * 1_000_000_000 + i128::from(found.mtime_nsec()),
            owner: (found.uid().into(), found.gid().into()),
            mode: (found.mode() & MODE_BITS).into(),
        }
    }
}

// ---------------------------
//   File
// ---------------------------
/// A file of a snapshot.
#[derive(Debug)]
struct File {
    /// Where the restore puts it.
    place: String,
    /// What it looks like.
    looks: Looks,
    /// The same for all the names of one file, and for no other file.
    number: u64,
}

// ---------------------------
//   File impl
// ---------------------------
impl File {
    /// The one of a line of restic ls; None for what is no file, or has no number on its disk.
    fn of(node: &Value, place: &str) -> Option<Self> {
        let on_its_disk = node["inode"].as_u64().filter(|number| *number > 0)?;
        let looks = Looks::backed_up(node).filter(|_| node["type"] == "file")?;
        // With what it looks like: another disk may have given the same number to another file.
        let mut number = DefaultHasher::new();
        (on_its_disk, &looks).hash(&mut number);
        Some(Self {
            place: place.to_string(),
            looks,
            number: number.finish(),
        })
    }

    /// Whether what is in its place stays there: whatever it is, or with newer if it is not older. Blocking.
    fn stays(&self, newer: bool) -> bool {
        let there = Path::new(&self.place).symlink_metadata();
        there.is_ok_and(|there| !newer || self.looks.time <= Looks::there(&there).time)
    }

    /// Whether it is there as it is in the backup. Blocking.
    fn is_there(&self) -> bool {
        let there = Path::new(&self.place).symlink_metadata();
        there.is_ok_and(|there| there.is_file() && Looks::there(&there) == self.looks)
    }
}

// ---------------------------
//   no_folder
// ---------------------------
/// Whether something is there that is not a folder: a link to one neither is. Blocking.
fn no_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|there| !there.is_dir())
}

// ---------------------------
//   Keeps
// ---------------------------
/// What a restore that keeps what is there does besides its runs, for it to keep all of that.
#[derive(Debug, Default)]
pub struct Keeps {
    /// The runs to make before its own: none for most.
    pub first: Vec<Run>,
    /// The folders that it goes through, where they go: of those that are there nothing is to change.
    pub folders: Vec<PathBuf>,
}

// ---------------------------
//   Way
// ---------------------------
/// What there is on the way from the folder that a run starts from to what it restores.
#[derive(Debug, Default)]
struct Way {
    /// The folders.
    folders: Vec<PathBuf>,
    /// The first of them that is there and is no folder.
    stands: Option<PathBuf>,
    /// Whether any of what the run restores is there.
    any: bool,
}

// ---------------------------
//   Way impl
// ---------------------------
impl Way {
    /// That of a run to some paths of the snapshot. Blocking.
    fn to(run: &Run, paths: &[String]) -> Self {
        let places = paths.iter().filter_map(|path| place_of(std::slice::from_ref(run), path));
        let places: Vec<String> = places.collect();
        let above = |place| {
            Path::new(place)
                .ancestors()
                .skip(1)
                .take_while(|folder| *folder != Path::new(&run.target))
        };
        let mut names = Names::default();
        let folders = places.iter().flat_map(above);
        let folders: Vec<PathBuf> = folders.flat_map(|folder| names.of(&folder.to_string_lossy())).collect();
        let is_there = |place: &String| Path::new(place).symlink_metadata().is_ok();
        Self {
            stands: folders.iter().find(|folder| no_folder(folder)).cloned(),
            folders,
            // The folder itself that it starts from has no place in itself: it is there.
            any: places.is_empty() || places.iter().any(is_there),
        }
    }
}

impl Engine {
    /// Whether any of what a restore was asked for is in its place now.
    pub(super) async fn is_any_there(&self, op: &Operation, request: &Request, runs: &[Run]) -> OpResult<bool> {
        let (paths, runs) = (request.paths.clone(), runs.to_vec());
        let is_there = move || {
            let mut names = Names::default();
            // The folder itself that a run starts from has no place in itself: it is there.
            let mut is_there = |place: String| names.of(&place).iter().any(|place| place.symlink_metadata().is_ok());
            paths.iter().any(|path| place_of(&runs, path).is_none_or(&mut is_there))
        };
        look(&op.cancel, is_there).await
    }

    /// What a restore that keeps what is there does besides its runs: nothing for any other. One that could not keep it is
    /// refused.
    pub async fn keeps_what_is_there(
        &self,
        target: &Target,
        plan: &str,
        request: &Request,
        runs: &[Run],
        cancel: &CancellationToken,
    ) -> OpResult<Keeps> {
        let Some(newer) = request.keeps() else {
            return Ok(Keeps::default());
        };
        let mut keeps = Keeps::default();
        for run in runs {
            let places = self.alone_in(
                target,
                (&request.snapshot, plan),
                &request.paths,
                run,
                newer,
                &mut keeps.folders,
                cancel,
            );
            let places = places.await?;
            if places.len() > ALONE_MAX {
                return Err(OpError::failed(LINKED, &places[0]));
            }
            if !places.is_empty() {
                keeps.first.push(run.alone(&places));
            }
        }
        keeps.folders.sort_unstable();
        keeps.folders.dedup();
        Ok(keeps)
    }

    /// Where the files go that a run would make into links to one that it keeps, and that is not as in the backup; the
    /// folders that it goes through are added to all.
    #[allow(clippy::too_many_arguments)]
    async fn alone_in(
        &self,
        target: &Target,
        of: (&str, &str),
        paths: &[String],
        run: &Run,
        newer: bool,
        all: &mut Vec<PathBuf>,
        cancel: &CancellationToken,
    ) -> OpResult<Vec<String>> {
        let in_the_way = |place: &Path| OpError::failed(IN_THE_WAY, &place.to_string_lossy());
        let paths = run.asked(paths);
        let (one, asked) = (run.clone(), paths.clone());
        let way = look(cancel, move || Way::to(&one, &asked)).await?;
        if let Some(place) = way.stands {
            return Err(in_the_way(&place));
        }
        all.extend(way.folders);
        if !way.any {
            return Ok(Vec::new());
        }
        let (mut folders, mut seen, mut linked) = (Vec::new(), HashSet::new(), HashSet::new());
        self.each_of(target, of, &paths, run, cancel, &mut |node, place| {
            if node["type"] == "dir" {
                folders.push(place.to_string());
            }
            let number = File::of(node, place).map(|file| file.number);
            if let Some(number) = number.filter(|number| !seen.insert(*number)) {
                linked.insert(number);
            }
        })
        .await?;
        drop(seen);
        let (folders, stands) = look(cancel, move || {
            let mut names = Names::default();
            let folders: Vec<PathBuf> = folders.iter().flat_map(|told: &String| names.of(told)).collect();
            let stands = folders.iter().find(|place| no_folder(place)).cloned();
            (folders, stands)
        })
        .await?;
        if let Some(place) = stands {
            return Err(in_the_way(&place));
        }
        all.extend(folders);
        if linked.is_empty() {
            return Ok(Vec::new());
        }
        // The first name of each: restic makes the others into links to what is there.
        let mut names = Vec::new();
        self.each_of(target, of, &paths, run, cancel, &mut |node, place| {
            names.extend(File::of(node, place).filter(|file| linked.remove(&file.number)));
        })
        .await?;
        let other = move || {
            let other = names.iter().filter(|file| file.stays(newer) && !file.is_there());
            other.map(|file| file.number).collect::<HashSet<u64>>()
        };
        let other = look(cancel, other).await?;
        if other.is_empty() {
            return Ok(Vec::new());
        }
        // All their names: the first stays, and so do the others that are there.
        let mut names = Vec::new();
        self.each_of(target, of, &paths, run, cancel, &mut |node, place| {
            names.extend(File::of(node, place).filter(|file| other.contains(&file.number)));
        })
        .await?;
        let gone = move || {
            let gone = names.into_iter().filter(|file| !file.stays(newer));
            gone.map(|file| file.place).collect::<Vec<_>>()
        };
        look(cancel, gone).await
    }

    /// Go through what a run restores of some paths, without what it leaves as it is.
    async fn each_of(
        &self,
        target: &Target,
        of: (&str, &str),
        paths: &[String],
        run: &Run,
        cancel: &CancellationToken,
        see: &mut (dyn FnMut(&Value, &str) + Send),
    ) -> OpResult<()> {
        let mut each = |node: &Value, place: &str| {
            if !within(place, &run.apart) {
                see(node, place);
            }
        };
        let runs = std::slice::from_ref(run);
        Ok(self.go_through(target, of, paths, runs, &mut each, cancel).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A file that is not there, or is as in the backup, or is another one now: what stays of each, and which is the same.
    /// The names of one file have one number, and no other file has it: not one that another disk gave the same to.
    #[test]
    fn what_is_there_is_told_from_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("a"), "then").unwrap();
        std::os::unix::fs::symlink("a", at("link")).unwrap();
        let found = at("a").symlink_metadata().unwrap();
        let of = |nanoseconds: i128| Timestamp::from_nanosecond(nanoseconds).unwrap().to_string();
        let time = Looks::there(&found).time;
        let like = |found: &Metadata, time: i128| {
            let (size, uid, gid, mode) = (found.len(), found.uid(), found.gid(), found.mode() & MODE_BITS);
            json!({"type": "file", "inode": 7, "size": size, "mtime": of(time), "uid": uid, "gid": gid, "mode": mode})
        };
        let node = |time: i128| like(&found, time);
        let file = |name: &str, node: &Value| File::of(node, &at(name).to_string_lossy()).unwrap();
        let same = file("a", &node(time));
        assert!(same.is_there() && same.stays(false) && same.stays(true), "{same:?}");
        let gone = file("b", &node(time));
        assert!(!gone.is_there() && !gone.stays(false) && !gone.stays(true), "{gone:?}");
        assert_eq!(same.number, gone.number);
        // One nanosecond tells two times: one that is newer in the backup does not stay when only what is newer does.
        for (later, stays) in [(-1, true), (1, false)] {
            let other = file("a", &node(time + later));
            assert_eq!(
                (other.is_there(), other.stays(false), other.stays(true)),
                (false, true, stays),
                "{later}"
            );
        }
        for (key, value) in [
            ("size", json!(5)),
            ("uid", json!(54_321)),
            ("gid", json!(54_321)),
            ("mode", json!(0o100)),
        ] {
            let mut other = node(time);
            other[key] = value;
            let other = file("a", &other);
            assert!(
                !other.is_there() && other.stays(false) && other.number != same.number,
                "{key}"
            );
        }
        // A link is no file, whatever it looks like.
        let link = at("link").symlink_metadata().unwrap();
        let link = file("link", &like(&link, Looks::there(&link).time));
        assert!(link.stays(false) && !link.is_there(), "{link:?}");
        for (key, value) in [
            ("inode", json!(0)),
            ("inode", Value::Null),
            ("type", json!("dir")),
            ("mtime", json!("?")),
        ] {
            let mut other = node(time);
            other[key] = value;
            assert!(File::of(&other, "/a").is_none(), "{key}");
        }
    }

    /// On the way to what comes back there may be a file, or a link to a folder; what is above the folder that restic starts
    /// from does not count.
    #[test]
    fn what_stands_on_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("top");
        std::fs::create_dir_all(top.join("folder/inner")).unwrap();
        std::fs::write(top.join("file"), "").unwrap();
        std::os::unix::fs::symlink("folder", top.join("link")).unwrap();
        std::os::unix::fs::symlink("top", dir.path().join("linked")).unwrap();
        let at = |place: &str| dir.path().join(place);
        let run = |target: &str| Run {
            target: at(target).to_string_lossy().into_owned(),
            subfolder: "/srv".into(),
            ..Run::default()
        };
        for (target, asked, folders, stands, any) in [
            ("top", "/srv/folder/inner", &["top/folder"][..], None, true),
            ("top", "/srv/folder/new", &["top/folder"], None, false),
            ("top", "/srv/file", &[], None, true),
            (
                "top",
                "/srv/file/one/two",
                &["top/file/one", "top/file"],
                Some("top/file"),
                false,
            ),
            (
                "top",
                "/srv/link/inner/new",
                &["top/link/inner", "top/link"],
                Some("top/link"),
                false,
            ),
            ("linked", "/srv/folder/inner", &["linked/folder"], None, true),
            // The folder itself that restic starts from.
            ("top", "/srv", &[], None, true),
        ] {
            let way = Way::to(&run(target), &[asked.to_string()]);
            let folders: Vec<PathBuf> = folders.iter().map(|folder| at(folder)).collect();
            assert_eq!(
                (way.folders, way.stands, way.any),
                (folders, stands.map(at), any),
                "{target}, {asked}"
            );
        }
    }
}
