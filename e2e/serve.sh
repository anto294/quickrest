#!/bin/sh
# Start a quickrest of its own for the end-to-end tests: an empty state under E2E_ROOT, a
# folder with a file to back up (where a restore may also write over files), a folder for
# the repositories and one to restore into.
# The account is a test one, set for this run only.
set -eu
root="${E2E_ROOT:?}"
rm -rf "$root"
mkdir -p "$root/config" "$root/data/docs" "$root/repos" "$root/restore"
printf 'hello from the end-to-end test\n' > "$root/data/docs/note.txt"
exec env \
  CONFIG_DIR="$root/config" \
  BACKUP_ROOTS="$root/data" \
  RESTORE_ROOTS="$root/restore" \
  RESTORE_INPLACE_ROOTS="$root/data" \
  REPO_ROOTS="$root/repos" \
  ENABLE_TLS=false \
  WEBUI_PORT="${E2E_PORT:?}" \
  WEBUI_HOSTS=localhost \
  WEBUI_USERNAME=e2e \
  WEBUI_PASSWORD=e2e-password-123 \
  UPDATE_CHECK=false \
  ENGINE_BIN="${ENGINE_BIN:?}" \
  "${QUICKREST_BIN:?}"
