//! What a folder or a storage stands on: the disks of this machine under its filesystem, a
//! server, a cloud. What stands on the same is lost together, and a backup is there for that
//! very day: the plan editor says so before a plan is saved (api/plans.rs), and the report
//! which copies are off this machine (rpo.rs).
//!
//! Only the mounts, fstab, sysfs and udev's database are read (disks.rs), never what the folder
//! holds: a disk that sleeps goes on sleeping, one that is mounted when needed is not mounted
//! for this, and a server that is off is not waited for. What nobody can tell is told as such,
//! and never taken for safe.

use std::collections::BTreeSet;
use std::net::{IpAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::config::Storage;
use crate::disks::{Mount, Paths, decode, mounted, mounts, properties, read, unescape};
use crate::paths::realpath;

/// How many block devices are gone down through at most: a partition of a RAID of encrypted
/// volumes of partitions is four.
const DEEPEST: usize = 12;
/// How many links are followed on the way to a folder at most, as the system does: some lead to each other.
const MOST_LINKS: usize = 40;
/// The filesystems of the network whose source names their server.
const SHARES: [&str; 5] = ["nfs", "nfs4", "cifs", "smb3", "fuse.sshfs"];
/// Those whose source names no server that one could tell, or a cloud. As the others they answer for as long as what is
/// at the other end does. Not what a virtual machine is given by its host (9p, virtiofs), which is there as long as it is.
const FAR: [&str; 12] = [
    "afs",
    "beegfs",
    "ceph",
    "fuse.ceph-fuse",
    "fuse.gcsfuse",
    "fuse.glusterfs",
    "fuse.juicefs",
    "fuse.mfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.seaweedfs",
    "lustre",
];
/// The filesystem of an automount: what it is for is mounted when something looks into it.
const WAITS: &str = "autofs";
/// The filesystems that keep no number of their files, nor when something other than what is in them
/// changed. Linux makes both up when it reads a file from the disk: at each mount, and again once it has
/// forgotten the file, they are others.
const UNNUMBERED: [&str; 3] = ["vfat", "msdos", "exfat"];

/// The filesystems in memory.
const MEMORY: [&str; 2] = ["tmpfs", "ramfs"];
/// The folder of a volume without a name, of Docker and of Podman: they call it by its ID.
static UNNAMED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("/volumes/[0-9a-f]{64}/_data(/|$)").expect("a valid expression"));
/// What is in the path of a volume of Kubernetes that goes away with its pod.
const EMPTY_DIR: &str = "/kubernetes.io~empty-dir/";
/// The filesystems with no file of anybody: the kernel makes up what is in them as one looks, or a program shows there
/// what is kept elsewhere. A file of /proc says that it has 128 TiB, and some of /sys never end.
const MADE_UP: [&str; 25] = [
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fuse.gvfsd-fuse",
    "fuse.lxcfs",
    "fuse.portal",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nfsd",
    "nsfs",
    "proc",
    "pstore",
    "resctrl",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "sysfs",
    "tracefs",
];
/// Those of them that cannot be read at all: what the session of a user shows to nobody else, root included, and a
/// namespace, which is mounted on a file, as Docker keeps those of its networks.
const CLOSED: [&str; 3] = ["fuse.gvfsd-fuse", "fuse.portal", "nsfs"];

// ---------------------------
//   Ground
// ---------------------------
/// What a folder or a storage stands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ground {
    /// Nobody can tell: an automount that no line of fstab names, folders of several
    /// filesystems joined in one.
    Unknown,
    /// The disks of this machine under its filesystem ("sda"): each of those of a RAID, of a
    /// volume or of a pool.
    Disks(BTreeSet<String>),
    /// A filesystem of this machine that does not tell its disks, by a name that all it holds
    /// shares ("zfs tank", "overlay 0:52").
    Filesystem(String),
    /// A server on the network, by the name or the address it is reached at.
    Server(String),
    /// A cloud, that names no server.
    Cloud,
}

// ---------------------------
//   Shared
// ---------------------------
/// What the files of a plan and a storage have in common, and would take both away: of several,
/// the greatest says it for all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shared {
    /// Nothing.
    None,
    /// Nobody can tell.
    Unknown,
    /// The disk.
    Disk,
    /// The disks: a RAID, a pool.
    Disks,
    /// The server.
    Server,
    /// The storage itself: the files are backed up from it.
    Storage,
}

// ---------------------------
//   Ground impl
// ---------------------------
impl Ground {
    /// The one of a server; nobody can tell without a name.
    fn server(host: &str) -> Self {
        if host.is_empty() {
            Self::Unknown
        } else {
            Self::Server(host.to_string())
        }
    }

    /// Whether it is off this machine: a cloud, a server that is not this very machine.
    pub fn offsite(&self) -> bool {
        match self {
            Self::Server(host) => !is_here(host),
            Self::Cloud => true,
            Self::Unknown | Self::Disks(_) | Self::Filesystem(_) => false,
        }
    }

    /// What this one and the ground of a storage have in common. addresses gives those of a
    /// server's name: two names may be of the same one.
    ///
    /// Disks of which only some are the same are not told: a mirror survives one of its own,
    /// a volume over two disks does not. Nor are two clouds, that may be the same account.
    pub fn shared(&self, storage: &Self, addresses: &dyn Fn(&str) -> Vec<IpAddr>) -> Shared {
        match (self, storage) {
            (Self::Disks(a), Self::Disks(b)) if a == b && a.len() == 1 => Shared::Disk,
            (Self::Disks(a), Self::Disks(b)) if a == b => Shared::Disks,
            (Self::Disks(a), Self::Disks(b)) if a.is_disjoint(b) => Shared::None,
            (Self::Filesystem(a), Self::Filesystem(b)) if a == b => {
                if a.starts_with("zfs ") {
                    Shared::Disks
                } else {
                    Shared::Disk
                }
            }
            (Self::Server(a), Self::Server(b)) => same_server(a, b, addresses),
            // The disks of this machine and a server: apart, unless the server is this machine.
            (Self::Server(host), Self::Disks(_) | Self::Filesystem(_))
            | (Self::Disks(_) | Self::Filesystem(_), Self::Server(host))
                if !is_here(host) =>
            {
                Shared::None
            }
            (Self::Cloud, other) | (other, Self::Cloud) if !matches!(other, Self::Cloud | Self::Unknown) => Shared::None,
            _ => Shared::Unknown,
        }
    }
}

// ---------------------------
//   same_server
// ---------------------------
/// Whether two servers are the same, by their names or by the addresses of those.
fn same_server(a: &str, b: &str, addresses: &dyn Fn(&str) -> Vec<IpAddr>) -> Shared {
    if a.eq_ignore_ascii_case(b) {
        return Shared::Server;
    }
    let (a, b) = (addresses(a), addresses(b));
    if a.is_empty() || b.is_empty() {
        Shared::Unknown
    } else if a.iter().any(|one| b.contains(one)) {
        Shared::Server
    } else {
        Shared::None
    }
}

// ---------------------------
//   addresses
// ---------------------------
/// The addresses of a server's name; none when it is not found (blocking: it asks the DNS).
pub fn addresses(host: &str) -> Vec<IpAddr> {
    (host, 0_u16)
        .to_socket_addrs()
        .map(|found| found.map(|address| address.ip()).collect())
        .unwrap_or_default()
}

// ---------------------------
//   is_here
// ---------------------------
/// Whether a server is this very machine: localhost, its own name, one of its addresses. A name
/// of the network that leads here is not looked up, and a container does not know its host's.
fn is_here(host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") || name == crate::syslog::host_name().to_ascii_lowercase() {
        return true;
    }
    // Only an address of this machine can be taken by a socket of it.
    name.parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback() || UdpSocket::bind((address, 0)).is_ok())
}

