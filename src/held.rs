//! The repositories of this machine that are among the files plans back up, or that a restore would go over.
//!
//! With /srv in a plan and its repository in /srv/quickrest/repositories, each backup would hold what the
//! one before it wrote: every night all the data once more. So a plan leaves out its own repositories, and
//! those of any plan that in turn backs up one of its own: the two would grow each other. The repository
//! of another plan is a file like any other, backed up as the plan says (somebody may take it off this
//! machine so), and told, since it is seldom meant.
//!
//! A restore never goes over a repository, whose it may be: put back as it was some nights ago it has none
//! of the snapshots made since, not even that being restored.
//!
//! A path is compared as it really is, links followed; but for one on a share or on a disk that waits to
//! be mounted, which is taken as it is written, since looking into it may wait for ever (Watch::real). And
//! at every place where it is seen (Watch::seen): a container that was given the home of a person, with
//! the folder that it keeps its repositories in there, has these at two paths.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{Config, Plan, Repo};
use crate::restoring::Pattern;

// ---------------------------
//   Held
// ---------------------------
/// A repository of this machine inside the folders of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Held {
    /// Where a backup of the plan meets it.
    pub path: String,
    /// The plan that writes to it.
    pub plan: String,
    /// Whether the plan leaves it out.
    pub left_out: bool,
}

/// How a path really is (Watch::real).
pub type Real<'a> = &'a dyn Fn(&str) -> PathBuf;
/// Every place where a path, as it really is, is seen (Watch::seen).
pub type Seen<'a> = &'a dyn Fn(PathBuf) -> Vec<PathBuf>;

// ---------------------------
//   Files
// ---------------------------
/// What a plan backs up of this machine, as far as it matters here.
#[derive(Debug, Clone, Default)]
pub struct Files {
    /// The ID of the plan, "" for one that is not saved yet.
    pub id: String,
    /// Its folders: none for a dump, or for the folder of a storage.
    pub folders: Vec<String>,
    /// What it leaves out.
    pub excludes: Vec<String>,
    /// The same, in any case.
    pub iexcludes: Vec<String>,
}

// ---------------------------
//   Files From Plan
// ---------------------------
impl From<&Plan> for Files {
    /// The files of a plan.
    fn from(plan: &Plan) -> Self {
        let files = plan.source.is_empty() && !plan.database.is_set();
        Self {
            id: plan.id.clone(),
            folders: if files { plan.paths.clone() } else { Vec::new() },
            excludes: plan.excludes.clone(),
            iexcludes: plan.iexcludes.clone(),
        }
    }
}

// ---------------------------
//   local
// ---------------------------
/// The folder of a repository, when it is on this machine as far as its storage says.
fn local<'a>(config: &Config, repo: &'a Repo) -> Option<&'a str> {
    let storage = config.storage(&repo.storage)?;
    (storage.kind == "local").then_some(repo.url.as_str())
}

