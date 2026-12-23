//! The commands against a core API that runs, on a fake engine.
use super::table::usage;
use super::*;
use crate::api::tests::Core;
use crate::consts::SOURCE_AUDIT;
use crate::store::tests::{local_storage, plan_on};
use std::os::unix::fs::PermissionsExt as _;

/// A core with a plan called Data that backs up data/ to a storage called disk, its repository
/// made, and the command line's socket served beside it.
struct Bench {
    /// The folder of all.
    dir: tempfile::TempDir,
    /// The core.
    core: Core,
    /// The commands' way to it.
    service: Service,
    /// The plan.
    plan: String,
    /// The storage.
    disk: String,
}

impl Bench {
    /// Build it.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::api::tests::start(dir.path(), None, false).await;
        std::fs::create_dir_all(dir.path().join("data/docs")).unwrap();
        std::fs::write(dir.path().join("data/docs/a.txt"), "hello").unwrap();
        let store = &core.parts.store;
        let disk = local_storage(store, dir.path(), "disk").await;
        let plan = plan_on(store, dir.path(), &disk, "main", json!({})).await.id;
        let service = Service {
            socket: dir.path().join(COMMAND_SOCKET),
            who: "root (sudo, anna)".into(),
        };
        let bench = Self {
            dir,
            core,
            service,
            plan,
            disk,
        };
        bench.serve(nix::unistd::getuid().as_raw());
        bench.init(&bench.plan).await;
        bench
    }

    /// Serve the commands' socket to a user.
    fn serve(&self, uid: u32) {
        let _ = std::fs::remove_file(&self.service.socket);
        let listener = tokio::net::UnixListener::bind(&self.service.socket).unwrap();
        let (router, _) = crate::api::command_router(std::sync::Arc::clone(&self.core.parts), uid);
        tokio::spawn(crate::api::serve(listener, router, self.core.stop.clone()));
    }

    /// Make a repository.
    async fn init(&self, repo: &str) {
        let config = self.core.parts.store.config();
        let target = self.core.parts.store.target(config.repo(repo).unwrap(), None).unwrap();
        let args = ["init".to_string()];
        let stop = CancellationToken::new();
        let made = self
            .core
            .parts
            .restic
            .run(&target, &args, None, None, None, false, &stop)
            .await;
        assert_eq!(made.unwrap().exit_code, 0);
    }

    /// Change the plan.
    async fn change(&self, changes: Value) {
        let store = &self.core.parts.store;
        let mut document = serde_json::to_value(store.config().plan(&self.plan).unwrap()).unwrap();
        document.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        store.save_plan(Some(&self.plan), &document).await.unwrap();
    }

    /// Write a hook.
    fn hook(&self, name: &str, text: &str) {
        let hooks = self.dir.path().join("hooks");
        std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(hooks.join(name), format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(hooks.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run a command: its exit code, what it printed and its errors.
    async fn run(&self, arguments: &[&str]) -> (u8, String, String) {
        self.run_until(arguments, &CancellationToken::new()).await
    }

    /// Run a command until stop, as Ctrl+C.
    async fn run_until(&self, arguments: &[&str], stop: &CancellationToken) -> (u8, String, String) {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&arguments, &self.service, &mut Console::new(&mut out, &mut err, false), stop).await;
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    /// Run a command that must go well: what it printed.
    async fn ok(&self, arguments: &[&str]) -> String {
        let (code, out, err) = self.run(arguments).await;
        assert_eq!(code, EXIT_OK, "{arguments:?}: {out}{err}");
        out
    }

    /// The JSON of a command that must go well.
    async fn json(&self, arguments: &[&str]) -> Value {
        serde_json::from_str(&self.ok(arguments).await).unwrap()
    }

    /// A path of the bench as text.
    fn path(&self, path: &str) -> String {
        self.dir.path().join(path).to_string_lossy().into_owned()
    }

    /// The lines of the audit log.
    fn audit(&self) -> Vec<String> {
        let lines = self.core.parts.logs.since(0).into_iter();
        lines.filter(|l| l.source == SOURCE_AUDIT).map(|l| l.text).collect()
    }
}

/// Read a command from its words.
fn asked(arguments: &[&str]) -> Result<Asked, String> {
    Asked::read(&arguments.iter().map(ToString::to_string).collect::<Vec<_>>())
}

#[test]
fn commands_are_read() {
    let read = asked(&["restore", "Data", "--snapshot", "abcd1234", "/a", "--to=new", "/b", "--json"]).unwrap();
    assert_eq!(read.words, ["Data", "/a", "/b"]);
    assert_eq!(read.choice(&SNAPSHOT), Some("abcd1234"));
    assert_eq!(read.choice(&TO), Some("new"));
    assert!(read.has(&JSON) && !read.has(&NO_WAIT));
    // After "--" everything is a word, and so is "-" alone; the last of an option twice counts.
    let read = asked(&["restore", "-", "--to", "one", "--to", "two", "--", "--json", "--"]).unwrap();
    assert_eq!(
        (read.words.as_slice(), read.choice(&TO)),
        (&["-", "--json", "--"].map(String::from)[..], Some("two"))
    );
    for (wrong, says) in [
        (&["bakcup", "Data"][..], "there is no command \"bakcup\""),
        (&["backup"], "usage: quickrest backup [--no-wait] [--json] PLAN"),
        (&["backup", "Data", "more"], "usage: quickrest backup"),
        (
            &["backup", "Data", "--snapshot", "x"],
            "quickrest backup has no option --snapshot",
        ),
        (&["backup", "Data", "-j"], "quickrest backup has no option -j"),
        (&["backup", "Data", "--json=yes"], "--json takes no value"),
        (&["restore", "Data", "/a", "--to"], "--to needs a value: FOLDER"),
        (&["restore", "Data"], "usage: quickrest restore"),
    ] {
        let told = asked(wrong).err().expect("refused");
        assert!(told.starts_with(says), "{wrong:?}: {told}");
    }
}

/// Every command is in the help, and has its own, whatever is written with it.
#[tokio::test]
async fn help_needs_no_service() {
    let service = Service {
        socket: "/nonexistent/cli.sock".into(),
        who: "root".into(),
    };
    let run = async |arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console::new(&mut out, &mut err, false);
        let code = super::run(&arguments, &service, &mut console, &CancellationToken::new()).await;
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let whole = run(&["--help"]).await;
    assert_eq!((whole.0, whole.2.as_str()), (EXIT_OK, ""));
    assert_eq!(run(&["help"]).await, whole);
    assert_eq!(run(&["-h"]).await, whole);
    for command in COMMANDS {
        assert!(whole.1.contains(&format!("\n  {}", command.name)), "{}", command.name);
        let (code, out, _) = run(&[command.name, "--help"]).await;
        assert_eq!(code, EXIT_OK);
        assert!(out.starts_with(&usage(command)), "{out}");
        assert_eq!(run(&["help", command.name]).await.1, out);
        for choice in command.choices {
            assert!(out.contains(choice.does), "{out}");
        }
    }
    // Those of main.rs: help never runs one, and one badly written says how it is written.
    let (code, out, _) = run(&["update", "--help"]).await;
    assert!(code == EXIT_OK && out.starts_with("usage: quickrest update\n"), "{out}");
    let (code, _, err) = run(&["config", "chek", "file"]).await;
    assert_eq!(code, EXIT_USAGE);
    assert!(
        err.contains("quickrest config check FILE") && err.contains("quickrest config export"),
        "{err}"
    );
    let (code, _, err) = run(&["backup"]).await;
    assert_eq!(
        (code, err.as_str()),
        (EXIT_USAGE, "usage: quickrest backup [--no-wait] [--json] PLAN\n")
    );
    let (code, out, err) = run(&["nothing"]).await;
    assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
    assert!(err.contains("quickrest --help lists them"), "{err}");
    // With no service there: what to do. A file called --help is not a question.
    let (code, _, err) = run(&["restore", "Data", "--", "--help"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("systemctl start quickrest"), "{err}");
}

/// A backup and its way back, by the commands alone.
#[tokio::test]
async fn a_backup_and_a_restore() {
    let bench = Bench::new().await;
    let out = bench.ok(&["status"]).await;
    assert!(out.contains("Data") && out.contains("No backup yet"), "{out}");
    assert!(out.contains("on testhost") && out.contains("only by hand"), "{out}");
    assert!(out.contains("Save the recovery kit"), "{out}");

    let out = bench.ok(&["backup", "data"]).await;
    assert!(out.starts_with("Backup #1 of Data: Success, in "), "{out}");
    assert!(out.contains("Files read:") && out.contains("5 B"), "{out}");
    let out = bench.ok(&["status"]).await;
    assert!(out.contains("Data  Success") && !out.contains("No backup yet"), "{out}");
    assert!(bench.ok(&["operations"]).await.contains("Backup"));
    let done = bench.json(&["operations", "Data", "--limit", "1", "--json"]).await;
    assert_eq!((done.as_array().unwrap().len(), &done[0]["status"]), (1, &json!("success")));
    let log = bench.ok(&["log", "#1"]).await;
    assert!(log.contains("Started by:") && log.contains("Manual"), "{log}");
    assert!(log.contains("Data added:"), "{log}");
    assert_eq!(bench.json(&["log", "1", "--json"]).await["kind"], "backup");

    let list = bench.json(&["snapshots", &bench.plan, "--json"]).await;
    let short: String = list[0]["id"].as_str().unwrap().chars().take(8).collect();
    let out = bench.ok(&["snapshots", "Data"]).await;
    assert!(out.starts_with("ID        MADE") && out.contains(&short), "{out}");
    let docs = bench.path("data/docs");
    assert!(bench.ok(&["ls", "Data", &bench.path("data")]).await.contains("docs/"));
    assert!(bench.ok(&["ls", "Data", &docs, "--snapshot", &short]).await.contains("a.txt"));
    let found = bench.ok(&["find", "Data", "a.t"]).await;
    assert!(found.contains(&short) && found.contains(&format!("{docs}/a.txt")), "{found}");
    assert_eq!(bench.ok(&["find", "Data", "nothing"]).await, "Nothing found.\n");
    let (code, _, err) = bench.run(&["ls", "Data", "/not/there"]).await;
    assert!(code == EXIT_FAILED && err.starts_with("quickrest: "), "{err}");

    // Into a folder of its own name, then into one named, by name and by path; never twice.
    let (code, out, err) = bench.run(&["restore", "Data", &docs]).await;
    assert_eq!(code, EXIT_OK, "{out}{err}");
    let into = err.trim().strip_prefix("Into ").unwrap();
    assert!(into.starts_with(&bench.path("restore/restore-data-")), "{into}");
    assert_eq!(std::fs::read_to_string(format!("{into}{docs}/a.txt")).unwrap(), "hello");
    for to in ["back".to_string(), bench.path("restore/again/")] {
        bench.ok(&["restore", "Data", &docs, "--to", &to, "--snapshot", &short]).await;
        let made = bench.dir.path().join("restore").join(to.trim_end_matches('/'));
        assert!(made.join(docs.trim_start_matches('/')).join("a.txt").exists());
        let (code, _, err) = bench.run(&["restore", "Data", &docs, "--to", &to]).await;
        assert_eq!(code, EXIT_FAILED, "{err}");
    }
    let (code, _, err) = bench.run(&["restore", "Data", &docs, "--to", &docs]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("RESTORE_ROOTS") && err.contains(&bench.path("restore")), "{err}");

    // The upkeep, and who asked, in the audit log.
    for command in ["check", "verify", "retention", "prune", "unlock"] {
        let done = bench.json(&[command, "Data", "--json"]).await;
        assert_eq!(done["status"], "success", "{command}: {done}");
    }
    let audit = bench.audit();
    let run = format!("POST /api/v1/plans/{}/run", bench.plan);
    assert!(
        audit
            .iter()
            .any(|l| l.contains(&run) && l.contains("root (sudo, anna)") && l.contains("the command line")),
        "{audit:?}"
    );
}

/// The exit code says how it went, and a failure why.
#[tokio::test]
async fn exit_codes() {
    let bench = Bench::new().await;
    bench.hook("fail.sh", "echo out of paper; exit 4");
    bench.change(json!({"hooks": {"before": "fail.sh"}})).await;
    let (code, out, err) = bench.run(&["backup", "Data"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(
        err.contains("Backup #1 of Data: Failed") && err.contains("out of paper"),
        "{err}"
    );
    assert!(err.contains("The whole log: quickrest log 1"), "{err}");
    let status = bench.ok(&["status"]).await;
    assert!(
        status.contains("To look at\n") && status.contains("Data: Failed ("),
        "{status}"
    );
    assert!(status.contains("quickrest log 1"), "{status}");
    let (code, out, _) = bench.run(&["backup", "Data", "--json"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["error_code"], "hook_failed");
    // A copy whose repository is not there: the backup is good, with a warning.
    let copy = json!([{"storage": bench.disk, "path": "copy"}]);
    bench.change(json!({"hooks": {}, "replicas": copy})).await;
    let (code, out, _) = bench.run(&["backup", "Data"]).await;
    assert_eq!(code, EXIT_WARNING, "{out}");
    assert!(out.contains("Warning") && out.contains("Copies:"), "{out}");
    // Its copy, by the storage's name or ID; another plan's or none is told.
    let copies = bench.json(&["plans", "--json"]).await;
    let copy = copies[0]["replicas"][0]["id"].as_str().unwrap().to_string();
    bench.init(&copy).await;
    bench.ok(&["backup", "Data"]).await;
    for name in ["DISK", &bench.disk, &copy] {
        let list = bench.json(&["snapshots", "Data", "--copy", name, "--json"]).await;
        assert!(!list.as_array().unwrap().is_empty(), "{name}");
    }
    let (code, _, err) = bench.run(&["snapshots", "Data", "--copy", "cloud"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("no copy on \"cloud\"") && err.contains(&copy), "{err}");
    let (code, _, err) = bench.run(&["backup", "Music"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(
        err.contains("there is no plan \"Music\"") && err.contains(&bench.plan),
        "{err}"
    );
    for (wrong, says) in [
        (&["operations", "--limit", "0"][..], "from 1 to 500"),
        (&["operations", "--limit", "many"], "from 1 to 500"),
        (&["log", "one"], "is not the number of an operation"),
        (&["cancel", "-1"], "has no option -1"),
    ] {
        let (code, _, err) = bench.run(wrong).await;
        assert_eq!(code, EXIT_USAGE, "{err}");
        assert!(err.contains(says), "{err}");
    }
    for (wrong, says) in [
        (["log", "99"], "there is no operation #99"),
        (["cancel", "99"], "does not run"),
    ] {
        let (code, _, err) = bench.run(&wrong).await;
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains(says), "{err}");
    }
    let storages = bench.ok(&["storages"]).await;
    assert!(storages.contains("disk") && storages.contains("Local folder"), "{storages}");
    let plans = bench.ok(&["plans"]).await;
    assert!(plans.contains(&bench.plan) && plans.contains("disk"), "{plans}");
}

/// Ctrl+C leaves the backup going, one that runs is not run again nor taken for the one asked,
/// and cancel stops it.
#[tokio::test]
async fn leaving_and_cancelling() {
    let bench = Bench::new().await;
    let hold = bench.path("hold");
    std::fs::write(&hold, "").unwrap();
    bench.hook("wait.sh", &format!("while [ -e '{hold}' ]; do sleep 0.05; done"));
    bench.change(json!({"hooks": {"before": "wait.sh"}})).await;
    let stop = CancellationToken::new();
    let left = async {
        while bench.core.parts.engine.active_count() == 0 {
            tokio::time::sleep(POLL).await;
        }
        let (code, _, err) = bench.run(&["backup", "Data"]).await;
        assert_eq!(code, EXIT_FAILED);
        assert!(
            err.contains("Already queued or running.") && err.contains("quickrest log 1"),
            "{err}"
        );
        let status = bench.ok(&["status"]).await;
        assert!(
            status.contains("Now\n") && status.contains("Backup #1 of Data: Before hook"),
            "{status}"
        );
        stop.cancel();
    };
    let ((code, out, err), ()) = tokio::join!(bench.run_until(&["backup", "Data"], &stop), left);
    assert_eq!((code, out.as_str()), (EXIT_LEFT, ""));
    assert!(err.contains("#1 goes on") && err.contains("quickrest cancel 1"), "{err}");
    assert_eq!(bench.core.parts.engine.active_count(), 1);
    assert_eq!(bench.ok(&["cancel", "1"]).await, "#1 is being stopped.\n");
    let names = Names { config: Value::Null };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, true);
    let op = follow(&bench.service, &mut console, &CancellationToken::new(), &names, 1).await;
    assert_eq!(op.ok().unwrap()["status"], "cancelled");
    // Queued and left: its number is told, and nothing is waited for.
    let out = bench.ok(&["backup", "Data", "--no-wait"]).await;
    assert!(
        out.contains("Backup #2 of Data is queued") && out.contains("quickrest log 2"),
        "{out}"
    );
    assert_eq!(bench.core.parts.engine.active_count(), 1);
    std::fs::remove_file(&hold).unwrap();
}

/// Ctrl+C says what goes on also while the service has not answered yet.
#[tokio::test]
async fn leaving_before_an_answer() {
    let dir = tempfile::tempdir().unwrap();
    let service = Service {
        socket: dir.path().join(COMMAND_SOCKET),
        who: "root".into(),
    };
    // It takes the connection, and says nothing.
    let silent = tokio::net::UnixListener::bind(&service.socket).unwrap();
    let stop = CancellationToken::new();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, false);
    let names = Names { config: Value::Null };
    let asked = async {
        let connection = silent.accept().await.unwrap();
        stop.cancel();
        connection
    };
    let (left, _connection) = tokio::join!(follow(&service, &mut console, &stop, &names, 7), asked);
    assert!(matches!(left, Err(Halt::Left)));
    let err = String::from_utf8(err).unwrap();
    assert!(err.contains("#7 goes on") && err.contains("quickrest cancel 7"), "{err}");
}

/// Whatever is written to it is lost, with an error of this kind.
struct Full(std::io::ErrorKind);

impl Write for Full {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An answer that could not be written is a failure, unless its reader left (head); a backup
/// that was made is one however its answer went.
#[tokio::test]
async fn an_answer_that_is_lost() {
    let bench = Bench::new().await;
    for (words, kind, code) in [
        (&["plans", "--json"][..], std::io::ErrorKind::StorageFull, EXIT_FAILED),
        (&["plans"], std::io::ErrorKind::BrokenPipe, EXIT_OK),
        (&["backup", "Data"], std::io::ErrorKind::StorageFull, EXIT_OK),
    ] {
        let arguments: Vec<String> = words.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Full(kind), Vec::new());
        let mut console = Console::new(&mut out, &mut err, false);
        let ended = run(&arguments, &bench.service, &mut console, &CancellationToken::new()).await;
        assert_eq!(ended, code, "{words:?}");
        let told = String::from_utf8(err).unwrap().contains("cannot write the answer");
        assert_eq!(told, kind == std::io::ErrorKind::StorageFull, "{words:?}");
    }
}

/// A wait goes on while the service restarts, and ends when it does not come back.
#[tokio::test]
async fn a_wait_outlives_a_restart() {
    let bench = Bench::new().await;
    bench.ok(&["backup", "Data"]).await;
    std::fs::remove_file(&bench.service.socket).unwrap();
    let back = async {
        tokio::time::sleep(LOST_FOR / 4).await;
        bench.serve(nix::unistd::getuid().as_raw());
    };
    let names = Names { config: Value::Null };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let stop = CancellationToken::new();
    let mut console = Console::new(&mut out, &mut err, true);
    let (op, ()) = tokio::join!(follow(&bench.service, &mut console, &stop, &names, 1), back);
    assert_eq!(op.ok().unwrap()["status"], "success");
    assert!(String::from_utf8(err).unwrap().contains("waiting for it"));
    std::fs::remove_file(&bench.service.socket).unwrap();
    let mut err = Vec::new();
    let mut console = Console::new(&mut out, &mut err, false);
    let Err(Halt::Failed(why)) = follow(&bench.service, &mut console, &stop, &names, 1).await else {
        panic!("it came back");
    };
    assert!(
        why.contains("systemctl start quickrest") && why.contains("quickrest log 1"),
        "{why}"
    );
}

/// Another user than the core's is refused, and so is what a command may not do.
#[tokio::test]
async fn only_the_cores_user_and_never_an_administrator() {
    let bench = Bench::new().await;
    let as_admin = [
        (crate::consts::HEADER_ROLES, "admin"),
        (crate::consts::HEADER_REAUTH, "1"),
        (crate::consts::HEADER_APPROVER, "bob"),
        (HEADER_USER, "eve"),
    ];
    let restore = json!({"snapshot": "latest", "paths": ["/a"], "into": "folder", "folder": bench.path("inplace/x")});
    for (method, path, body, code) in [
        ("POST", "/api/v1/key/reveal", "{}".to_string(), "reauth_required"),
        ("PUT", "/api/v1/settings", "{}".to_string(), "role_forbidden"),
        ("POST", "/api/v1/state/export", "{}".to_string(), "reauth_required"),
        (
            "DELETE",
            &format!("/api/v1/plans/{}", bench.plan),
            String::new(),
            "role_forbidden",
        ),
        (
            "POST",
            &format!("/api/v1/repos/{}/restore", bench.plan),
            restore.to_string(),
            "reauth_required",
        ),
    ] {
        let (status, _, answer) = crate::api::tests::call(&bench.service.socket, method, path, &as_admin, &body).await;
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!((status, &answer["error"]), (403, &json!(code)), "{method} {path}");
        // The gateway's socket believes the gateway: only the commands' one is held to this.
        if path.ends_with("/reveal") {
            let (status, ..) = crate::api::tests::call(&bench.core.socket, method, path, &as_admin, &body).await;
            assert_eq!(status, 200);
        }
    }
    bench.serve(nix::unistd::getuid().as_raw() + 1);
    let (code, _, err) = bench.run(&["status"]).await;
    assert_eq!(code, EXIT_FAILED, "{err}");
    assert_eq!(bench.core.parts.engine.active_count(), 0);
}

/// The name of a file never acts on the terminal, and is whole in the JSON.
#[tokio::test]
async fn hostile_names_do_nothing() {
    let bench = Bench::new().await;
    let name = "a\u{1b}]0;owned\u{7}\u{1b}[2J\n\u{202e}fdp.\u{9b}exe";
    std::fs::write(bench.dir.path().join("data/docs").join(name), "x").unwrap();
    bench.ok(&["backup", "Data"]).await;
    let docs = bench.path("data/docs");
    let harmful = |c: char| (c.is_control() && c != '\n') || c == '\u{202e}';
    for command in [&["ls", "Data", &docs][..], &["find", "Data", "owned"]] {
        let out = bench.ok(command).await;
        assert!(!out.contains(harmful), "{out:?}");
        assert!(
            out.contains("a\\u{1b}]0;owned\\u{7}") && out.contains("\\n\\u{202e}fdp"),
            "{out}"
        );
    }
    let out = bench.ok(&["ls", "Data", &docs, "--json"]).await;
    assert!(!out.contains(harmful), "{out:?}");
    let listed: Value = serde_json::from_str(&out).unwrap();
    assert!(
        listed["entries"].as_array().unwrap().iter().any(|e| e["name"] == name),
        "{listed}"
    );
    // Nor when it is typed, or a plan is not found.
    let (_, _, err) = bench.run(&["ls", "Data", &format!("/{name}")]).await;
    assert!(!err.contains(harmful), "{err:?}");
    let (_, _, err) = bench.run(&["backup", name]).await;
    assert!(!err.contains(harmful), "{err:?}");
}

#[test]
fn plans_are_found_by_name() {
    let names = Names {
        config: json!({"plans": [
            {"id": "aaaa1111", "name": "Docs"},
            {"id": "bbbb2222", "name": "docs"},
            {"id": "cccc3333", "name": "Été"},
            {"id": "dddd4444", "name": "aaaa1111"},
            {"id": "eeee5555", "name": "Twice"},
            {"id": "ffff6666", "name": "Twice"},
        ]}),
    };
    let find = |word: &str| names.find("plans", word).map_err(|found| found.len());
    assert_eq!(find("Docs"), Ok("aaaa1111".into()));
    assert_eq!(find("docs"), Ok("bbbb2222".into()));
    assert_eq!(find("DOCS"), Err(2));
    assert_eq!(find("été"), Ok("cccc3333".into()));
    assert_eq!(find("aaaa1111"), Ok("aaaa1111".into()), "an ID is an ID first");
    assert_eq!(find("Twice"), Err(2));
    assert_eq!(find("doc"), Err(0));
    let Err(Halt::Failed(why)) = plan(&names, "Twice") else {
        panic!("found");
    };
    assert!(
        why.contains("use its ID") && why.contains("eeee5555") && why.contains("ffff6666"),
        "{why}"
    );
}

/// The words of the answers: the page's, with their values.
#[test]
fn answers_in_words() {
    let told = show::error_text(&json!({"error": "invalid", "problems": [
        {"field": "path", "code": "path_invalid", "params": {}},
        {"field": "", "code": "restic_failed", "params": {"text": "Fatal: no"}},
    ]}));
    assert!(told.contains("path: ") && told.contains(" (Fatal: no)"), "{told}");
    let told = show::error_text(&json!({"error": "repo_locked", "problems": [{"field": "", "code": "repo_locked"}]}));
    assert_eq!(told.matches("locked by another run").count(), 1, "{told}");
    assert!(told.ends_with("quickrest unlock PLAN"), "{told}");
    assert_eq!(show::error_text(&Value::Null), "Something went wrong.");
    let names = Names {
        config: json!({"plans": [{"id": "p", "name": "Photos of a very long summer by the sea, with friends"}]}),
    };
    let op = json!({"id": 7, "kind": "backup", "plan": "p", "status": "running", "progress": {
        "phase": "backup", "percent_done": 0.456, "bytes_done": 1536, "total_bytes": 3_221_225_472_u64, "seconds_remaining": 3700}});
    let line = show::progress(&op, &names);
    assert!(line.chars().count() <= 78 && line.ends_with("..."), "{line}");
    let line = show::progress(&op, &Names { config: Value::Null });
    assert_eq!(line, "Backup #7 of p: Backing up, 46%, 1.5 KiB of 3 GiB, 1h 1m left");
    let name = show::restore_name("Été à la mer / 2026 with a name that goes on");
    assert!(
        name.starts_with("restore-t-la-mer-2026-with-a-n") && crate::paths::restore_name(&name),
        "{name}"
    );
    assert!(crate::paths::restore_name(&show::restore_name("東京")));
}

/// A wait shows how it goes only where somebody looks, and leaves no line behind.
#[test]
fn the_line_of_a_wait() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, true);
    console.progress("half \u{1b}[2J");
    console.say("done\n");
    console.complain("no");
    assert_eq!(out, b"done\n");
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "\r\x1b[Khalf \\u{1b}[2J\r\x1b[Kquickrest: no\n"
    );
    let mut err = Vec::new();
    Console::new(&mut out, &mut err, false).progress("half");
    assert!(err.is_empty());
}

/// Typed alone in a terminal it says what it does; started in any other way it is the service.
#[test]
fn typed_alone_or_started() {
    let dir = tempfile::tempdir().unwrap();
    let env = |name: &str| -> Env { std::iter::once((name.to_string(), "x".to_string())).collect() };
    let none = dir.path().join("config");
    assert!(typed_alone(&env("HOME"), true, &none));
    assert!(!typed_alone(&env("HOME"), false, &none));
    assert!(!typed_alone(&env("CONFIG_DIR"), true, &none));
    assert!(!typed_alone(&env("INVOCATION_ID"), true, &none));
    assert!(!typed_alone(&env("HOME"), true, dir.path()));
}

#[test]
fn where_the_service_is() {
    let env = |pairs: &[(&str, &str)]| -> Env { pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect() };
    let service = Service::of(&env(&[("CONFIG_DIR", "/srv/qr"), ("SUDO_USER", "anna")]));
    assert_eq!(service.socket, Path::new("/srv/qr/cli.sock"));
    assert!(
        service.who.ends_with(" (sudo, anna)") || service.who == "anna",
        "{}",
        service.who
    );
    assert!(!who(&env(&[])).is_empty());
}

/// One of something is told as one, here and in the page.
#[test]
fn one_is_not_many() {
    let one = |key: &str| {
        let time = [("count", "1".into()), ("time", "noon".into()), ("delay", "a day".into())];
        text(key, &time)
    };
    for key in [
        "deletions.banner",
        "deletions.kept",
        "snapshot.forget_delayed",
        "snapshot.forget_text_delayed",
    ] {
        assert!(one(key).contains("ne snapshot") && !one(key).contains('{'), "{}", one(key));
    }
}
