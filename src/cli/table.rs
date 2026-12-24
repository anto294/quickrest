//! The commands and their options: what may be written, what is wrong in what was, and the help.

use std::fmt::Write as _;

use super::show::capital;
use crate::consts::VERSION;

// ---------------------------
//   Commands
// ---------------------------
/// An option of a command.
pub struct Choice {
    /// Its name, without the dashes.
    pub name: &'static str,
    /// What its value is called; "" for one that takes none.
    pub value: &'static str,
    /// What it does.
    pub does: &'static str,
}

/// A command.
pub struct Command {
    /// Its name.
    pub name: &'static str,
    /// Its title in the list, "" to go on under the one before.
    pub group: &'static str,
    /// What follows the name, as the usage writes it.
    pub takes: &'static str,
    /// How many words follow the name: at least, at most.
    pub words: (usize, usize),
    /// Its options.
    pub choices: &'static [&'static Choice],
    /// What it does, in the list.
    pub does: &'static str,
    /// What else there is to know, in its own help.
    pub more: &'static str,
}

/// --json.
pub const JSON: Choice = Choice {
    name: "json",
    value: "",
    does: "print the service's answer as JSON",
};
/// --no-wait.
pub const NO_WAIT: Choice = Choice {
    name: "no-wait",
    value: "",
    does: "queue it and leave, without waiting for the end",
};
/// --copy.
pub const COPY: Choice = Choice {
    name: "copy",
    value: "STORAGE",
    does: "the plan's copy on this storage (name or ID), not its own repository",
};
/// --create.
pub const CREATE: Choice = Choice {
    name: "create",
    value: "",
    does: "make the repository, new and empty, when there is none there",
};
/// --snapshot.
pub const SNAPSHOT: Choice = Choice {
    name: "snapshot",
    value: "ID",
    does: "the snapshot, from quickrest snapshots (default: the newest)",
};
/// --to.
pub const TO: Choice = Choice {
    name: "to",
    value: "FOLDER",
    does: "the new folder: a name, or its whole path inside one of RESTORE_ROOTS",
};
/// --limit.
pub const LIMIT: Choice = Choice {
    name: "limit",
    value: "N",
    does: "how many, newest first (default 20, at most 500)",
};

/// --lines.
pub const LINES: Choice = Choice {
    name: "lines",
    value: "N",
    does: "how many of the last lines (default 50, at most 2000)",
};
/// --source.
pub const SOURCE: Choice = Choice {
    name: "source",
    value: "NAME",
    does: "one source alone: quickrest, scheduler, restic, rclone, hook, alerts, gateway or audit",
};
/// --follow.
pub const FOLLOW: Choice = Choice {
    name: "follow",
    value: "",
    does: "go on with the lines as they come, until Ctrl+C",
};
/// --days of what is to come.
pub const DAYS_AHEAD: Choice = Choice {
    name: "days",
    value: "N",
    does: "how many days from now (default 7, at most 62)",
};
/// --days of what was.
pub const DAYS_BACK: Choice = Choice {
    name: "days",
    value: "N",
    does: "how many days up to now (default 30, at most 365)",
};
/// --zip.
pub const ZIP: Choice = Choice {
    name: "zip",
    value: "",
    does: "a folder as a zip archive, not a tar one",
};
/// --preview.
pub const PREVIEW: Choice = Choice {
    name: "preview",
    value: "",
    does: "say what it would write and whether there is room, and write nothing",
};
/// --all.
pub const ALL: Choice = Choice {
    name: "all",
    value: "",
    does: "every one that waits",
};

