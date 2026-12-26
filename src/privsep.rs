//! Privilege separation, the root side: the user, folder, socket and environment of the gateway.
//!
//! The core runs as root and never listens on the network. It starts the gateway
//! (`quickrest gateway`) as WEBUI_USER, which only gets:
//!
//! - /config/web (mode 0700, its own): the credentials and the self-signed TLS pair. Root
//!   never writes in it. The rest of /config is root's, mode 0600 (the core runs with
//!   umask 077).
//! - /config/web-tls (root's, readable by its group): a copy of TLS_CERT and TLS_KEY, when
//!   they are set.
//! - a Unix socket to the core, in a folder only root and that user's group can enter.
//! - a short list of environment variables: nothing it does not need.
//!
//! No secret of the core reaches the gateway: repository keys and backend credentials live
//! in /config/secrets.json (root, 0600), and no answer of the core API holds them.
//!
//! Run as another user than root (tests, development), the gateway runs as that same user
//! and nothing changes owner.

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix::unistd::{Gid, Uid, User, chown, geteuid, getuid};

use crate::consts::{COMMAND_SOCKET, CORE_SOCKET_ENV, DEFAULT_WEB_USER, Env, WEB_DIR, WEB_DIR_ENV, env_text};
use crate::storage::write_atomic;

/// The socket of the core, in its folder.
pub const SOCKET_FILE: &str = "core.sock";
/// The home of the gateway: nothing there, nothing writable.
pub const GATEWAY_HOME: &str = "/nonexistent";
/// The prefix of the temporary folder used when /config/web cannot be made.
pub const TEMP_WEB_PREFIX: &str = "quickrest-web-";
/// Root's copy of TLS_CERT and TLS_KEY, readable by the gateway's group.
pub const GIVEN_TLS_DIR: &str = "web-tls";
/// The copy of the certificate.
pub const GIVEN_CERT: &str = "cert.pem";
/// The copy of the key.
pub const GIVEN_KEY: &str = "key.pem";
/// A certificate or key larger than this is not one.
pub const MAX_TLS_FILE: u64 = 1024 * 1024;
/// What every PEM certificate or key holds.
const PEM_MARK: &str = "-----BEGIN ";
/// The environment of the gateway: these names, and nothing else.
pub const GATEWAY_ENV: &[&str] = &[
    "PATH",
    "TZ",
    "LANG",
    "LC_ALL",
    "APP_VERSION",
    "WEBUI_PORT",
    "WEBUI_HOST",
    "WEBUI_ALLOW",
    "WEBUI_TRUSTED_PROXIES",
    "WEBUI_HOSTS",
    "WEBUI_USERNAME",
    "WEBUI_PASSWORD",
    "ENABLE_TLS",
    "FORCE_HTTPS",
    "WEBUI_RESET_2FA",
    "WEBUI_LOCAL_LOGIN",
    "OIDC_ISSUER",
    "OIDC_CLIENT_ID",
    "OIDC_CLIENT_SECRET",
    "OIDC_REDIRECT_URL",
    "OIDC_NAME",
    "OIDC_SCOPES",
    "OIDC_USERNAME_CLAIM",
    "OIDC_GROUPS_CLAIM",
    "OIDC_ROLES",
    "OIDC_ONLY",
    "FOUR_EYES",
    "METRICS_TOKEN",
];
/// A client secret file larger than this is not one.
const MAX_SECRET_FILE: u64 = 64 * 1024;
/// The mode bits of a file a user could write besides its owner.
const OTHERS_WRITE: u32 = 0o022;

/// Where privsep reports.
pub type Log<'a> = &'a dyn Fn(&str);

// ---------------------------
//   WebUser
// ---------------------------
/// The user the gateway runs as: None for uid and gid means the current user (not root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebUser {
    /// Its name.
    pub name: String,
    /// Its user ID, when the core is root.
    pub uid: Option<u32>,
    /// Its group ID, when the core is root.
    pub gid: Option<u32>,
}

// ---------------------------
//   WebUser impl
// ---------------------------
impl WebUser {
    /// The user IDs that may connect to the core: the gateway's and root's, or the current user.
    pub fn peers(&self) -> Vec<u32> {
        self.uid.map_or_else(|| vec![getuid().as_raw()], |uid| vec![0, uid])
    }
}

