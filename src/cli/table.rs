//! The commands and their options: what may be written, what is wrong in what was, and the help.

use std::fmt::Write as _;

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
        takes: "ID",
        words: (1, 1),
        choices: &[&JSON],
        does: "one operation: how it went, and its log",
        more: "ID is the number quickrest operations shows.",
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
        name: "restore",
        group: "",
        takes: "PLAN PATH...",
        words: (2, 101),
        choices: &[&SNAPSHOT, &TO, &COPY, &NO_WAIT, &JSON],
        does: "restore files or folders into a new folder",
        more: "It never writes over a file: the new folder is made inside one of RESTORE_ROOTS, and what is\n\
               restored keeps its whole path in it. To put files back where they were, use the page.",
    },
    Command {
        name: "check",
        group: "Maintain",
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
        name: "retention",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&NO_WAIT, &JSON],
        does: "forget the snapshots the plan's retention does not keep",
        more: "",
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
];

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

/// The usage of a command of SETUP, "" for another.
pub fn setup_help(name: &str) -> String {
    let mut text = String::new();
    for (takes, does) in SETUP.iter().filter(|(takes, _)| takes.split(' ').next() == Some(name)) {
        let _ = writeln!(text, "usage: quickrest {takes}\n  {}", sentence(does));
    }
    text
}

/// The first letter in upper case, and a full stop.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map_or_else(String::new, |first| format!("{}{}.", first.to_uppercase(), letters.as_str()))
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
    text.push_str("\nSet up\n");
    for (name, does) in SETUP {
        let _ = writeln!(text, "  {name:width$}  {does}");
    }
    text.push_str(
        "\nPLAN is the name of a plan, or its ID. The commands ask the service that runs on this machine: use\n\
         them as root. quickrest alone, without a command, is the service itself: systemctl starts it.\n",
    );
    text
}
