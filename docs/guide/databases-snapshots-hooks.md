# Databases, filesystem snapshots and hooks

Three ways to back up data that changes while it is read: dump the database, read the files
from a filesystem snapshot, or run your own program before and after the backup.

| Data | Best way |
|---|---|
| PostgreSQL, MySQL, MariaDB | a plan of the [database](#database-dumps): its dump, never its files |
| Virtual machine disks, databases kept as files, anything large and busy on ZFS or btrfs | [filesystem snapshots](#filesystem-snapshots-zfs-btrfs) |
| Anything else (stop a service, flush a cache, dump another kind of database) | [hooks](#hooks) |

## Database dumps

A plan whose source is **A database** backs up the output of the database's own dump program,
streamed into restic: nothing is written on disk, and a dump that fails stops the backup, so
no snapshot ever holds half a database.

| Database | Dump program (one database / every database) |
|---|---|
| PostgreSQL | `pg_dump` / `pg_dumpall` |
| MySQL | `mysqldump` |
| MariaDB | `mariadb-dump` |

### Fields

| Field | Empty means | Notes |
|---|---|---|
| Database | — | PostgreSQL, MySQL or MariaDB |
| Where it runs | On this machine | or **in Docker**, or **in Podman** (see below) |
| Container | — | its name or ID, as `docker ps` shows it. The databases that containers of this machine run are under the field: a click fills in which one, where, and its user |
| Host | the local socket | a path is a socket folder; a name or address goes over TCP |
| Port | the program's own | |
| Database user | the user the dump runs as | |
| Password | none | kept encrypted with the other secrets; the dump gets it in its environment only (`PGPASSWORD`, `MYSQL_PWD`), never on its command line |
| Database name | every database | every database includes users and roles |
| Run the dump as | root | a user of this machine (or of the container) that the database lets in without a password, such as `postgres` |

A MySQL or MariaDB dump holds the tables, the views, the routines and the triggers, read in
one transaction (`--single-transaction`, so InnoDB tables are consistent without a lock), with every
letter there is (`--default-character-set=utf8mb4`). Up to 0.3.16 this was left to the dump program:
that of MySQL 5.7, or any where a `my.cnf` says `utf8`, wrote a `?` in the place of each emoji; and one
held to rows of 16 MB, as Debian does, failed at a larger one ("Lost connection to server"). The
events of the scheduler (`CREATE EVENT`) are dumped too when the plan's **Scheduled events
too** is on (`events: true` in a YAML file). It is off unless you turn it on, since the
database user then needs the `EVENT` privilege, and a dump without it fails.

The rows of the past that a table of MariaDB keeps when it is made `WITH SYSTEM VERSIONING` are not in the dump: those
of now are.

The snapshot holds one file, named after the database (the page shows "In the snapshot as
…"). To restore, download it and [load it](restore.md#restore-a-database) with `psql`, `mysql` or `mariadb`.

### What the database user has to see

What the database user may not see is not in the dump, and **MySQL and MariaDB say nothing of it**: without
`TRIGGER` the triggers, without `SELECT` on all of it the other databases, the users and the routines.
`root` sees everything, and so it is in a container. A user for the backups alone is made so:

```sql
CREATE USER 'backup'@'localhost' IDENTIFIED BY 'a long password';
GRANT SELECT, SHOW VIEW, TRIGGER, PROCESS ON *.* TO 'backup'@'localhost';
-- for the scheduled events too
GRANT EVENT ON *.* TO 'backup'@'localhost';
```

A plan of every database whose user sees only some of them ends with a warning.

PostgreSQL refuses the whole dump instead, and says what the user may not read. `postgres` reads everything. From
version 14 on a role for the backups alone is made so; it does not read the large objects, nor the rows that a
policy keeps apart (row-level security), and the dump of a database that has them fails:

```sql
CREATE ROLE backup LOGIN PASSWORD 'a long password';
GRANT pg_read_all_data TO backup;
```

### On this machine

Install the dump program of the **same major version** as the server. For PostgreSQL, the
simplest login is **Run the dump as** `postgres`: the server lets its own user in through the
socket without a password.

### In a container

The dump runs inside the container, with the container's own tools and of its own version.

- **Docker:** nothing more is needed.
- **Podman:** open its socket, which is root's alone: `sudo systemctl enable --now podman.socket`.
  The dump is asked there. `podman exec` would enter the container's namespaces itself, which the
  packaged service's sandbox forbids (no `CAP_SYS_ADMIN`, `RestrictNamespaces=true`): without the
  socket the plan editor says so when Podman is chosen, and the plan is not saved.

A dump that is cancelled or cut halfway saves nothing. Its program goes on inside the container
until it ends by itself: neither Docker nor Podman stops it.

The official images of PostgreSQL let their own user in from inside the container without a
password: **Database user** is then `postgres`, or what `POSTGRES_USER` says. Those of MySQL and
MariaDB ask for one: type it. The page says in which variable the container has it
(`MARIADB_ROOT_PASSWORD`), and QuickRest does not take it from there.

## Filesystem snapshots (ZFS, btrfs)

With **Back up from a snapshot (ZFS, btrfs)** on, just before the backup QuickRest takes a
read-only snapshot of the folders' filesystem and backs up from it: files that change during
the backup (databases, virtual machine images) are read as they were at one moment.

- **ZFS:** one `zfs snapshot` per pool, atomic across the datasets of that pool.
- **btrfs:** `btrfs subvolume snapshot -r` into `.quickrest-snapshots` at the subvolume's top.
  Subvolumes inside a backed-up folder get a snapshot of their own, so none is left out.
- The paths in the repository stay the same as without a snapshot: the next backup reads
  only what changed, and a restore puts files back where they were.
- The snapshots are removed after the backup, whatever its outcome; those of a run that was
  cut (a crash, a power cut) are removed before the next run of the same plan.
- `.quickrest-snapshots` is root's own folder, with mode 0700. In a folder that belongs to
  someone else (a home), anything else at that name (a link, a folder of theirs) stops the
  backup, which says so: remove it and the next backup makes the folder again.

### Allow it

restic then runs in a mount namespace of its own, where each snapshot is bound over its
folder. That needs `CAP_SYS_ADMIN`, and ZFS needs `/dev/zfs`: the packaged service's sandbox
gives neither, and the plan editor keeps the option off and says what is missing. To allow
it, add a drop-in (`sudo systemctl edit quickrest`) and restart the service:

```ini
[Service]
# A mount namespace for restic alone, where each snapshot is bound over its folder.
CapabilityBoundingSet=CAP_SYS_ADMIN
RestrictNamespaces=mnt
# ZFS only: the zfs program reaches the kernel through /dev/zfs, the one device let in.
PrivateDevices=false
DevicePolicy=closed
DeviceAllow=/dev/zfs rw
```

The lines add to the unit's own: every other protection stays. `CAP_SYS_ADMIN` is a wide
capability (root in the service may then mount), so it is not given unless asked.

Not available in the container image (no `zfs` or `btrfs` program), nor for a plan that backs
up a storage's folder or a database.

## Hooks

A plan can run programs at five moments:

| Hook | When | Its failure |
|---|---|---|
| Before the backup | once the backup has [its turn](schedules-and-retention.md#how-runs-share-the-machine), before restic starts | stops the backup, which is reported as failed (and the failure hook runs) |
| After a backup | after a backup that went well (with or without warnings), its retention and its copies | the operation ends as failed |
| After a failure | after a failed or cancelled backup (a failed before hook included) | written in the log; the operation stays failed |
| Before a restore in place | before a restore writes files back [where they were](restore.md#restore): after its own backup, when one is taken first, and once it has its turn | stops the restore: nothing is written (the hook after it still runs) |
| After a restore in place | after that restore, whether it went well, failed or was cancelled | the restore ends as failed; when it had failed already, its own error stays |

The two restore hooks are for what must not run while its files are replaced: stop a service
before, start it again after. They do not run for a restore into a folder.

### Where hooks come from

Hooks are **programs in the hooks folder**, chosen by name in the plan: never a command typed
in the page. The folder is `hooks/` in the configuration folder (`/var/lib/quickrest/hooks`
for the packages), or `HOOKS_DIR`.

A hook runs as root, so QuickRest refuses one that another user could change:

- a regular, executable file directly in the hooks folder;
- owned by root, not writable by the group or others, and so is its folder;
- the name made of letters, digits, dots, dashes and underscores (up to 64), not starting with a dot or a dash.

```bash
sudo install -o root -g root -m 0755 stop-app.sh /var/lib/quickrest/hooks/stop-app
```

Then choose it in the plan (Advanced → Commands before and after). Until a program is there,
the page says that none is set up.

### What a hook gets

No arguments, no shell, an empty environment except:

| Variable | Value |
|---|---|
| `QUICKREST_EVENT` | `before`, `after`, `failure`, `restore_before` or `restore_after` |
| `QUICKREST_PLAN_ID` | the plan's ID |
| `QUICKREST_PLAN_NAME` | the plan's name |
| `QUICKREST_REPO_NAME` | the repository's name |
| `QUICKREST_OPERATION_ID` | the operation's number in Activity |
| `QUICKREST_STATUS` | the operation's status so far |
| `QUICKREST_SNAPSHOT_ID` | the new snapshot's ID (after a backup), else empty |
| `QUICKREST_ERROR` | the error (after a failure, or after a restore in place that failed; `cancelled` when it was cancelled), with secrets masked, at most 2,000 characters |
| `PATH`, `LANG` | the service's `PATH`, and `C.UTF-8` |

A hook may run for 15 minutes at most; after a cancel, the failure hook and the hook after a
restore still run, for one minute at most. Its output goes to the operation's log (source **Hooks**).
A power cut runs none: a backup goes on at the next start, with its hooks from the first, so what it had
stopped starts again after it. With **Resume after a restart** off nothing starts it until the next
backup, nor what a restore in place had stopped until it is asked for again.
A hook has ended when its own program ends. What it started in the background goes on, and is not
waited for: start a service with `systemctl start` or `docker start`, or send the output of a
program started by hand elsewhere (`app >/dev/null 2>&1 &`), since nobody reads it any more.

### In the service's sandbox

Where a package or the install script put QuickRest, a hook runs in the [sandbox of the
service](../getting-started/install.md#what-the-service-is-allowed-to-do), as root with fewer powers. It starts and stops
services with `systemctl`, runs a command as another user (`sudo -u postgres …`), asks Docker, and writes in most
folders. Three things that work in a terminal do not in a hook:

- **`mount` and `umount`.** Have systemd do it: for `/mnt/nas`, with a line in `/etc/fstab`,
  `systemctl start mnt-nas.mount` and `systemctl stop mnt-nas.mount`.
- **Writing in `/etc`, `/usr` and `/boot`**, which are read-only there.
- **Leaving a file in `/tmp` or `/var/tmp` for others**: the service has both of its own. Use another folder.

A command that needs all of root's powers is started outside of it with `systemd-run --wait --pipe COMMAND`, and ends as
that command does.

### Example: a consistent copy of an SQLite database

```sh
#!/bin/sh
# /var/lib/quickrest/hooks/app-db: copy the app's SQLite database safely before the backup.
set -eu
sqlite3 /srv/app/app.db ".backup /srv/app/app-backup.db"
```

Choose `app-db` before the backup, and back up `/srv/app` with `app.db` left out (a pattern
`/srv/app/app.db`). Keep hooks short and idempotent: a retry of the backup runs nothing
again, but the next scheduled run does.

### Example: stop a service

The containers of a plan need no hook: [the plan stops them by itself](plans.md#while-their-files-are-read), and
for a shorter time. A hook is for what it does not reach: a service of systemd, a container of Podman that
systemd runs (Quadlet), something on another machine.

```sh
#!/bin/sh
# /var/lib/quickrest/hooks/wiki: stop the service "wiki" before the backup, start it after.
set -eu
case "$QUICKREST_EVENT" in
  before) systemctl stop wiki.service ;;
  *) systemctl start wiki.service ;;
esac
```

Choose `wiki` before the backup, after a backup and after a failure: the last one starts it again
when the backup fails or is cancelled. It is down for as long as the backup runs, its
[copies](plans.md#copies-3-2-1) included, and while one that failed waits for its next try. The first
backup and the first copy are the longest, days perhaps with a server far away: make them without the
hook.

### With QuickRest in a container

A hook runs in the container of QuickRest. It finds there what the image has, the shell and the usual small
programs (BusyBox), and nothing of the machine: no `docker`, no `systemctl`, no `sqlite3`. The folder is
`/config/hooks`, which is `./config/hooks` on the machine with the compose file of the guide.

To stop the containers of a plan it takes no hook, only
[Docker's socket](../getting-started/install.md#the-other-containers-of-the-machine) among the volumes: QuickRest
[does it by itself](plans.md#while-their-files-are-read). To run something inside one it takes the socket and a
client. Docker's own is one file that needs nothing else: `docker`, in the archive of its
[static binaries](https://docs.docker.com/engine/install/binaries/).

```bash
sudo install -d -o root -g root -m 0755 ./config/hooks ./config/bin
sudo install -o root -g root -m 0755 docker/docker ./config/bin/docker
sudo install -o root -g root -m 0755 cloud.sh ./config/hooks/cloud
```

```sh
#!/bin/sh
# ./config/hooks/cloud: a Nextcloud that tells whoever uses it to wait, for as long as the backup lasts.
set -eu
occ() { /config/bin/docker exec -u www-data cloud-app-1 php occ "$@"; }
case "$QUICKREST_EVENT" in
  before) occ maintenance:mode --on ;;
  *) occ maintenance:mode --off ;;
esac
```

Choose it before the backup, after a backup and after a failure, as above.
