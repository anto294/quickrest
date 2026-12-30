//! The files prepared for download: a folder or a file of a snapshot made ready on this machine, as
//! a zip, a tar or as it is, to be taken later from the page, and more than once.
//!
//! A download straight from the repository takes as long as restic takes to read it, with the page
//! open, no size to tell and nothing to go on from when the connection breaks. That is well for what
//! is small. For what is large, or far away, an operation (engine/archive.rs) writes it here first.
//!
//! What is here is what the backups keep sealed, in clear. So it is root's alone (the folder 0700,
//! the files 0600), it goes by itself after some hours (settings.archive_hours), no backup takes it
//! along, and nobody gets it who may not browse the snapshots of its plan (the API's part).
//!
//! In the folder (DOWNLOADS_DIR), for each: ID.part while it is written, then ID.data, and ID.json
//! that says what it is, written last: one without it was left halfway, by a power cut say, and goes
//! at the next start. The folder is marked when it is first used, empty: one that holds other things,
//! by a mistake in the environment, is refused, and nothing in it is touched. One on a share that is
//! mounted after the start, or that goes away for a while, is read when it comes.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::paths::{PathError, folder_is_empty};
use crate::storage::write_atomic;

/// The file that marks the folder as QuickRest's.
const MARK: &str = ".quickrest-downloads";
/// What the mark says to who finds it.
const MARK_WORDS: &str = "Files that QuickRest prepared for download: they go by themselves. Do not put anything else here.\n";
/// The letters and digits of an ID.
const ID_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// The length of an ID.
const ID_LENGTH: usize = 12;
/// How long one is kept, in hours: unless the settings say otherwise, and what they may say.
pub const HOURS: i64 = 24;
/// The least hours.
pub const HOURS_MIN: i64 = 1;
/// The most hours: a week.
pub const HOURS_MAX: i64 = 168;
/// One made later than now by more than this, in seconds, was made while the clock was ahead: it goes, or it
/// would stay until the clock is there again.
const AHEAD: f64 = 3600.0;

// ---------------------------
//   Archive
// ---------------------------
/// One that is ready.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Archive {
    /// Its ID.
    pub id: String,
    /// The repository it was taken from.
    pub repo: String,
    /// The snapshot.
    pub snapshot: String,
    /// The path in it.
    pub path: String,
    /// "zip" or "tar"; "" for a file as it is.
    pub archive: String,
    /// Its bytes.
    pub size: u64,
    /// When it was ready, in seconds.
    pub made: f64,
    /// Who asked for it.
    pub by: String,
}

impl Archive {
    /// When it goes, in seconds, kept for so many hours.
    #[allow(clippy::cast_precision_loss)]
    pub fn ends(&self, hours: i64) -> f64 {
        self.made + hours.clamp(HOURS_MIN, HOURS_MAX) as f64 * 3600.0
    }
}

// ---------------------------
//   Part
// ---------------------------
/// One that is being written: it goes when it is dropped, unless it was kept.
pub struct Part {
    /// Its ID.
    pub id: String,
    /// Where it is.
    path: PathBuf,
    /// The file, to write to; taken by who writes it.
    pub file: Option<File>,
}

