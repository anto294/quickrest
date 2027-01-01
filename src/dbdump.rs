//! Database dumps: a plan of a database backs up what pg_dump, pg_dumpall, mysqldump or
//! mariadb-dump write, streamed into `restic backup --stdin` (nothing on disk).
//!
//! The dump is started by the core, not by restic (`--stdin-from-command` would give it
//! restic's environment, the repository's password with it): its environment holds PATH and
//! the database's password only (PGPASSWORD, MYSQL_PWD), never on a command line. It runs on
//! this machine (as root, or as a user of it with runuser: PostgreSQL lets its own user in
//! without a password), or inside a container. restic's stdin is closed only once the dump
//! ended well: a dump that fails stops restic first, so no snapshot ever holds half a database.
//!
//! No shell: the programs are at fixed paths, every value is checked by config.rs and is
//! one argument.
//!
//! In a container, the dump is started with docker or podman exec, or asked of the daemon over
//! its socket (containers/daemon.rs) where the program cannot do it: the container image of
//! QuickRest has neither program, and `podman exec` enters the container's namespaces itself
//! (docker asks its daemon to), which the packaged service's sandbox forbids. Whether this
//! service may is tried once; with no socket of Podman's either, the plan editor and a plan's
//! save say it (podman_problem), not the first backup.

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::bytes::Regex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::ChildStdin;

use crate::config::Database;
use crate::containers::Sockets;
use crate::containers::daemon::{Exec, Output};
use crate::restic::Redactor;
use crate::steps::Started;

/// The PATH a dump runs with.
const DUMP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The most of a dump's error output kept.
const ERROR_LIMIT: usize = 16 * 1024;
/// The programs that make a dump, as their names end.
const DUMPS: [&str; 4] = ["pg_dump", "pg_dumpall", "mysqldump", "mariadb-dump"];
/// The size of one read of the dump.
const CHUNK: usize = 256 * 1024;
/// The most kept of what a dump gives, to say why it could not start: Docker says it there.
const START_LIMIT: usize = 1024;
/// The exit codes of a program that a container could not start.
const NOT_STARTED: [i64; 2] = [126, 127];
/// How long a dump that wrote its last may take to end, and then what it said to be read.
const EXIT_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// What a dump of MySQL or MariaDB says before the tables of the server itself, where the users are.
static SERVERS_OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new("\nUSE [`\"]?mysql[`\"]?;").expect("a valid pattern"));
/// How many bytes that is, at most.
const SERVERS_OWN_BYTES: usize = 13;
/// Whether this service may enter a namespace, as podman exec does: tried once.
static ENTERS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

// ---------------------------
//   enters
// ---------------------------
/// Whether this service may enter a container's namespaces: as root it may not without
/// CAP_SYS_ADMIN, or under RestrictNamespaces (the packaged service's sandbox has both). Tried
/// once, by entering again the network, IPC and host name namespaces this process is
/// already in, which changes nothing. Not tried without root: podman then runs the user's
/// own containers, in a user namespace of its own.
fn enters() -> bool {
    use nix::sched::CloneFlags;
    *ENTERS.get_or_init(|| {
        if !nix::unistd::getuid().is_root() {
            return true;
        }
        [
            ("net", CloneFlags::CLONE_NEWNET),
            ("ipc", CloneFlags::CLONE_NEWIPC),
            ("uts", CloneFlags::CLONE_NEWUTS),
        ]
        .into_iter()
        .all(|(name, kind)| {
            std::fs::File::open(format!("/proc/self/ns/{name}")).is_ok_and(|own| nix::sched::setns(own, kind).is_ok())
        })
    })
}

// ---------------------------
//   podman_problem
// ---------------------------
/// Why no dump can run inside a Podman container here, "" when one can: podman_no_namespace when
/// this service may not enter its namespaces and Podman has no socket to ask it at. Whether
/// somebody answers there is looked at when ask says so: for that Podman is started.
pub fn podman_problem(sockets: &Sockets, ask: bool) -> &'static str {
    let asked = || {
        if ask {
            sockets.answers("podman")
        } else {
            sockets.there("podman").is_some()
        }
    };
    if enters() || asked() { "" } else { "podman_no_namespace" }
}

// ---------------------------
//   Programs
// ---------------------------
/// The programs a dump runs: each the first found of its paths, "" when there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Programs {
    /// pg_dump.
    pub pg_dump: String,
    /// pg_dumpall.
    pub pg_dumpall: String,
    /// mysqldump.
    pub mysqldump: String,
    /// mariadb-dump (else mysqldump).
    pub mariadb_dump: String,
    /// docker.
    pub docker: String,
    /// podman.
    pub podman: String,
    /// runuser.
    pub runuser: String,
}

