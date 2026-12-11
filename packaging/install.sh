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
set -eu

PREFIX=/opt/quickrest
ETC=/etc/quickrest
DATA=/var/lib/quickrest
UNIT=/etc/systemd/system/quickrest.service
LOGROTATE=/etc/logrotate.d/quickrest
LOGS=/var/log/quickrest
HERE=$(cd "$(dirname "$0")" && pwd)

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo $0 $*)"
command -v systemctl >/dev/null 2>&1 || die "systemd is needed"

# Whether a package manager owns quickrest: then it installs and updates it.
packaged() {
    { command -v dpkg-query >/dev/null 2>&1 && dpkg-query -W -f '${Status}' quickrest 2>/dev/null | grep -q "ok installed"; } \
        || { command -v rpm >/dev/null 2>&1 && rpm -q quickrest >/dev/null 2>&1; } \
        || { command -v pacman >/dev/null 2>&1 && pacman -Q quickrest >/dev/null 2>&1; }
}

uninstall() {
    systemctl disable --now quickrest.service 2>/dev/null || true
    rm -f "$UNIT" "$LOGROTATE"
    systemctl daemon-reload
    rm -rf "$PREFIX"
    say "Removed $PREFIX and the service."
}

case "${1:-}" in
    --uninstall)
        packaged && die "quickrest is installed as a package: remove it with the package manager"
        uninstall
        # The user stays with the files it owns ($DATA/web): removed, they would belong
        # to an orphan UID that a system account made later could receive.
        say "Settings and data are kept in $ETC and $DATA, with the user quickrest."
        exit 0
        ;;
    --purge)
        packaged && die "quickrest is installed as a package: remove it with the package manager"
        uninstall
        rm -rf "$ETC" "$DATA" "$LOGS"
        userdel quickrest 2>/dev/null || true
        say "Removed $ETC, $DATA, $LOGS and the user quickrest. The repositories are untouched."
        exit 0
        ;;
    "" | --no-start) ;;
    *) die "unknown option: $1" ;;
esac

packaged && die "quickrest is installed as a package: update it with the package manager"
for file in quickrest quickrest-engine quickrest.service env.example first-start logrotate; do
    [ -f "$HERE/$file" ] || die "no $file next to install.sh: run it from the extracted release"
done
"$HERE/quickrest" --version >/dev/null 2>&1 || die "this build does not run on this machine ($(uname -m))"

# The gateway (the part the network reaches) runs as this user, not root.
if ! getent passwd quickrest >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin quickrest \
        || die "cannot create the user quickrest, which the web server runs as"
fi

first=true
[ -e "$DATA/config.json" ] && first=false
running=false
systemctl is-active --quiet quickrest.service && running=true
$running && systemctl stop quickrest.service

# New files beside the old ones, then renamed: a failed copy never leaves half a program.
install -d -m 0755 "$PREFIX/bin" "$PREFIX/libexec"
install -m 0755 "$HERE/quickrest" "$PREFIX/bin/quickrest.new"
install -m 0755 "$HERE/quickrest-engine" "$PREFIX/libexec/quickrest-engine.new"
install -m 0755 "$HERE/first-start" "$PREFIX/libexec/first-start"
mv -f "$PREFIX/bin/quickrest.new" "$PREFIX/bin/quickrest"
mv -f "$PREFIX/libexec/quickrest-engine.new" "$PREFIX/libexec/quickrest-engine"

install -d -m 0755 "$ETC"
[ -f "$ETC/env" ] || install -m 0600 "$HERE/env.example" "$ETC/env"
chmod 0600 "$ETC/env"
install -d -m 0700 /srv/quickrest /srv/quickrest/restore /srv/quickrest/repositories
# The log: root writes, the log readers' group (adm) reads, logrotate archives.
install -d -m 0750 "$LOGS"
getent group adm >/dev/null && chgrp adm "$LOGS"
install -d -m 0755 /etc/logrotate.d
install -m 0644 "$HERE/logrotate" "$LOGROTATE.new"
mv -f "$LOGROTATE.new" "$LOGROTATE"
# The packages' unit, with this layout's paths.
sed -e "s|/usr/bin/quickrest|$PREFIX/bin/quickrest|" \
    -e "s|/usr/libexec/quickrest/quickrest-engine|$PREFIX/libexec/quickrest-engine|" \
    "$HERE/quickrest.service" > "$UNIT.new"
chmod 0644 "$UNIT.new"
mv -f "$UNIT.new" "$UNIT"
systemctl daemon-reload
systemctl enable quickrest.service >/dev/null

if [ "${1:-}" = "--no-start" ]; then
    say "Installed $("$PREFIX/bin/quickrest" --version). Start it with: systemctl start quickrest"
    exit 0
fi
systemctl start quickrest.service
say "Installed $("$PREFIX/bin/quickrest" --version)."
if $first; then
    "$PREFIX/libexec/first-start" || true
else
    say "Updated and started. Logs: journalctl -u quickrest"
fi
