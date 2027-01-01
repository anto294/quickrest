//! The four ways of restoring over files, held against what each of them promises.
//!
//! A folder is made up at random: files, some with holes and some with more than one name, folders in folders, links, pipes,
//! names of every kind, each with a mode, a time, an attribute, an access list, and with an owner too when root runs the test.
//! It is backed up, changed at random, and restored where it was, all of it or some of it. What is there then is held against
//! what docs/guide/restore.md says of that way, with all that goes with each file and each folder; and so is what is there once
//! the restore was undone, from the snapshot made before it.
//!
//! restic does the work itself, for nothing else shows what it does besides what it is asked for. So this wants the engine that
//! `QUICKREST_TEST_ENGINE` names (CONTRIBUTING.md). With `QUICKREST_TEST_ROUNDS` each way gets so many folders, and
//! `QUICKREST_TEST_SEED` is the number of the first: the same number makes the same folder, and the same changes.

use super::*;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, lchown, symlink};
use std::path::{Path, PathBuf};

use rustix::buffer::spare_capacity;
use rustix::fs::{AtFlags, CWD, FileType, Mode, Timespec, Timestamps, XattrFlags};

/// What the files and the folders of the backup are named.
const NAMES: [&[u8]; 16] = [
    b"a",
    b"b",
    b"note.txt",
    b"Note.txt",
    b"x y",
    b"[1]",
    b"a*b",
    b"-dash",
    b"#tag",
    "caf\u{e9}".as_bytes(),
    b".hidden",
    b"back\\slash",
    b"q?",
    b"!no",
    b"lat\xe9in",
    b"tab\tx",
];
/// What is made since has another name: a folder with something in it never stands where the backup has a file, for restic
/// leaves it there, and fails.
const SINCE: [&[u8]; 4] = [b"new", b"since then", b"[new]", "pi\u{f9}".as_bytes()];
/// Who owns what, when root runs the test.
const OWNERS: [u32; 4] = [0, 33, 1000, 1234];
/// The folders that each way gets unless more are asked for. All of the one is restored, and some of the other; in both there
/// are folders whose mode was changed and whose access list was taken away, and a file whose first name is another file now.
const SEEDS: [u64; 2] = [4494, 9147];
/// A second, in nanoseconds.
const SECOND: i128 = 1_000_000_000;

// ---------------------------
//   Dice
// ---------------------------
/// Numbers that look like chance, and are the same for the same seed.
struct Dice(u64);

// ---------------------------
//   Dice impl
// ---------------------------
impl Dice {
    /// The next number (`SplitMix64`).
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// One of the numbers below another.
    fn below(&mut self, number: u32) -> u32 {
        u32::try_from(self.roll() % u64::from(number)).unwrap()
    }

    /// True so many times in a hundred.
    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }

    /// One of a list.
    fn one<T: Copy>(&mut self, list: &[T]) -> T {
        list[usize::try_from(self.below(u32::try_from(list.len()).unwrap())).unwrap()]
    }

    /// So many bytes.
    fn bytes(&mut self, count: u32) -> Vec<u8> {
        (0..count).map(|_| self.roll().to_le_bytes()[0]).collect()
    }

    /// What is in a file: a little, a lot, or a hole with something in it. No two are the same.
    fn text(&mut self) -> Vec<u8> {
        let size = self.one(&[8, 500, 3_000, 150_000]);
        let hole = vec![0; if self.chance(25) { 70_000 } else { 0 }];
        [hole.clone(), self.bytes(size), hole].concat()
    }
}

// ---------------------------
//   Thing
// ---------------------------
/// A file, a folder, a link or a pipe, with all that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Thing {
    /// What it is, and who may do what with it.
    mode: u32,
    /// Its user and its group.
    owner: (u32, u32),
    /// What is in a file, and where a link leads.
    holds: Vec<u8>,
    /// When it was changed, in nanoseconds since 1970.
    time: i128,
    /// Its extended attributes, with the access lists.
    attributes: BTreeMap<Vec<u8>, Vec<u8>>,
    /// All the names of a file, this one included.
    names: BTreeSet<PathBuf>,
}

/// What there is in a folder, by the path from it; the folder itself has an empty one.
type Things = BTreeMap<PathBuf, Thing>;