// ---------------------------
//   holding
// ---------------------------
/// The mount that holds folder: the one of the longest point; of two at the same point the last
/// one hides the other (an automount, and what it mounted there).
fn holding<'a>(mounted: &'a [Mount], folder: &Path) -> Option<&'a Mount> {
    let holds = mounted.iter().filter(|mount| folder.starts_with(&mount.point));
    holds.max_by_key(|mount| mount.point.len())
}

/// The same of a table of the mounts.
fn holding_now(paths: &Paths, folder: &Path) -> Option<Mount> {
    holding(&mounts(&read(&paths.mountinfo)), folder).cloned()
}

// ---------------------------
//   told_by_path
// ---------------------------
/// Whether the path of a folder alone tells what it stands on: it is on a share, or on an
/// automount that waits. To look into it would wait for a server that is off, or mount a disk.
pub fn told_by_path(paths: &Paths, folder: &Path) -> bool {
    on_share(paths, folder).is_some()
}

// ---------------------------
//   share_at
// ---------------------------
/// Where the share, or the automount that waits, that holds a folder is mounted; None of any other folder. mountinfo is
/// /proc/self/mountinfo: nothing is looked at, not even whether a link leads elsewhere.
pub fn share_at(mountinfo: &str, folder: &Path) -> Option<String> {
    share_of(&mounts(mountinfo), folder).map(|mount| mount.point.clone())
}

/// The mount of the share, or of the automount that waits, that holds a folder as it is written.
fn share_of<'a>(mounted: &'a [Mount], folder: &Path) -> Option<&'a Mount> {
    holding(mounted, folder).filter(|mount| mount.fs_type == WAITS || is_far(mount))
}

/// Whether what is mounted is not on this machine: a server that is off keeps whoever looks there waiting. Some say it
/// only by an address for a source, whatever they are (WebDAV, FTP).
fn is_far(mount: &Mount) -> bool {
    let kind = mount.fs_type.as_str();
    SHARES.contains(&kind) || FAR.contains(&kind) || mount.source.contains("://")
}

// ---------------------------
//   shares
// ---------------------------
/// Where shares are mounted, but for those that another mount hides. mountinfo is /proc/self/mountinfo.
pub fn shares(mountinfo: &str) -> Vec<PathBuf> {
    let mounted = mounts(mountinfo);
    let mut found: Vec<PathBuf> = mounted
        .iter()
        .filter(|mount| is_far(mount) && holding(&mounted, Path::new(&mount.point)) == Some(*mount))
        .map(|mount| PathBuf::from(&mount.point))
        .collect();
    found.sort();
    found.dedup();
    found
}

// ---------------------------
//   on_share
// ---------------------------
/// The path of a folder that is on a share, or on an automount that waits, with the links that lead there followed: none
/// inside of it, since nobody looks into it. None of any other folder.
fn on_share(paths: &Paths, folder: &Path) -> Option<PathBuf> {
    let mounted = mounts(&read(&paths.mountinfo));
    let steps = |path: &Path| {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_os_string()).collect::<Vec<_>>()
    };
    // What is left to go through, the next one last.
    let mut left = steps(folder);
    let (mut path, mut links) = (PathBuf::new(), 0);
    while let Some(step) = left.pop() {
        if step == ".." {
            path.pop();
            continue;
        }
        // The one of the top of the machine takes the place of all.
        path.push(&step);
        // Before anything is asked of it: a share answers for the folder it is mounted at too.
        if share_of(&mounted, &path).is_some() {
            return Some(left.iter().rev().fold(path, |whole, step| whole.join(step)));
        }
        // Where a test has shares in a table of its own.
        #[cfg(test)]
        if !paths.mountinfo.starts_with("/proc") {
            crate::alive::tests::nobody_waits_at(&path);
        }
        if let Ok(target) = std::fs::read_link(&path) {
            links += 1;
            if links > MOST_LINKS {
                return None;
            }
            path.pop();
            left.extend(steps(&target));
        }
    }
    None
}

// ---------------------------
//   share_over
// ---------------------------
/// Where the share, or the automount that waits, that a folder is on is mounted, over links too; None of any other folder.
/// Nobody looks into it.
pub fn share_over(paths: &Paths, folder: &Path) -> Option<PathBuf> {
    let folder = on_share(paths, folder)?;
    Some(holding_now(paths, &folder).map_or(folder, |mount| PathBuf::from(mount.point)))
}

// ---------------------------
//   real
// ---------------------------
/// The path of a folder with its links followed, but for what is on a share or on an automount that waits.
pub fn real(paths: &Paths, folder: &Path) -> PathBuf {
    on_share(paths, folder).unwrap_or_else(|| realpath(folder))
}

// ---------------------------
//   inside
// ---------------------------
/// Whether a folder goes away with the container that QuickRest runs in: it is among the files of the container itself,
/// in memory, or in a volume that nobody gave a name, as Docker makes one where nothing is mounted. The next container
/// has none of it, but for such a volume, that docker compose hands on when it makes another at once. A folder that is
/// not there yet is told by where it would be; one that is not in a container never is.
pub fn inside(paths: &Paths, folder: &Path) -> bool {
    let goes = |mount: Mount| {
        mount.point == "/"
            || MEMORY.contains(&mount.fs_type.as_str())
            || UNNAMED.is_match(&mount.root)
            || mount.root.contains(EMPTY_DIR)
    };
    paths.contained && holding_now(paths, folder).is_some_and(goes)
}

// ---------------------------
//   seen_at
// ---------------------------
/// Every path at which a folder, that it really is, is seen: its own first, then each other one where the same part of its
/// filesystem is mounted. A container may be given a folder of the machine twice, alone and inside another one: the
/// repositories at /repositories, and again in the home of who keeps the files of QuickRest there. mounted are the mounts
/// of this machine, that tell it: nothing of the folder is read.
pub fn seen_at(mounted: &[Mount], folder: &Path) -> Vec<PathBuf> {
    let joined = |over: &str, inner: &Path| Path::new(over).join(inner).components().collect::<PathBuf>();
    let mut found = vec![folder.to_path_buf()];
    let Some(mount) = holding(mounted, folder) else {
        return found;
    };
    let inner = folder.strip_prefix(&mount.point).unwrap_or(folder);
    let place = joined(&mount.root, inner);
    for other in mounted.iter().filter(|other| other.number == mount.number) {
        let Ok(inner) = place.strip_prefix(&other.root) else {
            continue;
        };
        let path = joined(&other.point, inner);
        // Another mount over it, or over a folder above it, hides it.
        let shown = holding(mounted, &path) == Some(other);
        if shown && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

// ---------------------------
//   MadeUp
// ---------------------------
/// A place among folders where no file is anybody's (MADE_UP).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MadeUp {
    /// Its path.
    pub path: String,
    /// Whether nothing of it can be read, not even that it is a folder (CLOSED).
    pub closed: bool,
}

// ---------------------------
//   MadeUp impl
// ---------------------------
impl MadeUp {
    /// The pattern that leaves it out of a backup. The folder itself stays, with nothing in it: a machine that is
    /// restored needs it, to mount the same there at its start.
    pub fn pattern(&self) -> String {
        let place = crate::restoring::literal(&self.path);
        if self.closed {
            place
        } else {
            format!("{}/*", place.trim_end_matches('/'))
        }
    }
}

// ---------------------------
//   made_up
// ---------------------------
/// What in a folder, as it really is, no backup should read (MADE_UP): each place that holds such, but for those inside
/// another one; or the folder itself, when it is in one of them. mountinfo is /proc/self/mountinfo.
pub fn made_up(mountinfo: &str, folder: &Path) -> Vec<MadeUp> {
    let is = |mount: &&Mount| MADE_UP.contains(&mount.fs_type.as_str());
    let of = |mount: &Mount, path: &Path| MadeUp {
        path: path.to_string_lossy().into_owned(),
        closed: CLOSED.contains(&mount.fs_type.as_str()),
    };
    let mounted = mounts(mountinfo);
    if let Some(mount) = holding(&mounted, folder).filter(is) {
        return vec![of(mount, folder)];
    }
    // Of two at the same point the last one hides the other.
    let shown = |mount: &&Mount| mounted.iter().rfind(|other| other.point == mount.point) == Some(*mount);
    let inside = mounted.iter().filter(|mount| Path::new(&mount.point).starts_with(folder));
    let mut found: Vec<MadeUp> = inside
        .filter(is)
        .filter(shown)
        .map(|mount| of(mount, Path::new(&mount.point)))
        .collect();
    found.sort();
    found.dedup();
    let all = found.clone();
    let outer = |one: &MadeUp| {
        all.iter()
            .any(|other| other != one && Path::new(&one.path).starts_with(&other.path))
    };
    found.retain(|one| !outer(one));
    found
}

// ---------------------------
//   Stand
// ---------------------------
/// What is mounted where a folder is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stand {
    /// The point it is mounted at: the folder, or one it is in.
    pub point: String,
    /// What is mounted there, as the mount or fstab says it: "/dev/sdb1", "nas:/films".
    pub source: String,
    /// The UUID of its filesystem, "" when it cannot be told: a disk may have another name at each
    /// start of the machine.
    pub uuid: String,
}

