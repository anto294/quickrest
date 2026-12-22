#!/bin/sh
# Test packaging/install.sh and first-start on a machine with systemd, as root: install, update,
# what must not change and what must be refused. The programs are stand-ins (shell scripts), the
# unit, its sandbox and the user are the real ones.
#
#   sudo packaging/test-install.sh
#
# It removes QuickRest at the end, settings and data included: for a machine meant for tests (a
# CI runner, a container with systemd). Where QuickRest is already there it refuses to start.
# shellcheck disable=SC2317  # the small functions are called by check, as its arguments
set -eu

here=$(cd "$(dirname "$0")" && pwd)
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
for path in /opt/quickrest /usr/bin/quickrest /etc/quickrest /var/lib/quickrest /srv/quickrest; do
    [ ! -e "$path" ] || { echo "$path is there: this test is for a machine without QuickRest" >&2; exit 1; }
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failed=0
said=""

# Make an extracted release in $work/VERSION, whose program runs (good), ends at once (bad), is
# not even a program of this machine (alien) or takes a while to say its version (slow).
release() {
    tree="$work/$1"
    rm -rf "$tree"
    mkdir -p "$tree"
    for file in install.sh first-start env.example quickrest.service logrotate; do
        cp "$here/$file" "$tree/$file"
    done
    case "$2" in
        good) run="sleep 1; echo 'FIRST SETUP: enter this setup code: code-of-$1'; exec sleep infinity" ;;
        bad) run='exit 1' ;;
        alien) run='' ;;
        slow) run='' ;;
    esac
    cat > "$tree/quickrest" <<PROGRAM
#!/bin/sh
[ $2 != slow ] || sleep 3
[ "\${1:-}" != --version ] || { echo "quickrest $1"; exit 0; }
$run
PROGRAM
    [ "$2" != alien ] || printf '\177ELFnot for this machine' > "$tree/quickrest"
    printf '#!/bin/sh\n' > "$tree/quickrest-engine"
    mkdir "$tree/licenses"
    echo "the license of QuickRest $1" > "$tree/LICENSE"
    echo "those of its parts" > "$tree/licenses/crates.txt"
    chmod 0755 "$tree/quickrest" "$tree/quickrest-engine" "$tree/install.sh" "$tree/first-start"
}

# Run install.sh of a release: ends says how it must end (ok or refused).
install_it() {
    ends=$1 version=$2
    shift 2
    got=ok
    said=$("$work/$version/install.sh" "$@" 2>&1) || got=refused
    [ "$got" = "$ends" ] || { echo "FAILED: install.sh of $version ended $got"; printf '%s\n' "$said" | sed 's/^/    /'; failed=1; }
}

# Say whether the command after the words succeeds.
check() {
    what=$1
    shift
    if "$@" >/dev/null 2>&1; then
        echo "ok: $what"
    else
        echo "FAILED: $what"
        printf '%s\n' "$said" | sed 's/^/    /'
        failed=1
    fi
}
not() { ! "$@"; }
says() { printf '%s' "$said" | grep -qF -- "$1"; }
active() { systemctl is-active --quiet quickrest.service; }
enabled() { systemctl is-enabled --quiet quickrest.service; }
version_is() { [ "$(/opt/quickrest/bin/quickrest --version)" = "quickrest $1" ]; }
# The process of the service: the same one means it was not restarted.
process() { systemctl show -p MainPID --value quickrest.service; }
mode_is() { [ "$(stat -c %a "$2")" = "$1" ]; }

release 1.0.0 good
release 1.1.0 good
release 1.2.0 bad
release 1.3.0 alien

# A root whose new files are closed to the others, as on a hardened machine: the gateway's user
# must reach the program all the same.
umask 077
install_it ok 1.0.0
umask 022
check "a first install runs, and starts at boot" active
check "...enabled" enabled
check "...says the address" says ":28470"
check "...and the setup code" says "code-of-1.0.0"
check "the program is open to the gateway's user" mode_is 755 /opt/quickrest
check "...its folder too" mode_is 755 /opt/quickrest/bin
check "the settings are root's alone" mode_is 600 /etc/quickrest/env
check "the command is in the PATH" test "$(/usr/local/bin/quickrest --version 2>/dev/null)" = "quickrest 1.0.0"
check "what removes it stays on the machine" test -x /opt/quickrest/libexec/install.sh
check "the licenses are there, for everyone to read" mode_is 644 /opt/quickrest/licenses/crates.txt

# The address is said on a machine without the command hostname too (Arch, Fedora).
mkdir "$work/bare"
for program in sh sed tail tr sleep journalctl systemctl ip cat; do
    ! command -v "$program" >/dev/null || ln -s "$(command -v "$program")" "$work/bare/$program"
done
said=$(PATH="$work/bare" /bin/sh "$here/first-start" 2>&1) || true
check "the address has the machine's name without the command hostname" says "https://$(cat /proc/sys/kernel/hostname):28470"

