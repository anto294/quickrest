# Changelog

All notable changes are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `quickrest pause PLAN` and `quickrest resume PLAN` stop a plan's schedule and let it run again, from a terminal or a script. So does the API: `POST /api/v1/plans/{plan}/pause` and `/resume`.
- `quickrest test PLAN --create` makes the repository of a plan when there is none there, as the button of the page does: one whose server was off when the plan was made, for example.

### Fixed

- A plan that could not be saved any more, because its hook was gone or its folder no longer in `BACKUP_ROOTS`, could not be paused either: it went on failing every night, and **Pause** answered with what was wrong with it.

## [0.3.12] - 2026-12-24

### Security

- **The password of a login could end up in the page's address.** Pressing **Log in** or Enter in the moment before the login page had heard from the server which login it has, on a slow line or on a busy machine, made the browser send the form by itself: the address became `/login?username=…&password=…` and the login page came back empty, without a word. Such an address stays in the browser's history, and in the log of a reverse proxy if there is one; QuickRest does not write it in its own. The login now waits for the server and goes on, and the browser is told never to send a form by itself. It was so in every version. If the login page ever came back empty when you logged in, look for `password=` in that log and in the browser's history, delete it there and change the password.

### Added

- Commands for the terminal and for scripts, as root on the machine: `quickrest status`, `plans`, `storages`, `operations`, `log`, `calendar`, `report` and `system`; `backup` and `cancel`; `snapshots`, `ls`, `find`, `diff`, `cat`, `restore` and `pin`; `test`, `test-storage`, `check`, `verify`, `size`, `retention`, `deletions`, `keep`, `prune` and `unlock`. They ask the service that runs, so what they start is in the same queue, history and audit log as the page's. A backup is waited for, and the exit code says how it went; `--json` prints the answer for a script. They work while the page cannot be reached. `cat` writes a file of a backup to standard output, for a pipe or another file. A restore only goes into a new folder (`--preview` says first what it would write, and whether there is room), and whatever the page asks the password again for stays in the page. In a container: `docker exec quickrest quickrest status`. See [Command line](docs/reference/cli.md).

### Changed

- A command that `quickrest` does not know exits with 2, not 1, and `quickrest --help` lists those it knows.
- `quickrest` typed alone in a terminal prints the help. It started a second QuickRest beside the one that runs, with an empty configuration of its own in `/config`. Started by systemd, in a container or with `CONFIG_DIR` set, it is the service as before.

### Fixed

- **A backup from btrfs snapshots could leave subvolumes out without a word.** QuickRest read the list of the subvolumes of a filesystem up to 1 MiB, some thousands of them (fewer when their paths are long): those after it, the newest, were empty folders in a backup told as good. The list is now read whole, and a backup fails, and says why, when it cannot be. It concerns only plans that read from a snapshot on a btrfs with that many subvolumes, snapshots of other programs included: their next backup holds what was missing.
- **A page left open undid, without a word, what had been changed elsewhere.** The page sends a plan and the settings back whole, as it had read them. **Pause** pressed in a tab open since the day before, for example, brought back the plan of the day before: a folder added to the backup meanwhile, from a phone or by another person, was no longer backed up; so with its exclusions, its schedule and its copies, and any setting saved in an old tab brought back all the others, notifications included. It was so in every version. The server now refuses a plan, a storage or settings changed since they were read, and the page reads them again: one that only pauses a plan or changes a setting goes on by itself, a form says that nothing was saved. A page left open also shows within seconds what is changed elsewhere. If you use QuickRest from more than one tab or device, look at the folders of your plans once.
- For the same reason, a new password given to a person from a **People** page left open gave back the roles they had when it was opened, also an Admin role taken away since; and the rules of single sign-on saved from an old page brought back those of then. A new password now leaves the roles as they are, and single sign-on settings changed meanwhile are refused.
- A double click did a thing twice: two API tokens with the same name, of which only one was shown, or an error for a backup that had just started. So did **Save and test** of a new storage pressed again on a slow line, while the page was reading what it had saved: two storages. A second click now does nothing until the first is over.
- What was asked for and came late opened its window over what the person had gone on to: the folders of a slow storage after **Cancel**, an operation over the form of another page, and the global key, a repository's or the recovery kit on the screen after its window had been closed. The report, read slowly, put its title and its buttons on the page opened after it.
- Whoever uses the page with the keyboard lost their place at almost every choice: a tab, the kind of a schedule, a day of the week or a setting saved at once was drawn again when it was used, and the keys went nowhere until one started over. In the list of the hours the arrows moved by one hour and then stopped. The keyboard now stays on the choice just made, and goes back to the button that opened the side panel when that is closed. Nothing changes with a mouse or a finger.
- When the session ended while something was being written, after an update of QuickRest for example, the browser asked every few seconds whether to leave the page, and leaving lost it. A band now says so and leads to the login in another tab: then one goes on where one was.
- An empty answer of a proxy in front of QuickRest, in place of its own, was taken for one of QuickRest's: the page stopped halfway. It is told as QuickRest not answering.
- **A notification that could not be sent was lost.** What makes a backup fail at night is often what keeps its notification from going too: the network is down. It is now tried again for a day, at once when another one goes through, and says that it is late. One that may have arrived, because the service only took too long to answer, is not sent twice.
- "1 snapshots" and "1 backups" in the notifications: one is now told as one there too.
- A plan whose schedule was changed could be told as late at once, and until its next run: for days, with a weekly one. The times of the new schedule that had already gone by counted as runs that were not made. A plan is now late by the schedule it had when a run was due: one that was late before the change still is, until it is backed up.
- A fault of QuickRest's own in the middle of an operation left it among those that run for ever: every later backup of that plan was skipped as already running, and only the log said so. Such an operation now fails as any other does, and is notified. The scheduler, too, starts again when a fault ends it. No such fault is known: this is for the one that is not.
- With passwords off, or in the act of turning them off, an admin of single sign-on could save another provider, client or secret that nobody had logged in with yet, or rules that no longer made them an admin: a mistake there left no way in but `WEBUI_LOCAL_LOGIN`. Passwords can now be off only for an admin who came in with those very settings, and who stays one with the rules being saved.
- Somebody who was logging in at the provider in the instant the rules of single sign-on were saved came in with the roles of before.
- A hook that started something in the background and ended kept its backup waiting for 15 minutes, then made it fail as too long: QuickRest waited for the end of an output that the program in the background held open. The hook's own end now counts, and what it started goes on.
- A dump of a database that had written everything and never ended kept its backup running for ever. It is stopped after 30 seconds, and the backup fails as it was meant to.
- For an instant, an operation was told as ended before it was written in the history: a script that asked right after a backup how the plan was got the backup before, and one that started another was told that it was already queued. The answer now waits for that instant.
- `quickrest config export` and `quickrest config check` ended with the text of a panic when what they write could not be written, also when their reader had had enough (`| head`). They now say why, and a reader that leaves is no error.
- A download stopped halfway in the browser left restic's lock in the repository. The next prune, check or pin of that repository then waited for it, and failed, until the lock was half an hour old or somebody pressed **Unlock**. Backups went on. restic is now read until it has ended, and removes its lock.
- A download from a backup that broke off halfway left no word of why, in the page or in the log. The log now has what restic said.
- The lines of the log had their numbers from 0 at each start. A script that asks for those newer than the last it has (`GET /api/v1/logs?since=`), or the **Log** tab of a page open on a QuickRest without a login, saw nothing of a new start until it had more lines than the one before. The numbers now go on from one start to the next.
- "1 snapshots" and "1 days" in the deletions with a delay: one is now told as one.

## [0.3.11] - 2026-12-23

### Security

- **The key of an Internxt account was shown to everyone who logs in.** Five options that rclone keeps for itself hold a secret, and QuickRest took them for any other option: they were in `config.json`, which is meant to hold no secret, and in what the page and the API show to every person who logs in, viewers included, and to API tokens. The one that matters most is Internxt's `mnemonic`, the key everything in the account is encrypted with: every Internxt storage has it, since rclone does not work without. The others are Mega's `session_id` and iCloud Drive's `_auth_session`, when they were filled in, and two one-time codes (Internxt's `2fa_code`, Jottacloud's `auth_code`). They are now kept among the secrets. Those already there are moved at the first start after the update, and the log says so; a file or a script that gives them among the options still works. If you have an Internxt storage and others can log in to this QuickRest, take that key as known to them.
- A password typed by mistake in the username's field of the login was written in the log, which everyone who logs in can read. The log now names an account that exists, and says "a username nobody has" of any other.

### Changed

- The tags `latest` and `X.Y` of the container image move when a release is published. They moved while it was still a draft, so who follows them could get an image before anyone had looked at it. The image is under its own version from the start, as before.

### Fixed