// ---------------------------
//   Stand impl
// ---------------------------
impl Stand {
    /// Whether another one is the same: at the same point, and the same filesystem where that can be
    /// told. What the machine itself starts from is always there, whatever it is called.
    pub fn is(&self, other: &Self) -> bool {
        let same = if self.uuid.is_empty() || other.uuid.is_empty() {
            self.source == other.source
        } else {
            self.uuid == other.uuid
        };
        self.point == other.point && (same || self.point == "/")
    }
}

// ---------------------------
//   stands
// ---------------------------
/// What folder stands on now; None for an automount that waits, of which nobody can tell.
pub fn stands(paths: &Paths, folder: &Path) -> Option<Stand> {
    let mount = holding_now(paths, folder).filter(|mount| mount.fs_type != WAITS)?;
    let uuid = device_of(paths, &mount).and_then(|name| record(paths, &name).remove("ID_FS_UUID"));
    Some(Stand {
        point: mount.point,
        source: mount.source,
        uuid: uuid.unwrap_or_default(),
    })
}

// ---------------------------
//   unnumbered
// ---------------------------
/// Whether all that folder holds is on filesystems that do not number their files (UNNUMBERED): the one it
/// is on, and those mounted inside it.
pub fn unnumbered(paths: &Paths, folder: &Path) -> bool {
    let numbered = |mount: &Mount| !UNNUMBERED.contains(&mount.fs_type.as_str());
    let mounted = mounts(&read(&paths.mountinfo));
    let Some(own) = holding(&mounted, folder).filter(|own| !numbered(own)) else {
        return false;
    };
    let inside = |mount: &Mount| mount.point != own.point && Path::new(&mount.point).starts_with(folder);
    !mounted.iter().any(|mount| inside(mount) && numbered(mount))
}

// ---------------------------
//   filesystem_of
// ---------------------------
/// Where the filesystem that holds folder begins, going up from it, as restic tells one from
/// another (--one-file-system): by the device each folder is on, which a subvolume of a btrfs has
/// of its own. Of a share, which is not looked into, where it is mounted.
pub fn filesystem_of(paths: &Paths, folder: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt as _;
    if let Some(share) = share_over(paths, folder) {
        return share;
    }
    let device = |path: &Path| std::fs::metadata(path).ok().map(|found| found.dev());
    let own = device(folder);
    let same = folder.ancestors().take_while(|above| device(above) == own);
    same.last().unwrap_or(folder).to_path_buf()
}

// ---------------------------
//   mount_of
// ---------------------------
/// The mount that holds folder; for an automount that waits, what fstab mounts there.
fn mount_of(paths: &Paths, folder: &Path) -> Option<Mount> {
    let holds = holding_now(paths, folder)?;
    if holds.fs_type != WAITS {
        return Some(holds);
    }
    let fstab = read(&paths.fstab);
    let line = fstab.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(|line| {
        let mut fields = line.split_whitespace();
        let (source, point, fs_type) = (fields.next()?, fields.next()?, fields.next()?);
        (unescape(point) == holds.point).then(|| (unescape(source), fs_type.to_string()))
    });
    Some(match line {
        Some((source, fs_type)) => Mount {
            fs_type,
            source,
            ..holds
        },
        None => holds,
    })
}

// ---------------------------
//   of_folder
// ---------------------------
/// What folder stands on, its links followed where one can look (real).
pub fn of_folder(paths: &Paths, folder: &Path) -> Ground {
    of_path(paths, &real(paths, folder))
}

// ---------------------------
//   of_path
// ---------------------------
/// What path stands on, as it is written.
fn of_path(paths: &Paths, path: &Path) -> Ground {
    let Some(mount) = mount_of(paths, path) else {
        return Ground::Unknown;
    };
    match mount.fs_type.as_str() {
        share if SHARES.contains(&share) => Ground::server(server_of(&mount.source)),
        "zfs" => {
            let pool = mount.source.split('/').next().unwrap_or_default();
            let disks = disks_of_pool(paths, pool);
            if disks.is_empty() {
                Ground::Filesystem(format!("zfs {pool}"))
            } else {
                Ground::Disks(disks)
            }
        }
        // Folders of other filesystems joined in one, a cloud: it may be anywhere. (fuseblk is
        // a disk all the same: NTFS, exFAT.)
        WAITS | "fuse" => Ground::Unknown,
        fuse if fuse.starts_with("fuse.") => Ground::Unknown,
        other => match device_of(paths, &mount) {
            Some(name) => of_device(paths, &name),
            None => Ground::Filesystem(format!("{other} {}", mount.number)),
        },
    }
}

/// What a block device stands on: its disks and, for a btrfs, those of its other devices.
fn of_device(paths: &Paths, name: &str) -> Ground {
    let devices = devices_of_btrfs(paths, name).unwrap_or_else(|| vec![name.to_string()]);
    Ground::Disks(devices.iter().flat_map(|one| disks_under(paths, one, DEEPEST)).collect())
}

// ---------------------------
//   of_storage
// ---------------------------
/// What a storage stands on: its server, what its folder is on or, for a disk plugged in when
/// needed, the disk of its UUID, mounted or not. One that is not plugged in is a disk of its
/// own: nothing that is here now is on it.
pub fn of_storage(paths: &Paths, storage: &Storage) -> Ground {
    if storage.kind != "local" {
        return storage.server().map_or(Ground::Cloud, |host| Ground::server(&host));
    }
    let folder = Path::new(&storage.location);
    if storage.disk_uuid.is_empty() {
        return of_folder(paths, folder);
    }
    if let Some(name) = device_with(paths, &storage.disk_uuid) {
        return of_device(paths, &name);
    }
    if names_in(&paths.udev).is_some_and(|records| !records.is_empty()) {
        return Ground::Disks(BTreeSet::from([format!("{} away", storage.disk_uuid)]));
    }
    // Without udev's database (in a container) only its mount tells which it is.
    if mounted(paths, &storage.location) {
        of_path(paths, folder)
    } else {
        Ground::Unknown
    }
}

// ---------------------------
//   offsite
// ---------------------------
/// Whether a storage is off this machine: a cloud, a server, a folder that is a share of one.
/// The configuration tells it each time it is read: its disks are not looked for.
pub fn offsite(paths: &Paths, storage: &Storage) -> bool {
    if storage.kind != "local" {
        return of_storage(paths, storage).offsite();
    }
    mount_of(paths, Path::new(&storage.location))
        .is_some_and(|mount| SHARES.contains(&mount.fs_type.as_str()) && Ground::server(server_of(&mount.source)).offsite())
}

