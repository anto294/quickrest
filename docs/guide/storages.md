# Storages: how fit each kind is, and what was tested

A storage's **grade** is a judgement of the backend for restic repositories (consistency, quotas, limits, maturity in rclone), not a test. **Tested** lists only what was actually tried end to end with QuickRest, and when. Every kind that rclone offers works through rclone; these notes only help choose.

## Grades

- **A**: Made for this: consistent, fast, no daily quotas.
- **B**: Works well; mind the service's limits (rate, quota, file count).
- **C**: Works, with limits that hurt backups (slow listing, quotas, no checksums, young backend).
- **D**: Not advised for backups: a download or temporary service, or experimental in rclone.

## Tested end to end

| Kind | When | What |
|---|---|---|
| Local folder (`local`) | 2026-12-11 | backup, restore, check, prune, find, diff |
| Jottacloud (`jottacloud`) | 2026-12-11 | backup |

Every other kind has not been tried with QuickRest yet. A report of a kind that works (or does not) is welcome.

## USB disks

A disk plugged in when needed (USB, eSATA, a hot-swap bay) is a local storage found by its
filesystem's UUID: **Storages, Add a storage, USB disk**, plug it in and pick it. The usual
use is a copy kept away from the machine: a plan backs up to a NAS or a cloud and copies to
the disk (a replica), or two disks are swapped each week, each a storage of its own.

1. Give the disk a filesystem first: ext4 is best (exFAT, NTFS and FAT work: restic needs no
   permissions nor links).
2. Pick the disk in the page and the folder it is mounted at (under `REPO_ROOTS`).
3. Add the line the page gives to `/etc/fstab` and start its automount: the system then
   mounts the disk when QuickRest writes there and unmounts it a minute after, with
   `nosuid,nodev,noexec`. QuickRest never mounts anything itself.
   Until the disk is mounted at that folder, QuickRest writes nothing there (the folder
   would be a plain one of the system disk): tests and backups fail, saying the disk is
   plugged in but not mounted.

Then, each time the disk is plugged in, the plans that write to it back up (with
**Back up when it is plugged in**, on by default), and a notification says when it can be
unplugged: after the backups, once the writes are flushed and the system unmounted it. While
it is away, its scheduled runs are not queued, a copy to it waits for the next plug, and its
plans are late only by their recovery point objective, which says when it is time to bring
it back.

In a container, QuickRest cannot see the disks: type the filesystem's UUID (`lsblk -f`), and
have the host mount the disk at the folder given to the container (in Docker, with
`bind-propagation=rslave`, so that the mount reaches it). The disk is then plugged in when its
folder is a mount point.

## Every kind

| Kind | Grade | Notes |
|---|---|---|
| Amazon S3 Compliant Storage Providers including AWS (`s3`) | A | S3 and its compatibles (AWS, Wasabi, MinIO, Cloudflare R2, Backblaze…): the most used for restic. |
| Backblaze B2 (`b2`) | A |  |
| Google Cloud Storage (`gcs`) | A |  |
| Local folder (`local`) | A | A disk of this server: fast, but not a copy elsewhere; add a replica off the machine. |
| Microsoft Azure Blob Storage (`azureblob`) | A |  |
| OpenStack Swift (`swift`) | A |  |
| Oracle Cloud Infrastructure Object Storage (`oos`) | A |  |
| restic REST server (`rest`) | A | restic's own REST server: the reference backend, append-only mode possible. |
| SSH/SFTP (`sftp`) | A | A server you control over SSH: simple and dependable. |
| Storj Decentralized Cloud Storage (`storj`) | A | Decentralised object storage; S3 gateway or native, both work. |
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