// ---------------------------
//   Programs impl
// ---------------------------
impl Programs {
    /// The programs of this machine.
    pub fn system() -> Self {
        let first = |name: &str| {
            ["/usr/bin", "/usr/sbin", "/bin", "/sbin", "/usr/local/bin"]
                .iter()
                .map(|dir| format!("{dir}/{name}"))
                .find(|path| Path::new(path).is_file())
                .unwrap_or_default()
        };
        Self {
            pg_dump: first("pg_dump"),
            pg_dumpall: first("pg_dumpall"),
            mysqldump: first("mysqldump"),
            mariadb_dump: first("mariadb-dump"),
            docker: first("docker"),
            podman: first("podman"),
            runuser: first("runuser"),
        }
    }
}

// ---------------------------
//   DumpError
// ---------------------------
/// Why a dump failed: a code for the page and a text for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpError {
    /// dump_program_missing, dump_failed.
    pub code: &'static str,
    /// What failed.
    pub text: String,
}

// ---------------------------
//   DumpError impl
// ---------------------------
impl DumpError {
    /// An error with its code and text.
    fn new(code: &'static str, text: impl Into<String>) -> Self {
        Self { code, text: text.into() }
    }
}

// ---------------------------
//   Command
// ---------------------------
/// A dump to run: the program, its arguments and its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The program.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Its environment (PATH, and the password when there is one).
    pub env: Vec<(String, String)>,
}

// ---------------------------
//   dump_args
// ---------------------------
/// The name of the dump program of a database (all databases, or one) and its arguments.
fn dump_args(db: &Database) -> (&'static str, Vec<String>) {
    let mut args = Vec::new();
    if db.kind == "postgresql" {
        let program = if db.name.is_empty() { "pg_dumpall" } else { "pg_dump" };
        if !db.host.is_empty() {
            args.push(format!("--host={}", db.host));
        }
        if db.port > 0 {
            args.push(format!("--port={}", db.port));
        }
        if !db.user.is_empty() {
            args.push(format!("--username={}", db.user));
        }
        // Never a prompt: a wrong password fails at once.
        args.push("--no-password".into());
        if !db.name.is_empty() {
            args.push(format!("--dbname={}", db.name));
        }
        (program, args)
    } else {
        let program = if db.kind == "mariadb" { "mariadb-dump" } else { "mysqldump" };
        // Every letter there is. Up to version 5.7 of MySQL the program reads them with three bytes at most unless it is told,
        // as any does where an option file says utf8: a "?" for each emoji then, and not a word of it.
        args.push("--default-character-set=utf8mb4".into());
        // And rows as large as the server has them: the option file of Debian holds the program to 16 MB.
        args.push("--max-allowed-packet=1G".into());
        // One consistent moment for InnoDB tables, read row by row, with the code stored in them.
        args.extend(["--single-transaction", "--quick", "--routines", "--triggers"].map(String::from));
        // The events of the scheduler only when asked: they need a privilege of their own.
        if db.events {
            args.push("--events".into());
        }
        if !db.host.is_empty() {
            if db.host.starts_with('/') {
                args.push(format!("--socket={}", db.host));
            } else {
                args.push(format!("--host={}", db.host));
            }
        }
        if db.port > 0 {
            args.push(format!("--port={}", db.port));
        }
        if !db.user.is_empty() {
            args.push(format!("--user={}", db.user));
        }
        if db.name.is_empty() {
            args.push("--all-databases".into());
        } else {
            args.extend(["--databases".to_string(), db.name.clone()]);
        }
        (program, args)
    }
}

/// The variable that the dump program of a database takes its password from.
fn password_name(db: &Database) -> &'static str {
    if db.kind == "postgresql" { "PGPASSWORD" } else { "MYSQL_PWD" }
}

// ---------------------------
//   command
// ---------------------------
/// The dump of a database as it runs: on this machine (as os_user with runuser), or in its
/// container with docker or podman exec (the password passed by name, its value in the
/// environment of docker).
pub fn command(db: &Database, password: &str, programs: &Programs) -> Result<Command, DumpError> {
    let (name, args) = dump_args(db);
    let password_name = password_name(db);
    let mut env = vec![("PATH".to_string(), DUMP_PATH.to_string())];
    if !password.is_empty() {
        env.push((password_name.to_string(), password.to_string()));
    }
    let missing = |what: &str| DumpError::new("dump_program_missing", format!("{what} is not on this machine"));
    let found = |path: &String, what: &str| {
        if path.is_empty() {
            Err(missing(what))
        } else {
            Ok(path.clone())
        }
    };
    let (program, full) = match db.runtime.as_str() {
        "docker" | "podman" => {
            let runtime = found(
                if db.runtime == "docker" {
                    &programs.docker
                } else {
                    &programs.podman
                },
                &db.runtime,
            )?;
            let mut full = vec!["exec".to_string(), "-i".into()];
            if !password.is_empty() {
                full.extend(["-e".to_string(), password_name.to_string()]);
            }
            if !db.os_user.is_empty() {
                full.extend(["--user".to_string(), db.os_user.clone()]);
            }
            full.push(db.container.clone());
            full.push(name.to_string());
            full.extend(args);
            (runtime, full)
        }
        _ => {
            let path = match name {
                "pg_dump" => &programs.pg_dump,
                "pg_dumpall" => &programs.pg_dumpall,
                "mariadb-dump" if programs.mariadb_dump.is_empty() => &programs.mysqldump,
                "mariadb-dump" => &programs.mariadb_dump,
                _ => &programs.mysqldump,
            };
            let dump = found(path, name)?;
            if db.os_user.is_empty() {
                (dump, args)
            } else {
                let runuser = found(&programs.runuser, "runuser")?;
                let mut full = vec!["-u".to_string(), db.os_user.clone(), "--".into(), dump];
                full.extend(args);
                (runuser, full)
            }
        }
    };
    Ok(Command {
        program,
        args: full,
        env,
    })
}

