# HTTP API

Everything the page does goes through a versioned JSON API under `/api/v1/`, open to scripts
with [API tokens](../admin/people-and-sign-in.md#api-tokens). This page lists how to
authenticate, the conventions, and every route with the role it needs.

> [!NOTE]
> QuickRest is 0.x: the API may still change between minor releases. Changes are in the
> [changelog](../../CHANGELOG.md). The bodies of requests and answers are the page's own; the
> page's code (`web/`) is the most complete example of each.

## Authentication

| Way | Send | For |
|---|---|---|
| API token | `Authorization: Bearer qrt_<id>_<secret>` | scripts, CI, monitoring (recommended) |
| Session | the `qr_session` cookie from `POST /api/v1/login` | the page |
| HTTP Basic | `Authorization: Basic …` with a person's username and password | scripts, only for a person without a second factor, while passwords may log in |
| Metrics token | `Authorization: Bearer <METRICS_TOKEN>` | `GET /metrics` only |

Without credentials, only `/healthz`, the login page and its files, and the first setup
answer.

```bash
TOKEN=qrt_…
BASE=https://backup.example.com:28470
curl -fsS -H "Authorization: Bearer $TOKEN" "$BASE/api/v1/status"
```

Use `--cacert` with QuickRest's certificate (or your own) rather than `-k`.

## Conventions

- **JSON** in and out (`Content-Type: application/json`), except downloads and `/metrics`.
- **Changes from a session** (any method but GET, HEAD, OPTIONS) need the header
  `X-Requested-With: fetch`, and an `Origin` that matches the `Host`, so other sites cannot
  send them. Requests with an API token do not need it.
- **Errors** answer with a status of 400 or more and a body
  `{"error": "<name>", "number": "<code>", "problems": [...]}`: the error by its name (`not_found`,
  `storage_in_use`, `repo_locked`…), and by [the code](errors.md) that people see (`QR-1010`), `""` for one that
  has none. Neither changes from one version to the next. `problems` lists the fields that did not pass the
  checks, for a save. In it, in `error_code` of an operation and in what was tested, errors go by their names.
  `params`, there for some codes, has what the message needs: the limits of a
  password (`min`, `max`), the `address` of a server that does not answer, or in `text` what
  the system said.
- **Operations** (backups, checks, restores…) are queued: the request answers `202 Accepted`
  with the operation (its `id`, kind, status). Follow it with `GET /api/v1/operations/{id}`. A
  run already queued answers `409` with `already_queued` and that operation.
- **IDs**: plans, storages and repositories have IDs of 8 lowercase letters and digits. A
  plan's main repository has the plan's ID; each copy has its own.

### Protected operations

Requests that touch keys, QuickRest's state, people, tokens, or delete snapshots need the
person's password again, in headers (percent-encoded):

| Header | Value |
|---|---|
| `X-Reauth-Password` | the password |
| `X-Reauth-Code` | the one-time code, when the second factor is on |
| `X-Approval-Reason` | with four eyes on: why, for the admin who approves |

API tokens never pass these: they need a person. The routes are marked **P** below.

With four-eyes approval on, the first request answers `403` with
`{"error": "approval_pending", "approval": {...}}`; once another admin approved it (in the
page, or `POST /api/v1/approvals/{id}/approve`), the **same request**, byte for byte, sent again
within an hour runs once.

### Changing what was read

A plan, a storage and the settings are sent back whole. `GET /api/v1/config` gives each a `rev`,
which is another one as soon as anything in it changes. Send it back with the document: when what
it names was changed by somebody else meanwhile, the answer is `409 changed_elsewhere` and
nothing is saved, instead of undoing that change. Read it again, then change it. A document
without `rev` is written over whatever is there.

The single sign-on settings of `GET /api/v1/oidc` have a `rev` too, and `PUT` follows the same
rule. Of a person, `PUT /api/v1/users/{name}` changes only what is sent: leave `roles` out to
set a password.

The whole configuration has a `rev` of its own, which is `config_rev` in `GET /api/v1/status`:
read the configuration again when it is not the one you have.

## Roles

**V** viewer (any role), **O** operator, **R** restorer, **A** admin. Operator and restorer
routes are open to admins too. A route not listed in the core's table is for admins.

A token kept to some plans reaches only those plans' routes: their backup and retention,
their repositories' snapshots and operations, and nothing else.

## Routes

### Service

| Method and path | Role | Does |
|---|---|---|
| `GET /healthz` | none | `ok` |
| `GET /metrics` | V, or the metrics token | Prometheus metrics ([list](integrations.md#prometheus-metrics)) |
| `GET /api/v1/status` | V | version, operations running and queued, problems to look at; of each plan its last backup, its last good one, its next run, its last good restore test; `doubts`: the last check and the last restore test of each of its repositories, when they failed (`damaged`: something wrong was found); `copies`: of each of its copies when the newest backup that it has was made (`has`), the first one that it lacks (`lacks`), both `null` when there is none, and whether it is [behind](../guide/plans.md#copies-3-2-1) (`behind`); and `lacks`: its last backup has less than the older ones ([what](../guide/plans.md#when-a-disk-is-not-mounted)); `undelivered` (`{"since", "text"}`, else `null`): since when no notification gets through, and why; `archives`, another number as soon as the [files prepared for download](#repositories-and-snapshots) are others |
| `GET /api/v1/system` | V | programs, roots, time zone, uptime; `disks`, the space of each and the folders on it, whose `use` is `config`, `staging`, `downloads`, `repo` or `restore` (one that [does not answer](../guide/plans.md#when-a-share-does-not-answer) is `silent`, and has no numbers); and `proxy`: the one [servers are reached through](../admin/network-and-https.md#getting-out-through-a-proxy), `{"https", "http", "straight"}` without the logins, `null` for none |
| `GET /api/v1/dashboard` | V | the dashboard's figures |
| `GET /api/v1/calendar?from=&to=` | V | the scheduled runs between two times (Unix seconds, at most 62 days apart) |
| `GET /api/v1/calendar/past?from=&to=` | V | the backups, prunes, checks and restore tests that ran between two times: `{"runs": [{"id", "at", "kind", "plan", "repo", "status"}], "truncated"}`, newest first, 5,000 at most (past that, `truncated`, and the failed ones stay) |
| `GET /api/v1/cron` | V | the next runs of a cron expression (`?expr=`) |
| `GET /api/v1/report?days=N` | V | the compliance report over N days (1 to 365) |
| `GET /api/v1/disks` | V | disks plugged in, for USB storages |
| `POST /api/v1/update/check` | A | ask GitHub for the latest release now |
| `POST /api/v1/update/install` | A, P | install it (package repository: apt, dnf, pacman; `UPDATE_FROM_UI=true`); 409 `update_restore` while a restore is under way |

### Login and people (the gateway's)

| Method and path | Role | Does |
|---|---|---|
| `POST /api/v1/setup` | none | the first setup, with the code from the log |
| `POST /api/v1/login`, `POST /api/v1/logout` | none / any | log in (username, password, code), log out |
| `GET /api/v1/auth`, `PUT /api/v1/auth` | any | who am I (name, roles, kind); change my credentials: `current`, and `password`, the new one; the main account also gives its `username`, and an empty `password` keeps the current one |
| `POST /api/v1/auth/totp`, `…/totp/confirm`, `…/totp/disable` | any | my second factor |
| `GET /api/v1/users`, `POST /api/v1/users` | A (P to add) | the people; add one |
| `PUT /api/v1/users/{name}`, `DELETE /api/v1/users/{name}` | A, P | change, remove a person |
| `GET /api/v1/tokens`, `POST /api/v1/tokens` | A (P to make) | API tokens; make one |
| `DELETE /api/v1/tokens/{id}` | A, P | revoke a token |
| `GET /api/v1/oidc`, `PUT`, `DELETE`, `POST /api/v1/oidc/test` | A (P to change) | single sign-on settings |
| `GET /api/v1/approvals`, `GET /api/v1/approvals/{id}` | any | requests for approval |
| `POST /api/v1/approvals/{id}/approve`, `…/deny` | A | decide another admin's request |
| `PUT /api/v1/approvals/settings` | A, P | turn four eyes on or off |

### Configuration

| Method and path | Role | Does |
|---|---|---|
| `GET /api/v1/config` | V | settings, storages, plans, repositories, roots (never a secret); with a `rev` for each and for the whole ([below](#changing-what-was-read)). Of a storage, `offsite` says whether it is off this machine: a cloud, a server that is not this machine itself, a folder that is a share of one; `inside` whether it is [inside the container](../getting-started/install.md#out-of-the-container) that QuickRest runs in, and goes away with it, as the folders in `roots.inside` are (there `roots.usual` has where the usual folders of the machine are, `{"/home": "/source/home"}`, and is null on a machine); `first_folder` what the first folder of a path in it has to be, `bucket`, `container` or `share`, and nothing where any will do. Of a plan, `repositories` (`[{"path", "plan", "left_out"}]`) are those of this machine among its folders: its backups leave out its own, and that of a plan that backs up its own |
| `PUT /api/v1/settings` | A | change settings |
| `GET /api/v1/declared/export` | A | the configuration as a YAML file of configuration as code |
| `POST /api/v1/notify/test` | A | send a test notification |
| `GET /api/v1/browse?path=` | A | list a folder of this machine inside `BACKUP_ROOTS`; of a link, where it leads (`to`) |
| `GET /api/v1/containers` | A | the containers of this machine ([below](#containers)) |

#### Containers

`GET /api/v1/containers` asks Docker and Podman, and answers
`{"inside", "runtimes", "containers", "uncovered", "leads"}`:

- `inside`: whether QuickRest runs in a container itself, and sees only the folders it was given;
- `runtimes`: for `docker` and `podman`, `{"state", "text"}`: `ok`, `none` (not on this machine),
  `off` (nobody answers), `denied`, `silent` (anything else), `unset` (root wants it not asked), and
  in `text` why, in words;
- `containers`: each `{"runtime", "name", "image", "state", "project", "database", "folders"}`.
  `database` is null, or `{"kind", "user", "password", "plans"}`: `password` is the name of the
  variable the container has it in, never the password, and `plans` those that make its dump. Of
  `folders` each is `{"path", "filesystem", "volume", "inside", "holds", "writes", "problem", "plans"}`:
  `path` is where it is with its links followed, since a backup follows none; `filesystem` is where
  the filesystem it is on begins, from which a plan with `one_file_system` gets to it; `volume` is
  null for a folder of the machine and `""` for a volume without a name; `inside` is where the
  container has it; `holds` is `data`, `database` (its files), `recipe` (`compose.yaml`, `.env`) or `machine`
  (something it was lent: a socket, the time zone); `writes` whether the container may write there; `problem` is `""`, `outside` (of
  `BACKUP_ROOTS`), `missing`, `away` (a disk or a share that is mounted only while the container
  runs, and is not now) or `unseen` (not given to QuickRest's container); `plans` are those
  that back it up;
- `uncovered`: for each plan with `containers`, what these keep that no plan backs up:
  `{"container", "code", "what"}`, with `code` `folder`, `away`, `dump`, `gone` or `silent`;
- `leads`: of the `paths` of the plans, those with a link in them and where each leads, `""` for one
  that is a link itself, which is backed up as such.

A plan's `containers` (`["docker:cloud/*", "podman:wiki"]`) say whose folders its `paths` are. They
back up nothing by themselves: each backup looks at them as it begins, and ends with a warning, its
`error_code` `containers_uncovered`, when something of theirs is left out.

With `containers_meanwhile` (`stop` or `pause`; `run` leaves them alone) those that may write to the files stand still
[while these are read](../guide/plans.md#while-their-files-are-read), for `containers_minutes` at most. The summary of
the backup, and that of a restore in place, has their names in `containers_stopped` or `containers_paused` and for how
long in `containers_seconds`; `containers_next` is true in that of a first backup, made while they ran, which another
one follows. Codes of a warning: `containers_down` (one does not run again), `containers_ran` (one could not be
stopped), `containers_early` (their time was over). `containers_not_stopped` fails a restore in place before it writes
anything. `containers_stop` of `GET /api/v1/config` is false where root allows none of it.

### Storages

| Method and path | Role | Does |
|---|---|---|
| `POST /api/v1/storages` | A | add a storage |
| `PUT /api/v1/storages/{storage}`, `DELETE` | A | change, delete it (not while plans use it); in `secrets`, `null` keeps the one saved and `""` removes it; with another server, `null` answers `secret_server_changed` |
| `POST /api/v1/storages/sign-in` | A | begin to [sign in](#signing-in-to-a-service) to the service of a storage |
| `GET /api/v1/storages/sign-in/{id}`, `POST`, `DELETE` | A | how it goes; bring the address that the browser came back to (`{"address": …}`); give it up |
| `POST /api/v1/storages/{storage}/test` | O | test the connection: `{"state", "at", "code", "params"}`, as each storage and repository has it in the configuration (`tested`). `state` is `ok`, `failed` or `untested`; where `code` alone does not tell why, `params.text` is what the server said. An `ok` with the code `storage_new` is of a folder of this machine that is not there yet: the first plan makes it |
| `GET /api/v1/storages/{storage}/folders?path=` | A | list its folders |
| `POST /api/v1/storages/{storage}/repository` | A | look at a repository in it (for an import) |
| `POST /api/v1/certificates` | A | fetch or read a certificate, to trust it ([when it cannot be fetched](#what-a-server-shows)) |
| `POST /api/v1/host-keys` | A | fetch an SSH server's host key (`host`, `port`) or read pasted ones (`text`), to trust them in an SFTP storage ([when it cannot be fetched](#what-a-server-shows)) |

#### Signing in to a service

A storage on Google Drive, Dropbox and the other services with a sign-in through a browser gets its token so:

1. `POST /api/v1/storages/sign-in` with the document of the storage, as for `POST /api/v1/storages`; for one
   that is there, its ID in `storage`, and its secrets as `null`. The answer has the `id` of the sign-in, the
   `address` of the service's page, for a person to open, and `back`, where their browser ends.
2. `POST /api/v1/storages/sign-in/{id}` with that address, whole. It answers `{"state": "done"}`, or
   `failed` with a `code` and why. `GET` says the same, `waiting` meanwhile: a browser on the machine of
   QuickRest ends it by itself.
3. The storage is saved with the ID in `sign_in`. The token is never told, and is kept for an hour.

One at a time, for half an hour at most: a new one ends the one before. A service that cannot be signed in to
so answers `sign_in_elsewhere`.

On OneDrive `options.access_scopes` says what is asked for. With `Files.ReadWrite.AppFolder offline_access`, as the page
sends for a new storage, it is a folder of its own; without the option it is every file that the account sees. The
storage is saved with the drive that was found (`drive_id`, `drive_type`), and with the folder (`root_folder_id`). A
sign-in with these in the document looks for that very place: `onedrive_other` when the account does not open it,
`onedrive_no_folder` when it gives a program no folder of its own.

#### What a server shows

A certificate or a host key asked of a server that does not give it answers `502`. `params` has
what the system said (`text`) and, for the first three codes, the `address` tried:

| Code | Means |
|---|---|
| `storage_no_answer` | nothing came back in 20 seconds, there is no way to the server, or it opened the connection and said nothing |
| `storage_refused` | nothing listens on that port, or a firewall refuses the connection |
| `storage_host_unknown` | the name is not known, or the DNS does not answer |
| `proxy_unreachable`, `proxy_refused`, `proxy_login` | [the proxy](../admin/network-and-https.md#getting-out-through-a-proxy) does not answer, does not connect to the server, or wants a login or another one: `address` is the proxy's, and `server` the one asked for |
| `tls_failed`, `cert_untrusted`, `test_timeout` | certificate: what answers there does not speak TLS, or does not finish the handshake in 10 seconds |
| `host_key_not_ssh` | host key: something answers there, but not an SSH server |
| `host_key_none` | host key: the SSH server has no key of a type QuickRest can keep |

### Plans

| Method and path | Role | Does |
|---|---|---|
| `POST /api/v1/plans` | A | create a plan: `{"plan", "tested", "links", "missing"}`, with the test of each of its repositories, and its folders that are links or are not there, as a dry run tells them |
| `PUT /api/v1/plans/{plan}`, `DELETE` | A | change (P when it keeps fewer snapshots), delete it (its backups stay; what runs for it ends, but for a restore) |
| `POST /api/v1/plans/dry-run` | A | count what a backup of a draft would take, folder by folder (one that is in another folder of the draft says so, `inside`, and is counted once in the total); `missing` are the folders that are not there, and `links` (`[{"path", "to"}]`) those that are links, of which a backup would have the link alone; `repositories` (`[{"path", "plan", "left_out"}]`) those of this machine that are among the folders: the draft's own is left out, with its `id`; `made_up` (paths) what is left out of [a whole machine](../guide/plans.md#the-whole-machine), `other_disks` (paths) what a plan with `one_file_system` leaves out, and `silent` the folders that [do not answer](../guide/plans.md#when-a-share-does-not-answer), which are not counted; with `apart: {"name": ["pattern", …]}` (up to 8 names) nothing more is left out, and each folder also says how much of it those patterns match: `apart: [{names, files, bytes}]`, a file that several names match being in the one line that has them all |
| `POST /api/v1/plans/same-disk` | A | what the files of a draft have in common with each storage, and would take both away: `{"paths": ["/data/docs", …]}`, or `{"source": "<storage>"}` for those of a storage. The answer is `{"offsite", "storages": {"<storage>": {"same", "folders", "unknown"}}}`: `same` is `disk`, `disks` (a RAID, a pool), `server`, `storage` (the source itself), `none` or `unknown` (nobody can tell); `folders` are those of `paths` that make it so, `unknown` those of which nobody can tell; `offsite` says whether all the files are off this machine. Nothing is read of the folders. While another one is being told, or when a share does not answer in 5 seconds, `storages` is empty |
| `GET /api/v1/plans/{plan}/written` | A | the plan to be made again elsewhere: `{"command", "yaml", "secrets"}`, the command of the terminal, a file of configuration as code with it alone, and the fields of its secrets (`password`, `db_password`, `healthcheck_url`), which are in neither |
| `POST /api/v1/plans/{plan}/run` | O | back up now |
| `POST /api/v1/plans/{plan}/forget` | O | apply the retention now; 409 `retention_waits` while the last backup [lacks something that older ones may have](../guide/plans.md#when-a-disk-is-not-mounted) |
| `POST /api/v1/plans/{plan}/pause`, `POST …/resume` | A | pause it, let its schedule run again, whatever else is wrong with it: `{plan, changed, next}`, `next` when its schedule runs it (null for never) |
| `POST /api/v1/plans/{plan}/command` | A | a read-only command of the restic console (`{"args": [...], "repo": "…"}`) |
| `POST /api/v1/plans/{plan}/command/write` | A, P | a console command that changes the repository |

### Repositories and snapshots

| Method and path | Role | Does |
|---|---|---|
| `GET /api/v1/repos/{repo}/snapshots?meta=` | V | its snapshots, as a list; with `meta=1` `{"snapshots": […], "at": when they were read from the repository, "cached": whether this is the list kept since}`, and `damaged`, the first letters of the IDs of those whose [file is damaged](../admin/troubleshooting.md#a-damaged-snapshot), when there are any. Of a snapshot `elsewhere` is `true` for one of the plan that [another QuickRest](../admin/troubleshooting.md#two-machines-with-the-same-plans) made, and `before_restore` for one made [before a restore over the files](../guide/restore.md#safeguards-of-a-restore-over-files), which the retention leaves for a week |
| `POST /api/v1/repos/{repo}/test` | O | test the repository |
| `POST /api/v1/repos/{repo}/check`, `prune`, `verify`, `stats`, `unlock` | O | check, prune, restore test, measure, unlock |
| `POST /api/v1/repos/{repo}/use` | A | let this copy take the place of the repository of its plan: `{"keep": true}` (or nothing) keeps that one as a copy, `false` leaves it out of the plan. The two change IDs, so the plan's own repository still has the plan's, and each keeps its keys and what is known of it. The answer is that of a plan saved, `{"plan", "tested"}`. `409` when the copy does not open (with the code of why), has no snapshot of the plan (`copy_empty`), an operation of the plan is queued or runs (`plan_busy`), or the plan was changed while the copy was looked at (`changed_elsewhere`) |
| `POST /api/v1/repos/{repo}/snapshots/pin` | O | pin a snapshot |
| `POST /api/v1/repos/{repo}/snapshots/unpin` | A, P | unpin it |
| `POST /api/v1/repos/{repo}/snapshots/forget` | A, P | delete snapshots (or start their wait) |
| `POST /api/v1/repos/{repo}/snapshots/adopt` | A, P | make imported snapshots the plan's |
| `POST /api/v1/repos/{repo}/maintain` | A, P | maintenance of an append-only storage, with a login that may delete |
| `POST /api/v1/repos/{repo}/key` | A, P | change its key: `{"use_global": true}`, or `false` with `new` (empty: generated). The answer is [the report of a key change](#key-changes) |
| `GET /api/v1/repos/{repo}/ls?snapshot=&path=` | R | list a folder of a snapshot (404 `path_missing` when the snapshot does not hold the path, 400 `path_not_folder` when it is a file) |
| `GET /api/v1/repos/{repo}/find?pattern=` | R | find files across snapshots |
| `GET /api/v1/repos/{repo}/diff?from=&to=` | R | compare two snapshots |
| `GET /api/v1/repos/{repo}/download?snapshot=&path=&archive=&size=` | R | a file, or a folder as `zip` or `tar`; each one is in the audit log. `size`, of a file, is the one that `ls` has: the answer tells it (`Content-Length`), and a file that turns out shorter or longer ends as broken |
| `GET /api/v1/archives` | R | the files that are ready, of every plan: `id`, `repo`, `snapshot`, `path`, `archive`, `name`, `size`, `made`, `ends`, `by` |
| `POST /api/v1/repos/{repo}/archives` | R | prepare a file for download: `{"snapshot": …, "path": …, "archive": "zip"}` (`tar`, or none for a file), and `"notify": true` for a notification once it is ready, whatever is notified of the rest; the operation (202), whose summary has the ID in `ready` once it is over |
| `GET /api/v1/repos/{repo}/archives` | R | those of a repository |
| `GET /api/v1/repos/{repo}/archives/{archive}` | R | the file, with its size; a part of it with `Range` (and `If-Range` with its `ETag`); each download is in the audit log |
| `DELETE /api/v1/repos/{repo}/archives/{archive}` | R | delete it now; with the number of the operation, stop preparing it |
| `POST /api/v1/repos/{repo}/restore` | R, P when it writes over files | restore `paths` (1–100) of `snapshot`. `into`: `"new"` (the default; with `root`, `name`), `"folder"` (with `folder`, inside `RESTORE_INPLACE_ROOTS`) or `"in_place"`. `existing`: `keep` (the default), `newer`, `replace`, or `rollback` (in place only). `full_paths` (default `true`): `false` restores entries of one folder by name. In place: `backup_first`, and `keep_current` for one file. 409 `restore_unmounted` where [the disk is not mounted](../guide/restore.md#when-the-disk-is-not-mounted), here and in the preview, unless `without_disk` is `true`; so 409 `restore_inside` where the files would be [inside the container](../getting-started/install.md#out-of-the-container). 409 `restore_no_backup_first` from a copy, when the plan's own repository, where that backup would go, cannot be used now |
| `POST /api/v1/repos/{repo}/restore/preview` | R | what that restore would do, nothing written: `{"add", "replace", "delete", "same", "bytes", "free", "changes": [{"action", "path"}], "truncated", "partial", "spared", "untouched"}`; `spared` lists the folders a rollback keeps though the snapshot does not hold them, since they hold files the plan leaves out (the operation's summary has the same list). One at a time (`409 preview_busy`), 90 seconds at most |
| `GET /api/v1/restore/folders?path=` | R | the folders inside one of `RESTORE_INPLACE_ROOTS` (without `path`: the roots) |

### Operations and deletions

| Method and path | Role | Does |
|---|---|---|
| `GET /api/v1/operations?plan=&repo=&kind=&status=&before=&limit=` | V | the history, newest first (limit 1 to 500, default 100); with `plan` and `all=1` also the checks, the restores and whatever else ran on the repositories of that plan; `before` is an operation's `id`: the next page is the one before the last `id` read. With `meta=1`: `{"operations", "total", "newer", "kinds"}`, where `total` is how many the filters let through, `newer` how many of them come before this page, `kinds` every kind the history holds |
| `GET /api/v1/operations/{op}` | V | one operation, with its log and, while it runs, its `progress`: what is known of `phase`, `percent_done`, `bytes_done`, `total_bytes`, `bytes_per_second` (of the files gone through in the last seconds; while the storage is waited for, what goes to it or comes from it) and `seconds_remaining`; of a copy, a check and a prune `count` (`{"what", "done", "total"}`: restic counts packs, snapshots, files; `total` is `null` until it is known), where `percent_done` is the share of that count, `bytes_done` of `estimate_bytes` is what it makes in bytes (of a copy), and `step_seconds_remaining` takes the place of `seconds_remaining` when other counts come after it; `disk_out` (`{"storage", "until"}`), the storage whose disk was pulled out in the middle, and until when it waits for it; `share_out` (`{"folder", "until"}`), the folder on a share that does not answer any more, and until when |
| `GET /api/v1/operations/{op}/steps?after=&before=&source=&level=&words=&limit=` | V | its [extended log](../guide/monitoring.md#the-extended-log), the oldest line first: `{"steps": [{"id", "at", "source", "level", "text"}], "more", "levels"}`. The last lines (limit 1 to 1,000, default 200), or those after or before the `id` of one; `source` is `quickrest`, `restic`, `rclone` or `hook`; `level` is `detail`, `step`, `warning` or `error`: that and what is worse; `words` are looked for in the lines, in any case. `more` says whether there are others on that side, `levels` how many there are of each |
| `POST /api/v1/operations/{op}/cancel` | O, or R for a restore that they asked for | stop it. In `operations` of `GET /api/v1/status`, `yours` says of each whether it is one of these |
| `POST /api/v1/operations/remove` | A | remove operations from the history |
| `GET /api/v1/logs?since=` | V | the last 2,000 lines of the log since QuickRest started, oldest first: `[{"seq", "time", "source", "text"}]`; with `since`, the `seq` of the last line read, only those after it. The numbers go on from one start to the next |
| `GET /api/v1/deletions` | V | deletions waiting |
| `POST /api/v1/deletions/keep` | O | keep snapshots waiting to be deleted (`{"ids": [...]}`): in every repository of the plan that has the same backup, for those of a retention. `{"kept"}` counts those that were asked for |

### Keys and state

| Method and path | Role | Does |
|---|---|---|
| `POST /api/v1/key` | A, P | set or change the global key: `new` (empty: generated), and `confirm` with the phrase `CHANGE THE GLOBAL KEY` when one is set. The answer is [the report of a key change](#key-changes) |
| `POST /api/v1/key/reveal` | A, P | show the global key, or that of `repo` |
| `POST /api/v1/recovery-kit` | A, P | the recovery kit |
| `POST /api/v1/recovery-kit/saved` | A | mark it saved |
| `POST /api/v1/recovery/restore` | A, P | [bring a configuration back](#a-configuration-brought-back), on an install without plans |
| `POST /api/v1/state/export` | A, P | the state, sealed with a passphrase |
| `POST /api/v1/state/import` | A, P | bring a sealed state in (up to 8 MiB) |
| `GET /api/v1/state/copies`, `POST` | A | the copies on this machine; make one |
| `DELETE /api/v1/state/copies/{name}` | A, P | remove a copy |
| `POST /api/v1/state/copies/{name}/restore` | A, P | go back to a copy |

#### Key changes

Both key routes answer when the change is over, with what became of each repository:

```json
{"repos": [{"repo": "k3x9q2ab", "ok": true, "code": ""}], "generated": true, "key": "..."}
```

- `ok`: the repository opens with the new key, and QuickRest uses it. With the code
  `key_old_kept` the old key opens it too, since it could not be removed; with `config_backup_failed`
  the [configuration](../admin/keys-and-recovery.md#the-configuration-in-the-repositories) that is saved there is
  still sealed with the old one, until the next backup.
- not `ok`: the repository keeps the key it had, and `code` says why, for example
  `repo_not_free` (another operation held it for 20 seconds) or `repo_wrong_password`. In a
  change of the global key, the old one is then the repository's own key.
- `key` is there only when it was generated: it is shown once.

A change longer than 100 seconds answers `202` with `{"running": true}` and goes on: follow its
operations, of kind `key`. One change goes on at a time: another one answers `409`
`key_changing`.

#### A configuration brought back

`POST /api/v1/recovery/restore` takes one of:

- `{"kit": {…}}`, the whole [recovery kit](../admin/keys-and-recovery.md#recovery-kit) (up to 8 MiB). Its
  storages are looked into, and the configuration that was saved last in one of its repositories is taken;
- `{"storage": ID, "path": FOLDER, "key": KEY}`, a repository of a storage that is here with the global
  key, and in `keys` the keys of their own of other repositories, by their IDs.

With `"paused": true` every plan comes back with its schedule off. The answer:

```json
{"plans": 4, "storages": 2, "paused": false,
 "from": {"storage": "NAS", "path": "documents", "time": "2026-12-20T03:04:12.5+01:00", "host": "server1"},
 "own_keys_missing": [], "problems": [], "unread": []}
```

`own_keys_missing` has the IDs of the repositories whose own key was not given, `problems` what of the
configuration was not taken, and `unread`, with a kit, the storages and the repositories that could not be
looked into, as problems with the name of each in `field`. After 100 seconds the answer is a 202 with
`{"running": true}`: it goes on, and the log says what came of it.

With a kit, `kit_invalid` (400) is a document that is no kit; `kit_without_config` (409) one without a
repository that the global key opens; `kit_leads_nowhere` (409) says in `problems` why nothing was found in
each place; for a storage in a folder that is closed on this machine (`repo_outside_roots`), `params.path` is the
folder. The storages that were added to look are then taken away again.

## Examples

Back up a plan and wait for the result:

```bash
op=$(curl -fsS -X POST -H "Authorization: Bearer $TOKEN" "$BASE/api/v1/plans/$PLAN/run" | jq -r .id)
while :; do
  status=$(curl -fsS -H "Authorization: Bearer $TOKEN" "$BASE/api/v1/operations/$op" | jq -r .status)
  case "$status" in queued|running) sleep 10 ;; *) echo "$status"; break ;; esac
done
```

Plans that failed their last backup, for a monitoring script:

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" "$BASE/metrics" | grep '^quickrest_backup_last_status' | grep ' 2$'
```

The compliance report of the last 30 days as JSON:

```bash
curl -fsS -H "Authorization: Bearer $TOKEN" "$BASE/api/v1/report?days=30" > report.json
```