echo '# edited here' >> /etc/quickrest/env
echo '{}' > /var/lib/quickrest/config.json
check "the folder of what is restored is root's alone" mode_is 700 /srv/quickrest/restore
chmod 2775 /srv/quickrest/restore
rmdir /srv/quickrest/repositories
install_it ok 1.1.0
check "an update runs the new version" version_is 1.1.0
check "...started" active
check "...and says from which to which" says "1.0.0"
check "an update keeps the settings" grep -q '^# edited here$' /etc/quickrest/env
check "...and the mode the admin gave a folder" mode_is 2775 /srv/quickrest/restore
check "...and makes again one that is gone, closed" mode_is 700 /srv/quickrest/repositories

# A copy that fails halfway (a full disk) leaves the old version, running.
mkdir "$work/full"
cat > "$work/full/install" <<FAKE
#!/bin/sh
case "\$*" in *quickrest-engine*) echo "install: No space left on device" >&2; exit 1 ;; esac
exec $(command -v install) "\$@"
FAKE
chmod +x "$work/full/install"
release 1.1.1 good
before=$(process)
said=$(PATH="$work/full:$PATH" "$work/1.1.1/install.sh" 2>&1) && echo "FAILED: a failed copy ended well" && failed=1
check "a failed copy leaves the service running" active
check "...the same process" test "$(process)" = "$before"
check "...the old version" version_is 1.1.0
check "...and no half file" test -z "$(find /opt/quickrest -name '*.new')"

install_it refused 1.3.0
check "a program that does not run here is refused" says "does not run on this machine"
check "...and the old version still runs" active
check "......the same" version_is 1.1.0

# Stopped halfway, while the new program says its version: as with Ctrl+C.
release 1.4.0 slow
"$work/1.4.0/install.sh" >/dev/null 2>&1 &
installing=$!
sleep 1
check "a new program is put beside the old one" test -e /opt/quickrest/bin/quickrest.new
kill -TERM "$installing"
wait "$installing" || true
check "an install stopped halfway leaves nothing beside the old version" test -z "$(find /opt/quickrest -name '*.new')"
check "...which still runs" active
check "......the same" version_is 1.1.0

install_it refused 1.2.0
check "a version that does not stay up is not called installed" says "does not stay up"
check "...with the version to go back to" says "get.sh v1.1.0"
install_it ok 1.1.0
check "going back works" active

# What the admin turned off stays off.
systemctl disable --now quickrest.service 2>/dev/null
install_it ok 1.0.0
check "an update does not start a service that was turned off" not active
check "...nor at boot" not enabled
check "...and says so" says "systemctl enable --now quickrest"
systemctl enable --now quickrest.service 2>/dev/null

install_it ok 1.1.0 --no-start
check "--no-start does not start" not active
check "...and keeps it enabled" enabled

# A command of that name which is not ours is left alone.
rm -f /usr/local/bin/quickrest
echo mine > /usr/local/bin/quickrest
install_it ok 1.1.0
check "a file of another at /usr/local/bin/quickrest is left alone" grep -qx mine /usr/local/bin/quickrest
rm /usr/local/bin/quickrest
install_it ok 1.1.0

# Two options are a question, not an order: one of them would be left undone without a word.
before=$(process)
for options in "--uninstall --purge" "--purge --uninstall" "--no-start --uninstall"; do
    # shellcheck disable=SC2086  # two words on purpose
    install_it refused 1.1.0 $options
    check "$options is refused" says "one option at a time"
done
check "...saying which one removes the data" says "--purge"
check "...the service still runs, the same process" test "$(process)" = "$before"
check "...with the program and the settings" test -x /opt/quickrest/bin/quickrest -a -f /etc/quickrest/env

if [ -x /opt/quickrest/libexec/install.sh ]; then remove=/opt/quickrest/libexec/install.sh; else remove="$work/1.1.0/install.sh"; fi
said=$("$remove" --uninstall 2>&1) || true
check "--uninstall removes the program" not test -e /opt/quickrest
check "...and the command" not test -L /usr/local/bin/quickrest
check "...keeps the settings" test -f /etc/quickrest/env
check "...and the data" test -f /var/lib/quickrest/config.json
check "...and notes that the service was on, for a package" test -f /var/lib/quickrest/.was-enabled
install_it ok 1.1.0
check "an install after it starts again" active
check "...and the note is gone" not test -e /var/lib/quickrest/.was-enabled
rm /var/lib/quickrest/config.json
release 1.1.1 good
install_it ok 1.1.1
check "a first start after another says its own setup code" says "code-of-1.1.1"
said=$("$work/1.1.0/install.sh" --purge 2>&1) || true
check "--purge removes settings, data and the user" not test -e /etc/quickrest -o -e /var/lib/quickrest
check "...the user" not getent passwd quickrest
# What was restored and the repositories stay; here they are empty, and go with the test, so
# that the next one on this machine finds what a new install makes.
check "...and keeps what was restored and the repositories" \
    rmdir /srv/quickrest/restore /srv/quickrest/repositories /srv/quickrest

# Without systemd running (a plain container, WSL without it) nothing is touched.
sed "s|/run/systemd/system|$work/no-systemd|" "$here/install.sh" > "$work/1.1.0/install.sh"
install_it refused 1.1.0
check "without systemd it says so" says "systemd is needed"
check "...and installs nothing" not test -e /opt/quickrest

exit "$failed"
