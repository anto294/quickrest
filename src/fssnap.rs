//! Back up from a snapshot of the filesystem (ZFS, btrfs): the files are read as they were at
//! one moment, so a database or a disk image that changes during a long backup is whole.
//!
//! Just before restic, each folder's filesystem is snapshotted: the ZFS datasets with one
//! `zfs snapshot` per pool (atomic across them), the btrfs subvolumes with `btrfs subvolume
//! snapshot -r` into `.quickrest-snapshots` at their top. restic then runs in a mount
//! namespace of its own where each snapshot is bound over the folder it was taken of: the
//! paths in the repository are the same as without a snapshot, so the next backup finds its
//! parent and reads only what changed (a snapshot keeps the inode numbers), and a restore
//! puts the files back where they were. Nothing changes outside that namespace. The
//! snapshots are removed after restic, whatever its outcome; those of a run that was cut
//! (a crash, a power cut) are removed before the next one of the same plan.
//!
//! A btrfs snapshot does not go into the subvolumes inside it: each is an empty folder
//! there. So the subvolumes inside a folder backed up (`btrfs subvolume list`) get a
//! snapshot of their own, bound at their place; one that is read-only (another program's
//! snapshot) cannot change and is read as it is. Without this a backup from a snapshot
//! would leave them out without a word.
//!
//! No shell: zfs and btrfs are found at fixed paths and given each value as one argument.
//!
//! A folder backed up may belong to someone who is not root, and `.quickrest-snapshots` is
//! made in it. So that folder is used only if it is a real folder of the service's own user,
//! with mode 0700 (never a link, never one somebody else put there), and what is bound in
//! restic's namespace (a snapshot, a subvolume read as it is, a mount inside the folder)
//! must be the very folder that was seen: its device and inode are kept and compared in the
//! namespace, where it is opened. Whoever owns the folder can still make its backup fail,
//! never make root read another folder in its place.
//!
//! A mount namespace needs CAP_SYS_ADMIN, and zfs its device: the packaged service's sandbox
//! and the container give neither. Whether this install can is tried at the start (problem),
//! so the plan editor and a plan's save say what is missing, not the first backup.

use std::ffi::CString;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::fcntl::OFlag;
use nix::mount::MsFlags;
use nix::sched::CloneFlags;
use nix::sys::stat::Mode;

/// The folder at the top of a btrfs subvolume its snapshots are made in.
pub const SNAPSHOT_DIR: &str = ".quickrest-snapshots";
/// Where zfs is, the first found.
const ZFS_PROGRAMS: &[&str] = &["/usr/sbin/zfs", "/sbin/zfs", "/usr/bin/zfs", "/usr/local/sbin/zfs"];
/// Where btrfs is, the first found.
const BTRFS_PROGRAMS: &[&str] = &["/usr/bin/btrfs", "/usr/sbin/btrfs", "/sbin/btrfs", "/bin/btrfs"];
/// The mounts of the core.
const MOUNTINFO: &str = "/proc/self/mountinfo";
/// The device the zfs program reaches the kernel through.
const ZFS_DEVICE: &str = "/dev/zfs";
/// Whether a program may be started in a mount namespace of its own: tried once.
static NAMESPACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// The inode number of the top folder of a btrfs subvolume.
const SUBVOLUME_INODE: u64 = 256;
/// How long one zfs or btrfs command may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
/// The most of a command's error output kept.
const ERROR_LIMIT: usize = 16 * 1024;
/// The longest answer of a command. A longer one is an error: a list of subvolumes cut short
/// would leave folders out of the backup without a word.
const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;
/// The PATH zfs and btrfs run with.
const TOOL_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

// ---------------------------
//   SnapError
// ---------------------------
/// Why a snapshot could not be taken: a code for the page and a text for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapError {
    /// snapshot_unsupported (a folder on another filesystem), snapshot_failed.
    pub code: &'static str,
    /// What failed.
    pub text: String,
}

// ---------------------------
//   SnapError impl
// ---------------------------
impl SnapError {
    /// An error with its code and text.
    fn new(code: &'static str, text: impl Into<String>) -> Self {
        Self { code, text: text.into() }
    }
}

// ---------------------------
//   Tools
// ---------------------------
/// The programs and the mount table snapshots are taken with.
#[derive(Debug, Clone, Default)]
pub struct Tools {
    /// zfs, "" when there is none.
    pub zfs: String,
    /// btrfs, "" when there is none.
    pub btrfs: String,
    /// The mount table (/proc/self/mountinfo).
    pub mountinfo: PathBuf,
    /// Whether restic may be started in a mount namespace of its own (namespace_allowed).
    pub namespace: bool,
    /// The device zfs needs (/dev/zfs).
    pub zfs_device: PathBuf,
    /// Tests: restic's namespace is made in a user namespace of its own, as a user may.
    #[cfg(test)]
    pub user_ns: bool,
    /// Tests: a plain folder btrfs lists stands for a subvolume (its inode is not checked).
    #[cfg(test)]
    pub plain_subvolumes: bool,
}

// ---------------------------
//   Tools impl
// ---------------------------
impl Tools {
    /// The system's programs and mount table.
    pub fn system() -> Self {
        let first = |list: &[&str]| {
            list.iter()
                .find(|p| Path::new(p).is_file())
                .map(|p| (*p).to_string())
                .unwrap_or_default()
        };
        Self {
            zfs: first(ZFS_PROGRAMS),
            btrfs: first(BTRFS_PROGRAMS),
            mountinfo: PathBuf::from(MOUNTINFO),
            namespace: namespace_allowed(),
            zfs_device: PathBuf::from(ZFS_DEVICE),
            #[cfg(test)]
            user_ns: false,
            #[cfg(test)]
            plain_subvolumes: false,
        }
    }
}

// ---------------------------
//   namespace_allowed
// ---------------------------
/// Whether a program may be started in a mount namespace of its own, as restic is for a
/// backup from snapshots: tried once, with this program itself (--version) and nothing to
/// bind. The packaged service's sandbox (RestrictNamespaces=true, no CAP_SYS_ADMIN) and a
/// container without that capability forbid it: the program then does not start at all.
fn namespace_allowed() -> bool {
    *NAMESPACE.get_or_init(|| {
        let Ok(program) = std::env::current_exe() else {
            return false;
        };
        let mut command = std::process::Command::new(program);
        command
            .arg("--version")
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        Binds::default().apply(&mut command);
        command.status().is_ok()
    })
}

// ---------------------------
//   Mount
// ---------------------------
/// One line of the mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// What of the filesystem is mounted: "/" for all of it, a btrfs subvolume's path
    /// ("/@home"), a folder for a bind mount.
    pub root: String,
    /// Where it is mounted.
    pub point: PathBuf,
    /// zfs, btrfs, ext4…
    pub fstype: String,
    /// The dataset (zfs), the device (btrfs).
    pub source: String,
}