/// Every command that talks to the service.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "status",
        group: "Look",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "each plan's last and next backup, what runs now, what needs a look",
        more: "",
    },
    Command {
        name: "plans",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the plans, with their IDs",
        more: "",
    },
    Command {
        name: "storages",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the storages, and whether their last test went well",
        more: "",
    },
    Command {
        name: "operations",
        group: "",
        takes: "[PLAN]",
        words: (0, 1),
        choices: &[&LIMIT, &JSON],
        does: "what ran and what runs, newest first",
        more: "",
    },
    Command {
        name: "log",
        group: "",
        takes: "[ID]",
        words: (0, 1),
        choices: &[&LINES, &SOURCE, &FOLLOW, &JSON],
        does: "one operation: how it went, and its log; without ID, the service's log",
        more: "ID is the number quickrest operations shows. The options but --json are for the service's log: its\n\
               last lines since it started. The older ones are where the system keeps them: journalctl -u quickrest.",
    },
    Command {
        name: "calendar",
        group: "",
        takes: "[PLAN]",
        words: (0, 1),
        choices: &[&DAYS_AHEAD, &JSON],
        does: "what is scheduled in the next days",
        more: "",
    },
    Command {
        name: "report",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&DAYS_BACK, &JSON],
        does: "how each plan kept its objective, with its backups, restore tests, checks and copies",
        more: "",
    },
    Command {
        name: "system",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "versions, time zone, the room left on the disks, and what is missing",
        more: "",
    },
    Command {
        name: "backup",
        group: "Back up",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&NO_WAIT, &JSON],
        does: "back up a plan now, and wait for the end",
        more: "Ctrl+C leaves the backup going: quickrest cancel stops it. A plan already being backed up is\n\
               refused, since that backup may have read the files before you changed them.",
    },
    Command {
        name: "cancel",
        group: "",
        takes: "ID",
        words: (1, 1),
        choices: &[],
        does: "stop an operation that is queued or runs",
        more: "ID is the number quickrest status shows.",
    },
    Command {
        name: "pause",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&JSON],
        does: "stop a plan's schedule, until quickrest resume",
        more: "What runs now goes on (quickrest cancel stops it), and quickrest backup still backs the plan up.",
    },
    Command {
        name: "resume",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&JSON],
        does: "let the schedule of a paused plan run again",
        more: "",
    },
    Command {
        name: "snapshots",
        group: "Find and restore",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &JSON],
        does: "the snapshots of a plan, newest first",
        more: "",
    },
    Command {
        name: "ls",
        group: "",
        takes: "PLAN [PATH]",
        words: (1, 2),
        choices: &[&SNAPSHOT, &COPY, &JSON],
        does: "a folder of a snapshot",
        more: "",
    },
    Command {
        name: "find",
        group: "",
        takes: "PLAN NAME",
        words: (2, 2),
        choices: &[&COPY, &JSON],
        does: "a file by a part of its name, in every snapshot",
        more: "NAME may be a pattern in quotes: '*.pdf'.",
    },
    Command {
        name: "diff",
        group: "",
        takes: "PLAN [FROM [TO]]",
        words: (1, 3),
        choices: &[&COPY, &JSON],
        does: "what changed between two snapshots",
        more: "FROM and TO are IDs from quickrest snapshots. TO is the newest unless it is written, and FROM the\n\
               one before the newest: with neither, it is what the last backup found changed. The signs: + added,\n\
               - removed, M changed, T another type, U only its owner, times or permissions.",
    },
    Command {
        name: "cat",
        group: "",
        takes: "PLAN PATH",
        words: (2, 2),
        choices: &[&SNAPSHOT, &COPY, &ZIP],
        does: "a file of a snapshot as it is, or a folder as an archive, to standard output",
        more: "Send it to a file (> FILE) or to a program (| PROGRAM): it is not written on a terminal. When the\n\
               exit code is not 0, what was written is not the whole of it.",
    },
    Command {
        name: "restore",
        group: "",
        takes: "PLAN PATH...",
        words: (2, 101),
        choices: &[&SNAPSHOT, &TO, &COPY, &PREVIEW, &NO_WAIT, &JSON],
        does: "restore files or folders into a new folder",
        more: "It never writes over a file: the new folder is made inside one of RESTORE_ROOTS, and what is\n\
               restored keeps its whole path in it. To put files back where they were, use the page.",
    },
    Command {
        name: "pin",
        group: "",
        takes: "PLAN SNAPSHOT",
        words: (2, 2),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "keep a snapshot whatever the retention says, here and in the copies",
        more: "To unpin one, use the page: it asks for the password.",
    },
    Command {
        name: "test",
        group: "Maintain",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &CREATE, &JSON],
        does: "reach a plan's repository, and open it with its key",
        more: "A repository that went missing may be on a disk that is not mounted: look, before --create.",
    },
    Command {
        name: "test-storage",
        group: "",
        takes: "STORAGE",
        words: (1, 1),
        choices: &[&JSON],
        does: "reach a storage",
        more: "STORAGE is the name of a storage, or its ID: quickrest storages lists both.",
    },
    Command {
        name: "check",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "check the repository, and a part of its data",
        more: "",
    },
    Command {
        name: "verify",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "test a restore: a few files read back and compared",
        more: "",
    },
    Command {
        name: "size",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "measure what the repository takes on its storage",
        more: "",
    },
    Command {
        name: "retention",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&NO_WAIT, &JSON],
        does: "forget the snapshots the plan's retention does not keep",
        more: "",
    },
    Command {
        name: "deletions",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the snapshots that wait to be deleted, with a delay set in the page",
        more: "",
    },
    Command {
        name: "keep",
        group: "",
        takes: "[ID...]",
        words: (0, 100),
        choices: &[&ALL],
        does: "keep snapshots that wait to be deleted",
        more: "ID is the one quickrest deletions shows, not the snapshot's.",
    },
    Command {
        name: "prune",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "free the space of forgotten snapshots",
        more: "",
    },
    Command {
        name: "unlock",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "remove the locks a run that did not end left in the repository",
        more: "Only once nothing else works on that repository, from this machine or another.",
    },
    // Its name is of two words: the others of "quickrest config" are main.rs's.
    Command {
        name: CONFIG_APPLY,
        group: "Set up",
        takes: "[FILE]",
        words: (0, 1),
        choices: &[&JSON],
        does: "apply the configuration as code now, and say what came of it",
        more: "Without FILE it is the file CONFIG_AS_CODE names, as at each start and reload. Where it names none,\n\
               FILE is applied once: nothing in it stays the file's own, and the page may change it after. To see\n\
               first what it would change: quickrest config check FILE.",
    },
];

