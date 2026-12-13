# quickrest

> [!CAUTION]
> # 🚧 EARLY DEVELOPMENT: KEEP ANOTHER COPY OF WHAT MATTERS 🚧
>
> **quickrest is young (0.x).** It runs real restic repositories and has been tried end to end on a few storages only (see [docs/storages.md](docs/storages.md)), by few people. The configuration, the API and the files it writes **may still change between releases**.
>
> - Keep another backup of anything you cannot afford to lose, made by other means.
> - Do **not** expose it to a network you do not fully trust.
> - Expect bugs, missing features and breaking changes between releases.
>
> Feedback and bug reports are welcome.

[![License: GPL v3+](https://img.shields.io/github/license/anto294/quickrest?color=blue)](LICENSE)
[![CI](https://github.com/anto294/quickrest/actions/workflows/ci.yml/badge.svg)](https://github.com/anto294/quickrest/actions/workflows/ci.yml)
![Status: pre-alpha](https://img.shields.io/badge/status-pre--alpha-red)

A secure web UI for [restic](https://restic.net) backups, with [rclone](https://rclone.org) remotes configured from the same page. One static Rust binary, built security first: when convenience and safety disagree, safety wins.

The documentation is also on the web, one page each, at [anto294.github.io/quickrest](https://anto294.github.io/quickrest/).

## What it does

The full plan is in [docs/roadmap.md](docs/roadmap.md). In short:

- **Install and go:** restic and rclone are built from source and shipped inside quickrest (`.deb`, `.rpm`, Arch, tarball, Docker).
- **Storages** (local, SFTP, REST server, S3, B2, Azure, Google Cloud Storage, Swift and every rclone backend) set up with a guided flow. A **green dot** marks what was tested successfully, so what was never checked stands out. [docs/storages.md](docs/storages.md) says how fit each kind is for backups and which were tried end to end.
- **Plans** in clear steps: each plan has **its own restic repository** on a storage of your choice, with interactive schedules for backups, prune and checks, visual retention and optional replicas (3-2-1).
- **Back up from a cloud or a server too**: a plan can back up a folder of any rclone storage (remote to local, or remote to remote). It is downloaded into a local copy, only what changed each time, then backed up; the storage is only read.
- **Basic or advanced mode**, chosen the first time in: the essentials for a homelab, every option for a company, and nothing lost when switching.
- **Concurrency limits** per storage and for the whole node.
- **One global encryption key**, which any plan can replace with its own, and a **recovery kit** to save at first start.
- **Backups resumed** after a restart, rotating checks and automatic restore tests.
- **USB disks**: a disk plugged in when needed is a storage of its own; plugging it in backs up the plans that write to it, and a notification says when it can be unplugged ([docs/storages.md](docs/storages.md#usb-disks)).
- **Configuration as code**: plans, storages and settings can come from a YAML file kept in git and deployed with Ansible, applied at start and at each `systemctl reload`, checked first with `quickrest config check` ([docs/config-as-code.md](docs/config-as-code.md)). Without it, the page does everything.
- **People and roles**: viewers, operators who run backups, restorers who browse and restore files, and admins, each with a password and a second factor of their own; the core checks the roles of every request.
- **Delayed deletions**: a deletion of snapshots, chosen or by the retention, waits a delay set (off by default), with a notification and a button to keep them.
- **Four-eyes approval**: deleting backups, changing keys, people or tokens waits for a second admin's approval of that very request.
- **Single sign-on** with OpenID Connect (Keycloak, Authentik, Authelia, Entra ID, Okta…): the provider's groups give the roles, and passwords can be turned off.
- **API first**: everything the page does goes through a versioned JSON API, open to scripts with **API tokens** that have roles of their own and can be kept to some plans, so that a future multi-node dashboard can drive many quickrest nodes (see [docs/decisions.md](docs/decisions.md)).

Most of this is in place; the multi-node dashboard and the rest still to come are in the roadmap.

## How it is built

Two processes from one binary:

- The **core** runs as root, because backing up a whole system needs it. It holds the configuration, the secrets, the scheduler and restic / rclone, and **listens on no port**: only on a Unix socket that the gateway's user alone can open, checked by peer credentials on every connection.
- The **gateway** (`quickrest gateway`) runs as the unprivileged user `quickrest` (`WEBUI_USER`). It holds the port, TLS, the login (with optional TOTP) and the static files, and forwards to the core only the requests of a logged-in user.

What the core may read and write is set by the environment, never by the web UI: `BACKUP_ROOTS`, `RESTORE_ROOTS`, `REPO_ROOTS`. A gateway taken over cannot widen them. More in [SECURITY.md](SECURITY.md) and [docs/architecture.md](docs/architecture.md).

## Install

These are the ways to install a release. Every release
carries static binaries for x86_64 and aarch64 (restic and rclone built in), their
checksums and build provenance (`gh attestation verify <file> --repo anto294/quickrest`).
Each way creates the `quickrest` user, installs the systemd service, keeps the settings in
`/etc/quickrest/env` (0600) and the data in `/var/lib/quickrest`, and prints the address
and the first setup code.

### Ubuntu 24.04 and 26.04 (APT)

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://anto294.github.io/quickrest/quickrest.asc | sudo tee /etc/apt/keyrings/quickrest.asc >/dev/null
sudo tee /etc/apt/sources.list.d/quickrest.sources >/dev/null <<SOURCES
Types: deb
URIs: https://anto294.github.io/quickrest
Suites: $(. /etc/os-release && echo "$VERSION_CODENAME")
Components: main
Signed-By: /etc/apt/keyrings/quickrest.asc
SOURCES
sudo apt update && sudo apt install quickrest
```

The repository is signed with a key used for nothing else, valid until 2031-12-10:
`2269 7376 3BE7 B048 5CCC  4F7D 93A1 53B8 D27A 46D4`. The same public key is in this
repository as `packaging/quickrest-apt.asc`; check the downloaded one with
`gpg --show-keys /etc/apt/keyrings/quickrest.asc`.

Update with `sudo apt upgrade`, or from the page once `UPDATE_FROM_UI=true` is in
`/etc/quickrest/env` (the package's `quickrest-update.path` runs it); remove with `sudo apt remove quickrest` (settings and data
kept) or `sudo apt purge quickrest` (settings, data and the user removed too).

### Other distributions

- **Debian, Fedora/RHEL, Arch:** the `.deb`, `.rpm` and `.pkg.tar.zst` of the release
  (`apt install ./quickrest_*.deb`, `dnf install ./quickrest-*.rpm`, `pacman -U quickrest-*.pkg.tar.zst`).
- **Any distribution with systemd (bare metal, VM, LXC):** the tarball with its `install.sh`,
  or `get.sh`, which downloads the latest release, checks it and runs `install.sh`:

  ```bash
  curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
  sudo sh get.sh              # install or update
  ```

  From an extracted tarball: `sudo ./install.sh` (install or update), `--no-start`,
  `--uninstall` (settings and data kept), `--purge` (everything removed). The repositories
  holding the backups are never touched.
- **Container:** `ghcr.io/anto294/quickrest`, see [packaging/docker-compose.yml](packaging/docker-compose.yml).
  Mount what to back up under `/source` (read only); `/config` holds the data.

In an LXC container, the service's sandboxing (`PrivateTmp`, `ProtectSystem`, …) needs
nesting on (the default for new Proxmox containers); backing up the host's files needs
them mounted into the container.

### Backups from snapshots (ZFS, btrfs)

A plan can read its folders from a snapshot of their filesystem, so files that change during
a long backup (databases, virtual machines) are saved as they were at one moment. restic then
runs in a mount namespace of its own, which needs `CAP_SYS_ADMIN`, and ZFS needs `/dev/zfs`:
the packaged service's sandbox gives neither. The plan editor then says what is missing and
keeps the option off. To allow it, add a drop-in (`sudo systemctl edit quickrest`) and
restart the service:

```ini
[Service]
# A mount namespace for restic alone, where each snapshot is bound over its folder.
CapabilityBoundingSet=CAP_SYS_ADMIN
RestrictNamespaces=mnt
# ZFS only: the zfs program reaches the kernel through /dev/zfs, the one device let in.
PrivateDevices=false
DevicePolicy=closed
DeviceAllow=/dev/zfs rw
```

The lines add to the unit's own: every other protection stays. `CAP_SYS_ADMIN` is a wide
capability (root in the service may then mount), so it is not given unless asked. The
container image holds no `zfs` or `btrfs` program: backups from snapshots are for an install
on the machine itself.

### Databases in containers

A plan of a database in a container runs the dump inside it, with the container's own tools.
With Docker the daemon does it, so nothing more is needed. `podman exec` enters the
container's namespaces itself, and the packaged service's sandbox forbids that (no
`CAP_SYS_ADMIN`, `RestrictNamespaces=true`): the plan editor then says so when Podman is
chosen, and the plan is not saved. Lifting it would take most of the sandbox away (entering
every namespace, the container's control group, the capabilities to hand to the dump), so
no drop-in is given for it. Reach the database through its port or its socket instead:
publish the port on `127.0.0.1`, install the dump program of the same major version on the
machine (`pg_dump`, `mariadb-dump`), and choose "On this machine" in the plan.

## Building from source

You need Rust 1.89 or newer, Go, `curl` and `bash`. restic and rclone are not needed on the host: the engine is built from their pinned sources ([engine/](engine/)).

```bash
git clone https://github.com/anto294/quickrest.git
cd quickrest
cargo build --release
engine/build.sh
sudo install -o root -g root -m 0755 target/release/quickrest target/engine/quickrest-engine /usr/local/bin/
sudo useradd --system --no-create-home quickrest
sudo CONFIG_DIR=/var/lib/quickrest BACKUP_ROOTS=/home RESTORE_ROOTS=/srv/restore /usr/local/bin/quickrest
```

The log shows a `FIRST SETUP` code (a new one at every start). Open `https://<host>:28470`, accept the self-signed certificate, type the code and choose a username and a password.

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `CONFIG_DIR` | `/config` (`/var/lib/quickrest` in the packages) | Configuration, secrets, history, cache, copies of the state |
| `HOOKS_DIR` | `hooks/` in `CONFIG_DIR` | Programs a plan may run before or after a backup (root's, not writable by others) |
| `STAGING_DIR` | `staging/` in `CONFIG_DIR` | Local copies of the storage folders plans back up (as large as those folders; an empty folder of its own) |
| `BACKUP_ROOTS` | none | Folders a plan may back up (`:` or spaces between them) |
| `RESTORE_ROOTS` | none | Folders a restore may write into |
| `REPO_ROOTS` | none | Folders a local storage may be in |
| `WEBUI_PORT` | `28470` | Port of the web UI |
| `WEBUI_USER` | `quickrest` | Unprivileged user of the gateway |
| `WEBUI_ALLOW` | private networks | Networks allowed to reach the port (`all` for any) |
| `WEBUI_TRUSTED_PROXIES` | unset | Reverse proxies in front of QuickRest (addresses or networks): for a request that comes from one, the client's address is taken from its `X-Forwarded-For`, so `WEBUI_ALLOW`, the limit of wrong logins and the audit are about each person and not the proxy. Unset, the header is ignored |
| `WEBUI_HOSTS` | LAN names | Host names accepted (DNS rebinding protection) |
| `WEBUI_USERNAME` / `WEBUI_PASSWORD` | unset | Fixed credentials, not changeable from the web UI |
| `OIDC_ISSUER` | unset | Single sign-on set by the environment (else in Settings, Sign-in and tokens): the provider's issuer. With `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET_FILE` (read as root; or `OIDC_CLIENT_SECRET`), `OIDC_REDIRECT_URL` (the address people open + `/login/oidc/callback`) and `OIDC_ROLES` (`group:admins=admin; group:ops=operator,restorer; user:anna=viewer; email:bo@example.com=viewer`; `user:` names a username or a subject, `email:` an email the provider checked). Optional: `OIDC_NAME`, `OIDC_SCOPES` (`openid profile email`), `OIDC_USERNAME_CLAIM` (`preferred_username`), `OIDC_GROUPS_CLAIM` (`groups`), `OIDC_CA_FILE` (the provider's own CA, PEM), `OIDC_ONLY=true` (passwords do not log in) |
| `FOUR_EYES` | unset | `true`: protected operations always need another admin's approval (the page cannot turn it off); `false`: never (the way back when no second admin is left). Unset: Settings, Safeguards decides |
| `WEBUI_LOCAL_LOGIN` | `false` | `true`: passwords log in even when single sign-on turned them off (a way back in when the provider fails) |
| `ENABLE_TLS` | `true` | HTTPS with `TLS_CERT` / `TLS_KEY` or a self-signed certificate |
| `FORCE_HTTPS` | `false` | Move plain HTTP to HTTPS |
| `PROTECT_SNAPSHOTS` | `false` | Refuse forgetting snapshots from the web UI |
| `DELETE_DELAY_HOURS` | unset | Hours a deletion of snapshots waits (0 to 720), the page cannot change it; a value that is not a number makes them wait 24 hours. Unset: Settings, Safeguards decides (off by default) |
| `AUDIT_SYSLOG` | unset | Syslog server every line of the audit also goes to, for a SIEM: `udp://host:514`, `tcp://host:601` or `tls://host:6514` (RFC 5424; TLS checked against the system's certificate authorities) |
| `SECRETS_KEY` | unset | Seal the secrets at rest (secrets.json, the copies of the state, rclone.conf) with a key kept elsewhere: `systemd-creds` (the service's credential `quickrest-secrets`, sealed by the TPM2 with `systemd-creds encrypt`), `file:/path` (a Docker or Kubernetes secret: 32 random bytes or more), `vault` (HashiCorp Vault's or OpenBao's transit engine), `none` to unseal. Unset, the files stay as they are. Settings, Keys shows the steps |
| `VAULT_ADDR` | unset | For `SECRETS_KEY=vault`: Vault's address (https, or http to this machine only). With `VAULT_TOKEN_FILE`, or `VAULT_ROLE_ID` and `VAULT_SECRET_ID_FILE` (an AppRole: its token is revoked once the key is had); a file named without a leading `/` is a systemd credential. Optional: `VAULT_TRANSIT_MOUNT` (`transit`), `VAULT_TRANSIT_KEY` (`quickrest`), `VAULT_NAMESPACE`, `VAULT_AUTH_MOUNT` (`approle`), `VAULT_CACERT` |
| `CONFIG_AS_CODE` | unset | A YAML file of plans, storages and settings, applied at start and at each reload (`systemctl reload quickrest`); what it names is read-only in the page. See [docs/config-as-code.md](docs/config-as-code.md) |
| `LOG_FILE` | unset (`/var/log/quickrest/quickrest.log` in the packages) | File the log is also written to, `0640` with group `adm`; reopened when logrotate moves it |
| `METRICS_TOKEN` | unset | Bearer token for `/metrics` (24 characters or more) |
| `UPDATE_CHECK` | `true` | Ask GitHub once a day for the latest release, and say in the page when a newer one is out |
| `UPDATE_FROM_UI` | `false` | Allow updating from the page (APT installs only; asks for the password again) |
| `ENGINE_BIN` | `quickrest-engine` next to `quickrest` | The engine: restic with rclone built in (absolute path, root's) |

## Development

How to propose a change, and what it must meet: [CONTRIBUTING.md](CONTRIBUTING.md).

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests use a fake engine (`tests/fakes/`), so they need no Go. To run one test against the real engine too: `engine/build.sh && QUICKREST_TEST_ENGINE=$PWD/target/engine/quickrest-engine cargo test real_engine`.

The page is tested end to end in Chrome (`e2e/`, [Playwright](https://playwright.dev)): a quickrest of its own with the real engine, on port 28520, where a newcomer's first steps are taken in basic mode (a local storage, a plan, a backup) and the file restored is read on disk:

```bash
cargo build && engine/build.sh
cd e2e && npm ci --ignore-scripts && npx playwright install --only-shell chromium
npx playwright test
```

With a Keycloak running the realm of `e2e/keycloak/realm.json` (CI starts one), `E2E_KEYCLOAK=http://localhost:8080 npx playwright test` also signs in through it: an admin, a viewer whom the core refuses a change, and someone no rule names, who is refused. Without it those tests are skipped.

## Reporting a vulnerability

See [SECURITY.md](SECURITY.md). Please do not open a public issue for a vulnerability.

## License

[GPL-3.0-or-later](LICENSE). quickrest is not affiliated with the restic or rclone projects.
