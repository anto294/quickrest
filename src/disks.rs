//! Disks plugged in when needed: a USB disk (or a disk of a hot-swap bay) that holds a local
//! storage, found by its filesystem's UUID.
//!
//! The system mounts it, not QuickRest: a line of /etc/fstab with `x-systemd.automount`
//! mounts it at the storage's folder when something reads there, and `x-systemd.idle-timeout`
//! unmounts it once nothing has for a while (IDLE), so it can be pulled out. QuickRest only reads
//! which disks are plugged in, from sysfs and udev's database (/run/udev/data), which the
//! service's sandbox leaves readable: it needs no device, no CAP_SYS_ADMIN and no program.
//!
//! Every POLL it looks: a disk plugged in runs the backups of the plans that write to it (on
//! it, or a copy on it), then its writes are flushed and, once the system unmounted it, the
//! notification says it can be unplugged. While it is away, the scheduled runs on it are not
//! queued, a backup's copy to it waits for the next plug, and a run asked for is refused.
//!
//! Without udev's database (in a container), a disk is plugged in when its folder is a mount
//! point of another filesystem than autofs: the host mounts it there.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::api::Parts;
use crate::config::{Config, Storage, within};
use crate::consts::SOURCE_QUICKREST;
use crate::containers::Here;
use crate::engine::{BACKUP, Operation, SubmitError};
use crate::ground::{self, Ground, Stand};
use crate::paths::is_folder;

/// How often the disks are looked at.
const POLL: Duration = Duration::from_secs(5);
/// For how long nothing may read a disk before the system unmounts it. Less than a minute: GNOME, at its login screen
/// too, and the desktops made from it look at the room of each disk of /etc/fstab every 60 seconds, and each look begins
/// the wait again. With a minute it was never unmounted there.
const IDLE: &str = "20s";
/// How long after its backups the system has to unmount a disk: some have a line with a minute, as it was up to 0.3.14.
const UNMOUNT_WAIT: Duration = Duration::from_secs(180);
/// How often mountinfo is read while the unmount is awaited (a short read of one file).
const UNMOUNT_POLL: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(1)
};
/// Filesystems that are not mounted as a folder: never offered.
const NOT_FOLDERS: [&str; 9] = [
    "swap",
    "LVM2_member",
    "linux_raid_member",
    "zfs_member",
    "crypto_LUKS",
    "bcache",
    "ceph",
    "iso9660",
    "udf",
];
/// Filesystems that keep nothing of one's own: the kernel's, memory, the layers of a container, what
/// can only be read (a disc, a package mounted as a disk).
const NOT_KEPT: [&str; 28] = [
    "autofs",
    "aufs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fusectl",
    "hugetlbfs",
    "iso9660",
    "mqueue",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "ramfs",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tmpfs",
    "tracefs",
    "udf",
];
/// Block devices that are never a disk to plug: loop, RAM and compressed RAM, optical.
const NOT_DISKS: [&str; 4] = ["loop", "ram", "zram", "sr"];
/// Where the system itself is mounted: a disk mounted at one of these is the system's.
const SYSTEM_POINTS: [&str; 9] = [
    "/",
    "/usr",
    "/var",
    "/var/log",
    "/var/lib",
    "/var/tmp",
    "/var/cache",
    "/var/spool",
    "/var/home",
];
/// The folders of a machine that the page offers to start a plan from (PLAN_TEMPLATES in web/views/editor.js).
const USUAL: [&str; 6] = ["/etc", "/home", "/opt", "/root", "/srv", "/var/lib/docker/volumes"];
/// Everything mounted under these is the system's too (the boot partitions, parts of /usr).
const SYSTEM_TREES: [&str; 3] = ["/boot", "/efi", "/usr"];

// ---------------------------
//   Paths
// ---------------------------
/// Where the disks are read from: the system's, or a test's.
#[derive(Debug, Clone)]
pub struct Paths {
    /// /sys/class/block.
    pub block: PathBuf,
    /// /run/udev/data.
    pub udev: PathBuf,
    /// /proc/self/mountinfo.
    pub mountinfo: PathBuf,
    /// /etc/fstab.
    pub fstab: PathBuf,
    /// /sys/fs/btrfs.
    pub btrfs: PathBuf,
    /// Whether they are those of a container (containers::Here).
    pub contained: bool,
}

// ---------------------------
//   Paths impl
// ---------------------------
impl Paths {
    /// The system's.
    pub fn system() -> Self {
        Self {
            block: PathBuf::from("/sys/class/block"),
            udev: PathBuf::from("/run/udev/data"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            fstab: PathBuf::from("/etc/fstab"),
            btrfs: PathBuf::from("/sys/fs/btrfs"),
            contained: matches!(Here::look(Path::new("/"), ""), Here::Container(_)),
        }
    }
}

// ---------------------------
//   Disk
// ---------------------------
/// A filesystem on a block device, as the page shows it to choose one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Disk {
    /// The block device ("sdb1").
    pub name: String,
    /// The filesystem's UUID.
    pub uuid: String,
    /// ext4, xfs, btrfs, exfat, vfat, ntfs...
    pub fs_type: String,
    /// The filesystem's label, "" for none.
    pub label: String,
    /// The vendor and model of the disk, "" when unknown.
    pub model: String,
    /// Bytes.
    pub size: u64,
    /// On USB.
    pub usb: bool,
    /// Where it is mounted now.
    pub mounts: Vec<String>,
}

// ---------------------------
//   Mount
// ---------------------------
/// One line of mountinfo: where, what filesystem, from what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// The device's number ("8:17"), one of no device ("0:36") for btrfs and the like.
    pub number: String,
    /// The folder of the filesystem that is mounted, "/" for the whole of it.
    pub root: String,
    /// The mount point.
    pub point: String,
    /// The filesystem type.
    pub fs_type: String,
    /// The source ("/dev/sdb1").
    pub source: String,
}

// ---------------------------
//   uuid_valid
// ---------------------------
/// Whether text can be a filesystem's UUID: 4 to 64 letters, digits and dashes.
pub fn uuid_valid(text: &str) -> bool {
    (4..=64).contains(&text.len()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

// ---------------------------
//   decode
// ---------------------------
/// A value of udev's *_ENC properties, its \xNN escapes decoded.
pub fn decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\'
            && raw.get(i + 1) == Some(&b'x')
            && let Some(byte) = text.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            bytes.push(byte);
            i += 4;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).trim().to_string()
}

// ---------------------------
//   properties
// ---------------------------
/// The properties (E: lines) of a device in udev's database.
pub fn properties(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("E:")?.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

// ---------------------------
//   unescape
// ---------------------------
/// A path of mountinfo or fstab, its octal escapes (\040 for a space) decoded.
pub fn unescape(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\'
            && let Some(byte) = text.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(o, 8).ok())
        {
            out.push(byte);
            i += 4;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------
//   mounts
// ---------------------------
/// The mounts of a mountinfo text.
pub fn mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mut before = before.split(' ');
            let number = before.nth(2)?;
            let (root, point) = (before.next()?, before.next()?);
            let mut after = after.split(' ');
            let fs_type = after.next()?;
            let source = after.next().unwrap_or_default();
            Some(Mount {
                number: number.to_string(),
                root: unescape(root),
                point: unescape(point),
                fs_type: fs_type.to_string(),
                source: unescape(source),
            })
        })
        .collect()
}

