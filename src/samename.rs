//! Names that a disk takes for one.
//!
//! A disk with FAT or exFAT, and most shares of Windows, do not tell capital letters from small ones: what is asked for by the
//! one name is found by the other. Two files whose names differ by that alone cannot both be there, and one that had another
//! case when it was backed up is still the same.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::Path;

/// The folders in which a name with a letter is looked for, at most.
const LOOKED_IN: usize = 200;

// ---------------------------
//   folded
// ---------------------------
/// A path as such a disk knows it: without capital letters, and without the dots and spaces at the end of a name, which it
/// cuts off.
#[must_use]
pub fn folded(path: &str) -> String {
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
#[must_use]
pub fn merges(folder: &Path) -> bool {
    let mut folders = VecDeque::from([folder.to_path_buf()]);
    for _ in 0..LOOKED_IN {
        let Some(folder) = folders.pop_front() else { break };
        let names = names_in(&folder);
        for name in names.iter().filter_map(|name| name.to_str()) {
            let other: String = name.chars().map(other_case).collect();
            if other != name {
                let listed = names.iter().any(|one| one.as_os_str() == OsStr::new(&other));
                return !listed && folder.join(&other).symlink_metadata().is_ok();
            }
        }
        let is_folder = |path: &std::path::PathBuf| path.symlink_metadata().is_ok_and(|found| found.is_dir());
        folders.extend(names.iter().map(|name| folder.join(name)).filter(is_folder));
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

/// The names in a folder; none when it cannot be read. Blocking.
#[must_use]
pub fn names_in(folder: &Path) -> Vec<OsString> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.file_name()).collect()
}

// ---------------------------
//   Names
// ---------------------------
/// Some paths, as such a disk knows them: a number for each, for there may be millions.
#[derive(Debug, Clone, Default)]
pub struct Names(HashSet<u64>);

// ---------------------------
//   Names impl
// ---------------------------
impl Names {
    /// The number of a path.
    fn number(path: &str) -> u64 {
        let mut number = DefaultHasher::new();
        folded(path).hash(&mut number);
        number.finish()
    }

    /// Have one more; whether none was the same to such a disk.
    pub fn add(&mut self, path: &str) -> bool {
        self.0.insert(Self::number(path))
    }

    /// Whether one of them is this one to such a disk.
    #[must_use]
    pub fn has(&self, path: &str) -> bool {
        self.0.contains(&Self::number(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths that are one to a disk that merges them, by their capital letters or by a dot at the end of a name, and not by
    /// anything else.
    #[test]
    fn paths_that_are_one() {
        let mut names = Names::default();
        assert!(names.add("/srv/Docs/Note.txt") && !names.add("/srv/docs/note.TXT") && names.add("/srv/docs/other"));
        for (path, is_there) in [
            ("/SRV/docs/note.txt", true),
            ("/srv/docs./note.txt ", true),
            ("/srv/docs/È", false),
            ("/srv/docs/note", false),
            ("/srv/docsnote.txt", false),
            ("/srv/docs", false),
        ] {
            assert_eq!(names.has(path), is_there, "{path}");
        }
        assert!(names.add("/srv/docs/È") && names.has("/srv/docs/è"));
    }

    /// This disk tells the two apart, whatever there is in the folder.
    #[test]
    fn a_disk_that_tells_them_apart() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        assert!(!merges(dir.path()) && !merges(&at("not there")));
        std::fs::create_dir_all(at("2026/12")).unwrap();
        assert!(!merges(dir.path()));
        for file in ["2026/12/7", "2026/12/Note.txt"] {
            std::fs::write(at(file), "x").unwrap();
            assert!(!merges(dir.path()));
        }
        // Both are there: that is no sign of it.
        std::fs::write(at("2026/12/nOTE.TXT"), "x").unwrap();
        assert!(!merges(dir.path()) && !merges(&at("2026/12")));
    }
}
