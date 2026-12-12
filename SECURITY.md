# Security

> [!WARNING]
> quickrest is under heavy development and has not been audited. Do not use it to protect data you care about yet.

## Reporting a vulnerability

Please do not open a public issue for a vulnerability. Report it privately on GitHub: **Security → Report a vulnerability** in this repository.

There are no releases yet, so fixes go to the `main` branch.

## How quickrest is protected

The core needs root to read and restore a whole system, so everything is built to keep the network away from root:

- **Two processes.** The core runs as root and listens on no port, only on a Unix socket that the gateway's user alone can open; it checks that user's peer credentials on every connection. The gateway runs as the unprivileged user `quickrest` (`WEBUI_USER`), holds the port, TLS and the login, and forwards to the core only the requests of a logged-in user. It gets only the environment variables it needs and none of the secrets.
- **The environment sets the limits, not the page.** `BACKUP_ROOTS`, `RESTORE_ROOTS` and `REPO_ROOTS` set what the core may read and write; unset means nothing. Paths are checked once cleaned and again as real paths, so a symbolic link cannot lead out of a root. A restore always writes into a new folder, never over existing files.
- **No shell, ever.** restic and rclone (and zfs and btrfs for backups from snapshots, the dump programs, docker, podman and runuser for database dumps, all at fixed paths) are started with an argument list. A database's password reaches its dump only in the dump's environment, never restic's nor a command line. Every value that reaches a command line, an environment or a file is checked first (repository URLs, rclone options, names, paths). rclone remotes may not use types or options that run a program or read a file of the host.
- **Backups that outlive this machine.** Whoever takes root here has the repositories' passwords and the storages' credentials, so nothing on this machine can keep them from deleting the backups. A storage can: a REST server started with `--append-only`, or a bucket with Object Lock, refuses deletions whatever login asks. Marked append-only, a storage is never forgotten nor pruned from QuickRest, and its test checks that the server really refuses deletions (the DELETE of a key no repository holds, so nothing is ever deleted to find out). Its maintenance then runs with a login this machine does not keep: typed on the plan's page for one maintenance, held in that operation's memory only (never in history.db, the log or the audit), behind QuickRest's password as every deletion.
- **Secrets are write-only.** The encryption keys, backend credentials and notification addresses are kept apart from the configuration (mode 0600), never sent back by the API (except an explicit key reveal, which needs the password), and passed to restic in its own environment, never on a command line.
- **Secrets sealed at rest, when asked.** With `SECRETS_KEY`, secrets.json and the copies of the state are sealed (AES-256-GCM) with a data key that is itself wrapped by a key kept elsewhere: the TPM2 through a systemd credential, a file of its own (a Docker secret), or Vault's transit engine; rclone.conf is encrypted by rclone's own means with a password derived from it. A copy of the disk, a backup of the machine or a stolen configuration folder then holds no readable secret. The data key lives in the core's memory: root on the running machine can still ask the same source, which is why the append-only storages above matter. The choice is made in the service's environment, never from the page; the logins to Vault are read from files (or systemd credentials), never from the environment, and an AppRole's token is revoked once the key is had.
- **No open first start.** Until credentials exist, nothing answers but the setup page, and it needs the one-time code written in the log (a new one at every start).
- **Login.** scrypt hashes, optional TOTP, HttpOnly SameSite=Strict session cookies. Wrong passwords are slowed down per address (10 in 15 minutes refuse the address for a while) and globally.
- **Network.** Only private networks reach the port by default (`WEBUI_ALLOW`), and only LAN host names are answered (`WEBUI_HOSTS`), against DNS rebinding.
- **Requests.** Every change needs a header other sites cannot send and a matching origin; cross-site fetches are refused.
- **Headers.** A strict Content Security Policy (no inline script or style), no framing, no sniffing, no referrer, same-origin opener and resource policies, and no server version.
- **Page.** Plain JavaScript without a build step and without `innerHTML` for anything that comes from the server.
- **Supply chain.** Every GitHub Action is pinned to a full commit; CodeQL, OpenSSF Scorecard, a dependency review on every pull request, `cargo-deny` (advisories, licenses, sources: crates.io only) on every change and a daily audit of the Rust crates and of the engine's Go modules (`govulncheck`). Releases are built in GitHub Actions, reproducible, with SHA256SUMS, SBOMs (CycloneDX for the crates, SPDX for the engine) and a signed build provenance: `gh attestation verify <file> --repo anto294/quickrest`.
- **Code.** `unsafe` is denied except for two closures run between fork and exec: the `setsid` of every child, and the mount namespace of a backup from snapshots (unshare, then binds of the snapshots over their folders, nothing allocated); TLS uses rustls with post-quantum key exchange.
