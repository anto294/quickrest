# Monitoring and notifications

How to see what QuickRest did and will do, how to be told when something goes wrong, and how
to feed other systems: the dashboard, Activity, the extended log, the compliance report, notifications,
health check pings, metrics, the audit log.

## Dashboard

The first page. From top to bottom:

- **The headline**: "Everything is protected", or what is wrong first (errors found in the backups, a
  backup failing, a plan late, one with no backup yet, a check or a restore test that could not be
  made, a last backup that ended with a warning, a plan paused), with "N of M plans on time" and how
  many were restored in a test lately; beside it the bytes protected, the success rate over 90 days and
  the next run.
- **Needs attention**: problems to act on (a storage full soon, a plan out of its objective,
  snapshots waiting to be deleted, approvals waiting, a newer release, a configuration as code
  refused).
- **Make the backups safe**: the checklist of the [first steps](../getting-started/first-steps.md#the-checklist),
  until done.
- **Running now**, and **Ready to download** when there are files
  [prepared from the backups](restore.md#download-at-once-or-prepared-first).
- **Last 14 days** (more, when the window is wide): the backups of each plan as a row of squares, one a day,
  colored by its worst; and **Next 24 hours**.
- **Plans**: each plan's state, last runs, last good backup, size, and when a restore was last tested. A
  plan is **Late** when a run was due more than three hours ago and was not made; a schedule just changed
  counts from its change on. It is **Errors found** when the last check, or the last restore test, of its
  repository or of a copy found something wrong, and **Not proven** when it could not be made: until
  the same goes well ([what to do](../admin/troubleshooting.md#a-damaged-repository)). It is **Copy behind**
  when a [copy](plans.md#copies-3-2-1) has lacked the backups for longer than the plan allows, as one on a disk
  that nobody has brought for a month.
- **Space used**: what the repositories take at the end of each day, per storage, with the
  pace ("grows about 3 GiB a month") and a forecast ("full in about 40 days at this pace")
  once a week has been measured.
- **Storages**, each with how fast it grows and the room it has, and **Latest events**.

The dashboard shows the server's time zone ("Server time · Europe/Rome"), or, in a browser of another one, that
the times are yours ([more](schedules-and-retention.md#time-zone)).

## Activity

**Activity → Operations**: every operation, newest first, with its plan or repository, who or
what started it, when, how long it took, its result, and its log. They show a page at a time,
of 25, 50 or 100 rows (kept in this browser). Filter by operation, result and plan: the filters
look at the whole history, not only at the page. The history keeps the operations of the last
365 days, 50,000 at most.

| Result | Meaning |
|---|---|
| Queued | waiting for room (limits) or for its repository |
| Running | with its phase (before hook, downloading, backing up, retention, copying, after hook…), progress, speed and time left. The speed is of the last seconds, and of the files gone through: those that did not change count too, so it is not what goes to the storage. While a slower storage is waited for, the speed is that of what goes there or comes from there. For a REST server it is an average, known once two groups of packs are through: until then, for some minutes with large packs, neither the speed nor the time left is shown. Of a copy, a check and a prune restic counts packs, the files in which a repository keeps its data: how many are done, of how many. A copy says what that makes in bytes too, near enough (≈). A prune has more steps, and so has a copy of more than one snapshot: the time is then that of the step |
| Success | done |
| Warning | done, with something to look at (files that could not be read, a copy that failed, something of its [containers](plans.md#containers) that no plan backs up) |
| Failed | did not complete: the error, and a hint when QuickRest knows the cause |
| Cancelled | stopped from the page: restic stops cleanly and removes its lock |
| Interrupted | stopped by a restart of QuickRest (a backup is resumed if its plan says so) |

**Started by**: Schedule, Manual, a missed run, resumed after a restart, a disk plugged in, a
delayed deletion, or QuickRest itself.

Each finished backup keeps restic's summary: files new, changed and unchanged, data added
(before and after compression), bytes read, duration, the snapshot's ID, and the copies.

Operators can **Stop** a running operation. Admins can remove operations from the history
(the snapshots they made stay; the removal is audited): those chosen on the page shown. In
advanced mode **Export CSV** saves every operation the filters let through, on all the pages.

**Activity → Log** (advanced mode): the log of QuickRest, filtered by source:

| Source | What |
|---|---|
| QuickRest | the core: start, configuration, checks |
| Scheduler | runs queued by schedules |
| Restic, Rclone | the programs' output |
| Hooks | hook programs' output |
| Notifications | notifications sent or failed |
| Web server | the gateway: logins, refusals |
| Audit: who did what | every change, and every download from a backup: who, what, from where |

**Activity → Calendar**: every scheduled run of the month, and the runs already made, as far
back as the history goes. A day with many shows the failed ones first.

## The extended log

The log of an operation says how it went. Its extended log says how it got there: each program that was
started (restic, rclone, the dump of a database, a hook) with what it was told, how it ended and after how long;
each new try, of restic, of rclone and of QuickRest itself; what was waited for. It is for two questions: why a
backup took so long, and what a storage answered before it failed.

- **Of a plan**: **Log** on its page, with the backups, the checks, the restores and whatever else ran on its
  repositories, newest first.
- **Of one operation**: **Extended log** in its details.
- **In a terminal**: `quickrest log PLAN --full` for the newest of a plan, or `quickrest log ID --full`; with
  `--follow` it goes on until the operation ends ([more](../reference/cli.md#the-log-of-an-operation)).

**Steps** leaves out the details, **Everything** has them, **Problems** is the new tries, the warnings and the
errors alone. **Download** saves all of it in a file, to look for something in it or to ask somebody for help. No
password and no key is in it, but the names of your folders, files, storages and servers are: read it before you
give it to somebody.

| A line | What it means |
|---|---|
| `Load(…) returned error, retrying after 1.2s` | restic did not get something from the storage, or could not write it there, and asks again by itself, for 15 minutes at most |
| `pacer: low level retry 2/10 (error …)` | the same of rclone's, which asks ten times at most. A few in a night are nothing to care about; many say that the storage, or the network on the way to it, does not keep up |
| `pacer: Rate limited, increasing sleep to 2s` | the service wants fewer requests, and rclone waits longer between one and the next. On Google Drive an [access of your own](cloud-drives.md#google-drive) helps |
| `Attempt 2 of 4` | QuickRest begins the whole backup again, as the plan says under **When a backup fails** |
| `Waiting for its turn` | as many operations are at work as the [limits](storages.md#concurrency-and-limits) let |

### Every request of rclone

Where a storage goes through rclone (a cloud drive, S3, SFTP, SMB, FTP, WebDAV), the log can have each of its
requests too: **Edit → Advanced → Extended log → Log every request of rclone**, in the plan that it is for. They
are under **Everything**, from the next operation on. They are very many, two or three for each pack of data: turn
it off once you know what you wanted to.

### What is kept

The lines of the last 30 days, 300,000 at most, which take some 45 MB. Of one operation they are the last 20,000
requests, and apart from those the last 5,000 steps and the last 5,000 lines on what went wrong: how it ended is
always there, and a line says how many are not. They are in a file of their own, `steps.db` in the
[configuration folder](../reference/files.md#in-the-configuration-folder), which no backup waits for: where it cannot
be written, as on a full disk, the lines are lost and the backup goes on. No copy of QuickRest's state has it.

## Compliance report

**Report** shows, for a period of 7, 30, 90, 180 or 365 days, how each plan kept its
[recovery point objective](../getting-started/concepts.md#recovery-point-objective-rpo):

- per plan: its objective, the time within it (as a percentage), the breaches and the longest
  gap, the last backup, backups and failures, restore tests, checks, copies (and how many are off
  this machine: in a cloud, on a server that is not this machine itself, in a folder that is a share
  of one; and how many are [behind](plans.md#copies-3-2-1) now), retention;
- in all: plans with an objective, those within it now, the average time within;
- the encryption used.

A recovery point is the start of a backup that went well, with or without warnings. One that
[lacks something that older ones have](plans.md#when-a-disk-is-not-mounted), a disk that was not mounted
for example, is not a recovery point, and is counted with the failures. Plans
paused or never backed up are not measured. **Print** it or save it as PDF for an audit; CSV
and JSON exports carry the same figures (`GET /api/v1/report?days=N` too).

## Notifications

**Settings → Notifications.** One service, chosen once, gets every notification:

| Service | Address to give |
|---|---|
| ntfy | the topic address, for example `https://ntfy.sh/my-topic` |
| Gotify | the message address with its token: `https://gotify.example.com/message?token=…` |
| Discord | a channel's webhook address |
| Slack | a channel's incoming webhook address |
| Telegram | the bot token (from @BotFather) and the chat (a number; a group's starts with `-100`; or `@channel`) |
| JSON webhook | any http or https address: it receives a JSON document per notification |
| Email | an SMTP server, always encrypted: TLS from the start (usually 465) or STARTTLS, required (usually 587); sender; up to 10 recipients; a user and password if the server needs them |

**Notify**: on **Failures and warnings** (default), **Every operation**, or **Never**.
**Say why in full**: a failure or a warning also says, on a line of its own, which folder or file it was, or what
the server answered. Without it a message has its words alone ("Restic failed."), and one opens the page to know. The
names of your folders, files and servers go to the service then, and to whoever reads there: leave it off where that is
not for them. It is on in a new install, and off in one made up to 0.3.14 until you turn it on.
**Snapshots about to be deleted**, shown where [deletions wait](../admin/safeguards.md#delayed-deletions): a message
after each backup whose retention is about to delete some, for each repository of the plan. With some plans that is many
a night: turn it off, and one still comes when a person deletes snapshots, or when a retention would delete more than it
leaves, as after a change of it by mistake. What waits is in the page all the same.
**Send a test** checks the address, and says why when nothing could be sent. The address is kept
with the secrets, never shown again. From a terminal: `quickrest change-settings` and
[`quickrest test-notification`](../reference/cli.md#settings-notifications-copies).

Notification addresses may not be loopback, link-local, multicast or `0.0.0.0` addresses: a
service on the same machine is reached by its LAN address or name, not `localhost`.

What is notified:

| Event | Urgent |
|---|---|
| A backup, a restore test, a check, a prune, a retention run, a restore, a [file prepared for download](restore.md#download-at-once-or-prepared-first) or a maintenance failed, or completed with warnings; and whether a container [stopped for it](plans.md#while-their-files-are-read) does not run again | yes |
| One of them completed (with "Every operation") | no |
| A restart stopped a restore; the machine went down so many times during a backup, or QuickRest was stopped so many times while it prepared a download, that it is not tried again | yes |
| A plan went out of its recovery point objective, and when it is back | yes / no |
| The copies on a storage are [behind](plans.md#copies-3-2-1), and when they are all up to date again: one for all of them | yes / no |
| Snapshots will be deleted after a delay (delayed deletions): by a retention after a backup, unless you turn that off; by a person, or by a retention that would delete more than it leaves, always | yes |
| A request waits for an admin's approval (four eyes) | yes |
| A USB disk's backups are done: it can be unplugged | no, yes if some failed |
| No operation can start, because the history cannot be written (the disk of the configuration is full) | yes, once |
| The summary of the week, with the plans that need a look | yes when one is failing, late or without a backup |

A notification that cannot be sent (the network is down, the service does not answer) is tried
again for a day, after 1, 5, 15 and 30 minutes and then every hour, and says that it is late. It
goes where the settings say by then: nowhere, when notifications were turned off meanwhile. A
restart of QuickRest loses those that wait. One that the service was given, without an answer in
time, is not sent again: it may have arrived. For the case where nothing leaves the machine for
long, let a service that expects a sign of life tell you: [health check pings](#health-check-pings).

Each notification starts with the install's name when one is set (Settings → General →
Name), to tell several installs apart. The payload of each service is in
[Integrations](../reference/integrations.md#notification-payloads).

### Summary of the week

On Mondays at 08:00 by default (**Summary of the week**, any schedule, or off): how the last 7
days went, the number of backups and how many went well, and the plans that need a look (errors found
in the backups, last backup failed or ended with a warning, late, never backed up, not proven, a copy behind). Sent unless
notifications are set to Never. When the machine was off at that time it goes at the next start, once the
runs that were missed too are over.

## Health check pings

A plan's **Address to call** (advanced → Outside monitoring) tells a service of each backup, so
that it warns you when one fails, and also when none comes any more (this machine is off, or
QuickRest is). Two kinds of service are known, from the address alone:

- **healthchecks.io**, hosted or self-hosted, and services that copy its format: paste the
  check's ping address. One with `?create=1` at its end works too. The service gets the last
  lines of the operation's log.
- **Uptime Kuma**: paste the address of a monitor of type *Push*, as its page gives it. Set the
  monitor's heartbeat interval longer than the time between two backups: at the default, a
  minute, it would call the plan down between one backup and the next.

| When | healthchecks.io | Uptime Kuma |
|---|---|---|
| A backup starts | "started" | nothing |
| It succeeds | up | up |
| It fails, is cancelled, or ends with warnings | down, with the log | down, with the reason |

A backup stopped with QuickRest (an update, a restart of the machine) is not told as a
failure: it goes on at the next start. Nor is one that gives way to a restore, or to a change of its
plan, and is made again. The requests themselves are in
[Integrations](../reference/integrations.md#health-check-pings).

## Metrics (Prometheus)

`GET /metrics` serves the state in the Prometheus text format: whether QuickRest runs, the
operations queued or running, each plan's last backup (status, end time, duration, data
added), and each repository's size and test state. Read it with any logged-in session or API token, or set
`METRICS_TOKEN` (24 characters or more) and scrape with `Authorization: Bearer <token>`; that
token reads `/metrics` and nothing else. The list of metrics and an alert example:
[Integrations](../reference/integrations.md#prometheus-metrics).

## Audit log

Every change (plans, storages, settings, keys, people, tokens, approvals), every login (good
or not), every request refused by role, every protected operation, and every file or folder
downloaded from a backup is written to the audit log with who, what and from which address.
Read it in **Activity → Log**, source "Audit: who did what", or in the journal.

A download is written like this, as soon as its first bytes go, so one stopped halfway is there
too. Opening folders and searching are not written: they show names, not contents.

```text
Download from snapshot 3fa9c1d2 of Documents by "anna" from "192.0.2.20": "/srv/documents/contract.pdf"
```

A file [prepared first](restore.md#download-at-once-or-prepared-first) has a line when it is asked for, one
each time it is downloaded (one that goes on from where it broke off is the same download), and one when
somebody deletes it:

```text
File prepared for download from snapshot 3fa9c1d2 of Documents by "anna" from "192.0.2.20": "/srv/documents" as zip
Download of a file prepared from snapshot 3fa9c1d2 of Documents by "anna" from "192.0.2.20": "/srv/documents" as zip
Deleted, a file prepared for download from snapshot 3fa9c1d2 of Documents by "anna" from "192.0.2.20": "/srv/documents" as zip
```

Everyone who can log in reads the log, viewers too: they see the names of the files that were
downloaded, as they see those of a restore over files.

To keep it outside this machine (a SIEM), set `AUDIT_SYSLOG`: every audit line is also sent
to a syslog server in RFC 5424, over `udp://host:514`, `tcp://host:601` or
`tls://host:6514` (the server's certificate checked against the system's authorities). Whoever
takes this machine cannot erase what was already sent. The log says when that server cannot be
reached ([what happens to the lines meanwhile](../reference/integrations.md#audit-to-syslog)).

## Log files

The log goes to the journal (`journalctl -u quickrest`) and, with `LOG_FILE` (set by the
packages to `/var/log/quickrest/quickrest.log`), to a file of mode 0640, group `adm`, rotated
daily by logrotate into `/var/log/quickrest/archive`, compressed, kept a year. QuickRest
reopens the file when logrotate moves it.