// ---------------------------
//   read
// ---------------------------
/// A small file of the system as text, "" when it cannot be read.
pub fn read(path: &Path) -> String {
    crate::storage::read_small(path, 1024 * 1024)
        .ok()
        .flatten()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

// ---------------------------
//   mount_points
// ---------------------------
/// Where the block device called name, of that number, is mounted; udev is its record in
/// udev's database. A mount names its device in more than one way: by number (not btrfs), as
/// /dev/<name>, or by a link of udev's: a disk that is encrypted or of LVM is mounted from
/// /dev/mapper/<its name> and is called dm-0.
fn mount_points(mounted: &[Mount], name: &str, number: &str, udev: &str) -> Vec<String> {
    let is_it = |source: &str| {
        let Some(source) = source.strip_prefix("/dev/") else {
            return false;
        };
        source == name || udev.lines().any(|line| line.strip_prefix("S:") == Some(source))
    };
    mounted
        .iter()
        .filter(|mount| mount.number == number || is_it(&mount.source))
        .map(|mount| mount.point.clone())
        .collect()
}

// ---------------------------
//   list
// ---------------------------
/// The filesystems of the block devices that could hold a storage, USB first; None when
/// udev's database cannot be read (a container). The disks of the system are left out:
/// those mounted at SYSTEM_POINTS or under SYSTEM_TREES, and the others of the same
/// filesystem (btrfs over two disks). A disk mounted elsewhere under /var (/var/mnt/backup,
/// where image-based systems keep /mnt) is not the system's.
pub fn list(paths: &Paths) -> Option<Vec<Disk>> {
    let udev = std::fs::read_dir(&paths.udev).ok()?;
    udev.flatten().next()?;
    let mounted = mounts(&read(&paths.mountinfo));
    let mut disks = Vec::new();
    let mut of_the_system = Vec::new();
    let Ok(entries) = std::fs::read_dir(&paths.block) else {
        return Some(disks);
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if NOT_DISKS.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let dir = paths.block.join(&name);
        let number = read(&dir.join("dev")).trim().to_string();
        if number.is_empty() {
            continue;
        }
        let record = read(&paths.udev.join(format!("b{number}")));
        let found = properties(&record);
        let Some(uuid) = found.get("ID_FS_UUID").filter(|u| uuid_valid(u)) else {
            continue;
        };
        let fs_type = found.get("ID_FS_TYPE").cloned().unwrap_or_default();
        if fs_type.is_empty() || NOT_FOLDERS.contains(&fs_type.as_str()) {
            continue;
        }
        let points = mount_points(&mounted, &name, &number, &record);
        let system = points.iter().any(|p| {
            SYSTEM_POINTS.contains(&p.as_str()) || SYSTEM_TREES.iter().any(|s| p == s || p.starts_with(&format!("{s}/")))
        });
        if system {
            of_the_system.push(uuid.clone());
            continue;
        }
        let label = found
            .get("ID_FS_LABEL_ENC")
            .map(|l| decode(l))
            .or_else(|| found.get("ID_FS_LABEL").cloned())
            .unwrap_or_default();
        let model = [("ID_VENDOR_ENC", "ID_VENDOR"), ("ID_MODEL_ENC", "ID_MODEL")]
            .iter()
            .filter_map(|(enc, plain)| {
                found
                    .get(*enc)
                    .map(|v| decode(v))
                    .or_else(|| found.get(*plain).map(|v| v.replace('_', " ")))
            })
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let usb = found.get("ID_BUS").is_some_and(|b| b == "usb") || found.get("ID_PATH").is_some_and(|p| p.contains("-usb-"));
        let sectors: u64 = read(&dir.join("size")).trim().parse().unwrap_or(0);
        disks.push(Disk {
            name,
            uuid: uuid.clone(),
            fs_type,
            label,
            model,
            size: sectors * 512,
            usb,
            mounts: points,
        });
    }
    disks.retain(|disk| !of_the_system.contains(&disk.uuid));
    disks.sort_by(|a, b| b.usb.cmp(&a.usb).then_with(|| a.name.cmp(&b.name)));
    Some(disks)
}

// ---------------------------
//   folder_inside
// ---------------------------
/// Where the disk of uuid is mounted, when folder is a folder inside that place. A storage's
/// folder is where its disk is mounted (the line of fstab mounts it there, and mounted looks
/// there): one inside it would count as not mounted for ever. A folder inside the disk is
/// what a plan's path on the storage is for.
pub fn folder_inside(disks: &[Disk], uuid: &str, folder: &str) -> Option<String> {
    let folder = Path::new(folder);
    disks
        .iter()
        .filter(|d| d.uuid.eq_ignore_ascii_case(uuid))
        .flat_map(|d| &d.mounts)
        .find(|point| folder != Path::new(point.as_str()) && folder.starts_with(point.as_str()))
        .cloned()
}

// ---------------------------
//   mounted
// ---------------------------
/// Whether a filesystem other than autofs (an automount waiting) is mounted at folder.
pub fn mounted(paths: &Paths, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    mounts(&read(&paths.mountinfo))
        .iter()
        .rev()
        .find(|m| m.point == folder)
        .is_some_and(|m| m.fs_type != "autofs")
}

// ---------------------------
//   fstab_type
// ---------------------------
/// The type to write in fstab for a filesystem udev names fs_type ("" when unknown).
fn fstab_type(fs_type: &str) -> &str {
    match fs_type {
        "" => "auto",
        // The kernel's own driver; ntfs-3g is a program mount would run.
        "ntfs" => "ntfs3",
        other => other,
    }
}

// ---------------------------
//   fstab_line
// ---------------------------
/// The line of /etc/fstab that mounts the disk of uuid at folder when it is read, and
/// unmounts it soon after (IDLE): never at boot (nofail), no programs nor devices from it.
pub fn fstab_line(uuid: &str, fs_type: &str, folder: &str) -> String {
    let folder = folder.replace(' ', "\\040");
    format!(
        "UUID={uuid} {folder} {} nofail,noatime,nosuid,nodev,noexec,x-systemd.automount,x-systemd.idle-timeout={IDLE},x-systemd.device-timeout=2s 0 0",
        fstab_type(fs_type)
    )
}

// ---------------------------
//   fstab_has
// ---------------------------
/// Whether an fstab text mounts the filesystem of uuid at folder.
pub fn fstab_has(text: &str, uuid: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    text.lines().map(str::trim).filter(|l| !l.starts_with('#')).any(|line| {
        let mut fields = line.split_whitespace();
        let (Some(what), Some(point)) = (fields.next(), fields.next()) else {
            return false;
        };
        let given = what
            .strip_prefix("UUID=")
            .or_else(|| what.strip_prefix("/dev/disk/by-uuid/"))
            .map(|u| u.trim_matches('"'));
        given.is_some_and(|u| u.eq_ignore_ascii_case(uuid)) && unescape(point).trim_end_matches('/') == folder
    })
}

// ---------------------------
//   State
// ---------------------------
/// What is known of the disk of a storage.
#[derive(Debug, Clone, Default)]
struct State {
    /// Plugged in at the last look.
    present: bool,
    /// When it was last plugged in or out (a look of this run).
    since: f64,
    /// Its filesystem's type when last seen.
    fs_type: String,
    /// The backups its last plug started, still running.
    running: Vec<i64>,
    /// How its last plug ended: {at, ok, failed, unmounted}.
    last: Option<Value>,
}

// ---------------------------
//   Watch
// ---------------------------
/// The disks of the storages, looked at every POLL.
#[derive(Debug)]
pub struct Watch {
    /// Where they are read from.
    paths: Paths,
    /// By storage ID.
    states: Mutex<HashMap<String, State>>,
}

// ---------------------------
//   Watch impl
// ---------------------------
impl Watch {
    /// The disks read from paths.
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            states: Mutex::new(HashMap::new()),
        }
    }

    /// The states, even after a panic elsewhere.
    fn states(&self) -> std::sync::MutexGuard<'_, HashMap<String, State>> {
        self.states.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The disks that could hold a storage (None: udev's database cannot be read).
    pub fn disks(&self) -> Option<Vec<Disk>> {
        list(&self.paths)
    }

    /// Whether a filesystem (not an automount waiting) is mounted at folder.
    pub fn mounted(&self, folder: &str) -> bool {
        mounted(&self.paths, folder)
    }

    /// The path of a folder with its links followed, but where one would have to look into a share.
    pub fn real(&self, folder: &str) -> String {
        ground::real(&self.paths, Path::new(folder)).to_string_lossy().into_owned()
    }

    /// What says every path at which a folder, that it really is, is seen here now (ground::seen_at); blocking.
    pub fn seen(&self) -> impl Fn(PathBuf) -> Vec<PathBuf> + use<> {
        let mounted = mounts(&read(&self.paths.mountinfo));
        move |folder| ground::seen_at(&mounted, &folder)
    }

    /// What folder stands on now (ground::stands); blocking.
    pub fn stands(&self, folder: &str) -> Option<Stand> {
        ground::stands(&self.paths, Path::new(&self.real(folder)))
    }

    /// Whether no file of folder has a number of its own (ground::unnumbered); blocking.
    pub fn unnumbered(&self, folder: &str) -> bool {
        ground::unnumbered(&self.paths, Path::new(&self.real(folder)))
    }

    /// What fstab mounts, but for what keeps nothing, each with whether it may be away: mounted when
    /// needed (noauto), or not missed (nofail).
    fn fstab(&self) -> Vec<(Stand, bool)> {
        let one = |line: &str| {
            let mut fields = line.split_whitespace();
            let (source, point, kind) = (fields.next()?, fields.next()?, fields.next()?);
            let options = fields.next().unwrap_or_default();
            // More than one kind may be named, for what a drive may hold.
            let kept = !kind.split(',').all(|one| NOT_KEPT.contains(&one));
            if source.starts_with('#') || !point.starts_with('/') || !kept {
                return None;
            }
            // As the table of the mounts writes it: no slash at its end, its links followed.
            let point: PathBuf = Path::new(&unescape(point)).components().collect();
            let stand = Stand {
                point: self.real(&point.to_string_lossy()),
                source: unescape(source),
                uuid: String::new(),
            };
            Some((stand, options.split(',').any(|word| ["noauto", "nofail"].contains(&word))))
        };
        read(&self.paths.fstab).lines().filter_map(one).collect()
    }

    /// What is to be mounted where one of folders is, or over it, and is not: as fstab says, whatever
    /// it says of being away, or as it was (known); with inside, in one of them too, but for what fstab
    /// says may be away: nothing of it may be there to put back. An automount is there when one looks.
    /// Nobody can tell without the table of the mounts. Blocking.
    pub fn away(&self, folders: &[String], known: &[Stand], inside: bool) -> Option<Stand> {
        let folders: Vec<String> = folders.iter().map(|folder| self.real(folder)).collect();
        let mounted = mounts(&read(&self.paths.mountinfo));
        if mounted.is_empty() {
            return None;
        }
        let over = |stand: &Stand| folders.iter().any(|folder| within(folder, &[&stand.point]));
        let into = |stand: &Stand| inside && within(&stand.point, &folders);
        let there = |stand: &Stand| mounted.iter().any(|mount| mount.point == stand.point);
        let fstab = self.fstab().into_iter();
        fstab
            .filter(|(stand, may_be_away)| over(stand) || !may_be_away && into(stand))
            .map(|(stand, _)| stand)
            .chain(known.iter().filter(|stand| over(stand) || into(stand)).cloned())
            .find(|stand| !there(stand))
    }

    /// What fstab wants mounted at one of folders, inside one or over one, for each of those: not
    /// what is mounted when needed (noauto), nor what may be away (nofail), nor what keeps nothing.
    pub fn wanted_in(&self, folders: &[String]) -> BTreeMap<String, Stand> {
        let mut wanted = BTreeMap::new();
        let reals: Vec<String> = folders.iter().map(|folder| self.real(folder)).collect();
        for (stand, _) in self.fstab().into_iter().filter(|(_, may_be_away)| !may_be_away) {
            for (folder, real) in folders.iter().zip(&reals) {
                // Of the points over a folder the deepest is the one it is on; the root always is.
                let deeper = |known: &Stand| known.point.len() < stand.point.len();
                if within(real, &[&stand.point]) {
                    if stand.point != "/" && wanted.get(folder).is_none_or(deeper) {
                        wanted.insert(folder.clone(), stand.clone());
                    }
                } else if within(&stand.point, &[real]) {
                    wanted.insert(stand.point.clone(), stand.clone());
                }
            }
        }
        wanted
    }

    /// Where a disk, a share or another folder is mounted in one of folders, or at it; blocking.
    pub fn mounted_in(&self, folders: &[String]) -> Vec<String> {
        let folders: Vec<String> = folders.iter().map(|folder| self.real(folder)).collect();
        let kept = mounts(&read(&self.paths.mountinfo));
        let kept = kept.into_iter().filter(|mount| !NOT_KEPT.contains(&mount.fs_type.as_str()));
        kept.map(|mount| mount.point)
            .filter(|point| within(point, &folders))
            .collect()
    }

    /// What folder stands on.
    pub fn ground(&self, folder: &str) -> Ground {
        ground::of_folder(&self.paths, Path::new(folder))
    }

    /// What a storage stands on.
    pub fn ground_of(&self, storage: &Storage) -> Ground {
        ground::of_storage(&self.paths, storage)
    }

    /// Whether the path of a folder alone tells what it stands on: looking into it would wait
    /// for a server that is off, or mount a disk.
    pub fn told_by_path(&self, folder: &str) -> bool {
        ground::told_by_path(&self.paths, Path::new(folder))
    }

    /// Where shares are mounted (ground::shares); blocking.
    pub fn shares(&self) -> Vec<PathBuf> {
        ground::shares(&read(&self.paths.mountinfo))
    }

    /// Where the filesystem of a folder begins, going up from it (ground::filesystem_of).
    pub fn filesystem(&self, folder: &str) -> String {
        let top = ground::filesystem_of(&self.paths, Path::new(folder));
        top.to_string_lossy().into_owned()
    }

    /// Whether a storage is off this machine. Neither its folder nor the network is looked at.
    pub fn offsite(&self, storage: &Storage) -> bool {
        ground::offsite(&self.paths, storage)
    }

    /// Whether a folder goes away with the container that QuickRest runs in (ground::inside), its links followed
    /// where it is not told by its path already that it does not: a share that is off is not looked into.
    pub fn inside(&self, folder: &str) -> bool {
        let inside = |folder: &str| ground::inside(&self.paths, Path::new(folder));
        inside(folder) && inside(&self.real(folder))
    }

    /// Where a container has the folders of the machine that most plans are made of (USUAL), under the ones that may
    /// be backed up: those that it was given. None on a machine, which has them in their place. Blocking.
    pub fn usual(&self, roots: &[String]) -> Option<BTreeMap<&'static str, String>> {
        let there = |folder: &String| !self.inside(folder) && (self.told_by_path(folder) || is_folder(folder));
        let given = |usual: &'static str| {
            let under = |root: &String| {
                if root.ends_with(usual) {
                    root.clone()
                } else {
                    format!("{}{usual}", root.trim_end_matches('/'))
                }
            };
            Some((usual, roots.iter().map(under).find(there)?))
        };
        self.paths.contained.then(|| USUAL.into_iter().filter_map(given).collect())
    }

    /// What in a folder, as it really is, no backup should read (ground::made_up); blocking.
    pub fn made_up(&self, folder: &Path) -> Vec<ground::MadeUp> {
        ground::made_up(&read(&self.paths.mountinfo), folder)
    }

    /// Whether the storage can be reached: always, unless it is on a disk that is not plugged in.
    pub fn present(&self, storage: &Storage) -> bool {
        let out = self.out(storage);
        storage.disk_uuid.is_empty() || !out.unwrap_or_else(|| !mounted(&self.paths, &storage.location))
    }

    /// Whether the disk of a storage is out, as far as the system says; None of a storage that is on none, and where
    /// udev's database cannot be read: a disk that is only not mounted for a while is not told from one that is out.
    pub fn out(&self, storage: &Storage) -> Option<bool> {
        if storage.disk_uuid.is_empty() {
            return None;
        }
        let there = |disks: Vec<Disk>| disks.iter().any(|disk| disk.uuid.eq_ignore_ascii_case(&storage.disk_uuid));
        list(&self.paths).map(|disks| !there(disks))
    }

    /// Whether the disk of the storage is plugged in with no filesystem mounted at its
    /// folder: the folder is then a plain one of the system disk, and what is written there
    /// never reaches the disk. The folder is read first, which mounts a disk that waits to be
    /// (an automount). False where udev's database cannot be read: there present() is the mount.
    pub async fn not_mounted(&self, storage: &Storage) -> bool {
        if storage.disk_uuid.is_empty() || list(&self.paths).is_none() || !self.present(storage) {
            return false;
        }
        let folder = storage.location.clone();
        let _ =
            tokio::task::spawn_blocking(move || std::fs::read_dir(folder).map(|mut entries| entries.next().is_some())).await;
        !mounted(&self.paths, &storage.location)
    }

    /// The disk of each storage on one: {present, since, mounted, fstab (null in a container),
    /// fstab_line, running, last}, by storage ID.
    pub fn status(&self, config: &Config) -> Value {
        let fstab = list(&self.paths).map(|_| read(&self.paths.fstab));
        let states = self.states();
        let mut out = serde_json::Map::new();
        for storage in config.storages.iter().filter(|s| !s.disk_uuid.is_empty()) {
            let state = states.get(&storage.id).cloned().unwrap_or_default();
            out.insert(
                storage.id.clone(),
                json!({
                    "present": state.present,
                    "since": state.since,
                    "mounted": mounted(&self.paths, &storage.location),
                    "fstab": fstab.as_ref().map(|text| fstab_has(text, &storage.disk_uuid, &storage.location)),
                    "fstab_line": fstab_line(&storage.disk_uuid, &state.fs_type, &storage.location),
                    "running": state.running,
                    "last": state.last,
                }),
            );
        }
        Value::Object(out)
    }

    /// Look at the disks of the storages of config: the storages whose disk was plugged in
    /// since the last look. The first look at a storage only notes its state.
    fn look(&self, config: &Config, now: f64) -> (Vec<Storage>, Vec<Storage>) {
        let disks = list(&self.paths);
        let (mut plugged, mut unplugged) = (Vec::new(), Vec::new());
        let mut states = self.states();
        states.retain(|id, _| config.storage(id).is_some_and(|s| !s.disk_uuid.is_empty()));
        for storage in config.storages.iter().filter(|s| !s.disk_uuid.is_empty()) {
            let seen = match &disks {
                Some(disks) => disks
                    .iter()
                    .find(|d| d.uuid.eq_ignore_ascii_case(&storage.disk_uuid))
                    .map(|d| d.fs_type.clone()),
                None => mounted(&self.paths, &storage.location).then(String::new),
            };
            let present = seen.is_some();
            match states.get_mut(&storage.id) {
                None => {
                    states.insert(
                        storage.id.clone(),
                        State {
                            present,
                            since: now,
                            fs_type: seen.unwrap_or_default(),
                            ..State::default()
                        },
                    );
                }
                Some(state) => {
                    if let Some(fs_type) = seen.filter(|t| !t.is_empty()) {
                        state.fs_type = fs_type;
                    }
                    if state.present != present {
                        state.present = present;
                        state.since = now;
                        if present {
                            plugged.push(storage.clone());
                        } else {
                            unplugged.push(storage.clone());
                        }
                    }
                }
            }
        }
        (plugged, unplugged)
    }

    /// Look every POLL until stop: a disk plugged in backs up the plans that write to it.
    pub async fn run(self: Arc<Self>, parts: Arc<Parts>, stop: CancellationToken) {
        loop {
            let config = parts.store.config();
            let (plugged, unplugged) = self.look(&config, crate::history::now());
            for storage in unplugged {
                parts
                    .logs
                    .add(SOURCE_QUICKREST, &format!("{}: its disk was unplugged", storage.name));
            }
            for storage in plugged {
                parts
                    .logs
                    .add(SOURCE_QUICKREST, &format!("{}: its disk was plugged in", storage.name));
                if storage.on_plug {
                    self.plug(&parts, &storage).await;
                }
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                () = stop.cancelled() => return,
            }
        }
    }

    /// Back up each enabled plan that writes to storage (its repository or a copy there), and make
    /// the prunes, checks and restore tests that were due there while the disk was away; then, in
    /// the background, flush the disk, wait for the system to unmount it and notify.
    pub async fn plug(self: &Arc<Self>, parts: &Arc<Parts>, storage: &Storage) {
        let config = parts.store.config();
        let plans: Vec<_> = config
            .plans
            .iter()
            .filter(|p| p.enabled && (p.storage == storage.id || p.replicas.iter().any(|r| r.storage == storage.id)))
            .collect();
        if plans.is_empty() {
            parts
                .logs
                .add(SOURCE_QUICKREST, &format!("{}: no plan writes to it", storage.name));
            return;
        }
        // The repositories of plans saved while it was away are made now.
        for repo in config.repos.iter().filter(|r| r.storage == storage.id) {
            let key = format!("{}{}", crate::api::CREATE_ON_PLUG, repo.id);
            if parts.history.get_meta(&key).ok().flatten().is_some() {
                let _ = parts.history.delete_meta(&key);
                crate::api::test_and_record(parts, &repo.id, true).await;
            }
        }
        let mut ops = Vec::new();
        for plan in plans {
            match parts
                .engine
                .submit(BACKUP, &plan.id, Some(&plan.id), "plug", Value::Null)
                .await
            {
                Ok(op) => ops.push(op),
                Err(SubmitError::Duplicate(op)) => parts.logs.add(
                    SOURCE_QUICKREST,
                    &format!("{}: #{} is already queued or running", plan.name, op["id"]),
                ),
                Err(err) => parts
                    .logs
                    .add(SOURCE_QUICKREST, &format!("{}: not queued ({err:?})", plan.name)),
            }
        }
        // A wall clock in seconds fits an i64.
        #[allow(clippy::cast_possible_truncation)]
        let now = crate::history::now() as i64;
        let made_up = crate::scheduler::made_up(&parts.engine, &storage.id, now).await;
        if ops.is_empty() && made_up.is_empty() {
            return;
        }
        let ids: Vec<i64> = ops.iter().chain(&made_up).map(|op| op.id).collect();
        parts.logs.add(
            SOURCE_QUICKREST,
            &format!(
                "{}: backing up to its disk ({})",
                storage.name,
                ids.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(", ")
            ),
        );
        self.states()
            .entry(storage.id.clone())
            .or_insert_with(|| State {
                present: true,
                since: crate::history::now(),
                ..State::default()
            })
            .running
            .clone_from(&ids);
        let (watch, parts, storage) = (Arc::clone(self), Arc::clone(parts), storage.clone());
        tokio::spawn(async move {
            for op in ops.iter().chain(&made_up) {
                op.finished().await;
            }
            // One of them may have left its copies to a backup that was at work before.
            for op in parts.engine.at_work_on(&storage.id) {
                op.finished().await;
            }
            // A backup that ended with a warning is there; the copy that was to be made on this disk may not be.
            let config = parts.store.config();
            let copied = |op: &Operation| {
                let plan = op.plan.as_deref().and_then(|id| config.plan(id));
                plan.is_none_or(|plan| {
                    let mut here = plan.replicas.iter().filter(|copy| copy.storage == storage.id);
                    here.all(|copy| crate::copies::whole(&parts.history, &plan.id, &copy.id))
                })
            };
            let ok = ops
                .iter()
                .filter(|op| ["success", "warning"].contains(&op.status().as_str()) && copied(op))
                .count();
            let failed = ops.len() - ok;
            let location = storage.location.clone();
            let _ = tokio::task::spawn_blocking(move || flush(&location)).await;
            let unmounted = watch.unmounted(&storage.location).await;
            let last = json!({"at": crate::history::now(), "ok": ok, "failed": failed, "unmounted": unmounted});
            {
                let mut states = watch.states();
                let state = states.entry(storage.id.clone()).or_default();
                state.running.clear();
                state.last = Some(last);
            }
            let ending = if unmounted {
                "it can be unplugged"
            } else {
                "it is still mounted"
            };
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("{}: {ok} backups done, {failed} failed; {ending}", storage.name),
            );
            parts.notifier.disk(&storage.name, ok, failed, unmounted);
        });
    }

    /// Wait at most UNMOUNT_WAIT for the system to unmount folder; whether it did.
    async fn unmounted(&self, folder: &str) -> bool {
        let deadline = tokio::time::Instant::now() + UNMOUNT_WAIT;
        loop {
            if !mounted(&self.paths, folder) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(UNMOUNT_POLL).await;
        }
    }
}

