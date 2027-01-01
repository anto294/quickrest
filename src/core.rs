//! The core, run as root: the configuration, the scheduler, the operations (restic and rclone) and the API on a Unix socket.
//!
//! It starts the gateway (`quickrest gateway`) as WEBUI_USER, which holds the port and the
//! login and passes the requests it lets through to that socket (privsep.rs). Without a
//! usable WEBUI_USER there is no gateway and no socket: the core only runs the scheduled
//! backups.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use crate::alerts::Notifier;
use crate::alive;
use crate::api::{self, Parts};
use crate::certs::CERTS_DIR;
use crate::config::Roots;
use crate::consts::{
    CACHE_DIR, COMMAND_SOCKET, CONFIG_FILE, DEFAULT_CONFIG_DIR, DOWNLOADS_DIR, ENGINE_NAME, Env, HISTORY_DB, HOME_DIR,
    HOOKS_DIR, RCLONE_CONFIG, SECRETS_FILE, SOURCE_GATEWAY, SOURCE_QUICKREST, SOURCE_RESTIC, STAGING_DIR, TMP_DIR, VERSION,
    WEB_DIR, env_flag, env_text,
};
use crate::containers::{Containers, Here};
use crate::engine::Engine;
use crate::history::History;
use crate::paths::{self, ProgramFault};
use crate::privsep::{self, GIVEN_TLS_DIR, SOCKET_FILE, WebUser};
use crate::procs::{Daemon, LogBuffer};
use crate::rclone::Rclone;
use crate::restic::Restic;
use crate::scheduler::Scheduler;
use crate::selfbackup::COPIES_DIR;
use crate::store::Store;
use crate::tls::TLS_DIR;
use crate::updates::Updates;
use crate::vault::Vault;

/// The folders of CONFIG_DIR, itself first, where files are written whole: what a stop left halfway
/// is looked for there.
const WRITTEN: [&str; 8] = ["", CERTS_DIR, COPIES_DIR, GIVEN_TLS_DIR, "rclone", TLS_DIR, TMP_DIR, WEB_DIR];
/// The oldest restic quickrest works with.
pub const MIN_RESTIC: (u32, u32) = (0, 17);
/// The hours deletions wait when DELETE_DELAY_HOURS is set to something that is not a number.
pub const FORCED_DELAY_FALLBACK: i64 = 24;
/// How long after a fault a part of the core starts again (keep).
const FAULT_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 0 } else { 60 });
/// How long the stop waits for a command of the command line that still wants its answer.
const COMMANDS_STOP: std::time::Duration = std::time::Duration::from_secs(2);

/// The command line's socket as it is served: the task, its audit log and its path.
type Commands = (tokio::task::JoinHandle<std::io::Result<()>>, Arc<api::AuditLog>, PathBuf);

// ---------------------------
//   Core
// ---------------------------
/// What main() runs: the parts of the API, where it listens, and the gateway in front of it.
pub struct Core {
    /// What the handlers use.
    pub parts: Arc<Parts>,
    /// The scheduled operations.
    pub scheduler: Arc<Scheduler>,
    /// The socket; None when WEBUI_USER cannot be used.
    pub socket: Option<PathBuf>,
    /// The gateway's user.
    pub user: Option<WebUser>,
    /// The gateway.
    pub gateway: Option<Daemon>,
    /// The configuration folder.
    pub config_dir: PathBuf,
    /// That folder, this core's alone for as long as it is.
    pub held: crate::single::Held,
    /// Whether it can stop its own programs (procs::signals_pass).
    pub signals: bool,
    /// What in its environment is not as who wrote it meant it, as checks (environment::odd).
    pub odd: Vec<Value>,
}

// ---------------------------
//   folder
// ---------------------------
/// Make a folder of root's, mode 0700, if it is missing; a failure is logged (the operations will report it), and so
/// is one that does not answer, which would hold up the start.
async fn folder(path: PathBuf, logs: &LogBuffer) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    if let Err(text) = answers(&path).await {
        logs.add(SOURCE_QUICKREST, &format!("ERROR: {text}"));
        return path;
    }
    if let Err(err) = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&path) {
        logs.add(SOURCE_QUICKREST, &format!("ERROR: cannot make {}: {err}", path.display()));
    }
    path
}

/// Whether a folder answers (alive.rs); else what is said of it.
async fn answers(path: &Path) -> Result<(), String> {
    let folder = [path.to_string_lossy().into_owned()];
    if alive::silent(&folder, alive::BRIEF).await.is_empty() {
        return Ok(());
    }
    Err(alive::words(&folder))
}

// ---------------------------
//   can_write
// ---------------------------
/// Refuse a configuration folder that cannot be written: nothing works without it, and what fails first says less
/// ("cannot open history.db"). In a container, with what is wrong there most of the times.
fn can_write(config_dir: &Path, contained: bool) -> Result<(), String> {
    let may = nix::unistd::AccessFlags::W_OK | nix::unistd::AccessFlags::X_OK;
    nix::unistd::access(config_dir, may).map_err(|err| {
        let hint = if contained {
            ". Give the folder to that user; where SELinux is on (Fedora, RHEL) add --security-opt label=disable"
        } else {
            ""
        };
        let uid = nix::unistd::geteuid();
        format!(
            "{} cannot be written by uid {uid}: {}{hint}",
            config_dir.display(),
            err.desc()
        )
    })
}

/// A path of env, or the default under config_dir.
fn path_of(env: &Env, name: &str, default: PathBuf) -> PathBuf {
    match env_text(env, name) {
        "" => default,
        text => PathBuf::from(text),
    }
}