// ---------------------------
//   Thing impl
// ---------------------------
impl Thing {
    /// What is at a path.
    fn at(path: &Path) -> Self {
        let found = path.symlink_metadata().unwrap();
        let holds = if found.is_file() {
            std::fs::read(path).unwrap()
        } else if found.is_symlink() {
            path.read_link().unwrap().as_os_str().as_bytes().to_vec()
        } else {
            Vec::new()
        };
        Self {
            mode: found.mode(),
            owner: (found.uid(), found.gid()),
            holds,
            time: i128::from(found.mtime()) * SECOND + i128::from(found.mtime_nsec()),
            attributes: attributes(path),
            names: BTreeSet::new(),
        }
    }

    /// Whether it is a folder.
    fn is_folder(&self) -> bool {
        FileType::from_raw_mode(self.mode).is_dir()
    }

    /// What of it is not as in another one. Without its time, and without its names, where these are not to be the same.
    fn differs(&self, other: &Self, with_time: bool, with_names: bool) -> Vec<String> {
        let mut told = Vec::new();
        let mut look = |what: &str, same: bool, both: String| {
            if !same {
                told.push(format!("{what}: {both}"));
            }
        };
        look("mode", self.mode == other.mode, format!("{:o}, {:o}", self.mode, other.mode));
        look(
            "owner",
            self.owner == other.owner,
            format!("{:?}, {:?}", self.owner, other.owner),
        );
        look(
            "what it holds",
            self.holds == other.holds,
            format!("{}, {} bytes", self.holds.len(), other.holds.len()),
        );
        look(
            "time",
            !with_time || self.time == other.time,
            format!("{}, {}", self.time, other.time),
        );
        look(
            "attributes",
            self.attributes == other.attributes,
            format!("{:?}, {:?}", self.attributes, other.attributes),
        );
        look(
            "names",
            !with_names || self.names == other.names,
            format!("{:?}, {:?}", self.names, other.names),
        );
        told
    }
}

// ---------------------------
//   attributes
// ---------------------------
/// The extended attributes of what is at a path, but for those that the system gives by itself.
fn attributes(path: &Path) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut read = Vec::with_capacity(64 << 10);
    if rustix::fs::llistxattr(path, spare_capacity(&mut read)).is_err() {
        return BTreeMap::new();
    }
    let names: Vec<Vec<u8>> = read.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect();
    let mine = names
        .into_iter()
        .filter(|name| !name.is_empty() && !name.starts_with(b"security."));
    let value = |name: Vec<u8>| {
        let mut read = Vec::with_capacity(64 << 10);
        rustix::fs::lgetxattr(path, name.as_slice(), spare_capacity(&mut read)).ok()?;
        Some((name, read))
    };
    mine.filter_map(value).collect()
}

// ---------------------------
//   look
// ---------------------------
/// All there is in a folder, and the folder.
fn look(top: &Path) -> Things {
    let (mut things, mut files) = (Things::new(), BTreeMap::<u64, BTreeSet<PathBuf>>::new());
    let mut left = vec![PathBuf::new()];
    while let Some(inner) = left.pop() {
        let path = if inner.as_os_str().is_empty() {
            top.to_path_buf()
        } else {
            top.join(&inner)
        };
        let found = path.symlink_metadata().unwrap();
        if found.is_file() {
            files.entry(found.ino()).or_default().insert(inner.clone());
        }
        if found.is_dir() {
            left.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| inner.join(entry.unwrap().file_name())),
            );
        }
        things.insert(inner, Thing::at(&path));
    }
    for names in files.values() {
        for name in names {
            things.get_mut(name).unwrap().names.clone_from(names);
        }
    }
    things
}

// ---------------------------
//   access_list
// ---------------------------
/// An access list as the kernel has it: the owner, one more user, the group, the most that these two may, and the others.
fn access_list(dice: &mut Dice, mode: u32) -> Vec<u8> {
    let nobody = u32::MAX;
    let lines = [
        (1, mode >> 6 & 7, nobody),
        (2, dice.one(&[4, 5, 7]), 1000),
        (4, mode >> 3 & 7, nobody),
        (16, 7, nobody),
        (32, mode & 7, nobody),
    ];
    let mut list = 2_u32.to_le_bytes().to_vec();
    for (who, may, number) in lines {
        list.extend(u16::to_le_bytes(who));
        list.extend(u16::try_from(may).unwrap().to_le_bytes());
        list.extend(number.to_le_bytes());
    }
    list
}