// ---------------------------
//   flush
// ---------------------------
/// Write to the disk what the kernel still holds for the filesystem of folder.
fn flush(folder: &str) {
    if let Ok(dir) = std::fs::File::open(folder) {
        let _ = nix::unistd::syncfs(&dir);
    }
}

/// Fake disks for the tests of other modules too.
#[cfg(test)]
pub mod tests {
    use super::*;

    /// The disks of a test in dir/disks: an empty sysfs, udev database, mountinfo and fstab.
    pub fn paths_in(dir: &Path) -> Paths {
        let root = dir.join("disks");
        for name in ["block", "udev"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        for name in ["mountinfo", "fstab"] {
            if !root.join(name).exists() {
                std::fs::write(root.join(name), "").unwrap();
            }
        }
        Paths {
            block: root.join("block"),
            udev: root.join("udev"),
            mountinfo: root.join("mountinfo"),
            fstab: root.join("fstab"),
            btrfs: root.join("btrfs"),
            // A test in a container makes this file first.
            contained: root.join("contained").exists(),
        }
    }

    /// Plug in a block device name (its number minor) with the udev properties given.
    pub fn plug_in(paths: &Paths, name: &str, minor: u32, properties: &[(&str, &str)]) {
        let dir = paths.block.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dev"), format!("8:{minor}\n")).unwrap();
        std::fs::write(dir.join("size"), "2048\n").unwrap();
        let lines: Vec<String> = properties.iter().map(|(key, value)| format!("E:{key}={value}\n")).collect();
        let text = format!("S:disk/by-path/{name}\n{}", lines.concat());
        std::fs::write(paths.udev.join(format!("b8:{minor}")), text).unwrap();
    }

    /// Unplug the block device name (its number minor).
    pub fn unplug(paths: &Paths, name: &str, minor: u32) {
        std::fs::remove_dir_all(paths.block.join(name)).unwrap();
        std::fs::remove_file(paths.udev.join(format!("b8:{minor}"))).unwrap();
    }

    /// A USB disk with an ext4 filesystem of uuid, labeled "My backup".
    pub fn usb(paths: &Paths, name: &str, minor: u32, uuid: &str) {
        plug_in(
            paths,
            name,
            minor,
            &[
                ("ID_FS_UUID", uuid),
                ("ID_FS_TYPE", "ext4"),
                ("ID_FS_LABEL", "My_backup"),
                ("ID_FS_LABEL_ENC", "My\\x20backup"),
                ("ID_BUS", "usb"),
                ("ID_VENDOR", "WD"),
                ("ID_MODEL", "Elements_25A2"),
            ],
        );
    }

    /// What fstab wants mounted for the folders of a plan: at them, in them or over them, the deepest.
    #[test]
    fn what_fstab_wants() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let fstab = "# a comment\nUUID=1 / ext4 defaults 0 1\n//nas/media /srv/my\\040films cifs credentials=/root/x 0 0\n\
            LABEL=usb /srv/usb ext4 noauto,x-systemd.automount 0 2\ntmpfs /srv/tmp tmpfs size=1g 0 0\nUUID=2 none swap sw 0 0\n\
            UUID=3 /mnt/pool btrfs subvol=a 0 0\nUUID=4 /mnt xfs defaults 0 0\nUUID=5 /media xfs defaults 0 0\n\
            UUID=6 /media/films ext4 defaults 0 0\nUUID=7 /srv/plugged ext4 defaults,nofail 0 2\nodd\n";
        std::fs::write(&paths.fstab, fstab).unwrap();
        let watch = Watch::new(paths);
        let folders = ["/srv", "/mnt/pool/docs", "/media/films/new", "/home"].map(String::from);
        let wanted = watch.wanted_in(&folders);
        let shown: Vec<_> = wanted
            .iter()
            .map(|(folder, stand)| (folder.as_str(), stand.point.as_str(), stand.source.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("/media/films/new", "/media/films", "UUID=6"),
                ("/mnt/pool/docs", "/mnt/pool", "UUID=3"),
                ("/srv/my films", "/srv/my films", "//nas/media"),
            ]
        );
    }

