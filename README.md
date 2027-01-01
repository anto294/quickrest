# QuickRest

> [!WARNING]
> **Work in progress: usable, with reservations.** QuickRest (0.x) runs real restic repositories and is tried end to end on the storages named in [Storages](docs/guide/storages.md#tested-end-to-end), but few people use it yet, and the configuration, the API and the files it writes may still change between releases.
>
> - It comes with **no warranty**: you use it at your own risk, and the author takes no responsibility for lost data or any other damage (see the [license](LICENSE)).
> - Keep another backup of anything you cannot afford to lose, made by other means.
> - Do not expose it to a network you do not fully trust.
>
> Feedback and bug reports are welcome.

[![Latest release](https://img.shields.io/github/v/release/anto294/quickrest?label=release&color=2dd4bf)](https://github.com/anto294/quickrest/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/anto294/quickrest/total?color=2dd4bf)](https://github.com/anto294/quickrest/releases)
[![Docker pulls](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fanto294%2Fquickrest%2Fbadges%2Fpulls.json)](https://github.com/anto294/quickrest/pkgs/container/quickrest)
[![License: GPL v3+](https://img.shields.io/github/license/anto294/quickrest?color=blue)](LICENSE)
[![Platform: Linux](https://img.shields.io/badge/platform-Linux-informational?logo=linux&logoColor=white)](#install)
[![Status: work in progress](https://img.shields.io/badge/status-work%20in%20progress-yellow)](#quickrest)
[![CI](https://github.com/anto294/quickrest/actions/workflows/ci.yml/badge.svg)](https://github.com/anto294/quickrest/actions/workflows/ci.yml)
[![CodeQL](https://github.com/anto294/quickrest/actions/workflows/codeql.yml/badge.svg)](https://github.com/anto294/quickrest/actions/workflows/codeql.yml)
[![OpenSSF Scorecard](https://img.shields.io/ossf-scorecard/github.com/anto294/quickrest?label=openssf%20scorecard)](https://scorecard.dev/viewer/?uri=github.com/anto294/quickrest)
[![OpenSSF Best Practices](https://img.shields.io/cii/summary/18153?label=openssf%20best%20practices)](https://www.bestpractices.dev/projects/18153)
[![GitHub stars](https://img.shields.io/github/stars/anto294/quickrest?style=social)](https://github.com/anto294/quickrest/stargazers)

**Website:** [drsprojects.app/quickrest](https://drsprojects.app/quickrest/) · **Docs:** [docs.drsprojects.app/quickrest](https://docs.drsprojects.app/quickrest/)

Secure backups with [restic](https://restic.net) and [rclone](https://rclone.org), run from a
**web UI**, an **HTTP API** and a **command line**. One static Rust binary with restic and
rclone built in, built security first: when convenience and safety disagree, safety wins.
Meant to be safe for everyone, from a single server to a company: guided when you want it,
every option when you need it.

<p align="center">
  <img src="img/screenshots/dashboard.png" alt="The QuickRest dashboard: every plan protected and on time, the steps that make the backups safe, the backups of the last two weeks and what runs in the next 24 hours">
</p>

📖 **Documentation:** [docs.drsprojects.app/quickrest](https://docs.drsprojects.app/quickrest/),
or in [docs/](docs/README.md). Each release keeps its own copy:
[every version](https://docs.drsprojects.app/quickrest/versions/).

## What it does

- **Install and go:** restic and rclone are built from source and shipped inside QuickRest
  (install script, container, `.deb`, `.rpm`, Arch, package repository).
- **Storages**: local folders, USB disks, REST servers and every rclone backend (SFTP, S3, B2,
  Azure, Google Cloud Storage, Swift, WebDAV, SMB, cloud drives…), set up with a guided flow;
  Google Drive, OneDrive, Dropbox and others are signed in to in the browser. A **green dot**
  marks what was tested successfully. → [Storages](docs/guide/storages.md),
  [Google Drive and other cloud drives](docs/guide/cloud-drives.md)
- **Plans** at a glance, each with **its own restic repository**: what, where, when, how long
  to keep, with interactive schedules, visual retention, maintenance, and copies to other
  storages (3-2-1), with a word when one is left behind. → [Plans](docs/guide/plans.md),
  [Schedules and retention](docs/guide/schedules-and-retention.md)
- **Back up anything**: folders of this machine, Docker and Podman containers chosen by name (and
  stopped for as long as their files are read, if you like), a folder of a cloud or a server
  (downloaded, only what changed), PostgreSQL, MySQL and MariaDB dumps (here or in a container),
  files read from ZFS or btrfs snapshots, and hooks.
  → [Plans](docs/guide/plans.md#what-the-sources), [Databases, snapshots, hooks](docs/guide/databases-snapshots-hooks.md)
- **Careful with what is missing**: a disk that is not mounted, a NAS that is off, a folder that
  was emptied. The backup says so, no older one is removed meanwhile, and the other plans go on.
  → [When a disk is not mounted](docs/guide/plans.md#when-a-disk-is-not-mounted),
  [when a share does not answer](docs/guide/plans.md#when-a-share-does-not-answer)
- **Restore with confidence**: browse, find a lost file across every snapshot, compare two
  snapshots, download a file or a folder, at once or prepared in the background, restore into a
  new folder, or (where root allows it) into a folder you choose or back where the files were,
  with a preview first and a rollback like a filesystem snapshot's, also from a storage that is
  full or read-only; automatic restore tests, pinned snapshots.
  → [Snapshots and restore](docs/guide/restore.md)
- **Know it works**: a dashboard, what runs now with how far it is and how long it takes still,
  the history of every operation with a log of each of its steps, errors with a code that leads to
  what to do, a compliance report of recovery point objectives,
  notifications that say why (ntfy, Gotify, Discord, Slack, Telegram, email, webhooks), health
  check pings, Prometheus metrics, an audit log that can go to a SIEM.
  → [Monitoring](docs/guide/monitoring.md)
- **People and roles** (viewer, operator, restorer, admin) with a second factor, **single
  sign-on** with OpenID Connect, **API tokens** kept to some plans. → [People, sign-in, tokens](docs/admin/people-and-sign-in.md)
- **Safeguards**: delayed deletions, four-eyes approval, append-only storages against
  ransomware, secrets sealed at rest (TPM, key file, Vault). → [Safeguards](docs/admin/safeguards.md),
  [Keys and recovery](docs/admin/keys-and-recovery.md)
- **One global encryption key** (or one per plan), a **recovery kit**, and the configuration
  saved in the repositories, so a lost machine comes back from its backups.
- **Configuration as code**: plans, storages and settings from a YAML file in git, deployed
  with Ansible, checked first with `quickrest config check`. → [Configuration as code](docs/admin/config-as-code.md)
- **Basic or advanced mode**: the essentials only, or every option, and nothing lost when
  switching.

What is planned next is in the [roadmap](docs/project/roadmap.md).

## A look at it

<table>
  <tr>
    <td width="50%"><img src="img/screenshots/plan.png" alt="The page of a plan: what it backs up, where, when, how long it keeps, its copy on a second storage and up to when that has the backups, its last restore test and the size of its repository"><br><sub><b>A plan at a glance</b>: what, where, when and for how long, the copy on a second storage and how far it goes, the last restore test.</sub></td>
    <td width="50%"><img src="img/screenshots/providers.png" alt="Adding a storage: the kinds to choose from, the most used first, with a search"><br><sub><b>Storages, guided</b>: a disk, a NAS, a server or one of rclone's 50+ providers, tested before it is saved.</sub></td>
  </tr>
  <tr>
    <td><img src="img/screenshots/schedule.png" alt="The editor of a new plan: the list of its parts, each with what it is, and beside it the schedule, every day at 03:00, with the next times it will run and the hours in which the other plans begin"><br><sub><b>Schedules you can read</b>: the next runs are shown as you choose, and when the other plans begin; a cron expression only if you want one.</sub></td>
    <td><img src="img/screenshots/retention.png" alt="The retention of a new plan, beside the list of its parts: ready-made choices and a drawing of the snapshots that are kept over a year"><br><sub><b>Retention you can see</b>: which snapshots stay, drawn over time.</sub></td>
  </tr>
  <tr>
    <td><img src="img/screenshots/restore.png" alt="The files of a snapshot, two of them chosen, to restore into a new folder, a folder chosen or where they were, to put back or to download"><br><sub><b>Browse and restore</b>: into a new folder, a folder you choose or back where the files were; or as a download.</sub></td>
    <td align="center"><img src="img/screenshots/phone.png" alt="The list of plans on a phone" width="220"><br><sub><b>On a phone</b>, the same page.</sub></td>
  </tr>
</table>

The pictures are of a demonstration install, with made-up names and data.

## Three ways to drive it

| | For | Read |
|---|---|---|
| **Web UI** | everyday use, from any browser (installable, mobile friendly, light and dark) | [First steps](docs/getting-started/first-steps.md) |
| **HTTP API** | scripts, CI, monitoring: everything the page does, under `/api/v1/`, with API tokens | [HTTP API](docs/reference/api.md) |
| **Command line** | the machine itself, as root: `quickrest status`, `backup`, `find`, `restore`, `check`, `add-plan`, `allow`, `config check`… (`quickrest --help`) | [Command line](docs/reference/cli.md) |

## How it is built

Two processes from one binary:

- The **core** runs as root, because backing up a whole system needs it. It holds the
  configuration, the secrets, the scheduler and the engine (restic with rclone built in), and
  **listens on no port**: only on a Unix socket that the gateway's user alone can open, and on
  one for the command line that is root's alone.
- The **gateway** runs as the unprivileged user `quickrest`. It holds the port, HTTPS and the
  login, and forwards to the core only the requests of a logged-in person, whose roles the core
  checks on every request.

What the core may read and write is set by the environment, never by the page:
`BACKUP_ROOTS`, `RESTORE_ROOTS`, `RESTORE_INPLACE_ROOTS`, `REPO_ROOTS`. Root adds a folder with
[`quickrest allow`](docs/reference/cli.md#allow-a-folder). More in [SECURITY.md](SECURITY.md) and
[Architecture](docs/internals/architecture.md).

## Install

On any Linux with systemd (bare metal, VM, LXC; x86_64 or aarch64), with the install script:

```bash
curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
less get.sh          # read it first
sudo sh get.sh       # install, or update to the latest release
```

It downloads the latest release, checks its checksum and, where a recent GitHub CLI (`gh`) is
installed, the signed build provenance, then installs it. **Run the same command to update:**
the settings and the data stay.

The install prints the address (`https://<machine>:28470`) and a one-time setup code. Then
follow [First steps](docs/getting-started/first-steps.md), or, if you have never used a backup
program like this one, the [Quick start](docs/getting-started/quick-start.md): the least you need.

Other ways: the container `ghcr.io/anto294/quickrest`, `.deb`, `.rpm` and Arch packages, an
experimental repository for apt, dnf and pacman, or from source. All of them, and how to verify a download: [Install](docs/getting-started/install.md). Every setting of
`/etc/quickrest/env`: [Environment variables](docs/reference/environment.md).

## Documentation

| | |
|---|---|
| **Getting started** | [Quick start](docs/getting-started/quick-start.md) · [Concepts](docs/getting-started/concepts.md) · [Install](docs/getting-started/install.md) · [First steps](docs/getting-started/first-steps.md) |
| **Guide** | [Storages](docs/guide/storages.md) · [Cloud drives](docs/guide/cloud-drives.md) · [Plans](docs/guide/plans.md) · [Schedules and retention](docs/guide/schedules-and-retention.md) · [Databases, snapshots, hooks](docs/guide/databases-snapshots-hooks.md) · [Snapshots and restore](docs/guide/restore.md) · [Monitoring](docs/guide/monitoring.md) |
| **Administration** | [People, sign-in, tokens](docs/admin/people-and-sign-in.md) · [Safeguards](docs/admin/safeguards.md) · [Keys and recovery](docs/admin/keys-and-recovery.md) · [Network and HTTPS](docs/admin/network-and-https.md) · [Configuration as code](docs/admin/config-as-code.md) · [Updates](docs/admin/updates.md) · [Troubleshooting](docs/admin/troubleshooting.md) |
| **Reference** | [Environment variables](docs/reference/environment.md) · [Command line](docs/reference/cli.md) · [HTTP API](docs/reference/api.md) · [Metrics, webhooks, hooks](docs/reference/integrations.md) · [Files and paths](docs/reference/files.md) · [Limits and defaults](docs/reference/limits.md) |
| **Internals** | [Architecture](docs/internals/architecture.md) · [Security model](SECURITY.md) · [Decisions](docs/internals/decisions.md) |
| **Project** | [Roadmap](docs/project/roadmap.md) · [Governance](docs/project/governance.md) · [Contributing](CONTRIBUTING.md) · [Changes](CHANGELOG.md) |

## Contributing

How to propose a change, what it must meet, and how to build and test: [CONTRIBUTING.md](CONTRIBUTING.md).

## Support the project

QuickRest is free software, made in spare time. If it is useful to you, the simplest way to say
so is to ⭐ **star the repository**: it helps others find it. To support its development, use
the **Sponsor** button of the [repository](https://github.com/anto294/quickrest), or [buy me a coffee](https://buymeacoffee.com/anto294).

## Reporting a vulnerability

See [SECURITY.md](SECURITY.md). Please do not open a public issue for a vulnerability.

## License

[GPL-3.0-or-later](LICENSE). The licenses of what is in its programs come with every copy of them ([where](docs/reference/files.md)). QuickRest is not affiliated with the restic or rclone projects.
