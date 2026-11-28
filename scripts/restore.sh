#!/usr/bin/env bash
# Restore harness state on a fresh instance. Stop the controller first.
set -euo pipefail

SOURCE="${1:-/arboretum/entropy-backup/latest}"
STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"

if [ -f "$SOURCE" ]; then
  SOURCE="$(cat "$SOURCE")"
fi
if [ ! -d "$SOURCE" ]; then
  echo "no backup at $SOURCE" >&2
  exit 1
fi

echo "restoring $SOURCE into $STATE"
mkdir -p "$STATE"
if [ -d "$SOURCE/state" ]; then
  cp -a "$SOURCE/state/." "$STATE/"
fi
for part in git-objects contracts skills; do
  if [ -d "$SOURCE/$part" ]; then
    mkdir -p "$STATE/$part"
    cp -a "$SOURCE/$part/." "$STATE/$part/"
  fi
done
if [ -d "$SOURCE/logs" ]; then
  mkdir -p /var/log/entropy
  cp -a "$SOURCE/logs/." /var/log/entropy/
fi

echo "restore complete. Before dispatch resumes:"
echo "  1. reconcile claims against live processes"
echo "  2. reconcile remote publish effects"
echo "  3. confirm no restored worker repeats a publish"
