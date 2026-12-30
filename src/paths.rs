//! Checks of the host's paths at run time, as root: real paths within the roots, the hooks, restore targets.
//!
//! A restore has three kinds of target (restoring.rs): a new folder of RESTORE_ROOTS
//! (restore_target), a folder chosen in RESTORE_INPLACE_ROOTS (restore_folder), and the
//! place the files were in, which starts from the folder above them (folder_above).
//!
//! config.rs checks paths as written. Here, right before restic or a hook runs, the real path
//! counts (links followed): a link placed inside a root must not lead a backup to /etc or a
//! restore over /root. All blocking: call them with `spawn_blocking`.
//!
//! The local copies of the plans that back up a storage live in STAGING_DIR, one folder per
//! plan named by its ID, root's, mode 0700. rclone deletes inside a copy what the remote no
//! longer has, so a copy is only ever a real folder of its own: never a link, never a path
//! the page chose. STAGING_DIR gets a marker file (STAGING_MARK) when quickrest first uses it,
//! empty: a STAGING_DIR set by mistake to a folder holding other things (/srv, /home) is
//! refused, and nothing in it is ever removed.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config::{HOOK_NAME, clean_path, within};
use crate::text;

/// A restore folder's name is at most this long.
const RESTORE_FOLDER_MAX: usize = 64;
/// The folders a page may list in the path picker, at most.
const BROWSE_LIMIT: usize = 2000;
/// The folders and files a rollback is told to leave alone, found on the disk, at most.
const LEFT_OUT_MAX: usize = 5000;
/// The file that marks STAGING_DIR as quickrest's.
const STAGING_MARK: &str = ".quickrest-staging";

// ---------------------------
//   PathError
// ---------------------------
/// A path that may not be used; code is error.<code> of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError {
    /// The page's code.
    pub code: &'static str,
    /// The path, for the log.
    pub path: String,
}

// ---------------------------
//   PathError impl
// ---------------------------
impl PathError {
    /// An error about path.
    pub(crate) fn new(code: &'static str, path: &str) -> Self {
        Self {
            code,
            path: path.to_string(),
        }
    }
}

// ---------------------------
//   PathError Display
// ---------------------------
impl std::fmt::Display for PathError {
    /// The code and the path.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.path)
    }
}

// ---------------------------
//   staging_copy
// ---------------------------
/// The local copy of plan_id in staging (made, mode 0700): a real folder, never a link.
pub fn staging_copy(staging: &Path, plan_id: &str) -> Result<PathBuf, PathError> {
    let shown = staging.to_string_lossy();
    if plan_id.is_empty() || !plan_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(PathError::new("staging_invalid", plan_id));
    }
    let real_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if !real_folder(staging) {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(staging)
            .map_err(|_| PathError::new("staging_invalid", &shown))?;
        if !real_folder(staging) {
            return Err(PathError::new("staging_invalid", &shown));
        }
    }
    let mark = staging.join(STAGING_MARK);
    if fs::symlink_metadata(&mark).is_err() {
        if !folder_is_empty(staging) {
            return Err(PathError::new("staging_not_empty", &shown));
        }
        fs::write(&mark, "The local copies of QuickRest: do not put anything else here.\n")
            .map_err(|_| PathError::new("staging_invalid", &shown))?;
    }
    let copy = staging.join(plan_id);
    match fs::symlink_metadata(&copy) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(PathError::new("staging_invalid", &copy.to_string_lossy())),
        Err(_) => DirBuilder::new()
            .mode(0o700)
            .create(&copy)
            .map_err(|_| PathError::new("staging_invalid", &copy.to_string_lossy()))?,
    }
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700))
        .map_err(|_| PathError::new("staging_invalid", &copy.to_string_lossy()))?;
    Ok(copy)
}

// ---------------------------
//   folder_is_empty
// ---------------------------
/// Whether a folder holds nothing (or cannot be read).
pub fn folder_is_empty(path: &Path) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(path);
    fs::read_dir(path).map_or(true, |mut entries| entries.next().is_none())
}

// ---------------------------
//   tidy_staging
// ---------------------------
/// Remove from staging the copy of each plan not in keep (gone, or back to folders of this
/// machine), and the copy of drop; only folders named like a plan ID are touched. The names removed.
pub fn tidy_staging(staging: &Path, keep: &[String], drop: Option<&str>) -> Vec<String> {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(staging);
    if fs::symlink_metadata(staging.join(STAGING_MARK)).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(staging) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let plan_like = name.len() == 8 && name.chars().all(|c| c.is_ascii_alphanumeric());
        if !plan_like || (keep.contains(&name) && drop != Some(name.as_str())) {
            continue;
        }
        // remove_dir_all never follows a link inside the folder; a link in place of it is only unlinked.
        let gone = match entry.file_type() {
            Ok(kind) if kind.is_dir() => fs::remove_dir_all(entry.path()).is_ok(),
            Ok(_) => fs::remove_file(entry.path()).is_ok(),
            Err(_) => false,
        };
        if gone {
            removed.push(name);
        }
    }
    removed.sort();
    removed
}

