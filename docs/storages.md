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