// ---------------------------
//   web_user
// ---------------------------
/// The user of the gateway: WEBUI_USER (default DEFAULT_WEB_USER); None when it cannot be used.
///
/// Not running as root, the gateway runs as the current user. As root, a user that does
/// not exist, root, and a user whose group is root's give None: the gateway does not start,
/// with an error in the log, and the core goes on running the scheduled backups. It never
/// falls back to nobody, which other services of the host may run as.
pub fn web_user(name: &str, log: Log<'_>) -> Option<WebUser> {
    if !geteuid().is_root() {
        let uid = getuid();
        let name = User::from_uid(uid).ok().flatten().map_or_else(|| uid.to_string(), |u| u.name);
        return Some(WebUser {
            name,
            uid: None,
            gid: None,
        });
    }
    let wanted = if name.trim().is_empty() {
        DEFAULT_WEB_USER
    } else {
        name.trim()
    };
    match User::from_name(wanted) {
        Ok(Some(user)) if user.uid.is_root() || user.gid.as_raw() == 0 => {
            log(&format!(
                "WEBUI_USER {wanted} is root or in root's group: the web UI does not start (the backups still run)"
            ));
            None
        }
        Ok(Some(user)) => Some(WebUser {
            name: user.name,
            uid: Some(user.uid.as_raw()),
            gid: Some(user.gid.as_raw()),
        }),
        _ => {
            log(&format!(
                "WEBUI_USER {wanted} does not exist: the web UI does not start (the backups still run)"
            ));
            None
        }
    }
}

// ---------------------------
//   give
// ---------------------------
/// Give a file or a folder (and what is in it) to the user of the gateway.
///
/// Never follows a link, and skips a file with more than one name: a hard link could be
/// another name of a file of root's.
fn give(path: &Path, user: &WebUser, log: Log<'_>) -> io::Result<()> {
    let (Some(uid), Some(gid)) = (user.uid, user.gid) else {
        return Ok(());
    };
    let info = fs::symlink_metadata(path)?;
    if info.is_dir() {
        for entry in fs::read_dir(path)? {
            give(&entry?.path(), user, log)?;
        }
    } else if info.is_file() && info.nlink() > 1 {
        log(&format!(
            "Not giving {} to {}: it has more than one name",
            path.display(),
            user.name
        ));
        return Ok(());
    }
    nix::unistd::fchownat(
        nix::fcntl::AT_FDCWD,
        path,
        Some(Uid::from_raw(uid)),
        Some(Gid::from_raw(gid)),
        nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
    )
    .map_err(io::Error::from)
}

// ---------------------------
//   prepare_web_dir
// ---------------------------
/// Make /config/web for the gateway and return it; a temporary folder when that fails; None for no gateway at all.
///
/// The backups come first: a /config that cannot hold the folder (read only, a link in its
/// place) costs the stored credentials while it lasts, never the core. The gateway then
/// asks for a new setup, with the code of the log like a first start.
///
/// A /config the gateway could write and that cannot be closed (NFS with root_squash, an
/// ACL of the host) gives None: the core keeps its configuration, the keys and the history
/// there, and a gateway taken over could plant them. The core then runs the backups alone.
pub fn prepare_web_dir(config_dir: &Path, user: &WebUser, log: Log<'_>) -> Option<PathBuf> {
    match make_web_dir(config_dir, user, log) {
        Ok(folder) => Some(folder),
        Err(PrepareError::Open(text)) => {
            log(&format!(
                "{text}; no gateway, so no web UI: the core alone runs the backups. Fix the owner or mode of the folder"
            ));
            None
        }
        Err(PrepareError::Io(err)) => {
            // The folders of earlier failed starts: only one is ever in use.
            for stale in fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
                let stale_path = stale.path();
                let is_ours = stale.file_name().to_string_lossy().starts_with(TEMP_WEB_PREFIX);
                if is_ours && fs::symlink_metadata(&stale_path).is_ok_and(|m| m.is_dir()) {
                    let _ = fs::remove_dir_all(&stale_path);
                }
            }
            let folder = tempfile::Builder::new().prefix(TEMP_WEB_PREFIX).tempdir().ok()?.keep();
            if let Err(give_err) = give(&folder, user, log) {
                log(&format!("Cannot give {} to {}: {give_err}", folder.display(), user.name));
                return None;
            }
            log(&format!(
                "Cannot prepare the gateway's folder in {} ({err}): it uses {} until the next start",
                config_dir.display(),
                folder.display()
            ));
            Some(folder)
        }
    }
}

