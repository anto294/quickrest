# Plans

A plan says what to back up, where, when, and how long to keep it. Each plan writes to its
own restic repository on a storage, and can copy every new snapshot to more storages. This
page goes through the plan editor part by part, then the plan's page, the list of plans, and
importing a repository made elsewhere.

Schedules and retention have a page of their own: [Schedules and retention](schedules-and-retention.md).
Database dumps, filesystem snapshots and hooks too: [Databases, snapshots, hooks](databases-snapshots-hooks.md).

## Create a plan

**Plans → New plan** (or **New plan on it** from a storage, which starts from that storage). The
editor is the list of the plan's parts, each with what it is now, and one part open beside it;
on a phone it is one or the other, and **The plan** goes back to the list. What to back up and a
storage are all it needs: the rest starts from good defaults, so you can save at once, or go
through the parts one by one with **Next**.

| Part | Holds | Mode |
|---|---|---|
| What | the sources, how much they are, what is left out | both |
| Where | the storage, the folder, the key, the copies | both |
| When | the schedule, low priority, the recovery point objective | both |
| Retention | which snapshots stay | both |
| Maintenance | prune, check, restore test | advanced |
| Advanced | failures, hooks, monitoring, repository options | advanced |

In basic mode the advanced options stay as they are: in a new plan, the defaults listed below.

**Name**, over the list, is proposed from what you back up, and the folder in the storage follows
it, as those of the copies do, until you write your own.

**Start from**, under the folders, adds the folders of a template and what it leaves out; a second
click takes them away. Take more than one, if you like: what you wrote stays. As long as you have
not chosen a schedule or a retention, those of the template are proposed too (of the first one in
this table, when you took more):

| Template | Backs up | Leaves out | When | Keeps |
|---|---|---|---|---|
| Home folders | `/home` | `**/.cache`, `**/node_modules`, `**/.local/share/Trash`, `**/*.tmp` | every day 02:00 | 7 daily, 4 weekly, 12 monthly |
| Server settings | `/etc`, `/root` | nothing | every day 02:30 | 7 daily, 4 weekly, 12 monthly, 3 yearly |
| Services and apps | `/srv`, `/opt` | `**/cache`, `**/*.tmp` | every day 03:00 | 7 daily, 4 weekly, 12 monthly |
| Docker volumes | `/var/lib/docker/volumes` | nothing | every day 03:00 | 7 daily, 4 weekly, 12 monthly |
| None | what you choose | nothing | every day 03:00 | 7 daily, 4 weekly, 12 monthly |

A template keeps only the folders that `BACKUP_ROOTS` allows; one whose folders are all
outside it is grayed out, and says which root it needs when you click it. When none is allowed,
they are not shown. In a container a template takes the folders that it was given, `/home` as
`/source/home`, and one with none of its own says which volume is missing.

**Save** or **Save and back up now**. Saving creates the repository (or opens the one there)
and tests it; if the test fails the plan is still saved and the page says why. When something is
missing, the part that needs it opens and says what.

## Change a plan

**Edit** on the plan's page opens the same editor in a side panel, and **Change** beside a fact
opens it at that part. The parts you changed are marked, and **N changes to save**, over the
buttons, lists them all: what goes, what comes.

**Save** saves at once what takes nothing away. What does is shown first, with what comes of it,
and waits for **Save the changes**:

- **another storage, or another folder in it**: the snapshots made so far stay where they are, and
  the plan no longer shows or cleans them. The next backup starts from zero in the new place,
  unless you brought the repository there yourself: then the plan goes on with it. A backup that is
  under way ends, and begins again there;
