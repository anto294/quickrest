#!/bin/sh
# Makes an image for containers out of the shell and the sleep of this machine, with the libraries they need: for the
# test with a real daemon (real_daemon in src/containers/still.rs). Nothing is downloaded.
#
# usage: tests/shell-image.sh docker|podman NAME
set -eu
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/bin"
for name in sh sleep; do
  program=$(readlink -f "$(command -v "$name")")
  cp "$program" "$root/bin/$name"
  ldd "$program" | grep -o '/[^ )]*' | while read -r library; do
    mkdir -p "$root$(dirname "$library")"
    cp -L "$library" "$root$library"
  done
done
tar -C "$root" -c . | "$1" import - "$2"