// ---------------------------
//   config_dir
// ---------------------------
/// The configuration folder of the core that starts: CONFIG_DIR, else the container's.
pub fn config_dir(env: &Env) -> PathBuf {
    path_of(env, "CONFIG_DIR", PathBuf::from(DEFAULT_CONFIG_DIR))
}

// ---------------------------
//   engine_path
// ---------------------------
/// The engine to run: ENGINE_BIN, or quickrest-engine next to program (the quickrest binary).
///
/// It runs as root, so it must be an absolute path that trusted_program accepts: an engine
/// another user could change refuses the start. A missing one is only reported later
/// (restic_missing), so a broken install still shows its page. No space nor quote is
/// allowed, since restic splits the rclone.program option like a shell would.
fn engine_path(env: &Env, program: &Path) -> Result<String, String> {
    let path = match env_text(env, "ENGINE_BIN") {
        "" => program.parent().unwrap_or(Path::new("/")).join(ENGINE_NAME),
        text => PathBuf::from(text),
    };
    let text = path.to_string_lossy().into_owned();
    if !path.is_absolute() || text.chars().any(|c| c.is_whitespace() || "\"'\\".contains(c)) {
        return Err(format!(
            "ENGINE_BIN must be an absolute path without spaces or quotes: {text}"
        ));
    }
    match paths::trusted_program(&path) {
        Err(ProgramFault::Unsafe) => Err(format!(
            "refusing the engine {text}: it and its folder must be root's and writable by root only"
        )),
        Ok(()) | Err(ProgramFault::Missing) => Ok(text),
    }
}

// ---------------------------
//   forced_delay
// ---------------------------
/// DELETE_DELAY_HOURS: how long deletions wait, the page cannot change it; None when unset.
/// A value that is not a number of hours keeps deletions waiting FORCED_DELAY_FALLBACK
/// hours (logged): a typo never turns the protection off. Past MAX_DELAY_HOURS it is that.
fn forced_delay(env: &Env, logs: &LogBuffer) -> Option<i64> {
    let text = env.get("DELETE_DELAY_HOURS").map(|v| v.trim()).filter(|v| !v.is_empty())?;
    let hours = text.parse::<i64>().ok().filter(|h| *h >= 0).unwrap_or_else(|| {
        logs.add(
            SOURCE_QUICKREST,
            &format!("ERROR: DELETE_DELAY_HOURS is not a number of hours: deletions wait {FORCED_DELAY_FALLBACK} hours"),
        );
        FORCED_DELAY_FALLBACK
    });
    Some(hours.min(crate::deletions::MAX_DELAY_HOURS))
}

