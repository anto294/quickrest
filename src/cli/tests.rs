//! The commands against a core API that runs, on a fake engine.
use super::table::usage;
use super::*;
use crate::api::tests::Core;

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
        Self::with(None).await
    }

    /// Build it with the configuration as code in a file of its folder.
    async fn with(declared: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let declared = declared.map(|name| dir.path().join(name));
        let core = crate::api::tests::start_with(dir.path(), None, false, declared).await;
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

    /// Write a file of configuration as code, that its owner alone reads or, with open, everyone.
    fn configuration(&self, name: &str, text: &str, open: bool) -> String {
        let file = self.dir.path().join(name);
        std::fs::write(&file, format!("version: 1\n{text}")).unwrap();
        let mode = if open { 0o644 } else { 0o600 };
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        file.to_string_lossy().into_owned()
    }

    /// Write a hook.
    fn hook(&self, name: &str, text: &str) {
        let hooks = self.dir.path().join("hooks");
        std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::procs::tests::program(&hooks.join(name), &format!("#!/bin/sh\n{text}\n"));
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

/// A plan is paused and let run again, and nothing else of it changes.
#[tokio::test]
async fn a_plan_paused_and_resumed() {
    let bench = Bench::new().await;
    bench.change(json!({"schedule": "0 3 * * *"})).await;
    let plan = || bench.core.parts.store.config().plan(&bench.plan).unwrap().clone();
    let before = plan();
    let waits = "Its schedule does not run until quickrest resume.\n";
    assert_eq!(bench.ok(&["pause", "Data"]).await, format!("Data paused. {waits}"));
    assert_eq!(
        plan(),
        crate::config::Plan {
            enabled: false,
            ..before.clone()
        }
    );
    let written = std::fs::read_to_string(bench.path("config.json")).unwrap();
    assert!(written.contains("\"enabled\": false"), "kept for the next start: {written}");
    assert_eq!(
        bench.ok(&["pause", &bench.plan]).await,
        format!("Data is paused already. {waits}")
    );
    assert!(bench.ok(&["plans"]).await.contains("Paused"));
    let next = async || bench.json(&["status", "--json"]).await["plans"][0]["next"].clone();
    assert_eq!(next().await, Value::Null);

    let resumed = bench.ok(&["resume", "data"]).await;
    assert!(
        resumed.starts_with("Data resumed. Its next backup: 2") && resumed.ends_with(" 03:00.\n"),
        "{resumed}"
    );
    assert_eq!(plan(), before);
    assert!(next().await.as_f64().unwrap() > crate::history::now());
    let answer = bench.json(&["resume", "Data", "--json"]).await;
    assert_eq!(
        (&answer["changed"], &answer["plan"]["enabled"]),
        (&json!(false), &json!(true))
    );
    assert!(answer["next"].as_f64().unwrap() > crate::history::now());
    assert!(bench.ok(&["resume", "Data"]).await.starts_with("Data was not paused. "));

    bench.change(json!({"schedule": ""})).await;
    assert_eq!(
        bench.ok(&["pause", "Data"]).await,
        "Data paused. It has no schedule: it runs only when started.\n"
    );
    let (code, _, err) = bench.run(&["pause", "Other"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("there is no plan \"Other\""), "{err}");
    // Who did it is in the audit log.
    let line = format!(
        "POST /api/v1/plans/{}/pause by \"root (sudo, anna)\" from \"the command line\": 200",
        bench.plan
    );
    let audit = bench.core.parts.logs.since(0);
    assert!(
        audit.iter().any(|l| l.source == SOURCE_AUDIT && l.text.contains(&line)),
        "{line}"
    );
}

/// A file of configuration as code that the service does not name is applied once: all of it or
/// nothing, and nothing in it becomes the file's own.
#[tokio::test]
async fn a_configuration_applied_once() {
    let bench = Bench::new().await;
    let data = bench.path("data");
    let plans = |schedule: &str| {
        format!(
            "plans:\n  - name: Docs\n    storage: disk\n    path: docs\n    paths: [{data}]\n    schedule: \"{schedule}\"\n"
        )
    };
    let docs = || {
        let config = bench.core.parts.store.config();
        config.plans.iter().find(|p| p.name == "Docs").map(|p| p.schedule.clone())
    };
    let (code, out, err) = bench.run(&["config", "apply"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(err.contains("CONFIG_AS_CODE names no file"), "{err}");
    let (code, _, err) = bench.run(&["config", "apply", "a", "b"]).await;
    assert_eq!(
        (code, err.as_str()),
        (EXIT_USAGE, "usage: quickrest config apply [--json] [FILE]\n")
    );

    let file = bench.configuration("conf.yaml", &plans("0 3 * * *"), true);
    let out = bench.ok(&["config", "apply", &file]).await;
    assert!(
        out.starts_with("+ plan Docs") && out.ends_with("conf.yaml is applied.\n"),
        "{out}"
    );
    assert_eq!(docs().as_deref(), Some("0 3 * * *"));
    assert!(
        bench
            .ok(&["config", "apply", &file])
            .await
            .ends_with("is in force already: nothing changed.\n")
    );
    // It is still the page's to change.
    assert_eq!(bench.core.parts.declared.status(), Value::Null);
    bench.ok(&["pause", "Docs"]).await;

    // One thing wrong: nothing is applied, and what would have changed is not told as done.
    bench.configuration("conf.yaml", &format!("colour: blue\n{}", plans("0 4 * * *")), true);
    let (code, out, err) = bench.run(&["config", "apply", &file]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(
        err.contains("was refused: nothing in it was applied.\ncolour: not a part of the file"),
        "{err}"
    );
    assert_eq!(docs().as_deref(), Some("0 3 * * *"));

    // A secret written in it asks for a file that nobody else reads.
    let secret = format!(
        "settings:\n  notify_url: https://ntfy.example/backups\n{}",
        plans("0 4 * * *")
    );
    bench.configuration("conf.yaml", &secret, true);
    let (code, _, err) = bench.run(&["config", "apply", &file]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("may be read by others"), "{err}");
    assert_eq!(bench.core.parts.store.vault().notify_url(), "");
    bench.configuration("conf.yaml", &secret, false);
    let status = bench.json(&["config", "apply", &file, "--json"]).await;
    assert_eq!(status["state"], "applied", "{status}");
    assert!(!status.to_string().contains("ntfy.example"), "a secret is not told: {status}");
    assert_eq!(bench.core.parts.store.vault().notify_url(), "https://ntfy.example/backups");

    // Larger than any request of the page may be.
    let excludes: String = (0..400)
        .map(|n| format!("      - /{n:0>900}\n"))
        .fold(String::new(), |all, one| all + &one);
    let large = format!("{}    excludes:\n{excludes}", plans("0 4 * * *"));
    assert!(large.len() > crate::api::MAX_BODY);
    bench.configuration("conf.yaml", &large, true);
    bench.ok(&["config", "apply", &file]).await;

    // The exit code is the same in JSON.
    let nowhere = "storages:\n  - name: New\n    kind: local\n    location: /nowhere/at/all\n";
    bench.configuration("conf.yaml", nowhere, true);
    let (code, out, _) = bench.run(&["config", "apply", "--json", &file]).await;
    assert_eq!(code, EXIT_FAILED);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["state"], "refused", "{out}");
    let (code, _, err) = bench.run(&["config", "apply", &bench.path("none.yaml")]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("none.yaml"), "{err}");
}

/// What a file sets up and cannot be used now is applied, and told at once as the page tells it.
#[tokio::test]
async fn a_configuration_whose_storage_does_not_answer() {
    let bench = Bench::new().await;
    // A port that refuses; and a restic that goes on trying it.
    let port = tokio::net::TcpSocket::new_v4().unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = port.local_addr().unwrap();
    std::fs::write(bench.path("cat-slow"), "40").unwrap();
    let storage = |name: &str| format!("storages:\n  - name: {name}\n    kind: rest\n    location: http://{address}/\n");
    let plan = format!(
        "plans:\n  - name: Far\n    storage: Off\n    path: far\n    paths: [{}]\n",
        bench.path("data")
    );
    let refused = text("error.storage_refused", &[("address", address.to_string())]);

    let file = bench.configuration("conf.yaml", &format!("{}{plan}", storage("Off")), true);
    let (code, out, err) = bench.run(&["config", "apply", &file]).await;
    assert_eq!((code, err.as_str()), (EXIT_WARNING, ""), "{out}");
    let expected = format!(
        "+ storage Off (rest)\n+ plan Far\n! Off: {refused}\n! Far: {refused}\n\
         Once a plan's storage can be used, this makes its repository: quickrest test PLAN --create\n\
         {file} is applied.\n"
    );
    assert_eq!(out, expected);
    // It is in force: applied again, there is nothing to do nor to tell.
    let again = bench.json(&["config", "apply", &file, "--json"]).await;
    assert_eq!((&again["state"], &again["failing"]), (&json!("unchanged"), &json!([])));

    bench.configuration("conf.yaml", &storage("Another"), true);
    let (code, out, _) = bench.run(&["config", "apply", &file, "--json"]).await;
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((code, &status["state"]), (EXIT_WARNING, &json!("applied")), "{out}");
    let failing = &status["failing"][0];
    assert_eq!(
        (&failing["kind"], &failing["name"]),
        (&json!("storage"), &json!("Another")),
        "{out}"
    );
    assert_eq!(failing["tested"]["code"], "storage_refused", "{out}");
    assert!(!show::declared_failing(&status).contains("--create"), "no repository to make");
}

/// A file is checked by the service, which knows what a command does not: the secrets it has and
/// the folders it may read. Nothing is applied, nor told in the log as if it were.
#[tokio::test]
async fn a_configuration_checked_by_the_service() {
    let bench = Bench::new().await;
    let check = async |text: &str, open: bool| {
        let file = PathBuf::from(bench.configuration("conf.yaml", text, open));
        let document = crate::declared::read_file(&file).unwrap();
        config_check(&bench.service, &file, &document).await.unwrap()
    };
    let none: [&str; 0] = [];
    let url = "settings:\n  notify_url: https://ntfy.example/backups\n";
    let (changes, problems) = check(url, false).await;
    assert_eq!(
        (changes, problems),
        (vec!["~ settings: notify_url: changed".to_string()], vec![])
    );
    assert_eq!(bench.core.parts.store.vault().notify_url(), "");
    let told = bench.core.parts.logs.since(0);
    assert!(!told.iter().any(|l| l.text.contains("Configuration as code")), "{told:?}");
    let (_, problems) = check(url, true).await;
    assert!(
        problems.len() == 1 && problems[0].contains("may be read by others"),
        "{problems:?}"
    );
    bench.configuration("conf.yaml", url, false);
    bench.ok(&["config", "apply", &bench.path("conf.yaml")]).await;
    let (changes, problems) = check(url, false).await;
    assert_eq!(
        (changes.as_slice(), problems.as_slice()),
        (&none.map(String::from)[..], &none.map(String::from)[..])
    );
    let outside = "plans:\n  - name: Docs\n    storage: disk\n    path: docs\n    paths: [/not/allowed]\n";
    let (_, problems) = check(outside, true).await;
    assert!(
        problems.len() == 1 && problems[0].contains("plans[Docs].paths"),
        "{problems:?}"
    );
    // How the service calls each.
    let declared = &bench.core.parts.declared;
    let state = |text: &str| {
        let document = crate::declared::parse(&format!("version: 1\n{text}")).unwrap();
        declared.check(&bench.core.parts, "x", &document, None)["state"].clone()
    };
    let named = |name: &str| format!("settings:\n  instance_name: {name}\n");
    assert_eq!(state(&named("Office")), "changes");
    assert_eq!(state("settings:\n  notify_on: failure\n"), "unchanged");
    assert_eq!(state(outside), "refused");
    // No service, or one of a version before: main.rs checks the file by itself.
    let nobody = Service {
        socket: "/nonexistent/cli.sock".into(),
        who: "root".into(),
    };
    assert!(config_check(&nobody, Path::new("x"), &json!({})).await.is_none());
}

/// The file the service takes its configuration from is read by the service, named or not; and
/// no other one is applied over it.
#[tokio::test]
async fn the_services_configuration_applied_now() {
    let bench = Bench::with(Some("own.yaml")).await;
    let text = |name: &str| format!("settings:\n  instance_name: {name}\n");
    let name = || bench.core.parts.store.config().settings.instance_name.clone();
    let (code, _, err) = bench.run(&["config", "apply"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("own.yaml is missing"), "{err}");
    let own = bench.configuration("own.yaml", &text("One"), true);
    assert!(bench.ok(&["config", "apply"]).await.ends_with("own.yaml is applied.\n"));
    assert_eq!(name(), "One");
    // Named by another way there: the same file.
    bench.configuration("own.yaml", &text("Two"), true);
    std::os::unix::fs::symlink(&own, bench.path("link.yaml")).unwrap();
    bench.ok(&["config", "apply", &bench.path("link.yaml")]).await;
    assert_eq!(name(), "Two");
    let status = bench.core.parts.declared.status();
    assert_eq!((&status["state"], &status["why"]), (&json!("applied"), &json!("command")));
    // What it names is its own from the moment it starts being applied, however long that takes;
    // and who asked for it may leave: the service goes on with it.
    std::fs::write(bench.path("cat-slow"), "1").unwrap();
    let data = bench.path("data");
    let plans = format!("plans:\n  - name: Docs\n    storage: disk\n    path: docs\n    paths: [{data}]\n");
    bench.configuration("own.yaml", &format!("{}{plans}", text("Two")), true);
    let declared = &bench.core.parts.declared;
    let stop = CancellationToken::new();
    let goes_on = async {
        while declared.status()["state"] != "applying" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(declared.names("plans", "Docs"));
        stop.cancel();
        while declared.status()["state"] == "applying" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let asked = bench.run_until(&["config", "apply"], &stop);
    let (left, ()) = tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(asked, goes_on) })
        .await
        .expect("it is applied to the end");
    assert_eq!((left.0, left.1.as_str()), (EXIT_LEFT, ""));
    assert!(left.2.contains("The service goes on with it"), "{}", left.2);
    let status = declared.status();
    assert_eq!(status["state"], "applied", "{status}");
    assert!(bench.core.parts.store.config().plans.iter().any(|p| p.name == "Docs"));
    let other = bench.configuration("other.yaml", &text("Three"), true);
    let (code, _, err) = bench.run(&["config", "apply", &other]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains(&format!("The configuration comes from {own}")), "{err}");
    assert_eq!(name(), "Two");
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
        ("POST", "/api/v1/plans", "{}".to_string(), "role_forbidden"),
        (
            "POST",
            &format!("/api/v1/plans/{}/command", bench.plan),
            "{}".to_string(),
            "role_forbidden",
        ),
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

/// Where a test reads what a command prints while it goes on.
#[derive(Clone, Default)]
struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Shared {
    /// What was printed so far.
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The service's log: its last lines, of one source, and those that come, until somebody stops.
#[tokio::test]
async fn the_log_of_the_service() {
    let bench = Bench::new().await;
    let logs = &bench.core.parts.logs;
    logs.add(SOURCE_AUDIT, "one changed");
    logs.add(SOURCE_RESTIC, "two \u{1b}[2J");
    logs.add(SOURCE_AUDIT, "three changed");
    let out = bench.ok(&["log"]).await;
    assert!(out.contains(" [audit] one changed\n"), "{out}");
    assert!(
        out.contains(" [restic] two \\u{1b}[2J\n") && !out.contains('\u{1b}'),
        "{out:?}"
    );
    // The last ones of a source: counted after the others are left out.
    let out = bench.ok(&["log", "--source", "audit", "--lines", "1"]).await;
    assert!(out.ends_with(" [audit] three changed\n") && out.lines().count() == 1, "{out}");
    let lines = bench.json(&["log", "--source=restic", "--json"]).await;
    assert_eq!(lines[0]["text"], "two \\u{1b}[2J");
    for (wrong, says) in [
        (&["log", "--source", "sudo"][..], "--source is one of: quickrest, scheduler"),
        (&["log", "--lines", "2001"], "--lines is a number from 1 to 2000"),
        (&["log", "1", "--follow"], "--follow is for the service's log"),
        (&["log", "1", "--source", "audit"], "--source is for the service's log"),
        (&["log", "--follow", "--json"], "--follow goes without --json"),
    ] {
        let (code, out, err) = bench.run(wrong).await;
        assert_eq!((code, out.as_str()), (EXIT_USAGE, ""), "{wrong:?}");
        assert!(err.contains(says), "{err}");
    }
    // Every source a line may have can be asked for, and is in the help.
    for source in LOG_SOURCES {
        assert!(SOURCE.does.contains(source), "{source}");
    }

    let arguments = ["log", "--follow", "--lines", "1", "--source", "audit"].map(String::from);
    let (shown, stop) = (Shared::default(), CancellationToken::new());
    let (mut out, mut err) = (shown.clone(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, true);
    let feed = async {
        let seen = async |text: &str| {
            while !shown.text().contains(text) {
                tokio::time::sleep(POLL).await;
            }
        };
        seen("three changed").await;
        logs.add(SOURCE_RESTIC, "not asked for");
        logs.add(SOURCE_AUDIT, "four changed");
        seen("four changed").await;
        // The service starts again: the lines after it are not missed.
        std::fs::remove_file(&bench.service.socket).unwrap();
        tokio::time::sleep(LOST_FOR / 4).await;
        logs.add(SOURCE_AUDIT, "five changed");
        bench.serve(nix::unistd::getuid().as_raw());
        seen("five changed").await;
        stop.cancel();
    };
    let (code, ()) = tokio::join!(run(&arguments, &bench.service, &mut console, &stop), feed);
    assert_eq!(code, EXIT_LEFT);
    let shown = shown.text();
    assert_eq!(shown.lines().count(), 3, "{shown}");
    assert_eq!(shown.matches("four changed").count(), 1, "{shown}");
    assert!(String::from_utf8(err).unwrap().contains("waiting for it"));
    // Nobody reads any more: it ends by itself.
    let (mut out, mut err) = (Full(std::io::ErrorKind::BrokenPipe), Vec::new());
    let mut console = Console::new(&mut out, &mut err, false);
    let stop = CancellationToken::new();
    let left = run(&arguments, &bench.service, &mut console, &stop);
    assert_eq!(tokio::time::timeout(LOST_FOR * 5, left).await, Ok(EXIT_OK));
}

/// What is scheduled, how the objectives are kept, and the health of the install.
#[tokio::test]
async fn calendar_report_and_system() {
    let bench = Bench::new().await;
    let store = &bench.core.parts.store;
    bench.change(json!({"verify_schedule": ""})).await;
    let out = bench.ok(&["calendar"]).await;
    assert_eq!(out, "Nothing is scheduled in 7 days.\n");
    let out = bench.ok(&["report"]).await;
    assert!(out.contains("No objective") && out.contains("Never so far"), "{out}");
    bench
        .change(json!({"schedule": "30 3 * * *", "check_schedule": "0 5 1 * *", "rpo_hours": 48}))
        .await;
    let other = json!({"schedule": "0 4 * * *", "name": "Music"});
    let other = plan_on(store, bench.dir.path(), &bench.disk, "music", other).await;
    let runs = bench.json(&["calendar", "--days", "2", "--json"]).await;
    let of = |plan: &str| {
        let runs = runs["runs"].as_array().unwrap().iter();
        runs.filter(|run| run["plan"] == plan && run["kind"] == "backup").count()
    };
    assert_eq!((of(&bench.plan), of(&other.id)), (2, 2), "{runs}");
    let out = bench.ok(&["calendar", "Data", "--days=62"]).await;
    assert!(out.starts_with("WHEN") && out.contains(" 03:30  Backup  Data\n"), "{out}");
    assert!(out.contains(" 05:00  Check   Data\n") && !out.contains("04:00"), "{out}");
    let (code, _, err) = bench.run(&["calendar", "Films"]).await;
    assert!(code == EXIT_FAILED && err.contains("there is no plan \"Films\""), "{err}");

    bench.ok(&["backup", "Data"]).await;
    let out = bench.ok(&["report", "--days", "7"]).await;
    assert!(out.starts_with("Compliance over the last 7 days\n"), "{out}");
    assert!(out.contains("\nData\n") && out.contains("2 days (Met)"), "{out}");
    let line = |name: &str| {
        let all = out.lines().filter(|l| l.trim_start().starts_with(name));
        all.map(|l| l.split_once(':').unwrap().1.trim().to_string())
            .collect::<Vec<_>>()
    };
    // The whole's first where it has one, then the plan's, then the other's.
    assert_eq!(line("Backups:"), ["1", "Never so far"], "{out}");
    assert_eq!(line("Copies:")[0], "1 copy, none off this machine", "{out}");
    assert_eq!(line("Retention:")[0], "7 daily, 4 weekly, 12 monthly", "{out}");
    assert_eq!(bench.json(&["report", "--json"]).await["days"], 30);

    let out = bench.ok(&["system"]).await;
    assert!(out.starts_with("QuickRest ") && out.contains(" on testhost\n"), "{out}");
    assert!(out.contains("Restic:") && out.contains("FREE"), "{out}");
    assert!(out.contains(&bench.path("restore")) && out.contains("To look at\n"), "{out}");
    assert_eq!(bench.json(&["system", "--json"]).await["host"], "testhost");
    for (wrong, says) in [
        (&["calendar", "--days", "63"][..], "from 1 to 62"),
        (&["report", "--days", "366"], "from 1 to 365"),
        (&["report", "--days", "0"], "from 1 to 365"),
    ] {
        let (code, _, err) = bench.run(wrong).await;
        assert!(code == EXIT_USAGE && err.contains(says), "{err}");
    }
}

/// Two snapshots compared, the newest pinned, and the repository measured.
#[tokio::test]
async fn snapshots_compared_pinned_and_measured() {
    let bench = Bench::new().await;
    let docs = bench.dir.path().join("data/docs");
    let (code, _, err) = bench.run(&["diff", "Data"]).await;
    assert!(code == EXIT_FAILED && err.contains("there is no snapshot"), "{err}");
    bench.ok(&["backup", "Data"]).await;
    let (code, _, err) = bench.run(&["diff", "Data"]).await;
    assert!(code == EXIT_FAILED && err.contains("only one snapshot"), "{err}");
    std::fs::write(docs.join("a.txt"), "hello again").unwrap();
    std::fs::write(docs.join("b\u{1b}[2J.txt"), "x").unwrap();
    bench.ok(&["backup", "Data"]).await;
    std::fs::remove_file(docs.join("a.txt")).unwrap();
    bench.ok(&["backup", "Data"]).await;
    let list = bench.json(&["snapshots", "Data", "--json"]).await;
    let id = |at: usize| list[at]["id"].as_str().unwrap()[..8].to_string();
    // The last backup alone, then from the first to the newest, then to another.
    let gone = format!("  -  {}/a.txt\n", docs.display());
    let out = bench.ok(&["diff", "Data"]).await;
    assert!(out.starts_with(&format!("Changes from {} (", id(1))), "{out}");
    assert!(out.contains(&format!("to {} (", id(0))) && out.contains(&gone), "{out}");
    assert!(
        out.ends_with("0 new files, 0 changed, 1 removed, 0 B added to the snapshot\n"),
        "{out}"
    );
    let out = bench.ok(&["diff", "Data", &id(2)]).await;
    assert!(
        out.contains(&gone) && out.contains("/b\\u{1b}[2J.txt") && !out.contains('\u{1b}'),
        "{out:?}"
    );
    let out = bench.ok(&["diff", "Data", &id(2), &id(1)]).await;
    assert!(
        out.contains("  M  ") && out.contains("  +  ") && !out.contains("  -  "),
        "{out}"
    );
    let same = bench.ok(&["diff", "Data", "latest", "latest"]).await;
    assert!(same.ends_with("Nothing changed between these two snapshots.\n"), "{same}");
    let changes = bench.json(&["diff", "Data", &id(2), "--json"]).await;
    assert_eq!(changes["changes"].as_array().unwrap().len(), 2, "{changes}");
    let (code, _, err) = bench.run(&["diff", "Data", "yesterday"]).await;
    assert!(code == EXIT_FAILED && err.contains("Not a valid snapshot."), "{err}");

    let out = bench.ok(&["pin", "Data", &id(1)]).await;
    assert!(out.starts_with("Snapshot pinned or unpinned #4 of Data: Success"), "{out}");
    assert_eq!(bench.ok(&["snapshots", "Data"]).await.matches("  pinned\n").count(), 1);
    assert!(bench.audit().iter().any(|l| l.contains("pinned by \"root (sudo, anna)\"")));
    let (code, _, err) = bench.run(&["pin", "Data", "latest"]).await;
    assert!(code == EXIT_FAILED && err.contains("Not a valid snapshot."), "{err}");
    let unpin = format!("/api/v1/repos/{}/snapshots/unpin", bench.plan);
    let body = json!({"snapshot": id(1)}).to_string();
    let (status, ..) = crate::api::tests::call(&bench.service.socket, "POST", &unpin, &[], &body).await;
    assert_eq!(status, 403);

    let out = bench.ok(&["size", "Data"]).await;
    assert!(
        // Not how many snapshots: QuickRest's own, of its settings, is counted there too.
        out.contains("Size #5 of Data: Success") && out.contains("Total size:") && !out.contains("count"),
        "{out}"
    );
}

/// A file as it is, byte by byte; never on a terminal, and never half of one taken for whole.
#[tokio::test]
async fn a_file_to_standard_output() {
    let bench = Bench::new().await;
    let content: Vec<u8> = (0..=255_u8).cycle().take(300_000).collect();
    std::fs::write(bench.dir.path().join("data/docs/raw.bin"), &content).unwrap();
    bench.ok(&["backup", "Data"]).await;
    let raw = bench.path("data/docs/raw.bin");
    let cat = async |words: &[&str], out: &mut (dyn Write + Send), screen: bool| {
        let arguments: Vec<String> = words.iter().map(ToString::to_string).collect();
        let mut err = Vec::new();
        let mut console = Console::new(out, &mut err, false).on_screen(screen);
        let code = run(&arguments, &bench.service, &mut console, &CancellationToken::new()).await;
        (code, String::from_utf8(err).unwrap())
    };
    let mut out = Vec::new();
    assert_eq!(cat(&["cat", "Data", &raw], &mut out, false).await, (EXIT_OK, String::new()));
    assert!(out == content);
    // What is taken out of a backup is in the audit log, with the person who gave the command.
    let taken =
        format!("Download from the newest snapshot of Data by \"root (sudo, anna)\" from \"the command line\": {raw:?}");
    assert!(bench.audit().contains(&taken), "{:?}", bench.audit());
    let mut out = Vec::new();
    let (code, err) = cat(&["cat", "Data", &raw], &mut out, true).await;
    assert!(code == EXIT_USAGE && out.is_empty() && err.contains("> FILE"), "{err}");
    let docs = bench.path("data/docs");
    assert_eq!(bench.ok(&["cat", "Data", &docs, "--zip"]).await, "ARCHIVE:zip");
    let (code, out, err) = bench.run(&["cat", "Data", "/not/there"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(err.starts_with("quickrest: ") && err.lines().count() == 1, "{err}");
    let (code, out, err) = bench.run(&["cat", "Data", &raw, "--snapshot", "yesterday"]).await;
    assert!(
        code == EXIT_FAILED && out.is_empty() && err.contains("Not a valid snapshot."),
        "{err}"
    );
    // Nowhere to write it, a reader that has enough, and a storage that goes away halfway.
    let (code, err) = cat(&["cat", "Data", &raw], &mut Full(std::io::ErrorKind::StorageFull), false).await;
    assert!(code == EXIT_FAILED && err.contains("cannot write the answer"), "{err}");
    let (code, err) = cat(&["cat", "Data", &raw], &mut Full(std::io::ErrorKind::BrokenPipe), false).await;
    assert_eq!((code, err.as_str()), (EXIT_OK, ""));
    std::fs::write(bench.dir.path().join("dump-breaks"), "").unwrap();
    let mut out = Vec::new();
    let (code, err) = cat(&["cat", "Data", &raw], &mut out, false).await;
    assert!(code == EXIT_FAILED && err.contains("this is not the whole of it"), "{err}");
    assert!(out.len() < content.len() && content.starts_with(&out));
    assert!(bench.ok(&["log"]).await.contains("the storage went away"));
}

/// A test says what does not answer, and fails.
#[tokio::test]
async fn a_storage_and_a_repository_tested() {
    let bench = Bench::new().await;
    let out = bench.ok(&["test-storage", "DISK"]).await;
    assert_eq!(out, "disk: Connected: the storage is reachable and ready for backups.\n");
    assert_eq!(bench.ok(&["test", "Data"]).await, "Data: Connected with these settings\n");
    assert_eq!(bench.json(&["test", "Data", "--json"]).await["state"], "ok");
    let (code, _, err) = bench.run(&["test-storage", "Data"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(
        err.contains("there is no storage \"Data\"") && err.contains(&bench.disk),
        "{err}"
    );
    let config = bench.core.parts.store.config();
    let place = config.storage(&bench.disk).unwrap().location.clone();
    std::fs::rename(&place, format!("{place}.away")).unwrap();
    for command in [["test-storage", "disk"], ["test", "Data"]] {
        let (code, out, err) = bench.run(&command).await;
        assert_eq!((code, out.as_str()), (EXIT_FAILED, ""), "{command:?}");
        assert!(err.contains(&format!("quickrest: {}: ", command[1])), "{err}");
        let (code, out, _) = bench.run(&[command[0], command[1], "--json"]).await;
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["state"], "failed");
    }
    // A repository that went missing is not made again by a test, unless it is asked for.
    assert!(!Path::new(&place).exists());
    std::fs::create_dir(&place).unwrap();
    let (code, _, err) = bench.run(&["test", "Data"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("There is no repository at this address"), "{err}");
    bench.ok(&["test", "Data", "--create"]).await;
    bench.ok(&["test", "Data"]).await;
    let (code, ..) = bench.run(&["test-storage", "disk", "--create"]).await;
    assert_eq!(code, EXIT_USAGE);
    // On a disk that is away nothing was tested, whatever the last test said.
    let away = json!({"state": "ok", "code": "", "waiting": "disk_absent"});
    assert!(show::test_failure(&away).unwrap().contains("not plugged in"));
}

/// Snapshots that wait to be deleted are seen, and kept.
#[tokio::test]
async fn deletions_seen_and_kept() {
    let bench = Bench::new().await;
    let out = bench.ok(&["deletions"]).await;
    assert!(
        out.contains("Off: delete at once") && out.ends_with("No deletion waits.\n"),
        "{out}"
    );
    assert_eq!(bench.ok(&["keep", "--all"]).await, "No deletion waits.\n");
    let deletions = &bench.core.parts.engine.deletions;
    let ids = ["1", "2", "3"].map(|n| n.repeat(64));
    deletions
        .ask(&bench.plan, &ids, "anna", crate::deletions::now(), 72)
        .await
        .unwrap();
    let list = bench.json(&["deletions", "--json"]).await;
    let first = list["deletions"][0]["id"].as_str().unwrap().to_string();
    let out = bench.ok(&["deletions"]).await;
    assert!(out.contains(&format!("{first}  Data  11111111  anna")), "{out}");
    for wrong in [&["keep"][..], &["keep", "--all", &first]] {
        let (code, _, err) = bench.run(wrong).await;
        assert_eq!((code, err.as_str()), (EXIT_USAGE, "usage: quickrest keep [--all] [ID...]\n"));
    }
    // One that waits, asked twice, and one that does not: kept, and told.
    let (code, out, err) = bench.run(&["keep", &first, "nothing", &first]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, "One snapshot kept.\n"));
    assert!(err.contains("1 of those asked did not wait"), "{err}");
    let (code, out, _) = bench.run(&["keep", "nothing"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert_eq!(bench.ok(&["keep", "--all"]).await, "2 snapshots kept.\n");
    assert_eq!(deletions.waiting().0, 0);
    let kept = bench
        .audit()
        .into_iter()
        .filter(|l| l.contains("kept by \"root (sudo, anna)\""));
    assert_eq!(kept.count(), 3);
}

/// A preview says what a restore would write, and writes nothing.
#[tokio::test]
async fn a_restore_seen_before() {
    let bench = Bench::new().await;
    let docs = bench.path("data/docs");
    std::fs::write(bench.dir.path().join("data/docs/b\u{7}.txt"), "12345").unwrap();
    bench.ok(&["backup", "Data"]).await;
    let count = || std::fs::read_dir(bench.dir.path().join("restore")).unwrap().count();
    let before = count();
    let out = bench.ok(&["restore", "Data", &docs, "--preview"]).await;
    assert!(
        out.contains("/docs/a.txt\n") && out.contains("/docs/b\\u{7}.txt\n"),
        "{out:?}"
    );
    assert!(
        out.contains("Files and folders: 2. 10 B to write, ") && out.ends_with(" free there.\n"),
        "{out}"
    );
    let seen = bench.json(&["restore", "Data", &docs, "--preview", "--json"]).await;
    assert_eq!((&seen["add"], &seen["bytes"]), (&json!(2), &json!(10)));
    // One that could not be written says nothing: a failure, unlike a restore that was made.
    let (mut full, mut err) = (Full(std::io::ErrorKind::StorageFull), Vec::new());
    let mut console = Console::new(&mut full, &mut err, false);
    let words = ["restore", "Data", &docs, "--preview"].map(String::from);
    let ended = run(&words, &bench.service, &mut console, &CancellationToken::new()).await;
    let err = String::from_utf8(err).unwrap();
    assert!(ended == EXIT_FAILED && err.contains("cannot write the answer"), "{err}");
    let out = bench.ok(&["restore", "Data", "/not/there", "--preview"]).await;
    assert!(out.contains("not in this snapshot"), "{out}");
    let (code, _, err) = bench.run(&["restore", "Data", &docs, "--preview", "--no-wait"]).await;
    assert!(code == EXIT_USAGE && err.contains("goes without --no-wait"), "{err}");
    assert_eq!(
        (count(), bench.json(&["operations", "--json"]).await.as_array().unwrap().len()),
        (before, 1)
    );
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
    let delay = |hours: i64| show::deletions(&json!({"delay": hours}), &Names { config: Value::Null });
    assert!(
        delay(24).contains(": 1 day\n") && delay(48).contains(": 2 days\n"),
        "{}",
        delay(24)
    );
    assert!(
        delay(1).contains(": 1 hour\n") && delay(30).contains(": 30 hours\n"),
        "{}",
        delay(1)
    );
}

/// The numbers and the words of the report and of a preview.
#[test]
fn a_report_in_words() {
    let plan = json!({"name": "Data", "enabled": false, "rpo_hours": 5, "met": false, "percent": 99.96, "breaches": 2,
        "worst_gap": 90000, "last_point": null, "backups": {"good": 3, "failed": 1},
        "restore_tests": {"good": 1, "failed": 0, "last_good": 1_800_000_000}, "checks": {"good": 0, "failed": 0},
        "copies": [{"offsite": false}, {"offsite": true, "append_only": true}],
        "retention": {"keep_last": 3, "keep_daily": 0, "keep_within": "30d"}, "forget": true});
    let totals = json!({"plans": 1, "with_objective": 1, "meeting": 0, "average_percent": 87.25});
    let told = show::report(&json!({"days": 1, "instance": "", "totals": totals, "plans": [plan]}));
    for expected in [
        "\nData, paused\n",
        "5 hours (Missed)",
        "100%",
        "87.2%",
        "1d 1h",
        "3, 1 failed",
        "1, last good 2027-01-15",
        "Never so far",
        "2 copies, 1 off this machine, 1 append-only",
        "last 3, all within 30d",
    ] {
        assert!(told.contains(expected), "{expected}: {told}");
    }
    let seen = json!({"add": 1, "bytes": 2048, "free": 1024, "changes": [{"path": "/a"}], "partial": true, "truncated": true});
    let told = show::preview(&seen);
    assert!(
        told.contains("Files and folders: 1. 2 KiB to write, but only 1 KiB free there"),
        "{told}"
    );
    assert!(
        told.contains("only a part") && told.contains("The first 1 changes are shown."),
        "{told}"
    );
}
