//! The program itself, as a shell runs it: what the tests of its parts do not see.

use std::fs::OpenOptions;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};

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
