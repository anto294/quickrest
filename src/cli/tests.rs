//! The commands against a core API that runs, on a fake engine.
use super::table::{SETUP, usage};
use super::*;
use crate::api::tests::Core;
use crate::procs::lock;
use crate::store::tests::{local_storage, plan_on};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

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
            gateway: dir.path().join(WEB_DIR).join(COMMAND_SOCKET),
            who: "root (sudo, anna)".into(),
            place: Place {
                settings: dir.path().join("env"),
                systemctl: dir.path().join("systemctl"),
                kind: "apt",
            },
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

    /// Start the gateway in front of the core, with some of its environment.
    fn gateway(&self, env: &[(&str, &str)]) -> Arc<crate::gateway::Gateway> {
        let web = self.dir.path().join(WEB_DIR);
        std::fs::create_dir_all(&web).unwrap();
        let mut environment: Env = env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        for (name, path) in [
            (crate::consts::CORE_SOCKET_ENV, &self.core.socket),
            (crate::consts::WEB_DIR_ENV, &web),
        ] {
            environment.insert(name.into(), path.to_string_lossy().into_owned());
        }
        let logs = Arc::clone(&self.core.parts.logs);
        let log: crate::gateway::Log = Arc::new(move |text: &str| logs.add(SOURCE_GATEWAY, text));
        let built = crate::gateway::build(&environment, &log).unwrap();
        let listener = tokio::net::UnixListener::bind(&self.service.gateway).unwrap();
        let router = crate::gateway::terminal_router(&built.gateway, vec![nix::unistd::getuid().as_raw()]);
        tokio::spawn(crate::api::serve(listener, router, self.core.stop.clone()));
        built.gateway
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
        (
            &["bakcup", "Data"][..],
            "there is no command \"bakcup\". Is it quickrest backup? All of them: quickrest --help",
        ),
        (&["staus"], "there is no command \"staus\". Is it quickrest status?"),
        (&["logs"], "there is no command \"logs\". Is it quickrest log?"),
        (&["run", "Data"], "there is no command \"run\". Is it quickrest backup?"),
        (
            &["restart"],
            "there is no command \"restart\". The system does it: systemctl restart quickrest",
        ),
        (&["nonsense"], "there is no command \"nonsense\": quickrest --help lists them"),
        (&["sh"], "there is no command \"sh\""),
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

/// A copy takes the place of the repository of its plan: the command says where the plan backs up from then
/// on, what becomes of the repository of before, and what cannot be used now.
#[tokio::test]
async fn a_copy_takes_the_place_of_the_repository() {
    let bench = Bench::new().await;
    let far = local_storage(&bench.core.parts.store, bench.dir.path(), "far").await;
    let refused = async |storage: &str, says: &str| {
        let (code, out, err) = bench.run(&["use-copy", "Data", storage]).await;
        assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
        assert!(err.contains(says), "{err}");
    };
    refused("far", "this plan has no copies").await;
    bench
        .change(json!({"hooks": {}, "replicas": [{"storage": far, "path": "copy"}]}))
        .await;
    let copy = bench.core.parts.store.config().plan(&bench.plan).unwrap().replicas[0]
        .id
        .clone();
    bench.init(&copy).await;
    refused("disk", "this plan has no copy on \"disk\". Its copies:").await;
    refused("far", "This copy has no snapshot of the plan yet: back the plan up first.").await;
    bench.ok(&["backup", "Data"]).await;
    // After a first backup the recovery keys are given, by operations of their own: until then the plan is in use.
    while bench.core.parts.engine.active_count() > 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        bench.ok(&["use-copy", "data", "FAR"]).await,
        "From now on Data backs up on far, in copy, with every snapshot that was copied there.\n\
         The repository of before, on disk, in main, stays as its copy.\n"
    );
    let audit = bench.audit();
    let asked = format!("POST /api/v1/repos/{copy}/use by \"root (sudo, anna)\"");
    assert!(audit.iter().any(|line| line.starts_with(&asked)), "{audit:?}");
    // The one of before is lost.
    let [there, away] = ["repos/far/copy", "repos/far/away"].map(|path| bench.dir.path().join(path));
    std::fs::rename(&there, &away).unwrap();
    let (code, out, err) = bench.run(&["use-copy", "Data", "disk"]).await;
    assert_eq!((code, err.as_str()), (EXIT_WARNING, ""));
    assert!(
        out.starts_with("From now on Data backs up on disk, in main, with")
            && out.ends_with("\n! Data → far: There is no repository at this address. (QR-4001)\n"),
        "{out}"
    );
    std::fs::rename(&away, &there).unwrap();
    let told = bench.json(&["use-copy", "Data", &copy, "--no-copy", "--json"]).await;
    assert_eq!(
        (&told["plan"]["storage"], &told["plan"]["replicas"]),
        (&json!(far), &json!([]))
    );
    assert_eq!(told["tested"][&bench.plan]["state"], "ok");
}

/// The configuration of a machine that was lost, from the terminal: with the file of the kit alone where there
/// is no account yet, and from a repository with the global key; with a password once there is an account.
#[tokio::test]
async fn a_lost_machine_comes_back_from_the_terminal() {
    let bench = Bench::new().await;
    let gateway = bench.gateway(&[]);
    let store = &bench.core.parts.store;
    let own = json!({"name": "My own", "own_key": true, "password": "own-key-123456"});
    let own = plan_on(store, bench.dir.path(), &bench.disk, "own", own).await.id;
    let kit = crate::recovery::kit(&store.config(), &store.vault(), "testhost");
    let file = bench.path("kit.json");
    std::fs::write(&file, kit.to_string()).unwrap();
    bench.ok(&["backup", "Data"]).await;
    let refused = async |arguments: &[&str], says: &str| {
        let (code, out, err) = bench.run(&[&["config", "recover"], arguments].concat()).await;
        assert!(
            code != EXIT_OK && out.is_empty() && err.contains(says),
            "{arguments:?}: {code} {out}{err}"
        );
    };
    refused(
        &[&file],
        "This install already has plans. (QR-1039)\nTo have the state of another install",
    )
    .await;
    let lose = async || {
        for plan in [&bench.plan, &own] {
            let _ = store.delete_plan(plan).await;
        }
        for storage in store.config().storages.iter().map(|storage| storage.id.clone()) {
            store.delete_storage(&storage).await.unwrap();
        }
    };
    lose().await;
    refused(&[], "usage: quickrest config recover [").await;
    // Where another admin has to approve, there has to be one first.
    gateway.approvals.set_enabled(true).unwrap();
    refused(
        &[&file],
        "The setup is not done. (QR-2010)\nOpen the page and enter the setup code",
    )
    .await;
    gateway.approvals.set_enabled(false).unwrap();
    refused(&["/nonexistent/kit"], "/nonexistent/kit: No such file").await;
    refused(&[&bench.path("data/docs/a.txt")], "This is not the file of a recovery kit").await;
    refused(&[&file, "--key", "@/x"], "the kit holds the keys").await;
    let told = bench.ok(&["config", "recover", &file, "--paused"]).await;
    let (head, rest) = told.split_once(", in disk (main).\n").unwrap();
    assert!(
        head.starts_with("Configuration brought back: 2 plans, 1 storage.\nIt was saved on testhost, "),
        "{told}"
    );
    assert_eq!(
        rest,
        "The schedules are off. When the files are back: quickrest resume PLAN\n\
         There is no account yet: open the page and enter the setup code, which quickrest log --source gateway shows\n"
    );
    let config = store.config();
    assert!(config.plans.len() == 2 && config.plans.iter().all(|plan| !plan.enabled));
    // From the standard input, as a container is given a file of its host.
    lose().await;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, false).reading(|_| Ok("{\"format\": \"x\"}\n".into()));
    let words = ["config", "recover", "-"].map(String::from);
    let code = run(&words, &bench.service, &mut console, &CancellationToken::new()).await;
    let err = String::from_utf8(err).unwrap();
    assert!(
        code == EXIT_FAILED && err.contains("This is not the file of a recovery kit"),
        "{err}"
    );
    // Without the kit's file the keys of their own are not there. Another request needs an account.
    let (code, _, err) = bench.run(&["key"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("there is no account yet: open the page"),
        "{err}"
    );
    gateway.auth.set_credentials("boss", "the password", "").unwrap();
    let far = local_storage(store, bench.dir.path(), "disk").await;
    let [key, password] = [("key", "global-key-123\n"), ("password", "the password")].map(|(name, text)| {
        std::fs::write(bench.path(name), text).unwrap();
        format!("@{}", bench.path(name))
    });
    refused(
        &["disk", "main"],
        "it needs the global key, and there is no terminal to ask it on",
    )
    .await;
    refused(&["disk", "main", "--key", &key], "it needs the password of an admin").await;
    refused(
        &["disk", "none", "--key", &key, "--password", &password],
        "There is no repository at this address.",
    )
    .await;
    refused(&["other", "main", "--key", &key], "there is no storage").await;
    let words = ["config", "recover", &far, "main", "--key", &key, "--password", &password];
    let (code, out, err) = bench.run(&words).await;
    assert_eq!((code, err.as_str()), (EXIT_WARNING, ""));
    let (_, rest) = out.split_once(", in disk (main).\n").unwrap();
    assert_eq!(
        rest,
        "! My own: its own key is not here. With it, from the recovery kit: quickrest change-key 'My own' --new @FILE\n\
         The schedules are on: bring the files back before the next backup (quickrest calendar), or quickrest pause PLAN.\n"
    );
    // The whole answer, with what could not be looked into.
    lose().await;
    std::fs::rename(bench.path("repos/disk/main"), bench.path("repos/disk/gone")).unwrap();
    let nowhere = ["config", "recover", &file, "--password", &password];
    let (code, out, err) = bench.run(&nowhere).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(
        err.starts_with("quickrest: No configuration could be read with this kit. ")
            && err.contains("\ndisk/main: There is no repository at this address. ("),
        "{err}"
    );
    std::fs::rename(bench.path("repos/disk/gone"), bench.path("repos/disk/main")).unwrap();
    let answer = bench.json(&[&nowhere[..], &["--json"]].concat()).await;
    assert_eq!(
        (&answer["plans"], &answer["from"]["path"], &answer["unread"]),
        (&json!(2), &json!("main"), &json!([]))
    );
}

/// What a configuration that came back says of the places that were not looked into, and of the copies whose
/// key is not here.
#[test]
fn what_came_back_is_told() {
    let names = show::Names {
        config: json!({
            "plans": [{"id": "aaaaaaaa", "name": "Docs"}, {"id": "bbbbbbbb", "name": "Docs"}],
            "storages": [{"id": "ssssssss", "name": "The cloud"}],
            "repos": [{"id": "cccccccc", "plan": "aaaaaaaa", "name": "Docs → The cloud", "storage": "ssssssss"}],
        }),
    };
    let done = json!({"plans": 2, "storages": 1, "paused": false, "own_keys_missing": ["cccccccc", "dddddddd"],
        "problems": [{"field": "plans.3", "code": "required", "params": {}}],
        "unread": [{"field": "Nas", "code": "storage_refused", "params": {"address": "nas.lan:22"}},
            {"field": "The cloud/docs", "code": "restic_failed", "params": {"text": "it broke"}}],
        "from": {"storage": "The cloud", "path": "docs", "time": "2026-12-25T03:00:00.5+01:00", "host": "server\u{1b}[2J"}});
    let told = show::recovered(&done, &names, false);
    let lines: Vec<&str> = told.lines().collect();
    // Its name cannot act on the terminal.
    assert!(lines[1].starts_with("It was saved on server\\u{1b}[2J, 2026-12-2"), "{told}");
    assert!(lines[1].ends_with(", in The cloud (docs)."), "{told}");
    assert!(
        lines[2].ends_with("quickrest change-key aaaaaaaa --copy 'The cloud' --new @FILE"),
        "{told}"
    );
    assert!(
        lines[3].starts_with("! dddddddd: ") && lines[3].ends_with("change-key dddddddd --new @FILE"),
        "{told}"
    );
    assert_eq!(
        lines[4..8],
        [
            "! plans.3: Required.",
            "! These could not be looked into, and a newer configuration may be there:",
            "  Nas: The server refuses the connection at nas.lan:22: nothing listens on that port, or a firewall refuses it. (QR-3002)",
            "  The cloud/docs: Restic failed. (it broke) (QR-4013)",
        ],
        "{told}"
    );
    let running = show::recovered(&json!({"running": true}), &names, true);
    assert!(
        running.starts_with("It takes long, and goes on: quickrest plans"),
        "{running}"
    );
}

