//! The program itself, as a shell runs it: what the tests of its parts do not see.

use std::fs::OpenOptions;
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
