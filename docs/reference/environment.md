# Environment variables

Everything set outside the page: in `/etc/quickrest/env` for the packages (root's, mode 0600,
read at every start), in the container's environment, or in a systemd drop-in. A change takes
effect at the next restart (`systemctl restart quickrest`). The page shows what the
environment sets and cannot change it.

Values set here are **limits the page cannot widen**: a gateway taken over cannot change them
either. A folder more is let in with [`quickrest allow`](cli.md#allow-a-folder), which writes it here.

How a value is read:

- **Quotes** around it are not a part of it. They stay there in a list of docker compose (`- TZ="Europe/Rome"`)
  and with `docker run --env-file`. Only in `WEBUI_PASSWORD`, `METRICS_TOKEN` and `OIDC_CLIENT_SECRET`,
  that may have some of their own, they are.
- **`true` and `false`** may be `yes` and `no`, `on` and `off`, `1` and `0` as well. A word that is neither is
  taken for the safer of the two: `PROTECT_SNAPSHOTS=ture` protects.
- **A slip is told:** a word that is neither true nor false, a name that is almost one of these
  (`PROTECT_SNAPSHOT`), a time zone that the system does not know. The log, the dashboard and `quickrest status`
  say so.

Defaults differ between the packages, the container image and a bare binary: the table says
which when they do. A sample file with comments: [packaging/env.example](../../packaging/env.example).

## Folders and roots

| Variable | Default | Meaning |
|---|---|---|
| `BACKUP_ROOTS` | none (packages: `/etc:/home:/root:/srv:/opt`, and the volumes of Docker and Podman, `/var/lib/docker/volumes:/var/lib/containers/storage/volumes`; image: `/source`) | folders a plan may back up, separated by `:`, spaces or commas. Unset: nothing |
| `RESTORE_ROOTS` | none (packages: `/srv/quickrest/restore`; image: `/restore`) | folders a restore may make a new folder in: nothing existing is written over there |
| `RESTORE_INPLACE_ROOTS` | none | folders where a restore may write over existing files: into a folder of one's choice inside them, or back where the files were. Unset: only new folders. See [Restore](../guide/restore.md#restore) |
| `REPO_ROOTS` | none (packages: `/srv/quickrest/repositories`; image: `/repositories`) | folders a local storage may be in |
| `CONFIG_DIR` | `/config` (packages: `/var/lib/quickrest`) | configuration, secrets, history, cache, copies of the state |
| `HOOKS_DIR` | `hooks/` in `CONFIG_DIR` | programs a plan may run before or after a backup, or a restore in place (root's, not writable by others) |
| `STAGING_DIR` | `staging/` in `CONFIG_DIR` | local copies of the storage folders that plans back up (as large as those folders; give it a folder of its own) |
| `DOWNLOADS_DIR` | `downloads/` in `CONFIG_DIR` | files [prepared for download](../guide/restore.md#download-at-once-or-prepared-first), in clear until they are deleted (as large as what is downloaded; a folder of its own, on a disk with room; one that others can read, as on a FAT or exFAT disk mounted for everybody, is refused). When you set it, what was ready in `CONFIG_DIR` is deleted at the next start; when you change it later, delete what is in the folder of before |
| `CACHE_DIR` | `cache/` in `CONFIG_DIR` | restic's cache |
| `RESTIC_HOME` | `home/` in `CONFIG_DIR` | the home of restic, rclone and ssh (`known_hosts` for the SFTP storages without a host key of their own) |
| `ENGINE_BIN` | `quickrest-engine` next to `quickrest` (packages: `/usr/libexec/quickrest/quickrest-engine`) | the engine: an absolute path, root's |
| `BACKUP_HOST` | the machine's host name | the host name written in the snapshots. That of a container is another one at each update of its image, unless its `hostname:` is set |
| `DOCKER_SOCKET` | `/var/run/docker.sock` | where Docker is asked for the [containers](../guide/plans.md#containers) of this machine: the path of its socket, or `none` to ask nobody. When it is set, the dumps in Docker go there too, and not through the `docker` program |
| `PODMAN_SOCKET` | `/run/podman/podman.sock` | the same for Podman |

A folder of `RESTORE_ROOTS`, `RESTORE_INPLACE_ROOTS` or `REPO_ROOTS` (or one above it) that
another user can change lets that user make root write anywhere: QuickRest names such folders
at the start, in the log and in Settings → System. It also names a folder of
`RESTORE_INPLACE_ROOTS` that the service cannot write: the packaged service keeps `/etc`,
`/usr` and `/boot` read-only for itself, so a restore over the files there is refused.

## Web server

| Variable | Default | Meaning |
|---|---|---|
| `WEBUI_PORT` | `28470` | port of the page and the API |
| `WEBUI_HOST` | `0.0.0.0` | address to listen on (`127.0.0.1` behind a local reverse proxy; `::` for IPv6 as well) |
| `WEBUI_USER` | `quickrest` | the unprivileged user the gateway runs as |
| `WEBUI_ALLOW` | private networks | networks allowed to connect; `private` stands for the default ones, `all` for any ([details](../admin/network-and-https.md#who-may-connect-webui_allow)) |
| `WEBUI_HOSTS` | LAN names | other host names accepted, by commas or spaces; `*.example.com` for its subdomains |
| `WEBUI_TRUSTED_PROXIES` | unset | reverse proxies (addresses or networks) whose `X-Forwarded-For` names the client |
| `ENABLE_TLS` | `true` | HTTPS on the port |
| `TLS_CERT`, `TLS_KEY` | unset: self-signed | your certificate (full chain) and key, PEM |
| `FORCE_HTTPS` | `false`; `true` in the env file and the compose file of a new install | plain HTTP gets a page that moves the browser to HTTPS, and no login or API call is taken over it |

## Proxy to get out

See [Getting out through a proxy](../admin/network-and-https.md#getting-out-through-a-proxy).

| Variable | Default | Meaning |
|---|---|---|
| `HTTPS_PROXY` | unset | the proxy of the servers whose address starts with `https://`: `http://proxy.example.com:3128`; `https://` and `socks5://` too, with `user:password@` for a login. One that is not an address stops the start |
| `HTTP_PROXY` | unset | the same for the addresses with `http://` |
| `NO_PROXY` | unset | the servers reached without, by commas: `nas.lan` (and the names under it), `.example.lan` (only those), `10.0.0.0/8` (of those written by address), `nas.lan:8000`, `*`. This machine always is |

The same names in small letters are read where these are not set.

## Login

| Variable | Default | Meaning |
|---|---|---|
| `WEBUI_USERNAME`, `WEBUI_PASSWORD` | unset | the main account's credentials, fixed (the page cannot change them; the setup page is skipped) |
| `WEBUI_RESET_2FA` | `false` | `true`: remove the main account's second factor at the start (then remove the line) |
| `WEBUI_LOCAL_LOGIN` | `false` | `true`: passwords log in even when single sign-on turned them off |
| `METRICS_TOKEN` | unset | a bearer token (24 characters or more) that reads `/metrics` and nothing else |

## Single sign-on

Setting `OIDC_ISSUER` configures single sign-on from the environment; the page then shows it
read only. See [People, sign-in, tokens](../admin/people-and-sign-in.md#single-sign-on-openid-connect).

| Variable | Default | Meaning |
|---|---|---|
| `OIDC_ISSUER` | unset | the provider's issuer, exactly as in its tokens |
| `OIDC_CLIENT_ID` | — | the client's ID |
| `OIDC_CLIENT_SECRET_FILE` | — | a file with the client secret, read as root (better than the next) |
| `OIDC_CLIENT_SECRET` | — | the client secret itself |
| `OIDC_REDIRECT_URL` | — | the address people open + `/login/oidc/callback` |
| `OIDC_ROLES` | — | rules: `group:admins=admin; group:ops=operator,restorer; user:anna=viewer; email:bo@example.com=viewer` |
| `OIDC_NAME` | — | the name on the login button |
| `OIDC_SCOPES` | `openid profile email` | scopes asked |
| `OIDC_USERNAME_CLAIM` | `preferred_username` | the claim shown as the username |
| `OIDC_GROUPS_CLAIM` | `groups` | the claim with the groups |
| `OIDC_CA_FILE` | unset | the provider's own CA, PEM |
| `OIDC_ONLY` | `false` | `true`: passwords do not log in |

## Safeguards

| Variable | Default | Meaning |
|---|---|---|
| `PROTECT_SNAPSHOTS` | `false` | refuse every deletion of snapshots from QuickRest |
| `DELETE_DELAY_HOURS` | unset | hours a deletion of snapshots waits (0 to 720), fixed; a value that is not a number makes them wait 24 hours. Unset: Settings → Safeguards decides |
| `FOUR_EYES` | unset | `true`: protected operations always need another admin's approval; `false`: never. Unset: the page decides |
| `STOP_CONTAINERS` | `true` | `false`: no plan has its [containers](../guide/plans.md#while-their-files-are-read) stopped or paused |

## Secrets at rest

See [Keys and recovery](../admin/keys-and-recovery.md#secrets-at-rest).

| Variable | Default | Meaning |
|---|---|---|
| `SECRETS_KEY` | unset | `systemd-creds` (the credential `quickrest-secrets`), `file:/path` (32 random bytes or more), `vault`, or `none` to unseal. Unset: the files stay as they are |
| `VAULT_ADDR` | — | Vault's address: https, or http to this machine only |
| `VAULT_TOKEN_FILE` | — | a file with a token; or the AppRole below |
| `VAULT_ROLE_ID`, `VAULT_SECRET_ID_FILE` | — | an AppRole (its token is revoked once the key is had) |
| `VAULT_TRANSIT_MOUNT` | `transit` | the transit engine's mount |
| `VAULT_TRANSIT_KEY` | `quickrest` | the transit key |
| `VAULT_NAMESPACE` | unset | a Vault Enterprise namespace |
| `VAULT_AUTH_MOUNT` | `approle` | the AppRole's mount |
| `VAULT_CACERT` | unset | your own CA for Vault, PEM |

A file named without a leading `/` is a systemd credential (from `$CREDENTIALS_DIRECTORY`).

## Configuration, logs, updates

| Variable | Default | Meaning |
|---|---|---|
| `CONFIG_AS_CODE` | unset | a YAML file of plans, storages and settings, applied at start and at each reload ([details](../admin/config-as-code.md)) |
| `LOG_FILE` | unset (packages: `/var/log/quickrest/quickrest.log`) | a file the log also goes to, mode 0640, group `adm`; reopened when logrotate moves it. An absolute path |
| `AUDIT_SYSLOG` | unset | a syslog server every audit line also goes to (RFC 5424): `udp://host:514`, `tcp://host:601` or `tls://host:6514` |
| `UPDATE_CHECK` | `true` | ask GitHub once a day for the latest release |
| `UPDATE_FROM_UI` | `false` | allow updating from the page (installs from the package repository only: apt, dnf, pacman) |
| `TZ` | the host's | the time zone of schedules, logs and the page's server time (set it in a container) |

## Passed on, never read from the page

The gateway gets only the variables it needs and none of the secrets (no `SECRETS_KEY`, no
Vault login, no notification address), but for the login of `HTTPS_PROXY` if it has one: single
sign-on asks its provider from there. restic and rclone get their own environment for each
run, built by the core, with the proxy in it; a database's password reaches only its dump program.
