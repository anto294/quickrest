#!/bin/sh
# After the package is installed or updated (.deb, .rpm, Arch): the gateway's user, the
# folders of env.example, then the service. A first install enables and starts it, and so does
# one after a removal, if the service was on before it; an update restarts it if it was running;
# a service the admin disabled stays disabled, and this says so.
set -e

if ! getent passwd quickrest >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin quickrest
fi
# The settings, where the package does not hold them itself (.deb): written from the
# sample at the first install, and never again.
[ -e /etc/quickrest/env ] || install -D -m 0600 /usr/share/quickrest/env.example /etc/quickrest/env
chmod 0600 /etc/quickrest/env
# Closed to the others when they are made; then the admin's, whose modes an update keeps.
for folder in /srv/quickrest /srv/quickrest/restore /srv/quickrest/repositories; do
    [ -d "$folder" ] || install -d -m 0700 "$folder"
done
# The log: root writes, the log readers' group (adm) reads, logrotate archives.
install -d -m 0750 /var/log/quickrest
getent group adm >/dev/null && chgrp adm /var/log/quickrest

[ -d /run/systemd/system ] || exit 0
systemctl daemon-reload
# The watch for an update asked from the page: it does nothing unless UPDATE_FROM_UI=true. One
# the admin turned off stays off (preinstall.sh).
[ -e /run/quickrest-update.off ] || systemctl enable --now quickrest-update.path >/dev/null 2>&1 || true
rm -f /run/quickrest-update.off
# The folder of the configuration, which the settings may put elsewhere.
data=$(sed -n 's/^[[:space:]]*CONFIG_DIR=//p' /etc/quickrest/env | tail -n 1 | tr -d "\"'" | sed 's/[[:space:]]*$//')
if systemctl is-enabled --quiet quickrest.service 2>/dev/null; then
    systemctl try-restart quickrest.service
elif [ ! -e "${data:-/var/lib/quickrest}/config.json" ]; then
    systemctl enable --now quickrest.service
    /usr/libexec/quickrest/first-start || true
elif [ -e /var/lib/quickrest/.was-enabled ]; then
    systemctl enable --now quickrest.service
    echo "QuickRest is started again, with the settings and the data it had."
else
    echo "The service of QuickRest is off: no backup runs until you start it, with"
    echo "    systemctl enable --now quickrest"
fi
rm -f /var/lib/quickrest/.was-enabled
exit 0
