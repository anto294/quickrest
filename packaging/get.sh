#!/bin/sh
# Download a QuickRest release, check it, and install or update it with its install.sh.
#
#   curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
#   less get.sh                # read it first
#   sudo sh get.sh             # the latest release
#   sudo sh get.sh v1.2.3      # a given one: an older one, or the same again
#
# The tarball must match SHA256SUMS of the same release: it arrived whole. Where a recent
# GitHub CLI (gh; no login needed) is installed, the release's signed build provenance is
# checked too: the project's own workflow built this file from this tag. Without it the
# script says that this was not checked.
set -eu

REPO=anto294/quickrest
GUIDE=https://docs.drsprojects.app/quickrest/

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# curl over HTTPS only, redirects included, that tries again when the network fails.
fetch() { curl --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 20 --retry 3 -fL "$@"; }

# Make the work folder, $work, where programs may run: a hardened machine has a /tmp that
# refuses them, and on many /tmp is memory.
work=""
make_work() {
    for folder in ${TMPDIR:+"$TMPDIR"} /var/tmp /tmp /root; do
        work=$(mktemp -d "$folder/quickrest.XXXXXX" 2>/dev/null) || continue
        printf '#!/bin/sh\n' > "$work/try"
        chmod 0700 "$work/try"
        if "$work/try" 2>/dev/null; then return 0; fi
        rm -rf "$work"
    done
    work=""
    die "no folder for temporary files where programs may run: name one, sudo TMPDIR=/folder sh get.sh"
}

# The whole script is read before any of it runs: a copy cut short does nothing.
main() {
    case "${1:-}" in
        -h | --help)
            say "sudo sh get.sh [VERSION]: install QuickRest, or update it, to the latest release or to VERSION (v1.2.3)"
            exit 0
            ;;
    esac
    [ "$#" -le 1 ] || die "one version at most"
    [ "$(id -u)" -eq 0 ] || die "run as root: sudo sh get.sh $*"
    for program in curl tar gzip sha256sum; do
        command -v "$program" >/dev/null 2>&1 || die "$program is needed"
    done
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) die "no build for $(uname -m): x86_64 and aarch64 only" ;;
    esac
    # What install.sh would refuse, said before the download.
    [ -d /run/systemd/system ] || die "systemd is needed, and running. In a container use the image: $GUIDE"
    [ ! -e /usr/bin/quickrest ] \
        || die "QuickRest is installed as a package: update it with the package manager, or see \"From a package to the script\" in $GUIDE"

    version=${1:-}
    if [ -z "$version" ]; then
        # The address the latest release's page leads to ends with its tag.
        latest=$(fetch -sSI -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest") \
            || die "cannot ask GitHub for the latest release: is the network up?"
        version=${latest##*/}
    fi
    version="v${version#v}"
    printf '%s\n' "$version" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?' || die "not a release: $version"
    # An update restarts the service, and stops the backup that runs: not for nothing.
    if [ -z "${1:-}" ] && [ "$(/opt/quickrest/bin/quickrest --version 2>/dev/null)" = "quickrest ${version#v}" ]; then
        say "QuickRest ${version#v} is the latest release and is already installed: nothing to do."
        say "To install it again: sudo sh get.sh $version"
        exit 0
    fi

    trap 'rm -rf "$work"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    make_work
    name="quickrest-$version-linux-$arch"
    base="https://github.com/$REPO/releases/download/$version"
    say "Downloading $name..."
    fetch -sS -o "$work/SHA256SUMS" "$base/SHA256SUMS" \
        || die "cannot download the release $version: does it exist? Nothing changed"
    # The large file shows how far it is, for who looks at a terminal.
    if [ -t 2 ]; then how=--progress-bar; else how=-sS; fi
    fetch "$how" -o "$work/$name.tar.gz" "$base/$name.tar.gz" || die "the download failed: nothing changed"
    (cd "$work" && grep " $name.tar.gz\$" SHA256SUMS | sha256sum -c --quiet -) \
        || die "the checksum does not match: nothing installed"
    if command -v gh >/dev/null 2>&1 && gh attestation verify --help 2>/dev/null | grep -q -- --source-ref; then
        # The provenance is a file of the release (0.3.1 and later), so gh needs no login.
        # Without that file gh asks GitHub for it, which needs a login: a release that has none,
        # or lost it, is never taken as checked.
        provenance="$work/quickrest-$version.intoto.jsonl"
        set -- --repo "$REPO" --source-ref "refs/tags/$version" \
            --signer-workflow "$REPO/.github/workflows/release.yml"
        if fetch -sS -o "$provenance" "$base/quickrest-$version.intoto.jsonl" 2>/dev/null; then
            set -- "$@" --bundle "$provenance"
        elif ! gh auth token >/dev/null 2>&1; then
            die "no provenance file came with $version (releases before 0.3.1 have none), and gh can ask GitHub for it only with a login: nothing installed. Log in with \"sudo gh auth login\" and try again, or take a later release"
        fi
        gh attestation verify "$work/$name.tar.gz" "$@" >/dev/null \
            || die "the build provenance does not verify: nothing installed"
        say "Checksum and signed build provenance verified."
    else
        say "Checksum verified. The signed build provenance was not checked: that needs a recent GitHub CLI (gh)."
    fi
    tar --no-same-owner -xzf "$work/$name.tar.gz" -C "$work"
    "$work/$name/install.sh"
}

main "$@"
