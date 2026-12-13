//! A restore: where it writes, and what it does with the files already there.
//!
//! Three destinations, and the environment says which the core may use (never the page):
//!
//! - a new folder of RESTORE_ROOTS, made for the restore: nothing is ever written over;
//! - a folder chosen inside RESTORE_INPLACE_ROOTS, which may hold files;
//! - in place: each path goes back where it was, when that is inside RESTORE_INPLACE_ROOTS
//!   and inside what its plan backs up now (a snapshot of an imported repository, or of
//!   another machine, cannot put files anywhere else).
//!
//! Where files may be there already, the request says what happens to them: keep them
//! (only what is missing comes back), replace the older ones, replace every one that
//! differs, or roll the folder back (replace, and delete what the snapshot does not hold).
//!
//! How restic is run follows from what it does with a target:
//!
//! - it writes the owner, mode and times of every folder between the target and a file it
//!   restores, as the snapshot has them. With "/" as the target a restore of one file would
//!   rewrite those of /srv and /home on the way, from a snapshot that may come from
//!   anywhere. So "/" is never the target: restic starts from a folder inside the roots
//!   (`snapshot:folder`), and never touches that folder's own owner or mode;
//! - `--delete` removes what is in the target and not in the snapshot. It only ever runs on
//!   the one folder rolled back, as the target. What the plan's backups leave out is not
//!   in the snapshot either, and must not be taken for something to delete: the plan's
//!   patterns are given to restic (it then leaves those files alone), and so are the
//!   folders marked as caches and the files over the plan's size limit that are on the
//!   disk now, and the filesystems mounted inside when the plan stays on one. A pattern
//!   that cannot be told from the folder rolled back stops the rollback;
//! - `--include` and `--exclude` cannot be used together, and both are patterns: a path
//!   given as one has its pattern characters escaped.
//!
//! Everything here is asked twice: when the restore is queued, to refuse it at once, and
//! when it runs. runs() looks at the disk: call it with `spawn_blocking`.

use std::path::Path;

use serde_json::{Value, json};

use crate::config::{Plan, Roots, clean_path, latest_filter, within};
use crate::paths::{self, PathError};
use crate::restic::snapshot_id;

/// A restore of more paths than this at once is refused.
pub const MAX_PATHS: usize = 100;
/// Characters restic reads as a pattern in --include and --exclude.
pub const PATTERN_CHARS: &[char] = &['*', '?', '[', ']', '\\'];

// ---------------------------
//   Destination
// ---------------------------
/// Where a restore writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// A new folder: one of RESTORE_ROOTS, and the folder's name.
    New {
        /// The root.
        root: String,
        /// The name of the folder made in it.
        name: String,
    },
    /// A folder inside RESTORE_INPLACE_ROOTS, made when it is not there.
    Folder(String),
    /// Where the files were.
    InPlace,
}

// ---------------------------
//   Existing
// ---------------------------
/// What a restore does with the files already in its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Left as they are: only what is missing comes back.
    Keep,
    /// Replaced when the snapshot's are newer.
    Newer,
    /// Replaced when they differ from the snapshot's.
    Replace,
    /// Replaced, and what the snapshot does not hold is deleted (in place only).
    Rollback,
}

// ---------------------------
//   Existing impl
// ---------------------------
impl Existing {
    /// The value of a request's "existing".
    fn parse(text: &str) -> Option<Self> {
        match text {
            "keep" => Some(Self::Keep),
            "newer" => Some(Self::Newer),
            "replace" => Some(Self::Replace),
            "rollback" => Some(Self::Rollback),
            _ => None,
        }
    }

    /// As a request writes it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Newer => "newer",
            Self::Replace => "replace",
            Self::Rollback => "rollback",
        }
    }

    /// restic's --overwrite.
    fn overwrite(self) -> &'static str {
        match self {
            Self::Keep => "never",
            Self::Newer => "if-newer",
            // "always" compares what the files hold, not only their size and time.
            Self::Replace | Self::Rollback => "always",
        }
    }
}

// ---------------------------
//   Request
// ---------------------------
/// A restore as asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The snapshot (an ID, or "latest").
    pub snapshot: String,
    /// What to restore: clean paths inside the snapshot.
    pub paths: Vec<String>,
    /// Where to.
    pub destination: Destination,
    /// What happens to the files already there (Keep for a new folder: there are none).
    pub existing: Existing,
    /// Whether what is restored keeps the folders above it ("target/srv/docs/a" for
    /// "/srv/docs/a"); else it goes straight into the destination ("target/a") when every
    /// path has the same folder above. Not asked in place.
    pub full_paths: bool,
    /// In place: back up the plan first, so the restore can be undone.
    pub backup_first: bool,
    /// In place: the file a restore replaces is kept beside it under another name.
    pub keep_current: bool,
}

