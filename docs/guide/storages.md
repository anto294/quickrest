# Storages

A storage is a place repositories live in. One storage serves many plans; each plan has its
own repository in a folder of it. This page covers adding, testing and tuning storages, USB
disks, append-only storages, and how fit each kind is for backups.

## Kinds

| Kind in the page | Kind in the API | Where | Secrets |
|---|---|---|---|
| Local folder | `local` | a folder of this machine inside `REPO_ROOTS`: a disk, a mounted NAS share | none |
| USB disk | `local` with `disk_uuid` | a disk plugged in when needed, found by its filesystem's UUID | none |
| REST server | `rest` | a restic REST server (`rest-server`), http or https | `RESTIC_REST_USERNAME`, `RESTIC_REST_PASSWORD` |
| Any provider | `rclone` | any rclone backend: SFTP, S3, B2, Azure, GCS, Swift, WebDAV, SMB, cloud drives… | the backend's secret options |

The provider grid (**Storages → Add a storage**) is grouped as **This host**, **Servers**,
**Object storage** and **Cloud drives**, with a search over 50+ providers. Its forms are built
from rclone's own description of each backend: the common options first, the rest under
**Advanced options**, each with rclone's help text.

rclone options that would run a program or read a file of the host are refused, whatever the
form or the API sends.

## Add a storage

