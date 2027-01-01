# Snapshots and restore

Browsing what the backups hold, finding a lost file, comparing two backups, downloading and
restoring, testing restores, pinning and deleting snapshots.

Who may do what: everyone sees the list of snapshots; **restorers** (and admins) browse their
files, download and restore (a restore over existing files asks for the password again), and may
stop a restore that they asked for; **operators** pin and keep snapshots, and stop any; deleting and
unpinning are for **admins**, with the password again.

## The list of snapshots

The plan's page, **Snapshots** tab: every snapshot of the plan's repository (and of each copy,
chosen above the list), newest first, with its time, ID, size and what changed:

- **New files**, **Changed files**: compared with the snapshot before.
- **Pinned**: kept by every retention.
- **Before a restore**: made just before a [restore over the files](#safeguards-of-a-restore-over-files), which can be
  undone from it. The retention leaves it for a week.
- **Not made here**: another QuickRest has the same plan, and the retention waits
  ([what to do](../admin/troubleshooting.md#two-machines-with-the-same-plans)).
- **Of another plan**: made by restic alone, by another QuickRest, or by the plan that was on this repository before
  and is no more. It is browsed and restored as the others, and the retention leaves it alone until you
  [make it the plan's](#make-imported-snapshots-the-plans).

QuickRest keeps the list and reads it again after each operation that may change it. What is
changed from outside (another machine, restic by hand) shows within 6 hours, or at once with
**Read again**, which also measures the repository's size again. A line says when the list
was read.

The list shows a page at a time, newest first, of 25, 50 or 100 rows. The snapshots chosen stay
chosen from a page to another, and the bar under the list says how many are not in sight.

Snapshots in the repository that are not the plan's (an imported repository, another
program) are listed with a note: the plan's retention leaves them alone.

## Browse a snapshot

**Browse** opens the snapshot's folders as a tree. From any file or folder:

- **Download** a file, or a folder as a **zip** or **tar** archive: [at once, or prepared
  first](#download-at-once-or-prepared-first). Who downloaded what is in the
  [audit log](monitoring.md#audit-log);
- **Restore** it, alone or with the other entries ticked ([below](#restore));
- **Put back** it where it was, in one step ([below](#put-back-one-file)), where root opened
  the restore over files.

Folders with more than 5,000 entries show the first 5,000.

A file whose name holds a control character (a line break, a tab) cannot be taken alone: download its
folder as an archive, or restore the folder.

**Names that are not UTF-8**, as an old share may have them (`café.txt` written in Latin-1), are backed
up as they are, and shown with `�` in the place of each byte that cannot be read. Such a file or folder
is restored like the others, with its own name; a restore takes every one that is shown with the same
name. It cannot be downloaded alone: restore it, or download the folder that holds it. The
[restore tests](#restore-tests) leave these files out.

### Download: at once, or prepared first

A file goes at once. For a folder, or a file larger than 1 GiB, QuickRest asks how:

| | Good for | How it goes |
|---|---|---|
| **Download now** | what is small, or on a storage nearby | it begins at once and nothing is written on QuickRest's machine. It lasts as long as the storage takes to give it, with the browser open; of a folder there is no size to show. If the connection breaks, or it is left paused for an hour, it begins again |
| **Prepare it** | what is large, or on a storage far away | QuickRest makes the file on its own machine, while you do something else, and tells you when it is ready: in the page, and with **Send a notification too** where the [notifications](monitoring.md#notifications) go. The download then has its size and the time left, and goes on from where it broke off |

A **ZIP** opens everywhere. A **TAR** keeps owners and permissions, and is made sooner: 2.3 GB of small files
took 18 seconds as a tar and 41 as a zip on a test machine, and the zip was less than half as large.
Neither has the pipes and the devices of a folder, and a file with two names (a hard link) is in it twice, as two
files.

What is ready is on the dashboard and on the plan's page, under **Ready to download**, for anyone who may
restore from that plan: its size, who asked for it, when it is deleted, **Download** and **Delete now**. It can
be downloaded as many times as you like. The same one asked for again is there at once, and its time begins
anew.

When the connection breaks, Chrome goes on by itself from where it was. Other browsers do when you try again
from their list of downloads.

You need not wait with the page open. One that cannot be made is [notified](monitoring.md#notifications), and one
that is ready is too, with **Every operation**. One that a restart stops begins again by itself, from its start,
up to three times. One that failed, or whose time was over, is asked for again from its operation in
**Activity**, with **Prepare it again**.

**It is deleted by itself** after 24 hours: **Settings → General → Files prepared for download** has it
from an hour to a week. It goes with its plan too. While QuickRest is stopped, or once it is removed, nothing
deletes it: what is past its time goes at the next start.

What was prepared is on QuickRest's machine as it is, **not encrypted**, unlike the backups. Only root can read
it there, and no backup takes it along; still, press **Delete now** once you have it. It is kept in
[`DOWNLOADS_DIR`](../reference/environment.md#folders-and-roots), on the disk of QuickRest's configuration unless
you say otherwise. One that would leave that disk with less than 512 MiB is refused. They are prepared one at
a time.

## Find a lost file

**Find a file** (on the plan's page, or from the dashboard): type a part of the name, in any
case, or a pattern such as `*.pdf` or `IMG_[0-9]*`; choose the plan. A name that has brackets of its
own (`photo[1].jpg`) is found as it is written too. Every version the backups hold is listed,
newest first, with its size, modification time, and the backups it is in ("in the backups from
… to …"). Download, restore or put back any version.

The search stops early on too many matches or when it takes too long, and says so: type more
of the name.

## Compare two snapshots

Choose two snapshots, then **Compare the two chosen**: the files added, changed (content, or
only type or metadata) and removed between them, and the bytes added. The first 5,000 changes
are listed.

## Restore

Pick what to restore: a whole snapshot, a folder, a file, or several entries ticked (from
Browse or Find). Then choose **where to**:

| Where to | What it does | Open when |
| --- | --- | --- |
| **A new folder** | writes into a folder that does not exist yet: nothing existing is touched. A name is proposed (`restore-<plan>-<date>-<time>`) | `RESTORE_ROOTS` is set (the packages use `/srv/quickrest/restore`) |
| **A folder I choose** | writes into a folder of your choice, made if it is not there | the folder is inside `RESTORE_INPLACE_ROOTS` |
| **Where they were** | puts the files back at the paths they were backed up from | those paths are inside `RESTORE_INPLACE_ROOTS`, and still among the folders the plan backs up |

A new folder is restored at once. Ownership, permissions and times are restored as they were, and so are ACLs,
extended attributes, and links. The owner is a number (the UID, and the GID of the group): on another machine
the same number may be somebody else's, so make its users with the numbers they had, or change the owner
afterwards.

Two things are not put back by the packaged service and by the container, which do not have the permission: device
nodes, and the capabilities of a program (`setcap`). The restore ends with a warning, with all the rest in its place,
and its log says which they are: make them again by hand. Of a socket there is nothing in a backup, since the program
that uses it makes it. Up to 0.3.16 the packaged service could not put back the setuid and setgid bits either: the
folders that a group shares (`chmod g+s`) came back closed to everybody but their owner.

**What `chattr` set is in no backup**, since restic does not keep it: a file made immutable (`+i`), or a folder without
copy-on-write on btrfs (`+C`, as for the disks of virtual machines), comes back without that. Set it again by hand.

**Onto a stick or a share** the files are all there, but a disk with FAT or exFAT, and many shares, cannot keep
owners, permissions and links. The restore ends with a warning, and its log says what is missing. To read the files
that is enough; to put them to use on a machine again, restore them onto ext4 or the like. A file that has two names
(a hard link) is there with one alone: the other is missing, and the restore is said to have failed for it. Up to
0.3.16 any such restore was said to have failed. NFS keeps all of it, and each restore onto a share of NFS had that warning
all the same, up to 0.3.17; so had one onto a machine with SELinux, as Fedora, of what was backed up on one without.

**Nor do such disks tell capital letters from small ones.** Of `Note.txt` and `note.txt` in one folder they keep one: the
restore writes the one over the other. It ends with a warning that names those that are not there, and its log has more
of them: restore them into a folder on another disk. Up to 0.3.17 it was said to be a success.

A file that cannot be written, one made immutable with `chattr +i` for example, stops none of the others, in no
folder of those chosen: the restore ends as failed, says which one it is, and all the rest is in its place.

**A restore ends once the disk has all of it.** A share says that it took a file before its server has written it, and
a stick before it is written at all: that there was no room, or that the disk is broken, comes later. The restore waits
for that, and has failed when a disk lost any of what it was given: some of the files there are then not whole. Free some
room, or look at the disk, and restore them again. Up to 0.3.17 it did not ask, and a restore onto a share that was full
was said to be a success, with files that had nothing in them.

**The environment decides, not the page.** A restore over existing files is closed until root
allows it, folder by folder:

```bash
sudo quickrest allow --restart --in-place /srv/documents /home
```

It writes them in `RESTORE_INPLACE_ROOTS`, in `/etc/quickrest/env`, and starts QuickRest again
([more](../reference/cli.md#allow-a-folder)). A choice that is closed is still shown, with the exact command. In a
container the folders are written in its environment, as the page says, and must be mounted without `:ro` too.

> [!IMPORTANT]
> QuickRest writes a restore as root. Open `RESTORE_INPLACE_ROOTS` only on folders whose
> contents you would let a restorer replace, and prefer folders that only trusted people can
> change: see [what stays closed](#what-stays-closed).

### Without the whole path

Into a folder (new or chosen), what you picked lands **by its name**: restoring
`/srv/documents/invoices` into `/srv/restore/x` gives `/srv/restore/x/invoices`. Turn on
**Keep the whole path** to have `/srv/restore/x/srv/documents/invoices` instead. Entries picked
from different folders always keep their whole path, so that two of the same name cannot mix.

### Files already there

For a folder you choose and for **Where they were**:

| Choice | Existing files | Files the backup does not hold |
| --- | --- | --- |
| **Keep them** | never touched: only what is missing is written | stay |
| **Replace the older** | replaced when the one in the backup is newer | stay |
| **Replace the changed** | replaced when they differ from the backup (the content is compared, not only the date) | stay |
| **Roll back** (only where they were) | replaced when they differ | **deleted** |

With **Keep them** and **Replace the older** what stays is not touched in any way, and so it is with the
folders that are there: they keep their owner, their permissions and their access lists. Up to 0.3.17
they got those that they had in the backup, and one that was closed since was open again. Where a file
or a link stands in the place of a folder of the backup, the restore does not begin, nor does its preview,
and it says where: move that away, or restore into a new folder. A file with more than one name (hard
links), one of which stays as it is here, comes back by its other names as it is in the backup, as a
file of its own. Up to 0.3.17 what stood in the place of a folder was deleted, and the other names got
the content of the one that stayed.

With **Replace the changed** and **Roll back** every file and folder of the backup has the owner and the
permissions that it had then, also those whose content did not change: that puts right a `chown -R` or a
`chmod -R` made by mistake. Up to 0.3.17 the folder itself that was rolled back kept those that it had, and
so did one that `RESTORE_INPLACE_ROOTS` names, whatever was chosen.
A folder with something in it is never taken away to make a file of the backup that had its name: the
restore ends as failed, names it, and all the rest is in its place. Move that folder away and ask again.

A **rollback** makes the chosen folders what they were at the time of the backup, like going
back to a snapshot of a filesystem. It deletes only inside the folders chosen, and never what
the plan leaves out of its backups: files matching its exclusions, cache folders, files over
its size limit, other filesystems when the plan stays on one. That holds wherever the
rollback starts: with the exclusion `**/.local/share/Trash`, a rollback of `.local/share`
leaves its `Trash` alone.

A folder that had nothing in it when the backup was made, or only what the plan leaves out now, cannot be rolled
back by itself: the rollback says so, and deletes nothing. Delete by hand what is in it now, or roll back the
folder above it.

A folder made since the backup is deleted with all it holds, unless it holds something the
plan leaves out: no backup could bring that back, so the folder is **left whole**, with
everything in it. The preview and the operation's details name each folder kept this way;
delete by hand what you no longer want there.

On a share or a stick that does not tell capital letters from small ones, `Photos` and `photos` are
one folder: what was backed up by the one name is put back into the other, which keeps the name that it
has now. Up to 0.3.17 a rollback deleted it after that.

What the plan leaves out is read from the plan as it is today. A file the plan left out when
the snapshot was taken, and backs up now, is deleted like any other the snapshot does not
hold: the backup taken first holds it.

A file that a backup could not read (that backup ended with a warning, and its details name the
file) is not in its snapshot either, and a rollback to it deletes the file. Look for it in the
preview, or choose **Replace the changed**.

When what the plan leaves out cannot be told (an exclusion that starts with `!`, which says
what to include again; or the folder chosen is itself left out of the backups, so no snapshot
holds anything of it), the rollback is refused and says so: choose **Replace the changed**,
or roll back another folder.

### The preview

Before anything is written over files, **Preview** shows what the restore would do: how many
files would be added, replaced, deleted and left as they are, the first 200 by name, the data
to write and the space free there; for a rollback, also the folders it keeps though the
backup does not hold them. Nothing is written by a preview. The restore button
appears only after it, and any change of a choice asks for a new one. When the data is more than
the free space it says so, and asks you to agree before going on: a file with holes, as the thin
disk of a virtual machine, comes back with them and takes less than its size.

A preview of a very large restore may stop after 90 seconds: it then says its numbers are
partial, and asks you to agree before going on. A new folder can be previewed too.

### When the disk is not mounted

A restore whose files go on a disk or a share that is not mounted is refused, with what is missing and
where: the files would be written on the disk under it, fill it perhaps, and be out of sight once it is
mounted. It is known from `/etc/fstab` and, for **Where they were**, from what the files were on at the
last good backup: the volume of a container too, when Docker mounts it only while the container runs.

Mount it, and ask again. When the disk is gone for good and its files are to go where it was, **Write
there all the same**, or `--without-disk` from a terminal: the preview then says how much room there is.

So it is in a container too, where nothing of the machine is mounted at the folder of the restore: the files
would be inside the container, out of sight, and
[go away with it](../getting-started/install.md#out-of-the-container).

A plan with a [command before a restore](databases-snapshots-hooks.md#hooks) is looked at after that
command, which may mount it.

A share that is mounted, and whose server is off, is refused as well: the restore says which folder does not
answer, and nothing is written. Ask again once the server is back.

### When the storage is full, or read-only

What is in it can be restored all the same. restic writes a lock in a repository before it reads anything
there. Where it cannot, on a disk with not a byte left, on one that the system made read-only because it found
errors, or with a login that may only read, QuickRest reads without that lock: the list of the snapshots, their
folders, a search, a download, a restore and its test go as ever, and the log of the operation says so.

A backup, a retention, a prune and a check do write there: they fail, and say which of the two it is.
[What to do then](../admin/troubleshooting.md#backups-and-other-operations). With a disk that has errors, restore
what you need before anything else.

The lock is there for the prunes of others. QuickRest makes none of its own while somebody reads; if another
machine prunes the same repository at that moment, the restore may miss some files: it says which, and fails. Start
it again.

### When it waits

A restore begins at once, also while a backup or a copy that lasts for days goes on. It waits, and
Activity says for which operation, only for:

- a **prune** that is running, or a deletion of snapshots, which has the repository alone. To go on now, stop
  it in Activity: nothing is lost, and it is made again at its next time. A **check** that is running is not
  waited for, unless a backup is to be made first: that one is, and Activity says so;
- with **Where they were**, a backup of the plan that is reading the same files, or that has not ended yet
  when a [command](databases-snapshots-hooks.md#hooks) comes after it, or another restore that is writing
  them.

### Safeguards of a restore over files

- **The password again**, and with [four eyes](../admin/safeguards.md) on, the approval of a
  second admin who sees where the restore writes and how.
- **Back up first** (ticked): the plan backs up the files as they are now before anything is
  written, so the restore itself can be undone from that snapshot. The list of the snapshots marks it
  **Before a restore**, and the retention leaves it for a week, here and in the copies, whatever other
  backups are made; to have it for longer, [pin it](#pin-a-snapshot). It makes no copies, since you wait:
  the next backup does. If that backup fails, nothing is restored: untick it when there is nothing to
  keep of the files that are there now. It is unticked by itself when the plan's own repository is
  lost, or its disk away, and you restore from a copy.
  With none of the plan's folders there, as after one was deleted, there is nothing to back up, and
  the restore goes on. It removes no snapshot, not even the oldest: the
  [retention](schedules-and-retention.md) goes on with the backup after it. What the plan leaves
  out today is not in it: such a file, when the older snapshot has it, is replaced for good.
- **No backup of the same plan reads them meanwhile**: it waits for the restore to end, so no
  snapshot holds files half written. A restore waits for one that is reading them, and says so; one that
  has not begun to gives way, and is made again after the restore.
- **Only under what the plan backs up now**, for **Where they were**: a path the plan no longer
  reads is restored into a folder instead.
- **Never over a repository**, nor over the files of QuickRest's own state: those of this machine that
  are inside a folder put back stay as they are, whatever is chosen for the files there, a rollback
  included; the preview names them. A repository itself, or a part of one, is not restored over: choose
  another folder.
- **Hooks**: a plan may run a program [before and after](databases-snapshots-hooks.md#hooks) a
  restore in place, for example to stop a service and start it again.
- **The audit log** names who asked, the snapshot, where it writes and what happens to the
  files there.

### Put back one file

**Put back**, beside a file or folder in Browse and in Find, opens the restore on **Where they
were** and **Replace the changed**. For a single file, **Keep the current file beside it**
(ticked) first renames the file in place to `name.before-restore-<date>`, so both versions are
there afterwards; if the restore then writes nothing there, the file takes its name again. The preview and the password are asked as for any restore over files.

### What stays closed

- With no `RESTORE_ROOTS` and no `RESTORE_INPLACE_ROOTS`, nothing can be restored from the
  page: download instead.
- The packaged service keeps `/etc`, `/usr` and `/boot` read-only for itself: a restore over
  files there is refused even when `RESTORE_INPLACE_ROOTS` names them (Settings, System says
  so). Restore such files into a folder and move them by hand.
- A plan of a database or of a storage is restored into a folder, never "where it was".
- A folder is never made, and a file never set aside, through a link that leads outside
  `RESTORE_INPLACE_ROOTS`. restic replaces a link that stands where the backup holds a folder
  by a real folder: it does not write through it. One case is not closed: someone who can
  change a folder being restored could swap a folder for a link at the very moment root writes
  there. If the folders you open belong to people you would not trust with that, restore into
  a new folder instead.

### Restore a database

A plan of a database holds one file, the dump (shown as "In the snapshot as …"): SQL, in plain text.
Download it, or restore it into a folder, then load it with the database's own tool, `psql`, `mysql` or
`mariadb` (`pg_restore` is for dumps of another kind). For a database in a container see
[below](#the-data-of-a-container).

```bash
# PostgreSQL, one database: it is made first, empty, with its owner. The roles are not in the dump
sudo -u postgres createdb --owner=cloud nextcloud
sudo -u postgres psql -d nextcloud < postgresql-nextcloud.sql
# PostgreSQL, every database, with the roles
sudo -u postgres psql -d postgres < postgresql-all-databases.sql
# MySQL, MariaDB: the dump makes the database by itself
sudo mariadb < mariadb-shop.sql
# every database, with the users: the server takes them once it is told to, or started again
sudo mariadb < mariadb-all-databases.sql && sudo mariadb -e "FLUSH PRIVILEGES"
```

Of every database PostgreSQL says that the role `postgres` exists already: that is as it should be. Load a dump into a
server of the same major version: that of every database of MySQL or MariaDB has the tables of the server itself too.
A `mariadb` or `mysql` that is older than the program that made the dump may stop at its first line (`Unknown command
'\-'`): that line is for the newer ones alone, so load the file without it, `tail -n +2 mariadb-shop.sql | sudo mariadb`.

### Restore without QuickRest

The repositories are plain restic repositories. With the recovery kit (the repository's
address and its key, or the recovery key), restic alone can read them anywhere:

```bash
export RESTIC_REPOSITORY=<address from the kit> RESTIC_PASSWORD=<key from the kit>
restic snapshots
restic restore <ID of a snapshot> --target /tmp/restore
```

Take the ID of a snapshot of the plan: its tag begins with `qr-plan-`, and its folders are beside it. The
one tagged `qr-config` is QuickRest's [own configuration](../admin/keys-and-recovery.md#the-configuration-in-the-repositories),
sealed, and it is often the newest of all: `latest` would bring back that one file.

That is all for a folder, and for a REST server without a login; the login of one is in the kit under the names of
two more variables to export, `RESTIC_REST_USERNAME` and `RESTIC_REST_PASSWORD`. The address of any other storage begins
with `rclone:` and eight letters and digits. restic then goes through [rclone](https://rclone.org), a recent one, and wants a
remote of that name. The kit has in that storage the kind (`rclone_type`), the `options` and the `secrets`; write them
one after the other:

```bash
rclone config create k3x9q2ab sftp host=nas.lan user=backup pass='the password' --obscure
```

Where the sign-in to a cloud that the kit has is not taken any more, `rclone config` makes another one, for a remote of
the same name.

To bring QuickRest itself back after losing the machine, see
[Keys and recovery](../admin/keys-and-recovery.md#after-losing-the-machine).

### The data of a container

What a [plan of containers](plans.md#containers) backs up are folders, and they are restored as any
other. The containers must not run meanwhile.

1. **On a new machine**, install Docker, restore the folder of `compose.yaml` where it was, and make
   the containers without starting them: `docker compose create`. Their volumes are then there,
   empty.
2. **Stop them**, if they run: `docker compose stop`. For a restore where the files were, a plan that
   [has them stand still](plans.md#while-their-files-are-read) for its backups stops them by itself, those that
   write there, and starts them again after.
3. **Restore each folder where it was**: a volume is `/var/lib/docker/volumes/NAME/_data`. In place,
   where [`RESTORE_INPLACE_ROOTS`](#restore) allows it; else into a new folder, then copied with its
   owners: `sudo cp -a /srv/quickrest/restore/…/_data/. /var/lib/docker/volumes/NAME/_data/`.
4. **A database**: download its dump from the snapshot, start its container alone and load it:

   ```bash
   docker compose start db
   # PostgreSQL, whose user is cloud
   docker exec -i cloud-db-1 psql -U cloud -d postgres < postgresql-cloud-db-1-all-databases.sql
   # MySQL, MariaDB: the password typed here, not in the command, which others can read
   read -rs MYSQL_PWD && export MYSQL_PWD
   docker exec -i -e MYSQL_PWD wiki-db mariadb -u root < mariadb-wiki-db-all-databases.sql
   ```

   PostgreSQL says that the role and the database that the new container made by itself exist
   already: that is as it should be. MySQL and MariaDB take the users that were in the dump once they start
   again: `docker compose restart db`.
5. **Start them**: `docker compose start`.

## Restore tests

A **restore test** reads a few random files of the newest snapshot back and compares them with the
source: whole, or the first 64 MiB of one larger than 256 MiB. It proves the backups can be read back,
not only written. With no file in the snapshot there is nothing to prove, and the test fails.

- Each plan runs one weekly by default (the page's new plans on Sundays at 06:00); set or turn
  it off in the **Maintenance** part of the plan's editor.
- **Test a restore now** on the plan's page, or on the dashboard the button that tests all those not
  tested yet.
- The plan then shows **Restorable · tested …** and the dashboard counts the plans restored in
  a test lately. The [report](monitoring.md#compliance-report) lists them for an audit.
- One that fails turns the plan red until another goes well: see
  [A damaged repository](../admin/troubleshooting.md#a-damaged-repository).

## Pin a snapshot

**Pin** keeps a snapshot whatever the retention says ("before the upgrade", the last of a
year). The mark is the tag `qr-pin` in the repository, so it comes back with the repository on
a new install, and a restic run by hand with `--keep-tag qr-pin` sees it too.

- The plan's copies are pinned in the same operation.
- A pinned snapshot is not deleted by hand either: unpin it first.
- **Unpin** lets the retention remove it at its next run: admins only, with the password again
  (and a second admin with four-eyes on).
- Not on append-only storages, nor with `PROTECT_SNAPSHOTS`.

restic cannot change a snapshot: pinning writes it again with the tag, under a new ID.

## Delete snapshots

Choose snapshots, then **Delete the chosen snapshots** (admins, password again). Without
delayed deletions this cannot be undone; with them the snapshots wait the delay first and
can be kept until then (see [Safeguards](../admin/safeguards.md#delayed-deletions)). Deleted
snapshots free their space at the next prune.

They are deleted in the repository shown, and nowhere else: the plan's [copies](plans.md#copies-3-2-1)
keep them, as long as the retention does. To leave none, delete them there too, in the plan's own
repository first: one deleted in a copy alone is copied again by the next backup.

Not possible on an append-only storage or with `PROTECT_SNAPSHOTS=true`.

## Make imported snapshots the plan's

On a plan made from an imported repository, or made again after a lost machine without its [recovery
kit](../admin/keys-and-recovery.md), **Make them the plan's** adds the plan's tag to the snapshots that were there, so
its retention counts them (and may remove them at its next run) and they are copied to its copies. A copy that has some
of them already, from the plan of before, has them made the plan's too. Admins, password again.

The [retention](schedules-and-retention.md#retention) counts them all together, whatever folders and machines they are
of. Where several jobs wrote into one repository, each with folders of its own, it keeps the last snapshot of each day
and not one for each job: the folders of the others are soon in no backup. So the page says first how many snapshots go
at the next backup, and which folders of theirs this plan does not back up; the terminal names those too. Then leave the
snapshots as they are: they are there to browse and restore for as long as you like. Or
[pin](#pin-a-snapshot) one of each job first.
