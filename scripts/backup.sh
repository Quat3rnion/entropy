#!/usr/bin/env bash
# Back up all recoverable harness state. Nothing is deleted.
set -euo pipefail

STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"
LOGS="${ENTROPY_LOG_DIR:-/var/log/entropy}"
DEST="${1:-/arboretum/entropy-backup}"
SCRIPTS="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${PREFIX:-/opt/entropy}"

if [ -e "$STATE/surreal-initialized" ] || [ -d "$STATE/surreal" ]; then
  echo "This script backs up SQLite installations only. See docs/install.md for SurrealDB backup." >&2
  exit 1
fi

for command in sqlite3 python3; do
  command -v "$command" >/dev/null || { echo "Backup requires the $command command." >&2; exit 1; }
done

# An older server ignores --version. Do not let it open the live state or listen.
BIN="${ENTROPY_BIN:-$PREFIX/bin/entropy-server}"
if [ ! -x "$BIN" ]; then
  BIN="$(command -v entropy-server || printf '%s' "$SCRIPTS/../target/release/entropy-server")"
fi
version=
if [ -x "$BIN" ]; then
  version="$(ENTROPY_STATE_DIR=/dev/null/entropy-version ENTROPY_LISTEN=127.0.0.1:0 \
    timeout 3 "$BIN" --version 2>/dev/null)" || version=
fi
if [ -z "$version" ]; then
  if [ "$BIN" = "$PREFIX/bin/entropy-server" ] && [ -s "$PREFIX/VERSION" ]; then
    version="$(cat "$PREFIX/VERSION")"
  else
    version="$(git -C "$PREFIX" describe --always --dirty 2>/dev/null ||
      git -C "$SCRIPTS" describe --always --dirty 2>/dev/null || printf 'unknown')"
  fi
fi

umask 077
python3 "$SCRIPTS/backup-state.py" create "$STATE" "$LOGS" "$DEST" "$version"