impl Drop for Part {
    /// What was not kept is taken away.
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// ---------------------------
//   Archives
// ---------------------------
/// Those that are ready, and their folder.
pub struct Archives {
    /// DOWNLOADS_DIR.
    folder: PathBuf,
    /// Each by its ID.
    ready: Mutex<BTreeMap<String, Archive>>,
    /// Counts the times that they changed, from the time of the start in milliseconds.
    revision: AtomicU64,
    /// Whether the folder was not there when it was last looked at.
    late: AtomicBool,
    /// One is written at a time: the room for the next is looked at once this one took its own.
    pub turn: tokio::sync::Mutex<()>,
}

/// The lock of a mutex; what panicked with it left it whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Archives {
    /// Those of a folder, which is made when the first one is.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            ready: Mutex::default(),
            revision: AtomicU64::new((crate::history::now() * 1000.0) as u64),
            late: AtomicBool::default(),
            turn: tokio::sync::Mutex::default(),
        }
    }

    /// Another number whenever one was made or deleted, and after a restart too: a page that was open meanwhile
    /// would take the same number for the same files.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// The folder.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Read what is there, at the start, and take away what a stop left halfway: how many. Only the files of
    /// ours, by their names, and only in a folder that is marked.
    pub fn load(&self) -> usize {
        if !self.is_there() {
            self.is_away();
            return 0;
        }
        self.late.store(false, Ordering::SeqCst);
        crate::storage::tidy(&self.folder);
        let mut ready = BTreeMap::new();
        let mut halves = Vec::new();
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((id, kind)) = name.split_once('.').filter(|(id, _)| is_id(id)) else {
                continue;
            };
            match kind {
                "json" => match self.read(id) {
                    Some(archive) => drop(ready.insert(id.to_string(), archive)),
                    None => halves.push(entry.path()),
                },
                "part" => halves.push(entry.path()),
                "data" if self.read(id).is_none() => halves.push(entry.path()),
                _ => {}
            }
        }
        let gone = halves.iter().filter(|path| fs::remove_file(path).is_ok()).count();
        *lock(&self.ready) = ready;
        self.revision.fetch_add(1, Ordering::SeqCst);
        gone
    }

    /// The folder was not there at the start: what is in it is read once it is used.
    pub fn is_away(&self) {
        self.late.store(true, Ordering::SeqCst);
    }

    /// Delete what is still in the folder that was used before, unless it is this one by another name: nobody
    /// would look at it any more, and it would stay there in clear. The folder goes too, when nothing else is in
    /// it. How many files there were.
    pub fn leave(&self, before: &Path) -> usize {
        let which = |path: &Path| fs::metadata(path).map(|meta| (meta.dev(), meta.ino())).ok();
        let old = which(before);
        if old.is_none() || old == which(&self.folder) {
            return 0;
        }
        let there = Self::new(before.to_path_buf());
        let halves = there.load();
        let ready: Vec<Archive> = lock(&there.ready).values().cloned().collect();
        let deleted = ready.iter().filter(|one| there.delete(&one.repo, &one.id).is_ok()).count();
        let mut left = fs::read_dir(before).into_iter().flatten().flatten();
        if left.all(|entry| entry.file_name() == MARK) && fs::remove_file(before.join(MARK)).is_ok() {
            let _ = fs::remove_dir(before);
        }
        halves + deleted
    }

    /// What an ID.json says, when its file is there and as large as it says.
    fn read(&self, id: &str) -> Option<Archive> {
        let archive: Archive = serde_json::from_slice(&fs::read(self.at(id, "json")).ok()?).ok()?;
        let data = fs::symlink_metadata(self.at(id, "data")).ok()?;
        (archive.id == id && data.is_file() && data.len() == archive.size).then_some(archive)
    }

    /// The path of a file of one.
    fn at(&self, id: &str, kind: &str) -> PathBuf {
        self.folder.join(format!("{id}.{kind}"))
    }

    /// Begin one: an empty file, that only root can read.
    pub fn begin(&self) -> Result<Part, PathError> {
        let invalid = |_: io::Error| PathError::new("downloads_invalid", &self.folder.to_string_lossy());
        let real = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        if !real(&self.folder) {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.folder)
                .map_err(invalid)?;
            if !real(&self.folder) {
                return Err(invalid(io::Error::other("a link")));
            }
        }
        let mark = self.folder.join(MARK);
        if fs::symlink_metadata(&mark).is_err() {
            if !folder_is_empty(&self.folder) {
                return Err(PathError::new("downloads_not_empty", &self.folder.to_string_lossy()));
            }
            fs::write(&mark, MARK_WORDS).map_err(invalid)?;
        }
        if self.late.load(Ordering::SeqCst) {
            self.load();
        }
        fs::set_permissions(&self.folder, fs::Permissions::from_mode(0o700)).map_err(invalid)?;
        // Asked again: a disk that keeps no permissions takes them without a word.
        if !is_closed(fs::metadata(&self.folder).map_err(invalid)?.permissions().mode()) {
            return Err(PathError::new("downloads_open", &self.folder.to_string_lossy()));
        }
        let id = crate::random::choice(ID_CHARS, ID_LENGTH);
        let path = self.at(&id, "part");
        let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path);
        Ok(Part {
            id,
            path,
            file: Some(file.map_err(invalid)?),
        })
    }

    /// Keep one that is whole, its file written and closed: from now on it can be taken.
    pub fn keep(&self, part: &Part, archive: Archive) -> io::Result<()> {
        let data = self.at(&part.id, "data");
        File::open(&part.path)?.sync_all()?;
        fs::rename(&part.path, &data)?;
        let told = serde_json::to_vec(&archive).map_err(io::Error::other)?;
        if let Err(err) = write_atomic(&self.at(&part.id, "json"), &told) {
            let _ = fs::remove_file(&data);
            return Err(err);
        }
        lock(&self.ready).insert(archive.id.clone(), archive);
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// All of them, the last one made first.
    pub fn all(&self) -> Vec<Archive> {
        let mut found: Vec<Archive> = lock(&self.ready).values().cloned().collect();
        found.sort_by(|a, b| b.made.total_cmp(&a.made));
        found
    }

    /// Those of a repository, the last one made first.
    pub fn of(&self, repo: &str) -> Vec<Archive> {
        let mut found = self.all();
        found.retain(|one| one.repo == repo);
        found
    }

    /// The one that is ready already of what is wanted: the same path of the same snapshot, in the same form. Its
    /// time begins anew, for who asks now. None when there is none, or its file is not there.
    pub fn again(&self, wanted: &Archive) -> Option<Archive> {
        let what = |one: &Archive| (one.repo.clone(), one.snapshot.clone(), one.path.clone(), one.archive.clone());
        let mut ready = lock(&self.ready);
        let one = ready.values_mut().find(|one| what(one) == what(wanted))?;
        self.read(&one.id)?;
        let renewed = Archive {
            made: wanted.made,
            by: wanted.by.clone(),
            ..one.clone()
        };
        let told = serde_json::to_vec(&renewed).ok()?;
        write_atomic(&self.at(&one.id, "json"), &told).ok()?;
        one.clone_from(&renewed);
        self.revision.fetch_add(1, Ordering::SeqCst);
        Some(renewed)
    }

    /// One of a repository, and its file; one that is deleted meanwhile is read to its end all the same. One
    /// whose file somebody took away by hand is not offered any more.
    pub fn open(&self, repo: &str, id: &str) -> Option<(Archive, File)> {
        let archive = lock(&self.ready).get(id).filter(|one| one.repo == repo).cloned()?;
        match File::open(self.at(id, "data")) {
            Ok(file) => Some((archive, file)),
            Err(err) => {
                if err.kind() == io::ErrorKind::NotFound && self.is_there() {
                    let _ = self.delete(repo, id);
                }
                None
            }
        }
    }

    /// Whether the folder is there, and ours: a share may be away, with what is in it.
    fn is_there(&self) -> bool {
        #[cfg(test)]
        crate::alive::tests::nobody_waits(&self.folder);
        fs::symlink_metadata(self.folder.join(MARK)).is_ok()
    }

    /// Delete one of a repository: what it was, None when there is none. Its file goes first: while it is
    /// there, what says so is too.
    pub fn delete(&self, repo: &str, id: &str) -> io::Result<Option<Archive>> {
        let mut ready = lock(&self.ready);
        if ready.get(id).is_none_or(|one| one.repo != repo) {
            return Ok(None);
        }
        for kind in ["data", "json"] {
            match fs::remove_file(self.at(id, kind)) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(ready.remove(id))
    }

    /// Delete those whose time is over at now, kept for so many hours, and those of a repository that is not
    /// there any more: what each was, or why it could not go. While their folder is away none is offered, nor
    /// taken for deleted: they are read again when it comes back.
    pub fn expire(&self, now: f64, hours: i64, there: impl Fn(&str) -> bool) -> Vec<(Archive, io::Result<()>)> {
        let any = !lock(&self.ready).is_empty();
        if any && !self.is_there() {
            lock(&self.ready).clear();
            self.late.store(true, Ordering::SeqCst);
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
        // In its turn: one that is being written is no half.
        if self.late.load(Ordering::SeqCst)
            && let Ok(_turn) = self.turn.try_lock()
        {
            self.load();
        }
        let over = |one: &&Archive| one.ends(hours) <= now || one.made > now + AHEAD || !there(&one.repo);
        let gone: Vec<Archive> = lock(&self.ready).values().filter(over).cloned().collect();
        gone.into_iter()
            .map(|one| {
                let deleted = self.delete(&one.repo, &one.id).map(drop);
                (one, deleted)
            })
            .collect()
    }
}

// ---------------------------
//   is_closed
// ---------------------------
/// Whether a folder of this mode keeps everybody out but its owner. One on a FAT or exFAT disk, or on some shares,
/// has the mode of the mount, whatever it is given.
fn is_closed(mode: u32) -> bool {
    mode.trailing_zeros() >= 6
}

// ---------------------------
//   is_id
// ---------------------------
/// Whether a text may be the ID of one: it is part of a file's name.
pub fn is_id(text: &str) -> bool {
    text.len() == ID_LENGTH && text.bytes().all(|byte| ID_CHARS.contains(&byte))
}

#[cfg(test)]
pub mod tests {
    //! Tests, and a file made ready for the tests of other modules.

    use super::*;
    use std::io::{Read as _, Write as _};

    /// One made ready at a time, with these bytes.
    pub fn made(all: &Archives, repo: &str, bytes: &[u8], at: f64) -> Archive {
        let mut part = all.begin().unwrap();
        part.file.take().unwrap().write_all(bytes).unwrap();
        let archive = Archive {
            id: part.id.clone(),
            repo: repo.into(),
            snapshot: "abcd1234".into(),
            path: "/srv/docs".into(),
            archive: "zip".into(),
            size: bytes.len() as u64,
            made: at,
            by: "anna".into(),
        };
        all.keep(&part, archive.clone()).unwrap();
        archive
    }

    /// The files of the folder but its mark, sorted.
    fn files(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap().flatten();
        let names = entries.map(|entry| entry.file_name().to_string_lossy().into_owned());
        let mut names: Vec<String> = names.filter(|name| name != MARK).collect();
        names.sort();
        names
    }

    /// One is there once it is whole, for its own repository, and for root alone; and still is at the next start.
    #[test]
    fn one_is_made_and_taken() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a/downloads");
        let all = Archives::new(folder.clone());
        assert_eq!((all.load(), folder.exists()), (0, false), "made when it is needed");
        let part = all.begin().unwrap();
        assert!(all.of("r1").is_empty());
        assert_eq!(files(&folder), [format!("{}.part", part.id)]);
        drop(part);
        assert!(files(&folder).is_empty(), "one given up leaves nothing");
        let first = made(&all, "r1", b"first", 100.0);
        let last = made(&all, "r1", b"the last", 200.0);
        made(&all, "r2", b"of another", 300.0);
        assert_eq!(all.of("r1"), [last.clone(), first.clone()]);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        for name in files(&folder) {
            assert_eq!(mode(&folder.join(&name)), 0o600, "{name}");
        }
        assert!(is_closed(mode(&folder)) && ![0o777, 0o701, 0o750, 0o704].into_iter().any(is_closed));
        assert!(all.open("r2", &first.id).is_none() && all.open("r1", "../../etc/passwd").is_none());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let again = Archives::new(folder);
        assert_eq!(again.load(), 0);
        // No number of before comes back, or a page that is open would not read them again.
        assert!(again.revision() > all.revision());
        let (told, mut file) = again.open("r1", &last.id).unwrap();
        let mut read = String::new();
        // Deleted while somebody takes it: they have it whole.
        assert_eq!(again.delete("r2", &last.id).unwrap(), None);
        assert_eq!(again.delete("r1", &last.id).unwrap(), Some(last.clone()));
        file.read_to_string(&mut read).unwrap();
        assert_eq!((told, read.as_str()), (last.clone(), "the last"));
        assert!(again.open("r1", &last.id).is_none());
        assert_eq!(again.delete("r1", &last.id).unwrap(), None);
    }

    /// At the start what a stop left halfway goes, and nothing that is not ours.
    #[test]
    fn halves_go_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let all = Archives::new(dir.path().join("downloads"));
        let whole = made(&all, "r1", b"whole", 1.0);
        let short = made(&all, "r1", b"cut short", 1.0);
        let at = |name: &str| all.folder().join(name);
        fs::write(at(&format!("{}.data", short.id)), "cut").unwrap();
        for name in ["aaaaaaaaaaaa.part", "bbbbbbbbbbbb.data", "cccccccccccc.json"] {
            fs::write(at(name), "{}").unwrap();
        }
        for name in ["notes.txt", "short.part", "a-letter.data"] {
            fs::write(at(name), "somebody's").unwrap();
        }
        let again = Archives::new(all.folder().to_path_buf());
        // The one cut short is two files.
        assert_eq!(again.load(), 5);
        assert_eq!(again.of("r1"), std::slice::from_ref(&whole));
        let mut left = vec![format!("{}.data", whole.id), format!("{}.json", whole.id)];
        left.extend(["a-letter.data", "notes.txt", "short.part"].map(String::from));
        left.sort();
        assert_eq!(files(all.folder()), left);
        // A folder that was never ours is left as it is, and is not taken either.
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("aaaaaaaaaaaa.part"), "mine").unwrap();
        let wrong = Archives::new(other.clone());
        assert_eq!((wrong.load(), files(&other).len()), (0, 1));
        assert_eq!(wrong.begin().err().map(|err| err.code), Some("downloads_not_empty"));
        std::os::unix::fs::symlink(&other, dir.path().join("link")).unwrap();
        let link = Archives::new(dir.path().join("link"));
        assert_eq!(link.begin().err().map(|err| err.code), Some("downloads_invalid"));
    }

    /// Each goes when its time is over, by the hours of now, or with its repository.
    #[test]
    fn each_goes_in_its_time() {
        let dir = tempfile::tempdir().unwrap();
        let all = Archives::new(dir.path().join("downloads"));
        let (old, new) = (made(&all, "r1", b"old", 0.0), made(&all, "r1", b"new", 7200.0));
        let orphan = made(&all, "gone", b"x", 7200.0);
        let there = |repo: &str| repo == "r1";
        let ids = |gone: Vec<(Archive, io::Result<()>)>| {
            gone.into_iter()
                .map(|(one, deleted)| deleted.map(|()| one.id).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(all.expire(7200.0, 24, there)), [orphan.id]);
        assert!(all.expire(24.0 * 3600.0 - 1.0, 24, there).is_empty());
        assert_eq!(ids(all.expire(24.0 * 3600.0, 24, there)), [old.id]);
        // Shorter hours count for one that is there; hours that are none are the least.
        assert_eq!(new.ends(0), 7200.0 + 3600.0);
        assert_eq!(ids(all.expire(7200.0 + 2.0 * 3600.0, 2, there)), [new.id]);
        assert!(files(all.folder()).is_empty());
        // Made while the clock was ahead, and put right since: its time would come in years. One minute is none.
        let (ahead, now) = (made(&all, "r1", b"ahead", 9e8), made(&all, "r1", b"now", 100.0));
        assert_eq!(ids(all.expire(60.0, 24, there)), [ahead.id]);
        assert_eq!(all.of("r1"), [now]);
    }

    /// The folder may be on a share that is mounted after the start: what is there is taken up when it comes, and
    /// goes in its time like any other.
    #[test]
    fn a_folder_that_comes_later_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let (place, away) = (dir.path().join("downloads"), dir.path().join("away"));
        let before = Archives::new(place.clone());
        let (old, new) = (made(&before, "r1", b"old", 0.0), made(&before, "r1", b"new", 1800.0));
        for later in ["looked at", "another is made"] {
            fs::rename(&place, &away).unwrap();
            let all = Archives::new(place.clone());
            assert_eq!((all.load(), all.expire(60.0, 24, |_| true).len()), (0, 0));
            fs::rename(&away, &place).unwrap();
            let told = all.revision();
            if later == "looked at" {
                // Not while one is written: it would be taken for a half.
                let turn = all.turn.try_lock().unwrap();
                all.expire(60.0, 24, |_| true);
                assert!(all.of("r1").is_empty());
                drop(turn);
                all.expire(60.0, 24, |_| true);
            } else {
                drop(all.begin().unwrap());
            }
            assert_eq!(all.of("r1"), [new.clone(), old.clone()], "{later}");
            assert_ne!(all.revision(), told, "the page reads them again");
        }
        let all = Archives::new(place);
        all.load();
        assert_eq!(all.expire(24.0 * 3600.0, 24, |_| true).len(), 1);
    }

    /// Asked for again, one that is ready is not made again: its time begins anew, for who asks now, and so it is
    /// at the next start. Another snapshot, path or form is another file.
    #[test]
    fn the_same_is_not_made_twice() {
        let dir = tempfile::tempdir().unwrap();
        let all = Archives::new(dir.path().join("downloads"));
        let one = made(&all, "r1", b"one", 100.0);
        let told = all.revision();
        let wanted = Archive {
            id: String::new(),
            size: 0,
            made: 5000.0,
            by: "bob".into(),
            ..one.clone()
        };
        for other in [
            Archive {
                repo: "r2".into(),
                ..wanted.clone()
            },
            Archive {
                snapshot: "ffff0000".into(),
                ..wanted.clone()
            },
            Archive {
                path: "/srv".into(),
                ..wanted.clone()
            },
            Archive {
                archive: "tar".into(),
                ..wanted.clone()
            },
        ] {
            assert_eq!(all.again(&other), None);
        }
        assert_eq!(all.revision(), told);
        let renewed = Archive {
            made: 5000.0,
            by: "bob".into(),
            ..one.clone()
        };
        assert_eq!(all.again(&wanted), Some(renewed.clone()));
        assert_ne!(all.revision(), told);
        let again = Archives::new(all.folder().to_path_buf());
        again.load();
        assert_eq!(again.of("r1"), [renewed]);
        // Its file was taken away by hand: it is made anew.
        fs::remove_file(all.folder().join(format!("{}.data", one.id))).unwrap();
        assert_eq!(all.again(&wanted), None);
    }

    /// What somebody takes away by hand is not offered any more. A folder that goes away, with its share, takes
    /// them all off the list and brings them back: none is taken for deleted while nobody can delete it.
    #[test]
    fn what_goes_away_is_not_offered() {
        let dir = tempfile::tempdir().unwrap();
        let (place, away) = (dir.path().join("downloads"), dir.path().join("away"));
        let all = Archives::new(place.clone());
        let (first, second) = (made(&all, "r1", b"one", 0.0), made(&all, "r1", b"two", 1.0));
        fs::remove_file(place.join(format!("{}.data", first.id))).unwrap();
        assert!(all.open("r1", &first.id).is_none());
        assert_eq!(all.of("r1"), std::slice::from_ref(&second));
        assert_eq!(files(&place).len(), 2, "nothing of it is left");
        fs::rename(&place, &away).unwrap();
        assert!(all.open("r1", &second.id).is_none());
        // Its time is over meanwhile.
        let late = 24.0 * 3600.0 + 60.0;
        assert_eq!(all.expire(late, 24, |_| true).len(), 0);
        assert!(all.of("r1").is_empty());
        fs::rename(&away, &place).unwrap();
        assert_eq!(all.expire(60.0, 24, |_| true).len(), 0);
        assert_eq!(all.all(), std::slice::from_ref(&second));
        assert_eq!(all.expire(late, 24, |_| true).len(), 1);
        assert!(files(&place).is_empty());
        // Taken away for good, another folder is made for the next one.
        fs::remove_dir_all(&place).unwrap();
        drop(all.begin().unwrap());
        assert!(place.is_dir());
    }

    /// Once they are kept elsewhere, what is still in the folder of before goes, and the folder with it: not when
    /// it is the same one by another name, and nothing that is not ours.
    #[test]
    fn the_folder_of_before_is_left_empty() {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("downloads");
        let all = Archives::new(before.clone());
        made(&all, "r1", b"one", 1.0);
        fs::write(before.join("aaaaaaaaaaaa.part"), "half").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&before, &link).unwrap();
        for same in [&before, &link] {
            assert_eq!(Archives::new(same.clone()).leave(&before), 0);
        }
        assert_eq!(files(&before).len(), 3);
        let now = Archives::new(dir.path().join("elsewhere"));
        assert_eq!((now.leave(&before), before.exists()), (2, false));
        assert_eq!(now.leave(&before), 0);
        // One with something else in it stays, with that.
        made(&all, "r1", b"one", 1.0);
        fs::write(before.join("notes.txt"), "mine").unwrap();
        assert_eq!((now.leave(&before), files(&before)), (1, vec!["notes.txt".to_string()]));
        assert!(before.join(MARK).exists());
        // One that was never ours is not touched.
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        assert_eq!((now.leave(&other), other.exists()), (0, true));
    }
}
