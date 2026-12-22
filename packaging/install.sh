#!/bin/sh
# Install, update or remove quickrest on a Linux host with systemd, from the extracted
# release tarball (static binaries: any distribution, x86_64 or aarch64).
#
#   sudo ./install.sh              install or update, then start the service
#   sudo ./install.sh --no-start   install or update without starting it
#   sudo ./install.sh --uninstall  remove the program, keep settings, data and the user
#   sudo ./install.sh --purge      remove settings, data and the user too
#
# The backups in the repositories are never touched. A host that installed the .deb,
# .rpm or Arch package updates through its package manager instead.
#
# An update changes nothing until every new file is in place and the new program has shown
# that it runs here: one that fails leaves the old version, running. The script leaves a copy
# of itself in /opt/quickrest/libexec, to remove quickrest without the tarball.
set -eu

PREFIX=/opt/quickrest
COMMAND=/usr/local/bin/quickrest
ETC=/etc/quickrest
DATA=/var/lib/quickrest
UNIT=/etc/systemd/system/quickrest.service
LOGROTATE=/etc/logrotate.d/quickrest
LOGS=/var/log/quickrest
HERE=$(cd "$(dirname "$0")" && pwd)

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo $0 $*)"
{ command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; } \
    || die "systemd is needed, and running: nothing installed"

# Whether a package manager owns quickrest: then it installs and updates it.
packaged() {
    { command -v dpkg-query >/dev/null 2>&1 && dpkg-query -W -f '${Status}' quickrest 2>/dev/null | grep -q "ok installed"; } \
        || { command -v rpm >/dev/null 2>&1 && rpm -q quickrest >/dev/null 2>&1; } \
        || { command -v pacman >/dev/null 2>&1 && pacman -Q quickrest >/dev/null 2>&1; }
}

# Whether the command in the PATH is the link made here, and not a file of someone else.
our_command() { [ "$(readlink "$COMMAND" 2>/dev/null)" = "$PREFIX/bin/quickrest" ]; }

# The version a program says it is ("1.2.3"), or nothing.
version_of() { "$1" --version 2>/dev/null | sed -n 's/^quickrest //p'; }

uninstall() {
    # For a package installed later, which starts the service again if it was on.
    if [ -d "$DATA" ] && systemctl is-enabled --quiet quickrest.service 2>/dev/null; then
        : > "$DATA/.was-enabled"
    fi
    systemctl disable --now quickrest.service 2>/dev/null || true
    rm -f "$UNIT" "$LOGROTATE"
    if our_command; then rm -f "$COMMAND"; fi
    systemctl daemon-reload
    rm -rf "$PREFIX"
    say "Removed $PREFIX and the service."
}

# One option, or none: of two, one would be left undone without a word.
[ "$#" -le 1 ] \
    || die "one option at a time, nothing changed: --uninstall keeps the settings and the data, --purge removes them too"
case "${1:-}" in
    --uninstall)
        packaged && die "QuickRest is installed as a package: remove it with the package manager"
        uninstall
        # The user stays with the files it owns ($DATA/web): removed, they would belong
        # to an orphan UID that a system account made later could receive.
        say "Settings and data are kept in $ETC and $DATA, with the user quickrest."
        exit 0
        ;;
    --purge)
        packaged && die "QuickRest is installed as a package: remove it with the package manager"
        uninstall
        rm -rf "$ETC" "$DATA" "$LOGS"
        userdel quickrest 2>/dev/null || true
        say "Removed $ETC, $DATA, $LOGS and the user quickrest. The repositories are untouched."
        exit 0
        ;;
    "" | --no-start) ;;
    *) die "unknown option: $1" ;;
esac

packaged && die "QuickRest is installed as a package: update it with the package manager"
for file in quickrest quickrest-engine quickrest.service env.example first-start logrotate install.sh LICENSE licenses/crates.txt; do
    [ -f "$HERE/$file" ] || die "no $file next to install.sh: run it from the extracted release"
done

# An update leaves a service the admin turned off as it is; anything else is started.
start=true
if [ -e "$UNIT" ] && ! systemctl is-enabled --quiet quickrest.service 2>/dev/null \
    && ! systemctl is-active --quiet quickrest.service; then
    start=false
fi
first=true
[ -e "$DATA/config.json" ] && first=false
old=""
[ -x "$PREFIX/bin/quickrest" ] && old=$(version_of "$PREFIX/bin/quickrest")