// ---------------------------
//   dated
// ---------------------------
/// Give what is at a path a time, in nanoseconds since 1970: a link its own.
fn dated(path: &Path, time: i128) {
    let time = Timespec {
        tv_sec: (time / SECOND).try_into().unwrap(),
        tv_nsec: (time % SECOND).try_into().unwrap(),
    };
    let times = Timestamps {
        last_access: time,
        last_modification: time,
    };
    rustix::fs::utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW).unwrap();
}

// ---------------------------
//   dress
// ---------------------------
/// Give what is at a path an owner, a mode, an attribute, access lists and a time, by chance. Who runs the test may always read
/// it and change it.
fn dress(dice: &mut Dice, path: &Path) {
    let found = path.symlink_metadata().unwrap();
    if nix::unistd::geteuid().is_root() {
        lchown(path, Some(dice.one(&OWNERS)), Some(dice.one(&OWNERS))).unwrap();
    }
    if !found.is_symlink() {
        // What it has goes now and then, an access list as well.
        for name in attributes(path).into_keys().filter(|_| dice.chance(50)) {
            rustix::fs::lremovexattr(path, name.as_slice()).unwrap();
        }
        // A disk may have nothing of the kind.
        let give = |name: &str, value: &[u8]| {
            let _ = rustix::fs::lsetxattr(path, name, value, XattrFlags::empty());
        };
        if dice.chance(30) && (found.is_file() || found.is_dir()) {
            let count = dice.one(&[0, 3, 300]);
            give(dice.one(&["user.one", "user.two"]), &dice.bytes(count));
        }
        let (mine, special) = if found.is_dir() {
            (0o700, [0, 0, 0o1000, 0o2000])
        } else {
            (0o600, [0, 0, 0, 0o4000])
        };
        let mode = mine | dice.below(0o100) | dice.one(&special);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        if dice.chance(20) {
            give("system.posix_acl_access", &access_list(dice, mode));
        }
        if found.is_dir() && dice.chance(15) {
            give("system.posix_acl_default", &access_list(dice, mode));
        }
    }
    dated(
        path,
        i128::from(1_500_000_000 + dice.below(200_000_000)) * SECOND + i128::from(dice.below(1_000_000_000)),
    );
}

// ---------------------------
//   make
// ---------------------------
/// Put some things into a folder, and into those in it. A file may be another name of one of files, which has those made.
fn make(dice: &mut Dice, folder: &Path, depth: u32, names: &[&[u8]], files: &mut Vec<PathBuf>) {
    for _ in 0..=dice.below(5) {
        let path = folder.join(OsStr::from_bytes(dice.one(names)));
        if path.symlink_metadata().is_ok() {
            continue;
        }
        match dice.below(100) {
            0..30 if depth > 0 => {
                std::fs::create_dir(&path).unwrap();
                make(dice, &path, depth - 1, names, files);
            }
            30..40 => symlink(dice.one(&["a", "/etc/hostname", "../gone", "x y"]), &path).unwrap(),
            40..50 if !files.is_empty() => {
                let file = usize::try_from(dice.below(u32::try_from(files.len()).unwrap())).unwrap();
                std::fs::hard_link(&files[file], &path).unwrap();
                continue;
            }
            50..54 => rustix::fs::mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap(),
            kind => {
                std::fs::write(&path, if kind > 90 { Vec::new() } else { dice.text() }).unwrap();
                files.push(path.clone());
            }
        }
        dress(dice, &path);
    }
}

// ---------------------------
//   change
// ---------------------------
/// Change some of what is in a folder, and the folder: what there is, what is in it, and all that goes with it.
fn change(dice: &mut Dice, top: &Path) {
    let all: Vec<PathBuf> = look(top).into_keys().collect();
    // What is in a folder before the folder.
    for inner in all.iter().rev().filter(|inner| !inner.as_os_str().is_empty()) {
        let path = top.join(inner);
        let Ok(found) = path.symlink_metadata() else { continue };
        match dice.below(100) {
            0..12 if found.is_dir() => std::fs::remove_dir_all(&path).unwrap(),
            0..12 => std::fs::remove_file(&path).unwrap(),
            12..24 => dress(dice, &path),
            24..36 if found.is_file() => {
                // Into a folder with the sticky bit the system lets not even root write to a file of somebody else's so.
                let is_sticky = path.parent().unwrap().metadata().unwrap().mode() & 0o1000 != 0;
                if is_sticky || dice.chance(30) {
                    std::fs::remove_file(&path).unwrap();
                }
                std::fs::write(&path, dice.text()).unwrap();
                let was = i128::from(found.mtime()) * SECOND + i128::from(found.mtime_nsec());
                if dice.chance(50) {
                    dated(&path, was + dice.one(&[-SECOND, 0, SECOND]));
                }
            }
            36..40 => {
                let other = path.with_file_name(OsStr::from_bytes(dice.one(&SINCE)));
                if other.symlink_metadata().is_err() {
                    std::fs::rename(&path, other).unwrap();
                }
            }
            40..44 if found.is_dir() => make(dice, &path, 1, &SINCE, &mut Vec::new()),
            _ => {}
        }
    }
    if dice.chance(50) {
        dress(dice, top);
    }
}