// ---------------------------
//   unescape
// ---------------------------
/// A field of the mount table, its \ooo escapes (a space is \040) read.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..=i + 3].iter().all(|b| (b'0'..=b'7').contains(b))
            && let Ok(value) = u8::from_str_radix(&field[i + 1..=i + 3], 8)
        {
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------
//   parse_mountinfo
// ---------------------------
/// The mounts of a mount table (the format of /proc/self/mountinfo), in its order.
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let dash = fields.iter().skip(6).position(|f| *f == "-")? + 6;
            Some(Mount {
                root: unescape(fields.get(3)?),
                point: PathBuf::from(unescape(fields.get(4)?)),
                fstype: (*fields.get(dash + 1)?).to_string(),
                source: unescape(fields.get(dash + 2)?),
            })
        })
        .collect()
}

// ---------------------------
//   mount_of
// ---------------------------
/// The mount a path is on: the deepest mount point above it, the last mounted when several
/// are at the same place.
pub fn mount_of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.components().count())
}

// ---------------------------
//   filesystem_of
// ---------------------------
/// The filesystem of a path when it can be snapshotted (zfs, btrfs), else what it is ("" when
/// the mount table cannot be read).
pub fn filesystem_of(tools: &Tools, path: &Path) -> String {
    let text = std::fs::read_to_string(&tools.mountinfo).unwrap_or_default();
    mount_of(&parse_mountinfo(&text), path)
        .map(|m| m.fstype.clone())
        .unwrap_or_default()
}

// ---------------------------
//   possible
// ---------------------------
/// Whether some folder inside roots is on ZFS or btrfs: a root on one, or one mounted inside
/// a root. The plan editor offers snapshots only then.
pub fn possible(tools: &Tools, roots: &[String]) -> bool {
    !filesystems(tools, roots).is_empty()
}

// ---------------------------
//   filesystems
// ---------------------------
/// The filesystems with snapshots (zfs, btrfs) of the roots: a root on one, or one mounted
/// inside a root. Each once, sorted.
pub fn filesystems(tools: &Tools, roots: &[String]) -> Vec<String> {
    let text = std::fs::read_to_string(&tools.mountinfo).unwrap_or_default();
    let mounts = parse_mountinfo(&text);
    let snapshots = |m: &&Mount| matches!(m.fstype.as_str(), "zfs" | "btrfs");
    let found: std::collections::BTreeSet<String> = roots
        .iter()
        .map(Path::new)
        .flat_map(|root| {
            mount_of(&mounts, root)
                .into_iter()
                .chain(mounts.iter().filter(move |m| m.point.starts_with(root)))
        })
        .filter(snapshots)
        .map(|m| m.fstype.clone())
        .collect();
    found.into_iter().collect()
}

// ---------------------------
//   problem
// ---------------------------
/// Why no backup can be made here from a snapshot of these filesystems (zfs, btrfs), ""
/// when one can: snapshot_no_namespace (the service may not make a mount namespace: its
/// sandbox, a container without CAP_SYS_ADMIN), snapshot_no_program (no zfs or btrfs
/// program), snapshot_no_device (no /dev/zfs: the sandbox hides the devices).
pub fn problem<S: AsRef<str>>(tools: &Tools, filesystems: &[S]) -> &'static str {
    if filesystems.is_empty() {
        return "";
    }
    if !tools.namespace {
        return "snapshot_no_namespace";
    }
    for filesystem in filesystems {
        match filesystem.as_ref() {
            "zfs" if tools.zfs.is_empty() => return "snapshot_no_program",
            "zfs" if !tools.zfs_device.exists() => return "snapshot_no_device",
            "btrfs" if tools.btrfs.is_empty() => return "snapshot_no_program",
            _ => {}
        }
    }
    ""
}

// ---------------------------
//   subvolume_of
// ---------------------------
/// The top folder of the btrfs subvolume a path is in: the nearest folder above it (itself
/// included) with the inode of a subvolume's top, on the same device; at most the mount point.
fn subvolume_of(path: &Path, point: &Path) -> PathBuf {
    let device = std::fs::metadata(path).map(|m| m.dev()).ok();
    let mut folder = path.to_path_buf();
    loop {
        let here = std::fs::metadata(&folder).ok();
        if folder == point || here.as_ref().is_some_and(|m| m.ino() == SUBVOLUME_INODE) {
            return folder;
        }
        let Some(parent) = folder.parent() else { return folder };
        if std::fs::metadata(parent).map(|m| m.dev()).ok() != device {
            return folder;
        }
        folder = parent.to_path_buf();
    }
}

// ---------------------------
//   Source
// ---------------------------
/// What one folder is read from in restic's namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// A ZFS dataset mounted at the folder.
    Zfs(String),
    /// A btrfs subvolume whose top is the folder.
    Btrfs,
    /// Another filesystem mounted inside a folder, read as it is.
    Live,
    /// A read-only btrfs subvolume inside a folder, read as it is: it cannot change.
    Frozen,
}

// ---------------------------
//   plan_sources
// ---------------------------
/// The folders to bind in restic's namespace, each with what it is read from: the
/// filesystem of each path, and with nested the filesystems mounted inside them (restic
/// goes into them when it does not stay on one filesystem), but for those in silent, that
/// do not answer. Parents first.
fn plan_sources(
    mounts: &[Mount],
    paths: &[String],
    nested: bool,
    silent: &[String],
) -> Result<Vec<(PathBuf, Source)>, SnapError> {
    let mut found: Vec<(PathBuf, Source)> = Vec::new();
    let mut add = |folder: PathBuf, source: Source| {
        if !found.iter().any(|(f, _)| *f == folder) {
            found.push((folder, source));
        }
    };
    for path in paths {
        let path = Path::new(path);
        let mount = mount_of(mounts, path)
            .ok_or_else(|| SnapError::new("snapshot_unsupported", format!("{}: no filesystem", path.display())))?;
        match mount.fstype.as_str() {
            "zfs" => add(mount.point.clone(), Source::Zfs(mount.source.clone())),
            "btrfs" => add(subvolume_of(path, &mount.point), Source::Btrfs),
            other => {
                return Err(SnapError::new(
                    "snapshot_unsupported",
                    format!("{} is on {other}, which has no snapshots", path.display()),
                ));
            }
        }
        if nested {
            let answers = |m: &&Mount| !silent.iter().any(|one| m.point.starts_with(one));
            let inside = mounts.iter().filter(|m| m.point.starts_with(path) && m.point != mount.point);
            for inner in inside.filter(answers) {
                let source = match inner.fstype.as_str() {
                    "zfs" => Source::Zfs(inner.source.clone()),
                    "btrfs" => Source::Btrfs,
                    _ => Source::Live,
                };
                add(inner.point.clone(), source);
            }
        }
    }
    found.sort_by_key(|(folder, _)| folder.components().count());
    Ok(found)
}

