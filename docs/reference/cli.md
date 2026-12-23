# Command line

QuickRest is one binary: the same `quickrest` program runs the service and answers commands on
the machine. The commands back up, find, restore and maintain; plans, storages, people and keys
are managed in the page, through the [HTTP API](api.md) or with
[configuration as code](../admin/config-as-code.md).

```bash
sudo quickrest status                 # how it goes, and what needs a look
sudo quickrest backup Documents       # back up a plan now, and wait for the end
sudo quickrest --help                 # every command; quickrest COMMAND --help says more
```

In a container: `docker exec quickrest quickrest status`.

## Commands

The commands ask the service that runs on the machine, so they need it running, and root.
`PLAN` is the name of a plan, or its ID (`quickrest plans` lists both).

| Command | Does |
|---|---|
| `quickrest status` | each plan's last and next backup, what runs now, what needs a look |
| `quickrest plans`, `quickrest storages` | the plans and the storages, with their IDs |
| `quickrest operations [PLAN]` | what ran and what runs, newest first (`--limit N`, 20 unless set) |
| `quickrest log ID` | one operation: how it went, and its log |
| `quickrest backup PLAN` | backs up a plan now |
| `quickrest cancel ID` | stops an operation that is queued or runs |
| `quickrest snapshots PLAN` | the snapshots of a plan, newest first |
| `quickrest ls PLAN [PATH]` | a folder of a snapshot |
| `quickrest find PLAN NAME` | a file by a part of its name, or a pattern in quotes (`'*.pdf'`), in every snapshot |
| `quickrest restore PLAN PATH...` | restores files or folders into a new folder |
| `quickrest check PLAN` | checks the repository, and a part of its data |
| `quickrest verify PLAN` | tests a restore: a few files read back and compared |
| `quickrest retention PLAN` | forgets the snapshots the plan's retention does not keep |
| `quickrest prune PLAN` | frees the space of forgotten snapshots |
| `quickrest unlock PLAN` | removes the locks that a run that did not end left in the repository |

| Option | With | Does |
|---|---|---|
| `--json` | every command but `cancel` | prints the service's own answer, as the [HTTP API](api.md) gives it |
| `--no-wait` | those that start something | queues it and leaves, without waiting for the end |
| `--copy STORAGE` | `snapshots`, `ls`, `find`, `restore`, `check`, `verify`, `prune`, `unlock` | the plan's copy on that storage (its name or ID), not the plan's own repository |
| `--snapshot ID` | `ls`, `restore` | that snapshot; the newest unless set |
| `--to FOLDER` | `restore` | the new folder: a name, or its whole path inside one of `RESTORE_ROOTS` |

### A backup, and the wait for it

A command that starts something waits for its end, and says how it went. On a terminal a line
shows how far it is. Ctrl+C leaves it going: `quickrest log ID` says how it went,
`quickrest cancel ID` stops it. If the service restarts meanwhile (an update), the command waits
up to a minute for it to answer again, and says that the backup was interrupted. The service
takes it up again by itself, as an operation of its own, unless the plan says not to.

A plan that is already being backed up is refused, with the number of the backup that runs: that
one may have read the files before your script wrote them.

### A restore

```bash
sudo quickrest find Documents report.odt
sudo quickrest ls Documents /home/anna --snapshot 1a2b3c4d
sudo quickrest restore Documents /home/anna/report.odt --snapshot 1a2b3c4d
```

What is restored goes into a new folder inside one of `RESTORE_ROOTS`, and keeps its whole path
in it. Unless `--to` names the folder, it is `restore-<plan>-<date>-<time>` in the first of them.
A folder that exists is refused, so a command never writes over a file.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | it failed, was cancelled, interrupted or refused, the service does not answer, or the answer could not be written; the reason is on standard error |
| 2 | the command is not written as it should be: nothing was asked |
| 3 | done, with a warning (files that could not be read, a copy that failed) |
| 130 | Ctrl+C: the command left, what it started goes on |

In a script that must not go on without a backup, with or without warnings:

```bash
quickrest backup Documents || [ $? -eq 3 ] || exit 1
```

`quickrest status` exits with 0 whenever the service answers, whatever it says: for monitoring,
use [the metrics](integrations.md) or the notifications.

### What a command may not do