// ---------------------------
//   Places
// ---------------------------
/// Where the repositories of this machine and the folders of the plans really are, each looked at once: a
/// configuration has the same few over and over.
pub struct Places<'a> {
    /// How a path really is.
    real: Real<'a>,
    /// The paths looked at.
    known: RefCell<BTreeMap<String, PathBuf>>,
    /// The repositories: the plan each is of, and its folder, once for each place where it is seen.
    repos: Vec<(&'a str, PathBuf)>,
    /// The plans that back up some of them, with whose they are.
    holds: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

// ---------------------------
//   Places impl
// ---------------------------
impl<'a> Places<'a> {
    /// Those of a configuration.
    pub fn look(config: &'a Config, real: Real<'a>, seen: Seen<'_>) -> Self {
        let mut places = Self {
            real,
            known: RefCell::default(),
            repos: Vec::new(),
            holds: BTreeMap::new(),
        };
        let repos = config
            .repos
            .iter()
            .filter_map(|repo| Some((repo.plan.as_str(), local(config, repo)?)));
        let everywhere = |(plan, folder)| seen(places.real(folder)).into_iter().map(move |place| (plan, place));
        places.repos = repos.flat_map(everywhere).collect();
        for plan in &config.plans {
            for folder in Files::from(plan).folders {
                let folder = places.real(&folder);
                let inside = places.repos.iter().filter(|(_, repo)| repo.starts_with(&folder));
                let whose: Vec<&str> = inside.map(|(of, _)| *of).collect();
                if !whose.is_empty() {
                    places.holds.entry(&plan.id).or_default().extend(whose);
                }
            }
        }
        places
    }

    /// A path as it really is, looked at once.
    fn real(&self, path: &str) -> PathBuf {
        let mut known = self.known.borrow_mut();
        known.entry(path.to_string()).or_insert_with(|| (self.real)(path)).clone()
    }

    /// The repositories among the files of a plan, by where a backup meets them: but for those that its own
    /// exclusions leave out already. A folder that is a link is backed up as a link, with nothing in it.
    pub fn among(&self, files: &Files) -> Vec<Held> {
        // The plans whose backups hold a repository of this one, or of one of them: its own first.
        let mut around = BTreeSet::from([files.id.as_str()]);
        loop {
            let before = around.len();
            let more = self.holds.iter().filter(|(_, whose)| !whose.is_disjoint(&around));
            let more: Vec<&str> = more.map(|(plan, _)| *plan).collect();
            around.extend(more);
            if around.len() == before {
                break;
            }
        }
        let left_out = left_out(files);
        let mut found: BTreeMap<String, Held> = BTreeMap::new();
        for folder in &files.folders {
            let top = self.real(folder);
            for (of, repo) in &self.repos {
                let Ok(inside) = repo.strip_prefix(&top) else { continue };
                let path = Path::new(folder)
                    .join(inside)
                    .to_string_lossy()
                    .trim_end_matches('/')
                    .to_string();
                if left_out(&path) {
                    continue;
                }
                let held = Held {
                    path: path.clone(),
                    plan: (*of).to_string(),
                    left_out: around.contains(of),
                };
                found.insert(path, held);
            }
        }
        found.into_values().collect()
    }
}

// ---------------------------
//   left_out
// ---------------------------
/// Whether the exclusions of a plan leave out a path, as far as they can be read. One that some "!" takes back may be
/// in the backup all the same, as only restic can tell: it is not said to be left out.
pub fn left_out(files: &Files) -> impl Fn(&str) -> bool + use<> {
    let patterns = |list: &[String], any_case: bool, back: bool| {
        let of = list.iter().filter_map(|text| match text.strip_prefix('!') {
            Some(taken) => back.then(|| Pattern::parse(taken, any_case)).flatten(),
            None => (!back).then(|| Pattern::parse(text, any_case)).flatten(),
        });
        of.collect::<Vec<_>>()
    };
    let both = |back| [patterns(&files.excludes, false, back), patterns(&files.iexcludes, true, back)].concat();
    let (excluded, back) = (both(false), both(true));
    let any = |patterns: &[Pattern], path: &str| patterns.iter().any(|pattern| pattern.matches(path));
    move |path| any(&excluded, path) && !any(&back, path)
}

// ---------------------------
//   met
// ---------------------------
/// Where a backup of these files meets a folder of this machine, which it really is: none when it is not
/// among them.
pub fn met(files: &Files, folder: &Path, real: Real<'_>) -> Vec<String> {
    let met = |top: &String| {
        let inside = folder.strip_prefix(real(top)).ok()?;
        let path = Path::new(top).join(inside).to_string_lossy().into_owned();
        Some(path.trim_end_matches('/').to_string())
    };
    files.folders.iter().filter_map(met).collect()
}

// ---------------------------
//   repositories
// ---------------------------
/// The folders of all the repositories of this machine, as they really are, at every place where they are seen.
pub fn repositories(config: &Config, real: Real<'_>, seen: Seen<'_>) -> Vec<String> {
    let local = config.repos.iter().filter_map(|repo| local(config, repo));
    let places = local.flat_map(|repo| seen(real(repo)));
    places.map(|place| place.to_string_lossy().into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use serde_json::json;

    /// A path as it is written.
    fn written(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    /// A path that is seen at one place alone.
    fn once(path: PathBuf) -> Vec<PathBuf> {
        vec![path]
    }

    /// The repositories in a plan as (path, left out), without what is before "/repos".
    fn told(config: &Config, id: &str, real: Real<'_>) -> Vec<(String, bool)> {
        let found = Places::look(config, real, &once).among(&config.plan(id).unwrap().into());
        let short = |path: &str| path[path.find("/repos").unwrap()..].to_string();
        found.iter().map(|held| (short(&held.path), held.left_out)).collect()
    }

    /// Have a plan back up these folders, wherever they are.
    fn have(store: &crate::store::Store, id: &str, folders: &[String]) {
        store.edit_config(|config| {
            let plan = config.plans.iter_mut().find(|plan| plan.id == id).unwrap();
            plan.paths = folders.to_vec();
        });
    }

    /// Its own repository is left out, also under the name of a link; that of another plan is told; and
    /// two that hold each other's leave them out.
    #[tokio::test]
    async fn a_plan_does_not_back_up_its_own_repository() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let disk = local_storage(&store, dir.path(), "srv/disk").await;
        let away = local_storage(&store, dir.path(), "away").await;
        let plan = async |storage: &str, name: &str| plan_on(&store, dir.path(), storage, name, json!({})).await.id;
        let (whole, home, far) = (
            plan(&disk, "whole").await,
            plan(&disk, "home").await,
            plan(&away, "far").await,
        );
        have(&store, &whole, &[at("repos/srv"), at("data")]);
        have(&store, &far, &[at("repos/srv")]);
        let real = |path: &str| crate::paths::realpath(Path::new(path));
        let (own, other) = ("/repos/srv/disk/whole", "/repos/srv/disk/home");
        let config = store.config();
        assert_eq!(told(&config, &whole, &real), [(other.into(), false), (own.into(), true)]);
        assert_eq!(told(&config, &home, &real), []);
        // One that goes elsewhere takes both, as somebody may want.
        assert_eq!(told(&config, &far, &real), [(other.into(), false), (own.into(), false)]);
        // The folder under another name, that leads there.
        std::os::unix::fs::symlink(at("repos/srv"), at("repos.link")).unwrap();
        have(&store, &whole, &[at("repos.link/disk")]);
        let config = store.config();
        let linked = [
            ("/repos.link/disk/home".into(), false),
            ("/repos.link/disk/whole".into(), true),
        ];
        assert_eq!(told(&config, &whole, &real), linked);
        assert_eq!(told(&config, &whole, &written), [], "as it is written it is elsewhere");
        // Now each holds the repository of the other: both leave out both. The one that goes elsewhere does not.
        have(&store, &whole, &[at("repos/srv")]);
        have(&store, &home, &[at("repos/srv/disk"), at("data")]);
        let config = store.config();
        for (id, left_out) in [(&whole, true), (&home, true), (&far, false)] {
            assert_eq!(told(&config, id, &real), [(other.into(), left_out), (own.into(), left_out)]);
        }
        // What the plan leaves out by itself is not told; one that is not saved yet has none of its own.
        store.edit_config(|config| {
            let far = config.plans.iter_mut().find(|plan| plan.id == far).unwrap();
            (far.excludes, far.iexcludes) = (vec!["**/whole".into(), "!x".into()], vec!["HOME".into()]);
        });
        assert_eq!(told(&store.config(), &far, &real), []);
        // One that "!" takes back is in the backup, as far as anybody here can tell.
        store.edit_config(|config| {
            let far = config.plans.iter_mut().find(|plan| plan.id == far).unwrap();
            (far.excludes, far.iexcludes) = (vec!["disk/*".into(), "!disk/home".into()], Vec::new());
        });
        assert_eq!(told(&store.config(), &far, &real), [(other.into(), false)]);
        let new = Files {
            folders: vec![at("repos")],
            ..Files::default()
        };
        let config = store.config();
        let found = Places::look(&config, &real, &once).among(&new);
        assert!(found.len() == 3 && found.iter().all(|held| !held.left_out), "{found:?}");
        // The folder of a storage, or a dump, is no folder of this machine.
        store.edit_config(|config| config.plans.iter_mut().find(|p| p.id == whole).unwrap().source = away.clone());
        assert_eq!(told(&store.config(), &whole, &real), []);
        let all = repositories(&store.config(), &real, &once);
        assert!(all.len() == 3 && all[0].ends_with(own), "{all:?}");
        // Seen at another place too, it is left out there, and no restore goes over it.
        have(&store, &home, &[at("home/me")]);
        let again = |path: PathBuf| {
            let inside = path
                .strip_prefix(dir.path().join("repos/srv"))
                .map(|inner| dir.path().join("home/me/x/repos").join(inner));
            std::iter::once(path.clone()).chain(inside).collect::<Vec<_>>()
        };
        let config = store.config();
        let found = Places::look(&config, &real, &again).among(&config.plan(&home).unwrap().into());
        let left_out: Vec<&str> = found
            .iter()
            .filter(|held| held.left_out)
            .map(|held| held.path.as_str())
            .collect();
        assert_eq!(
            (found.len(), left_out),
            (2, vec![at("home/me/x/repos/disk/home").as_str()]),
            "{found:?}"
        );
        assert!(repositories(&config, &real, &again).contains(&at("home/me/x/repos/disk/home")));
    }

    /// Three plans in a ring, each holding the repository of the next: none of them grows by the others.
    #[tokio::test]
    async fn a_ring_of_plans_does_not_grow() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let mut ids = Vec::new();
        for (name, holds) in [("a", "b"), ("b", "c"), ("c", "a"), ("d", "a")] {
            let id = plan_on(&store, dir.path(), &disk, &format!("{name}/repo"), json!({}))
                .await
                .id;
            let folder = dir.path().join("repos/disk").join(holds);
            std::fs::create_dir_all(&folder).unwrap();
            have(&store, &id, &[folder.to_string_lossy().into_owned()]);
            ids.push(id);
        }
        let config = store.config();
        let real = |path: &str| crate::paths::realpath(Path::new(path));
        for (id, holds, left_out) in [(0, "b", true), (1, "c", true), (2, "a", true), (3, "a", false)] {
            assert_eq!(
                told(&config, &ids[id], &real),
                [(format!("/repos/disk/{holds}/repo"), left_out)],
                "{id}"
            );
        }
    }
}
