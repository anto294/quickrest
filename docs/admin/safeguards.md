# Safeguards

Backups are worth something only if one mistake, one stolen password or one intruder cannot
destroy them. QuickRest has several layers; each is off or on by your choice, and the strongest
are set in the environment, where the page cannot undo them.

| Threat | Safeguard | Set in |
|---|---|---|
| A slip of the mouse deletes snapshots | [Delayed deletions](#delayed-deletions) | Settings → Safeguards, or `DELETE_DELAY_HOURS` |
| One stolen admin password, one person's bad day | [Four-eyes approval](#four-eyes-approval) | Settings → Safeguards, or `FOUR_EYES` |
| Anyone deleting snapshots from the page | [`PROTECT_SNAPSHOTS`](#protect_snapshots) | environment |
| Root on this machine taken (ransomware) | [Append-only storages](#append-only-storages) | the storage itself |
| A copy of the disk or of the configuration folder | [Sealed secrets](keys-and-recovery.md#secrets-at-rest) | `SECRETS_KEY` |
| Someone erasing the traces | [Audit sent to a syslog server](../guide/monitoring.md#audit-log) | `AUDIT_SYSLOG` |
| An admin of the page who stops the services of this machine | [`STOP_CONTAINERS=false`](../reference/environment.md#safeguards): no plan stops its containers | environment |
| A retention that would remove too much | password again for a retention that keeps less; pinned snapshots | always on |

## Delayed deletions

No snapshot is deleted at once: a deletion chosen in the page, and what a plan's retention
would remove, waits the delay set, and a notification says how many snapshots will go and when.
Until then **anyone who may run operations can keep them** (**Keep**), and the retention will
not delete them, neither in that repository nor in the plan's other ones; deleting them by hand
later starts a new wait.

- **Settings → Safeguards → Delayed deletions**: off (delete at once, the default), or a delay
  in hours or days, up to 30 days.
- Lengthening the delay is free; **shortening** it asks for the password (and an approval with
  four eyes on). Deletions already waiting keep their time.
- With `DELETE_DELAY_HOURS` (0 to 720) the delay is fixed and the page cannot change it. A value
  that is not a number makes deletions wait 24 hours.
- While it is on, the restic console cannot delete snapshots.
- A retention at work removes about one snapshot after each backup, and a notification comes
  each time, for each repository of the plan. Where these are too many, turn off **Settings →
  Notifications → Snapshots about to be deleted**, or
  `quickrest change-settings notify_deletions=false`. One still comes when a person deletes
  snapshots, and when a retention would delete more than it leaves: after a change of it, by
  mistake or by an intruder, or once the snapshots of other jobs are made the plan's.
- **Waiting to be deleted** (in Safeguards, and a banner on the dashboard) lists the waiting
  deletions: plan, snapshots, who asked (a person, or the retention), when they go, who kept
  them.
- A list of deletions that cannot be read is set aside, so its deletions do not happen.

## Four-eyes approval

Every **protected operation** waits for another admin's approval before it runs:

- the global key, a repository's key, showing a key, the recovery kit;
- QuickRest's state: export, import, restoring a copy, removing a copy, bringing a
  configuration back;
- deleting snapshots, unpinning one, making imported snapshots the plan's, maintenance of an
  append-only storage, the restic console's writes;
- a restore that writes over existing files (into a folder chosen, or where the files were);
- a change of a plan that makes it keep fewer snapshots, a shorter delay of deletions;
- people, API tokens, single sign-on, turning four eyes off;
- installing an update.

### How it goes

1. Someone asks: they type their password (and code) as for any protected operation, and may
   say why ("Key rotation, ticket 1234"). The page says the request waits for another admin.
2. The other admins are notified, and see it in **Approvals**: who asked, when, what exactly
   (the request with its secrets masked; of a change to a plan, also what goes and what comes, in
   words) and why.
3. One of them **Approves** (with their own password) or **Denies** (with a note shown to who
   asked). Nobody approves their own request.
4. Who asked runs it, **once, within an hour, exactly as shown**: the approval is bound to the
   SHA-256 of that very request. The page does it by itself as soon as it is approved, as long
   as it stays open: the box that waits may be left at the bottom of the page. If their
   one-time code was used when asking, they type a new one in that box; a person of single
   sign-on signs in again. With the page closed meanwhile, they ask for the very same thing
   again within the hour.

**Approvals** also lists the decisions of the last 7 days. Requests live in the gateway's
memory only: a restart forgets those waiting.

### Rules

- It cannot be turned on with one admin: add a person with the admin role, or a single sign-on
  rule that gives admin. While it is on, no change may leave fewer than two admins.
- Turning it off needs an approval too.
- `FOUR_EYES=true` keeps it on whatever the page says; `FOUR_EYES=false` keeps it off (the way
  back when no second admin is left). Unset, the page decides.
- `FOUR_EYES=false` does not change what the page chose: take the line away and four eyes is on
  again. So while it is set, add the second admin (or turn four eyes off in the page), and
  only then remove the line.

## PROTECT_SNAPSHOTS

`PROTECT_SNAPSHOTS=true` in `/etc/quickrest/env` refuses every deletion of snapshots from
QuickRest: no forget, no retention, no deletion by hand, no pinning or unpinning (they rewrite
snapshots). Backups go on; the repositories only grow. Useful during an investigation, or for
an archive. The page says it is on.

## Append-only storages

Whoever takes root on this machine has every repository's password and every storage's
credentials: nothing on this machine can stop them from deleting the backups. A storage can:

- a REST server started with `rest-server --append-only`;
- an S3 bucket with Object Lock, or an access key that may delete nothing but
  [restic's own locks](../guide/storages.md#a-key-that-cannot-delete).

Mark it **Append-only** in QuickRest: it then never forgets nor prunes there, and checks at
each test of a REST server that it really refuses deletions. Retention and prune run as a
**maintenance** with a login that may delete, typed for that one run and never kept. See
[Storages](../guide/storages.md#append-only-storages-ransomware-protection).

A good layout for a company: a plan backs up to a local or LAN storage with a normal
retention, and copies to an append-only storage off-site.

## What none of these can do

- Root on the running machine can read the keys from the core's memory, and can change
  QuickRest itself: only an append-only storage, and the audit already sent away, outlive
  that.
- A gateway taken over can act as an admin from the page (the core believes the gateway about
  who asks); the limits it cannot pass are the core's own: the roots, `PROTECT_SNAPSHOTS`,
  `DELETE_DELAY_HOURS` and the audit sent to syslog. Four-eyes approval is kept by the
  gateway, so it does not hold against a gateway taken over.

The full picture is in the [security model](../../SECURITY.md).
