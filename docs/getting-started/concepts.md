# Concepts

The words the page, the API and the rest of this documentation use, and how the pieces fit
together. Read this first: every other page assumes it.

## The pieces at a glance

```
            ┌──────────── plan ─────────────┐
 folders ──▶│ what · when · how long to keep │──▶ repository on a storage (main)
 database   └───────────────────────────────┘        │
 a storage's                                         └──▶ copies (replicas) on other storages
 folder
```

- A **storage** is a place backups go to.
- A **plan** says what to back up, when, and how long to keep it.
- Each plan writes to **its own restic repository** on a storage, and optionally copies each
  new snapshot to more repositories on other storages.

## Storage

A place repositories live in. Three kinds:

| Kind | What it is | Examples |
|---|---|---|
| `local` | A folder of this machine, inside `REPO_ROOTS` | a second disk, a mounted NAS share, a USB disk plugged in when needed |
| `rest` | A restic REST server | `rest-server`, optionally started with `--append-only` |
| `rclone` | Any rclone backend | SFTP, S3 and compatibles, B2, Azure, Google Cloud Storage, Swift, WebDAV, SMB, Google Drive, OneDrive… |

A storage holds the connection and its secrets, and how it is used: how many heavy
operations may run on it at once, upload and download limits, Wake-on-LAN, extra
certificates to trust, whether it refuses deletions (append-only). One storage serves many
plans. See [Storages](../guide/storages.md).

A storage gets a **green dot** once a connection test passed with the settings saved. A
storage that was never tested, or failed, stands out.

## Plan

A plan is the unit you work with. It says:

- **What**: folders and files of this machine, the data of its containers, chosen by name, a folder
  of a storage (downloaded into a local copy first), or a database dump;
- **Where**: a storage and a folder inside it, which holds the plan's repository;
- **When**: a schedule (or manual only);
- **How long**: the retention, which says which snapshots stay;
- **Maintenance**: prune, check and restore test schedules;
- and everything else: filters, retries, hooks, tags, a key of its own, copies.

See [Plans](../guide/plans.md).

## Repository

A restic repository: an encrypted, deduplicated store of snapshots. **In QuickRest a
repository belongs to one plan**: it is the plan's storage plus a path in it (for example
storage `nas`, path `documents`). Repositories are never created on their own: they come from
the plans (the plan's ID, or its copy's ID). Two repositories can never be the same place,
nor one inside another.

