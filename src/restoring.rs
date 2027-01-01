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
//!   (`snapshot:folder`), and never touches that folder's own owner or mode. Of one that is to
//!   be as it was then, they are asked for by themselves (`themselves`);
//! - `--delete` removes what is in the target and not in the snapshot. It only ever runs on
//!   the one folder rolled back, as the target. What the plan's backups leave out is not
//!   in the snapshot either, and must not be taken for something to delete: the plan's
//!   patterns are given to restic (it then leaves those files alone), and so are the
//!   folders marked as caches and the files over the plan's size limit that are on the
//!   disk now, and the filesystems mounted inside when the plan stays on one. A pattern
//!   that cannot be told from the folder rolled back stops the rollback;
//! - restic matches a restore's patterns from the folder it starts from, and a backup's
//!   from "/": "**/.local/share/Trash" leaves the trash out of every backup, and means
//!   nothing to a rollback of .local/share, where the trash is "/Trash". Each pattern is
//!   therefore read as restic reads it (Pattern) and told again from the folder;
//! - a folder the snapshot does not hold is deleted whole, whatever its files are named:
//!   no pattern keeps a file inside it. So before a rollback deletes anything, restic is
//!   asked what it would delete (a dry run), and whatever of that the backups leave out
//!   is kept with the folder that holds it (Spared): the rollback then leaves that
//!   folder as it is, and says so;
//! - `--include` and `--exclude` cannot be used together, and both are patterns: a path
//!   given as one has its pattern characters escaped;
//! - a name that is not UTF-8 (Latin-1, from an old share) is told by restic with U+FFFD in the
//!   place of each byte that is not, and by that name it finds nothing. In a pattern the set of
//!   that character alone takes such a byte, and nothing else: so what is asked is what was shown.
//!
//! Everything here is asked twice: when the restore is queued, to refuse it at once, and
//! when it runs. runs() looks at the disk: call it with `spawn_blocking`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};

use crate::config::{Plan, Roots, clean_path, latest_filter, within};
use crate::ground;
use crate::paths::{self, PathError};
use crate::restic::snapshot_id;
use crate::samename::Names;

/// A restore of more paths than this at once is refused.
pub const MAX_PATHS: usize = 100;
/// Characters restic reads as a pattern in --include and --exclude.
pub const PATTERN_CHARS: &[char] = &['*', '?', '[', ']', '\\'];
/// A rollback asks restic what it would delete at most this many times: each time it keeps
/// what the backups leave out, until nothing of it is left to delete.
pub const SPARE_PASSES: usize = 4;
/// A rollback that must keep more folders and files than this, one by one, is refused.
pub const SPARED_MAX: usize = 500;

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
// Each is a field of the request's document, asked for by itself.
#[allow(clippy::struct_excessive_bools)]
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
    /// Written though the disk or the share where the files go is not mounted: refused otherwise
    /// (Engine::restore_away).
    pub without_disk: bool,
}

// ---------------------------
//   Request impl
// ---------------------------
impl Request {
    /// A request's document, checked; else the page's error code.
    ///
    /// {snapshot, paths, into: "new" (root, name) | "folder" (folder) | "in_place", existing,
    /// full_paths, backup_first, keep_current, without_disk}. Without "into" it is a new folder, with the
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
            without_disk: flag("without_disk", false)?,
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
            "without_disk": self.without_disk,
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

    /// Whether what is there stays, and then whether only what is newer does; None for a restore that writes over it, or
    /// into a folder of its own.
    #[must_use]
    pub fn keeps(&self) -> Option<bool> {
        match self.existing {
            Existing::Keep if self.writes_over() => Some(false),
            Existing::Newer if self.writes_over() => Some(true),
            _ => None,
        }
    }

    /// Whether it puts the files back where they were.
    #[must_use]
    pub fn in_place(&self) -> bool {
        self.destination == Destination::InPlace
    }

