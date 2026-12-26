//! The restic console of a plan: a command typed in the page, run on one of the plan's
//! repositories as an operation, its output in the operation's log.
//!
//! The core runs as root, so the console is no shell and no free restic: the words come as
//! a list (never through a shell), and each must be on a closed list. Most subcommands only
//! read the repository, plus `unlock` (stale locks only). A few change it (`tag`, `forget`,
//! `prune`, `repair index|packs|snapshots`): check_command says so, and the API runs those only
//! on a request whose password (and one-time code) the gateway checked again. No flag that
//! starts a program (`--password-command`, `-o rclone.program=...`), names another
//! repository or key, writes to the host (`restore`, `dump`, `mount`, `backup`), changes a key,
//! or is marked unsafe by restic (`--unsafe-*`) can get through; `repair packs`, which writes a copy
//! of each damaged pack where it runs, does so in a folder of its own (writes_packs). The
//! repository, its password and its options are QuickRest's, as for every other operation.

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
        writes: false,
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
        writes: false,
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
        writes: false,
    },
    Command {
        name: "diff",
        flags: &[("--metadata", false)],
        pick: false,
        first: None,
        writes: false,
    },
    Command {
        name: "stats",
        flags: &[("--mode", true)],
        pick: true,
        first: None,
        writes: false,
    },
    Command {
        name: "check",
        flags: &[("--read-data", false), ("--read-data-subset", true), ("--with-cache", false)],
        pick: false,
        first: None,
        writes: false,
    },
    Command {
        name: "list",
        flags: &[],
        pick: false,
        first: Some(&["blobs", "packs", "index", "snapshots", "keys", "locks"]),
        writes: false,
    },
    Command {
        name: "cat",
        flags: &[],
        pick: false,
        first: Some(&["config", "snapshot"]),
        writes: false,
    },
    Command {
        name: "key",
        flags: &[],
        pick: false,
        first: Some(&["list"]),
        writes: false,
    },
    Command {
        name: "unlock",
        flags: &[],
        pick: false,
        first: None,
        writes: false,
    },
    Command {
        name: "tag",
        flags: &[("--add", true), ("--remove", true), ("--set", true)],
        pick: true,
        first: None,
        writes: true,
    },
    Command {
        name: "forget",
        flags: &[
            ("--keep-last", true),
            ("-l", true),
            ("--keep-hourly", true),
            ("-H", true),
            ("--keep-daily", true),
            ("-d", true),
            ("--keep-weekly", true),
            ("-w", true),
            ("--keep-monthly", true),
            ("-m", true),
            ("--keep-yearly", true),
            ("-y", true),
            ("--keep-within", true),
            ("--keep-within-hourly", true),
            ("--keep-within-daily", true),
            ("--keep-within-weekly", true),
            ("--keep-within-monthly", true),
            ("--keep-within-yearly", true),
            ("--keep-tag", true),
            ("--compact", false),
            ("-c", false),
            ("--group-by", true),
            ("-g", true),
            ("--dry-run", false),
            ("-n", false),
            ("--prune", false),
            ("--max-unused", true),
            ("--max-repack-size", true),
            ("--repack-cacheable-only", false),
            ("--repack-uncompressed", false),
            ("--repack-smaller-than", true),
        ],
        pick: true,
        first: None,
        writes: true,
    },
    Command {
        name: "prune",
        flags: &[
            ("--dry-run", false),
            ("-n", false),
            ("--max-unused", true),
            ("--max-repack-size", true),
            ("--repack-cacheable-only", false),
            ("--repack-uncompressed", false),
            ("--repack-smaller-than", true),
        ],
        pick: false,
        first: None,
        writes: true,
    },
    Command {
        name: "repair",
        flags: &[
            ("--read-all-packs", false),
            ("--dry-run", false),
            ("-n", false),
            ("--forget", false),
        ],
        pick: false,
        first: Some(&["index", "packs", "snapshots"]),
        writes: true,
    },
    Command {
        name: "version",
        flags: &[],
        pick: false,
        first: None,
        writes: false,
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
    /// Whether it changes the repository (run only after the password is checked again).
    writes: bool,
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
//   split
// ---------------------------
/// The flags (by name, without a value) and the arguments among the words after a
/// subcommand, as restic reads them: a flag's value goes after "=" or as the next word,
/// and after "--" every word is an argument. So a word that only looks like a flag (the
/// value of another, or one after "--") is not taken for one.
///
/// # Errors
/// `flag_not_allowed`: a flag the subcommand does not take, or one without its value.
fn split<'a>(command: &Command, words: &[&'a String]) -> Result<(Vec<&'a str>, Vec<&'a str>), &'static str> {
    let flag = |name: &str| {
        GLOBAL
            .iter()
            .chain(command.flags)
            .chain(if command.pick { PICK } else { &[] })
            .find(|(f, _)| *f == name)
            .map(|(_, value)| *value)
    };
    let (mut flags, mut arguments) = (Vec::new(), Vec::new());
    let mut rest = words.iter();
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
        flags.push(name);
    }
    Ok((flags, arguments))
}

