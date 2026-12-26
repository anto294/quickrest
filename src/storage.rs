//! Write the small files of the configuration folder so that a crash or a power cut never leaves half of one.
//!
//! The text goes to a new temporary file with a random name next to the target (made with
//! O_EXCL: never a link or a file planted at a known name, which root would write through),
//! flushed to the disk, then renamed over the target; the folder is flushed too, so the
//! rename itself survives. A reader sees the old file or the new one, never an empty one.
//! Blocking: call it with `spawn_blocking` from async code.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// How the folder begins where the engine keeps the packs it takes out of a repository (engine/upkeep.rs).
pub const PACKS_PREFIX: &str = ".packs-";

// ---------------------------
//   write_atomic
// ---------------------------
/// Replace path with bytes in one step, readable and writable by the owner only.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(parent)?;
    tmp.as_file().set_permissions(Permissions::from_mode(0o600))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    // Some file systems cannot open or flush a folder; the rename is done anyway.
    if let Ok(folder) = File::open(parent) {
        let _ = folder.sync_all();
    }
    Ok(())
}

// ---------------------------
//   tidy
// ---------------------------
/// Remove from folder the files of a moment that a kill or a power cut left there, how many: nobody
/// would look for them, and what they hold may be a secret. They are those of write_atomic, a key
/// given to restic (engine/upkeep.rs), a history taken aside (api/state.rs); by their names, that
/// end with six random letters, and only files, but for the folder of the packs of a repair
/// (PACKS_PREFIX). For who knows that nobody else is writing there.
pub fn tidy(folder: &Path) -> usize {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let removed = |entry: &fs::DirEntry| {
        let (name, Ok(kind)) = (entry.file_name(), entry.file_type()) else {
            return false;
        };
        let name = name.to_string_lossy();
        if kind.is_dir() {
            return name.strip_prefix(PACKS_PREFIX).is_some_and(random) && fs::remove_dir_all(entry.path()).is_ok();
        }
        kind.is_file() && is_of_a_moment(&name) && fs::remove_file(entry.path()).is_ok()
    };
    entries.filter(removed).count()
}

/// Whether text is what makes the name of a file of a moment its own: six letters or digits.
fn random(text: &str) -> bool {
    text.len() == 6 && text.bytes().all(|letter| letter.is_ascii_alphanumeric())
}

/// Whether a file has the name of one of a moment: ".config.json.x7Kq2a.tmp", ".key-x7Kq2a",
/// ".restore-x7Kq2a.db".
fn is_of_a_moment(name: &str) -> bool {
    let written = name.strip_prefix('.').and_then(|name| name.strip_suffix(".tmp"));
    written
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(of, last)| !of.is_empty() && random(last))
        || name.strip_prefix(".key-").is_some_and(random)
        || name
            .strip_prefix(".restore-")
            .and_then(|name| name.strip_suffix(".db"))
            .is_some_and(random)
}

// ---------------------------
//   read_small
// ---------------------------
/// Read a file of at most limit bytes without following a last link; None when it is missing.
pub fn read_small(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = match OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!("{} is not a regular file", path.display())));
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(io::Error::other(format!("{} is larger than {limit} bytes", path.display())));
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a stop left goes, and nothing else: neither a folder, nor a link, nor a file of somebody.
    #[test]
    fn what_a_stop_left_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let left = [".secrets.json.2Yz3pQ.tmp", ".key-t9l9Vm", ".restore-a1B2c3.db"];
        let kept = [
            "secrets.json",
            ".notes.tmp",
            ".a.toolong7.tmp",
            ".x.ab-cd1.tmp",
            ".key-note",
            ".abcdef.tmp",
            "key-t9l9Vm",
            ".restore-a1B2c3",
        ];
        for name in left.iter().chain(&kept) {
            fs::write(at(name), "x").unwrap();
        }
        fs::create_dir(at(".config.json.aaaaaa.tmp")).unwrap();
        // The folder of a repair goes with what is in it; no other folder does.
        for folder in [".packs-x7Kq2a", ".packs-mine"] {
            fs::create_dir(at(folder)).unwrap();
            fs::write(at(folder).join("pack-1"), "x").unwrap();
        }
        std::os::unix::fs::symlink(at("secrets.json"), at(".link.json.bbbbbb.tmp")).unwrap();
        assert_eq!(tidy(dir.path()), left.len() + 1);
        assert!(!at(".packs-x7Kq2a").exists() && at(".packs-mine/pack-1").exists());
        for name in left {
            assert!(!at(name).exists(), "{name}");
        }
        for name in kept.iter().chain(&[".config.json.aaaaaa.tmp", ".link.json.bbbbbb.tmp"]) {
            assert!(at(name).exists(), "{name}");
        }
        assert_eq!(tidy(&at("none")), 0);
        // Those that are really written have such names.
        let file = tempfile::Builder::new().prefix(".key-").tempfile_in(dir.path()).unwrap();
        assert!(is_of_a_moment(&file.path().file_name().unwrap().to_string_lossy()));
    }

    /// A file is replaced whole, with the owner's rights only, and nothing is left beside it.
    #[test]
    fn writes_whole_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/folder/config.json");
        write_atomic(&path, b"first").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // Over a file others could read: the new one is the owner's alone.
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, b"second, longer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second, longer");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        write_atomic(&path, b"").unwrap();
        assert!(fs::read(&path).unwrap().is_empty());
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["config.json"]);
        // A link at the target is replaced, never written through.
        let other = dir.path().join("other.txt");
        fs::write(&other, "untouched").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "untouched");
        assert!(fs::symlink_metadata(&link).unwrap().is_file());
        // A folder at the target: an error, and no temporary file left.
        let folder = dir.path().join("taken");
        fs::create_dir_all(folder.join("inside")).unwrap();
        assert!(write_atomic(&folder, b"x").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    /// A small file is read up to its limit, never through a link, never a folder.
    #[test]
    fn reads_small_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        assert_eq!(read_small(&path, 10).unwrap(), None);
        fs::write(&path, "0123456789").unwrap();
        assert_eq!(read_small(&path, 10).unwrap().unwrap(), b"0123456789");
        assert!(read_small(&path, 9).unwrap_err().to_string().contains("larger than 9"));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_small(&link, 10).is_err());
        assert!(
            read_small(dir.path(), 10)
                .unwrap_err()
                .to_string()
                .contains("not a regular file")
        );
    }
}