// ---------------------------
//   asked
// ---------------------------
/// What a restore is asked for: the whole folder, or some of what was in it, none in another one and each by a name that can be
/// typed.
fn asked(dice: &mut Dice, then: &Things) -> Vec<PathBuf> {
    let typed = |path: &&PathBuf| {
        path.to_str()
            .is_some_and(|name| !name.is_empty() && !name.contains(char::is_control))
    };
    let names: Vec<&PathBuf> = then.keys().filter(typed).collect();
    let mut asked: Vec<PathBuf> = Vec::new();
    if !names.is_empty() && dice.chance(50) {
        for _ in 0..=dice.below(4) {
            let one = dice.one(&names);
            if !asked.iter().any(|other| other.starts_with(one) || one.starts_with(other)) {
                asked.push(one.clone());
            }
        }
    }
    if asked.is_empty() { vec![PathBuf::new()] } else { asked }
}

// ---------------------------
//   Promise
// ---------------------------
/// What is to be there after a restore.
struct Promise {
    /// All of it.
    things: Things,
    /// The folders into which something came back, or out of which something went, and that are not to be as in the backup: their
    /// time may be of now.
    moved: BTreeSet<PathBuf>,
    /// The names of a file that has others too, which came back: what goes with it changes with them.
    shared: BTreeSet<PathBuf>,
}

// ---------------------------
//   Promise impl
// ---------------------------
impl Promise {
    /// What docs/guide/restore.md says of a way.
    fn of(way: &str, then: &Things, since: &Things, asked: &[PathBuf]) -> Self {
        let chosen = |path: &PathBuf| asked.iter().any(|one| path.starts_with(one));
        // What is on the way to something that was chosen, and is not there any more, comes back with it.
        let way_to = asked.iter().flat_map(|one| one.ancestors().skip(1));
        let way_to: BTreeSet<PathBuf> = way_to.filter(|up| !since.contains_key(*up)).map(Path::to_path_buf).collect();
        let as_then = ["rollback", "replace"].contains(&way);
        let stays = |path: &PathBuf, backed_up: &Thing| {
            let there = since.get(path).filter(|_| !as_then);
            there.is_some_and(|there| way == "keep" || there.is_folder() || there.time >= backed_up.time)
        };
        // A rollback takes away what is new in a folder; one file has nothing in it.
        let in_folder = |path: &PathBuf| {
            let mut folders = asked.iter().filter(|one| since.get(*one).is_some_and(Thing::is_folder));
            folders.any(|one| path.starts_with(one))
        };
        let goes = |path: &PathBuf| way == "rollback" && !then.contains_key(path) && in_folder(path);
        let mut things: Things = since
            .iter()
            .filter(|(path, _)| !goes(path))
            .map(|(path, one)| (path.clone(), one.clone()))
            .collect();
        let back = then
            .iter()
            .filter(|(path, one)| (chosen(path) || way_to.contains(*path)) && !stays(path, one));
        things.extend(back.map(|(path, one)| (path.clone(), one.clone())));
        let came_or_went = things
            .keys()
            .filter(|path| !since.contains_key(*path))
            .chain(since.keys().filter(|path| !things.contains_key(*path)));
        let folders = came_or_went.chain(asked).filter_map(|path| path.parent());
        let moved = folders
            .map(Path::to_path_buf)
            .filter(|path| !(as_then && chosen(path)))
            .collect();
        let other_names = |(path, one): (&PathBuf, &Thing)| {
            let another = one.names.iter().any(|name| chosen(name) && then.contains_key(name));
            (another && !(chosen(path) && then.contains_key(path))).then(|| path.clone())
        };
        let shared = since.iter().filter_map(other_names).collect();
        Self { things, moved, shared }
    }

