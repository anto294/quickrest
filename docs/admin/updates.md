# Updates

How to know a new release is out, how to install it for each way of installing, how to go
back, and what changes between releases.

## Versions and what they promise

QuickRest follows semantic versioning, and is still **0.x**: the configuration, the API and
the files it writes may still change between minor releases (0.3 → 0.4). Every change a user
would notice is in the [changelog](../../CHANGELOG.md), with what to do when something must be
done by hand. Only the latest release gets fixes, security fixes included.

The documentation is versioned with the releases: the site shows the latest release, and each
release keeps its own copy (see **Every version** at the top of any page).

An update never rewrites the repositories: they are plain restic repositories. The new
release reads the configuration of the older one, giving new settings their defaults. Making
a copy of the state first costs nothing (see [Before a big update](#before-a-big-update)).

## Knowing a release is out

Once a day QuickRest asks GitHub for the latest release (one request; nothing about the install
is sent) and says in the page when a newer one is out, with **What's new**.
`UPDATE_CHECK=false` turns this off (an install without Internet, or kept up to date by other
means). **Settings → General → Updates** shows when it last checked, and **Check now**.

QuickRest never installs anything by itself.

## Installing it

| Installed with | Update |
|---|---|
| The install script (recommended), or a tarball | `sudo sh get.sh` (downloads, checks and installs the latest) |
| Container | `docker compose pull && docker compose up -d` |
| A package file | download the new release's package and install it the same way |
| Package repository, apt | `sudo apt update && sudo apt upgrade`, or [from the page](#from-the-page) |
| Package repository, dnf | `sudo dnf upgrade --refresh`, or [from the page](#from-the-page) |
| Package repository, pacman | `sudo pacman -Syu`, or [from the page](#from-the-page) |
| From source | build the new release and install it again |

The page knows how it was installed and shows the right command under **How to update**.

During an update the service restarts: running backups are stopped and, with **Resume after a
restart** on, start again first. What was already uploaded is not uploaded again; a first backup reads
all of its files again, so one that has run for days is better left to end before an update. The page
names the backups that run before it updates. A restore does not go on after a restart, and a
notification says so: the page does not update while one is under way, and from a terminal look first
(`quickrest status`). Everyone logs in again (sessions live in memory).

## From the page

For an install from the [package repository](../getting-started/install.md#package-repository-apt-dnf-pacman)
only, with apt, dnf or pacman, where the package manager checks the package against the
repository's key:

1. Add `UPDATE_FROM_UI=true` to `/etc/quickrest/env` and restart once. The page can never turn
   this on.
2. **Update now** (admins; password again, and a second admin with four eyes on).

The core writes a request file; the package's `quickrest-update.path` sees it and starts
`quickrest-update.service`, a unit outside the service's sandbox that runs `quickrest update`.
That updates QuickRest alone, and nothing else on the machine:

| Package manager | What runs |
|---|---|
| apt | `apt-get update`, then `apt-get install --only-upgrade quickrest`, the configuration files kept |
| dnf | `dnf upgrade --refresh quickrest`, from QuickRest's repository only, the signature of its list required even where the repository's file has it off: that repository out of reach is an error, and nothing that QuickRest only recommends comes with it |
| pacman | QuickRest's repository read into a list of the update's own, the package downloaded and checked there, then installed alone with `pacman -U`, its signature required |

With pacman the system's own lists are not read again: installing one package after
`pacman -Sy` would leave the rest of the system older than its lists, a partial upgrade, which
Arch does not support. A QuickRest in `IgnorePkg` is left as it is, and the update says so.
On a Fedora desktop, an update of the system that GNOME Software has prepared for the next
restart is cancelled by this one, as by any dnf command, and prepared again later.
The page reloads by itself when the new release answers.

If nothing happens: `journalctl -u quickrest-update`. If nothing ran there at all, the unit
that starts updates may be off, and an update of the package leaves it so:
`sudo systemctl enable --now quickrest-update.path`. If the
package manager found no newer version yet, try again later: the repository looks for new
releases once a day.

## Going back

- **The install script:** name the older release: `sudo sh get.sh v0.3.16`.
- **Container:** pin the older tag (`ghcr.io/anto294/quickrest:0.3.16`).
- **Package files:** install the older release's file, for example
  `sudo apt install ./quickrest_0.3.16-1_amd64.deb`.
- **APT repository:** it keeps the latest release only, so install the older release's file as
  above, then hold it, or the next `apt upgrade` brings the newer one back:
  `sudo apt-mark hold quickrest`. To get updates again: `sudo apt-mark unhold quickrest`.
- **dnf or pacman repository:** the same, with the older release's file. To stay on it, leave the
  package out of the updates: with dnf `sudo dnf versionlock add quickrest` (and
  `sudo dnf versionlock delete quickrest` after), with pacman `IgnorePkg = quickrest` in
  `/etc/pacman.conf`.

A configuration saved by a newer release may hold settings an older one does not know: restore
the copy of the state made before the update (**Settings → Configuration → Copies**), or an
export.

## Before a big update

- Read the changelog between your release and the new one.
- Make a copy of the state (**Make a copy now**) or an export.
- Check that the recovery kit is current.