- A missed run was not always made up. The one due at the very moment QuickRest was stopping counted as made, and the first one of a new plan was not known of: with the machine off that night, nothing was backed up until the next. Both are now made at the next start, as the others.
- Saving a plan whose storage does not answer took a minute and a half, and then said only that the test took too long. restic tries a server again and again without a word: after 5 seconds QuickRest now asks the server too, and says which address does not answer, refuses the connection or is not known. The repositories of a plan are tested at the same time and no longer one after the other: with two servers off, the page gave up before the answer, and showed an error for a plan that was saved.
- Buttons whose work takes long, such as **Save** of a plan or of a storage and those that ask for the password, only turned grey. They now show that they are at work. The button that changes the global key can no longer be pressed again while the change goes on.
- The name of a downloaded file has the day it is where you are. It had the day it is in UTC, the one before or after for some hours of each day. An older copy of the state has the day it was made, not the one it is downloaded.
- A page opened while QuickRest was starting again could stay empty, without a word, until it was loaded again. It now says that it could not read its data and reads it by itself as soon as it can. A proxy that answers 502, 503 or 504 in place of QuickRest is told as QuickRest not answering: before, the page went on showing old data as if nothing had happened. So is one that puts a page of its own there, such as its login's once that is over, which emptied the page, and an answer cut on the way.
- **Copy** did nothing in a page open over plain HTTP from another machine, where a browser gives no clipboard, and said nothing when the browser refused. It now copies there too, and says so when it cannot.
- A restore in place of several files that keeps the ones there now, as the API can ask, left some of them away from their place when one could not be set aside (a name too long, a file that cannot be renamed): nothing was restored, and the files moved before that one stayed under `<name>.before-restore-<time>`, without a word. They now go back to their place. The page asks for one file at a time, and was not concerned.
- An empty file could not be downloaded from a backup: the page got an error in its place. Restoring it worked.
- Finding a file by a name with an open `[`, such as `report [draft`, showed an error of restic instead of the file, and a name with a `\` was not found. What is not a pattern is now a part of the name.
- The maintenance of an append-only storage reached through rclone (S3, B2, SFTP and the others) had no field for the login that may delete: it always ran with the storage's own keys, and the storage refused it. It now asks for that storage's keys, a private key of several lines included. A REST server was not concerned.
- After a power cut, or a restic that was killed, the lock left in the repository stopped every later retention (after a prune or a check, every later backup too) until somebody pressed Unlock. The first operation that meets such a lock now removes it once it is 30 minutes old and 6 minutes more have shown that no live run renews it, and goes on; a lock that is younger, or that changes meanwhile, is not touched.
- With four eyes on, a request that was not written as the page expects (one sent by a script, with a role as a word and not a list) left the page of the approvals empty: no request could be approved there until that one expired. It now shows its method and address, and the others as before.
- **Withdraw** did nothing in sight on a request already approved that waited for a one-time code or a sign-in: it was withdrawn, and the box still asked for the code. The wait now ends. When withdrawing fails, the page says so instead of saying that it was done.
- After a new plan was refused by QuickRest, the steps no longer said "Fill in what is marked before going on" under what was missing.
- The snapshots of a repository were put in order by the text of their time: those made in the hour that comes twice when the daylight saving time ends, or by machines in different time zones, could show in the wrong order, and **Compare** could take the newer for the older. They now go by the instant they were made.
- With the disk of the configuration full, no scheduled backup started and nobody was told: the only trace was a line of the log, and the runs missed were not made when there was room again, but at the next start or on the next day. A notification now says it, once, and the scheduled backups missed start within a minute of when the history can be written again. **Run it** says what is wrong, not "Internal error". A backup due in the moment a configuration is being brought back is made up the same way.
- In a repository left locked by a prune or a check that did not end, the page took two minutes to say that "The core does not answer" instead of the snapshots, the files and the downloads, a search said that nothing was found, and **Unlock** waited behind them. They now say within seconds that the repository is locked, and what to do.
- The configuration could not be brought back on a new machine from a repository the old one had left locked, by a prune or a check that did not end: it is now read without a lock.
- A file downloaded from a backup, alone or as an archive, began with a line that was not in it (`repo already locked, waiting up to 5m0s for the lock`) when another machine held the repository alone at that moment, for a prune or a check: the download seemed good, and the file was not the one backed up. The restore test, for the same reason, could say that a file read back differs. The backups were never touched, nor were the restores to a folder.
- The alerts under the bell, open when the last of them went or when a page without alerts was opened by its address, stayed on the page as an empty box. They now close.
- Two logins from the same address at the same moment, of two people behind one router or of two programs that send a password with each request, no longer refuse one of the two with "Too many attempts": the second waits for its turn, which takes a few tenths of a second. Passwords are still checked one at a time, and wrong ones counted before the next is looked at.

## [0.3.10] - 2026-12-22

### Security

- **The login of a REST server written in the storage's address was shown to everyone who logs in.** restic takes an address such as `https://user:password@host:8000/`, and QuickRest kept it as it was given: in `config.json`, which is meant to hold no secret, and in what the page and the API show to every person who logs in, viewers included, and to API tokens. The login is now taken out of the address and kept among the secrets, as one typed in its own two fields, however the storage comes in: the page, the API, the configuration file, a configuration brought back. For the storages already there it happens at the first start after the update, and the log says so. If a login was written that way and others can log in to this QuickRest, change it on the server.
- Logins given up while their password was being checked no longer count for nothing. A check takes 128 MiB of memory and they go one at a time, but a client that closed the connection gave its turn to the next while its check went on: 24 of them at once took 1.2 GiB in a test, and no wrong password was counted nor written in the log. A check now keeps its turn until it ends, and is counted and logged, whatever becomes of who asked.
- With four eyes on, the admin who decides about another's request saw in clear the address of the notifications and a plan's health check address, which often hold a token and which the page shows to nobody. They are now masked, as passwords are.
- **A saved password was sent to whatever server its storage was changed to.** Changing the address of a storage kept the password saved for the old one, and the test that follows sent it to the new address: a typing mistake was enough. With another server, or an address that goes from `https://` to `http://`, each saved secret is now typed again or removed before anything is saved. So it is for the email server's password, a plan's database and the client secret of single sign-on ([how it works](docs/guide/storages.md#changing-a-saved-password)).
- The login of a proxy (`socks_proxy` and `http_proxy` of SFTP and FTP storages) was kept in `config.json` and shown to everyone who logs in. A proxy with a login is now kept among the secrets; those already there are moved at the first start.
- So was a login written in the address of a WebDAV storage (`https://user:password@cloud.example.com/`), which rclone takes too. Its user now goes to **user** and its password among the secrets, for the storages already there at the first start, as for a REST server; the login of an address is dropped when the storage has a password or a token of its own, since rclone then does not use it. If others can log in to this QuickRest, change that password on the server.

### Added

- A [quick start](docs/getting-started/quick-start.md) for who has never used a backup program like this one: the least needed, from the install to a file got back from a backup, on one page.
- The licenses of everything in the programs come with every copy of them: the crates and Rust's own library in `quickrest`, restic, rclone and the other Go modules in the engine. They are in `/usr/share/licenses/quickrest/` (packages and image), in `/opt/quickrest/licenses/` (script) and in the archive's `licenses/`. Before, only those of QuickRest, restic and rclone were there.
- A saved password or address can be removed in the page, and not only replaced: **Remove the one saved**, under the field, for a storage's secrets, a database's password, the email password, the notification address and a plan's health check.
- Turning on the second factor shows a QR code to scan with an authenticator app, beside the secret, which can still be typed by hand. QuickRest draws the code itself: the secret it holds goes to no outside service.
- The recovery codes of the second factor can be downloaded as a text file or printed when they are shown, as a sheet that says whose codes they are and where they log in.
- **Update now** in the page works for an install from the dnf or pacman repository too, not only apt, still only with `UPDATE_FROM_UI=true`. It updates QuickRest alone. dnf takes it from QuickRest's repository only, the signature of its list required. pacman never reads the system's lists again, which would leave the rest of the system older than them: QuickRest's repository is read into a list of the update's own, and the package, checked there, is installed alone, its signature required. A QuickRest in `IgnorePkg` is left as it is.
- QuickRest installed as an app, or added to a phone's home screen, has icons drawn for it: PNG icons of 192 and 512 pixels, another of 512 for the shapes Android cuts icons to (maskable), and one of 180 for the iPhone and iPad (`apple-touch-icon`). Until now the page offered only its SVG logo. The [first steps](docs/getting-started/first-steps.md#1-open-the-page-and-create-the-main-account) say how to install it.

### Fixed

- **A change of an encryption key could leave a repository that no key kept by QuickRest opened any more.** The key was changed in the repository first and then saved here, by a request that ended when the page was closed, or after two minutes: with a backup at work in that repository, for example, the change waited for it, the page gave up, and later the repository took a key that nobody had seen or saved. Only the recovery key of the recovery kit still opened it. A key change now goes on to its end whatever becomes of the page, and a key that is saved here opens the repository at every moment: the new one is added, then saved, and only then the old one is removed. It waits up to 20 seconds for a repository in use, then says so and changes nothing. A repository that such a change left closed is repaired by **Change the key** on the plan's page, when it has a recovery key. The guide says [what happens while a key changes](docs/admin/keys-and-recovery.md#while-a-key-changes-and-after).
- A backup, a restore test or a copy at work while the key of its repository was changed could fail with "Wrong encryption key": it went on with the key it had read at its start. Each step now takes the key of the moment.
- After a change of the global key, the configuration kept in the repositories stayed sealed with the old key until something else in it changed: on a new machine, the recovery kit's key opened the repository but not the configuration in it. The next backup now saves it again.
- A key generated in the page is shown as soon as the change is over, before the page reads everything again; and when the old key of a repository could not be removed (an append-only storage), the page says that it still opens it.
- A change asked just before the page was closed (a storage, a plan, a person, a token) could be made by half, or be made without its line in the audit log. Every change is now finished and logged, whatever becomes of who asked.
- On a REST server, the storage's user name of four characters or more was hidden as if it were a secret wherever restic wrote it, in the names of files too: with the user `photos`, a folder `photos` was shown as `***`, could not be opened or restored from the page, and made the restore test fail. The backups themselves are whole.
- **An Uptime Kuma push monitor as a plan's health check showed a failed backup as a good one**: it takes any call as a sign that all is well, unless the address says otherwise. It is now told `status=up` or `status=down`, with the reason, and nothing at the start. The same happened with an address that has something after a `?`, such as healthchecks.io's `?create=1`: `/fail` was added after it, where it counts for nothing. The two reference tables are in [health check pings](docs/reference/integrations.md#health-check-pings).
- A health check is now told of a backup that failed before it began, one cancelled, and one that ended with warnings, each with its reason among the lines of the log.
- A plan being written, or a repository being imported, was lost when any operation started or ended meanwhile: the page drew itself again from the start. What is being written now stays, and so does an open menu; what changed under a dialog or a side panel is drawn when it closes.
- On a phone, a recovery code of the second factor could not be typed: the field of the code opens the keyboard with digits only, and recovery codes have letters. **Use a recovery code**, under the field, turns it to one for them, at the login and wherever a code is asked.
- With four eyes on, closing the dialog of a request that waited for another admin hid the wait and the place to type a new one-time code: approved, it never ran, and nothing said so. The box that waits now moves to the foot of the page, and stays until it is over.
- A password refused for its length was told "At least {min} characters", without the number, at the first setup and wherever a password is changed. It now says between how many characters. A new password left empty keeps the current one for the main account, as its help said and did not do: a new username alone can be saved.
- What the retention would do to the snapshots there now, in the plan's editor, struck out some that restic keeps: the oldest one while a count is not used up, and those at the edge of **Keep everything within**, which counts by the calendar. It now says what restic does, compared with it on eight policies.
- A schedule such as `*/45 * * * *` was described as "every 45 minutes", but cron runs it at minute 0 and at minute 45. Only the steps that divide the hour or the day are now shown so; the others stay a cron expression.
- The error of a server that does not answer or is refused was written twice, once without the system's words, or with `{address}` in place of the address.
- Answers that came late were shown in the wrong place: the snapshots of one repository under the name of another chosen meanwhile, a part of the settings under the next one, the next runs of a schedule already changed.
- The menus of the page close with Escape, move with the arrow keys, and are no longer covered by a message.
- The notice that snapshots wait to be deleted showed over their own list, in **Settings → Safeguards**, and not in **General**.
- The login page's link to HTTPS led to the dashboard, not to the page asked for.
- When the retention of a plan's own repository failed, the copies to the other storages were not made. They are now made all the same, and the operation still ends as failed.
- A hook that wrote a line of more than 64 KiB to its error output had that output closed, and could fail for it. The line is now skipped, and said in the log. What a hook writes to its error output is logged as it comes, not all at the end.
- When restic wrote on its two outputs at the same moment, a line could be read cut, and what it said was lost: a backup's figures, an entry of a folder.
- With a server that has more than one address (IPv6 and IPv4) of which the first does not answer, the test of a REST storage, a certificate or a host key asked of it, single sign-on, Vault and the audit's syslog server spent their whole time on that one, while restic and rclone reached it. They now try the next address after 0.3 seconds, as those do.
- **Get it from the server**, for an SFTP storage's host key, said only that the server cannot be reached. It now says whether it does not answer, refuses the connection, its name is not known, or what answers there is not an SSH server.
- The audit sent to a syslog server could stop for good, without a word: a server that took the connection and never finished the TLS handshake held it for ever. A server that was restarted lost the next line, uncounted, and so did a full queue. Now the log says when the server cannot be reached and when it is back, and the lines lost are counted, but for one that leaves at the very moment the server stops ([what syslog can and cannot tell](docs/reference/integrations.md#audit-to-syslog)).
- The USB disks offered for a storage held the system's own disk, when it is encrypted or on LVM, and a disk of that kind was shown without the folder it is mounted at.
- An update with a package or with the script gave `/srv/quickrest`, `/srv/quickrest/restore` and `/srv/quickrest/repositories` mode 0700 again, whatever the admin had set: a group that could read what is restored no longer could. Their modes are now set only when they are made.
- An update of the package turned on again a service that an admin had turned off, when `CONFIG_DIR` is not the default folder.
- The `.rpm` left some empty folders of QuickRest's behind when it was removed.
- An update of the package turned on again the watch for updates asked from the page (`quickrest-update.path`), when an admin had turned it off. It now stays as it was left.
- Where QuickRest's repository is turned off (`enabled=0`, `Enabled: no`), the page no longer offers to update from it.
- An email with a long subject, or to many addresses, had header lines longer than the standard allows, which some servers refuse or cut; and a server that answers that it forwards the mail (251) was taken as refusing it.
- A file downloaded from a backup lost the accents and the spaces of its name: it now keeps them, where the browser can. One with a name of more than 100 characters lost its end too, and with it what kind of file it is (`.pdf`): the name now stays whole.
- `install.sh` interrupted halfway (Ctrl+C) could leave the new files it had put beside the old ones. It now takes them away.
- A person named `.` or `..` could be added and then neither changed nor removed. Such names are refused.
- Settings sent through the API or the configuration file without `max_concurrent` allowed one heavy operation at a time, where the reference says 4.
- Every update of the Arch package said "directory permissions differ on /usr/share/licenses/quickrest/engine/", and `pacman -Qkk quickrest` found the folder changed: the package gave that folder a mode with a bit too many. It now gives it 755, as every other folder.
- A copy of the repository's file left beside it, under a name that apt or dnf does not read (such as `.bak` or `.rpmsave`), made the page take the install for one from the package repository.
- The recovery kit printed from the dark theme came out in light text, hardly seen on paper, in the middle of the page, and its list of storages was cut after a screen's height. A sheet printed from the page is now black on white whatever the theme, starts at the top of the paper, and has every line.
- The test of a storage reached through rclone, at a server whose packets were dropped on the way, waited a minute and then said only "Rclone took too long". It now gives up after 20 seconds, and the error says why it could not connect, with the address tried: the server does not answer, refuses the connection, or its name is not known. The red dot's message says it too. The guide has [the three cases](docs/guide/storages.md#test-it-the-green-dot).
- The test of a REST storage at an `http://` address, at a server whose packets were dropped on the way, waited 90 seconds, then said only that the test took too long; over `https://` it gave up after 10 seconds with the same words. It now gives up after 20 seconds, as for the storages reached through rclone, and says the same three things with the address tried. So does **Get it from the server**, for a storage's certificate.
- An SFTP storage refused a private key pasted in **key pem** as it is, on its lines. rclone reads the key on one line, each line break written `\n`, and nothing put it that way. QuickRest now does it when it saves the key, from the page, the API or the configuration file (where it can be the file `ssh-keygen` wrote); a key already on one line is kept as it is. The guide says [how to give the key](docs/guide/storages.md#sftp-signing-in-with-a-key).
- A JSON credential pasted as it is, on its lines, was refused, a secret having to go on one line: a Google service account's key (**service account credentials** of Google Drive and Google Cloud Storage), a Box app's `config.json` (**config credentials**), an OAuth **token**. QuickRest now puts the JSON on one line when it saves it, from the page, the API or the configuration file, dropping only the spaces and line breaks between its parts.
- After a storage was saved, its side panel still counted as holding changes: Escape, its close button or another page asked whether to discard what was already saved. It now asks only about what is typed after the save.
- Escape on a side panel holding changes showed the question whether to discard them, and the same key press closed it at once: the panel stayed, and the changes could not be discarded with Escape. The question now stays until it is answered.
- An FTP storage without a password, such as an anonymous server, failed its test with "Rclone failed.": rclone reads the password of FTP as obscured even when there is none, and an empty one cannot be read. QuickRest now gives rclone the empty password, obscured, and for the user `anonymous` the one FTP programs send there, `anonymous@`, since some servers refuse an empty one.
- A secret with a line break in it was refused as if it were too long ("Not a valid secret (at most 16384 characters)"). It is now told to go on one line (`secret_multiline` in the API), wherever it is given: a storage, a plan's own key, the email password, a copy or a recovery bundle brought in. The message of an email password not taken showed `{limit}` instead of its limit.

## [0.3.9] - 2026-12-17

### Added

- The operations in Activity, a plan's runs and its snapshots show a page at a time, of 25, 50 or 100 rows (the choice is kept in the browser), with how many there are in all. Before, the operations grew at every "Load more", only the latest 50 runs of a plan could be seen, and the snapshots were all in one table. The page and the snapshots chosen stay when an operation starts or ends meanwhile.
- The package repository [packages.drsprojects.app](https://packages.drsprojects.app) has QuickRest for `dnf` (Fedora 44 and 45) and `pacman` (Arch Linux) too, besides `apt`, all signed with the same key. It is still experimental. The install page says [how to add it](docs/getting-started/install.md#package-repository-apt-dnf-pacman), and **How to update** in the page gives the command of an install from it.
- API: `GET /api/v1/operations` filters by `kind` and `status`, and with `meta=1` says how many there are; `GET /api/v1/calendar/past` gives the runs made between two times. Without `meta` the answer is what it was.

### Changed

- In Activity the filters look at the whole history, not only at the operations loaded, and **Export CSV** saves all those they let through.
- The documentation is read on [docs.drsprojects.app/quickrest](https://docs.drsprojects.app/quickrest/). `anto294.github.io/quickrest` keeps the copy of each release and of main as an archive, each page naming the new one as canonical; its top leads every page to the same page there, so the addresses given out before keep working. The install script points there too.
- The count of pulls of the container image, the README's badge, is kept on the branch `badges` by its own daily workflow and read from there, no longer from GitHub Pages.

### Fixed

- The calendar left empty the days of the past older than the latest 500 operations, as if nothing had run: with a backup every hour, all but about the last three weeks. It now reads the month it shows, and says so when it cannot.
- `install.sh --uninstall --purge` removed the program and kept the settings and the data, without saying that `--purge` was not done. Two options together are now refused, and nothing changes: `--purge` alone removes everything.
- `get.sh` with a release before 0.3.1, where `gh` is installed with no login, said only that the provenance does not verify. It still installs nothing, and now says why and what to do.
- The plan's editor warned of too many folders on a REST server also for a repository that already works there, behind a proxy that takes some of them away: now it is silent where a repository answers.
- The guide says how to stay on an older release with the APT repository (`apt-mark hold`): without it the next `apt upgrade` brings the newer one back.

## [0.3.8] - 2026-12-16

### Added

- A plan on a REST server warns when its repository's address would be more than two folders deep, the most restic's own REST server takes: in the editor while the folder is written, on the plan's page, and in the details of a failed backup. Before, the page only said "There is no repository at this address".

### Changed

- The APT repository moved to [packages.drsprojects.app](https://packages.drsprojects.app), shared with other applications of the same author; it is experimental, and the install script is the recommended way. **The one at `anto294.github.io/quickrest` is closed:** an install from it gets no update until [the new one is added](docs/getting-started/install.md#apt-repository-debian-and-ubuntu). It has another key, keeps the latest release only, and looks for new ones once a day.
- The install script, `get.sh`, is the recommended way to install and to update, on any distribution with systemd. The install page says how to go from a package to the script and keep the settings and the data.
- `get.sh` checks the signed build provenance with the release's own provenance file, so `gh` needs no login, and for the release's tag and workflow only. Where it cannot check, it says so.
- `get.sh` does nothing when the latest release is already installed, instead of restarting the service and stopping a running backup; naming a release installs it again. It says before the download what would stop the install (a package, no systemd), shows how far the download is, and takes a version without its `v`.
- The install script puts the command `quickrest` in `/usr/local/bin`, and leaves `install.sh` in `/opt/quickrest/libexec` to remove QuickRest without the tarball. It says from which version to which it updated, and the machine's address as well as its name.
- `CONTRIBUTING.md` says how every change is validated, a small one too and whoever makes it; `AGENTS.md` says the same to AI assistants. CI also looks at the page on a phone and a desktop, in Chrome and in WebKit (the engine of Safari).

### Fixed

- `get.sh` refused to install where `gh` was too old to check a provenance (Debian 13's is) or had no login, and said that the provenance did not verify.
- A package removed and installed again (`apt remove`, then `apt install`; the same with `.rpm` and Arch), or installed after the script, left the service off without a word, so no backup ran. Now it starts again if it was on before, and says so when it stays off.
- An update with the install script that failed halfway, for a full disk or a build that does not run on the machine, left the service stopped: now the old version goes on running.
- The install script said "Updated and started" of a version that ended at once: now it looks whether the service stays up, and says how to go back.
- An update with the install script turned on again a service that an admin had turned off.
- `get.sh` failed where `/tmp` does not let programs run, and when GitHub's API had answered too many questions from the same network.
- A first start after another one, before the machine was restarted, could print the setup code of the one before.
- The address printed at the first start had no name on a machine without the command `hostname` (Arch).
- The dates under a plan's chart "Added by each backup" ran into each other with few backups on a phone.

## [0.3.7] - 2026-12-15

### Fixed

- The beating dot of a running operation no longer jumps every few seconds: a row drawn again on each status started its beat from the first frame; every endless animation now keeps to the page's clock.
- On a phone a notice keeps its text inside its box, even with a long setting or path in it (the line that opens a restore over files was cut off); the dry run's button stays inside its field, and a snapshot's files no longer end with two lines.

## [0.3.6] - 2026-12-14

### Added

- Each release carries its signed build provenance as a file too, `quickrest-vX.Y.Z.intoto.jsonl`: `gh attestation verify --bundle` checks a download with it, without asking GitHub for the provenance.
- A governance page in the documentation: who decides, the roles, who has access to what, how access would be given to someone else and how the project's one secret is kept.

### Changed

- `SECURITY.md` says how soon the maintainer aims to answer a vulnerability report: within 7 days.

### Fixed

- Listing a path a snapshot does not hold answered with an empty list, as a folder with nothing in it does, and so did listing a file. `GET /api/v1/repos/{repo}/ls` now answers 404 `path_missing` for the first and 400 `path_not_folder` for the second.
- The dashboard counted its days back 24 hours at a time. Looked at in the first hour of the day after the clocks go forward, the day of the change was missing from the squares and from the sizes, with its backups; in the last hour of the day the clocks go back, the oldest day was. The days are now counted on the calendar.
- An operation waiting for its repository held one of its storage's places meanwhile. A backup queued behind a long prune or console command on its own repository kept a place for as long as that ran, so on a storage with two places (the default for all but a local folder) the backups of the other plans waited too. A place and a repository are now taken together, when both are free; neither is held while the other is waited for.
- `SECURITY.md` called the releases reproducible. The engine is; the Rust binary gives the same bytes when built twice on one machine, but a rebuild of 0.3.5 elsewhere with the same compiler did not give the published ones. The text now says so.

## [0.3.5] - 2026-12-14

### Security

- **A state or a recovery kit brought in did not have its secrets checked as the page checks each one it is sent.** A storage's secret holds, among others, an SFTP private key; a value of more than one line became more than one line of `rclone.conf`, so an edited export or recovery kit could put a line there that the page never offers — `ssh = …`, which rclone runs as a program — and a storage test then ran it as root. It needed an admin (the import and the recovery need the password, and a second admin with four eyes on), or a gateway taken over, which the design holds should not reach root. Every secret brought in whole is now checked as the page checks one it is sent (printable, within its limit; an rclone storage's within rclone's), the addresses must be ones the page takes, and a value of more than one line is left out of `rclone.conf` even from a vault filled before this, with the file written without it and the fact logged. Found in a review.

### Fixed

- The documentation site showed a version at its top, and in its list of versions, as soon as its tag was pushed: before the release was built and published, and even when its build failed. The site now asks GitHub which releases are published, as the APT repository does: a tag alone, a draft and a pre-release get no copy of the documentation.

## [0.3.4] - 2026-12-13

### Added

- A restore has three destinations, in one dialog: **a new folder** as before (a name is now proposed, so nothing must be typed), **a folder you choose** (browsed or typed, made if it is not there), and **where the files were**. The last two write over existing files and are closed until root names the folders allowed in `RESTORE_INPLACE_ROOTS` (unset by default; `RESTORE_ROOTS` still means new folders only). A choice that is closed is shown with the exact line to add to `/etc/quickrest/env`.
- For the files already there: **keep them** (only what is missing is written), **replace the older**, **replace the changed** (the content is compared), or **roll back**: the folders chosen become what they were in the backup, and what the backup does not hold is deleted, as with a snapshot of a filesystem. A rollback never deletes what the plan leaves out of its backups (exclusions, cache folders, files over the size limit, other filesystems), wherever it starts: an exclusion over several folders such as `**/.local/share/Trash` holds for a rollback of `.local/share` too. A folder made since the backup that holds such files is left whole, and named in the preview and in the operation. A rollback is refused when what the plan leaves out cannot be told (an exclusion that starts with `!`, or the folder itself left out).
- A **preview** before anything is written over files: how many files would be added, replaced, deleted and left alone, the first by name, the data to write and the free space (`POST /api/v1/repos/{repo}/restore/preview`). The page offers the restore only after it, and not when it would not fit.
- A restore over files asks for the **password again** (and a second admin with four eyes on), is audited with where it writes, **backs the plan up first** unless unticked so that it can be undone, and holds the plan's backups until it ends. In place, only paths the plan still backs up.
- **Put back**, beside each file and folder in Browse and in Find: back where it was in one step. For a single file, the current one is kept beside it as `name.before-restore-<date>`.
- Into a folder, what is chosen lands **by its name** (`folder/invoices`), not under its whole path (`folder/srv/documents/invoices`); **Keep the whole path** brings the old layout back, and the API keeps it by default (`full_paths`).
- A plan can run a program **before and after a restore in place** (`restore_before`, `restore_after` in its hooks), for example to stop a service and start it again.
- Settings, System shows `RESTORE_INPLACE_ROOTS`; the start names a folder of it that the service cannot write (the packaged service keeps `/etc`, `/usr` and `/boot` read-only), and a restore there is refused before it starts.

### Changed

- The README's screenshots are in the dark theme, and its first lines say who QuickRest is meant for: everyone, from a single server to a company.
- Where only single sign-on logs in, `POST /api/v1/login` answers `local_login_off` before it looks at the password, as Basic authentication already did: until now it checked the password first and said so only when it was right, which told a guess from the password and made the server hash passwords for anyone.
- Notifications name the program **QuickRest**, as the page does, and once: the title of ntfy, Gotify and the JSON webhook was `quickrest` (a filter on that title must follow), and a Slack, Discord or Telegram message started with `quickrest: QuickRest: …`; with a name of the install set, an email's subject held the name twice. A message is now `QuickRest: [name] what happened`; the text of ntfy, Gotify and the JSON webhook is unchanged. The same name is on the page shown over plain HTTP, on the app installed from the browser, and beside a new second factor in the authenticator app (one already set up keeps its label and works as before).

### Fixed

- A hook installed with mode 0755, as the guide says, lost its execute permission at the next start of the service (the files of the configuration folder are closed to other users, and the owner's permission went with the others'): the plan then failed with an unknown hook. Only the group's and others' permissions are removed now.
- Updating the `.deb` from 0.3.2 or older printed `dpkg: warning: unable to delete old directory '/etc/quickrest': Directory not empty`. Nothing was wrong or lost: the package no longer held the folder of the settings, only left it in place. The folder is the package's again.
- A **restore test that failed** was never notified, nor a retention run (the delayed deletions the scheduler makes): only backups, prunes, checks, restores and maintenance were. A weekly restore test that found a file different from its source, or a repository that no longer opens, said so only on the page. Both are now notified like the others, and told when they end well with **Every operation**.
- A run missed while the machine was **suspended** (a laptop, a workstation that sleeps), or while its clock was far behind (a board without a clock, before the network sets it), was not made when it woke: only the last ten minutes were caught up, and **Make up a missed run** looked at a start of QuickRest only. It is now made when the machine wakes, once, within a day, as after a stop. And a clock set **back** by more than ten minutes (a clock that was ahead at boot) stopped every schedule until the clock reached the time it had before: the schedules now follow the clock from the minute it shows.
- The night daylight saving time ends, a schedule inside the hour that happens twice ran **twice** (a backup at 02:30, at each 02:30), while the calendar and the next runs showed it once. It now runs the first time only.
- Two runs of the same operation asked at the same instant (two clicks in two tabs, a schedule and a click) could both be queued: the look for one already queued and its own place in the queue were not one step. The second is now told of the first, as when it comes a moment later.
- Two errors were shown as their code: a folder name that cannot hold a repository (`repo_path_invalid`), now with what a name may hold, and an answer of restic that cannot be read (`restic_bad_output`).

### Security

- Backups from btrfs snapshots of a folder that belongs to someone who is not root (a home): its owner could put a folder of their own in place of `.quickrest-snapshots`, with links named as the next snapshots, and root then took the snapshot inside the folder a link pointed to and backed that folder up in place of the snapshot. The files of a folder only root could read went into the backup of the owner's folder, where whoever may restore that plan reads them. It needs a local account that owns a folder backed up from snapshots on btrfs, on the same filesystem as the folder aimed at, and a restore of that plan; found in a review, not known to have been used. `.quickrest-snapshots` is now used only if it is root's own folder with mode 0700 (never a link, never a folder somebody put there: the backup stops and says so), and what restic's namespace binds (a snapshot, a subvolume read as it is, a mount inside the folder) must be the very folder that was made, by its device and inode. ZFS was not concerned for its own snapshots (`.zfs` is the filesystem's).

## [0.3.3] - 2026-12-13

### Added

- SFTP storages keep their server's host key themselves. In the storage's form, **Get it from the server** shows the fingerprint of the key the server presents, to compare with the server's own (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`) before trusting it; a line of a `known_hosts` or `.pub` file can be pasted instead. The key is saved with the storage (rclone's `host_keys` option), so the copies of the configuration, the recovery kit and the configuration as code carry it: a new install reaches its SFTP servers with nothing written by hand, where before every SFTP storage failed after a recovery until `known_hosts` was written again as root. A storage without a key of its own is still checked against `known_hosts`, as before. `POST /api/v1/host-keys` does the same for the API.
- The test of an SFTP storage says what is wrong in the page's own words: the server's host key is not trusted yet, the server shows another key than the one kept, or the server refused the login. Before, all three were "Rclone failed".
- The README shows the page: the dashboard, a plan, adding a storage, the schedule and the retention of a new plan, the files of a snapshot to restore, and the list of plans on a phone, all of a demonstration install. The documentation site shows them too, each release its own, served by the site itself (`packaging/docs-site.py` copies the pictures a page shows).
- Bring a configuration back: **Keep the schedules paused** brings every plan back with its schedule off (`paused: true` for the API), for a recovery trial on a second machine while the first still backs up, or to check the new machine's folders before anything runs. Off as before: the schedules start again at once.
- A plan that dumps a MySQL or MariaDB database can dump the scheduled events too (**Scheduled events too**, `events: true`): they were left out of every dump. Off unless turned on, since the database user then needs the `EVENT` privilege.

### Changed

- The `.deb` no longer asks, at an update, whether to keep `/etc/quickrest/env` or take the package's: the file is written at the first install and is yours from then on, as with the other packages. Before, every release that changed the sample made `apt upgrade` ask everyone who had edited the file, and left an `env.dpkg-dist` on unattended updates. The sample of the installed version is in `/usr/share/quickrest/env.example`.
- QuickRest is no longer described as pre-alpha under heavy development: it is a work in progress, usable with reservations, that comes with no warranty (the README, SECURITY.md, the install guide, the roadmap). The advice stays: keep another backup made by other means, and do not expose it to a network you do not trust.
- The name is written QuickRest, as in the page, in the README's title and in the documentation site (its titles, beside its logo, at the foot of each page). The command, the package, the service and the addresses stay `quickrest`.
- The README's badges look as in the author's other projects: the release and the downloads in the same colour, the pulls with Docker's logo, the platform, CI and CodeQL, the stars last.
- A new install refuses plain HTTP: the env file of the packages and the compose file now set `FORCE_HTTPS=true`, so `http://` on the port gets a page that moves the browser to `https://` and no login or API call is taken over it. An existing install keeps its own env file and is not changed: add `FORCE_HTTPS=true` to `/etc/quickrest/env` (or to the container's environment) and restart to get the same. Behind a reverse proxy that speaks plain HTTP to QuickRest, the proxy must send `X-Forwarded-Proto: https` (Caddy and Traefik do by themselves).
- A restore into a folder name that is not one (a path, `..`, an empty name) is refused when it is asked (400 `restore_name_invalid`), no longer queued to fail when it runs.
- The restic console refuses a command with a word that is not a text (400 `argument_not_allowed`): such words were left out and the rest was run.
- `quickrest config check` refuses, as the service does, a file with a secret written in it that others may read: before, the check passed and the reload then refused the file.
- The install guide names the files of the current release, and a test keeps it so at each release.
- rclone's `pin_host_key` (trust the first key an SFTP server shows) is no longer offered among the advanced options, and is never written for rclone; it had no effect before. A storage saved with it is kept, without it.
- SFTP storages no longer show a *Certificate* part: SSH has none.
- Documented: what `FOUR_EYES=false` leaves as the page chose, and that a file named with a control character is downloaded with its folder.

### Fixed

- The test of a REST storage passed with a wrong username or password: nothing asked the server for a login until the first backup failed. The server's refusal (401) now fails the test, whether the storage is marked append-only or not.
- A REST storage marked append-only on a server that does delete was reported as "cannot tell" instead of "not append-only": restic's rest-server answers 200, not 404, to the deletion of a file that is not there, and only 404 was read as a server that deletes.
- The APT repository stayed one release behind after a release was published, until the next change of the documentation: GitHub Pages does not serve a deployment made by a run whose ref is a tag, though the run ends well. A release now starts the workflow again on main, and each deployment is read back from the site: one that is not served fails the run.
- The subject of an email named the program twice ("QuickRest: QuickRest: test notification").

## [0.3.2] - 2026-12-13

### Added

- Documentation, written out in full and sorted by what you want to do: Getting started (concepts, install, first steps), Guide (storages, plans, schedules and retention, databases and snapshots and hooks, restore, monitoring), Administration (people and sign-in, safeguards, keys and recovery, network and HTTPS, configuration as code, updates, troubleshooting) and Reference (every environment variable, the command line, every API route with the role it needs, metrics and webhooks and hooks, files and paths, every limit and default). Five variables the README never named are documented: `WEBUI_HOST`, `BACKUP_HOST`, `CACHE_DIR`, `RESTIC_HOME`, `WEBUI_RESET_2FA`.
- The documentation site keeps one copy per release, as it was published (`/v0.3.1/` and the others), and `dev/` for main; its top shows the latest release. Each page has the sections at its side, its own headings at the other, a version picker, a note on the development and older versions, and the date it last changed; `versions.html` lists them all. Still no script.
- The count of pulls of the container image, which GitHub shows only on the package's page, is read there once a day by the Pages workflow (`packaging/pulls-badge.py`) and served as `badges/pulls.json` for the README's badge: no service but shields.io reads it.
- A Sponsor button on the repository page and a *Support the project* section in the README, both to Buy Me a Coffee.
- End-to-end test of single sign-on against a real provider: CI starts Keycloak (pinned to its digest) with a realm of three people, and the page signs in through it. An admin of the provider's admins group gets the admin role, a viewer is refused a change by the core, and someone no rule names signs in at the provider but is refused by QuickRest.

### Changed

- QuickRest is described as what it is: secure backups with restic and rclone, run from a web UI, an HTTP API and a command line (the README, the packages, the image, the service). The README is shorter and leads to the documentation; the development commands moved to CONTRIBUTING.md.
- The APT instructions use the suite `noble` everywhere: the packages hold static binaries, so it serves Debian and its derivatives as well as Ubuntu. The README's way, the machine's own codename, found no suite on Debian.
- The README's badges show the latest release, the downloads, the pulls of the container image, the stars and the OpenSSF Scorecard, besides CI, the license and the status.
- The documents of `docs/` moved into folders by category (`docs/guide/storages.md`, `docs/admin/config-as-code.md`, `docs/internals/decisions.md`…); `docs/site.json` lists the site's pages and sections.

### Fixed

- Backups from btrfs snapshots left out the subvolumes inside the backed-up folder when that folder was itself a subvolume, as `/home` is on most distributions (`@home`): their files were not in the backup, and the backup still said it went well. btrfs-progs writes the paths of the subvolumes below the one asked about from there (`vms`), and the others from the filesystem's top (`data/vms`); QuickRest read them all from the top, so it found none. The subvolumes inside a folder are now found by their IDs, at any depth, and each one's path is asked of btrfs (`inspect-internal subvolid-resolve`, always from the top). Tried end to end on Debian 13 with btrfs-progs 6.14 and ZFS 2.3: a subvolume inside the folder, `@home` mounted with a subvolume inside another, and ZFS with a dataset inside; a file changed during the backup is stored as it was at the snapshot, and the snapshots of a run cut by a crash are removed at the next.
- The engine's build is reproducible from any commit of QuickRest: Go stamped the commit of the checkout around restic's sources into the binary, so the same engine came out different at each commit, and nobody could rebuild a release's engine byte for byte from another one. It and its folder are also 0755 whatever the umask: under a umask of 002 (Debian's for users with a group of their own) they came out group-writable, and the core refused the engine. CI now fails if the engine carries version control information.

## [0.3.1] - 2026-12-13

### Added

- CONTRIBUTING.md: how to propose a change and what it must meet (security first, tests with the code, the style of the Rust and of the page, docs in the same pull request).
- Documentation site on GitHub Pages, next to the APT repository: the README, the documents of `docs/`, the security policy and the changes, one page each, rendered by GitHub as on the repository, with no script at all. Rebuilt with each release and each change of the documentation on main.
- End-to-end test of the page (`e2e/`, CI job "End-to-end"): a QuickRest of its own with the real engine, driven in Chrome as a newcomer would in basic mode: log in, a local storage, a plan with the global key set in its Where step, a backup now, the snapshot restored into a new folder and its file read on disk.

### Changed

- New plan: the name comes first in What, before where the files come from. The plan in one sentence opens the summary instead of standing above every step, where it read mostly defaults not chosen yet; the editor of a saved plan keeps it above its tabs.
- The source: the core's API, the engine and the gateway, each a file of 4,500 to 6,400 lines, are folders with a file for each area (routes of snapshots, storages, plans…; backups, snapshots, upkeep; login, people, single sign-on, four eyes). Nothing changes in what they do.
- Dates and times are handled by jiff instead of chrono, which is no longer maintained (RUSTSEC-2026-0543 is no longer ignored by the audits). Every use goes through one module; schedules keep their meaning, a local time skipped by daylight saving time still never runs and one that happens twice runs at the earlier.
- Plans, What: what is backed up is one list, as text, one folder or file per line; "Choose in the folders" opens the tree in a dialog and writes the same list, and a line under it says what was left out inside. The tree, the chips of what is backed up and left out, and the same list as text no longer show the same thing three times.
- Plans, Maintenance: each task is one line, its schedule in words with what it does each time ("· the structure only", "· at most 50 GiB each"); its picker, how much a check reads and the most a prune rewrites open with Change, and open by themselves on a problem.
- On a phone: the plans of the dashboard and the operations of Activity are two lines each (the name and its state, then the last runs or the plan and when; why an operation failed on a third), where they were a card of five or six lines; a plan's Find a file is its icon, so its buttons stay on one row; a maintenance task's Change goes under its text; the foot of a new plan's steps is one line.
- Basic mode shows less in a plan's editor: a key of the plan's own, the rarer filters (ignoring case, files larger than, one filesystem), running missed backups and resuming interrupted ones go to advanced mode, and the switch of filesystem snapshots is left out where this install cannot take one. As for every option basic mode hides, one set to other than its default still shows. The low priority, the recovery point objective and the copies to other storages stay in basic mode.

### Fixed

- Dashboard, storages: the pace a storage grows at, and the day it is full, are read from the last 14 days only, once 7 of them are measured, as the median of the slopes between every two days (Theil-Sen). They were read from the first and the last day measured, so the first uploads of a plan, or a repack, made a storage that grows little "grow 36 TiB a month". Until then the row says there are too few days for a pace.
- New plan, basic mode: on an install without a global encryption key the plan could not be saved, and nothing said why: the key's choice is hidden in basic mode, and going back to the step with the problem wiped the message. The Where step now says the key is missing, with a button that sets it there without losing the plan written (or the plan gets a key of its own), and a plan that cannot be saved keeps the core's message in every mode.
- Gateway: it stops itself within two seconds once the core that started it is gone. A core killed with SIGKILL left the gateway running, holding the web page's port, so the next start could not listen.

### Security

- A path or a storage's location with a C1 control character (U+0080 to U+009F) is refused, as one with a C0 control character already was: in a log read in a terminal, U+009B starts an escape sequence. Found by the new fuzz targets.
- HTTP Basic credentials without the ":" between name and password are refused as malformed (RFC 7617), instead of being read as a name with an empty password.
- Fuzz targets (cargo-fuzz) for the parsers of untrusted text: the ID tokens of single sign-on, the restic console's commands, the configuration-as-code YAML, cron expressions, paths and the encrypted rclone.conf. Each checks what must never pass (a forged token accepted, a console flag that starts a program, a path that climbs out of its roots), and CI runs each for a minute on every change.

## [0.3.0] - 2026-12-12

### Added

- Plans, What: a dry run of the plan being written. A click counts what a backup would take, the files and their size folder by folder, less what the filters leave out, and tells the folders that are not there and what cannot be read. It is counted by the engine with the scanner and the filters of restic itself (`quickrest-engine scan`), without a repository and without reading a file; nothing is saved. An admin's, one at a time, at the lowest priority, stopped after a minute (the count is then shown as "at least").
- Plans, Import a repository: a restic repository that is already in a storage (made by restic itself, by another program, or by a QuickRest that is gone) becomes a plan. The page opens it with its password and says what it holds before anything is saved; the new plan is filled with the folders and filters of its newest snapshot, and the password becomes the plan's own key. The snapshots that were there are left alone by the plan's retention; an admin can make them the plan's on its page, with the password again.
- Pinned snapshots, on a plan's page: a pinned snapshot is never removed by the retention, in the plan's repository and in its copies, and is not deleted by hand until it is unpinned (the one before an upgrade, the last of a year). Whoever may run the plan's operations pins; unpinning is for an admin and asks for the password again. The mark is a tag in the repository, so it outlives this install; the retention's preview counts the pinned ones as kept. Not on a storage that refuses deletions, nor with `PROTECT_SNAPSHOTS`.
- Plans, When: low priority. The backup of such a plan (restic, the retention after it, the copies to its replicas, and the rclone restic starts) runs at the lowest niceness, so it gives way to the other programs for the processors and, where the disk's scheduler looks at priorities, for the disks: it takes longer on a busy machine and slows nothing down. Checks, prunes and restores run as usual.
- Plans, What: what is often left out, a click each (caches, downloaded packages such as `node_modules`, trash folders, temporary files, desktop system files). A click adds its patterns to the filters, another takes them away, so the list stays the one thing the backup follows.
- Notifications to Telegram: Settings, Notifications takes the token of a bot and the chat it writes to (a person, a group, a channel, a topic of a group). The text is sent plain, a failure sounds and a success does not; an address that names no chat is refused at the save.
- `WEBUI_TRUSTED_PROXIES`: the reverse proxies in front of QuickRest. For a request that comes from one, the client's address is taken from its `X-Forwarded-For` (the last address that is not a trusted proxy's), so `WEBUI_ALLOW`, the limit of wrong logins and the audit are about each person; until now they all saw the proxy, and a proxy on the same machine made every client an allowed one. Unset, the header is ignored as before. The compose file says how to publish the port on one address only.
- The dashboard shows the space used over the days: a line for each storage measured and, when there are several, their sum, dashed; it starts the day before the first measure, and each day's values are in a tooltip.
- Delayed deletions, in Settings, Safeguards (or `DELETE_DELAY_HOURS`), off by default: snapshots chosen for deletion, and those a plan's retention would remove, wait the delay set (a day to 30 days) before restic forgets them. A notification says how many will go and when; the plan's list of snapshots marks them, and anyone who may run operations keeps them with one click (a snapshot kept is never removed by the retention). The scheduler deletes them once due; the console deletes no snapshot while deletions wait. Shortening the delay asks for the password (and an approval, with four eyes on). Asking, keeping and the deletion itself go to the audit.
- Four-eyes approval, in Settings, Safeguards (or `FOUR_EYES=true`): every protected operation (keys, the recovery kit, QuickRest's own state, deleting snapshots, maintenance, the console's writes, a retention that keeps less, people, tokens, single sign-on, updates) waits until another admin approves it, in the new Approvals page. Who asks may say why; the approver sees exactly what will be sent (secrets masked) and approves with their own password; the request then runs once, within an hour, exactly as approved, and the page sends it again by itself. The admins are notified, the request, the decision and the run go to the audit, and the core's audit line names the approver. It needs two admins, never leaves one, and turning it off needs an approval too; `FOUR_EYES=false` turns it off when no second admin is left.
- Single sign-on with OpenID Connect (Keycloak, Authentik, Authelia, Entra ID, Okta, Google…), set in Settings, Sign-in and tokens or by the `OIDC_` variables: people log in at the provider, and rules give roles to its groups or to one person, by username (or subject) or by an email the provider checked; someone no rule names is refused. The authorization code flow with PKCE, a state bound to the browser and a nonce; the ID token's signature (RSA, ECDSA or EdDSA, never "none" nor a shared secret), issuer, audience and time are checked. A protected operation asks a person of the provider to sign in there again, in a window of its own. Passwords can be turned off once someone has logged in through the provider (`WEBUI_LOCAL_LOGIN=true` turns them back on). The settings are checked with the provider before saving, logins and changes go to the audit, and changing the rules ends the provider's sessions.
- API tokens, in Settings, Sign-in and tokens: for a script, a CI job or a monitoring system, sent as `Authorization: Bearer qrt_…`. Each has roles of its own, can be kept to some plans (it then reaches only their backup, retention, snapshots and operations), and ends after 30, 90 or 365 days, or never. It is shown once; only its hash is kept. A token never shows or changes a key and never changes people or tokens; making and revoking one asks for the admin's password, and both are audited, as is everything a token does (as `token:<name>`).
- People and roles: an admin adds people in Settings, People, each with a password and a second factor of their own, and roles: viewer (sees plans, storages, operations, logs, the dashboard and the report, never a secret nor a backup's files), operator (also runs backups, checks, tests and maintenance, and cancels them), restorer (also browses, downloads and restores the backups' files, always into a new folder) and admin (everything). The core checks the roles of every request against each route, and a route not listed is for admins only. The page shows only what one's roles allow; Settings, My account changes one's own password and second factor. Changing or removing a person ends their sessions, and the admin can remove the second factor of someone who lost their phone. Adding, changing and removing people asks for the admin's password again; logins, those changes and every refusal by role go to the audit.
- Storages: a USB disk (or any disk plugged in when needed), picked from the disks plugged in and found by its filesystem's UUID. Plugging it in backs up the plans that write to it, on it or as a copy, and a notification says when it can be unplugged (the backups done, the writes flushed, the disk unmounted). The system mounts it, through a line of /etc/fstab the page gives (automount, unmounted after a minute idle, nosuid, nodev, noexec); QuickRest reads the disks from sysfs and udev only. While it is away, its scheduled runs are not queued, a copy to it waits for the next plug, a run asked for is refused, and a plan saved meanwhile gets its repository when the disk comes. Its free space is remembered from when it was last mounted.
- Configuration as code (`CONFIG_AS_CODE`): plans, storages and settings from a YAML file kept in git and deployed with Ansible or any other tool, applied at start and at each `systemctl reload quickrest` (SIGHUP), through the same checks and saves as the page. The file is reviewed whole first and nothing of it is applied if anything is wrong; plans and storages are named, never numbered; secrets come from systemd credentials or files of their own; `mode: exclusive` removes the plans and storages it does not name (their backups stay). What it names shows a From file badge and is read-only in the page. `quickrest config check FILE` prints what a file would change and fails on a problem (Ansible's `validate:`), `quickrest config export` and Settings, Configuration, Download as YAML give the configuration in force as such a file, without secrets. docs/config-as-code.md has an example and an Ansible role.
- Secrets at rest can be sealed (`SECRETS_KEY`): secrets.json, the copies of the state and rclone.conf, with a key kept elsewhere: the machine's TPM2 through a systemd credential (`systemd-creds`), a file of its own such as a Docker or Kubernetes secret (`file:/path`), or HashiCorp Vault's or OpenBao's transit engine (`vault`, with a token file or an AppRole). A copy of the disk or of the configuration folder then holds no readable secret. Plain files are sealed at the next start, a change of method wraps the same key again, and `none` unseals them. Settings, Keys and recovery shows whether they are sealed and the steps of each method.
- Plans, When: a recovery point objective (the most data one accepts to lose, from 1 hour to 1 week): a plan whose last good backup is older than it is out of its objective, shown on its page, in the list of plans and on the dashboard, and notified once when it goes out and once when it is back (checked every 5 minutes).
- Report: how each plan kept its objective over the last 7 to 365 days (the time within it, how many times it went out, the longest gap between two good backups), with its backups, restore tests, checks, copies (how many, off this machine, append-only), retention and encryption. For an audit: it prints alone (or saves as PDF from the print dialog), and exports to CSV and JSON; `GET /api/v1/report?days=` gives the same JSON to a script.
- Storages, Protection: a REST server or an rclone storage can be marked append-only (a REST server started with `--append-only`, a bucket with Object Lock or a key that cannot delete), so that whoever takes this machine or its passwords cannot delete the backups. QuickRest then never forgets nor prunes there: the backups go on, each retention is left to the storage's own maintenance, the prune is not scheduled, and forgetting by hand, pruning and the console's writing commands are refused. The test of a REST server checks that it refuses deletions as marked, and says so when it does unmarked.
- Plans, Repositories: the maintenance of a repository on an append-only storage, with a login that may delete typed for it and never kept: the plan's retention and a prune, through a second REST server without `--append-only` (its address kept with the storage) or an rclone storage's credentials typed again. It asks for QuickRest's password too, and the audit notes it, never the login.
- Plans, What: back up a database (PostgreSQL, MySQL, MariaDB) from its dump, on this machine or in a Docker or Podman container: one database or every one, with its own login or as a user the database lets in (postgres). The dump streams into restic as one file of the snapshot (`postgresql-<name>.sql`), and a dump that fails leaves no snapshot. The password is kept encrypted with the other secrets, and comes back with the recovery bundle.
- Plans, What: back up from a snapshot of the filesystem (ZFS, btrfs). Just before restic, the folders' datasets or subvolumes are snapshotted (the datasets of a pool at the same moment; the btrfs subvolumes inside a folder each with a snapshot of their own, a read-only one read as it is) and restic reads them at the folders' own paths, in a mount namespace of its own: databases and disk images are saved as they were at one moment, the next backup still reads only what changed, and a restore puts the files where they were. The snapshots are removed after, and those of a run cut by a crash before the next one. Offered when `BACKUP_ROOTS` holds ZFS or btrfs; a folder on another filesystem is refused when the plan is saved.
- Storages, Certificate: a REST server, or a server reached through rclone (WebDAV, an S3 of one's own), can be trusted with a certificate of its own (self-signed, or signed by an authority of one's own), besides the public authorities. It is pasted, imported from a file (PEM or DER), or taken from the server and trusted once its SHA-256 fingerprint is compared; each shows its name, who signed it and until when it is valid. Only certificates are kept, never a key. The storage's test of a REST server at https now makes a TLS handshake, and says when its certificate is not trusted.
- Storages, Wake-on-LAN: a machine that sleeps (a NAS, a backup server) is woken before each operation that uses it (a plan's own storage, the one it reads its files from, each of its replicas'), and QuickRest waits until it answers on its port (a REST server, SFTP, FTP, SMB, WebDAV), or for a set time when it cannot tell; not again for 10 minutes once awake.
- A summary of the week where the notifications go, on Mondays at 08:00 unless Settings, Notifications says otherwise (every day, or never): how many backups ran and went well, and each plan that needs a look (its last backup failed, it is late, it never backed up), sent as urgent when one does.
- `AUDIT_SYSLOG`: every line of the audit also goes to a syslog server, for a SIEM, in the format of RFC 5424, over UDP, TCP or TLS (`tls://host:6514`, the server's certificate checked). Set in `/etc/quickrest/env`, never from the page.
- Dashboard: each storage that can tell its room (a local folder, an rclone storage whose backend gives its total and free space) shows what is free and, at the pace it grows, in how many days it is full; under 30 days it is an alert. An rclone storage is asked (`rclone about`) after a measure of a repository on it, at most every 6 hours.
- Plans, Maintenance: a prune can rewrite at most a number of GiB each time (restic's `--max-repack-size`); what is left waits for the next prune, so a large cleanup or a change of pack size is spread over several nights instead of locking the repository for a day.
- Storages, Limits: the upload and download limits can hold only between two times of day (for example 08:00 to 23:00, full speed at night). A storage reached through rclone follows them while it runs, so a long backup slows down and speeds up on time; on the others a run keeps what holds when it starts. The download of a plan that backs up a folder of a storage follows the same window. Also there: how many connections restic opens at once to the storage (restic's own is 2 for a local folder, 5 for the others), more for a distant cloud storage.

### Changed

- A review of every card and panel: texts that stand alone start with a capital (Restic console, Not tested yet, Missed), a plan's maintenance is a row per task, out of its objective shows in amber, its state shows by its name only once the page is scrolled, what each backup added is drawn in bytes, a step still to do is an empty ring, tags are as tall as badges, card links read as card buttons, the editor's key is a named field, the retention's counts sit in two even rows, and the panel's buttons stay at its foot.
- On a phone: the page's name has the top bar's first row with search and the bell, its buttons a row under it; a card's help goes under its title; a value of two lines (a plan and where it goes, a size and what compression saved) stays together; a row's box to choose it sits on its first line; tabs and the settings' parts scroll without a bar, faded, the one chosen in sight; the calendar's entries are bars of their color; facts keep room for their values; the report keeps its plans' names in sight when it scrolls sideways (also on a computer).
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
- Settings: a menu of pills on top, its sections (this install, access, protection) parted by a short line, a row that scrolls on a phone; each part says in one line what it holds, and what a group holds (tables, buttons, folded parts, switches) lines up with its rows. Notifications have a part of their own, in the page rather than a side panel, as one centred column with the email server and its port on one line; single sign-on and the API tokens are in Sign-in and tokens; four-eyes approval and delayed deletions in Safeguards; configuration as code with QuickRest's own configuration (copies, a file, bringing it back). What each role may do folds under the people. Bringing a configuration back says why it is offered only on an empty install, and what to use instead.
- Dashboard: for an admin, the steps that make the backups safe (the global key, the recovery kit, notifications, a restore test, one's second factor, and in advanced mode the secrets sealed), each with a button and ticked once done; it goes once all are, and set aside it comes back only when another step is left. The plans not tested lately are tested in one click from the status.
- New plan, and the editor of a plan: what it will do in one sentence ("Every day at 03:00: back up /data to NAS, keep 7 daily · 4 weekly."), written again at each change. The retention of a saved plan shows what it would do to the snapshots the plan has: a square each, those it would remove struck out.
- Plans: a tag shows only its plans, the list can group by tag, the plans shown can all be chosen at once, and the chosen ones tested.
- Keyboard: g and a letter open a page (d, p, s, a, r, c), / searches, r backs up the plan shown, n starts a new plan, ? lists them. The search finds each setting too, and opens it lit up in its part.
- A form of the page itself (the notifications, a new plan) asks before its changes not saved are lost. When QuickRest answers no more, a band says since when and counts down to the next try. The bell keeps the messages of the page and the operations ended, to read again; a screen reader hears an operation end, and starts on the title of a new page.
- Rows can be compact (My account, for this browser); on a phone the rows of a table show as cards. The top bar stays in sight while the page scrolls, with the state of the plan shown.

### Fixed

- An error of restic (a wrong password, a repository that is not there) is shown as its message: asked for JSON, restic writes its last error as an object, and the page showed that line as it was.
- Leaving a page while it still read from the server (the report, a plan) no longer lets it write its title, its buttons and its content into the page that came after: one page is drawn at a time, each in a box of its own. An address that is not valid (`#/plans/%`) shows "not found" instead of an empty page.
- Secrets sealed with Vault's transit engine: a start no longer writes secrets.json again and says the sealing changed when it did not. Vault wraps the key to a different text each time; it is now taken only when the version of the transit key changed.
- Storages on a disk: a backup disk mounted under `/var` (`/var/mnt/backup`, where image-based systems keep `/mnt`) is offered and found plugged in; only the system's own places (`/`, `/boot`, `/efi`, `/usr`, `/var` and its log, lib, tmp, cache, spool and home) mark a disk as the system's. A folder inside the place where the disk is mounted is refused when the storage is saved, with that place named: it could never be found mounted.
- A plan of a database in a Podman container says at once when this install cannot run it: `podman exec` enters the container's namespaces, which the packaged service's sandbox forbids, and every such backup failed with podman's own error. The plan editor now says why when Podman is chosen, the plan is not saved, and the README names the other way, under "Databases in containers".
- Four-eyes approval counts the admins who can log in: with single sign-on alone (passwords off), the main account and the people with a password no longer count, so four eyes cannot be turned on, nor an admin removed, when nobody else could approve. A single sign-on rule counts one admin for a username or an email, two for a group.
- A program QuickRest runs is no longer cut or left waiting when it says a lot: what a database's dump, restic, rclone, zfs or btrfs write is read to its end, and only the part shown is kept. A dump with many warnings (over 16 KiB) was ended by a closed pipe and the backup failed with "exited with a signal"; an rclone or zfs answer over its limit waited until its time ran out.
- Backing up from a snapshot (ZFS, btrfs) is offered only where the install can do it: the packaged service's sandbox forbids the mount namespace restic needs (and hides `/dev/zfs`), so the option was shown and the first backup failed. The plan editor now shows it turned off with what is missing, saving such a plan is refused with the same words, and the README gives the drop-in that allows it.
- `METRICS_TOKEN` works: the core never gave it to the gateway, which checks it, so `/metrics` refused every scraper's token. A test now fails when the gateway reads a variable it is not given.
- A password with an accent or another character outside ASCII now confirms a protected operation (showing a key, the recovery kit, people, tokens): the page sent it as it was in a header, which carries ASCII only, and the answer was always that the password was needed.
- A day nothing ran in "Last 14 days", and an empty place in a plan's last runs, now have a thin line around them: on the card they were almost invisible (about 1.2:1), so a day missed did not show.
- Dialogs: the body under the title scrolls alone, never the whole dialog as well (a switch inside stretched it; a title of two lines on a phone pushed it); on a phone a dialog's list (found files, a snapshot's files and its changes) grows instead of scrolling in its own box, a snapshot's files are lines rather than cards, and its path no longer reads "/ / tmp". A long path in a dialog's text wraps instead of running out of it; the alerts' panel no longer runs past the screen's left edge.
- Contrast in the light theme, in the dialogs and panels too: errors, warnings, banners, the log's failed lines, a danger's buttons and the fields' examples now read at 4.5:1 or more.
- On a phone, the side menu now dims the page behind it, and a tap there closes it (the dimming was never shown); the calendar's days are tall enough for three bars and the count of the rest.
- Contrast: in the light theme, the words of states and badges (On time, Failing, Success…) and the providers' initials now read on their tint at 4.5:1 or more; in the dark theme, the alerts' count and a failed run's name in the calendar are dark on their bright amber and red, no longer white.
- On a phone, a long path in the settings, the search and Find a file dialogs no longer made the page wider than the screen; the side panel (a plan's editor) no longer starts off the screen's edge nor runs under the browser's bar; New plan no longer opens scrolled down to its first step.
- The log in Activity shows the time of each line again (it read "Invalid Date"), and exporting it as CSV works.
- A storage named in a link (from the dashboard or a plan's page) is shown and ringed on the Storages page, instead of the list alone; another page starts at its top rather than where the last one was scrolled.
- Waiting for an operation that had already ended could wait forever: a stop of the service with several operations running could hang until systemd killed it, and cancelling an operation just as it ended could leave the request unanswered. The end of an operation is now kept for whoever waits later.
- The restic console's first line is shorter and wraps, instead of running out of the pane.
- The login goes on to the page asked for (a link to a plan, to a part of the settings) instead of the dashboard, also through single sign-on and when the session ended; only a page of this site is followed.
- A plan whose backup was still running when its next run was due (a long first backup, a backup resumed after a stop) is no longer shown late once that backup succeeds.

### Security

- Single sign-on: the provider's signing keys are read again after an hour. A key the provider withdrew (one that leaked) stayed trusted for as long as QuickRest ran, since keys were read again only for a key ID not known.
- A sealed document (the configuration in a repository, a state file brought in) is opened only when its scrypt cost is 128 MiB or less: the cost is written in the document, and one from a storage someone else writes to could ask the core for a gigabyte at each try. A notification's answer is read up to 64 KiB, not whatever the server sends.
- A folder of `RESTORE_ROOTS` or `REPO_ROOTS`, or one above it, that someone other than root can change is named at the start, in the log and in Settings, System: root writes there, so whoever owns it could turn a restore into a file written anywhere.
- Passwords are hashed with scrypt at N 2^17 (128 MiB, the least OWASP asks), up from 2^14. The cost is kept next to each hash, and an account's hash is made again at the new cost by its next right login: nothing to do. An older build cannot check the new hashes.
- Wrong one-time codes are counted for the account, not only for the address: after 5 sent with the right password (at the login, for a protected operation, when turning the second factor off), the account's six-digit codes are refused for 15 minutes, then twice as long each time up to a day, and the audit log says so. Someone with the password could otherwise guess codes from a new address every few tries. A recovery code is still accepted.
- A log line is always one line: a line break or a control character in a text is written as its escape. An admin saving a single sign-on address with a line break in it, or a provider sending one in a group's name or in its error, could add an audit line nobody wrote. The address of the provider and of the return are also refused when they hold such a character.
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
- Settings, Backup and restore: QuickRest's own state (every plan, storage, setting and key) is copied every night into its folder, the newest 14 kept; a copy is made before every import or restore (the newest 5 kept), and a manual one can be made at any time (kept until removed); these two also hold the history. When copies are made and how many are kept is one line, changed in a dialog. A copy can be restored, with or without its history. The whole state can be exported to a file sealed with a passphrase and imported here or on another install (Move to another install). The login and the TLS certificate are never in them. Bringing a configuration back from a repository moved to this tab.
- Plans: a check can read a percentage of the data of your choice (above 0, at most 100); the core refuses a percentage or a slice that makes no sense.
- Finished operations can be removed from the history (Activity, several at once, or from an operation's details); queued or running ones never. Each removal is in the audit log.
- Find a lost file: type a part of its name (or a pattern such as `*.pdf`) and every version the plan's backups hold is listed, one per change, with the backups that keep it; download it, or restore it into a new folder. From the dashboard, a plan's page and the search.
- Search everything with Ctrl+K (⌘K) or the search button: pages, plans, storages and the common actions (back up a plan now, find a file, new plan, add a storage).
- Settings, System: what needs a look first (or that all is in place), then the versions of QuickRest, restic and rclone, the host, time zone and uptime, whether it runs as root, the size of the history, and the space of each filesystem QuickRest writes to, with what each holds (QuickRest's data, local repositories, restores) and its folders one per line.
- Files: a plan's page says how many files its last backup held, and a running backup or restore says which file it is at of how many ("File 100 of 20,000", with ≈ while the total is the last backup's).
- A new plan can start from a template: home folders, server settings, services and apps, Docker volumes, each with its folders (those `BACKUP_ROOTS` allows), filters, schedule and retention; a template whose folders are not allowed says which it needs.
- Plans, several at once: tick plans in the list to back them up, pause or resume them together; filter the list by tag, and a plan's tags show on its row.
- docs/storages.md: how fit each kind of storage is for backups, from A (made for it) to D (not advised), with why, and which kinds were tried end to end with QuickRest. The open protocols (S3, SFTP, FTP, SMB, WebDAV) show a plain icon instead of a monogram.
- Activity, Log: show one source only, the audit of every change first, and export what is shown to CSV.
- Export to CSV: the plans (state, what, where, schedule, retention, last and next run, size, last restore test) and the operations of Activity. A cell a spreadsheet would run as a formula is written as text.
- What changed between two snapshots: a "Changes" link on each snapshot compares it with the one before, and any two can be compared; the files added, changed and removed, the bytes, and each path, a file to download.
- New releases: once a day QuickRest asks GitHub for the latest release and the page says when a newer one is out, with how to update this kind of install (`UPDATE_CHECK=false` turns it off). With `UPDATE_FROM_UI=true` in `/etc/quickrest/env`, an install from the APT repository updates from the page (Settings, General), after the password is asked again.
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

[Unreleased]: https://github.com/anto294/quickrest/compare/v0.3.12...HEAD
[0.3.12]: https://github.com/anto294/quickrest/compare/v0.3.11...v0.3.12
[0.3.11]: https://github.com/anto294/quickrest/compare/v0.3.10...v0.3.11
[0.3.10]: https://github.com/anto294/quickrest/compare/v0.3.9...v0.3.10
[0.3.9]: https://github.com/anto294/quickrest/compare/v0.3.8...v0.3.9
[0.3.8]: https://github.com/anto294/quickrest/compare/v0.3.7...v0.3.8
[0.3.7]: https://github.com/anto294/quickrest/compare/v0.3.6...v0.3.7
[0.3.6]: https://github.com/anto294/quickrest/compare/v0.3.5...v0.3.6
[0.3.5]: https://github.com/anto294/quickrest/compare/v0.3.4...v0.3.5
[0.3.4]: https://github.com/anto294/quickrest/compare/v0.3.3...v0.3.4
[0.3.3]: https://github.com/anto294/quickrest/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/anto294/quickrest/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/anto294/quickrest/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/anto294/quickrest/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/anto294/quickrest/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/anto294/quickrest/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/anto294/quickrest/releases/tag/v0.1.0