// ---------------------------
//   server_of
// ---------------------------
/// The server in the source of a share: "nas:/export", "//nas/share", "me@nas:/folder".
fn server_of(source: &str) -> &str {
    let source = source.trim_start_matches('/');
    let host = source.rsplit_once('@').map_or(source, |(_, after)| after);
    // An IPv6 address holds colons, and is between brackets.
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next(),
        None => host.split([':', '/']).next(),
    };
    name.unwrap_or_default()
}

// ---------------------------
//   devices
// ---------------------------
/// The names of the block devices, as sysfs has them.
fn devices(paths: &Paths) -> Vec<String> {
    names_in(&paths.block).unwrap_or_default()
}

/// The names of what is in a folder; None when it cannot be read.
fn names_in(folder: &Path) -> Option<Vec<String>> {
    let entries = std::fs::read_dir(folder).ok()?;
    Some(
        entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
    )
}

// ---------------------------
//   device_of
// ---------------------------
/// The block device of a mount, by its name in sysfs: the one of its number or, for a
/// filesystem that hides it (btrfs) and for one that waits to be mounted, the one it is
/// mounted from.
fn device_of(paths: &Paths, mount: &Mount) -> Option<String> {
    let find = |file: &str, text: &str| {
        devices(paths)
            .into_iter()
            .find(|name| read(&paths.block.join(name).join(file)).trim() == text)
    };
    if !mount.number.starts_with("0:") {
        return find("dev", &mount.number);
    }
    let of_uuid = ["UUID=", "/dev/disk/by-uuid/"]
        .iter()
        .find_map(|by| mount.source.strip_prefix(by));
    if let Some(uuid) = of_uuid {
        return device_with(paths, uuid.trim_matches('"'));
    }
    let source = mount.source.strip_prefix("/dev/")?;
    match source.strip_prefix("mapper/") {
        Some(volume) => find("dm/name", volume),
        None => (!source.contains('/') && paths.block.join(source).exists()).then(|| source.to_string()),
    }
}

// ---------------------------
//   device_with
// ---------------------------
/// The block device with the filesystem of this UUID, by its name in sysfs, as udev's database
/// knows it. None when it is not plugged in, or there is no database.
fn device_with(paths: &Paths, uuid: &str) -> Option<String> {
    devices(paths).into_iter().find(|name| {
        let known = record(paths, name).get("ID_FS_UUID").cloned();
        known.is_some_and(|known| known.eq_ignore_ascii_case(uuid))
    })
}

/// The properties of a block device in udev's database; none when it has no record.
fn record(paths: &Paths, name: &str) -> std::collections::HashMap<String, String> {
    let number = read(&paths.block.join(name).join("dev"));
    properties(&read(&paths.udev.join(format!("b{}", number.trim()))))
}

// ---------------------------
//   devices_of_btrfs
// ---------------------------
/// The block devices of the btrfs that has the one of this name among its own: a mount tells
/// one of them alone. None when no btrfs has it.
fn devices_of_btrfs(paths: &Paths, name: &str) -> Option<Vec<String>> {
    names_in(&paths.btrfs)?
        .iter()
        .filter_map(|id| names_in(&paths.btrfs.join(id).join("devices")))
        .find(|devices| devices.iter().any(|one| one == name))
}

// ---------------------------
//   disks_of_pool
// ---------------------------
/// The disks of a ZFS pool, whose members udev's database knows by its name; none where there
/// is no database (a container).
fn disks_of_pool(paths: &Paths, pool: &str) -> BTreeSet<String> {
    let member = |name: &String| {
        let found = record(paths, name);
        let label = found
            .get("ID_FS_LABEL_ENC")
            .map(|label| decode(label))
            .or_else(|| found.get("ID_FS_LABEL").cloned());
        found.get("ID_FS_TYPE").is_some_and(|fs_type| fs_type == "zfs_member") && label.as_deref() == Some(pool)
    };
    devices(paths)
        .iter()
        .filter(|name| member(name))
        .flat_map(|name| disks_under(paths, name, DEEPEST))
        .collect()
}

