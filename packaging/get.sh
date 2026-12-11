#!/bin/sh
# Download a quickrest release, check it, and install or update it with its install.sh.
#
#   curl -fsSLO https://raw.githubusercontent.com/anto294/quickrest/main/packaging/get.sh
#   less get.sh                # read it first
#   sudo sh get.sh             # the latest release
#   sudo sh get.sh v1.2.3      # a given one
#
# The tarball must match SHA256SUMS of the same release. When the GitHub CLI is
# present, its build provenance is checked too (gh attestation verify).
set -eu

REPO=anto294/quickrest

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo sh $0 $*)"
for program in curl tar sha256sum; do
    command -v "$program" >/dev/null 2>&1 || die "$program is needed"
done

case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "no build for $(uname -m): x86_64 and aarch64 only" ;;
esac

version=${1:-}
if [ -z "$version" ]; then
    version=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
        | sed -n 's/^ *"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "$version" ] || die "cannot find the latest release"
fi
case "$version" in
    v[0-9]*) ;;
    *) die "not a release tag: $version" ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
name="quickrest-$version-linux-$arch"
base="https://github.com/$REPO/releases/download/$version"
say "Downloading $name..."
curl -fsSL -o "$work/$name.tar.gz" "$base/$name.tar.gz"
curl -fsSL -o "$work/SHA256SUMS" "$base/SHA256SUMS"
(cd "$work" && grep " $name.tar.gz\$" SHA256SUMS | sha256sum -c --quiet -) \
    || die "the checksum does not match: nothing installed"
if command -v gh >/dev/null 2>&1; then
    gh attestation verify "$work/$name.tar.gz" --repo "$REPO" >/dev/null \
        || die "the build provenance does not verify: nothing installed"
    say "Build provenance verified."
fi
tar -xzf "$work/$name.tar.gz" -C "$work"
"$work/$name/install.sh"