// ---------------------------
//   build
// ---------------------------
/// Build the core and its gateway from the environment; program runs the gateway (the binary itself).
///
/// The secrets at rest are opened (and sealed, or unsealed, as SECRETS_KEY asks) before
/// anything reads them: without their key the core does not start. Nor does it where another one
/// runs on the same configuration folder (single.rs).
pub async fn build(env: &Env, logs: &Arc<LogBuffer>, program: &Path) -> Result<Core, String> {
    let proxies = crate::proxy::Proxies::from_env(env)?;
    let config_dir = config_dir(env);
    answers(&config_dir).await?;
    let config_dir = folder(config_dir, logs).await;
    can_write(&config_dir, crate::updates::install_kind(Path::new("/"), program) == "docker")?;
    let log = |text: &str| logs.add(SOURCE_QUICKREST, text);
    // Before anything is written, and for as long as the core is.
    let held = crate::single::hold(&config_dir, &log)?;
    if let Some(told) = proxies.words() {
        log(&told);
    }
    privsep::tighten_config(&config_dir, &log);
    // What a stop left halfway is of nobody.
    let left: usize = WRITTEN.iter().map(|name| crate::storage::tidy(&config_dir.join(name))).sum();
    if left > 0 {
        log(&format!(
            "Removed {left} files of a moment that a stop left in {}",
            config_dir.display()
        ));
    }
    let roots = Roots::from_env(env);
    let protect = env_flag(env, "PROTECT_SNAPSHOTS", false);
    let cache = folder(path_of(env, "CACHE_DIR", config_dir.join(CACHE_DIR)), logs).await;
    let home = folder(path_of(env, "RESTIC_HOME", config_dir.join(HOME_DIR)), logs).await;
    folder(home.join(".ssh"), logs).await;
    let hooks_dir = path_of(env, "HOOKS_DIR", config_dir.join(HOOKS_DIR));
    let rclone_conf = config_dir.join(RCLONE_CONFIG);
    if let Some(parent) = rclone_conf.parent() {
        folder(parent.to_path_buf(), logs).await;
    }
    let settled = crate::sealing::settle(env, &config_dir, &log).await?;
    let tmp = folder(config_dir.join(TMP_DIR), logs).await;
    let staging = folder(path_of(env, "STAGING_DIR", config_dir.join(STAGING_DIR)), logs).await;
    let downloads = config_dir.join(DOWNLOADS_DIR);
    let archives = Arc::new(crate::archives::Archives::new(path_of(
        env,
        "DOWNLOADS_DIR",
        downloads.clone(),
    )));
    if answers(archives.folder()).await.is_ok() {
        let left = archives.load();
        if left > 0 {
            log(&format!(
                "Removed {left} files prepared for download that a stop left halfway"
            ));
        }
        // They are kept elsewhere now.
        let left = archives.leave(&downloads);
        if left > 0 {
            log(&format!(
                "Removed {left} files prepared for download from {}: DOWNLOADS_DIR is another folder now",
                downloads.display()
            ));
        }
    } else {
        archives.is_away();
    }
    let host = match env_text(env, "BACKUP_HOST") {
        "" => nix::unistd::gethostname()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "quickrest".into()),
        text => text.to_string(),
    };
    let mut base_env = BTreeMap::new();
    base_env.insert(
        "PATH".to_string(),
        env.get("PATH")
            .cloned()
            .unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()),
    );
    base_env.insert("HOME".into(), home.to_string_lossy().into_owned());
    base_env.insert("RESTIC_CACHE_DIR".into(), cache.to_string_lossy().into_owned());
    base_env.insert("RCLONE_CONFIG".into(), rclone_conf.to_string_lossy().into_owned());
    base_env.insert("LANG".into(), "C.UTF-8".into());
    base_env.insert("TMPDIR".into(), tmp.to_string_lossy().into_owned());
    if let Some(tz) = env.get("TZ").filter(|t| !t.is_empty()) {
        base_env.insert("TZ".into(), tz.clone());
    }
    base_env.extend(
        proxies
            .environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value)),
    );
    // rclone.conf encrypted with the data key: rclone reads it (restic's rclone too), never asks.
    let rclone_password = settled.sealer.as_ref().map(|s| s.rclone_password());
    if let Some(password) = &rclone_password {
        base_env.insert("RCLONE_CONFIG_PASS".into(), password.clone());
        base_env.insert("RCLONE_ASK_PASSWORD".into(), "false".into());
    }
    let restic_log = Arc::clone(logs);
    let engine_bin = engine_path(env, program)?;
    let restic = Arc::new(
        Restic::new(
            &engine_bin,
            base_env.clone(),
            Arc::new(move |text: &str| restic_log.add(SOURCE_RESTIC, text)),
        )
        .engine(),
    );
    let rclone = Arc::new(
        Rclone::new(&engine_bin, base_env, rclone_conf, home.join(".ssh/known_hosts"))
            .engine()
            .certs(config_dir.clone())
            .conf_passwords(rclone_password, settled.old_rclone_password),
    );
    let history =
        Arc::new(History::open(&config_dir.join(HISTORY_DB)).map_err(|err| format!("cannot open {HISTORY_DB}: {err}"))?);
    let store = Arc::new(Store::new(
        &config_dir.join(CONFIG_FILE),
        Vault::open(&config_dir.join(SECRETS_FILE), settled.sealer),
        roots,
        hooks_dir,
        Arc::clone(&history),
        Arc::clone(&rclone),
    ));
    let notifier = Notifier::start(Arc::clone(&store), Arc::clone(logs));
    let engine = Engine::new(Arc::clone(&store), Arc::clone(&restic), Arc::clone(logs), &host, tmp, protect);
    engine.set_sources(Arc::clone(&rclone), staging);
    engine.set_archives(archives);
    let done = Arc::clone(&notifier);
    engine.set_on_done(Box::new(move |op| done.done(op)));
    let waiting = Arc::clone(&notifier);
    engine.set_on_delayed(Box::new(move |repo, count, due, usual| {
        waiting.deletions(repo, count, due, usual);
    }));
    if let Some(hours) = forced_delay(env, logs) {
        engine.force_delete_delay(hours);
    }
    let disks = Arc::new(crate::disks::Watch::new(crate::disks::Paths::system()));
    engine.set_disks(Arc::clone(&disks));
    store.set_sockets(crate::containers::Sockets::from_env(env)?);
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let containers = Arc::new(Containers::new(
        Arc::clone(&store),
        Arc::clone(&disks),
        Here::look(Path::new("/"), &mountinfo),
    ));
    engine.set_containers(Arc::clone(&containers));
    let scheduler = Scheduler::new(Arc::clone(&engine), None);
    scheduler.set_notifier(Arc::clone(&notifier));
    let updates = Updates::new(env, Arc::clone(&history), program, &config_dir);
    let parts = Arc::new(Parts {
        store,
        engine,
        restic,
        rclone,
        history,
        logs: Arc::clone(logs),
        notifier,
        host,
        protect,
        checks: Vec::new(),
        updates,
        config_dir: config_dir.clone(),
        started: crate::history::now(),
        declared: Arc::new(crate::declared::Declared::new(
            declared_path(env)?,
            crate::declared::Secrets {
                credentials: env.get("CREDENTIALS_DIRECTORY").filter(|d| !d.is_empty()).map(PathBuf::from),
            },
        )),
        disks,
        containers,
        turns: crate::api::Turns::default(),
        sign_ins: crate::signin::SignIns::default(),
    });

    let mut user = privsep::web_user(env_text(env, "WEBUI_USER"), &log);
    let web_dir = user.as_ref().and_then(|u| privsep::prepare_web_dir(&config_dir, u, &log));
    if web_dir.is_none() {
        user = None;
    }
    let (mut socket, mut gateway) = (None, None);
    if let (Some(user), Some(web_dir)) = (&user, &web_dir) {
        let (cert, key) = privsep::given_tls(&config_dir, user, env_text(env, "TLS_CERT"), env_text(env, "TLS_KEY"), &log);
        let path = privsep::socket_dir(user)
            .map_err(|err| format!("cannot make the socket's folder: {err}"))?
            .join(SOCKET_FILE);
        let mut gateway_env = privsep::gateway_env(env, &path, web_dir, &cert, &key);
        gateway_env.extend(privsep::oidc_files(env, &log));
        let gateway_env: Vec<(String, String)> = gateway_env.into_iter().collect();
        let ids = user.uid.zip(user.gid);
        gateway = Some(Daemon::new(
            SOURCE_GATEWAY,
            program.to_path_buf(),
            vec!["gateway".into()],
            gateway_env,
            ids,
            Arc::clone(logs),
        ));
        socket = Some(path);
    }
    Ok(Core {
        parts,
        scheduler,
        socket,
        user,
        gateway,
        config_dir,
        held,
        signals: crate::procs::signals_pass(&engine_bin).await,
        odd: crate::environment::odd(env, crate::clock::known()),
    })
}