// ---------------------------
//   check_command
// ---------------------------
/// The words of a restic command, when the console may run them, and whether it changes
/// the repository; else the code of why not. "restic" in front is dropped, and so is "--", which
/// sets apart the words of another program. A flag's value goes after "=" or as the next word;
/// after a "--" among them every word is an argument.
///
/// # Errors
/// `command_empty`, `command_too_long`, `command_not_allowed` (the subcommand),
/// `flag_not_allowed` or `argument_not_allowed`.
pub fn check_command(words: &[String]) -> Result<(Vec<String>, bool), &'static str> {
    let words: Vec<&String> = words.iter().skip_while(|w| matches!(w.as_str(), "restic" | "--")).collect();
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
    let (_, arguments) = split(command, &words[1..])?;
    if let Some(first) = command.first {
        match arguments.first() {
            Some(word) if first.contains(word) => {}
            _ => return Err("argument_not_allowed"),
        }
    }
    Ok((words.into_iter().cloned().collect(), command.writes))
}

// ---------------------------
//   is_heavy
// ---------------------------
/// Whether a command check_command let through reads or rewrites much of the repository,
/// as a scheduled prune or check does: it then waits for a place on its storage, as those do.
#[must_use]
pub fn is_heavy(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("prune" | "check" | "repair") => true,
        Some("forget") => args.iter().any(|a| a == "--prune"),
        _ => false,
    }
}

// ---------------------------
//   writes_packs
// ---------------------------
/// Whether a command check_command let through writes packs in the folder it runs in: `repair packs`,
/// which keeps there a copy of each one it takes out of the repository.
#[must_use]
pub fn writes_packs(args: &[String]) -> bool {
    let words: Vec<&String> = args.iter().skip(1).collect();
    let repair = COMMANDS
        .iter()
        .find(|c| c.name == "repair" && args.first().is_some_and(|name| name == c.name));
    repair.is_some_and(|command| split(command, &words).is_ok_and(|(_, named)| named.first() == Some(&"packs")))
}