// ---------------------------
//   realpath
// ---------------------------
/// The real path of path: links followed for the part that exists, the missing rest as written.
pub fn realpath(path: &Path) -> PathBuf {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(path);
    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(real) = fs::canonicalize(&current) {
            return missing.iter().rev().fold(real, |acc: PathBuf, part| acc.join(part));
        }
        match (current.file_name().map(std::ffi::OsStr::to_os_string), current.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name);
                current = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

// ---------------------------
//   real_within
// ---------------------------
/// Whether the real path of path is inside one of the real roots.
///
/// The other roots are not looked into, unless a link leads from this one to who knows where: one of them may be on a
/// share whose server is off, where nobody ever answers (alive.rs), and that is no reason for a folder of this machine
/// to wait.
pub fn real_within(path: &str, roots: &[String]) -> bool {
    let real = realpath(Path::new(path)).to_string_lossy().into_owned();
    // All that a real path begins with is real too: inside a root as that is written it is inside of it.
    if within(&real, roots) {
        return true;
    }
    // The root is a link itself, or is behind one: that in which the path is written first.
    let its = |root: &&String| within(path, std::slice::from_ref(*root));
    let (own, others): (Vec<&String>, Vec<&String>) = roots.iter().partition(its);
    own.into_iter().chain(others).any(|root| {
        let root = realpath(Path::new(root)).to_string_lossy().into_owned();
        within(&real, &[root])
    })
}

// ---------------------------
//   check_sources
// ---------------------------
/// The paths of a plan that may be read now; an error for one outside the roots.
///
/// A path that does not exist is left out (restic would fail the whole backup on it); the
/// caller reports them. None existing is an error.
pub fn check_sources(paths: &[String], roots: &[String]) -> Result<Vec<String>, PathError> {
    if roots.is_empty() {
        return Err(PathError::new("backup_roots_unset", ""));
    }
    let mut present = Vec::new();
    for path in paths {
        if clean_path(path).as_deref() != Some(path.as_str()) || !within(path, roots) {
            return Err(PathError::new("path_outside_roots", path));
        }
        // Written inside them, and not there: a link leads out, and nobody would see why.
        if !real_within(path, roots) {
            let leads = realpath(Path::new(path));
            let shown = format!("{path} → {}", leads.display());
            return Err(PathError::new("path_outside_roots", &shown));
        }
        if !nothing_at(path) {
            present.push(path.clone());
        }
    }
    if present.is_empty() {
        return Err(PathError::new("paths_missing", ""));
    }
    Ok(present)
}

/// Whether a path leads to a folder that is there.
pub fn is_folder(path: &str) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(Path::new(path));
    Path::new(path).is_dir()
}

/// Whether nothing is at a path, not even a link that leads nowhere.
pub fn nothing_at(path: &str) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits_at(Path::new(path));
    fs::symlink_metadata(path).is_err()
}

// ---------------------------
//   links_alone
// ---------------------------
/// Of what a plan backs up, what is a link to something that nothing else of the plan holds: each
/// with where it leads, as far as it does. restic saves a link as a link: a backup of one goes
/// well, and has nothing of the folder that was meant.
pub fn links_alone(paths: &[String]) -> Vec<(String, String)> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let is_link = |path: &&String| fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink());
    let (links, others): (Vec<&String>, Vec<&String>) = paths.iter().partition(is_link);
    let held: Vec<String> = others.into_iter().map(|path| text(&realpath(Path::new(path)))).collect();
    let target = |path: &String| {
        let path = Path::new(path);
        #[cfg(test)]
        crate::alive::tests::nobody_waits(path);
        // One that leads nowhere says at least what is missing.
        fs::canonicalize(path).map_or_else(
            |_| {
                let named = fs::read_link(path).unwrap_or_default();
                text(&path.parent().map_or_else(|| named.clone(), |folder| folder.join(&named)))
            },
            |real| text(&real),
        )
    };
    let all = links.into_iter().map(|path| (path.clone(), target(path)));
    all.filter(|(_, to)| !within(to, &held)).collect()
}

// ---------------------------
//   readable_source
// ---------------------------
/// Whether path is a regular file (not a link) inside the backup roots, as a real path: one a
/// restore test may read to compare with what restic gives back.
pub fn readable_source(path: &str, roots: &[String]) -> bool {
    clean_path(path).as_deref() == Some(path)
        && within(path, roots)
        && real_within(path, roots)
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

// ---------------------------
//   check_local_repo
// ---------------------------
/// For a local repository, check that its real path is inside REPO_ROOTS; other backends pass.
pub fn check_local_repo(url: &str, roots: &[String]) -> Result<(), PathError> {
    if !url.starts_with('/') {
        return Ok(());
    }
    if roots.is_empty() {
        return Err(PathError::new("repo_roots_unset", url));
    }
    if clean_path(url).as_deref() != Some(url) || !within(url, roots) || !real_within(url, roots) {
        return Err(PathError::new("repo_outside_roots", url));
    }
    Ok(())
}

// ---------------------------
//   list_hooks
// ---------------------------
/// The names of the programs in HOOKS_DIR that hook() accepts, sorted.
pub fn list_hooks(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| hook(folder, n).is_ok())
        .collect();
    names.sort();
    names
}

// ---------------------------
//   hook
// ---------------------------
/// The path of a hook program, after checking it may be run as root.
///
/// Hooks are placed by the administrator on the host: the page only picks one by name and
/// can never write one. The program and its folder must be root's and writable by root only,
/// the program a regular executable file (not a link), so no other user of the host can put
/// code there. When the core does not run as root (tests), the owner must be the current user.
pub fn hook(folder: &Path, name: &str) -> Result<PathBuf, PathError> {
    if !HOOK_NAME.is_match(name) {
        return Err(PathError::new("hook_unknown", name));
    }
    let path = folder.join(name);
    match trusted_program(&path) {
        Ok(()) => Ok(path),
        Err(ProgramFault::Missing) => Err(PathError::new("hook_unknown", name)),
        Err(ProgramFault::Unsafe) => Err(PathError::new("hook_unsafe", name)),
    }
}

// ---------------------------
//   ProgramFault
// ---------------------------
/// Why trusted_program refused a program.
#[derive(Debug, PartialEq, Eq)]
pub enum ProgramFault {
    /// Not there, or not a regular executable file in a folder.
    Missing,
    /// There, but another user could change it or its folder.
    Unsafe,
}

// ---------------------------
//   trusted_program
// ---------------------------
/// Check that the program at path may be run as root.
///
/// The program and its folder must be root's and writable by root only, the program a
/// regular executable file (not a link), so no other user of the host can put code there.
/// When the core does not run as root (tests, a container started as another user), they may be
/// the current user's too.
pub fn trusted_program(path: &Path) -> Result<(), ProgramFault> {
    let trusted = [0, nix::unistd::geteuid().as_raw()];
    let folder = path.parent().unwrap_or(Path::new("/"));
    let (Ok(folder_info), Ok(info)) = (fs::symlink_metadata(folder), fs::symlink_metadata(path)) else {
        return Err(ProgramFault::Missing);
    };
    for item in [&folder_info, &info] {
        if !trusted.contains(&item.uid()) || item.permissions().mode() & 0o022 != 0 {
            return Err(ProgramFault::Unsafe);
        }
    }
    if !folder_info.is_dir() || !info.is_file() || info.permissions().mode() & 0o100 == 0 {
        return Err(ProgramFault::Missing);
    }
    Ok(())
}

