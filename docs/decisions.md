# Decisions

Why things are the way they are. Newest last.

## Rust, one static binary

A backup tool runs as root on many kinds of hosts. Rust gives memory safety without a runtime, a single static binary that is easy to package (Alpine image, tarball with systemd), and an async server (tokio, hyper, axum) that never blocks on restic's output.

## Privilege separation

Backing up and restoring a whole system needs root; serving a web page does not. The core runs as root without a port; the gateway, which everything from the network reaches first, runs unprivileged. A flaw before the login stays in a process that cannot read the secrets or start restic.

## The environment sets the roots

A gateway taken over can send any configuration, so the folders the core may read and write (`BACKUP_ROOTS`, `RESTORE_ROOTS`, `REPO_ROOTS`) come from the environment of the core, never from the API.

## rclone remotes from the web UI, with a restricted set of options

rclone is configured from the same page as the repositories. Types and options that would run a program or touch a file of the host (`local`, `alias`, `union`, `*_command`, `key_file`, sftp's `ssh`, …) are refused: as root they would give whoever controls the configuration any file or program.

## Tested marks

A repository or remote shows a green dot only after a test that passed with its current settings; a change clears the mark. What was never checked must look different from what works.

## One global encryption key, overridable per repository

Most users want one key to remember. A repository can still have its own, and keys can be rotated with restic's key commands.

## TLS: rustls with aws-lc-rs

rustls with the aws-lc-rs provider gives post-quantum key exchange; rcgen uses the same provider for the self-signed certificate, so `ring` is not built.

## Clippy pedantic, `doc_markdown` allowed

Pedantic lints are on; `doc_markdown` is allowed because the docs name environment variables and file names in plain text all the time.

## English only, for now

Translations exist but are set aside until the texts settle: every text change would otherwise have to be made in every language. The page and the notifications keep their language machinery, and a test checks that every shipped language has exactly the keys of English.

## Ready for a multi-node dashboard

A future dashboard will drive many quickrest nodes. To keep that possible without a rewrite:

- **API first.** The page does nothing the JSON API does not offer; there is no state that lives only in the page.
- **Stable, versioned API.** The API is under a version prefix (`/api/v1/…`); from the first release on, changes inside a version will be additive only.
- **Node identity.** Each installation will get a stable id and a name, reported by the status endpoint.
- **Machine access.** A dashboard will not use browser sessions: it will get its own revocable tokens (or client certificates), still behind the network and host filters and still through the gateway, never to the core directly.

None of this machine access is implemented yet.

## restic and rclone built from source, in a separate engine process

Users should install quickrest and nothing else. restic (BSD-2-Clause) and rclone (MIT) are compatible with the GPL-3.0, so they are built from pinned sources by our CI and shipped inside quickrest; their notices go into the third-party licenses file. They are written in Go and quickrest in Rust: both go into one Go program, the engine (only one Go runtime fits in a process). The engine is restic's own command with rclone's packages added: restic's internal packages cannot be imported from outside its module, so the build adds one file to restic's source tree instead of patching it. The first argument picks the program (`restic` or `rclone`).

restic reaches rclone backends the way it always does, by starting `rclone serve restic --stdio` and talking to it over a pipe; its `rclone.program` option points it at the engine itself (`<engine> rclone`). That is a second process of the same binary, not an rclone found on the `PATH`, and it keeps restic's code untouched. Only the rclone commands quickrest uses are built in: no `selfupdate` (it would replace the engine with a downloaded binary), no mount, no other server.

The build (`engine/build.sh`) checks restic's source archive against a pinned hash and every Go module against the committed `go.sum` and the Go checksum database, uses a pinned Go toolchain, and is reproducible: two builds give the same bytes. The core runs the engine only if it and its folder are root's and writable by root only, the same rule as for hook programs.

That program runs as a child process of the core, not linked into it. Inside the core, which runs as root, a crash of restic, one of its `os.Exit` calls or the Go runtime's signal handling would stop or confuse quickrest itself; a child process can also be cancelled cleanly by stopping it.

## Storages, and one restic repository per plan

A plan chooses a storage and a path inside it, and that path is its own restic repository. Plans do not share repositories: retention, checks, keys, locks and restores of one plan never touch another, and a plan can be moved or removed alone. Native restic backends and rclone backends are both "storages", set up in one guided flow.

## Every rclone backend, from rclone's own description, filtered

The guided storage setup offers every backend rclone has, built from rclone's own description of them (`rclone config providers`), not from a hand-written list that falls behind. rclone runs as root, so a configuration set from the page must not reach anything but the storage: `engine/providers.py` keeps only what is safe and writes `web/providers.json`, which the page builds its forms from and the core checks every storage against.

Left out: backends that wrap another remote or read the local disk (alias, union, crypt, local...), read-only ones, and every option that runs a program (`ssh`, `*_command`), names a local file or folder (`*_file`, `*_dir`, `*_path`) or turns a security check off (`no_check_certificate`, insecure ciphers). The file is checked into the repository, so an engine update shows every new backend and option in a diff, and the CI fails when it no longer matches the engine.

Providers are shown with their own logos where an openly licensed copy exists: `engine/brands.py` takes them from a pinned, checksummed release of Simple Icons (CC0-1.0, one path per brand in its official colour) and writes `web/brands.json`, about 45 KiB. rclone itself ships no provider logos. An S3 storage shows the logo of the service its `provider` option names. Every other provider keeps a monogram on a colour of its name: no logo is drawn by hand or copied from a source without a licence. The logos stay trademarks of their owners and only name the service.

## Concurrency limits per storage and global

Storages differ: a local disk takes several backups at once, a small S3 bucket or a slow link only one. Each storage has its own maximum of plans at once, and the node has a global one; a plan starts only when both have room. Operations of the same plan never run together, so restic's locks never fight.

## Interrupted backups resume, at most three times

A long first backup can take days, and a host restarts in the meantime. The progress of every running operation is saved in history.db every 5 seconds; a stop of quickrest leaves its operations there as they were, and the next start queues each interrupted backup again before the scheduler runs (plans with `resume`, on by default). restic itself does not upload again what the interrupted run had already indexed, so a resume costs a new scan, not a new upload. A backup interrupted three times in a row is not queued again: one that brings the host down (memory, a crash) must not do it at every start.

While restic scans, it does not know the totals yet: the page shows the totals of the last backup, or of the interrupted run's scan, as an estimate.

## Restore tests read back, never write

`restic check` proves the repository is sound; it does not prove a file comes back as it was. Every week by default (`verify_schedule`), each repository of a plan reads back five files chosen at random in the plan's newest snapshot with `restic dump`, hashing them as they come: nothing is written to disk, so a test cannot fill it or overwrite anything. restic checks every piece it reads; quickrest checks the size against the snapshot and, when the source file has not changed since (same size, same time to the nanosecond), its SHA-256 against the source's. A source is read only if it is a regular file inside the backup roots, as a real path. The page shows when each plan was last verified.

## The plan's file tree lists names and sizes, never contents

To tick what a plan backs up and untick what it leaves out, the page needs the names of the files, not only of the folders. `GET /api/v1/browse` gives the folders and the files (name and size) of one folder inside `BACKUP_ROOTS`, as a real path, at most 2000 entries; it never reads a file, and a link is listed as itself, not followed. An unticked item inside a ticked folder becomes an exact exclude pattern (its full path, with `*`, `?`, `[` and `\` escaped), so it can be read back into the tree.

## The one-time code is asked after the password

The login page shows only the username and the password. When they are right and the second factor is on, the gateway answers `code_required` without opening a session, and only then the page asks for the code. Only someone who knows the password learns that a code is needed; a wrong code still counts as a failed login, and the code is still checked only after a right password, so a wrong password never uses up the owner's code.

## Email notifications never in clear text, with no new dependency

Email is sent by a small SMTP client of quickrest's own over tokio and rustls, which the binary has already: a mail crate would bring far more code than the few commands needed. The connection is TLS from the start (port 465) or STARTTLS, which is then required: a server that does not offer it gets nothing, not even the login. Anything the server sends before the TLS handshake is dropped with the session (STARTTLS injection). The server is reached like the other notification addresses (not the server itself, not link-local), its certificate is checked against the system's authorities, and the addresses, checked when saved, cannot carry a line break into a command or a header. The password is a secret like the others: never sent back to the page, in the recovery kit.

## Changing the global key needs a typed phrase

Changing a global key that is set changes the key of every repository on it: a mistake there is the most expensive one quickrest can make. Besides the password (and the code), the core wants the phrase `CHANGE THE GLOBAL KEY` in the request, and the page lets you press the button only after a few seconds of reading what it does.

## Interactive schedules

Cron is precise but easy to get wrong. Every schedule (backup, prune, check) is chosen with a picker (off, daily, weekly, monthly with first or last day, custom), with cron still available, and always shown in plain words with its next runs.

## Recovery first

Losing the key means losing every backup. The first start has you save a recovery kit, quickrest keeps an encrypted copy of its configuration on every storage, and each repository can carry a separate recovery key.

## A recovery key in every repository, and a kit that knows when it is stale

When quickrest creates a repository, it adds a second, random key to it (`restic key add`, user "recovery"). A change of the global or own key replaces only the key quickrest opens the repository with, so the recovery key still opens it after a mistaken or lost key change. The vault keeps the recovery keys so the kit can be shown again, but nothing else uses them, and the API shows them only in the kit.

The kit is shown only after the password is entered again (like every key), and each showing is in the audit log. The page confirms a kit was saved by sending back its fingerprint: a fingerprint is only in a kit, so a kit cannot be marked as saved without being shown. The vault keeps that fingerprint; any change of a key, a repository or a storage gives a different kit, and the status says the saved one is out of date.

## The configuration travels inside the repositories, sealed, without keys

A lost node must not mean rebuilding every plan by hand. After each backup, when the configuration changed, quickrest saves it as a snapshot (tag `qr-config`) in each repository opened with the global key: no other service, no other credentials, and it lives as long as the backups do. Bringing it back needs only a storage set up on the new install, the path of one repository and the global key.

It never holds a key. The global key opens the repository it is in; the own keys and the recovery keys stay out, or whoever has the global key would get into the repositories that were given their own key to keep them apart. They come from the recovery kit. Only repositories opened with the global key receive it, for the same reason.

Its snapshot can be browsed in the page like any other, and it holds the storages' credentials: so it is sealed again (AES-256-GCM, its key derived from the global key with scrypt), and the page cannot read those credentials without the global key, which it only gets after the password is entered again. Tags starting with `qr-` are quickrest's own, and "latest" always means a plan's newest snapshot, never the configuration's.

## quickrest backs itself up: copies on the machine, a sealed file to take away

The configuration in the repositories brings plans back on a new install, but it holds no key, and it needs the repositories to be reachable. A broken `secrets.json`, a mistaken change or a move to another machine need the whole state: the configuration and every secret. Settings, Configuration, keeps it two ways.

Copies on the machine: on a schedule (every night at 00:15 by default, the newest 14 kept), the state goes to `backups/` in the configuration folder, 0700 and 0600 like `secrets.json`: they add no exposure to what is already there. A copy made by hand, or before every import or restore (so a mistaken one can always be undone), also holds `history.db`, made whole by SQLite (`VACUUM INTO`, while the core runs); the nightly copies leave it out, since a history of months can weigh hundreds of MB and fourteen of them would fill a small root filesystem. The count removes the older scheduled copies; of those made before a change the newest 5 stay; one made by hand stays until it is removed by hand. A name is taken by creating its `.lock` file new, so two copies of the same second never share it. A copy can be restored with or without its history; without is the default, since the history is the record of what really happened.

A broken install is what the copies are for. While `config.json` or `secrets.json` cannot be read, quickrest runs on an empty state and refuses every change, and no copy is made, neither on the schedule nor by hand: a copy of the empty state would count against the newest 14 and push the good ones out, night after night. An import or a restore still works then, since it replaces both files whole; the files that could not be read are first copied to `config.json.broken` and `secrets.json.broken`, for whoever wants to look at them.

A file to take away: the state sealed with a passphrase chosen at export (AES-256-GCM, its key derived with scrypt, bound to its own kind so that it never opens as the configuration of the repositories, nor the reverse). Not with the global key: the file holds the global key. The passphrase is asked twice, is as long as a key at least, and is never saved. The file holds the OAuth tokens as rclone keeps them in `rclone.conf`, which it refreshes, not the older ones of the vault. It does not hold the history.

Neither holds the login nor the TLS certificate: they belong to the install, and a file brought in must not change who can log in. Export, import, restore and removing a copy ask for the password again, like every key (a stolen session must not be able to erase what undoes a mistake), and are in the audit log; import and restore are refused while an operation is queued or running, and hold the engine until they are done: nothing is queued meanwhile, not even by the schedule, so no backup starts on a state or a history about to be replaced. The import is the one request whose body may be larger than 64 KiB (8 MiB), read only after the password was checked. The paths that need the password again are matched before the router decodes them, so a path of the API with an escaped character (`%`) is refused outright by the gateway and by the core: none is ever needed, and one could otherwise hide a key path from the check.

## A storage kind's grade is a judgement; "tested" is only what was tried

rclone offers some fifty backends, and they are not equal under restic: object storage and a server of one's own are made for it, a consumer drive throttles many small files or caps a day's upload, and some are download sites or experimental. `docs/storages.md` gives each kind a grade from A to D with the reason, and a note where a limit is known. Apart from it, a table lists only the kinds tried end to end with quickrest (when, and what: backup, restore, check…), so a grade is never presented as a test. Both stay in the documentation, not in the page: the grid offers every kind alike, and a judgement written once does not age silently in the interface. A test fails when a backend of `providers.json` has no grade there.

## CSV exports are made in the page, and never run as formulas

The plans and the operations export to CSV from what the page already holds: no new endpoint, nothing the API does not already give. A spreadsheet runs a cell starting with `=`, `+`, `-` or `@` as a formula, and a plan name, a path or an error message comes from someone who may not be the one opening the file: such a cell gets a `'` in front (a plain negative number stays a number). Several plans at once are changed one request at a time, each in the audit log as if made by hand.

## Finding a lost file searches every snapshot with restic find

Someone who lost a file knows its name, not the snapshot it is in. `restic find --ignore-case` searches every snapshot of the plan's repository at once; a part of a name becomes `*part*`, a glob is kept, and a pattern starting with `-` is refused (it would read as an option, though it comes after `--`). The answer is one JSON document, read whole within restic's output limit and cut at 5000 matches. The page groups the matches by path, and the snapshots that keep the same file (the same time to the second and size: restic may store a time a few nanoseconds apart) into one version, so a file kept unchanged by sixty backups is one line. A restore goes into a new folder under `RESTORE_ROOTS`, as every restore does: never over the file in place.

## Signed releases; an update only when a person starts it, and only where apt checks it

A backup tool runs as root: an update it installed by itself would be a way in. Releases are signed and carry an SBOM, and quickrest never updates itself unasked.

Once a day the core asks GitHub for the latest release (one GET of a fixed address, nothing about the install sent), and the page says when a newer one is out, with how to update this kind of install. `UPDATE_CHECK=false` turns the question off, for an install without internet or one kept up to date by other means. The answer is trusted for a version number and a link only: a tag that is not `vX.Y.Z`, a draft or a pre-release is ignored, and a link outside the project's releases is replaced by the releases page.

Updating from the page is off unless `UPDATE_FROM_UI=true` is in `/etc/quickrest/env`, root's alone: the page can never turn it on, so a stolen session cannot either. It then works for an install from the APT repository only, where apt checks the package against the repository's own key (see below); a tarball or a package file would be trusted on the checksum it came with, which proves nothing about who made it. It asks for the password again, like a key, and is in the audit log. The service's sandbox keeps `/usr` read only and the package restarts the service, which would kill anything the service started; and a sandboxed root without `CAP_SYS_ADMIN` cannot start a unit over D-Bus where there is no polkit (a minimal Debian, an LXC). So the core only writes `update-request` in its own folder, which no other user can write to: the package's `quickrest-update.path` sees it and starts `quickrest-update.service`, a unit of its own outside both, which removes the request, checks `UPDATE_FROM_UI` again in its own environment, runs `apt-get update` and `apt-get install --only-upgrade quickrest` (no shell, the configuration files kept) and writes how it went where the page reads it (`running` meanwhile). A request already there, or an update running for less than 30 minutes, is an update under way: one at a time. Without the path unit installed (a different CONFIG_DIR needs a drop-in for it) the page says the update cannot start.

## One set of binaries, every way to install

The release builds static binaries once per architecture, and every format carries those same bytes: the tarball with `install.sh`, the `.deb`, `.rpm` and Arch packages (nfpm, one package per architecture for every distribution: nothing in them links against the system), and the container image (Alpine pinned by digest, for CA certificates and time zones only). One build means one provenance to verify, and a bug found in one format is the same in all.

The packages and `install.sh` share the systemd unit and its sandbox: the core keeps only the capabilities a backup and a restore need (read any file, write owners back, start and stop the gateway's user), the system folders are read only. A first install enables and starts the service and prints the setup code; an update restarts it only if it was running; a service the admin disabled stays disabled. Removing keeps the settings, the data and the user; purging removes them. The repositories are never touched by any of them.

The APT repository for Ubuntu 24.04 and 26.04 is static files on GitHub Pages, rebuilt from the last three final releases after each one is published. Each package must match its release's checksums and build provenance before it enters the pool, and the indexes are signed with a key used for nothing else (`Signed-By` in the sources file, never a key trusted for every repository). Both suites share one pool, since the binaries do not depend on the release. It is rebuilt when a person publishes the draft the release workflow opens: a release made with the workflow token would start no other workflow. The `github-pages` environment accepts the `v*` tags for this. The signing key is ed25519, expires after five years and exists only as the repository secret: its public half is kept in `packaging/quickrest-apt.asc`. If the secret is lost or the key leaks, a new key is made, its public half replaces that file and the fingerprint in the README, and users fetch `quickrest.asc` again.

## The log in a file, rotated by logrotate

The journal is not kept everywhere (a container, a volatile journal), and an audit wants the log of a year. With `LOG_FILE` (set by the packages) every line also goes to a file, stamped with its time in UTC, from the same thread that writes stdout: a slow disk drops lines from the file, never stops the core. The file is `0640`, root's, readable by the group `adm` of the system's log readers, in `/var/log/quickrest` (`0750`, root:adm); it is opened without following a link and must be a plain file. logrotate moves it every day, or past 100 MiB, into `archive/`, compressed, for 365 rotations. quickrest checks once a second whether the path still names its open file and opens a new one when it does not, so logrotate needs no signal, and no `copytruncate`, which would lose the lines written during the copy. The folder is made by the package scripts, not by systemd's `LogsDirectory=`, which would hand it back to root's group at every start.

A line of the log is one line, whatever is in it: a control character or a line break inside a text (a name, an address, a word a server sent) is written as its escape (`\n`), in the core's log and in what the gateway prints. The core reads the gateway's output line by line and takes the lines marked as audit into the audit log, so a line break inside a text would otherwise start an entry nobody wrote.

## Jottacloud signs in from the page, with a login token

Jottacloud gives command-line programs a single-use personal login token; rclone exchanges it for an OAuth token only inside its own interactive setup, and its `authorize` command refuses the service. The page asks for that login token (`login_token`, an option of quickrest's own in `web/providers.json`), and the core, before it saves the storage, runs rclone's setup without questions in a file of its own (`config create … config_type=standard --non-interactive`), keeps what it wrote (the OAuth token and its server, the client ID) and removes the file. The login token reaches rclone on stdin through the engine (`QR_ARGS_STDIN`), never in a command line, which every local user can read in `/proc`; it is never saved, and a failure is logged with it redacted. rclone refuses a Jottacloud section without `configVersion`, which is rclone's own state and not an option of the page: rclone.conf gets `configVersion = 1`, the version of this sign-in, for every Jottacloud storage.


## Basic and advanced mode: less on screen, nothing lost

QuickRest is meant for a homelab and for a company alike, and the two want different pages: one wants to say what, where, when and for how long, the other every option. Removing options for the first would fail the second, so the page has two modes, chosen in a dialog the first time in and changed in Settings, General. The mode is a setting on the server (`ui_mode`: `basic`, `advanced`, or empty until chosen), so every browser of the install sees the same page; empty shows every option.

Basic mode only hides; the core is the same and still checks every field. A hidden option keeps its value, the default or one set earlier, and is sent back unchanged on save. An option whose value is not its default is shown even in basic mode (a capped storage speed, a start delay, a cron schedule), so no one edits a plan without seeing what it does. Hidden in basic mode: maintenance and the advanced part of a plan (the summary still lists maintenance, and a line says where it is), the custom and cron schedules, a storage's advanced options and limits, several plans at once, tags filter, the log, removing from the history, CSV exports, the System tab, the number of heavy operations at once and the environment.

## The restic console: a closed list, never a shell

In advanced mode a plan has a restic console: a command typed on a line runs on one of the plan's repositories, its output shown as it comes, and stays in Activity as an operation. The core runs as root, so a free restic would be a root shell by another name: `restore --target /` writes anywhere, `--password-command` and `-o rclone.program=` start any program, `-r` reaches any repository. The console therefore takes a closed list (`src/console.rs`): the subcommands that only read (`snapshots`, `ls`, `find`, `diff`, `stats`, `check`, `list`, `cat config` and `cat snapshot`, `key list`, `version`) and `unlock` without `--remove-all`; for each, the flags it may take, and for `list`, `cat` and `key` their first word. Anything else is refused before it is queued, and again by the engine. The words travel as a JSON list and reach restic as its arguments: no shell ever splits them (restic is started with its arguments as a list, and the engine runs it in the same process), and a test passes `x; touch f`, `&&`, `$(...)` and backquotes to restic to show nothing runs. On top of that, a word holding a character a shell acts on (`& ; | $` backquote `< >`) is refused, so a line such as `snapshots & rm -rf /` is never even queued. The repository, its password and its options are QuickRest's, as for every other operation. The output goes to the operation's log only (its last 400 lines), not to QuickRest's log, since a listing can be long; the command itself is the log's first line, and the request is in the audit log.

Some commands change the repository, and an administrator needs them by hand: `tag`, `forget` (by snapshot ID or by policy), `prune`, `repair index` and `repair snapshots`. They are on the list too, marked as writing, and the API runs them only on their own path (`/api/v1/plans/{id}/command/write`), which is in the gateway's re-authentication list: the password, and the one-time code when the second factor is on, are entered again for each such command, wrong ones count like failed logins, and the command (its words, quoted) goes to the audit log. The same command on the ordinary path is answered `reauth_required`, and the page then asks for the password under the line. Removing snapshots asks for it everywhere else too: deleting chosen snapshots on a plan's page (its path is in the same list), and saving a plan whose retention may remove more than before (`config::removes_more`: forget turned on, a keep count lowered or dropped, `keep_within` shortened). That last one shares its path with every other change of a plan, so the gateway checks a password sent with any request, and the core asks for it only for such a change; one that keeps as much or more saves without it. Running the retention now applies the one already saved, as the schedule would, and needs no password. A stolen session can therefore read and change settings, but not remove snapshots. Still refused: `--unsafe-allow-remove-all` and `--unsafe-recover-no-free-space` (restic's own word for them), `repair packs` (it writes the packs it saves into the folder it runs in), and every `key` change (QuickRest would lose the key it opens the repository with). With `PROTECT_SNAPSHOTS` set, none of them runs, password or not: the core and the engine both refuse them with `snapshots_protected`, as they refuse a forget from the page.

## Backing up a remote folder: a local copy, not a mount

A plan can back up a folder of an rclone storage (remote to local, remote to remote). restic only reads files of this machine, so the folder must be brought here, and there were two ways: mount it (rclone mount, FUSE) or copy it. A mount needs `/dev/fuse` and, in an LXC container, often a privileged one; a remote that stalls leaves a mount that hangs the backup; and restic, which tells changed files by inode and change time, sees them unstable over FUSE and reads everything again. The copy has none of these: each backup runs `rclone sync` from the remote into the plan's copy (one way only: nothing is ever written to the remote), then backs up the copy. rclone keeps the modification times, so the next run downloads only what changed, and restic finds the rest unchanged. The cost is space: the copy is as large as the folder. The page says so, with the place of the copy and the room free there, before the plan is saved; in advanced mode the copy can be removed after each backup, which saves the space and downloads everything each time.

The copies live in `STAGING_DIR` (`staging/` in `CONFIG_DIR`), set by whoever installs QuickRest, never by the page: `rclone sync` deletes in its destination what the remote no longer has, so the destination must be QuickRest's alone. Each copy is a folder named after its plan, mode 0700, never a link; `STAGING_DIR` gets a marker file the first time it is used, and only when empty, so a `STAGING_DIR` pointed by mistake at a folder holding other things is refused, and nothing in it is removed. Copies of deleted plans, or of plans back to folders of this machine, are removed.

restic backs up the copy as `.` from inside it, so the snapshot holds the folder's content at its top, as it is in the storage, and does not depend on where `STAGING_DIR` is. A download that leaves the copy empty (a wrong or emptied folder) fails the backup: empty snapshots would otherwise pile up and the retention would keep them in place of the good ones. rclone deletes in the copy only after every transfer went well, so a failed download leaves the copy as it was. A folder that holds a repository (the plan's own, a replica, another plan's) cannot be chosen: the backups would copy themselves.

## The snapshot list is kept, and read again when it may have changed

Listing a repository's snapshots means reading every snapshot file on its storage: on a cloud storage it takes seconds, and the Snapshots tab and Find a file asked for it each time. The list is now kept in history.db (meta `snapshots:<repo>`, with when it was read), and read again only when it may be wrong:

- after each operation that may change it, whatever its outcome, even one stopped with QuickRest: a backup (its plan's repositories, since it copies to the replicas), a forget, a console command that writes; when a plan or a storage is saved (a repository may now be somewhere else), a plan removed, a repository created where one went missing; and all of them when the state is imported or a copy of it brought back (with its history or not: a history brought back holds the lists of its own day);
- after 6 hours, for what changes it from outside QuickRest: another machine on the same repository, restic by hand;
- when asked, with Read again on the Snapshots tab, which also measures the repository's size again (a stats operation), so the page agrees with the repository again.

A list read while an operation ends could miss what that operation did, and would then be kept: a counter goes up at each drop, under a lock, and a list is kept only if the counter is where it was when its reading began. The answer says when the list was read and whether it is the kept one, and the page shows it. Nothing else is kept: folders of a snapshot, a search, a diff are read each time, since they are asked for less often and are larger.

## Limits by time of day, and connections per storage

restic sets its speed limits once, when it starts: a backup that runs all night and into the morning would keep the night's speed. For a storage reached through rclone the window becomes a timetable rclone follows while it runs (`RCLONE_BWLIMIT` in the environment restic gives it: the `-o` options of restic are read as CSV, and a timetable has commas), so the limit changes on time. A local folder or a REST server only has restic's limits: there the limits of a run are those in force when it starts, which the page says.

How many connections restic opens (`<backend>.connections`, 2 for a local folder and 5 for the others by default) is the storage's: on a distant cloud storage each upload waits on the network, and a few more at once fill the line. It is a number, checked (at most 64), never a free option.

## The audit to a syslog server

A company keeps its audit trails in one place (a SIEM), not on each machine. With `AUDIT_SYSLOG` every audit line also goes, as it is written, to a syslog server in the format of RFC 5424 (facility authpriv, severity notice, message ID `audit`), over UDP, TCP or TLS; TCP and TLS frame each message with its length (RFC 6587), and TLS checks the server against the system's certificate authorities, as the notifications do. The destination is set in the environment, never from the page: a gateway taken over must not be able to send the audit elsewhere, or stop it. A thread of its own sends, from a queue of 1000 lines: a slow or absent server never holds up the core, and what could not be sent is counted in the next line that goes.

## Wake-on-LAN for a storage

A NAS that sleeps at night is a common destination at home and in small offices. A storage can name the MAC address of its machine: before an operation on it the core sends the magic packet (UDP port 9, to 255.255.255.255 or the broadcast address set) and waits until the machine answers on its port (the REST server's, or SFTP's, FTP's, SMB's, WebDAV's from the storage's options), at most the time set; for a local folder on a network mount, whose port cannot be known, it waits that time. A machine woken in the last 10 minutes is not woken again, so the steps of one backup do not wait each time. A machine that does not answer is logged and the operation goes on: restic fails with its own error if it must. The address and the time are checked numbers, never a command.

## Certificates of a storage

A REST server at home often has a certificate of its own (self-signed, made as its documentation says with `openssl req -x509`), and a company's servers one signed by its own authority. A storage can trust such certificates besides the public authorities: pasted, read from a file (PEM or DER), or taken from the server. Taken from the server, they are shown with their SHA-256 fingerprint and trusted only when the user says so: whoever sits between QuickRest and the server could show another, and only the user can compare it with the server's own. Only certificates are kept, written again from what they are (a private key is refused, other blocks too): the configuration is not a secret, and a certificate is not one either.

Each storage's certificates are written to `certs/<storage>.pem` in the configuration folder and given to restic with `--cacert` (a REST server) or to rclone with `RCLONE_CA_CERT` (a WebDAV, an S3 of one's own). Both then trust only the files they are given, so the system's bundle always goes with them: adding a certificate never takes the public authorities away, nor breaks a copy between two storages. The storage's test makes a TLS handshake that trusts what restic would: the authorities, and a server whose own certificate is one of the storage's, for its name and not ended, even when it says it is an authority (the usual check refuses that, Go accepts it).

## Backups from snapshots of the filesystem

A database, a virtual machine's disk or a mail store that changes while a long backup reads it is saved in pieces of different moments, and may not open again. A plan can read its folders from snapshots of their filesystems, taken just before restic: ZFS datasets with one `zfs snapshot` per pool (the datasets of a pool at the same moment), btrfs subvolumes with `btrfs subvolume snapshot -r` into `.quickrest-snapshots` at the subvolume's top. The before hook runs first, so it can flush or pause what it must; the snapshot is taken at once after.

restic reads the snapshots at the folders' own paths: it starts in a mount namespace of its own (made between fork and exec, every mount private first), where each snapshot is bound over the folder it was taken of. The repository holds the same paths as without a snapshot, so the next backup finds its parent and reads only what changed (a snapshot keeps the inode numbers), and a restore puts the files back where they were. Nothing changes outside that namespace: no mount is left behind, whatever happens to restic. The other ways were worse: backing up the snapshot's own folder (`.zfs/snapshot/<name>`) puts its name in every path, so each backup reads everything again and restores go elsewhere; a clone mounted for the backup changes the machine for its time.

When the plan does not stay on one disk, the filesystems mounted inside its folders are snapshotted too (bound after their parents), and one without snapshots is read as it is, which the log says. btrfs subvolumes nested inside a folder without being mounted (Docker's, snapper's `.snapshots`) are left out, as staying on one disk leaves them out. The snapshots are removed after restic whatever its outcome, and those a crash left are removed before the plan's next backup. A folder whose filesystem has no snapshots makes the plan's save fail, not its first night; the editor offers the option only when `BACKUP_ROOTS` holds ZFS or btrfs. zfs and btrfs are found at fixed paths, run without a shell, each value one argument.

A mount namespace needs `CAP_SYS_ADMIN`, and `zfs` talks to the kernel through `/dev/zfs`. The packaged service gives neither (`RestrictNamespaces=true`, `PrivateDevices=true`, a bounding set without that capability), and a container drops the capability too: a wide one, which lets root in the service mount, so it is not in the unit for the installs that never ask for a snapshot. The README gives the drop-in that allows it (the capability, `RestrictNamespaces=mnt`, and `/dev/zfs` as the one device let in). Whether the install can is tried once at the start, by starting quickrest's own program (`--version`) in a mount namespace with nothing bound: where it cannot, or the program or the device is missing, the plan editor shows the option turned off with what is missing, and saving a plan that asks for a snapshot is refused with the same words. It was offered wherever `BACKUP_ROOTS` held ZFS or btrfs, and failed at the first backup.

## Database dumps

A database's files copied while it runs may not open again, and a snapshot of the filesystem gives the files of a database that crashed: recoverable, but not always, and not across versions. A plan can back up a database instead of folders, from the dump its own tools make (`pg_dump`, `pg_dumpall`, `mysqldump`, `mariadb-dump`), on this machine or inside its container (`docker exec`, `podman exec`, with the container's own tools, so their version is the server's). A plan backs up either folders or one database: its snapshots, its retention and its checks are then those of the database alone.

QuickRest starts the dump itself and streams its output into `restic backup --stdin`, as one file named after the database. restic's own `--stdin-from-command` was not used: the dump would inherit restic's environment, the repository's password with it. The dump gets only `PATH` and the database's password (`PGPASSWORD`, `MYSQL_PWD`, given to `docker exec -e` by name, not by value, so it is on no command line). restic's stdin is closed only when the dump ended well; when the dump fails, restic is stopped first, so no snapshot holds half a dump, and the error is the dump's own.

Without a password, the dump runs as a user the database lets in by its socket (`runuser -u postgres` here, `--user postgres` in a container), as PostgreSQL is usually set. The password, when one is needed, is a secret of the plan: encrypted in the vault, never sent back, and in the recovery bundle so a machine rebuilt can dump again. The programs are found at fixed paths, run without a shell, each value one argument, every name checked first.

## Append-only storages

Ransomware, or whoever takes the machine, gets root: the repositories' passwords, the storages' credentials, QuickRest's own vault. Nothing on this machine can then keep the backups from being deleted, PROTECT_SNAPSHOTS included (it only binds the page). Only the storage can: a REST server started with `--append-only` refuses every deletion but a lock's, a bucket with Object Lock keeps each version for its time, a key without the right to delete cannot. So the protection is the storage's, and QuickRest's part is to work with it. A storage marked append-only gets backups as usual (restic writes, and removes only its locks); its retention is not applied, its prune is not scheduled, and forgetting by hand, pruning and the console's writing commands are refused at once, rather than failing each night. The plan's retention stays saved, for the maintenance that runs elsewhere with a login this machine does not have, and its page says so.

The mark is checked, not trusted: the test of a REST server sends the DELETE of a key that no repository can hold (a random name of 64 hex digits). An append-only server refuses it (403) before looking for the file, any other says it is not there (404), so nothing is ever deleted to find out. A marked server that would delete fails its test, and so does an append-only server left unmarked, whose every retention would fail. A bucket's Object Lock cannot be asked the same way through rclone, so an rclone storage is trusted as marked. A folder of this machine cannot be marked: root deletes what it wants there.

The retention still has to be applied somewhere, and a homelab has no other machine to do it. So the plan's page offers a maintenance of the repository with a login that may delete, typed for it and never kept: the plan's retention and a prune, as chosen. A REST server is reached at a second address (the same repositories behind a server without `--append-only`, reachable only by those who maintain them; the address is kept with the storage, its login never), an rclone storage with its credentials typed again over its own (rclone reads `RCLONE_CONFIG_<REMOTE>_<OPTION>` before its configuration file, and only the provider's own options are taken). The login lives in the operation's memory, as a new key does: not in history.db, not in the log (restic's output is redacted with it), not in the audit, which says only that a maintenance ran. It asks for QuickRest's password too, as every deletion does. Whoever takes the machine afterwards finds no login that deletes.

An approval of what deletes by a second person comes with the roles (one administrator today).

## Recovery point objectives and the compliance report

A schedule says when a backup starts, not how much may be lost: a nightly backup that fails four nights running is on schedule and four days behind. A plan can have a recovery point objective, the age its last good backup may reach. A recovery point is the start of a backup that went well, with or without warnings (a backup with warnings saved what it could read; its error says what it could not), taken from history.db: the time it started, or was queued when it has none. The start and not the end, because what a backup saves is what was there when it began.

The core checks every plan with an objective every 5 minutes and notifies on the change only: once when a plan goes out of its objective (urgent), once when it is back, its state kept in history.db's meta table so a restart does not notify again. A plan paused, or never backed up yet, is not watched: the first is a choice, the second already shows as never backed up. The dashboard, the list of plans and the plan's page say the same from the same rule.

The report measures a period of 1 to 365 days (what history.db keeps). For each plan with an objective: the share of the period during which its last recovery point was within the objective (from its first backup, if that came later), how many times it went out, and the longest gap between two recovery points; then for every plan the backups that went well or failed, the restore tests and checks of its repositories with the last good one, its copies (where, off this machine or not, append-only or not, with a key of their own or not) and its retention. It is computed when asked, from what history.db already holds, and kept nowhere. An auditor wants a document: the page prints alone (the browser saves it as PDF), and its CSV and JSON carry the same figures; the API gives the JSON to a script or a SIEM. It says what restic encrypts with, because an audit asks.

## Secrets sealed at rest

secrets.json holds every key QuickRest has, in a file of root's (0600): enough on the running machine, not for its copies. A backup of the whole machine, a snapshot of its virtual disk, a disk sent back under warranty or a configuration folder copied elsewhere carry the keys of every repository with them. So the secrets can be sealed with a key that is not kept beside them, chosen by `SECRETS_KEY` in the service's environment: a stolen session must not be able to move the key, nor turn sealing off.

The sources are the three a homelab and a company already have. systemd credentials: `systemd-creds encrypt` seals a random key with the TPM2 (and the machine's own key, `--with-key=auto`), and systemd gives it to the service at each start (`LoadCredentialEncrypted=`), so a copy of the disk opens on no other machine; without a TPM the machine's key still keeps a copy of the configuration folder closed. A file: a Docker or Kubernetes secret, a key on a disk of its own (at least 32 bytes, from which the key is derived with HKDF). Vault's (or OpenBao's) transit engine: the key never leaves Vault, which wraps and unwraps; the login is a token file or an AppRole (its token revoked at once), read from files, which can be systemd credentials themselves.

The files are sealed with a data key (AES-256-GCM, a new nonce at each write), and the data key is wrapped by the source; each sealed file carries the wrapped key and what the source was (never a login). Moving from one source to another wraps the same data key again, so the copies sealed before still open, and rclone.conf's password does not change. Vault is asked only at the start (and asked to wrap the key again with its newest version then): a Vault that goes away later stops nothing until the next start, and one that cannot be reached at the start stops the core, which systemd starts again. A start opens the files with the source they name, then seals, moves or unseals them as asked: secrets.json first when sealing (it holds the data key the copies are sealed with), the copies first when unsealing, so a start cut in the middle loses nothing.

rclone.conf cannot be sealed the same way: rclone reads it, and writes the OAuth tokens it refreshes into it. rclone encrypts its own file (`rclone config encryption`), so QuickRest writes it in that format (XSalsa20-Poly1305, the key SHA-256 of the password, checked against a file rclone 1.76 encrypted) with a password derived from the data key, given to rclone and restic as `RCLONE_CONFIG_PASS` with `RCLONE_ASK_PASSWORD=false`: rclone reads it and writes its tokens back encrypted. The secretbox is RustCrypto's `crypto_secretbox`, not one put together here.

This keeps the secrets from copies, not from root on the running machine, which holds the data key in memory and can ask the same source: that is what append-only storages are for. The gateway's own files (the login's hash, the second factor's seed) are the unprivileged gateway's and stay as they are.

## Configuration as code

A company keeps its machines' configuration in git and applies it with Ansible; a homelab clicks. Both are kept: a YAML file (`CONFIG_AS_CODE`) sets what it names, and the page sets the rest. YAML and not JSON because it is what Ansible templates and people write by hand, and comments are allowed; it is read with `yaml-rust2` (no unsafe, no build script) into the page's own JSON documents, and anchors and aliases are refused before parsing (no billion laughs), as are several documents in one file and files over 1 MiB.

The file uses the page's field names and goes through the page's code: each plan and storage is checked by the same functions as a save from the page, then saved by the same saves, which test the storage, make the repository and move the schedules. So there is one meaning for each field, and the export (`quickrest config export`) is simply the configuration in force without its IDs and secrets, which reads back to no change. Items are found by name, as people and templates know them, and each is described whole (a field left out takes its default): a file says what is, not what to change. `merge` leaves what it does not name alone, so a homelab can declare one plan; `exclusive` removes the plans and storages it does not name, for a fleet where git is the truth. A removed plan's repository and backups are never touched.

The whole file is reviewed before anything is applied: a file with one problem applies nothing, so a typo cannot leave half a configuration in place. Unknown fields are problems, never ignored, because a mistyped `keep_dayly` silently dropped would mean backups deleted too soon. A plan's ID is kept when the file changes it, so its history, its snapshots' tags and its repository stay.

What the file names, the page may not change (409 `managed_by_file`), else the next reload would undo it without a word; for the settings only the keys it names. That holds while the file cannot be read, until a reading says otherwise. The global key is set from the file only when QuickRest has none: changing it is a re-encryption of every repository, which stays a deliberate act in the page.

Secrets are never required in the file: `{credential: name}` reads a systemd credential (so `LoadCredentialEncrypted=` and the TPM2 work as for SECRETS_KEY), `{file: /path}` a file of its own (a Docker or Kubernetes secret). A secret written in the file is allowed, for a homelab, but then the file must be read by nobody else. The file and each secret file must be root's and written by nobody else, since whoever writes them chooses what a root process backs up and where it sends it. A secret file may be readable by others (a Kubernetes secret is 0644): what is required is what makes the file a way into root, not what is merely good practice.

It is applied at start and on SIGHUP, so `systemctl reload` (ExecReload) applies a change without stopping the running backups; there is no watch of the file, so that a half-written file is never read: the tool that writes it says when. `quickrest config check` runs the same review against the configuration in force, for Ansible's `validate:`, which refuses a bad template before it replaces the file. Each application is logged change by change, and audited.

## USB disks

A disk that comes and goes is the simplest copy off the machine, for a homelab and for a small office that swaps two disks each week. It is a local storage with the UUID of its filesystem: the UUID, not the device name, because `sdb` is whatever was plugged in second, and not the label, which two disks can share.

The system mounts it, not QuickRest. Mounting is root's most dangerous everyday act on a device someone else can bring: the filesystem's driver reads whatever the disk holds. A line of /etc/fstab with `x-systemd.automount` keeps that where administrators expect it, with `nosuid,nodev,noexec` so that nothing on the disk can run or act as a device, and the service keeps its sandbox: `PrivateDevices=true`, no `CAP_SYS_ADMIN`, no `mount` program to run. The automount mounts the disk when QuickRest writes there and `x-systemd.idle-timeout=1min` unmounts it once it is idle, so pulling it out afterwards loses nothing; `nofail` and a short device timeout keep a boot without the disk from waiting for it. The page gives the line and the command that starts the automount, and checks /etc/fstab to say whether it is in place.

Whether the disk is there is read from sysfs and udev's database (`/run/udev/data`), both readable in the sandbox, every 5 seconds: a few small files, and never the disk's folder, which would mount the disk (or wait for a disk that is not there) and keep it from ever going idle. For the same reason the dashboard reads its free space only while it is mounted, and remembers it. In a container there is no udev database: the host mounts the disk, and a mount of a real filesystem (not autofs) at the folder means it is there.

A plug backs up every plan that writes to the disk, on it or as a copy, because a disk brought in once a week is there to be written to now, not at 03:00. The first look after a start only notes what is plugged in, so that a restart does not back everything up again. Once the backups end, the filesystem is flushed (`syncfs`) and QuickRest waits up to three minutes for the system to unmount it; the notification then says it can be unplugged, or that it is still mounted (a line without the idle timeout). It goes out whatever the notifications are set to (except never), since someone is waiting to unplug the disk.

While the disk is away nothing about it is a failure: its scheduled runs are not queued (logged), a backup's copy to it is skipped and noted in its summary, a test says it waits for the disk, and a run asked for is refused at once. Its plans still have their recovery point objective, which is what says that the disk has been away too long. A plan saved while the disk is away gets its repository when the disk comes, as it would have at once; a repository that was there and is gone is still never made again unasked.

## People and roles

A homelab has one person, a company several, and both are kept: the main account stays what it was (made at the setup or set by `WEBUI_USERNAME` and `WEBUI_PASSWORD`, always an admin, never removed, so a homelab sees nothing new), and an admin can add people, each with a password and a second factor of their own, in `users.json` in the gateway's folder beside `auth.json`. A broken `users.json` lets nobody of it in and is never written over, as with the secrets.

Four roles, fixed, because what a backup tool's people do falls into few kinds: a viewer looks (the plans, the history, the report for an auditor), an operator runs what an admin configured (backups, checks, tests, maintenance, cancelling), a restorer gets files back, and an admin changes everything. Restoring is apart from running because it reads every backed-up file: a night operator who reruns a failed backup need not read the payroll folder, and a person who restores lost files need not run anything. A person may have several roles; everyone sees what a viewer sees. Custom roles or permissions per plan were left out: a table of permissions per person per plan is what makes access reviews fail, and four roles say it in one line each.

The gateway knows who is logged in and the core decides what they may do. The gateway writes the roles in a header it builds from scratch on every request (as it already did for the user), and the core checks them in the middleware every request passes, against the route the request matched (axum's `MatchedPath`), not the path written: a path with odd characters cannot fall between two rules. A route not in the table needs an admin, so a route added tomorrow is closed until it is placed, and a test calls the routes of each role. A request without the header is an admin's: only the gateway and root reach the socket. The page hides what one's roles do not allow, but only as a convenience; the 403 is the core's.

The console and the file browser of the machine are for admins: the console reads any file of a repository, and the browser lists any folder in `BACKUP_ROOTS`. A new recovery key of a repository is for admins too: it changes the repository's keys.

Changing a person's roles or password, or removing them, ends their sessions at once, so that roles taken away do not last until the session ends. Adding, changing and removing a person are protected operations, like the keys: the admin's password (and code) again, so a session left open does not give away the user list. These changes and every login go to the audit, through the core's log (the gateway's lines marked as audit become audit lines), and so does every request refused by role: someone trying what they may not is what an audit looks for.

## API tokens

Scripts used to log in with HTTP Basic and the main account's password: a CI job then held the admin's password, and could not have a second factor. A token is a credential of its own, with roles of its own, that an admin revokes without changing anyone's password. It is `qrt_<id>_<secret>`: the ID finds it without comparing every hash, the secret is 43 letters and digits (256 bits, no `_` or `-` so it reads the same in every shell and log), and only its SHA-256 is kept: a random secret that long needs no slow hash, and a copy of `tokens.json` gives no token. The prefix is there for the secret scanners of code hosts.

A token can be kept to some plans, because the usual script is "back up this database after its dump" or "check this plan's last backup": it then reaches only that plan's own routes (backup, retention, snapshots, operations of its repositories), and nothing global, not even the list of plans, so a token leaked from one project says nothing of the others. The core checks it on the route, as it checks the roles; an operation is looked up to see which repository it is of.

A token never passes a protected operation, whatever its roles: those need a person who types a password (or signs in again), and a script has none to type. So a leaked token can never make another token, add a person or read a key. A token sent by a script is never added by a browser on its own, so the page's CSRF header is not asked of it. Its end is chosen when it is made (30, 90, 365 days, or never for a monitoring system someone watches); its last use is kept, written at most every ten minutes, so that an unused token stands out before it is revoked.

## Single sign-on

A company has its people in a directory already, and a homelab often has Authentik or Authelia in front of everything: a second password per person here is what gets forgotten, shared and never removed when someone leaves. OpenID Connect is the one protocol every provider speaks (SAML was left out: the providers that speak it speak OIDC too, and its XML signatures are where single sign-on libraries keep breaking). One provider, set in the page or by `OIDC_` variables for a deployment from code; in the environment, the page shows it and cannot change it.

The flow is the authorization code with PKCE, the gateway as a confidential client: the ID token comes from the token endpoint over TLS, and its signature is checked anyway, with the provider's published keys (aws-lc-rs, which the TLS already uses: no JWT library). RSA, RSA-PSS, ECDSA and EdDSA are accepted; "none" and the HMACs never, since an HMAC's key would be the client secret, which the gateway also holds. The issuer must be the one the provider names in its discovery document, the audience this client, the nonce this login's; a browser must bring back the state it was given, in a cookie bound to the two paths of the login (SameSite=Lax, since the provider's redirect is a navigation of another site). The page receives the session through a small page that moves on to the main one, because the session cookie stays SameSite=Strict and a redirect from another site would not carry it.

Roles come from rules, by group or by person, not from the provider's own role claims: every provider names them differently, and a list of "this group is admin" is what an auditor reads. No rule, no entry: a provider shared with a hundred applications lets nobody in here unless named. A rule of a person names their username, their subject or their email; the email counts only when the provider says it checked it (`email_verified`), since where people type their own address anyone could take an admin's. The username is as trustworthy as the provider keeps it: where people may change it, name the subject. A session of the provider ends after twelve hours, so that someone removed there is out within a day; changing the rules ends the provider's sessions at once. The username is the provider's `preferred_username` (or the email, or the subject), shown and audited as `sso:<name>`; the session also keeps the issuer and subject, so that signing in again as someone else with the same name does not pass.

A protected operation (a key, the people, the tokens, single sign-on itself) needs a person to prove they are at the keyboard, as a password does. For a person of the provider that is a sign-in again there (`prompt=login`, `max_age=0`, and an `auth_time` from after the request), in a window of its own so the page and its form stay; the session may then do protected operations for five minutes. The page cannot watch that window (it is of another site, and the page's opener policy cuts the link), so it asks the gateway whether the session became fresh.

Passwords can be turned off, so that the provider's second factor and its removal of people are the only way in. To keep that from locking everyone out, they can be turned off only from a session of the provider (proof that its login works), and `WEBUI_LOCAL_LOGIN=true` brings them back. The client secret is kept in `oidc.json`, readable by the gateway only, and never sent back to the page; from the environment, `OIDC_CLIENT_SECRET_FILE` is read by the core as root and handed to the gateway, like the TLS key.

## Delayed deletions

Someone who has the admin's password (phished, or a tired admin) can delete the snapshots, and a retention changed by mistake removes them at its next run; restic's forget cannot be undone. With a delay set, no snapshot is deleted at once: each deletion is written down with the time it is due, a notification says how many and when, and anyone who may run operations keeps the snapshots until then. Keeping deletes nothing, so it asks for no password and no approval: the people who notice should be able to act at once. Shortening the delay is protected (password, and an approval with four eyes on), lengthening it is not; `DELETE_DELAY_HOURS` sets it from the environment for those who want it beyond the page's reach. A value there that is not a number keeps a delay of a day rather than none: the weaker side is never the default.

The retention is not run with the snapshots kept out of it: restic's forget is asked for a dry run, its list of what it would remove is written down (a new snapshot in it starts its wait), what is no longer in it is dropped (the retention was changed, or the snapshot is gone), and only what waited its time and was not kept is forgotten, by ID. So the retention's counts stay restic's, a change of retention takes effect at its next run, and a snapshot kept is never removed by the retention; deleting it by hand starts a new wait. The scheduler queues the deletions due (a plan's retention, or the snapshots chosen, by repository) and retries within the hour when one could not run; on a storage that refuses deletions they wait for its next maintenance.

The list is a JSON file in the core's folder, with no secret in it. When it cannot be read it is set aside and the list starts empty: the deletions it held do not happen, which is the safe side, and the retention writes its own down again with a new wait. The console deletes no snapshot while deletions wait (a forget there would not), and a prune is not delayed: it only frees what no snapshot uses.

## Four-eyes approval

Backups are what ransomware deletes first, with the password of the one admin it phished; and one tired person can forget the wrong snapshots. Four eyes make each protected operation need two people. The set of operations is the one that already asked for the password again (keys, the recovery kit, QuickRest's own state, deleting snapshots, maintenance, the console's writes, a retention that keeps less, the people, the tokens, single sign-on, an update): one list, so "protected" means one thing, and a new protected operation is under four eyes from the start. Running a backup, a check or a restore into a new folder is not destructive and stays immediate.

The gateway keeps the requests, because it knows the people and already checks the password of protected operations. A request no approval covers becomes a request for approval (who, the method, the path, the body) and is answered `approval_pending`; another admin approves it; who asked sends the very same request again and it passes once. The approval holds the SHA-256 of the body, so what runs is byte for byte what was approved: nobody approves "change the plan" and gets another plan. Sending again, rather than the gateway running the stored request on approval, keeps the answer with the person who asked (a key shown, a token made) and keeps them at the keyboard: their password is checked again. The page does it by itself: `api()` waits on the request and resends it once approved, so no dialog had to change.

The approver sees what is sent, with the strings of secret-looking fields masked (a new key, a password): they judge what changes, not the secret. Who asked may add a reason; the approver may add a note. Requests live in the gateway's memory only, since their bodies may hold secrets: a restart drops them, and one asks again. A request not decided in a day, or an approval not used in an hour, ends.

Nobody approves their own request, and an approver must be an admin. Turning four eyes on needs two admins (the main account and a person with the admin role, or a single sign-on rule that gives admin), and while it is on no change may leave one (removing or demoting an admin, a single sign-on without admins). Turning it off is itself protected. When the second admin is gone anyway, `FOUR_EYES=false` in the environment turns it off, as `WEBUI_LOCAL_LOGIN` does for single sign-on; `FOUR_EYES=true` keeps it on whatever the page says, for a deployment from code. A broken four_eyes.json keeps it on: the weaker side is never the default.


## Colors and motion of the page

A color says one thing. Green, amber and red are the states of a backup and nothing else; the accent blue is what can be clicked. So the charts' series and the kinds of operation take neither: their palette starts with colors that stay apart for the commonest color blindness (red and green, blue and violet mixed), checked with a simulation, and each kind of operation has one color on every page. A block whose class names its state (the dashboard's status) colors its title and icon, never its figures: "3 GiB protected" is not an alarm. A plan not run yet is not a problem either, so its chip is plain.

Motion is short (140 to 200 ms), plain, and only says something: a result just in, something running, where a dialog or a page comes from. It is CSS, with the View Transitions API for a change of page, and the fade never waits for the API: the old page shows frozen for at most 80 ms. When the system asks for less motion, nothing moves; a bar of unknown progress then stands still.

The logo's yellow spark is the brand's, not a state: it marks only moments of welcome (the first steps, the login), so it never competes with the amber of a warning. A button that waits for the server says so and takes no second click (a backup asked twice is two backups); a value that changes by itself while one looks lights up once, compared by its value (a time, a size), not by its words, which change with the clock.

Words in a state's color take that color with a fifth of the text's in it (`--ok-text`, `--warn-text`, `--danger-text`): the pure green, amber and red of the light theme fall just short of 4.5:1 on their own tint or on a field, and a mix holds in both themes without a second palette. The pure color stays for what is not read, icons, dots, bars and borders, which need 3:1. Words on a full block of a state's color (the bell's count, a failed run in the calendar) are in the page's color: white on the light theme's deep tones, dark on the dark theme's bright ones.

A state is never told by color alone: a failed square is striped and a warning dotted, a chip and a status have words, so a color-blind eye or a grey print reads them the same. The browser's tab says what one would come back for, a backup running (its percent) or how many plans fail, in its title and with a red dot on the icon, drawn in the page as an image of data, so a server need not serve it. The search remembers the last pages opened in the browser's own storage, names and addresses only, never a secret nor the result of a request; it is the browser's, not the server's, and goes with it. The same holds for compact rows and for the first steps set aside: a preference of one browser, not of the account. The page asked for before a login waits there, for the provider's round trip, only as an address of this site (`#/...`); anything else is dropped, so a login never leads elsewhere.

Guidance shows only while it helps: the first steps go once done, and a part of the settings says in one line what it holds. What an action will do is said before it is done: a plan in one sentence while it is written, the snapshots a retention would remove while it is changed.