- **folders no longer backed up**, or another source: new snapshots will not have them, and the older
  ones go in time, for the retention counts them all together: then no backup has them. To keep them,
  leave them in the plan, or [pin](restore.md#pin-a-snapshot) a snapshot. Where nothing is ever
  removed, the older ones stay;
- **a copy** taken away, or moved to another folder: a backup that is copying to it ends, and begins
  again without it;
- **no more backups, checks or restore tests by themselves**: a schedule turned off.

A retention that keeps fewer snapshots says how many go, and asks for the password.

## Duplicate a plan

**More → Duplicate**, on the plan's page or in its row of the list, opens a new plan with the
choices of that one: change what differs, the folders for example, and save it. Its name has a
number after it (`Documents 2`), and its folder in the storage is beside the other's; so are those
of its copies.

What is of the other plan alone stays with it: its snapshots (the new one starts from its first
backup), a key of its own (the new plan gets a new one), the
[address for outside monitoring](#outside-monitoring) and the password of a database, which the page
never reads and asks for again. A duplicate of a paused plan is not paused.

A plan that comes from [configuration as code](../admin/config-as-code.md) can be duplicated too:
the new one is made in the page, and is not in the file.

**For another machine**, **More → Copy as a command or a file** writes the plan whole: as the command that makes it
again in a terminal, or as a file of [configuration as code](../admin/config-as-code.md) with it alone. The storages
that it names have to be there, by the same names. What is a secret is not in it, and is said by its name: a key of its
own, the password of its database, the address that its backups call. The same from a terminal:
`sudo quickrest plan Documents --command`, or `--yaml`.

## What: the sources

**Back up from** one of four kinds:

| Source | What is backed up |
|---|---|
| **This machine** | folders and files inside `BACKUP_ROOTS` |
| **Containers** | what the Docker and Podman containers you choose keep on this machine ([below](#containers)) |
| **A storage** | a folder of an rclone storage (a cloud, a server): downloaded into a local copy first, then backed up; the storage is only read |
| **A database** | the dump of a PostgreSQL, MySQL or MariaDB server, here or in a container ([details](databases-snapshots-hooks.md#database-dumps)) |

### Folders of this machine

Type one folder or file per line, or **Choose in the folders**: a tree of the allowed
folders, where ticking a folder backs it up whole and unticking something inside it leaves
that out (it becomes an exclude). Up to 100 paths.

**A link is backed up as a link**: what it leads to is in the backup only when it is among the
folders too. A folder that is itself a link, `/srv/films` that leads to `/mnt/disk/films`, would be
backed up as that link and nothing else. The page says so as it [counts](#dry-run-how-much-it-is),
and **Back up that folder** puts the folder it leads to in its place; each backup of a plan saved so
ends with a warning.

**After the first backup only what changed is read**: the files that are new, or that have another size
or other times than at the backup before. Each snapshot has all of them all the same, and is restored
by itself. Of a FAT or an exFAT, as most cards and USB disks are, the size and the time of the last write
decide, when all the folders of the plan are on such disks: they keep nothing more of a file.

**A first backup of many terabytes can be made in stages.** Begin with the folders that matter most and, once a
backup is over, **add** the next ones to the plan, beside those that it has: what is backed up already is neither
read nor sent again. Do not put them in the place of those: the [retention](schedules-and-retention.md#retention)
counts all the snapshots of a plan together, whatever folders they have, and removes the older ones in time, with the
folders that only they had. The page and the terminal say so when a folder is taken out of a plan. Where that is what
you want, and its last backup is to stay, [pin the snapshot](restore.md#pin-a-snapshot).

### Containers

**Containers** lists those of this machine, Docker's and Podman's, project by project. Tick one, or
a whole project of docker compose, and what it keeps goes into **What to back up**: the folders
written there are what is backed up, and you can add others.

| Of a container | |
|---|---|
| Its volumes, and the folders and files it was given | backed up. A click on the name of one leaves it out |
| The files it was made from: `compose.yaml` and its `.env` | backed up with what it keeps, where docker compose says which they are |
| The files of a PostgreSQL, MySQL or MariaDB | not backed up: copied while the database runs, they may not open again. Its [dump](databases-snapshots-hooks.md#database-dumps) is, by a plan of its own: **Back up its dump** makes this plan that one, and once a plan of the other containers is saved its page offers **Plan its dump** |
| What it was lent of the machine: Docker's socket, the time zone, `/proc` | not shown |

**The plan remembers the containers**, and each of its backups looks at them again. It is made all
the same, and ends with a warning when they keep something that no plan backs up: a volume added
since, a database without a dump. So it does when a container is gone, or renamed: a project under
another name has other volumes, and the plan would go on with the old ones. The plan's page says
what is missing. Then **Change**, and **Back it up too**, or **Leave it out**: what is left out by
name, a database by that of its files, is not told again. With a project ticked whole, the
containers added to it later are looked at too. What is backed up never grows by itself, nor does
what it costs on the storage.

### While their files are read

An app that writes while its files are read may leave half of what it wrote in the backup. So the plan
says what its containers do meanwhile:

| | |
|---|---|
| **They run on** | as they are, unless you choose otherwise. One that keeps a database in files, such as SQLite, is safer stopped |
| **They are stopped** | just before their files are read, and started again as soon as they are: before the retention and the [copies](#copies-3-2-1), and while a backup that failed waits for its next try |
| **They are paused** | the same, without ending them: quicker, and nothing is lost of what they have in memory. The files are as after a power cut, which a database in files puts right when it starts |

- **Which ones.** Those of the plan that run, and that may write to a folder that it backs up; the list says it
  beside each. One that uses the network of one that is stopped (`network_mode: service:vpn`) is stopped with it,
  for it would be left without. An app goes before the database that it needs (`depends_on`), and is started again
  once that one is well.
- **For how long.** As long as it takes to read what changed since the last backup, and an hour at most: then they
  go on, whatever is left to read, and the backup ends with a warning. In advanced mode it is a number of minutes, up
  to 1,440; 0 is for as long as it takes. From a [filesystem snapshot](databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs)
  they go on as soon as it is taken, in some seconds.
- **The first backup** may last for days. It is made while they run, and another one follows at once with them
  stopped, that has little left to read. So it is when a folder is added to the plan.
- **If QuickRest is stopped in the middle**, or the machine turned off, what stood still is started at the next start of
  QuickRest. One that does not start is tried again and again, and a notification says which and why.
- **A [restore](restore.md#the-data-of-a-container) where the files were** stops them too, also those that a backup only
  pauses, and writes nothing when one of them cannot be stopped, or is paused already: it would go on with what it
  has in memory, over the files of the backup.

What cannot be stopped runs on, and the backup ends with a warning that says why: one started with `--rm`, which would
be removed (it can be paused), one of a swarm, the one whose network QuickRest itself uses. Do not choose one that the
machine needs to reach the storage, as its DNS server or its VPN: the backup would find nobody. For the services of
systemd there are the [hooks](databases-snapshots-hooks.md#hooks). Root forbids all of it with
[`STOP_CONTAINERS=false`](../reference/environment.md#safeguards).

### When a container is not as you expect

- **A folder has another path than in `compose.yaml`.** It is behind a link, and a backup follows
  none: the plan names where the folder really is.
- **A folder is not backed up, though it is inside one of the plan's.** Either a link is on the way,
  or it is on another disk and the plan has **Stay on the same disk**: **Back it up too** puts the
  folder itself in the list.
- **A volume is mounted only while its container runs.** It has a disk or a share of its own: start the
  container to choose it, and have it [paused](#while-their-files-are-read), not stopped, while it is backed up.
  Stopped, its folder is there and is empty: it is not backed up so, and the backup
  [says it](#when-a-disk-is-not-mounted).
- **The containers of a swarm** have another name after each update of their service. Tick the stack, or
  the service, whole: that name stays. A dump names one container: make it again after an update.
- **The folders are said not to be on this machine.** Docker Desktop runs the containers in a virtual
  machine of its own, and their volumes are there: only the folders you give them are here.
- **A volume may not be backed up.** Docker keeps them in `/var/lib/docker/volumes`, Podman in
  `/var/lib/containers/storage/volumes`. They are among the folders that a new install may back up, and not among
  those of one made up to 0.3.14, whose settings are yours. The page gives the command that lets them in, which is
  root's: `sudo quickrest allow --restart /var/lib/docker/volumes`.
- **Podman's containers are not there.** Podman tells them on a socket that is closed unless it is
  opened: `sudo systemctl enable --now podman.socket`. It is root's alone.
- **Those of a user are not there** (rootless Docker or Podman): only root's are asked. To have the
  user's asked in their place, name its socket in [`DOCKER_SOCKET`](../reference/environment.md)
  (`/run/user/1000/docker.sock`) or `PODMAN_SOCKET` (`/run/user/1000/podman/podman.sock`). Or choose
  their volumes among the folders: `~/.local/share/docker/volumes`,
  `~/.local/share/containers/storage/volumes`.
- **QuickRest runs in a container itself**: it needs the socket, and to be given the folders
  ([how, and what it means](../getting-started/install.md#the-other-containers-of-the-machine)).

To bring one back, see [The data of a container](restore.md#the-data-of-a-container).

### A folder of a storage

For backing up a cloud drive or a remote server (remote to local, or remote to remote):

1. QuickRest downloads the storage's folder into a copy on this machine, in `STAGING_DIR`
   (`staging/` in the configuration folder by default);
2. it backs up that copy to the plan's repository.

**Keep the copy between backups** (on by default) downloads only what changed next time, by the size and the time of
each file; off frees the space after each backup but downloads everything every time. The copy takes as much space as
the folder: the page shows the room left there.

What cannot be downloaded stops none of the rest: a file or a folder that the login may not read, a link that leads
nowhere, a document of Google that is too large to be exported, the second of two with one name in the same folder,
as Google Drive allows. The backup ends with a warning, and names them. What the copy had of them stays in it, and
in the backups. To be told no more of one, leave it out with a [pattern](#filters), as `lost+found`. The filters are
for the backup: what they leave out is downloaded all the same.

**On a server reached by SFTP the links are followed**: what each leads to is downloaded in its place, the whole
server for one that leads to `/`, and a folder forty times over for one that leads back to it. A pipe is waited for,
and holds the backup for hours. **skip links**, among the advanced options of the storage (`options.skip_links=true`
from the terminal), leaves out links, pipes and all that is neither a file nor a folder. It is for a storage that is
backed up, not for one with repositories, where a folder may be behind a link. The shortcuts of Google Drive are
followed too: **skip shortcuts** leaves them out.

**An FTP server may leave its hidden files out of its lists**, those whose name begins with a dot, as `.htaccess` and
`.env`: vsftpd does, for one. QuickRest looks whether yours does, and asks it for them too; the log says so. A server that
does not take the question leaves them out without a word: look that they are in the first backup, or reach it by SFTP.
**force list hidden**, among the advanced options of the storage, has it always asked, or never.
Nor does every FTP server say that the login may not read a folder: vsftpd shows it as an empty one, and the backup has
nothing of it. SFTP says it.

Google's own documents are downloaded as files of Office (`.docx`, `.xlsx`, `.pptx`). Its forms, sites and maps
cannot be, and are in no backup. Nor can the notebooks of OneNote that are in a OneDrive: each backup names them among
what it lacks, until a pattern leaves them out. Export them from OneNote to have them.

### Filters

| Option | Default | Meaning |
|---|---|---|
| Often left out | none | a set of patterns each (below): a click leaves it out, another takes it back. Once the folders are counted, each says how much of them it is |
| Leave out, by pattern | none | one restic pattern per line: `*.tmp` every .tmp file, `**/node_modules` every node_modules folder, a full path that one thing (up to 500). A `[`, a `*` or a `?` that belongs to a name has a `\` before it: `/srv/\[old] photos` |
| Leave out, by pattern, whatever the case | none | the same, `*.jpg` also matching `PHOTO.JPG` (advanced) |
| Leave out cache folders | on | folders with a `CACHEDIR.TAG` file inside, which programs rebuild by themselves |
| Stay on the same disk | off | another disk or share mounted inside these folders is not backed up. Nor is a subvolume of btrfs, as `/home` is on Fedora, or a dataset of ZFS: the count of the files names what is left out so (advanced) |
| Leave out files larger than | none | for example `500M` or `2G` (advanced) |

The chips:

| Chip | Patterns |
|---|---|
| Caches | `**/.cache`, `**/__pycache__`, `**/.thumbnails` |
| Downloaded packages | `**/node_modules`, `**/.venv`, `**/.npm`, `**/.cargo/registry`, `**/.gradle/caches`, `**/.m2/repository` |
| Trash | `**/.local/share/Trash`, `**/.Trash-*`, `**/.Trashes`, `**/$RECYCLE.BIN`, `**/#recycle`, `**/.recycle` |
| Temporary files | `**/*.tmp`, `**/*.temp`, `**/*.swp`, `**/*~` |
| Desktop system files | `**/.DS_Store`, `**/Thumbs.db`, `**/desktop.ini` |
| Snapshots of the disk | `**/.snapshots`, `**/.zfs`, `**/.snapshot`, `**/#snapshot`, `**/timeshift/snapshots`, `**/timeshift-btrfs/snapshots`: those that Snapper, ZFS, Timeshift or a NAS keep beside the files, whole copies of them |

### Dry run: how much it is

Under the folders of a new plan, the page says what a backup would take: the files and their
size, folder by folder, less what is left out. The count starts by itself once the folders stay
as they are for a moment; **Stop** ends it. In a plan that is saved it waits for **Count what a
backup would take**: opening a plan never walks its folders.

It is made with restic's own scanner and filters, so the count is the backup's. Nothing is saved
and no file is read: only names and sizes. It names folders that are not there now, those that are
links and items that cannot be read (a backup would end with a warning), and a folder inside
another one is counted once. It runs at the lowest priority, stops after a minute and then shows
"at least". Admins only, since it walks whole folders as root. From a terminal:
[`quickrest dry-run`](../reference/cli.md#back-up).

## Where: storage, folder, key

- **Storage**: where the repository goes. A storage must exist first. Each one says what helps to
  choose: whether it works, how much is free in it when it can tell, whether it is off this
  machine, whether its disk is plugged in, whether it is
  [append-only](storages.md#append-only-storages-ransomware-protection). With more than eight,
  **Find a storage** finds one by its name or its kind.
- **Folder in the storage**: the folder that holds the plan's own repository, for example
  `documents`. If a repository is already there, it is used when the key opens it (see
  [Import](#import-an-existing-repository)). On S3 and on SMB it has to be in
  [a bucket or a share](storages.md#buckets-and-shares-the-first-folder), and is proposed in one. On a
  REST server the page warns when the address would be
  [more than two folders deep](storages.md#rest-server-two-folders-at-most).
- **Key**: the global key, or **Key of its own** (advanced): generated for you, shown once,
  and added to the recovery kit. It keeps this repository apart from the others.

If no global key is set yet, the editor says so and offers **Set the key** in place, or a key
of the plan's own.

When what was [counted](#dry-run-how-much-it-is) is more than what is free in the storage, the page
says that it may not fit: for a new plan, and for one that moves to another storage.

### A backup on the disk of its files

A disk that breaks takes all it holds, and a backup on it goes with the files. The page marks the
storages that would be lost together with them:

| Mark | The storage is |
|---|---|
| Same disk as the files | on the disk that holds the folders, in the same partition or in another one |
| Same disks as the files | on the same group of disks: a RAID, a ZFS pool, a btrfs of several disks |
| Same server as the files | on the server that the folders are a share of (NFS, SMB, SSHFS) |
| Same storage as the files | the one [the files come from](#a-folder-of-a-storage) |

It says **some of the files** when only some of the folders are there, and which. While no other
storage of the plan is elsewhere, a warning under the storages and in the list of the parts says
what would be lost. It never stops you: a backup there still gives back a file deleted by mistake.
[A copy](#copies-3-2-1) to a storage elsewhere is enough for the warning to go.

QuickRest follows partitions, RAID, LVM, encrypted disks, btrfs and ZFS down to the disks under
them, and knows a [USB disk](storages.md#usb-disks) also while it is unplugged. It says nothing when
it cannot tell: folders joined in one (mergerfs), a server that runs on this very machine, two
groups that have only some of their disks in common, the files of a database.

**No mark means that nothing in common was found, not that the two are apart for sure**: in a
virtual machine two disks may be files on the same one, and QuickRest does not see under them.

### When the repositories are among the folders

With `/srv` in a plan and its storage in `/srv/quickrest/repositories`, where the packages put them, the
plan's own repository is among its folders. It is left out by itself: each backup would hold what the one
before it wrote, all the data once more every night. So is the repository of a plan that in turn backs up
this one's. The plan's page and the log of each backup say it.

In a container the same folder may have two names. With the file of docker compose and `./repositories` in your
home, and `/home:/source/home:ro` among the volumes, the repositories are in `/repositories` and in
`/source/home/you/quickrest/repositories` too: they are left out there as well. Up to 0.3.13 they were not, and such
a repository grew by all it had at each backup. What the older snapshots have of it goes with the
[retention](schedules-and-retention.md#retention) and the next prune. To have the room sooner, make a new backup,
delete the snapshots of before, then prune.

One that is reached through a server is not known as a folder. When the server is this very machine, as with a
REST server that runs here, leave out by hand the folder where it keeps the backups.

The repositories of **other** plans there are backed up like any other file: somebody may take them off
this machine so. The count under the folders names those plans, and **Leave them out** adds their
repositories to what is left out.

### The whole machine

A plan may take all of a machine: `/`, once `BACKUP_ROOTS=/` allows it, or, in a container, `/source` with
the volume `- /:/source:ro`. What the system makes up is left out by itself: `/proc`, `/sys`, `/dev` and the
like, where nothing is on a disk. Their folders stay in the backup, empty, for the machine that is restored to
have them. The count, and the log of each backup, name them.

Look at the count before you save it:

- other disks and shares that are mounted there are in it too, that of the backups included (but for the plan's
  own repository). **Stay on the same disk**, among the filters, leaves them out, and each subvolume of btrfs with
  them: on Fedora that is `/home`, on others more. The count names all that it leaves out: add to **What to back up**
  what you want of it;
- the images and the containers of Docker, in `/var/lib/docker/overlay2`, are large, and are made again from
  their compose files: leave them out by that path (`/source/var/lib/docker/overlay2` in a container), and keep
  the [volumes](#containers), where the data is;
- the snapshots that the system keeps of its own disks, as those of Snapper in `/.snapshots` and
  `/home/.snapshots`, or of Timeshift, are whole copies of it, each read from the first file to the last:
  **Snapshots of the disk**, under **Often left out**, [leaves them out](#filters).

## When

The schedule picker: Off (manual only), Every day, Every week, Every month, Custom, or a cron
expression, with the next five runs shown. Full details:
[Schedules and retention](schedules-and-retention.md#schedules).

**Run on schedule** off pauses the plan: it keeps everything and runs only when started.

## Retention

Which snapshots stay: presets (Recent, Standard, Long, Frequent, Forever) or counts per hour,
day, week, month, year, plus "keep everything within". The timeline shows what would stay,
and, for a plan that has some, what it would do to the snapshots there now. Full details:
[Schedules and retention](schedules-and-retention.md#retention).

A change that makes the retention remove more than before asks for the password again (and
an approval with four-eyes on).

## Maintenance

Each task keeps the repository healthy on its own schedule:

| Task | New plan in the page | What it does |
|---|---|---|
| **Prune** | Sundays 04:00 | frees the space of removed snapshots; locks the repository, so best when no backup runs |
| Rewrite at most (GiB) per prune | no limit | a prune that would rewrite more stops there, and the next prunes go on with the rest |
| **Check** | the 1st of each month, 05:00 | proves the repository is sound |
| Data read by each check | a rotating 1/12 | the structure only (fast); a rotating 1/n (all the data every n checks); a percentage; all the data each time (slow). Reading data costs downloads on cloud storages |
| **Restore test** | Sundays 06:00 | reads a few random files of the newest snapshot back and compares them with the source; the plan then shows "Restorable · tested …" |

A prune or a check never overlaps the plan's backup: it waits for it.

A prune deletes for good what no snapshot needs. It counts the snapshots first, and stops before it
deletes anything when the storage then shows it fewer: it ends as failed, and the next one goes on if the
storage shows them all again. With no snapshot at all it does not begin, for all that is in the repository
would go: to free the room of a repository that you want no more, delete its folder in the storage.

Some storages show a new file only after a while: a cloud drive now and then, or a server that looks into each
file for viruses first. A prune that begins as soon as the backup ends would not see its snapshot there, and would
take the data of it away. So it waits until the storage shows the last snapshot that was put there, for five
minutes at most, and does not begin without. A check waits for it too, and ends with a warning when it is not there. See
[A storage whose lists are late](../admin/troubleshooting.md#a-storage-whose-lists-are-late).

Up to 0.3.17 it believed any list, which could go wrong on Google Drive, and where new files are shown late: with
a repository on such a storage, press **Check now** once. A check that goes well has found all that the snapshots
need.

On an append-only storage, prune and retention cannot run from here: the page says "By the
storage's own maintenance" (see [append-only storages](storages.md#append-only-storages-ransomware-protection)).

## Advanced

### When a backup fails

| Option | Default | Range |
|---|---|---|
| Try again | 2 times | 0 (report at once) to 5 |
| Wait between tries | 10 minutes | 1 minute to 24 hours |

A network or disk hiccup often passes: QuickRest tries again before reporting the failure. When you put
right what was wrong, **Run it** does not wait for the next try; saving the plan, or its storage once it
answers, makes that backup again at once by itself.

### When a disk is not mounted

A disk or a share that is not mounted leaves its folder there, empty, and the folders inside it are
gone. A backup of that would look as if all had been deleted, and the retention would keep it in the
place of the good backups. So QuickRest remembers what each folder was on at the last whole backup, and
reads `/etc/fstab`:

- a folder that is empty, and whose disk is not mounted any more, is not backed up, nor is one that is
  not there at all. The others are, and the backup ends with a warning; with none left the backup
  fails, and is tried again;
- a folder that can no longer be read, as when a disk is pulled out without being unmounted, is a
  warning. So it is when some files cannot be read, and fewer than half of them are left;
- a folder that is not empty, though its disk is not mounted, is backed up with a warning: something
  may have written there meanwhile, or an older copy of the files may be under the disk. So is one
  that is on another disk than before, with fewer than half of the files;
- a plan without a single file, wherever its folders are, is backed up with a warning too: emptied by a mistake,
  or by an exclusion that takes all; or, when it never had one, a folder that was mounted by a name with a slip
  in it, for which Docker makes an empty one. When it is meant to be so, save the plan as it is;
- where QuickRest remembers nothing, as on a new machine where the
  [configuration was brought back](../admin/keys-and-recovery.md#bring-a-configuration-back), the
  repository says how many files the last backup had, of the plan or of the same folders: one with fewer
  than half of them is a warning, each time, until the files are back;
- in each of these cases the retention removes nothing, not even with **Apply the retention now** or in
  a [maintenance with a login](storages.md#append-only-storages-ransomware-protection). For a folder that
  is not there, it waits as long as an older backup has it;
- and such a backup is not the last good one: not on the plan's page, nor for its
  [recovery point objective](../getting-started/concepts.md#recovery-point-objective-rpo), the report and
  the metrics.

When the disk is away for good, first [restore](restore.md) what you need of it, or [pin](restore.md#pin-a-snapshot)
the last snapshot that has it; then take its folder out of the plan, or leave it out. From then on the retention goes on,
and the older backups, which are all that is left of that disk, go in time. When the files are
few, or none, because you want it so, open the plan and save it; from a terminal, any change of it
with `quickrest change-plan` does, and so does any change in its file for a plan of the
[configuration as code](../admin/config-as-code.md).

### When a share does not answer

A share that is mounted, and whose server is off, does not look like that: whoever looks into it waits, with
NFS until the server is back, for days perhaps. So QuickRest asks first whether it answers, for a minute at
most:

- a folder that does not, one of the plan or a share that is mounted inside one, is left out of the backup,
  which ends with a warning as above, and the retention waits. With nothing else to back up the backup fails,
  and is tried again. What the plan leaves out is not asked;
- a backup to a storage on such a share fails with the reason, and is tried again;
- when the server goes off in the middle, what does not need it goes on. Once the operation stands still for
  it, it says which folder does not answer, and goes on from where it was when that is back. After ten minutes
  of that it ends with the reason: the others are not to wait for it.

The page and the backups of the other plans go on meanwhile. A machine that sleeps can be
[woken before each operation](storages.md#wake-on-lan), when the storage is on it. When the share is
away for good, unmount it, and take its folder out of the plan, [as for a disk](#when-a-disk-is-not-mounted): what you
need of it is restored first.

### Runs and restarts

| Option | Default | Meaning |
|---|---|---|
| Resume after a restart | on | a backup stopped by a restart of QuickRest starts again first; what was uploaded is not uploaded again |
| Make up a missed run | on | a run missed while QuickRest was stopped, or the machine suspended, is made at the next start or when it wakes: the backup, and the prune, the check and the restore test too |
| Random start delay | none | each scheduled run waits a random time up to this (at most 120 minutes), so plans set for the same minute do not all start at once |
| Low priority | off | the backup gives way to other programs for the processors and the disks (niceness 19, which also lowers its disk priority) |

### Commands before and after (hooks)

Programs from the hooks folder to run **before the backup** (its failure stops the backup),
**after a backup** that went well, and **after a failure**; and **before and after a restore
in place**, which puts files back where they were (for example to stop a service and start it
again). See [Hooks](databases-snapshots-hooks.md#hooks).

### Outside monitoring

**Address to call**: the ping address of a healthchecks.io check or the push address of an
Uptime Kuma monitor, called when a backup starts, ends and fails; if the calls stop, the
service warns you. See [Monitoring](monitoring.md#health-check-pings).

**Recovery point objective**: the most data you accept to lose (hours, days, weeks; up to a
year). When the last good backup is older than this, the plan is out of its objective, you are
notified, and the [report](monitoring.md#compliance-report) counts it.

### Extended log

**Log every request of rclone** adds each request to the storage to the plan's
[extended log](monitoring.md#every-request-of-rclone): for a storage that is slow, or fails now and then, until one
knows why.

### Repository

| Option | Default | Meaning |
|---|---|---|
| Compression | Automatic | Automatic, Off, or Maximum (slower) |
| Pack size | restic's own (16 MiB) | 4 to 128 MiB. Larger packs mean fewer files and requests, which suits cloud storages that charge per request or slow down with many files; they need as much memory per upload. Only new data is written at the new size |
| Tags | none | labels added to every snapshot, besides the plan's own (up to 20; tags starting with `qr-` are QuickRest's) |
| Back up from a snapshot (ZFS, btrfs) | off | see [Filesystem snapshots](databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs) |

### Copies (3-2-1)

**Add a copy**: after each backup, the new snapshot is copied to another storage (up to five
copies). Each copy is a repository of its own, with the global key or a key of its own. The
plan's retention applies to each copy too, and pinned snapshots stay pinned in them. When the
retention of the plan's own repository fails, the copies are made all the same; the operation
then ends as failed, with the retention's error. The first copy to a place far away may last for days:
the backups [go on meanwhile](schedules-and-retention.md#how-runs-share-the-machine). When the storage
of the plan's own repository is lost, a copy
[takes its place](../admin/troubleshooting.md#a-storage-that-is-lost), with a button.

Over the copies, three marks fill as you choose:

| Mark | Is there when |
|---|---|
| 3 copies | the plan writes to two storages at least: the files are one of the three |
| 2 different disks | every folder has a backup on [other disks than its own](#a-backup-on-the-disk-of-its-files); a question mark means that QuickRest cannot tell |
| 1 off this machine | one of the storages, or the files themselves, are in a cloud, on a server that is not this machine itself, or in a folder that is a share of such a server |

A NAS in the same room is off this machine, and a fire takes both: the best last copy is in another
place.

A copy to a USB disk that is away waits for the next time the disk is plugged in, and the backups are a success
all the same. So that nobody finds out too late, the plan's page says of each copy up to when it has the backups,
and **Tell me when a copy is behind**, under the copies, sets after how long you are told: a week, two weeks, a
month (as it is unless changed), three months, or never. What counts is since when the copy has lacked something,
whatever the reason: a disk that is away, or a storage that does not answer. Then:

- the plan is **Copy behind**, on the dashboard and in the list of the plans, and `quickrest status` names the copy;
- one notification goes out for all the copies on that storage, and one when they are all up to date again.

A week is eight days and a month thirty-five, for a disk that comes on the first Sunday of each month never to be
late. Any other number of days is written from the terminal, `quickrest change-plan PLAN copy_days=20`, or in the
[configuration as code](../admin/config-as-code.md).

## The plan's page

At the top: the plan's state, the last backup, the next run, the size (stored, and without
compression), whether it is restorable and when that was tested, and the actions.

| Action | Who | Does |
|---|---|---|
| Run it | operator | a backup now |
| Apply the retention now | operator | the retention alone, without a backup |
| Test a restore now | operator | a restore test |
| Check now, Prune now, Measure now, Unlock | operator | that operation on a repository |
| Pause / Resume | admin | turns the schedule off or on |
| Duplicate | admin | opens a new plan with the choices of this one ([above](#duplicate-a-plan)) |
| Copy as a command or a file | admin | the plan to be made again on another machine: the [command](../reference/cli.md#plans-and-storages) of the terminal, or a file of [configuration as code](../admin/config-as-code.md) |
| Edit, Delete | admin | deleting the plan stops what runs for it, and leaves its backups in the storage, where they can be brought back with their key: one of its own goes out of the [recovery kit](../admin/keys-and-recovery.md#recovery-kit) |
| Restic console | admin | restic commands on the plan's repositories ([below](#restic-console)) |
| Change the key | admin | a new key for a repository |
| Make it the main repository | admin | the copy [takes the place](../admin/troubleshooting.md#a-storage-that-is-lost) of the plan's repository, for a storage that is lost |
| Maintenance with a login… | admin | retention and prune of an append-only storage, with a login that may delete |

Tabs:

- **Runs**: the plan's operations, newest first, a page at a time: the result, the duration and, in
  the details, what each added and its log.
- **Snapshots**: browse, compare, find, restore, pin, delete: see
  [Snapshots and restore](restore.md).
- **Repositories**: the main repository and each copy: storage, format, key, size, packs,
  connections; their own actions.
- **Log**: what each operation did, step by step: every program that was started, every new try, what was
  waited for ([the extended log](monitoring.md#the-extended-log)).

Two charts show the repository's size over time and the data added by each backup.

### Restic console

For what the page does not offer, an admin can run restic commands on any of the plan's
repositories, without typing "restic": QuickRest adds the repository, its password and options.

- Commands that only read run at once: `snapshots`, `ls`, `find`, `diff`, `stats`, `check`,
  `list`, `cat config`, `cat snapshot`, `key list`, `version`, and `unlock` (stale locks only).
- Commands that change the repository ask for the password (and the one-time code) each time,
  and are audited: `tag`, `forget`, `prune`, `repair index`, `repair packs`, `repair snapshots`
  ([when they are needed](../admin/troubleshooting.md#a-damaged-repository)). With delayed
  deletions on, the console cannot delete snapshots.
- Every command is an operation in Activity, with the last 400 lines of its output.

## The list of plans

**Plans** shows every plan with its state, last backup, next run and size. Search by plan,
folder or storage; filter by state, storage or tag; sort by name, state, last backup, next
run or size, or group by tag.

In advanced mode, plans can be chosen several at a time to back up, test, pause or resume
them together.

## Import an existing repository

A restic repository that already exists in a storage, made by restic itself, by another
program, or by a QuickRest that is gone, can become a plan:

1. Add the storage that holds it.
2. **Plans → Import a repository**: pick the storage, the folder that holds the repository
   (its `config` file and its `data`, `keys` and `snapshots` folders), and its password.
3. **Open the repository**: QuickRest reads it without changing anything and shows how many
   snapshots it holds, from when to when, from which hosts and which folders.
4. **Make a plan of it**: the editor opens with the repository's place, its password as the
   plan's own key (added to the recovery kit), and the folders and filters of its newest
   snapshot that `BACKUP_ROOTS` allows.

Nothing in the repository changes until the plan's first backup, after which it also gets a
[recovery key](../admin/keys-and-recovery.md#recovery-kit). **The snapshots that were
there are not the plan's**: its retention leaves them alone, so a short retention never
removes years of history. To let the retention count them, use **Make them the plan's** on
the plan's page (admin, password again; not on append-only storages nor with
`PROTECT_SNAPSHOTS`): [what comes of it](restore.md#make-imported-snapshots-the-plans) is said first.

If the repository holds a QuickRest configuration and this install has no plans yet, the page
offers to bring every plan and storage back at once instead (see
[Keys and recovery](../admin/keys-and-recovery.md#bring-a-configuration-back)).

A repository at the top of its storage cannot be imported as it is: a plan's repository is a
folder inside its storage, so set the storage one folder above.