// ---------------------------
//   Dump
// ---------------------------
/// A dump to run, one way or the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dump {
    /// With a program of this machine: the dump's own, or docker or podman.
    Program(Command),
    /// Inside a container, asked of its daemon.
    Asked(Exec),
}

// ---------------------------
//   Dump impl
// ---------------------------
impl Dump {
    /// Its program in a word, and the whole of what is started, as the extended log has them: the password is in neither, for
    /// it goes by the environment.
    pub fn told(&self) -> (String, String) {
        let of = |args: &[String]| {
            let program = args.iter().find(|arg| DUMPS.iter().any(|dump| arg.ends_with(dump)));
            let name = program.and_then(|program| program.rsplit('/').next());
            name.unwrap_or("the dump").to_string()
        };
        match self {
            Self::Program(command) => {
                let all: Vec<String> = std::iter::once(&command.program).chain(&command.args).cloned().collect();
                (of(&all), all.join(" "))
            }
            Self::Asked(exec) => (
                of(&exec.args),
                format!("{} [in the container {}]", exec.args.join(" "), exec.container),
            ),
        }
    }
}

// ---------------------------
//   dump
// ---------------------------
/// The dump of a database as it runs here: with command, or asked of the daemon of its container
/// where that is the only way, or the one root chose (a socket named by a variable: the program
/// would go to another one).
pub fn dump(db: &Database, password: &str, programs: &Programs, sockets: &Sockets) -> Result<Dump, DumpError> {
    let runtime = db.runtime.as_str();
    let by_program = !sockets.given(runtime)
        && match runtime {
            "docker" => !programs.docker.is_empty(),
            "podman" => !programs.podman.is_empty() && enters(),
            _ => true,
        };
    let Some(socket) = sockets.there(runtime).filter(|_| !by_program) else {
        return command(db, password, programs).map(Dump::Program);
    };
    let (name, args) = dump_args(db);
    let password = Some(password).filter(|password| !password.is_empty());
    Ok(Dump::Asked(Exec {
        socket: socket.to_path_buf(),
        container: db.container.clone(),
        user: db.os_user.clone(),
        args: std::iter::once(name.to_string()).chain(args).collect(),
        env: password
            .map(|text| (password_name(db).to_string(), text.to_string()))
            .into_iter()
            .collect(),
    }))
}

// ---------------------------
//   Given
// ---------------------------
/// What a dump gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    /// How many bytes.
    pub bytes: u64,
    /// Whether the database of the server itself is in it, as in one of every database of MySQL or MariaDB. A user who does
    /// not see them all does not see that one either, and the dump program says nothing of what it was not shown.
    pub servers_own: bool,
    /// The last bytes that passed by: what is looked for may be cut in two.
    end: Vec<u8>,
}

// ---------------------------
//   Given impl
// ---------------------------
impl Given {
    /// See a piece pass by.
    fn see(&mut self, piece: &[u8]) {
        self.bytes += piece.len() as u64;
        if self.servers_own {
            return;
        }
        self.end.extend_from_slice(&piece[..piece.len().min(SERVERS_OWN_BYTES)]);
        self.servers_own = SERVERS_OWN.is_match(&self.end) || SERVERS_OWN.is_match(piece);
        if piece.len() > SERVERS_OWN_BYTES {
            self.end.clear();
            self.end.extend_from_slice(&piece[piece.len() - SERVERS_OWN_BYTES..]);
        }
        self.end.drain(..self.end.len().saturating_sub(SERVERS_OWN_BYTES));
    }
}

// ---------------------------
//   feed
// ---------------------------
/// What comes of a dump: what it gave, or its error; and restic's stdin, still open.
type Fed = Result<(Given, ChildStdin), (DumpError, ChildStdin)>;