// ---------------------------
//   deletes_snapshots
// ---------------------------
/// Whether a command check_command let through deletes snapshots: a forget that is not a
/// dry run, a repair of the snapshots that forgets the damaged ones. With delayed deletions
/// the console runs neither (they would not wait). Only a flag restic reads as one counts:
/// "--dry-run" as the value of another flag or after "--" is no dry run. A command that
/// cannot be read counts as one that deletes.
#[must_use]
pub fn deletes_snapshots(args: &[String]) -> bool {
    let Some(command) = args.first().and_then(|name| COMMANDS.iter().find(|c| c.name == name)) else {
        return false;
    };
    let words: Vec<&String> = args[1..].iter().collect();
    let Ok((flags, _)) = split(command, &words) else {
        return matches!(command.name, "forget" | "repair");
    };
    let has = |flag: &str| flags.contains(&flag);
    let dry = has("--dry-run") || has("-n");
    match command.name {
        "forget" => !dry,
        "repair" => has("--forget") && !dry,
        _ => false,
    }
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
            assert_eq!(check_command(&words(line)).map(|(_, writes)| writes), Ok(false), "{line}");
        }
        assert_eq!(check_command(&words("restic snapshots -q")).unwrap().0, ["snapshots", "-q"]);
        // The words of another program are often set apart: quickrest restic Data -- check.
        for line in ["-- check", "restic -- check", "-- restic check"] {
            assert_eq!(check_command(&words(line)).unwrap().0, ["check"], "{line}");
        }
        assert_eq!(check_command(&words("--")), Err("command_empty"));
        // A value given as the next word may look like a flag: it is only a value.
        assert!(check_command(&words("snapshots --host -o")).is_ok());
    }

    /// Who is refused is told which commands run: each of those that change the repository by its name.
    #[test]
    fn the_refusal_names_what_runs() {
        let texts: serde_json::Value = serde_json::from_str(include_str!("../web/i18n/en.json")).unwrap();
        let said = texts["error.command_not_allowed"].as_str().unwrap();
        for command in COMMANDS.iter().filter(|command| command.writes || command.name == "unlock") {
            let named = said.split([' ', ',', '.']).any(|word| word == command.name);
            assert!(named, "{}: {said}", command.name);
        }
    }

    /// What changes the repository goes through too, marked as such.
    #[test]
    fn writing_commands_are_marked() {
        for line in [
            "tag --add keep abc123",
            "tag --set a,b --host nas",
            "forget abc123 def456",
            "forget --keep-last 3 --prune -n",
            "forget -H 24 --keep-within=1y --group-by host --tag daily",
            "prune --max-unused=10% --dry-run",
            "repair index --read-all-packs",
            "repair packs 8601c941 918ce02d",
            "repair snapshots --forget -n",
        ] {
            assert_eq!(check_command(&words(line)).map(|(_, writes)| writes), Ok(true), "{line}");
        }
    }

    /// Nothing that writes to the host, starts a program, names another repository or key, or is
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
            ("forget --unsafe-allow-remove-all", "flag_not_allowed"),
            ("prune --unsafe-recover-no-free-space x", "flag_not_allowed"),
            ("repair", "argument_not_allowed"),
            ("tag --add x -o rclone.program=sh", "flag_not_allowed"),
            ("key remove abc", "argument_not_allowed"),
            ("rebuild-index", "command_not_allowed"),
            ("rewrite --exclude x", "command_not_allowed"),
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
        for (line, heavy) in [
            ("prune", true),
            ("check --read-data", true),
            ("repair index", true),
            ("forget abc --prune", true),
            ("forget abc", false),
            ("snapshots", false),
            ("tag --add x latest", false),
        ] {
            assert_eq!(is_heavy(&check_command(&words(line)).unwrap().0), heavy, "{line}");
        }
        for (line, deletes) in [
            ("forget abc", true),
            ("forget --keep-last=3", true),
            ("forget --dry-run --keep-last=3", false),
            ("forget -n abc", false),
            // A word that only looks like the flag is no dry run.
            ("forget --tag --dry-run abc", true),
            ("forget --keep-tag -n abc", true),
            ("forget abc -- -n", true),
            ("forget abc -- --dry-run", true),
            ("repair snapshots --forget -- -n", true),
            ("repair snapshots --forget", true),
            ("repair snapshots --forget --dry-run", false),
            ("repair snapshots", false),
            ("prune", false),
        ] {
            assert_eq!(deletes_snapshots(&check_command(&words(line)).unwrap().0), deletes, "{line}");
        }
    }

    /// The one that leaves files where it runs is known, however it is written.
    #[test]
    fn writes_packs_only_when_it_repairs_them() {
        for (line, writes) in [
            ("repair packs 8601c941", true),
            ("restic repair -v packs 8601c941", true),
            ("repair -- packs 8601c941", true),
            ("repair index packs", false),
            ("repair snapshots", false),
            ("find packs", false),
            ("snapshots", false),
        ] {
            assert_eq!(writes_packs(&check_command(&words(line)).unwrap().0), writes, "{line}");
        }
        assert!(!writes_packs(&[]));
    }
}
