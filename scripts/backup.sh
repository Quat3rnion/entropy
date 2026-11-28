#!/usr/bin/env bash
# Back up all recoverable harness state. Nothing is deleted.
set -euo pipefail

STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"
DEST="${1:-/arboretum/entropy-backup}"
STAMP="$(date +%Y%m%dT%H%M%S)"
TARGET="$DEST/$STAMP"

mkdir -p "$TARGET"
echo "backing up $STATE to $TARGET"
if [ -d "$STATE" ]; then
  cp -a "$STATE/." "$TARGET/state/" 2>/dev/null || { mkdir -p "$TARGET/state"; cp -a "$STATE/." "$TARGET/state/"; }
fi
if [ -d /var/log/entropy ]; then
  mkdir -p "$TARGET/logs"
  cp -a /var/log/entropy/. "$TARGET/logs/"
fi
if [ -d "$STATE/git-objects" ]; then
  mkdir -p "$TARGET/git-objects"
  cp -a "$STATE/git-objects/." "$TARGET/git-objects/"
fi
if [ -d "$STATE/contracts" ]; then
  mkdir -p "$TARGET/contracts"
  cp -a "$STATE/contracts/." "$TARGET/contracts/"
fi
if [ -d "$STATE/skills" ]; then
  mkdir -p "$TARGET/skills"
  cp -a "$STATE/skills/." "$TARGET/skills/"
fi
echo "$TARGET" > "$DEST/latest"
echo "backup ready: $TARGET"