The commands have the roles **operator** and **restorer**, decided by the service and not by the
command. Whatever the page asks the password again for stays there: showing or changing keys,
the recovery kit, deleting snapshots, restoring over files. So does what an administrator
manages. What a command starts or stops is in the audit log, with the user who gave it (with `sudo`, the one who
used it) and `the command line` for the address.

## Set up and update

| Command | Run by | Does |
|---|---|---|
| `quickrest config check FILE` | you, as root | checks a file of [configuration as code](../admin/config-as-code.md) and prints what it would change |
| `quickrest config export` | you, as root | prints the configuration in force as such a file, without any secret |
| `quickrest update` | `quickrest-update.service` | installs the newest release from the package repository (apt, dnf or pacman), when the page asked for it ([details](../admin/updates.md#from-the-page)) |
| `quickrest --version` | anyone | prints `quickrest <version>` |
| `quickrest` | systemd, as root | runs the **core**: loads the configuration and secrets, starts the scheduler and the gateway, serves until SIGTERM or SIGINT. Typed in a terminal, with no `CONFIG_DIR` set and no `/config` folder, it prints the help instead |
| `quickrest gateway` | the core, as `WEBUI_USER` | runs the **gateway** (the port, HTTPS, the login). Started by the core with the environment it needs; not meant to be run by hand |

These need no service that runs, and exit with 0 when they succeeded and 1 otherwise, with the
reason on standard error (`quickrest: …`).

## quickrest config check FILE

```bash
sudo quickrest config check /etc/quickrest/quickrest.yaml
```

- Reads the file as the core would: its ownership and mode, YAML limits, every field, every
  secret it names (`{credential: …}` is read from `$CREDENTIALS_DIRECTORY` when set). A file
  with a secret written in it that others may read is a problem here too (`chmod 600`).
- Compares it with the configuration in force (`config.json` in `CONFIG_DIR`; when unset,
  `/var/lib/quickrest` if a configuration is there) and prints each change, one per line, or
  `FILE: no change`. Secrets are not compared: they are the core's.
- The folders are checked against `BACKUP_ROOTS` only when it is set in this environment;
  otherwise a line says they were not (the service checks them when it applies the file).
- On any problem: each one on standard error, `quickrest: FILE: N problems`, exit code 1.

This is what Ansible's `validate:` uses, so a broken file never replaces the one in force.

## quickrest config export

```bash
sudo quickrest config export > /etc/quickrest/quickrest.yaml
sudo chmod 600 /etc/quickrest/quickrest.yaml
```

Writes every plan and storage with every field and its value, and every secret as `null` (so
an export never holds one). The same is in the page: **Settings → General → Configuration as
code → Download as YAML**.

Both `config` commands read the configuration from `CONFIG_DIR`: run them as root, or as the
user the core runs as.

## systemd

| Command | Does |
|---|---|
| `systemctl restart quickrest` | restart: needed after changing `/etc/quickrest/env`; running backups are interrupted and resumed |
| `systemctl reload quickrest` | sends the core SIGHUP: reads the configuration as code file again; nothing restarts |
| `journalctl -u quickrest` | the log |
| `systemctl edit quickrest` | a drop-in (filesystem snapshots, sealed secrets) |
| `/opt/quickrest/libexec/first-start` (the packages: `/usr/libexec/quickrest/first-start`) | prints the address and, on a first start, the setup code |

In a container: `docker restart quickrest`, `docker kill -s HUP quickrest`,
`docker compose logs quickrest`.

## The engine

`quickrest-engine` (in `/opt/quickrest/libexec/` with the install script, in
`/usr/libexec/quickrest/` with the packages, `ENGINE_BIN`) is restic
with rclone built in, started by the core for each run:

```
quickrest-engine restic …     # restic
quickrest-engine rclone …     # rclone
quickrest-engine scan …       # what a backup would hold: the dry run
```

It can be used by hand like restic, with the repository and key from the recovery kit:

```bash
sudo RESTIC_REPOSITORY=/srv/quickrest/repositories/documents RESTIC_PASSWORD='…' \
  /usr/libexec/quickrest/quickrest-engine restic snapshots
```

Prefer the restic console of the plan's page: it adds the repository, the key and the
storage's options for you, and keeps the run in Activity.
