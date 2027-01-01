# Metrics, webhooks and hooks

What QuickRest sends to, and serves for, other systems: Prometheus metrics, the payload of each
notification service, health check pings, the environment of hook programs, and the audit
sent to syslog.

## Prometheus metrics

`GET /metrics`, in the Prometheus text format (version 0.0.4). Every metric is a gauge.

| Metric | Labels | Value |
|---|---|---|
| `quickrest_up` | `version` | 1 while QuickRest runs |
| `quickrest_operations_active` | — | operations queued or running |
| `quickrest_backup_last_status` | `plan`, `id` | the plan's last backup: 0 success, 1 warning, 2 failed |
| `quickrest_backup_last_success_timestamp_seconds` | `plan`, `id` | when its last good backup ended (Unix time): one that [lacks something that older ones have](../guide/plans.md#when-a-disk-is-not-mounted) does not count |
| `quickrest_backup_last_duration_seconds` | `plan`, `id` | how long that backup took |
| `quickrest_backup_last_added_bytes` | `plan`, `id` | bytes it added, before compression |
| `quickrest_copy_newest_timestamp_seconds` | `plan`, `repo`, `id` | when the newest backup that a copy has was made (Unix time) |
| `quickrest_copy_behind` | `plan`, `repo`, `id` | 1 when a copy has lacked something for [longer than its plan allows](../guide/plans.md#copies-3-2-1) |
| `quickrest_repo_size_bytes` | `repo`, `id` | the repository's size at its last measure |
| `quickrest_repo_tested` | `repo`, `id` | 1 when the repository was tested with its current configuration |
| `quickrest_check_last_status` | `repo`, `id` | the repository's last check: 0 success, 2 failed |
| `quickrest_restore_test_last_status` | `repo`, `id` | its last [restore test](../guide/restore.md#restore-tests): 0 success, 2 failed |

Access: any logged-in session or API token, or `METRICS_TOKEN` (24 characters or more) as a
bearer token that reads `/metrics` and nothing else.

```yaml
# prometheus.yml
scrape_configs:
  - job_name: quickrest
    scheme: https
    tls_config:
      ca_file: /etc/prometheus/quickrest.pem   # quickrest's certificate, or your CA
    authorization:
      credentials_file: /etc/prometheus/quickrest-token
    static_configs:
      - targets: ["backup.lan:28470"]
```

Alerts:

```yaml
groups:
  - name: quickrest
    rules:
      - alert: QuickrestBackupFailed
        expr: quickrest_backup_last_status == 2
        for: 15m
      - alert: QuickrestNoRecentBackup
        expr: time() - quickrest_backup_last_success_timestamp_seconds > 36 * 3600
      - alert: QuickrestBackupsInDoubt
        expr: quickrest_check_last_status == 2 or quickrest_restore_test_last_status == 2
      - alert: QuickrestCopyBehind
        expr: quickrest_copy_behind == 1
      - alert: QuickrestDown
        expr: up{job="quickrest"} == 0
        for: 10m
```

A plan's own [recovery point objective](../guide/monitoring.md#compliance-report) and
notifications cover the same ground from inside QuickRest.

## Notification payloads

Each notification is one message, `QuickRest: <what happened>` (with the install's name in
brackets when one is set), and whether it is **urgent** (failures, warnings, a plan out of its
objective, a copy that is behind, deletions waiting, approvals, a week that needs a look). It is
sent with a POST, within 10 seconds; an answer of 300 or more is a failure, written in the log, and
the message is sent again later, for a day, with a line that says when it was due. An error has its
[code](errors.md) after it. With
[Say why in full](../guide/monitoring.md#notifications) the reason follows on a line of its own, up to 1,000
characters.

| Service | Request |
|---|---|
| ntfy | the text as the body (`text/plain`), headers `Title: QuickRest`, `Priority: high` or `default`, `Tags: warning` or `white_check_mark` |
| Gotify | JSON `{"title": "QuickRest", "message": "…", "priority": 8 or 4}` (the token in the address) |
| Discord | JSON `{"content": "**QuickRest**: …", "allowed_mentions": {"parse": []}}`, cut at 2,000 characters, mentioning nobody |
| Slack | JSON `{"text": "QuickRest: …"}` |
| Telegram | the Bot API's `sendMessage`: JSON with `chat_id`, `text` (plain, never parsed as markup), `disable_notification` when not urgent, no link preview, and `message_thread_id` for a topic |
| JSON webhook | JSON `{"title": "QuickRest", "message": "…", "level": "alert" or "ok"}` |
| Email | SMTP over TLS (465) or STARTTLS, always required (587); the server's certificate checked; subject and text in base64; the subject starts with `QuickRest: ` |

A JSON webhook receives, for example:

```json
{"title": "QuickRest", "message": "QuickRest: Backup Documents failed: Restic failed. (QR-4013)\nunable to open config file: dial tcp 192.0.2.10:22: i/o timeout", "level": "alert"}
```

Addresses on loopback, link-local, multicast or `0.0.0.0` are refused, whatever name leads
there (every address a name resolves to is checked), and redirects are never followed: reach a
service on the same machine by its LAN address.

## Health check pings

A plan's **Address to call** gets a request when a backup starts and when it ends. In the
healthchecks.io convention (hosted or self-hosted, and services that copy it), with a
`text/plain` body of the last lines of the operation's log (up to 10,000 characters):

| When | Request |
|---|---|
| a backup starts | `POST <address>/start` |
| it succeeds | `POST <address>` |
| it fails, is cancelled, or ends with warnings | `POST <address>/fail` |

`/start` and `/fail` go at the end of the address's path, before its query if it has one
(`…/start?create=1`).

An address whose path ends with `/api/push/<token>` is an Uptime Kuma push monitor's, which has
one address for every event and is asked nothing else:

| When | Request |
|---|---|
| a backup starts | none |
| it succeeds | `GET <address>?status=up&msg=OK` |
| it fails, is cancelled, or ends with warnings | `GET <address>?status=down&msg=<the reason>` (up to 250 characters) |

`status` and `msg` replace those the address has; the rest of its query stays.

An answer of 300 or more, or none in 10 seconds, is written in the operation's log and changes
nothing of the backup. A backup stopped with QuickRest sends nothing at its end: it goes on at
the next start.

## Hooks

Programs in the hooks folder, run by a plan before and after its backups, and around a
restore that puts files back where they were. Rules, examples and
when each runs: [Hooks](../guide/databases-snapshots-hooks.md#hooks). Their environment:

| Variable | Value |
|---|---|
| `QUICKREST_EVENT` | `before`, `after`, `failure`, `restore_before` or `restore_after` |
| `QUICKREST_PLAN_ID`, `QUICKREST_PLAN_NAME` | the plan |
| `QUICKREST_REPO_NAME` | the repository |
| `QUICKREST_OPERATION_ID` | the operation's number |
| `QUICKREST_STATUS` | the operation's status so far |
| `QUICKREST_SNAPSHOT_ID` | the new snapshot (after a backup) |
| `QUICKREST_ERROR` | the error (after a failure), secrets masked, at most 2,000 characters |
| `PATH`, `LANG` | the service's `PATH`; `C.UTF-8` |

No arguments, no other variable, no shell. 15 minutes at most (one minute after a cancel).

## Audit to syslog

With `AUDIT_SYSLOG`, every line of the audit log is also sent to a syslog server, in RFC 5424:

| Value | Transport |
|---|---|
| `udp://host:514` | UDP |
| `tcp://host:601` | TCP, each message framed with its length (RFC 6587) |
| `tls://host:6514` | TLS (RFC 5425), framed the same way, the server's certificate checked against the system's authorities |

Each line names who (a person, `token:<name>`, or QuickRest itself), what, and from which
address. A thread of its own sends them, so a slow or absent server never holds QuickRest up.
Lines are not kept for later: those that could not be sent are counted, and the next message
that goes ends with how many (`(3 earlier audit lines could not be sent)`).

The log (Activity → Log, or the journal) says when the server cannot be reached and why, and,
over TCP and TLS, when it takes the audit again and how many lines were lost. QuickRest tries
again with the next line, 30 seconds after a failure or later.

What no sender can tell: over UDP, whether a line arrived; over TCP and TLS, a line sent at
the very moment the server stops, since syslog has no receipt. A server restarted between two
lines is noticed, and the next one goes over a new connection.

## The configuration in git

[Configuration as code](../admin/config-as-code.md) reads plans, storages and settings from a
YAML file deployed by Ansible, Salt, Puppet or `scp`, with `quickrest config check` as the
validation step.