/// The name of the command that applies the configuration as code.
pub const CONFIG_APPLY: &str = "config apply";

/// The commands that do not talk to the service (main.rs), for the help.
const SETUP: &[(&str, &str)] = &[
    (
        "config check FILE",
        "check a file of configuration as code, and say what it would change",
    ),
    ("config export", "print the configuration as such a file"),
    (
        "update",
        "what the page's Update now runs: installs from the package repository",
    ),
    ("--version", "print the version"),
];

// ---------------------------
//   Asked
// ---------------------------
/// A command as it was written.
pub struct Asked {
    /// Which.
    pub command: &'static Command,
    /// The words after its name.
    pub words: Vec<String>,
    /// Its options, with their values ("" for one that takes none).
    pub choices: Vec<(&'static str, String)>,
}

// ---------------------------
//   Asked impl
// ---------------------------
impl Asked {
    /// Read a command: what it is, else what is wrong with it.
    pub fn read(arguments: &[String]) -> Result<Self, String> {
        let name = arguments.first().map_or("", String::as_str);
        let Some(command) = COMMANDS.iter().find(|c| c.name == name) else {
            return Err(format!("there is no command {name:?}: quickrest --help lists them"));
        };
        let mut asked = Self {
            command,
            words: Vec::new(),
            choices: Vec::new(),
        };
        let mut rest = arguments.iter().skip(1);
        let mut only_words = false;
        while let Some(argument) = rest.next() {
            if only_words || !argument.starts_with('-') || argument == "-" {
                asked.words.push(argument.clone());
                continue;
            }
            if argument == "--" {
                only_words = true;
                continue;
            }
            let (written, given) = argument
                .split_once('=')
                .map_or((argument.as_str(), None), |(name, value)| (name, Some(value.to_string())));
            let Some(choice) = command.choices.iter().find(|c| written.strip_prefix("--") == Some(c.name)) else {
                return Err(format!("quickrest {name} has no option {written}\n{}", usage(command)));
            };
            let value = match (choice.value, given) {
                ("", None) => String::new(),
                ("", Some(_)) => return Err(format!("--{} takes no value", choice.name)),
                (_, Some(value)) => value,
                (what, None) => rest
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("--{} needs a value: {what}", choice.name))?,
            };
            asked.choices.push((choice.name, value));
        }
        let (least, most) = command.words;
        if asked.words.len() < least || asked.words.len() > most {
            return Err(usage(command));
        }
        Ok(asked)
    }

