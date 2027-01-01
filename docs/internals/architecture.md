# Architecture

> QuickRest is a work in progress: this describes the current design, which may still change.

## One binary, two processes

```
browser ──HTTPS──▶ gateway (user quickrest) ──Unix socket──▶ core (root) ──▶ restic / rclone
```

- **`quickrest`** starts the **core** as root. The core loads the configuration and the secrets, starts the scheduler, opens a Unix socket that only `WEBUI_USER` can open, and starts the gateway as that user. If the gateway dies it is started again after a growing delay.
- **`quickrest gateway`** runs the **gateway**. Its middleware, in order: the client's real address (`WEBUI_TRUSTED_PROXIES`) → network filter (`WEBUI_ALLOW`) → host check (`WEBUI_HOSTS`) → security headers → HTTPS redirect (`FORCE_HTTPS`) → authentication → CSRF check. What passes is forwarded to the core, with the user of the session and their roles in headers the core trusts only from its socket; the core checks the roles against the route the request matched (`roles.rs`), and a route not listed there is for admins only.
- **`quickrest status`**, **`quickrest backup PLAN`** and the other commands (`cli/`) are requests to the core that runs, on a second Unix socket (`cli.sock` in `CONFIG_DIR`) that only the user the core runs as can open. It serves the same API; the core gives every request there the roles operator and restorer, whatever its headers say. See [decisions.md](decisions.md#the-command-line-asks-the-service-on-a-socket-of-its-own).

## Modules (`src/`)

| Module | Role |
|---|---|
| `main.rs` | Entry point: core, gateway, a command |
| `cli/` | The command line: the commands and their options (`table.rs`); what each asks, the exit codes and the wait for an operation (`mod.rs`); the answers as text (`show.rs`); the folders that root lets the service have, written in its settings (`allow.rs`) |
| `core.rs`, `privsep.rs` | Core start-up, socket, gateway process and its environment |
| `gateway/`, `auth.rs`, `totp.rs`, `qr.rs`, `tls.rs` | Port, login, the people and their sessions, TOTP and the QR code of its setup, TLS (rustls); in `gateway/`, the filters and the router (`mod.rs`), logging in (`login.rs`), people and tokens (`people.rs`), single sign-on (`sso.rs`), four eyes (`four_eyes.rs`) |
| `approvals.rs` | Four-eyes approval: requests for approval of protected operations, kept in the gateway's memory and bound to their body's hash |
| `oidc.rs` | Single sign-on: the provider's discovery and keys, the login with PKCE, the ID token checked, roles from rules |
| `tokens.rs` | API tokens: roles, plans they are kept to, end; only their hashes kept |
| `roles.rs` | The roles, and what each route of the core needs: the gateway says who, the core decides |
| `api/` | The core's JSON API: the guard and the router in `mod.rs`, the routes in a file for each area (snapshots, storages, plans, activity, system, keyring, state, metrics) |
| `config.rs` | The configuration and the only place its values are checked |
| `environment.rs` | The settings of the environment: their names, the quotes around a value, and what is told of a slip |
| `email.rs` | Email notifications: SMTP over TLS or with STARTTLS required |
| `providers.rs` | The rclone backends and options a storage may use (`web/providers.json`, written by `engine/providers.py`) |
| `vault.rs`, `keys.rs` | Secrets (write-only) and encryption keys |
| `recovery.rs` | The recovery kit, and the sealed configuration bundle saved in the repositories |
| `selfbackup.rs` | QuickRest's own state: copies in `backups/`, and a file sealed with a passphrase to export or import |
| `store.rs`, `storage.rs` | Atomic, private files |
| `engine/` | Operations: locks per repository, concurrency limits (global and per storage), cancellation, progress saved and interrupted backups resumed (`mod.rs`); how fast one goes (`pace.rs`); backups (`backup.rs`), what their folders stand on from one to the next (`stands.rs`), snapshots dated later than now (`ahead.rs`), those that another QuickRest made (`elsewhere.rs`), who uses a repository before whom (`turns.rs`), its folders that are there twice (`twins.rs`), removing and pinning snapshots (`snapshots.rs`), the prune (`pruning.rs`), the last ones that were put in a repository, which it waits for (`shown.rs`), those that a restore can be undone from (`undo.rs`), those that a copy keeps as it has them (`apart.rs`), the files of a restore that a disk took for one (`merged.rs`), what a restore does first to keep what is there (`kept.rs`), and how the folders that are there stay as they are (`folders.rs`), whether the disks have what it wrote (`settled.rs`), the other operations (`upkeep.rs`) |
| `archives.rs` | The files prepared for download: their folder, how long each is kept, what a stop left halfway |
| `single.rs` | One QuickRest for each configuration folder: the lock that the core holds while it runs |
| `signin.rs` | Signing in to a cloud from the page: rclone's `authorize`, the address that the browser comes back to, the token until its storage is saved |
| `onedrive.rs` | Which drive, and which folder of it, a storage on OneDrive is, asked of Microsoft once somebody signed in |
| `restic.rs`, `rclone.rs`, `procs.rs` | Programs started without a shell, their output and their stop |
| `counts.rs` | How far a copy, a check and a prune are, from what restic says in words |
| `checked.rs` | Whether what failed found damage, or a storage that did not give what it was asked for, from what restic says in words |
| `console.rs` | The restic console of a plan: the commands and flags that may run, a closed list |
| `restoring.rs` | Where a restore writes, and what it does with the files already there |
| `samename.rs` | Names that a disk takes for one, for it does not tell capital letters from small ones |
| `deletions.rs` | Delayed deletions: the snapshots that wait to be deleted (deletions.json), who asked, when they are due, who kept them |
| `scheduler.rs`, `cron.rs` | Schedules of the plans, and of the copies of the state |
| `clock.rs` | Dates and times through one door: the host's time zone, local dates, the formats of the log, the mails and the certificates (jiff) |
| `dashboard.rs` | The dashboard (backups per day, success rate, storage use, plan states, each plan's worst backup of each day) and the calendar of scheduled runs |
| `history.rs` | History of the operations (SQLite), with the progress of the running ones |
| `errors.rs` | The code of each error, as QR-3003, for the terminal, the notifications, the logs and the API; `docs/reference/errors.md` is held against it |
| `steps.rs` | The extended log: what each operation did step by step, in a database of its own (`steps.db`) with one writer; which operation a program that starts belongs to |
| `alerts.rs`, `notify.rs` | Notifications and health check pings |
| `syslog.rs` | The audit sent to a syslog server (`AUDIT_SYSLOG`) |
| `wake.rs` | Wake-on-LAN of a storage's machine before an operation |
| `dbdump.rs` | Database dumps (PostgreSQL, MySQL, MariaDB, here or in a container): the dump's command, and its output fed into restic's stdin |
| `containers/` | The containers of this machine, asked of Docker and Podman over their sockets: what each keeps, the databases they run, and what no plan backs up of those a plan was made for; a program run in one, for the dumps (`daemon.rs`); which of them stand still while the files of a plan are read, and how one is stopped and started again (`still.rs`, and `engine/still.rs` for when) |
| `fssnap.rs` | Backups from snapshots of the filesystem (ZFS, btrfs), bound over the folders in restic's own mount namespace |
| `appendonly.rs` | Whether a REST server refuses deletions (append-only), asked without deleting anything |
| `copies.rs` | How far behind each copy of a plan is: what it has, since when it lacks something, and when somebody is told |
| `rpo.rs` | Recovery point objectives: how a plan kept its objective over a period (the compliance report), and its changes, watched and notified |
| `sealing.rs` | Secrets at rest: secrets.json and the copies of the state sealed with a data key, wrapped by the key of SECRETS_KEY (systemd credential, file, Vault); settled at the start |
| `disks.rs` | Disks plugged in when needed: the disks read from sysfs and udev's database, the line of /etc/fstab, whether a storage's disk is there, and the watch that backs up on a plug and says when to unplug |
| `ground.rs` | What a folder or a storage stands on (the disks under its filesystem, a server, a cloud), read from the mounts, sysfs and udev's database: what would be lost together with the files, and what is off this machine |
| `alive.rs` | Whether a folder answers: asked before anybody looks into it, for a share whose server is off keeps whoever does waiting |
| `held.rs` | The repositories of this machine among the files that plans back up, or that a restore would go over: what is left out of a backup, and what no restore touches |
| `declared.rs` | Configuration as code: the YAML file of CONFIG_AS_CODE read, reviewed whole against the configuration in force, applied through the page's saves at start and on SIGHUP; the export and `quickrest config check` |
| `transit.rs` | HashiCorp Vault's (OpenBao's) transit engine: wrap, unwrap and rewrap the data key, with a token file or an AppRole |
| `certs.rs` | The certificates a storage trusts besides the system's: checked, written for restic and rclone, taken from a server |
| `hostkeys.rs` | The host keys an SFTP storage's server proves itself with: read from the server, checked, kept in the storage |
| `reach.rs` | A connection to a storage's server within 20 seconds, as rclone is given, and why there is none (name not found, refused, no answer) with the address tried |
| `proxy.rs` | The proxy to go through to the servers outside (`HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY`), by the rules that restic and rclone have |
| `updates.rs` | The latest release: the daily check, and the update from the page (a request for `quickrest-update.path`, then `quickrest update` with apt, dnf or pacman; installs from the package repository, `UPDATE_FROM_UI`) |
| `paths.rs` | Paths checked against the roots, as real paths |
| `assets.rs` | The web UI, embedded at build time by `build.rs` |
| `text.rs`, `random.rs`, `consts.rs` | Checks of texts that reach a file, a command line or a log; random values for secrets; shared constants |

## Data model

- A **storage** is a place repositories live in: `local` (a folder under `REPO_ROOTS`), `rest` (a REST server) or `rclone` (any rclone backend, SFTP and S3 included). It holds the connection and its secrets, and a limit of operations running on it at once.
- A **plan** says what to back up, when, and where: a storage and a path in it. Each plan has its own restic repository there; each of its replicas (copies) is one more repository, on any storage.
- **Repositories are derived** from the plans (id of the plan, or of the replica), never written on their own. Two repositories can never be the same place, nor one inside another.
- A repository uses the global key, or its own key, chosen when it is added; only a key change moves it from one to the other.

## Engine (`engine/`)

restic with rclone built in, one Go binary (`quickrest-engine`) built from pinned sources by `engine/build.sh`: `quickrest-engine restic …`, `quickrest-engine rclone …` and `quickrest-engine scan …` (what a backup would hold, counted with restic's scanner and filters, for a plan's dry run). The core starts it as a child process for every restic or rclone run, never links it. See [decisions.md](decisions.md).

## Web UI (`web/`)

Plain JavaScript files loaded in order, no build step, no `innerHTML` for server data, SVG icons, logical CSS properties (ready for right-to-left languages), a strict Content Security Policy (no inline script or style). Texts come from `web/i18n/en.json`; only English is shipped for now. Motion is CSS only (and the View Transitions API for a change of page), and stops when the system asks for less motion.

| File | Holds |
|---|---|
| `i18n.js` | Texts, language and theme pickers, the hours as the browser writes them (shared with the login page) |
| `icons.js` | SVG icons |
| `ui.js` | Shared state, DOM helpers, the API, formats, toasts, dialog, side panel, fields, charts |
| `schedule.js` | The schedule picker and schedules in words |
| `retention.js` | Retention presets, the simulation of what is kept, the timeline |
| `sources.js` | The tree of folders and files a plan backs up, with its excludes |
| `count.js` | What a backup of the folders being chosen would take, and how much of it are caches and the like |
| `containers.js` | The containers of this machine to choose for a plan, project by project, and what of a plan's no plan backs up |
| `places.js` | The storages to choose one from for a plan, what each shares with the files, the marks of the 3-2-1 rule, and what to warn of |
| `changes.js` | What changes in a plan before it is saved, in words, with what comes of it |
| `archives.js` | Downloading a file or a folder, at once or prepared first; those that are ready, on the dashboard and in the plan's page |
| `signin.js` | Signing in to the service of a storage: the access of Google Drive, the page to open, the address to bring back |
| `restore.js`, `find.js` | Restoring files of a snapshot; finding a lost file by its name in every backup |
| `console.js` | The restic console of a plan |
| `steps.js` | The extended log: of an operation in its details, of all those of a plan in its page |
| `errors.js` | The code of each error (read by `errors.rs` too), and what an error means, shown over whatever is open when its code is pressed in a text |
| `palette.js` | The search (Ctrl+K): every page, plan and storage, and the common actions |
| `updates.js` | New releases: the alert when one is out, how to update each kind of install, the update from the page |
| `views/*.js` | One file per page: dashboard, plans, plan, editor (with `parts.js`, the parts of a plan in it), storages, activity, report, settings; and the lists of what waits: approvals, deletions |
| `app.js` | Routes (`#/plans/<id>`), the sidebar, polling |
| `login.js`, `https.js`, `sso-done.js` | Pages of their own: the login and the first setup, the move to HTTPS (`FORCE_HTTPS`), the end of a sign-in again at the provider |

## Files in `CONFIG_DIR`

What each file and folder holds, and whose it is:
[Files and folders](../reference/files.md#in-the-configuration-folder). Everything is written
with mode 0600 (umask 077), by the core; the gateway writes in `web/` only.