1. **Storages → Add a storage**, pick the kind or provider.
2. Give it a **name** (shown in the page, for example `NAS` or `Backblaze`).
3. Fill in the connection:
   - **Local folder**: the folder, inside `REPO_ROOTS` (the page lists them).
   - **REST server**: its address, for example `https://backup.example.com:8000/`, and its
     username and password if it asks for them. A login written in the address, as restic
     takes it (`https://user:password@backup.example.com:8000/`), is moved to those two fields
     when the storage is saved: everyone who logs in can read an address.
   - **A provider**: its fields. Secret fields (passwords, keys, tokens) are **write only**:
     once saved they are never sent back ([how to change one](#changing-a-saved-password)). A
     secret goes on one line, but two kinds are pasted as they are, on their lines: an SFTP
     server's private key ([below](#sftp-signing-in-with-a-key)), and JSON, such as a Google
     service account's key or a Box app's `config.json`, which QuickRest puts on one line.
     A login written in the address of a WebDAV server is moved to its **user** and **pass**
     fields, as a REST server's.
     An FTP account without a password is reached with the password left empty; for the
     user `anonymous`, QuickRest then sends `anonymous@`, as FTP programs do.
4. **Save and test.**

Services that sign in through a browser (Google Drive, Dropbox, Box, pCloud…) are signed in to
from the form, with nothing to install: [Google Drive and other cloud drives](cloud-drives.md)
has it step by step. Jottacloud signs in with a personal login token from its security
settings: QuickRest uses it once and keeps only the access it gets.

### Changing a saved password

A saved password, key or token never shows again; its field says that there is one.

- **Leave the field empty** to keep it, **type** a new one to replace it, or press **Remove the
  one saved** under it to have none.
- **With another server it is asked again.** When the host of the address changes, or an
  address goes from `https://` to `http://`, the storage is saved only once each saved secret
  is typed again (in its field, or in the new address of a REST server) or removed: what was
  given for one server is never sent to another by mistake.
  Another port or folder of the same server keeps them.
- A **proxy** with a login (`socks_proxy` or `http_proxy` of SFTP and FTP, as
  `user:password@proxy:1080`) is kept among the secrets, whole. The other kinds go through
  [the proxy of the machine](../admin/network-and-https.md#getting-out-through-a-proxy).

The same holds for the password of the email server, for that of a plan's database, and for
the client secret of single sign-on.

## Test it: the green dot

**Test** connects with the saved settings and checks that the storage can hold repositories.
The result stays next to the storage:

| Dot | Meaning |
|---|---|
| Green, "Works" | Connected with these settings; or a **Local folder** that is not there yet, inside one that is: the first plan makes it |
| Red, "Fails" | The last test failed: the error says why, with a hint |
| Gray, "Not checked" | Never tested with the settings saved now |

For a storage on a server (a REST server, or SFTP, FTP, WebDAV and the clouds through
rclone), a server that cannot be reached is said so, with the address tried:

- **does not answer**: nothing came back in 20 seconds. The server is off, or something on the
  way, such as a firewall, drops the connection;
- **refuses the connection**: nothing listens on that port, or a firewall refuses it;
- **is not known**: the name is not found. Check how it is written, and the DNS.

One that is reached may still **refuse the login**: the user, the password or the key is not right, or
no longer is. Whatever else goes wrong is told in the words of the server, between brackets.

Changing the settings makes the dot gray again until the next test. Operators may test a
storage; only admins change it.

**Browse the storage** lists its folders, to pick where a plan's repository goes.

## REST server: two folders at most

restic's own REST server takes at most two folders in the address of a repository. The folder
of the storage's address and the plan's **Folder in the storage** count together:

| Storage's address | Folder in the storage | Folders | |
|---|---|---|---|
| `https://backup.example.com:8000/` | `nas/documents` | 2 | works |
| `https://backup.example.com:8000/nas` | `documents` | 2 | works |
| `https://backup.example.com:8000/nas` | `home/documents` | 3 | the server answers 404: the repository cannot be created |

The plan's editor warns while the folder is written, unless a repository already answers
there, and the plan's page says it when the repository could not be created. It is a warning,
not a refusal: with a proxy before the server that takes some of the folders away, a longer
address may work.

## Buckets and shares: the first folder

On some kinds of storage the first folder of a path is not one that a backup can make: it is one of
the things that the service keeps its files in, and it has to be there already.

| Kind | The first folder is |
|---|---|
| S3 and its compatibles, Backblaze B2, Google Cloud Storage, Oracle, QingCloud, Storj | the bucket |
| Azure Blob Storage, OpenStack Swift | the container |
| SMB / CIFS | the share |

So a plan's **Folder in the storage** is `my-bucket/documents`, or `backup/documents` on a NAS with a
share named `backup`. It is proposed like that: in the bucket or the share that the other plans use
there, or in the only one there is. Where there are more, the page shows them, and a click puts the
folder in one. A storage with plans in more than one bucket is fine.

A cloud login that may make buckets makes one that is not there, with its first plan. It is better made
in the service's own page, where its region and its settings are chosen.

### A key for one bucket

The login of a cloud is best kept to what the backups need: a key that works in one bucket, as an AWS
policy, an application key of Backblaze or a token of Cloudflare R2 can be. It has to be allowed to
list, read, write and delete what is in that bucket, and nothing else: restic removes its own locks, and
what a prune frees. In a policy of AWS that is `s3:ListBucket` on the bucket, and `s3:GetObject`,
`s3:PutObject` and `s3:DeleteObject` on what is in it; on Cloudflare R2, a token of *Object Read & Write*.

Such a key is often not allowed to list the buckets, which is what the test of a storage asks for. The
first test then says that **the storage does not show this login what is at its top**. Go on: write
the bucket first in the folder of the plan. Once the plan is made, the storage is tested in that
bucket, and the dot is green.

## Concurrency and limits

These are in advanced mode, on the storage's form.

| Setting | Default | Meaning |
|---|---|---|
| Operations at once | 4 for a local folder, 2 for the others (1 to 32) | Heavy operations (backups, prunes, checks, restore tests) running on this storage at once; the others wait in the queue |
| Upload limit (KiB/s) | 0, no limit | restic's and rclone's upload rate to this storage |
| Download limit (KiB/s) | 0, no limit | the same for downloads |
| Limits only from … to … | empty: always | the limits hold only within this window of the day (`HH:MM`); a window may cross midnight |
| Connections at once | restic's own (2 for a local folder, 5 for the others) | files restic sends or reads at once (1 to 64); more help a distant cloud storage |

The whole node also has a limit: **Settings → General → Heavy operations at once** (default 4).
A plan waits until both its storage and the node have room.

An rclone storage slows down and speeds up at the window's edges even during a long backup;
the other kinds keep, for a whole run, the limit that held when it started.

## Wake-on-LAN

For a machine that sleeps (a NAS, a backup server): QuickRest sends it a magic packet before
each operation and waits until it answers on its port.

| Field | Default | Meaning |
|---|---|---|
| MAC address | empty: off | the machine's network card |
| Broadcast address | `255.255.255.255` | the broadcast address of its network, when a router forwards it |
| Wait at most (seconds) | 120 (10 to 900) | how long the machine has to answer; the operation goes on after that |

For a local folder on a network mount, QuickRest cannot tell when the machine is up: it waits
the whole time set.

## Certificates

A REST server at an https address, and rclone storages (WebDAV, an S3 of yours…), may use a
certificate of their own (self-signed, or signed by your own authority). The storage's
**Certificate** section trusts it besides the public authorities:

- **Get it from the server**: QuickRest fetches the certificate the server shows, with its
  SHA-256 fingerprint. Trust it only if the fingerprint is the server's own: compare it with
  `openssl x509 -noout -fingerprint -sha256 -in <its certificate>` on the server, since someone
  between here and the server could show another.
- **Import a file** or **Paste as text** (PEM).

The page shows each certificate's name, issuer and end date. A certificate of a public
authority (Let's Encrypt) needs nothing.

## SFTP: the server's host key

An SFTP storage connects only to a server that shows a host key it keeps. A key is never
trusted on the first connection: someone between here and the server could show their own.

In the storage's form, under **Server's host key**:

1. Fill in the host and the port, then press **Get it from the server**. QuickRest starts
   an SSH connection, takes the key the server shows (its ed25519 key when it has one, else
   ECDSA, else RSA) and shows its fingerprint. Nothing is trusted yet.
2. On the server, print the fingerprint of its own key and compare:

   ```sh
   ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
   ```

   (`ssh_host_ecdsa_key.pub` or `ssh_host_rsa_key.pub` for the other types; the page names
   the file.) A NAS shows it in its SSH settings.
3. If they are the same, press **Trust it**, then save.

Or **Paste as text** a line of a `known_hosts` file, of the server's `.pub` file, or what
`ssh-keyscan` prints: several lines for several keys (16 at most). From a terminal, see the
[command line](../reference/cli.md#plans-and-storages).

The keys are kept in the storage itself (rclone's `host_keys` option, public keys only), so
they are part of [QuickRest's state](../admin/keys-and-recovery.md#quickrests-state): the
copies of the configuration, the recovery kit and the
[configuration as code](../admin/config-as-code.md) carry them, and a new install reaches the
server with nothing written by hand. In a YAML file:

```yaml
storages:
  - name: NAS
    kind: rclone
    rclone_type: sftp
    options:
      host: nas.lan
      user: backup
      host_keys: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI…
```

The test of the storage says which of the two is wrong: *the server's host key is not
trusted yet* (no key is kept), or *the server shows another host key than the one kept*.
After a server was reinstalled or its keys were changed on purpose, remove the key and get it
again, comparing the fingerprint; when nothing of the kind happened, do not: someone may be
standing in the server's place.

A storage with no key of its own, as those made before 0.3.3, is still checked against
QuickRest's `known_hosts` file: `home/.ssh/known_hosts` in the configuration folder
(`/var/lib/quickrest/home/.ssh/known_hosts` for a package). That file is not part of the
state: open such a storage and get the key from the server, so it travels with the rest. A
host certificate (`@cert-authority`) can only be trusted through that file.

## SFTP: signing in with a key

To sign in with a key rather than a password, paste the private key in **key pem** as it is,
from `-----BEGIN` to `-----END`, with its lines. rclone reads it on one line, each line break
written `\n`: QuickRest puts it that way when it saves it, so nothing has to be changed by
hand. A key already written on one line that way is kept as it is. If the key has a
passphrase, give it in **key file pass** too.

A key made for QuickRest alone, used for nothing else, is best. On any computer:

```sh
ssh-keygen -t ed25519 -C quickrest -f quickrest-sftp
```

`quickrest-sftp` is the private key to paste; the line of `quickrest-sftp.pub` goes in the
`~/.ssh/authorized_keys` of the user QuickRest signs in as, on the server.

In a [configuration file](../admin/config-as-code.md), the key can be the file itself, as
`ssh-keygen` writes it (owned by root, `chmod 600`):

```yaml
storages:
  - name: NAS
    kind: rclone
    rclone_type: sftp
    options:
      host: nas.lan
      user: backup
    secrets:
      key_pem: {file: /etc/quickrest/secrets/sftp-key}
```

## Append-only storages (ransomware protection)

Whoever takes root on this machine has the repositories' passwords and the storages'
credentials: nothing on this machine can keep them from deleting the backups. A storage can:

- a **REST server** started with `rest-server --append-only`;
- a **bucket with Object Lock**: what is deleted there is only hidden, and stays for the time of the lock;
- an **access key that cannot delete**, but for [restic's own locks](#a-key-that-cannot-delete).

Mark such a storage **Append-only**. QuickRest then:

- never forgets nor prunes there (the plan's retention shows "Not applied here: the storage
  is append-only");
- checks, at each test of a REST server, that it really refuses deletions: it sends the DELETE of a key
  no repository holds, so nothing is ever deleted to find out. A bucket cannot be asked: it is as you
  mark it;
- runs the retention and the prune as a **maintenance**, with a login that may delete (a user
  and password, or other keys of the bucket or the server), typed on the plan's page for that
  one maintenance and kept only in that operation's memory (never in the history, the log or
  the audit). QuickRest's own password is asked too, as for any deletion.

For a REST server, **Address for the maintenance** names a second server on the same
repositories, started without `--append-only` and reachable only by those who maintain them.

### A key that cannot delete

restic writes a lock in the repository at each run, and removes it at the end. With a key that may not
do even that each run waits a minute more, and the locks pile up; the log of the operation says so. So
allow it that, and nothing else:

- **On AWS and what is like it**, `s3:ListBucket` on the bucket, `s3:GetObject` and `s3:PutObject` on
  what is in it, and `s3:DeleteObject` on `my-bucket/*/locks/*` alone. Turn on the **versioning** of the
  bucket too: who may write a file may write over it, and only a bucket that keeps versions has the one
  of before.
- **On Backblaze B2** a key without *deleteFiles* is enough: once the storage is marked **Append-only**
  the locks are hidden, which such a key may do. Leave the lifecycle of the bucket at *Keep all
  versions*.

A lifecycle rule that removes the older versions after some days leaves those days to notice that somebody
deleted, or wrote over, the backups.

## What a prune deletes

A cloud often keeps what is deleted, in a trash or as an older version, and it goes on taking room there.
Where rclone can delete for good, a new storage has it so: **use trash** is off for Google Drive and
PikPak, **hard delete** is on for OneDrive, MEGA, Yandex Disk, Jottacloud, Quatrix, SugarSync and Drime. For
a storage made before, change it in **Edit**, and empty the trash once; one of a
[configuration as code](../admin/config-as-code.md) has what its file says. Two cases are left to you:

- **A bucket that keeps versions** keeps what a prune deletes: give it a lifecycle rule that removes the
  older versions after some days. The buckets of Backblaze all do so: reached as **S3**, they want the
  lifecycle *Keep only the last version of the file*; reached as **Backblaze B2** they need nothing.
- **Box, pCloud, kDrive, Proton Drive, Filen, iCloud Drive, Nextcloud** and some others have a trash that
  rclone cannot go around: empty it now and then, unless the service does.

## Edit or delete

Editing a storage changes it for every plan that uses it. **Delete** removes it from QuickRest
only: what is in it stays. A storage used by plans cannot be deleted until they move or go.

A storage named in the [configuration as code](../admin/config-as-code.md) file shows a
**From file** badge and is read only in the page.

## USB disks

A disk plugged in when needed (USB, eSATA, a hot-swap bay) is a local storage found by its
filesystem's UUID: **Storages → Add a storage → USB disk**, plug it in and pick it. The usual
use is a copy kept away from the machine: a plan backs up to a NAS or a cloud and copies to
the disk (a replica), or two disks are swapped each week, each a storage of its own.

1. Give the disk a filesystem first: ext4 is best (exFAT, NTFS and FAT work: restic needs no
   permissions nor links). FAT and exFAT keep no journal: of a disk that is pulled out too early,
   what was written in the last half a minute may be damaged, as the repository itself just after it
   was made.
2. Pick the disk in the page and the folder it is mounted at (under `REPO_ROOTS`).
3. Add the line the page gives to `/etc/fstab` and start its automount: the system then
   mounts the disk when QuickRest writes there and unmounts it soon after (once nothing has read it
   for twenty seconds), with `nosuid,nodev,noexec`. QuickRest never mounts anything itself.
   Until the disk is mounted at that folder, QuickRest writes nothing there (the folder
   would be a plain one of the system disk): tests and backups fail, saying the disk is
   plugged in but not mounted.

Then, each time the disk is plugged in, the plans that write to it back up (with
**Back up when it is plugged in**, on by default), and a notification says when it can be
unplugged: after the backups, once the writes are flushed and the system unmounted it. While
it is away, the scheduled runs of a plan that has its repository there are not queued, and the plan is
late only by its recovery point objective, which says when it is time to bring the disk back. A copy
there waits for the next plug, and the backups of its plan go on without it. Once the disk has been away for a
month, or as long as the plan says, the copy is [behind](plans.md#copies-3-2-1), and a notification says so. The
prunes, the checks and the restore tests that were due there meanwhile are made after the backups.

**Pulled out in the middle** of a backup or of a copy, the operation says so and waits for the disk for ten
minutes: plug it in again, and it goes on from where it was. After that it ends, and says why. A copy is then made the
next time that the disk is plugged in, and the notification that the disk can be unplugged counts among those done only
the plans whose copy there is whole. In a container it is not told that the disk is out: the operation tries for up to
half an hour, and fails.

In a container, QuickRest cannot see the disks: type the filesystem's UUID (`lsblk -f`), and
have the host mount the disk at the folder given to the container (in Docker, with
`bind-propagation=rslave`, so that the mount reaches it). The disk is then plugged in when its
folder is a mount point.

## How fit each kind is

A storage's **grade** is a judgement of the backend for restic repositories (consistency, quotas, limits, maturity in rclone), not a test. **Tested** lists only what was actually tried end to end with QuickRest, and when. Every kind that rclone offers works through rclone; these notes only help choose.

### Grades

- **A**: Made for this: consistent, fast, no daily quotas.
- **B**: Works well; mind the service's limits (rate, quota, file count).
- **C**: Works, with limits that hurt backups (slow listing, quotas, no checksums, young backend).
- **D**: Not advised for backups: a download or temporary service, or experimental in rclone.

### Tested end to end

| Kind | When | With | What |
|---|---|---|---|
| Local folder (`local`) | 2026-12-27 | ext4 | in full |
| USB disk (`local` with `disk_uuid`) | 2026-12-29 | a stick with FAT, on a machine with GNOME; ext4, FAT and exFAT on a stick made up by the kernel | set up with the line of the page; the copy of a plan, the disk unmounted by the system, unplugged, waited for and put in again; a restore and a check from it; pulled out in the middle of a copy and put in again (the made-up one) |
| restic REST server (`rest`) | 2026-12-27 | rest-server 0.15, with a login; over https, with an authority of its own; append-only | in full; append-only, what deletes is refused, the rest goes well |
| SSH/SFTP (`sftp`) | 2026-12-27 | OpenSSH | in full |
| SMB / CIFS (`smb`) | 2026-12-27 | Samba 4.22 | in full |
| S3 (`s3`) | 2026-12-27 | Garage 2.6, RustFS 1.1, and the server of rclone | in full; in a bucket with Object Lock, marked append-only: backups, a check, a restore |
| WebDAV (`webdav`) | 2026-12-27 | Nextcloud 35, and the server of rclone | in full |
| FTP (`ftp`) | 2026-12-27 | vsftpd 3.0, and the server of rclone | in full |
| Azure Blob Storage (`azureblob`) | 2026-12-27 | Azurite 3.38, Microsoft's emulator | in full |
| Google Cloud Storage (`gcs`) | 2026-12-27 | fake-gcs-server, an emulator | in full |
| Google Drive (`drive`) | 2026-12-27 | the service | sign-in from the page with an access of one's own, backup, restore, check, restore test, prune |
| Microsoft OneDrive (`onedrive`) | 2026-12-30 | the service, with a personal account | sign-in from the page; in full, in the folder of its own; the backup of a folder of the drive with the permission for the whole of it |
| Jottacloud (`jottacloud`) | 2026-12-11 | the service | backup |

**In full** is: the test of the storage and the list of its folders (a REST server has none); a backup
with its copy on another storage, two more after some changes; files and a folder downloaded, one
prepared in the background; a file found, two snapshots compared; a restore, compared with the files; a
check, once with all the data read, and a restore test; a snapshot deleted, the retention, a prune, and a
check after it; a plan that makes its copy there; and, where rclone reaches it, a backup of a folder of
the storage itself. All of it on servers of a test machine, but for the services, with some hundred files and
tens of MiB: how fast a kind is, or what a service does with a terabyte, is not in it.

Every other kind has not been tried with QuickRest yet, and an emulator is not the service: Amazon's own
S3, Azure and Google Cloud Storage themselves and the other clouds are still to try. A report of a kind that
works (or does not) is welcome.

## Every kind

| Kind | Grade | Notes |
|---|---|---|
| Amazon S3 Compliant Storage Providers including AWS (`s3`) | A | S3 and its compatibles (AWS, Wasabi, MinIO, Cloudflare R2, Backblaze…): the most used for restic. Not in a class that takes hours to give a file back (Glacier Flexible Retrieval, Deep Archive): restic reads its repository at each backup. |
| Backblaze B2 (`b2`) | A |  |
| Google Cloud Storage (`gcs`) | A |  |
| Local folder (`local`) | A | A disk of this server: fast, but not a copy elsewhere; add a replica off the machine. |
| Microsoft Azure Blob Storage (`azureblob`) | A | Not in the archive tier, that takes hours to give a file back: restic reads its repository at each backup. |
| OpenStack Swift (`swift`) | A |  |
| Oracle Cloud Infrastructure Object Storage (`oos`) | A |  |
| restic REST server (`rest`) | A | restic's own REST server: the reference backend, append-only mode possible. |
| SSH/SFTP (`sftp`) | A | A server you control over SSH: simple and dependable. |
| Storj Decentralized Cloud Storage (`storj`) | A | Decentralized object storage; S3 gateway or native, both work. |
| Akamai NetStorage (`netstorage`) | B |  |
| Box (`box`) | B | Upload size limit per file depends on the plan. |
| Citrix Sharefile (`sharefile`) | B |  |
| Dropbox (`dropbox`) | B | Rate limits on many small files; fine once the first backup is in. |
| Filen (`filen`) | B |  |
| Files.com (`filescom`) | B |  |
| Google Drive (`drive`) | B | Google limits uploads to 750 GB a day per user, and throttles many small files. |
| Hadoop distributed file system (`hdfs`) | B |  |
| HiDrive (`hidrive`) | B |  |
| Infomaniak kDrive (`kdrive`) | B |  |
| Jottacloud (`jottacloud`) | B | Upload slows down on unlimited plans past their fair-use size. |
| Koofr (`koofr`) | B |  |
| Microsoft Azure Files (`azurefiles`) | B |  |
| Microsoft OneDrive (`onedrive`) | B | Throttles many small writes; large first backups take long. |
| Pcloud (`pcloud`) | B |  |
| QingCloud Object Storage (`qingstor`) | B |  |
| seafile (`seafile`) | B |  |
| SMB / CIFS (`smb`) | B | Fine on the LAN; slower than SFTP over long links. |
| WebDAV (`webdav`) | B | Depends on the server: Nextcloud and ownCloud work, some others are slow at listing. |
| Enterprise File Fabric (`filefabric`) | C |  |
| FTP (`ftp`) | C | No checksums and slow listing of large repositories. |
| Internxt Drive (`internxt`) | C |  |
| Mail.ru Cloud (`mailru`) | C |  |
| Mega (`mega`) | C | Slow, and heavy use can be paused by MEGA for a while. |
| OpenDrive (`opendrive`) | C |  |
| Proton Drive (`protondrive`) | C | Still in beta in rclone. |
| Quatrix by Maytech (`quatrix`) | C |  |
| Sia Decentralized Cloud (`sia`) | C | Needs your own Sia node (renterd). |
| Sugarsync (`sugarsync`) | C |  |
| Yandex Disk (`yandex`) | C |  |
| Zoho (`zoho`) | C |  |
| 1Fichier (`fichier`) | D |  |
| dosya.dev (`dosya`) | D |  |
| Drime (`drime`) | D |  |
| FileLu Cloud Storage (`filelu`) | D |  |
| Gofile (`gofile`) | D |  |
| Huawei Drive (`huaweidrive`) | D |  |
| iCloud Drive and Photos (`iclouddrive`) | D | Experimental in rclone; Apple may ask to sign in again. |
| Linkbox (`linkbox`) | D |  |
| PikPak (`pikpak`) | D |  |
| Pixeldrain Filesystem (`pixeldrain`) | D |  |
| premiumize.me (`premiumizeme`) | D |  |
| Put.io (`putio`) | D |  |
| Shade FS (`shade`) | D |  |
| Uloz.to (`ulozto`) | D |  |