// ---------------------------
//   changed_by
// ---------------------------
/// Who besides owner can change what a folder with this owner, group and mode holds: ""
/// when nobody can. Another owner; a group other than root's that may write; everyone, but
/// in a folder with the sticky bit, where only its owner renames or removes what it made.
pub fn changed_by(uid: u32, gid: u32, mode: u32, owner: u32) -> String {
    let sticky = mode & 0o1000 != 0;
    if uid != owner {
        format!("uid {uid}")
    } else if mode & 0o002 != 0 && !sticky {
        "everyone".to_string()
    } else if mode & 0o020 != 0 && gid != 0 && !sticky {
        format!("group {gid}")
    } else {
        String::new()
    }
}

// ---------------------------
//   open_to_others
// ---------------------------
/// The folder of path, or above it, whose contents someone other than the core's user can
/// change, and who (changed_by): None when the whole way down from / is the core's alone.
///
/// The core writes a restore and a local repository as root. Whoever can rename a folder on
/// the way there can put a link in its place between the check of a path and the write, and
/// have root write somewhere else: a folder of RESTORE_ROOTS or REPO_ROOTS that another
/// user owns makes that user root. A path that is not there yet is not looked at.
pub fn open_to_others(path: &Path) -> Option<(PathBuf, String)> {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(path);
    let owner = nix::unistd::geteuid().as_raw();
    let real = fs::canonicalize(path).ok()?;
    real.ancestors().find_map(|folder| {
        let info = fs::metadata(folder).ok()?;
        let who = changed_by(info.uid(), info.gid(), info.permissions().mode(), owner);
        (!who.is_empty()).then(|| (folder.to_path_buf(), who))
    })
}

// ---------------------------
//   restore_name
// ---------------------------
/// Whether name can be the new folder of a restore: one printable name, not a path, no "."
/// or "..". Asked when the restore is queued (to refuse it at once) and again when it runs.
#[must_use]
pub fn restore_name(name: &str) -> bool {
    !(name.is_empty()
        || name.chars().count() > RESTORE_FOLDER_MAX
        || name == "."
        || name == ".."
        || name.contains('/')
        || !text::printable(name))
}

// ---------------------------
//   restore_target
// ---------------------------
/// Make the new, empty folder a restore writes into: root/name, root one of RESTORE_ROOTS.
///
/// Never an existing folder, so a restore never writes over a file; the folder is made by
/// mkdir (fails if the name exists, a link too) and checked again after, so a link swapped in
/// meanwhile is caught. The root itself must not be a link that leaves the roots.
pub fn restore_target(root: &str, name: &str, roots: &[String]) -> Result<PathBuf, PathError> {
    if roots.is_empty() {
        return Err(PathError::new("restore_roots_unset", ""));
    }
    if !roots.iter().any(|r| r == root) {
        return Err(PathError::new("restore_outside_roots", root));
    }
    if !restore_name(name) {
        return Err(PathError::new("restore_name_invalid", name));
    }
    if !real_within(root, roots) {
        return Err(PathError::new("restore_outside_roots", root));
    }
    let target = Path::new(root).join(name);
    let shown = target.to_string_lossy().into_owned();
    match DirBuilder::new().mode(0o700).create(&target) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Err(PathError::new("restore_exists", &shown)),
        Err(_) => return Err(PathError::new("restore_cannot_create", &shown)),
    }
    let is_dir = fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir());
    if !is_dir || !real_within(&shown, roots) {
        return Err(PathError::new("restore_outside_roots", &shown));
    }
    Ok(target)
}

// ---------------------------
//   real_folder
// ---------------------------
/// Whether path is a folder itself, not a link to one.
#[must_use]
pub fn real_folder(path: &str) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits_at(Path::new(path));
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

// ---------------------------
//   folder_above
// ---------------------------
/// The deepest folder above path (never path itself) that is there, is a folder itself and
/// is inside roots: where a restore of path may start from. None when even the root's own
/// folder is missing, or path is a root.
///
/// A link on the way down is passed over for the folder above it: restic then puts a real
/// folder in its place, and never writes through it.
#[must_use]
pub fn folder_above(path: &str, roots: &[String]) -> Option<String> {
    let mut current = Path::new(path).parent()?;
    loop {
        let shown = current.to_string_lossy();
        if !within(&shown, roots) {
            return None;
        }
        if real_folder(&shown) && real_within(&shown, roots) {
            return Some(shown.into_owned());
        }
        current = current.parent()?;
    }
}

// ---------------------------
//   restore_folder
// ---------------------------
/// The folder of RESTORE_INPLACE_ROOTS a restore writes into, over what it holds: one of
/// the roots or inside one, made (with the folders missing above it, root's, 0700) when
/// make is set and it is not there.
///
/// The part that exists must be real folders inside the roots; what is made is checked
/// again after, as restore_target does.
pub fn restore_folder(folder: &str, roots: &[String], make: bool) -> Result<PathBuf, PathError> {
    if roots.is_empty() {
        return Err(PathError::new("restore_inplace_unset", ""));
    }
    if clean_path(folder).as_deref() != Some(folder) || !text::printable(folder) {
        return Err(PathError::new("restore_folder_invalid", folder));
    }
    if !within(folder, roots) {
        return Err(PathError::new("restore_outside_inplace", folder));
    }
    match fs::symlink_metadata(folder) {
        Ok(found) if found.is_dir() => {}
        // A file, or a link: never followed.
        Ok(_) => return Err(PathError::new("restore_folder_invalid", folder)),
        Err(_) => {
            let Some(above) = folder_above(folder, roots) else {
                return Err(PathError::new("restore_outside_inplace", folder));
            };
            // The first name to make must be free: a link there (to a folder outside, or to
            // nothing yet) would be gone through, and the folders made at its other end.
            let first = folder[above.len()..]
                .split('/')
                .find(|part| !part.is_empty())
                .unwrap_or_default();
            if fs::symlink_metadata(Path::new(&above).join(first)).is_ok() {
                return Err(PathError::new("restore_outside_inplace", folder));
            }
            if make && DirBuilder::new().recursive(true).mode(0o700).create(folder).is_err() {
                return Err(PathError::new("restore_cannot_create", folder));
            }
        }
    }
    let there = real_folder(folder);
    if (make && !there) || (there && !real_within(folder, roots)) {
        return Err(PathError::new("restore_outside_inplace", folder));
    }
    Ok(PathBuf::from(folder))
}

