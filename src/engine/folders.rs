//! The folders that are there, in a restore that keeps what is there.
//!
//! Told to keep what is there, restic leaves the files alone, and gives each folder that it goes through the owner, the
//! permissions, the access lists and the times that it has in the backup, also where nothing is missing: one that was closed
//! since was open again to all those of then, and one that was given to another user was taken from them.
//!
//! So what the folders have is noted before such a restore, and given back after it, however it ended. Each is known by its
//! number on its disk, and never looked for through a link: who may rename what is there cannot have root change another one.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustix::buffer::spare_capacity;
use rustix::fs::{Dir, Mode, OFlags, XattrFlags};

use super::{Engine, OpResult, Operation, SOURCE_QUICKREST, look};
use crate::alive;
use crate::restoring::{Request, untold};

/// What the kernel gives of an extended attribute, or of the list of their names, at most.
const ATTRIBUTE_MAX: usize = 64 << 10;
/// The bits of a mode that can be set: who may do what, and the setuid, setgid and sticky ones.
const MODE_BITS: u32 = 0o7777;
/// The folders named in the log that could not be given back what they had, at most.
const NAMED: usize = 10;

// ---------------------------
//   as_told
// ---------------------------
/// A name as restic tells it: U+FFFD in the place of each byte that is not UTF-8.
fn as_told(name: &OsStr) -> String {
    let mut told = String::with_capacity(name.len());
    for chunk in name.as_bytes().utf8_chunks() {
        told.push_str(chunk.valid());
        told.extend(chunk.invalid().iter().map(|_| char::REPLACEMENT_CHARACTER));
    }
    told
}

// ---------------------------
//   Names
// ---------------------------
/// The paths that restic tells, as they are on the disk: of a name that is not UTF-8, as on an old share, it does not say
/// which bytes it has, and it is looked for among those that are there.
#[derive(Debug, Default)]
pub(super) struct Names {
    /// What is in the folders that were looked into, by the name that restic tells.
    inside: HashMap<PathBuf, HashMap<String, Vec<PathBuf>>>,
}

// ---------------------------
//   Names impl
// ---------------------------
impl Names {
    /// Those of one that restic tells: itself, or all that it may be of those that are there. Blocking.
    pub(super) fn of(&mut self, told: &str) -> Vec<PathBuf> {
        let Some((above, name)) = told.rsplit_once('/').filter(|_| untold(told)) else {
            return vec![told.into()];
        };
        let above = if above.is_empty() { vec!["/".into()] } else { self.of(above) };
        let mut found = Vec::new();
        for folder in above {
            if untold(name) {
                let inside = self.inside.entry(folder).or_insert_with_key(|folder| Self::in_folder(folder));
                found.extend(inside.get(name).into_iter().flatten().cloned());
            } else {
                found.push(folder.join(name));
            }
        }
        found
    }

    /// What is in a folder, by the name that restic tells, when it is not the one that it has. Blocking.
    fn in_folder(folder: &Path) -> HashMap<String, Vec<PathBuf>> {
        let mut inside: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let told = as_told(&entry.file_name());
            if untold(&told) {
                inside.entry(told).or_default().push(entry.path());
            }
        }
        inside
    }
}

// ---------------------------
//   open
// ---------------------------
/// A folder by its path, itself and not through a link in its place. Blocking.
fn open(place: &Path) -> io::Result<File> {
    let itself = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(rustix::fs::open(place, itself, Mode::empty())?.into())
}

// ---------------------------
//   attributes_of
// ---------------------------
/// The extended attributes of an open folder that can be read, by name: its access lists are among them. Blocking.
fn attributes_of(folder: &File) -> BTreeMap<CString, Vec<u8>> {
    let mut read = Vec::with_capacity(ATTRIBUTE_MAX);
    if rustix::fs::flistxattr(folder, spare_capacity(&mut read)).is_err() {
        return BTreeMap::new();
    }
    let names = read.split_inclusive(|byte| *byte == 0);
    let names: Vec<CString> = names
        .filter_map(|name| Some(CStr::from_bytes_with_nul(name).ok()?.into()))
        .collect();
    let mut attributes = BTreeMap::new();
    for name in names {
        read.clear();
        if rustix::fs::fgetxattr(folder, &name, spare_capacity(&mut read)).is_ok() {
            attributes.insert(name, read.clone());
        }
    }
    attributes
}