// ---------------------------
//   declared_path
// ---------------------------
/// The file of the configuration as code (CONFIG_AS_CODE), if set: an absolute path.
fn declared_path(env: &Env) -> Result<Option<PathBuf>, String> {
    match env_text(env, "CONFIG_AS_CODE") {
        "" => Ok(None),
        path if path.starts_with('/') && !path.ends_with('/') => Ok(Some(PathBuf::from(path))),
        path => Err(format!("CONFIG_AS_CODE must be the absolute path of a file, not {path}")),
    }
}

// ---------------------------
//   follow_declared
// ---------------------------
/// Apply the configuration as code now, then at each SIGHUP (systemctl reload), until stop.
async fn follow_declared(parts: Arc<Parts>, stop: CancellationToken) {
    let mut hangups = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
    if parts.declared.path.is_none() {
        // Without a file a reload has nothing to read: it is only logged.
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                Some(()) = async { hangups.as_mut()?.recv().await } => {
                    parts.logs.add(SOURCE_QUICKREST, "Reload asked: CONFIG_AS_CODE is not set, nothing to read");
                }
            }
        }
    }
    parts.declared.run(&parts, "start").await;
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            Some(()) = async { hangups.as_mut()?.recv().await } => {
                parts.declared.run(&parts, "reload").await;
            }
        }
    }
}

// ---------------------------
//   nothing_there
// ---------------------------
/// Whether there are folders to back up, by name, and not one of them is there: in a container, nothing was mounted. One
/// on a share is, and is not looked into: its server may be off, and QuickRest would not start until it is back.
pub fn nothing_there(disks: &crate::disks::Watch, roots: &[String]) -> bool {
    !roots.is_empty()
        && !roots
            .iter()
            .any(|folder| disks.told_by_path(folder) || Path::new(folder).exists())
}

