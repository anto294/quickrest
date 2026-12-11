# Architecture

> quickrest is under heavy development: this describes the current design, which may still change.

## One binary, two processes

```
browser ──HTTPS──▶ gateway (user quickrest) ──Unix socket──▶ core (root) ──▶ restic / rclone
```

- **`quickrest`** starts the **core** as root. The core loads the configuration and the secrets, starts the scheduler, opens a Unix socket that only `WEBUI_USER` can open, and starts the gateway as that user. If the gateway dies it is started again after a growing delay.
- **`quickrest gateway`** runs the **gateway**. Its middleware, in order: network filter (`WEBUI_ALLOW`) → host check (`WEBUI_HOSTS`) → security headers → HTTPS redirect (`FORCE_HTTPS`) → authentication → CSRF check. What passes is forwarded to the core, with the user of the session in a header the core trusts only from its socket.
- **`quickrest --version`** prints the version.

## Modules (`src/`)

| Module | Role |
|---|---|
| `main.rs` | Entry point: core, gateway or version |
| `core.rs`, `privsep.rs` | Core start-up, socket, gateway process and its environment |
| `gateway.rs`, `auth.rs`, `totp.rs`, `tls.rs` | Port, login, sessions, TOTP, TLS (rustls) |
| `api.rs` | The core's JSON API |
| `config.rs` | The configuration and the only place its values are checked |
| `vault.rs`, `keys.rs` | Secrets (write-only) and encryption keys |
| `store.rs`, `storage.rs` | Atomic, private files |
| `engine.rs` | Operations: locks per repository, one heavy operation at a time, cancellation |
| `restic.rs`, `rclone.rs`, `procs.rs` | Programs started without a shell, their output and their stop |
| `scheduler.rs`, `cron.rs` | Schedules of the plans |
| `history.rs` | History of the operations (SQLite) |
| `alerts.rs`, `notify.rs` | Notifications and health check pings |
| `paths.rs` | Paths checked against the roots, as real paths |
| `assets.rs` | The web UI, embedded at build time by `build.rs` |

## Web UI (`web/`)

Plain JavaScript modules, no build step, no `innerHTML` for server data, SVG icons, logical CSS properties (ready for right-to-left languages). Texts come from `web/i18n/en.json`; only English is shipped for now.

## Files in `CONFIG_DIR`

| Path | Owner | Content |
|---|---|---|
| `config.json` | root | Repositories, plans, remotes, settings: no secret |
| `secrets.json` | root | Keys, backend credentials, notification addresses |
| `history.db` | root | Operations |
| `rclone/rclone.conf` | root | Written from the remotes |
| `cache/`, `home/`, `hooks/`, `tmp/` | root | restic cache, home of restic/rclone/ssh, hook programs, temporary files |
| `web/` | gateway | Credentials (scrypt), sessions secret, TLS certificate |

Everything is written with mode 0600 (umask 077).