    /// Where on this machine it writes: in the folder that it makes its own in, in the one that was chosen, or where the
    /// files were.
    #[must_use]
    pub fn places(&self) -> Vec<String> {
        match &self.destination {
            Destination::New { root, .. } => vec![root.clone()],
            Destination::Folder(folder) => vec![folder.clone()],
            Destination::InPlace => self.paths.clone(),
        }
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
    /// What the plan's backups leave out, for a run that deletes: asked of each path
    /// restic would delete before it deletes any (Spared).
    pub guard: Option<Guard>,
    /// The repositories inside the target that are left as they are, among the excludes too.
    pub apart: Vec<String>,
}

// ---------------------------
//   Run impl
// ---------------------------
impl Run {
    /// restic's arguments for this run of snapshot (of plan_id, for "latest"); dry_run
    /// writes nothing and lists what would change.
    #[must_use]
    pub fn args(&self, snapshot: &str, plan_id: &str, dry_run: bool) -> Vec<String> {
        // The holes of a file come back as holes: the disk of a virtual machine has more of them than
        // data, and written whole it may not fit where it was.
        let mut args = vec!["restore".to_string(), "--json".into(), "--sparse".into()];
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

    /// Those of some paths of the snapshot that this run restores: the folder that it starts from, or what it takes of it.
    #[must_use]
    pub fn asked(&self, paths: &[String]) -> Vec<String> {
        let top = if self.subfolder.is_empty() { "/" } else { &self.subfolder };
        if self.includes.is_empty() {
            return vec![top.to_string()];
        }
        let takes = |path: &&String| below(path, top).is_some_and(|inner| self.includes.contains(&literal(&inner)));
        paths.iter().filter(takes).cloned().collect()
    }

    /// Whether it goes through a folder, by where that is: to all that the snapshot has in it, or to some of it.
    #[must_use]
    pub fn goes_through(&self, folder: &str) -> bool {
        let Some(inner) = below(folder, &self.target) else {
            return false;
        };
        let inner = literal(&inner);
        self.includes.is_empty()
            || self
                .includes
                .iter()
                .any(|one| within(&inner, &[one]) || within(one, &[&inner]))
    }

    /// A run of some files of this one and of nothing else, by where they go.
    #[must_use]
    pub fn alone(&self, places: &[String]) -> Self {
        let inner = places.iter().filter_map(|place| below(place, &self.target));
        Self {
            target: self.target.clone(),
            subfolder: self.subfolder.clone(),
            includes: inner.map(|inner| literal(&inner)).collect(),
            overwrite: self.overwrite,
            ..Self::default()
        }
    }

    /// restic's arguments to list what this run would delete, with nothing written and no
    /// file read: a dry run that replaces nothing.
    #[must_use]
    pub fn deletions_args(&self, snapshot: &str, plan_id: &str) -> Vec<String> {
        let listing = Self {
            overwrite: Some(Existing::Keep.overwrite()),
            ..self.clone()
        };
        listing.args(snapshot, plan_id, true)
    }
}

// ---------------------------
//   well_formed
// ---------------------------
/// Whether one part of a pattern (between two "/") is one Go's filepath.Match reads: every
/// class closed, no "\" at the end.
fn well_formed(part: &[char]) -> bool {
    let mut at = 0;
    while let Some(c) = part.get(at) {
        at += match c {
            '\\' if part.get(at + 1).is_none() => return false,
            '\\' => 2,
            '[' => match class(&part[at + 1..], None) {
                Some((length, _)) => 1 + length,
                None => return false,
            },
            _ => 1,
        };
    }
    true
}

// ---------------------------
//   readable
// ---------------------------
/// Whether restic can read a pattern of what a plan leaves out, also one that takes back what others do ("!" is a sign as
/// any other here). It refuses the whole backup for one that it cannot.
#[must_use]
pub fn readable(pattern: &str) -> bool {
    pattern.split('/').all(|part| well_formed(&folded(part, false)))
}

// ---------------------------
//   class
// ---------------------------
/// A character class of a pattern, from after its opening bracket: how many characters it
/// takes (the closing one included) and whether c is in it; None when it is not one (left open, empty, a
/// range without an end), as in Go's filepath.Match.
fn class(part: &[char], c: Option<char>) -> Option<(usize, bool)> {
    /// The character at a place of a class, after its "\", and the place after it.
    fn one(part: &[char], at: usize) -> Option<(char, usize)> {
        match part.get(at)? {
            '-' | ']' => None,
            '\\' => Some((*part.get(at + 1)?, at + 2)),
            c => Some((*c, at + 1)),
        }
    }
    let negated = part.first() == Some(&'^');
    let mut at = usize::from(negated);
    let mut inside = false;
    let mut ranges = 0;
    loop {
        if ranges > 0 && part.get(at) == Some(&']') {
            return Some((at + 1, c.is_some() && inside != negated));
        }
        let (low, next) = one(part, at)?;
        let (high, next) = if part.get(next) == Some(&'-') {
            one(part, next + 1)?
        } else {
            (low, next)
        };
        inside |= c.is_some_and(|c| low <= c && c <= high);
        at = next;
        ranges += 1;
    }
}

// ---------------------------
//   glob
// ---------------------------
/// Whether a name matches one well-formed part of a pattern, as Go's filepath.Match:
/// "*" any run of characters, "?" any one, "[a-z]" and "[^a-z]" classes, "\x" the
/// character x itself.
///
/// In one walk: when a character does not match, the last "*" takes one more and the walk
/// starts again after it, so a name full of look-alikes costs its length times the
/// pattern's and no more.
fn glob(part: &[char], name: &[char]) -> bool {
    /// The place in part after what matches c at a place; None when c does not match.
    fn step(part: &[char], at: usize, c: char) -> Option<usize> {
        match part[at] {
            '?' => Some(at + 1),
            '[' => class(&part[at + 1..], Some(c)).and_then(|(length, inside)| inside.then_some(at + 1 + length)),
            '\\' => (part.get(at + 1) == Some(&c)).then_some(at + 2),
            other => (other == c).then_some(at + 1),
        }
    }
    let (mut at, mut read) = (0, 0);
    // After the last "*": where the pattern goes on, and how much of the name it took.
    let mut star: Option<(usize, usize)> = None;
    loop {
        if part.get(at) == Some(&'*') {
            star = Some((at + 1, read));
            at += 1;
            continue;
        }
        let next = match (part.get(at), name.get(read)) {
            (None, None) => return true,
            (Some(_), Some(c)) => step(part, at, *c),
            _ => None,
        };
        match (next, star) {
            (Some(next), _) => {
                at = next;
                read += 1;
            }
            (None, Some((after, taken))) if taken < name.len() => {
                star = Some((after, taken + 1));
                at = after;
                read = taken + 1;
            }
            _ => return false,
        }
    }
}

// ---------------------------
//   folded
// ---------------------------
/// The characters of a name or of a pattern's part, in lower case when case does not
/// count: one for one, as restic folds them.
fn folded(text: &str, any_case: bool) -> Vec<char> {
    if any_case {
        text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
    } else {
        text.chars().collect()
    }
}

// ---------------------------
//   Pattern
// ---------------------------
/// One exclude pattern of a plan, read as restic's backup reads it.
///
/// Its parts (between "/") are matched name by name against a path; "**" stands for any
/// number of folders, none included. A pattern that starts with "/" is matched from the
/// top, any other from any folder; and it matches whatever is inside what it matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    /// As the plan writes it.
    text: String,
    /// Its parts.
    parts: Vec<String>,
    /// The characters of each part, as they are compared.
    globs: Vec<Vec<char>>,
    /// Whether it starts with "/".
    anchored: bool,
    /// Whether upper and lower case are the same (an iexclude).
    any_case: bool,
}

// ---------------------------
//   Pattern impl
// ---------------------------
impl Pattern {
    /// A pattern of a plan; None for one that cannot be followed: "!" takes back what an
    /// earlier pattern left out (only restic can tell what remains), and a part that is not
    /// well formed is one restic itself refuses.
    pub fn parse(text: &str, any_case: bool) -> Option<Self> {
        if text.starts_with('!') {
            return None;
        }
        let parts: Vec<String> = text
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_string)
            .collect();
        let globs: Vec<Vec<char>> = parts.iter().map(|part| folded(part, any_case)).collect();
        let sound = parts.iter().zip(&globs).all(|(part, glob)| part == "**" || well_formed(glob));
        sound.then(|| Self {
            text: text.to_string(),
            parts,
            globs,
            anchored: text.starts_with('/'),
            any_case,
        })
    }

    /// Walk the pattern along names, all its ways at once: the places in it (how many parts
    /// are matched) reached when the names end, each one what is still to match below
    /// them. None when the pattern ends on the way, or only "**" is left of it: the last
    /// name, or one above it, is what the pattern matches.
    ///
    /// A pattern from the top starts once; any other starts again at each name. Each name
    /// costs the pattern's parts once, however many "**" there are.
    fn walk(&self, names: &[&str]) -> Option<Vec<usize>> {
        let last = self.parts.len();
        // A "**" stands for no folder too: the place after it is reached with it.
        let close = |at: &mut [bool]| {
            for place in 0..last {
                if at[place] && self.parts[place] == "**" {
                    at[place + 1] = true;
                }
            }
        };
        let mut at = vec![false; last + 1];
        at[0] = self.anchored;
        close(&mut at);
        if at[last] {
            return None;
        }
        for name in names {
            if !self.anchored {
                at[0] = true;
                close(&mut at);
            }
            let name = folded(name, self.any_case);
            let mut next = vec![false; last + 1];
            for place in (0..last).filter(|place| at[*place]) {
                if self.parts[place] == "**" {
                    next[place] = true;
                } else if glob(&self.globs[place], &name) {
                    next[place + 1] = true;
                }
            }
            close(&mut next);
            if next[last] {
                return None;
            }
            at = next;
        }
        // The place after a "**" is told by the "**" itself.
        let alone = |place: &usize| at[*place] && (*place == 0 || self.parts[*place - 1] != "**");
        Some((0..last).filter(alone).collect())
    }

