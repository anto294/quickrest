//! The program itself, as a shell runs it: what the tests of its parts do not see.

use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

/// `config export` when what it writes cannot be written: said, with an exit code of failure, on a
/// full disk; nothing to say when its reader had enough. Never a panic.
#[test]
fn an_answer_that_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let run = |out: Stdio| {
        let done = Command::new(env!("CARGO_BIN_EXE_quickrest"))
            .args(["config", "export"])
            .env("CONFIG_DIR", dir.path())
            .stdout(out)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        (done.status.code(), String::from_utf8(done.stderr).unwrap())
    };
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let (code, err) = run(full.into());
    assert_eq!(code, Some(1), "{err}");
    assert!(err.starts_with("quickrest: cannot write the answer: "), "{err}");
    // A pipe that nobody reads any more, as after head.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    assert_eq!(run(writer.into()), (Some(0), String::new()));
}

/// `config check` of a file whose name, or what is written in it, would move the terminal of who
/// checks it: shown for what it is.
#[test]
fn a_file_does_not_move_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a\u{1b}[2J\u{202e}b.yaml");
    let check = || {
        let done = Command::new(env!("CARGO_BIN_EXE_quickrest"))
            .args(["config", "check"])
            .arg(&file)
            .env("CONFIG_DIR", dir.path())
            .output()
            .unwrap();
        let said = String::from_utf8([done.stdout, done.stderr].concat()).unwrap();
        assert_eq!(done.status.code(), Some(1), "{said}");
        let moves = |c: char| (c.is_control() && c != '\n') || c == '\u{202e}';
        assert!(!said.contains(moves), "{said:?}");
        said
    };
    // It is not there.
    assert!(check().contains(r"a\u{1b}[2J\u{202e}b.yaml"));
    std::fs::write(&file, "version: 1\nstorages:\n  - name: \"x\\e[2Jy\"\n    colour: 1\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let said = check();
    assert!(said.contains(r"storages[x\u{1b}[2Jy]") && !said.contains("\n\n"), "{said}");
}

/// A service started for a test: it does not outlive it.
struct Service(Child);

impl Drop for Service {
    /// Asked to end, so that its web part ends too: of one that is killed that may stay. Killed, if it does not.
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-TERM", &self.0.id().to_string()]).status();
        let limit = Instant::now() + Duration::from_secs(10);
        while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The service on a folder and a port of a test, with nothing of the environment of this one.
fn quickrest(folder: &Path, port: u16) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_quickrest"));
    command
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("CONFIG_DIR", folder.join("config"))
        .env("ENGINE_BIN", "/nonexistent/quickrest-engine")
        .env("WEBUI_PORT", port.to_string())
        .env("ENABLE_TLS", "false")
        .env("UPDATE_CHECK", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// That service, once its web part answers.
fn started(folder: &Path, port: u16) -> Service {
    started_as(&mut quickrest(folder, port), port)
}

/// A service started by a command, once its web part answers.
fn started_as(command: &mut Command, port: u16) -> Service {
    let mut core = Service(command.spawn().unwrap());
    let limit = Instant::now() + Duration::from_secs(20);
    while !answers(port) {
        assert!(
            Instant::now() < limit && core.0.try_wait().unwrap().is_none(),
            "it did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    core
}

/// What /proc says of every thread of a process under a name.
fn threads(pid: &str, name: &str) -> Vec<String> {
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten();
    let status = tasks.filter_map(|task| std::fs::read_to_string(task.path().join("status")).ok());
    status
        .filter_map(|text| {
            let line = text.lines().find_map(|line| line.strip_prefix(name))?;
            Some(line.trim_start_matches(':').trim().to_string())
        })
        .collect()
}

/// A port that nobody listens at, below those that the system gives to who asks for any: one of those may be
/// another program's by the time it is used. Never the same twice: the tests run beside each other.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let from = 20_000 + u16::try_from(std::process::id() % 10_000).unwrap();
    let mut ports = std::iter::repeat_with(|| from + NEXT.fetch_add(1, Ordering::Relaxed)).take(1_000);
    let free = |port: &u16| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok();
    ports.find(free).expect("a free port")
}

/// Whether QuickRest answers at a port: a connection alone may be to another program.
fn answers(port: u16) -> bool {
    let Ok(mut web) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let mut said = [0; 12];
    let _ = web.set_read_timeout(Some(Duration::from_secs(5)));
    let asked = web.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    asked.is_ok() && web.read_exact(&mut said).is_ok() && said == *b"HTTP/1.1 200"
}

/// The web part that a service started: its process.
fn gateway_of(pid: &str) -> Option<String> {
    let all = std::fs::read_dir("/proc").unwrap().flatten();
    let mut names = all.map(|entry| entry.file_name().to_string_lossy().into_owned());
    let started = |one: &str| threads(one, "PPid").first().is_some_and(|parent| parent == pid);
    let is_it = |one: &str| std::fs::read(format!("/proc/{one}/cmdline")).is_ok_and(|asked| asked.ends_with(b"\0gateway\0"));
    names.find(|one| one.parse::<u32>().is_ok() && started(one) && is_it(one))
}

/// Neither the service nor the web part that it starts can gain a privilege from a program that they start: they see to it
/// themselves, whatever started them. And the service ends when it is asked to.
#[test]
fn the_service_gives_up_new_privileges() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = started(dir.path(), free_port());
    let pid = core.0.id().to_string();
    let limit = Instant::now() + Duration::from_secs(20);
    let gateway = gateway_of(&pid).expect("the web part is a process of its own");
    for one in [&pid, &gateway] {
        let given_up = threads(one, "NoNewPrivs");
        assert!(given_up.len() > 1 && given_up.iter().all(|flag| flag == "1"), "{given_up:?}");
    }
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    while core.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < limit, "it did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!Path::new("/proc").join(&gateway).exists());
}

/// Its name alone, where it runs already, as `docker exec quickrest quickrest`: a second service would make every backup
/// twice. It says so at once, with what the one that runs can be asked, and leaves that one as it is. Started by systemd,
/// or as another container on the same folder, it says it in a line.
#[test]
fn a_second_one_on_the_same_folder_does_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let (port, other) = (free_port(), free_port());
    let mut first = started(dir.path(), port);
    let second = |by_systemd: bool| {
        let mut command = quickrest(dir.path(), other);
        if by_systemd {
            command.env("INVOCATION_ID", "1234");
        }
        let began = Instant::now();
        let done = command.stdout(Stdio::piped()).stderr(Stdio::piped()).output().unwrap();
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (done.status.code(), text(done.stdout), text(done.stderr))
    };
    let folder = dir.path().join("config");
    let said = format!(
        "quickrest: QuickRest is running already, on the configuration in {}: ",
        folder.display()
    );
    let written = || {
        let mut files: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        files.sort();
        files
    };
    let before = written();
    let (code, out, err) = second(false);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.starts_with(&said) && err.contains("write a command after its name"),
        "{err}"
    );
    assert!(
        out.contains("usage: quickrest COMMAND") && out.contains("\n  status "),
        "{out}"
    );
    let (code, out, err) = second(true);
    assert_eq!((code, out.as_str(), err.lines().count()), (Some(1), "", 1), "{err}");
    // So it is where the one that runs answers no command: it has the folder.
    std::fs::remove_file(folder.join("cli.sock")).unwrap();
    let (code, _, err) = second(false);
    assert!(code == Some(1) && err.starts_with(&said), "{err}");
    std::fs::File::create(folder.join("cli.sock")).unwrap();
    assert_eq!(written(), before);
    assert!(answers(port) && !answers(other));
    // Once it has ended another one starts, also when it was killed; its web part is not left there by this test.
    let web = gateway_of(&first.0.id().to_string()).expect("its web part");
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    let _ = Command::new("kill").args(["-KILL", &web]).status();
    std::fs::remove_file(folder.join("cli.sock")).unwrap();
    drop(started(dir.path(), other));
}

/// With its port taken by another program the log does not say that the web part listens: it says it once it does, and
/// that is as soon as the port is free.
#[test]
fn the_log_says_that_it_listens_once_it_does() {
    let dir = tempfile::tempdir().unwrap();
    // For an instant a port is open too in what a test beside this one starts at that moment.
    let take = |port: u16| Some((std::net::TcpListener::bind(("0.0.0.0", port)).ok()?, port));
    let (other, port) = std::iter::repeat_with(free_port).find_map(take).unwrap();
    let said = dir.path().join("said");
    let file = std::fs::File::create(&said).unwrap();
    let _core = Service(quickrest(dir.path(), port).stdout(file).spawn().unwrap());
    let log = || std::fs::read_to_string(&said).unwrap();
    let until = |words: &str| {
        let limit = Instant::now() + Duration::from_secs(20);
        while !log().contains(words) {
            assert!(Instant::now() < limit, "it does not say \"{words}\": {}", log());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    until(&format!("cannot listen on 0.0.0.0:{port}: "));
    until("Starting again in ");
    assert!(!log().contains("listening on port"), "{}", log());
    drop(other);
    until(&format!("listening on port {port} (HTTP) "));
    assert!(answers(port));
}

/// What in the environment is not as who wrote it meant it stops nothing, and is said, in the log and by the command that
/// says how it goes: quotes that docker compose leaves around a value, a name and a word with a slip, letters that are
/// no text.
#[test]
fn a_slip_in_the_environment_is_told() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let given = || {
        let mut command = quickrest(dir.path(), port);
        command
            .env("TZ", "\"Asia/Tokyo\"")
            .env("PROTECT_SNAPSHOTS", "'true'")
            .env("UPDATE_FROM_UI", "ture")
            .env("BACKUP_ROOT", "/srv")
            .env("BACKUP_ROOTS", "/nonexistent/a,/nonexistent/b")
            .env("SOMEBODY", std::ffi::OsStr::from_bytes(b"Jos\xe9"));
        command
    };
    let said = dir.path().join("said");
    let _core = started_as(given().stdout(std::fs::File::create(&said).unwrap()), port);
    let log = std::fs::read_to_string(&said).unwrap();
    let asked = |command: &str| {
        let done = given()
            .arg(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let told = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        assert!(done.status.success(), "{}", told(done.stderr));
        told(done.stdout)
    };
    let status = asked("status");
    for words in [
        "UPDATE_FROM_UI is \"ture\", which is neither true nor false: it is taken for false.",
        "BACKUP_ROOT is not a setting of QuickRest, and does nothing. Is it BACKUP_ROOTS?",
        "There is nothing to back up yet: /nonexistent/a, /nonexistent/b is not there.",
        "PROTECT_SNAPSHOTS is on: no snapshot is ever deleted.",
    ] {
        assert!(log.contains(&format!("WARNING: {words}")), "{words}: {log}");
        assert!(status.contains(words), "{words}: {status}");
    }
    assert!(!log.contains("time zone") && !log.contains("SOMEBODY"), "{log}");
    let system = asked("system");
    assert!(system.contains("Asia/Tokyo (UTC+09:00)"), "{system}");
}

/// `quickrest update` as a person types it, without the settings of the service: how this copy is updated, and no record
/// of an update that failed.
#[test]
fn an_update_typed_by_hand_says_how() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("config")).unwrap();
    let ran = |by_systemd: bool| {
        let mut command = quickrest(dir.path(), 1);
        if by_systemd {
            command.env("INVOCATION_ID", "1234");
        }
        let done = command.arg("update").stderr(Stdio::piped()).output().unwrap();
        assert_eq!(done.status.code(), Some(1));
        let recorded = dir.path().join("config/update-result.json").exists();
        (String::from_utf8(done.stderr).unwrap(), recorded)
    };
    let (said, recorded) = ran(false);
    assert!(said.contains("cargo build --release") && !recorded, "{said}");
    let (said, recorded) = ran(true);
    assert!(said.contains("UPDATE_FROM_UI is not true") && recorded, "{said}");
}

/// As an option of the container the same would keep QuickRest, with Podman where AppArmor is on, from stopping its own programs.
#[test]
fn a_container_is_not_given_the_option() {
    for file in ["packaging/docker-compose.yml", "docs/getting-started/install.md"] {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let given = text.lines().find(|line| line.trim_start().starts_with("- no-new-privileges"));
        assert_eq!(given, None, "{file}");
    }
}
