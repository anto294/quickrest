//! Files that a disk takes for one.
//!
//! A disk with FAT or exFAT, and most shares of Windows, do not tell capital letters from small ones. Of two files whose
//! names differ by that alone a restore writes the one, then the other over it, and restic says that it restored both.
//!
//! So after a restore onto such a disk the files of the snapshot are gone through once more, and those that are not there
//! are told. On any other disk it costs the look at some names.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};

use super::{
    EXIT_OK, Engine, FILE_ERRORS_LOGGED, MISSING_NAMED, OpError, OpResult, Operation, Repo, SOURCE_QUICKREST, Target, Value,
};
use crate::config::latest_filter;
use crate::restoring::{Request, Run};

/// The folders in which a name with a letter is looked for, at most.
const LOOKED_IN: usize = 200;
/// The names that may be one with another, at most: those after them are not looked at.
const ALIKE_KEPT: usize = 10_000;

// ---------------------------
//   folded
// ---------------------------
/// A path as a disk that merges names knows it: no capital letters, and no dots or spaces at the end of a name, which
/// such a disk cuts off.
fn folded(path: &str) -> String {
    let parts: Vec<String> = path
        .split('/')
        .map(|part| part.trim_end_matches(['.', ' ']).to_lowercase())
        .collect();
    parts.join("/")
}

// ---------------------------
//   merges
// ---------------------------
/// Whether the disk of a folder takes for one two names that differ by their capital letters: the first one there that has
/// letters is asked for with the other ones. Blocking.
fn merges(folder: &Path) -> bool {
    let mut folders = VecDeque::from([folder.to_path_buf()]);
    for _ in 0..LOOKED_IN {
        let Some(folder) = folders.pop_front() else { break };
        let names = names_in(&folder);
        for name in names.iter().filter_map(|name| name.to_str()) {
            let other: String = name.chars().map(other_case).collect();
            if other != name {
                return !names.iter().any(|one| one.as_os_str() == OsStr::new(&other))
                    && folder.join(&other).symlink_metadata().is_ok();
            }
        }
        folders.extend(
            names
                .iter()
                .map(|name| folder.join(name))
                .filter(|one| one.symlink_metadata().is_ok_and(|one| one.is_dir())),
        );
    }
    false
}

/// A letter as a capital when it is a small one, and the other way round.
fn other_case(letter: char) -> char {
    if letter.is_ascii_lowercase() {
        letter.to_ascii_uppercase()
    } else {
        letter.to_ascii_lowercase()
    }
}

/// The names in a folder; none when it cannot be read.
fn names_in(folder: &Path) -> Vec<OsString> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.file_name()).collect()
}

// ---------------------------
//   Alike
// ---------------------------
/// The files that a restore wrote, by what a disk that merges names knows them as.
#[derive(Debug, Default)]
struct Alike {
    /// Those seen: a number for each, for there may be millions.
    seen: HashSet<u64>,
    /// Those of which another one was seen before, where they should be on the disk.
    again: Vec<PathBuf>,
}

// ---------------------------
//   Alike impl
// ---------------------------
impl Alike {
    /// See one that should be at path.
    fn see(&mut self, path: &str) {
        let mut number = DefaultHasher::new();
        folded(path).hash(&mut number);
        if !self.seen.insert(number.finish()) && self.again.len() < ALIKE_KEPT {
            self.again.push(path.into());
        }
    }

    /// Those that are not there: of the files with such a name the disk has one. Blocking.
    fn lost(self) -> Vec<PathBuf> {
        let mut folders: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut is_lost = |path: &PathBuf| {
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return false;
            };
            let there = folders.entry(folder.to_path_buf()).or_insert_with(|| {
                let names = names_in(folder);
                names.iter().map(|name| folded(&name.to_string_lossy())).collect()
            });
            let wanted = folded(&name.to_string_lossy());
            there.iter().filter(|one| **one == wanted).count() < 2
        };
        self.again.into_iter().filter(|path| is_lost(path)).collect()
    }
}

// ---------------------------
//   place_of
// ---------------------------
/// Where a restore wrote a file of a snapshot: by the run that started nearest to it.
fn place_of(runs: &[Run], path: &str) -> Option<String> {
    let inside = |run: &Run| {
        let rest = path.strip_prefix(run.subfolder.trim_end_matches('/'))?;
        rest.starts_with('/')
            .then(|| (run.subfolder.len(), format!("{}{rest}", run.target.trim_end_matches('/'))))
    };
    runs.iter()
        .filter_map(inside)
        .max_by_key(|(from, _)| *from)
        .map(|(_, place)| place)
}

