#!/bin/sh
# Test packaging/get.sh without a network, root or a release: curl, gh and id are fakes, the
# release is a folder, and its install.sh only leaves a mark. The script is run from a copy
# whose paths of the machine (/opt/quickrest, /usr/bin/quickrest, systemd's) are in a folder.
#
#   packaging/test-get.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
failed=0

# The commands get.sh may use: the real ones it needs, and no gh of this machine.
mkdir -p "$work/bin"
for program in sh tar gzip sha256sum uname mktemp rm sed grep cat cp chmod sleep; do
    ln -s "$(command -v "$program")" "$work/bin/$program"
done
printf '#!/bin/sh\necho 0\n' > "$work/bin/id"
# curl ... -o FILE ... URL: the file of that name in the release's folder, or a failure. Asked
# where the latest release's page leads, it says v9.9.9. It refuses to be run without the
# options that keep it on HTTPS.
cat > "$work/bin/curl" <<'FAKE'
#!/bin/sh
case "$*" in *"--proto =https --proto-redir =https"*) ;; *) echo "curl: not HTTPS only" >&2; exit 1 ;; esac
file="" url=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) file=$2; shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
[ "${OFFLINE:-no}" = no ] || { echo "curl: (6) Could not resolve host" >&2; exit 6; }
case "$url" in */releases/latest) printf '%s' "${url%latest}tag/v9.9.9"; exit 0 ;; esac
case "$url" in */releases/download/v9.9.9/*) ;; *) exit 22 ;; esac
[ -f "$RELEASE/${url##*/}" ] || exit 22
[ "${SLOW:-no}" = no ] || sleep 5
cp "$RELEASE/${url##*/}" "$file"
FAKE
chmod +x "$work/bin/id" "$work/bin/curl"

# A gh that knows "attestation" (GH_KNOWS) or not, with the options of GH_HELP, and a login
# (GH_LOGIN) or none; it writes what it is asked, and ends with GH_ENDS.
cat > "$work/gh" <<'FAKE'
#!/bin/sh
[ "$GH_KNOWS" = yes ] || exit 1
if [ "$1" = auth ]; then [ "$GH_LOGIN" = yes ]; exit; fi
[ "$3" = --help ] && echo "$GH_HELP" && exit 0
echo "$@" > "$ASKED"
exit "$GH_ENDS"
FAKE
chmod +x "$work/gh"

# The machine: systemd runs, QuickRest is not installed.
host="$work/host"
there="$host/opt/quickrest/bin/quickrest"
mkdir -p "$host/run/systemd/system" "$host/usr/bin" "$host/opt/quickrest/bin" "$work/temporary"
sed -e "s|/opt/quickrest/bin|$host/opt/quickrest/bin|" -e "s|/run/systemd/system|$host/run/systemd/system|" \
    -e "s|/usr/bin/quickrest|$host/usr/bin/quickrest|" "$here/get.sh" > "$work/get.sh"

# Make a release v9.9.9 for this machine in $RELEASE.
release() {
    rm -rf "$RELEASE" "$MARK" "$ASKED"
    mkdir -p "$RELEASE"
    case "$(uname -m)" in aarch64 | arm64) arch=aarch64 ;; *) arch=x86_64 ;; esac
    name="quickrest-v9.9.9-linux-$arch"
    mkdir -p "$work/tree/$name"
    printf '#!/bin/sh\necho done > "%s"\n' "$MARK" > "$work/tree/$name/install.sh"
    chmod +x "$work/tree/$name/install.sh"
    tar -czf "$RELEASE/$name.tar.gz" -C "$work/tree" "$name"
    (cd "$RELEASE" && sha256sum "$name.tar.gz" > SHA256SUMS)
    echo '{}' > "$RELEASE/quickrest-v9.9.9.intoto.jsonl"
}

# Run get.sh, for v9.9.9 or as the words after say ("latest": with no version), then check:
# whether it installed (yes or no), words it must have said, and that it left no file.
check() {
    what=$1 installs=$2 words=$3
    shift 3
    [ "$#" -gt 0 ] || set -- v9.9.9
    [ "$1" != latest ] || shift
    said=$(PATH="$work/bin" TMPDIR="$work/temporary" sh "$work/get.sh" "$@" 2>&1) || true
    installed=no
    [ -f "$MARK" ] && installed=yes
    if [ "$installed" = "$installs" ] && printf '%s' "$said" | grep -qF -- "$words" \
        && [ -z "$(ls -A "$work/temporary")" ]; then
        echo "ok: $what"
    else
        echo "FAILED: $what (installed: $installed)"
        printf '%s\n' "$said" | sed 's/^/    /'
        failed=1
    fi
}

# Check that gh was asked with these words, or (no) without them.
asked() {
    if { grep -qF -- "$2" "$ASKED" && [ "$1" = yes ]; } || { ! grep -qF -- "$2" "$ASKED" && [ "$1" = no ]; }; then
        echo "ok:   gh asked with $2: $1"
    else
        echo "FAILED: gh was asked: $(cat "$ASKED")"
        failed=1
    fi
}