// ---------------------------
//   PrepareError
// ---------------------------
/// Why /config/web could not be made.
#[derive(Debug)]
enum PrepareError {
    /// /config is writable by the gateway's user and cannot be closed.
    Open(String),
    /// Another error.
    Io(io::Error),
}

// ---------------------------
//   PrepareError From
// ---------------------------
impl From<io::Error> for PrepareError {
    /// An I/O error.
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

// ---------------------------
//   make_web_dir
// ---------------------------
/// Make /config/web for the gateway and return it.
///
/// What is in the folder is the gateway's: root never writes, changes or follows anything
/// in it, so a gateway taken over cannot turn a link there into a write as root. Root only
/// makes the folder and gives it to the user when it belonged to another. /config itself
/// gets the search bit for others, so the gateway can reach its folder and nothing else,
/// after close_config made sure the gateway cannot write it.
fn make_web_dir(config_dir: &Path, user: &WebUser, log: Log<'_>) -> Result<PathBuf, PrepareError> {
    fs::create_dir_all(config_dir)?;
    if user.uid.is_some() {
        close_config(config_dir, user, log).map_err(PrepareError::Open)?;
    }
    let web_dir = config_dir.join(WEB_DIR);
    match fs::symlink_metadata(&web_dir) {
        Ok(info) if !info.is_dir() => return Err(io::Error::other(format!("{} is not a folder", web_dir.display())).into()),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(&web_dir)?,
        Err(err) => return Err(err.into()),
    }
    // Not a link (checked above), in root's /config.
    fs::set_permissions(&web_dir, fs::Permissions::from_mode(0o700))?;
    if let Some(uid) = user.uid {
        if fs::symlink_metadata(&web_dir)?.uid() != uid {
            give(&web_dir, user, log)?;
        }
        let mode = fs::metadata(config_dir)?.permissions().mode() & 0o7777;
        if let Err(err) = fs::set_permissions(config_dir, fs::Permissions::from_mode(mode | 0o001)) {
            log(&format!("Cannot let the gateway into {}: {err}", config_dir.display()));
        }
    }
    Ok(web_dir)
}

// ---------------------------
//   close_config
// ---------------------------
/// Make sure the gateway's user cannot write /config, where root keeps its files; the reason when it cannot.
///
/// The core writes its configuration, secrets and history there, and takes for granted
/// that only root can add or swap a name in it. A folder the gateway could write (its own,
/// its group's, or everyone's, with the sticky bit too: it only protects names that exist)
/// is given to root and closed to writes by others.
fn close_config(config_dir: &Path, user: &WebUser, log: Log<'_>) -> Result<(), String> {
    let info = fs::metadata(config_dir).map_err(|err| format!("{}: {err}", config_dir.display()))?;
    let mode = info.mode() & 0o7777;
    let own = Some(info.uid()) == user.uid;
    let group = mode & 0o020 != 0 && Some(info.gid()) == user.gid;
    let everyone = mode & 0o002 != 0;
    if !(own || group || everyone) {
        return Ok(());
    }
    log(&format!(
        "{}: the gateway could write it (owner {}, group {}, mode {mode:o}): giving it to root and closing it to writes by others",
        config_dir.display(),
        info.uid(),
        info.gid()
    ));
    let closed = (|| -> io::Result<()> {
        if own {
            chown(config_dir, Some(Uid::from_raw(0)), None)?;
        }
        fs::set_permissions(config_dir, fs::Permissions::from_mode(mode & !OTHERS_WRITE))
    })();
    closed.map_err(|err| {
        format!(
            "{} is writable by the gateway's user and cannot be closed: {err}",
            config_dir.display()
        )
    })
}

// ---------------------------
//   tighten_config
// ---------------------------
/// Make root's files and folders of /config root's alone: nothing for the group or others.
///
/// The core writes them with umask 077; a file copied in by hand may be 0644. What the
/// owner may do stays as it is: a hook placed with mode 0755 is still a program to run
/// (0700). The gateway's folder (web/) and root's copy for its group (web-tls/) keep their
/// modes, and no link is followed.
pub fn tighten_config(config_dir: &Path, log: Log<'_>) {
    let skip = [config_dir.join(WEB_DIR), config_dir.join(GIVEN_TLS_DIR)];
    let mut changed = 0;
    let mut folders = vec![config_dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(info) = fs::symlink_metadata(&path) else { continue };
            if info.file_type().is_symlink() || skip.contains(&path) {
                continue;
            }
            if info.is_dir() {
                folders.push(path.clone());
            }
            let mode = info.mode() & 0o7777;
            // Nothing for the group or others: already closed.
            if mode.trailing_zeros() >= 6 {
                continue;
            }
            match fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o700)) {
                Ok(()) => changed += 1,
                Err(err) => log(&format!("Cannot close {} to other users: {err}", path.display())),
            }
        }
    }
    if changed > 0 {
        log(&format!(
            "Closed {changed} files and folders of {} to other users",
            config_dir.display()
        ));
    }
}

