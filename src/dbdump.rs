//! Database dumps: a plan of a database backs up what pg_dump, pg_dumpall, mysqldump or
//! mariadb-dump write, streamed into `restic backup --stdin` (nothing on disk).
//!
//! The dump is started by the core, not by restic (`--stdin-from-command` would give it
//! restic's environment, the repository's password with it): its environment holds PATH and
//! the database's password only (PGPASSWORD, MYSQL_PWD), never on a command line. It runs on
//! this machine (as root, or as a user of it with runuser: PostgreSQL lets its own user in
//! without a password), or inside a container with docker or podman exec. restic's stdin is
//! closed only once the dump ended well: a dump that fails stops restic first, so no
//! snapshot ever holds half a database.
//!
//! No shell: the programs are at fixed paths, every value is checked by config.rs and is
//! one argument.
//!
//! `podman exec` enters the container's namespaces itself (docker asks its daemon to), which
//! the packaged service's sandbox forbids. Whether this service may is tried once
//! (podman_problem), so the plan editor and a plan's save say it, not the first backup.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::ChildStdin;

use crate::config::Database;

/// The PATH a dump runs with.
const DUMP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The most of a dump's error output kept.
const ERROR_LIMIT: usize = 16 * 1024;
/// The size of one read of the dump.
const CHUNK: usize = 256 * 1024;
/// How long a dump that wrote its last may take to end, and then what it said to be read.
const EXIT_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Whether this service may enter a namespace, as podman exec does: tried once.
static ENTERS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

// ---------------------------
//   podman_problem
// ---------------------------
/// Why no dump can run inside a Podman container here, "" when one can:
/// podman_no_namespace when the service, as root, may not enter a namespace (no
/// CAP_SYS_ADMIN, or RestrictNamespaces: the packaged service's sandbox has both). Tried
/// once, by entering again the network, IPC and host name namespaces this process is
/// already in, which changes nothing. Not tried without root: podman then runs the user's
/// own containers, in a user namespace of its own.
pub fn podman_problem() -> &'static str {
    use nix::sched::CloneFlags;
    let enters = *ENTERS.get_or_init(|| {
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
    });
    if enters { "" } else { "podman_no_namespace" }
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

// ---------------------------
//   command
// ---------------------------
/// The dump of a database as it runs: on this machine (as os_user with runuser), or in its
/// container with docker or podman exec (the password passed by name, its value in the
/// environment of docker).
pub fn command(db: &Database, password: &str, programs: &Programs) -> Result<Command, DumpError> {
    let (name, args) = dump_args(db);
    let password_name = if db.kind == "postgresql" { "PGPASSWORD" } else { "MYSQL_PWD" };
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
//   feed
// ---------------------------
/// Run the dump and write what it gives into stdin (restic's): the bytes written. stdin is
/// closed (restic then saves the snapshot) only when the dump exited well; on any failure it
/// is left open and the error returned, for the caller to stop restic first.
pub async fn feed(dump: &Command, stdin: ChildStdin) -> Result<(u64, ChildStdin), (DumpError, ChildStdin)> {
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
    let mut written: u64 = 0;
    let copied: Result<(), String> = loop {
        match stdout.read(&mut buffer).await {
            Ok(0) => break Ok(()),
            Ok(count) => {
                if let Err(err) = stdin.write_all(&buffer[..count]).await {
                    break Err(format!("restic stopped reading: {err}"));
                }
                written += count as u64;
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
    let last = said.trim().lines().last().unwrap_or_default().to_string();
    match status {
        Ok(Ok(status)) if status.success() => {
            let _ = stdin.flush().await;
            Ok((written, stdin))
        }
        Ok(Ok(status)) => {
            let code = status.code().map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
            let text = if last.is_empty() {
                format!("the dump exited with {code}")
            } else {
                last
            };
            Err((DumpError::new("dump_failed", text), stdin))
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
    fn shell(script: &str) -> Command {
        Command {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("PATH".into(), DUMP_PATH.into()), ("PGPASSWORD".into(), "pw".into())],
        }
    }

    /// Without root nothing is tried: podman runs the user's own containers.
    #[test]
    fn podman_is_tried_as_root_only() {
        if !nix::unistd::getuid().is_root() {
            assert_eq!(podman_problem(), "");
        }
        assert_eq!(podman_problem(), podman_problem());
    }

    #[tokio::test]
    async fn feeds_restic() {
        // A dump that ends well: all of it, and the environment it was given only.
        let (stdin, read, _cat) = pipe();
        let (written, stdin) = feed(&shell("echo \"-- $PGPASSWORD ${RESTIC_PASSWORD:-none}\""), stdin)
            .await
            .unwrap();
        drop(stdin);
        assert_eq!(read.await.unwrap(), b"-- pw none\n");
        assert_eq!(written, 11);
        // A dump that fails after writing: its last line, and stdin left open.
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(
            &shell("echo part; echo 'FATAL: password authentication failed' >&2; exit 1"),
            stdin,
        )
        .await
        .unwrap_err();
        assert_eq!(err.text, "FATAL: password authentication failed");
        // A dump that warns more than is kept is not cut: all of it, and its last line.
        let (stdin, read, _cat) = pipe();
        let noisy = "i=0; while [ $i -lt 4000 ]; do echo \"WARNING: object $i has no owner, skipped\" >&2; i=$((i+1)); done";
        let (written, stdin) = feed(&shell(&format!("{noisy}; echo done")), stdin).await.unwrap();
        drop(stdin);
        assert_eq!((written, read.await.unwrap()), (5, b"done\n".to_vec()));
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell(&format!("{noisy}; echo 'FATAL: the end' >&2; exit 1")), stdin)
            .await
            .unwrap_err();
        assert_eq!(err.text, "FATAL: the end");
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell("exit 3"), stdin).await.unwrap_err();
        assert_eq!(err.text, "the dump exited with code 3");
        // A dump that writes all and never ends is stopped, and failed.
        let (stdin, _read, _cat) = pipe();
        let soon = Duration::from_secs(10);
        let ended = tokio::time::timeout(soon, feed(&shell("echo all; exec sleep 60 >&-"), stdin)).await;
        assert_eq!(ended.expect("not waited for").unwrap_err().0.text, "the dump did not end");
        // One that ended well, with something it started still there, is a dump.
        let (stdin, _read, _cat) = pipe();
        let ended = tokio::time::timeout(soon, feed(&shell("echo all; sleep 60 >&- & exit 0"), stdin)).await;
        assert_eq!(ended.expect("not waited for").unwrap().0, 4);
        let (stdin, _read, _cat) = pipe();
        let (err, _stdin) = feed(&shell("kill -9 $$"), stdin).await.unwrap_err();
        assert!(err.text.contains("a signal"), "{}", err.text);
        // A program that is not there.
        let (stdin, _read, _cat) = pipe();
        let missing = Command {
            program: "/nonexistent/pg_dump".into(),
            args: Vec::new(),
            env: Vec::new(),
        };
        assert!(feed(&missing, stdin).await.unwrap_err().0.text.contains("cannot run"));
        // restic stopped reading: the dump is stopped.
        let (stdin, read, mut cat) = pipe();
        cat.kill().await.unwrap();
        drop(read);
        let (err, _stdin) = feed(&shell("yes"), stdin).await.unwrap_err();
        assert!(err.text.contains("restic stopped reading"), "{}", err.text);
    }
}