// ---------------------------
//   subvolume_tree
// ---------------------------
/// The subvolumes `btrfs subvolume list` names, as (ID, ID of the subvolume it is in): the
/// two numbers of each line, which every version of btrfs writes the same way. Its paths are
/// not read: btrfs-progs writes those below the subvolume asked about from there ("vms"),
/// and the others from the filesystem's top ("data/vms"), so a path alone is ambiguous.
fn subvolume_tree(listed: &str) -> Vec<(u64, u64)> {
    listed
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            // "ID 257 gen 1403 top level 5 path …": the generation is skipped.
            let (Some("ID"), Some(id), Some("top"), Some("level"), Some(parent)) =
                (words.next(), words.next(), words.nth(2), words.next(), words.next())
            else {
                return None;
            };
            Some((id.parse().ok()?, parent.parse().ok()?))
        })
        .collect()
}

// ---------------------------
//   descendants
// ---------------------------
/// The IDs of the subvolumes inside the subvolume top, at any depth (a subvolume in one of
/// its subvolumes too), smallest first.
fn descendants(tree: &[(u64, u64)], top: u64) -> Vec<u64> {
    let mut found: Vec<u64> = Vec::new();
    let mut parents = vec![top];
    while let Some(parent) = parents.pop() {
        for &(id, inside) in tree {
            if inside == parent && id != top && !found.contains(&id) {
                found.push(id);
                parents.push(id);
            }
        }
    }
    found.sort_unstable();
    found
}

// ---------------------------
//   inside_folder
// ---------------------------
/// Where a subvolume is as a folder inside folder, from its path in the filesystem
/// (`btrfs inspect-internal subvolid-resolve`, always from the filesystem's top) and top,
/// where folder is in its filesystem. None when it is not inside folder, is folder itself,
/// or is one of QuickRest's own snapshots.
fn inside_folder(resolved: &str, top: &Path, folder: &Path) -> Option<PathBuf> {
    let inside = Path::new(resolved.trim().trim_start_matches('/')).strip_prefix(top).ok()?;
    if inside.as_os_str().is_empty() || inside.components().any(|c| c.as_os_str() == SNAPSHOT_DIR) {
        return None;
    }
    Some(folder.join(inside))
}

// ---------------------------
//   with_subvolumes
// ---------------------------
/// The sources, with the btrfs subvolumes inside them that are not mounted on their own:
/// a btrfs snapshot does not go into them, so each is snapshotted and bound at its place
/// (read-only ones are read as they are). Only those inside a path of the plan, reached
/// through the same mount as their source, and whose folder is the top of a subvolume.
///
/// # Errors
/// `snapshot_failed`: btrfs cannot list the subvolumes. The backup stops there: going on
/// could leave folders out of it.
async fn with_subvolumes(
    tools: &Tools,
    mounts: &[Mount],
    mut sources: Vec<(PathBuf, Source)>,
    paths: &[String],
) -> Result<Vec<(PathBuf, Source)>, SnapError> {
    let mut trees: std::collections::HashMap<String, Vec<(u64, u64)>> = std::collections::HashMap::new();
    let tops: Vec<PathBuf> = sources
        .iter()
        .filter(|(_, source)| *source == Source::Btrfs)
        .map(|(folder, _)| folder.clone())
        .collect();
    for folder in tops {
        let Some(mount) = mount_of(mounts, &folder).filter(|m| m.fstype == "btrfs") else {
            continue;
        };
        let at = folder.to_string_lossy().into_owned();
        if !trees.contains_key(&mount.source) {
            let listed = run_tool(&tools.btrfs, &["subvolume", "list", &at]).await?;
            trees.insert(mount.source.clone(), subvolume_tree(&listed));
        }
        let tree = trees.get(&mount.source).map_or(&[][..], Vec::as_slice);
        let Ok(below) = folder.strip_prefix(&mount.point) else {
            continue;
        };
        let top = Path::new(mount.root.trim_start_matches('/')).join(below);
        let said = run_tool(&tools.btrfs, &["inspect-internal", "rootid", &at]).await?;
        let own: u64 = said.trim().parse().map_err(|_| {
            SnapError::new(
                "snapshot_failed",
                format!("{at}: btrfs gave no subvolume ID ({})", said.trim()),
            )
        })?;
        #[cfg(test)]
        let plain = tools.plain_subvolumes;
        #[cfg(not(test))]
        let plain = false;
        for id in descendants(tree, own) {
            let resolved = run_tool(&tools.btrfs, &["inspect-internal", "subvolid-resolve", &id.to_string(), &at]).await?;
            let Some(inner) = inside_folder(&resolved, &top, &folder) else {
                continue;
            };
            let wanted = paths.iter().any(|p| inner.starts_with(p))
                && mount_of(mounts, &inner).is_some_and(|m| m.point == mount.point)
                && !sources.iter().any(|(f, _)| *f == inner);
            if !wanted {
                continue;
            }
            let found = tokio::fs::symlink_metadata(&inner).await.ok();
            if !found.is_some_and(|m| m.is_dir() && (plain || m.ino() == SUBVOLUME_INODE)) {
                continue;
            }
            let read_only = run_tool(&tools.btrfs, &["property", "get", "-ts", &inner.to_string_lossy(), "ro"])
                .await
                .is_ok_and(|said| said.lines().any(|l| l.trim() == "ro=true"));
            sources.push((inner, if read_only { Source::Frozen } else { Source::Btrfs }));
        }
    }
    sources.sort_by_key(|(folder, _)| folder.components().count());
    Ok(sources)
}

// ---------------------------
//   run_tool
// ---------------------------
/// Run zfs or btrfs with args: its standard output, or an error with the end of what it said.
async fn run_tool(program: &str, args: &[&str]) -> Result<String, SnapError> {
    if program.is_empty() {
        return Err(SnapError::new(
            "snapshot_failed",
            format!("no program for: {}", args.join(" ")),
        ));
    }
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", TOOL_PATH)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir("/")
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| SnapError::new("snapshot_failed", format!("cannot run {program}: {err}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let work = async {
        let (out, err) = tokio::join!(
            crate::procs::read_start(stdout, OUTPUT_LIMIT + 1),
            crate::procs::read_end(stderr, ERROR_LIMIT)
        );
        (child.wait().await, out, err)
    };
    let line = format!("{program} {}", args.join(" "));
    match tokio::time::timeout(TOOL_TIMEOUT, work).await {
        Ok((Ok(status), out, _)) if status.success() && out.len() > OUTPUT_LIMIT => {
            Err(SnapError::new("snapshot_failed", format!("{line}: its answer is too long")))
        }
        Ok((Ok(status), out, _)) if status.success() => Ok(String::from_utf8_lossy(&out).into_owned()),
        Ok((_, _, err)) => {
            let text = String::from_utf8_lossy(&err);
            let last = text.trim().lines().last().unwrap_or("failed");
            Err(SnapError::new("snapshot_failed", format!("{line}: {last}")))
        }
        Err(_) => Err(SnapError::new("snapshot_failed", format!("{line}: no answer in time"))),
    }
}

// ---------------------------
//   Undo
// ---------------------------
/// A snapshot to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Undo {
    /// dataset@name.
    Zfs(String),
    /// The snapshot's folder.
    Btrfs(PathBuf),
}