// ---------------------------
//   set_aside
// ---------------------------
/// Rename the file at path to "<name>.before-restore-<stamp>" beside it, so a restore in
/// place keeps the version it replaces: the new name, or None when there is no file there
/// (nothing, a folder, a link: left as they are). Never over a file with that name, and
/// only in a folder that is really inside roots: a file reached through a link that leaves
/// them is not touched.
pub fn set_aside(path: &str, stamp: &str, roots: &[String]) -> Result<Option<String>, PathError> {
    let folder = Path::new(path).parent().map(|p| p.to_string_lossy().into_owned());
    let inside = folder.is_some_and(|f| within(&f, roots) && real_within(&f, roots));
    if !inside || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    let aside = format!("{path}.before-restore-{stamp}");
    rename_new(path, &aside).map_err(|_| PathError::new("restore_keep_failed", path))?;
    Ok(Some(aside))
}

// ---------------------------
//   put_back_aside
// ---------------------------
/// Undo set_aside after a restore that wrote nothing at path: the file kept as aside takes
/// its name again, never over a file that is there now. Whether it went back.
pub fn put_back_aside(aside: &str, path: &str) -> bool {
    rename_new(aside, path).is_ok()
}

// ---------------------------
//   rename_new
// ---------------------------
/// Rename from to to, never over something that is there (RENAME_NOREPLACE): one step of
/// the kernel, so nothing can take the name between a look and the rename. Asked of the
/// kernel itself (rustix), since the C library of the static builds (musl) has no call for
/// it in the nix crate.
fn rename_new(from: &str, to: &str) -> rustix::io::Result<()> {
    rustix::fs::renameat_with(rustix::fs::CWD, from, rustix::fs::CWD, to, rustix::fs::RenameFlags::NOREPLACE)
}

// ---------------------------
//   free_space
// ---------------------------
/// The bytes free for root's files on the filesystem of path, or of the folder above when
/// path is not there yet; None when it cannot be told.
#[must_use]
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(path);
    let there = path.ancestors().find(|p| p.exists())?;
    let stat = nix::sys::statvfs::statvfs(there).ok()?;
    Some(stat.blocks_free().saturating_mul(stat.fragment_size()))
}

// ---------------------------
//   read_only
// ---------------------------
/// Whether path is on a filesystem that cannot be written (a read-only mount, or what the
/// service's sandbox closes, such as /etc and /usr under the packaged unit): a restore over
/// files there can only fail. False when it cannot be told.
#[must_use]
pub fn read_only(path: &Path) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(path);
    nix::sys::statvfs::statvfs(path).is_ok_and(|stat| stat.flags().contains(nix::sys::statvfs::FsFlags::ST_RDONLY))
}

// ---------------------------
//   left_out_on_disk
// ---------------------------
/// What is in folder now that a backup with these filters does not read: each folder marked
/// as a cache (a CACHEDIR.TAG with the standard's signature) when caches is set, and each
/// file larger than larger. From folder ("/a/b"), sorted; None past LEFT_OUT_MAX.
///
/// A rollback must leave these alone: they are not in the snapshot because they were left
/// out, not because they were not there. skip names folders not to go into (other
/// filesystems). Links are never followed.
#[must_use]
pub fn left_out_on_disk(folder: &str, caches: bool, larger: Option<u64>, skip: &[String]) -> Option<Vec<String>> {
    let top = Path::new(folder);
    let mut found = Vec::new();
    let mut waiting = vec![top.to_path_buf()];
    while let Some(current) = waiting.pop() {
        let Ok(entries) = fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            let inner = || format!("/{}", path.strip_prefix(top).unwrap_or(&path).to_string_lossy());
            if kind.is_dir() {
                if skip.iter().any(|s| Path::new(s) == path) {
                    continue;
                }
                if caches && cache_marked(&path) {
                    found.push(inner());
                } else {
                    waiting.push(path);
                }
            } else if kind.is_file() && larger.is_some_and(|limit| entry.metadata().is_ok_and(|m| m.len() > limit)) {
                found.push(inner());
            }
            if found.len() > LEFT_OUT_MAX {
                return None;
            }
        }
    }
    found.sort();
    Some(found)
}

// ---------------------------
//   cache_marked
// ---------------------------
/// Whether a folder holds a CACHEDIR.TAG file that starts with the signature of the Cache
/// Directory Tagging Standard: what restic's --exclude-caches looks for.
pub(crate) fn cache_marked(folder: &Path) -> bool {
    use std::io::Read as _;
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let tag = folder.join("CACHEDIR.TAG");
    if !fs::symlink_metadata(&tag).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut start = [0u8; SIGNATURE.len()];
    fs::File::open(&tag).is_ok_and(|mut file| file.read_exact(&mut start).is_ok() && start == SIGNATURE)
}

// ---------------------------
//   mounts_inside
// ---------------------------
/// The mount points inside folder (not folder itself), as mountinfo names them: what a
/// backup that stays on one filesystem never read.
#[must_use]
pub fn mounts_inside(folder: &str, mountinfo: &str) -> Vec<String> {
    let mut found: Vec<String> = crate::disks::mounts(mountinfo)
        .into_iter()
        .map(|m| m.point)
        .filter(|point| point != folder && Path::new(point).starts_with(folder))
        .collect();
    found.sort();
    found.dedup();
    found
}