/// Run the dump and write what it gives into stdin (restic's): what it was. stdin is
/// closed (restic then saves the snapshot) only when the dump exited well; on any failure it
/// is left open and the error returned, for the caller to stop restic first. One that gave
/// nothing failed, whatever it exited with: of a database without tables there is a header.
pub async fn feed(dump: &Dump, stdin: ChildStdin, told: Option<&Started>) -> Fed {
    let fed = match dump {
        Dump::Program(command) => feed_program(command, stdin, told).await,
        Dump::Asked(exec) => feed_asked(exec, stdin, told).await,
    };
    match fed {
        Ok((given, stdin)) if given.bytes == 0 => Err((DumpError::new("dump_failed", "the dump is empty"), stdin)),
        fed => fed,
    }
}

/// Say in the extended log what a dump said itself, also where it went well: what it warns of is nowhere else. Without the
/// password that it was given (env).
fn say(told: Option<&Started>, said: &str, env: &[(String, String)]) {
    let Some(told) = told else { return };
    let secrets = env.iter().filter(|(name, _)| name != "PATH").map(|(_, value)| value.clone());
    told.said(&Redactor::new(secrets.collect::<Vec<_>>()).apply(said));
}

/// The error of a dump that ended with a code, by what it said: the last line that has one of the server's, else of the
/// program's, else the last of all. The programs of PostgreSQL say after it what they were doing ("detail: Query was: …"), or ask
/// whether the server runs.
fn ended_badly(code: &str, said: &str) -> DumpError {
    let lines = || said.lines().map(str::trim).filter(|line| !line.is_empty());
    let last_with = |marks: &[&str]| lines().rfind(|line| marks.iter().any(|mark| line.contains(mark)));
    let why = last_with(&["ERROR:", "FATAL:", "PANIC:"]).or_else(|| last_with(&["error:", "failed: "]));
    let text = why.or_else(|| lines().next_back()).map(str::to_string);
    DumpError::new("dump_failed", text.unwrap_or_else(|| format!("the dump exited with {code}")))
}

/// The same as feed, for a dump asked of the daemon of its container.
async fn feed_asked(exec: &Exec, mut stdin: ChildStdin, told: Option<&Started>) -> Fed {
    let failed = |text: String| DumpError::new("dump_failed", text);
    let mut running = match exec.start().await {
        Ok(running) => running,
        Err(text) => return Err((failed(format!("{}: {text}", exec.container)), stdin)),
    };
    let (mut given, mut first, mut said) = (Given::default(), Vec::new(), Vec::new());
    loop {
        match running.next().await {
            Ok(Some((Output::Out, piece))) => {
                let room = START_LIMIT.saturating_sub(first.len()).min(piece.len());
                first.extend_from_slice(&piece[..room]);
                if let Err(err) = stdin.write_all(&piece).await {
                    return Err((failed(format!("restic stopped reading: {err}")), stdin));
                }
                given.see(&piece);
            }
            // The last of it is why it failed.
            Ok(Some((Output::Err, piece))) => {
                said.extend_from_slice(&piece);
                said.drain(..said.len().saturating_sub(ERROR_LIMIT));
            }
            Ok(None) => break,
            Err(text) => return Err((failed(format!("cannot read the dump: {text}")), stdin)),
        }
    }
    say(told, &String::from_utf8_lossy(&said), &exec.env);
    match running.exit_code().await {
        Ok(0) => {
            let _ = stdin.flush().await;
            Ok((given, stdin))
        }
        Ok(code) => {
            let told = if said.is_empty() && NOT_STARTED.contains(&code) {
                first
            } else {
                said
            };
            Err((ended_badly(&format!("code {code}"), &String::from_utf8_lossy(&told)), stdin))
        }
        Err(text) => Err((failed(format!("nobody knows how the dump ended: {text}")), stdin)),
    }
}