// ---------------------------
//   gateway_can_change
// ---------------------------
/// Whether the gateway's user could change the file or put another in its place.
///
/// Every part of the path, as written and as its links lead, is checked: one that the user
/// owns, or a folder that it may write (its group's, or everyone's without the sticky bit),
/// lets it swap the file for a link to a file of root's, which root would then copy for it.
fn gateway_can_change(source: &str, user: &WebUser) -> bool {
    let Some(uid) = user.uid else {
        return false;
    };
    let written = std::path::absolute(source).unwrap_or_else(|_| PathBuf::from(source));
    let real = fs::canonicalize(source).unwrap_or_else(|_| written.clone());
    for path in [written, real] {
        for part in path.ancestors() {
            let Ok(info) = fs::symlink_metadata(part) else { continue };
            if info.uid() == uid {
                return true;
            }
            let mode = info.mode();
            if info.is_dir()
                && mode & 0o1000 == 0
                && (mode & 0o002 != 0 || (mode & 0o020 != 0 && Some(info.gid()) == user.gid))
            {
                return true;
            }
        }
    }
    false
}

// ---------------------------
//   read_pem
// ---------------------------
/// Read a PEM file as root: a regular file, not through a last link, at most MAX_TLS_FILE bytes.
///
/// A file without a PEM block is refused, so a wrong path never hands the gateway the text
/// of another file of root's.
fn read_pem(source: &str) -> io::Result<Vec<u8>> {
    let data = crate::storage::read_small(Path::new(source), MAX_TLS_FILE)?.ok_or_else(|| {
        io::Error::other(format!(
            "{source} is missing, not a regular file, or larger than {MAX_TLS_FILE} bytes"
        ))
    })?;
    if !String::from_utf8_lossy(&data).contains(PEM_MARK) {
        return Err(io::Error::other(format!("{source} is not a PEM file")));
    }
    Ok(data)
}

// ---------------------------
//   given_tls
// ---------------------------
/// Copy TLS_CERT and TLS_KEY where the gateway can read them, and return the copies.
///
/// The copies go to /config/web-tls, root's folder that only the gateway's group may read,
/// so the gateway cannot change them. Root copies only files the gateway cannot change or
/// replace by a link (one in /config/web is the gateway's own: it reads it itself). A half
/// pair, or a pair that cannot be read, is returned as it was given: the gateway then
/// reports it and leaves HTTPS off.
pub fn given_tls(config_dir: &Path, user: &WebUser, cert: &str, key: &str, log: Log<'_>) -> (String, String) {
    let folder = config_dir.join(GIVEN_TLS_DIR);
    let remove = || {
        if fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = fs::remove_file(&folder);
        } else {
            let _ = fs::remove_dir_all(&folder);
        }
    };
    let as_given = (cert.to_string(), key.to_string());
    if cert.is_empty() || key.is_empty() {
        remove();
        return as_given;
    }
    if [cert, key].iter().any(|source| gateway_can_change(source, user)) {
        remove();
        log("TLS_CERT and TLS_KEY are in a place of the gateway's user: it reads them itself");
        return as_given;
    }
    let copied = (|| -> io::Result<(String, String)> {
        remove();
        fs::create_dir(&folder)?;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))?;
        let mut targets = Vec::new();
        for (source, name) in [(cert, GIVEN_CERT), (key, GIVEN_KEY)] {
            let target = folder.join(name);
            write_atomic(&target, &read_pem(source)?)?;
            if let Some(gid) = user.gid {
                chown(&target, Some(Uid::from_raw(0)), Some(Gid::from_raw(gid)))?;
                fs::set_permissions(&target, fs::Permissions::from_mode(0o640))?;
            }
            targets.push(target.to_string_lossy().into_owned());
        }
        if let Some(gid) = user.gid {
            chown(&folder, Some(Uid::from_raw(0)), Some(Gid::from_raw(gid)))?;
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o750))?;
        }
        Ok((targets[0].clone(), targets[1].clone()))
    })();
    copied.unwrap_or_else(|err| {
        // Never half a pair.
        remove();
        log(&format!("Cannot copy TLS_CERT and TLS_KEY for the gateway: {err}"));
        as_given
    })
}