A repository that already exists in a storage (made by restic itself, another program or a
lost QuickRest) can be **imported**: it becomes a plan. See
[Importing a repository](../guide/plans.md#import-an-existing-repository).

## Snapshot

One backup: the state of the plan's sources at one moment. QuickRest tags each snapshot
with the plan it belongs to (`qr-plan-<id>`), so the plan's retention and copies touch only
its own snapshots. A snapshot can be **pinned** (tag `qr-pin`): no retention removes it.

## Copy (replica)

After each backup, the new snapshot can be copied to up to five more repositories on other
storages: the "2" and "1" of the 3-2-1 rule (three copies, two media, one off-site). A copy
has its own repository and its own key choice; the plan's retention applies to it too.

## Keys

Every repository is encrypted by restic (AES-256 in counter mode, authenticated with
Poly1305) before data leaves the machine.

- The **global key** encrypts every new repository unless the plan asks for its own. It is
  set once, at the first steps.
- A plan (or a copy) may have **a key of its own** instead.
- Each repository also gets a **recovery key** (a second restic key), shown only in the
  recovery kit.
- The **recovery kit** is one sheet with every key, repository and storage: with it the
  backups can be read without this install.

See [Keys and recovery](../admin/keys-and-recovery.md).

## Operations

Everything QuickRest does to a repository is an **operation**, queued, run, logged and kept
in the history (Activity):

| Operation | What it does |
|---|---|
| Backup | Hooks, the backup itself, the retention when on, the copies |
| Retention (forget) | Removes the snapshots the retention does not keep (the files stay until a prune) |
| Prune | Frees the space of removed snapshots; locks the repository |
| Check | Proves the repository is sound; may read a slice of the data each time |
| Restore test | Reads a few random files of the newest snapshot back and compares them with the source |
| Restore | Writes files of a snapshot into a new folder or, where root allows it, into a folder chosen or back where they were |
| File to download | Prepares a folder, or a large file, of a snapshot on this machine, to be [downloaded](../guide/restore.md#download-at-once-or-prepared-first) when it is ready |
| Snapshot pinned or unpinned | Keeps a snapshot from every retention, or no more |
| Snapshots made the plan's | Takes those of another program, in the same repository, into the plan |
| Size | Measures the repository |
| Unlock | Removes the locks of runs that did not end, without waiting for the 30 minutes after which they go by themselves |
| Key change, recovery key | Changes a repository's keys |
| Maintenance | Retention and prune of an append-only storage, with a login typed for it |
| Restic command | A command of the restic console |

**Heavy** operations (backup, prune, check, restore test) obey the concurrency limits: a limit per
storage and one for the whole node. Backups, copies and restores use a repository together. What
removes or rewrites (a prune, a retention) has it alone, and so does a check, but for who browses, downloads
or restores: one that is due while others use it
moves after them ([who waits for whom](../guide/schedules-and-retention.md#how-runs-share-the-machine)).

## Plan states

| State | Meaning |
|---|---|
| On time | The last backup went well and the next is scheduled |
| Warning | The last backup ended with a warning: a copy that failed, a file that could not be read, a disk that is not mounted. The plan's page says which |
| Late | No backup since its last scheduled run |
| Failing | The last backup failed |
| Errors found | The last check found errors in the repository, or a restore test could not read the files back: [what to do](../admin/troubleshooting.md#a-damaged-repository) |
| Not proven | The last check, or the last restore test, could not be made: whether the backups can be read is not known |
| Copy behind | The backups are made, and one of the copies has lacked them [for long](../guide/plans.md#copies-3-2-1), as one on a disk that nobody brings |
| Never run | No backup yet |
| Manual | No schedule: runs only when started |
| Paused | The schedule is off; the plan keeps everything |

## Recovery point objective (RPO)

The most hours of changes a plan may lose: when its newest good backup is older than this (one that
[lacks something that older ones have](../guide/plans.md#when-a-disk-is-not-mounted) is not a good one),
the plan is **out of its objective**, a notification goes out, and the
[compliance report](../guide/monitoring.md#compliance-report) counts the breach.

## Roles

People and API tokens have one or more roles. Everyone sees what a viewer sees.

| Role | May |
|---|---|
| Viewer | See plans, storages, operations, logs, the dashboard and the report; never a secret or a backed-up file |
| Operator | Also run backups, checks, tests and maintenance; cancel operations; pin snapshots; keep snapshots waiting to be deleted |
| Restorer | Also browse the files of the backups, download them, and restore them: into a new folder, or over existing files where root allows it (with the password again) |
| Admin | Everything: plans, storages, settings, keys, people and tokens |

See [People, sign-in, tokens](../admin/people-and-sign-in.md).

## Basic and advanced mode

Chosen at the first login, changed at any time in **Settings → General**:

- **Basic**: the essentials (what, where, when, how long). Everything else keeps safe
  defaults.
- **Advanced**: every option: maintenance, retries, hooks, tags, a key per plan, every
  filter, storage limits and options, several plans at once, the log, CSV exports and the
  System part of the settings.

Switching hides options, never resets them: nothing is lost.

## Two processes, one binary

- The **core** runs as root (backing up a whole system needs it), holds the configuration,
  the secrets, the scheduler and the engine, and listens on no port.
- The **gateway** runs as the unprivileged user `quickrest`, holds the port, HTTPS and the
  login, and forwards the requests of logged-in people to the core over a Unix socket.
- The **engine** (`quickrest-engine`) is restic with rclone built in, started by the core for
  each run.
- The same binary also has a **command line**, for root on the machine: `quickrest status`,
  `quickrest backup`, `quickrest restore` and others (see [Command line](../reference/cli.md)).

**The environment sets the limits, not the page**: `BACKUP_ROOTS`, `RESTORE_ROOTS`,
`RESTORE_INPLACE_ROOTS` and `REPO_ROOTS` say which folders the core may read and write. See
[Architecture](../internals/architecture.md) and the [security model](../../SECURITY.md).

## Glossary

| Term | Meaning |
|---|---|
| Append-only | A storage that refuses deletions; QuickRest never forgets nor prunes there |
| Configuration as code | Plans, storages and settings from a YAML file (`CONFIG_AS_CODE`) |
| Delayed deletion | A deletion of snapshots that waits a set delay, during which it can be cancelled |
| Dry run | Counts the files and size a plan would back up, without backing up |
| Four-eyes approval | Protected operations wait for a second admin's approval |
| Global key | The default encryption key of new repositories |
| Recovery kit | The sheet with every key, repository and storage |
| Rollback | A restore in place that also deletes what the snapshot does not hold, inside the folder chosen |
| Roots | `BACKUP_ROOTS`, `RESTORE_ROOTS`, `RESTORE_INPLACE_ROOTS`, `REPO_ROOTS`: the folders the core may use |
| Sealed secrets | Secrets at rest encrypted with a key kept elsewhere (`SECRETS_KEY`) |
| Staging | The local copy of a storage's folder that a plan backs up (`STAGING_DIR`) |
| State | QuickRest's configuration and secrets, as copied, exported or brought back |