// ---------------------------
//   names_in
// ---------------------------
/// How many names an open folder has in it; None when it cannot be read. Blocking.
fn names_in(folder: &File) -> Option<usize> {
    Dir::read_from(folder)
        .ok()?
        .try_fold(0, |count, name| name.ok().map(|_| count + 1))
}

// ---------------------------
//   Folder
// ---------------------------
/// A folder that is there, as it was before a restore.
#[derive(Debug)]
pub(super) struct Folder {
    /// Its path.
    place: PathBuf,
    /// Its disk, and its number there: no other has both.
    itself: (u64, u64),
    /// Its user and its group.
    owner: (u32, u32),
    /// Who may do what with it.
    mode: u32,
    /// When something was last made or deleted in it.
    changed: SystemTime,
    /// How many names were in it.
    names: Option<usize>,
    /// Its extended attributes.
    attributes: BTreeMap<CString, Vec<u8>>,
}

// ---------------------------
//   Folder impl
// ---------------------------
impl Folder {
    /// What one has now; None for what is not there, is no folder, or cannot be looked at. Blocking.
    fn there(place: PathBuf) -> Option<Self> {
        let folder = open(&place).ok()?;
        let found = folder.metadata().ok()?;
        Some(Self {
            itself: (found.dev(), found.ino()),
            owner: (found.uid(), found.gid()),
            mode: found.mode() & MODE_BITS,
            changed: found.modified().ok()?,
            names: names_in(&folder),
            attributes: attributes_of(&folder),
            place,
        })
    }

    /// Its path as restic tells it.
    pub(super) fn told(&self) -> Cow<'_, str> {
        let plain = self.place.to_str().map(Cow::Borrowed);
        plain.unwrap_or_else(|| as_told(self.place.as_os_str()).into())
    }

    /// Give it back what it had, where a restore changed it: all that can be, and the first failure. The time alone is of
    /// now when something came back into it, for those that look for changes by it. One that is gone needs nothing. Of one
    /// with another number nobody can tell that it is the same: it is left as it is, a failure. Blocking.
    fn give_back(&self) -> io::Result<()> {
        let folder = match open(&self.place) {
            Ok(folder) => folder,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let found = folder.metadata()?;
        if (found.dev(), found.ino()) != self.itself {
            return Err(io::Error::other("it is not known to be the same folder"));
        }
        let mut ended = Ok(());
        let mut done = |step: io::Result<()>| {
            if ended.is_ok() {
                ended = step;
            }
        };
        if (found.uid(), found.gid()) != self.owner {
            done(fchown(&folder, Some(self.owner.0), Some(self.owner.1)));
        }
        let now = attributes_of(&folder);
        for (name, value) in self.attributes.iter().filter(|(name, value)| now.get(*name) != Some(value)) {
            done(rustix::fs::fsetxattr(&folder, name, value, XattrFlags::empty()).map_err(io::Error::from));
        }
        for name in now.keys().filter(|name| !self.attributes.contains_key(*name)) {
            done(rustix::fs::fremovexattr(&folder, name).map_err(io::Error::from));
        }
        // After those, which may change it: an access list is a part of it, and another owner takes bits of it away.
        if folder.metadata()?.mode() & MODE_BITS != self.mode {
            done(folder.set_permissions(Permissions::from_mode(self.mode)));
        }
        let is_as_it_was = names_in(&folder) == self.names;
        let changed = if is_as_it_was { self.changed } else { SystemTime::now() };
        if folder.metadata()?.modified()? != changed {
            done(folder.set_modified(changed));
        }
        ended
    }
}

impl Engine {
    /// What those of some folders have that are there.
    pub(super) async fn folders_there(&self, op: &Operation, places: Vec<PathBuf>) -> OpResult<Vec<Folder>> {
        look(&op.cancel, move || places.into_iter().filter_map(Folder::there).collect()).await
    }