/// The same as feed, for a dump that a program of this machine makes.
async fn feed_program(dump: &Command, stdin: ChildStdin, told: Option<&Started>) -> Fed {
    let mut stdin = stdin;
    let spawned = tokio::process::Command::new(&dump.program)
        .args(&dump.args)
        .env_clear()
        .envs(dump.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir("/")
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) => {
            return Err((
                DumpError::new("dump_failed", format!("cannot run {}: {err}", dump.program)),
                stdin,
            ));
        }
    };
    let mut stdout = child.stdout.take().expect("piped");
    // Read to its end, the last of it kept: a dump that warns a lot is neither stopped by a
    // pipe nobody reads nor cut by one closed, and what it says last is why it failed.
    let stderr = child.stderr.take().expect("piped");
    let mut errors =
        tokio::spawn(async move { String::from_utf8_lossy(&crate::procs::read_end(stderr, ERROR_LIMIT).await).into_owned() });
    let mut buffer = vec![0u8; CHUNK];
    let mut given = Given::default();
    let copied: Result<(), String> = loop {
        match stdout.read(&mut buffer).await {
            Ok(0) => break Ok(()),
            Ok(count) => {
                if let Err(err) = stdin.write_all(&buffer[..count]).await {
                    break Err(format!("restic stopped reading: {err}"));
                }
                given.see(&buffer[..count]);
            }
            Err(err) => break Err(format!("cannot read the dump: {err}")),
        }
    };
    if let Err(text) = copied {
        let _ = child.kill().await;
        return Err((DumpError::new("dump_failed", text), stdin));
    }
    let status = tokio::time::timeout(EXIT_WAIT, child.wait()).await;
    if status.is_err() {
        // Stopped before its errors are read to their end, which comes with its own.
        let _ = child.kill().await;
    }
    let said = if let Ok(said) = tokio::time::timeout(EXIT_WAIT, &mut errors).await {
        said.unwrap_or_default()
    } else {
        // Something it started holds them open.
        errors.abort();
        String::new()
    };
    say(told, &said, &dump.env);
    match status {
        Ok(Ok(status)) if status.success() => {
            let _ = stdin.flush().await;
            Ok((given, stdin))
        }
        Ok(Ok(status)) => {
            let code = status.code().map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
            Err((ended_badly(&code, &said), stdin))
        }
        _ => Err((DumpError::new("dump_failed", "the dump did not end"), stdin)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A database of kind, with the fields of extra set.
    fn db(kind: &str, f: impl FnOnce(&mut Database)) -> Database {
        let mut db = Database {
            kind: kind.into(),
            ..Database::default()
        };
        f(&mut db);
        db
    }

    /// Programs at /p/<name>.
    fn programs() -> Programs {
        let at = |n: &str| format!("/p/{n}");
        Programs {
            pg_dump: at("pg_dump"),
            pg_dumpall: at("pg_dumpall"),
            mysqldump: at("mysqldump"),
            mariadb_dump: at("mariadb-dump"),
            docker: at("docker"),
            podman: at("podman"),
            runuser: at("runuser"),
        }
    }

    #[test]
    fn commands() {
        // PostgreSQL on this machine as its own user: no password.
        let local = db("postgresql", |d| {
            d.name = "nextcloud".into();
            d.os_user = "postgres".into();
        });
        let cmd = command(&local, "", &programs()).unwrap();
        assert_eq!(cmd.program, "/p/runuser");
        assert_eq!(
            cmd.args,
            ["-u", "postgres", "--", "/p/pg_dump", "--no-password", "--dbname=nextcloud"]
        );
        assert_eq!(cmd.env, [("PATH".to_string(), DUMP_PATH.to_string())]);
        // Every database of a server, with a password: in the environment, never an argument.
        let all = db("postgresql", |d| {
            d.host = "db.lan".into();
            d.port = 5433;
            d.user = "backup".into();
        });
        let cmd = command(&all, "s3cret", &programs()).unwrap();
        assert_eq!(cmd.program, "/p/pg_dumpall");
        assert_eq!(
            cmd.args,
            ["--host=db.lan", "--port=5433", "--username=backup", "--no-password"]
        );
        assert!(cmd.env.contains(&("PGPASSWORD".to_string(), "s3cret".to_string())));
        assert!(!cmd.args.iter().any(|a| a.contains("s3cret")));
        // MySQL in a Docker container.
        let docker = db("mysql", |d| {
            d.runtime = "docker".into();
            d.container = "mysql-1".into();
            d.user = "root".into();
            d.name = "shop".into();
        });
        let cmd = command(&docker, "pw", &programs()).unwrap();
        assert_eq!(cmd.program, "/p/docker");
        assert_eq!(
            cmd.args,
            [
                "exec",
                "-i",
                "-e",
                "MYSQL_PWD",
                "mysql-1",
                "mysqldump",
                "--default-character-set=utf8mb4",
                "--max-allowed-packet=1G",
                "--single-transaction",
                "--quick",
                "--routines",
                "--triggers",
                "--user=root",
                "--databases",
                "shop"
            ]
        );
        assert!(cmd.env.contains(&("MYSQL_PWD".to_string(), "pw".to_string())));
        // MariaDB through its socket, all databases, in Podman as a user of the container.
        let podman = db("mariadb", |d| {
            d.runtime = "podman".into();
            d.container = "maria".into();
            d.os_user = "mysql".into();
            d.host = "/run/mysqld/mysqld.sock".into();
            d.port = 3307;
        });
        let cmd = command(&podman, "", &programs()).unwrap();
        assert_eq!(cmd.program, "/p/podman");
        assert_eq!(&cmd.args[..6], ["exec", "-i", "--user", "mysql", "maria", "mariadb-dump"]);
        assert!(cmd.args.contains(&"--socket=/run/mysqld/mysqld.sock".to_string()));
        assert!(cmd.args.contains(&"--port=3307".to_string()) && cmd.args.contains(&"--all-databases".to_string()));
        // The scheduled events only when the plan asks for them.
        assert!(!cmd.args.contains(&"--events".to_string()));
        let mut with_events = podman.clone();
        with_events.events = true;
        let cmd = command(&with_events, "", &programs()).unwrap();
        assert!(cmd.args.contains(&"--events".to_string()) && cmd.args.contains(&"--triggers".to_string()));
        // MariaDB here without mariadb-dump: mysqldump.
        let maria = db("mariadb", |d| d.host = "127.0.0.1".into());
        let mut some = programs();
        some.mariadb_dump.clear();
        let cmd = command(&maria, "", &some).unwrap();
        assert_eq!(cmd.program, "/p/mysqldump");
        assert!(cmd.args.contains(&"--host=127.0.0.1".to_string()));
        // Missing programs.
        let none = Programs::default();
        assert_eq!(command(&local, "", &none).unwrap_err().code, "dump_program_missing");
        let mut no_runuser = programs();
        no_runuser.runuser.clear();
        assert!(command(&local, "", &no_runuser).unwrap_err().text.contains("runuser"));
        assert_eq!(command(&docker, "", &none).unwrap_err().code, "dump_program_missing");
        assert_eq!(command(&podman, "", &none).unwrap_err().code, "dump_program_missing");
        let found = Programs::system();
        assert!(found.runuser.is_empty() || Path::new(&found.runuser).is_file());
    }

    /// A pipe like restic's stdin, and what is read from its other end.
    fn pipe() -> (ChildStdin, tokio::task::JoinHandle<Vec<u8>>, tokio::process::Child) {
        let mut cat = tokio::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = cat.stdin.take().unwrap();
        let mut out = cat.stdout.take().unwrap();
        let read = tokio::spawn(async move {
            let mut data = Vec::new();
            let _ = out.read_to_end(&mut data).await;
            data
        });
        (stdin, read, cat)
    }

    /// A shell running script, as a dump.
    fn shell(script: &str) -> Dump {
        Dump::Program(Command {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("PATH".into(), DUMP_PATH.into()), ("PGPASSWORD".into(), "pw".into())],
        })
    }

    /// Without root nothing is tried: podman runs the user's own containers.
    #[test]
    fn podman_is_tried_as_root_only() {
        let none = Sockets::default();
        if !nix::unistd::getuid().is_root() {
            assert_eq!(podman_problem(&none, true), "");
        }
        assert_eq!(podman_problem(&none, false), podman_problem(&none, true));
    }

    /// Where a dump in a container goes: with the program that is there, else to the socket.
    #[test]
    fn asked_of_the_daemon_where_no_program_can() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("d.sock");
        let _listens = std::os::unix::net::UnixListener::bind(&at).unwrap();
        let usual = Sockets::of(&[("docker", &at), ("podman", &at)]);
        let inside = db("postgresql", |d| {
            d.runtime = "docker".into();
            d.container = "db-1".into();
            d.user = "cloud".into();
        });
        // Docker's own program goes on as it did.
        let with = dump(&inside, "pw", &programs(), &usual).unwrap();
        assert_eq!(with, Dump::Program(command(&inside, "pw", &programs()).unwrap()));
        // The image of QuickRest has no program, and a socket when it is given one.
        let none = Programs::default();
        let asked = |user: &str, env: Vec<(String, String)>| {
            Dump::Asked(Exec {
                socket: at.clone(),
                container: "db-1".into(),
                user: user.into(),
                args: ["pg_dumpall", "--username=cloud", "--no-password"].map(String::from).to_vec(),
                env,
            })
        };
        assert_eq!(dump(&inside, "", &none, &usual).unwrap(), asked("", Vec::new()));
        let mut as_user = inside.clone();
        as_user.os_user = "postgres".into();
        assert_eq!(
            dump(&as_user, "pw", &none, &usual).unwrap(),
            asked("postgres", vec![("PGPASSWORD".into(), "pw".into())])
        );
        // Without either: the program is missing, as it was; so for a socket that is not there.
        let missing = |sockets: &Sockets| dump(&inside, "", &none, sockets).unwrap_err().code;
        assert_eq!(missing(&Sockets::default()), "dump_program_missing");
        assert_eq!(
            missing(&Sockets::of(&[("docker", &dir.path().join("none"))])),
            "dump_program_missing"
        );
        // A socket that root named is the one to ask: the program would ask another.
        let env = [("DOCKER_SOCKET".to_string(), at.to_string_lossy().into_owned())]
            .into_iter()
            .collect();
        let named = Sockets::from_env(&env).unwrap();
        assert_eq!(dump(&inside, "", &programs(), &named).unwrap(), asked("", Vec::new()));
        // A dump on this machine asks nobody.
        let here = db("postgresql", |_| {});
        assert!(matches!(dump(&here, "", &programs(), &named), Ok(Dump::Program(_))));
    }

    #[tokio::test]
    async fn feeds_restic_from_a_container() {
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::containers::daemon::tests::Fake::start(dir.path(), "d.sock", serde_json::json!([]));
        let exec = |container: &str| {
            Dump::Asked(Exec {
                socket: fake.socket.clone(),
                container: container.into(),
                user: String::new(),
                args: vec!["pg_dumpall".into()],
                env: Vec::new(),
            })
        };
        fake.set(|answers| answers.output = vec![(1, b"CREATE ROLE a;\n".to_vec()), (2, b"a warning\n".to_vec())]);
        let (stdin, read, _cat) = pipe();
        let (given, stdin) = feed(&exec("db-1"), stdin, None).await.unwrap();
        drop(stdin);
        assert_eq!((given.bytes, read.await.unwrap()), (15, b"CREATE ROLE a;\n".to_vec()));
        // Its last words when it fails; its code when it says nothing; the daemon's words, that come
        // with the dump, when it could not even start.
        for (output, code, error) in [
            (
                vec![(1, &b"part"[..]), (2, b"a warning\nFATAL: no such role\n")],
                1,
                "FATAL: no such role",
            ),
            (vec![(1, b"part")], 3, "the dump exited with code 3"),
            (
                vec![(1, b"exec: pg_dumpall: not found\n")],
                126,
                "exec: pg_dumpall: not found",
            ),
        ] {
            fake.set(|answers| {
                answers.output = output.iter().map(|(kind, text)| (*kind, text.to_vec())).collect();
                answers.code = code;
            });
            let (stdin, _read, _cat) = pipe();
            assert_eq!(feed(&exec("db-1"), stdin, None).await.unwrap_err().0.text, error);
        }
        // One that ended well with nothing given.
        fake.set(|answers| (answers.output, answers.code) = (Vec::new(), 0));
        let (stdin, _read, _cat) = pipe();
        assert_eq!(
            feed(&exec("db-1"), stdin, None).await.unwrap_err().0.text,
            "the dump is empty"
        );
        // One that warns more than is kept: its last words all the same.
        let noise = "WARNING: skipped\n".repeat(4000).into_bytes();
        fake.set(|answers| {
            answers.output = vec![(2, noise), (2, b"FATAL: the end\n".to_vec())];
            answers.code = 1;
        });
        let (stdin, _read, _cat) = pipe();
        assert_eq!(feed(&exec("db-1"), stdin, None).await.unwrap_err().0.text, "FATAL: the end");
        // Cut before its end, with what it gave until then: no dump.
        fake.set(|answers| {
            answers.output = vec![(1, vec![b'x'; 1000])];
            answers.code = 0;
            answers.cut = Some(500);
        });
        let (stdin, _read, _cat) = pipe();
        let cut = feed(&exec("db-1"), stdin, None).await.unwrap_err().0;
        assert_eq!(
            (cut.code, cut.text.as_str()),
            ("dump_failed", "cannot read the dump: the connection was cut")
        );
        // A container that does not run, and restic that stops reading.
        let (stdin, _read, _cat) = pipe();
        let stopped = feed(&exec("stopped"), stdin, None).await.unwrap_err().0.text;
        assert_eq!(stopped, "stopped: container stopped is not running");
        fake.set(|answers| {
            answers.output = vec![(1, vec![b'x'; 4_000_000])];
            answers.cut = None;
        });
        let (stdin, read, mut cat) = pipe();
        cat.kill().await.unwrap();
        drop(read);
        let (err, _stdin) = feed(&exec("db-1"), stdin, None).await.unwrap_err();
        assert!(err.text.contains("restic stopped reading"), "{}", err.text);
    }

    /// Of what a dump program says as it fails the line that says why is told, by the words of the real ones: those of PostgreSQL
    /// say after it what they were doing.
    #[test]
    fn why_a_dump_failed() {
        let was = "pg_dump: detail: Query was: LOCK TABLE public.hidden IN ACCESS SHARE MODE";
        let denied = "pg_dump: error: query failed: ERROR:  permission denied for table hidden";
        let kept_apart =
            "pg_dump: error: query failed: ERROR:  query would be affected by row-level security policy for table \"rows\"";
        let refused = "connection to server at \"localhost\" (127.0.0.1), port 1 failed: Connection refused";
        let asks = "\tIs the server running on that host and accepting TCP/IP connections?";
        let view =
            "mysqldump: Couldn't execute 'show create table `v`': SHOW VIEW command denied to user 'b'@'localhost' (1142)";
        for (said, why) in [
            (format!("{denied}\n{was}\n"), denied),
            (
                format!("{kept_apart}\n{was}\npg_dumpall: error: pg_dump failed on database \"shop\", exiting\n"),
                kept_apart,
            ),
            (format!("pg_dump: error: {refused}\n{asks}\n{refused}\n{asks}\n"), refused),
            // One of MySQL's that is no reason to stop, then the one that is.
            (
                format!(
                    "mysqldump: Error: 'Access denied; you need the PROCESS privilege' when trying to dump tablespaces\n{view}"
                ),
                view,
            ),
            ("one\n  two  \n\n".into(), "two"),
            (" \n".into(), "the dump exited with code 1"),
        ] {
            assert_eq!(ended_badly("code 1", &said).text, why);
        }
    }

    /// Whether the database of the server itself is in a dump is seen as it passes by, however it is cut.
    #[test]
    fn the_servers_own_is_seen() {
        let seen = |text: &str, size: usize| {
            let mut given = Given::default();
            for piece in text.as_bytes().chunks(size) {
                given.see(piece);
            }
            assert_eq!(given.bytes, text.len() as u64);
            given.servers_own
        };
        let begins = "-- Current Database: `mysql`\nCREATE DATABASE `mysql`;\n";
        let after = "INSERT INTO `db` VALUES ('\\nUSE `mysql`;');\n";
        for size in [1, 2, 5, 12, 13, 14, 40, 4096] {
            assert!(seen(&format!("{begins}\nUSE `mysql`;\n{after}"), size), "{size}");
            assert!(seen("\nUSE \"mysql\";", size) && !seen("\nUSE `mysql`", size));
            assert!(
                !seen(&format!("{begins}{after}\nUSE `mysql_old`;\nUSE `shop`;\n"), size),
                "{size}"
            );
        }
    }

    #[tokio::test]
    async fn feeds_restic() {
        // A dump that ends well: all of it, and the environment it was given only.
        let (stdin, read, _cat) = pipe();
        let (given, stdin) = feed(&shell("echo \"-- $PGPASSWORD ${RESTIC_PASSWORD:-none}\""), stdin, None)
            .await
            .unwrap();
        drop(stdin);
        assert_eq!(read.await.unwrap(), b"-- pw none\n");
        assert_eq!(given.bytes, 11);
        // A dump that fails after writing: its last line, and stdin left open.
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(
            &shell("echo part; echo 'FATAL: password authentication failed' >&2; exit 1"),
            stdin,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(err.text, "FATAL: password authentication failed");
        // A dump that warns more than is kept is not cut: all of it, and its last line.
        let (stdin, read, _cat) = pipe();
        let noisy = "i=0; while [ $i -lt 4000 ]; do echo \"WARNING: object $i has no owner, skipped\" >&2; i=$((i+1)); done";
        let (given, stdin) = feed(&shell(&format!("{noisy}; echo done")), stdin, None).await.unwrap();
        drop(stdin);
        assert_eq!((given.bytes, read.await.unwrap()), (5, b"done\n".to_vec()));
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell(&format!("{noisy}; echo 'FATAL: the end' >&2; exit 1")), stdin, None)
            .await
            .unwrap_err();
        assert_eq!(err.text, "FATAL: the end");
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell("exit 3"), stdin, None).await.unwrap_err();
        assert_eq!(err.text, "the dump exited with code 3");
        // One that says all went well, and gave nothing.
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell("echo 'nothing to do' >&2"), stdin, None).await.unwrap_err();
        assert_eq!((err.code, err.text.as_str()), ("dump_failed", "the dump is empty"));
        // A dump that writes all and never ends is stopped, and failed.
        let (stdin, _read, _cat) = pipe();
        let soon = Duration::from_secs(10);
        let ended = tokio::time::timeout(soon, feed(&shell("echo all; exec sleep 60 >&-"), stdin, None)).await;
        assert_eq!(ended.expect("not waited for").unwrap_err().0.text, "the dump did not end");
        // One that ended well, with something it started still there, is a dump.
        let (stdin, _read, _cat) = pipe();
        let ended = tokio::time::timeout(soon, feed(&shell("echo all; sleep 60 >&- & exit 0"), stdin, None)).await;
        assert_eq!(ended.expect("not waited for").unwrap().0.bytes, 4);
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell("kill -9 $$"), stdin, None).await.unwrap_err();
        assert!(err.text.contains("a signal"), "{}", err.text);
        // A program that is not there.
        let (stdin, _read, _cat) = pipe();
        let missing = Dump::Program(Command {
            program: "/nonexistent/pg_dump".into(),
            args: Vec::new(),
            env: Vec::new(),
        });
        assert!(feed(&missing, stdin, None).await.unwrap_err().0.text.contains("cannot run"));
        // restic stopped reading: the dump is stopped.
        let (stdin, read, mut cat) = pipe();
        cat.kill().await.unwrap();
        drop(read);
        let (err, _stdin) = feed(&shell("yes"), stdin, None).await.unwrap_err();
        assert!(err.text.contains("restic stopped reading"), "{}", err.text);
    }
}