# New files beside the old ones, renamed only when all are there and the program runs: until
# then the old version is whole, and its service is not touched.
trap 'rm -f "$PREFIX"/bin/*.new "$PREFIX"/libexec/*.new "$LOGROTATE.new" "$UNIT.new"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
install -d -m 0755 "$PREFIX" "$PREFIX/bin" "$PREFIX/libexec"
install -m 0755 "$HERE/quickrest" "$PREFIX/bin/quickrest.new"
new=$(version_of "$PREFIX/bin/quickrest.new") || new=""
[ -n "$new" ] || die "this build does not run on this machine ($(uname -m)): nothing changed"
install -m 0755 "$HERE/quickrest-engine" "$PREFIX/libexec/quickrest-engine.new"
install -m 0755 "$HERE/first-start" "$PREFIX/libexec/first-start.new"
install -m 0755 "$HERE/install.sh" "$PREFIX/libexec/install.sh.new"

# The gateway (the part the network reaches) runs as this user, not root.
if ! getent passwd quickrest >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin quickrest \
        || die "cannot create the user quickrest, which the web server runs as"
fi
install -d -m 0755 "$ETC"
[ -f "$ETC/env" ] || install -m 0600 "$HERE/env.example" "$ETC/env"
chmod 0600 "$ETC/env"
# Closed to the others when they are made; then the admin's, whose modes an update keeps.
for folder in /srv/quickrest /srv/quickrest/restore /srv/quickrest/repositories; do
    [ -d "$folder" ] || install -d -m 0700 "$folder"
done
# The log: root writes, the log readers' group (adm) reads, logrotate archives.
install -d -m 0750 "$LOGS"
getent group adm >/dev/null && chgrp adm "$LOGS"
install -d -m 0755 /etc/logrotate.d
install -m 0644 "$HERE/logrotate" "$LOGROTATE.new"
# The packages' unit, with this layout's paths.
sed -e "s|/usr/bin/quickrest|$PREFIX/bin/quickrest|" \
    -e "s|/usr/libexec/quickrest/quickrest-engine|$PREFIX/libexec/quickrest-engine|" \
    "$HERE/quickrest.service" > "$UNIT.new"
chmod 0644 "$UNIT.new"

for file in "$PREFIX/libexec/quickrest-engine" "$PREFIX/libexec/first-start" \
    "$PREFIX/libexec/install.sh" "$PREFIX/bin/quickrest" "$LOGROTATE" "$UNIT"; do
    mv -f "$file.new" "$file"
done
systemctl daemon-reload

# The licenses of QuickRest and of what is in its programs, with every copy of them.
rm -rf "$PREFIX/licenses"
install -d -m 0755 "$PREFIX/licenses"
install -m 0644 "$HERE/LICENSE" "$HERE"/licenses/* "$PREFIX/licenses/"

# The command, for who types it: the programs of the service stay where they are.
if our_command || { [ ! -e "$COMMAND" ] && [ ! -L "$COMMAND" ]; }; then
    install -d -m 0755 "${COMMAND%/*}"
    ln -sfn "$PREFIX/bin/quickrest" "$COMMAND"
else
    say "$COMMAND is not QuickRest's and was left alone: the command is $PREFIX/bin/quickrest"
fi

if [ -n "$old" ] && [ "$old" != "$new" ]; then
    done="Updated QuickRest from $old to $new"
else
    done="Installed QuickRest $new"
fi
if ! $start; then
    say "$done. The service is off, as it was: systemctl enable --now quickrest"
    exit 0
fi
rm -f "$DATA/.was-enabled"
systemctl enable --quiet quickrest.service
if [ "${1:-}" = "--no-start" ]; then
    systemctl stop quickrest.service
    say "$done. Start it with: systemctl start quickrest"
    exit 0
fi
systemctl restart quickrest.service
# systemd calls a service started before it has done anything: one that ends at once is found
# by looking again for some seconds.
for _ in 1 2 3 4 5; do
    sleep 1
    systemctl is-active --quiet quickrest.service && continue
    say "QuickRest $new is installed but does not stay up. Why: journalctl -u quickrest -n 50" >&2
    if [ -n "$old" ] && [ "$old" != "$new" ]; then
        say "To go back to the version before: sudo sh get.sh v$old" >&2
    fi
    exit 1
done
say "$done: it is running."
if $first; then
    "$PREFIX/libexec/first-start" || true
else
    say "Logs: journalctl -u quickrest"
fi
