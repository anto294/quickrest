//! The restic console of a plan: a command typed in the page, run on one of the plan's
//! repositories as an operation, its output in the operation's log.
//!
//! The core runs as root, so the console is no shell and no free restic: the words come as
//! a list (never through a shell), and each must be on a closed list. The subcommands are
//! those that only read the repository, plus `unlock` (stale locks only); no flag that
//! starts a program (`--password-command`, `-o rclone.program=...`), names another
//! repository or key, or writes to the host (`restore`, `dump`, `mount`, `backup`) can get
//! through. The repository, its password and its options are QuickRest's, as for every
//! other operation.

// ---------------------------
//   Constants
// ---------------------------
/// Characters a shell would act on. No shell ever reads the words (they are restic's
/// arguments as they are), so these would be plain text; they are refused anyway, so a
/// line that looks like `snapshots & rm -rf /` is never queued, and so no later change
/// can turn them into a way out.
const SHELL_CHARS: &[char] = &['&', ';', '|', '$', '`', '<', '>'];
/// The most words a command may have, and the longest word.
const MAX_WORDS: usize = 32;
const MAX_WORD: usize = 512;
/// The flags every subcommand takes: (name, takes a value).
const GLOBAL: &[(&str, bool)] = &[
    ("--json", false),
    ("--quiet", false),
    ("-q", false),
    ("--verbose", false),
    ("-v", false),
];
/// The flags that pick snapshots, shared by several subcommands.
const PICK: &[(&str, bool)] = &[("--host", true), ("-H", true), ("--path", true), ("--tag", true)];
/// The subcommands, each with its own flags and, when it has a closed set of first
/// words, those words.
const COMMANDS: &[Command] = &[
    Command {
        name: "snapshots",
        flags: &[
            ("--compact", false),
            ("-c", false),
            ("--group-by", true),
            ("-g", true),
            ("--latest", true),
        ],
        pick: true,
        first: None,
    },
    Command {
        name: "ls",
        flags: &[
            ("--long", false),
            ("-l", false),
            ("--recursive", false),
            ("--human-readable", false),
            ("--sort", true),
            ("--reverse", false),
        ],
        pick: true,
        first: None,
    },
    Command {
        name: "find",
        flags: &[
            ("--long", false),
            ("-l", false),
            ("--ignore-case", false),
            ("-i", false),
            ("--human-readable", false),
            ("--show-pack-id", false),
            ("--pack", false),
            ("--blob", false),
            ("--tree", false),
            ("--snapshot", true),
            ("-s", true),
            ("--newest", true),
            ("-N", true),
            ("--oldest", true),
            ("-O", true),
        ],
        pick: true,
        first: None,
    },
    Command {
        name: "diff",
        flags: &[("--metadata", false)],
        pick: false,
        first: None,
    },
    Command {
        name: "stats",
        flags: &[("--mode", true)],
        pick: true,
        first: None,
    },
    Command {
        name: "check",
        flags: &[("--read-data", false), ("--read-data-subset", true), ("--with-cache", false)],
        pick: false,
        first: None,
    },
    Command {
        name: "list",
        flags: &[],
        pick: false,
        first: Some(&["blobs", "packs", "index", "snapshots", "keys", "locks"]),
    },
    Command {
        name: "cat",
        flags: &[],
        pick: false,
        first: Some(&["config", "snapshot"]),
    },
    Command {
        name: "key",
        flags: &[],
        pick: false,
        first: Some(&["list"]),
    },
    Command {
        name: "unlock",
        flags: &[],
        pick: false,
        first: None,
    },
    Command {
        name: "version",
        flags: &[],
        pick: false,
        first: None,
    },
];

// ---------------------------
//   Command
// ---------------------------
/// A subcommand the console runs.
struct Command {
    /// Its name, the first word.
    name: &'static str,
    /// Its own flags: (name, takes a value).
    flags: &'static [(&'static str, bool)],
    /// Whether it takes the flags that pick snapshots (PICK).
    pick: bool,
    /// The words its first argument may be, when they are a closed set.
    first: Option<&'static [&'static str]>,
}

// ---------------------------
//   names
// ---------------------------
/// The subcommands the console runs, for the page.
#[must_use]
pub fn names() -> Vec<&'static str> {
    COMMANDS.iter().map(|c| c.name).collect()
}