RELEASE="$work/release" MARK="$work/installed" ASKED="$work/asked" GH_KNOWS=yes GH_HELP="  --source-ref string" GH_LOGIN=no GH_ENDS=0
export RELEASE ASKED GH_KNOWS GH_HELP GH_LOGIN GH_ENDS

release
check "no gh: installs, and says what was not checked" yes "provenance was not checked"

release
echo "changed" >> "$RELEASE/$name.tar.gz"
check "another file than the checksum's: nothing installed" no "the checksum does not match"

release
check "no version named: the latest" yes "Downloading quickrest-v9.9.9" latest

release
check "a version without its v" yes "Downloading quickrest-v9.9.9" 9.9.9

release
check "a name that is not a version: nothing is asked" no "not a release" "v9/../../x"

release
check "a release that does not exist: says so" no "does it exist" v9.9.8

release
OFFLINE=yes
export OFFLINE
check "no network: says so" no "is the network up" latest
OFFLINE=no

release
printf '#!/bin/sh\necho "quickrest 9.9.9"\n' > "$there"
chmod +x "$there"
check "the latest is already there: the service is not restarted for nothing" no "nothing to do" latest
check "...but it is installed again when named" yes "Checksum verified" v9.9.9
release
printf '#!/bin/sh\necho "quickrest 9.9.8"\n' > "$there"
check "an older one is there: updates" yes "Checksum verified" latest
rm -f "$there"

# What install.sh would refuse is said before the download, and the machine is put back.
before_download() {
    check "$1" no "$2"
    case "$said" in *Downloading*) echo "FAILED: it downloaded first"; failed=1 ;; esac
}
release
touch "$host/usr/bin/quickrest"
before_download "a package is there: says so before any download" "installed as a package"
mv "$host/usr/bin/quickrest" "$work/package"
mv "$host/run/systemd/system" "$work/systemd"
before_download "no systemd: says so before any download" "systemd is needed"
mv "$work/systemd" "$host/run/systemd/system"

# A copy of the script cut short at any line does nothing: what "curl | sh" would run when the
# connection falls.
release
lines=$(wc -l < "$work/get.sh") cut=1 ran=""
while [ "$cut" -lt "$lines" ]; do
    mkdir -p "$work/cuts/$cut"
    sed "${cut}q" "$work/get.sh" > "$work/cut.sh"
    PATH="$work/bin" TMPDIR="$work/cuts/$cut" sh "$work/cut.sh" v9.9.9 >/dev/null 2>&1 || true
    if [ -f "$MARK" ] || [ -n "$(ls -A "$work/cuts/$cut")" ]; then
        ran="$ran $cut"
        rm -f "$MARK"
    fi
    cut=$((cut + 1))
done
if [ -z "$ran" ]; then
    echo "ok: a script cut short does nothing"
else
    echo "FAILED: cut at these lines it did something:$ran"
    failed=1
fi

# Stopped halfway, it installs nothing and cleans up after itself.
release
SLOW=yes PATH="$work/bin" TMPDIR="$work/temporary" "$(command -v sh)" "$work/get.sh" v9.9.9 >/dev/null 2>&1 &
pid=$!
sleep 1
kill -TERM "$pid"
wait "$pid" || true
if [ ! -f "$MARK" ] && [ -z "$(ls -A "$work/temporary")" ]; then
    echo "ok: stopped halfway, it leaves nothing"
else
    echo "FAILED: stopped halfway, it went on or left files"
    failed=1
fi

ln -s "$work/gh" "$work/bin/gh"
release
GH_KNOWS=no
check "a gh too old to check: installs, and says so" yes "provenance was not checked"

release
GH_KNOWS=yes GH_HELP="  --repo string"
check "a gh that cannot be told the tag: installs, and says so" yes "provenance was not checked"

release
GH_HELP="  --source-ref string"
check "gh agrees: installs" yes "signed build provenance verified"
asked yes "--bundle"
asked yes "--source-ref refs/tags/v9.9.9"
asked yes "--signer-workflow anto294/quickrest/.github/workflows/release.yml"

release
GH_ENDS=1
check "gh refuses: nothing installed" no "provenance does not verify"

release
rm "$RELEASE/quickrest-v9.9.9.intoto.jsonl"
check "a release without its provenance file, gh with no login: nothing installed, and says what to do" no "sudo gh auth login"
if [ ! -f "$ASKED" ]; then
    echo "ok:   gh is not asked what it cannot answer"
else
    echo "FAILED: gh was asked without a login: $(cat "$ASKED")"
    failed=1
fi

release
rm "$RELEASE/quickrest-v9.9.9.intoto.jsonl"
GH_LOGIN=yes
check "a release without its provenance file: gh asks GitHub, and its no is a no" no "provenance does not verify"
asked no "--bundle"

release
rm "$RELEASE/quickrest-v9.9.9.intoto.jsonl"
GH_ENDS=0
check "...and its yes is a yes" yes "signed build provenance verified"
asked no "--bundle"

exit "$failed"
