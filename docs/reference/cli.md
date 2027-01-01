# Command line

QuickRest is one binary: the same `quickrest` program runs the service and answers commands on
the machine. The commands look, back up, find, restore and maintain, and manage plans and
storages: one at a time, or from a file of [configuration as code](../admin/config-as-code.md).
People, keys and the rest are managed in the page or through the [HTTP API](api.md).

```bash
sudo quickrest status                 # how it goes, and what needs a look
sudo quickrest backup Documents       # back up a plan now, and wait for the end
sudo quickrest --help                 # every command; quickrest COMMAND --help says more
```

In a container: `docker exec quickrest quickrest status`.

`quickrest` alone, without a command, is the service itself, and systemd or the container starts it. Typed
where it runs already, it says so and lists the commands: two never run on
[the same configuration](../admin/troubleshooting.md#a-second-quickrest).

## Commands

The commands ask the service that runs on the machine, so they need it running, and root.
`PLAN` is the name of a plan, or its ID (`quickrest plans` lists both).

### Look

| Command | Does |
|---|---|
| `quickrest status` | each plan's last and next backup, what runs now, what needs a look |
| `quickrest plans`, `quickrest storages` | the plans and the storages, with their IDs |
| `quickrest containers` | the [containers](../guide/plans.md#containers) of this machine, what each keeps, the plans that back it up, and what the plans made for some of them leave out |
| `quickrest operations [PLAN]` | what ran and what runs, newest first (`--limit N`, 20 unless set) |
| `quickrest log ID` | one operation: how it went, and its log. With `PLAN` in the place of `ID`, the newest one of that plan and of its repositories |
| `quickrest log ID --full` | its [extended log](#the-log-of-an-operation): each program that was started and how it ended, each new try, what was waited for |
| `quickrest log` | the service's log: its last lines (`--lines N`, 50 unless set), those of one part of it (`--source restic`), and with `--follow` those that come |
| `quickrest calendar [PLAN]` | what is scheduled in the next days (`--days N`, 7 unless set, at most 62) |
| `quickrest report` | the [report](../guide/monitoring.md#compliance-report): how each plan kept its objective, with its backups, restore tests, checks and copies (`--days N`, 30 unless set, at most 365) |
| `quickrest explain QR-3003` | what an error means and what to do about it, by [its code](errors.md). It asks nothing of the service, and needs no root |
| `quickrest system` | versions, time zone, the room left on the disks, and what is missing |
| `quickrest health` | whether QuickRest answers, both of its parts: the exit code is 0, or 1 when one does not. It says nothing of the backups |

### Back up

| Command | Does |
|---|---|
| `quickrest backup PLAN` | backs up a plan now |
| `quickrest dry-run PLAN [FIELD=VALUE...]` | counts what a backup would hold, without reading a file or saving anything |
| `quickrest cancel ID` | stops an operation that is queued or runs |
| `quickrest pause PLAN` | stops a plan's schedule, until `quickrest resume`. What runs now goes on, and `quickrest backup` still backs the plan up |
| `quickrest resume PLAN` | lets the schedule of a paused plan run again, and says when it does |

`pause` and `resume` do nothing, and exit with 0, for a plan that is paused already or was not. A
plan that the configuration as code names is paused in the file (`enabled: false`).

`dry-run` counts for a minute at most. With [fields](#plans-and-storages) written after the plan,
it counts as if the plan had them, to try a folder or an exclusion before it is saved:

```bash
sudo quickrest dry-run Documents excludes+='*.iso'
```

It takes those that change what a backup holds: `paths`, `excludes`, `iexcludes`, `exclude_caches`,
`exclude_larger_than`, `one_file_system`. The exit code is 3 when a folder is not there or is a
link, when something cannot be read, and when the count was cut.

### Find and restore

| Command | Does |
|---|---|
| `quickrest snapshots PLAN` | the snapshots of a plan, newest first |
| `quickrest ls PLAN [PATH]` | a folder of a snapshot |
| `quickrest find PLAN NAME` | a file by a part of its name, or a pattern in quotes (`'*.pdf'`), in every snapshot |
| `quickrest diff PLAN [FROM [TO]]` | what changed between two snapshots; unless they are given, the newest of the plan and the one before it |
| `quickrest cat PLAN PATH` | a file of a snapshot as it is, or a folder as an archive (tar, or `--zip`), to standard output |
| `quickrest restore PLAN PATH...` | restores files or folders into a new folder; with `--preview`, says what it would write and writes nothing |
| `quickrest pin PLAN SNAPSHOT` | keeps a snapshot whatever the retention says, here and in the copies |

### Maintain

| Command | Does |
|---|---|
| `quickrest test PLAN` | reaches a plan's repository, and opens it with its key; with `--create` it makes it, new and empty, when there is none there |
| `quickrest test-storage STORAGE` | reaches a storage (its name or ID) |
| `quickrest check PLAN` | checks the repository, and a part of its data |
| `quickrest verify PLAN` | tests a restore: a few files read back and compared |
| `quickrest size PLAN` | measures what the repository takes on its storage |
| `quickrest retention PLAN` | forgets the snapshots the plan's retention does not keep |
| `quickrest deletions` | the snapshots that wait to be deleted, when the page sets a delay before a deletion |
| `quickrest keep ID...` | keeps snapshots that wait to be deleted, by the ID `quickrest deletions` shows; `--all` keeps every one |
| `quickrest prune PLAN` | frees the space of forgotten snapshots |
| `quickrest unlock PLAN` | removes the locks that a run that did not end left in the repository |
| `quickrest delete-operations ID...` | takes operations that ended out of the history, with `--yes` |
| `quickrest check-update` | asks for the latest release now |

### Plans and storages

| Command | Does |
|---|---|
| `quickrest plan PLAN`, `quickrest storage STORAGE` | shows its fields, a `FIELD=VALUE` a line; with `--all` also those that are as in a new one. Of the secrets, only the names |
| `quickrest plan PLAN --command`, `--yaml` | the plan to be made again, here or on another machine: the command that does it, or a file of [configuration as code](../admin/config-as-code.md). Its secrets are not in it, and which it has is said on the standard error |
| `quickrest add-storage NAME FIELD=VALUE...` | makes a storage, and tests it. With `--sign-in` or `--access FILE` it [signs in](#sign-in-to-a-cloud-drive) to a service that wants a browser |
| `quickrest add-plan NAME FIELD=VALUE...` | makes a plan, and its repository |
| `quickrest change-plan PLAN FIELD=VALUE...`, `quickrest change-storage STORAGE FIELD=VALUE...` | changes the fields written, and nothing else. `quickrest change-storage STORAGE --sign-in` signs in again |
| `quickrest use-copy PLAN STORAGE` | lets the copy of a plan on that storage take the place of its repository, when [the storage of that one is lost](../admin/troubleshooting.md#a-storage-that-is-lost). The repository of before stays as a copy, or with `--no-copy` is left out of the plan. Nothing is deleted |
| `quickrest allow [FOLDER...]` | lets QuickRest use [one more folder of this machine](#allow-a-folder); without one, says which it may use |
| `quickrest folders STORAGE [PATH]` | the folders in a storage, and whether one is a repository |
| `quickrest repository STORAGE PATH` | looks at a repository that is there already, made by restic or by another install, and says the command that makes a plan of it |
| `quickrest delete-plan PLAN`, `quickrest delete-storage STORAGE` | says what would go and what would stay, and does it only with `--yes`. The backups stay |

```bash
sudo quickrest add-storage "Backup disk" location=/srv/backup
sudo quickrest add-plan Documents paths=/srv/documents
sudo quickrest change-plan Documents schedule="0 4 * * *" paths+=/srv/scans
sudo quickrest delete-plan Documents
```

- **A new plan is as the page proposes it**, but for what is written: every night at three; 7
  daily, 4 weekly and 12 monthly snapshots kept; its repository pruned and a restore tested every
  week, and checked every month. It goes on the storage there is when there is only one, in a
  folder named after the plan; where that has to be in
  [a bucket or a share](../guide/storages.md#buckets-and-shares-the-first-folder), in the one that the
  other plans use, or the only one there is: else `path=my-bucket/documents` says which. The
  [global key](../getting-started/concepts.md#keys) must be set.
- **The fields** have the names of the page's documents, as in the
  [configuration as code](../admin/config-as-code.md#the-file): `quickrest plan PLAN --all` shows
  them. One badly written is refused, with the one it may be.
- **Containers** are named as `quickrest containers` lists them: `containers=docker:wiki`, or
  `containers='docker:cloud/*'` for a whole project. The folders they keep now are taken into `paths`,
  unless the command writes `paths` itself, and what was not taken is said, with the command that
  plans the dump of a database. Named again, they give what they keep since.
- **A list** (`paths`, `containers`, `excludes`, `iexcludes`, `tags`, `replicas`) is written once for each of its
  own: `paths=/a paths=/b`. `FIELD+=VALUE` adds one to those there are, `FIELD-=VALUE` takes one
  away, and `FIELD=` empties it.
- **`storage`** and **`source`** take the name of a storage, or its ID. A copy in `replicas` is
  `STORAGE`, or `STORAGE:FOLDER` for a folder not named as the plan's.
- **Yes or no** is written `yes` or `no`; a schedule is a cron expression, in quotes.
- **A storage** is a folder of this machine (`location=/folder`), a REST server
  (`location=https://...`) or one of rclone's kinds (`kind=sftp`), whose options have rclone's
  names: `options.host=nas.example.com`. A new one starts with the options that the page starts it with, so
  that [what a prune deletes](../guide/storages.md#what-a-prune-deletes) is gone.
- Each one saved is tested, as in the page: what cannot be used is said, and the exit code is 3; so
  it is for a plan with a folder that is not there, or that is a link, of which a backup would have the link alone.
- **A folder taken out of a plan** is said too, with what becomes of the backups that have it:
  [they go in time](../guide/schedules-and-retention.md#retention), as the retention removes them.

**A secret is never written on the line of a command**: every user of the machine can read that
line while the command runs, and the shell keeps it. It is refused there, also in an address
(`https://user:password@...`), and is taken from a file or from another program:

```bash
sudo quickrest add-storage Cloud kind=b2 options.account=0012ab secrets.key=@/root/b2-key
systemd-ask-password | sudo quickrest change-storage Cloud secrets.key=@-
```

`ca_cert` may be taken from a file too. The password of a plan's database is `db_password`, the
address of its health check `healthcheck_url`. `secrets.key=` removes one; a file with nothing in
it, or a program that gave nothing, is refused, so that no secret is lost for it.

**An SFTP server** is trusted by its key. `options.host_keys` takes what `ssh-keyscan` prints:

```bash
ssh-keyscan nas.example.com > nas.keys
ssh-keygen -lf nas.keys
sudo quickrest add-storage NAS kind=sftp options.host=nas.example.com options.user=backup \
    options.host_keys=@nas.keys secrets.pass=@/root/nas-password
```

Before the last command, compare the fingerprints that the second one prints with the
[server's own](../guide/storages.md#sftp-the-servers-host-key). For another port, `ssh-keyscan -p 2222`
and `options.port=2222`.

Keeping fewer snapshots than a plan does now asks for [the password](#with-the-password-of-an-admin),
as the page does. A plan or a storage that the file of `CONFIG_AS_CODE` names is changed in that
file. A storage that plans use cannot be deleted.

### Sign in to a cloud drive

Google Drive, OneDrive, Dropbox, Box, pCloud and the [others of their kind](../guide/cloud-drives.md) want a person to
approve in a browser. The browser may be on any computer:

```bash
sudo quickrest add-storage Drive kind=drive --access client_secret.json
sudo quickrest add-storage OneDrive kind=onedrive --sign-in
sudo quickrest add-storage Dropbox kind=dropbox --sign-in
```

The command prints the address of the service's page, and waits. Open it, sign in and approve: the browser ends on an
address that does not open, `http://127.0.0.1:53682/` or `http://localhost:53682/`, as it should be. Copy it whole and
paste it where the command asks for it; it does not show, for it holds a code that is worth your access for some
minutes. Where the browser is on the machine of QuickRest there is nothing to paste.

`--access` is for Google Drive alone: the file of [an access of your own](../guide/cloud-drives.md#1-make-the-access), as
Google gives it. A new storage sees the files that it makes, and nothing else of the Drive
(`options.scope=drive` lets it see the whole). Delete the file once the storage works: it holds a secret.

On OneDrive a new storage sees a folder of its own, and nothing else. To back up what is in your OneDrive, let it see
the whole as you make it: `options.access_scopes='Files.ReadWrite offline_access'`. For the library of a SharePoint give
its ID, `options.drive_id=...`.

When a service takes the sign-in no more, `sudo quickrest change-storage Drive --sign-in` gives it back.

### Allow a folder

Which folders of the machine QuickRest may read and write is root's to say, [in `/etc/quickrest/env`](environment.md#folders-and-roots),
where the page cannot reach. `quickrest allow` adds one to the right line of that file, and leaves the rest as it is:

```bash
sudo quickrest allow --restart /mnt/photos             # for plans to back it up
sudo quickrest allow --restart --storage /mnt/disk     # for a storage to be in it
sudo quickrest allow --restart --in-place /srv/www     # for a restore to write over the files there
sudo quickrest allow --restart --restore /mnt/restore  # for restores to make new folders in it
sudo quickrest allow                                   # which ones it has now
```

- **It holds from the next start** of QuickRest, which `--restart` makes at once: a backup that runs goes on
  after it from where it was. A restore would not, so while one is under way QuickRest is not started again, and
  the command says so.
- **The folder has to be there.** One in `/tmp` is refused: the service has a `/tmp` of its own. So is, where
  QuickRest is to write, one in `/etc`, `/usr` or `/boot`, that systemd keeps read-only for it, and the whole machine.
  One with a space in its name cannot be written in that file: allow the folder it is in.
- **When others could change a folder** where QuickRest writes as root, that is said:
  [why it matters](environment.md#folders-and-roots).
- **To take one away**, take it out of its line in `/etc/quickrest/env`, and restart.
- **In a container** there is no such file: the command says what to add to `compose.yaml`.

### Settings, notifications, copies

| Command | Does |
|---|---|
| `quickrest settings` | shows the settings, a `FIELD=VALUE` a line. Of the secrets, only the names |
| `quickrest change-settings FIELD=VALUE...` | changes the settings written, and nothing else |
| `quickrest test-notification` | sends a test notification where the settings say; when it cannot, says why |
| `quickrest config copies` | the [copies of QuickRest's own state](../admin/keys-and-recovery.md#copies-on-this-machine) on this machine |
| `quickrest config copy` | makes one now: the configuration, the keys and the history |

```bash
sudo quickrest change-settings notify_format=ntfy notify_url=@/root/ntfy-address
sudo quickrest test-notification
sudo quickrest change-settings email_to+=anna@example.com notify_on=always
```

- **The fields** are written as [those of a plan](#plans-and-storages), and have the names of the
  [configuration as code](../admin/config-as-code.md#the-file).
- **`notify_url`** and **`email_password`** are secrets: `@FILE` or `@-`, never on the line of the
  command. The address is the one of [the service](../guide/monitoring.md#notifications); for
  Telegram, `https://api.telegram.org/bot<TOKEN>/sendMessage?chat_id=<CHAT>`.
- **`delete_delay`**, the hours a deletion waits: to make it shorter it asks for
  [the password](#with-the-password-of-an-admin), as the page does.
- A copy holds the keys: it stays in QuickRest's folder, where only root reads it.

### With the password of an admin

What the page asks the password again for, a command asks too, on the terminal:

| Command | Does |
|---|---|
| `quickrest delete-snapshots PLAN SNAPSHOT...` | deletes snapshots; with a delay before a deletion, they wait first |
| `quickrest unpin PLAN SNAPSHOT` | lets the retention remove a pinned snapshot again |
| `quickrest restore PLAN PATH... --in-place` | puts files back where they were, inside [`RESTORE_INPLACE_ROOTS`](../guide/restore.md); `--existing` says what to do with a file that is there (`keep` unless set, `newer`, `replace`, `rollback`), `--backup-first` backs the plan up before, `--without-disk` writes also where [the disk is not mounted](../guide/restore.md#when-the-disk-is-not-mounted). `--preview` asks nothing |
| `quickrest restic PLAN COMMAND...` | a command of restic, as the console of the page takes it; one that only reads asks nothing |
| `quickrest adopt PLAN` | makes the snapshots of an imported repository [the plan's](../guide/restore.md#make-imported-snapshots-the-plans); it names first the folders that would be in no backup any more |
| `quickrest maintain PLAN login.NAME=VALUE...` | the retention and a prune on an [append-only storage](../guide/storages.md#append-only-storages-ransomware-protection), with a login that may delete. `--address URL` names another address of the server for it; `--no-retention` and `--no-prune` leave one of the two out |
| `quickrest key [PLAN]` | shows the global key, or that of a plan's repository |
| `quickrest change-key [PLAN]` | makes the first global key, or with `--yes` changes the one there is; for a plan, gives its repository a key of its own, or with `--global` the global one. A key made here is shown once. For a repository [brought back without its key](../admin/keys-and-recovery.md#bring-a-configuration-back), `--new @FILE` enters it |
| `quickrest recovery-kit FILE` | writes the [recovery kit](../admin/keys-and-recovery.md) in a new file. Once it is away from this machine, `--saved FILE` says so |
| `quickrest config restore NAME` | goes back to a copy of the state (`--history`: with its history) |
| `quickrest config delete-copy NAME` | deletes a copy |
| `quickrest config seal FILE` | writes the whole state in a new file, sealed with a passphrase, for another install; with `--copy NAME`, that of a copy. The passphrase is asked, or taken from `--passphrase @FILE` |
| `quickrest config import FILE` | brings in the state of such a file, with its passphrase as above |
| `quickrest config recover KIT` | after a machine is lost, on a new install: every plan, storage and key again, with the file of the recovery kit; or with a storage that is here and the global key, `quickrest config recover STORAGE FOLDER` (the key is asked, or taken from `--key @FILE`). `--paused` leaves the schedules off. See [Bring a configuration back](../admin/keys-and-recovery.md#bring-a-configuration-back) |
| `quickrest install-update` | installs the newest release, as **Update now** does |

- **Who**: the main account, or the person of `--as NAME`. It counts as theirs: their roles, their
  second factor, the limit of wrong passwords, their name in the audit log. With
  [four eyes](../admin/safeguards.md) on, it waits for another admin, who reads why in `--reason`:
  once they approve it, give the same command again within an hour.
- **In a script**, `--password @FILE` takes the password from a file, `--password @-` from another
  program. A person with a second factor needs `--code` too, so make one without for a script, and
  with no more roles than it needs.
- **In a container** the question needs a terminal: `docker exec -it quickrest quickrest key`. `config recover`
  and `config import` take `-` in the place of their file, for one of the host:
  `docker exec -i quickrest quickrest config recover - < kit.json`.
- Where only single sign-on logs in, there is no password to give: it is done in the page.
- Where there is no account yet there is none either: of these, `config recover` alone goes on, and the
  first setup can come after it.
- A file is written new, readable by its owner alone; one that is there is never written over.

### People and tokens

| Command | Does |
|---|---|
| `quickrest people` | who logs in, with their [roles](../admin/people-and-sign-in.md) |
| `quickrest add-person NAME roles=ROLE,...` | lets a person in; their first password is made here and shown once, or taken from a file with `password=@FILE` |
| `quickrest change-person NAME ...` | changes their `roles`, gives them another password (`--new-password`, or `password=@FILE`), or removes a second factor they lost (`second_factor=no`) |
| `quickrest delete-person NAME` | removes them |
| `quickrest tokens` | the API tokens, without their secrets |
| `quickrest add-token NAME roles=ROLE,...` | makes one, shown once; it ends in 90 days unless `days=N` or `days=never`, and `plans=PLAN` keeps it to a plan |
| `quickrest delete-token TOKEN` | revokes one, by its ID or its name |
| `quickrest approvals` | with four eyes on, the requests that wait |
| `quickrest approve REQUEST`, `quickrest deny REQUEST` | decides one, as another admin than who asked: `--as NAME`; `--note TEXT` says why it is denied |

Looking asks nothing, since root has the files of the accounts anyway. Every change asks for
[the password of an admin](#with-the-password-of-an-admin). With four eyes on, a person's password
is given from a file: one made here would not be the one that was approved. Single sign-on is set in
the page.

### Locked out

| Command | Does |
|---|---|
| `quickrest reset-password` | gives the main account a new password, made here and shown once, or the one of `--password @FILE` |
| `quickrest reset-2fa` | removes the second factor of the main account, for who lost the phone and the recovery codes |

More in [Locked out?](../admin/people-and-sign-in.md#locked-out). They are not for a main account
that `WEBUI_PASSWORD` sets: it is changed there.

### Options of more than one command

| Option | With | Does |
|---|---|---|
| `--json` | every command but `cancel`, `keep` and `cat` | prints the service's own answer, as the [HTTP API](api.md) gives it |
| `--no-wait` | those that start something | queues it and leaves, without waiting for the end |
| `--copy STORAGE` | all of *Find and restore*, and `test`, `check`, `verify`, `size`, `prune`, `unlock` | the plan's copy on that storage (its name or ID), not the plan's own repository |
| `--snapshot ID` | `ls`, `cat`, `restore` | that snapshot; the newest unless set ([when it lacks nothing](#a-restore), for a restore) |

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
in it. `--to` names the folder (a name, or its whole path inside one of `RESTORE_ROOTS`); else
it is `restore-<plan>-<date>-<time>` in the first of them. A folder that exists is refused, so a
command never writes over a file. `--preview` says how much it would write and how much is free
there.

Without `--snapshot` it is the newest one. When the backup that made it
[lacks something that older ones have](../guide/plans.md#when-a-disk-is-not-mounted), a disk or all of
the files, the command stops there and says what is wrong: choose one with `--snapshot ID`, or
`--snapshot latest` for the newest all the same.

### A file to standard output

```bash
sudo quickrest cat Documents /home/anna/report.odt > report.odt
sudo quickrest cat Data /srv/dumps/shop.sql --snapshot 1a2b3c4d | psql shop
sudo quickrest cat Documents /home/anna --zip > anna.zip
```

`cat` writes the bytes and nothing else, without a file on the way. It is refused on a terminal,
where the content of a file could act on it. When the exit code is not 0, what was written is not
the whole of it: a script that reads from a pipe needs `set -o pipefail` to see that.

### The log of an operation

```bash
sudo quickrest log Documents --full
sudo quickrest log 1204 --full --level warning
sudo quickrest log Documents --full --follow
```

`quickrest log` with the number of an operation, or with a plan for the newest one of it, says how it went and
prints its log. With `--full` it is the [extended log](../guide/monitoring.md#the-extended-log), one line for each
step: when, who says it, how much it matters, what. It is whole unless `--lines N` asks for its last ones,
`--source` for those of `quickrest`, `restic`, `rclone` or `hook` alone, `--level` for those that matter as much as
`detail`, `step`, `warning` or `error`, or more. `--follow` goes on with those that come, until the operation ends.
It is kept for 30 days. A plan whose name is a number is named by its ID.

### The service's log

`quickrest log` shows what the page shows in **Activity**, under **Log**: at most the last 2000
lines since the service started, of all its parts. The older ones are in the journal
(`journalctl -u quickrest`), or in the container's log. `--follow` goes on over a restart of the
service, an update for example.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | it failed, was cancelled, interrupted or refused, the service does not answer, or the answer could not be written; the reason is on standard error |
| 2 | the command is not written as it should be: nothing was asked |
| 3 | done, with a warning (files that could not be read, or were restored without their owner, a copy that failed, a storage just set up that does not answer, a folder that is a link, a container that keeps something no plan backs up) |
| 130 | Ctrl+C: the command left, what it started goes on |

In a script that must not go on without a backup, with or without warnings:

```bash
quickrest backup Documents || [ $? -eq 3 ] || exit 1
```

`quickrest status` exits with 0 whenever the service answers, whatever it says: for monitoring,
use [the metrics](integrations.md) or the notifications.

### What a command may not do

The commands have the roles **operator** and **restorer**, decided by the service and not by the
command. Of what an administrator manages they do some things more, one by one: make, change and
delete plans and storages, let a copy take the place of a repository, pause a plan and let it run
again, count what a backup would hold,
change the settings, send a test notification, make a copy of QuickRest's state, look into a
storage and at the containers of the machine, look for an update, clear the history, and apply a file
of configuration as code.

Whatever the page asks the password again for is refused to a command by itself. It is done for a
person who gives their password, and only as far as that person may:
[With the password of an admin](#with-the-password-of-an-admin).

What a command starts, stops, changes or takes out of a backup (`cat`) is in the audit log, with
the user who gave it (with `sudo`, the one who used it) and `the command line` for the address.

## Set up and update

| Command | Run by | Does |
|---|---|---|
| `quickrest config apply [FILE]` | you, as root | has the service apply the configuration as code now, and says what came of it |
| `quickrest config check FILE` | you, as root | checks a file of [configuration as code](../admin/config-as-code.md) and prints what it would change |
| `quickrest config export` | you, as root | prints the configuration in force as such a file, without any secret |
| `quickrest update` | `quickrest-update.service` | installs the newest release from the package repository (apt, dnf or pacman), when the page asked for it ([details](../admin/updates.md#from-the-page)). Typed by hand, it says how this install is updated |
| `quickrest --version` | anyone | prints `quickrest <version>` |
| `quickrest` | systemd or the container, as root | runs the **core**: loads the configuration and secrets, starts the scheduler and the gateway, serves until SIGTERM or SIGINT. Typed where a package or the install script put it, or in a terminal with no `CONFIG_DIR` set and no `/config` folder, it prints the help instead |
| `quickrest gateway` | the core, as `WEBUI_USER` | runs the **gateway** (the port, HTTPS, the login). Started by the core with the environment it needs; not meant to be run by hand |

All but `config apply` do without a service that runs, though `config check` says more with it.
They exit with 0 when they succeeded and 1 otherwise, with the reason on standard error
(`quickrest: …`).

## quickrest config apply [FILE]

```bash
sudo quickrest config apply                    # the file CONFIG_AS_CODE names
sudo quickrest config apply ./new-plans.yaml   # once, where it names none
```

- **Without FILE** the service reads again the file `CONFIG_AS_CODE` names and applies it, as at
  each start and at `systemctl reload quickrest`, which says nothing of how it went. This waits
  for the end, prints each change and says whether the file is in force.
- **With FILE**, where `CONFIG_AS_CODE` names none, that file is applied once: a way to make or
  change plans and storages from a terminal. Nothing in it stays the file's own: the page may
  change it after. Where `CONFIG_AS_CODE` names a file, another one is refused.
- The file is reviewed whole first: one thing wrong, and nothing is applied. It is checked as
  `config check` does (its owner, its mode, every field), and with the secrets and the folders of
  the service too. `{file: /path}` and `{credential: name}` are read by the service.
- Each storage and plan it saves is tested, and its repository made, as when the page saves them.
  One that cannot be used now (a server that is off, a wrong password) stops nothing: it is named,
  with the reason. Once it is solved, `quickrest test PLAN --create` makes the repository.
- The exit code is 0 when all of it is in force at the end, 3 when it is and a test failed, 1
  otherwise. `--json` prints the service's answer: `state` (`applied`, `unchanged`, `refused`,
  `failed`, `missing`), `changes`, `problems` and `failing` (the tests that failed).
- Ctrl+C leaves the service going on with it.

## quickrest config check FILE

```bash
sudo quickrest config check /etc/quickrest/quickrest.yaml
```

- Asks the service that runs, which reviews the file as it does before it applies one: its
  ownership and mode, YAML limits, every field, the folders against `BACKUP_ROOTS`, every secret
  it names (`{file: …}`, `{credential: …}`). A file with a secret written in it that others may
  read is a problem here too (`chmod 600`).
- Prints each change to the configuration in force, one per line, or `FILE: no change`. Of a
  secret it says that it changes, never what it is.
- With no service running, the file is compared with `config.json` in `CONFIG_DIR` (when unset,
  `/var/lib/quickrest` if a configuration is there): secrets are not compared, a line says that
  the folders were not checked, and a `{credential: …}` is a problem, since only the service can
  read it.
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

It reads the configuration from `CONFIG_DIR`, with the service running or not. Run it, as the
other `config` commands, as root or as the user the core runs as.

## systemd

| Command | Does |
|---|---|
| `systemctl restart quickrest` | restart: needed after changing `/etc/quickrest/env`; running backups are interrupted and resumed |
| `systemctl reload quickrest` | sends the core SIGHUP: reads the configuration as code file again; nothing restarts. `quickrest config apply` does the same and says how it went |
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
