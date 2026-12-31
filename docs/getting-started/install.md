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
| [Package repository](#package-repository-apt-dnf-pacman), experimental | Debian 13, Ubuntu 24.04 and 26.04, Fedora 44 and 45, Arch Linux | with the system: `apt upgrade`, `dnf upgrade`, `pacman -Syu`; from the page too |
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
  (`STAGING_DIR`); room too for what you have [prepared for
  download](../guide/restore.md#download-at-once-or-prepared-first) (`DOWNLOADS_DIR`).

## The install script (recommended)

One command installs and updates QuickRest on any distribution with systemd:

```bash
curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
less get.sh                 # read it first
sudo sh get.sh              # install or update to the latest release (x86_64 or aarch64)
sudo sh get.sh v0.3.16      # a given release
```

With no release named it does nothing when the latest is already there, so no backup is
stopped for nothing.

Where the Internet is reached through a proxy, the script has to be told, since `sudo` takes the
variable away: `sudo HTTPS_PROXY=http://proxy.example.com:3128 sh get.sh`. QuickRest itself reads it
[from its settings](../admin/network-and-https.md#getting-out-through-a-proxy).

`get.sh` downloads the release's tarball and checks it before it installs anything:

- its **checksum**, always: the file arrived whole;
- its signed **build provenance**, where a recent GitHub CLI (`gh`) is installed: the project's
  own workflow built this file from this release's tag. No login is needed from 0.3.1 on; for an
  older release, which has no provenance file, `gh` asks GitHub and needs one. Without `gh` the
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
backups to end. If the APT repository was set up only for QuickRest,
`/etc/apt/sources.list.d/drsprojects.sources` can go too. **Update now** in the page works with the package repository only: after the change,
updates are made with the script.

### In an LXC container (Proxmox and others)

- The service's sandbox (`PrivateTmp`, `ProtectSystem`, …) needs **nesting** on in the
  container (the default for new Proxmox containers).
- To back up the host's files, mount them into the container (Proxmox: a mount point, read
  only), and let QuickRest have the folder: `sudo quickrest allow --restart /mnt/host`.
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
    hostname: quickrest                  # the name of the machine in the snapshots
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
    read_only: true
    tmpfs:
      - /tmp
```

In the image the roots are already set: `BACKUP_ROOTS=/source`, `RESTORE_ROOTS=/restore`,
`REPO_ROOTS=/repositories`, `CONFIG_DIR=/config`. Mount what to back up under `/source`.
To let a restore put files back where they were, mount those folders read-write and name
them in `RESTORE_INPLACE_ROOTS` (for example `/source/documents`); mounted read-only, as is
safest for a backup, they can only be restored into `/restore`. For [the whole
machine](../guide/plans.md#the-whole-machine), mount `/:/source:ro`.

- **Setup code:** `docker compose logs quickrest`.
- **Time zone:** set `TZ`, or schedules run in UTC.
- **Allowed networks:** with rootless Docker or Docker Desktop every client has the address
  of Docker's own gateway, a private one: limit who reaches the port by publishing it on one
  address (`"192.168.1.10:28470:28470"`) or with a firewall.
- **Where SELinux is on** (Fedora, RHEL, Rocky, Alma), Podman needs one option more, `security_opt:
  [label=disable]`. Without it the container can neither write its own folders, and does not start, nor
  read yours. Do not relabel them for it (`:z`, `:Z`): `/home` and `/etc` are the system's too, and it would
  no longer find its way in them. Docker needs it only when its daemon has SELinux on.
- **No `no-new-privileges`:** do not add it. QuickRest gives up new privileges by itself, for
  all that it starts. As an option of the container it does harm with Podman where AppArmor is on
  (Debian, Ubuntu): the system refuses QuickRest the signals to its own programs, so **Cancel** has no
  effect, and the container is killed instead of stopped. The dashboard says so when it is the case.
  If it says so without that option too, the rules that Podman gives the container are at fault: run it
  with `--security-opt apparmor=unconfined`.
- **Reload the configuration as code:** `docker kill -s HUP quickrest`.
- **Secrets at rest:** a Docker secret as `SECRETS_KEY=file:/run/secrets/…`, see
  [Keys and recovery](../admin/keys-and-recovery.md#secrets-at-rest).
- **Not in a container:** backups from ZFS or btrfs snapshots (no `zfs` or `btrfs` program,
  no mount namespace), updating from the page, listing USB disks (type the disk's UUID
  instead).

### Out of the container

**What is not mounted is inside the container, and goes away with it:** an update makes another one. Three
folders are concerned, when nothing of the machine is mounted there:

- `/repositories`: the backups themselves, when a storage is there;
- `/restore`: the files that were restored;
- `/config`: the plans, the storages, the keys and the history. Docker keeps it in a volume without a name.
  `docker compose up -d` hands it on to the next container; after `docker compose down`, or with a new
  `docker run`, QuickRest starts empty.

QuickRest says so: on the dashboard and in `quickrest status`, beside such a storage, and with a warning at the
end of each backup that goes to one. To take them out, before the next update:

```bash
docker stop quickrest
sudo docker cp -a quickrest:/config ./config
sudo docker cp -a quickrest:/repositories ./repositories    # when there are backups in it
```

Then add the two folders under `volumes:`, as in the file above, and make the container again:
`docker compose up -d`. With `docker run`, take the old one away (`docker rm quickrest`) and add
`-v "$PWD/config:/config" -v "$PWD/repositories:/repositories"` to the command. The dashboard no longer says
it, and the plans are all there.

**The configuration is gone already?** Docker may still have the volume, until somebody deletes
those that nothing uses (`docker volume prune`). This names it:

```bash
sudo sh -c 'ls -t /var/lib/docker/volumes/*/_data/config.json'
```

Copy the folder that has it, `_data`, to `./config` with `sudo cp -a`, and mount that. Without the volume, the
[recovery kit](../admin/keys-and-recovery.md#bring-a-configuration-back) brings the configuration back from a
backup, when these were not inside the container too.

### The other containers of the machine

A container sees nothing of the others. To [choose them in a plan](../guide/plans.md#containers), and
to dump the databases that run in them, give QuickRest the socket of Docker and the folders they
keep their data in:

```yaml
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock
      - /var/lib/docker/volumes:/source/var/lib/docker/volumes:ro
      - /srv/apps:/source/srv/apps:ro
```

**Who can write to that socket is root on the machine**, whatever else the container was denied, and
`:ro` on it changes nothing. QuickRest's core can then do anything there, as it can when it is
installed on the machine; the part that talks to the network runs as another user and cannot open
it. Everything else works without: leave it out if you do not need it, or
[install QuickRest on the machine](#the-install-script-recommended), where it asks Docker with
nothing to set up.

QuickRest shows each folder where it was given it (`/source/srv/apps/…`), and says which ones it was
not given. With Podman the socket is `/run/podman/podman.sock`, once `podman.socket` is enabled, at
the same place in the container. Where SELinux is on, as on Fedora, it keeps a container from that
socket unless its labels are off for it (`security_opt: [label=disable]`): one protection less.

## Package files (.deb, .rpm, Arch)

Download the package for your architecture from the
[latest release](https://github.com/anto294/quickrest/releases/latest), check it (see
[Verify a download](#verify-a-download)), then:

```bash
sudo apt install ./quickrest_0.3.16-1_amd64.deb        # Debian, Ubuntu (arm64: _arm64.deb)
sudo dnf install ./quickrest-0.3.16-1.x86_64.rpm       # Fedora, RHEL, Rocky, Alma (aarch64.rpm)
sudo pacman -U quickrest-0.3.16-1-x86_64.pkg.tar.zst   # Arch (aarch64)
```

Updating means installing the next release's
package the same way.

## Package repository (apt, dnf, pacman)

> **Experimental, not recommended.** It is new and may still change: the
> [install script](#the-install-script-recommended) is the way to use.

[packages.drsprojects.app](https://packages.drsprojects.app) is one repository for several
applications of the same author. It is for who wants QuickRest updated with the rest of the
system, on x86_64 and aarch64. The packages are those of the release.

- It looks for new releases once a day, so one may take a day to get there.
- It keeps the latest release only: to go back, install the older release's
  [package file](#package-files-deb-rpm-arch).
- One key signs it, for every system and for the other applications too, and nothing else. This
  is its fingerprint: check it where your system asks whether to trust the key.

  ```
  76F7 09AC 5E32 1D96 2E50  75F9 5569 4CFC ADC0 D3A7
  ```

How to remove the repository is on its page.

### APT repository (Debian and Ubuntu)

For Debian 13, Ubuntu 24.04 and Ubuntu 26.04. Updated by `apt upgrade`, or
[from the page](../admin/updates.md#from-the-page).

```bash
. /etc/os-release
curl -fsSL https://packages.drsprojects.app/drsprojects.gpg | sudo tee /etc/apt/keyrings/drsprojects.gpg >/dev/null
curl -fsSL "https://packages.drsprojects.app/apt/${UBUNTU_CODENAME:-$VERSION_CODENAME}.sources" | sudo tee /etc/apt/sources.list.d/drsprojects.sources
sudo apt update && sudo apt install quickrest
```

`gpg --show-keys /etc/apt/keyrings/drsprojects.gpg` shows the key you have.

**Remove:** `sudo apt remove quickrest` keeps the settings and the data;
`sudo apt purge quickrest` removes them and the `quickrest` user too, and with them the passwords
of the repositories: without a [recovery kit](../admin/keys-and-recovery.md#recovery-kit) the
backups cannot be opened again. The repositories that hold the backups are never touched. Installed again after `remove`, QuickRest starts if it was
on before.

**From the repository before.** Until 0.3.7 QuickRest had an APT repository of its own, at
`anto294.github.io/quickrest`. It is closed. Remove it, then add the one above; QuickRest itself,
its settings and its data are not touched:

```bash
sudo rm /etc/apt/sources.list.d/quickrest.sources /etc/apt/keyrings/quickrest.asc
```

### dnf repository (Fedora)

For Fedora 44 and 45. Updated by `sudo dnf upgrade`, or
[from the page](../admin/updates.md#from-the-page).

```bash
. /etc/os-release
sudo curl -fsSLo /etc/pki/rpm-gpg/RPM-GPG-KEY-drsprojects https://packages.drsprojects.app/drsprojects.asc
sudo curl -fsSLo /etc/yum.repos.d/drsprojects.repo "https://packages.drsprojects.app/rpm/fedora/$VERSION_ID.repo"
sudo dnf install quickrest
```

The first time dnf shows the key and asks whether to trust it. It also says that it skipped the
OpenPGP check of the package: what is signed is the list, which holds the checksum of every
package, and dnf checks that.

**Remove:** `sudo dnf remove quickrest` keeps the data, and the settings you changed, as
`/etc/quickrest/env.rpmsave`.

### pacman repository (Arch Linux)

Updated by `sudo pacman -Syu`, or [from the page](../admin/updates.md#from-the-page).

```bash
curl -fsSLo /tmp/drsprojects.asc https://packages.drsprojects.app/drsprojects.asc
sudo pacman-key --add /tmp/drsprojects.asc
sudo pacman-key --lsign-key 76F709AC5E321D962E5075F955694CFCADC0D3A7
printf '\n[drsprojects]\nSigLevel = Required\nServer = https://packages.drsprojects.app/arch/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu quickrest
```

**Remove:** `sudo pacman -R quickrest` keeps the data, and the settings you changed, as
`/etc/quickrest/env.pacsave`.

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

The assets of a release, for version 0.3.16:

| File | What |
|---|---|
| `quickrest_0.3.16-1_amd64.deb`, `quickrest_0.3.16-1_arm64.deb` | Debian packages |
| `quickrest-0.3.16-1.x86_64.rpm`, `quickrest-0.3.16-1.aarch64.rpm` | RPM packages |
| `quickrest-0.3.16-1-x86_64.pkg.tar.zst`, `quickrest-0.3.16-1-aarch64.pkg.tar.zst` | Arch packages |
| `quickrest-v0.3.16-linux-x86_64.tar.gz`, `quickrest-v0.3.16-linux-aarch64.tar.gz` | tarballs with `install.sh` |
| `*.rust.cdx.json`, `*.engine.spdx.json` | SBOMs: the Rust crates (CycloneDX), the engine's Go modules (SPDX) |
| `SHA256SUMS` | the checksums of all of them |
| `quickrest-vX.Y.Z.intoto.jsonl` | the signed build provenance of all of them (0.3.1 and later) |

The container image is tagged with its version, `0.3.16`. The tags `0.3` and `latest` follow the
latest final release: they move to it when it is published.

Each release has `SHA256SUMS` and a build provenance signed in GitHub Actions (Sigstore):

```bash
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify quickrest_0.3.16-1_amd64.deb --repo anto294/quickrest
gh attestation verify oci://ghcr.io/anto294/quickrest:0.3.16 --repo anto294/quickrest
```

`gh` asks GitHub for the provenance. With the `.intoto.jsonl` file of the release it needs no
such answer: add `--bundle quickrest-vX.Y.Z.intoto.jsonl` to the command.

## What the service is allowed to do

The packaged unit runs the core as root inside a systemd sandbox: no new privileges, only the
capabilities to read and restore files (`CAP_DAC_READ_SEARCH`, `CAP_DAC_OVERRIDE`,
`CAP_CHOWN`, `CAP_FOWNER`, `CAP_FSETID`, `CAP_SETUID`, `CAP_SETGID`, `CAP_KILL`),
`ProtectSystem=full`, `PrivateTmp`, `PrivateDevices`, no namespaces, only Unix and IP
sockets. `systemd-analyze security quickrest` rates it about 4.5, "OK".

- It may set the setuid and the setgid bit, for a restore to give back
  [any mode](../guide/restore.md#restore), as that of the folders that a group shares.
- Backups from ZFS or btrfs snapshots need more, and are off until you
  [add a drop-in](../guide/databases-snapshots-hooks.md#allow-it).
- `podman exec` is not allowed at all: the dump of a database in a Podman container goes
  [through Podman's socket](../guide/databases-snapshots-hooks.md#in-a-container).

## Next

- [First steps](first-steps.md): the setup code, the key, a storage, a plan, a backup.
- [Environment variables](../reference/environment.md): everything `/etc/quickrest/env` can set.
- [Network and HTTPS](../admin/network-and-https.md): your own certificate, a reverse proxy.