// ---------------------------
//   Request impl
// ---------------------------
impl Request {
    /// A request's document, checked; else the page's error code.
    ///
    /// {snapshot, paths, into: "new" (root, name) | "folder" (folder) | "in_place", existing,
    /// full_paths, backup_first, keep_current}. Without "into" it is a new folder, with the
    /// folders above kept: what the API did before it had a choice.
    pub fn parse(data: &Value) -> Result<Self, &'static str> {
        if !data.is_object() {
            return Err("invalid_document");
        }
        let text = |key: &str| data.get(key).and_then(Value::as_str);
        let flag = |key: &str, default: bool| match data.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err("invalid_document"),
        };
        let snapshot = snapshot_id(text("snapshot")).ok_or("snapshot_invalid")?;
        let raw = data.get("paths").and_then(Value::as_array).cloned().unwrap_or_default();
        if raw.is_empty() || raw.len() > MAX_PATHS {
            return Err("restore_paths_invalid");
        }
        let mut paths: Vec<String> = Vec::new();
        for item in &raw {
            let path = item.as_str().and_then(clean_path).ok_or("path_invalid")?;
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        let destination = match text("into").unwrap_or("new") {
            "new" => {
                let (Some(root), Some(name)) = (text("root"), text("name")) else {
                    return Err("invalid_document");
                };
                let name = name.trim();
                if !paths::restore_name(name) {
                    return Err("restore_name_invalid");
                }
                Destination::New {
                    root: root.to_string(),
                    name: name.to_string(),
                }
            }
            "folder" => {
                let folder = text("folder").map(str::trim).unwrap_or_default();
                Destination::Folder(clean_path(folder).ok_or("restore_folder_invalid")?)
            }
            "in_place" => Destination::InPlace,
            _ => return Err("restore_into_invalid"),
        };
        let new = matches!(destination, Destination::New { .. });
        let in_place = destination == Destination::InPlace;
        let existing = match text("existing") {
            None => Existing::Keep,
            Some(value) => Existing::parse(value).ok_or("restore_existing_invalid")?,
        };
        let (backup_first, keep_current) = (flag("backup_first", false)?, flag("keep_current", false)?);
        // What means nothing for a destination is refused, not dropped: the answer would
        // otherwise say a rollback was queued when a plain restore was.
        // "latest" after a backup made first would be that backup: the files as they are now.
        if (new && existing != Existing::Keep)
            || (!in_place && (existing == Existing::Rollback || backup_first || keep_current))
            || (keep_current && matches!(existing, Existing::Keep | Existing::Rollback))
            || (backup_first && snapshot == "latest")
        {
            return Err("restore_option_invalid");
        }
        Ok(Self {
            snapshot,
            paths,
            destination,
            existing,
            full_paths: flag("full_paths", true)?,
            backup_first,
            keep_current,
        })
    }

    /// The document parse() reads back: what the operation keeps until it runs.
    #[must_use]
    pub fn document(&self) -> Value {
        let mut data = json!({
            "snapshot": self.snapshot,
            "paths": self.paths,
            "existing": self.existing.name(),
            "full_paths": self.full_paths,
            "backup_first": self.backup_first,
            "keep_current": self.keep_current,
        });
        match &self.destination {
            Destination::New { root, name } => {
                data["into"] = json!("new");
                data["root"] = json!(root);
                data["name"] = json!(name);
            }
            Destination::Folder(folder) => {
                data["into"] = json!("folder");
                data["folder"] = json!(folder);
            }
            Destination::InPlace => data["into"] = json!("in_place"),
        }
        data
    }

    /// Whether it may write over files that are there: asked with the password again.
    #[must_use]
    pub fn writes_over(&self) -> bool {
        !matches!(self.destination, Destination::New { .. })
    }

    /// Whether it puts the files back where they were.
    #[must_use]
    pub fn in_place(&self) -> bool {
        self.destination == Destination::InPlace
    }

    /// The destination in words, for the log and the summary.
    #[must_use]
    pub fn shown(&self) -> String {
        match &self.destination {
            Destination::New { root, name } => Path::new(root).join(name).to_string_lossy().into_owned(),
            Destination::Folder(folder) => folder.clone(),
            Destination::InPlace => self.paths.join(", "),
        }
    }
}

// ---------------------------
//   Run
// ---------------------------
/// One run of restic restore.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Run {
    /// The folder restic writes into.
    pub target: String,
    /// The folder of the snapshot restic starts from ("" for its top).
    pub subfolder: String,
    /// --include, from the subfolder ("/name"); none restores all of it.
    pub includes: Vec<String>,
    /// --exclude, from the subfolder (a rollback's: what the plan leaves out).
    pub excludes: Vec<String>,
    /// --iexclude.
    pub iexcludes: Vec<String>,
    /// --overwrite; None for a new folder, which holds nothing.
    pub overwrite: Option<&'static str>,
    /// --delete: only ever with the folder rolled back as the target.
    pub delete: bool,
}

// ---------------------------
//   Run impl
// ---------------------------
impl Run {
    /// restic's arguments for this run of snapshot (of plan_id, for "latest"); dry_run
    /// writes nothing and lists what would change.
    #[must_use]
    pub fn args(&self, snapshot: &str, plan_id: &str, dry_run: bool) -> Vec<String> {
        let mut args = vec!["restore".to_string(), "--json".into()];
        if dry_run {
            args.extend(["--dry-run".to_string(), "-vv".into()]);
        }
        args.push(format!("--target={}", self.target));
        if let Some(overwrite) = self.overwrite {
            args.push(format!("--overwrite={overwrite}"));
        }
        if self.delete {
            args.push("--delete".into());
        }
        args.extend(self.includes.iter().map(|p| format!("--include={p}")));
        args.extend(self.excludes.iter().map(|p| format!("--exclude={p}")));
        args.extend(self.iexcludes.iter().map(|p| format!("--iexclude={p}")));
        args.extend(latest_filter(snapshot, plan_id));
        args.push("--".into());
        args.push(if self.subfolder.is_empty() {
            snapshot.to_string()
        } else {
            format!("{snapshot}:{}", self.subfolder)
        });
        args
    }
}