// ---------------------------
//   Binds
// ---------------------------
/// The folders bound in restic's namespace: each source and the folder it goes over, parents
/// first.
#[derive(Debug, Default)]
pub struct Binds {
    /// The source (a snapshot's folder) and the folder it goes over.
    pairs: Vec<(CString, CString)>,
    /// For each pair, the device and inode its source must have when it is opened; None for
    /// one that nobody but root could have changed.
    pins: Vec<Option<(u64, u64)>>,
    /// Tests: the user's own uid and gid, mapped in a user namespace.
    #[cfg(test)]
    user: Option<(CString, CString)>,
}

// ---------------------------
//   fd_link
// ---------------------------
/// "/proc/self/fd/<fd>" written in buffer, with no allocation (between fork and exec).
fn fd_link(buffer: &mut [u8; 32], fd: i32) -> &std::ffi::CStr {
    const PREFIX: &[u8] = b"/proc/self/fd/";
    buffer[..PREFIX.len()].copy_from_slice(PREFIX);
    let mut digits = [0u8; 10];
    let (mut count, mut rest) = (0, fd.unsigned_abs());
    loop {
        // A digit: rest % 10 is below 10.
        digits[count] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        count += 1;
        rest /= 10;
        if rest == 0 || count == digits.len() {
            break;
        }
    }
    for (i, digit) in digits[..count].iter().rev().enumerate() {
        buffer[PREFIX.len() + i] = *digit;
    }
    buffer[PREFIX.len() + count] = 0;
    std::ffi::CStr::from_bytes_until_nul(&buffer[..]).unwrap_or(c"/")
}

// ---------------------------
//   Binds impl
// ---------------------------
impl Binds {
    /// Bind source over folder; with a pin, only if the source is still the folder of that
    /// device and inode when restic's namespace opens it.
    fn add(&mut self, source: &Path, folder: &Path, pin: Option<(u64, u64)>) -> std::io::Result<()> {
        if !source.is_dir() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "not a folder"));
        }
        let from = CString::new(source.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
        let onto = CString::new(folder.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
        self.pairs.push((from, onto));
        self.pins.push(pin);
        Ok(())
    }

    /// Make the command start in a mount namespace of its own, with the binds made. The binds
    /// change nothing outside it: every mount is made private first. Every source is opened
    /// before the first bind (in the new namespace: a bind's source must be in it), so no
    /// bind follows a path another changed.
    // The second of quickrest's two unsafe blocks (procs::new_session is the first): only a
    // closure between fork and exec can make the namespace of restic alone.
    #[allow(unsafe_code)]
    pub fn apply(&self, command: &mut std::process::Command) {
        use std::os::unix::process::CommandExt as _;
        let pairs = self.pairs.clone();
        let pins = self.pins.clone();
        // Room for every source, made now: the closure must not allocate.
        let mut opened: Vec<OwnedFd> = Vec::with_capacity(pairs.len());
        #[cfg(test)]
        let user = self.user.clone();
        let work = move || -> std::io::Result<()> {
            #[cfg(test)]
            if let Some((uid_map, gid_map)) = &user {
                use std::io::Write as _;
                nix::sched::unshare(CloneFlags::CLONE_NEWUSER)?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/proc/self/setgroups")?
                    .write_all(b"deny")?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/proc/self/uid_map")?
                    .write_all(uid_map.as_bytes())?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/proc/self/gid_map")?
                    .write_all(gid_map.as_bytes())?;
            }
            nix::sched::unshare(CloneFlags::CLONE_NEWNS)?;
            nix::mount::mount(
                Some(c"none"),
                c"/",
                None::<&std::ffi::CStr>,
                MsFlags::MS_REC | MsFlags::MS_PRIVATE,
                None::<&std::ffi::CStr>,
            )?;
            opened.clear();
            for (index, (source, _)) in pairs.iter().enumerate() {
                let flags = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
                let fd = nix::fcntl::open(source.as_c_str(), flags, Mode::empty())?;
                // The folder that was made, not one put at its name since.
                if let Some(Some((device, inode))) = pins.get(index) {
                    let found = nix::sys::stat::fstat(&fd)?;
                    // The same types on the platforms built for; a conversion on the others.
                    #[allow(clippy::useless_conversion)]
                    let same = u64::from(found.st_dev) == *device && u64::from(found.st_ino) == *inode;
                    if !same {
                        return Err(std::io::Error::from_raw_os_error(nix::libc::ESTALE));
                    }
                }
                opened.push(fd);
            }
            for (fd, (_, onto)) in opened.iter().zip(&pairs) {
                let mut buffer = [0u8; 32];
                let link = fd_link(&mut buffer, std::os::fd::AsRawFd::as_raw_fd(fd));
                nix::mount::mount(
                    Some(link),
                    onto.as_c_str(),
                    None::<&std::ffi::CStr>,
                    MsFlags::MS_BIND,
                    None::<&std::ffi::CStr>,
                )?;
            }
            Ok(())
        };
        // SAFETY: the closure runs in the child between fork and exec. It allocates nothing:
        // its strings and the room for its descriptors were made before, the paths it opens
        // (tests only) are short enough for the standard library's stack buffer, and
        // unshare(2), mount(2), open(2) and fstat(2) are system calls.
        unsafe {
            command.pre_exec(work);
        }
    }
}

// ---------------------------
//   Taken
// ---------------------------
/// The snapshots of one backup: what restic's namespace binds, what restic leaves out, what
/// the log says, and what to remove after.
#[derive(Debug)]
pub struct Taken {
    /// The binds of restic's namespace.
    pub binds: Binds,
    /// --exclude patterns: the btrfs snapshot folders.
    pub excludes: Vec<String>,
    /// One line for the log for each folder.
    pub described: Vec<String>,
    /// The snapshots, to remove.
    undo: Vec<Undo>,
    /// The programs.
    tools: Tools,
}

// ---------------------------
//   Taken impl
// ---------------------------
impl Taken {
    /// Remove the snapshots: what could not be removed.
    pub async fn release(self) -> Vec<String> {
        remove(&self.tools, &self.undo).await
    }
}

// ---------------------------
//   remove
// ---------------------------
/// Remove snapshots, the last made first: what could not be removed.
async fn remove(tools: &Tools, undo: &[Undo]) -> Vec<String> {
    let mut failed = Vec::new();
    for item in undo.iter().rev() {
        let result = match item {
            Undo::Zfs(name) => run_tool(&tools.zfs, &["destroy", name]).await,
            Undo::Btrfs(folder) => {
                let folder = folder.to_string_lossy();
                run_tool(&tools.btrfs, &["subvolume", "delete", &folder]).await
            }
        };
        if let Err(err) = result {
            failed.push(err.text);
        }
    }
    failed
}

