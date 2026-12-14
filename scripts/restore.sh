#!/usr/bin/env bash
# Restore harness state on a fresh instance. Stop the controller first.
set -euo pipefail

SOURCE="${1:-/arboretum/entropy-backup/latest}"
STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"
LOGS="${ENTROPY_LOG_DIR:-/var/log/entropy}"
LISTEN="${ENTROPY_LISTEN:-127.0.0.1:8080}"
SCRIPTS="$(cd "$(dirname "$0")" && pwd)"

if [ -f "$SOURCE" ]; then
  SOURCE="$(cat "$SOURCE")"
fi
if [ ! -d "$SOURCE" ]; then
  echo "no backup at $SOURCE" >&2
  exit 1
fi

if [ -e "$SOURCE/state/surreal-initialized" ] || [ -d "$SOURCE/state/surreal" ]; then
  echo "This script restores SQLite installations only. See docs/install.md for SurrealDB restore." >&2
  exit 1
fi

for command in sqlite3 python3 ss; do
  command -v "$command" >/dev/null || { echo "Restore requires the $command command." >&2; exit 1; }
done

check_stopped() {
  local status= port listeners
  if command -v systemctl >/dev/null; then
    status="$(systemctl show --property=ActiveState --value entropy.service 2>/dev/null)" || status=
  fi
  case "$status" in
    active|activating|reloading|deactivating|refreshing)
      echo "The controller is running or changing state. Stop entropy.service before restore." >&2
      return 1
      ;;
  esac
  port="${LISTEN##*:}"
  if [[ ! "$port" =~ ^[0-9]{1,5}$ ]] || (( 10#$port < 1 || 10#$port > 65535 )); then
    echo "Cannot check the controller port. Set ENTROPY_LISTEN to its listen address." >&2
    return 1
  fi
  listeners="$(ss -Hlnt "sport = :$((10#$port))")" || return 1
  if [ -n "$listeners" ]; then
    echo "A controller may be running on port $port. Stop the listener before restore." >&2
    return 1
  fi
}

check_stopped
python3 "$SCRIPTS/backup-state.py" verify "$SOURCE" "$STATE" "$LOGS"
check_stopped
python3 - "$STATE" <<'PY'
import os
import sys

state = sys.argv[1]
try:
    with os.scandir(state) as entries:
        if next(entries, None) is not None:
            sys.exit(f"State directory {state} is not empty. Restore to a fresh state directory.")
except FileNotFoundError:
    pass  # The target will be created below.
except OSError as error:
    sys.exit(f"Cannot inspect the restore target: {error}")
PY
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
  mkdir -p "$LOGS"
  cp -a "$SOURCE/logs/." "$LOGS/"
fi

echo "restore complete. Before dispatch resumes:"
echo "  1. reconcile claims against live processes"
echo "  2. reconcile remote publish effects"
echo "  3. confirm no restored worker repeats a publish"