    /// Whether a backup leaves path out by this pattern: path itself, or a folder above it.
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
        self.walk(&names).is_none()
    }

    /// The pattern as a restore that starts from folder must be told it, since restic
    /// matches a restore's patterns from there: "/srv/docs/cache" is "/cache" for
    /// /srv/docs, and "**/.local/share/Trash" is also "/Trash" for /home/a/.local/share.
    /// None when the pattern leaves out the folder itself, or one above it, or all it
    /// holds: no backup holds anything of it to go back to.
    fn inside(&self, folder: &str) -> Option<Vec<String>> {
        let names: Vec<&str> = folder.split('/').filter(|name| !name.is_empty()).collect();
        let places = self.walk(&names)?;
        // One that matches from any folder still does, inside.
        let mut told: Vec<String> = Vec::new();
        if !self.anchored {
            told.push(self.text.clone());
        }
        // The whole of it, of one that matches from any folder: said already.
        for place in places.into_iter().filter(|place| self.anchored || *place > 0) {
            told.push(format!("/{}", self.parts[place..].join("/")));
        }
        Some(told)
    }
}

// ---------------------------
//   Guard
// ---------------------------
/// What the backups of a plan leave out: asked of each path a rollback would delete.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guard {
    /// The plan's patterns.
    patterns: Vec<Pattern>,
    /// Whether what folders marked as caches hold is left out.
    caches: bool,
    /// Files larger than this many bytes are left out.
    larger: Option<u64>,
    /// The filesystems mounted inside, which a plan that stays on one never reads.
    mounts: Vec<String>,
}

// ---------------------------
//   Guard impl
// ---------------------------
impl Guard {
    /// Whether nothing is left out: no path needs asking.
    fn idle(&self) -> bool {
        self.patterns.is_empty() && !self.caches && self.larger.is_none() && self.mounts.is_empty()
    }
}

// ---------------------------
//   Spared
// ---------------------------
/// What a rollback of a folder must not delete though its snapshot does not hold it: what
/// the backups leave out, and each folder restic would delete with such a file inside.
///
/// Fed with the lines of restic's dry run (line), once per pass (pass), until a pass finds
/// nothing more (grew): restic lists a folder it would delete after what the folder holds,
/// so one pass finds both, and a second one proves it.
#[derive(Debug)]
pub struct Spared {
    /// What the backups leave out.
    guard: Guard,
    /// What the snapshot has there, when the disk takes names that differ by their capital letters for one.
    names: Option<Names>,
    /// The folder rolled back.
    folder: String,
    /// What to keep: left out itself, or a folder to delete that holds something left out.
    held: BTreeSet<String>,
    /// Every folder above something held, below the folder rolled back.
    above: HashSet<String>,
    /// Folders looked at for a cache's mark.
    marked: HashMap<String, bool>,
    /// Whether this pass found something restic would still delete.
    fresh: bool,
}

// ---------------------------
//   Spared impl
// ---------------------------
impl Spared {
    /// For a run that deletes and whose plan leaves something out, or that writes onto a disk that takes names for one:
    /// names are then those of the snapshot, as they are on that disk. None for any other.
    #[must_use]
    pub fn of(run: &Run, names: Option<Names>) -> Option<Self> {
        let guard = run.guard.clone().filter(|guard| run.delete && !guard.idle());
        if guard.is_none() && !(run.delete && names.is_some()) {
            return None;
        }
        Some(Self {
            guard: guard.unwrap_or_default(),
            names,
            folder: run.target.clone(),
            held: BTreeSet::new(),
            above: HashSet::new(),
            marked: HashMap::new(),
            fresh: false,
        })
    }

    /// Start a pass of restic's dry run.
    pub fn pass(&mut self) {
        self.fresh = false;
    }

    /// Whether the last pass found something to keep that restic would have deleted.
    #[must_use]
    pub fn grew(&self) -> bool {
        self.fresh
    }

    /// Whether path is in a folder marked as a cache, inside the folder rolled back.
    fn in_cache(&mut self, path: &str) -> bool {
        let mut current = Path::new(path).parent();
        while let Some(folder) = current {
            let shown = folder.to_string_lossy().into_owned();
            if below(&shown, &self.folder).is_none() {
                return false;
            }
            if *self.marked.entry(shown).or_insert_with(|| paths::cache_marked(folder)) {
                return true;
            }
            current = folder.parent();
        }
        false
    }

    /// Whether the backups leave path out, as it is on the disk now.
    fn left_out(&mut self, path: &str) -> bool {
        within(path, &self.guard.mounts)
            || self.guard.patterns.iter().any(|pattern| pattern.matches(path))
            || (self.guard.caches && self.in_cache(path))
            || self
                .guard
                .larger
                .is_some_and(|limit| std::fs::symlink_metadata(path).is_ok_and(|found| found.is_file() && found.len() > limit))
    }

    /// Whether the snapshot has what is at path by another name of the same: it was written, and restic would take it away
    /// by the name that the disk shows.
    #[must_use]
    pub fn is_named(&self, path: &str) -> bool {
        self.names.as_ref().is_some_and(|names| names.has(path))
    }