// ---------------------------
//   restore_target_free
// ---------------------------
/// The folder restore_target would make, checked the same way and not made: for a preview.
pub fn restore_target_free(root: &str, name: &str, roots: &[String]) -> Result<PathBuf, PathError> {
    if roots.is_empty() {
        return Err(PathError::new("restore_roots_unset", ""));
    }
    if !roots.iter().any(|r| r == root) || !real_within(root, roots) {
        return Err(PathError::new("restore_outside_roots", root));
    }
    if !restore_name(name) {
        return Err(PathError::new("restore_name_invalid", name));
    }
    let target = Path::new(root).join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(PathError::new("restore_exists", &target.to_string_lossy()));
    }
    Ok(target)
}

// ---------------------------
//   folders_in
// ---------------------------
/// The folders in a folder of roots (or the roots themselves for ""), for the page's choice
/// of where to restore: names only, never a file. by_path is as in browse.
pub fn folders_in(path: &str, roots: &[String], by_path: impl Fn(&str) -> bool) -> Result<Value, PathError> {
    let mut found = browse(path, roots, by_path)?;
    if let Some(map) = found.as_object_mut() {
        map.remove("files");
    }
    Ok(found)
}

// ---------------------------
//   browse
// ---------------------------
/// What is in a folder inside BACKUP_ROOTS (or the roots themselves for ""), for the plan's
/// file browser: the names of its folders, and its files with their sizes. by_path says of a root
/// whether it is there without a look into it: one on a share, whose server may be off.
///
/// Never what is in a file. Folders and files together are at most BROWSE_LIMIT.
pub fn browse(path: &str, roots: &[String], by_path: impl Fn(&str) -> bool) -> Result<Value, PathError> {
    if path.is_empty() {
        let there = |root: &&String| by_path(root) || is_folder(root);
        let folders: Vec<&String> = roots.iter().filter(there).collect();
        return Ok(json!({"path": "", "folders": folders, "files": [], "truncated": false}));
    }
    let clean = clean_path(path)
        .filter(|c| within(c, roots) && real_within(c, roots))
        .ok_or_else(|| PathError::new("path_outside_roots", path))?;
    let entries = fs::read_dir(&clean).map_err(|_| PathError::new("path_unreadable", path))?;
    let mut folders = Vec::new();
    let mut files = Vec::new();
    let mut truncated = false;
    for entry in entries.flatten() {
        if folders.len() + files.len() >= BROWSE_LIMIT {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // A link is listed as a file, with where it leads: restic saves the link, not what is there.
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(name),
            Ok(kind) => {
                let to = kind.is_symlink().then(|| fs::read_link(entry.path()).unwrap_or_default());
                files.push((name, entry.metadata().map_or(0, |m| m.len()), to));
            }
            Err(_) => {}
        }
    }
    folders.sort();
    files.sort();
    let files: Vec<Value> = files
        .into_iter()
        .map(|(name, size, to)| match to {
            Some(to) => json!({"name": name, "size": size, "to": to.to_string_lossy()}),
            None => json!({"name": name, "size": size}),
        })
        .collect();
    Ok(json!({"path": clean, "folders": folders, "files": files, "truncated": truncated}))
}