// ---------------------------
//   leftovers
// ---------------------------
/// The snapshots of an earlier backup of the plan (its name begins with prefix) that were
/// not removed: a run cut by a crash or a power cut.
async fn leftovers(tools: &Tools, sources: &[(PathBuf, Source)], prefix: &str) -> Vec<Undo> {
    let mut found = Vec::new();
    for (folder, source) in sources {
        match source {
            Source::Zfs(dataset) => {
                let listed = run_tool(
                    &tools.zfs,
                    &["list", "-H", "-o", "name", "-t", "snapshot", "-d", "1", dataset],
                )
                .await
                .unwrap_or_default();
                let wanted = format!("{dataset}@{prefix}");
                found.extend(
                    listed
                        .lines()
                        .filter(|l| l.starts_with(&wanted))
                        .map(|l| Undo::Zfs(l.to_string())),
                );
            }
            Source::Btrfs => {
                let dir = folder.join(SNAPSHOT_DIR);
                // Only in a folder of the service's own: what another put at its name holds
                // nothing of an earlier backup (make refuses it, and says so).
                let names = tokio::task::spawn_blocking(move || {
                    if !matches!(own_folder(&dir), Ok(true)) {
                        return Vec::new();
                    }
                    std::fs::read_dir(&dir)
                        .map(|entries| entries.flatten().map(|e| e.path()).collect::<Vec<_>>())
                        .unwrap_or_default()
                })
                .await
                .unwrap_or_default();
                found.extend(
                    names
                        .into_iter()
                        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix)))
                        .map(Undo::Btrfs),
                );
            }
            Source::Live | Source::Frozen => {}
        }
    }
    found
}

// ---------------------------
//   take
// ---------------------------
/// Snapshot the filesystems of the paths of plan for its backup op: with nested, also those
/// mounted inside them and the btrfs subvolumes inside them (with_subvolumes), but for silent, the shares
/// that do not answer. The leftovers of the plan's earlier backups are removed first.
pub async fn take(
    tools: &Tools,
    paths: &[String],
    silent: &[String],
    plan: &str,
    op: i64,
    nested: bool,
) -> Result<Taken, SnapError> {
    let text = tokio::fs::read_to_string(&tools.mountinfo)
        .await
        .map_err(|err| SnapError::new("snapshot_unsupported", format!("cannot read the mounts: {err}")))?;
    let mounts = parse_mountinfo(&text);
    let (wanted, apart, table) = (paths.to_vec(), silent.to_vec(), mounts.clone());
    let mut sources = tokio::task::spawn_blocking(move || plan_sources(&table, &wanted, nested, &apart))
        .await
        .map_err(|err| SnapError::new("snapshot_failed", err.to_string()))??;
    if nested {
        sources = with_subvolumes(tools, &mounts, sources, paths).await?;
    }
    let prefix = format!("quickrest-{plan}-");
    let name = format!("{prefix}{op}");
    let old = leftovers(tools, &sources, &prefix).await;
    let mut described: Vec<String> = Vec::new();
    if !old.is_empty() {
        let failed = remove(tools, &old).await;
        described.push(format!(
            "Removed {} snapshots left by an interrupted backup",
            old.len() - failed.len()
        ));
        described.extend(failed.into_iter().map(|f| format!("Cannot remove a snapshot left: {f}")));
    }
    let mut undo: Vec<Undo> = Vec::new();
    let made = make(tools, &sources, &name, &mut undo, &mut described).await;
    let result = match made {
        Ok(Made { excludes, pins }) => {
            let (wanted, named) = (paths.to_vec(), name.clone());
            #[cfg(test)]
            let user_ns = tools.user_ns;
            tokio::task::spawn_blocking(move || {
                let reads = binds_of(&sources, &wanted, &named)?;
                let mut binds = Binds::default();
                #[cfg(test)]
                if user_ns {
                    let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
                    binds.user = Some((
                        CString::new(format!("{uid} {uid} 1")).unwrap_or_default(),
                        CString::new(format!("{gid} {gid} 1")).unwrap_or_default(),
                    ));
                }
                for (from, onto) in &reads {
                    // What is bound whole (a snapshot, a subvolume read as it is, a mount) is
                    // the folder seen now, never a link, and the same one when the namespace
                    // opens it. A folder inside the system's own snapshot is root's all the way.
                    let pin = match pins.iter().find(|(snapshot, _)| snapshot == from) {
                        Some((_, pin)) => Some(*pin),
                        None if sources.iter().any(|(folder, _)| folder == onto) => Some(identity(from, true)?),
                        None => None,
                    };
                    binds
                        .add(from, onto, pin)
                        .map_err(|err| SnapError::new("snapshot_failed", format!("{}: {err}", from.display())))?;
                }
                Ok::<_, SnapError>((binds, excludes))
            })
            .await
            .map_err(|err| SnapError::new("snapshot_failed", err.to_string()))
            .and_then(|r| r)
        }
        Err(err) => Err(err),
    };
    match result {
        Ok((binds, excludes)) => Ok(Taken {
            binds,
            excludes,
            described,
            undo,
            tools: tools.clone(),
        }),
        Err(err) => {
            remove(tools, &undo).await;
            Err(err)
        }
    }
}

// ---------------------------
//   binds_of
// ---------------------------
/// What to bind over what in restic's namespace, parents first: for each source, where it
/// is read from (read_from) over its folder. A source at "/" is the exception: a mount over
/// the root of a process is not what the process sees (its root stays the one it started
/// with), so restic would read the live files. There each path of the plan on that
/// filesystem gets its own folder of the snapshot bound over it (for a file, its folder).
///
/// # Errors
/// `snapshot_unsupported`: "/" itself, or a file at the top of "/", has no folder to bind.
fn binds_of(sources: &[(PathBuf, Source)], paths: &[String], name: &str) -> Result<Vec<(PathBuf, PathBuf)>, SnapError> {
    let root = Path::new("/");
    let mut reads: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (folder, source) in sources {
        let from = read_from(folder, source, name);
        if folder != root || matches!(source, Source::Live | Source::Frozen) {
            reads.push((from, folder.clone()));
            continue;
        }
        for path in paths.iter().map(Path::new) {
            // The source of a path is the deepest one above it: only those of "/" here.
            let deepest = sources
                .iter()
                .map(|(f, _)| f)
                .filter(|f| path.starts_with(f))
                .max_by_key(|f| f.components().count());
            if deepest.is_some_and(|f| f != root) {
                continue;
            }
            let onto = if path.is_dir() { path } else { path.parent().unwrap_or(root) };
            let Ok(inside) = onto.strip_prefix(root) else { continue };
            if inside.as_os_str().is_empty() {
                return Err(SnapError::new(
                    "snapshot_unsupported",
                    format!(
                        "{} cannot be read from a snapshot of the system's own filesystem: name folders inside /",
                        path.display()
                    ),
                ));
            }
            if !reads.iter().any(|(_, o)| o == onto) {
                reads.push((from.join(inside), onto.to_path_buf()));
            }
        }
    }
    reads.sort_by_key(|(_, onto)| onto.components().count());
    Ok(reads)
}

/// Where restic reads a folder from: the snapshot's folder (ZFS's .zfs/snapshot, btrfs's in
/// SNAPSHOT_DIR), or the folder itself for a filesystem read as it is.
fn read_from(folder: &Path, source: &Source, name: &str) -> PathBuf {
    match source {
        Source::Zfs(_) => folder.join(".zfs/snapshot").join(name),
        Source::Btrfs => folder.join(SNAPSHOT_DIR).join(name),
        Source::Live | Source::Frozen => folder.to_path_buf(),
    }
}

