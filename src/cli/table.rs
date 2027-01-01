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
/// --no-copy.
pub const NO_COPY: Choice = Choice {
    name: "no-copy",
    value: "",
    does: "leave the repository of before out of the plan (else it stays, as a copy)",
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
    does: "the snapshot, from quickrest snapshots (default: the newest, when it lacks nothing)",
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
    does: "how many of the last lines, at most 2000 (default: 50 of the service's log, all of an operation's)",
};
/// --source.
pub const SOURCE: Choice = Choice {
    name: "source",
    value: "NAME",
    does: "one source alone: quickrest, scheduler, restic, rclone, hook, alerts, gateway or audit",
};
/// --full.
pub const FULL: Choice = Choice {
    name: "full",
    value: "",
    does: "the extended log: each program that was started and how it ended, each new try, what was waited for",
};
/// --level.
pub const LEVEL: Choice = Choice {
    name: "level",
    value: "LEVEL",
    does: "with --full, no less than this: detail, step, warning or error (default: detail, which is all)",
};
/// --follow.
pub const FOLLOW: Choice = Choice {
    name: "follow",
    value: "",
    does: "go on with the lines as they come, until Ctrl+C or the end of the operation",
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
/// --yes.
pub const YES: Choice = Choice {
    name: "yes",
    value: "",
    does: "do it: without it nothing is deleted, and what would go and what would stay is said",
};
/// --password.
pub const PASSWORD: Choice = Choice {
    name: "password",
    value: "@FILE",
    does: "take the password from this file, or with @- from another program (default: ask it)",
};
/// --as.
pub const AS: Choice = Choice {
    name: "as",
    value: "NAME",
    does: "the person who gives the password (default: the main account)",
};
/// --code.
pub const CODE: Choice = Choice {
    name: "code",
    value: "CODE",
    does: "the one-time code of that person, or a recovery code",
};
/// --reason.
pub const REASON: Choice = Choice {
    name: "reason",
    value: "TEXT",
    does: "with four eyes on, why: the admin who approves reads it",
};
/// --in-place.
pub const IN_PLACE: Choice = Choice {
    name: "in-place",
    value: "",
    does: "put the files back where they were (inside RESTORE_INPLACE_ROOTS)",
};
/// --restore of allow.
pub const RESTORES: Choice = Choice {
    name: "restore",
    value: "",
    does: "for restores to make new folders in it (RESTORE_ROOTS)",
};
/// --in-place of allow.
pub const OVER: Choice = Choice {
    name: "in-place",
    value: "",
    does: "for restores to write over the files that are there (RESTORE_INPLACE_ROOTS)",
};
/// --storage of allow.
pub const STORAGES: Choice = Choice {
    name: "storage",
    value: "",
    does: "for a storage of this machine to be in it (REPO_ROOTS)",
};
/// --command.
pub const AS_COMMAND: Choice = Choice {
    name: "command",
    value: "",
    does: "the command that makes it again, here or on another machine with the same storages",
};
/// --yaml.
pub const AS_YAML: Choice = Choice {
    name: "yaml",
    value: "",
    does: "a file of configuration as code with this plan alone",
};
/// --restart.
pub const RESTART: Choice = Choice {
    name: "restart",
    value: "",
    does: "start QuickRest again at once, for it to have the folder now; not in the middle of a restore",
};
/// --existing.
pub const EXISTING: Choice = Choice {
    name: "existing",
    value: "KIND",
    does: "a file that is there: keep it (default), newer, replace, or rollback",
};
/// --backup-first.
pub const BACKUP_FIRST: Choice = Choice {
    name: "backup-first",
    value: "",
    does: "with --in-place, back the plan up before",
};
/// --without-disk.
pub const WITHOUT_DISK: Choice = Choice {
    name: "without-disk",
    value: "",
    does: "write there though its disk, or its share, is not mounted",
};
/// --new.
pub const NEW: Choice = Choice {
    name: "new",
    value: "@FILE",
    does: "the new key, from this file (default: one made now, and shown once)",
};
/// --global.
pub const GLOBAL: Choice = Choice {
    name: "global",
    value: "",
    does: "give the repository of the plan the global key again",
};
/// --paused.
pub const PAUSED: Choice = Choice {
    name: "paused",
    value: "",
    does: "leave the schedule of every plan off, until quickrest resume PLAN",
};
/// --saved.
pub const SAVED: Choice = Choice {
    name: "saved",
    value: "",
    does: "the kit of this file was put away: stop asking for it",
};
/// --passphrase.
pub const PASSPHRASE: Choice = Choice {
    name: "passphrase",
    value: "@FILE",
    does: "take the passphrase of the file from here (default: ask it)",
};
/// --copy.
pub const FROM: Choice = Choice {
    name: "copy",
    value: "NAME",
    does: "the state of this copy, not that of now",
};
/// --history.
pub const HISTORY: Choice = Choice {
    name: "history",
    value: "",
    does: "bring back the history of the copy too",
};
/// --address.
pub const ADDRESS: Choice = Choice {
    name: "address",
    value: "URL",
    does: "the address where a login may delete (default: the storage's maintenance address)",
};
/// --no-retention.
pub const NO_RETENTION: Choice = Choice {
    name: "no-retention",
    value: "",
    does: "leave the snapshots, and prune only",
};
/// --no-prune.
pub const NO_PRUNE: Choice = Choice {
    name: "no-prune",
    value: "",
    does: "apply the retention, and do not prune",
};
/// --new-password.
pub const NEW_PASSWORD: Choice = Choice {
    name: "new-password",
    value: "",
    does: "make them a new password, and show it once",
};
/// --note.
pub const NOTE: Choice = Choice {
    name: "note",
    value: "TEXT",
    does: "why, for who asked",
};
/// --key.
pub const KEY: Choice = Choice {
    name: "key",
    value: "@FILE",
    does: "take the key of the repository from this file (default: ask it)",
};
/// --sign-in.
pub const SIGN_IN: Choice = Choice {
    name: "sign-in",
    value: "",
    does: "sign in to the service with a browser, on any computer (Google Drive, OneDrive, Dropbox, Box...)",
};
/// --access.
pub const ACCESS: Choice = Choice {
    name: "access",
    value: "FILE",
    does: "sign in to Google Drive with an access of your own: the file that Google gives, with its ID and its secret",
};
/// --all of the fields.
pub const EVERY: Choice = Choice {
    name: "all",
    value: "",
    does: "also the fields that are as in a new one",
};
/// --all.
pub const ALL: Choice = Choice {
    name: "all",
    value: "",
    does: "every one that waits",
};

/// The most words after the name of a command that takes many fields.
const WORDS_MAX: usize = 200;
/// The letters of the first column of the help: the commands with what they take.
const HELP_COLUMN: usize = 22;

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
        name: "containers",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the containers of this machine, what each keeps, and the plans that back it up",
        more: "Those of Docker and Podman, as a plan names them: docker:NAME, or docker:PROJECT/* for all those of a\n\
               project. quickrest add-plan NAME containers=docker:PROJECT/* makes a plan of what they keep. The exit\n\
               code is 3 when a plan made for some of them leaves something out.",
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
        takes: "[ID|PLAN]",
        words: (0, 1),
        choices: &[&FULL, &LEVEL, &LINES, &SOURCE, &FOLLOW, &JSON],
        does: "one operation, or the newest of a plan: how it went, and its log; with neither, the service's log",
        more: "ID is the number quickrest operations shows. With --full it is the extended log, kept for 30 days.\n\
               --lines, --source and --follow are for that one and for the service's: its last lines since it started.\n\
               The older ones are where the system keeps them: journalctl -u quickrest.",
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
        name: "health",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[],
        does: "whether QuickRest answers, for a script or a container",
        more: "The exit code is 0 when both of its parts do, the service and the one that has the page, and 1 when one of them\n\
               does not, which is said. It says nothing of the backups: quickrest status does.",
    },
    Command {
        name: "explain",
        group: "",
        takes: "CODE",
        words: (1, 1),
        choices: &[&JSON],
        does: "what an error means and what to do about it, by its code: QR-3003",
        more: "The code is beside the words of the error, here, in the page and in the notifications. The name that the\n\
               HTTP API gives it is taken too, as storage_no_answer. Nothing is asked of the service.",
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
        name: "dry-run",
        group: "",
        takes: "PLAN [FIELD=VALUE...]",
        words: (1, WORDS_MAX),
        choices: &[&JSON],
        does: "count what a backup would hold: nothing is saved, no file is read",
        more: "With fields written, it counts as if the plan had them: to try a folder or an exclusion first.\n\
               \n\
               \u{20} quickrest dry-run Documents excludes+='*.iso'\n\
               \n\
               They are paths, excludes, iexcludes, exclude_caches, exclude_larger_than and one_file_system, as\n\
               quickrest change-plan takes them. After a minute it says what it counted until then.",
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
        choices: &[
            &SNAPSHOT,
            &TO,
            &COPY,
            &PREVIEW,
            &NO_WAIT,
            &JSON,
            &IN_PLACE,
            &EXISTING,
            &BACKUP_FIRST,
            &WITHOUT_DISK,
            &AS,
            &PASSWORD,
            &CODE,
        ],
        does: "restore files or folders into a new folder, or back where they were",
        more: "It never writes over a file: the new folder is made inside one of RESTORE_ROOTS, and what is\n\
               restored keeps its whole path in it. --in-place puts files back where they were.",
    },
    Command {
        name: "pin",
        group: "",
        takes: "PLAN SNAPSHOT",
        words: (2, 2),
        choices: &[&COPY, &NO_WAIT, &JSON],
        does: "keep a snapshot whatever the retention says, here and in the copies",
        more: "To let the retention remove it again: quickrest unpin, with the password of an admin.",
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
        more: "quickrest storages lists the storages, with their IDs.",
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
        does: "the snapshots that wait to be deleted, where a deletion has a delay",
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
    Command {
        name: "plan",
        group: "Plans and storages",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&EVERY, &AS_COMMAND, &AS_YAML, &JSON],
        does: "a plan with its fields",
        more: "Each line is a field as quickrest change-plan takes it. With --command, or --yaml, it is written to be made\n\
               again; its secrets are not in it, and which it has is said.",
    },
    Command {
        name: "add-plan",
        group: "",
        takes: "NAME FIELD=VALUE...",
        words: (2, WORDS_MAX),
        choices: &[&JSON],
        does: "make a plan",
        more: "paths=FOLDER says what to back up: written once for each folder. The rest is as the page proposes it,\n\
               each night at three on the storage there is, unless it is written:\n\
               \n\
               \u{20} quickrest add-plan Documents paths=/srv/documents\n\
               \u{20} quickrest add-plan Photos paths=/srv/photos paths=/srv/raw storage='Backup disk' \\\n\
               \u{20}     schedule='30 2 * * *' excludes='*.tmp' retention.keep_daily=14 replicas=Offsite\n\
               \n\
               containers=docker:NAME, or docker:PROJECT/* for a whole project, takes the folders and volumes that\n\
               containers keep their data in: quickrest containers lists them.\n\
               \n\
               quickrest plan PLAN --all shows the fields there are. A list (paths, containers, excludes, tags,\n\
               replicas) has one FIELD=VALUE for each of its own. A copy is STORAGE, or STORAGE:FOLDER.",
    },
    Command {
        name: "change-plan",
        group: "",
        takes: "PLAN FIELD=VALUE...",
        words: (2, WORDS_MAX),
        choices: &[&JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "change fields of a plan, and nothing else of it",
        more: "In a list, FIELD+=VALUE adds one to those there are and FIELD-=VALUE takes one away; FIELD= empties it:\n\
               \n\
               \u{20} quickrest change-plan Documents schedule='0 4 * * *'\n\
               \u{20} quickrest change-plan Documents paths+=/srv/scans excludes-='*.tmp' name=Papers\n\
               \n\
               quickrest plan PLAN shows its fields as they are. To keep fewer snapshots it asks for the password of\n\
               an admin, as the page does.",
    },
    Command {
        name: "use-copy",
        group: "",
        takes: "PLAN STORAGE",
        words: (2, 2),
        choices: &[&NO_COPY, &JSON],
        does: "let the copy of a plan on a storage take the place of its repository",
        more: "For a storage that is lost: the copy has every snapshot that was copied, and the plan goes on from it.\n\
               The repository of before stays as a copy, and gets back what it lacks once its storage is there again,\n\
               or a new disk in its place (quickrest test PLAN --copy STORAGE --create); with --no-copy it is left out\n\
               of the plan. Nothing is deleted in either, and done again it puts them back.",
    },
    Command {
        name: "delete-plan",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&YES, &JSON],
        does: "delete a plan; its backups stay",
        more: "",
    },
    Command {
        name: "storage",
        group: "",
        takes: "STORAGE",
        words: (1, 1),
        choices: &[&EVERY, &JSON],
        does: "a storage with its fields",
        more: "Each line is a field as quickrest change-storage takes it. Of its secrets, only the names.",
    },
    Command {
        name: "add-storage",
        group: "",
        takes: "NAME FIELD=VALUE...",
        words: (2, WORDS_MAX),
        choices: &[&SIGN_IN, &ACCESS, &JSON],
        does: "make a storage, and test it",
        more: "A folder of this machine, a REST server, or one of rclone's kinds with its options:\n\
               \n\
               \u{20} quickrest add-storage 'Backup disk' location=/srv/backup\n\
               \u{20} quickrest add-storage Offsite location=https://nas.example.com:8000/ \\\n\
               \u{20}     secrets.RESTIC_REST_USERNAME=office secrets.RESTIC_REST_PASSWORD=@/root/rest-password\n\
               \u{20} quickrest add-storage Cloud kind=b2 options.account=0012ab secrets.key=@/root/b2-key\n\
               \u{20} quickrest add-storage NAS kind=sftp options.host=nas.example.com options.user=backup \\\n\
               \u{20}     options.host_keys=@nas.keys secrets.pass=@/root/nas-password\n\
               \u{20} quickrest add-storage Drive kind=drive --access client_secret.json\n\
               \n\
               A secret is never written here, where every user of the machine can read it: @FILE takes it from a\n\
               file, and @- from another program (systemd-ask-password | quickrest add-storage ...).",
    },
    Command {
        name: "change-storage",
        group: "",
        takes: "STORAGE [FIELD=VALUE...]",
        words: (1, WORDS_MAX),
        choices: &[&SIGN_IN, &ACCESS, &JSON],
        does: "change fields of a storage, and nothing else of it",
        more: "quickrest storage STORAGE --all shows its fields. A secret is taken from a file (secrets.key=@FILE), and is\n\
               removed by secrets.key= alone. One for another server is asked again: it is not sent there. With --sign-in\n\
               alone it signs in again, where the service does not let it in any more.",
    },
    Command {
        name: "delete-storage",
        group: "",
        takes: "STORAGE",
        words: (1, 1),
        choices: &[&YES, &JSON],
        does: "take a storage that no plan uses out of QuickRest; what is in it stays",
        more: "",
    },
    Command {
        name: "allow",
        group: "",
        takes: "[FOLDER...]",
        words: (0, 20),
        choices: &[&RESTORES, &OVER, &STORAGES, &RESTART, &JSON],
        does: "let QuickRest use one more folder of this machine; without one, those that it may use",
        more: "Which folders it may read and write is root's to say, in /etc/quickrest/env, where the page cannot reach.\n\
               This adds the folder to the right line of that file, and leaves the rest as it is: for plans to back it\n\
               up, or for one of the options.\n\
               \n\
               \u{20} sudo quickrest allow --restart /mnt/photos",
    },
    Command {
        name: "folders",
        group: "",
        takes: "STORAGE [PATH]",
        words: (1, 2),
        choices: &[&JSON],
        does: "the folders in a storage, and whether one is a repository",
        more: "",
    },
    Command {
        name: "repository",
        group: "",
        takes: "STORAGE PATH",
        words: (2, 2),
        choices: &[&KEY, &JSON],
        does: "look at a repository that is there already, to make a plan of it",
        more: "It writes nothing, and says the command that makes the plan.",
    },
    Command {
        name: "delete-snapshots",
        group: "With the password of an admin",
        takes: "PLAN SNAPSHOT...",
        words: (2, WORDS_MAX),
        choices: &[&COPY, &NO_WAIT, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "delete snapshots of a plan",
        more: "What only they hold is lost. With a delay before a deletion they wait first: quickrest deletions.",
    },
    Command {
        name: "unpin",
        group: "",
        takes: "PLAN SNAPSHOT",
        words: (2, 2),
        choices: &[&COPY, &NO_WAIT, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "let the retention remove a pinned snapshot again",
        more: "",
    },
    Command {
        name: "restic",
        group: "",
        takes: "PLAN COMMAND...",
        words: (2, WORDS_MAX),
        choices: &[&COPY, &NO_WAIT, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "a command of restic on the repository of a plan, as the console of the page",
        more: "What follows PLAN is restic's, options too. Only what changes the repository asks for the password:\n\
               \n\
               \u{20} quickrest restic Documents snapshots --tag important\n\
               \u{20} quickrest restic Documents tag --add important 1a2b3c4d",
    },
    Command {
        name: "adopt",
        group: "",
        takes: "PLAN",
        words: (1, 1),
        choices: &[&COPY, &NO_WAIT, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "make the snapshots of an imported repository the plan's",
        more: "",
    },
    Command {
        name: "maintain",
        group: "",
        takes: "PLAN [login.NAME=VALUE...]",
        words: (1, WORDS_MAX),
        choices: &[
            &ADDRESS,
            &NO_RETENTION,
            &NO_PRUNE,
            &COPY,
            &NO_WAIT,
            &JSON,
            &AS,
            &PASSWORD,
            &CODE,
        ],
        does: "the retention and a prune on a storage that refuses deletions",
        more: "With a login that may delete, used now and never kept:\n\
               \n\
               \u{20} quickrest maintain Documents login.user=cleaner login.password=@/root/cleaner",
    },
    Command {
        name: "key",
        group: "",
        takes: "[PLAN]",
        words: (0, 1),
        choices: &[&COPY, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "show the key of the backups, or that of a plan",
        more: "",
    },
    Command {
        name: "change-key",
        group: "",
        takes: "[PLAN]",
        words: (0, 1),
        choices: &[&YES, &NEW, &GLOBAL, &COPY, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "change the global key, or give a plan one of its own",
        more: "Save the recovery kit again after.",
    },
    Command {
        name: "recovery-kit",
        group: "",
        takes: "FILE",
        words: (1, 1),
        choices: &[&SAVED, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "write the recovery kit in a new file: every key, repository and storage",
        more: "Keep it away from this machine, then tell with --saved FILE that it is.",
    },
    Command {
        name: "install-update",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "install the newest release, as Update now of the page",
        more: "",
    },
    Command {
        name: "people",
        group: "People and tokens",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "who logs in, with their roles",
        more: "",
    },
    Command {
        name: "add-person",
        group: "",
        takes: "NAME roles=ROLE,...",
        words: (2, WORDS_MAX),
        choices: &[&JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "let a person in: it asks for the password of an admin",
        more: "Their first password is made here and shown once, or taken from a file with password=@FILE. The roles are\n\
               viewer, operator, restorer and admin.",
    },
    Command {
        name: "change-person",
        group: "",
        takes: "NAME [FIELD=VALUE...]",
        words: (1, WORDS_MAX),
        choices: &[&NEW_PASSWORD, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "change a person: roles=ROLE,... password=@FILE second_factor=no",
        more: "second_factor=no removes it, for who lost the phone. --new-password is for who forgot theirs. It asks for\n\
               the password of an admin; the main account is let back in by reset-password.",
    },
    Command {
        name: "delete-person",
        group: "",
        takes: "NAME",
        words: (1, 1),
        choices: &[&AS, &PASSWORD, &CODE, &REASON],
        does: "remove a person: it asks for the password of an admin",
        more: "",
    },
    Command {
        name: "tokens",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the API tokens, without their secrets",
        more: "",
    },
    Command {
        name: "add-token",
        group: "",
        takes: "NAME roles=ROLE,...",
        words: (2, WORDS_MAX),
        choices: &[&JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "make an API token: it asks for the password of an admin",
        more: "plans=PLAN keeps it to some plans, one for each time it is written. It ends in 90 days unless days=N or\n\
               days=never is written:\n\
               \n\
               \u{20} quickrest add-token monitoring roles=viewer days=365",
    },
    Command {
        name: "delete-token",
        group: "",
        takes: "TOKEN",
        words: (1, 1),
        choices: &[&AS, &PASSWORD, &CODE, &REASON],
        does: "revoke a token, by its ID or its name",
        more: "",
    },
    Command {
        name: "approvals",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "with four eyes on, the requests that wait for another admin",
        more: "",
    },
    Command {
        name: "approve",
        group: "",
        takes: "REQUEST",
        words: (1, 1),
        choices: &[&NOTE, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "approve what another admin asked",
        more: "With the password of the admin who approves, not of who asked: --as NAME.",
    },
    Command {
        name: "deny",
        group: "",
        takes: "REQUEST",
        words: (1, 1),
        choices: &[&NOTE, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "deny it, or withdraw your own",
        more: "",
    },
    Command {
        name: "settings",
        group: "Set up",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the settings, each as change-settings takes it",
        more: "Of the secrets, only the names. Those of the login, the people and the keys are in the page.",
    },
    Command {
        name: "change-settings",
        group: "",
        takes: "FIELD=VALUE...",
        words: (1, WORDS_MAX),
        choices: &[&JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "change settings, and nothing else of them",
        more: "Where the notifications go, and when; the name of the install; the operations at once; the copies of\n\
               QuickRest's own state:\n\
               \n\
               \u{20} quickrest change-settings notify_format=ntfy notify_url=@/root/ntfy-address\n\
               \u{20} quickrest change-settings email_to+=anna@example.com notify_on=always\n\
               \u{20} quickrest change-settings state_copy_schedule='15 0 * * *' state_copies=30\n\
               \n\
               notify_url and email_password are secrets: @FILE takes them from a file, @- from another program. A\n\
               shorter delete_delay asks for the password of an admin, as the page does.",
    },
    Command {
        name: "test-notification",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "send a test notification where the settings say",
        more: "",
    },
    Command {
        name: "check-update",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "ask for the latest release now",
        more: "",
    },
    Command {
        name: "delete-operations",
        group: "",
        takes: "ID...",
        words: (1, WORDS_MAX),
        choices: &[&YES, &JSON],
        does: "take operations that ended out of the history",
        more: "",
    },
    Command {
        name: "reset-password",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&PASSWORD, &JSON],
        does: "locked out: give the main account a new password",
        more: "Without --password it makes one, and shows it once. The second factor stays: reset-2fa removes it.\n\
               Only root can do this, and it is in the audit log. For another person, an admin does it in the page.",
    },
    Command {
        name: "reset-2fa",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "locked out: remove the second factor of the main account",
        more: "For who lost the phone and the recovery codes. The password alone logs in then, until it is on again.",
    },
    // The names of two words: the others of "quickrest config" are main.rs's.
    Command {
        name: "config copies",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "the copies of QuickRest's own state on this machine",
        more: "quickrest config restore brings one back, quickrest config delete-copy removes one.",
    },
    Command {
        name: "config copy",
        group: "",
        takes: "",
        words: (0, 0),
        choices: &[&JSON],
        does: "make one now: the configuration, the keys and the history",
        more: "It stays on this machine, where root alone reads it, until it is removed in the page. For a place away\n\
               from here there is the export of the page, encrypted with a passphrase.",
    },
    Command {
        name: "config restore",
        group: "",
        takes: "NAME",
        words: (1, 1),
        choices: &[&HISTORY, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "go back to a copy of the state: it asks for the password",
        more: "A copy of the present state is made first, so it can be undone.",
    },
    Command {
        name: "config delete-copy",
        group: "",
        takes: "NAME",
        words: (1, 1),
        choices: &[&AS, &PASSWORD, &CODE, &REASON],
        does: "delete a copy of the state: it asks for the password",
        more: "",
    },
    Command {
        name: "config seal",
        group: "",
        takes: "FILE",
        words: (1, 1),
        choices: &[&PASSPHRASE, &FROM, &AS, &PASSWORD, &CODE, &REASON],
        does: "the whole state in a new file, sealed with a passphrase: it asks for the password",
        more: "To move to another install, or to keep the state away from this machine.",
    },
    Command {
        name: "config import",
        group: "",
        takes: "FILE",
        words: (1, 1),
        choices: &[&PASSPHRASE, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "bring in the state of a sealed file: it asks for the password",
        more: "Every plan, storage, setting and key is replaced. A copy of the present state is made first.",
    },
    Command {
        name: CONFIG_RECOVER,
        group: "",
        takes: "KIT",
        words: (1, 2),
        choices: &[&PAUSED, &KEY, &JSON, &AS, &PASSWORD, &CODE, &REASON],
        does: "after a machine is lost: every plan, storage and key again, from its backups",
        more: "On a new install, without plans. KIT is the file of the recovery kit: it says where the repositories are\n\
               and opens them, and the configuration saved last in one of them comes back. Without that file, with the\n\
               storage set up here (quickrest add-storage), the folder of one of its repositories, and the global key,\n\
               which is asked: quickrest config recover STORAGE FOLDER. It asks for the password only when there is an\n\
               account already. The files are not touched: quickrest restore brings them back. KIT can be -, the\n\
               standard input, as for a container.",
    },
    Command {
        name: CONFIG_APPLY,
        group: "",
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
/// The name of the command that brings back the configuration of a lost machine.
pub const CONFIG_RECOVER: &str = "config recover";

/// The commands that do not talk to the service (main.rs), for the help.
pub const SETUP: &[(&str, &str)] = &[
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
//   meant
// ---------------------------
/// What somebody meant who wrote a command that is not there: one that is, but for a slip or two or by the name that
/// others give it, or what the system does.
fn meant(name: &str) -> Option<String> {
    let known = match name {
        "start" | "stop" | "restart" => {
            return Some(format!(
                "The system does it: systemctl {name} quickrest, or docker {name} and the name of the container."
            ));
        }
        "run" => "backup",
        "list" => "plans",
        "delete" | "forget" => "delete-snapshots",
        _ => {
            let slips = if name.chars().count() < 5 { 1 } else { 2 };
            crate::environment::nearest(name, COMMANDS.iter().map(|command| command.name), slips)?
        }
    };
    Some(format!("Is it quickrest {known}?"))
}

// ---------------------------
//   Asked impl
// ---------------------------
impl Asked {
    /// Read a command: what it is, else what is wrong with it.
    pub fn read(arguments: &[String]) -> Result<Self, String> {
        let name = arguments.first().map_or("", String::as_str);
        let Some(command) = COMMANDS.iter().find(|c| c.name == name) else {
            return Err(match meant(name) {
                Some(words) => format!("there is no command {name:?}. {words} All of them: quickrest --help"),
                None => format!("there is no command {name:?}: quickrest --help lists them"),
            });
        };
        let mut asked = Self {
            command,
            words: Vec::new(),
            choices: Vec::new(),
        };
        let mut rest = arguments.iter().skip(1);
        let mut only_words = false;
        while let Some(argument) = rest.next() {
            // After the plan, the options are restic's.
            let restics = name == "restic" && !asked.words.is_empty();
            if only_words || restics || !argument.starts_with('-') || argument == "-" {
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
    for (word, one) in [("PLAN", "a plan"), ("STORAGE", "a storage")] {
        if command.takes.contains(word) {
            let _ = writeln!(text, "{word} is the name of {one}, or its ID.");
        }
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
    // One longer than the column has what it does on the line under it.
    let row = |text: &mut String, name: &str, does: &str| {
        let under = if name.len() > HELP_COLUMN {
            format!("\n  {:HELP_COLUMN$}", "")
        } else {
            String::new()
        };
        let _ = writeln!(text, "  {name:HELP_COLUMN$}{under}  {does}");
    };
    for command in COMMANDS {
        if !command.group.is_empty() {
            let _ = writeln!(text, "\n{}", command.group);
        }
        let named = format!("{} {}", command.name, command.takes);
        row(&mut text, named.trim_end(), command.does);
    }
    // Under the title of the last group, "Set up".
    for (name, does) in SETUP {
        row(&mut text, name, does);
    }
    text.push_str(
        "\nPLAN is the name of a plan, or its ID. The commands ask the service that runs on this machine: use\n\
         them as root. quickrest alone, without a command, is that service: systemd or the container starts it.\n",
    );
    text
}