    /// What is to be mounted where a restore writes, and is not: over it, or in it when asked so; as fstab
    /// says, also of what may be away, or as it was.
    #[test]
    fn what_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let fstab = "UUID=1 / ext4 defaults 0 1\nnas:/films /srv/films nfs4 nofail 0 0\nUUID=2 /mnt ext4 defaults 0 2\n\
            UUID=3 /srv/usb ext4 noauto,x-systemd.automount 0 2\ntmpfs /srv/tmp tmpfs size=1g 0 0\n";
        std::fs::write(&paths.fstab, fstab).unwrap();
        let table = "36 1 8:1 / / rw - ext4 /dev/sda1 rw\n37 36 8:2 / /mnt rw - ext4 /dev/sdb1 rw\n\
            38 36 0:50 / /srv/usb rw - autofs systemd-1 rw\n";
        std::fs::write(&paths.mountinfo, table).unwrap();
        let watch = Watch::new(paths.clone());
        let known = [Stand {
            point: "/srv/photos".into(),
            source: "nas:/photos".into(),
            uuid: String::new(),
        }];
        let away = |folder: &str, inside: bool| {
            let found = watch.away(&[folder.to_string()], &known, inside);
            found.map(|stand| (stand.source, stand.point))
        };
        let stand = |source: &str, point: &str| Some((source.to_string(), point.to_string()));
        for (folder, over, inside) in [
            (
                "/srv/films",
                stand("nas:/films", "/srv/films"),
                stand("nas:/films", "/srv/films"),
            ),
            (
                "/srv/films/new",
                stand("nas:/films", "/srv/films"),
                stand("nas:/films", "/srv/films"),
            ),
            (
                "/srv/photos/2025",
                stand("nas:/photos", "/srv/photos"),
                stand("nas:/photos", "/srv/photos"),
            ),
            // Inside it only, and what it was on: of what may be away nothing says that files are to go there.
            ("/srv", None, stand("nas:/photos", "/srv/photos")),
            // Mounted, or when one looks; what keeps nothing; the system's own disk; a name that begins alike.
            ("/mnt/docs", None, None),
            ("/srv/usb/docs", None, None),
            ("/srv/tmp/docs", None, None),
            ("/home", None, None),
            ("/srv/films2", None, None),
        ] {
            assert_eq!((away(folder, false), away(folder, true)), (over, inside), "{folder}");
        }
        // Another disk at the same point is one that is there: a new one, to put the files on.
        std::fs::write(
            &paths.mountinfo,
            format!(
                "{table}39 36 8:33 / /srv/photos rw - ext4 /dev/sdc1 rw\n40 36 8:34 / /srv/films rw - ext4 /dev/sdd1 rw\n"
            ),
        )
        .unwrap();
        assert_eq!((away("/srv/photos", true), away("/srv", true)), (None, None));
        // Written with a slash at its end, or through a link, a point is the one of the table; so for a plan.
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let at = |name: &str| base.join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("disk/docs")).unwrap();
        std::os::unix::fs::symlink(at("disk"), at("link")).unwrap();
        for point in [format!("{}/", at("disk")), at("link"), at("disk").replace("/disk", "//disk")] {
            std::fs::write(&paths.fstab, format!("UUID=9 {point} ext4 defaults 0 2\n")).unwrap();
            for folder in [at("disk"), at("disk/docs"), at("link/docs")] {
                std::fs::write(&paths.mountinfo, table).unwrap();
                assert_eq!(away(&folder, false), stand("UUID=9", &at("disk")), "{point} {folder}");
                assert_eq!(
                    watch.wanted_in(std::slice::from_ref(&folder))[&folder].point,
                    at("disk"),
                    "{point} {folder}"
                );
                let mounted = format!("{table}39 36 8:33 / {} rw - ext4 /dev/sdc1 rw\n", at("disk"));
                std::fs::write(&paths.mountinfo, mounted).unwrap();
                assert_eq!(away(&folder, false), None, "{point} {folder}");
            }
        }
        // Of a share the path alone is read: it is not looked into.
        std::fs::write(&paths.fstab, "nas:/share /srv/share/ nfs4 defaults 0 0\n").unwrap();
        std::fs::write(
            &paths.mountinfo,
            format!("{table}39 36 0:60 / /srv/share rw - nfs4 nas:/share rw\n"),
        )
        .unwrap();
        assert_eq!(away("/srv/share", true), None);
        // A drive for discs, whatever it may hold, is no disk of files.
        std::fs::write(&paths.fstab, "/dev/sr0 /srv/disc udf,iso9660 user 0 0\n").unwrap();
        assert_eq!(away("/srv/disc", true), None);
        std::fs::remove_file(&paths.mountinfo).unwrap();
        assert_eq!(away("/srv/photos", true), None, "nobody can tell");
    }

    /// The texts of udev and of the mount table are read with their escapes.
    #[test]
    fn reads_escapes_and_mounts() {
        assert_eq!(decode("My\\x20backup\\x2f2"), "My backup/2");
        assert_eq!(decode("bad\\xZZ"), "bad\\xZZ");
        assert_eq!(unescape("/media/My\\040disk"), "/media/My disk");
        let table = "36 1 0:36 / / rw - btrfs /dev/nvme0n1p2 rw\n\
                     80 36 0:50 / /srv/usb rw - autofs systemd-1 rw\n\
                     81 80 8:17 / /srv/usb rw,nosuid - ext4 /dev/sdb1 rw\n\
                     82 36 8:33 / /media/My\\040disk rw - vfat /dev/sdc1 rw\n\
                     broken line\n";
        let found = mounts(table);
        assert_eq!(found.len(), 4);
        assert_eq!(
            found[3],
            Mount {
                number: "8:33".into(),
                root: "/".into(),
                point: "/media/My disk".into(),
                fs_type: "vfat".into(),
                source: "/dev/sdc1".into()
            }
        );
        assert!(uuid_valid("2f6c1b2e-9a7d-4c1e-8f00-1234567890ab") && uuid_valid("ABCD-1234"));
        assert!(!uuid_valid("abc") && !uuid_valid("ab cd") && !uuid_valid("../x") && !uuid_valid(&"a".repeat(65)));
    }

    /// The line of fstab mounts on demand, never at boot, without programs nor devices; it is
    /// found again by UUID and folder.
    #[test]
    fn writes_and_finds_the_fstab_line() {
        let line = fstab_line("ABCD-1234", "ntfs", "/srv/My disk");
        assert_eq!(
            line,
            "UUID=ABCD-1234 /srv/My\\040disk ntfs3 nofail,noatime,nosuid,nodev,noexec,x-systemd.automount,x-systemd.idle-timeout=20s,x-systemd.device-timeout=2s 0 0"
        );
        // Shorter than the 60 seconds after which a desktop looks at the disk again: with as many it stays mounted.
        assert!(IDLE.trim_end_matches('s').parse::<u32>().unwrap() <= 40, "{IDLE}");
        assert!(fstab_line("u-1", "", "/a").contains(" auto "));
        assert!(fstab_has(&format!("# mine\n{line}\n"), "abcd-1234", "/srv/My disk/"));
        assert!(fstab_has(
            "/dev/disk/by-uuid/abcd-1234  /srv/x  ext4 defaults 0 2\n",
            "ABCD-1234",
            "/srv/x"
        ));
        assert!(fstab_has("UUID=\"u-1\" /srv/x ext4 defaults 0 2\n", "u-1", "/srv/x"));
        assert!(!fstab_has("# UUID=u-1 /srv/x ext4 defaults 0 2\n", "u-1", "/srv/x"));
        assert!(!fstab_has(
            "UUID=u-1 /srv/y ext4 defaults 0 2\nUUID=u-2 /srv/x ext4 defaults 0 2\n",
            "u-1",
            "/srv/x"
        ));
        assert!(!fstab_has("UUID=u-1\n", "u-1", "/srv/x"));
    }

    /// The system on an encrypted disk, on LVM, on a btrfs of two disks, or mounted under a name
    /// that is no device: its disks are not offered. One that is encrypted and not the
    /// system's is, with the folder it is mounted at.
    #[test]
    fn the_disks_of_the_system_have_many_names() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let ext4 = |uuid: &'static str| [("ID_FS_UUID", uuid), ("ID_FS_TYPE", "ext4")];
        let btrfs = |uuid: &'static str| [("ID_FS_UUID", uuid), ("ID_FS_TYPE", "btrfs")];
        let link = |minor: u32, to: &str| {
            let record = paths.udev.join(format!("b8:{minor}"));
            let text = std::fs::read_to_string(&record).unwrap();
            std::fs::write(&record, format!("S:mapper/{to}\n{text}")).unwrap();
        };
        plug_in(&paths, "dm-0", 100, &btrfs("aaaa-0001"));
        link(100, "luks-aaaa");
        plug_in(&paths, "sdb2", 101, &btrfs("aaaa-0001"));
        plug_in(&paths, "dm-1", 102, &ext4("aaaa-0002"));
        link(102, "vg-var");
        plug_in(&paths, "sda1", 103, &ext4("aaaa-0003"));
        plug_in(&paths, "dm-2", 104, &ext4("aaaa-0004"));
        link(104, "luks-usb");
        std::fs::write(
            &paths.mountinfo,
            "1 0 0:30 /root / rw - btrfs /dev/mapper/luks-aaaa rw\n2 1 8:102 / /var rw - ext4 /dev/mapper/vg-var rw\n\
             3 1 8:103 / /usr rw - ext4 /dev/root rw\n4 1 0:99 / /srv/usb rw - ext4 /dev/mapper/luks-usb rw\n",
        )
        .unwrap();
        let found = list(&paths).unwrap();
        let names: Vec<&str> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["dm-2"]);
        assert_eq!(found[0].mounts, ["/srv/usb"]);
    }

    /// The disks that could hold a storage: USB first, named, sized; not swap, members of a
    /// pool, loop devices nor the system's own.
    #[test]
    fn lists_the_disks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        assert_eq!(list(&paths), None, "no udev database: a container");
        usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
        plug_in(
            &paths,
            "sda1",
            1,
            &[
                ("ID_FS_UUID", "0123456789ABCDEF"),
                ("ID_FS_TYPE", "ntfs"),
                ("ID_MODEL", "ST2000"),
            ],
        );
        plug_in(&paths, "sda2", 2, &[("ID_FS_UUID", "aaaa-bbbb"), ("ID_FS_TYPE", "swap")]);
        plug_in(&paths, "sda3", 3, &[("ID_FS_UUID", "cccc-dddd"), ("ID_FS_TYPE", "ext4")]);
        plug_in(&paths, "sda4", 4, &[("ID_FS_TYPE", "ext4")]);
        plug_in(&paths, "loop0", 5, &[("ID_FS_UUID", "eeee-ffff"), ("ID_FS_TYPE", "squashfs")]);
        // The system's: its logs and its boot partition. Not the system's: a disk under /var/mnt.
        plug_in(&paths, "sdc1", 6, &[("ID_FS_UUID", "1111-aaaa"), ("ID_FS_TYPE", "ext4")]);
        plug_in(&paths, "sdc2", 7, &[("ID_FS_UUID", "2222-bbbb"), ("ID_FS_TYPE", "vfat")]);
        plug_in(&paths, "sdd1", 8, &[("ID_FS_UUID", "3333-cccc"), ("ID_FS_TYPE", "ext4")]);
        std::fs::write(
            &paths.mountinfo,
            "1 0 0:30 / / rw - ext4 /dev/sda3 rw\n2 1 8:1 / /mnt/old rw - ntfs3 /dev/sda1 rw\n\
             3 1 8:33 / /var/log rw - ext4 /dev/sdc1 rw\n4 1 8:34 / /boot/efi rw - vfat /dev/sdc2 rw\n\
             5 1 8:49 / /var/mnt/backup rw - ext4 /dev/sdd1 rw\n",
        )
        .unwrap();
        let found = list(&paths).unwrap();
        let names: Vec<&str> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["sdb1", "sda1", "sdd1"]);
        assert_eq!(
            found[0],
            Disk {
                name: "sdb1".into(),
                uuid: "2f6c1b2e-9a7d".into(),
                fs_type: "ext4".into(),
                label: "My backup".into(),
                model: "WD Elements 25A2".into(),
                size: 2048 * 512,
                usb: true,
                mounts: Vec::new(),
            }
        );
        assert_eq!(
            (found[1].usb, found[1].mounts.clone(), found[1].model.as_str()),
            (false, vec!["/mnt/old".to_string()], "ST2000")
        );
        // A storage's folder is where its disk is mounted, not a folder inside it.
        let uuid = "0123456789abcdef";
        assert_eq!(folder_inside(&found, uuid, "/mnt/old/backups").as_deref(), Some("/mnt/old"));
        assert_eq!(folder_inside(&found, uuid, "/mnt/old/"), None);
        assert_eq!(folder_inside(&found, uuid, "/mnt/older"), None);
        assert_eq!(folder_inside(&found, uuid, "/srv/usb"), None);
        assert_eq!(folder_inside(&found, "2f6c1b2e-9a7d", "/mnt/old/backups"), None);
    }

    /// A storage's disk is plugged in or out between two looks; the first look only notes it.
    /// Without udev's database, a mount at its folder says it is there.
    #[test]
    fn looks_at_the_disks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let watch = Watch::new(paths.clone());
        let mut config = Config::default();
        let storage = crate::config::storage_from_json(
            &json!({"name": "Usb", "kind": "local", "location": "/srv/usb", "disk_uuid": "2f6c1b2e-9a7d"}),
            "usbusb00",
            None,
        )
        .unwrap();
        assert!(storage.on_plug);
        config.storages.push(storage.clone());
        // No udev database: away unless mounted.
        assert!(!watch.present(&storage));
        std::fs::write(&paths.mountinfo, "80 1 0:50 / /srv/usb rw - autofs systemd-1 rw\n").unwrap();
        assert!(!watch.present(&storage), "an automount waiting is not the disk");
        std::fs::write(
            &paths.mountinfo,
            "80 1 0:50 / /srv/usb rw - autofs systemd-1 rw\n81 80 8:17 / /srv/usb rw - ext4 /dev/sdb1 rw\n",
        )
        .unwrap();
        assert!(watch.present(&storage) && watch.mounted("/srv/usb/"));
        std::fs::write(&paths.mountinfo, "").unwrap();
        // With udev's database: by UUID.
        plug_in(&paths, "sda1", 1, &[("ID_FS_UUID", "other-uuid"), ("ID_FS_TYPE", "ext4")]);
        assert_eq!(watch.look(&config, 1.0), (vec![], vec![]));
        assert_eq!(watch.status(&config)["usbusb00"]["present"], false);
        usb(&paths, "sdb1", 17, "2F6C1B2E-9A7D");
        assert!(watch.present(&storage), "a UUID in either case");
        assert_eq!(watch.look(&config, 2.0), (vec![storage.clone()], vec![]));
        assert_eq!(watch.look(&config, 3.0), (vec![], vec![]));
        let status = watch.status(&config)["usbusb00"].clone();
        assert_eq!(
            (status["present"].clone(), status["since"].clone(), status["fstab"].clone()),
            (json!(true), json!(2.0), json!(false))
        );
        assert!(status["fstab_line"].as_str().unwrap().contains(" /srv/usb ext4 "));
        std::fs::write(&paths.fstab, format!("{}\n", status["fstab_line"].as_str().unwrap())).unwrap();
        assert_eq!(watch.status(&config)["usbusb00"]["fstab"], true);
        unplug(&paths, "sdb1", 17);
        assert_eq!(watch.look(&config, 4.0), (vec![], vec![storage.clone()]));
        // A storage removed is forgotten; one not on a disk is always there.
        config.storages.clear();
        assert_eq!(watch.look(&config, 5.0), (vec![], vec![]));
        assert!(watch.states().is_empty());
        let plain = crate::config::storage_from_json(
            &json!({"name": "Here", "kind": "local", "location": "/srv/here", "on_plug": true}),
            "here0000",
            None,
        )
        .unwrap();
        assert!(watch.present(&plain) && !plain.on_plug);
    }

    /// A container has the folders of a machine that most plans are made of where it was given them; a machine, in their
    /// place. The page asks for no other.
    #[test]
    fn where_the_usual_folders_are() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for name in [
            "source/home",
            "source/etc",
            "own/opt",
            "given/srv",
            "source/var/lib/docker/volumes",
        ] {
            std::fs::create_dir_all(at(name)).unwrap();
        }
        let mut paths = paths_in(dir.path());
        let line = |(root, point, kind): (&str, &str, &str)| format!("30 1 8:1 {root} {point} rw - {kind} {kind} rw\n");
        let mounted = [
            ("/", "/", "overlay"),
            ("/home", &at("source/home"), "ext4"),
            ("/etc", &at("source/etc"), "ext4"),
            ("/volumes", &at("source/var/lib/docker/volumes"), "ext4"),
            ("/", &at("source/srv"), "nfs4"),
            ("/srv", &at("given/srv"), "ext4"),
        ];
        std::fs::write(&paths.mountinfo, mounted.map(line).concat()).unwrap();
        assert_eq!(Watch::new(paths.clone()).usual(&[at("source")]), None);
        paths.contained = true;
        let watch = Watch::new(paths);
        // A share is not looked into; what is in the container itself is not of the machine.
        let found = watch.usual(&[at("own"), at("source"), at("given/srv")]).unwrap();
        let expected = [
            ("/etc", "source/etc"),
            ("/home", "source/home"),
            ("/srv", "source/srv"),
            ("/var/lib/docker/volumes", "source/var/lib/docker/volumes"),
        ];
        assert_eq!(found, expected.map(|(usual, here)| (usual, at(here))).into());
        assert_eq!(watch.usual(&[at("given/srv")]).unwrap(), [("/srv", at("given/srv"))].into());
        let page = include_str!("../web/views/editor.js");
        let templates = page
            .split("const PLAN_TEMPLATES = [")
            .nth(1)
            .unwrap()
            .split("\n];")
            .next()
            .unwrap();
        let folders = templates.split("paths: [").skip(1).flat_map(|one| {
            let list = one.split(']').next().unwrap();
            list.split('"').skip(1).step_by(2)
        });
        assert_eq!(folders.collect::<std::collections::BTreeSet<_>>(), USUAL.into());
    }
}
