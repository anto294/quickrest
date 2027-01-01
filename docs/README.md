# Documentation

Everything about QuickRest, by what you want to do. Never used a backup program like this one?
[Quick start](getting-started/quick-start.md) has the least you need. To know what you are doing
and why, read [Concepts](getting-started/concepts.md), then
[Install](getting-started/install.md) and [First steps](getting-started/first-steps.md).

## Getting started

| Page | What it covers |
|---|---|
| [Quick start](getting-started/quick-start.md) | the least you need, for who starts from nothing: a first backup, and a file got back from it |
| [Concepts](getting-started/concepts.md) | storages, plans, repositories, snapshots, copies, keys, operations, roles, modes; a glossary |
| [Install](getting-started/install.md) | the install script (recommended), container, packages, package repository, from source; verifying a download; LXC |
| [First steps](getting-started/first-steps.md) | setup code, second factor, global key, a storage, a plan, the recovery kit, a restore test |

## Guide

| Page | What it covers |
|---|---|
| [Storages](guide/storages.md) | every kind, testing, limits and bandwidth windows, Wake-on-LAN, certificates, append-only storages, USB disks, how fit each backend is |
| [Google Drive and other cloud drives](guide/cloud-drives.md) | signing in with a browser, step by step: Google Drive, OneDrive, Dropbox, Box, pCloud |
| [Plans](guide/plans.md) | the plan editor step by step, sources and filters, containers, dry run, maintenance, advanced options, copies, what happens when a disk or a NAS is away, the plan's page, the restic console, importing a repository |
| [Schedules and retention](guide/schedules-and-retention.md) | the schedule picker, cron syntax, the hours of the other plans, time zones, queues and limits, retention presets and counts, prune |
| [Databases, snapshots, hooks](guide/databases-snapshots-hooks.md) | PostgreSQL, MySQL and MariaDB dumps; ZFS and btrfs snapshots; hook programs |
| [Snapshots and restore](guide/restore.md) | browse, find a lost file, compare, download, restore, also from a full or read-only storage, restore tests, pin, delete |
| [Monitoring and notifications](guide/monitoring.md) | dashboard, Activity, compliance report, notifications, weekly summary, health checks, metrics, audit |

## Administration

| Page | What it covers |
|---|---|
| [People, sign-in, tokens](admin/people-and-sign-in.md) | roles, people, second factor, sessions, single sign-on (OpenID Connect), API tokens, getting back in |
| [Safeguards](admin/safeguards.md) | delayed deletions, four-eyes approval, `PROTECT_SNAPSHOTS`, append-only storages, what each protects against |
| [Keys and recovery](admin/keys-and-recovery.md) | keys, recovery kit, copies and export of the state, after losing the machine, secrets sealed at rest (TPM, file, Vault) |
| [Network and HTTPS](admin/network-and-https.md) | port, allowed networks and names, certificates, reverse proxies (nginx, Caddy, Traefik) |
| [Configuration as code](admin/config-as-code.md) | plans, storages and settings from a YAML file in git; Ansible |
| [Updates](admin/updates.md) | versions, the update notice, updating each way, from the page, going back |
| [Troubleshooting](admin/troubleshooting.md) | what each message means and what to do |

## Reference

| Page | What it covers |
|---|---|
| [Environment variables](reference/environment.md) | every variable, its default for each way of installing |
| [Command line](reference/cli.md) | `quickrest` commands, exit codes, signing in to a cloud, allowing a folder, systemd, the engine |
| [Error codes](reference/errors.md) | every error by its code (QR-3003): what it means and what to do |
| [HTTP API](reference/api.md) | authentication, conventions, every route and the role it needs, examples |
| [Metrics, webhooks, hooks](reference/integrations.md) | Prometheus metrics, notification payloads, health check pings, hook environment, syslog |
| [Files and paths](reference/files.md) | every file QuickRest installs and writes, owners and modes; marks in the repositories |
| [Limits and defaults](reference/limits.md) | every range and default of plans, storages, settings, logins and operations |

## Internals and project

| Page | What it covers |
|---|---|
| [Architecture](internals/architecture.md) | the two processes, modules, data model, engine, page |
| [Security model](../SECURITY.md) | reporting a vulnerability; every protection and its limits |
| [Decisions](internals/decisions.md) | why things are the way they are |
| [Roadmap](project/roadmap.md) | what is done and what comes next |
| [Governance](project/governance.md) | who decides, who has access to what, how the project's secrets are kept |
| [Contributing](../CONTRIBUTING.md) | how to propose a change and what it must meet |
| [Changes](../CHANGELOG.md) | every release |

## Versions of this documentation

The documentation lives in the source repository and is versioned with it. It is read on
[docs.drsprojects.app/quickrest](https://docs.drsprojects.app/quickrest/):

- its top shows the latest release;
- each release before it keeps its own copy, as it was in that release, at `/v<version>/`;
- **dev** follows the main branch, and may describe what is not released yet;
- every page has a version picker, and
  [Every version](https://docs.drsprojects.app/quickrest/versions/) lists them all.

An archive of the same copies stays at
[anto294.github.io/quickrest](https://anto294.github.io/quickrest/versions.html): its top leads
every page to the same page on docs.drsprojects.app.

On GitHub, pick a tag in the branch menu to read the files of that release.

## How these pages are written

- **Settings → Keys and recovery** means: open Settings in the sidebar, then that tab.
- Roles needed are named where they matter: viewer, operator, restorer, admin
  ([what each may do](admin/people-and-sign-in.md#roles)).
- Options marked *advanced* are shown in advanced mode only; in basic mode they keep their
  defaults.
- Paths are those of the packages (`/etc/quickrest/env`, `/var/lib/quickrest`); in the
  container, `/config`.
