#!/bin/sh
# Before the files of the package are written (.deb, .rpm, Arch): note whether the admin turned
# off the watch for updates asked from the page, since the postinstall would turn it on. It is
# off here only where it was already installed: a first install, and one after a removal, find
# no unit. The note is for this installation alone, in a folder that a restart empties.
set -e

rm -f /run/quickrest-update.off
if [ -d /run/systemd/system ] && [ -e /usr/lib/systemd/system/quickrest-update.path ] \
    && ! systemctl is-enabled --quiet quickrest-update.path 2>/dev/null; then
    : > /run/quickrest-update.off
fi
exit 0
