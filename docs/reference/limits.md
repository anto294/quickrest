# Limits and defaults

Every limit QuickRest enforces on what it is given, and the default of every setting. A value
outside its range is refused with the field's name, by the page, the API and the
configuration as code alike.

Two kinds of default appear below:

- **New plan in the page**: what the plan editor fills in for you.
- **Field left out**: what a field takes when the API or a [configuration as code](../admin/config-as-code.md)
  file leaves it out (`quickrest config export` writes every field, so an export never depends
  on these).

## Plans

| Field | Range | New plan in the page | Field left out |
|---|---|---|---|
| `name` | 1–80 characters | the template's | — (required) |
| `path` (in the storage) | up to 16 folders, 128 characters each | from the name | — (required) |
| `paths` | up to 100, 4,096 characters each, inside `BACKUP_ROOTS` | the template's | none |
| `containers` | up to 100: `docker:NAME`, `docker:PROJECT/*` for all those of a project, the same with `podman:` | those chosen | none |
| `containers_meanwhile` (while their files are read) | `run`, `stop`, `pause` | `run` | `run` |
| `containers_minutes` (for at most) | 0–1,440 (0: for as long as it takes) | 60 | 60 |
| `excludes`, `iexcludes` | up to 500 patterns, 1,024 characters each | the template's | none |
| `exclude_caches` | on/off | on | on |
| `one_file_system` | on/off | off | off |
| `exclude_larger_than` | a size such as `500M`, `2G` (K, M, G, T) | none | none |
| `tags` | up to 20; not starting with `qr-` | none | none |
| `schedule` | cron, or empty for manual | `0 3 * * *` (the template's) | manual |
| `start_delay` | 0–120 minutes | 0 | 0 |
| `run_missed` | on/off | on | on |
| `resume` | on/off | on | on |
| `retention` | each count 0–100,000; `keep_within` as `1y2m3d4h` | 7 daily, 4 weekly, 12 monthly | 7 daily, 4 weekly, 12 monthly |
| `forget` (after each backup) | on/off; on needs a retention that keeps something | on | on |
| `prune_schedule` | cron or empty | `0 4 * * 0` | never |
| `prune_budget` | 0–100,000 GiB (0: no limit) | 0 | 0 |
| `check_schedule` | cron or empty | `0 5 1 * *` | never |
| `check_subset` | empty (structure only), `*/m` (a rotating 1/m), `n/m` (that slice), `p%` (a percentage, up to 100) | `*/12` | structure only |
| `verify_schedule` (restore test) | cron or empty | `0 6 * * 0` | `@weekly` |
| `retries` | 0–5 | 2 | 2 |
| `retry_delay` | 1–1,440 minutes | 10 | 10 |
| `rpo_hours` | 0–8,760 (0: none) | 0 | 0 |
| `copy_days` | 0–366 (0: never) | 35 | 35 |
| `low_priority` | on/off | off | off |
| `log_requests` ([each request of rclone in the log](../guide/monitoring.md#the-extended-log)) | on/off | off | off |
| `compression` | `auto`, `off`, `max` | `auto` | `auto` |
| `pack_size` | 0 (restic's 16 MiB) or 4–128 MiB | 0 | 0 |
| `own_key` | on/off | off | off |
| `fs_snapshot` | on/off | off | off |
| `replicas` | up to 5 | none | none |
| `enabled` | on/off | on | on |
| `source_keep` (storage folder) | on/off | on | on |

## Storages

| Field | Range | Default |
|---|---|---|
| `name` | 1–80 characters | — |
| `kind` | `local`, `rest`, `rclone` | — |
| `max_concurrent` | 1–32 | 4 for `local`, 2 for the others |
| `limit_upload`, `limit_download` | 0–10,000,000 KiB/s (0: none) | 0 |
| `limit_from`, `limit_to` | `HH:MM`, both or neither, not equal | always |
| `connections` | 0 (restic's: 2 local, 5 others) – 64 | 0 |
| `wake_mac` | a MAC address, or empty | empty |
| `wake_wait` | 10–900 seconds | 120 |
| a plain rclone option | up to 1,024 characters | rclone's |
| a secret rclone option | up to 16,384 characters (a service account's JSON) | — |
| `on_plug` (USB disk) | on/off | on |

## Settings

| Setting | Range | Default |
|---|---|---|
| Name of the install | up to 60 characters | none |
| Heavy operations at once (node) | 1–64 | 4 |
| Notify | failures, always, never | failures (and warnings) |
| Notification service | ntfy, Gotify, JSON, Discord, Slack, Telegram, email | ntfy (not set up) |
| Email: port, encryption | 1–65535; TLS or STARTTLS | 465, TLS |
| Email recipients | up to 10, 254 characters each | — |
| Summary of the week | cron or off | Mondays 08:00 (`0 8 * * 1`) |
| Copies of the state: when | cron or off | every night 00:15 (`15 0 * * *`) |
| Copies of the state: kept | 0–365 | 14 |
| Delay of deletions | 0–720 hours | 0 (off) |
| Files prepared for download: kept | 1–168 hours | 24 |
| Mode | basic, advanced | chosen at the first login |
| Notification language | English | English |

## People, sessions, tokens

| What | Limit |
|---|---|
| Password | 8 to 256 characters |
| People | up to 200, besides the main account |
| Name of a person | letters, digits, `.`, `-`, `_`, `@`; up to 64; not `.` or `..` alone |
| Session | ends after 12 hours without a request, 7 days after the login (12 hours for single sign-on); 1,000 sessions at most |
| Wrong passwords | 10 within 15 minutes from one address refuse it for a while; slowed down globally too |
| Password checks | one at a time, a few tenths of a second each; 5 more from the same address wait for their turn, for up to 10 seconds, and any other is told "Too many attempts" |
| Wrong one-time codes | 5, then codes refused for 15 minutes, doubling up to a day |
| Re-authentication by the provider (single sign-on) | counts for 5 minutes |
| API tokens | up to 100; 256 random bits; ends in 30 days, 90 days, a year, or never; kept to at most 100 plans |
| Metrics token | at least 24 characters |
| Approval (four eyes) | used once, within an hour |

## Keys and state

| What | Limit |
|---|---|
| Global or own key typed | at least 12 characters (empty generates 32 random ones) |
| Change of a key | one at a time; it waits up to 20 seconds for a repository in use, which then keeps its key; after 100 seconds the page is answered and the change goes on, in Activity |
| Passphrase of an exported state | at least 12 characters |
| Secret value (a password, an address) | up to 4,096 characters |
| Sealed state brought in | up to 8 MiB |
| Key file of `SECRETS_KEY=file:` | at least 32 bytes |

## Operations

| What | Limit |
|---|---|
| A hook | 15 minutes (1 minute after a cancel) |
| Dry run | stopped after a minute; one at a time |
| Paths of one restore | 1–100 |
| Preview of a restore | stopped after 90 seconds (it then says it is partial); one at a time; the first 5,000 changes, 200 shown in the page |
| Folders a rollback keeps though the snapshot does not hold them | 500; with more, the rollback is refused |
| A snapshot made [before a restore over the files](../guide/restore.md#safeguards-of-a-restore-over-files) | the retention leaves it for a week, the last 50 of each plan |
| Files and folders [of a storage](../guide/plans.md#a-folder-of-a-storage) that cannot be downloaded | the first 50 are named in the log, and all are counted; with more than 1,000, what was deleted in the storage stays in the local copy until they are fewer |
| A download straight from a backup that stands still, as one left paused | ends after an hour |
| Files prepared for download | one at a time; refused when less than 512 MiB would be left on their disk; begun again after a restart, up to three times |
| Signing in to a cloud from the page | one at a time, within 30 minutes; the storage saved within an hour after it |
| Restic console output kept | the last 400 lines |
| The [extended log](../guide/monitoring.md#the-extended-log) | 30 days, 300,000 lines in all; of one operation the last 20,000 requests, the last 5,000 steps and the last 5,000 warnings and errors; a line up to 4,000 characters; read 1,000 at a time at most |
| Lists of files, changes of a comparison | the first 5,000 entries |
| Snapshots read again from outside | within 6 hours, or at once with Read again |
| A notification | 10 seconds; one that cannot be sent is tried again for 24 hours, up to 100 at a time; a health check ping's body up to 10,000 characters |
| The audit sent to a syslog server | 8,192 bytes a line; up to 1,000 lines wait; a server that cannot be reached is tried again after 30 seconds |
| Test of a storage reached through rclone | the connection given up after 20 seconds; the whole test after a minute |
| Test of a REST server | the connection given up after 20 seconds; then 10 seconds for the TLS handshake (https) and 15 for the check of deletions |
| Missed runs made up | the last one of each schedule, however long ago |
| The error passed to a failure hook | 2,000 characters |
| Operations listed per request (API) | 1–500, default 100 |
| Compliance report | 1–365 days |

## Configuration as code

| What | Limit |
|---|---|
| File size | 1 MiB |
| YAML | one document; no anchors or aliases |
| Owner | root (or the user the core runs as); not writable by group or others; not readable by them when it holds a secret |