    /// Take one line of the dry run: what restic says it would delete is kept when the
    /// backups leave it out, when the snapshot has it by another name of the same, or when it is a folder above something kept.
    pub fn line(&mut self, data: &Value) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
        if text("message_type") != "verbose_status" || text("action") != "deleted" {
            return;
        }
        let path = text("item");
        if below(path, &self.folder).is_none() {
            return;
        }
        // Still to delete though kept already: restic did not follow what it was told.
        if self.held.contains(path) {
            self.fresh = true;
            return;
        }
        if !self.above.contains(path) && !self.is_named(path) && !self.left_out(path) {
            return;
        }
        self.held.insert(path.to_string());
        self.fresh = true;
        let mut current = parent(path);
        while let Some(folder) = current.filter(|folder| below(folder, &self.folder).is_some()) {
            if !self.above.insert(folder.to_string()) {
                break;
            }
            current = parent(folder);
        }
    }

    /// What is kept, each folder once: nothing that is inside another one kept.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let covered = |path: &str| {
            let mut current = parent(path);
            while let Some(folder) = current {
                if self.held.contains(folder) {
                    return true;
                }
                current = parent(folder);
            }
            false
        };
        self.held.iter().filter(|path| !covered(path)).cloned().collect()
    }

    /// The patterns that keep them, for a restore that starts from the folder.
    #[must_use]
    pub fn excludes(&self) -> Vec<String> {
        let inner = |path: &String| below(path, &self.folder);
        self.paths().iter().filter_map(inner).map(|p| literal(&p)).collect()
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
//   untold
// ---------------------------
/// Whether a path has a name that restic could not tell as it is: with a byte that is not UTF-8, or a
/// U+FFFD of its own, which nobody can tell from it.
pub fn untold(path: &str) -> bool {
    path.contains(char::REPLACEMENT_CHARACTER)
}

// ---------------------------
//   told_above
// ---------------------------
/// The deepest folder of a clean path, itself included, whose names are all told as they are: the one
/// that restic can be asked for.
pub fn told_above(path: &str) -> &str {
    let mut folder = path;
    while untold(folder) {
        folder = parent(folder).unwrap_or("/");
    }
    folder
}

// ---------------------------
//   literal
// ---------------------------
/// A path as a pattern that matches it alone: each pattern character escaped, and a set for each
/// that stands for a byte that is not UTF-8.
pub fn literal(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for c in path.chars() {
        if c == char::REPLACEMENT_CHARACTER {
            pattern.extend(['[', c, ']']);
            continue;
        }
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
/// folder all the paths are in when they share one and full_paths is off (or the one above it that
/// restic can be asked for), else from the snapshot's top with each whole path.
fn laid_out(request: &Request) -> (String, Vec<String>) {
    let whole = request.paths.iter().any(|p| p == "/");
    let shared = parent(&request.paths[0]).filter(|above| request.paths.iter().all(|p| parent(p) == Some(above)));
    let shared = shared.map(told_above);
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
//   rollback_of
// ---------------------------
/// The run that rolls folder back to the snapshot: restic starts from it and deletes in it,
/// leaving alone what the plan's backups leave out, and the repositories in it (apart). mountinfo
/// is /proc/self/mountinfo.
fn rollback_of(folder: &str, plan: &Plan, mountinfo: &str, apart: Vec<String>) -> Result<Run, PathError> {
    let mut run = Run {
        target: folder.to_string(),
        subfolder: folder.to_string(),
        overwrite: Some(Existing::Rollback.overwrite()),
        delete: true,
        ..Run::default()
    };
    let mut guard = Guard::default();
    for (texts, any_case) in [(&plan.excludes, false), (&plan.iexcludes, true)] {
        for text in texts.iter().filter(|text| !text.is_empty()) {
            // One that cannot be read, or that leaves out the folder itself: nothing to go back to.
            let refused = || PathError::new("restore_rollback_filters", text);
            let pattern = Pattern::parse(text, any_case).ok_or_else(refused)?;
            let told = pattern.inside(folder).ok_or_else(refused)?;
            let list = if any_case { &mut run.iexcludes } else { &mut run.excludes };
            for one in told {
                if !list.contains(&one) {
                    list.push(one);
                }
            }
            guard.patterns.push(pattern);
        }
    }
    let refused = || PathError::new("restore_rollback_filters", folder);
    // The filesystems mounted inside, which a plan that stays on one never read, and what the system
    // makes up, which none does; and the repositories, kept the same way.
    let real = paths::realpath(Path::new(folder));
    let made_up = ground::made_up(mountinfo, &real);
    // Of a folder that is made up itself the backups hold nothing.
    if made_up.iter().any(|place| Path::new(&place.path) == real) {
        return Err(refused());
    }
    let mut mounted = if plan.one_file_system {
        paths::mounts_inside(folder, mountinfo)
    } else {
        let inner = made_up
            .iter()
            .filter_map(|place| Path::new(&place.path).strip_prefix(&real).ok());
        inner
            .map(|inner| Path::new(folder).join(inner).to_string_lossy().into_owned())
            .collect()
    };
    mounted.extend(apart.iter().cloned());
    run.apart = apart;
    let inner = mounted.iter().filter_map(|point| below(point, folder));
    run.excludes.extend(inner.map(|p| literal(&p)));
    // What the plan leaves out by a cache's mark or by size has no pattern: restic is told
    // each such folder and file that is on the disk now.
    // A folder that is a cache itself, or in one: the backups hold its mark and no more.
    let marked = |path: &Path| within(&path.to_string_lossy(), &plan.paths) && paths::cache_marked(path);
    if plan.exclude_caches && Path::new(folder).ancestors().any(marked) {
        return Err(refused());
    }
    let larger = match plan.exclude_larger_than.as_str() {
        "" => None,
        text => Some(size_limit(text).ok_or_else(refused)?),
    };
    if plan.exclude_caches || larger.is_some() {
        let found = paths::left_out_on_disk(folder, plan.exclude_caches, larger, &mounted).ok_or_else(refused)?;
        run.excludes.extend(found.iter().map(|p| literal(p)));
    }
    guard.caches = plan.exclude_caches;
    guard.larger = larger;
    guard.mounts = mounted;
    run.guard = Some(guard);
    Ok(run)
}

// ---------------------------
//   in_place
// ---------------------------
/// The runs that put each path back where it was. None goes over a folder of held, a repository, which are
/// where they really are: one inside a folder that is put back stays as it is.
fn in_place(
    request: &Request,
    plan: Option<&Plan>,
    roots: &Roots,
    held: &[String],
    mountinfo: &str,
) -> Result<Vec<Run>, PathError> {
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
        let real = paths::realpath(Path::new(path)).to_string_lossy().into_owned();
        if within(&real, held) {
            return Err(PathError::new("restore_over_repository", path));
        }
        let apart = held.iter().filter_map(|repo| below(repo, &real));
        let mut apart: Vec<String> = apart.map(|inner| format!("{}{inner}", path.trim_end_matches('/'))).collect();
        apart.sort();
        // A folder that is there, itself and not through a link that leaves the roots: the
        // only kind restic may start from.
        let there = paths::real_folder(path) && paths::real_within(path, &roots.inplace);
        // It cannot be found on the disk to see what it holds that the snapshot does not.
        if request.existing == Existing::Rollback && untold(path) {
            return Err(PathError::new("name_untold", path));
        }
        if request.existing == Existing::Rollback && there {
            // The whole machine cannot be rolled back from inside itself.
            if path == "/" {
                return Err(PathError::new("restore_path_invalid", path));
            }
            runs.push(rollback_of(path, plan, mountinfo, apart)?);
            continue;
        }
        let overwrite = Some(request.existing.overwrite());
        // Includes and excludes do not go together: restic starts from the folder itself.
        if there && !apart.is_empty() {
            let excludes = apart.iter().filter_map(|repo| below(repo, path)).map(|inner| literal(&inner));
            runs.push(Run {
                target: path.clone(),
                subfolder: if path == "/" { String::new() } else { path.clone() },
                excludes: excludes.collect(),
                overwrite,
                apart,
                ..Run::default()
            });
            continue;
        }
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

/// The page's code of a rollback to a folder that had nothing in it.
pub const ROLLBACK_EMPTY: &str = "restore_rollback_empty";

// ---------------------------
//   was_empty
// ---------------------------
/// Whether a run that deletes did not do so, though there is something in its folder: of one in which the snapshot has nothing
/// restic does not look at what is there now. passed is how many files and folders it went through, as it says. Blocking.
#[must_use]
pub fn was_empty(run: &Run, passed: u64) -> bool {
    let holds_some = || std::fs::read_dir(&run.target).is_ok_and(|mut inside| inside.next().is_some());
    run.delete && passed == 0 && holds_some()
}

// ---------------------------
//   passed
// ---------------------------
/// How many files and folders restic went through, by the summary of a restore or of its dry run.
#[must_use]
pub fn passed(summary: &Value) -> u64 {
    let count = |key: &str| summary[key].as_u64().unwrap_or(0);
    ["files_restored", "files_skipped", "files_deleted"]
        .into_iter()
        .map(count)
        .sum()
}

// ---------------------------
//   themselves
// ---------------------------
/// The runs that give a folder its own owner, permissions, access lists and times of the backup, for the runs of a restore
/// that started from it, for restic leaves that one alone: each is of the folder and of nothing in it. None where what is
/// there stays as it is. They start from the folder above, which may be outside the roots, and change nothing of it.
#[must_use]
pub fn themselves(request: &Request, runs: &[Run]) -> Vec<Run> {
    if !request.in_place() || request.keeps().is_some() {
        return Vec::new();
    }
    let starts_from_it = runs.iter().filter(|run| run.includes.is_empty());
    let of_it = starts_from_it.filter_map(|run| {
        let above = Path::new(&run.target).parent()?.to_string_lossy().into_owned();
        let itself = literal(&below(&run.target, &above)?);
        Some(Run {
            subfolder: if above == "/" { String::new() } else { above.clone() },
            target: above,
            includes: vec![itself.clone(), format!("!{itself}/*")],
            overwrite: run.overwrite,
            ..Run::default()
        })
    });
    of_it.collect()
}

// ---------------------------
//   runs
// ---------------------------
/// The runs of restic a request needs, each path checked against the roots as it is on the
/// disk now. make creates the destination folder (a restore); without it nothing is
/// written (a preview), and a new folder is only checked not to be there.
///
/// plan is the plan of the repository, None when it is gone; held the folders that no restore goes over,
/// the repositories of this machine first of all (Engine::in_use). Blocking.
pub fn runs(
    request: &Request,
    plan: Option<&Plan>,
    roots: &Roots,
    held: &[String],
    make: bool,
) -> Result<Vec<Run>, PathError> {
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
            // One outside is refused by its path, before anybody looks there.
            if !roots.inplace.is_empty() && !within(folder, &roots.inplace) {
                return Err(PathError::new("restore_outside_inplace", folder));
            }
            let (subfolder, includes) = laid_out(request);
            let place = paths::realpath(Path::new(folder)).to_string_lossy().into_owned();
            let from = if subfolder.is_empty() { "/" } else { &subfolder };
            for path in &request.paths {
                let lands = format!("{}{}", place.trim_end_matches('/'), below(path, from).unwrap_or_default());
                if held.iter().any(|repo| within(repo, &[&lands]) || within(&lands, &[repo])) {
                    return Err(PathError::new("restore_over_repository", &lands));
                }
            }
            let target = paths::restore_folder(folder, &roots.inplace, make)?;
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
            writable(in_place(request, plan, roots, held, &mountinfo)?)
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

    /// What a run restores of the paths that are asked for, and a run of some files of it alone: a name with characters that
    /// restic reads as a pattern is told as it is.
    #[test]
    fn some_files_of_a_run() {
        let paths = ["/srv/docs", "/srv/a [1]", "/srv", "/etc/x"].map(String::from);
        let of = |target: &str, subfolder: &str, includes: &[&str]| Run {
            target: target.into(),
            subfolder: subfolder.into(),
            includes: includes.iter().map(ToString::to_string).collect(),
            overwrite: Some("never"),
            excludes: vec!["/repo".into()],
            ..Run::default()
        };
        let some = of("/mnt/back", "/srv", &["/docs", "/a \\[1\\]"]);
        assert_eq!(some.asked(&paths), ["/srv/docs", "/srv/a [1]"]);
        assert_eq!(of("/", "", &["/etc/x", "/srv"]).asked(&paths), ["/srv", "/etc/x"]);
        assert_eq!(of("/srv", "/srv", &[]).asked(&paths), ["/srv"]);
        assert_eq!(of("/", "", &[]).asked(&paths), ["/"]);
        let places = ["/mnt/back/docs/b", "/mnt/back/a [1]/c*"].map(String::from);
        let alone = Run {
            includes: vec!["/docs/b".into(), "/a \\[1\\]/c\\*".into()],
            excludes: Vec::new(),
            ..some.clone()
        };
        assert_eq!(some.alone(&places), alone);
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
                "--sparse",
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
                "--sparse",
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
            ["restore", "--json", "--sparse", "--target=/t", "--", "abcd1234"]
        );
    }

    /// A folder that holds a repository is put back around it, whatever is asked of the files there; what is
    /// a repository, or in one, is not; nor is a folder of one's choice where the files would go over it.
    #[test]
    fn no_restore_goes_over_a_repository() {
        let shown = |path: &Path| path.to_string_lossy().into_owned();
        let dir = tempfile::tempdir().unwrap();
        let srv = std::fs::canonicalize(dir.path()).unwrap().join("srv");
        let (own, other) = (srv.join("backups/own"), srv.join("backups/[other]"));
        for folder in [&own, &other, &srv.join("docs")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let roots = roots(&[&srv], &[]);
        let plan = plan_of(&[&shown(&srv)]);
        let held = [shown(&own), shown(&other)];
        let ask = |data: Value| {
            let mut whole = json!({"snapshot": "latest", "into": "in_place"});
            whole.as_object_mut().unwrap().extend(data.as_object().unwrap().clone());
            runs(&request(&whole), Some(&plan), &roots, &held, false)
        };
        for existing in ["keep", "newer", "replace", "rollback"] {
            let run = ask(json!({"paths": [srv], "existing": existing})).unwrap().remove(0);
            assert_eq!((run.target.as_str(), run.subfolder.as_str()), (&*shown(&srv), &*shown(&srv)));
            assert!(run.includes.is_empty() && run.delete == (existing == "rollback"));
            assert_eq!(run.excludes, ["/backups/\\[other\\]", "/backups/own"], "{existing}");
            assert_eq!(run.apart, [shown(&other), shown(&own)]);
        }
        // Nor is it deleted with a folder that the snapshot does not hold.
        let run = ask(json!({"paths": [srv], "existing": "rollback"})).unwrap().remove(0);
        let mut spared = Spared::of(&run, None).unwrap();
        spared.pass();
        for path in [own.join("config"), own.clone(), srv.join("backups")] {
            spared.line(&json!({"message_type": "verbose_status", "action": "deleted", "item": path}));
        }
        assert_eq!(spared.paths(), [shown(&srv.join("backups"))]);
        // Beside it nothing changes.
        let run = ask(json!({"paths": [srv.join("docs")], "existing": "replace"}))
            .unwrap()
            .remove(0);
        assert!(run.excludes.is_empty() && run.apart.is_empty() && run.includes == ["/docs"]);
        for path in [&own, &own.join("data/ab"), &other] {
            let refused = ask(json!({"paths": [path], "existing": "keep"})).unwrap_err();
            assert_eq!((refused.code, refused.path), ("restore_over_repository", shown(path)));
        }
        // Into a folder: refused where the files land on it, around it or in it.
        let into = |paths: Value, folder: &Path| {
            let data = json!({"paths": paths, "into": "folder", "folder": folder, "existing": "keep", "full_paths": false});
            ask(data).map(|_| ()).map_err(|err| err.code)
        };
        let over = Err("restore_over_repository");
        assert_eq!(into(json!(["/old/backups"]), &srv), over);
        assert_eq!(into(json!(["/old/a"]), &own), over);
        assert_eq!(into(json!(["/"]), &srv), over);
        assert_eq!(into(json!(["/old/docs"]), &srv), Ok(()));
        assert_eq!(into(json!(["/old/backups"]), &srv.join("docs")), Ok(()));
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
        let full = runs(
            &ask(json!({"paths": ["/srv/docs/a", "/srv/docs/b"]})),
            None,
            &roots,
            &[],
            false,
        )
        .unwrap();
        assert_eq!(full[0].subfolder, "");
        assert_eq!(full[0].includes, ["/srv/docs/a", "/srv/docs/b"]);
        assert_eq!(full[0].overwrite, None);
        assert!(!new.join("r1").exists(), "a preview makes nothing");
        // Straight into the folder: from the folder the paths share.
        let short = runs(
            &ask(json!({"paths": ["/srv/docs/a", "/srv/docs/b"], "full_paths": false})),
            None,
            &roots,
            &[],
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
            &[],
            false,
        )
        .unwrap();
        assert_eq!((apart[0].subfolder.as_str(), apart[0].includes.len()), ("", 2));
        let top = runs(
            &ask(json!({"paths": ["/srv"], "full_paths": false})),
            None,
            &roots,
            &[],
            false,
        )
        .unwrap();
        assert_eq!((top[0].subfolder.as_str(), &top[0].includes), ("", &vec!["/srv".to_string()]));
        let whole = runs(&ask(json!({"paths": ["/"], "full_paths": false})), None, &roots, &[], false).unwrap();
        assert!(whole[0].subfolder.is_empty() && whole[0].includes.is_empty());
        // A name that is not UTF-8 is asked for as it was shown, from the folder above that has one.
        let shown = json!({"paths": ["/srv/caf\u{fffd}/a.txt", "/srv/caf\u{fffd}/b\u{fffd}.txt"], "full_paths": false});
        let told = runs(&ask(shown), None, &roots, &[], false).unwrap();
        assert_eq!(told[0].subfolder, "/srv");
        assert_eq!(told[0].includes, ["/caf[\u{fffd}]/a.txt", "/caf[\u{fffd}]/b[\u{fffd}].txt"]);
        assert_eq!(
            (told_above("/a\u{fffd}/b"), told_above("/a/b"), told_above("/")),
            ("/", "/a/b", "/")
        );
        // An include is a pattern: a name with pattern characters is told as itself.
        let pattern = runs(&ask(json!({"paths": ["/srv/a[1]*"]})), None, &roots, &[], false).unwrap();
        assert_eq!(pattern[0].includes, ["/srv/a\\[1\\]\\*"]);
        // The restore itself makes the folder, once.
        let made = runs(&ask(json!({"paths": ["/srv"]})), None, &roots, &[], true).unwrap();
        assert_eq!(made[0].target, new.join("r1").to_string_lossy());
        assert!(new.join("r1").is_dir());
        assert_eq!(
            runs(&ask(json!({"paths": ["/srv"]})), None, &roots, &[], true)
                .unwrap_err()
                .code,
            "restore_exists"
        );
        assert_eq!(
            runs(&ask(json!({"paths": ["/srv"]})), None, &roots, &[], false)
                .unwrap_err()
                .code,
            "restore_exists"
        );
        // A folder chosen: inside RESTORE_INPLACE_ROOTS only, made when missing, never through a link.
        let into = |folder: &Path, make: bool| {
            let data = json!({"snapshot": "latest", "paths": ["/srv/docs/a"], "into": "folder", "folder": folder, "existing": "replace", "full_paths": false});
            runs(&request(&data), None, &roots, &[], make)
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
            runs(&request(&data), None, &unset, &[], true).unwrap_err().code,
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
            runs(&request(&data), Some(&plan), &roots, &[], true)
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
            runs(&request(&data), Some(&wider), &roots, &[], true).unwrap_err().code,
            "restore_outside_inplace"
        );
        assert_eq!(
            ask(vec![shown(&docs.join("a/n[1].txt"))], "keep").unwrap()[0].includes,
            ["/n\\[1\\].txt"]
        );
        // No plan, a database's plan, a plan that backs up a storage, no root set.
        let data = json!({"snapshot": "abcd1234", "paths": [docs.join("a")], "into": "in_place"});
        assert_eq!(
            runs(&request(&data), None, &roots, &[], true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        let mut dump = plan.clone();
        dump.database = Database {
            kind: "postgres".into(),
            ..Database::default()
        };
        assert_eq!(
            runs(&request(&data), Some(&dump), &roots, &[], true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        let mut remote = plan.clone();
        remote.source = "ssss0000".into();
        assert_eq!(
            runs(&request(&data), Some(&remote), &roots, &[], true).unwrap_err().code,
            "restore_in_place_unsupported"
        );
        assert_eq!(
            runs(&request(&data), Some(&plan), &Roots::default(), &[], true)
                .unwrap_err()
                .code,
            "restore_inplace_unset"
        );
    }

    /// A pattern of a plan that must be a sound one.
    fn pattern(text: &str) -> Pattern {
        Pattern::parse(text, false).unwrap()
    }

    #[test]
    fn patterns_are_read_as_restic_reads_them() {
        // One name: * ? classes and escapes, as Go's filepath.Match.
        let name = |part: &str, name: &str| pattern(part).matches(&format!("/{name}"));
        assert!(name("*.tmp", "a.tmp") && name("*.tmp", ".tmp") && !name("*.tmp", "a.tmp2"));
        assert!(name("a?c", "abc") && !name("a?c", "ac") && !name("a?c", "abbc"));
        assert!(name("[a-c]x", "bx") && !name("[a-c]x", "dx") && name("[^a-c]x", "dx") && !name("[^a-c]x", "ax"));
        assert!(name("a\\*b", "a*b") && !name("a\\*b", "axb") && name("[\\]]", "]"));
        assert!(name("*a*b*", "xxaxxbxx") && !name("*a*b*", "xxbxxaxx") && name("*", "anything"));
        // What restic refuses, or what only restic can follow.
        for bad in ["[a", "a\\", "[]", "[a-]", "!keep"] {
            assert!(Pattern::parse(bad, false).is_none(), "{bad}");
        }
        // From any folder, or from the top; and whatever is inside a match.
        assert!(pattern("cache").matches("/srv/docs/cache") && pattern("cache").matches("/srv/cache/a/b"));
        assert!(!pattern("cache").matches("/srv/docs/cached"));
        assert!(pattern("/srv/cache").matches("/srv/cache/a") && !pattern("/srv/cache").matches("/x/srv/cache"));
        assert!(pattern("docs/cache").matches("/srv/docs/cache/x") && !pattern("docs/cache").matches("/srv/docs/a/cache"));
        // "**": any number of folders, none included.
        let trash = pattern("**/.local/share/Trash");
        assert!(trash.matches("/home/a/.local/share/Trash/files/x") && !trash.matches("/home/a/.local/share/keep"));
        let deep = pattern("/srv/**/tmp");
        assert!(deep.matches("/srv/tmp") && deep.matches("/srv/a/b/tmp/x") && !deep.matches("/var/srv/a/tmp"));
        // Many "*" against a name full of look-alikes, many "**" down a deep path: no wait.
        assert!(!name(&"*a".repeat(40), &"a".repeat(39)) && name(&"*a".repeat(40), &"a".repeat(250)));
        let stars = pattern(&format!("{}x", "**/".repeat(40)));
        assert!(!stars.matches(&"/a".repeat(400)) && stars.matches(&format!("{}/x/y", "/a".repeat(400))));
        // Any case.
        let thumbs = Pattern::parse("*/THUMBS.db", true).unwrap();
        assert!(thumbs.matches("/a/Thumbs.DB") && !pattern("*/THUMBS.db").matches("/a/Thumbs.DB"));
    }

    /// A run goes through the folders on the way to what it takes, and those in it; of one that takes all, through each in the
    /// folder that it starts from, and not through that one.
    #[test]
    fn the_folders_that_a_run_goes_through() {
        let run = |includes: &[&str]| Run {
            target: "/mnt/back".into(),
            includes: includes.iter().map(|path| literal(path)).collect(),
            ..Run::default()
        };
        let some = run(&["/srv/[a]", "/home/b"]);
        for (folder, all, passed) in [
            ("/mnt/back", false, false),
            ("/mnt/back/srv", true, true),
            ("/mnt/back/srv/[a]", true, true),
            ("/mnt/back/srv/[a]/in it", true, true),
            ("/mnt/back/srv/[a]b", true, false),
            ("/mnt/back/srv/a", true, false),
            ("/mnt/back/home/c", true, false),
            ("/mnt/backup/home", false, false),
            ("/home", false, false),
        ] {
            assert_eq!(
                (run(&[]).goes_through(folder), some.goes_through(folder)),
                (all, passed),
                "{folder}"
            );
        }
    }

    /// A folder that restic starts from, rolled back or a root itself, is asked for by itself after the rest: with its name as
    /// it is, from the one above it. Not where what is there stays, nor for what is given its own by the folder above already.
    #[test]
    fn a_folder_that_restic_starts_from_is_asked_for_by_itself() {
        let request = |existing: &str, into: &str| {
            let data =
                json!({"snapshot": "latest", "paths": ["/srv/a [1]"], "into": into, "folder": "/srv/x", "existing": existing});
            Request::parse(&data).unwrap()
        };
        let from = |target: &str, includes: &[&str]| Run {
            target: target.into(),
            subfolder: target.into(),
            includes: includes.iter().map(ToString::to_string).collect(),
            overwrite: Some("always"),
            ..Run::default()
        };
        let runs = [
            from("/srv/a [1]", &[]),
            from("/srv", &["/b"]),
            from("/data", &[]),
            from("/", &[]),
        ];
        let told: Vec<_> = themselves(&request("rollback", "in_place"), &runs)
            .into_iter()
            .map(|run| (run.target, run.subfolder, run.includes, run.overwrite, run.delete))
            .collect();
        let of = |target: &str, subfolder: &str, name: &str| {
            let includes = vec![name.to_string(), format!("!{name}/*")];
            (target.to_string(), subfolder.to_string(), includes, Some("always"), false)
        };
        assert_eq!(told, [of("/srv", "/srv", "/a \\[1\\]"), of("/", "", "/data")]);
        assert_eq!(themselves(&request("replace", "in_place"), &runs).len(), 2);
        for (existing, into) in [("keep", "in_place"), ("newer", "in_place"), ("replace", "folder")] {
            assert_eq!(themselves(&request(existing, into), &runs), [], "{existing}, {into}");
        }
    }

    /// What restic refuses a whole backup for, and what looks like it and is none: a class with all that it needs, a
    /// character that is said as it is, a pattern that takes back what another left out.
    #[test]
    fn what_restic_cannot_read_is_known() {
        for good in [
            "*.tmp",
            "**/node_modules",
            "/srv/[2024] Photos",
            "[^a-c]*",
            "a]",
            "[\\]]",
            "\\[x",
            "!*.log",
            "!",
        ] {
            assert!(readable(good), "{good}");
        }
        for bad in [
            "photos[2024",
            "/srv/[/x",
            "a/[]",
            "[a-]",
            "[^]",
            "*.txt[",
            "x[a]*[",
            "a\\",
            "a\\/b",
            "!b[",
            "[a/b]",
        ] {
            assert!(!readable(bad), "{bad}");
        }
    }

    #[test]
    fn a_pattern_is_told_again_from_the_folder_rolled_back() {
        let inside = |text: &str, folder: &str| pattern(text).inside(folder);
        let told = |list: &[&str]| Some(list.iter().map(|p| (*p).to_string()).collect::<Vec<_>>());
        // From the top: cut to the folder, or nothing to say there.
        assert_eq!(inside("/srv/docs/cache", "/srv/docs"), told(&["/cache"]));
        assert_eq!(inside("/srv/*/cache/x", "/srv/docs"), told(&["/cache/x"]));
        assert_eq!(inside("/elsewhere/x", "/srv/docs"), told(&[]));
        assert_eq!(inside("/srv/**/tmp", "/srv/docs"), told(&["/**/tmp"]));
        assert_eq!(inside("/**/docs/c*", "/srv/docs"), told(&["/**/docs/c*", "/c*"]));
        // From any folder: as it is, and from the folder when it starts above it.
        assert_eq!(inside("*.tmp", "/srv/docs"), told(&["*.tmp"]));
        assert_eq!(
            inside("**/.local/share/Trash", "/home/a/.local/share"),
            told(&["**/.local/share/Trash", "/Trash"])
        );
        assert_eq!(
            inside(".local/share/Trash", "/home/a/.local"),
            told(&[".local/share/Trash", "/share/Trash"])
        );
        assert_eq!(inside("docs/cache", "/srv/docs"), told(&["docs/cache", "/cache"]));
        // The folder itself left out, or one above it, or all it holds: nothing to go back to.
        for (text, folder) in [
            ("/srv/docs", "/srv/docs"),
            ("/srv", "/srv/docs"),
            ("docs", "/srv/docs/a"),
            ("**/.cache", "/home/a/.cache/x"),
            ("/srv/docs/**", "/srv/docs"),
            (".*", "/home/a/.config"),
        ] {
            assert_eq!(inside(text, folder), None, "{text} in {folder}");
        }
    }

    #[test]
    fn what_the_backups_leave_out_is_spared_with_the_folder_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        let shown = |path: &Path| path.to_string_lossy().into_owned();
        std::fs::create_dir_all(docs.join("new/sub")).unwrap();
        std::fs::create_dir_all(docs.join("new2")).unwrap();
        std::fs::create_dir_all(docs.join("fresh/build")).unwrap();
        std::fs::write(
            docs.join("fresh/build/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        std::fs::write(docs.join("new2/big.iso"), vec![0u8; 3000]).unwrap();
        let roots = roots(&[&docs], &[]);
        let mut plan = plan_of(&[&shown(&docs)]);
        plan.excludes = vec!["*.tmp".into()];
        plan.exclude_larger_than = "2K".into();
        let data = json!({"snapshot": "abcd1234", "paths": [docs], "into": "in_place", "existing": "rollback"});
        let run = runs(&request(&data), Some(&plan), &roots, &[], true).unwrap().remove(0);
        assert_eq!(
            run.deletions_args("abcd1234", "pppp0000")[..5],
            ["restore", "--json", "--sparse", "--dry-run", "-vv"]
        );
        assert!(
            run.deletions_args("abcd1234", "pppp0000")
                .contains(&"--overwrite=never".to_string())
        );
        let mut spared = Spared::of(&run, None).unwrap();
        let deleted = |spared: &mut Spared, inner: &str| {
            spared.line(&json!({"message_type": "verbose_status", "action": "deleted", "item": shown(&docs.join(inner))}));
        };
        // As restic lists them: what a folder holds, then the folder.
        spared.pass();
        for inner in [
            "old.txt",
            "new/sub/deep.tmp",
            "new/sub",
            "new/file.txt",
            "new",
            "new2/big.iso",
            "new2",
            "fresh/build/CACHEDIR.TAG",
            "fresh/build/object.o",
            "fresh/build",
            "fresh",
            "gone/a.txt",
            "gone",
        ] {
            deleted(&mut spared, inner);
        }
        spared.line(&json!({"message_type": "verbose_status", "action": "deleted", "item": "/elsewhere/x.tmp"}));
        spared.line(&json!({"message_type": "verbose_status", "action": "updated", "item": "/a.tmp"}));
        assert!(spared.grew());
        // Each folder once: the one restic would delete with something left out inside.
        let kept: Vec<String> = ["fresh", "new", "new2"].iter().map(|n| shown(&docs.join(n))).collect();
        assert_eq!(spared.paths(), kept);
        assert_eq!(spared.excludes(), ["/fresh", "/new", "/new2"]);
        // Told so, restic lists none of them again: nothing more to keep.
        spared.pass();
        deleted(&mut spared, "old.txt");
        assert!(!spared.grew());
        // One it still lists is one it did not follow: said, so the rollback stops.
        spared.pass();
        deleted(&mut spared, "new");
        assert!(spared.grew());
        // A plan that leaves nothing out, or a run that deletes nothing: nothing to ask.
        plan.excludes.clear();
        plan.exclude_larger_than = String::new();
        plan.exclude_caches = false;
        let plain = runs(&request(&data), Some(&plan), &roots, &[], true).unwrap().remove(0);
        assert!(Spared::of(&plain, None).is_none() && Spared::of(&Run::default(), Some(Names::default())).is_none());
        // On a disk that takes names for one, what the snapshot has with other capital letters is no other file.
        let mut names = Names::default();
        for inner in ["a", "a/Sub", "a/Sub/one.txt", "a/Note.txt"] {
            names.add(&shown(&docs.join(inner)));
        }
        let mut spared = Spared::of(&plain, Some(names)).unwrap();
        spared.pass();
        for inner in ["a/new.txt", "a/note.txt", "a/sub/one.txt", "a/sub/new.txt", "a/sub", "gone"] {
            deleted(&mut spared, inner);
        }
        assert_eq!(spared.excludes(), ["/a/note.txt", "/a/sub"]);
        assert!(spared.paths().iter().all(|path| spared.is_named(path)));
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
            runs(&request(&data), Some(plan), &roots, &[], true)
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
            |p: &mut Plan| p.excludes.push("build[".into()),
            |p: &mut Plan| p.iexcludes.push("thumbs\\".into()),
        ] {
            let mut other = plan.clone();
            change(&mut other);
            assert_eq!(ask(&other, &docs.join("a")).unwrap_err().code, "restore_rollback_filters");
        }
        // One over several folders is told again from the folder, however it reaches it.
        let mut wide = plan.clone();
        wide.excludes = vec!["**/docs/a/deep/Trash".into(), "/**/a/c*".into(), "a/*/logs".into()];
        wide.iexcludes = vec!["**/DOCS/A/thumbs".into()];
        let told = &ask(&wide, &docs.join("a")).unwrap()[0];
        assert_eq!(
            told.excludes,
            [
                "**/docs/a/deep/Trash",
                "/deep/Trash",
                "/**/a/c*",
                "/c*",
                "a/*/logs",
                "/*/logs"
            ]
        );
        assert_eq!(told.iexcludes, ["**/DOCS/A/thumbs", "/thumbs"]);
        // A folder inside one the plan leaves out: no backup holds it.
        let mut inner = plan.clone();
        inner.excludes.push("**/docs/a".into());
        assert_eq!(
            ask(&inner, &docs.join("a/build [1]")).unwrap_err().code,
            "restore_rollback_filters"
        );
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
            rollback_of(&shown(&docs), &one, &mountinfo, Vec::new()).unwrap().excludes,
            ["*.tmp", "/a/cache", "/a/mnt"]
        );
        assert_eq!(
            rollback_of(&shown(&docs), &plan, &mountinfo, Vec::new()).unwrap().excludes,
            ["*.tmp", "/a/cache"]
        );
        // Nor did any read what the system makes up: of a folder of that there is nothing to go back to.
        let mountinfo = format!("{mountinfo}39 36 0:5 / {0}/a/proc rw - proc proc rw\n", shown(&docs));
        for (plan, mounted) in [(&plan, &["/a/proc"][..]), (&one, &["/a/mnt", "/a/proc"])] {
            let run = rollback_of(&shown(&docs), plan, &mountinfo, Vec::new()).unwrap();
            assert_eq!(run.excludes, [&["*.tmp", "/a/cache"], mounted].concat());
            for made_up in ["a/proc", "a/proc/sys"] {
                let refused = rollback_of(&shown(&docs.join(made_up)), plan, &mountinfo, Vec::new());
                assert_eq!(refused.unwrap_err().code, "restore_rollback_filters", "{made_up}");
            }
        }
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
        assert_eq!(literal("/a[1]/b*?\\c"), "/a\\[1\\]/b\\*\\?\\\\c");
        assert_eq!(size_limit("512"), Some(512));
        assert_eq!(size_limit("2K"), Some(2048));
        assert_eq!(size_limit("1G"), Some(1 << 30));
        assert_eq!(size_limit("999999999999T"), None);
        assert_eq!(size_limit(""), None);
    }
}