/// Take the snapshots named name of sources, noting each in undo and described: the
/// --exclude patterns of the btrfs snapshot folders.
async fn make(
    tools: &Tools,
    sources: &[(PathBuf, Source)],
    name: &str,
    undo: &mut Vec<Undo>,
    described: &mut Vec<String>,
) -> Result<Made, SnapError> {
    #[cfg(test)]
    let plain = tools.plain_subvolumes;
    #[cfg(not(test))]
    let plain = false;
    // ZFS: one command per pool, so the datasets of a pool are taken at the same moment.
    let mut pools: std::collections::BTreeMap<&str, Vec<String>> = std::collections::BTreeMap::new();
    for (_, source) in sources {
        if let Source::Zfs(dataset) = source {
            let pool = dataset.split('/').next().unwrap_or(dataset);
            pools.entry(pool).or_default().push(format!("{dataset}@{name}"));
        }
    }
    for names in pools.values() {
        let mut args = vec!["snapshot"];
        args.extend(names.iter().map(String::as_str));
        run_tool(&tools.zfs, &args).await?;
        undo.extend(names.iter().cloned().map(Undo::Zfs));
    }
    let (mut excludes, mut pins) = (Vec::new(), Vec::new());
    for (folder, source) in sources {
        match source {
            Source::Zfs(dataset) => {
                // Reading the snapshot's folder mounts it (it is mounted on demand).
                let from = read_from(folder, source, name);
                let _ = tokio::fs::read_dir(&from).await;
                described.push(format!("Reading {} from the ZFS snapshot {dataset}@{name}", folder.display()));
            }
            Source::Btrfs => {
                let dir = folder.join(SNAPSHOT_DIR);
                let made = dir.clone();
                // The service's own folder before and after it is made: never what the owner
                // of the folder backed up put at its name.
                tokio::task::spawn_blocking(move || {
                    own_folder(&made)?;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&made)
                        .map_err(|err| SnapError::new("snapshot_failed", format!("{}: {err}", made.display())))?;
                    own_folder(&made)
                })
                .await
                .map_err(|err| SnapError::new("snapshot_failed", err.to_string()))??;
                let into = dir.join(name);
                let (from, to) = (folder.to_string_lossy(), into.to_string_lossy());
                run_tool(&tools.btrfs, &["subvolume", "snapshot", "-r", &from, &to]).await?;
                undo.push(Undo::Btrfs(into.clone()));
                let taken = into.clone();
                let pin = tokio::task::spawn_blocking(move || identity(&taken, plain))
                    .await
                    .map_err(|err| SnapError::new("snapshot_failed", err.to_string()))??;
                pins.push((into.clone(), pin));
                excludes.push(dir.to_string_lossy().into_owned());
                described.push(format!(
                    "Reading {} from the btrfs snapshot {}",
                    folder.display(),
                    into.display()
                ));
            }
            Source::Live => {
                described.push(format!(
                    "Reading {} as it is: its filesystem has no snapshots",
                    folder.display()
                ));
            }
            Source::Frozen => {
                described.push(format!(
                    "Reading {} as it is: a read-only subvolume does not change",
                    folder.display()
                ));
            }
        }
    }
    Ok(Made { excludes, pins })
}

// ---------------------------
//   Made
// ---------------------------
/// What making the snapshots gave.
struct Made {
    /// The folders restic leaves out: those of the btrfs snapshots.
    excludes: Vec<String>,
    /// Each btrfs snapshot and its device and inode, for the bind to be of that folder only.
    pins: Vec<(PathBuf, (u64, u64))>,
}

// ---------------------------
//   own_folder
// ---------------------------
/// Whether the folder of the snapshots is there and is the service's own: false when nothing
/// is at its name, an error for anything else (a link, a file, a folder of another owner or
/// of another mode than 0700), which is what the owner of the folder backed up could have put
/// there.
fn own_folder(dir: &Path) -> Result<bool, SnapError> {
    let found = match std::fs::symlink_metadata(dir) {
        Ok(found) => found,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(SnapError::new("snapshot_failed", format!("{}: {err}", dir.display()))),
    };
    // As it is made: a folder of this user, with mode 0700.
    if found.file_type().is_dir() && found.uid() == nix::unistd::geteuid().as_raw() && found.mode() & 0o7777 == 0o700 {
        return Ok(true);
    }
    Err(SnapError::new(
        "snapshot_failed",
        format!(
            "{} is not a folder QuickRest made (a link, or a folder of another owner or with another mode than 0700): remove it",
            dir.display()
        ),
    ))
}

