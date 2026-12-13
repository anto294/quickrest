#!/bin/sh
# After the package is installed or updated (.deb, .rpm, Arch): the gateway's user, the
# folders of env.example, then the service. A first install enables and starts it; an
# update restarts it if it was running; a service the admin disabled stays disabled.
set -e

if ! getent passwd quickrest >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin quickrest
fi
# The settings, where the package does not hold them itself (.deb): written from the
# sample at the first install, and never again.
[ -e /etc/quickrest/env ] || install -D -m 0600 /usr/share/quickrest/env.example /etc/quickrest/env
chmod 0600 /etc/quickrest/env
install -d -m 0700 /srv/quickrest /srv/quickrest/restore /srv/quickrest/repositories
# The log: root writes, the log readers' group (adm) reads, logrotate archives.
install -d -m 0750 /var/log/quickrest
getent group adm >/dev/null && chgrp adm /var/log/quickrest

[ -d /run/systemd/system ] || exit 0
systemctl daemon-reload
# The watch for an update asked from the page: it does nothing unless UPDATE_FROM_UI=true.
systemctl enable --now quickrest-update.path >/dev/null 2>&1 || true
if systemctl is-enabled --quiet quickrest.service 2>/dev/null; then
    systemctl try-restart quickrest.service
elif [ ! -e /var/lib/quickrest/config.json ]; then
    systemctl enable --now quickrest.service
    /usr/libexec/quickrest/first-start || true
fi
exit 0
