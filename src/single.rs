//! One QuickRest for each configuration folder.
//!
//! A second one on the same folder is a whole service: it would make every scheduled backup once more, take for
//! interrupted what the first is doing and begin it again, and go by the plans as they were when it started, a
//! retention changed since included. So the core holds a lock on its folder for as long as it runs. The kernel lets it
//! go with the process, however that ends: none is ever left behind.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::consts::COMMAND_SOCKET;

/// The file that the core locks, in its configuration folder: empty, and it stays there.
pub const LOCK_FILE: &str = "quickrest.lock";
/// How long a lock that is taken is tried again: a program that a core was starting as it ended has it for an
/// instant more.
const PATIENCE: Duration = Duration::from_secs(1);
/// How often, meanwhile.
const AGAIN_EVERY: Duration = Duration::from_millis(20);

// ---------------------------
//   Held
// ---------------------------
/// A configuration folder that is one core's alone, until this goes.
#[derive(Debug)]
pub struct Held {
    /// The file, locked; None where it could not be.
    _file: Option<File>,
}

// ---------------------------
//   hold
// ---------------------------
/// Take a configuration folder for the core that starts; the words of the refusal when another one runs on it.
/// Blocking, for PATIENCE at most.
///
/// One of before 0.3.14 has no lock, and is known by its answer on the command line's socket. Where the disk
/// takes no lock, or no file any more, that alone tells, and log says so: QuickRest starts all the same.
pub fn hold(config_dir: &Path, log: &dyn Fn(&str)) -> Result<Held, String> {
    if answers(config_dir) {
        return Err(refusal(config_dir));
    }
    let locked = open(config_dir, true).and_then(|file| Ok(lock(|| file.try_lock())?.then_some(file)));
    match locked {
        Ok(Some(file)) => Ok(Held { _file: Some(file) }),
        Ok(None) => Err(refusal(config_dir)),
        Err(err) => {
            log(&format!(
                "WARNING: cannot lock {}: {err}. QuickRest starts all the same: start no second one on this folder",
                config_dir.join(LOCK_FILE).display()
            ));
            Ok(Held { _file: None })
        }
    }
}

// ---------------------------
//   taken
// ---------------------------
/// Whether a core runs on a configuration folder: what hold would refuse, asked without taking it.
pub fn taken(config_dir: &Path) -> bool {
    let held = || open(config_dir, false).is_ok_and(|file| lock(|| file.try_lock()).is_ok_and(|mine| !mine));
    answers(config_dir) || held()
}

// ---------------------------
//   refusal
// ---------------------------
/// What is said to who starts a second one.
pub fn refusal(config_dir: &Path) -> String {
    format!(
        "QuickRest is running already, on the configuration in {}: a second one would make every backup twice, so this one \
         has not started",
        config_dir.display()
    )
}

// ---------------------------
//   answers
// ---------------------------
/// Whether a core answers the command line for a configuration folder.
fn answers(config_dir: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(config_dir.join(COMMAND_SOCKET)).is_ok()
}

// ---------------------------
//   open
// ---------------------------
/// Open the file to lock, without following a link nor waiting for the other end of a pipe; make it, when asked, where
/// there is none. To write, which nothing does: NFS gives this lock to no other.
fn open(config_dir: &Path, make: bool) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(make)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(config_dir.join(LOCK_FILE))
}

// ---------------------------
//   lock
// ---------------------------
/// Lock a file by trying, within PATIENCE: false when another process has it; an error when the disk takes no locks.
fn lock(mut trying: impl FnMut() -> Result<(), TryLockError>) -> std::io::Result<bool> {
    let began = Instant::now();
    loop {
        match trying() {
            Ok(()) => return Ok(true),
            // On a disk of SMB "permission denied" is how one hears that another has it.
            Err(TryLockError::Error(err)) if err.kind() != ErrorKind::PermissionDenied => return Err(err),
            Err(_) if began.elapsed() < PATIENCE => std::thread::sleep(AGAIN_EVERY),
            Err(_) => return Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder is one core's until that ends: by its lock, and where there is none by its answer.
    #[test]
    fn a_folder_has_one_core() {
        let dir = tempfile::tempdir().unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let log = |text: &str| said.borrow_mut().push(text.to_string());
        assert!(!taken(dir.path()) && !dir.path().join(LOCK_FILE).exists());
        let held = hold(dir.path(), &log).unwrap();
        assert!(taken(dir.path()));
        let refused = hold(dir.path(), &log).unwrap_err();
        assert!(
            refused.starts_with("QuickRest is running already, on the configuration in /"),
            "{refused}"
        );
        drop(held);
        assert!(!taken(dir.path()));
        // One that goes in a moment is waited for.
        let held = hold(dir.path(), &log).unwrap();
        let goes = std::thread::spawn(move || {
            std::thread::sleep(PATIENCE / 5);
            drop(held);
        });
        drop(hold(dir.path(), &log).unwrap());
        goes.join().unwrap();
        assert!(said.borrow().is_empty());

        // One of before the lock, or on a disk that has none.
        let other = std::os::unix::net::UnixListener::bind(dir.path().join(COMMAND_SOCKET)).unwrap();
        assert!(taken(dir.path()) && hold(dir.path(), &log).is_err());
        drop(other);

        // What a disk of SMB says of a lock that another has; and one that has no locks.
        assert!(!lock(|| Err(TryLockError::Error(ErrorKind::PermissionDenied.into()))).unwrap());
        assert!(lock(|| Err(TryLockError::Error(ErrorKind::Unsupported.into()))).is_err());

        // What cannot be locked does not keep QuickRest from starting: it is said. Nor is a link followed.
        let odd = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, odd.path().join(LOCK_FILE)).unwrap();
        assert!(hold(odd.path(), &log).is_ok() && !taken(odd.path()) && !elsewhere.exists());
        assert!(said.borrow()[0].starts_with("WARNING: cannot lock "), "{said:?}");
        let piped = tempfile::tempdir().unwrap();
        nix::unistd::mkfifo(&piped.path().join(LOCK_FILE), nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert!(hold(piped.path(), &log).is_ok() && !taken(piped.path()));
    }
}
