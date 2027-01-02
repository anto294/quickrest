# Troubleshooting

What a message means and what to do, from the page that does not open to the backup that
fails. Start with the log: it usually names the cause.

```bash
journalctl -u quickrest -e              # the service (packages)
journalctl -u quickrest-update -e       # an update from the page
docker compose logs quickrest           # a container
less /var/log/quickrest/quickrest.log   # the log file (packages)
```

In the page: **Activity → Operations** (each operation's log and error) and, in advanced
mode, **Activity → Log**. Where the log of an operation does not say enough, its
[extended log](../guide/monitoring.md#the-extended-log) has each step of it: **Log** on the page of the plan, or
`sudo quickrest log ID --full`. **Settings → System** checks the install: programs, roots, disk
space, time zone.

An error has a code beside it, as QR-3003: press it in the page, or `quickrest explain QR-3003`, and it says what
the error means and what to do. [Error codes](../reference/errors.md) has all of them.

## The page does not open

| Symptom | Cause | Fix |
|---|---|---|
| The connection is refused or times out | the service is down, or a firewall | `systemctl status quickrest`; open port 28470 (`WEBUI_PORT`) |
| The log says `cannot listen on …: Address in use` | another program has the port | `sudo ss -ltnp 'sport = :28470'` names it: stop it, or give QuickRest another port (`WEBUI_PORT`). When it is a `quickrest` too, see [below](#a-second-quickrest) |
| The connection is closed at once | your address is outside `WEBUI_ALLOW` (private networks by default) | add your network to `WEBUI_ALLOW`; the log names refused addresses |
| The page refuses the name you typed | the name is not a LAN name nor in `WEBUI_HOSTS` (DNS rebinding protection) | add it to `WEBUI_HOSTS`, or use the IP address |
| The browser warns about the certificate | the self-signed certificate | accept it once, or set `TLS_CERT` and `TLS_KEY` ([how](network-and-https.md#https)) |
| "This connection is not encrypted" on the login page | you opened `http://`, on an install without `FORCE_HTTPS=true` | use `https://`, and add `FORCE_HTTPS=true` to the env file |
| Behind a proxy: every page says the proxy does not send `X-Forwarded-Proto`, and the API answers 403 `https_required` | the proxy speaks plain HTTP to QuickRest and does not say the browser came over HTTPS | send `X-Forwarded-Proto: https` from the proxy, or let it speak HTTPS to QuickRest ([how](network-and-https.md#behind-a-reverse-proxy)) |
| Behind a proxy: changes are refused ("did not come from this page") | the proxy changes the `Host` header | pass `Host` through ([how](network-and-https.md#behind-a-reverse-proxy)) |
| Behind a proxy: everyone is refused after a few wrong passwords | the proxy is not trusted, so everyone shares its address | set `WEBUI_TRUSTED_PROXIES` |

While the page does not open, `sudo quickrest status` still says how the backups go, and
`quickrest backup` and `quickrest restore` work ([Command line](../reference/cli.md)): they need
the service, not the page. When they do not answer either, the service is down.

## Logging in

| Symptom | Fix |
|---|---|
| The setup page asks for a code | it is in the log on the line `FIRST SETUP` (`sudo journalctl -u quickrest` shows it); a new one at every start |
| The setup page shows up again, on an install that has its plans | another QuickRest, that has none, answers at the port: [how to end it](#a-second-quickrest) |
| "Too many attempts: wait a few minutes" | 10 wrong passwords within 15 minutes from one address; wait, or log in from another address. Without wrong passwords, many logins at the same moment from one address: a program that sends many requests together does better with an [API token](people-and-sign-in.md#api-tokens) |
| One-time codes are refused | the clock of the phone or the server is off (check `timedatectl`); after 5 wrong codes, codes are refused for a while: use a recovery code |
| Forgot the password, lost the phone | see [Locked out?](people-and-sign-in.md#locked-out) |
| "You signed in, but no rule gives you a role here" | single sign-on worked, but no rule names you: an admin adds a rule for your group, username or email |
| Single sign-on: "Not reachable as given" | the issuer is wrong (it must match the provider's tokens exactly), or the provider's certificate is from your own CA (add it) |
| Everyone was logged out | QuickRest restarted (an update, a reboot): sessions live in memory |

## At start: Settings → System says

| Message | Meaning | Fix |
|---|---|---|
| `BACKUP_ROOTS` (or another root) is not set | nothing may be backed up (restored, stored locally) | [`sudo quickrest allow --restart FOLDER`](../reference/cli.md#allow-a-folder) |
| *path* can be changed by others than root | QuickRest writes there as root, so that user could have it write anywhere | `chown root` and `chmod 755` the folder (and those above it) |
| *path* cannot be written by the service | a restore over the files there fails: the disk is read-only, or it is `/etc`, `/usr` or `/boot`, which the packaged service keeps closed to itself | restore them [into a folder](../guide/restore.md#what-stays-closed) and move them by hand |
| QuickRest does not run as root | it may not read everything it backs up | run the service as root (the packages do) |
| The configuration of QuickRest is inside the container, and goes away with it | nothing of the machine is mounted at `/config`: after `docker compose down`, or an update with `docker run`, QuickRest would start empty | save the recovery kit, then [take it out](../getting-started/install.md#out-of-the-container) |
| There is nothing to back up yet: `/source` is not there | nothing is mounted where the folders to back up are looked for | mount them there, as `/home:/source/home:ro` |
| *name* is neither true nor false; is not a setting of QuickRest; begins and ends with quotes | a slip in the environment ([how it is read](../reference/environment.md)) | write it as the message says, and restart |
| The system knows no time zone of this name | the schedules go by UTC meanwhile | write `TZ` as the system does, `Europe/Rome` |
| The configuration could not be read | `config.json` is broken: nothing can be changed until it is fixed | restore a copy of the state (Settings → Configuration) or fix the file |
| N parts of the configuration were dropped | parts that do not pass the checks were set aside | the log lists them; fix and save them again |
| `PROTECT_SNAPSHOTS` is on | no snapshot is ever deleted | intended; remove the line to allow deletions |

If QuickRest does not start at all: with `SECRETS_KEY=vault`, Vault must answer at the start;
with `systemd-creds`, the credential must be there; a `WEBUI_PORT` that is not a number stops
it. The journal says which.

### A second QuickRest

`QuickRest is running already, on the configuration in …` is the answer to a second one on the same
folder, which does not start. The first goes on as before.

- **You typed `quickrest` alone**, or `docker exec quickrest quickrest`: that is the service itself. Write
  what you want to know after it, as in `quickrest status`. `quickrest --help` lists the commands.
- **Two containers have the same folder in `/config`**, or a container and a service of the machine, or two
  machines over NFS: give each its own, or stop one. When it is a machine that died, its NFS 4 server holds
  the folder for it a minute or two more: QuickRest, which systemd or Docker starts again, then goes on by
  itself.

Up to 0.3.13 it started, and one that was started then may still be running:

- **In a container** it makes every scheduled backup once more, and removes snapshots by the retention that
  the plans had when it started. To see whether there is one, `docker top quickrest`: it shows `quickrest`
  more than once, not counting `quickrest gateway`. `docker restart quickrest` ends it.
- **Where a package or the install script put it**, `quickrest` typed at the console of the machine, or sent
  to it by `ssh`, started one with an empty configuration of its own, in `/config`. It makes no backup, but it
  takes the port when the service stops for a moment: the page then asks for a setup code, as if QuickRest
  were new. In `pgrep -a quickrest` the service has its whole path, as `/usr/bin/quickrest`, and that one is
  `quickrest` alone. End it with `sudo kill` and its number: the page is back within a minute. Then delete
  `/config`, if nothing else of yours is there.

## Backups and other operations

Each failed operation shows its error, and a hint when QuickRest knows the cause:

| Hint | Fix |
|---|---|
| The repository is locked by a run that did not end | after a power cut, or a restic that was killed. Its lock is removed by the first operation that meets it once it is 30 minutes old, after 6 minutes more to see that no live run renews it (the log of the operation says so); to go on sooner, **Unlock** on the plan's page (Repositories) or `sudo quickrest unlock PLAN`, once nothing else runs on it |
| The key does not open the repository | **Change the key** on the plan's page (Repositories): when the repository has a recovery key, it is opened with that one and gets a new key ([how](keys-and-recovery.md#while-a-key-changes-and-after)). Otherwise the key was changed outside QuickRest |
| The server did not answer | is it on and reachable from this machine? Test the storage; Wake-on-LAN for a machine that sleeps |
| The server's certificate is not trusted | trust it in the storage's **Certificate**, or check its name and date |
| The proxy does not answer, does not connect to the server, or asks for a login | [the proxy](network-and-https.md#getting-out-through-a-proxy) of the service's environment is what failed, not the storage. A server of your own network has to be in `NO_PROXY`, or the proxy is asked for it |
| The storage is full | free some room, prune, keep fewer snapshots ([retention](../guide/schedules-and-retention.md)), or move the plan. With not a byte left a prune cannot write its lock there: free a little from outside first. What is in it [can be restored](../guide/restore.md#when-the-storage-is-full-or-read-only) all the same |
| The storage is read-only | a disk or a share that is mounted so, or a disk with errors, that the system made read-only (`dmesg` says it): [restore what you need](../guide/restore.md#when-the-storage-is-full-or-read-only) first, then look at the disk. No backup can go there until it can be written again |
| Permission refused | the login's rights on the storage, or QuickRest's on the folders |
| The address would be too many folders deep (REST server) | shorten the plan's folder in the storage, or the storage's address: [two folders at most](../guide/storages.md#rest-server-two-folders-at-most) |
| SFTP: "The server's host key is not trusted yet" (`couldn't parse known_hosts_file`, `knownhosts: key is unknown` in the log) | the storage keeps no host key for the server: open it and, under *Server's host key*, [get it from the server](../guide/storages.md#sftp-the-servers-host-key) |
| SFTP: "The server shows another host key than the one kept" | the server was reinstalled or its keys changed, or something stands in its place: only in the first case, remove the key in the storage and [get it again](../guide/storages.md#sftp-the-servers-host-key), comparing the fingerprint |
| SFTP: "The server refused the login" (`unable to authenticate`, `unexpected message type 51` in the log) | check the user, the password or the key |

Other common cases:

| Message | Fix |
|---|---|
| The repository is not where it should be | a disk not mounted? mount it and test again; an emptied folder? **Create the repository again** (the old snapshots are not brought back). When the storage is lost and there is a copy, [let it take its place](#a-storage-that-is-lost) |
| Testing a storage: the server does not answer, refuses the connection, or its name is not known | the message names the address tried: is the server on, does it listen on that port, is the name right? [The three cases](../guide/storages.md#test-it-the-green-dot) |
| The server refused the login | the password or the key that the storage has is wrong, or was changed on the server: **Edit** the storage, write the new one and test it. A backup that waits for its next try is then made at once |
| There is no share (or no bucket) with this name | the first folder of the plan's **Folder in the storage** has to be [a share of the server, or a bucket](../guide/storages.md#buckets-and-shares-the-first-folder) that is there |
| The storage does not show this login what is at its top | so it is with [a key for one bucket](../guide/storages.md#a-key-for-one-bucket), and with a login kept to one folder: go on, and make the plan there |
| The test took too long | the server is there and what was asked of it goes wrong again and again: between brackets is what it said last |
| The disk or the share its folders are on is not mounted | mount it, and back up again; the older backups are all there ([what happens](../guide/plans.md#when-a-disk-is-not-mounted)) |
| The folder does not answer, or: backed up without some of its folders, that do not answer | it is on a share (NFS, SMB, SSHFS) whose server is off, or cannot be reached from this machine: `ls` on that folder stands still too. Start the server, and it goes on by itself at the next backup ([what happens](../guide/plans.md#when-a-share-does-not-answer)). When the share is gone for good, unmount it (`sudo umount -f -l /mnt/nas`), restore what you need of it, and take its folder out of the plan ([why in this order](../guide/plans.md#when-a-disk-is-not-mounted)) |
| The service takes this sign-in no more (Google Drive, Dropbox…) | the access was withdrawn, or it ended: **Edit** the storage, **Sign in again** ([more](../guide/cloud-drives.md#when-it-does-not-work)) |
| The Google Drive API is off in the project of your access | [turn it on](../guide/cloud-drives.md#3-turn-on-the-google-drive-api), and test again in some minutes |
| Its disk is not plugged in | a USB disk storage: plug it in; with "Back up when it is plugged in" the plan runs then |
| The disk is still mounted after its backups | something looks at it so often that it is never idle, as GNOME does every minute: in its line of `/etc/fstab` write `x-systemd.idle-timeout=20s` (it was `1min` up to 0.3.14), then `sudo systemctl daemon-reload`, and restart its automount with the second command that the page gives, with `restart` in place of `start`. A monitoring agent that measures every disk has to leave that folder out |
| The disk where the files go is full | a restore stopped halfway: choose a folder on a disk with more room; the [preview](../guide/restore.md#the-preview) says how much there is |
| Some files could not be written. All the others are in their place | a restore met a file that it may not write, as one made immutable (`lsattr`), or a folder closed to root, as on a share of NFS: the reason names the first, the log the others. Put it right, and restore those files again |
| The files are there, but not all that goes with them | nothing is missing of the files: the disk or the share that they went to keeps no owners, permissions or links ([more](../guide/restore.md#restore)) |
| The folder of the storage could not be downloaded | the reason says what the storage answered. Some files that it does not give stop nothing: [they are named](../guide/plans.md#a-folder-of-a-storage) |
| A disk of this machine is full | the one with QuickRest's working files, `/var/lib/quickrest`, the copy of a storage (`STAGING_DIR`) or a file prepared for download (`DOWNLOADS_DIR`): free some room there; the log says which folder |
| Something of another kind stands in the way | a restore, or its preview, found a file or a link where the backup has a folder (one moved to another disk since, with a link in its place), or a folder where it has a file: the reason names it. Move it away and ask again |
| The disk or the share where the files go is not mounted | mount it, then restore ([what happens](../guide/restore.md#when-the-disk-is-not-mounted)) |
| The files would be inside the container | nothing of the machine is mounted at the folder of the restore: mount one there, or have them written all the same and copy them out of it (`docker cp`) before it is made again |
| Backed up, but inside the container | nothing of the machine is mounted where the storage is: the next update of the image takes the backups away. [Take them out of it](../getting-started/install.md#out-of-the-container) |
| Backed up, but another QuickRest backs up this plan too, in the same place | a copy of this machine still runs, or the old one after a move: [find it and stop it](#two-machines-with-the-same-plans). Nothing is removed meanwhile |
| Backed up, but there is no file in it, and there never was one | the folder of the plan is empty: is it the right one, and is what should be there mounted? If it is meant to be so, open the plan and save it |
| The disk is plugged in but not mounted | add the `/etc/fstab` line the page gives and start its automount ([how](../guide/storages.md#usb-disks)) |
| QuickRest cannot write its history | the disk that holds its configuration (`/var/lib/quickrest`) is full or read-only: no operation starts, and a notification says so once. Free some room: the scheduled backups missed meanwhile start by themselves within a minute (with **Make up a missed run** on, as it is unless changed) |
| The history of the operations was damaged | `history.db` could not be read, as after a power cut or on a disk that is failing. QuickRest keeps it as `history.db.broken` and goes on with a new one: what is lost is the list of what ran, never a backup. Look at the health of that disk (`smartctl -a /dev/sda`), and at the plans once each has run |
| Already queued or running | the same run is waiting or running: see Activity |
| Waiting for a download from it to end | somebody downloads from that repository in the page, or left a download paused in the browser: a prune, a check or a deletion comes after it. The backups go on meanwhile, and a download that stands still for an hour ends by itself |
| The repository is busy with an operation that needs it alone | a prune, a deletion or a console command is running on it: wait for its end, or stop it in Activity (a prune is made again at its next time) |
| The hook must be root's and not writable by others | `chown root:root` and `chmod 755` the hook and its folder ([rules](../guide/databases-snapshots-hooks.md#where-hooks-come-from)) |
| The dump has only the databases that its user may see | the plan is for every database, and its database user has rights on some of them alone: use `root`, or [a user who may read them all](../guide/databases-snapshots-hooks.md#what-the-database-user-has-to-see); or write the **Database name** in the plan |
| Unknown table 'COLUMN_STATISTICS' in information_schema | the `mysqldump` of this machine is the one of MySQL 8, and the server is MariaDB or an older MySQL: install the dump program of the server (`mariadb-client`), or, where it runs in a container, have the dump made [there](../guide/databases-snapshots-hooks.md#in-a-container) |
| This install cannot run a dump inside a Podman container | open Podman's socket: `sudo systemctl enable --now podman.socket` ([why](../guide/databases-snapshots-hooks.md#in-a-container)) |
| A container that was stopped for its files does not run again | the log of the operation says which one, and what Docker answered: a port that something else took meanwhile, a network that is gone. QuickRest goes on trying, each minute at first and then each half an hour, for a day; `docker start NAME` once what was wrong is put right ends it |
| Backed up, but some of its containers ran while their files were read | the log says why one [could not be stopped](../guide/plans.md#while-their-files-are-read): started with `--rm`, of a swarm, started by somebody in the middle, as a program that looks after them may do |
| Backed up, but its containers went on before all of their files were read | the time that the plan gives them was over. The next backup has less to read; else give them more minutes (advanced mode), or read from a [filesystem snapshot](../guide/databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs) |
| Nothing was restored: a container that uses these files could not be stopped, or is paused | the log says which one, and why. Stop it by hand (`docker stop NAME`, after `docker unpause NAME` when it is paused), and restore again |
| A plan's containers keep something that no plan backs up, or are gone | the plan's page and `quickrest containers` say what: back it up too, or leave it out by name ([how](../guide/plans.md#containers)) |
| Backups from snapshots are not available | the service needs a drop-in ([how](../guide/databases-snapshots-hooks.md#allow-it)) |
| The storage is append-only: nothing is deleted from here | intended: use **Maintenance with a login…** |
| There is no repository at this address | its disk is not mounted, or its folder was emptied: mount it and test the plan again. If it is lost, [let a copy take its place](#a-storage-that-is-lost) |
| No configuration could be read with this kit | it says why of each storage and repository. A login or a certificate that changed after the kit was saved: add that storage as it is now, and try again. A wrong password in every repository: the global key was changed since, look for a newer kit; without one, the recovery keys of this one still open the backups: [import each repository](../guide/plans.md#import-an-existing-repository) with its own. Else [go on by hand](keys-and-recovery.md#bring-a-configuration-back) |
| The check found errors in the repository | [check it again, then repair it](#a-damaged-repository) |
| The repository had lost parts of some files, and they were stored again | what a repair took away, or a lost index: the backup is whole. [Check the repository](#a-damaged-repository) for what else is missing |
| The backup is not complete | files that vanished or could not be read during the backup, or [downloaded](../guide/plans.md#a-folder-of-a-storage) from the storage that the plan backs up, or folders of the plan that are not there: the reason names the first ones, the log the others. While an older backup has such a folder, the retention removes nothing ([why](../guide/plans.md#when-a-disk-is-not-mounted)) |
| The last backup lacks something that older ones may have, so nothing is removed | the retention was asked for while the last backup has no disk, folder or files that were there: put it right and back up again, or [say that it is so](../guide/plans.md#when-a-disk-is-not-mounted) |
| The newest snapshot is dated later than now, so none was removed | the clock of the machine is wrong (`timedatectl`), or it was when that snapshot was made: the reason names both times. With the clock right, delete the snapshots dated so, on the plan's page or with `quickrest delete-snapshots`: until then each new backup would be older than they are, and the first to go |
| `/config cannot be written by uid 0`, and the container does not start | where SELinux is on (Fedora, RHEL), add `label=disable` to its options ([why](../getting-started/install.md#container-docker-podman)). With another number, `user:` is in its options: give the folder to that user |
| The system does not let QuickRest stop its own programs | a Podman container where AppArmor is on: take `no-new-privileges` out of its options and make it again; if it says so all the same, add `apparmor=unconfined` ([why](../getting-started/install.md#container-docker-podman)) |
| A plan is late | its last scheduled run did not happen: QuickRest was stopped (a missed run is made when it starts again, with **Make up a missed run** on), the plan waited behind limits, or its disk was away |

### Two machines with the same plans

"Backed up, but another QuickRest backs up this plan too, in the same place": the repository has snapshots of
the plan that this QuickRest did not make. It happens when a machine is copied with its configuration, and both
go on: a container or a virtual machine that was cloned to try something, the old server left on after a move.
The two make each backup once each, at the same hours, and the retention counts them together: with an empty or
an old folder on one of them, its snapshots would take the place of the good ones. So nothing is removed while it
lasts, on either side.

1. **Find the other one.** The log of the backup names the last snapshots that were not made here, with the
   machine and the number of files. The name may be the same one, on a copy.
2. **Stop it**, or pause its plans: **Pause** in the list of its plans, or `sudo quickrest pause PLAN`.
3. **Delete its snapshots**, on the machine that is to go on: on the plan's page, **Choose them** in the notice over
   the list takes all of them, then **Delete**. There, and in `quickrest snapshots PLAN`, each says *Not made here*.
   Both machines say it, each of the other: on the one that you stop, delete nothing, for those are the good ones. To
   keep them instead, open the plan and save it: from then on they count as its own.

The next backup applies the retention again. A machine that was brought back to an earlier day, from a backup or
a snapshot of the whole machine, is another matter: it has made the snapshots of the days in between itself,
and nothing is said of them.

Up to 0.3.13 nobody said it. If you have cloned or moved a machine with QuickRest, look once at the latest
snapshots of its plans: they should have the files that you expect.

### A storage whose lists are late

Most storages list a file as soon as they have it, and no longer once it is deleted. Some do so only after a while,
seconds or minutes: now and then a cloud drive, OpenStack Swift, a server that looks into each new file for viruses. For
restic a file is there when it is in the list. QuickRest waits for such a storage, for five minutes at most, and the log
of the operation says it:

- **A new snapshot that is not shown yet** is waited for by a prune, a check and a copy. Without it a prune does not begin
  (QR-4019), a copy is made without it (QR-4059), and a check says that it is not there (QR-4058).
- **A file that is listed and was deleted** is waited for by all that uses the repository, the page excepted, which says
  QR-4064 at once: try again in some minutes.

If it is so every time, give the prune and the check of the plan an hour well after that of the backup, and not one right
after the other. What stays so for an hour is another matter: the storage has lost a file. A snapshot is in the next
backup again; of the index, `repair index` in the [restic console](../guide/plans.md#restic-console) makes another one.

### A damaged snapshot

A snapshot is a file of some hundred bytes in the folder `snapshots` of the repository. A power cut while the storage
wrote it, or a disk that fails, may leave it empty or wrong. restic then works with none of the others unless it is
told which, by name. QuickRest does so: the backups and the copies go on, each with a warning, and the other snapshots
can be listed, restored and tested. The retention and the prune wait, for they would go by what they do not see.
What only the damaged one had is as good as lost: it is in the repository until the next prune, but nothing says any
more which files those are (restic's own `recover` looks for them).

Take it away in the [restic console](../guide/plans.md#restic-console), with its name from the page or from the log in
the place of `1a2b3c4d`, then press **Check now**, for other files may be damaged too:

```bash
repair snapshots --forget 1a2b3c4d
```

With [delayed deletions](safeguards.md#delayed-deletions) or [`PROTECT_SNAPSHOTS`](safeguards.md#protect_snapshots) the
console refuses it, and so does an append-only storage. Delete that one file in the storage itself then: it is in the
folder `snapshots` of the repository, and its name begins so.

Up to 0.3.17, where restic's cache on the machine did not have that snapshot, none of the repository could be listed, and
no backup was made there until it was repaired.

### A damaged index or key

Three more kinds of files stop restic when one of them is damaged, as by a power cut while the storage wrote it. QuickRest
says which it is:

- **The index** says where the data are. Nothing can be backed up nor restored until it is made again from the data, by
  which nothing is lost: `repair index` in the [restic console](../guide/plans.md#restic-console), or
  `sudo quickrest restic PLAN repair index`. Then press **Check now**.
- **A key.** Each repository has more than one, each in a file of its folder `keys`: your own, and that of the
  [recovery kit](keys-and-recovery.md#recovery-kit). One that is damaged shuts the others out. Move it out of the
  repository, in the storage itself: of `LoadRaw(<key/1a2b3c4d5e>)` it is the file whose name begins with `1a2b3c4d5e`.
  If it was the only one, nothing opens the repository any more.
- **The file `config`**, which was written once, when the repository was made. Bring it back from a backup or a snapshot
  of the storage itself. Without one the repository cannot be opened any more.

What cannot be opened any more is in the [copies](../guide/plans.md#copies-3-2-1) of the plan, and
[one of them can take its place](#a-storage-that-is-lost).

### A damaged repository

A disk that fails, a server that loses files or a cable may damage what is in a storage. A backup does
not see it: it does not read again what is there. The checks and the
[restore tests](../guide/restore.md#restore-tests) do. When one of them finds something wrong the plan is
**Errors found**, and the dashboard is red until the same goes well. The backups go on meanwhile: what
they add is whole, and what is damaged stays so.

A storage that did not answer, or refused the login, is no damage: the check says that it could not look at all
of the repository, and why, and the plan is **Not proven** until the next one goes well. There is nothing
to repair then, though restic's own words in the log say how. Up to 0.3.17 it was told as damage.

Where the storage shows **no snapshot at all**, though backups were made there, the check says that, and a prune does not
begin. The folder `snapshots` of the repository was moved, or the login may not read it any more: many storages say
then that there is nothing. Put it right in the storage, and check again; the backups are there as they were.

Where it shows some, and **not the last one that was put there**, the check ends with a warning, and a prune does not
begin. A [storage whose lists are late](#a-storage-whose-lists-are-late) has it some minutes later: check again. Otherwise somebody deleted that
snapshot in the storage or with restic itself, the storage was brought back to an earlier day, or it lost the file.
Make a backup: it has all the files, and the prune goes by that one from then on.

1. **Check it again**, with **Check now** on the plan's page (Repositories) or `sudo quickrest check
   PLAN`. Only errors that stay are damage. A disk with a loose cable may look the same, and so may a
   server that was starting again behind a proxy: a repair would then take away good data with the bad.
2. **Look at what is under it**, before anything else is written there: the disk
   (`sudo smartctl -a /dev/sdX`), its cable, the server. If the disk is failing, first copy the whole
   storage to another one, and give the storage its new address.
3. **Read the whole of it once**, to know all that is wrong: `check --read-data` in the
   [restic console](../guide/plans.md#restic-console), or `sudo quickrest restic PLAN check --read-data`.
   It takes as long as downloading the repository.
4. **Repair it**, in the console or as below. The log of the check names the packs that are damaged:

   ```bash
   # Files that are gone, or an index that is damaged:
   sudo quickrest restic PLAN repair index
   # Packs that the log names: what can still be read of them is kept.
   sudo quickrest restic PLAN repair packs ID...
   ```

5. **Back up the plan.** The files that are still on this machine are stored again, and the older
   snapshots that had them are whole again too. The backup ends with a warning that counts them.
6. **Check it again.** What is still missing is of files that are only in older snapshots:

   ```bash
   sudo quickrest restic PLAN repair snapshots --forget
   ```

   writes those snapshots again without the parts that are lost: a file of them may then be shorter, or
   empty, and the log names each one. A check after it goes well.

A plan with a [copy](../guide/plans.md#copies-3-2-1) has the same snapshots there, whole: restore from the copy
what is lost here. A repair of the repository leaves the copies as they are, and what it wrote again is not copied to
them. Up to 0.3.16 it was, beside the good ones, and the retention could then keep it in their place: with such a
version, update QuickRest before the last step.

To have every snapshot whole in both again, [let the copy take the place of the repository](#a-storage-that-is-lost)
instead of repairing it. Then, in **Edit → Where**, take the damaged one out of the plan and **Add a copy** in another
folder: the next backup brings everything there. It takes as long as a first copy.

When it is a copy that is damaged, the steps are the same, with `--copy STORAGE` after `check` and after `restic`.
After the last one the next backups bring there again, from the repository, the snapshots that it has whole.

An [append-only storage](safeguards.md#append-only-storages) refuses a repair from QuickRest: it is made on
its server, with restic.

### A storage that is lost

A disk that died or a server that is gone takes what was only there. A plan with a
[copy](../guide/plans.md#copies-3-2-1) on another storage still has every snapshot in it, and restores
from it at once: choose the copy over the list of the snapshots, or
`sudo quickrest restore PLAN PATH --copy STORAGE`.

To go on, **let the copy take the place of the repository**:

- **In the page**: **Use the copy**, in the notice that says that the repository is not where it should be.
  When the storage does not answer at all, on the plan's page, **Repositories**: **More** beside the copy,
  then **Make it the main repository**.
- **In the terminal**, for the plan Documents and its copy on the storage Cloud:

  ```bash
  sudo quickrest use-copy Documents Cloud
  ```

The page says first what the copy has, and which snapshots, if any, are only in the other. From then on the
plan backs up there, and reads only what changed. The repository of before stays, as a copy, so that the plan
has two of them again:

- **A new disk in the place of the old one**: once it is mounted there, **Create the repository**, in the
  notice about the copy (`sudo quickrest test Documents --copy Disk --create`). The next backup brings every
  snapshot to it.
- **Another storage**: in **Edit → Where**, take that copy away and **Add a copy** on the new one.
- **The server comes back**: nothing to do, the next backup copies there what it lacks.

After that the two may change places again, in the same way.

> [!IMPORTANT]
> While a copy has the snapshots, do not create the repository again, empty, to go on with it: it would have
> none of them, and the next backup would send every large file to the copy once more, beside the one it has,
> since a new repository cuts the files in other pieces.

A plan of the [configuration as code](config-as-code.md) is changed in its file: `storage` and `path` become
those of the copy, and the other place goes in `replicas`. The two need the same key then. If the copy has one
of its own, give it the global one first: `sudo quickrest change-key Documents --copy Cloud --global --yes`.

Without a copy the snapshots are gone. The files on this machine are not: **Create the repository**, on
the plan's page, begins again from zero.

## Configuration as code

| State in Settings → General | Fix |
|---|---|
| Refused: nothing in it was applied | the dashboard and the log list each problem; `sudo quickrest config check FILE` shows them too |
| Applied in part | a change could not be saved (a full disk, something changed in the page at that moment) and those after it were not made: the log says which, and `sudo quickrest config apply` tries again |
| File missing | the file named by `CONFIG_AS_CODE` is not there |
| "The file of configuration as code sets this" | change it in the file, then `sudo quickrest config apply` |

A file or secret file that is not root's, or that others may write, is refused. See
[Configuration as code](config-as-code.md).

## Notifications

| Symptom | Fix |
|---|---|
| The test fails with an address on this machine | notifications may not go to loopback (`localhost`, `127.0.0.1`): use the machine's LAN address or name |
| Email: refused | the port and encryption must match (465 with TLS, 587 with STARTTLS); STARTTLS is required, never skipped |
| Telegram: no chat | write to the bot first, or add it to the group; the chat of a group starts with `-100` |
| Nothing arrives | **Notify** may be set to Never; the dashboard and `quickrest status` say since when none has gone through, and why; the log (source Notifications) names each. One that could not be sent is tried again for a day |

## Updates

| Symptom | Fix |
|---|---|
| "Update now" is not offered | only installs from the package repository (apt, dnf, pacman), with `UPDATE_FROM_UI=true` |
| The update does not start | `sudo systemctl enable --now quickrest-update.path` |
| "The package repository had no newer version yet" | the repository looks for new releases once a day: try again later |

## Reporting a bug

Open an issue with the bug form: the version (`quickrest --version`), what you did, what
happened, and the log lines around it. Leave out passwords, keys and addresses. A security
problem goes privately: see [SECURITY.md](../../SECURITY.md).