/// What an error means is said by its code or by its name, also where no service runs; the address, the name or the number that
/// its words have elsewhere is left out.
#[tokio::test]
async fn an_error_explained() {
    let service = Service {
        socket: "/nonexistent/cli.sock".into(),
        gateway: "/nonexistent/web/cli.sock".into(),
        who: "root".into(),
        place: Place::here(),
    };
    let run = async |arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console::new(&mut out, &mut err, false);
        let code = super::run(&arguments, &service, &mut console, &CancellationToken::new()).await;
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let (code, told, err) = run(&["explain", "qr-3003"]).await;
    assert_eq!((code, err.as_str()), (EXIT_OK, ""));
    let lines: Vec<&str> = told.lines().collect();
    assert_eq!(lines[0], "QR-3003  storage_no_answer");
    assert!(lines[1].starts_with("The server does not answer at …: "), "{told}");
    assert!(lines[3].starts_with("Nothing came back in 20 seconds."), "{told}");
    assert_eq!(
        lines[5],
        "More: https://docs.drsprojects.app/quickrest/storages/#test-it-the-green-dot"
    );
    for same in ["3003", "storage_no_answer"] {
        assert_eq!(run(&["explain", same]).await.1, told);
    }
    // One whose words say all there is.
    assert_eq!(run(&["explain", "QR-9001"]).await.1, "QR-9001  required\nRequired.\n");
    let told: Value = serde_json::from_str(&run(&["explain", "QR-4004", "--json"]).await.1).unwrap();
    assert_eq!((&told["number"], &told["error"]), (&json!("QR-4004"), &json!("repo_damaged")));
    assert!(
        ["text", "explained", "see"]
            .iter()
            .all(|key| !told[key].as_str().unwrap().is_empty())
    );
    let (code, out, err) = run(&["explain", "QR-3999"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert_eq!(err, "quickrest: there is no error \"QR-3999\"\n");
}

/// Every command is in the help, and has its own, whatever is written with it.
#[tokio::test]
async fn help_needs_no_service() {
    let service = Service {
        socket: "/nonexistent/cli.sock".into(),
        gateway: "/nonexistent/web/cli.sock".into(),
        who: "root".into(),
        place: Place::here(),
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
        // As it is typed, when its name is of two words.
        let words: Vec<&str> = command.name.split(' ').collect();
        assert_eq!(run(&[&["help"], &words[..]].concat()).await.1, out);
        assert_eq!(run(&[&words[..], &["--help"]].concat()).await.1, out);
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
    // Where a disk is not mounted, it says which, and how to go on all the same.
    let crate::disks::Paths { fstab, mountinfo, .. } = crate::disks::tests::paths_in(bench.dir.path());
    std::fs::write(&mountinfo, "36 1 8:1 / / rw - ext4 /dev/sda1 rw\n").unwrap();
    std::fs::write(&fstab, format!("nas:/share {} nfs4 nofail 0 0\n", bench.path("restore"))).unwrap();
    for more in [&["--preview"][..], &[]] {
        let (code, _, err) = bench.run(&[&["restore", "Data", &docs, "--to", "away"], more].concat()).await;
        assert_eq!(code, EXIT_FAILED, "{err}");
        let says = ["nas:/share is not mounted at", "To write there all the same: --without-disk"];
        assert!(says.iter().all(|one| err.contains(one)), "{err}");
    }
    assert!(!bench.dir.path().join("restore/away").exists());
    bench.ok(&["restore", "Data", &docs, "--to", "away", "--without-disk"]).await;
    assert!(bench.dir.path().join("restore/away").exists());
    std::fs::remove_file(&fstab).unwrap();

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
    // That the notifications do not get through is said there too, while they are on.
    let kept = json!({"since": 0.0, "at": 1.0, "text": "ntfy.example: 401 Unauthorized"});
    let history = &bench.core.parts.history;
    history.set_meta(crate::alerts::UNDELIVERED, &kept.to_string()).unwrap();
    assert!(!bench.ok(&["status"]).await.contains("No notification"));
    let settings = json!({"notify_format": "ntfy", "notify_url": "https://ntfy.example/x"});
    bench.core.parts.store.save_settings(&settings).await.unwrap();
    history.set_meta(crate::alerts::UNDELIVERED, &kept.to_string()).unwrap();
    let status = bench.ok(&["status"]).await;
    let said = status
        .lines()
        .find(|line| line.contains("No notification has gone through since 1970-01-01"));
    assert!(
        said.is_some_and(|line| line.ends_with(": ntfy.example: 401 Unauthorized")),
        "{status}"
    );
    let (code, out, _) = bench.run(&["backup", "Data", "--json"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["error_code"], "hook_failed");
    // With no room left in the storage it says so, and what to do.
    let says = bench.dir.path().join("says-backup");
    std::fs::write(
        &says,
        "Fatal: unable to save snapshot: write /r/data/a: no space left on device",
    )
    .unwrap();
    bench.change(json!({"hooks": {}, "retries": 0})).await;
    let (code, _, err) = bench.run(&["backup", "Data"]).await;
    assert_eq!(code, EXIT_FAILED);
    let words = [
        "The storage is full: nothing more can be written there.",
        "What is in it can be restored. To back up there again, free some room in it, or keep fewer",
    ];
    assert!(words.iter().all(|one| err.contains(one)), "{err}");
    std::fs::remove_file(&says).unwrap();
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
        (&["cancel", "one"], "is not the number of an operation"),
        (&["cancel", "-1"], "has no option -1"),
    ] {
        let (code, _, err) = bench.run(wrong).await;
        assert_eq!(code, EXIT_USAGE, "{err}");
        assert!(err.contains(says), "{err}");
    }
    for (wrong, says) in [
        (["log", "99"], "there is no operation #99"),
        (["log", "one"], "there is no plan \"one\""),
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

/// A repository that a check finds damaged is told in the status, with what to do, and in the metrics,
/// though its backups go well: until it is checked again, and well, or is in another place.
#[tokio::test]
async fn a_check_that_finds_errors() {
    let bench = Bench::new().await;
    bench.ok(&["backup", "Data"]).await;
    bench.ok(&["verify", "Data"]).await;
    let status = bench.ok(&["status"]).await;
    assert!(!status.contains("Failed"), "{status}");
    let says = |command: &str| bench.dir.path().join(format!("says-{command}"));
    std::fs::write(
        says("check"),
        "pack 8601c941: does not exist\nFatal: repository contains errors",
    )
    .unwrap();
    std::fs::write(says("dump"), "Fatal: cannot dump file: ciphertext verification failed").unwrap();
    let (code, _, err) = bench.run(&["check", "Data"]).await;
    assert_eq!(code, EXIT_FAILED);
    for words in ["The check found errors in the repository", "Check it again first", "8601c941"] {
        assert!(err.contains(words), "{err}");
    }
    assert_eq!(bench.run(&["verify", "Data"]).await.0, EXIT_FAILED);
    bench.ok(&["backup", "Data"]).await;
    let status = bench.ok(&["status"]).await;
    let look: Vec<&str> = status.lines().filter(|line| line.contains("quickrest log")).collect();
    assert_eq!(look.len(), 2, "{status}");
    assert!(
        look[0].contains("Restore test #4 of Data: Failed (The restore test failed. (QR-4020))"),
        "{status}"
    );
    assert!(
        look[1].contains("Check #3 of Data: Failed (The check found errors in the repository"),
        "{status}"
    );
    // The column of the restore tests no longer says when the last good one was.
    let row = status.lines().find(|line| line.contains("Data  ")).unwrap();
    assert!(row.contains("Success") && row.contains("Failed, "), "{status}");
    let doubts = |status: &Value| status["plans"][0]["doubts"].as_array().unwrap().len();
    assert_eq!(doubts(&bench.json(&["status", "--json"]).await), 2);
    // Checked again, and well.
    std::fs::remove_file(says("check")).unwrap();
    bench.ok(&["check", "Data"]).await;
    let status = bench.json(&["status", "--json"]).await;
    assert_eq!(
        (doubts(&status), &status["plans"][0]["doubts"][0]["kind"]),
        (1, &json!("verify"))
    );
    // In another place there is another repository, that nobody has looked at.
    bench.ok(&["change-plan", "Data", "path=elsewhere"]).await;
    let status = bench.json(&["status", "--json"]).await;
    assert_eq!((doubts(&status), &status["plans"][0]["verified"]), (0, &Value::Null));
}

/// Names that are not UTF-8, of an old share: the folders that have one open as the others, and what
/// cannot be taken alone says how it can.
#[tokio::test]
async fn names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt as _;
    let bench = Bench::new().await;
    let data = bench.dir.path().join("data");
    let folder = data.join(std::ffi::OsStr::from_bytes(b"cart\xe8lla"));
    std::fs::create_dir_all(folder.join("deep")).unwrap();
    std::fs::write(folder.join("in.txt"), "x").unwrap();
    std::fs::write(folder.join("deep/er.txt"), "x").unwrap();
    std::fs::write(data.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), "x").unwrap();
    bench.ok(&["backup", "Data"]).await;
    let at = |name: &str| format!("{}{name}", bench.path("data"));
    let names = async |path: &str| {
        let told = bench.json(&["ls", "Data", path, "--json"]).await;
        let entries = told["entries"].as_array().unwrap_or_else(|| panic!("{told}"));
        let name = |entry: &Value| entry["name"].as_str().unwrap().to_string();
        entries.iter().map(name).collect::<Vec<_>>()
    };
    assert!(names(&at("")).await.contains(&"cart\u{fffd}lla".to_string()));
    assert_eq!(names(&at("/cart\u{fffd}lla")).await, ["deep", "in.txt"]);
    assert_eq!(names(&at("/cart\u{fffd}lla/deep")).await, ["er.txt"]);
    for (command, name, says) in [
        ("ls", "/cart\u{fffd}lla/none", "This path is not in the backup"),
        ("ls", "/caf\u{fffd}.txt", "This is a file, not a folder"),
        ("cat", "/caf\u{fffd}.txt", "is not written in UTF-8"),
        ("cat", "/none.txt", "not found in snapshot"),
    ] {
        let (code, _, err) = bench.run(&[command, "Data", &at(name)]).await;
        assert!(code == EXIT_FAILED && err.contains(says), "{command} {name}: {err}");
    }
}

/// A name with what is a set in a pattern, as a browser gives to a second download, is found as it is
/// written, and so is one that starts with a dash.
#[tokio::test]
async fn a_file_found_by_a_name_with_brackets() {
    let bench = Bench::new().await;
    for name in ["photo[1].jpg", "photo1.jpg", "photo2.jpg", "-draft.txt"] {
        std::fs::write(bench.dir.path().join("data").join(name), "x").unwrap();
    }
    bench.ok(&["backup", "Data"]).await;
    for (typed, found) in [
        ("photo[1].jpg", &["photo1.jpg", "photo[1].jpg"][..]),
        ("photo[2].jpg", &["photo2.jpg"]),
        ("photo[3].jpg", &[]),
    ] {
        let told = bench.json(&["find", "Data", typed, "--json"]).await;
        let name = |one: &Value| one["path"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
        let mut names: Vec<String> = told["found"].as_array().unwrap().iter().map(name).collect();
        names.sort();
        assert_eq!(names, found, "{typed}");
    }
    let told = bench.json(&["find", "Data", "--json", "--", "-draft"]).await;
    assert_eq!(told["found"].as_array().unwrap().len(), 1, "{told}");
}

/// A repository brought back without its own key: what is asked of it says which key is not here, and it
/// is entered from the recovery kit, only if it is the one.
#[tokio::test]
async fn a_key_that_is_not_here_is_entered() {
    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let password = bench.file("password", "admin-pass");
    let store = &bench.core.parts.store;
    let key = bench.file("key", store.vault().global_password());
    let other = bench.file("other", "not the key of it");
    bench.ok(&["backup", "Data"]).await;
    store.edit_config(|config| {
        config.plans[0].own_key = true;
        config.repos[0].own_key = true;
    });
    let missing = "The key of this repository is not here";
    for command in ["backup", "check", "snapshots", "test"] {
        let (code, _, err) = bench.run(&[command, "Data"]).await;
        assert!(code == EXIT_FAILED && err.contains(missing), "{command}: {err}");
    }
    let status = bench.ok(&["status"]).await;
    assert!(status.contains(&format!("Data: {missing}")), "{status}");
    assert!(status.contains("quickrest change-key PLAN --new @FILE"), "{status}");
    let enter = async |words: &[&str]| {
        let words = [&["change-key", "Data", "--password", password.as_str()], words].concat();
        bench.run(&words).await
    };
    let (code, _, err) = enter(&[]).await;
    assert!(
        code == EXIT_USAGE && err.contains("give the one of the recovery kit"),
        "{err}"
    );
    let (code, out, _) = enter(&["--new", &other]).await;
    assert_eq!(code, EXIT_WARNING);
    assert_eq!(
        out,
        "! Data: Wrong encryption key. (QR-4003)
"
    );
    assert!(store.vault().repo_password(&bench.plan).is_empty());
    let (code, out, _) = enter(&["--new", &key]).await;
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(out.starts_with("The key opens Data, and is saved.\n"), "{out}");
    bench.ok(&["backup", "Data"]).await;
    // What is left to say is that its check failed meanwhile.
    let status = bench.ok(&["status"]).await;
    assert!(
        !status.contains(&format!("Data: {missing}")) && status.contains("Check #"),
        "{status}"
    );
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

/// Whether QuickRest answers is asked of both its parts: the one that has the page, and through it the service. That is
/// what the image tells docker ps.
#[tokio::test]
async fn whether_it_answers() {
    let bench = Bench::new().await;
    let (code, _, err) = bench.run(&["health"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(
        err.contains("the part of QuickRest that has the page does not answer"),
        "{err}"
    );
    let _gateway = bench.gateway(&[]);
    assert_eq!(bench.ok(&["health"]).await, "QuickRest answers.\n");
    // The service behind it is gone.
    std::fs::remove_file(&bench.core.socket).unwrap();
    let (code, out, err) = bench.run(&["health"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(
        err.contains("the service does not answer the part of QuickRest that has the page"),
        "{err}"
    );
    // One that is there and says nothing is not waited for: neither the service nor the other one.
    let silent = bench.path("silent.sock");
    let _held = tokio::net::UnixListener::bind(&silent).unwrap();
    let mut other = Bench::new().await;
    let why = async |service: &Service, limit: u64| match answers(service, Duration::from_secs(limit)).await {
        Err(Halt::Failed(why)) => why,
        _ => String::new(),
    };
    let socket = std::mem::replace(&mut other.service.socket, silent.clone().into());
    assert_eq!(why(&other.service, 1).await, "the service did not answer in 1 seconds");
    (other.service.socket, other.service.gateway) = (socket, silent.into());
    assert_eq!(
        why(&other.service, 2).await,
        "the part of QuickRest that has the page did not answer in 2 seconds"
    );
    // The one of a container is this command, by the path that the image has it at.
    let image = include_str!("../../packaging/Dockerfile");
    let check = image.lines().find(|line| line.starts_with("HEALTHCHECK")).unwrap();
    let (_, words) = check.split_once("CMD ").unwrap();
    let words: Vec<String> = serde_json::from_str(words).unwrap();
    assert!(image.contains(&format!("ENTRYPOINT [\"{}\"]", words[0])));
    assert!(COMMANDS.iter().any(|command| command.name == words[1] && words.len() == 2));
}

/// Ctrl+C says what goes on also while the service has not answered yet.
#[tokio::test]
async fn leaving_before_an_answer() {
    let dir = tempfile::tempdir().unwrap();
    let service = Service {
        socket: dir.path().join(COMMAND_SOCKET),
        gateway: "/nonexistent/web/cli.sock".into(),
        who: "root".into(),
        place: Place::here(),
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
    let refused = format!("{refused} (QR-3002)");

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
        gateway: "/nonexistent/web/cli.sock".into(),
        who: "root".into(),
        place: Place::here(),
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
    let store = &bench.core.parts.store;
    store.save_settings(&json!({"delete_delay": 48})).await.unwrap();
    let mut fewer = serde_json::to_value(bench.core.parts.store.config().plan(&bench.plan).unwrap()).unwrap();
    fewer["retention"]["keep_daily"] = json!(1);
    for (method, path, body, code) in [
        ("POST", "/api/v1/key/reveal", "{}".to_string(), "reauth_required"),
        // The settings are a command's to change, but not to leave less time to keep a snapshot.
        (
            "PUT",
            "/api/v1/settings",
            json!({"delete_delay": 1}).to_string(),
            "reauth_required",
        ),
        (
            "POST",
            "/api/v1/state/copies/state-20261211T001500Z/restore",
            "{}".to_string(),
            "reauth_required",
        ),
        ("POST", "/api/v1/update/install", "{}".to_string(), "reauth_required"),
        ("GET", "/api/v1/browse?path=/", String::new(), "role_forbidden"),
        ("POST", "/api/v1/state/export", "{}".to_string(), "reauth_required"),
        // A plan is a command's to change, but not to keep fewer snapshots than it does.
        (
            "PUT",
            &format!("/api/v1/plans/{}", bench.plan),
            fewer.to_string(),
            "reauth_required",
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
    // What to do first where nothing can be written any more, as the page says it.
    for (code, first) in [
        ("storage_full", "What is in it can be restored"),
        ("storage_read_only", "restore what you need first"),
    ] {
        let told = show::error_text(&json!({"error": code}));
        assert!(told.starts_with("The storage is ") && told.contains(first), "{told}");
    }
    assert_eq!(show::error_text(&Value::Null), "Something went wrong. (QR-1001)");
    let names = Names {
        config: json!({"plans": [{"id": "p", "name": "Photos of a very long summer by the sea, with friends"}]}),
    };
    let op = json!({"id": 7, "kind": "backup", "plan": "p", "status": "running", "progress": {
        "phase": "backup", "percent_done": 0.456, "bytes_done": 1536, "total_bytes": 3_221_225_472_u64, "seconds_remaining": 3700}});
    let line = show::progress(&op, &names);
    assert!(line.chars().count() <= 78 && line.ends_with("..."), "{line}");
    let line = show::progress(&op, &Names { config: Value::Null });
    assert_eq!(line, "Backup #7 of p: Backing up, 46%, 1.5 KiB of 3 GiB, 1h 1m left");
    let mut out = op.clone();
    out["progress"]["disk_out"] = json!({"storage": "USB disk", "until": 1});
    let line = show::progress(&out, &Names { config: Value::Null });
    assert!(line.starts_with("Backup #7 of p: Waits for its disk, 46%"), "{line}");
    let mut out = op.clone();
    out["progress"]["share_out"] = json!({"folder": "/mnt/nas/films", "until": 1});
    let line = show::progress(&out, &Names { config: Value::Null });
    assert!(
        line.starts_with("Backup #7 of p: Waits for a share that does not answer, 46%"),
        "{line}"
    );
    // How fast, before how long; where there is no room for both, how long.
    let mut fast = op.clone();
    fast["progress"]["bytes_per_second"] = json!(89_128_960);
    let line = show::progress(&fast, &Names { config: Value::Null });
    assert_eq!(
        line,
        "Backup #7 of p: Backing up, 46%, 1.5 KiB of 3 GiB, 85 MiB/s, 1h 1m left"
    );
    let photos = Names {
        config: json!({"plans": [{"id": "p", "name": "Photos of a summer"}]}),
    };
    let line = show::progress(&fast, &photos);
    assert_eq!(
        line,
        "Backup #7 of Photos of a summer: Backing up, 46%, 1.5 KiB of 3 GiB, 1h 1m left"
    );
    // What restic counts where it tells no bytes, and whether the time that is left is of all of it or of a step.
    let counted = |progress: Value| {
        let op = json!({"id": 9, "kind": "check", "repo": "p", "status": "running", "progress": progress});
        show::progress(&op, &Names { config: Value::Null })
    };
    let packs = json!({"what": "packs", "done": 1200, "total": 40000});
    let line = counted(json!({"percent_done": 0.03, "count": packs, "seconds_remaining": 9000}));
    assert_eq!(line, "Check #9 of p: Running, 3%, packs read: 1200 of 40000, 2h 30m left");
    let copied = json!({"what": "packs_copied", "done": 75, "total": 183});
    let line = counted(
        json!({"phase": "replicas", "percent_done": 0.41, "count": copied, "bytes_done": 1024,
        "estimate_bytes": 2048, "step_seconds_remaining": 140}),
    );
    assert_eq!(
        line,
        "Check #9 of p: Copying, 41%, 1 KiB of 2 KiB, 2m 20s left for this snapshot"
    );
    // A copy says how many bytes, and no packs beside them.
    let early = json!({"percent_done": 0.41, "count": copied, "bytes_done": 1024, "estimate_bytes": 2048});
    assert_eq!(counted(early), "Check #9 of p: Running, 41%, 1 KiB of 2 KiB");
    let again = json!({"what": "packs_repacked", "done": 6, "total": 12});
    let line = counted(json!({"phase": "prune", "percent_done": 0.5, "count": again, "step_seconds_remaining": 60}));
    assert!(
        line.starts_with("Check #9 of p: Pruning, 50%, ") && line.ends_with("1m 0s left for this step"),
        "{line}"
    );
    let newer = json!({"what": "things_done", "done": 1, "total": 2});
    let line = counted(json!({"percent_done": 0.5, "count": newer}));
    assert_eq!(line, "Check #9 of p: Running, 50%");
    let zip = json!({"id": 8, "kind": "archive", "repo": "p", "status": "running", "progress": {
        "phase": "archive", "bytes_done": 1536, "from_bytes": 3_221_225_472_u64}});
    let line = show::progress(&zip, &Names { config: Value::Null });
    assert!(line.ends_with(": Writing the file, 1.5 KiB, from 3 GiB of files"), "{line}");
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
    let (screen, nowhere, to_a_pager) = ([true; 3], [false; 3], [true, false, true]);
    assert!(typed_alone(&env("HOME"), screen, &none, false));
    assert!(!typed_alone(&env("HOME"), nowhere, &none, false));
    assert!(!typed_alone(&env("HOME"), to_a_pager, &none, false));
    assert!(!typed_alone(&env("HOME"), screen, dir.path(), false));
    // Where it is systemd that starts it: not a line of ssh, that has no terminal, nor with the folder that such a
    // line left up to 0.3.13.
    for terminals in [screen, to_a_pager, nowhere] {
        for folder in [none.as_path(), dir.path()] {
            assert!(typed_alone(&env("HOME"), terminals, folder, true));
            assert!(!typed_alone(&env("CONFIG_DIR"), terminals, folder, true));
            // A shell at the console has the variable of the service that its login is.
            let typed = typed_alone(&env("INVOCATION_ID"), terminals, folder, true);
            assert_eq!(typed, terminals != nowhere, "{terminals:?}");
        }
    }
    assert!(by_hand(&env("CONFIG_DIR"), nowhere, 7) && by_hand(&env("INVOCATION_ID"), to_a_pager, 7));
    assert!(!by_hand(&env("INVOCATION_ID"), nowhere, 7));
    // The first program of a container, with a terminal or without.
    assert!(!by_hand(&env("CONFIG_DIR"), nowhere, 1) && !by_hand(&env("CONFIG_DIR"), screen, 1));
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
        (
            &["log", "1", "--follow"],
            "--follow is for the extended log of an operation: add --full",
        ),
        (&["log", "1", "--source", "audit"], "--source is for the extended log"),
        (&["log", "1", "--level", "step"], "--level is for the extended log"),
        (&["log", "--full"], "--full is for an operation, or the newest of a plan"),
        (&["log", "--level", "step"], "--level is for an operation"),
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

/// The extended log of an operation, by its number or as the newest of a plan: all of it whatever it is long, its last lines,
/// those of one source or that matter, and those that come until it ends.
#[tokio::test]
async fn the_extended_log_of_an_operation() {
    let bench = Bench::new().await;
    let (code, _, err) = bench.run(&["log", "Data", "--full"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("nothing ran for this plan so far"),
        "{err}"
    );
    bench.ok(&["backup", "Data"]).await;
    let all = bench.ok(&["log", "1", "--full"]).await;
    let lines: Vec<&str> = all.lines().collect();
    assert!(
        lines[0].ends_with(" quickrest step    Backup #1 of Data, on disk. Started by: Manual"),
        "{all}"
    );
    assert!(all.contains(" restic    step    Start: restic backup "), "{all}");
    assert!(
        all.contains(" restic    step    End: restic backup ended well, after "),
        "{all}"
    );
    assert!(lines.last().unwrap().contains(" quickrest step    Success, after "), "{all}");
    // A check is no backup of the plan, but it is of its repository.
    assert_eq!(bench.ok(&["log", "Data", "--full"]).await, all);
    bench.ok(&["check", "Data"]).await;
    let newest = bench.ok(&["log", "data", "--full"]).await;
    assert!(newest.contains("Check #2 of Data"), "{newest}");
    assert!(bench.ok(&["log", "Data"]).await.starts_with("Check #2 of Data"));
    let out = bench.ok(&["log", "1", "--full", "--lines", "2"]).await;
    assert_eq!(out.lines().collect::<Vec<_>>(), lines[lines.len() - 2..]);
    let out = bench
        .ok(&["log", "1", "--full", "--source", "quickrest", "--level", "step"])
        .await;
    let of_it: Vec<&&str> = lines.iter().filter(|line| line.contains(" quickrest step ")).collect();
    assert_eq!(out.lines().collect::<Vec<_>>().iter().collect::<Vec<_>>(), of_it);
    let (code, out, err) = bench.run(&["log", "1", "--full", "--level", "error"]).await;
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (EXIT_OK, "", "No line of it is what you chose.\n")
    );
    let told = bench.json(&["log", "1", "--full", "--json"]).await;
    assert_eq!(
        (told.as_array().unwrap().len(), &told[0]["source"]),
        (lines.len(), &json!("quickrest"))
    );
    for (wrong, says) in [
        (
            &["log", "1", "--full", "--source", "audit"][..],
            "--source is one of: quickrest, restic",
        ),
        (&["log", "1", "--full", "--level", "odd"], "--level is one of: detail, step"),
        (&["log", "1", "--full", "--lines", "0"], "--lines is a number from 1 to 2000"),
        (&["log", "1", "--full", "--follow", "--json"], "--follow goes without --json"),
    ] {
        let (code, _, err) = bench.run(wrong).await;
        assert!(code == EXIT_USAGE && err.contains(says), "{err}");
    }
    let (code, _, err) = bench.run(&["log", "99", "--full"]).await;
    assert!(code == EXIT_FAILED && err.contains("there is no operation #99"), "{err}");

    // More than two pages of them, each line once and in its place.
    let engine = &bench.core.parts.engine;
    let many = 2 * STEPS_PAGE + 300;
    for n in 0..many {
        engine
            .steps
            .of(1, false)
            .say(SOURCE_RESTIC, steps::Level::Step, &format!("one of many {n}"));
    }
    let of_many = |out: &str| -> Vec<usize> {
        let numbers = out.lines().filter_map(|line| line.split_once("one of many "));
        numbers.map(|(_, n)| n.parse().unwrap()).collect()
    };
    let out = bench.ok(&["log", "1", "--full"]).await;
    assert_eq!(
        (of_many(&out), out.lines().count()),
        ((0..many).collect(), lines.len() + many)
    );
    let out = bench.ok(&["log", "1", "--full", "--lines", "1500"]).await;
    assert_eq!(of_many(&out), (many - 1500..many).collect::<Vec<_>>());
    // Nothing is left of one whose lines are gone.
    engine.steps.forget(vec![1]);
    let (code, out, err) = bench.run(&["log", "1", "--full"]).await;
    assert!(
        code == EXIT_OK && out.is_empty() && err.contains("older than 30 days"),
        "{err}"
    );

    // One that runs is followed to its end.
    let hold = bench.path("hold");
    std::fs::write(&hold, "").unwrap();
    bench.hook("wait.sh", &format!("while [ -e '{hold}' ]; do sleep 0.05; done"));
    bench.change(json!({"hooks": {"before": "wait.sh"}})).await;
    bench.ok(&["backup", "Data", "--no-wait"]).await;
    let arguments = ["log", "Data", "--full", "--follow"].map(String::from);
    let (shown, stop) = (Shared::default(), CancellationToken::new());
    let (mut out, mut err) = (shown.clone(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, true);
    let goes_on = async {
        while !shown.text().contains(" Before hook") {
            tokio::time::sleep(POLL).await;
        }
        assert!(!shown.text().contains("Start: restic backup"), "{}", shown.text());
        std::fs::remove_file(&hold).unwrap();
    };
    let (code, ()) = tokio::join!(run(&arguments, &bench.service, &mut console, &stop), goes_on);
    let shown = shown.text();
    assert_eq!(code, EXIT_OK);
    // The other one that it starts saves the configuration.
    assert_eq!(shown.matches("Start: restic backup --json").count(), 1, "{shown}");
    assert!(shown.lines().last().unwrap().contains(" Success, after "), "{shown}");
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
    // The proxy, where there is one, and what is reached without.
    assert!(!out.contains("Proxy:"), "{out}");
    let (one, other) = ("http://p.example:3128", "socks5://o.example:1080");
    for (https, http, straight, said) in [
        (
            json!(one),
            json!(one),
            ".lan, nas",
            "http://p.example:3128 · not for .lan, nas",
        ),
        (json!(one), Value::Null, "", "http://p.example:3128, for https"),
        (
            json!(one),
            json!(other),
            "",
            "http://p.example:3128, for https · socks5://o.example:1080, for http",
        ),
    ] {
        let told = show::system(&json!({"proxy": {"https": https, "http": http, "straight": straight}}));
        let line = told.lines().find_map(|line| line.trim().strip_prefix("Proxy:")).unwrap();
        assert_eq!(line.trim(), said, "{told}");
    }
    // What each folder is for, in words.
    let uses = ["config", "staging", "downloads", "repo", "restore"];
    let folders: Vec<Value> = uses.map(|one| json!({"use": one, "path": format!("/srv/{one}")})).to_vec();
    let told = show::system(&json!({"disks": [{"free": 1, "total": 2, "folders": folders}]}));
    assert!(!told.contains("system.use"), "{told}");
    assert!(told.contains("Files prepared for download  /srv/downloads\n"), "{told}");
    // Of one on a share whose server is off nobody can tell the room.
    let far = json!([{"use": "repo", "path": "/mnt/nas/backups"}]);
    let told = show::system(&json!({"disks": [{"free": null, "total": null, "silent": true, "folders": far}]}));
    let row = told.lines().find(|line| line.contains("/mnt/nas")).unwrap();
    let cells: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(cells[..3], ["-", "-", "-"], "{told}");
    assert!(
        row.ends_with("Local repositories  /mnt/nas/backups (does not answer)"),
        "{told}"
    );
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
    // One whose file is damaged is told beside the others.
    let repo = std::path::PathBuf::from(&bench.core.parts.store.config().repo(&bench.plan).unwrap().url);
    std::fs::write(repo.join("damaged"), list[2]["id"].as_str().unwrap()).unwrap();
    bench.core.parts.engine.drop_all_snapshot_lists().await;
    let (code, out, err) = bench.run(&["snapshots", "Data"]).await;
    assert!(code == EXIT_OK && out.contains(&id(1)) && !out.contains(&id(2)), "{out}");
    assert!(
        err.contains(&format!("damaged: {}.", id(2))) && err.contains("(QR-4060)"),
        "{err}"
    );
    std::fs::remove_file(repo.join("damaged")).unwrap();
    bench.core.parts.engine.drop_all_snapshot_lists().await;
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

/// A backup does not say that a copy is made when it waits for its disk.
#[test]
fn a_copy_that_waits_for_its_disk() {
    let names = show::Names {
        config: json!({"plans": [{"id": "mail", "name": "Mail"}], "repos": [{"id": "copy", "plan": "mail", "name": "Mail → USB"},
            {"id": "more", "plan": "mail", "name": "Mail → NAS"}]}),
    };
    let backup = json!({"id": 1, "kind": "backup", "status": "success", "plan": "mail", "repo": "mail",
        "summary": {"replicas": [{"repo": "copy", "ok": true, "waiting": "disk_absent"}, {"repo": "more", "ok": true}]}});
    let told = show::operation(&backup, &names);
    assert!(told.contains("Mail → USB: Waits for its disk"), "{told}");
    assert!(told.contains("Mail → NAS: Success"), "{told}");
}

/// A copy that has lacked the backups for long is among what needs a look, though each backup is a success.
#[tokio::test]
async fn a_copy_that_is_behind() {
    let bench = Bench::new().await;
    let far = local_storage(&bench.core.parts.store, bench.dir.path(), "far").await;
    bench
        .change(json!({"hooks": {}, "replicas": [{"storage": far, "path": "copy"}]}))
        .await;
    let copy = bench.core.parts.store.config().plan(&bench.plan).unwrap().replicas[0]
        .id
        .clone();
    bench.init(&copy).await;
    bench.ok(&["backup", "Data"]).await;
    assert!(!bench.ok(&["status"]).await.contains("is behind"));
    let known = |known: Value| {
        let history = &bench.core.parts.history;
        history.set_meta(&format!("copy:{copy}"), &known.to_string()).unwrap();
    };
    let second = 1_000_000_000_i64;
    known(json!({"has": 1_700_000_000 * second, "lacks": 1_700_086_400 * second}));
    let told = bench.ok(&["status"]).await;
    let line = told
        .lines()
        .find(|line| line.contains("is behind"))
        .unwrap_or_else(|| panic!("{told}"));
    let time = crate::clock::local_text(1_700_000_000, "%Y-%m-%d %H:%M").unwrap();
    assert_eq!(
        line.trim(),
        format!("- Data: The copy on far is behind: it has the backups up to {time} only.")
    );
    known(json!({"has": null, "lacks": 1_700_086_400 * second}));
    let told = bench.ok(&["status"]).await;
    assert!(told.contains("Data: Nothing has been copied to far yet."), "{told}");
    // On a disk that is away: what to do, and when it is brought up to date.
    let mut status = bench.json(&["status", "--json"]).await;
    status["disks"] = json!({far.clone(): {"present": false}});
    let mut config = bench.json(&["plans", "--json"]).await;
    config = json!({"plans": config, "repos": [{"id": copy, "plan": bench.plan, "storage": far, "name": "Data → far"}],
        "storages": [{"id": far, "name": "far", "on_plug": true}]});
    let names = show::Names { config: config.clone() };
    let told = show::status(&status, &names);
    assert!(told.contains("plug it in, and it is brought up to date at once."), "{told}");
    config["storages"][0]["on_plug"] = json!(false);
    let names = show::Names { config };
    let told = show::status(&status, &names);
    assert!(
        told.contains("plug it in, and the next backup brings it up to date."),
        "{told}"
    );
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

/// A newest snapshot that lacks something, here all of the files, is not restored from unseen: who names
/// none is told what is wrong with it, and how to choose. It can still be asked for.
#[tokio::test]
async fn a_newest_snapshot_that_lacks_something_is_not_taken_unseen() {
    let bench = Bench::new().await;
    let docs = bench.path("data/docs");
    bench.ok(&["backup", "Data"]).await;
    bench.ok(&["restore", "Data", &docs, "--to", "first"]).await;
    assert!(bench.dir.path().join("data/docs/a.txt").is_file());
    std::fs::remove_file(bench.dir.path().join("data/docs/a.txt")).unwrap();
    assert_eq!(bench.run(&["backup", "Data"]).await.0, EXIT_WARNING);
    for more in [&["--to", "second"][..], &["--preview"], &["--in-place"]] {
        let (code, _, err) = bench.run(&[&["restore", "Data", &docs], more].concat()).await;
        assert_eq!(code, EXIT_FAILED, "{more:?}: {err}");
        for words in [
            "lacks something that the older ones may have",
            "where there was 1 at the last good backup",
            "--snapshot ID",
        ] {
            assert!(err.contains(words), "{more:?}: {err}");
        }
    }
    assert!(
        !bench.ok(&["snapshots", "Data"]).await.contains("adopt"),
        "both are the plan's"
    );
    let list = bench.json(&["snapshots", "Data", "--json"]).await;
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["short_id"].as_str().unwrap())
        .collect();
    bench
        .ok(&["restore", "Data", &docs, "--to", "second", "--snapshot", ids[1]])
        .await;
    let back = |name: &str| {
        bench
            .dir
            .path()
            .join("restore")
            .join(name)
            .join(docs.trim_start_matches('/'))
            .join("a.txt")
    };
    assert!(back("first").is_file() && back("second").is_file());
    // Asked for, it gives what it has: the folder.
    bench
        .ok(&["restore", "Data", &docs, "--to", "third", "--snapshot", "latest"])
        .await;
    let third = back("third");
    assert!(!third.exists() && third.parent().unwrap().is_dir());
    // Whole again, it is the one again.
    std::fs::write(bench.dir.path().join("data/docs/a.txt"), "hello").unwrap();
    bench.ok(&["backup", "Data"]).await;
    bench.ok(&["restore", "Data", &docs, "--to", "fourth"]).await;
    assert!(back("fourth").is_file());
}

/// Nor is one dated later than now, by a clock that was wrong: the last backup made is another one.
#[tokio::test]
async fn a_newest_snapshot_of_the_future_is_not_taken_unseen() {
    let bench = Bench::new().await;
    let docs = bench.path("data/docs");
    bench.ok(&["backup", "Data"]).await;
    let store = &bench.core.parts.store;
    let target = store.target(store.config().repo(&bench.plan).unwrap(), None).unwrap();
    let tag = format!("--tag=qr-plan-{}", bench.plan);
    let arguments = ["backup", "--time=2096-01-01 00:00:00", &tag, "--", &docs].map(str::to_string);
    let stop = tokio_util::sync::CancellationToken::new();
    let made = bench
        .core
        .parts
        .restic
        .run(&target, &arguments, None, None, None, false, &stop)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    let list = bench.json(&["snapshots", "Data", "--json"]).await;
    for more in [&["--to", "second"][..], &["--preview"], &["--in-place"]] {
        let (code, _, err) = bench.run(&[&["restore", "Data", &docs], more].concat()).await;
        assert_eq!(code, EXIT_FAILED, "{more:?}: {err}");
        for words in ["dated 2096-01-01", "later than now: the clock was wrong", "--snapshot ID"] {
            assert!(err.contains(words), "{more:?}: {err}");
        }
    }
    let ours = list[1]["short_id"].as_str().unwrap();
    for (name, snapshot) in [("first", ours), ("second", "latest")] {
        bench
            .ok(&["restore", "Data", &docs, "--to", name, "--snapshot", snapshot])
            .await;
    }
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
    // The two files, and the folders that they are in, from the top: all new in a folder of its own.
    let new = 2 + docs.matches('/').count();
    let words = format!("Files and folders: {new}. 10 B to write, ");
    assert!(out.contains(&words) && out.ends_with(" free there.\n"), "{out}");
    let seen = bench.json(&["restore", "Data", &docs, "--preview", "--json"]).await;
    assert_eq!((&seen["add"], &seen["bytes"]), (&json!(new), &json!(10)));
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
        "copies": [{"offsite": false}, {"offsite": true, "append_only": true, "behind": true}],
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
        "2 copies, 1 off this machine, 1 append-only, 1 behind",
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

/// A storage and a plan are made, seen, changed and deleted from the terminal, as in the page.
#[tokio::test]
async fn a_storage_and_a_plan_from_the_terminal() {
    let bench = Bench::new().await;
    let store = &bench.core.parts.store;
    let papers = || {
        let config = store.config();
        config.plans.iter().find(|p| p.name.contains("apers")).cloned()
    };
    std::fs::create_dir_all(bench.path("repos/second")).unwrap();
    let location = format!("location={}", bench.path("repos/second"));
    let out = bench.ok(&["add-storage", "Second disk", &location]).await;
    let works = "Connected: the storage is reachable and ready for backups.\n";
    assert_eq!(out, format!("Second disk is made. {works}"));

    // Where it goes is asked when there is more than one storage; the rest is as in the page.
    let docs = format!("paths={}", bench.path("data/docs"));
    let (code, _, err) = bench.run(&["add-plan", "My papers (2026)", &docs]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(
        err.contains("which storage? storage=NAME, one of:") && err.contains("  Second disk"),
        "{err}"
    );
    let made = [
        "add-plan",
        "My papers (2026)",
        &docs,
        "storage=second disk",
        "excludes=*.tmp",
        "excludes=@eaDir",
    ];
    let out = bench.ok(&made).await;
    assert!(
        out.starts_with(
            "My papers (2026) is made: on Second disk, in My-papers-2026. It keeps 7 daily, 4 weekly, 12 monthly. Its next \
             backup: 2"
        ) && out.ends_with(" 03:00.\n"),
        "{out}"
    );
    // One of a folder that is a link is made, and says what its backups would be.
    let link = bench.path("data/link");
    std::os::unix::fs::symlink(bench.path("data/docs"), &link).unwrap();
    let paths = format!("paths={link}");
    let (code, out, _) = bench.run(&["add-plan", "Link", &paths, "storage=second disk"]).await;
    let told = format!("\n! {link} is a link: a backup has the link alone, and nothing of what it leads to, ");
    assert!(
        code == EXIT_WARNING && out.starts_with("Link is made: ") && out.contains(&told) && !out.contains("--create"),
        "{out}"
    );
    bench.ok(&["change-plan", "Link", &docs]).await;
    bench.ok(&["delete-plan", "Link", "--yes"]).await;
    let plan = papers().unwrap();
    assert_eq!(plan.excludes, ["*.tmp", "@eaDir"]);
    assert_eq!(
        (plan.prune_schedule.as_str(), plan.check_subset.as_str()),
        ("0 4 * * 0", "*/12")
    );
    bench.ok(&["test", "My papers (2026)"]).await;
    let (code, _, err) = bench.run(&["add-plan", "MY PAPERS (2026)", &docs, "storage=disk"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("quickrest change-plan changes it"),
        "{err}"
    );

    let out = bench.ok(&["plan", "my papers (2026)"]).await;
    let first = format!(
        "name='My papers (2026)'\nenabled=yes\n{docs}\nstorage='Second disk'\npath=My-papers-2026\nschedule='0 3 * * *'\n\
         retention.keep_daily=7\nretention.keep_monthly=12\nretention.keep_weekly=4\n"
    );
    assert!(
        out.starts_with(&first) && out.contains("\nexcludes='*.tmp'\nexcludes=@eaDir\n"),
        "{out}"
    );
    assert!(
        !out.contains("hooks.") && out.ends_with("as in a new plan: --all shows them too.\n"),
        "{out}"
    );
    let out = bench.ok(&["plan", "My papers (2026)", "--all"]).await;
    assert!(
        out.contains("\nhooks.before=\n") && out.contains("\ntags=\n") && !out.contains("--all"),
        "{out}"
    );
    assert_eq!(
        bench.json(&["plan", "My papers (2026)", "--json"]).await["path"],
        "My-papers-2026"
    );

    // What is written changes, and nothing else.
    let change = [
        "change-plan",
        "My papers (2026)",
        "name=Papers",
        "schedule=",
        "excludes-=*.tmp",
        "retention.keep_yearly=2",
        "replicas+=disk",
    ];
    assert_eq!(
        bench.ok(&change).await,
        "~ excludes: '*.tmp' @eaDir → @eaDir\n~ name: 'My papers (2026)' → Papers\n~ replicas: (none) → disk:My-papers-2026\n\
         ~ retention.keep_yearly: 0 → 2\n~ schedule: '0 3 * * *' → (none)\n\
         Papers is changed. It has no schedule: it runs only when started.\n"
    );
    let now = papers().unwrap();
    let mut expected = plan.clone();
    expected.name = "Papers".into();
    expected.schedule = String::new();
    expected.excludes = vec!["@eaDir".into()];
    expected.retention.keep_yearly = 2;
    expected.replicas.clone_from(&now.replicas);
    assert_eq!((&now, now.replicas.len()), (&expected, 1));
    let copy = now.replicas[0].id.clone();
    assert_eq!(
        bench.ok(&["change-plan", "Papers", "retries=2"]).await,
        "Papers is so already: nothing changed.\n"
    );
    let answer = bench.json(&["change-plan", "Papers", "tags+=home", "--json"]).await;
    assert_eq!(
        (&answer["plan"]["tags"], &answer["plan"]["replicas"][0]["id"]),
        (&json!(["home"]), &json!(copy))
    );
    let out = bench
        .ok(&["change-storage", "Second disk", "max_concurrent=1", "name=Second"])
        .await;
    assert_eq!(
        out,
        format!("~ max_concurrent: 4 → 1\n~ name: 'Second disk' → Second\nSecond is changed. {works}")
    );
    assert!(bench.ok(&["storage", "Second"]).await.contains("\nmax_concurrent=1\n"));

    // Moved to another place: the backups made until then are said to stay.
    let out = bench.ok(&["change-plan", "Papers", "path=moved"]).await;
    let left = "The backups made until now stay on Second, in My-papers-2026.";
    assert!(
        out.starts_with(&format!("~ path: My-papers-2026 → moved\n{left}\nPapers is changed.")),
        "{out}"
    );
    bench.ok(&["change-plan", "Papers", "path=My-papers-2026"]).await;

    // Deleted only when it is said twice; and what stays is said.
    let (code, out, err) = bench.run(&["delete-storage", "Second", "--yes"]).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    assert!(err.contains("which cannot be deleted: Papers\n"), "{err}");
    let stays = "Its backups stay on Second, in My-papers-2026; on disk, in My-papers-2026.";
    let (code, out, err) = bench.run(&["delete-plan", "papers"]).await;
    assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
    assert!(
        err.contains(stays) && err.ends_with("quickrest delete-plan papers --yes\n"),
        "{err}"
    );
    assert!(papers().is_some());
    assert_eq!(
        bench.ok(&["delete-plan", "papers", "--yes"]).await,
        format!("Papers deleted. {stays}\n")
    );
    assert!(papers().is_none() && Path::new(&bench.path("repos/second/My-papers-2026")).exists());
    let (code, ..) = bench.run(&["delete-storage", "Second"]).await;
    assert_eq!((code, store.config().storages.len()), (EXIT_USAGE, 2));
    assert_eq!(bench.json(&["delete-storage", "Second", "--yes", "--json"]).await["ok"], true);
    assert_eq!(store.config().storages.len(), 1);
    // Each is in the audit log, as every change.
    let audit = bench.audit();
    for made in ["POST /api/v1/plans by", "PUT /api/v1/storages/", "DELETE /api/v1/plans/"] {
        let by = "by \"root (sudo, anna)\" from \"the command line\": 20";
        assert!(
            audit.iter().any(|l| l.starts_with(made) && l.contains(by)),
            "{made}: {audit:?}"
        );
    }
}

/// Every line that plan --all and storage --all print can be given back to a command, by a real
/// shell, and is what it was.
#[tokio::test]
async fn what_is_shown_can_be_written_back() {
    let bench = Bench::new().await;
    bench.hook("dump", "true");
    bench
        .change(
            json!({"name": "It's \"odd\" $HOME", "excludes": ["*.iso", "a b", "'q'", "#x", "-y"], "tags": ["one", "two"],
            "schedule": "*/5 * * * *", "hooks": {"before": "dump"}, "retention": {"keep_last": 3, "keep_within": "1y2m"},
            "check_subset": "5%", "enabled": false, "replicas": [{"storage": bench.disk, "path": "copy of it"}]}),
        )
        .await;
    let store = &bench.core.parts.store;
    for (show, change, name, kind) in [
        ("plan", "change-plan", bench.plan.as_str(), "plans"),
        ("storage", "change-storage", bench.disk.as_str(), "storages"),
    ] {
        let before = store.public()[kind].clone();
        let shown = bench.ok(&[show, name, "--all"]).await;
        let words = shown
            .lines()
            .take_while(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let shell = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {words}")])
            .output()
            .unwrap();
        let read = String::from_utf8(shell.stdout).unwrap();
        // The key of a repository is another command's.
        let mut back = vec![change, name];
        back.extend(read.lines().filter(|line| !line.starts_with("own_key")));
        assert!(back.len() > 15, "{shown}");
        assert!(
            bench.ok(&back).await.ends_with(" is so already: nothing changed.\n"),
            "{shown}"
        );
        assert_eq!(store.public()[kind], before);
    }
}

/// A secret comes from a file or from another program, and is never told; it stays with its server.
#[tokio::test]
async fn secrets_of_a_storage_from_the_terminal() {
    let bench = Bench::new().await;
    let store = &bench.core.parts.store;
    // Ports that refuse: made and changed all the same, with what is wrong said.
    let port = tokio::net::TcpSocket::new_v4().unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = port.local_addr().unwrap();
    std::fs::write(bench.path("password"), "hunter2\n").unwrap();
    let kept = || {
        let config = store.config();
        let nas = config.storages.iter().find(|s| s.name == "NAS").unwrap();
        store.vault().storage_secrets(&nas.id, &nas.secret_names)
    };
    let location = format!("location=http://{address}/");
    let password = format!("secrets.RESTIC_REST_PASSWORD=@{}", bench.path("password"));
    let made = ["add-storage", "NAS", &location, "secrets.RESTIC_REST_USERNAME=me", &password];
    let (code, out, err) = bench.run(&made).await;
    let refused = format!(
        "! NAS: {} (QR-3002)\n",
        text("error.storage_refused", &[("address", address.to_string())])
    );
    assert_eq!(
        (code, out, err.as_str()),
        (EXIT_WARNING, format!("NAS is made.\n{refused}"), "")
    );
    assert_eq!(
        (
            kept()["RESTIC_REST_USERNAME"].as_str(),
            kept()["RESTIC_REST_PASSWORD"].as_str()
        ),
        ("me", "hunter2")
    );

    // Another field changes: they are kept. From another program: the other one is.
    assert_eq!(bench.run(&["change-storage", "NAS", "connections=3"]).await.0, EXIT_WARNING);
    assert_eq!(kept()["RESTIC_REST_PASSWORD"], "hunter2");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console::new(&mut out, &mut err, false).reading(|_| Ok("from a program\n".into()));
    let words = ["change-storage", "NAS", "secrets.RESTIC_REST_PASSWORD=@-"].map(String::from);
    let code = run(&words, &bench.service, &mut console, &CancellationToken::new()).await;
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, EXIT_WARNING, "{out}");
    assert_eq!(
        out,
        format!("~ secrets.RESTIC_REST_PASSWORD: changed\nNAS is changed.\n{refused}")
    );
    assert_eq!(
        (
            kept()["RESTIC_REST_USERNAME"].as_str(),
            kept()["RESTIC_REST_PASSWORD"].as_str()
        ),
        ("me", "from a program")
    );

    let shown = bench.ok(&["storage", "NAS", "--all"]).await;
    let json = bench.ok(&["storage", "NAS", "--json"]).await;
    assert!(
        shown.contains("Set, and not shown: secrets.RESTIC_REST_PASSWORD, secrets.RESTIC_REST_USERNAME\n"),
        "{shown}"
    );
    assert!(
        !shown.contains("from a program") && !json.contains("from a program"),
        "{shown}{json}"
    );

    // The user alone is changed too: it is not one of the fields that are shown.
    let (code, out, _) = bench
        .run(&["change-storage", "NAS", "secrets.RESTIC_REST_USERNAME=you"])
        .await;
    assert_eq!(
        (code, out),
        (
            EXIT_WARNING,
            format!("~ secrets.RESTIC_REST_USERNAME: changed\nNAS is changed.\n{refused}")
        )
    );
    assert_eq!(
        (
            kept()["RESTIC_REST_USERNAME"].as_str(),
            kept()["RESTIC_REST_PASSWORD"].as_str()
        ),
        ("you", "from a program")
    );

    // The standard input is one: not for two fields. And a secret is not a whole book.
    std::fs::write(bench.path("book"), "x".repeat(65_537)).unwrap();
    let book = format!("secrets.RESTIC_REST_PASSWORD=@{}", bench.path("book"));
    for (fields, says) in [
        (
            ["secrets.RESTIC_REST_PASSWORD=@-", "ca_cert=@-"],
            "ca_cert: the standard input can be read once",
        ),
        ([book.as_str(), "ca_cert="], "book is too large"),
    ] {
        let words = ["change-storage", "NAS", fields[0], fields[1]].map(String::from);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console::new(&mut out, &mut err, false).reading(|_| Ok("once\n".into()));
        let code = run(&words, &bench.service, &mut console, &CancellationToken::new()).await;
        assert_eq!((code, out.is_empty()), (EXIT_USAGE, true));
        let err = String::from_utf8(err).unwrap();
        assert!(err.contains(says), "{err}");
    }
    assert_eq!(kept()["RESTIC_REST_PASSWORD"], "from a program");

    // Not sent to another server; nor asked from a keyboard, nor twice, nor from nowhere.
    let (code, _, err) = bench.run(&["change-storage", "NAS", "location=http://127.0.0.2:1/"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("secrets.RESTIC_REST_PASSWORD: "), "{err}");
    for (words, says) in [
        (
            &["change-storage", "NAS", "secrets.RESTIC_REST_PASSWORD=@/not/there"][..],
            "cannot read /not/there",
        ),
        (
            &["change-storage", "NAS", "secrets.RESTIC_REST_PASSWORD=@-"],
            "there is no standard input",
        ),
        (
            &["change-storage", "NAS", "secrets.RESTIC_REST_PASSWORD=hunter2"],
            "every user of this machine",
        ),
        (
            &["add-storage", "X", "location=https://a:b@nas.example/"],
            "has a password in its address",
        ),
        (
            &["add-storage", "X", "name=Y", "kind=local"],
            "the name of the new storage is the first word",
        ),
    ] {
        let (code, out, err) = bench.run(words).await;
        assert_eq!((code, out.as_str()), (EXIT_USAGE, ""), "{words:?}");
        assert!(err.contains(says), "{words:?}: {err}");
    }
    let (code, _, err) = bench.run(&["add-storage", "X", "connections=1"]).await;
    assert!(code == EXIT_FAILED && err.contains("where is it? location="), "{err}");
    let (code, out, _) = bench.run(&["change-storage", "NAS", "secrets.RESTIC_REST_PASSWORD="]).await;
    assert_eq!(code, EXIT_WARNING);
    assert!(out.starts_with("~ secrets.RESTIC_REST_PASSWORD: removed\n"), "{out}");
    assert!(!kept().contains_key("RESTIC_REST_PASSWORD") && kept().contains_key("RESTIC_REST_USERNAME"));
    let log = bench.core.parts.logs.since(0);
    assert!(
        !log.iter()
            .any(|l| l.text.contains("hunter2") || l.text.contains("from a program"))
    );
}

/// A plan written as a command, or as a file, makes one that is the same but for its name and its place, whatever is
/// in it: words that a shell would take apart, what is off and is on in a new one. Its secrets are named, and not told.
#[tokio::test]
async fn a_plan_written_is_the_same_plan() {
    let bench = Bench::new().await;
    let far = local_storage(&bench.core.parts.store, bench.dir.path(), "Far away").await;
    for folder in ["data/docs/it's $HOME", "data/more"] {
        std::fs::create_dir_all(bench.path(folder)).unwrap();
    }
    bench.hook("before.sh", "exit 0");
    let at = |name: &str| bench.path(name);
    let document = json!({
        "name": "Bob's \"docs\"", "storage": bench.disk, "path": "one", "paths": [at("data/docs/it's $HOME"), at("data/more")],
        "containers": ["docker:cloud/*"], "containers_meanwhile": "stop", "containers_minutes": 15,
        "excludes": ["*.iso", "a b/*", "it's"], "iexcludes": ["*.BAK"], "exclude_larger_than": "2G", "exclude_caches": false,
        "tags": ["x", "y"], "schedule": "", "start_delay": 5, "rpo_hours": 24, "copy_days": 7, "run_missed": false,
        "retention": {"keep_last": 5, "keep_within": "1m"}, "prune_schedule": "", "check_schedule": "0 5 * * 0", "check_subset": "",
        "verify_schedule": "", "retries": 0, "retry_delay": 3, "compression": "max", "pack_size": 64, "resume": false,
        "hooks": {"before": "before.sh"}, "replicas": [{"storage": far, "path": "one"}], "enabled": false,
        "healthcheck_url": "https://hc.example.com/secret-word",
    });
    let store = &bench.core.parts.store;
    let plain = json!({"name": "Plain", "storage": bench.disk, "path": "plain", "paths": [at("data/more")]});
    for (nth, document) in [document, plain].into_iter().enumerate() {
        let plan = store.save_plan(None, &document).await.unwrap();
        let read = |name: &str| {
            let plan = store.config().plans.iter().find(|one| one.name == name).cloned().expect(name);
            let mut told = serde_json::to_value(plan).unwrap();
            for its_own in ["id", "name", "path"] {
                told.as_object_mut().unwrap().remove(its_own);
            }
            for copy in told["replicas"].as_array_mut().unwrap() {
                (copy["id"], copy["path"]) = (Value::Null, Value::Null);
            }
            told
        };
        let (code, command, said) = bench.run(&["plan", &plan.id, "--command"]).await;
        assert_eq!(code, EXIT_OK, "{said}");
        assert_eq!(
            said,
            if nth == 0 {
                "Its secrets are not in it: healthcheck_url. Add them where it is made.\n"
            } else {
                ""
            }
        );
        assert!(
            command.starts_with("sudo quickrest add-plan ") && !command.contains("secret-word"),
            "{command}"
        );
        // Read by a shell, as when it is pasted in a terminal.
        let script = format!("sudo() {{ shift; printf '%s\\0' \"$@\"; }}\nHOME=/nobody\n{command}");
        let ran = std::process::Command::new("/bin/sh").arg("-c").arg(script).output().unwrap();
        let words = String::from_utf8(ran.stdout).unwrap();
        let mut words: Vec<String> = words.split_terminator('\0').map(str::to_string).collect();
        assert_eq!(words[1], plan.name);
        words[1] = format!("Again {nth}");
        for word in &mut words {
            *word = word
                .replace("path=one", "path=two")
                .replace("path=plain", "path=two-plain")
                .replace(":one", ":two");
        }
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (code, out, err) = bench.run(&words).await;
        assert_eq!(code, EXIT_OK, "{out}{err}");
        assert_eq!(read(&plan.name), read(&format!("Again {nth}")), "{command}");
        // And as a file of configuration as code, which names the others not at all, and leaves them alone.
        let yaml = bench.ok(&["plan", &plan.id, "--yaml"]).await;
        assert!(!yaml.contains("secret-word"), "{yaml}");
        let place = if nth == 0 { "path: one" } else { "path: plain" };
        let name = yaml.lines().find(|line| line.starts_with("  - name: ")).unwrap().to_string();
        let yaml = yaml
            .replace(&name, &format!("  - name: File {nth}"))
            .replace(place, &format!("path: file-{nth}"));
        let file = bench.path("plan.yaml");
        std::fs::write(&file, yaml).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = store.config().plans.len();
        let (code, out, err) = bench.run(&["config", "apply", &file]).await;
        assert_eq!(code, EXIT_OK, "{out}{err}");
        assert_eq!(
            (store.config().plans.len(), read(&format!("File {nth}"))),
            (before + 1, read(&plan.name))
        );
    }
    let (code, _, err) = bench.run(&["storage", "disk", "--yaml"]).await;
    assert!(code == EXIT_USAGE && err.contains("no option --yaml"), "{err}");
}

/// What is said to do for a server that is not trusted yet is done as it is said, with what
/// ssh-keyscan prints: its keys are kept, and told by the fingerprints a person compares.
#[tokio::test]
async fn the_keys_of_a_server_from_the_terminal() {
    let bench = Bench::new().await;
    let kept = || {
        let config = bench.core.parts.store.config();
        let nas = config.storages.iter().find(|s| s.name == "NAS").unwrap();
        nas.options.get("host_keys").cloned().unwrap_or_default()
    };
    bench
        .run(&[
            "add-storage",
            "NAS",
            "kind=sftp",
            "options.host=nas.example",
            "options.user=me",
        ])
        .await;
    assert_eq!(kept(), "");

    let keys = ["ssh-rsa", "ssh-ed25519"].map(crate::hostkeys::tests::sample);
    let lines: Vec<String> = keys
        .iter()
        .map(|key| {
            let key = crate::hostkeys::to_option(std::slice::from_ref(key));
            format!("# nas.example:22 SSH-2.0-OpenSSH_10.0\nnas.example {key}\n")
        })
        .collect();
    std::fs::write(bench.path("nas.keys"), lines.concat()).unwrap();
    let said = show::test_failure(&json!({"state": "failed", "code": "host_key_unknown"})).unwrap();
    assert!(said.contains("ssh-keyscan [-p PORT] HOST > FILE"), "{said}");
    let command = said.lines().last().unwrap().strip_prefix("quickrest ").unwrap();
    let words: Vec<String> = command
        .split(' ')
        .map(|word| word.replace("STORAGE", "NAS").replace("FILE", &bench.path("nas.keys")))
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (_, out, err) = bench.run(&words).await;
    assert_eq!((kept(), err.as_str()), (crate::hostkeys::to_option(&keys), ""));
    let fingerprints: Vec<String> = keys
        .iter()
        .map(|key| format!("    {} {}\n", key.kind, crate::hostkeys::fingerprint(&key.blob)))
        .collect();
    let told = format!("~ options.host_keys: changed to\n{}NAS is changed.", fingerprints.concat());
    assert!(out.starts_with(&told), "{out}");
    let shown = bench.ok(&["storage", "NAS"]).await;
    assert!(
        shown.contains(&format!("\nServer's host key:\n{}", fingerprints.concat())),
        "{shown}"
    );

    // A server that did not answer leaves an empty file: the keys stay. Taken away on purpose, they go.
    std::fs::write(bench.path("nas.keys"), "").unwrap();
    let (code, out, err) = bench.run(&words).await;
    assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
    assert!(
        err.contains("there is nothing in ") && err.contains("options.host_keys=\n"),
        "{err}"
    );
    assert_eq!(kept(), crate::hostkeys::to_option(&keys));
    let (_, out, _) = bench.run(&["change-storage", "NAS", "options.host_keys="]).await;
    assert!(out.starts_with("~ options.host_keys: removed\nNAS is changed."), "{out}");
    assert_eq!(kept(), "");
}

/// A new storage starts as the page starts it: what is deleted there is gone, unless the command says otherwise.
#[tokio::test]
async fn a_new_storage_starts_as_in_the_page() {
    let bench = Bench::new().await;
    std::fs::write(bench.path("password"), "a-made-up-one").unwrap();
    let password = format!("secrets.pass=@{}", bench.path("password"));
    let made = async |name: &str, more: &[&str]| {
        let words = [&["add-storage", name, "kind=mega", "options.user=me", &password], more].concat();
        bench.run(&words).await;
        let config = bench.core.parts.store.config();
        let storage = config.storages.iter().find(|storage| storage.name == name);
        storage.expect(name).options.get("hard_delete").cloned()
    };
    assert_eq!(made("Cloud", &[]).await.as_deref(), Some("true"));
    assert_eq!(made("Kept", &["options.hard_delete=false"]).await.as_deref(), Some("false"));
    let shown = bench.ok(&["storage", "Cloud"]).await;
    assert!(shown.contains("options.hard_delete=true\n"), "{shown}");
}

/// The list says which snapshot was made before a restore over the files, for that to be undone.
#[test]
fn what_a_restore_can_be_undone_from_is_marked() {
    let one =
        |id: &str, more: &str| json!({"id": id.repeat(64), "plan": "main0000", "time": "2026-12-31T10:00:00Z", more: true});
    let all = json!([one("a", "none"), one("b", "before_restore"), one("c", "pinned")]);
    let told = show::snapshots(&all, "main0000");
    let of = |id: &str| {
        told.lines()
            .find(|line| line.starts_with(&id.repeat(8)))
            .unwrap()
            .trim_end()
            .to_string()
    };
    assert!(
        of("b").ends_with(" Before a restore") && of("c").ends_with(" pinned"),
        "{told}"
    );
    assert!(!of("a").contains("restore"), "{told}");
}

/// A folder that a plan does not back up any more goes from its backups too, in time, for the retention counts all of them
/// together: the command that takes it out says so, and that it stays where nothing is removed.
#[tokio::test]
async fn a_folder_taken_out_of_a_plan_is_told() {
    let bench = Bench::new().await;
    let [docs, films, music] = ["docs", "films", "docs/music"].map(|name| bench.path(&format!("data/{name}")));
    for folder in [&films, &music] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let change = |fields: &[&str]| {
        let words: Vec<String> = ["change-plan", "Data"]
            .iter()
            .chain(fields)
            .map(ToString::to_string)
            .collect();
        let bench = &bench;
        async move { bench.run(&words.iter().map(String::as_str).collect::<Vec<_>>()).await }
    };
    let go = "New snapshots will not have it, and the older ones go in time: ";
    let stay = "The snapshots that hold it keep it. New ones will not have it.\n";
    let paths = |paths: &[&String]| paths.iter().map(|path| format!("paths={path}")).collect::<Vec<_>>();
    // A part of what it has: the rest goes.
    let (_, out, _) = change(&[&format!("paths={docs}")]).await;
    assert!(out.contains(&format!("\n! {}: {go}", bench.path("data"))), "{out}");
    // One more, or one that another one holds: nothing to say.
    for now in [paths(&[&docs, &films, &music]), paths(&[&films, &docs])] {
        let (code, out, _) = change(&now.iter().map(String::as_str).collect::<Vec<_>>()).await;
        assert!(code == EXIT_OK && !out.contains("! "), "{out}");
    }
    // The next stage in the place of the first ones.
    let (code, out, _) = change(&paths(&[&music]).iter().map(String::as_str).collect::<Vec<_>>()).await;
    assert!(
        code == EXIT_OK && out.contains(&format!("\n! {films}, {docs}: {go}")) && out.contains("\nData is changed."),
        "{out}"
    );
    // Where the plan leaves them where they are, or nothing is removed, they stay.
    let (_, out, _) = change(&[&format!("paths={films}"), "path=elsewhere"]).await;
    assert!(out.contains(&format!("\n! {music}: {stay}")), "{out}");
    let (_, out, _) = change(&[&format!("paths={docs}"), "forget=no"]).await;
    assert!(out.contains(&format!("\n! {films}: {stay}")), "{out}");
}

/// A configuration that comes back on another machine names the folders that root has not let QuickRest use there, with the
/// command that does.
#[test]
fn folders_that_are_closed_on_a_new_machine() {
    let outside = |path: &str| json!({"code": "path_outside_roots", "field": "paths", "params": {"path": path}});
    let config = |plans: Value, storages: Value| Names {
        config: json!({"plans": plans, "storages": storages}),
    };
    let plans = json!([{"problems": [outside("/srv/my photos"), outside("/opt/app")]}, {"problems": [outside("/opt/app"), {"code": "other"}]}, {"problems": []}]);
    let storages = json!([{"location": "/mnt/backup", "problems": [{"code": "repo_outside_roots", "field": "location", "params": {}}]}, {"location": "/srv/x", "problems": []}]);
    assert_eq!(
        show::not_allowed(&config(plans, storages)),
        "! On this machine QuickRest may not back up /opt/app, '/srv/my photos'. To let it: sudo quickrest allow --restart /opt/app '/srv/my photos'\n\
         ! On this machine QuickRest may not keep backups in /mnt/backup. To let it: sudo quickrest allow --restart --storage /mnt/backup\n"
    );
    let fine = config(json!([{"problems": []}]), json!([{}]));
    assert_eq!(show::not_allowed(&fine) + &show::hooks_missing(&fine), "");
    // Nor do the programs that its plans run come back with it.
    let hook = |hook: &str| json!({"code": "hook_unknown", "field": "hooks.before", "params": {"hook": hook}});
    let plans = json!([{"problems": [hook("stop-app"), hook("note")]}, {"problems": [hook("stop-app")]}]);
    let names = config(plans, json!([]));
    let told = show::hooks_missing(&names);
    assert!(
        told.starts_with("! ") && told.contains(": note, stop-app. ") && told.ends_with('\n'),
        "{told}"
    );
    assert!(show::recovered(&json!({}), &names, false).contains(&told));
}

/// What a plan leaves in a storage opens with a key of its own only as long as somebody has it: the next recovery kit has not.
#[tokio::test]
async fn the_key_of_what_is_left_behind() {
    let bench = Bench::new().await;
    let far = local_storage(&bench.core.parts.store, bench.dir.path(), "far").await;
    let goes = "A key of its own opens them, which the next recovery kit will not have any more: ";
    let copies = json!([{"storage": far, "path": "copy", "own_key": true, "password": "a-key-of-its-own"}]);
    for (replicas, own) in [
        (json!([{"storage": far, "path": "copy"}]), false),
        (json!([]), false),
        (copies, true),
    ] {
        bench.change(json!({"replicas": replicas})).await;
        let (code, _, err) = bench.run(&["delete-plan", "Data"]).await;
        assert!(
            code == EXIT_USAGE && err.contains("Its backups stay on disk, in main"),
            "{err}"
        );
        assert_eq!(err.contains(goes), own, "{err}");
    }
    let (_, out, _) = bench.run(&["change-plan", "Data", "replicas="]).await;
    let stay = "\n! The copies made so far stay in far / copy. No new one is made there. ";
    assert!(out.contains(&format!("{stay}{goes}")), "{out}");
    bench.ok(&["change-plan", "Data", "replicas=far:copy2"]).await;
    let (_, out, _) = bench.run(&["change-plan", "Data", "replicas="]).await;
    assert!(
        out.contains("! The copies made so far stay in far / copy2. ") && !out.contains(goes),
        "{out}"
    );
}

/// Before the snapshots of others become a plan's, the terminal names the folders of theirs that no backup has any more once
/// the retention took the older ones away: those that the plan does not back up.
#[test]
fn what_no_backup_has_once_all_are_the_plans() {
    let one = |plan: Value, paths: &[&str]| json!({"plan": plan, "paths": paths});
    let names = |more: Value| {
        let mut plan = json!({"id": "p", "paths": ["/srv/docs"], "forget": true, "retention": {"keep_daily": 7}});
        plan.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        show::Names {
            config: json!({"plans": [plan]}),
        }
    };
    let said = |snapshots: Value, more: Value| show::adopted("p", &snapshots, &names(more));
    let others = [
        one(Value::Null, &["/srv/docs/old", "/srv/photos"]),
        one(json!("another"), &["/srv/films"]),
        one(Value::Null, &["/srv/photos"]),
    ];
    let text = said(json!(others), json!({})).unwrap();
    assert!(
        text.contains("This plan does not back up /srv/films, /srv/photos: then no backup has that any more."),
        "{text}"
    );
    // Of a plan that has backups, what the last one has.
    let mine = [
        one(json!("p"), &["/srv/photos", "/srv/films/new"]),
        others[0].clone(),
        others[1].clone(),
    ];
    assert!(
        said(json!(mine), json!({}))
            .unwrap()
            .contains("does not back up /srv/docs/old, /srv/films: ")
    );
    // The same folders, or a plan that keeps everything: nothing goes.
    assert_eq!(said(json!([one(Value::Null, &["/srv/docs"])]), json!({})), None);
    for keeps_all in [json!({"forget": false}), json!({"retention": {}})] {
        assert_eq!(said(json!(others), keeps_all), None);
    }
    let many: Vec<Value> = (0..8).map(|n| one(Value::Null, &[&format!("/srv/{n}")])).collect();
    assert!(said(json!(many), json!({})).unwrap().contains("/srv/3, /srv/4 and 3 more: "));
}

/// Of a folder that is not there, a name with a slip in it perhaps, a plan says so as it is saved, and not at its first
/// backup.
#[tokio::test]
async fn a_folder_that_is_not_there_is_told_at_once() {
    let bench = Bench::new().await;
    let docs = bench.path("data/docs");
    let (gone, both) = (bench.path("data/gone"), format!("{docs},{docs}"));
    let words = ["change-plan", "Data", &format!("paths+={gone}"), &format!("paths+={both}")];
    let (code, out, _) = bench.run(&words).await;
    let told = format!("\n! Not there now, a backup would leave them out: {gone}, {both}\n");
    assert!(code == EXIT_WARNING && out.ends_with(&told), "{out}");
    let answer = bench.json(&["change-plan", "Data", &format!("paths={docs}"), "--json"]).await;
    assert_eq!((&answer["missing"], &answer["links"]), (&json!([]), &json!([])));
    let (code, out, _) = bench.run(&["add-plan", "New", &format!("paths={gone}")]).await;
    assert!(
        code == EXIT_WARNING && out.ends_with(&format!(": {gone}\n")) && !out.contains("--create"),
        "{out}"
    );
}

/// What a command may not change, and what it says to who tries.
#[tokio::test]
async fn a_plan_a_command_may_not_change() {
    let bench = Bench::with(Some("own.yaml")).await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let plan = || bench.core.parts.store.config().plan(&bench.plan).unwrap().clone();
    let before = plan();
    std::fs::write(bench.path("key"), "another key\n").unwrap();
    let key = format!("password=@{}", bench.path("key"));
    for (words, code, says) in [
        (
            &["change-plan", "Data", "retention.keep_daily=1"][..],
            EXIT_FAILED,
            "This lets the retention remove snapshots that the plan keeps now.\nquickrest: nothing was done: it needs the password",
        ),
        (
            &["change-plan", "Data", "paths+=/etc"],
            EXIT_FAILED,
            "\n  /etc\nBACKUP_ROOTS is /",
        ),
        (
            &["change-plan", "Data", "storage=Tape"],
            EXIT_FAILED,
            "storage: there is no storage \"Tape\"",
        ),
        (&["change-plan", "Data", "schedule=at night"], EXIT_FAILED, "schedule: "),
        (&["change-plan", "Data"], EXIT_USAGE, "usage: quickrest change-plan"),
        (&["change-plan", "Data", "shedule=x"], EXIT_USAGE, "is it schedule?"),
        (&["change-plan", "Data", &key], EXIT_USAGE, "is changed in the page"),
        (
            &["change-plan", "Other", "retries=1"],
            EXIT_FAILED,
            "there is no plan \"Other\"",
        ),
        (
            &["delete-storage", "disk", "--yes"],
            EXIT_FAILED,
            "which cannot be deleted: Data",
        ),
        (&["add-storage", "X", "location=/etc"], EXIT_FAILED, "\nREPO_ROOTS is /"),
    ] {
        let (ended, out, err) = bench.run(words).await;
        assert_eq!((ended, out.as_str()), (code, ""), "{words:?}: {err}");
        assert!(err.contains(says), "{words:?}: {err}");
    }
    assert_eq!(plan(), before);
    // The file of configuration as code has the last word on what it names.
    let data = bench.path("data");
    let text = format!("plans:\n  - name: Data\n    storage: disk\n    path: main\n    paths: [{data}]\n    forget: false\n");
    bench.configuration("own.yaml", &text, true);
    bench.ok(&["config", "apply"]).await;
    for words in [&["change-plan", "Data", "retries=1"][..], &["delete-plan", "Data", "--yes"]] {
        let (code, _, err) = bench.run(words).await;
        assert!(
            code == EXIT_FAILED && err.contains("The file of configuration as code sets this"),
            "{err}"
        );
    }
    assert_eq!(plan().retries, 2);
}

/// A storage is used by a plan for its repository, for a copy, or for the files it backs up; and
/// what failed is told but for what waits for its disk.
#[test]
fn who_uses_a_storage_and_what_failed() {
    let plan = |name: &str, storage: &str, source: &str, copy: &str| json!({"name": name, "storage": storage, "source": source, "replicas": [{"storage": copy, "path": "x"}]});
    let names = Names {
        config: json!({"plans": [plan("One", "a", "", "b"), plan("Two", "b", "c", "b"), plan("Three", "b", "", "a")]}),
    };
    for (storage, plans) in [
        ("a", vec!["One", "Three"]),
        ("b", vec!["One", "Two", "Three"]),
        ("c", vec!["Two"]),
        ("d", vec![]),
    ] {
        assert_eq!(show::users(storage, &names), plans, "{storage}");
    }
    let (ok, bad, away) = (
        json!({"state": "ok"}),
        json!({"state": "failed"}),
        json!({"state": "failed", "waiting": "disk_absent"}),
    );
    let answer = json!({"tested": {"r1": ok, "r2": bad, "r3": away}});
    assert_eq!(items::failing(Kind::Plan, &answer), [("r2".to_string(), &bad)]);
    for (tested, failed) in [(&ok, 0), (&bad, 1), (&away, 0), (&Value::Null, 0)] {
        assert_eq!(items::failing(Kind::Storage, &json!({"tested": tested})).len(), failed);
    }
    // The page's words, then what is done from here, or where the program's own words are.
    for (code, here) in [
        ("storage_auth", ""),
        ("host_key_unknown", "options.host_keys=@FILE"),
        ("cert_untrusted", "ca_cert=@FILE"),
        ("rclone_failed", "quickrest log --source rclone"),
        ("restic_failed", "quickrest log --source restic"),
    ] {
        let told = show::test_failure(&json!({"state": "failed", "code": code})).unwrap();
        let words = show::error_words(code, &Value::Null);
        let more = told.strip_prefix(&words).unwrap_or_else(|| panic!("{told}"));
        assert_eq!(more.is_empty(), here.is_empty(), "{told}");
        assert!(more.ends_with(here), "{told}");
    }
    // With what it said, the log is not to be opened.
    let said = json!({"state": "failed", "code": "rclone_failed", "params": {"text": "no such thing"}});
    let words = format!("{} (no such thing) (QR-3044)", text("error.rclone_failed", &[]));
    assert_eq!(show::test_failure(&said).unwrap(), words);
}

/// On a storage where the first folder is a bucket or a share, a new plan goes in one: in that of the plans
/// that are there, else in the only one, else the command has to say which. So does a copy.
#[tokio::test]
async fn a_new_plan_goes_in_a_bucket_or_a_share() {
    let bench = Bench::new().await;
    let docs = format!("paths={}", bench.path("data/docs"));
    let s3 = |name: &str, tops: &str| {
        let endpoint = format!("options.endpoint=https://{tops}.lan");
        [
            "add-storage".to_string(),
            name.to_string(),
            "kind=s3".into(),
            "options.provider=Other".into(),
            endpoint,
        ]
    };
    for (name, tops) in [("One", "tops-backups"), ("Two", "tops-home-work"), ("Closed", "closed-mine")] {
        let line = s3(name, tops);
        bench.run(&line.iter().map(String::as_str).collect::<Vec<_>>()).await;
    }
    let share = [
        "add-storage",
        "Share",
        "kind=smb",
        "options.host=tops-media.lan",
        "options.user=u",
    ];
    bench.ok(&share).await;
    let paths = async |line: &[&str]| -> Vec<String> {
        let made = bench.json(&[line, &[docs.as_str(), "--json"]].concat()).await["plan"].clone();
        let copies = made["replicas"].as_array().cloned().unwrap_or_default();
        std::iter::once(&made)
            .chain(&copies)
            .map(|place| place["path"].as_str().unwrap().to_string())
            .collect()
    };
    // The only one there is; the copy in its own.
    assert_eq!(
        paths(&["add-plan", "My papers", "storage=One", "replicas=Share", "replicas=disk"]).await,
        ["backups/My-papers", "media/My-papers", "My-papers"]
    );
    // Of two, somebody says which; from then on it is the one that the plans use.
    for (storage, has) in [("Two", "\nIt has: home, work"), ("Closed", "")] {
        let (code, _, err) = bench
            .run(&["add-plan", "Letters", &docs, &format!("storage={storage}")])
            .await;
        let said = format!(
            "on {storage} the first folder is the bucket, which has to be there already: path=my-bucket/Letters{has}\n"
        );
        assert_eq!((code, err), (1, format!("quickrest: {said}")));
    }
    let (_, _, err) = bench
        .run(&["add-plan", "Letters", &docs, "storage=One", "replicas=Two"])
        .await;
    assert!(
        err.contains("already: replicas=Two:my-bucket/Letters\nIt has: home, work"),
        "{err}"
    );
    assert_eq!(
        paths(&["add-plan", "Letters", "storage=Two", "path=work/letters", "replicas=One"]).await,
        ["work/letters", "backups/letters"]
    );
    assert_eq!(paths(&["add-plan", "Bills", "storage=Two"]).await, ["work/Bills"]);
    // What is written stays as it is.
    assert_eq!(
        paths(&["add-plan", "Else", "storage=One", "path=backups/a/b", "replicas=Two:home/c"]).await,
        ["backups/a/b", "home/c"]
    );
}

/// Where the backups have no key yet, making a plan says how to set one.
#[tokio::test]
async fn a_plan_needs_the_key_of_the_backups() {
    let names = Names {
        config: json!({"roots": {"backup": [], "repo": []}}),
    };
    let refused = |code: &str, field: &str| json!({"error": "invalid_config", "problems": [{"field": field, "code": code, "params": {}}]});
    let told = show::not_saved(&refused("global_key_unset", "own_key"), &names);
    assert!(
        told.contains("No global encryption key") && told.ends_with("quickrest config apply FILE"),
        "{told}"
    );
    let told = show::not_saved(&refused("path_outside_roots", "paths"), &names);
    let how = "\nBACKUP_ROOTS is not set. To let a folder in: quickrest allow --restart FOLDER";
    assert!(told.contains(how), "{told}");
}

/// A new plan of the terminal is that of the page: what is written in one place is in the other.
#[tokio::test]
async fn a_new_plan_is_the_pages() {
    let bench = Bench::new().await;
    let page = include_str!("../../web/views/editor.js");
    let page = &page[page.find("function newPlanDocument(").unwrap()..];
    let page = &page[..page.find("\n}\n").unwrap()];
    let docs = format!("paths={}", bench.path("data/docs"));
    let made = bench.json(&["add-plan", "New", &docs, "--json"]).await["plan"].clone();
    let mut compared = 0;
    for line in page.lines() {
        let Some((name, value)) = line.trim().trim_end_matches(',').split_once(": ") else {
            continue;
        };
        // Those that are a value alone: not the storage, the name and the like.
        if let Ok(value) = serde_json::from_str::<Value>(value)
            && !["name", "path", "paths"].contains(&name)
        {
            assert_eq!(made[name], value, "{name}");
            compared += 1;
        }
    }
    assert!(compared > 20, "{compared} fields of the page were read");
    let kept = &made["retention"];
    assert_eq!(
        (&kept["keep_daily"], &kept["keep_weekly"], &kept["keep_monthly"]),
        (&json!(7), &json!(4), &json!(12))
    );
}

/// What the last backup changed is told beside the one before it of the same plan, or of the same folders: not beside that
/// of another job that wrote into the same repository.
#[test]
fn a_snapshot_is_compared_with_one_of_its_own() {
    let of = |plan: Option<&str>, folder: &str| json!({"plan": plan, "paths": [folder]});
    let (own, gone, alone) = (Some("aaaa0000"), Some("gone0000"), None);
    for (list, pair) in [
        (vec![], None),
        (vec![of(own, "/a")], Some((0, None))),
        // Of the plan first, whatever its folders were; films are of another job.
        (
            vec![of(alone, "/films"), of(own, "/a"), of(alone, "/a"), of(own, "/b")],
            Some((1, Some(3))),
        ),
        // The first of a plan made again, beside the last of the one before it.
        (
            vec![of(own, "/a"), of(alone, "/films"), of(gone, "/a"), of(gone, "/a")],
            Some((0, Some(2))),
        ),
        (vec![of(own, "/a"), of(gone, "/b")], Some((0, None))),
        // None of the plan yet.
        (
            vec![of(alone, "/films"), of(alone, "/a"), of(alone, "/films")],
            Some((0, Some(2))),
        ),
    ] {
        assert_eq!(super::compared(&list, "aaaa0000"), pair, "{list:?}");
    }
}

/// How a made up service answers a save, by its number: the status, None for never.
type Answers = fn(usize) -> Option<u16>;

/// A service made up for a test, on a socket of its own: a plan "Docs", which somebody else
/// changes after the first request to save it; the documents it is sent.
fn made_up(dir: &Path, answers: Answers, gone_after: usize) -> (Service, Arc<std::sync::Mutex<Vec<Value>>>) {
    use axum::Json;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::{get, put};
    type Seen = State<Arc<std::sync::Mutex<Vec<Value>>>>;
    let sent: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
    // It answers no question once it has been sent gone_after documents.
    let there = move |sent: &Seen| {
        if sent.lock().unwrap().len() < gone_after {
            StatusCode::OK
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let config = move |sent: Seen| async move {
        let changed = !sent.lock().unwrap().is_empty();
        let plan = json!({"id": "abcd1234", "name": "Docs", "rev": if changed { "two" } else { "one" }, "schedule": "0 3 * * *",
            "excludes": if changed { json!(["*.iso"]) } else { json!([]) }, "enabled": true});
        (there(&sent), Json(json!({"plans": [plan], "storages": [], "repos": []})))
    };
    let status = move |sent: Seen| async move { (there(&sent), Json(json!({"plans": []}))) };
    let save = move |sent: Seen, Json(body): Json<Value>| async move {
        let turn = {
            let mut sent = sent.lock().unwrap();
            sent.push(body.clone());
            sent.len()
        };
        match answers(turn) {
            Some(200) => (StatusCode::OK, Json(json!({"plan": body, "tested": {}}))),
            Some(_) => (StatusCode::CONFLICT, Json(json!({"error": "changed_elsewhere"}))),
            None => std::future::pending().await,
        }
    };
    let router = axum::Router::new()
        .route("/api/v1/config", get(config))
        .route("/api/v1/status", get(status))
        .route("/api/v1/plans/abcd1234", put(save))
        .with_state(Arc::clone(&sent));
    let socket = dir.join("made-up.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let who = "root".to_string();
    let gateway = "/nonexistent/web/cli.sock".into();
    let place = Place::here();
    let service = Service {
        socket,
        gateway,
        who,
        place,
    };
    (service, sent)
}

/// Change the schedule of the plan of a made up service: the exit code, what was printed, the errors.
async fn reschedule(service: &Service, stop: &CancellationToken) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let words = ["change-plan", "Docs", "schedule=0 4 * * *"].map(String::from);
    let code = run(&words, service, &mut Console::new(&mut out, &mut err, false), stop).await;
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// A plan changed by somebody else in the instant between the two requests of a command: what was
/// written holds for the plan as it is by then, and the other change stays.
#[tokio::test]
async fn a_change_made_meanwhile_is_kept() {
    let answers: [(Answers, u8); 2] = [
        (|turn| Some(if turn == 1 { 409 } else { 200 }), EXIT_OK),
        (|_| Some(409), EXIT_FAILED),
    ];
    for (answers, code) in answers {
        let dir = tempfile::tempdir().unwrap();
        let (service, sent) = made_up(dir.path(), answers, 9);
        let (ended, out, err) = reschedule(&service, &CancellationToken::new()).await;
        assert_eq!(ended, code, "{out}{err}");
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!((&sent[0]["rev"], &sent[1]["rev"]), (&json!("one"), &json!("two")));
        assert_eq!(
            (&sent[1]["excludes"], &sent[1]["schedule"]),
            (&json!(["*.iso"]), &json!("0 4 * * *"))
        );
        if code == EXIT_OK {
            assert!(
                out.starts_with("~ schedule: '0 3 * * *' → '0 4 * * *'\nDocs is changed."),
                "{out}"
            );
        } else {
            assert!(err.contains("Changed elsewhere"), "{err}");
        }
    }
}

/// What was saved is told as saved, also when the service is gone right after (an update); and
/// Ctrl+C while it saves says that it goes on.
#[tokio::test]
async fn a_save_is_told_as_it_went() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _) = made_up(dir.path(), |_| Some(200), 1);
    let (code, out, err) = reschedule(&service, &CancellationToken::new()).await;
    assert_eq!((code, err.as_str()), (EXIT_OK, ""));
    assert!(
        out.ends_with("Docs is changed. When it runs next is in quickrest status.\n"),
        "{out}"
    );

    let dir = tempfile::tempdir().unwrap();
    let (service, sent) = made_up(dir.path(), |_| None, 9);
    let stop = CancellationToken::new();
    let leave = async {
        while sent.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stop.cancel();
    };
    let ((code, out, err), ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(reschedule(&service, &stop), leave)
    })
    .await
    .expect("it leaves");
    assert_eq!((code, out.as_str()), (EXIT_LEFT, ""));
    assert!(err.starts_with("The service goes on with it."), "{err}");
}

/// The commands on plans and storages in the documentation and in the help are written as they
/// are taken: read by a shell, with fields that are there.
#[test]
fn the_documented_commands_are_taken() {
    // What any file of an example holds: a text, which a server's keys are too.
    let key = crate::hostkeys::to_option(&[crate::hostkeys::tests::sample("ssh-ed25519")]);
    // The storages they name.
    let storages = ["Backup disk", "Offsite", "Cloud", "NAS"].map(|name| {
        let document = json!({"name": name, "kind": "local", "location": "/srv"});
        let id = format!("{:x<8}", name.to_lowercase().replace(' ', ""));
        crate::config::storage_from_json(&document, &id[..8], None).unwrap()
    });
    let names = Names {
        config: json!({"storages": storages}),
    };
    let mut texts = vec![include_str!("../../docs/reference/cli.md").to_string()];
    texts.extend(COMMANDS.iter().map(command_help));
    let mut seen = std::collections::BTreeSet::new();
    for line in texts.concat().replace("\\\n", " ").lines() {
        // A line of an example, not of a sentence: it starts with the command, or ends with it after a pipe.
        let line = line.trim();
        let Some(words) = ["sudo quickrest ", "quickrest ", "systemd-ask-password | sudo quickrest "]
            .iter()
            .find_map(|start| line.strip_prefix(start))
        else {
            continue;
        };
        let name = words.split(' ').next().unwrap_or_default();
        // A dry run takes the fields of a plan, as change-plan does.
        let (verb, one) = if name == "dry-run" {
            ("dry", "plan")
        } else {
            name.split_once('-').unwrap_or_default()
        };
        if !["plan", "storage", "settings"].contains(&one) {
            continue;
        }
        if !line.contains('=') && verb != "delete" || line.contains("FIELD") || line.contains("...") {
            continue;
        }
        let shell = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {words}")])
            .output()
            .unwrap();
        let words: Vec<String> = String::from_utf8(shell.stdout).unwrap().lines().map(String::from).collect();
        let asked = Asked::read(&words).unwrap_or_else(|why| panic!("{line}: {why}"));
        let (kind, from) = match one {
            "plan" => (Kind::Plan, 1),
            "storage" => (Kind::Storage, 1),
            _ => (Kind::Settings, 0),
        };
        if verb != "delete" {
            let given = fields::read(kind, &asked.words[from..], &mut |_| Ok(key.clone()));
            let given = given.unwrap_or_else(|why| panic!("{line}: {why}"));
            let mut document = match (kind, verb) {
                (Kind::Plan, _) => {
                    json!({"name": asked.word(0), "storage": storages[0].id, "path": "x", "paths": ["/x"], "excludes": ["*.tmp"]})
                }
                (Kind::Storage, "add") => json!({"name": asked.word(0)}),
                (Kind::Storage, _) => json!({"name": asked.word(0), "kind": "rclone", "rclone_type": "b2"}),
                (Kind::Settings, _) => serde_json::to_value(crate::config::Settings::default()).unwrap(),
            };
            // What they make is what the service takes, checked as it checks a save.
            fields::apply(kind, &mut document, &given, &names).unwrap_or_else(|why| panic!("{line}: {why}"));
            let problems = match kind {
                Kind::Plan => crate::config::plan_from_json(&document, "bbbbbbbb", None, &storages, &[], None).err(),
                Kind::Storage => crate::config::storage_from_json(&document, "aaaaaaaa", None).err(),
                Kind::Settings => crate::config::settings_from_json(&document).err(),
            };
            assert_eq!(problems, None, "{line}");
        }
        seen.insert(name.to_string());
    }
    assert!(
        [
            "add-plan",
            "add-storage",
            "change-plan",
            "change-storage",
            "delete-plan",
            "change-settings",
            "dry-run"
        ]
        .iter()
        .all(|name| seen.contains(*name)),
        "{seen:?}"
    );
}

/// The commands that the program names in what it says are its own, with options they have.
#[test]
fn the_commands_it_names_are_its_own() {
    let sources = [
        include_str!("mod.rs"),
        include_str!("show.rs"),
        include_str!("items.rs"),
        include_str!("settings.rs"),
        include_str!("people.rs"),
        include_str!("person.rs"),
        include_str!("protected.rs"),
        include_str!("fields.rs"),
        include_str!("table.rs"),
        include_str!("../declared.rs"),
        include_str!("../main.rs"),
    ];
    let setup = SETUP.iter().map(|(takes, _)| takes.trim_end_matches(" FILE"));
    let mut names: Vec<&str> = COMMANDS.iter().map(|command| command.name).collect();
    names.extend(setup.chain(["help"]));
    let mut seen = std::collections::BTreeSet::new();
    let code = |line: &&str| !line.trim_start().starts_with("//");
    for line in sources.concat().lines().filter(code) {
        for said in line.split("quickrest ").skip(1) {
            // "sudo quickrest ..." and "quickrest alone, without a command" name none of them.
            if !said.starts_with(|c: char| c.is_ascii_lowercase()) || said.starts_with("alone, ") {
                continue;
            }
            // "change-{one}" is both change-plan and change-storage.
            let said = &said.replace("{one}", "plan");
            let ends = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-');
            let named = |name: &&&str| said.strip_prefix(**name).is_some_and(ends);
            let name = names.iter().find(named).unwrap_or_else(|| panic!("{line}"));
            let choices = COMMANDS
                .iter()
                .find(|one| one.name == *name)
                .map_or(&[][..], |one| one.choices);
            // Its options: those before the sentence goes on with something else.
            let sentence = said.split([':', '.', ',', ')', '\\', '"']).next().unwrap_or_default();
            // What follows the plan of "restic" is restic's.
            let options = sentence.split(' ').filter(|_| *name != "restic");
            for option in options.filter_map(|word| word.strip_prefix("--")) {
                assert!(choices.iter().any(|choice| choice.name == option), "{line}");
            }
            seen.insert(*name);
        }
    }
    assert!(seen.len() > 12, "{seen:?}");
}

/// The settings seen and changed from the terminal: what is written changes, and nothing else.
#[tokio::test]
async fn the_settings_from_the_terminal() {
    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let store = &bench.core.parts.store;
    let shown = bench.ok(&["settings"]).await;
    for line in [
        "instance_name=\n",
        "notify_on=failure\n",
        "state_copies=14\n",
        "summary_schedule='0 8 * * 1'\n",
    ] {
        assert!(shown.contains(line), "{shown}");
    }
    assert!(
        !shown.contains("Set, and not shown") && !shown.contains("global_key"),
        "{shown}"
    );

    // What is shown is what is taken: written back whole, it changes nothing.
    let mut words = vec!["change-settings".to_string()];
    let shell = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            &format!("printf '%s\\n' {}", shown.lines().collect::<Vec<_>>().join(" ")),
        ])
        .output()
        .unwrap();
    words.extend(String::from_utf8(shell.stdout).unwrap().lines().map(String::from));
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert!(words.len() > 15, "{words:?}");
    let before = store.config().settings.clone();
    assert_eq!(bench.ok(&words).await, "The settings are so already: nothing changed.\n");
    assert_eq!(store.config().settings, before);

    std::fs::write(bench.path("address"), "https://ntfy.example/hunter2\n").unwrap();
    let address = format!("notify_url=@{}", bench.path("address"));
    let changed = bench
        .ok(&[
            "change-settings",
            "instance_name=Office",
            "email_to=a@b.example",
            "email_to=c@d.example",
            &address,
        ])
        .await;
    assert_eq!(
        changed,
        "~ email_to: (none) → a@b.example c@d.example\n~ instance_name: (none) → Office\n~ notify_url: changed\n\
         The settings are changed. To try the notifications: quickrest test-notification\n"
    );
    assert_eq!(store.vault().notify_url(), "https://ntfy.example/hunter2");
    let changed = bench
        .ok(&["change-settings", "email_to-=a@b.example", "state_copies=3"])
        .await;
    assert!(
        changed.contains("~ state_copies: 14 → 3\nThe settings are changed."),
        "{changed}"
    );
    let changed = bench.ok(&["change-settings", "max_concurrent=2"]).await;
    assert_eq!(changed, "~ max_concurrent: 4 → 2\nThe settings are changed.\n");
    // The rest is as it was, the address too; and it is told as set, never shown.
    let now = store.config().settings.clone();
    let expected = crate::config::Settings {
        instance_name: "Office".into(),
        email_to: vec!["c@d.example".into()],
        state_copies: 3,
        max_concurrent: 2,
        ..before
    };
    assert_eq!(now, expected);
    assert_eq!(store.vault().notify_url(), "https://ntfy.example/hunter2");
    let shown = bench.ok(&["settings"]).await;
    assert!(shown.contains("\nSet, and not shown: notify_url\n"), "{shown}");
    let json = bench.json(&["settings", "--json"]).await;
    assert_eq!(
        (&json["instance_name"], &json["notify_set"]),
        (&json!("Office"), &json!(true))
    );

    // The address alone is a change too, though it is not one of the fields that are shown.
    std::fs::write(bench.path("address"), "https://ntfy.example/hunter2-again").unwrap();
    let changed = bench.ok(&["change-settings", &address]).await;
    assert!(
        changed.starts_with("~ notify_url: changed\nThe settings are changed."),
        "{changed}"
    );
    assert_eq!(store.vault().notify_url(), "https://ntfy.example/hunter2-again");

    // More time to keep a snapshot is theirs to give; less is the page's, which asks the password.
    bench.ok(&["change-settings", "delete_delay=48"]).await;
    for (words, code, says) in [
        (
            &["change-settings", "delete_delay=1"][..],
            EXIT_FAILED,
            "With a shorter delete_delay, snapshots are deleted",
        ),
        (
            &["change-settings", "notify_on=maybe"],
            EXIT_FAILED,
            "It is one of: failure, always, never.",
        ),
        (
            &["change-settings", "notify_url=https://ntfy.example/x"],
            EXIT_USAGE,
            "every user of this machine",
        ),
        (&["change-settings", "copies=1"], EXIT_USAGE, "is it state_copies?"),
        (&["change-settings"], EXIT_USAGE, "usage: quickrest change-settings"),
        (&["settings", "Office"], EXIT_USAGE, "usage: quickrest settings"),
        // The same help for a plan.
        (
            &["change-plan", "Data", "compression=high"],
            EXIT_FAILED,
            "It is one of: auto, off, max.",
        ),
    ] {
        let (ended, out, err) = bench.run(words).await;
        assert_eq!((ended, out.as_str()), (code, ""), "{words:?}: {err}");
        assert!(err.contains(says), "{words:?}: {err}");
    }
    assert_eq!(store.config().settings, crate::config::Settings { delete_delay: 48, ..now });
    // A file does it, as is said: it is root's word.
    let file = bench.configuration("less.yaml", "settings:\n  delete_delay: 1\n", true);
    bench.ok(&["config", "apply", &file]).await;
    assert_eq!(store.config().settings.delete_delay, 1);
    let log = bench.core.parts.logs.since(0);
    assert!(!log.iter().any(|line| line.text.contains("hunter2")));
}

/// Settings changed by somebody else between the two requests of a command keep both changes. And
/// a test notification that was sent is told as sent.
#[tokio::test]
async fn settings_changed_meanwhile_are_kept() {
    use axum::Json;
    use axum::http::StatusCode;
    use axum::routing::{get, post, put};
    for (always, code) in [(false, EXIT_OK), (true, EXIT_FAILED)] {
        let sent: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
        let (seen, saved) = (Arc::clone(&sent), Arc::clone(&sent));
        let config = move || async move {
            let theirs = if seen.lock().unwrap().is_empty() { 4 } else { 9 };
            Json(
                json!({"settings": {"rev": theirs.to_string(), "max_concurrent": theirs, "instance_name": "", "notify_set": true}}),
            )
        };
        let save = move |Json(body): Json<Value>| async move {
            let mut sent = saved.lock().unwrap();
            sent.push(body.clone());
            if always || sent.len() == 1 {
                return (StatusCode::CONFLICT, Json(json!({"error": "changed_elsewhere"})));
            }
            (StatusCode::OK, Json(body))
        };
        let router = axum::Router::new()
            .route("/api/v1/config", get(config))
            .route("/api/v1/settings", put(save))
            .route("/api/v1/notify/test", post(|| async { Json(json!({"ok": true})) }));
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("made-up.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let service = Service {
            socket,
            gateway: "/nonexistent/web/cli.sock".into(),
            who: "root".into(),
            place: Place::here(),
        };
        let ask = async |words: &[&str]| {
            let words: Vec<String> = words.iter().map(ToString::to_string).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut console = Console::new(&mut out, &mut err, false);
            let code = run(&words, &service, &mut console, &CancellationToken::new()).await;
            (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
        };
        let (ended, out, err) = ask(&["change-settings", "instance_name=Office"]).await;
        assert_eq!(ended, code, "{out}{err}");
        assert_eq!(err.contains("Changed elsewhere"), always, "{err}");
        assert_eq!(
            *sent.lock().unwrap(),
            [
                json!({"rev": "4", "max_concurrent": 4, "instance_name": "Office"}),
                json!({"rev": "9", "max_concurrent": 9, "instance_name": "Office"})
            ]
        );
        assert_eq!(
            ask(&["test-notification"]).await,
            (EXIT_OK, "Test notification sent.\n".into(), String::new())
        );
    }
}

/// A test notification that cannot be sent says why, and the copies of the state are made and listed.
#[tokio::test]
async fn a_notification_and_a_copy_from_the_terminal() {
    let bench = Bench::new().await;
    let (code, out, err) = bench.run(&["test-notification"]).await;
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (EXIT_FAILED, "", "quickrest: No notification address is set. (QR-1044)\n")
    );
    let settings = json!({"notify_format": "json", "notify_url": "https://name.invalid/hunter2"});
    bench.core.parts.store.save_settings(&settings).await.unwrap();
    let (code, _, err) = bench.run(&["test-notification"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(
        err.starts_with("quickrest: The notification could not be sent. (name.invalid: ") && !err.contains("hunter2"),
        "{err}"
    );

    assert_eq!(bench.ok(&["config", "copies"]).await, "No copy yet.\n");
    let made = bench.ok(&["config", "copy"]).await;
    let copies = bench.core.parts.store.copies();
    let name = copies.list()[0]["name"].as_str().unwrap().to_string();
    assert_eq!(made, format!("Copy made: {name}, in {}\n", copies.dir().display()));
    let listed = bench.ok(&["config", "copies"]).await;
    assert!(
        listed.starts_with("NAME ") && listed.contains(&format!("\n{name}  ")),
        "{listed}"
    );
    assert!(listed.contains("  Manual  1 plan, 1 storage, history  "), "{listed}");
    assert!(
        listed.ends_with(&format!("\n\nKept in {}\n", copies.dir().display())),
        "{listed}"
    );
    // One that cannot be read says so, in its line.
    std::fs::write(copies.dir().join(format!("{name}.json")), "{").unwrap();
    let listed = bench.ok(&["config", "copies"]).await;
    let error = copies.list()[0]["error"].as_str().unwrap().to_string();
    assert!(listed.contains(&text(&format!("error.{error}"), &[])), "{listed}");
    // The name alone is no command: it says which there are.
    let (code, _, err) = bench.run(&["config"]).await;
    assert!(
        code == EXIT_USAGE && err.contains("usage: quickrest config copies") && err.contains("quickrest config apply"),
        "{err}"
    );
}

/// Whether the folders written for a plan have one of a container: as the service looks at it, and
/// the page (page.spec.js, "a folder of a container that a backup does not get to...").
#[test]
fn what_the_folders_of_a_plan_hold() {
    let folder = json!({"path": "/srv/volumes/wiki", "filesystem": "/srv/volumes"});
    let leads = json!({"/srv/link": "", "/srv/apps": "/srv/volumes"});
    for (written, whole, one) in [
        ("/srv", true, false),
        ("/srv/volumes", true, true),
        ("/srv/volumes/wiki", true, true),
        ("/srv/volumes/wiki/data", false, false),
        ("/srv/vol", false, false),
        ("/srv/link", false, false),
        ("/srv/apps", true, true),
    ] {
        for (stays, held) in [(false, whole), (true, one)] {
            let has = super::items::holds(&[written.to_string()], &folder, stays, &leads);
            assert_eq!(has, held, "{written}, on one filesystem: {stays}");
        }
    }
    assert!(super::items::holds(
        &["/srv".into(), "/srv/volumes".into()],
        &folder,
        true,
        &leads
    ));
    assert!(!super::items::holds(&[], &folder, false, &leads));
}

/// What a backup would hold is counted, as the plan is or with other folders and filters, and
/// nothing is saved.
#[tokio::test]
async fn a_dry_run_from_the_terminal() {
    let bench = Bench::new().await;
    std::fs::write(bench.path("data/docs/b.iso"), "12345678").unwrap();
    let before = bench.core.parts.store.config().plans.clone();
    assert_eq!(bench.ok(&["dry-run", "Data"]).await, "A backup of Data: 2 files, 13 B\n");
    let docs = bench.path("data/docs");
    let (code, out, _) = bench
        .run(&[
            "dry-run",
            "data",
            "excludes+=*.iso",
            &format!("paths={docs}"),
            &format!("paths={docs}/gone"),
        ])
        .await;
    assert_eq!(code, EXIT_WARNING);
    assert_eq!(
        out,
        format!(
            "A backup of Data: 1 file, 5 B\n! Not there now, a backup would leave them out: {docs}/gone\nNothing was saved. \
             To keep it so: quickrest change-plan data 'excludes+=*.iso' paths={docs} paths={docs}/gone\n"
        )
    );
    let photos = bench.path("data/photos");
    std::fs::create_dir(&photos).unwrap();
    let out = bench
        .ok(&["dry-run", "Data", &format!("paths={docs}"), &format!("paths={photos}")])
        .await;
    assert!(
        out.contains(&format!("  {docs}: ")) && out.contains(&format!("  {photos}: ")),
        "{out}"
    );
    assert!(out.contains(&format!("\n! There is no file in {photos}. ")), "{out}");
    // A folder that is a link: a backup would have the link alone.
    let pictures = bench.path("data/pictures");
    std::os::unix::fs::symlink(&photos, &pictures).unwrap();
    let (code, out, _) = bench.run(&["dry-run", "Data", &format!("paths={pictures}")]).await;
    assert_eq!(code, EXIT_WARNING);
    assert!(
        out.contains(&format!("\n! {pictures} is a link: ")) && out.contains(&format!("leads to, {photos}.\n")),
        "{out}"
    );
    assert!(!out.contains("There is no file"), "a link is told once: {out}");
    let json = bench.json(&["dry-run", "Data", "--json"]).await;
    assert_eq!((&json["files"], &json["truncated"]), (&json!(2), &json!(false)));
    for (words, code, says) in [
        (
            &["dry-run", "Data", "schedule=0 4 * * *"][..],
            EXIT_USAGE,
            "schedule does not change what a backup holds",
        ),
        (&["dry-run", "Data", "paths=/etc"], EXIT_FAILED, "\nBACKUP_ROOTS is /"),
        (
            &["dry-run", "Data", "excludes-=*.txt"],
            EXIT_FAILED,
            "excludes does not have \"*.txt\"",
        ),
        (&["dry-run", "Other"], EXIT_FAILED, "there is no plan \"Other\""),
        (&["dry-run"], EXIT_USAGE, "usage: quickrest dry-run"),
    ] {
        let (ended, out, err) = bench.run(words).await;
        assert_eq!((ended, out.as_str()), (code, ""), "{words:?}: {err}");
        assert!(err.contains(says), "{words:?}: {err}");
    }
    assert_eq!(bench.core.parts.store.config().plans, before);

    // Cut after its time, and what cannot be read: in words.
    let counted = json!({"files": 1, "bytes": 5, "folders": [], "missing": [], "truncated": true, "errors": 2,
        "unreadable": [{"item": "/a\u{1b}b", "error": "permission denied"}]});
    let names = Names {
        config: json!({"plans": [{"id": "photos00", "name": "Photos"}]}),
    };
    let told = show::dry_run("Data", &counted, None, &names);
    assert!(
        told.starts_with("A backup of Data: At least 1 file, 5 B\n! The count was stopped")
            && told.contains("\n! 2 items cannot be read"),
        "{told}"
    );
    assert!(told.ends_with(": permission denied\n") && !told.contains('\u{1b}'), "{told}");
    // The repositories in the folders: its own, left out, and that of another plan.
    let held = json!([{"path": "/srv/r/data", "plan": "data0000", "left_out": true}, {"path": "/srv/r/photos", "plan": "photos00", "left_out": false}]);
    let counted = json!({"files": 1, "bytes": 5, "folders": [], "missing": [], "truncated": false, "errors": 0,
        "repositories": held, "made_up": ["/srv/p\u{1b}roc", "/srv/sys"]});
    assert_eq!(
        show::dry_run("Data", &counted, None, &names),
        "A backup of Data: 1 file, 5 B\n  Not backed up, since it would grow by itself at each backup: /srv/r/data, the repository of \
         the backups themselves.\n! The backups of other plans are in these folders, and are backed up once more: Photos \
         (/srv/r/photos)\n  Left out by itself: /srv/p\\u{1b}roc, /srv/sys. The system makes up what is there as one looks, and \
         nothing of it is on a disk.\n"
    );
    let far = json!({"files": 1, "bytes": 5, "folders": [], "silent": ["/mnt/n\u{1b}as", "/mnt/b"]});
    let told = show::dry_run("Data", &far, None, &names);
    let says = "\n! Not counted, since they do not answer: /mnt/n\\u{1b}as, /mnt/b. The server of the share";
    assert!(told.contains(says), "{told}");
    let many = json!({"files": 1, "bytes": 5, "folders": [], "made_up": ["/a", "/b", "/c", "/d", "/e", "/f", "/g"],
        "other_disks": ["/ho\u{1b}me", "/mnt/nas"]});
    let told = show::dry_run("Data", &many, None, &names);
    let says = "\n! Not backed up, since the plan stays on the same disk: /ho\\u{1b}me, /mnt/nas. Each is another disk";
    assert!(told.contains(says), "{told}");
    assert!(
        told.contains("Left out by itself: /a, /b, /c, /d, /e, and 2 more. The system"),
        "{told}"
    );
}

/// Who is locked out comes back in: a password made and shown once, or one of theirs; and no second
/// factor. What cannot be done says where it is.
#[tokio::test]
async fn locked_out_and_back_in() {
    let bench = Bench::new().await;
    // No gateway: the service answers, that part of it does not.
    let (code, _, err) = bench.run(&["reset-password"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("quickrest log --source gateway says why"),
        "{err}"
    );
    let gateway = bench.gateway(&[]);
    let (code, _, err) = bench.run(&["reset-password"]).await;
    assert!(code == EXIT_FAILED && err.contains("there is no account yet"), "{err}");
    gateway.auth.set_credentials("boss", "the old password", "").unwrap();

    let told = bench.ok(&["reset-password"]).await;
    let made = told
        .lines()
        .next()
        .unwrap()
        .strip_prefix("The new password of boss: ")
        .unwrap()
        .to_string();
    assert_eq!((made.len(), made.split('-').count()), (23, 4), "{made}");
    assert!(gateway.auth.check("boss", &made) && !gateway.auth.check("boss", "the old password"));
    assert!(told.contains("shown this once") && !told.contains("second factor"), "{told}");
    let again = bench.json(&["reset-password", "--json"]).await;
    assert!(again["password"] != made.as_str() && gateway.auth.check("boss", again["password"].as_str().unwrap()));

    std::fs::write(bench.path("mine"), "one of mine\n").unwrap();
    let mine = format!("@{}", bench.path("mine"));
    assert_eq!(
        bench.ok(&["reset-password", "--password", &mine]).await,
        "The password of boss is changed.\n"
    );
    assert!(gateway.auth.check("boss", "one of mine"));
    std::fs::write(bench.path("mine"), "short").unwrap();
    for (value, code, says) in [
        (mine.as_str(), EXIT_FAILED, "between 8 and 256 characters"),
        ("hunter2", EXIT_USAGE, "every user of this machine can read"),
        ("@/dev/null", EXIT_USAGE, "there is nothing in @/dev/null"),
        ("@/not/there", EXIT_USAGE, "cannot read /not/there"),
    ] {
        let (ended, out, err) = bench.run(&["reset-password", "--password", value]).await;
        assert_eq!((ended, out.as_str()), (code, ""), "{value}: {err}");
        assert!(err.contains(says) && !err.contains("hunter2"), "{value}: {err}");
    }
    assert!(gateway.auth.check("boss", "one of mine"));

    let secret = gateway.auth.begin_totp("boss").unwrap();
    let code = crate::totp::code_at(&secret, crate::totp::now() / crate::totp::STEP).unwrap();
    gateway.auth.confirm_totp("boss", "one of mine", &code).unwrap();
    assert!(
        bench
            .ok(&["reset-password"])
            .await
            .contains("Without the phone: quickrest reset-2fa\n")
    );
    assert!(
        bench
            .ok(&["reset-2fa"])
            .await
            .starts_with("The second factor of boss is removed")
    );
    assert!(!gateway.auth.totp_enabled("boss"));
    assert_eq!(
        bench.ok(&["reset-2fa"]).await,
        "boss had no second factor: nothing changed.\n"
    );
    // No password is in the log.
    let log = bench.core.parts.logs.since(0);
    assert!(
        !log.iter()
            .any(|line| line.text.contains(&made) || line.text.contains("one of mine"))
    );
    assert!(
        log.iter()
            .any(|line| line.text.contains("New password of the main account set (\"boss\")"))
    );

    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "from outside")]);
    let (code, _, err) = bench.run(&["reset-password"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("WEBUI_USERNAME and WEBUI_PASSWORD"),
        "{err}"
    );
    let told = show::password_reset(&json!({"username": "a", "local_login": false}), None);
    assert!(told.contains("set WEBUI_LOCAL_LOGIN=true"), "{told}");
}

impl Bench {
    /// A file of its folder with a text: "@" and its path, as an option takes it.
    fn file(&self, name: &str, text: &str) -> String {
        std::fs::write(self.path(name), text).unwrap();
        format!("@{}", self.path(name))
    }

    /// Run a command where a person answers what it asks: also what it asked, a line each.
    async fn run_with(&self, arguments: &[&str], answer: fn(&str) -> Result<String, String>) -> (u8, String, String) {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console::new(&mut out, &mut err, false).asking(answer, || {});
        let code = run(&arguments, &self.service, &mut console, &CancellationToken::new()).await;
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }
}

/// What the page asks the password for is done with the password of a person who may, asked on the
/// terminal or taken from a file; and not with a wrong one, another person's, or none.
#[tokio::test]
async fn what_needs_a_password() {
    let bench = Bench::new().await;
    let gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    gateway
        .auth
        .add_user("olga", "olga-pass", &["operator".into()], "admin")
        .unwrap();
    gateway
        .auth
        .add_user("anna", "anna-pass", &["admin".into()], "admin")
        .unwrap();
    let kept = || {
        bench
            .core
            .parts
            .store
            .config()
            .plan(&bench.plan)
            .unwrap()
            .retention
            .keep_daily
    };
    let (right, wrong) = (bench.file("right", "admin-pass\n"), bench.file("wrong", "a wrong one"));
    let (olga, anna) = (bench.file("olga", "olga-pass"), bench.file("anna", "anna-pass"));
    let before = kept();
    let fewer = |days: i64| format!("retention.keep_daily={days}");

    for (options, code, says) in [
        (
            &["--password", wrong.as_str()][..],
            EXIT_FAILED,
            "Wrong username or password.",
        ),
        (&["--as", "olga", "--password", &olga], EXIT_FAILED, "role"),
        (
            &["--as", "bob", "--password", &right],
            EXIT_FAILED,
            "there is nobody named \"bob\"",
        ),
        (
            &["--password", "admin-pass"],
            EXIT_USAGE,
            "every user of this machine can read",
        ),
        (
            &[],
            EXIT_FAILED,
            "there is no terminal to ask it on. In a script: --password @FILE",
        ),
    ] {
        let few = fewer(1);
        let words = [&["change-plan", "Data", &few], options].concat();
        let (ended, out, err) = bench.run(&words).await;
        assert_eq!((ended, out.as_str(), kept()), (code, "", before), "{options:?}: {err}");
        assert!(err.contains(says), "{options:?}: {err}");
    }
    let out = bench.ok(&["change-plan", "Data", &fewer(3), "--password", &right]).await;
    assert!(out.starts_with("~ retention.keep_daily: ") && kept() == 3, "{out}");
    let (code, out, err) = bench
        .run_with(
            &["change-plan", "Data", &fewer(2), "--as", "anna"],
            |question| match question {
                "Password of anna: " => Ok("anna-pass".into()),
                other => Err(format!("asked {other:?}")),
            },
        )
        .await;
    assert_eq!((code, kept()), (EXIT_OK, 2), "{out}{err}");
    assert_eq!(err, "This lets the retention remove snapshots that the plan keeps now.\n");
    bench.ok(&["change-settings", "delete_delay=48"]).await;
    bench.ok(&["change-settings", "delete_delay=0", "--password", &right]).await;
    assert_eq!(bench.core.parts.store.config().settings.delete_delay, 0);

    // The second factor of who does it: asked too, or given; and nothing done without it.
    let secret = gateway.auth.begin_totp("anna").unwrap();
    let code_now = |later: i64| crate::totp::code_at(&secret, crate::totp::now() / crate::totp::STEP + later).unwrap();
    let recovery = gateway.auth.confirm_totp("anna", "anna-pass", &code_now(0)).unwrap();
    let as_anna = ["--as", "anna", "--password", &anna];
    let few = fewer(1);
    let (code, _, err) = bench.run(&[&["change-plan", "Data", &few], &as_anna[..]].concat()).await;
    assert!(code == EXIT_FAILED && err.contains("no terminal") && kept() == 2, "{err}");
    let (code, _, err) = bench
        .run_with(&[&["change-plan", "Data", &few], &as_anna[..]].concat(), |question| {
            assert_eq!(question, "One-time code, or a recovery code: ");
            Ok("000000".into())
        })
        .await;
    assert!(code == EXIT_FAILED && err.contains("Wrong code.") && kept() == 2, "{err}");
    bench
        .ok(&[&["change-plan", "Data", &few], &as_anna[..], &["--code", &recovery[0]]].concat())
        .await;
    assert_eq!(kept(), 1);

    // Four eyes: it waits for another admin, and is done once approved.
    gateway.approvals.set_enabled(true).unwrap();
    let words = ["key", "--password", &right];
    let (code, out, err) = bench.run(&words).await;
    assert_eq!((code, out.as_str()), (EXIT_FAILED, ""));
    let asked = gateway.approvals.list(&gateway.auth.identity("anna").unwrap());
    let id = asked[0]["id"].as_str().unwrap();
    assert!(
        err.contains(&format!(
            "Waiting for another admin's approval. (QR-2030) It is request {id}."
        )),
        "{err}"
    );
    gateway
        .approvals
        .approve(id, &gateway.auth.identity("anna").unwrap(), "")
        .unwrap();
    assert_eq!(
        bench.ok(&words).await.trim(),
        bench.core.parts.store.vault().global_password()
    );

    // No password is in the log, and who did it is.
    let log = bench.core.parts.logs.since(0);
    assert!(
        !log.iter()
            .any(|line| line.text.contains("-pass") || line.text.contains(&recovery[0]))
    );
    let audited = |text: &str| log.iter().any(|line| line.text.contains(text));
    assert!(audited("by \"anna\" from \"the command line\": 200") && audited("by \"admin\" from \"the command line\": 200"));
}

/// Snapshots deleted and unpinned, files put back where they were, and restic's own commands.
#[tokio::test]
async fn snapshots_and_files_with_a_password() {
    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let password = bench.file("password", "admin-pass");
    let with = ["--password", password.as_str()];
    bench.ok(&["backup", "Data"]).await;
    std::fs::write(bench.path("data/docs/b.txt"), "more").unwrap();
    bench.ok(&["backup", "Data"]).await;
    let ids = async || -> Vec<String> {
        let all = bench.json(&["snapshots", "Data", "--json"]).await;
        all["snapshots"]
            .as_array()
            .unwrap_or(all.as_array().unwrap_or(&Vec::new()))
            .iter()
            .map(|one| one["id"].as_str().unwrap().to_string())
            .collect()
    };
    let all = ids().await;
    assert_eq!(all.len(), 2, "{all:?}");
    let (code, _, err) = bench.run(&["delete-snapshots", "Data", &all[0]]).await;
    assert!(
        code == EXIT_FAILED && err.starts_with("This deletes snapshots") && ids().await.len() == 2,
        "{err}"
    );
    bench.ok(&[&["delete-snapshots", "Data", &all[0]], &with[..]].concat()).await;
    assert_eq!(ids().await.len(), 1);
    // The same backups in the other repositories of a plan are said to stay, or to come back: before the password is
    // asked, on a line that stays.
    let far = local_storage(&bench.core.parts.store, bench.dir.path(), "far").await;
    bench.change(json!({"replicas": [{"storage": far, "path": "copy"}]})).await;
    let (_, _, err) = bench.run(&["delete-snapshots", "Data", &all[1]]).await;
    assert!(
        err.contains("keep them: Data → far. To leave none, delete them there too.\nThis deletes snapshots"),
        "{err}"
    );
    bench.change(json!({"replicas": []})).await;
    let repos = json!([{"id": "main0000", "plan": "main0000", "name": "Data"}, {"id": "copy0000", "plan": "main0000", "name": "Data → Cloud"}, {"id": "alone000", "plan": "alone000", "name": "Alone"}]);
    let names = Names {
        config: json!({"repos": repos}),
    };
    let said = |repo: &str| show::deleted_here_alone(&names, repo);
    assert!(said("main0000").unwrap().contains("keep them: Data → Cloud."));
    assert!(said("copy0000").unwrap().contains("While Data has them"));
    assert_eq!((said("alone000"), said("nobody00")), (None, None));
    // With a delay it waits, and says until when.
    bench.ok(&["change-settings", "delete_delay=24"]).await;
    let left = ids().await;
    let told = bench.ok(&[&["delete-snapshots", "Data", &left[0]], &with[..]].concat()).await;
    assert!(
        told.starts_with("1 will be deleted after ") && ids().await.len() == 1,
        "{told}"
    );

    bench.ok(&["pin", "Data", &left[0]]).await;
    let pinned = ids().await;
    let (code, _, err) = bench.run(&["unpin", "Data", &pinned[0]]).await;
    assert!(code == EXIT_FAILED && err.starts_with("Once unpinned, "), "{err}");
    bench.ok(&[&["unpin", "Data", &pinned[0]], &with[..]].concat()).await;

    // Where the files were: seen first without a password, written with it.
    let file = bench.path("data/docs/a.txt");
    for (words, says) in [
        (
            &["restore", "Data", &file, "--existing", "replace"][..],
            "--existing goes with --in-place",
        ),
        (
            &["restore", "Data", &file, "--in-place", "--existing", "all"],
            "--existing is one of: keep, newer, replace, rollback",
        ),
        (
            &["restore", "Data", &file, "--in-place", "--to", "x"],
            "--to is for a new folder",
        ),
    ] {
        let (code, _, err) = bench.run(words).await;
        assert!(code == EXIT_USAGE && err.contains(says), "{words:?}: {err}");
    }

    // restic's options are restic's; what changes the repository asks.
    let said = bench.ok(&["restic", "Data", "snapshots", "--json"]).await;
    assert!(!said.contains("$ restic") && !said.contains("Started"), "{said}");
    let last = ids().await;
    let (code, _, err) = bench.run(&["restic", "Data", "tag", "--add", "important", &last[0]]).await;
    assert!(
        code == EXIT_FAILED && err.starts_with("This command changes the repository."),
        "{err}"
    );
    bench
        .ok(&[&["restic"], &with[..], &["Data", "tag", "--add=important", &last[0]]].concat())
        .await;
    let tagged = bench.ok(&["restic", "Data", "snapshots", "--json"]).await;
    assert!(tagged.contains("important"), "{tagged}");
    let (code, _, err) = bench.run(&["restic", "Data", "self-update"]).await;
    assert!(code == EXIT_FAILED && !err.contains("password"), "{err}");

    for (words, says) in [
        (&["maintain", "Data", "login.user=x"][..], "append"),
        (
            &["maintain", "Data", "login.password=hunter2"],
            "every user of this machine can read",
        ),
        (&["maintain", "Data", "user=x"], "is not login.NAME=VALUE"),
        (&["install-update"], "UPDATE_FROM_UI"),
    ] {
        let (code, _, err) = bench.run(&[words, &with[..]].concat()).await;
        assert!(
            code != EXIT_OK && err.contains(says) && !err.contains("hunter2"),
            "{words:?}: {err}"
        );
    }
}

/// The keys, the recovery kit and the state of QuickRest, each written in a file its owner alone reads.
#[tokio::test]
async fn keys_and_state_with_a_password() {
    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let password = bench.file("password", "admin-pass");
    let with = ["--password", password.as_str()];
    let ask = async |words: &[&str]| bench.run(&[words, &with[..]].concat()).await;
    let store = &bench.core.parts.store;
    let own = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let global = store.vault().global_password().to_string();
    assert_eq!(ask(&["key"]).await, (EXIT_OK, format!("{global}\n"), String::new()));
    assert_eq!(ask(&["key", "Data"]).await.1, format!("{global}\n"));
    let (code, _, err) = ask(&["change-key", "Data"]).await;
    assert!(
        code == EXIT_USAGE && err.ends_with("To do it: quickrest change-key Data --yes, with the other options as they are\n"),
        "{err}"
    );
    let new = bench.file("new", "a key of its own, long");
    let (code, out, err) = ask(&["change-key", "Data", "--new", &new, "--yes"]).await;
    assert_eq!(code, EXIT_OK, "{out}{err}");
    assert!(
        out.contains("  Data: changed\nSave the recovery kit, which holds it: ") && !out.contains("a key of its own"),
        "{out}"
    );
    assert_eq!(ask(&["key", "Data"]).await.1, "a key of its own, long\n");
    let (code, out, _) = ask(&["change-key", "Data", "--global", "--yes"]).await;
    assert!(code == EXIT_OK && !store.config().repo(&bench.plan).unwrap().own_key, "{out}");
    for (words, says) in [
        (&["change-key", "--global", "--yes"][..], "--global goes with a plan"),
        (&["key", "--copy", "x"], "--copy goes with a plan"),
    ] {
        let (code, _, err) = ask(words).await;
        assert!(code == EXIT_USAGE && err.contains(says), "{err}");
    }

    let kit = bench.path("kit.json");
    let (code, out, err) = ask(&["recovery-kit", &kit]).await;
    assert_eq!((code, own(&kit)), (EXIT_OK, 0o600), "{err}");
    assert!(
        std::fs::read_to_string(&kit).unwrap().contains(&global) && !out.contains(&global),
        "{out}"
    );
    let (code, _, err) = ask(&["recovery-kit", &kit]).await;
    assert!(code == EXIT_USAGE && err.contains("is there already"), "{err}");
    let saved = async || bench.json(&["status", "--json"]).await["recovery_kit"].clone();
    let before = saved().await;
    assert_eq!(
        bench.ok(&["recovery-kit", "--saved", &kit]).await,
        "Recovery kit marked as saved.\n"
    );
    assert_ne!(saved().await, before);
    let (code, _, err) = bench.run(&["recovery-kit", "--saved", &bench.path("password")]).await;
    assert!(code == EXIT_FAILED && err.contains("is not a recovery kit"), "{err}");

    // The first key changes nothing that is there: made without a second word, and shown once.
    let other = Bench::new().await;
    let _other_gateway = other.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    other.ok(&["delete-plan", "Data", "--yes"]).await;
    other.core.parts.store.set_global_key("").await.unwrap();
    let docs = format!("paths={}", other.path("data/docs"));
    let (code, _, err) = other.run(&["add-plan", "New", &docs]).await;
    assert!(
        code == EXIT_FAILED && err.contains("To make one: quickrest change-key."),
        "{err}"
    );
    let made = other.ok(&["change-key", "--password", &password]).await;
    let key = made.lines().next().unwrap().strip_prefix("The new key: ").unwrap();
    assert_eq!(other.core.parts.store.vault().global_password(), key);
    other.ok(&["add-plan", "New", &docs]).await;

    // Or one's own, in a file with the two lines that the words tell.
    let mine = Bench::new().await;
    mine.ok(&["delete-plan", "Data", "--yes"]).await;
    mine.core.parts.store.set_global_key("").await.unwrap();
    let docs = format!("paths={}", mine.path("data/docs"));
    let (_, _, err) = mine.run(&["add-plan", "New", &docs]).await;
    let lines = err.split_once("two lines, ").unwrap().1;
    let lines = lines.split_once(": quickrest config apply").unwrap().0;
    let lines = lines.replace(" and ", "\n").replace("YOURS", "a-key-of-my-own-1");
    let file = mine.path("key.yaml");
    std::fs::write(&file, lines).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    mine.ok(&["config", "apply", &file]).await;
    assert_eq!(mine.core.parts.store.vault().global_password(), "a-key-of-my-own-1");
    mine.ok(&["add-plan", "New", &docs]).await;
    let (code, _, err) = other.run(&["change-key", "--password", &password]).await;
    assert!(code == EXIT_USAGE && err.contains("re-keys every repository"), "{err}");
    assert_eq!(other.core.parts.store.vault().global_password(), key);

    // The state: sealed in a file and brought in again, and from a copy.
    let sealed = bench.path("state.json");
    let phrase = bench.file("phrase", "a long passphrase");
    let (code, _, err) = ask(&["config", "seal", &sealed, "--passphrase", &phrase]).await;
    assert_eq!((code, own(&sealed)), (EXIT_OK, 0o600), "{err}");
    assert!(!std::fs::read_to_string(&sealed).unwrap().contains(&global));
    bench.ok(&["config", "copy"]).await;
    let copy = store.copies().list()[0]["name"].as_str().unwrap().to_string();
    let name = || store.config().settings.instance_name.clone();
    bench.ok(&["change-settings", "instance_name=After"]).await;
    let (code, _, err) = ask(&["config", "import", &sealed, "--passphrase", &new]).await;
    assert!(
        code == EXIT_FAILED && err.contains("does not open the file") && name() == "After",
        "{err}"
    );
    let (code, out, err) = ask(&["config", "import", &sealed, "--passphrase", &phrase]).await;
    assert_eq!((code, name().as_str()), (EXIT_OK, ""), "{out}{err}");
    assert!(
        out.starts_with("Done: 1 plan, 1 storage. The state from before is in the copy state-"),
        "{out}"
    );
    bench.ok(&["change-settings", "instance_name=After"]).await;
    let (code, _, err) = ask(&["config", "restore", &copy]).await;
    assert_eq!((code, name().as_str()), (EXIT_OK, ""), "{err}");
    assert_eq!(
        ask(&["config", "delete-copy", &copy]).await.1,
        format!("{copy} is deleted.\n")
    );
    assert!(!store.copies().list().iter().any(|one| one["name"] == copy.as_str()));
    for (bad, says) in [
        ("../secrets", "is not the name of a copy"),
        ("state-/../x", "is not the name of a copy"),
        ("x", "is not the name of a copy"),
        (&copy, "no longer exists"),
    ] {
        let (code, _, err) = ask(&["config", "delete-copy", bad]).await;
        assert!(code == EXIT_FAILED && err.contains(says), "{bad}: {err}");
    }
    // A file made by somebody else after it was looked for is not written over, nor followed.
    let (there, link) = (bench.path("there"), bench.path("link"));
    std::fs::write(&there, "mine").unwrap();
    std::os::unix::fs::symlink(bench.path("elsewhere"), &link).unwrap();
    for path in [&there, &link] {
        assert!(protected::write_new(path, "every key").is_err(), "{path}");
    }
    assert_eq!(std::fs::read_to_string(&there).unwrap(), "mine");
    assert!(!std::path::Path::new(&bench.path("elsewhere")).exists());

    // The passphrase of a new file is asked twice.
    let (code, _, err) = bench
        .run_with(&["config", "seal", &bench.path("other.json")], |question| match question {
            "Passphrase of the file: " => Ok("a long passphrase".into()),
            "Again: " => Ok("another passphrase".into()),
            other => Err(other.into()),
        })
        .await;
    assert!(code == EXIT_FAILED && err.contains("The two passphrases differ."), "{err}");
    assert!(!std::path::Path::new(&bench.path("other.json")).exists());
}

/// People and tokens seen without a password, made and changed with one: as the page does.
#[tokio::test]
async fn people_and_tokens_from_the_terminal() {
    let bench = Bench::new().await;
    let gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let password = bench.file("password", "admin-pass");
    let ask = async |words: &[&str]| bench.run(&[words, &["--password", &password]].concat()).await;
    let auth = &gateway.auth;
    assert_eq!(
        bench.ok(&["people"]).await,
        "NAME   ROLES                 2FA  ADDED\nadmin  admin (main account)  no   -\n"
    );

    // Without a password nobody comes in.
    let (code, _, err) = bench.run(&["add-person", "olga", "roles=operator"]).await;
    assert!(
        code == EXIT_FAILED && err.starts_with("This lets a person in.\n") && auth.users().is_empty(),
        "{err}"
    );
    let (code, out, err) = ask(&["add-person", "olga", "roles=operator,restorer"]).await;
    assert_eq!(code, EXIT_OK, "{err}");
    let made = out.lines().nth(1).unwrap().strip_prefix("Their password: ").unwrap();
    assert!(out.starts_with("olga can log in now.\n") && auth.check("olga", made), "{out}");
    let own = bench.file("own", "one of hers");
    let from_file = format!("password={own}");
    assert_eq!(
        ask(&["add-person", "anna", "roles=admin", &from_file]).await.1,
        "anna can log in now.\n"
    );
    assert!(auth.check("anna", "one of hers"));
    let shown = bench.ok(&["people"]).await;
    assert!(
        shown.contains("\nolga   operator, restorer    no   ") && !shown.contains("one of hers"),
        "{shown}"
    );

    let (code, out, _) = ask(&["change-person", "olga", "roles=viewer", "--new-password"]).await;
    let new = out.lines().nth(1).unwrap().strip_prefix("Their password: ").unwrap();
    assert!(
        code == EXIT_OK && auth.check("olga", new) && !auth.check("olga", made),
        "{out}"
    );
    assert_eq!(auth.identity("olga").unwrap().roles, ["viewer"]);
    let secret = auth.begin_totp("olga").unwrap();
    let step = crate::totp::now() / crate::totp::STEP;
    auth.confirm_totp("olga", new, &crate::totp::code_at(&secret, step).unwrap())
        .unwrap();
    assert_eq!(ask(&["change-person", "olga", "second_factor=no"]).await.0, EXIT_OK);
    assert!(!auth.totp_enabled("olga") && auth.check("olga", new));
    for (words, code, says) in [
        (
            &["add-person", "x", "roles=boss"][..],
            EXIT_USAGE,
            "\"boss\" is no role: viewer, operator, restorer, admin",
        ),
        (&["add-person", "x", "password=hunter2"], EXIT_USAGE, "what may x do?"),
        (
            &["add-person", "x", "roles=viewer", "password=hunter2"],
            EXIT_USAGE,
            "every user of this machine can read",
        ),
        (
            &["add-person", "x", "role=viewer"],
            EXIT_USAGE,
            "\"role=viewer\" is not one of: roles=..., password=...",
        ),
        (&["add-person", "olga", "roles=viewer"], EXIT_FAILED, "That name is taken."),
        (&["change-person", "olga"], EXIT_USAGE, "usage: quickrest change-person"),
        (
            &["change-person", "olga", "second_factor=yes"],
            EXIT_USAGE,
            "they turn it on themselves",
        ),
        (&["change-person", "bob", "roles=viewer"], EXIT_FAILED, "Not found."),
        (&["delete-person", "bob"], EXIT_FAILED, "Not found."),
        (
            &["add-token", "ci", "roles=viewer", "days=soon"],
            EXIT_USAGE,
            "days is a number, or never",
        ),
        (
            &["add-token", "ci", "roles=viewer", "plans=Other"],
            EXIT_FAILED,
            "there is no plan \"Other\"",
        ),
        (&["delete-token", "ci"], EXIT_FAILED, "there is no token \"ci\""),
    ] {
        let (ended, _, err) = ask(words).await;
        assert!(
            ended == code && err.contains(says) && !err.contains("hunter2"),
            "{words:?}: {err}"
        );
    }
    assert_eq!(ask(&["delete-person", "olga"]).await.1, "olga was removed.\n");
    assert!(auth.identity("olga").is_none());

    assert_eq!(bench.ok(&["tokens"]).await, "There are no tokens.\n");
    let (code, out, err) = ask(&["add-token", "ci", "roles=operator", "plans=Data"]).await;
    assert_eq!(code, EXIT_OK, "{err}");
    let token = out.lines().next().unwrap();
    let who = gateway.tokens.check(&format!("Bearer {token}")).unwrap();
    assert_eq!(
        (who.roles, who.plans),
        (vec!["operator".to_string()], Some(vec![bench.plan.clone()]))
    );
    assert!(
        out.contains("It ends in 90 days. To revoke it: quickrest delete-token "),
        "{out}"
    );
    let (_, day, _) = ask(&["add-token", "day1", "roles=viewer", "days=1"]).await;
    assert!(day.contains("It ends in 1 day. "), "{day}");
    let (_, forever, _) = ask(&["add-token", "ci", "roles=viewer", "days=never"]).await;
    assert!(forever.contains("It never ends."), "{forever}");
    let listed = bench.ok(&["tokens"]).await;
    assert!(
        listed.contains("  ci    operator  Data        20") && listed.contains("  ci    viewer    Every plan  Never "),
        "{listed}"
    );
    assert!(!listed.contains(token), "{listed}");
    let (code, _, err) = ask(&["delete-token", "ci"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("more than one token is named \"ci\""),
        "{err}"
    );
    let id = &token["qrt_".len()..][..8];
    assert_eq!(ask(&["delete-token", id]).await.1, "ci is revoked: it no longer logs in.\n");
    assert!(gateway.tokens.check(&format!("Bearer {token}")).is_none());

    // Four eyes, decided from here by who did not ask.
    assert!(bench.ok(&["approvals"]).await.starts_with("Four eyes are off"));
    gateway.approvals.set_enabled(true).unwrap();
    assert_eq!(bench.ok(&["approvals"]).await, "Nothing waits for an approval.\n");
    let (code, _, err) = ask(&["delete-token", "ci"]).await;
    let request = err.split("It is request ").nth(1).unwrap().split('.').next().unwrap();
    assert_eq!(code, EXIT_FAILED);
    let listed = bench.ok(&["approvals"]).await;
    assert!(
        listed.contains(request) && listed.contains("  admin  pending  DELETE /api/v1/tokens/"),
        "{listed}"
    );
    let (code, _, err) = ask(&["approve", request]).await;
    assert!(code == EXIT_FAILED && err.contains("not who asked"), "{err}");
    let told = bench.ok(&["approve", request, "--as", "anna", "--password", &own]).await;
    assert!(
        told.starts_with("Approved: DELETE /api/v1/tokens/") && told.ends_with("admin can do it now, once, within an hour.\n"),
        "{told}"
    );
    assert_eq!(ask(&["delete-token", "ci"]).await.0, EXIT_OK);
    // What was approved is what is done: a password made here would be another one each time.
    for words in [
        &["add-person", "eve", "roles=viewer"][..],
        &["change-person", "anna", "--new-password"],
    ] {
        let (code, _, err) = ask(words).await;
        assert!(
            code == EXIT_FAILED && err.contains("with four eyes on") && err.contains("password=@FILE"),
            "{err}"
        );
    }
    let words = [
        "add-person",
        "eve",
        "roles=viewer",
        &from_file,
        "--reason",
        "She starts on Monday",
    ];
    let (_, _, err) = ask(&words).await;
    let request = err.split("It is request ").nth(1).unwrap().split('.').next().unwrap();
    let listed = bench.ok(&["approvals"]).await;
    assert!(
        listed.contains("POST /api/v1/users") && listed.contains("  She starts on Monday\n"),
        "{listed}"
    );
    bench.ok(&["approve", request, "--as", "anna", "--password", &own]).await;
    assert_eq!(ask(&words).await.1, "eve can log in now.\n");

    let (_, _, err) = ask(&["key"]).await;
    let request = err.split("It is request ").nth(1).unwrap().split('.').next().unwrap();
    let told = bench
        .ok(&["deny", request, "--note", "not today", "--as", "anna", "--password", &own])
        .await;
    assert_eq!(told, "Denied: POST /api/v1/key/reveal, asked by admin.\n");
    let (code, _, err) = ask(&["approve", "../users"]).await;
    assert!(code == EXIT_FAILED && err.contains("is not a request"), "{err}");
}

/// A storage looked into, a repository that is there made a plan's, the history cleared, an update
/// looked for.
#[tokio::test]
async fn the_small_ones_from_the_terminal() {
    let bench = Bench::new().await;
    let _gateway = bench.gateway(&[("WEBUI_PASSWORD", "admin-pass")]);
    let password = bench.file("password", "admin-pass");
    bench.ok(&["backup", "Data"]).await;
    let top = bench.ok(&["folders", "disk"]).await;
    assert!(top.contains("main/\n"), "{top}");
    assert!(
        bench
            .ok(&["folders", "disk", "main"])
            .await
            .contains("This folder is a restic repository")
    );

    // The plan goes, its repository stays: another plan is made of it, as is said.
    let key = bench.file("key", bench.core.parts.store.vault().global_password());
    let (code, _, err) = bench.run(&["repository", "disk", "main", "--key", &key]).await;
    assert!(code == EXIT_FAILED && err.contains("path: "), "{err}");
    bench.ok(&["delete-plan", "Data", "--yes"]).await;
    let (code, _, err) = bench.run(&["repository", "disk", "main"]).await;
    assert!(code == EXIT_FAILED && err.contains("In a script: --key @FILE"), "{err}");
    let seen = bench.ok(&["repository", "disk", "main", "--key", &key]).await;
    let command = seen.lines().last().unwrap().trim().strip_prefix("quickrest ").unwrap();
    let command = command.replace("NAME", "Again").replace("@FILE", &key);
    let words: Vec<&str> = command.split(' ').collect();
    let made = bench.ok(&words).await;
    assert!(made.starts_with("Again is made: on disk, in main."), "{made}");
    assert!(bench.ok(&["snapshots", "Again"]).await.lines().count() > 1);
    // Until then they are listed as what they are; and the newest of the plan is none of them.
    let listed = bench.ok(&["snapshots", "Again"]).await;
    assert!(
        listed.contains("not made by this plan") && listed.ends_with("To make them the plan's: quickrest adopt PLAN\n"),
        "{listed}"
    );
    assert!(listed.lines().nth(1).unwrap().ends_with("Of another plan"), "{listed}");
    let (code, _, err) = bench.run(&["ls", "Again"]).await;
    assert!(
        code == EXIT_FAILED && err.contains("There is no snapshot of this plan") && err.contains("then --snapshot ID"),
        "{err}"
    );
    // Before the password: what the retention would take out of every backup, where the plan does not back it up.
    let [data, docs] = ["data", "data/docs"].map(|path| bench.path(path));
    bench.ok(&["change-plan", "Again", &format!("paths={docs}")]).await;
    let (code, _, err) = bench.run(&["adopt", "Again"]).await;
    let (first, second) = err.split_once('\n').unwrap();
    assert!(first.contains(&format!("does not back up {data}: ")), "{first}");
    assert!(
        code == EXIT_FAILED && second.starts_with("The retention of the plan will count"),
        "{err}"
    );
    bench.ok(&["adopt", "Again", "--password", &password]).await;
    assert!(!bench.ok(&["snapshots", "Again"]).await.contains("Of another plan"));

    let ended = async || bench.json(&["operations", "--json"]).await.as_array().unwrap().len();
    let all = ended().await;
    let (code, _, err) = bench.run(&["delete-operations", "1"]).await;
    assert!(
        code == EXIT_USAGE && err.ends_with("quickrest delete-operations 1 --yes\n") && ended().await == all,
        "{err}"
    );
    assert_eq!(
        bench.ok(&["delete-operations", "#1", "--yes"]).await,
        "Taken out of the history: 1 of 1\n"
    );
    assert_eq!(bench.run(&["delete-operations", "1", "--yes"]).await.0, EXIT_FAILED);
    assert_eq!(ended().await, all - 1);

    let (code, _, err) = bench.run(&["check-update"]).await;
    assert_eq!(
        (code, err.as_str()),
        (EXIT_FAILED, "quickrest: Cannot reach the release server. (QR-1050)\n")
    );
    let found = json!({"current": "0.3.12", "newer": true, "can_install": true, "latest": {"version": "0.3.13"}});
    assert_eq!(
        show::update(&found),
        "QuickRest 0.3.13 is out; 0.3.12 runs here.\nTo install it: quickrest install-update\n"
    );
    assert_eq!(
        show::update(&json!({"current": "0.3.12", "newer": false})),
        "QuickRest 0.3.12 is the latest release.\n"
    );
}

/// The containers of the machine are listed with who backs them up; a plan is made of what some
/// of them keep, takes what one more keeps, and says what it could not take.
#[tokio::test]
async fn containers_from_the_terminal() {
    use crate::containers::Sockets;
    use crate::containers::daemon::tests::Fake;
    use crate::containers::tests::{id, told};
    let bench = Bench::new().await;
    // Nobody is there to ask.
    let (code, out, _) = bench.run(&["containers"]).await;
    assert_eq!(code, EXIT_OK);
    assert!(out.starts_with("Root wants neither Docker nor Podman asked"), "{out}");
    for folder in ["html", "config", "photos", "db", "wiki"] {
        std::fs::create_dir_all(bench.path(&format!("data/{folder}"))).unwrap();
    }
    let at = |name: &str| bench.path(&format!("data/{name}"));
    let away = bench.path("away");
    std::fs::create_dir_all(&away).unwrap();
    std::fs::write(at("compose.yaml"), "x").unwrap();
    std::fs::write(at("more.yaml"), "x").unwrap();
    let recipe = |mut one: Value, files: &str| {
        one["Labels"]["com.docker.compose.project.config_files"] = json!(files);
        one
    };
    let both = format!("{},{}", at("compose.yaml"), at("more.yaml"));
    let mut old = told('e', "old", "nginx", "", &[]);
    old["State"] = json!("exited");
    let list = json!([
        recipe(
            told(
                'a',
                "cloud-app",
                "nginx:alpine",
                "cloud",
                &[
                    ("volume", "html", &at("html"), "/html", true),
                    ("bind", "", &at("config"), "/config", false),
                    ("bind", "", &away, "/away", true),
                    ("bind", "", "/etc/localtime", "/etc/localtime", false),
                ]
            ),
            &at("compose.yaml")
        ),
        recipe(
            told(
                'b',
                "cloud-db",
                "mariadb:11",
                "cloud",
                &[("volume", "db", &at("db"), "/var/lib/mysql", true)]
            ),
            &both
        ),
        told('c', "wiki", "wiki:2", "", &[("volume", "wiki", &at("wiki"), "/wiki", true)]),
        old,
    ]);
    let fake = Fake::start(bench.dir.path(), "docker.sock", list);
    fake.set(|answers| {
        answers
            .whole
            .insert(id('b'), json!({"Config": {"Env": ["MARIADB_ROOT_PASSWORD=never-told"]}}));
    });
    bench.core.parts.store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
    let out = bench.ok(&["containers"]).await;
    // Data, the plan of the bench, backs up the folder all of these are in.
    let line = |start: &str| {
        let found = out
            .lines()
            .find(|line| line.trim_start().starts_with(start))
            .unwrap_or_else(|| panic!("{start}: {out}"));
        found.split_whitespace().map(str::to_string).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(line("CONTAINER"), "CONTAINER IMAGE KEEPS BACKED UP BY");
    assert_eq!(line("docker:cloud/*"), "docker:cloud/* project, 2 containers");
    assert_eq!(
        line("docker:cloud-app"),
        format!("docker:cloud-app nginx:alpine {} Data", at("html"))
    );
    assert_eq!(line(&away), format!("{away} (outside BACKUP_ROOTS) -"));
    // What the project was made from, once, whichever of them was made from it.
    for file in ["compose.yaml", "more.yaml"] {
        assert_eq!(line(&at(file)), format!("{} Data", at(file)));
        assert_eq!(out.matches(file).count(), 1, "{out}");
    }
    assert_eq!(line("docker:cloud-db"), "docker:cloud-db mariadb:11 MariaDB, by its dump -");
    assert_eq!(line(&at("db")), format!("{} Data", at("db")));
    assert_eq!(line("docker:old"), "docker:old nginx, stopped - -");
    assert!(!out.contains("localtime") && !out.contains("never-told"), "{out}");
    assert_eq!(
        bench.json(&["containers", "--json"]).await["containers"][0]["name"],
        "cloud-app"
    );

    // A plan of a project: its folders are taken, and what is not is said, with what to do.
    let (code, out, err) = bench.run(&["add-plan", "Cloud", "containers=docker:cloud/*"]).await;
    let plan = || {
        bench
            .core
            .parts
            .store
            .config()
            .plans
            .iter()
            .find(|plan| plan.name == "Cloud")
            .unwrap()
            .clone()
    };
    assert_eq!(
        (code, plan().paths, plan().containers),
        (
            EXIT_OK,
            vec![at("html"), at("config"), at("compose.yaml")],
            vec!["docker:cloud/*".to_string()]
        ),
        "{out}{err}"
    );
    assert!(
        err.contains(&format!(
            "cloud-app keeps data in {away}, which is not backed up: outside BACKUP_ROOTS"
        )),
        "{err}"
    );
    let command = "quickrest add-plan cloud-db database.kind=mariadb database.runtime=docker database.container=cloud-db \
                   database.user=root storage=disk db_password=@FILE";
    assert!(
        err.contains(&format!(
            "cloud-db runs a database: its dump is what to back up, in a plan of its own. To make it:\n  {command}"
        )),
        "{err}"
    );
    let shown = bench.ok(&["plan", "Cloud"]).await;
    assert!(shown.contains("containers='docker:cloud/*'\n"), "{shown}");
    // What was printed, to the letter, with a file for the password.
    let file = bench.path("password");
    std::fs::write(&file, "typed\n").unwrap();
    let words: Vec<String> = command
        .replace("@FILE", &format!("@{file}"))
        .split(' ')
        .skip(1)
        .map(str::to_string)
        .collect();
    bench.ok(&words.iter().map(String::as_str).collect::<Vec<_>>()).await;
    // Something is left out still: said, with an exit code of its own.
    let (code, out, _) = bench.run(&["containers"]).await;
    assert_eq!(code, EXIT_WARNING, "{out}");
    // What may not be backed up can be left out by name, with the command that is said.
    let leave = format!("quickrest change-plan Cloud excludes+={away}");
    let gap = format!("! Cloud: cloud-app keeps data in {away}, and no plan backs it up.\n    to leave it out: {leave}\n");
    assert!(out.ends_with(&format!("\n\n{gap}")), "{out}");
    assert!(
        out.contains("MariaDB, by its dump")
            && out
                .lines()
                .any(|line| line.starts_with("docker:cloud-db") && line.ends_with("  cloud-db")),
        "{out}"
    );
    let run = async |command: &str| {
        let words: Vec<&str> = command.split(' ').skip(1).collect();
        bench.ok(&words).await
    };
    run(&leave).await;
    assert_eq!(bench.run(&["containers"]).await.0, EXIT_OK);
    // One more container: its folder comes with it, those there stay.
    run("quickrest change-plan Cloud containers+=docker:wiki").await;
    assert_eq!(plan().paths, [at("html"), at("config"), at("compose.yaml"), at("wiki")]);
    // Something a container keeps since: said, and the command takes it. So does naming it again.
    let since = |folders: &[&str]| {
        let mounts: Vec<_> = folders.iter().map(|folder| ("bind", "", *folder, *folder, true)).collect();
        fake.set(|answers| answers.list[2] = told('c', "wiki", "wiki:2", "", &mounts));
    };
    let (wiki, photos, more) = (at("wiki"), at("photos"), at("more"));
    std::fs::create_dir_all(&more).unwrap();
    since(&[&wiki, &photos]);
    let (code, out, _) = bench.run(&["containers"]).await;
    // The plan of the bench has all of it: it is told of one that nobody backs up.
    assert_eq!(code, EXIT_OK, "{out}");
    bench.change(json!({"paths": [at("docs")]})).await;
    let (code, out, _) = bench.run(&["containers"]).await;
    let take = format!("quickrest change-plan Cloud paths+={photos}");
    assert_eq!(code, EXIT_WARNING, "{out}");
    assert!(
        out.ends_with(&format!(
            "! Cloud: wiki keeps data in {photos}, and no plan backs it up.\n    to back it up: {take}\n"
        )),
        "{out}"
    );
    run(&take).await;
    since(&[&wiki, &photos, &more]);
    run("quickrest change-plan Cloud containers+=docker:wiki").await;
    assert_eq!(
        plan().paths,
        [at("html"), at("config"), at("compose.yaml"), wiki, photos, more]
    );
    assert_eq!(bench.run(&["containers"]).await.0, EXIT_OK);
    // The folders written in the command are those, and nobody is asked.
    fake.set(|answers| answers.asked.clear());
    bench
        .ok(&[
            "change-plan",
            "Cloud",
            "containers=docker:cloud-app",
            &format!("paths={}", at("photos")),
        ])
        .await;
    assert_eq!(plan().paths, [at("photos")]);
    assert!(fake.paths().is_empty(), "{:?}", fake.paths());
    // One taken out brings nothing; what a folder of the plan has in it is not written again.
    run("quickrest change-plan Cloud containers+=docker:old").await;
    run("quickrest change-plan Cloud containers-=docker:cloud-app").await;
    assert_eq!(plan().paths, [at("photos")]);
    let whole = bench.path("data");
    run(&format!("quickrest change-plan Cloud paths={whole}")).await;
    run("quickrest change-plan Cloud containers+=docker:wiki").await;
    assert_eq!(plan().paths, [whole]);

    // What cannot be made says why.
    for (words, said) in [
        (
            "containers=docker:nobody",
            "there is no container docker:nobody: quickrest containers lists those there are".to_string(),
        ),
        (
            "containers=docker:cloud-db",
            format!("cloud-db runs a database: its dump is what to back up, in a plan of its own. To make it:\n  {command}"),
        ),
        ("containers=docker:old", "old keeps nothing on this machine".to_string()),
    ] {
        // Its dump has a plan by now: taken away first.
        if words.ends_with("-db") {
            bench.ok(&["delete-plan", "cloud-db", "--yes"]).await;
        }
        let (code, _, err) = bench.run(&["add-plan", "Other", words]).await;
        assert_eq!(
            (code, err.trim_end().trim_start_matches("quickrest: ")),
            (EXIT_FAILED, said.as_str())
        );
    }
    fake.set(|answers| answers.refuses = Some(500));
    let (code, _, err) = bench.run(&["add-plan", "Other", "containers=docker:wiki"]).await;
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("Docker did not tell its containers: not today"), "{err}");
    let (_, _, err) = bench.run(&["add-plan", "Other", "containers=wiki"]).await;
    assert!(err.contains("there is no container wiki"), "{err}");
}

/// What a terminal shows, for who answers there to read it.
static SHOWN: Mutex<String> = Mutex::new(String::new());

/// How many times it asked for the address.
static ASKED: Mutex<u8> = Mutex::new(0);

/// Held by the test that SHOWN is of.
static WATCHED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The terminal that SHOWN is of.
struct Screen;

impl std::io::Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&SHOWN).push_str(&String::from_utf8_lossy(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The address that a browser ends on, from what the terminal shows of the sign-in under way: the service said this.
fn comes_back_with(said: &str) -> String {
    let shown = lock(&SHOWN).clone();
    let address = shown.lines().rfind(|line| line.starts_with("https://accounts.")).unwrap();
    let back = shown.rsplit_once("begins with ").unwrap().1;
    crate::signin::tests::back_with(address, back.split(',').next().unwrap(), said)
}

/// Run a command on a terminal where somebody answers so: its exit code, what it prints, and what the terminal shows.
async fn on_the_screen(
    bench: &Bench,
    arguments: &[&str],
    answer: fn(&str) -> Result<String, String>,
    stop: &CancellationToken,
) -> (u8, String, String) {
    lock(&SHOWN).clear();
    let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
    let (mut out, mut screen) = (Vec::new(), Screen);
    let mut console = Console::new(&mut out, &mut screen, false).asking(answer, || {});
    let code = run(&arguments, &bench.service, &mut console, stop).await;
    (code, String::from_utf8(out).unwrap(), lock(&SHOWN).clone())
}

/// On OneDrive a new storage has a folder of its own, unless the command says what it is to see, or which drive it is;
/// which drive and which folder is found by itself. Signed in to again it stays where it is, or is not changed.
#[tokio::test]
async fn somebody_signs_in_to_onedrive_from_the_terminal() {
    use crate::onedrive::tests::{folder, made_up_graph};
    let _alone = WATCHED.lock().await;
    let bench = Bench::new().await;
    let options = |name: &str| {
        let config = bench.core.parts.store.config();
        let one = config.storages.iter().find(|one| one.name == name);
        one.map(|one| {
            let mut options = one.options.clone();
            options.remove("tenant_url");
            json!(options)
        })
    };
    let sign_in = async |arguments: &[&str], answers: Vec<(u16, Value)>| {
        let (graph, asked) = made_up_graph(answers).await;
        let graph = format!("options.tenant_url={graph}");
        let words = [arguments, &["--sign-in", &graph]].concat();
        let answered = |_: &str| Ok(comes_back_with("code=1"));
        let told = on_the_screen(&bench, &words, answered, &CancellationToken::new()).await;
        let asked: Vec<String> = asked.lock().unwrap().iter().map(|(path, _)| path.clone()).collect();
        (told, asked)
    };
    let new = ["add-storage", "Mine", "kind=onedrive"];
    let there = || (200, folder("F!1", "D1", "personal"));
    let no = |status: u16| {
        (
            status,
            json!({"error": {"code": "itemNotFound", "message": "Item not found"}}),
        )
    };

    // An account without such a folder: nothing is saved, and it is said what to do.
    let ((code, out, err), _) = sign_in(&new, vec![no(403)]).await;
    assert_eq!((code, out.as_str(), options("Mine")), (EXIT_FAILED, "", None), "{err}");
    let says = "Let it see the whole OneDrive, and sign in again. (127.0.0.1: HTTP 403 Item not found) (QR-3063)\n";
    assert!(err.ends_with(says), "{err}");

    let ((_, out, err), asked) = sign_in(&new, vec![there()]).await;
    assert!(out.starts_with("Mine is made. "), "{out}{err}");
    for says in [
        "It sees only a folder of its own in your OneDrive, Apps/rclone, and nothing else.\n",
        "The program that asks there is called rclone",
        "begins with http://localhost:",
        "\nSigned in.\n",
    ] {
        assert!(err.contains(says), "{says}: {err}");
    }
    assert!(!format!("{out}{err}").contains("at-1"), "{out}{err}");
    assert_eq!(asked, ["/v2.0/me/drive/special/approot"]);
    let mine = json!({"access_scopes": crate::onedrive::OWN_FOLDER, "drive_id": "D1", "drive_type": "personal",
        "hard_delete": "true", "root_folder_id": "F!1"});
    assert_eq!(options("Mine"), Some(mine.clone()));

    // Again: the same folder is looked for, and with an account that does not open it nothing changes.
    let ((code, _, err), asked) = sign_in(&["change-storage", "Mine"], vec![there()]).await;
    assert_eq!((code, options("Mine")), (0, Some(mine.clone())), "{err}");
    assert_eq!(asked, ["/v2.0/drives/D1/items/F!1"]);
    let conf = || std::fs::read_to_string(&bench.core.parts.store.rclone.conf).unwrap_or_default();
    let before = conf();
    let ((code, _, err), _) = sign_in(&["change-storage", "Mine"], vec![no(404)]).await;
    assert_eq!((code, options("Mine")), (EXIT_FAILED, Some(mine)), "{err}");
    assert!(
        err.contains("Sign in with the account of before. (127.0.0.1: HTTP 404"),
        "{err}"
    );
    assert_eq!(conf(), before);

    // The whole of it, and the library of a SharePoint: what is written is asked for, or what rclone asks by itself.
    let whole = "options.access_scopes=Files.ReadWrite offline_access";
    let ((_, _, err), asked) = sign_in(&["add-storage", "Whole", "kind=onedrive", whole], vec![there()]).await;
    assert!(err.contains("It sees every file that your account does.\n"), "{err}");
    assert_eq!(asked, ["/v2.0/me/drive/root"]);
    let whole = json!({"access_scopes": "Files.ReadWrite offline_access", "drive_id": "D1", "drive_type": "personal", "hard_delete": "true"});
    assert_eq!(options("Whole"), Some(whole));
    let library = ["add-storage", "Library", "kind=onedrive", "options.drive_id=b!lib"];
    let ((_, _, err), asked) = sign_in(&library, vec![(200, folder("F!2", "b!lib", "documentLibrary"))]).await;
    assert!(err.contains("It sees every file that your account does.\n"), "{err}");
    assert_eq!(asked, ["/v2.0/drives/b!lib/root"]);
    let library = json!({"drive_id": "b!lib", "drive_type": "documentLibrary", "hard_delete": "true"});
    assert_eq!(options("Library"), Some(library));
    // One that is there goes elsewhere when it is told to, and asks for no less than it did.
    let anew = ["change-storage", "Library", "options.drive_id="];
    let ((_, _, err), asked) = sign_in(&anew, vec![there()]).await;
    assert_eq!(asked, ["/v2.0/me/drive/root"], "{err}");
    let mine = json!({"drive_id": "D1", "drive_type": "personal", "hard_delete": "true"});
    assert_eq!(options("Library"), Some(mine));
}

/// From the terminal somebody signs in to the service of a storage as from the page: in a browser that is elsewhere,
/// whose last address is pasted, or on this machine, with nothing to paste. The access of one's own is the file that
/// Google gives.
#[tokio::test]
async fn somebody_signs_in_from_the_terminal() {
    let _alone = WATCHED.lock().await;
    let bench = Bench::new().await;
    let run = async |arguments: &[&str], answer: fn(&str) -> Result<String, String>, stop: &CancellationToken| {
        on_the_screen(&bench, arguments, answer, stop).await
    };
    let never = CancellationToken::new();
    let storage = || {
        let config = bench.core.parts.store.config();
        config.storages.iter().find(|one| one.name == "Drive").cloned()
    };
    let sees = || storage().unwrap().options.get("scope").cloned().unwrap_or_default();
    let conf = || std::fs::read_to_string(&bench.core.parts.store.rclone.conf).unwrap_or_default();
    let access = |name: &str, kind: &str, id: &str| {
        let file = json!({kind: {"client_id": id, "client_secret": "s3cret", "project_id": "p"}});
        std::fs::write(bench.path(name), file.to_string()).unwrap();
        bench.path(name)
    };
    let mine = access("mine.json", "installed", "me");
    let add = ["add-storage", "Drive", "kind=drive", "--access", &mine];

    // Nobody can paste it, the file is of something else, or the storage has a password: nothing is saved.
    let web = access("web.json", "web", "me");
    let nas = ["add-storage", "NAS", "kind=sftp", "options.host=nas.lan"];
    for (words, expected, says) in [
        (
            &add[..],
            EXIT_FAILED,
            "nothing was saved: the address is pasted by who signs in, and there is no terminal",
        ),
        (
            &["add-storage", "Drive", "kind=drive", "--access", &web],
            EXIT_FAILED,
            "not the file of an access for a Desktop app",
        ),
        (
            &[&nas[..], &["--sign-in"]].concat(),
            EXIT_USAGE,
            "not signed in to with a browser",
        ),
        (
            &[&nas[..], &["--access", &mine]].concat(),
            EXIT_USAGE,
            "--access is for a storage of Google Drive",
        ),
        (
            &["change-storage", "disk"],
            EXIT_USAGE,
            "what is to change? quickrest storage STORAGE --all shows its fields",
        ),
    ] {
        let (code, out, err) = bench.run(words).await;
        assert_eq!((code, out.as_str()), (expected, ""), "{err}");
        assert!(err.contains(says), "{err}");
    }
    assert_eq!((storage(), conf().contains("s3cret")), (None, false));
    // Not approved.
    let (code, _, err) = run(&add, |_| Ok(comes_back_with("error=access_denied")), &never).await;
    assert_eq!((code, storage()), (EXIT_FAILED, None));
    assert!(
        err.ends_with("quickrest: The access was not approved on the page of the service. (No code returned by remote server: access_denied) (QR-3054)\n"),
        "{err}"
    );

    // Without an access of one's own the service names rclone, which is not what one looks for.
    let shared = ["add-storage", "Box", "kind=box", "--sign-in"];
    let (_, _, err) = run(&shared, |_| Ok(comes_back_with("error=access_denied")), &never).await;
    assert!(err.contains("\n\nThe program that asks there is called rclone"), "{err}");

    // An address that is not the one, nothing at all, then the right one.
    let (_, out, err) = run(
        &add,
        |question| {
            assert_eq!(question, "The address (what you paste does not show): ");
            let mut asked = lock(&ASKED);
            *asked += 1;
            Ok(match *asked {
                1 => "http://127.0.0.1/".into(),
                2 => " ".into(),
                _ => comes_back_with("code=abc"),
            })
        },
        &never,
    )
    .await;
    assert!(out.starts_with("Drive is made. "), "{out}{err}");
    for says in [
        "\n\nhttps://accounts.example.com/auth?",
        "This is not the address to bring back",
        "\nSigned in.\n",
    ] {
        assert!(err.contains(says), "{says}: {err}");
    }
    // It is the access of their own that Google names, and not rclone's.
    assert!(!err.contains("is called rclone"), "{err}");
    assert!(
        conf().contains("at-abc") && !format!("{out}{err}").contains("abc") && !err.contains("s3cret"),
        "{err}"
    );
    assert_eq!(
        (storage().unwrap().options["client_id"].as_str(), sees().as_str()),
        ("me", "drive.file")
    );

    // Again, on this machine: the browser brings it back by itself, and the question is left there.
    let (_, out, err) = run(
        &["change-storage", "Drive", "--sign-in"],
        |_| {
            let there = url::Url::parse(&comes_back_with("code=second")).unwrap();
            let mut port = std::net::TcpStream::connect(("127.0.0.1", there.port().unwrap())).unwrap();
            let asks = format!("GET /?{} HTTP/1.0\r\n\r\n", there.query().unwrap());
            std::io::Write::write_all(&mut port, asks.as_bytes()).unwrap();
            std::thread::sleep(Duration::from_secs(60));
            Err("nobody".into())
        },
        &never,
    )
    .await;
    assert!(out.starts_with("~ secrets.token: changed\nDrive is changed."), "{out}{err}");
    assert!(conf().contains("at-second") && !conf().contains("at-abc"), "{}", conf());
    // With another access the files made before are seen only with the whole Drive.
    let other = access("other.json", "installed", "other");
    let change = ["change-storage", "Drive", "--access", &other];
    let (_, out, err) = run(&change, |_| Ok(comes_back_with("code=third")), &never).await;
    assert!(out.contains("~ secrets.client_secret: changed\n"), "{out}{err}");
    assert_eq!(
        (storage().unwrap().options["client_id"].as_str(), sees().as_str()),
        ("other", "drive")
    );

    // Ctrl+C gives it up: rclone listens no more.
    let stop = CancellationToken::new();
    let leaves = async {
        while !lock(&SHOWN).contains("https://accounts.") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stop.cancel();
    };
    let waits = |_: &str| {
        std::thread::sleep(Duration::from_secs(60));
        Err("nobody".into())
    };
    let ((code, ..), ()) = tokio::join!(run(&["change-storage", "Drive", "--sign-in"], waits, &stop), leaves);
    assert_eq!(code, EXIT_LEFT);
    let there = url::Url::parse(&comes_back_with("code=late")).unwrap();
    let since = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", there.port().unwrap())).is_ok() {
        assert!(since.elapsed() < Duration::from_secs(8), "it listens still");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!conf().contains("at-late"));
}