    /// Give the folders that were there before a restore back what they had, also when it failed or was cancelled. The first
    /// that could not be given it, and why: the log says which others.
    pub(super) async fn folders_back(&self, op: &Operation, request: &Request, folders: Vec<Folder>) -> Option<String> {
        if folders.is_empty() {
            return None;
        }
        op.phase("folders");
        let lacking = if alive::silent_still(&request.places(), alive::PATIENT).await.is_empty() {
            let back = move || {
                let failed = |folder: &Folder| Some(format!("{}: {}", folder.place.display(), folder.give_back().err()?));
                folders.iter().filter_map(failed).collect()
            };
            let back = tokio::task::spawn_blocking(back).await;
            back.unwrap_or_else(|err| vec![err.to_string()])
        } else {
            vec![alive::words(&request.places())]
        };
        for folder in lacking.iter().take(NAMED) {
            let told = format!("A folder that was there did not get back the owner and the permissions that it had: {folder}");
            self.log(op, &told, SOURCE_QUICKREST);
        }
        lacking.into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// An attribute that whoever owns a folder may give it.
    const NOTE: &CStr = c"user.note";

    /// A folder in another with the mode, the time in seconds since 1970 and, where the disk takes one, the attribute given.
    fn made(at: &Path, mode: u32, time: u64, note: &str) -> PathBuf {
        std::fs::create_dir_all(at).unwrap();
        had(at, mode, time, note);
        at.to_path_buf()
    }

    /// Give a folder these, as restic does at the end of a restore.
    fn had(at: &Path, mode: u32, time: u64, note: &str) {
        let folder = open(at).unwrap();
        let _ = rustix::fs::fsetxattr(&folder, NOTE, note.as_bytes(), XattrFlags::empty());
        folder.set_permissions(Permissions::from_mode(mode)).unwrap();
        folder
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(time))
            .unwrap();
    }

    /// What a folder has: its mode, its time and the attribute.
    fn has(at: &Path) -> (u32, u64, String) {
        let folder = open(at).unwrap();
        let found = folder.metadata().unwrap();
        let note = attributes_of(&folder).remove(NOTE).unwrap_or_default();
        let time = found.modified().unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap();
        (found.mode() & MODE_BITS, time.as_secs(), String::from_utf8(note).unwrap())
    }