// ---------------------------
//   list_folder
// ---------------------------
/// What is directly in path (clean, relative, "" for the top) of a local storage at location:
/// (name, is a folder), at most limit, sorted; true with them when there were more. The folder's
/// real path must be inside REPO_ROOTS.
pub fn list_folder(
    location: &str,
    path: &str,
    roots: &[String],
    limit: usize,
) -> Result<(Vec<(String, bool)>, bool), PathError> {
    let full = if path.is_empty() {
        location.trim_end_matches('/').to_string()
    } else {
        format!("{}/{path}", location.trim_end_matches('/'))
    };
    check_local_repo(&full, roots)?;
    let entries = fs::read_dir(&full).map_err(|_| PathError::new("path_unreadable", &full))?;
    let mut found = Vec::new();
    let mut more = false;
    for entry in entries.flatten() {
        if found.len() >= limit {
            more = true;
            break;
        }
        let folder = entry.file_type().is_ok_and(|t| t.is_dir());
        found.push((entry.file_name().to_string_lossy().into_owned(), folder));
    }
    found.sort();
    Ok((found, more))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A folder as a root list.
    fn roots_of(path: &Path) -> Vec<String> {
        vec![path.to_string_lossy().into_owned()]
    }

    #[test]
    fn folders_others_can_change() {
        // root's, written by root alone or sticky: nobody else. Another owner, a group, everyone.
        assert_eq!(changed_by(0, 0, 0o755, 0), "");
        assert_eq!(changed_by(0, 0, 0o775, 0), "");
        assert_eq!(changed_by(0, 0, 0o1777, 0), "");
        assert_eq!(changed_by(1000, 1000, 0o700, 0), "uid 1000");
        assert_eq!(changed_by(0, 100, 0o775, 0), "group 100");
        assert_eq!(changed_by(0, 0, 0o777, 0), "everyone");
        // On this machine: a folder made by the user who runs the tests is theirs; one they
        // open to everyone is found, with the folder named, and a missing one is not looked at.
        let dir = tempfile::tempdir().unwrap();
        let (closed, open) = (dir.path().join("closed"), dir.path().join("open"));
        for (folder, mode) in [(&closed, 0o700), (&open, 0o777)] {
            fs::create_dir(folder).unwrap();
            fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        }
        assert_eq!(
            open_to_others(&open),
            Some((fs::canonicalize(&open).unwrap(), "everyone".to_string()))
        );
        assert_ne!(open_to_others(&closed).map(|(folder, _)| folder), Some(closed.clone()));
        assert_eq!(open_to_others(&dir.path().join("missing")), None);
    }

    #[test]
    fn sources_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(root.join("docs")).unwrap();
        symlink("/etc", root.join("escape")).unwrap();
        let roots = roots_of(&root);
        let docs = root.join("docs").to_string_lossy().into_owned();
        let missing = root.join("missing").to_string_lossy().into_owned();
        assert_eq!(
            check_sources(&[docs.clone(), missing.clone()], &roots).unwrap(),
            vec![docs.clone()]
        );
        assert_eq!(check_sources(&[missing], &roots).unwrap_err().code, "paths_missing");
        let escape = root.join("escape").to_string_lossy().into_owned();
        let refused = check_sources(std::slice::from_ref(&escape), &roots).unwrap_err();
        assert_eq!(
            (refused.code, refused.path),
            ("path_outside_roots", format!("{escape} → /etc"))
        );
        assert_eq!(check_sources(&[docs], &[]).unwrap_err().code, "backup_roots_unset");
        assert_eq!(
            check_sources(&["/etc".to_string()], &roots).unwrap_err().code,
            "path_outside_roots"
        );
    }

    /// That a path is inside the roots is told without a look into those that it has nothing to do with: one of them may
    /// be on a share whose server is off (the test fails at the end of Silence when somebody looks there).
    #[test]
    fn a_root_that_does_not_answer_is_not_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let at = |name: &str| base.join(name).to_string_lossy().into_owned();
        for folder in ["nas/photos", "here/docs", "other/films"] {
            fs::create_dir_all(base.join(folder)).unwrap();
        }
        symlink("../other/films", base.join("here/films")).unwrap();
        symlink("here", base.join("linked")).unwrap();
        let _silence = crate::alive::tests::Silence::of(&base.join("nas"));
        let roots = ["nas", "nas/photos", "here", "other"].map(at);
        // Also over a link to another root, whatever the order that they are written in.
        for inside in ["here/docs", "here/films", "here/not/there"] {
            assert!(real_within(&at(inside), &roots), "{inside}");
        }
        // One that is a link itself is followed, and the others are not.
        assert!(real_within(&at("linked/docs"), &["nas", "linked"].map(at)));
    }

    /// What a plan names that is a link, with where it leads, unless the plan has that too.
    #[test]
    fn links_that_are_alone() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let at = |name: &str| base.join(name).to_string_lossy().into_owned();
        fs::create_dir_all(base.join("disk/films/new")).unwrap();
        fs::create_dir_all(base.join("docs")).unwrap();
        for (to, link) in [
            ("disk/films", "films"),
            ("films", "again"),
            ("away/music", "music"),
            ("disk/films/new", "docs/new"),
        ] {
            symlink(to, base.join(link)).unwrap();
        }
        symlink(at("disk/films/new"), base.join("latest")).unwrap();
        let of = |names: &[&str]| links_alone(&names.iter().map(|name| at(name)).collect::<Vec<_>>());
        assert_eq!(of(&["docs", "disk/films"]), [], "folders, one of them with a link in it");
        assert_eq!(of(&["docs", "films"]), [(at("films"), at("disk/films"))]);
        assert_eq!(
            of(&["again"]),
            [(at("again"), at("disk/films"))],
            "a link to a link, to its end"
        );
        assert_eq!(of(&["music"]), [(at("music"), at("away/music"))], "to nothing that is there");
        assert_eq!(of(&["films", "disk", "latest"]), [], "the plan has what they lead to");
        assert_eq!(of(&["films", "latest"]).len(), 2, "of two links, neither holds the other");
        assert_eq!(of(&["films/new"]), [], "a folder reached through a link is backed up");
        assert_eq!(of(&["gone"]), []);
    }

    #[test]
    fn local_storages_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_of(dir.path());
        fs::create_dir_all(dir.path().join("store/a/b")).unwrap();
        fs::write(dir.path().join("store/a/config"), "x").unwrap();
        symlink("/etc", dir.path().join("store/out")).unwrap();
        let location = dir.path().join("store").to_string_lossy().into_owned();
        let (found, more) = list_folder(&location, "a", &roots, 10).unwrap();
        assert_eq!(found, vec![("b".to_string(), true), ("config".to_string(), false)]);
        assert!(!more);
        assert!(list_folder(&location, "a", &roots, 1).unwrap().1);
        assert_eq!(
            list_folder(&location, "out", &roots, 10).unwrap_err().code,
            "repo_outside_roots"
        );
        assert_eq!(
            list_folder(&location, "missing", &roots, 10).unwrap_err().code,
            "path_unreadable"
        );
        assert_eq!(list_folder(&location, "", &[], 10).unwrap_err().code, "repo_roots_unset");
    }

    #[test]
    fn local_repositories() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_of(dir.path());
        let inside = dir.path().join("repo").to_string_lossy().into_owned();
        assert!(check_local_repo(&inside, &roots).is_ok());
        assert!(check_local_repo("sftp:host:/x", &[]).is_ok());
        assert_eq!(check_local_repo(&inside, &[]).unwrap_err().code, "repo_roots_unset");
        assert_eq!(check_local_repo("/elsewhere", &roots).unwrap_err().code, "repo_outside_roots");
        symlink("/", dir.path().join("up")).unwrap();
        let through = dir.path().join("up/tmp").to_string_lossy().into_owned();
        assert_eq!(check_local_repo(&through, &roots).unwrap_err().code, "repo_outside_roots");
    }

    /// A program of root's that root alone can change is as good for whoever the core runs as: in a container started
    /// as another user the engine of the image is root's.
    #[test]
    fn the_programs_of_root_are_trusted() {
        let roots = ["/usr/bin/bash", "/usr/bin/env", "/usr/bin/dash", "/usr/bin/busybox"];
        let is_one = |path: &&str| fs::symlink_metadata(path).is_ok_and(|info| info.is_file() && info.uid() == 0);
        let program = roots.into_iter().find(is_one).expect("a program of the system");
        assert_eq!(trusted_program(Path::new(program)), Ok(()));
        // One in a folder that others can write is nobody's.
        let dir = tempfile::tempdir().unwrap();
        fs::copy(program, dir.path().join("mine")).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(trusted_program(&dir.path().join("mine")), Err(ProgramFault::Unsafe));
    }

    #[test]
    fn hooks_must_be_safe() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("hooks");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let program = folder.join("ok.sh");
        fs::write(&program, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(folder.join("plain"), "").unwrap();
        fs::set_permissions(folder.join("plain"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(folder.join("open.sh"), "").unwrap();
        fs::set_permissions(folder.join("open.sh"), fs::Permissions::from_mode(0o777)).unwrap();
        symlink(&program, folder.join("link.sh")).unwrap();
        assert_eq!(list_hooks(&folder), vec!["ok.sh"]);
        assert_eq!(hook(&folder, "ok.sh").unwrap(), program);
        assert_eq!(hook(&folder, "open.sh").unwrap_err().code, "hook_unsafe");
        assert_eq!(hook(&folder, "plain").unwrap_err().code, "hook_unknown");
        assert_eq!(hook(&folder, "../x").unwrap_err().code, "hook_unknown");
        assert_eq!(hook(&folder, "missing").unwrap_err().code, "hook_unknown");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(hook(&folder, "ok.sh").unwrap_err().code, "hook_unsafe");
        assert!(list_hooks(&dir.path().join("none")).is_empty());
    }

    #[test]
    fn restore_targets_are_new() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let roots = vec![root.clone()];
        let target = restore_target(&root, "first", &roots).unwrap();
        assert!(target.is_dir());
        assert_eq!(restore_target(&root, "first", &roots).unwrap_err().code, "restore_exists");
        assert_eq!(restore_target(&root, "a/b", &roots).unwrap_err().code, "restore_name_invalid");
        assert_eq!(restore_target(&root, "..", &roots).unwrap_err().code, "restore_name_invalid");
        assert_eq!(restore_target("/tmp", "x", &roots).unwrap_err().code, "restore_outside_roots");
        assert_eq!(restore_target(&root, "x", &[]).unwrap_err().code, "restore_roots_unset");
        symlink("/", dir.path().join("link")).unwrap();
        assert_eq!(restore_target(&root, "link", &roots).unwrap_err().code, "restore_exists");
    }

    #[test]
    fn restores_over_what_is_there_keep_to_the_roots() {
        let dir = tempfile::tempdir().unwrap();
        let shown = |path: &Path| path.to_string_lossy().into_owned();
        let (root, outside) = (dir.path().join("over"), dir.path().join("outside"));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(outside.join("deep")).unwrap();
        let roots = vec![shown(&root)];
        // A preview's new folder: checked like the real one, never made.
        assert_eq!(restore_target_free(&shown(&root), "n", &roots).unwrap(), root.join("n"));
        assert!(!root.join("n").exists());
        assert_eq!(
            restore_target_free(&shown(&root), "a", &roots).unwrap_err().code,
            "restore_exists"
        );
        assert_eq!(
            restore_target_free(&shown(&root), "a/b", &roots).unwrap_err().code,
            "restore_name_invalid"
        );
        assert_eq!(
            restore_target_free("/tmp", "n", &roots).unwrap_err().code,
            "restore_outside_roots"
        );
        assert_eq!(
            restore_target_free(&shown(&root), "n", &[]).unwrap_err().code,
            "restore_roots_unset"
        );
        // The folder above a path: the deepest that is there, a folder itself, inside the roots.
        assert_eq!(
            folder_above(&shown(&root.join("a/b/c/d")), &roots),
            Some(shown(&root.join("a/b")))
        );
        assert_eq!(folder_above(&shown(&root.join("a")), &roots), Some(shown(&root)));
        assert_eq!(folder_above(&shown(&root), &roots), None);
        assert_eq!(folder_above(&shown(&outside.join("deep")), &roots), None);
        symlink(&outside, root.join("a/out")).unwrap();
        assert_eq!(
            folder_above(&shown(&root.join("a/out/deep/x")), &roots),
            Some(shown(&root.join("a")))
        );
        // A folder chosen: made only where no link is on the way.
        assert_eq!(
            restore_folder(&shown(&root.join("a/new/er")), &roots, true).unwrap(),
            root.join("a/new/er")
        );
        assert_eq!(fs::metadata(root.join("a/new")).unwrap().permissions().mode() & 0o777, 0o700);
        for through in ["a/out", "a/out/deep", "a/out/made"] {
            let code = restore_folder(&shown(&root.join(through)), &roots, true).unwrap_err().code;
            assert!(
                ["restore_folder_invalid", "restore_outside_inplace"].contains(&code),
                "{through}: {code}"
            );
        }
        assert!(!outside.join("made").exists());
        symlink(root.join("nowhere-yet"), root.join("dangling")).unwrap();
        assert_eq!(
            restore_folder(&shown(&root.join("dangling/x")), &roots, true)
                .unwrap_err()
                .code,
            "restore_outside_inplace"
        );
        assert!(!root.join("nowhere-yet").exists());
        assert_eq!(
            restore_folder(&shown(&outside), &roots, true).unwrap_err().code,
            "restore_outside_inplace"
        );
        assert_eq!(
            restore_folder("relative", &roots, true).unwrap_err().code,
            "restore_folder_invalid"
        );
        assert_eq!(
            restore_folder(&shown(&root), &[], true).unwrap_err().code,
            "restore_inplace_unset"
        );
        // The file in place set aside: a file only, in a folder really inside the roots, never over another.
        fs::write(root.join("a/f.txt"), "now").unwrap();
        let aside = set_aside(&shown(&root.join("a/f.txt")), "20260101T000000Z", &roots)
            .unwrap()
            .unwrap();
        assert_eq!(
            aside,
            format!("{}.before-restore-20260101T000000Z", shown(&root.join("a/f.txt")))
        );
        assert_eq!(fs::read_to_string(&aside).unwrap(), "now");
        assert!(!root.join("a/f.txt").exists());
        fs::write(root.join("a/f.txt"), "newer").unwrap();
        assert_eq!(
            set_aside(&shown(&root.join("a/f.txt")), "20260101T000000Z", &roots)
                .unwrap_err()
                .code,
            "restore_keep_failed"
        );
        assert_eq!(fs::read_to_string(&aside).unwrap(), "now");
        assert_eq!(set_aside(&shown(&root.join("a/b")), "s", &roots).unwrap(), None);
        assert_eq!(set_aside(&shown(&root.join("a/none")), "s", &roots).unwrap(), None);
        fs::write(outside.join("deep/f"), "x").unwrap();
        assert_eq!(set_aside(&shown(&root.join("a/out/deep/f")), "s", &roots).unwrap(), None);
        assert_eq!(fs::read_dir(outside.join("deep")).unwrap().count(), 1);
        // The folders of a root, for the page: no file is named.
        let listed = folders_in(&shown(&root.join("a")), &roots, |_| false).unwrap();
        assert_eq!(listed["folders"], json!(["b", "new"]));
        assert!(listed.get("files").is_none());
        assert_eq!(folders_in("", &roots, |_| false).unwrap()["folders"], json!([shown(&root)]));
        assert_eq!(
            folders_in(&shown(&outside), &roots, |_| false).unwrap_err().code,
            "path_outside_roots"
        );
        assert!(free_space(&root.join("not/there/yet")).is_some_and(|free| free > 0));
    }

    #[test]
    fn what_a_backup_leaves_out_is_found_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().to_string_lossy().into_owned();
        let signature = "Signature: 8a477f597d28d172789f06886806bc55\n# a cache\n";
        for folder in ["cache/inner", "plain", "sub/cache2", "other-fs/cache3", "not-one"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        for marked in ["cache", "sub/cache2", "other-fs/cache3", "cache/inner"] {
            fs::write(dir.path().join(marked).join("CACHEDIR.TAG"), signature).unwrap();
        }
        fs::write(dir.path().join("not-one/CACHEDIR.TAG"), "Signature: something else").unwrap();
        fs::write(dir.path().join("plain/big"), vec![0u8; 2000]).unwrap();
        fs::write(dir.path().join("plain/small"), vec![0u8; 10]).unwrap();
        fs::write(dir.path().join("cache/huge"), vec![0u8; 5000]).unwrap();
        symlink(dir.path().join("cache"), dir.path().join("plain/link")).unwrap();
        let skip = vec![format!("{top}/other-fs")];
        // A cache is named once, by its folder; what is inside it is not looked at.
        assert_eq!(left_out_on_disk(&top, true, None, &skip).unwrap(), ["/cache", "/sub/cache2"]);
        assert_eq!(
            left_out_on_disk(&top, true, Some(1000), &skip).unwrap(),
            ["/cache", "/plain/big", "/sub/cache2"]
        );
        assert_eq!(
            left_out_on_disk(&top, false, Some(1000), &[]).unwrap(),
            ["/cache/huge", "/plain/big"]
        );
        assert!(left_out_on_disk(&top, false, None, &[]).unwrap().is_empty());
        let mountinfo = format!(
            "1 0 8:1 / / rw - ext4 /dev/a rw\n2 1 8:2 / {top}/other-fs rw - ext4 /dev/b rw\n3 1 8:3 / {top} rw - ext4 /dev/c rw\n"
        );
        assert_eq!(mounts_inside(&top, &mountinfo), [format!("{top}/other-fs")]);
        assert_eq!(mounts_inside("/", &mountinfo).len(), 2);
    }

    #[test]
    fn staging_copies() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        let copy = staging_copy(&staging, "pppp0000").unwrap();
        assert_eq!(copy, staging.join("pppp0000"));
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(folder_is_empty(&copy));
        fs::write(copy.join("a"), "x").unwrap();
        assert_eq!(staging_copy(&staging, "pppp0000").unwrap(), copy);
        assert!(!folder_is_empty(&copy));
        for bad in ["", "../x", "a/b"] {
            assert_eq!(staging_copy(&staging, bad).unwrap_err().code, "staging_invalid");
        }
        // A link in place of a copy is never followed: rclone would delete where it leads.
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("keep"), "x").unwrap();
        symlink(&elsewhere, staging.join("llll0000")).unwrap();
        assert_eq!(staging_copy(&staging, "llll0000").unwrap_err().code, "staging_invalid");
        symlink(&elsewhere, dir.path().join("linked")).unwrap();
        assert_eq!(
            staging_copy(&dir.path().join("linked"), "pppp0000").unwrap_err().code,
            "staging_invalid"
        );
        staging_copy(&staging, "qqqq0000").unwrap();
        fs::create_dir(staging.join("other")).unwrap();
        let removed = tidy_staging(&staging, &["pppp0000".into(), "qqqq0000".into()], Some("qqqq0000"));
        assert_eq!(removed, vec!["llll0000", "qqqq0000"]);
        assert!(copy.join("a").exists() && staging.join("other").exists());
        assert!(elsewhere.join("keep").exists());
        assert!(tidy_staging(&dir.path().join("missing"), &[], None).is_empty());
        // A folder of other things is never taken as STAGING_DIR, nor tidied.
        let other = dir.path().join("srv");
        fs::create_dir_all(other.join("abcd1234")).unwrap();
        assert_eq!(staging_copy(&other, "pppp0000").unwrap_err().code, "staging_not_empty");
        assert!(tidy_staging(&other, &[], None).is_empty());
        assert!(other.join("abcd1234").exists());
    }

    #[test]
    fn browsing_lists_folders_and_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("b")).unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::write(dir.path().join("file"), "").unwrap();
        let roots = roots_of(dir.path());
        let root = roots[0].clone();
        assert_eq!(browse("", &roots, |_| false).unwrap()["folders"], json!([root.clone()]));
        assert_eq!(browse(&root, &roots, |_| false).unwrap()["folders"], json!(["a", "b"]));
        assert_eq!(
            browse(&root, &roots, |_| false).unwrap()["files"],
            json!([{"name": "file", "size": 0}])
        );
        symlink("../elsewhere", Path::new(&root).join("b/link")).unwrap();
        assert_eq!(
            browse(&format!("{root}/b"), &roots, |_| false).unwrap()["files"],
            json!([{"name": "link", "size": 12, "to": "../elsewhere"}])
        );
        assert_eq!(browse("/etc", &roots, |_| false).unwrap_err().code, "path_outside_roots");
        assert_eq!(
            browse(&format!("{root}/missing"), &roots, |_| false).unwrap_err().code,
            "path_unreadable"
        );
        assert_eq!(realpath(Path::new("/nonexistent/x/y")), PathBuf::from("/nonexistent/x/y"));
    }
}
