#!/bin/sh
# Before the package is removed: stop and disable the service, unless this is an update
# (.deb "upgrade"; .rpm the count of versions left, 1 or more). Arch passes the version,
# never a bare number, and calls this on removal only.
set -e

case "${1:-}" in
    upgrade | failed-upgrade) exit 0 ;;
    "" | *[!0-9]*) ;;
    *) [ "$1" -ge 1 ] && exit 0 ;;
esac
if [ -d /run/systemd/system ]; then
    systemctl disable --now quickrest.service 2>/dev/null || true
    systemctl disable --now quickrest-update.path 2>/dev/null || true
fi
exit 0
