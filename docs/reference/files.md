# Files and paths

Where QuickRest keeps what, who owns it, and what each file holds. In the container the
configuration folder is `/config`.

## On the machine

The program is in other places with the install script and with the packages; everything else is
the same.

| The install script | The packages | Owner, mode | What |
|---|---|---|---|
| `/opt/quickrest/bin/quickrest` (and the link `/usr/local/bin/quickrest`) | `/usr/bin/quickrest` | root, 0755 | the program: core, gateway, command line |
| `/opt/quickrest/libexec/quickrest-engine` | `/usr/libexec/quickrest/quickrest-engine` | root, 0755 | the engine: restic with rclone built in |
| `/opt/quickrest/libexec/first-start` | `/usr/libexec/quickrest/first-start` | root, 0755 | prints the address and the setup code |
| `/opt/quickrest/libexec/install.sh` | | root, 0755 | removes QuickRest (`--uninstall`, `--purge`) |
| `/etc/systemd/system/quickrest.service` | `/usr/lib/systemd/system/quickrest.service` | root | the service |
| | `/usr/lib/systemd/system/quickrest-update.path`, `quickrest-update.service` | root | updates from the page |
| | `/usr/share/quickrest/env.example` | root | the sample of this version's settings, to compare yours with |
| | `/usr/share/doc/quickrest/` | root | README, SECURITY, CHANGELOG, `env.example` |
| `/opt/quickrest/licenses/` | `/usr/share/licenses/quickrest/` | root | the license, and those of what is in the programs: `crates.txt` and `rust-library.html` (`quickrest`), `engine.txt` (restic, rclone and the engine's other modules) |

| Path | Owner, mode | What |
|---|---|---|
| `/etc/quickrest/env` | root, 0600 | the settings of the environment: written at the first install, yours from then on (kept on upgrade and remove) |
| `/etc/logrotate.d/quickrest` | root | daily rotation of the log file |
| `/var/lib/quickrest/` | root, 0711 | the configuration folder (`CONFIG_DIR`) |
| `/var/log/quickrest/quickrest.log` | root:adm, 0640 | the log file (`LOG_FILE`); archives in `/var/log/quickrest/archive` |
| `/srv/quickrest/restore`, `/srv/quickrest/repositories` | root, 0700 when made | the default `RESTORE_ROOTS` and `REPO_ROOTS`: their owner and mode are yours to change, an update keeps them |

The user `quickrest` (a system user without a home or shell) runs the gateway.

## In the configuration folder

Everything is written with mode 0600 and folders 0700 (the core runs with umask 077).

| Path | Owner | What |
|---|---|---|
| `config.json` | root | settings, storages, plans: no secret |
| `secrets.json` | root | repository keys, storage credentials, notification and health check addresses (sealed with `SECRETS_KEY`) |
| `history.db` (and `-wal`, `-shm`) | root | the history of operations and events (SQLite) |
| `steps.db` (and `-wal`, `-shm`) | root | the [extended log](../guide/monitoring.md#the-extended-log) of the operations of the last 30 days (SQLite): made again when it is deleted |
| `history.db.broken` | root | a history that was damaged, after which a new one was begun: it can be deleted |
| `deletions.json` | root | snapshots waiting to be deleted (delayed deletions) |
| `backups/` | root | copies of the state (`state-<UTC time>.json`), with a copy of `history.db` next to those made by hand or before a change |
| `rclone/rclone.conf` | root | written from the rclone storages: one remote per storage, named by its ID (encrypted by rclone when sealed) |
| `certs/` | root | the certificates that storages trust besides the public ones, one file for each storage: written for restic and rclone |
| `cache/` | root | restic's cache (`CACHE_DIR`): made again when it is deleted. That of a repository not used for 30 days goes by itself; with less than 128 MiB free there the runs go without it, slower |
| `home/` | root | the home of restic, rclone and ssh (`RESTIC_HOME`); `home/.ssh/known_hosts` for the SFTP storages that keep no host key of their own |
| `hooks/` | root | hook programs (`HOOKS_DIR`) |
| `staging/` | root | local copies of storage folders that plans back up (`STAGING_DIR`) |
| `downloads/` | root | files prepared for download (`DOWNLOADS_DIR`), in clear: each goes by itself, after 24 hours unless the settings say otherwise |
| `tmp/` | root | temporary files |
| `update-request`, `update-result.json` | root | an update asked from the page, and how it went |
| `quickrest.lock` | root | empty, and it stays: QuickRest holds it for as long as it runs, so that a [second one](../admin/troubleshooting.md#a-second-quickrest) does not start on this folder |
| `cli.sock` | root | the core's Unix socket for the [command line](cli.md), there while QuickRest runs |
| `web/` | quickrest | the gateway's own folder: root never writes in it |
| `web/cli.sock` | quickrest | the gateway's Unix socket for the commands that need [a password](cli.md#with-the-password-of-an-admin): only root is answered there |
| `web/auth.json` | quickrest | the main account (scrypt hash) |
| `web/users.json` | quickrest | the other people (scrypt hashes, roles, second factors) |
| `web/totp.json` | quickrest | the main account's second factor |
| `web/tokens.json` | quickrest | API tokens (SHA-256 hashes only) |
| `web/oidc.json` | quickrest | single sign-on settings from the page, with the client secret |
| `web/tls/` | quickrest | the self-signed certificate made at the first start |
| `web-tls/` | root, readable by the gateway's group | a copy of `TLS_CERT` and `TLS_KEY`, made at each start |
| the socket `core.sock` | root | the core's Unix socket, in a folder only root and the gateway's group can enter |

### What to back up of QuickRest itself

The state (configuration and secrets) is already handled: copies in `backups/`, an export to a
file, and the configuration saved in every repository with the global key. The recovery kit
holds the keys. Not covered by those, and worth keeping if you care: the logins (`web/`), the
history (`history.db`), and `/etc/quickrest/env`.

Do not back up `secrets.json` in clear to somewhere less safe than this machine: seal it, or
rely on the export (encrypted with a passphrase).

## In the repositories

Each plan's repository is a plain restic repository. QuickRest adds:

| Mark | Where | Meaning |
|---|---|---|
| tag `qr-plan-<plan id>` | every snapshot a plan makes | the plan it belongs to: retention and copies touch only these |
| tag `qr-pin` | pinned snapshots | kept by every retention (`--keep-tag qr-pin`) |
| tag `qr-config` | the last 10 snapshots of it in each repository opened with the global key | QuickRest's configuration, saved again when it or the key changed, sealed with a key derived from the global key, for [bringing it back](../admin/keys-and-recovery.md#bring-a-configuration-back) |
| a second restic key | each repository | the recovery key, shown in the recovery kit only |

Tags starting with `qr-` are QuickRest's: a plan cannot add one of its own. The host name in
the snapshots is the machine's (`BACKUP_HOST`).

A database plan's snapshot holds one file, its dump, read from standard input.

## Ports and addresses

| What | Where |
|---|---|
| The page and the API | TCP `28470` (`WEBUI_PORT`), HTTPS and HTTP on the same port |
| Outgoing | the storages; GitHub once a day (update check, `UPDATE_CHECK`); notification services; health check addresses; the syslog server; the single sign-on provider; Vault at start |

QuickRest opens no other port, and the core none at all.
