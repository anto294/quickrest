#!/bin/sh
# Before the package is removed: stop and disable the service, unless this is an update
# (.deb "upgrade"; .rpm the count of versions left, 1 or more). Arch passes the version,
# never a bare number, and calls this on removal only. Whether the service was on is noted
# with the data, for a later install to start it again.
set -e

case "${1:-}" in
    upgrade | failed-upgrade) exit 0 ;;
    "" | *[!0-9]*) ;;
    *) [ "$1" -ge 1 ] && exit 0 ;;
esac
if [ -d /run/systemd/system ]; then
    if [ -d /var/lib/quickrest ] && systemctl is-enabled --quiet quickrest.service 2>/dev/null; then
        : > /var/lib/quickrest/.was-enabled
    fi
    systemctl disable --now quickrest.service 2>/dev/null || true
    systemctl disable --now quickrest-update.path 2>/dev/null || true
fi
exit 0
