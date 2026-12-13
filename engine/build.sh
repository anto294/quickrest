#!/usr/bin/env bash
# Build the quickrest engine: restic with rclone built in, from pinned sources.
#
#   engine/build.sh          build target/engine/quickrest-engine from engine/versions,
#                            engine/go.mod and engine/go.sum (nothing else is fetched
#                            unless its hash is pinned there)
#   engine/build.sh update   remake engine/go.mod and engine/go.sum after a change of
#                            engine/versions (then review and commit them)
#
# The restic source archive is checked against RESTIC_SHA256; every Go module against
# go.sum and the Go checksum database. The build is reproducible: no paths, no build id,
# no version control stamp, no cgo, the pinned Go toolchain.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
out="$root/target/engine"
# shellcheck source=versions
source "$here/versions"

export GOTOOLCHAIN="go$GO_VERSION"
export CGO_ENABLED=0
export GOFLAGS="-modcacherw"
unset GOPROXY GONOSUMDB GONOSUMCHECK GOPRIVATE GOINSECURE GOSUMDB

# ---------------------------
#   fetch_restic
# ---------------------------
# Download restic's source archive once, check its hash, unpack it fresh into $out/src.
fetch_restic() {
    local archive="$out/restic-$RESTIC_VERSION.tar.gz"
    mkdir -p "$out"
    if [[ ! -f "$archive" ]]; then
        curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
            --output "$archive.part" \
            "https://github.com/restic/restic/archive/refs/tags/v$RESTIC_VERSION.tar.gz"
        mv "$archive.part" "$archive"
    fi
    echo "$RESTIC_SHA256  $archive" | sha256sum --check --quiet
    rm -rf "$out/src"
    mkdir -p "$out/src"
    tar --extract --gzip --file "$archive" --directory "$out/src" --strip-components 1
    cp "$here/quickrest.go" "$out/src/cmd/restic/zz_quickrest.go"
}

# ---------------------------
#   update
# ---------------------------
# Add rclone to restic's module and keep the resulting go.mod and go.sum.
update() {
    fetch_restic
    (cd "$out/src" && go get "github.com/rclone/rclone@v$RCLONE_VERSION" && go mod tidy)
    cp "$out/src/go.mod" "$out/src/go.sum" "$here/"
    echo "engine/go.mod and engine/go.sum updated: review and commit them"
}

# ---------------------------
#   build
# ---------------------------
# Build the engine with the pinned modules only, and collect the licenses next to it.
build() {
    fetch_restic
    cp "$here/go.mod" "$here/go.sum" "$out/src/"
    # -buildvcs=false: the sources sit inside QuickRest's own git checkout, whose commit Go
    # would otherwise stamp in the binary, so the engine would change with every commit.
    (cd "$out/src" && go build -trimpath -mod=readonly -buildvcs=false \
        -ldflags "-s -w -buildid= -X github.com/rclone/rclone/fs.VersionSuffix=" \
        -o "$out/quickrest-engine" ./cmd/restic)
    # Its mode and its folder's are set, not left to the umask: the core refuses an engine
    # that others may write, or that sits in a folder others may write.
    chmod 0755 "$out" "$out/quickrest-engine"
    mkdir -p "$out/licenses"
    install -m 0644 "$out/src/LICENSE" "$out/licenses/restic.txt"
    install -m 0644 "$(cd "$out/src" && go list -m -f '{{.Dir}}' github.com/rclone/rclone)/COPYING" "$out/licenses/rclone.txt"
    (cd "$out" && sha256sum quickrest-engine)
}

case "${1:-build}" in
    build) build ;;
    update) update ;;
    *) echo "usage: $0 [build|update]" >&2; exit 2 ;;
esac
