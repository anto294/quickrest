//! A password asked on the terminal, without showing what is typed.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Mutex;

use nix::sys::termios::{LocalFlags, SetArg, Termios, tcgetattr, tcsetattr};

use crate::procs::lock;

/// The most letters read of an answer.
const MOST: u64 = 4096;
/// A terminal that shows nothing of what is typed now, and how it was.
static SILENT: Mutex<Option<(File, Termios)>> = Mutex::new(None);

// ---------------------------
//   secret
// ---------------------------
/// Ask for something on the terminal of this command, whatever its input and output are.
pub fn secret(prompt: &str) -> Result<String, String> {
    let terminal = File::options().read(true).write(true).open("/dev/tty");
    ask(
        &terminal.map_err(|_| "there is no terminal to ask it on".to_string())?,
        prompt,
    )
}

/// Ask on a terminal: the line typed, without its end.
fn ask(terminal: &File, prompt: &str) -> Result<String, String> {
    let failed = |err: &dyn std::fmt::Display| format!("cannot ask on the terminal: {err}");
    let before = tcgetattr(terminal).map_err(|err| failed(&err))?;
    let mut silent = before.clone();
    silent.local_flags.remove(LocalFlags::ECHO);
    silent.local_flags.insert(LocalFlags::ECHONL);
    let kept = terminal.try_clone().map_err(|err| failed(&err))?;
    *lock(&SILENT) = Some((kept, before));
    // What was typed before the question is no answer to it.
    let answer = tcsetattr(terminal, SetArg::TCSAFLUSH, &silent)
        .map_err(|err| failed(&err))
        .and_then(|()| read(terminal, prompt).map_err(|err| failed(&err)));
    shown_again(false);
    answer
}

/// Write the question and read a line.
fn read(mut terminal: &File, prompt: &str) -> std::io::Result<String> {
    terminal.write_all(prompt.as_bytes())?;
    terminal.flush()?;
    let mut line = String::new();
    BufReader::new(terminal.take(MOST)).read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

// ---------------------------
//   restore
// ---------------------------
/// Have the terminal show what is typed again, as before the question: also when Ctrl+C ends the
/// command while it waits for the answer.
pub fn restore() {
    shown_again(true);
}

/// Put the terminal as it was; left: the question was not answered, and its line has no end yet.
fn shown_again(left: bool) {
    if let Some((mut terminal, before)) = lock(&SILENT).take() {
        let _ = tcsetattr(&terminal, SetArg::TCSADRAIN, &before);
        if left {
            let _ = terminal.write_all(b"\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// What a terminal shows, as it comes.
    struct Screen(Arc<Mutex<String>>);

    impl Screen {
        /// Follow what comes out of the other end of a terminal.
        fn of(mut end: File) -> Self {
            let shown = Arc::new(Mutex::new(String::new()));
            let kept = Arc::clone(&shown);
            std::thread::spawn(move || {
                let mut bytes = [0; 256];
                while let Ok(count @ 1..) = end.read(&mut bytes) {
                    lock(&kept).push_str(&String::from_utf8_lossy(&bytes[..count]));
                }
            });
            Self(shown)
        }

        /// Wait until it shows this and nothing else, for a moment and not for ever.
        fn shows(&self, text: &str) {
            let start = Instant::now();
            while *lock(&self.0) != text {
                assert!(start.elapsed().as_secs() < 5, "{:?}, not {text:?}", lock(&self.0));
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// What is typed is read and not shown; the terminal is then as it was, and also when the
    /// question is left unanswered.
    #[test]
    fn what_is_typed_does_not_show() {
        let pair = nix::pty::openpty(None, None).unwrap();
        let (mut person, terminal) = (File::from(pair.master), File::from(pair.slave));
        let screen = Screen::of(person.try_clone().unwrap());
        let echoes = || tcgetattr(&terminal).unwrap().local_flags.contains(LocalFlags::ECHO);
        assert!(echoes());
        let asked = terminal.try_clone().unwrap();
        let answer = std::thread::spawn(move || ask(&asked, "Password of anna: "));
        screen.shows("Password of anna: ");
        assert!(!echoes());
        person.write_all("pässwörd with spaces \n".as_bytes()).unwrap();
        assert_eq!(answer.join().unwrap().unwrap(), "pässwörd with spaces ");
        // The end of the line is all that shows of it.
        screen.shows("Password of anna: \r\n");
        assert!(echoes());

        // Ctrl+C: the thread that reads is left where it is, the terminal is put right.
        let asked = terminal.try_clone().unwrap();
        std::thread::spawn(move || ask(&asked, "Again: "));
        screen.shows("Password of anna: \r\nAgain: ");
        assert!(!echoes());
        restore();
        screen.shows("Password of anna: \r\nAgain: \r\n");
        assert!(echoes());
        // With no question open there is nothing to put right: only what is typed now shows.
        restore();
        person.write_all(b"x\n").unwrap();
        screen.shows("Password of anna: \r\nAgain: \r\nx\r\n");
    }
}
