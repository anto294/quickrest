# quickrest

> [!CAUTION]
> # 🚧 UNDER HEAVY DEVELOPMENT: DO NOT USE IT FOR YOUR BACKUPS YET 🚧
>
> **quickrest is in an early development phase.** It has **not been tested against a real restic repository yet**, there is **no release**, and the configuration, the API and the files it writes **will change without notice and without migration**.
>
> - Do **not** point it at a repository that holds backups you care about.
> - Do **not** expose it to a network you do not fully trust.
> - Expect bugs, missing features and breaking changes on every commit.
>
> Feedback and bug reports are welcome; production use is not, for now.

[![License: GPL v3+](https://img.shields.io/github/license/anto294/quickrest?color=blue)](LICENSE)
[![CI](https://github.com/anto294/quickrest/actions/workflows/ci.yml/badge.svg)](https://github.com/anto294/quickrest/actions/workflows/ci.yml)
![Status: pre-alpha](https://img.shields.io/badge/status-pre--alpha-red)

A secure web UI for [restic](https://restic.net) backups, with [rclone](https://rclone.org) remotes configured from the same page. One static Rust binary, built security first: when convenience and safety disagree, safety wins.

## Goals

The full plan is in [docs/roadmap.md](docs/roadmap.md). In short:

- **Install and go:** restic and rclone are built from source and shipped inside quickrest (`.deb`, `.rpm`, Arch, tarball, Docker).
- **Storages** (local, SFTP, REST server, S3, B2, Azure, Google Cloud Storage, Swift and every rclone backend) set up with a guided flow. A **green dot** marks what was tested successfully, so what was never checked stands out.
- **Plans** in clear steps: each plan has **its own restic repository** on a storage of your choice, with interactive schedules for backups, prune and checks, visual retention and optional replicas (3-2-1).
- **Concurrency limits** per storage and for the whole node.
- **One global encryption key**, which any plan can replace with its own, and a **recovery kit** to save at first start.
- **Backups resumed** after a restart, rotating checks and automatic restore tests.
- **API first**: everything the page does goes through a versioned JSON API, so that a future multi-node dashboard can drive many quickrest nodes (see [docs/decisions.md](docs/decisions.md)).

Much of this is not built yet: today's code is the first, simpler version.

## How it is built

Two processes from one binary:

- The **core** runs as root, because backing up a whole system needs it. It holds the configuration, the secrets, the scheduler and restic / rclone, and **listens on no port**: only on a Unix socket that the gateway's user alone can open, checked by peer credentials on every connection.
- The **gateway** (`quickrest gateway`) runs as the unprivileged user `quickrest` (`WEBUI_USER`). It holds the port, TLS, the login (with optional TOTP) and the static files, and forwards to the core only the requests of a logged-in user.

What the core may read and write is set by the environment, never by the web UI: `BACKUP_ROOTS`, `RESTORE_ROOTS`, `REPO_ROOTS`. A gateway taken over cannot widen them. More in [SECURITY.md](SECURITY.md) and [docs/architecture.md](docs/architecture.md).

## Building from source

There is no package and no image yet. You need Rust 1.85 or newer, Go, `curl` and `bash`. restic and rclone are not needed on the host: the engine is built from their pinned sources ([engine/](engine/)).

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
| `CONFIG_DIR` | `/config` | Configuration, secrets, history, cache |
| `BACKUP_ROOTS` | none | Folders a plan may back up (`:` or spaces between them) |
| `RESTORE_ROOTS` | none | Folders a restore may write into |
| `REPO_ROOTS` | none | Folders a local storage may be in |
| `WEBUI_PORT` | `28470` | Port of the web UI |
| `WEBUI_USER` | `quickrest` | Unprivileged user of the gateway |
| `WEBUI_ALLOW` | private networks | Networks allowed to reach the port (`all` for any) |
| `WEBUI_HOSTS` | LAN names | Host names accepted (DNS rebinding protection) |
| `WEBUI_USERNAME` / `WEBUI_PASSWORD` | unset | Fixed credentials, not changeable from the web UI |
| `ENABLE_TLS` | `true` | HTTPS with `TLS_CERT` / `TLS_KEY` or a self-signed certificate |
| `FORCE_HTTPS` | `false` | Move plain HTTP to HTTPS |
| `PROTECT_SNAPSHOTS` | `false` | Refuse forgetting snapshots from the web UI |
| `METRICS_TOKEN` | unset | Bearer token for `/metrics` (24 characters or more) |
| `ENGINE_BIN` | `quickrest-engine` next to `quickrest` | The engine: restic with rclone built in (absolute path, root's) |

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests use a fake engine (`tests/fakes/`), so they need no Go. To run one test against the real engine too: `engine/build.sh && QUICKREST_TEST_ENGINE=$PWD/target/engine/quickrest-engine cargo test real_engine`.

## Reporting a vulnerability

See [SECURITY.md](SECURITY.md). Please do not open a public issue for a vulnerability.

## License

[GPL-3.0-or-later](LICENSE). quickrest is not affiliated with the restic or rclone projects.
