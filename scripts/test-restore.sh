#!/usr/bin/env bash
# Focused restore checks with disposable fixtures. No controller, service or
# live data: a scratch backup, scratch state directories and one loopback
# listener for the stop check.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export TMPDIR=/arboretum
for command in sqlite3 python3 ss; do
  command -v "$command" >/dev/null || { echo "Required command: $command" >&2; exit 2; }
done

scratch="$(mktemp -d "$TMPDIR/restore-test-XXXXXX")"
export ENTROPY_LOG_DIR="$scratch/restore-logs" ENTROPY_LISTEN=127.0.0.1:18793
fail() { echo "$1" >&2; exit 1; }
cleanup() {
  local status=$?
  if [ -n "${listener_pid:-}" ]; then kill "$listener_pid" 2>/dev/null || true; fi
  if [ "$status" -eq 0 ]; then
    rm -rf -- "$scratch"
  else
    echo "Test failed. See $scratch." >&2
  fi
  exit "$status"
}
trap cleanup EXIT

# Build a real backup from a scratch state directory.
src="$scratch/src-state"
mkdir -p "$src"
sqlite3 "$src/board.db" "CREATE TABLE probe (n); INSERT INTO probe VALUES (42);"
echo 'scratch attachment' > "$src/note"
# Scratch is not state. A cloned project is copied file for file.
mkdir -p "$src/scratch/wt-1" "$src/projects/prj-1"
echo 'temporary' > "$src/scratch/wt-1/file"
echo 'tracked' > "$src/projects/prj-1/notes-journal"
echo 'not a database' > "$src/projects/prj-1/sample.db"
ENTROPY_STATE_DIR="$src" ENTROPY_LOG_DIR="$scratch/src-logs" \
  "$ROOT/scripts/backup.sh" "$scratch/backups" > "$scratch/backup.log" 2>&1 ||
  fail "Fixture backup failed. See $scratch/backup.log."
backup="$(cat "$scratch/backups/latest")"
[ -f "$backup/MANIFEST.json" ] || fail "Backup has no manifest."

# 1. A fresh target restores and keeps the data.
fresh="$scratch/fresh-state"
if ! ENTROPY_STATE_DIR="$fresh" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/fresh.log" 2>&1; then
  fail "Restore into a fresh target failed. See $scratch/fresh.log."
fi
[ "$(sqlite3 -batch -readonly "$fresh/board.db" 'SELECT n FROM probe;')" = 42 ] ||
  fail "Restored database lost its rows."
[ "$(cat "$fresh/note")" = "scratch attachment" ] || fail "Restored file is wrong."
[ ! -e "$fresh/scratch" ] || fail "Backup included the scratch directory."
[ "$(cat "$fresh/projects/prj-1/notes-journal")" = tracked ] &&
  [ "$(cat "$fresh/projects/prj-1/sample.db")" = 'not a database' ] ||
  fail "Backup changed a cloned project."
grep -qi 'reconcile' "$scratch/fresh.log" || fail "Restore output lost the reconciliation notice."
echo "Fresh-target restore kept the data and printed the reconciliation notice."

# 2. A nonempty target is refused and its files stay untouched.
stale="$scratch/stale-state"
mkdir -p "$stale"
echo 'unrelated old state' > "$stale/old-file"
if ENTROPY_STATE_DIR="$stale" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/stale.log" 2>&1; then
  fail "Restore overlaid a nonempty state directory. See $scratch/stale.log."
fi
grep -Eqi 'fresh|empty' "$scratch/stale.log" ||
  fail "Restore did not explain that the target must be fresh. See $scratch/stale.log."
[ -f "$stale/old-file" ] || fail "Restore removed existing state."
[ ! -e "$stale/board.db" ] || fail "Restore wrote into the nonempty target."
echo "Restore refused a nonempty target and kept its files."

mv "$stale/old-file" "$stale/.hidden"
if (( EUID != 0 )); then
  chmod 300 "$stale"
  rc=0
  ENTROPY_STATE_DIR="$stale" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/unreadable.log" 2>&1 || rc=$?
  chmod 700 "$stale"
  (( rc != 0 )) || fail "Restore accepted a directory it could not inspect."
  [ ! -e "$stale/board.db" ] || fail "Restore wrote into an unreadable target."
fi
if ENTROPY_STATE_DIR="$stale" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/hidden.log" 2>&1; then
  fail "Restore ignored hidden state."
fi
[ "$(cat "$stale/.hidden")" = 'unrelated old state' ] || fail "Restore changed hidden state."

# 3. A validation failure keeps the existing data untouched.
tampered="$scratch/tampered"
cp -a "$backup" "$tampered"
echo 'changed' >> "$tampered/note"
occupied="$scratch/occupied-state"
mkdir -p "$occupied"
echo 'existing data' > "$occupied/keep"
if ENTROPY_STATE_DIR="$occupied" "$ROOT/scripts/restore.sh" "$tampered" > "$scratch/tampered.log" 2>&1; then
  fail "Restore accepted a tampered backup. See $scratch/tampered.log."
fi
grep -qi 'checksum' "$scratch/tampered.log" ||
  fail "Restore did not report the checksum failure. See $scratch/tampered.log."
[ "$(cat "$occupied/keep")" = "existing data" ] || fail "Validation failure touched existing data."
[ ! -e "$occupied/board.db" ] || fail "Validation failure wrote state."
echo "Restore kept existing data on a validation failure."

# 4. The stop check still refuses while a listener holds the port.
port="$(python3 - <<'PY'
import socket
while True:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    if port not in (3000, 4095):
        print(port)
        break
PY
)"
python3 -c '
import socket, time, sys
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(1)
time.sleep(60)
' "$port" &
listener_pid=$!
for _ in {1..100}; do
  [ -n "$(ss -Hlnt "sport = :$port")" ] && break
  sleep 0.05
done
[ -n "$(ss -Hlnt "sport = :$port")" ] || fail "Listener fixture did not start."
if ENTROPY_LISTEN="127.0.0.1:$port" ENTROPY_STATE_DIR="$scratch/listener-state" \
    "$ROOT/scripts/restore.sh" "$backup" > "$scratch/listener.log" 2>&1; then
  fail "Restore did not refuse the listening port. See $scratch/listener.log."
fi
grep -Eqi 'controller|listener|running' "$scratch/listener.log" ||
  fail "Restore did not explain the running controller. See $scratch/listener.log."
kill "$listener_pid" 2>/dev/null || true
wait "$listener_pid" 2>/dev/null || true
listener_pid=
for _ in {1..100}; do
  [ -z "$(ss -Hlnt "sport = :$port")" ] && break
  sleep 0.05
done
ENTROPY_LISTEN="127.0.0.1:$port" ENTROPY_STATE_DIR="$scratch/after-stop" \
  "$ROOT/scripts/restore.sh" "$backup" > "$scratch/after-stop.log" 2>&1 ||
  fail "Restore failed after the listener stopped. See $scratch/after-stop.log."
echo "Restore kept the stop check: refused while listening, accepted after the port freed."

echo "All restore checks passed."