// ---------------------------
//   check_command
// ---------------------------
/// The words of a restic command, when the console may run them; else the code of why not.
/// "restic" in front is dropped. A flag's value goes after "=" or as the next word; after
/// "--" every word is an argument.
///
/// # Errors
/// `command_empty`, `command_too_long`, `command_not_allowed` (the subcommand),
/// `flag_not_allowed` or `argument_not_allowed`.
pub fn check_command(words: &[String]) -> Result<Vec<String>, &'static str> {
    let words: Vec<&String> = words.iter().skip_while(|w| w.as_str() == "restic").collect();
    if words.is_empty() {
        return Err("command_empty");
    }
    if words.len() > MAX_WORDS || words.iter().any(|w| w.len() > MAX_WORD || w.is_empty()) {
        return Err("command_too_long");
    }
    if words
        .iter()
        .any(|w| w.chars().any(|c| c.is_control() || SHELL_CHARS.contains(&c)))
    {
        return Err("argument_not_allowed");
    }
    let Some(command) = COMMANDS.iter().find(|c| c.name == words[0].as_str()) else {
        return Err("command_not_allowed");
    };
    let flag = |name: &str| {
        GLOBAL
            .iter()
            .chain(command.flags)
            .chain(if command.pick { PICK } else { &[] })
            .find(|(f, _)| *f == name)
            .map(|(_, value)| *value)
    };
    let mut arguments = Vec::new();
    let mut rest = words[1..].iter();
    let mut only_arguments = false;
    while let Some(word) = rest.next() {
        if only_arguments || !word.starts_with('-') {
            arguments.push(word.as_str());
            continue;
        }
        if word.as_str() == "--" {
            only_arguments = true;
            continue;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word.as_str(), None),
        };
        match (flag(name), inline) {
            // A flag alone, or one with its value after "=".
            (Some(false), None) | (Some(true), Some(_)) => {}
            // Its value is the next word, whatever it is (it is only a value).
            (Some(true), None) => {
                if rest.next().is_none() {
                    return Err("flag_not_allowed");
                }
            }
            _ => return Err("flag_not_allowed"),
        }
    }
    if let Some(first) = command.first {
        match arguments.first() {
            Some(word) if first.contains(word) => {}
            _ => return Err("argument_not_allowed"),
        }
    }
    Ok(words.into_iter().cloned().collect())
}

// ---------------------------
//   Tests
// ---------------------------
#[cfg(test)]
mod tests {
    use super::*;

    /// The words of a command line split on spaces.
    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    /// What reads the repository goes through, as typed (restic in front dropped).
    #[test]
    fn reading_commands_pass() {
        for line in [
            "snapshots",
            "restic snapshots --json --latest 1",
            "snapshots --host=nas --tag daily -c",
            "ls latest /etc --long",
            "find *.pdf -i --snapshot abc123",
            "find -- -weird-name",
            "diff abc def --metadata",
            "stats --mode raw-data",
            "check --read-data-subset=5%",
            "list snapshots",
            "cat config",
            "cat snapshot abc123",
            "key list --json",
            "unlock",
            "version",
        ] {
            assert!(check_command(&words(line)).is_ok(), "{line}");
        }
        assert_eq!(check_command(&words("restic snapshots -q")).unwrap(), ["snapshots", "-q"]);
        // A value given as the next word may look like a flag: it is only a value.
        assert!(check_command(&words("snapshots --host -o")).is_ok());
    }

    /// Nothing that writes, starts a program, names another repository or key, or is
    /// not on the list.
    #[test]
    fn everything_else_is_refused() {
        for (line, code) in [
            ("", "command_empty"),
            ("restic", "command_empty"),
            ("restore latest --target /", "command_not_allowed"),
            ("dump latest /etc/shadow", "command_not_allowed"),
            ("backup /etc", "command_not_allowed"),
            ("mount /mnt", "command_not_allowed"),
            ("forget --keep-last 1", "command_not_allowed"),
            ("prune", "command_not_allowed"),
            ("self-update", "command_not_allowed"),
            ("init", "command_not_allowed"),
            ("SNAPSHOTS", "command_not_allowed"),
            ("snapshots --password-command=sh", "flag_not_allowed"),
            ("snapshots -o rclone.program=/bin/sh", "flag_not_allowed"),
            ("snapshots --option=sftp.command=sh", "flag_not_allowed"),
            ("snapshots -r /tmp/other", "flag_not_allowed"),
            ("snapshots --repo=/tmp/other", "flag_not_allowed"),
            ("snapshots --password-file /etc/x", "flag_not_allowed"),
            ("snapshots --cache-dir /etc", "flag_not_allowed"),
            ("snapshots -vv", "flag_not_allowed"),
            ("snapshots --host", "flag_not_allowed"),
            ("unlock --remove-all", "flag_not_allowed"),
            ("check --read-data --mode x", "flag_not_allowed"),
            ("cat masterkey", "argument_not_allowed"),
            ("cat", "argument_not_allowed"),
            ("key add", "argument_not_allowed"),
            ("key passwd", "argument_not_allowed"),
            ("list everything", "argument_not_allowed"),
            ("snapshots & rm -rf /", "argument_not_allowed"),
            ("snapshots && id", "argument_not_allowed"),
            ("snapshots;id", "argument_not_allowed"),
            ("snapshots | sh", "argument_not_allowed"),
            ("ls $(id)", "argument_not_allowed"),
            ("ls `id`", "argument_not_allowed"),
            ("ls latest > /etc/passwd", "argument_not_allowed"),
            ("find x < /etc/shadow", "argument_not_allowed"),
            ("find --host=a&b x", "argument_not_allowed"),
        ] {
            assert_eq!(
                check_command(&words(line).into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>()),
                Err(code),
                "{line}"
            );
        }
        assert_eq!(check_command(&words(&"ls ".repeat(40))), Err("command_too_long"));
        assert_eq!(check_command(&["ls".into(), "a".repeat(600)]), Err("command_too_long"));
        assert_eq!(check_command(&["ls".into(), String::new()]), Err("command_too_long"));
        assert_eq!(check_command(&["ls".into(), "a\nb".into()]), Err("argument_not_allowed"));
        assert!(names().contains(&"snapshots"));
    }
}