    /// The value of an option, the last one written; None when it is not there.
    pub fn choice(&self, choice: &Choice) -> Option<&str> {
        self.choices
            .iter()
            .rev()
            .find(|(n, _)| *n == choice.name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether the command takes an option.
    pub fn takes(&self, choice: &Choice) -> bool {
        self.command.choices.iter().any(|c| c.name == choice.name)
    }

    /// Whether an option is there.
    pub fn has(&self, choice: &Choice) -> bool {
        self.choice(choice).is_some()
    }

    /// A word after the name, "" when there is none.
    pub fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }
}

// ---------------------------
//   Help
// ---------------------------
/// The usage line of a command.
pub fn usage(command: &Command) -> String {
    let mut line = format!("usage: quickrest {}", command.name);
    for choice in command.choices {
        let _ = match choice.value {
            "" => write!(line, " [--{}]", choice.name),
            value => write!(line, " [--{} {value}]", choice.name),
        };
    }
    if !command.takes.is_empty() {
        line.push(' ');
        line.push_str(command.takes);
    }
    line
}

/// The help of one command.
pub fn command_help(command: &Command) -> String {
    let mut text = format!("{}\n\n{}\n", usage(command), sentence(command.does));
    if !command.more.is_empty() {
        text.push_str(command.more);
        text.push('\n');
    }
    if command.takes.contains("PLAN") {
        text.push_str("PLAN is the name of a plan, or its ID.\n");
    }
    let rows: Vec<(String, &str)> = command
        .choices
        .iter()
        .map(|c| (format!("--{} {}", c.name, c.value).trim_end().to_string(), c.does))
        .collect();
    if !rows.is_empty() {
        text.push('\n');
        text.push_str(&columns(&rows));
    }
    text
}

/// The usage of the commands of SETUP that start with a word, and of those of COMMANDS with a
/// name of two words that do; "" for another word.
pub fn setup_help(name: &str) -> String {
    let mut text = String::new();
    for (takes, does) in SETUP.iter().filter(|(takes, _)| takes.split(' ').next() == Some(name)) {
        let _ = writeln!(text, "usage: quickrest {takes}\n  {}", sentence(does));
    }
    for command in COMMANDS
        .iter()
        .filter(|c| c.name.split_once(' ').is_some_and(|(first, _)| first == name))
    {
        let _ = writeln!(text, "{}\n  {}", usage(command), sentence(command.does));
    }
    text
}

/// The first letter in upper case, and a full stop.
fn sentence(text: &str) -> String {
    format!("{}.", capital(text))
}

/// Two columns, the first as wide as its widest.
fn columns(rows: &[(String, &str)]) -> String {
    let width = rows.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let mut text = String::new();
    for (name, does) in rows {
        let _ = writeln!(text, "  {name:width$}  {does}");
    }
    text
}

/// The help: every command.
pub fn help() -> String {
    let mut text = format!(
        "QuickRest {}\n\nusage: quickrest COMMAND [OPTIONS]\n       quickrest COMMAND --help\n",
        *VERSION
    );
    let named = |command: &Command| format!("{} {}", command.name, command.takes).trim_end().to_string();
    let width = COMMANDS.iter().map(|c| named(c).len()).max().unwrap_or(0);
    for command in COMMANDS {
        if !command.group.is_empty() {
            let _ = writeln!(text, "\n{}", command.group);
        }
        let _ = writeln!(text, "  {:width$}  {}", named(command), command.does);
    }
    // Under the title of the last group, "Set up".
    for (name, does) in SETUP {
        let _ = writeln!(text, "  {name:width$}  {does}");
    }
    text.push_str(
        "\nPLAN is the name of a plan, or its ID. The commands ask the service that runs on this machine: use\n\
         them as root. quickrest alone, without a command, is the service itself: systemctl starts it.\n",
    );
    text
}