// ---------------------------
//   identity
// ---------------------------
/// The device and inode of a snapshot just made, read without following a link: an error
/// when a link or a file is at its name, or what is there is not the top of a subvolume
/// (plain: the tests' snapshots are folders).
fn identity(snapshot: &Path, plain: bool) -> Result<(u64, u64), SnapError> {
    #[cfg(test)]
    crate::alive::tests::nobody_waits_at(snapshot);
    let found = std::fs::symlink_metadata(snapshot)
        .map_err(|err| SnapError::new("snapshot_failed", format!("{}: {err}", snapshot.display())))?;
    if !found.file_type().is_dir() || !(plain || found.ino() == SUBVOLUME_INODE) {
        return Err(SnapError::new(
            "snapshot_failed",
            format!("{} is not the snapshot that was made", snapshot.display()),
        ));
    }
    Ok((found.dev(), found.ino()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Binds with nothing to bind, the user mapped in a user namespace: only the namespaces.
    pub(crate) fn user_binds() -> Binds {
        let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
        Binds {
            user: Some((
                CString::new(format!("{uid} {uid} 1")).unwrap(),
                CString::new(format!("{gid} {gid} 1")).unwrap(),
            )),
            ..Binds::default()
        }
    }

    #[test]
    fn links_of_descriptors() {
        let mut buffer = [0u8; 32];
        assert_eq!(fd_link(&mut buffer, 0), c"/proc/self/fd/0");
        assert_eq!(fd_link(&mut buffer, 7), c"/proc/self/fd/7");
        assert_eq!(fd_link(&mut buffer, 1_234_567), c"/proc/self/fd/1234567");
        assert_eq!(fd_link(&mut buffer, i32::MAX), c"/proc/self/fd/2147483647");
        let mut binds = Binds::default();
        assert!(binds.add(Path::new("/nonexistent"), Path::new("/x"), None).is_err());
        binds.add(Path::new("/"), Path::new("/x"), None).unwrap();
        assert_eq!(binds.pairs, vec![(c"/".to_owned(), c"/x".to_owned())]);
    }

    #[test]
    fn a_bind_is_of_the_folder_that_was_made() {
        let mut probe = std::process::Command::new("/bin/true");
        user_binds().apply(&mut probe);
        if !probe.status().is_ok_and(|s| s.success()) {
            eprintln!("no user namespaces here: the binds are not tried");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (snapshot, folder, other) = (
            dir.path().join("snapshot"),
            dir.path().join("folder"),
            dir.path().join("other"),
        );
        for (made, file) in [
            (&snapshot, "from-the-snapshot"),
            (&folder, "live"),
            (&other, "of-another-folder"),
        ] {
            std::fs::create_dir_all(made).unwrap();
            std::fs::write(made.join(file), "x").unwrap();
        }
        let found = std::fs::metadata(&snapshot).unwrap();
        let pin = Some((found.dev(), found.ino()));
        let list = |pin: Option<(u64, u64)>| {
            let mut binds = user_binds();
            binds.add(&snapshot, &folder, pin).unwrap();
            let mut command = std::process::Command::new("/bin/ls");
            command.arg(&folder).stderr(std::process::Stdio::null());
            binds.apply(&mut command);
            command
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        // The folder that was made is bound, here as in a namespace without a pin.
        assert_eq!(list(pin).unwrap(), "from-the-snapshot");
        assert_eq!(list(None).unwrap(), "from-the-snapshot");
        // A link to another folder put at its name since: the program does not start.
        std::fs::rename(&snapshot, dir.path().join("away")).unwrap();
        std::os::unix::fs::symlink(&other, &snapshot).unwrap();
        assert_eq!(list(pin).unwrap_err().raw_os_error(), Some(nix::libc::ESTALE));
        // Without the pin it would have read the other folder: what the pin is for.
        assert_eq!(list(None).unwrap(), "of-another-folder");
        // What is made and what is not the service's own.
        let made = dir.path().join(SNAPSHOT_DIR);
        assert_eq!(own_folder(&made), Ok(false));
        std::fs::DirBuilder::new().mode(0o700).create(&made).unwrap();
        assert_eq!(own_folder(&made), Ok(true));
        std::fs::set_permissions(&made, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(own_folder(&made).unwrap_err().text.contains("is not a folder QuickRest made"));
        std::fs::remove_dir(&made).unwrap();
        std::os::unix::fs::symlink(&other, &made).unwrap();
        assert!(own_folder(&made).is_err());
        // A snapshot is a folder, the top of a subvolume; never a link.
        assert!(identity(&snapshot, true).is_err());
        assert_eq!(
            identity(&other, true),
            Ok((found.dev(), std::fs::metadata(&other).unwrap().ino()))
        );
        assert!(identity(&other, false).is_err(), "inode 256 only on a subvolume");
    }

    #[test]
    fn mount_table() {
        let text = "\
22 1 0:21 / / rw,relatime shared:1 - btrfs /dev/sda2 rw,subvol=/@
30 22 0:40 / /mnt/tank rw shared:5 - zfs tank rw,xattr
31 30 0:41 / /mnt/tank/my\\040data rw shared:6 - zfs tank/my\\040data rw
32 22 0:42 / /mnt/tank rw - ext4 /dev/sdb1 rw
bad line
";
        let mounts = parse_mountinfo(text);
        assert_eq!(mounts.len(), 4);
        assert_eq!(mounts[2].point, PathBuf::from("/mnt/tank/my data"));
        assert_eq!(mounts[2].source, "tank/my data");
        assert_eq!(mount_of(&mounts, Path::new("/home/x")).unwrap().fstype, "btrfs");
        assert_eq!(
            mount_of(&mounts, Path::new("/mnt/tank/my data/f")).unwrap().source,
            "tank/my data"
        );
        // Mounted over at the same place: the last one.
        assert_eq!(mount_of(&mounts, Path::new("/mnt/tank/a")).unwrap().fstype, "ext4");
        // Not a prefix of the name: /mnt/tanks is not under /mnt/tank.
        assert_eq!(mount_of(&mounts, Path::new("/mnt/tanks")).unwrap().fstype, "btrfs");
        assert!(mount_of(&[], Path::new("/x")).is_none());
        assert_eq!(unescape("a\\134b\\1"), "a\\b\\1");
        assert_eq!(unescape("\\0"), "\\0");
    }

    #[test]
    fn sources_of_paths() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().to_path_buf();
        std::fs::create_dir_all(top.join("data/inner")).unwrap();
        let line = |id: u32, point: &Path, fstype: &str, source: &str| {
            format!("{id} 1 0:{id} / {} rw - {fstype} {source} rw\n", point.display())
        };
        let text = [
            line(1, Path::new("/"), "ext4", "/dev/sda1"),
            line(2, &top, "btrfs", "/dev/sdb"),
            line(3, &top.join("data/inner"), "zfs", "tank/inner"),
            line(4, &top.join("data/inner/proc"), "proc", "proc"),
        ]
        .concat();
        let mounts = parse_mountinfo(&text);
        let data = top.join("data").to_string_lossy().into_owned();
        // A btrfs folder that is not a subvolume's top: the mount's top.
        let found = plan_sources(&mounts, std::slice::from_ref(&data), false, &[]).unwrap();
        assert_eq!(found, vec![(top.clone(), Source::Btrfs)]);
        let found = plan_sources(&mounts, &[data.clone(), data.clone()], true, &[]).unwrap();
        assert_eq!(
            found,
            vec![
                (top.clone(), Source::Btrfs),
                (top.join("data/inner"), Source::Zfs("tank/inner".into())),
                (top.join("data/inner/proc"), Source::Live),
            ]
        );
        let err = plan_sources(&mounts, &["/etc".to_string()], false, &[]).unwrap_err();
        assert_eq!(err.code, "snapshot_unsupported");
        assert!(err.text.contains("ext4"), "{}", err.text);
        assert_eq!(
            plan_sources(&[], &["/etc".to_string()], false, &[]).unwrap_err().code,
            "snapshot_unsupported"
        );
        // What is bound: each source over its folder, parents first.
        let reads = binds_of(&found, std::slice::from_ref(&data), "snap").unwrap();
        assert_eq!(
            reads,
            vec![
                (top.join(SNAPSHOT_DIR).join("snap"), top.clone()),
                (top.join("data/inner/.zfs/snapshot/snap"), top.join("data/inner")),
                (top.join("data/inner/proc"), top.join("data/inner/proc")),
            ]
        );
        // The system's own filesystem: nothing is bound over "/" (restic would still read
        // the live files); each path gets its folder of the snapshot, a file its folder's.
        std::fs::write(top.join("data/file.txt"), "x").unwrap();
        let system = vec![
            (PathBuf::from("/"), Source::Zfs("rpool/root".into())),
            (top.join("data/inner"), Source::Btrfs),
        ];
        let inside = |path: &Path| Path::new("/.zfs/snapshot/snap").join(path.strip_prefix("/").unwrap());
        let wanted = [
            top.join("data/file.txt"),
            top.join("data"),
            top.clone(),
            top.join("data/inner/deep"),
        ]
        .map(|p| p.to_string_lossy().into_owned());
        let reads = binds_of(&system, &wanted, "snap").unwrap();
        assert_eq!(
            reads,
            vec![
                (inside(&top), top.clone()),
                (inside(&top.join("data")), top.join("data")),
                (top.join("data/inner").join(SNAPSHOT_DIR).join("snap"), top.join("data/inner")),
            ]
        );
        assert!(reads.iter().all(|(_, onto)| onto != Path::new("/")));
        for path in ["/", "/no-such-file-at-the-top"] {
            let err = binds_of(&system, &[path.to_string()], "snap").unwrap_err();
            assert_eq!(err.code, "snapshot_unsupported", "{path}");
        }
        assert_eq!(subvolume_of(&top.join("data/inner"), &top), top);
        assert_eq!(subvolume_of(Path::new("/"), Path::new("/x")), PathBuf::from("/"));
    }

    /// The subvolumes inside a folder come from their IDs, at any depth, and their paths from
    /// btrfs's resolving (from the filesystem's top): the paths `subvolume list` writes are
    /// from the subvolume asked about for those below it, as btrfs-progs 6 writes them.
    #[test]
    fn subvolumes_inside_a_folder() {
        // Listed from /home, where "@home" (257) is mounted.
        let listed = "ID 256 gen 1403 top level 5 path @\n\
                      ID 257 gen 1403 top level 5 path @home\n\
                      ID 262 gen 24 top level 257 path alice/.cache\n\
                      ID 263 gen 25 top level 257 path vm images/disk one\n\
                      ID 264 gen 25 top level 256 path @/var/lib/machines\n\
                      ID 266 gen 30 top level 262 path alice/.cache/deep\n\
                      not a line of the list\n";
        let tree = subvolume_tree(listed);
        assert_eq!(tree.len(), 6);
        assert_eq!(descendants(&tree, 257), vec![262, 263, 266]);
        assert_eq!(descendants(&tree, 262), vec![266]);
        assert_eq!(descendants(&tree, 5), vec![256, 257, 262, 263, 264, 266]);
        assert!(descendants(&tree, 999).is_empty());
        assert!(descendants(&subvolume_tree(""), 5).is_empty());
        // A loop btrfs never makes still ends.
        assert_eq!(descendants(&[(300, 301), (301, 300)], 300), vec![301]);

        let home = Path::new("/home");
        let top = Path::new("@home");
        assert_eq!(
            inside_folder("@home/alice/.cache\n", top, home),
            Some(home.join("alice/.cache"))
        );
        assert_eq!(
            inside_folder("@home/vm images/disk one", top, home),
            Some(home.join("vm images/disk one"))
        );
        assert_eq!(inside_folder("@/var/lib/machines", top, home), None);
        assert_eq!(inside_folder("@home", top, home), None);
        assert_eq!(inside_folder("@home/.quickrest-snapshots/quickrest-p-1", top, home), None);
        assert_eq!(
            inside_folder("@home/alice/.cache/.quickrest-snapshots/quickrest-p-1", top, home),
            None
        );
        // A folder inside the subvolume: only what is inside it.
        let alice = home.join("alice");
        assert_eq!(
            inside_folder("@home/alice/.cache", Path::new("@home/alice"), &alice),
            Some(alice.join(".cache"))
        );
        assert_eq!(
            inside_folder("@home/vm images/disk one", Path::new("@home/alice"), &alice),
            None
        );
        // The whole filesystem mounted: every path is inside.
        assert_eq!(
            inside_folder("data/vms", Path::new(""), Path::new("/mnt")),
            Some(PathBuf::from("/mnt/data/vms"))
        );
        // What of the filesystem a mount shows.
        let mounts = parse_mountinfo("36 1 0:31 /@home /home rw,noatime shared:1 - btrfs /dev/sda2 rw,subvol=/@home\n");
        assert_eq!((mounts[0].root.as_str(), mounts[0].point.as_path()), ("/@home", home));
    }

    #[test]
    fn programs_found() {
        let tools = Tools::system();
        assert_eq!(tools.mountinfo, PathBuf::from(MOUNTINFO));
        assert!(tools.btrfs.is_empty() || Path::new(&tools.btrfs).is_file());
        assert!(!filesystem_of(&tools, Path::new("/")).is_empty());
        let none = Tools::default();
        assert_eq!(filesystem_of(&none, Path::new("/")), "");
        assert!(!possible(&none, &["/".to_string()]));
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("mountinfo");
        std::fs::write(
            &table,
            "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / /mnt/tank rw - zfs tank rw\n",
        )
        .unwrap();
        let tools = Tools {
            mountinfo: table,
            ..Tools::default()
        };
        assert!(possible(&tools, &["/mnt/tank/data".to_string()]));
        assert!(possible(&tools, &["/mnt".to_string()]));
        assert!(!possible(&tools, &["/home".to_string()]));
        assert!(!possible(&tools, &[]));
        assert_eq!(
            filesystems(&tools, &["/mnt".to_string(), "/mnt/tank".to_string()]),
            vec!["zfs"]
        );
        // What an install lacks is said before the first backup: the namespace, the
        // program, zfs's device.
        let zfs = ["zfs"];
        assert_eq!(problem(&tools, &zfs), "snapshot_no_namespace");
        assert_eq!(problem(&tools, &[] as &[&str]), "");
        let mut tools = Tools {
            namespace: true,
            ..tools
        };
        assert_eq!(problem(&tools, &zfs), "snapshot_no_program");
        tools.zfs = "/sbin/zfs".into();
        tools.zfs_device = dir.path().join("zfs-device");
        assert_eq!(problem(&tools, &zfs), "snapshot_no_device");
        assert_eq!(problem(&tools, &["btrfs"]), "snapshot_no_program");
        std::fs::write(&tools.zfs_device, "").unwrap();
        tools.btrfs = "/bin/btrfs".into();
        assert_eq!(problem(&tools, &["btrfs", "zfs"]), "");
        // The try itself answers, whatever this machine allows, and the same each time.
        assert_eq!(namespace_allowed(), namespace_allowed());
    }

    #[tokio::test]
    async fn tools_that_fail() {
        assert_eq!(run_tool("", &["x"]).await.unwrap_err().code, "snapshot_failed");
        let err = run_tool("/nonexistent/zfs", &["list"]).await.unwrap_err();
        assert!(err.text.contains("cannot run"), "{}", err.text);
        let err = run_tool("/bin/sh", &["-c", "echo oops >&2; exit 2"]).await.unwrap_err();
        assert!(err.text.ends_with(": oops"), "{}", err.text);
        assert_eq!(run_tool("/bin/sh", &["-c", "echo fine"]).await.unwrap(), "fine\n");
        // More than is read: an error, never a list cut short.
        let endless = "head -c 20000000 /dev/zero";
        let err = run_tool("/bin/sh", &["-c", endless]).await.unwrap_err();
        assert!(err.text.contains("too long"), "{}", err.text);
        let tools = Tools {
            mountinfo: PathBuf::from("/nonexistent"),
            ..Tools::default()
        };
        assert_eq!(
            take(&tools, &["/x".into()], &[], "p", 1, false).await.unwrap_err().code,
            "snapshot_unsupported"
        );
    }
}
