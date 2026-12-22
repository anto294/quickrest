# Command line

QuickRest is one binary: the same `quickrest` program runs the service and answers a few
commands on the machine. Everything else is done in the page or through the
[HTTP API](api.md).

```
quickrest [gateway | update | config check FILE | config export | --version]
```

| Command | Run by | Does |
|---|---|---|
| `quickrest` | systemd, as root | runs the **core**: loads the configuration and secrets, starts the scheduler and the gateway, serves until SIGTERM or SIGINT |
| `quickrest gateway` | the core, as `WEBUI_USER` | runs the **gateway** (the port, HTTPS, the login). Started by the core with the environment it needs; not meant to be run by hand |
| `quickrest config check FILE` | you, as root | checks a file of [configuration as code](../admin/config-as-code.md) and prints what it would change |
| `quickrest config export` | you, as root | prints the configuration in force as such a file, without any secret |
| `quickrest update` | `quickrest-update.service` | installs the newest release from the package repository (apt, dnf or pacman), when the page asked for it ([details](../admin/updates.md#from-the-page)) |
| `quickrest --version` | anyone | prints `quickrest <version>` |

Every command exits with 0 when it succeeded and 1 otherwise, with the reason on standard
error (`quickrest: …`). A command it does not know prints the usage line and exits with 1.

## quickrest config check FILE

```bash
sudo quickrest config check /etc/quickrest/quickrest.yaml
```

- Reads the file as the core would: its ownership and mode, YAML limits, every field, every
  secret it names (`{credential: …}` is read from `$CREDENTIALS_DIRECTORY` when set). A file
  with a secret written in it that others may read is a problem here too (`chmod 600`).
- Compares it with the configuration in force (`config.json` in `CONFIG_DIR`; when unset,
  `/var/lib/quickrest` if a configuration is there) and prints each change, one per line, or
  `FILE: no change`. Secrets are not compared: they are the core's.
- The folders are checked against `BACKUP_ROOTS` only when it is set in this environment;
  otherwise a line says they were not (the service checks them when it applies the file).
- On any problem: each one on standard error, `quickrest: FILE: N problems`, exit code 1.

This is what Ansible's `validate:` uses, so a broken file never replaces the one in force.

## quickrest config export

```bash
sudo quickrest config export > /etc/quickrest/quickrest.yaml
sudo chmod 600 /etc/quickrest/quickrest.yaml
```

Writes every plan and storage with every field and its value, and every secret as `null` (so
an export never holds one). The same is in the page: **Settings → General → Configuration as
code → Download as YAML**.

Both `config` commands read the configuration from `CONFIG_DIR`: run them as root, or as the
user the core runs as.

## systemd

| Command | Does |
|---|---|
| `systemctl restart quickrest` | restart: needed after changing `/etc/quickrest/env`; running backups are interrupted and resumed |
| `systemctl reload quickrest` | sends the core SIGHUP: reads the configuration as code file again; nothing restarts |
| `journalctl -u quickrest` | the log |
| `systemctl edit quickrest` | a drop-in (filesystem snapshots, sealed secrets) |
| `/opt/quickrest/libexec/first-start` (the packages: `/usr/libexec/quickrest/first-start`) | prints the address and, on a first start, the setup code |

In a container: `docker restart quickrest`, `docker kill -s HUP quickrest`,
`docker compose logs quickrest`.

## The engine

`quickrest-engine` (in `/opt/quickrest/libexec/` with the install script, in
`/usr/libexec/quickrest/` with the packages, `ENGINE_BIN`) is restic
with rclone built in, started by the core for each run:

```
quickrest-engine restic …     # restic
quickrest-engine rclone …     # rclone
quickrest-engine scan …       # what a backup would hold: the dry run
```

It can be used by hand like restic, with the repository and key from the recovery kit:

```bash
sudo RESTIC_REPOSITORY=/srv/quickrest/repositories/documents RESTIC_PASSWORD='…' \
  /usr/libexec/quickrest/quickrest-engine restic snapshots
```

Prefer the restic console of the plan's page: it adds the repository, the key and the
storage's options for you, and keeps the run in Activity.