// ---------------------------
//   socket_dir
// ---------------------------
/// A new folder for the core's socket, which only root and the gateway's group can enter.
pub fn socket_dir(user: &WebUser) -> io::Result<PathBuf> {
    let folder = tempfile::Builder::new().prefix("quickrest-").tempdir()?.keep();
    if let Some(gid) = user.gid {
        chown(&folder, Some(Uid::from_raw(0)), Some(Gid::from_raw(gid)))?;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o710))?;
    }
    Ok(folder)
}

// ---------------------------
//   secure_socket
// ---------------------------
/// Let the gateway's group, and only it, connect to the core's socket.
pub fn secure_socket(path: &Path, user: &WebUser) -> io::Result<()> {
    if let Some(gid) = user.gid {
        chown(path, Some(Uid::from_raw(0)), Some(Gid::from_raw(gid)))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o660))
    } else {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
}

// ---------------------------
//   command_socket
// ---------------------------
/// Listen on COMMAND_SOCKET in config_dir, for the command line: only the user the core runs as
/// may open it, never the gateway's (the caller checks who connects too).
///
/// It is in config_dir, and not beside the gateway's socket, because a service's /tmp is its own
/// (PrivateTmp): a command started outside it would find nothing there. One left by a core that
/// was killed is replaced; one another core still answers on is that core's, and stays.
pub fn command_socket(config_dir: &Path) -> io::Result<(tokio::net::UnixListener, PathBuf)> {
    let path = config_dir.join(COMMAND_SOCKET);
    match fs::symlink_metadata(&path) {
        Ok(info) if !info.file_type().is_socket() => {
            return Err(io::Error::other("something that is not a socket is there"));
        }
        Ok(_) if std::os::unix::net::UnixStream::connect(&path).is_ok() => {
            return Err(io::Error::other("another QuickRest answers there"));
        }
        Ok(_) => fs::remove_file(&path)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, path))
}

// ---------------------------
//   is_alone
// ---------------------------
/// Whether no other core answers for config_dir on its command line's socket.
pub fn is_alone(config_dir: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(config_dir.join(COMMAND_SOCKET)).is_err()
}

// ---------------------------
//   gateway_env
// ---------------------------
/// The environment of the gateway: GATEWAY_ENV, where to find the core and its folder, and the TLS pair to use.
pub fn gateway_env(env: &Env, socket_path: &Path, web_dir: &Path, cert: &str, key: &str) -> Env {
    let mut result: Env = GATEWAY_ENV
        .iter()
        .filter_map(|name| env.get(*name).map(|v| ((*name).to_string(), v.clone())))
        .collect();
    result.insert(CORE_SOCKET_ENV.into(), socket_path.to_string_lossy().into_owned());
    result.insert(WEB_DIR_ENV.into(), web_dir.to_string_lossy().into_owned());
    // Single sign-on is asked of its provider from there, and that over https alone.
    let proxies = crate::proxy::Proxies::from_env(env).unwrap_or_default();
    result.extend(proxies.of_https());
    // Nothing writable: no program of the gateway keeps files there.
    result.insert("HOME".into(), GATEWAY_HOME.into());
    for (name, value) in [("TLS_CERT", cert), ("TLS_KEY", key)] {
        if !value.is_empty() {
            result.insert(name.into(), value.into());
        }
    }
    result
}

