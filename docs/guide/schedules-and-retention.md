# Schedules and retention

When a plan runs, how its runs share the machine, and which snapshots stay.

## Schedules

Backups, prunes, checks and restore tests each have a schedule, set with the same picker. It
always shows the schedule in words and the **next 5 runs**.

| Mode | Example | Written as |
|---|---|---|
| Off | manual only | `""` |
| Every day | at 02:00 and 14:00 | `0 2,14 * * *` |
| Every week | Mon, Wed, Fri at 21:30 | `30 21 * * 1,3,5` |
| Every month | day 15 at 03:00 | `0 3 15 * *` |
| Every month, first day | at 03:00 | `0 3 1 * *` |
| Every month, last day | at 23:00 | `0 23 L * *` |
| Custom: every few hours | every 6 hours at minute 15 | `15 */6 * * *` |
| Custom: every few minutes | every 30 minutes from 08:00 to 17:59 | `*/30 8-17 * * *` |
| Custom: a weekday of the month | the first Monday at 04:00 | `0 4 * * mon#1` |
| Cron | anything else | a cron expression |

All the times of one day share the same minute (`0 2,14` is fine, 02:00 and 14:30 are not):
use a cron expression otherwise, or two plans.

### Beside the other plans

When other plans have a schedule, the editor of a plan shows **when they begin**: a bar for each hour of the
day by the server's clock, as high as many begin in it in the next week, with a line under the hours of this
one. Under the bars are the names of those that begin within half an hour of it: backups, and prunes, checks and
restore tests too. When more of them back up to the same storage than
[it takes at once](storages.md#concurrency-and-limits), it says so: the others wait for their turn, and nothing is lost.

### Cron syntax

Five fields, as in crontab(5): **minute hour day-of-month month day-of-week**.

| Field | Values | Names |
|---|---|---|
| minute | 0–59 | |
| hour | 0–23 | |
| day of month | 1–31, `L` | |
| month | 1–12 | `jan`…`dec` |
| day of week | 0–7 (0 and 7 are Sunday) | `sun`…`sat` |

Each field takes `*`, a number, a range `a-b`, a step `*/n`, `a-b/n` or `a/n`, and lists of
those joined by commas. A range of days may end on Sunday: `sat-sun`. Two additions:

- `L` in the day of the month is its last day, in a list too: `0 3 1,15,L * *`.
- `day#n` in the day of the week is the n-th such day of the month, n from 1 to 5:
  `0 4 * * sat#2` is the second Saturday.

Macros: `@hourly`, `@daily` (or `@midnight`), `@weekly`, `@monthly`, `@yearly` (or
`@annually`).

As in Vixie cron, when both the day of the month and the day of the week are restricted, a
day that matches **either** matches: `0 3 1 * mon` runs on the 1st and on every Monday.

A month without the day asked skips it (day 31 in April). In the
[configuration as code](../admin/config-as-code.md) file, write cron expressions in quotes:
`"0 3 * * *"`.

### Time zone

Schedules use the server's local time: the host's time zone, or `TZ` in a container (UTC if
unset, or if the system does not know that zone, which the dashboard says). The dashboard shows the zone
("Server time · Europe/Rome"). In a browser of another zone the page has every time in that one, the next runs
too, and says so: an hour set in a schedule is always the server's. A backup at 02:30 runs once in
the nights when the hour changes too: when daylight saving time starts, what is set for the skipped
hour runs as the clocks go forward, at 03:00; when it ends, the hour that happens twice counts the
first time only.

### How runs share the machine

- **Queue and limits:** a heavy operation (backup, prune, check, restore test) starts when both its storage
  and the node have room ([limits](storages.md#concurrency-and-limits)); otherwise it waits,
  queued, in order.
- **Who waits for whom:** a backup, a copy and a restore use a repository together. A prune, a
  check and a deletion have it alone: one that is due while others use it moves after them. A check may
  last for hours and writes nothing: meanwhile you browse, search, download and restore as ever, and only
  the backups of that repository wait for it. Whoever looks at a snapshot or restores never waits for one that
  has not begun; while a prune or a deletion runs, a restore says which it waits for. While a plan is restored, or somebody [downloads](restore.md#download-at-once-or-prepared-first)
  from it, its backups go on, before a prune or a check that waits for the end of that; and none of its
  snapshots is removed: the retention is left to the next backup, a deletion whose delay is over to the
  hour after.
- **Already queued:** a run due while the same run is queued, or is reading the files, is skipped.
- **Long copies:** the first copy to a server far away may last for days. The backups of the plan go
  on meanwhile, when there is [room](storages.md#concurrency-and-limits) for both, and what they made
  is copied right after it. A plan with a [command after the
  backup](databases-snapshots-hooks.md#hooks), or after a failure, waits for that command instead: its
  runs that are due before are skipped.
- **Random start delay:** a plan can wait up to 120 minutes after its time, so plans set for
  the same minute do not all start at once.
- **Missed runs:** a run missed while QuickRest was stopped, or the machine suspended, is made
  at the next start or when it wakes, however long ago it was due: the backup, and the prune, the check
  and the restore test too, each once (per plan, on by default). So a computer that is off at night
  needs no other times. The nightly copy of QuickRest's own state and the summary of the week are made up
  in any case.
- **Resumed backups:** a backup interrupted by a stop is queued again first at the next start
  (per plan, on by default), as many times as it takes on a machine that is turned off each evening.
  One that was under way four times in a row when the machine went down by itself waits for its next
  run instead, and a notification says so: it may be what brings it down.
- **USB disks away:** scheduled runs of a plan whose disk is not plugged in are not queued;
  the plan backs up when the disk is plugged in, if that option is on, and the prunes, checks and
  restore tests that were due there meanwhile are made after it.

### Calendar

**Activity → Calendar** shows every scheduled run of the month, plan by plan, so overlaps and
queues show before they happen. The dashboard lists the next 24 hours.

## Retention

The retention says which snapshots of the plan stay; the others are removed by a **forget**,
which runs after each successful backup (on by default) and on each copy. The space they took
is freed by the next **prune**.

All the snapshots of a plan are counted together, whatever folders they have. So a folder that is taken out of a plan
is in no backup any more once the snapshots that have it were removed. To [make a first backup in
stages](plans.md#folders-of-this-machine), add folders to the plan, and leave those that are done.

### Presets

| Preset | Keeps |
|---|---|
| Recent | the last 14 snapshots |
| Standard | 7 daily, 4 weekly, 12 monthly |
| Long | 7 daily, 4 weekly, 12 monthly, 3 yearly |
| Frequent | 24 hourly, 14 daily, 8 weekly, 12 monthly, 2 yearly |
| Forever | every snapshot: nothing is ever removed |

### Counts

Each count keeps the newest snapshot of that many periods; they add up, and a snapshot kept by
one count is kept.

| Field | restic option | Keeps |
|---|---|---|
| Last | `--keep-last` | the newest n snapshots |
| Hourly | `--keep-hourly` | the newest snapshot of each of the last n hours that have one |
| Daily | `--keep-daily` | the same per day |
| Weekly | `--keep-weekly` | per week |
| Monthly | `--keep-monthly` | per month |
| Yearly | `--keep-yearly` | per year |
| Keep everything within | `--keep-within` | every snapshot this recent: `1y6m`, `30d`, `12h` |

Until an hourly, daily, weekly, monthly or yearly count has as many snapshots as it asks for,
restic keeps the oldest snapshot too: with 12 monthly, the first backup stays until twelve
months have one.

Counts go up to 100,000. A retention that is on must keep something (at least one count, or a
"within").

### What it would do

The **Retention** part of the editor draws a **timeline** of the snapshots kept per month with a daily backup,
says how many stay and how old the oldest is, and, for an existing plan, what it would do to
the snapshots there now: "N of M stay, K removed".

### What the retention never removes

- **Pinned** snapshots (tag `qr-pin`): see [pinned snapshots](restore.md#pin-a-snapshot).
- For a week, the snapshot made [before a restore over the files](restore.md#safeguards-of-a-restore-over-files),
  from which that restore can be undone.
- Snapshots that are **not the plan's**: those of an imported repository until made the
  plan's, and anything else in the repository without the plan's tag.
- Anything on an **append-only** storage: there it runs only as a maintenance with a login
  that may delete.
- Anything at all with `PROTECT_SNAPSHOTS=true`.
- Anything while the newest snapshot is dated later than now, as a clock that was wrong
  leaves it: the backup ends with a warning ([what to do](../admin/troubleshooting.md#backups-and-other-operations)).

With **delayed deletions** on, what the retention would remove waits the delay first, with a
notification, and can be kept until then. See [Safeguards](../admin/safeguards.md#delayed-deletions).

### Safer changes

A change to a plan that makes it keep fewer snapshots (counts lowered, the retention turned
on) asks for the password again, and with four-eyes approval on, a second admin's approval.

### Prune

Removing snapshots does not free space by itself: the data they alone used stays in the
repository until a **prune** rewrites it. Prune locks the repository, so schedule it when no
backup runs (default for a new plan in the page: Sundays 04:00). **Rewrite at most (GiB) per
prune** spreads a large cleanup, or a change of pack size, over several nights instead of
locking the repository for a day.
