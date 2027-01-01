//! Files that a disk takes for one.
//!
//! A disk with FAT or exFAT, and most shares of Windows, do not tell capital letters from small ones. Of two files whose
//! names differ by that alone a restore writes the one, then the other over it, and restic says that it restored both.
//!
//! So after a restore onto such a disk the files of the snapshot are gone through once more, and those that are not there
//! are told. On any other disk it costs the look at some names.

use std::collections::HashMap;
use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

use super::{
    EXIT_OK, Engine, FILE_ERRORS_LOGGED, MISSING_NAMED, OpError, OpResult, Operation, Repo, SOURCE_QUICKREST, Target, Value,
};
use crate::config::latest_filter;
use crate::restic::ResticError;
use crate::restoring::{Request, Run};
use crate::samename::{Names, folded, merges, names_in};

/// The files that may be one with another, at most: those after them are not looked at.
const ALIKE_KEPT: usize = 10_000;

// ---------------------------
//   Alike
// ---------------------------
/// The files that a restore wrote onto a disk that merges names.
#[derive(Debug, Default)]
struct Alike {
    /// Those seen.
    seen: Names,
    /// Those of which another one was seen before, where they should be on the disk.
    again: Vec<PathBuf>,
}

// ---------------------------
//   Alike impl
// ---------------------------
impl Alike {
    /// See one that should be at path.
    fn see(&mut self, path: &str) {
        if !self.seen.add(path) && self.again.len() < ALIKE_KEPT {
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
pub(super) fn place_of(runs: &[Run], path: &str) -> Option<String> {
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
    /// What a snapshot has in the folder that a run rolls back, by the paths that it has on the disk, when that disk takes
    /// names that differ by their capital letters for one; None on any other disk, and for a run that deletes nothing.
    ///
    /// restic writes `Note.txt` into the `note.txt` that is there, for it is the same one, and then deletes `note.txt`, which
    /// the snapshot has not: with a folder all that is in it.
    pub async fn names_to_keep(
        &self,
        target: &Target,
        (snapshot, plan): (&str, &str),
        run: &Run,
        cancel: &CancellationToken,
    ) -> Result<Option<Names>, ResticError> {
        let folder = PathBuf::from(&run.target);
        if !run.delete || !tokio::task::spawn_blocking(move || merges(&folder)).await.unwrap_or(false) {
            return Ok(None);
        }
        let mut names = Names::default();
        let mut see = |_: &Value, place: &str| {
            names.add(place);
        };
        self.go_through(
            target,
            (snapshot, plan),
            std::slice::from_ref(&run.subfolder),
            std::slice::from_ref(run),
            &mut see,
            cancel,
        )
        .await?;
        Ok(Some(names))
    }

    /// Go through what a snapshot has under some paths, with the place on the disk where the runs of a restore write it.
    pub(super) async fn go_through(
        &self,
        target: &Target,
        (snapshot, plan): (&str, &str),
        paths: &[String],
        runs: &[Run],
        see: &mut (dyn FnMut(&Value, &str) + Send),
        cancel: &CancellationToken,
    ) -> Result<(), ResticError> {
        let mut args: Vec<String> = ["ls", "--json", "--recursive"].map(String::from).to_vec();
        args.extend(latest_filter(snapshot, plan));
        args.extend(["--".to_string(), snapshot.to_string()]);
        args.extend(paths.iter().cloned());
        let mut on_json = |node: &Value| {
            let place = node["path"].as_str().and_then(|path| place_of(runs, path));
            if let Some(place) = place.filter(|_| node["type"].is_string()) {
                see(node, &place);
            }
        };
        let listed = self
            .restic
            .run(target, &args, Some(&mut on_json), None, None, false, cancel)
            .await?;
        if listed.exit_code == EXIT_OK {
            return Ok(());
        }
        Err(ResticError {
            text: listed.error_text(),
            exit_code: Some(listed.exit_code),
            code: listed.code("restic_failed"),
        })
    }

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
        let mut alike = Alike::default();
        let mut see = |node: &Value, place: &str| {
            if node["type"] != "dir" {
                alike.see(place);
            }
        };
        let of = (request.snapshot.as_str(), repo.plan.as_str());
        let gone = self.go_through(target, of, &request.paths, runs, &mut see, &op.cancel).await;
        match gone.map_err(OpError::from) {
            Ok(()) => {}
            Err(OpError::Cancelled) => return Err(OpError::Cancelled),
            Err(_) => {
                let text = "This disk does not tell capital letters from small ones, and which files it took for others cannot be looked for";
                self.log(op, text, SOURCE_QUICKREST);
                return Ok(None);
            }
        }
        let lost = tokio::task::spawn_blocking(move || alike.lost()).await.unwrap_or_default();
        let many = lost.len();
        let named = usize::try_from(FILE_ERRORS_LOGGED).unwrap_or(usize::MAX);
        for path in lost.iter().take(named) {
            let text = format!("The disk took another file for this one: {}", path.display());
            self.log(op, &text, SOURCE_QUICKREST);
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

    /// Two files whose names differ by a capital letter, or by a dot at the end, are two here: none of them is lost. Where
    /// there is one in their place the other is told, in a folder that is one with another too.
    #[test]
    fn what_a_disk_took_for_one() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        let whole = |path: &str| at(path).to_string_lossy().into_owned();
        for folder in ["2026/12", "2026/12/Sub", "one"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        for file in [
            "2026/12/Note.txt",
            "2026/12/note.txt",
            "2026/12/7",
            "one/Note.txt",
            "one/same",
        ] {
            std::fs::write(at(file), "x").unwrap();
        }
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
            run("/srv/deep", "/mnt/deep"),
            run("/home/me", "/mnt/me/"),
        ];
        for (path, place) in [
            ("/srv/a", Some("/srv/a")),
            ("/srv/deep/b", Some("/mnt/deep/b")),
            ("/home/me/c", Some("/mnt/me/c")),
            ("/home/meg/c", None),
            ("/srv", None),
        ] {
            assert_eq!(place_of(&in_place, path).as_deref(), place, "{path}");
        }
        assert_eq!(place_of(&[run("/", "/")], "/etc/hosts").as_deref(), Some("/etc/hosts"));
    }
}