// ---------------------------
//   oidc_files
// ---------------------------
/// The files of single sign-on, read as root for the gateway (which may not reach them):
/// OIDC_CLIENT_SECRET_FILE as OIDC_CLIENT_SECRET, OIDC_CA_FILE (PEM) as OIDC_CA. A file
/// that cannot be read is reported and left out: the gateway then reports the settings as
/// incomplete, and single sign-on stays off.
pub fn oidc_files(env: &Env, log: Log<'_>) -> Env {
    let mut result = Env::new();
    let secret = env_text(env, "OIDC_CLIENT_SECRET_FILE").trim();
    if !secret.is_empty() {
        match crate::storage::read_small(Path::new(secret), MAX_SECRET_FILE) {
            Ok(Some(data)) => {
                result.insert("OIDC_CLIENT_SECRET".into(), String::from_utf8_lossy(&data).trim().to_string());
            }
            Ok(None) => log(&format!(
                "OIDC_CLIENT_SECRET_FILE {secret} is missing, not a regular file, or too large"
            )),
            Err(err) => log(&format!("OIDC_CLIENT_SECRET_FILE {secret} cannot be read: {err}")),
        }
    }
    let ca = env_text(env, "OIDC_CA_FILE").trim();
    if !ca.is_empty() {
        match read_pem(ca) {
            Ok(data) => {
                result.insert("OIDC_CA".into(), String::from_utf8_lossy(&data).into_owned());
            }
            Err(err) => log(&format!("OIDC_CA_FILE cannot be used: {err}")),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// The lines a test log kept.
    type Lines = RefCell<Vec<String>>;

    /// A log that keeps its lines.
    fn logger() -> (Lines, impl Fn(&Lines, &str)) {
        (RefCell::new(Vec::new()), |lines: &Lines, text: &str| {
            lines.borrow_mut().push(text.to_string());
        })
    }

    /// The current user as a gateway's user "as root": uid and gid set.
    fn as_root_user() -> WebUser {
        WebUser {
            name: "me".into(),
            uid: Some(getuid().as_raw()),
            gid: Some(nix::unistd::getgid().as_raw()),
        }
    }

    /// Mode bits of a path.
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn the_current_user_without_root() {
        if geteuid().is_root() {
            return;
        }
        let (lines, add) = logger();
        let user = web_user("anyone", &|t| add(&lines, t)).unwrap();
        assert_eq!(user.uid, None);
        assert_eq!(user.peers(), vec![getuid().as_raw()]);
        assert_eq!(as_root_user().peers(), vec![0, getuid().as_raw()]);
    }

    #[test]
    fn web_dir_made_and_config_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (lines, add) = logger();
        let log = |t: &str| add(&lines, t);
        let config = dir.path().join("config");
        let web = prepare_web_dir(
            &config,
            &WebUser {
                name: "me".into(),
                uid: None,
                gid: None,
            },
            &log,
        )
        .unwrap();
        assert_eq!(web, config.join(WEB_DIR));
        assert_eq!(mode(&web), 0o700);
        // A file in place of the folder: a temporary folder instead.
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(WEB_DIR), "x").unwrap();
        let temp = prepare_web_dir(
            &other,
            &WebUser {
                name: "me".into(),
                uid: None,
                gid: None,
            },
            &log,
        )
        .unwrap();
        assert!(temp.file_name().unwrap().to_string_lossy().starts_with(TEMP_WEB_PREFIX));
        fs::remove_dir_all(&temp).unwrap();
        // The gateway owns /config: it cannot be given to root without being root.
        if !geteuid().is_root() {
            assert!(prepare_web_dir(&config, &as_root_user(), &log).is_none());
            assert!(lines.borrow().last().unwrap().contains("no gateway"));
        }
        // Nobody else may write: nothing to close.
        let closed = dir.path().join("closed");
        fs::create_dir(&closed).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
        let stranger = WebUser {
            name: "x".into(),
            uid: Some(65534),
            gid: Some(65534),
        };
        assert!(close_config(&closed, &stranger, &log).is_ok());
        // Writable by everyone: closed (the owner stays).
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(close_config(&closed, &stranger, &log).is_ok());
        assert_eq!(mode(&closed), 0o755);
    }

    #[test]
    fn tightens_root_files() {
        let dir = tempfile::tempdir().unwrap();
        let (lines, add) = logger();
        let config = dir.path();
        fs::create_dir_all(config.join("sub")).unwrap();
        fs::create_dir_all(config.join(WEB_DIR)).unwrap();
        fs::write(config.join("sub/a.json"), "{}").unwrap();
        fs::write(config.join("b.json"), "{}").unwrap();
        fs::set_permissions(config.join("sub/a.json"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(config.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(config.join("b.json"), fs::Permissions::from_mode(0o600)).unwrap();
        // A hook placed as the guide says: still a program once closed.
        fs::write(config.join("sub/hook"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(config.join("sub/hook"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(config.join(WEB_DIR), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", config.join("link")).unwrap();
        tighten_config(config, &|t| add(&lines, t));
        assert_eq!(mode(&config.join("sub/a.json")), 0o600);
        assert_eq!(mode(&config.join("sub/hook")), 0o700);
        assert_eq!(mode(&config.join("sub")), 0o700);
        assert_eq!(mode(&config.join(WEB_DIR)), 0o755);
        assert_eq!(lines.borrow().len(), 1);
        tighten_config(config, &|t| add(&lines, t));
        assert_eq!(lines.borrow().len(), 1, "nothing left to change");
    }

    #[test]
    fn copies_tls_pairs_root_owns() {
        let dir = tempfile::tempdir().unwrap();
        let (lines, add) = logger();
        let log = |t: &str| add(&lines, t);
        let config = dir.path().join("config");
        fs::create_dir(&config).unwrap();
        let cert = dir.path().join("cert.pem");
        let key = dir.path().join("key.pem");
        fs::write(&cert, "-----BEGIN CERTIFICATE-----\n").unwrap();
        fs::write(&key, "-----BEGIN PRIVATE KEY-----\n").unwrap();
        let (c, k) = (cert.to_str().unwrap(), key.to_str().unwrap());
        let me = WebUser {
            name: "me".into(),
            uid: None,
            gid: None,
        };
        let (copied_cert, copied_key) = given_tls(&config, &me, c, k, &log);
        assert_eq!(copied_cert, config.join(GIVEN_TLS_DIR).join(GIVEN_CERT).to_string_lossy());
        assert_eq!(fs::read_to_string(copied_key).unwrap(), "-----BEGIN PRIVATE KEY-----\n");
        // Half a pair: as given, and no copy left.
        assert_eq!(given_tls(&config, &me, c, "", &log), (c.to_string(), String::new()));
        assert!(!config.join(GIVEN_TLS_DIR).exists());
        // Not a PEM file.
        fs::write(&key, "secret").unwrap();
        assert_eq!(given_tls(&config, &me, c, k, &log), (c.to_string(), k.to_string()));
        assert!(!config.join(GIVEN_TLS_DIR).exists());
        assert!(lines.borrow().last().unwrap().contains("not a PEM"));
        // Files of the gateway's user: it reads them itself.
        assert_eq!(
            given_tls(&config, &as_root_user(), c, k, &log),
            (c.to_string(), k.to_string())
        );
        assert!(gateway_can_change(c, &as_root_user()));
        assert!(!gateway_can_change(c, &me));
        assert!(!gateway_can_change(
            "/tmp/x",
            &WebUser {
                name: "x".into(),
                uid: Some(65534),
                gid: Some(65534)
            }
        ));
    }

    /// The command line's socket made anew, once nobody listens on the one left behind. A program
    /// that a test beside this one is starting has a copy of the listener, until it runs: an instant.
    fn made_anew(config_dir: &Path) -> tokio::net::UnixListener {
        let start = std::time::Instant::now();
        loop {
            match command_socket(config_dir) {
                Ok((listener, _)) => return listener,
                Err(why) => assert!(start.elapsed().as_secs() < 5, "{why}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The command line's socket: its owner's alone, made anew over one left behind, and never
    /// over anything else or one that answers.
    #[tokio::test]
    async fn the_socket_of_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let (listener, path) = command_socket(dir.path()).unwrap();
        assert_eq!((path.clone(), mode(&path)), (dir.path().join(COMMAND_SOCKET), 0o600));
        assert!(
            command_socket(dir.path())
                .unwrap_err()
                .to_string()
                .contains("another QuickRest")
        );
        drop(listener);
        assert!(path.exists(), "a core that was killed leaves it");
        drop(made_anew(dir.path()));
        fs::remove_file(&path).unwrap();
        fs::write(&path, "mine").unwrap();
        assert!(command_socket(dir.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
        assert!(command_socket(&dir.path().join("none")).is_err());
    }

    #[test]
    fn socket_and_environment() {
        let me = WebUser {
            name: "me".into(),
            uid: None,
            gid: None,
        };
        let folder = socket_dir(&me).unwrap();
        let socket = folder.join(SOCKET_FILE);
        fs::write(&socket, "").unwrap();
        secure_socket(&socket, &me).unwrap();
        assert_eq!(mode(&socket), 0o600);
        fs::remove_dir_all(&folder).unwrap();
        let through = [
            ("https_proxy", "proxy.example:3128"),
            ("HTTP_PROXY", "h.example"),
            ("NO_PROXY", ".lan"),
        ];
        let env: Env = [("PATH", "/bin"), ("NOTIFY_URL", "x"), ("WEBUI_PORT", "1")]
            .iter()
            .chain(&through)
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        let result = gateway_env(&env, Path::new("/s"), Path::new("/w"), "/c", "");
        assert_eq!(result.get("PATH").map(String::as_str), Some("/bin"));
        assert!(!result.contains_key("NOTIFY_URL"));
        // The proxy of https, for single sign-on, and no other.
        assert_eq!(
            result.get("HTTPS_PROXY").map(String::as_str),
            Some("http://proxy.example:3128/")
        );
        assert_eq!(result.get("NO_PROXY").map(String::as_str), Some(".lan"));
        assert!(!result.contains_key("HTTP_PROXY") && !result.contains_key("https_proxy"));
        assert_eq!(result.get(CORE_SOCKET_ENV).map(String::as_str), Some("/s"));
        assert_eq!(result.get("HOME").map(String::as_str), Some(GATEWAY_HOME));
        assert_eq!(result.get("TLS_CERT").map(String::as_str), Some("/c"));
        assert!(!result.contains_key("TLS_KEY"));
    }

    /// Every variable the gateway's code reads must reach it: one read there and not given
    /// (METRICS_TOKEN once) is a setting that silently never works.
    #[test]
    fn the_gateway_gets_every_variable_it_reads() {
        let given: std::collections::BTreeSet<&str> = GATEWAY_ENV
            .iter()
            .copied()
            .chain([CORE_SOCKET_ENV, WEB_DIR_ENV, "TLS_CERT", "TLS_KEY", "OIDC_CA"])
            .collect();
        let reads = regex::Regex::new(r#"(?:env_text\(env, |env_flag\(env, |\bget\()"([A-Z][A-Z0-9_]+)""#).unwrap();
        let sources = [
            include_str!("gateway/mod.rs"),
            include_str!("gateway/login.rs"),
            include_str!("gateway/people.rs"),
            include_str!("gateway/sso.rs"),
            include_str!("gateway/four_eyes.rs"),
            include_str!("auth.rs"),
            include_str!("oidc.rs"),
            include_str!("approvals.rs"),
            include_str!("tokens.rs"),
        ];
        let read: std::collections::BTreeSet<&str> = sources
            .iter()
            .flat_map(|source| reads.captures_iter(source))
            .map(|found| found.get(1).unwrap().as_str())
            .collect();
        assert!(read.contains("METRICS_TOKEN") && read.contains("WEBUI_PORT"), "{read:?}");
        let missing: Vec<&&str> = read.difference(&given).collect();
        assert!(missing.is_empty(), "read by the gateway, not given to it: {missing:?}");
        // And none is given that nothing reads.
        let unread: Vec<&&str> = GATEWAY_ENV
            .iter()
            .filter(|name| !read.contains(**name) && !["PATH", "TZ", "LANG", "LC_ALL", "APP_VERSION"].contains(name))
            .collect();
        assert!(unread.is_empty(), "given to the gateway, read by nothing: {unread:?}");
    }

    #[test]
    fn single_sign_on_files() {
        let dir = tempfile::tempdir().unwrap();
        let (secret, ca, plain) = (dir.path().join("secret"), dir.path().join("ca.pem"), dir.path().join("plain"));
        fs::write(&secret, "s3cret\n").unwrap();
        fs::write(&ca, "-----BEGIN CERTIFICATE-----\nx\n-----END CERTIFICATE-----\n").unwrap();
        fs::write(&plain, "root's text").unwrap();
        let lines = Lines::default();
        let log = |line: &str| lines.borrow_mut().push(line.to_string());
        let env = |pairs: &[(&str, &Path)]| -> Env {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.to_string_lossy().into_owned()))
                .collect()
        };
        let found = oidc_files(&env(&[("OIDC_CLIENT_SECRET_FILE", &secret), ("OIDC_CA_FILE", &ca)]), &log);
        assert_eq!(found.get("OIDC_CLIENT_SECRET").map(String::as_str), Some("s3cret"));
        assert!(found["OIDC_CA"].contains("BEGIN CERTIFICATE"));
        assert!(lines.borrow().is_empty());
        // Another file of root's is never handed over as a certificate.
        let found = oidc_files(
            &env(&[
                ("OIDC_CA_FILE", &plain),
                ("OIDC_CLIENT_SECRET_FILE", &dir.path().join("none")),
            ]),
            &log,
        );
        assert!(found.is_empty());
        assert_eq!(lines.borrow().len(), 2);
        assert!(oidc_files(&Env::new(), &log).is_empty());
    }
}