// ---------------------------
//   parent
// ---------------------------
/// The folder above a clean path ("/" for "/a"); None for "/".
fn parent(path: &str) -> Option<&str> {
    let cut = path.rfind('/')?;
    (path != "/").then(|| if cut == 0 { "/" } else { &path[..cut] })
}

// ---------------------------
//   below
// ---------------------------
/// path from folder, as an include of a run that starts there ("/b/c" for "/a/b/c" from
/// "/a"); None when path is not inside folder.
fn below(path: &str, folder: &str) -> Option<String> {
    if folder == "/" {
        return (path != "/").then(|| path.to_string());
    }
    let rest = path.strip_prefix(folder)?;
    rest.starts_with('/').then(|| rest.to_string())
}

// ---------------------------
//   literal
// ---------------------------
/// A path as a pattern that matches it alone: each pattern character escaped.
fn literal(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for c in path.chars() {
        if PATTERN_CHARS.contains(&c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

// ---------------------------
//   size_limit
// ---------------------------
/// The bytes of a plan's exclude_larger_than ("500M": restic counts in powers of 1024).
fn size_limit(text: &str) -> Option<u64> {
    let (digits, unit) = match text.chars().last()? {
        'K' => (&text[..text.len() - 1], 1u64 << 10),
        'M' => (&text[..text.len() - 1], 1 << 20),
        'G' => (&text[..text.len() - 1], 1 << 30),
        'T' => (&text[..text.len() - 1], 1 << 40),
        _ => (text, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

// ---------------------------
//   laid_out
// ---------------------------
/// The subfolder and includes of a restore into a folder of its own choice: from the
/// folder all the paths are in when they share one and full_paths is off, else from the
/// snapshot's top with each whole path.
fn laid_out(request: &Request) -> (String, Vec<String>) {
    let whole = request.paths.iter().any(|p| p == "/");
    let shared = parent(&request.paths[0]).filter(|above| request.paths.iter().all(|p| parent(p) == Some(above)));
    let (subfolder, includes): (String, Vec<String>) = match shared {
        Some(above) if !request.full_paths && !whole && above != "/" => (
            above.to_string(),
            request.paths.iter().filter_map(|p| below(p, above)).collect(),
        ),
        _ if whole => (String::new(), Vec::new()),
        _ => (String::new(), request.paths.clone()),
    };
    (subfolder, includes.iter().map(|p| literal(p)).collect())
}

// ---------------------------
//   left_out
// ---------------------------
/// A pattern the plan's backups leave out, as a rollback of folder must be told it: Ok(None)
/// when it cannot match inside folder, an error when that cannot be known.
///
/// restic matches a restore's patterns from the folder it starts from: "/srv/docs/cache"
/// is "/cache" for a rollback of /srv/docs. A pattern that does not start with "/" matches
/// at any depth, there as in a backup.
fn left_out(pattern: &str, folder: &str, any_case: bool) -> Result<Option<String>, PathError> {
    let refused = || PathError::new("restore_rollback_filters", pattern);
    if pattern.is_empty() {
        return Ok(None);
    }
    // "!" takes back what an earlier pattern left out: only restic can tell what remains.
    if pattern.starts_with('!') {
        return Err(refused());
    }
    if !pattern.starts_with('/') {
        return Ok(Some(pattern.to_string()));
    }
    let same = |a: &str, b: &str| {
        if any_case {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    };
    let head = pattern.get(..folder.len()).filter(|head| same(head, folder));
    match head.map(|_| &pattern[folder.len()..]) {
        Some(rest) if rest.starts_with('/') => Ok(Some(rest.to_string())),
        // The folder itself, left out: its backups hold nothing of it to roll back to.
        Some("") => Err(refused()),
        _ if pattern.contains(PATTERN_CHARS) => Err(refused()),
        _ => Ok(None),
    }
}

// ---------------------------
//   rollback_of
// ---------------------------
/// The run that rolls folder back to the snapshot: restic starts from it and deletes in it,
/// leaving alone what the plan's backups leave out. mountinfo is /proc/self/mountinfo.
fn rollback_of(folder: &str, plan: &Plan, mountinfo: &str) -> Result<Run, PathError> {
    let mut run = Run {
        target: folder.to_string(),
        subfolder: folder.to_string(),
        overwrite: Some(Existing::Rollback.overwrite()),
        delete: true,
        ..Run::default()
    };
    for pattern in &plan.excludes {
        run.excludes.extend(left_out(pattern, folder, false)?);
    }
    for pattern in &plan.iexcludes {
        run.iexcludes.extend(left_out(pattern, folder, true)?);
    }
    // The filesystems mounted inside, which a plan that stays on one never read.
    let mounted = if plan.one_file_system {
        paths::mounts_inside(folder, mountinfo)
    } else {
        Vec::new()
    };
    let inner = mounted.iter().filter_map(|point| below(point, folder));
    run.excludes.extend(inner.map(|p| literal(&p)));
    // What the plan leaves out by a cache's mark or by size has no pattern: restic is told
    // each such folder and file that is on the disk now.
    let refused = || PathError::new("restore_rollback_filters", folder);
    let larger = match plan.exclude_larger_than.as_str() {
        "" => None,
        text => Some(size_limit(text).ok_or_else(refused)?),
    };
    if plan.exclude_caches || larger.is_some() {
        let found = paths::left_out_on_disk(folder, plan.exclude_caches, larger, &mounted).ok_or_else(refused)?;
        run.excludes.extend(found.iter().map(|p| literal(p)));
    }
    Ok(run)
}

// ---------------------------
//   in_place
// ---------------------------
/// The runs that put each path back where it was.
fn in_place(request: &Request, plan: Option<&Plan>, roots: &Roots, mountinfo: &str) -> Result<Vec<Run>, PathError> {
    if roots.inplace.is_empty() {
        return Err(PathError::new("restore_inplace_unset", ""));
    }
    // A database's dump and the local copy of a storage have no place of their own to go back to.
    let plan = plan
        .filter(|p| !p.database.is_set() && p.source.is_empty())
        .ok_or_else(|| PathError::new("restore_in_place_unsupported", ""))?;
    let mut runs: Vec<Run> = Vec::new();
    for path in &request.paths {
        if !within(path, &plan.paths) {
            return Err(PathError::new("restore_outside_plan", path));
        }
        if !within(path, &roots.inplace) {
            return Err(PathError::new("restore_outside_inplace", path));
        }
        // A folder that is there, itself and not through a link that leaves the roots: the
        // only kind restic may start from.
        let there = paths::real_folder(path) && paths::real_within(path, &roots.inplace);
        if request.existing == Existing::Rollback && there {
            // The whole machine cannot be rolled back from inside itself.
            if path == "/" {
                return Err(PathError::new("restore_path_invalid", path));
            }
            runs.push(rollback_of(path, plan, mountinfo)?);
            continue;
        }
        let overwrite = Some(request.existing.overwrite());
        let Some(above) = paths::folder_above(path, &roots.inplace) else {
            // A root itself: restic starts from it, when it is there.
            if !there {
                return Err(PathError::new("restore_outside_inplace", path));
            }
            runs.push(Run {
                target: path.clone(),
                subfolder: path.clone(),
                overwrite,
                ..Run::default()
            });
            continue;
        };
        let include = literal(&below(path, &above).unwrap_or_default());
        // "/" as the folder above is a root set to "/": restic then starts from the top.
        let subfolder = if above == "/" { String::new() } else { above.clone() };
        match runs
            .iter_mut()
            .find(|r| !r.delete && r.target == above && !r.includes.is_empty())
        {
            Some(run) => run.includes.push(include),
            None => runs.push(Run {
                target: above,
                subfolder,
                includes: vec![include],
                overwrite,
                ..Run::default()
            }),
        }
    }
    Ok(runs)
}

// ---------------------------
//   runs
// ---------------------------
/// The runs of restic a request needs, each path checked against the roots as it is on the
/// disk now. make creates the destination folder (a restore); without it nothing is
/// written (a preview), and a new folder is only checked not to be there.
///
/// plan is the plan of the repository, None when it is gone. Blocking.
pub fn runs(request: &Request, plan: Option<&Plan>, roots: &Roots, make: bool) -> Result<Vec<Run>, PathError> {
    match &request.destination {
        Destination::New { root, name } => {
            let target = if make {
                paths::restore_target(root, name, &roots.restore)?
            } else {
                paths::restore_target_free(root, name, &roots.restore)?
            };
            let (subfolder, includes) = laid_out(request);
            Ok(vec![Run {
                target: target.to_string_lossy().into_owned(),
                subfolder,
                includes,
                ..Run::default()
            }])
        }
        Destination::Folder(folder) => {
            let target = paths::restore_folder(folder, &roots.inplace, make)?;
            let (subfolder, includes) = laid_out(request);
            writable(vec![Run {
                target: target.to_string_lossy().into_owned(),
                subfolder,
                includes,
                overwrite: Some(request.existing.overwrite()),
                ..Run::default()
            }])
        }
        Destination::InPlace => {
            let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            writable(in_place(request, plan, roots, &mountinfo)?)
        }
    }
}

// ---------------------------
//   writable
// ---------------------------
/// The runs, unless one writes where nothing can be written (a read-only mount, or what
/// the sandbox of the service closes): said before restic fails on each file.
fn writable(runs: Vec<Run>) -> Result<Vec<Run>, PathError> {
    for run in &runs {
        let there = Path::new(&run.target).ancestors().find(|p| p.exists());
        if there.is_some_and(paths::read_only) {
            return Err(PathError::new("restore_read_only", &run.target));
        }
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Database;

    /// A request from a document that must be a good one.
    fn request(data: &Value) -> Request {
        Request::parse(data).unwrap()
    }

    /// A plan of folders with these paths, its other settings the defaults.
    fn plan_of(paths: &[&str]) -> Plan {
        let storage = crate::config::storage_from_json(
            &json!({"name": "s", "kind": "local", "location": "/repos/s"}),
            "ssss0000",
            None,
        )
        .unwrap();
        let data = json!({"name": "p", "storage": "ssss0000", "path": "p", "paths": paths});
        crate::config::plan_from_json(&data, "pppp0000", None, &[storage], &[], None).unwrap()
    }

    /// Roots with these folders to restore over.
    fn roots(inplace: &[&Path], restore: &[&Path]) -> Roots {
        let owned = |list: &[&Path]| list.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        Roots {
            inplace: owned(inplace),
            restore: owned(restore),
            ..Roots::default()
        }
    }

    #[test]
    fn requests_are_checked() {
        let new = request(&json!({"snapshot": "latest", "paths": ["/a/", "/a"], "root": "/r", "name": " x "}));
        assert_eq!(new.paths, vec!["/a"]);
        assert_eq!(
            new.destination,
            Destination::New {
                root: "/r".into(),
                name: "x".into()
            }
        );
        assert!(new.full_paths && !new.writes_over() && !new.in_place());
        assert_eq!(Request::parse(&new.document()).unwrap(), new);
        let over = request(
            &json!({"snapshot": "abcd1234", "paths": ["/a/b"], "into": "in_place", "existing": "rollback", "backup_first": true}),
        );
        assert!(over.writes_over() && over.in_place() && over.backup_first);
        assert_eq!(Request::parse(&over.document()).unwrap(), over);
        let folder = request(
            &json!({"snapshot": "latest", "paths": ["/a"], "into": "folder", "folder": "/x/y/", "existing": "newer", "full_paths": false}),
        );
        assert_eq!(folder.destination, Destination::Folder("/x/y".into()));
        assert_eq!(Request::parse(&folder.document()).unwrap(), folder);
        let base = json!({"snapshot": "latest", "paths": ["/a"], "root": "/r", "name": "x"});
        let with = |key: &str, value: Value| {
            let mut data = base.clone();
            data[key] = value;
            Request::parse(&data).map(|_| ()).unwrap_err()
        };
        assert_eq!(Request::parse(&json!([])).unwrap_err(), "invalid_document");
        assert_eq!(with("snapshot", json!("-x")), "snapshot_invalid");
        assert_eq!(with("paths", json!([])), "restore_paths_invalid");
        assert_eq!(with("paths", json!(["a/../b"])), "path_invalid");
        assert_eq!(with("paths", json!([1])), "path_invalid");
        assert_eq!(with("name", json!("a/b")), "restore_name_invalid");
        assert_eq!(with("name", Value::Null), "invalid_document");
        assert_eq!(with("into", json!("elsewhere")), "restore_into_invalid");
        assert_eq!(with("existing", json!("maybe")), "restore_existing_invalid");
        assert_eq!(with("full_paths", json!("yes")), "invalid_document");
        // A new folder holds nothing to replace; a rollback, a backup first and a file kept
        // beside are for a restore in place.
        assert_eq!(with("existing", json!("replace")), "restore_option_invalid");
        assert_eq!(with("backup_first", json!(true)), "restore_option_invalid");
        for extra in [
            json!({"existing": "rollback"}),
            json!({"backup_first": true}),
            json!({"keep_current": true, "existing": "replace"}),
        ] {
            let mut data = json!({"snapshot": "latest", "paths": ["/a"], "into": "folder", "folder": "/x"});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            assert_eq!(Request::parse(&data).unwrap_err(), "restore_option_invalid", "{data}");
        }
        let newest = json!({"snapshot": "latest", "paths": ["/a"], "into": "in_place", "backup_first": true});
        assert_eq!(Request::parse(&newest).unwrap_err(), "restore_option_invalid");
        // Keeping the current file beside the new one means something only when it is replaced.
        for existing in ["keep", "rollback"] {
            let data =
                json!({"snapshot": "latest", "paths": ["/a"], "into": "in_place", "existing": existing, "keep_current": true});
            assert_eq!(Request::parse(&data).unwrap_err(), "restore_option_invalid");
        }
        assert_eq!(
            Request::parse(&json!({"snapshot": "latest", "paths": ["/a"], "into": "folder", "folder": "x"})).unwrap_err(),
            "restore_folder_invalid"
        );
    }

    #[test]
    fn restic_is_told_each_choice() {
        let run = Run {
            target: "/t".into(),
            subfolder: "/srv/docs".into(),
            includes: vec!["/a".into()],
            overwrite: Some("never"),
            ..Run::default()
        };
        assert_eq!(
            run.args("latest", "pppp0000", false),
            [
                "restore",
                "--json",
                "--target=/t",
                "--overwrite=never",
                "--include=/a",
                "--tag=qr-plan-pppp0000",
                "--",
                "latest:/srv/docs"
            ]
        );
        let rollback = Run {
            target: "/srv/docs".into(),
            subfolder: "/srv/docs".into(),
            excludes: vec!["*.tmp".into()],
            iexcludes: vec!["/Cache".into()],
            overwrite: Some("always"),
            delete: true,
            ..Run::default()
        };
        assert_eq!(
            rollback.args("abcd1234", "pppp0000", true),
            [
                "restore",
                "--json",
                "--dry-run",
                "-vv",
                "--target=/srv/docs",
                "--overwrite=always",
                "--delete",
                "--exclude=*.tmp",
                "--iexclude=/Cache",
                "--",
                "abcd1234:/srv/docs"
            ]
        );
        let whole = Run {
            target: "/t".into(),
            ..Run::default()
        };
        assert_eq!(
            whole.args("abcd1234", "p", false),
            ["restore", "--json", "--target=/t", "--", "abcd1234"]
        );
    }

    #[test]
    fn a_folder_of_ones_choice_is_laid_out() {
        let dir = tempfile::tempdir().unwrap();
        let (new, over) = (dir.path().join("restore"), dir.path().join("over"));
        for folder in [&new, &over] {
            std::fs::create_dir(folder).unwrap();
        }
        let roots = roots(&[&over], &[&new]);
        let ask = |extra: Value| {
            let mut data = json!({"snapshot": "latest", "root": new, "name": "r1"});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            request(&data)
        };
        // As before: the whole paths, from the top of the snapshot.
        let full = runs(&ask(json!({"paths": ["/srv/docs/a", "/srv/docs/b"]})), None, &roots, false).unwrap();
        assert_eq!(full[0].subfolder, "");
        assert_eq!(full[0].includes, ["/srv/docs/a", "/srv/docs/b"]);
        assert_eq!(full[0].overwrite, None);
        assert!(!new.join("r1").exists(), "a preview makes nothing");
        // Straight into the folder: from the folder the paths share.
        let short = runs(
            &ask(json!({"paths": ["/srv/docs/a", "/srv/docs/b"], "full_paths": false})),
            None,
            &roots,
            false,
        )
        .unwrap();
        assert_eq!(
            (short[0].subfolder.as_str(), &short[0].includes),
            ("/srv/docs", &vec!["/a".to_string(), "/b".to_string()])
        );
        // Paths of different folders, a path at the top, or the whole snapshot keep theirs.
        let apart = runs(
            &ask(json!({"paths": ["/srv/docs/a", "/home/b"], "full_paths": false})),
            None,
            &roots,
            false,
        )
        .unwrap();
        assert_eq!((apart[0].subfolder.as_str(), apart[0].includes.len()), ("", 2));
        let top = runs(&ask(json!({"paths": ["/srv"], "full_paths": false})), None, &roots, false).unwrap();
        assert_eq!((top[0].subfolder.as_str(), &top[0].includes), ("", &vec!["/srv".to_string()]));
        let whole = runs(&ask(json!({"paths": ["/"], "full_paths": false})), None, &roots, false).unwrap();
        assert!(whole[0].subfolder.is_empty() && whole[0].includes.is_empty());
        // An include is a pattern: a name with pattern characters is told as itself.
        let pattern = runs(&ask(json!({"paths": ["/srv/a[1]*"]})), None, &roots, false).unwrap();
        assert_eq!(pattern[0].includes, ["/srv/a\\[1\\]\\*"]);
        // The restore itself makes the folder, once.
        let made = runs(&ask(json!({"paths": ["/srv"]})), None, &roots, true).unwrap();
        assert_eq!(made[0].target, new.join("r1").to_string_lossy());
        assert!(new.join("r1").is_dir());
        assert_eq!(
            runs(&ask(json!({"paths": ["/srv"]})), None, &roots, true).unwrap_err().code,
            "restore_exists"
        );
        assert_eq!(
            runs(&ask(json!({"paths": ["/srv"]})), None, &roots, false).unwrap_err().code,
            "restore_exists"
        );
        // A folder chosen: inside RESTORE_INPLACE_ROOTS only, made when missing, never through a link.
        let into = |folder: &Path, make: bool| {
            let data = json!({"snapshot": "latest", "paths": ["/srv/docs/a"], "into": "folder", "folder": folder, "existing": "replace", "full_paths": false});
            runs(&request(&data), None, &roots, make)
        };
        let chosen = into(&over.join("x/y"), false).unwrap();
        assert_eq!(
            (chosen[0].overwrite, chosen[0].subfolder.as_str(), chosen[0].delete),
            (Some("always"), "/srv/docs", false)
        );
        assert!(!over.join("x").exists());
        into(&over.join("x/y"), true).unwrap();
        assert!(over.join("x/y").is_dir());
        assert_eq!(into(&new.join("r1"), true).unwrap_err().code, "restore_outside_inplace");
        std::os::unix::fs::symlink(dir.path(), over.join("out")).unwrap();
        assert_eq!(into(&over.join("out"), true).unwrap_err().code, "restore_folder_invalid");
        assert_eq!(into(&over.join("out/z"), true).unwrap_err().code, "restore_outside_inplace");
        assert!(!dir.path().join("z").exists());
        std::fs::write(over.join("file"), "x").unwrap();
        assert_eq!(into(&over.join("file"), true).unwrap_err().code, "restore_folder_invalid");
        let unset = Roots::default();
        let data = json!({"snapshot": "latest", "paths": ["/a"], "into": "folder", "folder": over});
        assert_eq!(
            runs(&request(&data), None, &unset, true).unwrap_err().code,
            "restore_inplace_unset"
        );
    }

    #[test]
    fn in_place_starts_from_a_folder_inside_the_roots() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(docs.join("a/b")).unwrap();
        std::fs::write(docs.join("a/f.txt"), "x").unwrap();
        let shown = |path: &Path| path.to_string_lossy().into_owned();
        let roots = roots(&[&docs], &[]);
        let plan = plan_of(&[&shown(&docs)]);
        let ask = |paths: Vec<String>, existing: &str| {
            let data = json!({"snapshot": "abcd1234", "paths": paths, "into": "in_place", "existing": existing});
            runs(&request(&data), Some(&plan), &roots, true)
        };
        // A file and a folder of the same folder: one run, from the folder above them.
        let both = ask(vec![shown(&docs.join("a/f.txt")), shown(&docs.join("a/b"))], "replace").unwrap();
        assert_eq!(both.len(), 1);
        assert_eq!(
            (both[0].target.clone(), both[0].subfolder.clone()),
            (shown(&docs.join("a")), shown(&docs.join("a")))
        );
        assert_eq!(both[0].includes, ["/f.txt", "/b"]);
        assert_eq!((both[0].overwrite, both[0].delete), (Some("always"), false));
        // What is gone from the disk comes back from the deepest folder still there.
        let gone = ask(vec![shown(&docs.join("a/x/y/z.txt"))], "keep").unwrap();
        assert_eq!(
            (gone[0].target.clone(), &gone[0].includes),
            (shown(&docs.join("a")), &vec!["/x/y/z.txt".to_string()])
        );
        assert_eq!(gone[0].overwrite, Some("never"));
        // The root itself: from it, with no include.
        let root = ask(vec![shown(&docs)], "newer").unwrap();
        assert_eq!(
            (root[0].target.clone(), root[0].includes.len(), root[0].overwrite),
            (shown(&docs), 0, Some("if-newer"))
        );
        // A link on the way is not gone through: restic starts above it and replaces it.
        std::os::unix::fs::symlink(dir.path(), docs.join("a/out")).unwrap();
        let through = ask(vec![shown(&docs.join("a/out/etc/passwd"))], "replace").unwrap();
        assert_eq!(
            (through[0].target.clone(), &through[0].includes),
            (shown(&docs.join("a")), &vec!["/out/etc/passwd".to_string()])
        );
        // Outside what the plan backs up, outside the roots, a pattern in an include.
        let outside = dir.path().join("other");
        std::fs::create_dir(&outside).unwrap();
        assert_eq!(
            ask(vec![shown(&outside.join("f"))], "keep").unwrap_err().code,
            "restore_outside_plan"
        );
        let wider = plan_of(&[&shown(dir.path())]);
        let data = json!({"snapshot": "abcd1234", "paths": [outside.join("f")], "into": "in_place"});
        assert_eq!(
            runs(&request(&data), Some(&wider), &roots, true).unwrap_err().code,
            "restore_outside_inplace"
        );
        assert_eq!(
            ask(vec![shown(&docs.join("a/n[1].txt"))], "keep").unwrap()[0].includes,
            ["/n\\[1\\].txt"]
        );
        // No plan, a database's plan, a plan that backs up a storage, no root set.
        let data = json!({"snapshot": "abcd1234", "paths": [docs.join("a")], "into": "in_place"});
        assert_eq!(
            runs(&request(&data), None, &roots, true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        let mut dump = plan.clone();
        dump.database = Database {
            kind: "postgres".into(),
            ..Database::default()
        };
        assert_eq!(
            runs(&request(&data), Some(&dump), &roots, true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        let mut remote = plan.clone();
        remote.source = "ssss0000".into();
        assert_eq!(
            runs(&request(&data), Some(&remote), &roots, true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        assert_eq!(
            runs(&request(&data), Some(&plan), &Roots::default(), true).unwrap_err().code,
            "restore_inplace_unset"
        );
    }

    #[test]
    fn a_rollback_deletes_only_what_the_backups_hold() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(docs.join("a")).unwrap();
        std::fs::write(docs.join("f.txt"), "x").unwrap();
        let shown = |path: &Path| path.to_string_lossy().into_owned();
        let roots = roots(&[&docs], &[]);
        let mut plan = plan_of(&[&shown(&docs)]);
        plan.exclude_caches = false;
        plan.excludes = vec![
            "*.tmp".into(),
            format!("{}/a/cache", shown(&docs)),
            "/elsewhere/x".into(),
            String::new(),
        ];
        plan.iexcludes = vec![format!("{}/A/Thumbs", shown(&docs).to_uppercase())];
        let ask = |plan: &Plan, path: &Path| {
            let data = json!({"snapshot": "abcd1234", "paths": [path], "into": "in_place", "existing": "rollback"});
            runs(&request(&data), Some(plan), &roots, true)
        };
        // The folder is the target, and the plan's patterns are told from it.
        let run = &ask(&plan, &docs.join("a")).unwrap()[0];
        assert_eq!(
            (run.target.clone(), run.subfolder.clone()),
            (shown(&docs.join("a")), shown(&docs.join("a")))
        );
        assert!(run.delete && run.includes.is_empty());
        assert_eq!(run.overwrite, Some("always"));
        assert_eq!(run.excludes, ["*.tmp", "/cache"]);
        assert_eq!(run.iexcludes, ["/Thumbs"]);
        // A file, or what is not on the disk: nothing to delete, a plain replace.
        let file = &ask(&plan, &docs.join("f.txt")).unwrap()[0];
        assert_eq!(
            (file.delete, file.target.clone(), &file.includes),
            (false, shown(&docs), &vec!["/f.txt".to_string()])
        );
        let gone = &ask(&plan, &docs.join("gone")).unwrap()[0];
        assert!(!gone.delete && gone.excludes.is_empty());
        // A link to a folder is not a folder to roll back: restic replaces the link.
        std::os::unix::fs::symlink(dir.path(), docs.join("link")).unwrap();
        assert!(!ask(&plan, &docs.join("link")).unwrap()[0].delete);
        // What the plan leaves out by a cache's mark or by size is told as it is on the disk now.
        let cache = docs.join("a/build [1]");
        std::fs::create_dir_all(cache.join("deep")).unwrap();
        std::fs::write(cache.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();
        std::fs::create_dir(docs.join("a/not-a-cache")).unwrap();
        std::fs::write(docs.join("a/not-a-cache/CACHEDIR.TAG"), "another file of that name").unwrap();
        std::fs::write(docs.join("a/big.iso"), vec![0u8; 3000]).unwrap();
        std::fs::write(docs.join("a/small.txt"), "x").unwrap();
        let mut filtered = plan.clone();
        filtered.exclude_caches = true;
        filtered.exclude_larger_than = "2K".into();
        assert_eq!(
            ask(&filtered, &docs.join("a")).unwrap()[0].excludes,
            ["*.tmp", "/cache", "/big.iso", "/build \\[1\\]"]
        );
        filtered.exclude_larger_than = String::new();
        assert_eq!(
            ask(&filtered, &docs.join("a")).unwrap()[0].excludes,
            ["*.tmp", "/cache", "/build \\[1\\]"]
        );
        // What cannot be told to restic stops the rollback: it would delete what was left out.
        for change in [
            |p: &mut Plan| p.excludes.push("!keep.tmp".into()),
            |p: &mut Plan| p.excludes.push("/*/a/cache".into()),
            |p: &mut Plan| p.iexcludes.push("/srv/*/thumbs".into()),
        ] {
            let mut other = plan.clone();
            change(&mut other);
            assert_eq!(ask(&other, &docs.join("a")).unwrap_err().code, "restore_rollback_filters");
        }
        // The folder itself left out by the plan.
        let mut own = plan.clone();
        own.excludes.push(shown(&docs.join("a")));
        assert_eq!(ask(&own, &docs.join("a")).unwrap_err().code, "restore_rollback_filters");
        // A plan that stays on one filesystem never read the ones mounted inside.
        let mountinfo = format!(
            "36 35 98:0 / {0} rw - ext4 /dev/a rw\n37 36 98:1 / {0}/a/mnt rw - ext4 /dev/b rw\n38 36 98:2 / {0}x rw - ext4 /dev/c rw\n",
            shown(&docs)
        );
        let mut one = plan.clone();
        one.one_file_system = true;
        assert_eq!(
            rollback_of(&shown(&docs), &one, &mountinfo).unwrap().excludes,
            ["*.tmp", "/a/cache", "/a/mnt"]
        );
        assert_eq!(
            rollback_of(&shown(&docs), &plan, &mountinfo).unwrap().excludes,
            ["*.tmp", "/a/cache"]
        );
    }

    #[test]
    fn paths_are_cut_from_a_folder() {
        assert_eq!(parent("/a/b"), Some("/a"));
        assert_eq!(parent("/a"), Some("/"));
        assert_eq!(parent("/"), None);
        assert_eq!(below("/a/b/c", "/a").as_deref(), Some("/b/c"));
        assert_eq!(below("/a/b", "/").as_deref(), Some("/a/b"));
        assert_eq!(below("/ab", "/a"), None);
        assert_eq!(below("/a", "/a"), None);
        assert_eq!(left_out("cache", "/srv", false).unwrap().as_deref(), Some("cache"));
        assert_eq!(left_out("/srv/x/*.iso", "/srv", false).unwrap().as_deref(), Some("/x/*.iso"));
        assert_eq!(left_out("/srvx/y", "/srv", false).unwrap(), None);
        assert_eq!(left_out("/SRV/x", "/srv", false).unwrap(), None);
        assert_eq!(left_out("/SRV/x", "/srv", true).unwrap().as_deref(), Some("/x"));
        assert!(left_out("/s*/x", "/srv", false).is_err());
        assert_eq!(literal("/a[1]/b*?\\c"), "/a\\[1\\]/b\\*\\?\\\\c");
        assert_eq!(size_limit("512"), Some(512));
        assert_eq!(size_limit("2K"), Some(2048));
        assert_eq!(size_limit("1G"), Some(1 << 30));
        assert_eq!(size_limit("999999999999T"), None);
        assert_eq!(size_limit(""), None);
    }
}