// ---------------------------
//   open_ones
// ---------------------------
/// Of some folders, by the setting that names them, those that somebody else can change (paths::open_to_others): the
/// setting, the folder on the way that is open, and to whom. Not of one that does not answer (alive.rs).
async fn open_ones(named: Vec<(&'static str, Vec<String>)>) -> Vec<(&'static str, String, String)> {
    let all: Vec<String> = named.iter().flat_map(|(_, folders)| folders.clone()).collect();
    let silent = alive::silent(&all, alive::BRIEF).await;
    let look = move || {
        let mut open = Vec::new();
        for (name, folders) in named {
            for folder in folders.into_iter().filter(|folder| !silent.contains(folder)) {
                if let Some((path, who)) = crate::paths::open_to_others(Path::new(&folder)) {
                    open.push((name, path.to_string_lossy().into_owned(), who));
                }
            }
        }
        open
    };
    tokio::task::spawn_blocking(look).await.unwrap_or_default()
}

// ---------------------------
//   startup_checks
// ---------------------------
/// What the host lacks, as banners of the page: each {code, params}, translated as
/// check.<code>; one with quiet is listed in the settings and the log only.
pub async fn startup_checks(parts: &Parts) -> Vec<Value> {
    let mut found = Vec::new();
    let folder = parts.config_dir.to_string_lossy().into_owned();
    if parts.disks.inside(&folder) {
        found.push(json!({"code": "config_inside", "params": {"folder": folder}}));
    }
    if !nix::unistd::geteuid().is_root() {
        found.push(json!({"code": "not_root", "params": {}}));
    }
    match parts.restic.version().await {
        Ok(version) => {
            let numbers: Vec<u32> = version.split('.').take(2).filter_map(|n| n.parse().ok()).collect();
            if numbers.len() == 2 && (numbers[0], numbers[1]) < MIN_RESTIC {
                found.push(json!({"code": "restic_old", "params": {"version": version}}));
            }
        }
        Err(_) => found.push(json!({"code": "restic_missing", "params": {}})),
    }
    let config = parts.store.config();
    if (!config.remotes.is_empty() || config.repos.iter().any(|r| r.url.starts_with("rclone:")))
        && parts.rclone.version().await.is_err()
    {
        found.push(json!({"code": "rclone_missing", "params": {}}));
    }
    let roots = &parts.store.roots;
    for (name, value) in [("BACKUP_ROOTS", &roots.backup), ("RESTORE_ROOTS", &roots.restore)] {
        if value.is_empty() {
            found.push(json!({"code": "roots_unset", "params": {"name": name}}));
        }
    }
    if nothing_there(&parts.disks, &roots.backup) {
        found.push(json!({"code": "roots_missing", "params": {"folders": roots.backup.join(", ")}}));
    }
    // Root writes a restore and a local repository: a folder on the way there that another
    // user can change lets that user have root write elsewhere. Said in the log and in the
    // settings (quiet: no banner on the dashboard, a share a person owns is a choice).
    if nix::unistd::geteuid().is_root() {
        // Those chosen apart: in the configuration folder they are as open as it is.
        let apart = |path: Option<&Path>| -> Vec<String> {
            let path = path.filter(|path| !path.starts_with(parts.store.dir()));
            path.map(|path| path.to_string_lossy().into_owned()).into_iter().collect()
        };
        let named = [
            ("RESTORE_ROOTS", roots.restore.clone()),
            ("RESTORE_INPLACE_ROOTS", roots.inplace.clone()),
            ("REPO_ROOTS", roots.repo.clone()),
            ("STAGING_DIR", apart(parts.engine.staging())),
            ("DOWNLOADS_DIR", apart(parts.engine.archives().map(|all| all.folder()))),
        ];
        for (name, path, who) in open_ones(named.to_vec()).await {
            found.push(json!({"code": "roots_open", "quiet": true, "params": {"name": name, "path": path, "who": who}}));
        }
    }
    // A folder a restore may write over that cannot be written here (a read-only mount, or
    // the sandbox of the service, which closes /etc and /usr): said before a restore fails there.
    let inplace = roots.inplace.clone();
    let silent = alive::silent_still(&inplace, alive::BRIEF).await;
    let closed = tokio::task::spawn_blocking(move || {
        inplace
            .into_iter()
            .filter(|folder| !silent.contains(folder) && crate::paths::read_only(std::path::Path::new(folder)))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for path in closed {
        found.push(
            json!({"code": "roots_read_only", "quiet": true, "params": {"name": "RESTORE_INPLACE_ROOTS", "path": path}}),
        );
    }
    if let Some(text) = parts.store.broken() {
        found.push(json!({"code": "config_broken", "params": {"text": text}}));
    }
    let problems = parts.store.load_problems();
    if !problems.is_empty() {
        found.push(json!({"code": "config_problems", "params": {"count": problems.len()}}));
    }
    if parts.protect {
        found.push(json!({"code": "snapshots_protected", "params": {}}));
    }
    found
}

// ---------------------------
//   serve
// ---------------------------
/// Serve the core on its socket and run the gateway and the scheduler until stop; then stop the operations and clean up.
pub async fn serve(mut core: Core, stop: CancellationToken) -> Result<(), String> {
    let logs = Arc::clone(&core.parts.logs);
    match &core.user {
        None => logs.add(
            SOURCE_QUICKREST,
            &format!(
                "ERROR: quickrest {}: no usable WEBUI_USER, or {} is open to it: no web UI",
                *VERSION,
                core.config_dir.display()
            ),
        ),
        Some(user) => logs.add(
            SOURCE_QUICKREST,
            &format!("quickrest {}: core started, the gateway runs as {}", *VERSION, user.name),
        ),
    }
    let mut checks = std::mem::take(&mut core.odd);
    checks.extend(startup_checks(&core.parts).await);
    if !core.signals {
        checks.insert(0, json!({"code": "signals_refused", "params": {}}));
    }
    for check in &checks {
        logs.add(SOURCE_QUICKREST, &format!("WARNING: {}", crate::cli::check_text(check)));
    }
    if let Some(parts) = Arc::get_mut(&mut core.parts) {
        parts.checks = checks;
    }
    let parts = Arc::clone(&core.parts);
    // Also with a configuration that cannot be read: a service that was stopped for a backup is not to stay down.
    let engine = Arc::clone(&parts.engine);
    tokio::spawn(async move { engine.start_left().await });
    if parts.store.broken().is_none() {
        match parts.store.move_logins().await {
            Ok(names) => {
                for name in names {
                    logs.add(
                        SOURCE_QUICKREST,
                        &format!("Storage \"{name}\": the login it showed, in an address or in an option, is kept among its secrets now"),
                    );
                }
            }
            Err(err) => logs.add(
                SOURCE_QUICKREST,
                &format!(
                    "ERROR: {}",
                    crate::declared::store_text("the login in a storage's address", &err)
                ),
            ),
        }
        if let Err(err) = parts.store.write_rclone(&std::collections::BTreeSet::new()).await {
            logs.add(SOURCE_QUICKREST, &format!("ERROR: rclone.conf: {} ({})", err.text, err.code));
        }
        let store = Arc::clone(&parts.store);
        if let Ok(Err(err)) = tokio::task::spawn_blocking(move || store.write_certs()).await {
            logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: cannot write the certificates of the storages: {err}"),
            );
        }
        // Before the scheduler: the interrupted backups take the first places.
        for left in parts.engine.resume().await {
            parts.notifier.left(&left);
        }
    }
    let kept = |what: &'static str| (what, Arc::clone(&logs), stop.clone());
    let (with, until) = (Arc::clone(&core.scheduler), stop.clone());
    let scheduled = tokio::spawn(keep(kept("the scheduler"), move || Arc::clone(&with).run(until.clone())));
    let (with, until) = (Arc::clone(&parts), stop.clone());
    let declared = tokio::spawn(keep(kept("the configuration as code"), move || {
        follow_declared(Arc::clone(&with), until.clone())
    }));
    let (with, until) = (Arc::clone(&parts), stop.clone());
    let disks = tokio::spawn(keep(kept("the watch of the disks"), move || {
        Arc::clone(&with.disks).run(Arc::clone(&with), until.clone())
    }));
    let (with, until) = (Arc::clone(&parts), stop.clone());
    let releases = tokio::spawn(keep(kept("the look for new releases"), move || {
        Arc::clone(&with.updates).run(Arc::clone(&with.logs), until.clone())
    }));
    let mut server = None;
    if let (Some(socket), Some(user), Some(gateway)) = (&core.socket, &core.user, &core.gateway) {
        let listener = UnixListener::bind(socket).map_err(|err| format!("cannot listen on {}: {err}", socket.display()))?;
        privsep::secure_socket(socket, user).map_err(|err| format!("cannot secure {}: {err}", socket.display()))?;
        let (router, audit) = api::router(Arc::clone(&parts), Some(user.peers()));
        server = Some((tokio::spawn(api::serve(listener, router, stop.clone())), audit));
        gateway.start();
    }
    let commands = follow_commands(&core, &stop);
    stop.cancelled().await;
    if !core.signals {
        // Its programs cannot be told to stop, and would be waited for until somebody kills them all: in a
        // container they end with this one.
        let audits = [server.map(|(_, audit)| audit), commands.map(|(_, audit, _)| audit)];
        for audit in audits.into_iter().flatten() {
            audit.flush();
        }
        return Ok(());
    }
    if let Some(gateway) = &core.gateway {
        gateway.stop().await;
    }
    let _ = scheduled.await;
    let _ = releases.await;
    let _ = declared.await;
    let _ = disks.await;
    parts.engine.stop().await;
    parts.sign_ins.stop().await;
    parts.notifier.stop().await;
    if let Some((task, audit)) = server {
        let _ = task.await;
        audit.flush();
    }
    if let Some((task, audit, path)) = commands {
        // A command that still waits for an answer (a search) does not hold the stop.
        let ended = task.abort_handle();
        if tokio::time::timeout(COMMANDS_STOP, task).await.is_err() {
            ended.abort();
        }
        audit.flush();
        let _ = std::fs::remove_file(path);
    }
    if let Some(folder) = core.socket.as_ref().and_then(|s| s.parent()) {
        let _ = std::fs::remove_dir_all(folder);
    }
    Ok(())
}

// ---------------------------
//   keep
// ---------------------------
/// Run what work makes until it ends, and again when a fault of QuickRest's own ended it: a
/// scheduler that is gone would start no backup any more while everything else goes on, and
/// nobody would know. what names it for the log, and stop is the core's.
async fn keep<W>((what, logs, stop): (&str, Arc<LogBuffer>, CancellationToken), work: impl Fn() -> W)
where
    W: Future<Output = ()> + Send + 'static,
{
    while let Err(fault) = tokio::spawn(work()).await {
        logs.add(
            SOURCE_QUICKREST,
            &format!("ERROR: a fault in QuickRest ended {what}, it starts again: {fault}"),
        );
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(FAULT_WAIT) => {}
        }
    }
}

// ---------------------------
//   follow_commands
// ---------------------------
/// Answer the command line (cli/) on its own socket until stop: the task, its audit log and the
/// socket. It needs no gateway, so the commands work where the page cannot start. Where the
/// socket cannot be made (a CONFIG_DIR on a disk that takes none) the log says so, and the
/// service goes on without the commands.
fn follow_commands(core: &Core, stop: &CancellationToken) -> Option<Commands> {
    let logs = &core.parts.logs;
    match privsep::command_socket(&core.config_dir) {
        Ok((listener, path)) => {
            let (router, audit) = api::command_router(Arc::clone(&core.parts), nix::unistd::geteuid().as_raw());
            Some((tokio::spawn(api::serve(listener, router, stop.clone())), audit, path))
        }
        Err(err) => {
            logs.add(
                SOURCE_QUICKREST,
                &format!(
                    "No commands from the command line: cannot listen on {}: {err}",
                    core.config_dir.join(COMMAND_SOCKET).display()
                ),
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restic::tests::fake;
    use std::os::unix::fs::PermissionsExt;

    /// A part of the core that a fault ends starts again, and the log says why; one that ends by
    /// itself does not.
    #[tokio::test]
    async fn a_part_that_breaks_starts_again() {
        let logs = LogBuffer::new(100, false);
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&runs);
        keep(("the scheduler", Arc::clone(&logs), CancellationToken::new()), move || {
            let run = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move { assert!(run >= 2, "fault {run}") }
        })
        .await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 3);
        let told: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(
            told[1].contains("ended the scheduler") && told[1].contains("fault 1"),
            "{told:?}"
        );
        // A stop does not wait for the next start.
        let stop = CancellationToken::new();
        stop.cancel();
        keep(("the scheduler", logs, stop), || async { panic!("again") }).await;
    }

    /// DELETE_DELAY_HOURS: unset, a number of hours (at most MAX_DELAY_HOURS), or a typo
    /// that keeps deletions waiting FORCED_DELAY_FALLBACK hours.
    #[test]
    fn forced_delays() {
        let logs = LogBuffer::new(10, false);
        let of = |value: Option<&str>| {
            let env: Env = value
                .map(|v| ("DELETE_DELAY_HOURS".to_string(), v.to_string()))
                .into_iter()
                .collect();
            forced_delay(&env, &logs)
        };
        assert_eq!(of(None), None);
        assert_eq!(of(Some(" ")), None);
        assert_eq!(of(Some("0")), Some(0));
        assert_eq!(of(Some("48")), Some(48));
        assert_eq!(of(Some("100000")), Some(crate::deletions::MAX_DELAY_HOURS));
        assert_eq!(of(Some("2d")), Some(FORCED_DELAY_FALLBACK));
        assert_eq!(of(Some("-1")), Some(FORCED_DELAY_FALLBACK));
        assert_eq!(logs.since(0).len(), 2);
    }

    /// Folders on a share whose server is off do not hold the start up, neither those that it works in nor those that
    /// it may back up, restore to or keep repositories in: the log names the ones that it could not make. Not even
    /// the configuration can be read there: that is said, and nothing starts.
    #[tokio::test]
    async fn starts_beside_a_share_that_does_not_answer() {
        let dir = tempfile::tempdir().unwrap();
        let fake_engine = fake().replace("fakes/restic", "fakes/engine");
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("nas/files")).unwrap();
        let mut env: Env = [
            ("CONFIG_DIR", at("config")),
            ("ENGINE_BIN", fake_engine),
            ("STAGING_DIR", at("nas/staging")),
            ("DOWNLOADS_DIR", at("nas/downloads")),
            ("BACKUP_ROOTS", at("nas/files")),
            ("RESTORE_ROOTS", at("nas/restore")),
            ("RESTORE_INPLACE_ROOTS", at("nas/files")),
            ("REPO_ROOTS", at("nas/repos")),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into_iter()
        .collect();
        let logs = LogBuffer::new(500, false);
        let silence = crate::alive::tests::Silence::of(&dir.path().join("nas"));
        let core = build(&env, &logs, Path::new("/bin/true")).await.unwrap();
        startup_checks(&core.parts).await;
        let said: Vec<String> = logs.since(0).into_iter().map(|line| line.text).collect();
        let words = |name: &str| format!("{} does not answer: a share whose server is off, perhaps", at(name));
        assert!(said.contains(&format!("ERROR: {}", words("nas/staging"))), "{said:?}");
        if let Some(folder) = core.socket.as_ref().and_then(|s| s.parent()) {
            std::fs::remove_dir_all(folder).unwrap();
        }
        drop(core);
        // What root asks beside that: who else can change a folder that it writes in.
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let found = open_ones(vec![("REPO_ROOTS", vec![at("nas/repos"), at("open")])]).await;
        let real = std::fs::canonicalize(&open).unwrap().to_string_lossy().into_owned();
        assert_eq!(found, [("REPO_ROOTS", real, "everyone".to_string())]);
        env.insert("CONFIG_DIR".into(), at("nas/config"));
        let refused = build(&env, &logs, Path::new("/bin/true")).await.err().unwrap();
        assert_eq!(refused, words("nas/config"));
        drop(silence);
        for name in ["nas/staging", "nas/downloads", "nas/config"] {
            assert!(!Path::new(&at(name)).exists(), "{name}");
        }
    }

    #[tokio::test]
    async fn builds_serves_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let fake_engine = fake().replace("fakes/restic", "fakes/engine");
        let (config, elsewhere) = (dir.path().join("config"), dir.path().join("elsewhere"));
        let env: Env = [
            ("CONFIG_DIR", config.to_str().unwrap()),
            ("ENGINE_BIN", fake_engine.as_str()),
            ("PROTECT_SNAPSHOTS", "1"),
            ("BACKUP_HOST", "box"),
            ("TZ", "UTC"),
            ("HTTPS_PROXY", "http://me:hunter2@proxy.example:3128"),
            ("DOWNLOADS_DIR", elsewhere.to_str().unwrap()),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        // The configuration of an older QuickRest, with a login left in a storage's address.
        std::fs::create_dir(&config).unwrap();
        let older =
            json!({"storages": [{"id": "rrrr0000", "name": "Rest", "kind": "rest", "location": "https://me:its-pw@b.lan/"}]});
        std::fs::write(config.join(CONFIG_FILE), older.to_string()).unwrap();
        let logs = LogBuffer::new(500, false);
        // Files that a stop left halfway: removed by a core that starts, never by one that finds another there.
        let halves =
            [".secrets.json.2Yz3pQ.tmp", "tmp/.key-t9l9Vm", "backups/.restore-a1B2c3.db"].map(|name| config.join(name));
        for path in &halves {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "a secret").unwrap();
        }
        // What was prepared for download in the folder that was used before.
        let before = crate::archives::Archives::new(config.join(DOWNLOADS_DIR));
        std::mem::forget(before.begin().unwrap());
        assert!(before.folder().is_dir());
        let other = std::os::unix::net::UnixListener::bind(config.join(COMMAND_SOCKET)).unwrap();
        let refused = build(&env, &logs, Path::new("/bin/true")).await.err().unwrap();
        assert_eq!(refused, crate::single::refusal(&config));
        assert!(halves.iter().all(|path| path.exists()) && before.folder().is_dir() && !config.join(HISTORY_DB).exists());
        drop(other);
        // For an instant more it is open in what a test beside this one starts at that moment.
        while std::os::unix::net::UnixStream::connect(config.join(COMMAND_SOCKET)).is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The gateway's program: one that exits at once (the real one is this binary, run with "gateway").
        let core = build(&env, &logs, Path::new("/bin/true")).await.unwrap();
        assert!(!halves.iter().any(|path| path.exists()) && !before.folder().exists());
        assert_eq!(core.parts.host, "box");
        // Another one on the same folder does not start, though this one answers nobody yet.
        let refused = build(&env, &logs, Path::new("/bin/true")).await.err().unwrap();
        assert_eq!(refused, crate::single::refusal(&config));
        // restic and rclone go through the proxy; the log says so, without its login. One that is none stops the start.
        let given = core.parts.restic.base_env.get("HTTPS_PROXY").map(String::as_str);
        assert_eq!(given, Some("http://me:hunter2@proxy.example:3128/"));
        let said: Vec<String> = logs.since(0).into_iter().map(|line| line.text).collect();
        assert!(
            said.contains(&"Servers are reached by https through http://proxy.example:3128".to_string()),
            "{said:?}"
        );
        let mut wrong = env.clone();
        wrong.insert("HTTPS_PROXY".into(), "ftp://proxy.example".into());
        let refused = build(&wrong, &logs, Path::new("/bin/true")).await.err().unwrap();
        assert!(refused.starts_with("HTTPS_PROXY is not the address of a proxy"), "{refused}");
        let socket = core.socket.clone().unwrap();
        assert!(config.join("web").is_dir());
        let codes: Vec<String> = startup_checks(&core.parts)
            .await
            .iter()
            .map(|c| c["code"].as_str().unwrap().to_string())
            .collect();
        assert!(codes.contains(&"roots_unset".to_string()));
        assert!(codes.contains(&"snapshots_protected".to_string()));
        assert!(!codes.contains(&"restic_missing".to_string()), "{codes:?}");
        assert!(core.signals);
        let stop = CancellationToken::new();
        let parts = std::sync::Arc::clone(&core.parts);
        let task = tokio::spawn(serve(core, stop.clone()));
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (status, _, body) = api::tests::call(&socket, "GET", "/api/v1/status", &[], "").await;
        assert_eq!(status, 200);
        let status: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status["protect"], true);
        // The command line's own socket, in the configuration's folder: there while it serves.
        let commands = config.join(COMMAND_SOCKET);
        let (status, ..) = api::tests::call(&commands, "GET", "/api/v1/status", &[], "").await;
        assert_eq!(status, 200);
        let admin = [("x-quickrest-roles", "admin"), ("x-quickrest-reauth", "1")];
        let (status, ..) = api::tests::call(&commands, "POST", "/api/v1/key/reveal", &admin, "{}").await;
        assert_eq!(status, 403);
        // Somebody is signing in to a storage: rclone listens for their browser, and stops with the core.
        let begun = parts.sign_ins.begin(&parts.rclone, "drive", &BTreeMap::new()).await;
        let listens = begun.unwrap().back.clone();
        let listens = listens.trim_start_matches("http://").trim_end_matches('/');
        assert!(std::net::TcpStream::connect(listens).is_ok());
        stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(20), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!socket.exists() && !commands.exists());
        assert!(std::net::TcpStream::connect(listens).is_err());
        let lines: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
        assert!(lines.iter().any(|l| l.contains("core started")), "{lines:?}");
        let moved = "Storage \"Rest\": the login it showed, in an address or in an option, is kept among its secrets now";
        assert!(lines.iter().any(|l| l == moved), "{lines:?}");
        assert!(!std::fs::read_to_string(config.join(CONFIG_FILE)).unwrap().contains("its-pw"));
        // An engine another user could change, or a path restic would split, refuses the start.
        let mut env = env;
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::copy(&fake_engine, open.join("quickrest-engine")).unwrap();
        env.insert("CONFIG_DIR".into(), dir.path().join("refused").to_string_lossy().into_owned());
        for bad in [
            open.join("quickrest-engine").to_string_lossy().into_owned(),
            "engine".into(),
            "/a b/engine".into(),
        ] {
            env.insert("ENGINE_BIN".into(), bad);
            assert!(build(&env, &logs, Path::new("/bin/true")).await.is_err());
        }
        env.remove("ENGINE_BIN");
        assert!(build(&env, &logs, &open.join("quickrest")).await.is_err());
        // A missing engine is reported.
        env.insert("ENGINE_BIN".into(), "/nonexistent/quickrest-engine".into());
        env.insert("CONFIG_DIR".into(), dir.path().join("other").to_string_lossy().into_owned());
        let core = build(&env, &logs, Path::new("/bin/true")).await.unwrap();
        let codes: Vec<String> = startup_checks(&core.parts)
            .await
            .iter()
            .map(|c| c["code"].as_str().unwrap().to_string())
            .collect();
        assert!(codes.contains(&"restic_missing".to_string()));
        if let Some(folder) = core.socket.as_ref().and_then(|s| s.parent()) {
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    /// A configuration folder that cannot be written stops the start, and is told as that; in a container, with the
    /// option that is missing where SELinux is on.
    #[tokio::test]
    async fn a_folder_that_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir(&config).unwrap();
        assert_eq!(can_write(&config, true), Ok(()));
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root writes there all the same.
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let env: Env = [("CONFIG_DIR".to_string(), config.to_string_lossy().into_owned())].into();
        let logs = LogBuffer::new(100, false);
        let refused = build(&env, &logs, Path::new("/bin/true")).await.err().unwrap();
        let uid = nix::unistd::geteuid();
        let words = format!("{} cannot be written by uid {uid}: Permission denied", config.display());
        assert_eq!(refused, words);
        assert!(can_write(&config, true).unwrap_err().contains("label=disable"));
    }

    /// Where the system refuses the signals to its own programs, as in some containers of Podman's, that is said, and
    /// the core ends at once when it is asked to: it would wait for its gateway until somebody kills them both.
    #[tokio::test]
    async fn signals_that_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, there) = (dir.path().join("gateway"), dir.path().join("there"));
        // One that no signal stops, as if it was refused; it ends with this test.
        let text = format!(
            "#!/bin/sh\ntrap '' TERM\ntouch '{0}'\nwhile [ -e '{0}' ]; do sleep 0.1; done\n",
            there.display()
        );
        crate::procs::tests::program(&gateway, &text);
        let env: Env = [
            ("CONFIG_DIR", dir.path().join("config").to_string_lossy().into_owned()),
            ("ENGINE_BIN", "/nonexistent/quickrest-engine".into()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into();
        let logs = LogBuffer::new(500, false);
        let mut core = build(&env, &logs, &gateway).await.unwrap();
        assert!(core.signals, "they pass here");
        core.signals = false;
        let folder = core.socket.as_ref().and_then(|s| s.parent()).map(Path::to_path_buf);
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(core, stop.clone()));
        while !there.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        stop.cancel();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), task).await;
        ended.expect("it does not wait for the gateway").unwrap().unwrap();
        let said = logs.since(0).into_iter().any(|line| {
            line.text
                .starts_with("WARNING: The system does not let QuickRest stop its own programs")
        });
        assert!(said, "{:?}", logs.since(0));
        std::fs::remove_dir_all(folder.unwrap()).unwrap();
    }
}