// ---------------------------
//   disks_under
// ---------------------------
/// The disks a block device is made of: the one of a partition, those under a RAID, a volume
/// or an encrypted disk. deep: how many more to go down through.
fn disks_under(paths: &Paths, name: &str, deep: usize) -> BTreeSet<String> {
    let dir = paths.block.join(name);
    let itself = || BTreeSet::from([name.to_string()]);
    if deep == 0 {
        return itself();
    }
    // sysfs keeps a partition in the folder of its disk.
    if dir.join("partition").exists() {
        let disk = dir.canonicalize().ok().and_then(|real| {
            let disk = real.parent()?.file_name()?.to_string_lossy().into_owned();
            paths.block.join(&disk).exists().then_some(disk)
        });
        return disk.map_or_else(itself, |disk| disks_under(paths, &disk, deep - 1));
    }
    let under = names_in(&dir.join("slaves")).unwrap_or_default();
    if under.is_empty() {
        return itself();
    }
    under.iter().flat_map(|one| disks_under(paths, one, deep - 1)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::storage_from_json;
    use crate::disks::tests::paths_in;
    use serde_json::json;

    /// A block device of a test as sysfs has it: a link to its folder, a partition's in that of
    /// its disk (of), with the devices it is made of (slaves), or the name of its volume.
    fn device(paths: &Paths, name: &str, number: &str, of: &str, slaves: &[&str], volume: &str) {
        let devices = paths.block.parent().unwrap().join("devices");
        let dir = if of.is_empty() {
            devices.join(name)
        } else {
            devices.join(of).join(name)
        };
        std::fs::create_dir_all(dir.join("slaves")).unwrap();
        std::fs::write(dir.join("dev"), format!("{number}\n")).unwrap();
        if !of.is_empty() {
            std::fs::write(dir.join("partition"), "1\n").unwrap();
        }
        for slave in slaves {
            std::fs::write(dir.join("slaves").join(slave), "").unwrap();
        }
        if !volume.is_empty() {
            std::fs::create_dir_all(dir.join("dm")).unwrap();
            std::fs::write(dir.join("dm/name"), format!("{volume}\n")).unwrap();
        }
        std::os::unix::fs::symlink(&dir, paths.block.join(name)).unwrap();
    }

    /// A machine with disks of every kind, and what is mounted from them.
    fn machine(paths: &Paths) {
        for (disk, number) in [
            ("sda", "8:0"),
            ("sdb", "8:16"),
            ("sdc", "8:32"),
            ("sdd", "8:48"),
            ("sde", "8:64"),
            ("sdf", "8:80"),
        ] {
            device(paths, disk, number, "", &[], "");
        }
        for (part, number, of) in [
            ("sda1", "8:1", "sda"),
            ("sda2", "8:2", "sda"),
            ("sda3", "8:3", "sda"),
            ("sdb1", "8:17", "sdb"),
            ("sdb2", "8:18", "sdb"),
            ("sdc2", "8:34", "sdc"),
            ("sdd1", "8:49", "sdd"),
            ("sdd2", "8:50", "sdd"),
            ("sde2", "8:66", "sde"),
            ("sdf1", "8:81", "sdf"),
        ] {
            device(paths, part, number, of, &[], "");
        }
        // A mirror of two disks, with a partition of its own; an encrypted partition, a volume on it.
        device(paths, "md0", "9:0", "", &["sdc", "sdd"], "");
        device(paths, "md0p1", "259:0", "md0", &[], "");
        device(paths, "dm-0", "253:0", "", &["sda3"], "luks-1234");
        device(paths, "dm-1", "253:1", "", &["dm-0"], "vg-home");
        // Two btrfs, one of them over two disks; a ZFS pool over two, as udev knows its members.
        for (id, devices) in [("1111", vec!["sdb1"]), ("2222", vec!["sdb2", "sdc2"])] {
            std::fs::create_dir_all(paths.btrfs.join(id).join("devices")).unwrap();
            for name in devices {
                std::fs::write(paths.btrfs.join(id).join("devices").join(name), "").unwrap();
            }
        }
        std::fs::create_dir_all(paths.btrfs.join("features")).unwrap();
        for (number, fs_type, label) in [
            ("8:50", "zfs_member", "my\\x20tank"),
            ("8:66", "zfs_member", "my\\x20tank"),
            ("8:18", "btrfs", "my\\x20tank"),
        ] {
            let record = format!("E:ID_FS_TYPE={fs_type}\nE:ID_FS_LABEL=my_tank\nE:ID_FS_LABEL_ENC={label}\n");
            std::fs::write(paths.udev.join(format!("b{number}")), record).unwrap();
        }
        // A disk plugged in, and not mounted: an automount waits for it.
        std::fs::write(paths.udev.join("b8:81"), "E:ID_FS_TYPE=ext4\nE:ID_FS_UUID=abcd-1234\n").unwrap();
        let mounted = [
            ("8:2", "/", "ext4", "/dev/sda2"),
            ("8:1", "/boot", "vfat", "/dev/sda1"),
            ("253:1", "/home", "ext4", "/dev/mapper/vg-home"),
            ("0:40", "/data", "btrfs", "/dev/sdb1"),
            ("0:40", "/data/sub", "btrfs", "/dev/sdb1"),
            ("0:41", "/crypt", "btrfs", "/dev/mapper/luks-1234"),
            ("0:42", "/odd", "btrfs", "/dev/nothing-here"),
            ("0:43", "/both", "btrfs", "/dev/sdc2"),
            ("8:49", "/windows", "fuseblk", "/dev/sdd1"),
            ("259:0", "/raid", "xfs", "/dev/md0p1"),
            ("0:50", "/tank/photos", "zfs", "my\\040tank/photos"),
            ("0:51", "/tank/backup", "zfs", "my\\040tank/backup"),
            ("0:52", "/pool2/a", "zfs", "pool2/a"),
            ("0:53", "/pool2/b", "zfs", "pool2/b"),
            ("0:60", "/mnt/nas", "nfs4", "nas.lan:/export/photos"),
            ("0:61", "/mnt/share", "cifs", "//NAS.lan/share"),
            ("0:62", "/mnt/six", "nfs4", "[fd00::1]:/export"),
            ("0:63", "/mnt/ssh", "fuse.sshfs", "me@other:/files"),
            ("0:64", "/mnt/joined", "fuse.mergerfs", "a:b"),
            ("0:67", "/mnt/plain", "fuse", "x"),
            ("0:68", "/mnt/mine", "nfs4", "127.0.0.1:/srv"),
            ("0:65", "/mnt/usb", "autofs", "systemd-1"),
            ("0:69", "/mnt/later on", "autofs", "systemd-1"),
            ("0:70", "/mnt/plugged", "autofs", "systemd-1"),
            ("0:71", "/mnt/nowhere", "autofs", "systemd-1"),
            ("0:66", "/box", "overlay", "overlay"),
        ];
        let line = |(number, point, fs_type, source): &(&str, &str, &str, &str)| {
            let point = point.replace(' ', "\\040");
            format!("30 1 {number} / {point} rw - {fs_type} {source} rw\n")
        };
        std::fs::write(&paths.mountinfo, mounted.iter().map(line).collect::<String>()).unwrap();
        let fstab = "#nas.lan:/old /mnt/usb nfs4 noauto 0 0\nUUID=1234-ABCD /mnt/usb ext4 x-systemd.automount 0 0\nUUID=\"ABCD-1234\" /mnt/plugged ext4 x-systemd.automount 0 0\nnas.lan:/later /mnt/later\\040on nfs4 x-systemd.automount 0 0\nodd line\n";
        std::fs::write(&paths.fstab, fstab).unwrap();
    }

    /// The addresses of the names of a test: two of one server, one of another, none of the rest.
    fn known(host: &str) -> Vec<IpAddr> {
        let of = |text: &str| vec![text.parse().unwrap()];
        match host {
            "nas.lan" | "nas-too.lan" => vec!["fd00::9".parse().unwrap(), "192.0.2.10".parse().unwrap()],
            "192.0.2.10" => of("192.0.2.10"),
            "elsewhere.lan" => of("192.0.2.20"),
            _ => Vec::new(),
        }
    }

    /// What goes away with the container: its own files, memory, a volume that nobody named. Not what it was given of
    /// the machine, nor a volume with a name; and nothing of a machine.
    #[test]
    fn what_is_inside_the_container() {
        let dir = tempfile::tempdir().unwrap();
        let id = "4e78dd64088d59ad5bbf00b039dd6e8d79283d90f968e526dbb52bcd221a97e1";
        let volumes = "/var/lib/docker/volumes";
        let own = "/home/me/.local/share/containers/storage/volumes";
        let pods = "/var/lib/kubelet/pods/1b7c/volumes";
        let mounted = [
            ("/", "/", "overlay overlay"),
            (&format!("{volumes}/{id}/_data"), "/config", "ext4 /dev/sda1"),
            (&format!("{own}/{id}/_data"), "/rootless", "btrfs /dev/sda1"),
            (&format!("{volumes}/quickrest_config/_data"), "/named", "ext4 /dev/sda1"),
            (&format!("{volumes}/quickrest_{id}/_data"), "/named-long", "ext4 /dev/sda1"),
            ("/srv/quickrest/config", "/given", "ext4 /dev/sda1"),
            ("/", "/disk", "ext4 /dev/sdb1"),
            ("/", "/share", "nfs4 nas:/backups"),
            ("/", "/memory", "tmpfs tmpfs"),
            (&format!("{pods}/kubernetes.io~empty-dir/config"), "/pod", "ext4 /dev/sda1"),
            (&format!("{pods}/kubernetes.io~csi/pvc-9/mount"), "/claim", "ext4 /dev/sda1"),
        ];
        let line = |(root, point, rest): &(&str, &str, &str)| format!("30 1 8:1 {root} {point} rw - {rest} rw\n");
        let mut paths = paths_in(dir.path());
        std::fs::write(&paths.mountinfo, mounted.iter().map(line).collect::<String>()).unwrap();
        let goes = [
            "/repositories/disk",
            "/restore",
            "/config",
            "/config/cache",
            "/rootless",
            "/memory/x",
            "/pod",
            "/givens",
            "/",
        ];
        let stays = ["/named", "/named-long/a", "/given/repositories", "/disk", "/share", "/claim"];
        let all = |paths: &Paths, folders: &[&str], is: bool| {
            for folder in folders {
                assert_eq!(inside(paths, Path::new(folder)), is, "{folder}");
            }
        };
        all(&paths, &goes, false);
        paths.contained = true;
        all(&paths, &goes, true);
        all(&paths, &stays, false);
        // Nobody can tell without the table of the mounts.
        std::fs::write(&paths.mountinfo, "").unwrap();
        all(&paths, &goes, false);
    }

    /// What the system makes up among folders: each place by its own, but for those in another one. Not what another mount
    /// hides, nor memory, where somebody may keep files. A folder in one of them is made up as well.
    #[test]
    fn what_the_system_makes_up() {
        let mounted = [
            ("/", "ext4"),
            ("/proc", "proc"),
            ("/source", "ext4"),
            ("/source/dev", "devtmpfs"),
            ("/source/dev/shm", "tmpfs"),
            ("/source/old", "proc"),
            ("/source/old", "ext4"),
            ("/source/proc", "proc"),
            ("/source/proc/sys/fs/binfmt_misc", "binfmt_misc"),
            ("/source/processes", "xfs"),
            ("/source/run", "tmpfs"),
            ("/source/run/docker/netns/1-a", "nsfs"),
            ("/source/run/user/1000/doc", "fuse.portal"),
            ("/source/srv/a[1]/sys", "sysfs"),
        ];
        let line = |(point, kind): &(&str, &str)| format!("30 1 0:5 / {point} rw - {kind} {kind} rw\n");
        let mountinfo: String = mounted.iter().map(line).collect();
        let patterns = |folder: &str| {
            let found = made_up(&mountinfo, Path::new(folder));
            found.iter().map(MadeUp::pattern).collect::<Vec<_>>()
        };
        let of_source = [
            "/source/dev/*",
            "/source/proc/*",
            "/source/run/docker/netns/1-a",
            "/source/run/user/1000/doc",
            "/source/srv/a\\[1\\]/sys/*",
        ];
        assert_eq!(patterns("/source"), of_source);
        assert_eq!(patterns("/"), [&["/proc/*"], &of_source[..]].concat());
        assert_eq!(patterns("/source/proc"), ["/source/proc/*"]);
        assert_eq!(patterns("/source/proc/sys/net"), ["/source/proc/sys/net/*"]);
        for none in ["/source/old", "/source/processes", "/source/etc", "/srv"] {
            assert_eq!(patterns(none), [""; 0], "{none}");
        }
        assert!(MADE_UP.is_sorted() && CLOSED.iter().all(|kind| MADE_UP.contains(kind)));
        assert!(made_up("", Path::new("/")).is_empty());
    }

    /// A folder that is mounted at two places is seen at both, by what is mounted there and not by its name; not where
    /// another mount hides it, nor in another filesystem that has a folder of the same name.
    #[test]
    fn where_a_folder_is_seen() {
        let mounted = [
            ("0:40", "/", "/", "overlay"),
            ("8:1", "/home/me/quickrest/repositories", "/repositories", "ext4"),
            ("8:1", "/home", "/source/home", "ext4"),
            ("8:1", "/home/me/quickrest", "/source/again", "ext4"),
            ("8:2", "/", "/source/again/repositories", "ext4"),
            ("8:2", "/home", "/other/home", "ext4"),
            ("0:51", "/@data/backups", "/srv/backups", "btrfs"),
            ("0:51", "/@data", "/source/data", "btrfs"),
        ];
        let line = |(number, root, point, kind): &(&str, &str, &str, &str)| {
            format!("30 1 {number} {root} {point} rw - {kind} /dev/x rw\n")
        };
        let mounted = mounts(&mounted.iter().map(line).collect::<String>());
        let seen = |folder: &str| {
            let found = seen_at(&mounted, Path::new(folder));
            found
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let inside = "/source/home/me/quickrest/repositories";
        assert_eq!(
            seen("/repositories/docs"),
            ["/repositories/docs".to_string(), format!("{inside}/docs")]
        );
        assert_eq!(seen("/repositories"), ["/repositories", inside]);
        assert_eq!(seen(inside), [inside, "/repositories"]);
        assert_eq!(seen("/srv/backups/a"), ["/srv/backups/a", "/source/data/backups/a"]);
        // What holds the folder is seen elsewhere, it is not.
        assert_eq!(seen("/source/home/you"), ["/source/home/you"]);
        assert_eq!(seen("/config"), ["/config"]);
        assert_eq!(seen_at(&[], Path::new("/repositories")), [PathBuf::from("/repositories")]);
    }

    /// The links that lead to a share are followed up to it, and nobody looks into it, not even at where it is mounted;
    /// any other folder is as it really is. A server that is off keeps for ever whoever looks there.
    #[test]
    fn a_link_that_leads_to_a_share() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let top = std::fs::canonicalize(dir.path()).unwrap();
        let at = |name: &str| top.join(name);
        let link = |name: &str, to: &str| std::os::unix::fs::symlink(to, at(name)).unwrap();
        std::fs::create_dir_all(at("srv/data")).unwrap();
        std::fs::create_dir_all(at("mnt/nas/photos")).unwrap();
        // To the share, to a folder of it, over another link, and up from a folder beside it.
        link("nas", at("mnt/nas").to_str().unwrap());
        link("photos", "mnt/nas/photos");
        link("twice", "photos");
        link("srv/up", "../mnt/./nas");
        // Not to it: to a folder of this machine, to nothing, and two that lead to each other.
        link("data", "srv/data");
        link("lost", "srv/gone");
        link("one", "two");
        link("two", "one");
        let points = [
            ("mnt/nas", "nfs4"),
            ("mnt/ceph", "ceph"),
            ("mnt/waits", "autofs"),
            ("mnt/usb", "ext4"),
            ("mnt/nas/over", "ext4"),
        ];
        let line = |(name, kind): &(&str, &str)| format!("40 1 0:40 / {} rw - {kind} source rw\n", at(name).display());
        let table = format!("1 0 8:1 / / rw - ext4 /dev/x rw\n{}", points.map(|one| line(&one)).concat());
        std::fs::write(&paths.mountinfo, &table).unwrap();
        // A share is not there for who looks: the test would hear of it.
        let _silence = crate::alive::tests::Silence::of(&at("mnt/nas"));
        for (name, is) in [
            ("mnt/nas", "mnt/nas"),
            ("mnt/nas/photos/2026", "mnt/nas/photos/2026"),
            ("nas", "mnt/nas"),
            ("nas/x/y", "mnt/nas/x/y"),
            ("photos/2026", "mnt/nas/photos/2026"),
            ("twice", "mnt/nas/photos"),
            ("srv/up/x", "mnt/nas/x"),
            ("mnt/ceph/x", "mnt/ceph/x"),
            ("mnt/waits", "mnt/waits"),
        ] {
            assert!(told_by_path(&paths, &at(name)), "{name}");
            assert_eq!(real(&paths, &at(name)), at(is), "{name}");
        }
        for (name, is) in [
            ("srv/data", "srv/data"),
            ("data/x", "srv/data/x"),
            ("lost/x", "lost/x"),
            ("one/x", "one/x"),
            ("mnt", "mnt"),
            ("mnt/usb/x", "mnt/usb/x"),
        ] {
            assert!(!told_by_path(&paths, &at(name)), "{name}");
            assert_eq!(real(&paths, &at(name)), at(is), "{name}");
        }
        assert_eq!(filesystem_of(&paths, &at("photos")), at("mnt/nas"));
        let over = ["photos", "twice/x", "srv/up", "mnt/waits/x", "data"].map(|name| share_over(&paths, &at(name)));
        let [nas, waits] = ["mnt/nas", "mnt/waits"].map(|name| Some(at(name)));
        assert_eq!(over, [nas.clone(), nas.clone(), nas, waits, None]);
        // Which share it is as it is written, and which there are: what is mounted over one hides it.
        let share = |name: &str| share_at(&table, &at(name)).map(PathBuf::from);
        assert_eq!(share("mnt/nas/photos"), Some(at("mnt/nas")));
        assert_eq!(
            (share("photos"), share("mnt/usb"), share("mnt/nas/over/x")),
            (None, None, None)
        );
        assert_eq!(shares(&table), [at("mnt/ceph"), at("mnt/nas")]);
        let over = format!("{table}{}", line(&("mnt/nas", "ext4")));
        assert_eq!(shares(&over), [at("mnt/ceph")]);
        // An address says it of any; the branches of a pool of disks are none.
        let sources = [("dav", "https://cloud.example/dav"), ("pool", "/mnt/disk1:/mnt/disk2")];
        let more = sources.map(|(name, source)| format!("50 1 0:50 / /mnt/{name} rw - fuse {source} rw\n"));
        assert_eq!(shares(&more.concat()), [Path::new("/mnt/dav")]);
    }

    /// What is mounted where a folder is: the deepest point over it, with its UUID where udev knows it.
    #[test]
    fn what_a_folder_stands_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        crate::disks::tests::plug_in(&paths, "sdb1", 17, &[("ID_FS_UUID", "aa-bb")]);
        let mounted = |lines: &str| std::fs::write(&paths.mountinfo, lines).unwrap();
        let on = |folder: &str| stands(&paths, Path::new(folder));
        let stand = |point: &str, source: &str, uuid: &str| Stand {
            point: point.into(),
            source: source.into(),
            uuid: uuid.into(),
        };
        mounted(
            "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n40 1 8:17 / /mnt/usb rw - ext4 /dev/sdb1 rw\n41 1 0:40 / /mnt/nas rw - nfs4 nas:/films rw\n42 1 0:41 / /mnt/later rw - autofs systemd-1 rw\n",
        );
        assert_eq!(on("/mnt/usb/docs"), Some(stand("/mnt/usb", "/dev/sdb1", "aa-bb")));
        assert_eq!(on("/mnt/nas"), Some(stand("/mnt/nas", "nas:/films", "")));
        assert_eq!(on("/mnt/usb2"), Some(stand("/", "/dev/sda1", "")));
        assert_eq!(on("/mnt/later/x"), None, "mounted when something looks into it");
        // The same disk with another name at the next start; another one at its point; and the root.
        let usb = stand("/mnt/usb", "/dev/sdb1", "aa-bb");
        assert!(stand("/mnt/usb", "/dev/sdc1", "aa-bb").is(&usb));
        assert!(!stand("/mnt/usb", "/dev/sdb1", "cc-dd").is(&usb));
        assert!(!stand("/", "/dev/sda1", "").is(&usb));
        assert!(!stand("/mnt/usb", "/dev/sdc1", "").is(&stand("/mnt/usb", "/dev/sdb1", "")));
        assert!(stand("/", "/dev/sdb2", "").is(&stand("/", "/dev/sda2", "")));
    }

    /// Which folders hold nothing but files without a number of their own: those of a FAT or an exFAT, and
    /// not one that has something else mounted inside, or that only an automount waits at.
    #[test]
    fn what_does_not_number_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let lines = [
            ("/", "ext4"),
            ("/boot/efi", "vfat"),
            ("/media/card", "autofs"),
            ("/media/card", "exfat"),
            ("/media/old", "msdos"),
            ("/media/old/more", "vfat"),
            ("/media/disk", "exfat"),
            ("/media/disk/docs", "ext4"),
            ("/media/windows", "fuseblk"),
            ("/media/later", "autofs"),
        ];
        let line = |(point, kind): &(&str, &str)| format!("30 1 8:1 / {point} rw - {kind} /dev/x rw\n");
        std::fs::write(&paths.mountinfo, lines.iter().map(line).collect::<String>()).unwrap();
        let is = |folder: &str| unnumbered(&paths, Path::new(folder));
        for folder in [
            "/media/card",
            "/media/card/photos",
            "/media/old",
            "/boot/efi",
            "/media/disk/films",
        ] {
            assert!(is(folder), "{folder}");
        }
        for folder in [
            "/",
            "/media",
            "/media/cards",
            "/media/disk",
            "/media/disk/docs",
            "/media/windows",
            "/media/later",
        ] {
            assert!(!is(folder), "{folder}");
        }
        std::fs::write(&paths.mountinfo, "").unwrap();
        assert!(!is("/media/card"), "nobody can tell");
    }

    /// Where a filesystem begins: by the device of each folder, and of a share by its mount alone.
    #[test]
    fn where_a_filesystem_begins() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::disks::tests::paths_in(dir.path());
        assert_eq!(filesystem_of(&paths, Path::new("/proc/sys/kernel")), Path::new("/proc"));
        assert_eq!(filesystem_of(&paths, Path::new("/proc")), Path::new("/proc"));
        assert_eq!(filesystem_of(&paths, Path::new("/")), Path::new("/"));
        let folder = std::fs::canonicalize(dir.path()).unwrap();
        let top = filesystem_of(&paths, &folder);
        assert!(folder.starts_with(&top), "{}", top.display());
        std::fs::write(&paths.mountinfo, "40 1 0:40 / /mnt/nas rw - nfs4 nas.example.com:/films rw\n").unwrap();
        assert_eq!(filesystem_of(&paths, Path::new("/mnt/nas/films")), Path::new("/mnt/nas"));
    }

    #[test]
    fn what_folders_stand_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        machine(&paths);
        let on = |folder: &str| of_path(&paths, Path::new(folder));
        let disks = |names: &str| Ground::Disks(names.split(' ').map(String::from).collect());
        let filesystem = |name: &str| Ground::Filesystem(name.into());
        let server = |host: &str| Ground::Server(host.into());
        for (folder, stands) in [
            ("/srv/files", disks("sda")),
            ("/boot", disks("sda")),
            // Through a volume and an encrypted partition.
            ("/home/ada", disks("sda")),
            ("/crypt/x", disks("sda")),
            ("/data", disks("sdb")),
            ("/data/sub/x", disks("sdb")),
            // A name that only begins the same is not inside it.
            ("/database", disks("sda")),
            ("/raid/x", disks("sdc sdd")),
            // A btrfs of two disks, mounted by one of them; a pool of two.
            ("/both/x", disks("sdb sdc")),
            ("/tank/photos/a", disks("sdd sde")),
            ("/windows", disks("sdd")),
            // Their disks are not known.
            ("/pool2/a", filesystem("zfs pool2")),
            ("/odd", filesystem("btrfs 0:42")),
            ("/box/files", filesystem("overlay 0:66")),
            ("/mnt/nas/x", server("nas.lan")),
            ("/mnt/share", server("NAS.lan")),
            ("/mnt/six", server("fd00::1")),
            ("/mnt/ssh", server("other")),
            // An automount that waits: what fstab mounts there, a share or a disk; one that is
            // away is known by itself alone.
            ("/mnt/later on/x", server("nas.lan")),
            ("/mnt/plugged/x", disks("sdf")),
            ("/mnt/usb/x", filesystem("ext4 0:65")),
            ("/mnt/nowhere/x", Ground::Unknown),
            ("/mnt/joined/x", Ground::Unknown),
            ("/mnt/plain", Ground::Unknown),
        ] {
            assert_eq!(on(folder), stands, "{folder}");
            // A share and an automount are not looked into; the links of the others are followed.
            let by_path = folder.starts_with("/mnt/") && !["/mnt/joined/x", "/mnt/plain"].contains(&folder);
            assert_eq!(told_by_path(&paths, Path::new(folder)), by_path, "{folder}");
        }
        // Without mounts to read, nothing is told; a device made of itself does not hold it for ever.
        std::fs::write(&paths.mountinfo, "").unwrap();
        assert_eq!(on("/srv"), Ground::Unknown);
        device(&paths, "dm-9", "253:9", "", &["dm-9"], "itself");
        assert_eq!(disks_under(&paths, "dm-9", DEEPEST), BTreeSet::from(["dm-9".to_string()]));
        assert_eq!(server_of(""), "");
        assert_eq!(Ground::server(""), Ground::Unknown);
    }

    #[test]
    fn what_two_places_share() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        machine(&paths);
        let on = |folder: &str| of_path(&paths, Path::new(folder));
        for (one, other, shared) in [
            ("/srv/files", "/home/ada", Shared::Disk),
            ("/srv/files", "/data/backup", Shared::None),
            ("/raid/a", "/raid/b", Shared::Disks),
            ("/both/a", "/both/b", Shared::Disks),
            ("/tank/photos", "/tank/backup", Shared::Disks),
            ("/tank/photos", "/srv/files", Shared::None),
            ("/pool2/a", "/pool2/b", Shared::Disks),
            ("/box/a", "/box/b", Shared::Disk),
            // One disk of a mirror or of a pool, and that disk alone: it may survive or not.
            ("/raid/a", "/windows/b", Shared::Unknown),
            ("/both/a", "/data/b", Shared::Unknown),
            // Disks that are not told may be any.
            ("/pool2/a", "/tank/photos", Shared::Unknown),
            ("/box/a", "/srv/files", Shared::Unknown),
            ("/mnt/nas/photos", "/mnt/share/backup", Shared::Server),
            ("/mnt/nas/photos", "/srv/files", Shared::None),
            ("/mnt/nas/photos", "/box/a", Shared::None),
            ("/mnt/nas/photos", "/mnt/later on/x", Shared::Server),
            // A name nobody finds; this very machine, on whichever of its disks.
            ("/mnt/nas/photos", "/mnt/ssh", Shared::Unknown),
            ("/mnt/mine", "/srv/files", Shared::Unknown),
            ("/mnt/joined/a", "/mnt/joined/b", Shared::Unknown),
            ("/mnt/usb/a", "/srv/files", Shared::Unknown),
        ] {
            assert_eq!(on(one).shared(&on(other), &known), shared, "{one} and {other}");
            assert_eq!(on(other).shared(&on(one), &known), shared, "{other} and {one}");
        }
    }

    #[test]
    fn what_storages_stand_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        machine(&paths);
        let storage = |given: serde_json::Value| {
            let mut data = json!({"name": "S"});
            data.as_object_mut().unwrap().extend(given.as_object().unwrap().clone());
            storage_from_json(&data, "ssss0000", None).unwrap()
        };
        let on = |given: serde_json::Value| {
            let made = storage(given);
            of_storage(&paths, &made)
        };
        let rclone =
            |kind: &str, options: serde_json::Value| json!({"kind": "rclone", "rclone_type": kind, "options": options});
        let nas = of_path(&paths, Path::new("/mnt/nas/photos"));
        let here = of_path(&paths, Path::new("/srv/files"));
        // [the storage, what it shares with files of the NAS, with files of this machine, off it]
        for (given, with_nas, with_here, off) in [
            (
                json!({"kind": "local", "location": "/srv/backup"}),
                Shared::None,
                Shared::Disk,
                false,
            ),
            (
                json!({"kind": "local", "location": "/mnt/share/backup"}),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "local", "location": "/mnt/later on"}),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "local", "location": "/mnt/joined"}),
                Shared::Unknown,
                Shared::Unknown,
                false,
            ),
            // A disk plugged in when needed: here now, though not mounted; away, and so apart.
            (
                json!({"kind": "local", "location": "/mnt/plugged", "disk_uuid": "ABCD-1234"}),
                Shared::None,
                Shared::None,
                false,
            ),
            (
                json!({"kind": "local", "location": "/mnt/usb", "disk_uuid": "1234-ABCD"}),
                Shared::None,
                Shared::None,
                false,
            ),
            (
                json!({"kind": "rest", "location": "http://nas-too.lan:8000/"}),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "rest", "location": "https://192.0.2.10/x/"}),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "rest", "location": "http://elsewhere.lan/"}),
                Shared::None,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "rest", "location": "http://nobody.lan/"}),
                Shared::Unknown,
                Shared::None,
                true,
            ),
            (
                json!({"kind": "rest", "location": "http://localhost:8000/"}),
                Shared::Unknown,
                Shared::Unknown,
                false,
            ),
            (
                json!({"kind": "rest", "location": "http://[::1]:8000/"}),
                Shared::Unknown,
                Shared::Unknown,
                false,
            ),
            (
                rclone("sftp", json!({"host": "NAS.LAN", "user": "me"})),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                rclone("s3", json!({"provider": "Minio", "endpoint": "http://nas.lan:9000"})),
                Shared::Server,
                Shared::None,
                true,
            ),
            (
                rclone("s3", json!({"provider": "Minio", "endpoint": "127.0.0.1:9000"})),
                Shared::Unknown,
                Shared::Unknown,
                false,
            ),
            (rclone("drive", json!({})), Shared::None, Shared::None, true),
        ] {
            let ground = on(given.clone());
            assert_eq!(nas.shared(&ground, &known), with_nas, "{given} and the files of the NAS");
            assert_eq!(
                here.shared(&ground, &known),
                with_here,
                "{given} and the files of this machine"
            );
            assert_eq!(ground.offsite(), off, "{given} off this machine");
            assert_eq!(offsite(&paths, &storage(given.clone())), off, "{given} off this machine");
        }
        // Two clouds may be the same account.
        let cloud = on(rclone("drive", json!({})));
        assert_eq!(cloud.shared(&cloud, &known), Shared::Unknown);
        assert_eq!(cloud.shared(&Ground::Unknown, &known), Shared::Unknown);
        // The disk of a storage is found by its UUID, wherever it is mounted; without udev's
        // database, as in a container, by its mount alone.
        let disk = |uuid: &str, at: &str| on(json!({"kind": "local", "location": at, "disk_uuid": uuid}));
        let sdf = Ground::Disks(BTreeSet::from(["sdf".to_string()]));
        assert_eq!(disk("abcd-1234", "/mnt/elsewhere"), sdf);
        std::fs::remove_dir_all(&paths.udev).unwrap();
        assert_eq!(disk("abcd-1234", "/mnt/plugged"), Ground::Unknown);
        assert_eq!(
            disk("abcd-1234", "/windows"),
            Ground::Disks(BTreeSet::from(["sdd".to_string()]))
        );
    }

    #[test]
    fn links_are_followed_but_not_into_a_share() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = paths_in(&root);
        for name in ["here", "there", "share"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        crate::disks::tests::plug_in(&paths, "sda", 0, &[]);
        crate::disks::tests::plug_in(&paths, "sdb", 16, &[]);
        let line = |number: &str, name: &str, of: &str| format!("30 1 {number} / {}/{name} rw - {of} rw\n", root.display());
        let mounted = [
            line("8:0", "here", "ext4 /dev/sda"),
            line("8:16", "there", "ext4 /dev/sdb"),
            line("0:60", "share", "nfs4 nas.lan:/x"),
        ];
        std::fs::write(&paths.mountinfo, mounted.concat()).unwrap();
        for name in ["here", "share"] {
            std::os::unix::fs::symlink(root.join("there"), root.join(name).join("link")).unwrap();
        }
        let disk = |name: &str| Ground::Disks(BTreeSet::from([name.to_string()]));
        assert_eq!(of_folder(&paths, &root.join("here/files")), disk("sda"));
        assert_eq!(of_folder(&paths, &root.join("here/link/files")), disk("sdb"));
        assert_eq!(of_path(&paths, &root.join("here/link")), disk("sda"));
        assert_eq!(of_folder(&paths, &root.join("share/link")), Ground::Server("nas.lan".into()));
    }

    #[test]
    fn this_very_machine() {
        let name = crate::syslog::host_name();
        for host in [
            "localhost",
            "LOCALHOST.",
            "rest.localhost",
            "127.0.0.1",
            "127.8.9.10",
            "::1",
            "0.0.0.0",
            &name,
        ] {
            assert!(is_here(host), "{host}");
        }
        for host in [
            "nas.lan",
            "192.0.2.1",
            "2001:db8::1",
            "localhost.example.com",
            "",
            "127.0.0.1.example.com",
        ] {
            assert!(!is_here(host), "{host}");
        }
        assert!(addresses("127.0.0.1").contains(&"127.0.0.1".parse().unwrap()));
        assert_eq!(addresses("not a name"), Vec::<IpAddr>::new());
    }
}
