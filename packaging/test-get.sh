#!/bin/sh
# Test packaging/get.sh without a network, root or a release: curl, gh and id are fakes, the
# release is a folder, and its install.sh only leaves a mark.
#
#   packaging/test-get.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
failed=0

# The commands get.sh may use: the real ones it needs, and no gh of this machine.
mkdir -p "$work/bin"
for program in sh tar gzip sha256sum uname mktemp rm sed head grep cat cp; do
    ln -s "$(command -v "$program")" "$work/bin/$program"
done
printf '#!/bin/sh\necho 0\n' > "$work/bin/id"
# curl -fsSL -o FILE URL: the file of that name in the release's folder, or a failure.
cat > "$work/bin/curl" <<'FAKE'
#!/bin/sh
[ -f "$RELEASE/${4##*/}" ] || exit 22
cp "$RELEASE/${4##*/}" "$3"
FAKE
chmod +x "$work/bin/id" "$work/bin/curl"

# A gh that knows "attestation" (GH_KNOWS) or not, with the options of GH_HELP; it writes what
# it is asked, and ends with GH_ENDS.
cat > "$work/gh" <<'FAKE'
#!/bin/sh
[ "$GH_KNOWS" = yes ] || exit 1
[ "$3" = --help ] && echo "$GH_HELP" && exit 0
echo "$@" > "$ASKED"
exit "$GH_ENDS"
FAKE
chmod +x "$work/gh"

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

# Run get.sh, then check: whether it installed (yes or no), and words it must have said.
check() {
    what=$1 installs=$2 words=$3
    said=$(PATH="$work/bin" sh "$here/get.sh" v9.9.9 2>&1) || true
    installed=no
    [ -f "$MARK" ] && installed=yes
    if [ "$installed" = "$installs" ] && printf '%s' "$said" | grep -qF -- "$words"; then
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

RELEASE="$work/release" MARK="$work/installed" ASKED="$work/asked" GH_KNOWS=yes GH_HELP="  --source-ref string" GH_ENDS=0
export RELEASE ASKED GH_KNOWS GH_HELP GH_ENDS

release
check "no gh: installs, and says what was not checked" yes "provenance was not checked"

release
echo "changed" >> "$RELEASE/$name.tar.gz"
check "another file than the checksum's: nothing installed" no "the checksum does not match"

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
check "a release without its provenance file: gh asks GitHub, and its no is a no" no "provenance does not verify"
asked no "--bundle"

exit "$failed"
