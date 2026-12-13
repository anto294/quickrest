# Snapshots and restore

Browsing what the backups hold, finding a lost file, comparing two backups, downloading and
restoring, testing restores, pinning and deleting snapshots.

Who may do what: everyone sees the list of snapshots; **restorers** (and admins) browse their
files, download and restore; **operators** pin and keep snapshots; deleting and unpinning are
for **admins**, with the password again.

## The list of snapshots

The plan's page, **Snapshots** tab: every snapshot of the plan's repository (and of each copy,
chosen above the list), newest first, with its time, ID, size and what changed:

- **New files**, **Changed files**: compared with the snapshot before.
- **Pinned**: kept by every retention.

quickrest keeps the list and reads it again after each operation that may change it. What is
changed from outside (another machine, restic by hand) shows within 6 hours, or at once with
**Read again**, which also measures the repository's size again. A line says when the list
was read.

Snapshots in the repository that are not the plan's (an imported repository, another
program) are listed with a note: the plan's retention leaves them alone.

## Browse a snapshot

**Browse** opens the snapshot's folders as a tree. From any file or folder:

- **Download** a file, or a folder as a **zip** or **tar** archive (streamed by `restic dump`:
  nothing is written on the server);
- **Restore** it ([below](#restore)).

Folders with more than 5,000 entries show the first 5,000.

A file whose name holds a control character (a line break, a tab) cannot be downloaded alone:
download its folder as an archive, or restore it.

## Find a lost file

**Find a file** (on the plan's page, or from the dashboard): type a part of the name, in any
case, or a pattern such as `*.pdf`; choose the plan. Every version the backups hold is listed,
newest first, with its size, modification time, and the backups it is in ("in the backups from
… to …"). Download or restore any version.

The search stops early on too many matches or when it takes too long, and says so: type more
of the name.

## Compare two snapshots

Choose two snapshots, then **Compare the two chosen**: the files added, changed (content, or
only type or metadata) and removed between them, and the bytes added. The first 5,000 changes
are listed.

## Restore

A restore **always writes into a new folder**, under `RESTORE_ROOTS`; it never overwrites a
file in place. Root writes there, so a restore must not be able to replace system files.

1. Pick what to restore: a whole snapshot, a folder or a file (from Browse or Find).
2. Choose **Into**: one of the folders of `RESTORE_ROOTS`.
3. Name the **New folder** (it must not exist).
4. **Restore**: an operation is queued; follow it in Activity.

Then move what you need from the restore folder to its place yourself. Ownership and
permissions are restored as they were.

> [!NOTE]
> With no `RESTORE_ROOTS` set, nothing can be restored from the page: download instead, or set
> it in `/etc/quickrest/env` (the packages use `/srv/quickrest/restore`).

### Restore a database

A plan of a database holds one file, the dump (shown as "In the snapshot as …"). Download it,
or restore it into a folder, then load it with the database's own tool (`psql`,
`pg_restore`, `mysql`, `mariadb`).

### Restore without quickrest

The repositories are plain restic repositories. With the recovery kit (the repository's
address and its key, or the recovery key), restic alone can read them anywhere:

```bash
export RESTIC_REPOSITORY=<address from the kit> RESTIC_PASSWORD=<key from the kit>
restic snapshots
restic restore latest --target /tmp/restore
```

To bring quickrest itself back after losing the machine, see
[Keys and recovery](../admin/keys-and-recovery.md#after-losing-the-machine).

## Restore tests

A **restore test** reads a few random files of the newest snapshot back into a temporary place
and compares them with the source. It proves the backups can be read back, not only written.

- Each plan runs one weekly by default (the page's new plans on Sundays at 06:00); set or turn
  it off in the plan's Maintenance step.
- **Test a restore now** on the plan's page, or on the dashboard **Test the ones not tested
  now**.
- The plan then shows **Restorable · tested …** and the dashboard counts the plans restored in
  a test lately. The [report](monitoring.md#compliance-report) lists them for an audit.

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

Not possible on an append-only storage or with `PROTECT_SNAPSHOTS=true`.

## Make imported snapshots the plan's

On a plan made from an imported repository, **Make them the plan's** adds the plan's tag to
the snapshots that were there, so its retention counts them (and may remove them at its next
run) and they are copied to its copies. Admins, password again.
