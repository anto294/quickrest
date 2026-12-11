#!/bin/sh
# After the package is removed. Settings, history and the user are kept; a .deb purge
# (apt purge quickrest) removes them too. Backups in the repositories are never touched.
set -e

[ -d /run/systemd/system ] && systemctl daemon-reload || true
if [ "${1:-}" = "purge" ]; then
    rm -rf /etc/quickrest /var/lib/quickrest
    userdel quickrest 2>/dev/null || true
fi
exit 0