    /// What of it was not kept, in words.
    fn broken(&self, found: &Things, with_names: bool) -> Vec<String> {
        let all: BTreeSet<&PathBuf> = self.things.keys().chain(found.keys()).collect();
        let mut told = Vec::new();
        for path in all.into_iter().filter(|path| !self.shared.contains(*path)) {
            match (self.things.get(path), found.get(path)) {
                (Some(wanted), Some(found)) => {
                    let differs = wanted.differs(found, !self.moved.contains(path), with_names);
                    told.extend(differs.into_iter().map(|what| format!("{}: {what}", path.display())));
                }
                (Some(_), None) => told.push(format!("{}: it is not there", path.display())),
                _ => told.push(format!("{}: it is there", path.display())),
            }
        }
        told
    }
}

// ---------------------------
//   keeps_its_word
// ---------------------------
/// Some folders restored in one way, and each restore undone.
async fn keeps_its_word(way: &str) {
    let dir = tempfile::tempdir().unwrap();
    let Some(restic) = real_restic(dir.path()) else {
        println!("QUICKREST_TEST_ENGINE is not set: no engine to hold against what is promised");
        return;
    };
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let docs = dir.path().join("data/docs");
    let number = |name: &str| std::env::var(name).ok().map(|number| number.parse::<u64>().unwrap());
    let first = number("QUICKREST_TEST_SEED").unwrap_or(1);
    let seeds = number("QUICKREST_TEST_ROUNDS").map_or(SEEDS.to_vec(), |rounds| (first..first + rounds).collect());
    for seed in seeds {
        let dice = &mut Dice(seed);
        std::fs::remove_dir_all(&docs).unwrap();
        std::fs::create_dir(&docs).unwrap();
        make(dice, &docs, 3, &NAMES, &mut Vec::new());
        dress(dice, &docs);
        let then = look(&docs);
        let asked = asked(dice, &then);
        let paths: Vec<PathBuf> = asked
            .iter()
            .map(|one| {
                if one.as_os_str().is_empty() {
                    docs.clone()
                } else {
                    docs.join(one)
                }
            })
            .collect();
        let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        // A warning when there is no file in it.
        assert!(
            [SUCCESS, WARNING].contains(&made["status"].as_str().unwrap()),
            "{seed}: {made}"
        );
        change(dice, &docs);
        let since = look(&docs);
        let back = json!({"snapshot": made["summary"]["snapshot_id"], "paths": paths, "into": "in_place", "existing": way, "backup_first": true});
        let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
        let what = format!("seed {seed}, {way}, {asked:?}: {told}");
        // One folder that had nothing in it is not gone back to, and it says so.
        if told["error_code"] != json!(restoring::ROLLBACK_EMPTY) {
            assert_eq!(
                (&told["status"], &told["error_code"]),
                (&json!(SUCCESS), &Value::Null),
                "{what}"
            );
            let whole = way == "rollback" && asked[0].as_os_str().is_empty();
            let broken = Promise::of(way, &then, &since, &asked).broken(&look(&docs), whole);
            assert!(broken.is_empty(), "{}\n{what}", broken.join("\n"));
        }
        let undo = json!({"snapshot": told["summary"]["backup_snapshot"], "paths": [docs], "into": "in_place", "existing": "rollback"});
        let told = run(&engine, RESTORE, &repo, None, undo).await.with_log();
        if told["error_code"] != json!(restoring::ROLLBACK_EMPTY) {
            assert_eq!(told["status"], json!(SUCCESS), "undone: {what}\n{told}");
            let all_of_it = [PathBuf::new()];
            let broken = Promise::of("rollback", &since, &since, &all_of_it).broken(&look(&docs), true);
            assert!(broken.is_empty(), "undone: {}\n{what}", broken.join("\n"));
        }
    }
}

/// What is there stays as it is, folders too; what is missing is as in the backup.
#[tokio::test]
async fn real_engine_keeps_its_word_of_keep() {
    keeps_its_word("keep").await;
}

/// So it is but for the files that are older than those of the backup.
#[tokio::test]
async fn real_engine_keeps_its_word_of_newer() {
    keeps_its_word("newer").await;
}

/// All that the backup has is as it was, and what it has not stays.
#[tokio::test]
async fn real_engine_keeps_its_word_of_replace() {
    keeps_its_word("replace").await;
}

/// All is as it was, and nothing else is there.
#[tokio::test]
async fn real_engine_keeps_its_word_of_rollback() {
    keeps_its_word("rollback").await;
}
