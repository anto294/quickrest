//! The program itself, as a shell runs it: what the tests of its parts do not see.

use std::fs::OpenOptions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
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
    /// Killed, if it did not end.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let core = Command::new(env!("CARGO_BIN_EXE_quickrest"))
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("CONFIG_DIR", dir.path().join("config"))
        .env("ENGINE_BIN", "/nonexistent/quickrest-engine")
        .env("WEBUI_PORT", free.to_string())
        .env("ENABLE_TLS", "false")
        .env("UPDATE_CHECK", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut core = Service(core);
    let pid = core.0.id().to_string();
    let limit = Instant::now() + Duration::from_secs(20);
    // The web part listens: it is there, and it is itself.
    while std::net::TcpStream::connect(("127.0.0.1", free)).is_err() {
        assert!(
            Instant::now() < limit && core.0.try_wait().unwrap().is_none(),
            "it did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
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

/// As an option of the container the same would keep QuickRest, with Podman where AppArmor is on, from stopping its own programs.
#[test]
fn a_container_is_not_given_the_option() {
    for file in ["packaging/docker-compose.yml", "docs/getting-started/install.md"] {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let given = text.lines().find(|line| line.trim_start().starts_with("- no-new-privileges"));
        assert_eq!(given, None, "{file}");
    }
}
