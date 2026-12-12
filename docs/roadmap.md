# Roadmap

> quickrest is under heavy development. This is the plan towards the first release (v1); it will change as the work goes on. Why each choice was made is in [decisions.md](decisions.md).

## 1. Foundations (done)

- **restic and rclone built from source into one engine.** A single Go program, built by our CI from pinned sources (`go mod verify`, source hashes, reproducible build), runs restic, and rclone as a second process of the same binary. It ships inside quickrest and runs as a separate child process of the core, never inside it.
- **New data model:**
  - A **storage** is where backups go: a native restic backend (local, SFTP, REST server, S3, B2, Azure, Google Cloud Storage, Swift) or any rclone backend. Storages replace separate repositories and rclone remotes.
  - Each **plan has its own restic repository**: a storage plus a path inside it (for example `nas/Documents`).
  - **Replicas** copy a plan's snapshots to a second storage (3-2-1).
- **Concurrency limits:** a maximum of plans at once for each storage (for example 2 on one S3 bucket, 1 on another, 5 on a local disk), plus a global maximum. A plan waits in a queue until both have room. Operations on the same plan never overlap.
- **Versioned API:** every route moves under `/api/v1/`.

## 2. Reliability (done; the web UI for them comes with phase 3)

- **Progress saved, backups resumed.** The progress of a running backup (phase, totals, bytes done) is saved every few seconds. After a restart, an interrupted backup is queued again first. Data restic already uploaded is not uploaded again. The previous scan's totals give an estimate until the new scan ends. Per-plan option, on by default.
- **Recovery kit.** At first start, quickrest creates the global key and has you download or print a recovery sheet (key, storages, plans), and confirm you saved it.
- **Configuration backed up to every storage**, encrypted. After a lost node: reinstall, point quickrest at a storage, enter the key, and every plan comes back.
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

## 4. Restore and convenience

- Search a file across every snapshot, compare two snapshots, restore to the original place or elsewhere, download a folder as a zip.
- **Dry run** of a plan before saving it: what would be included, and how big it is.
- **Exclude presets:** caches, `node_modules`, trash folders, temporary files.
- **Pinned snapshots** that retention never removes (for example "before the upgrade").
- **Import** existing restic repositories.

## 5. Operations

- **Notifications:** ntfy, Gotify, Telegram, SMTP email, webhooks; a weekly summary; "plan not run for N days".
- **Bandwidth limits by time of day.**
- **Low priority:** backups run with `nice` / `ionice`.
- **Storage forecast:** "at this rate, this storage is full in about N days".
- **Ransomware protection:** append-only storages (S3 Object Lock, REST server `--append-only`), and separate credentials used only for pruning.

## 6. Distribution

- **All in one:** install and it runs. `.deb`, `.rpm`, Arch package, tarball with `install.sh`, and a Docker image. Each one ships the engine, creates the `quickrest` user, starts the systemd service, and prints the address and the setup code.
- **Signed releases** with an SBOM.
- **Update notice** in the web UI; never an automatic install.

## After v1

- **Node mode** for a multi-node dashboard: headless, driven by a controller with revocable tokens, enrolled with a one-time code.
- **Users with roles** (for example view and restore only).
- **MCP server** for AI assistants, so that one can answer "which plan has had no good backup for three days, and why" or "which snapshot still had this file":
  - In the gateway, at `/mcp`. Off by default. Reached only with an API token, so the token's roles, plans and end apply, and every call is in the audit log. Nothing new in the core.
  - **First, read only:** plans and their state, the latest runs and how they ended, snapshots, the search of a file across snapshots, the log of an operation, the result of the checks.
  - **Then, if wanted:** start a backup or a check, with the operator role.
  - **Never:** restore, retention and prune, keys, people, tokens, configuration. Those stay with a person.
  - File names and log lines are written by others, and a model that reads them can be led by them. So the limit is the token, not the model: whatever the model decides, a token that only reads can only read. Give it only the plans it needs.
- **More languages** (the translations already made are set aside until the texts settle).
