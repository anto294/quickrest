# Roadmap

> QuickRest is a work in progress. This is the plan towards the first release (v1); it will change as the work goes on. Why each choice was made is in [decisions.md](../internals/decisions.md).

## 1. Foundations (done)

- **restic and rclone built from source into one engine.** A single Go program, built by our CI from pinned sources (`go mod verify`, source hashes, reproducible build), runs restic, and rclone as a second process of the same binary. It ships inside QuickRest and runs as a separate child process of the core, never inside it.
- **New data model:**
  - A **storage** is where backups go: a native restic backend (local, SFTP, REST server, S3, B2, Azure, Google Cloud Storage, Swift) or any rclone backend. Storages replace separate repositories and rclone remotes.
  - Each **plan has its own restic repository**: a storage plus a path inside it (for example `nas/Documents`).
  - **Replicas** copy a plan's snapshots to a second storage (3-2-1).
- **Concurrency limits:** a maximum of plans at once for each storage (for example 2 on one S3 bucket, 1 on another, 5 on a local disk), plus a global maximum. A plan waits in a queue until both have room. Operations on the same plan never overlap.
- **Versioned API:** every route moves under `/api/v1/`.

## 2. Reliability (done)

- **Progress saved, backups resumed.** The progress of a running backup (phase, totals, bytes done) is saved every few seconds. After a restart, an interrupted backup is queued again first. Data restic already uploaded is not uploaded again. The previous scan's totals give an estimate until the new scan ends. Per-plan option, on by default.
- **Recovery kit.** At first start, QuickRest creates the global key and has you download or print a recovery sheet (key, storages, plans), and confirm you saved it.
- **Configuration backed up to every storage**, encrypted. After a lost node: reinstall, point QuickRest at a storage, enter the key, and every plan comes back.
- **Separate recovery key** for each repository (`restic key add`), shown only in the recovery kit.
- **Rotating check:** each scheduled check reads a slice of the data (`--read-data-subset n/12`), so all of it is verified over a cycle.
- **Automatic restore test:** now and then, a few random files are restored and their hashes compared. A plan then shows "restorable, verified on …".

## 3. New web UI (done)

- **Sidebar** navigation: Dashboard, Plans, Storages, Activity, Settings.
- **Dashboard:** success rate, backups of the month, storage use over time, latest events, late or never-run plans.
- **Guided storage setup:** pick a provider from a grid with icons and search (every rclone backend). The form is built from rclone's own description of each provider. Test the connection to get a green dot, then browse its folders.
- **Plan editor in steps:** What → Where → When → Retention → Checks → Advanced → Summary ("Run now"). Editing uses the same sections in a side panel.
- **Schedule picker** for backups, prune and checks:
  - **Off**.
  - **Every day:** one or more times.
  - **Every week:** day chips and a time.
  - **Every month:** day N, **first day** or **last day**, and a time.
  - **Custom:** every N hours or minutes, "first Monday", a time window.
  - **Cron:** a typed expression; the parser supports `L` for the last day.
  - It always shows the schedule in plain words and the **next 5 runs**.
  - **Random start delay**, so that plans do not all start in the same second.
  - Prune and check never overlap the same plan's backup: they move after it.
- **Visual retention:** presets (for example 7 daily, 4 weekly, 12 monthly, 3 yearly) and a timeline of what is kept and what goes.
- **Calendar** of every scheduled run, showing overlaps and queues.
- **Plan page:** sources → storage, size over time, recent runs, snapshots with new, changed and removed files.
- **Mobile friendly** (installable web app), light and dark theme.

## 4. Restore and convenience (done)

- **Find a lost file** by a part of its name across every snapshot of a plan, **compare two snapshots**, download a file, or a folder as a zip or tar archive.
- **Exclude presets** in the plan editor, a click each: caches, downloaded packages (`node_modules` and the like), trash folders, temporary files, desktop system files.
- **Dry run** of a plan before saving it: the files and the size a backup would take, folder by folder, counted with restic's own filters.
- **Pinned snapshots** that no retention removes (for example "before the upgrade"), in the plan's repository and in its copies.
- **Import** of a restic repository that is already in a storage: it becomes a plan, and its snapshots become the plan's when asked.
- **Restore into a new folder** under `RESTORE_ROOTS`, with a name proposed; and, where root sets `RESTORE_INPLACE_ROOTS`, **into a folder chosen or back where the files were**: keep, replace or roll back the files there, a preview first, the password again, a backup first, "Put back" for one file, hooks around.

## 5. Operations (done)

- **Notifications:** ntfy, Gotify, Discord, Slack, Telegram, SMTP email, JSON webhooks, health check pings; a summary of the week; a notice when a plan goes past its objective (the most hours without a good backup) and when it is back.
- **Bandwidth limits by time of day:** upload and download, for each storage, within a window of the day.
- **Low priority**, for each plan: its backups give way to the other programs, for the processors and the disks.
- **Storage forecast:** "at this pace, this storage is full in about N days".
- **Ransomware protection:** append-only storages (a REST server with `--append-only`, a bucket with Object Lock, a key that cannot delete). Their retention and prune run as a maintenance, with a login that may delete typed for it and never kept.

## 6. Distribution (done)

- **All in one:** install and it runs. `.deb`, `.rpm`, Arch package, tarball with `install.sh`, a Docker image, and a package repository for apt, dnf and pacman. Each package ships the engine, creates the `quickrest` user, starts the systemd service, and prints the address and the setup code.
- **Signed releases:** checksums, SBOMs and build provenance (Sigstore) for every file and for the image.
- **Update notice** in the web UI, never an automatic install. An install from the package repository (apt, dnf or pacman) can be updated from the page, when `UPDATE_FROM_UI=true` is in the service's environment and the password is entered again.

What was added beyond this plan (people and roles, single sign-on, API tokens, four-eyes approval, delayed deletions, backups of databases and from filesystem snapshots, removable disks, Wake-on-LAN, a configuration declared in a file, secrets sealed at rest) is in the [changelog](../../CHANGELOG.md).

## After v1

- **Node mode** for a multi-node dashboard: headless, driven by a controller with revocable tokens, enrolled with a one-time code.
- **MCP server** for AI assistants, so that one can answer "which plan has had no good backup for three days, and why" or "which snapshot still had this file":
  - In the gateway, at `/mcp`. Off by default. Reached only with an API token, so the token's roles, plans and end apply, and every call is in the audit log. Nothing new in the core.
  - **First, read only:** plans and their state, the latest runs and how they ended, snapshots, the search of a file across snapshots, the log of an operation, the result of the checks.
  - **Then, if wanted:** start a backup or a check, with the operator role.
  - **Never:** restore, retention and prune, keys, people, tokens, configuration. Those stay with a person.
  - File names and log lines are written by others, and a model that reads them can be led by them. So the limit is the token, not the model: whatever the model decides, a token that only reads can only read. Give it only the plans it needs.
- **More languages** (the translations already made are set aside until the texts settle).