    /// It has the group again that it had: one of those that who runs the test is in, where there is more than one.
    #[test]
    fn a_folder_has_its_owner_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, groups) = (dir.path().metadata().unwrap().gid(), nix::unistd::getgroups().unwrap());
        let Some(other) = groups.iter().map(|group| group.as_raw()).find(|group| *group != mine) else {
            println!("No second group to test with");
            return;
        };
        let at = dir.path().join("one");
        let group_now = || at.metadata().unwrap().gid();
        for (now, then) in [(mine, other), (other, mine)] {
            let folder = open(&made(&at, 0o2750, 1_000, "")).unwrap();
            fchown(&folder, None, Some(now)).unwrap();
            had(&at, 0o2750, 1_000, "");
            let noted = Folder::there(at.clone()).unwrap();
            fchown(&folder, None, Some(then)).unwrap();
            had(&at, 0o755, 500, "");
            assert_eq!(group_now(), then);
            noted.give_back().unwrap();
            assert_eq!((group_now(), has(&at).0, has(&at).1), (now, 0o2750, 1_000));
        }
    }

    /// A folder has all of it again after a restore gave it what it had in the backup. The time is of now where something came
    /// back into it, and only there.
    #[test]
    fn a_folder_has_again_what_it_had() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let takes = {
            let trial = open(&made(&at("trial"), 0o700, 1, "x")).unwrap();
            !attributes_of(&trial).is_empty()
        };
        let note = |text: &str| if takes { text.to_string() } else { String::new() };
        for name in ["same", "more", "bare"] {
            let place = made(&at(name), 0o2700, 1_000, "now");
            if name == "bare" && takes {
                rustix::fs::fremovexattr(open(&place).unwrap(), NOTE).unwrap();
            }
            let folder = Folder::there(place).unwrap();
            had(&at(name), 0o755, 500, "then");
            if name == "more" {
                std::fs::write(at("more/back"), "").unwrap();
                had(&at(name), 0o755, 500, "then");
            }
            folder.give_back().unwrap();
            let (mode, time, said) = has(&at(name));
            assert_eq!(mode, 0o2700, "{name}");
            assert_eq!(said, if name == "bare" { String::new() } else { note("now") }, "{name}");
            assert_eq!(time == 1_000, name != "more", "{name}: {time}");
            assert!(time == 1_000 || time > 1_700_000_000, "{name}: {time}");
            // Nothing is left to give.
            let again = at(name).metadata().unwrap().ctime_nsec();
            if name != "more" {
                folder.give_back().unwrap();
                assert_eq!(at(name).metadata().unwrap().ctime_nsec(), again, "{name}");
            }
        }
    }

    /// A name that is not UTF-8 is found by what restic tells of it, each that it may be; and what is in such a folder.
    #[test]
    fn a_name_that_restic_does_not_tell() {
        let dir = tempfile::tempdir().unwrap();
        let named = |bytes: &[u8]| dir.path().join(OsStr::from_bytes(bytes));
        for name in [
            &b"universit\xe0/a b"[..],
            b"universit\xe8",
            b"caf\xe2\x82",
            "perché".as_bytes(),
        ] {
            std::fs::create_dir_all(named(name)).unwrap();
        }
        let mut names = Names::default();
        let mut told = |path: &str| {
            let mut found = names.of(&format!("{}/{path}", dir.path().display()));
            found.sort();
            found
        };
        assert_eq!(told("perché/x"), [named("perché/x".as_bytes())]);
        assert_eq!(told("universit\u{fffd}"), [named(b"universit\xe0"), named(b"universit\xe8")]);
        assert_eq!(
            told("universit\u{fffd}/a b"),
            [named(b"universit\xe0/a b"), named(b"universit\xe8/a b")]
        );
        // Each byte by itself, as restic does.
        assert!(told("caf\u{fffd}").is_empty() && told("gone/caf\u{fffd}/x").is_empty());
        assert_eq!(told("caf\u{fffd}\u{fffd}"), [named(b"caf\xe2\x82")]);
        let folder = Folder::there(named(b"caf\xe2\x82")).unwrap();
        let run = |include: &str| crate::restoring::Run {
            target: dir.path().to_string_lossy().into_owned(),
            includes: vec![crate::restoring::literal(include)],
            ..Default::default()
        };
        let told = folder.told();
        assert!(run("/caf\u{fffd}\u{fffd}/x").goes_through(&told) && !run("/caf").goes_through(&told));
    }

    /// What is no folder is not noted, nor is a link to one. Another folder that took the place of one, or a link, is left as
    /// it is, and told; of one that is gone nothing is said.
    #[test]
    fn only_the_folder_itself() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("file"), "").unwrap();
        made(&at("other"), 0o755, 2_000, "");
        std::os::unix::fs::symlink("other", at("link")).unwrap();
        for name in ["file", "link", "gone"] {
            assert!(Folder::there(at(name)).is_none(), "{name}");
        }
        let folder = Folder::there(made(&at("one"), 0o700, 1_000, "")).unwrap();
        std::fs::rename(at("one"), at("away")).unwrap();
        folder.give_back().unwrap();
        let refused = |reasons: &[&str]| {
            let told = folder.give_back().unwrap_err().to_string();
            assert!(reasons.iter().any(|reason| told.contains(reason)), "{told}");
        };
        std::os::unix::fs::symlink("other", at("one")).unwrap();
        refused(&["Not a directory", "Too many levels"]);
        std::fs::remove_file(at("one")).unwrap();
        made(&at("one"), 0o755, 3_000, "");
        refused(&["not known to be the same"]);
        assert_eq!((has(&at("one")).0, has(&at("one")).1), (0o755, 3_000));
        assert_eq!((has(&at("other")).0, has(&at("other")).1), (0o755, 2_000));
    }
}
