# Changelog

All notable changes are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Delayed deletions, in Settings, General (or `DELETE_DELAY_HOURS`), off by default: snapshots chosen for deletion, and those a plan's retention would remove, wait the delay set (a day to 30 days) before restic forgets them. A notification says how many will go and when; the plan's list of snapshots marks them, and anyone who may run operations keeps them with one click (a snapshot kept is never removed by the retention). The scheduler deletes them once due; the console deletes no snapshot while deletions wait. Shortening the delay asks for the password (and an approval, with four eyes on). Asking, keeping and the deletion itself go to the audit.
- Four-eyes approval, in Settings, People and tokens (or `FOUR_EYES=true`): every protected operation (keys, the recovery kit, QuickRest's own state, deleting snapshots, maintenance, the console's writes, a retention that keeps less, people, tokens, single sign-on, updates) waits until another admin approves it, in the new Approvals page. Who asks may say why; the approver sees exactly what will be sent (secrets masked) and approves with their own password; the request then runs once, within an hour, exactly as approved, and the page sends it again by itself. The admins are notified, the request, the decision and the run go to the audit, and the core's audit line names the approver. It needs two admins, never leaves one, and turning it off needs an approval too; `FOUR_EYES=false` turns it off when no second admin is left.
- Single sign-on with OpenID Connect (Keycloak, Authentik, Authelia, Entra ID, Okta, Google…), set in Settings, People and tokens or by the `OIDC_` variables: people log in at the provider, and rules give roles to its groups or to one person; someone no rule names is refused. The authorization code flow with PKCE, a state bound to the browser and a nonce; the ID token's signature (RSA, ECDSA or EdDSA, never "none" nor a shared secret), issuer, audience and time are checked. A protected operation asks a person of the provider to sign in there again, in a window of its own. Passwords can be turned off once someone has logged in through the provider (`WEBUI_LOCAL_LOGIN=true` turns them back on). The settings are checked with the provider before saving, logins and changes go to the audit, and changing the rules ends the provider's sessions.
- API tokens, in Settings, People and tokens: for a script, a CI job or a monitoring system, sent as `Authorization: Bearer qrt_…`. Each has roles of its own, can be kept to some plans (it then reaches only their backup, retention, snapshots and operations), and ends after 30, 90 or 365 days, or never. It is shown once; only its hash is kept. A token never shows or changes a key and never changes people or tokens; making and revoking one asks for the admin's password, and both are audited, as is everything a token does (as `token:<name>`).
- People and roles: an admin adds people in Settings, People, each with a password and a second factor of their own, and roles: viewer (sees plans, storages, operations, logs, the dashboard and the report, never a secret nor a backup's files), operator (also runs backups, checks, tests and maintenance, and cancels them), restorer (also browses, downloads and restores the backups' files, always into a new folder) and admin (everything). The core checks the roles of every request against each route, and a route not listed is for admins only. The page shows only what one's roles allow; Settings, My account changes one's own password and second factor. Changing or removing a person ends their sessions, and the admin can remove the second factor of someone who lost their phone. Adding, changing and removing people asks for the admin's password again; logins, those changes and every refusal by role go to the audit.
- Storages: a USB disk (or any disk plugged in when needed), picked from the disks plugged in and found by its filesystem's UUID. Plugging it in backs up the plans that write to it, on it or as a copy, and a notification says when it can be unplugged (the backups done, the writes flushed, the disk unmounted). The system mounts it, through a line of /etc/fstab the page gives (automount, unmounted after a minute idle, nosuid, nodev, noexec); QuickRest reads the disks from sysfs and udev only. While it is away, its scheduled runs are not queued, a copy to it waits for the next plug, a run asked for is refused, and a plan saved meanwhile gets its repository when the disk comes. Its free space is remembered from when it was last mounted.
- Configuration as code (`CONFIG_AS_CODE`): plans, storages and settings from a YAML file kept in git and deployed with Ansible or any other tool, applied at start and at each `systemctl reload quickrest` (SIGHUP), through the same checks and saves as the page. The file is reviewed whole first and nothing of it is applied if anything is wrong; plans and storages are named, never numbered; secrets come from systemd credentials or files of their own; `mode: exclusive` removes the plans and storages it does not name (their backups stay). What it names shows a From file badge and is read-only in the page. `quickrest config check FILE` prints what a file would change and fails on a problem (Ansible's `validate:`), `quickrest config export` and Settings, General, Download as YAML give the configuration in force as such a file, without secrets. docs/config-as-code.md has an example and an Ansible role.
- Secrets at rest can be sealed (`SECRETS_KEY`): secrets.json, the copies of the state and rclone.conf, with a key kept elsewhere: the machine's TPM2 through a systemd credential (`systemd-creds`), a file of its own such as a Docker or Kubernetes secret (`file:/path`), or HashiCorp Vault's or OpenBao's transit engine (`vault`, with a token file or an AppRole). A copy of the disk or of the configuration folder then holds no readable secret. Plain files are sealed at the next start, a change of method wraps the same key again, and `none` unseals them. Settings, Keys and recovery shows whether they are sealed and the steps of each method.
- Plans, When: a recovery point objective (the most data one accepts to lose, from 1 hour to 1 week): a plan whose last good backup is older than it is out of its objective, shown on its page, in the list of plans and on the dashboard, and notified once when it goes out and once when it is back (checked every 5 minutes).
- Report: how each plan kept its objective over the last 7 to 365 days (the time within it, how many times it went out, the longest gap between two good backups), with its backups, restore tests, checks, copies (how many, off this machine, append-only), retention and encryption. For an audit: it prints alone (or saves as PDF from the print dialog), and exports to CSV and JSON; `GET /api/v1/report?days=` gives the same JSON to a script.
- Storages, Protection: a REST server or an rclone storage can be marked append-only (a REST server started with `--append-only`, a bucket with Object Lock or a key that cannot delete), so that whoever takes this machine or its passwords cannot delete the backups. QuickRest then never forgets nor prunes there: the backups go on, each retention is left to the storage's own maintenance, the prune is not scheduled, and forgetting by hand, pruning and the console's writing commands are refused. The test of a REST server checks that it refuses deletions as marked, and says so when it does unmarked.
- Plans, Repositories: the maintenance of a repository on an append-only storage, with a login that may delete typed for it and never kept: the plan's retention and a prune, through a second REST server without `--append-only` (its address kept with the storage) or an rclone storage's credentials typed again. It asks for QuickRest's password too, and the audit notes it, never the login.
- Plans, What: back up a database (PostgreSQL, MySQL, MariaDB) from its dump, on this machine or in a Docker or Podman container: one database or every one, with its own login or as a user the database lets in (postgres). The dump streams into restic as one file of the snapshot (`postgresql-<name>.sql`), and a dump that fails leaves no snapshot. The password is kept encrypted with the other secrets, and comes back with the recovery bundle.
- Plans, What: back up from a snapshot of the filesystem (ZFS, btrfs). Just before restic, the folders' datasets or subvolumes are snapshotted (the datasets of a pool at the same moment) and restic reads them at the folders' own paths, in a mount namespace of its own: databases and disk images are saved as they were at one moment, the next backup still reads only what changed, and a restore puts the files where they were. The snapshots are removed after, and those of a run cut by a crash before the next one. Offered when `BACKUP_ROOTS` holds ZFS or btrfs; a folder on another filesystem is refused when the plan is saved.
- Storages, Certificate: a REST server, or a server reached through rclone (WebDAV, an S3 of one's own), can be trusted with a certificate of its own (self-signed, or signed by an authority of one's own), besides the public authorities. It is pasted, imported from a file (PEM or DER), or taken from the server and trusted once its SHA-256 fingerprint is compared; each shows its name, who signed it and until when it is valid. Only certificates are kept, never a key. The storage's test of a REST server at https now makes a TLS handshake, and says when its certificate is not trusted.
- Storages, Wake-on-LAN: a machine that sleeps (a NAS, a backup server) is woken before each operation on it, and QuickRest waits until it answers on its port (a REST server, SFTP, FTP, SMB, WebDAV), or for a set time when it cannot tell; not again for 10 minutes once awake.
- A summary of the week where the notifications go, on Mondays at 08:00 unless Settings, Notifications says otherwise (every day, or never): how many backups ran and went well, and each plan that needs a look (its last backup failed, it is late, it never backed up), sent as urgent when one does.
- `AUDIT_SYSLOG`: every line of the audit also goes to a syslog server, for a SIEM, in the format of RFC 5424, over UDP, TCP or TLS (`tls://host:6514`, the server's certificate checked). Set in `/etc/quickrest/env`, never from the page.
- Dashboard: each storage that can tell its room (a local folder, an rclone storage whose backend gives its total and free space) shows what is free and, at the pace it grows, in how many days it is full; under 30 days it is an alert. An rclone storage is asked (`rclone about`) after a measure of a repository on it, at most every 6 hours.
- Plans, Maintenance: a prune can rewrite at most a number of GiB each time (restic's `--max-repack-size`); what is left waits for the next prune, so a large cleanup or a change of pack size is spread over several nights instead of locking the repository for a day.
- Storages, Limits: the upload and download limits can hold only between two times of day (for example 08:00 to 23:00, full speed at night). A storage reached through rclone follows them while it runs, so a long backup slows down and speeds up on time; on the others a run keeps what holds when it starts. The download of a plan that backs up a folder of a storage follows the same window. Also there: how many connections restic opens at once to the storage (restic's own is 2 for a local folder, 5 for the others), more for a distant cloud storage.

### Changed

- A new logo and tab icon: a cloud holding a disk's slot and light, with a spark of magic.
- New plan, What: first where the files come from (folders of this machine or a folder of a storage), then the rest; the templates (home folders, server settings, services, Docker volumes) show only for folders of this machine, and the name comes after the choice.
- A plan's Where card says more: the storage with its logo (a link to it) and the folder of the repository, when the repository last answered, the key, how restic writes it (compression, pack size), the storage's limits (operations and connections at once, speeds and their hours) and each copy with its state.
- Dashboard: the status names the plans behind it, each with its last error (or its last backup) and a link; only its title and icon take the red, amber or green. The squares a day start a little before the first backup (at least 14 days), and the latest events show runs of one kind that went well at about the same time as one row; a failure keeps its own.
- A failing plan says on its page, under its line, what went wrong in its last backup and when, with its log and a button to run it again. Its six facts sit in even rows. Its snapshots list newest first, and comparing and deleting show once one is chosen.
- Plans: one column says when a plan runs next ("tomorrow 03:00") with its schedule under it; a long path shows its last folders, the whole of it in a tooltip. A plan not run yet has a plain chip, not the amber of a late one.
- Storages: each card says under its name whether the storage works, fails or is not checked, and the buttons sit at the foot of every card.
- Charts: the values of the scale are written by them, each point and column has its values in a tooltip, the first series is drawn on top; their colors are not the accent's and stay apart for color-blind eyes, and each kind of operation has one color, the same on the dashboard and in the activity.
- The theme button opens a list that names each theme (same as the system, light, dark). The dark theme's cards stand further from the background, and tables have a header band. Hours are written as the browser writes them (15:00 on a browser that counts to 23, even with the page in English).
- Motion, short and plain: toasts come up and fade out, the dialog grows into place, a page cross-fades into the next, what is being read shows as grey bars, a dot beats in a plan while it runs, and the square of a run just ended pops once. Nothing moves when the system asks for less motion.
- Activity: the operations filter by kind, result and plan, their short columns stay narrow, and removing from the history shows once one is chosen; what runs now shows only while something does. The calendar shows the runs of one kind at the same minute as one entry ("03:00 · 6 plans"), failures first and filled red, done runs tinted, planned ones plain, past days stepped back, every week as tall; the month slides in from the arrow's side.
- Report: each plan's time within its objective has a bar, its breaches are red, restore tests and checks fit one line, and the plan's name stays in sight when the table scrolls.
- New plan: back and next stay at the foot of the screen with the step one is on; a step seen is ticked when it has what it needs, marked when something is missing.
- The sidebar marks the page one is on with a bar of the accent. The logo's spark marks the first steps and the login card, and the login has a night-blue glow behind it.
- A button whose action takes a moment shows a spinner and takes no second click, and is ticked when it queued or saved something. A plan's last backup, its size and the dashboard's figures light up once when they change by themselves. Folded parts open by sliding, and the line under the tab chosen slides to the next.
- An operation's details name its summary in words, give a hint for the commonest errors (the storage does not answer, its certificate, a permission, no room, a wrong key, a lock) with a button to act on it, color the lines of the log that failed or warn, copy the log, and run the plan again.
- Dashboard: the next 24 hours show the runs of one kind at the same time as one row ("03:00 · Backup · 6 plans"); the status has a bar of its tone on its start, with a light tint on a light page. A failed square is striped and a warning dotted, so neither is told by color alone.
- Search (Ctrl K): with nothing typed it shows the plans failing first and the last pages opened, each result with its state.
- A panel with changes not saved asks before closing, going to another page or leaving the site. A new storage shows the most used kinds first.
- A run asked for says so with a button to open it. The browser's tab says how far a backup is, or how many plans fail, with a red dot on its icon.
- "3 minutes ago" moves on with the clock in the lists, without drawing the page again; long tables scroll under a header that stays (printed whole). A button that deletes has a red focus ring from the keyboard.

### Fixed

- Waiting for an operation that had already ended could wait forever: a stop of the service with several operations running could hang until systemd killed it, and cancelling an operation just as it ended could leave the request unanswered. The end of an operation is now kept for whoever waits later.
- The restic console's first line is shorter and wraps, instead of running out of the pane.
- A plan whose backup was still running when its next run was due (a long first backup, a backup resumed after a stop) is no longer shown late once that backup succeeds.

### Security

- The engine is built with golang.org/x/net 0.64.0 and golang.org/x/crypto 0.60.0: GO-2026-7051 (CPU spent on crafted host names), GO-2026-7052 (CPU spent on HTTP/2 trailers) and GO-2026-5932 (the unmaintained openpgp package) no longer reach it. restic and rclone stay at 0.20.0 and 1.76.1.

## [0.2.0] - 2026-12-11

### Added

- Deleting snapshots on a plan's page, and saving a plan whose retention may remove more than before, ask for the password (and the one-time code when it is on) again, as the console's commands that change a repository do.
- The snapshot list of a repository is kept in history.db, so a plan's Snapshots tab and Find a file open at once, even on a slow storage; it is read again after each operation that may change it (a backup, a forget, a console command that writes, a plan saved), after 6 hours for what changes it from outside, or at once with Read again, which also measures the repository's size again.
- A plan can back up a folder of a storage (a cloud or a server, any rclone storage) instead of folders of this machine: from a remote to a local repository, or to another remote. Plans, What, "Back up from": each backup first downloads the folder into a local copy (`STAGING_DIR`, `staging/` in `CONFIG_DIR` unless set), only what changed since the last time, then backs up that copy, whose content is at the top of the snapshots as it is in the storage. The page says, in three steps, where the copy goes and how much room is free there. The storage is only read; the download honours its speed limit and its place among concurrent operations, shows its progress ("downloading", file and bytes) and is retried like a backup. An empty folder fails the backup instead of making empty snapshots. In advanced mode the copy can be removed after each backup (less space, everything downloaded each time). A folder that holds a repository is refused. The engine now carries rclone's `sync`.
- A plan's restic console (advanced mode, in the plan's menu): type a restic command, see its output as it comes, on the plan's main repository or a replica; each command is an operation in Activity. Commands that read the repository run at once (snapshots, ls, find, diff, stats, check, list, cat config or snapshot, key list, version, and unlock of stale locks); those that change it (tag, forget, prune, repair index or snapshots) ask for the password, and the one-time code when it is on, each time, and go to the audit log. No flag that starts a program, names another repository or is marked unsafe, no key change, and never a shell.
- Plans, Advanced, Repository: the pack size restic aims at (its own 16 MiB, or 4 to 128 MiB), for every repository of the plan and every command on it (`--pack-size`); larger packs suit cloud storages.
- Retention: Forever is a choice next to the presets (nothing is ever removed), with when it fits: an archive, or an append-only storage (REST server `--append-only`, Object Lock), where prune must be turned off too. It replaces the "Remove old snapshots" switch.
- Basic and advanced mode: the first time in, the page asks how much to show; basic keeps the essentials (what, where, when, how long) and leaves maintenance, retries, hooks, tags, storage limits and options, custom and cron schedules, several plans at once, the log, CSV exports and the System tab at their values, out of sight; advanced shows everything. Changed in Settings, General; saved on the server for every browser. An option set to something other than its default always shows.
- A plan's summary shows its size, what compression saves and the compression mode.
- Settings, Backup and restore: quickrest's own state (every plan, storage, setting and key) is copied every night into its folder, the newest 14 kept; a copy is made before every import or restore (the newest 5 kept), and a manual one can be made at any time (kept until removed); these two also hold the history. When copies are made and how many are kept is one line, changed in a dialog. A copy can be restored, with or without its history. The whole state can be exported to a file sealed with a passphrase and imported here or on another install (Move to another install). The login and the TLS certificate are never in them. Bringing a configuration back from a repository moved to this tab.
- Plans: a check can read a percentage of the data of your choice (above 0, at most 100); the core refuses a percentage or a slice that makes no sense.
- Finished operations can be removed from the history (Activity, several at once, or from an operation's details); queued or running ones never. Each removal is in the audit log.
- Find a lost file: type a part of its name (or a pattern such as `*.pdf`) and every version the plan's backups hold is listed, one per change, with the backups that keep it; download it, or restore it into a new folder. From the dashboard, a plan's page and the search.
- Search everything with Ctrl+K (⌘K) or the search button: pages, plans, storages and the common actions (back up a plan now, find a file, new plan, add a storage).
- Settings, System: what needs a look first (or that all is in place), then the versions of QuickRest, restic and rclone, the host, time zone and uptime, whether it runs as root, the size of the history, and the space of each filesystem quickrest writes to, with what each holds (QuickRest's data, local repositories, restores) and its folders one per line.
- Files: a plan's page says how many files its last backup held, and a running backup or restore says which file it is at of how many ("File 100 of 20,000", with ≈ while the total is the last backup's).
- A new plan can start from a template: home folders, server settings, services and apps, Docker volumes, each with its folders (those `BACKUP_ROOTS` allows), filters, schedule and retention; a template whose folders are not allowed says which it needs.
- Plans, several at once: tick plans in the list to back them up, pause or resume them together; filter the list by tag, and a plan's tags show on its row.
- docs/storages.md: how fit each kind of storage is for backups, from A (made for it) to D (not advised), with why, and which kinds were tried end to end with QuickRest. The open protocols (S3, SFTP, FTP, SMB, WebDAV) show a plain icon instead of a monogram.
- Activity, Log: show one source only, the audit of every change first, and export what is shown to CSV.
- Export to CSV: the plans (state, what, where, schedule, retention, last and next run, size, last restore test) and the operations of Activity. A cell a spreadsheet would run as a formula is written as text.
- What changed between two snapshots: a "Changes" link on each snapshot compares it with the one before, and any two can be compared; the files added, changed and removed, the bytes, and each path, a file to download.
- New releases: once a day quickrest asks GitHub for the latest release and the page says when a newer one is out, with how to update this kind of install (`UPDATE_CHECK=false` turns it off). With `UPDATE_FROM_UI=true` in `/etc/quickrest/env`, an install from the APT repository updates from the page (Settings, General), after the password is asked again.
- A repository that went missing is never created again unasked: the plan's page says so and offers to create it, once confirmed, in the audit log.

### Changed

- What needs attention is under a bell in the top bar, with its count in the colour of the worst, in a popover that opens by itself once for each new one; the page keeps its whole height.
- A new look, light and dark: calmer colours, larger type for titles and figures, figures that line up.
- The dashboard tells the state at a glance: a band green, amber or red with the facts behind it (plans on time, last backup, restore tests of the week) and three figures (success over 90 days, data protected, next run); a square a day for each plan over 90 days, the worst backup of the day; the next 24 hours on a line, in the server's time zone; each storage with its size, a line of its days and how fast it grows; a table of the plans with their last runs, last restore test and size.
- A plan's page: its state, whether a restore was verified and its last runs under the title; what it backs up and where, when, how long it keeps it, its maintenance and size in cards, each with a link that opens the editor on that section; what the repository takes, stored and without compression, and what each backup added.
- A plan's maintenance is one compact row per task (prune, check, restore test): its schedule in words, the picker on demand.
- A click anywhere on a plan's row opens the plan; its buttons and menu still do their own thing.
- A plan's page shows what the plan is doing now, above its summary: its queued and running operations (backups, and checks, prunes or restore tests of its repositories) with their progress and the file being read.

### Fixed

- Security: a path of the API with an escaped character (`%`) is refused by the gateway and the core; one could reach a key endpoint without the password asked again.
- No copy of the state is made while `config.json` or `secrets.json` cannot be read: the copies of the empty state pushed the good ones out. An import or a restore now mends such an install, keeping the unreadable files as `config.json.broken` and `secrets.json.broken`.
- An import or a restore holds every new operation until it is done, so no scheduled backup starts on a state or a history being replaced.
- A plan whose check subset an older version allowed ("150%") stays, without the subset, instead of being dropped at start.
- An update from the page no longer needs D-Bus nor polkit: the core writes a request that the package's new `quickrest-update.path` turns into `quickrest-update.service`, which checks `UPDATE_FROM_UI` again. With `UPDATE_CHECK=false` nothing is asked of GitHub, not even by hand.
- Bulk actions on plans reach only the plans on screen; copies made in the same second are kept newest first.
- Finding a lost file lists the entries whose own name matches, not every file inside a matching folder; it reads 10 snapshots at a time, newest first, and stops at its limit or after 90 seconds, saying so, instead of failing on a large repository.
- A copy's history is checked before anything is restored; a restore over a broken install that fails leaves it marked broken; the state of a broken install cannot be exported; no scheduled copy is made while the state is being replaced; two copies of the same second never share a name.
- After an import or a restore, its number of operations at once applies at once, and the warnings about a configuration that could not be read go away.
- The status the page polls, and the System page, no longer wait on the history database on the event loop: a copy of the history could stall the whole API.
- The dashboard is green only when every plan backs up on time: plans never backed up, paused, or a dashboard that did not load turn it amber.
- Removing a copy of the state asks for the password again. A repository's creation is in the audit log only when it happened. The System page tells disks apart by device.
- The palette's "Find a file" works on the new-plan page, and Ctrl+K no longer replaces an open dialog. An empty count of copies kept is refused, not saved as 0. An update that found nothing newer in the APT repository says so.

## [0.1.1] - 2026-12-11

### Added

- Each install can have a name (Settings, General): shown under QuickRest in the page and in the tab's title, and in front of every notification and email ("[Office] …"), to tell several installs apart.

### Fixed

- Jottacloud storages work: the page takes a personal login token, which the core exchanges with rclone (the token on stdin, never in a command line) for the OAuth token, and rclone.conf gets the `configVersion` rclone requires. Before, the page pointed to `rclone authorize`, which Jottacloud does not support.

## [0.1.0] - 2026-12-11

First release, under heavy development: its first real installations are its test against real restic repositories. Keep an independent backup until a restore has been tried.

### Added

- Core (root, Unix socket only) and gateway (unprivileged, HTTPS, login) from one Rust binary.
- Repositories, rclone remotes and backup plans configured from the web UI, with a green dot for what was tested.
- Global encryption key with an optional key per repository, and key rotation.
- Scheduler, retention, hooks, checks, notifications, health check pings and Prometheus metrics.
- Snapshot browsing, single file download, restore into a new folder, forget.
- Operation history with live logs and cancellation.
- The configuration (without any key, sealed with the global key) is saved in every repository that uses the global key after each backup, when it changed; `POST /api/v1/recovery/restore` brings it back on a new install from a storage, a path and the global key.
- A recovery key added to every new repository, and a recovery kit (every key, repository and storage) shown after re-authentication; the status says whether the kit saved is current.
- Storages can use every rclone backend (53), described by `web/providers.json`, which is built from rclone's own description and leaves out unsafe backends and options.
- `GET /api/v1/storages/{id}/folders` lists the folders of a local or rclone storage, and tells whether a folder holds a restic repository, for the plan's path picker.
- `start_delay` of a plan: a scheduled backup waits a random time, up to that many minutes, so plans scheduled at the same minute do not all start at once.
- Cron expressions take `L` (the last day of the month) and `day#n` (the n-th such day of the month, `mon#1` for the first Monday).
- Each backup measures its repository afterwards (`repo_size` in its summary), for the use of each storage over time.
- `GET /api/v1/dashboard` (backups per day, success rate, use of each storage over time, state of each plan: ok, late, failing, never, manual, off) and `GET /api/v1/calendar` (every scheduled run in a range).
- Notifications by email: SMTP over TLS (465) or with STARTTLS required (587), with or without a login; the password is kept with the other secrets.
- A new English web UI: a sidebar (Dashboard, Plans, Storages, Activity, Settings), a dashboard with charts and plans that need attention, a guided storage setup over every rclone backend, a plan editor in steps that will not go on while a step misses something, a tree of folders and files to tick what is backed up and untick what is left out, a schedule picker with drop-down times and the next runs, visual retention presets with a timeline, a calendar of scheduled runs, a page per plan with its snapshots, runs and repositories, light and dark themes, and a layout for phones.

### Changed

- Changing a global key that is already set needs the phrase `CHANGE THE GLOBAL KEY` typed (`confirm`), besides the password; the page also makes you wait before it lets you confirm.
- The sidebar folds to icons only (remembered in the browser); the theme, language and logout sit in one compact row.
- Packaging: `install.sh` (install, update, uninstall, purge) and `get.sh` for any host with systemd, `.deb`, `.rpm` and Arch packages, a container image, and a signed APT repository for Ubuntu 24.04 and 26.04, all from the same static binaries of a release; a hardened systemd unit and `/etc/quickrest/env`.
- A new Jottacloud storage deletes files for good (`hard_delete` on), since its trash still counts against the quota; `providers.py` gives such presets to the page.
- Providers show their official logos (18 backends, 21 S3 services) from a pinned Simple Icons release (CC0-1.0), written by `engine/brands.py` into `web/brands.json`; an S3 storage shows the logo of its service, and the rest keep their monograms.
- `LOG_FILE` writes the log to a file too (`/var/log/quickrest/quickrest.log` in the packages: `0640`, group `adm`), reopened when logrotate moves it; the packages rotate it daily into `archive/`, compressed, for a year.
- The plan list can be searched (name, folders, storages), filtered by state and storage, and ordered by name, state, last backup, next run or size.
- Settings are compact rows in groups with icons; notifications (a web service or email) are set in the side panel, and the login form asks for the one-time code only when the second factor is on.

- GitHub workflows for an audited supply chain: pinned actions, CodeQL, Scorecard, dependency review, `cargo-deny` (`deny.toml`), coverage, the oldest supported Rust, checks of the page scripts, a daily audit, workflow lint, and a release workflow that signs static x86_64 and aarch64 builds with their SBOMs.

- `GET /api/v1/browse` lists the files of a folder too, with their sizes, for the plan's file tree.
- The login asks for the one-time code only after a right password, when the second factor is on (`code_required`); a wrong code answers `wrong_code`.

- Storages (local, REST, rclone) replace repositories and remotes: each plan has its own repository, a storage and a path in it; replicas are more repositories on any storage. `config.json` is now version 2.
- A limit of operations at once per storage, next to the global one.
- The progress of a running operation (phase, totals, an estimate from the scan before) is saved every 5 seconds. A backup interrupted by a stop or a crash is queued again first at the next start (`resume`, per plan, on by default; at most three times in a row).
- Restore tests: weekly by default (`verify_schedule`), a few random files of the newest snapshot are read back and compared with their unchanged sources; the status shows when each plan was last verified.
- Tags starting with `qr-` are reserved; "latest" in a restore, a listing or a download is the plan's newest snapshot.
- A plan's `check_subset` can be `*/m`: each check reads the next of m slices of the data, so all of it is verified over m checks.
- restic and rclone are no longer looked up on the host: `quickrest-engine`, built from their pinned sources (`engine/`), runs both. `ENGINE_BIN` replaces `RESTIC_BIN` and `RCLONE_BIN`; the core refuses an engine another user could change.

[Unreleased]: https://github.com/anto294/quickrest/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/anto294/quickrest/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/anto294/quickrest/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/anto294/quickrest/releases/tag/v0.1.0
