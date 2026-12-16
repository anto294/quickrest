# Install

Every way to install QuickRest, what each one puts on the machine, and how to check what you
downloaded. After installing, go on with [First steps](first-steps.md).

> [!WARNING]
> QuickRest (0.x) is a work in progress, usable with reservations, and comes with no warranty.
> Keep another backup of anything you cannot afford to lose, made by other means, and do not
> expose QuickRest to a network you do not fully trust.

## Choose a way

| Way | For | Updates |
|---|---|---|
| **[The install script](#the-install-script-recommended)**, recommended | any Linux with systemd: bare metal, VM, LXC | `sudo sh get.sh` again |
| [Container](#container-docker-podman) | Docker, Podman, Kubernetes | pull the new image |
| [Package file](#package-files-deb-rpm-arch) | Debian, Fedora/RHEL, Arch | download the new package |
| [APT repository](#apt-repository-ubuntu-and-debian), an extra | Ubuntu 24.04 and 26.04; Debian and its derivatives | `apt upgrade`, or from the page |
| [From source](#from-source) | developers, other architectures | build again |

Use one way per machine, and update it the way it was installed.

Every release carries static binaries for **x86_64** and **aarch64**, with restic and rclone
built in (no restic or rclone to install), their SHA256 checksums, SBOMs and a signed build
provenance.

The script and every package:

- creates the system user `quickrest` (the gateway's);
- installs the systemd service `quickrest.service` and starts it;
- keeps the settings in `/etc/quickrest/env` (mode 0600, root's), the data in
  `/var/lib/quickrest` and the log in the journal and `/var/log/quickrest/quickrest.log`;
- prints the address and the first setup code.

### Requirements

- Linux with systemd (or a container runtime), x86_64 or aarch64.
- Root: the core runs as root to read and restore everything it backs up. The network side
  runs as the unprivileged `quickrest` user.
- A browser that reaches port `28470` of the machine (from a private network by default).
- Disk space in `/var/lib/quickrest` for the restic cache (grows with the repositories) and,
  for plans that back up a storage's folder, room for that folder's local copy
  (`STAGING_DIR`).

## The install script (recommended)

One command installs and updates QuickRest on any distribution with systemd:

```bash
curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
less get.sh                 # read it first
sudo sh get.sh              # install or update to the latest release (x86_64 or aarch64)
sudo sh get.sh v0.3.7       # a given release
```

With no release named it does nothing when the latest is already there, so no backup is
stopped for nothing.

`get.sh` downloads the release's tarball and checks it before it installs anything:

- its **checksum**, always: the file arrived whole;
- its signed **build provenance**, where a recent GitHub CLI (`gh`) is installed: the project's
  own workflow built this file from this release's tag. No login is needed. Without `gh` the
  script says that this was not checked; [Verify a download](#verify-a-download) says how to do
  it by hand.

Then it runs the tarball's `install.sh`, which puts the program in `/opt/quickrest`, the command
`quickrest` in `/usr/local/bin`, and starts the service. An update:

- keeps the settings and the data;
- changes nothing until every new file is in place and the new program has shown that it runs on
  this machine: if something fails before, the old version goes on running;
- restarts the service: a backup that was running starts again after it;
- leaves off a service you had turned off (`systemctl disable --now quickrest`);
- looks whether the new version stays up for some seconds, and says how to go back if it does not.

**Remove it** with the copy of `install.sh` left on the machine:

```bash
sudo /opt/quickrest/libexec/install.sh --uninstall   # keeps the settings, the data and the user
sudo /opt/quickrest/libexec/install.sh --purge       # removes them too
```

`--purge` deletes the passwords of the repositories with the rest: without a
[recovery kit](../admin/keys-and-recovery.md#recovery-kit) the backups cannot be opened again.
The repositories themselves are never touched.

With the tarball downloaded and extracted by hand, `sudo ./install.sh` installs or updates;
`--no-start` does it without starting the service.

### From a package to the script

A machine where a package manager installed QuickRest updates through it: `install.sh` says so
and stops. To go on with the script instead, remove the package, which keeps the settings and
the data, then run the script:

```bash
sudo apt remove quickrest      # remove, not purge: purge deletes the settings and the data
sudo sh get.sh
```

On Fedora and Arch the package manager sets an edited settings file aside under another name:
put it back before running the script.

```bash
# Fedora, RHEL, Rocky, Alma
sudo dnf remove quickrest && sudo mv /etc/quickrest/env.rpmsave /etc/quickrest/env
# Arch
sudo pacman -R quickrest && sudo mv /etc/quickrest/env.pacsave /etc/quickrest/env
```

Make a [copy of the state](../admin/updates.md#before-a-big-update) first, and wait for running
backups to end. If the APT repository was set up, `/etc/apt/sources.list.d/quickrest.sources`
can go too. **Update now** in the page works with the APT repository only: after the change,
updates are made with the script.

### In an LXC container (Proxmox and others)

- The service's sandbox (`PrivateTmp`, `ProtectSystem`, …) needs **nesting** on in the
  container (the default for new Proxmox containers).
- To back up the host's files, mount them into the container (Proxmox: a mount point, read
  only), and add the folder to `BACKUP_ROOTS`.
- A USB disk plugged into the host: see [USB disks](../guide/storages.md#usb-disks), the
  container part.

## Container (Docker, Podman)

The image is `ghcr.io/anto294/quickrest` (amd64 and arm64), signed with build provenance.
A compose file to start from is in
[packaging/docker-compose.yml](../../packaging/docker-compose.yml):

```yaml
services:
  quickrest:
    image: ghcr.io/anto294/quickrest:latest
    container_name: quickrest
    restart: unless-stopped
    ports:
      - "28470:28470"
    environment:
      TZ: Europe/Rome
    volumes:
      - ./config:/config                 # quickrest's data: keep it, back it up
      - /home:/source/home:ro            # what to back up, read only, under /source
      - /etc:/source/etc:ro
      - ./restore:/restore               # where restores are written
      - ./repositories:/repositories     # local repositories, if any
    cap_drop: [ALL]
    cap_add: [DAC_READ_SEARCH, DAC_OVERRIDE, CHOWN, FOWNER, FSETID, SETUID, SETGID, KILL]
    security_opt:
      - no-new-privileges:true
    read_only: true
    tmpfs:
      - /tmp
```

In the image the roots are already set: `BACKUP_ROOTS=/source`, `RESTORE_ROOTS=/restore`,
`REPO_ROOTS=/repositories`, `CONFIG_DIR=/config`. Mount what to back up under `/source`.
To let a restore put files back where they were, mount those folders read-write and name
them in `RESTORE_INPLACE_ROOTS` (for example `/source/documents`); mounted read-only, as is
safest for a backup, they can only be restored into `/restore`.

- **Setup code:** `docker compose logs quickrest`.
- **Time zone:** set `TZ`, or schedules run in UTC.
- **Allowed networks:** with rootless Docker or Docker Desktop every client has the address
  of Docker's own gateway, a private one: limit who reaches the port by publishing it on one
  address (`"192.168.1.10:28470:28470"`) or with a firewall.
- **Reload the configuration as code:** `docker kill -s HUP quickrest`.
- **Secrets at rest:** a Docker secret as `SECRETS_KEY=file:/run/secrets/…`, see
  [Keys and recovery](../admin/keys-and-recovery.md#secrets-at-rest).
- **Not in a container:** backups from ZFS or btrfs snapshots (no `zfs` or `btrfs` program,
  no mount namespace), updating from the page, listing USB disks (type the disk's UUID
  instead).

## Package files (.deb, .rpm, Arch)

Download the package for your architecture from the
[latest release](https://github.com/anto294/quickrest/releases/latest), check it (see
[Verify a download](#verify-a-download)), then:

```bash
sudo apt install ./quickrest_0.3.7-1_amd64.deb         # Debian, Ubuntu (arm64: _arm64.deb)
sudo dnf install ./quickrest-0.3.7-1.x86_64.rpm        # Fedora, RHEL, Rocky, Alma (aarch64.rpm)
sudo pacman -U quickrest-0.3.7-1-x86_64.pkg.tar.zst    # Arch (aarch64)
```

Updating means installing the next release's
package the same way.

## APT repository (Ubuntu and Debian)

An extra, for who wants QuickRest updated with the rest of the system by `apt upgrade`, or
[from the page](../admin/updates.md#from-the-page). The same release as the script's.

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://anto294.github.io/quickrest/quickrest.asc | sudo tee /etc/apt/keyrings/quickrest.asc >/dev/null
sudo tee /etc/apt/sources.list.d/quickrest.sources >/dev/null <<SOURCES
Types: deb
URIs: https://anto294.github.io/quickrest
Suites: noble
Components: main
Signed-By: /etc/apt/keyrings/quickrest.asc
SOURCES
sudo apt update && sudo apt install quickrest
```

The repository has two suites, `noble` (Ubuntu 24.04) and `resolute` (Ubuntu 26.04), with
the same packages: they hold static binaries, so they install on any Debian-based system.
**On Debian, Raspberry Pi OS and other derivatives use `Suites: noble`** as above; on Ubuntu
you may write your own codename instead. Debian 13 was tested this way (install, then an
update from one release to the next).

**Check the key.** The repository is signed with a key used for nothing else, valid until
2031-12-10:

```
2269 7376 3BE7 B048 5CCC  4F7D 93A1 53B8 D27A 46D4
```

```bash
gpg --show-keys /etc/apt/keyrings/quickrest.asc
```

The same public key is in the source repository as `packaging/quickrest-apt.asc`.

**Remove:** `sudo apt remove quickrest` keeps the settings and the data;
`sudo apt purge quickrest` removes them and the `quickrest` user too. The repositories that
hold the backups are never touched.

The APT repository keeps the three newest releases, so `apt install quickrest=<version>`
can go back one or two releases.

### drsprojects, the shared repository (experimental)

> **Experimental, not recommended.** It is new and may still change. Use the
> [install script](#the-install-script-recommended), or the APT repository above.

[packages.drsprojects.app](https://packages.drsprojects.app) is one repository for several
applications of the same author, for `apt` (Debian 13, Ubuntu 24.04 and 26.04) and for
`pacman` (Arch Linux). It carries the same packages as the release. How to add it and how to
remove it are on its page. What is different from the repository above:

- It has a key of its own, which signs the other applications too:
  `76F7 09AC 5E32 1D96 2E50  75F9 5569 4CFC ADC0 D3A7`.
- It looks for new releases once a day, so one may take a day to get there.
- It keeps the latest release only: `apt` cannot go back to an older one.

[Updating from the page](../admin/updates.md#from-the-page) works with it on Debian and Ubuntu.

## From source

You need Rust 1.89 or newer, Go, `curl` and `bash`. restic and rclone are not needed: the
engine is built from their pinned sources ([engine/](../../engine/)).

```bash
git clone https://github.com/anto294/quickrest.git
cd quickrest
cargo build --release
engine/build.sh
sudo install -o root -g root -m 0755 target/release/quickrest target/engine/quickrest-engine /usr/local/bin/
sudo useradd --system --no-create-home quickrest
sudo CONFIG_DIR=/var/lib/quickrest BACKUP_ROOTS=/home RESTORE_ROOTS=/srv/restore /usr/local/bin/quickrest
```

The log shows a `FIRST SETUP` code. For a service, copy
[packaging/quickrest.service](../../packaging/quickrest.service) and
[packaging/env.example](../../packaging/env.example) (as `/etc/quickrest/env`, mode 0600)
and adjust the paths. The engine build is reproducible: the same commit gives the same bytes.

## Verify a download

The assets of a release, for version 0.3.7:

| File | What |
|---|---|
| `quickrest_0.3.7-1_amd64.deb`, `quickrest_0.3.7-1_arm64.deb` | Debian packages |
| `quickrest-0.3.7-1.x86_64.rpm`, `quickrest-0.3.7-1.aarch64.rpm` | RPM packages |
| `quickrest-0.3.7-1-x86_64.pkg.tar.zst`, `quickrest-0.3.7-1-aarch64.pkg.tar.zst` | Arch packages |
| `quickrest-v0.3.7-linux-x86_64.tar.gz`, `quickrest-v0.3.7-linux-aarch64.tar.gz` | tarballs with `install.sh` |
| `*.rust.cdx.json`, `*.engine.spdx.json` | SBOMs: the Rust crates (CycloneDX), the engine's Go modules (SPDX) |
| `SHA256SUMS` | the checksums of all of them |
| `quickrest-vX.Y.Z.intoto.jsonl` | the signed build provenance of all of them (0.3.1 and later) |

The container image is tagged `0.3.7`, `0.3` and `latest` (final releases only).

Each release has `SHA256SUMS` and a build provenance signed in GitHub Actions (Sigstore):

```bash
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify quickrest_0.3.7-1_amd64.deb --repo anto294/quickrest
gh attestation verify oci://ghcr.io/anto294/quickrest:0.3.7 --repo anto294/quickrest
```

`gh` asks GitHub for the provenance. With the `.intoto.jsonl` file of the release it needs no
such answer: add `--bundle quickrest-vX.Y.Z.intoto.jsonl` to the command.

## What the service is allowed to do

The packaged unit runs the core as root inside a systemd sandbox: no new privileges, only the
capabilities to read and restore files (`CAP_DAC_READ_SEARCH`, `CAP_DAC_OVERRIDE`,
`CAP_CHOWN`, `CAP_FOWNER`, `CAP_FSETID`, `CAP_SETUID`, `CAP_SETGID`, `CAP_KILL`),
`ProtectSystem=full`, `PrivateTmp`, `PrivateDevices`, no namespaces, only Unix and IP
sockets. `systemd-analyze security quickrest` rates it about 4.3, "OK". Two features need
more and are off until you add a drop-in:

- backups from ZFS or btrfs snapshots: see
  [Databases, snapshots, hooks](../guide/databases-snapshots-hooks.md#filesystem-snapshots-zfs-btrfs);
- `podman exec` for database dumps is not allowed at all: reach the database by its port or
  socket instead.

## Next

- [First steps](first-steps.md): the setup code, the key, a storage, a plan, a backup.
- [Environment variables](../reference/environment.md): everything `/etc/quickrest/env` can set.
- [Network and HTTPS](../admin/network-and-https.md): your own certificate, a reverse proxy.