impl Engine {
    /// The files of a restore that are not there, since the disk took each for another one: in words, None when there is
    /// none of them, or when nobody can tell.
    pub(super) async fn merged(
        &self,
        op: &Operation,
        request: &Request,
        (repo, target): (&Repo, &Target),
        runs: &[Run],
    ) -> OpResult<Option<String>> {
        let folders: Vec<PathBuf> = runs.iter().map(|run| PathBuf::from(&run.target)).collect();
        let look = move || folders.iter().any(|folder| merges(folder));
        if !tokio::task::spawn_blocking(look).await.unwrap_or(false) {
            return Ok(None);
        }
        let mut args: Vec<String> = ["ls", "--json", "--recursive"].map(String::from).to_vec();
        args.extend(latest_filter(&request.snapshot, &repo.plan));
        args.extend(["--".to_string(), request.snapshot.clone()]);
        args.extend(request.paths.iter().cloned());
        let mut alike = Alike::default();
        let mut on_json = |node: &Value| {
            let is_file = node["type"].as_str().is_some_and(|kind| kind != "dir") && node["path"].is_string();
            let place = node["path"]
                .as_str()
                .filter(|_| is_file)
                .and_then(|path| place_of(runs, path));
            if let Some(place) = place {
                alike.see(&place);
            }
        };
        let listed = self
            .restic
            .run(target, &args, Some(&mut on_json), None, None, false, &op.cancel)
            .await;
        match listed.map_err(OpError::from) {
            Ok(listed) if listed.exit_code == EXIT_OK => {}
            Err(OpError::Cancelled) => return Err(OpError::Cancelled),
            _ => {
                let text = "This disk does not tell capital letters from small ones, and which files it took for others cannot be looked for";
                self.log(op, text, SOURCE_QUICKREST);
                return Ok(None);
            }
        }
        let lost = tokio::task::spawn_blocking(move || alike.lost()).await.unwrap_or_default();
        let many = lost.len();
        let named = usize::try_from(FILE_ERRORS_LOGGED).unwrap_or(usize::MAX);
        for path in lost.iter().take(named) {
            self.log(
                op,
                &format!("The disk took another file for this one: {}", path.display()),
                SOURCE_QUICKREST,
            );
        }
        if many > named {
            self.log(op, &format!("And {} more", many - named), SOURCE_QUICKREST);
        }
        let first: Vec<String> = lost
            .iter()
            .take(MISSING_NAMED)
            .map(|path| path.display().to_string())
            .collect();
        Ok((many > 0).then(|| match many - first.len() {
            0 => first.join(", "),
            more => format!("{} (and {more} more)", first.join(", ")),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two files whose names differ by a capital letter, or by a dot at the end, are two here: none of them is lost, and
    /// this disk does not merge them. Where there is one in their place the other is told, in a folder that is one with
    /// another too.
    #[test]
    fn what_a_disk_took_for_one() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        let whole = |path: &str| at(path).to_string_lossy().into_owned();
        for folder in ["2026/12", "2026/12/Sub", "one"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        assert!(!merges(dir.path()) && !merges(&at("2026")) && !merges(&at("not there")));
        for file in [
            "2026/12/Note.txt",
            "2026/12/note.txt",
            "2026/12/7",
            "one/Note.txt",
            "one/same",
        ] {
            std::fs::write(at(file), "x").unwrap();
        }
        assert!(!merges(dir.path()) && !merges(&at("one")));
        let lost = |paths: &[&str]| {
            let mut alike = Alike::default();
            for path in paths {
                alike.see(&whole(path));
            }
            alike.lost()
        };
        assert!(lost(&["2026/12/Note.txt", "2026/12/note.txt", "2026/12/7", "one/Note.txt"]).is_empty());
        assert_eq!(
            lost(&["one/Note.txt", "one/NOTE.txt", "one/note.txt."]),
            [at("one/NOTE.txt"), at("one/note.txt.")]
        );
        // As the disk shows it, the folder One is there by the name of the first one alone.
        assert_eq!(lost(&["One/same", "one/same", "one/other"]), [at("one/same")]);
        assert!(lost(&["one/same", "one/Same/x", "x/same"]).is_empty());
    }

    /// Where the files of a snapshot are after a restore: under the folder of the run that began nearest to them.
    #[test]
    fn where_a_file_was_written() {
        let run = |subfolder: &str, target: &str| Run {
            subfolder: subfolder.into(),
            target: target.into(),
            ..Run::default()
        };
        let apart = [run("", "/mnt/back")];
        assert_eq!(place_of(&apart, "/srv/a").as_deref(), Some("/mnt/back/srv/a"));
        let in_place = [
            run("/srv", "/srv"),
            run("/srv/deep", "/srv/deep"),
            run("/home/me", "/mnt/me/"),
        ];
        for (path, place) in [
            ("/srv/a", Some("/srv/a")),
            ("/srv/deep/b", Some("/srv/deep/b")),
            ("/home/me/c", Some("/mnt/me/c")),
            ("/home/meg/c", None),
            ("/srv", None),
        ] {
            assert_eq!(place_of(&in_place, path).as_deref(), place, "{path}");
        }
        assert_eq!(place_of(&[run("/", "/")], "/etc/hosts").as_deref(), Some("/etc/hosts"));
    }
}
