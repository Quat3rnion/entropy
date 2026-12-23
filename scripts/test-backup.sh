#!/usr/bin/env bash
# Test backup and restore with a scratch controller. Do not use host state.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export ENTROPY_BIN="${ENTROPY_BIN:-$ROOT/target/release/entropy-server}"
if [ ! -x "$ENTROPY_BIN" ]; then
  echo "Controller binary not found: $ENTROPY_BIN" >&2
  echo "Build it with TMPDIR=/arboretum cargo build --release -p entropy-server, or set ENTROPY_BIN." >&2
  exit 2
fi
for command in curl jq python3 sqlite3; do
  command -v "$command" >/dev/null || { echo "Required command: $command" >&2; exit 2; }
done

export TMPDIR=/arboretum
scratch="$(mktemp -d "$TMPDIR/backup-test-XXXXXX")"
state="$scratch/state"
restored="$scratch/restored"
export ENTROPY_LOG_DIR="$scratch/logs"
mkdir "$ENTROPY_LOG_DIR"
echo 'scratch log' > "$ENTROPY_LOG_DIR/controller.log"

controller_pid= writer_pid= sqlite_pid=
stop() {
  if [ -n "$1" ]; then
    kill "$1" 2>/dev/null || true
    wait "$1" 2>/dev/null || true
  fi
}
cleanup() {
  local status=$?
  stop "$writer_pid"
  stop "$controller_pid"
  stop "$sqlite_pid"
  if [ "$status" -eq 0 ]; then
    rm -rf -- "$scratch"
  else
    echo "Test failed. See $scratch for logs and state." >&2
  fi
}
trap cleanup EXIT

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
export ENTROPY_LISTEN="127.0.0.1:$port"
url="http://$ENTROPY_LISTEN"
request() { curl --noproxy '*' -fsS --max-time 5 "$@"; }
post() { request -H 'Content-Type: application/json' -d "$2" "$url$1"; }
start() {
  env -u ENTROPY_OTLP_ENDPOINT ENTROPY_STATE_DIR="$1" ENTROPY_REQUIRE_AUTH=0 \
    "$ENTROPY_BIN" > "$1.log" 2>&1 &
  controller_pid=$!
  for _ in {1..100}; do
    if request "$url/api/health" >/dev/null 2>&1; then
      kill -0 "$controller_pid"
      return
    fi
    kill -0 "$controller_pid"
    sleep 0.05
  done
  echo "Controller did not start. See $1.log." >&2
  return 1
}

start "$state"
project="$(post /api/projects '{"name":"Backup test"}' | jq -er '.id')"
cache_project="$(post /api/projects '{"name":"Cache-only workstation"}' | jq -er '.id')"
request -X PATCH -H 'Content-Type: application/json' \
  -d '{"workstation":{"cache_only":true}}' "$url/api/projects/$cache_project/settings" >/dev/null
for id in "$project" "$cache_project"; do
  workstation="$state/workstations/$id/worker"
  mkdir -p "$workstation/home" "$workstation/upper" "$workstation/runs/active"
  printf worker > "$workstation/identity"
  printf 'saved home' > "$workstation/home/note"
  printf 'saved overlay' > "$workstation/upper/example"
  printf 'not durable' > "$workstation/runs/active/copy"
done
request -X PATCH -H 'Content-Type: application/json' \
  -d '{"workstation":{"cache_only_agents":["temporary"]}}' "$url/api/projects/$project/settings" >/dev/null
mkdir -p "$state/workstations/$project/temporary/home"
printf temporary > "$state/workstations/$project/temporary/identity"
printf 'cache only' > "$state/workstations/$project/temporary/home/note"
lower_file="$(find /usr/local/bin -maxdepth 1 -type f -print -quit)"
overlay_upper="$state/workstations/$project/worker/upper/local"
mkdir -p "$overlay_upper/bin" "$scratch/overlay-work"
bwrap --unshare-all --unshare-user --disable-userns --as-pid-1 \
  --ro-bind /usr /usr --ro-bind-try /lib64 /lib64 \
  --overlay-src /usr/local --overlay "$overlay_upper" "$scratch/overlay-work" /usr/local \
  -- /usr/bin/rm -- "$lower_file"
chmod u+rwx "$scratch/overlay-work/work"
[ -f "$lower_file" ]
cards="/api/projects/$project/cards"
card="$(post "$cards" '{"title":"Before backup","body":"must survive"}' | jq -er '.id')"
note() {
  post /api/knowledge/notes \
    "{\"id\":\"\",\"project_id\":\"$project\",\"title\":\"$1\",\"body\":\"backup test\",\"source\":\"human\",\"chat_ref\":null,\"revision\":\"\",\"created_at\":\"2026-01-01T00:00:00Z\",\"updated_at\":\"2026-01-01T00:00:00Z\"}"
}
note_id="$(note 'Before backup' | jq -er '.id')"
chat() { post /api/chat "{\"project_id\":\"$project\",\"input\":\"backup test $1\"}"; }
chat 0 | jq -e '.model == null and (.error | type == "string")' >/dev/null
(
  for ((n=1; ; n++)); do
    [ ! -e "$scratch/stop-writer" ] || break
    post "$cards" "{\"title\":\"Concurrent card $n\",\"body\":\"backup test\"}" >/dev/null
    note "Concurrent note $n" >/dev/null
    chat "$n" >/dev/null
    printf '%s\n' "$n" > "$scratch/writes-next"
    mv "$scratch/writes-next" "$scratch/writes"
  done
) > "$scratch/writer.log" 2>&1 &
writer_pid=$!
for _ in {1..100}; do
  [ -s "$scratch/writes" ] && break
  kill -0 "$writer_pid"
  sleep 0.05
done
[ -s "$scratch/writes" ]

# Keep one committed row in WAL only, in a database without a .db extension.
mkdir "$state/nested"
probe="nested/probe's \"data\""
python3 - "$state/$probe" <<'PY' > "$scratch/probe.log" 2>&1 &
import signal
import sqlite3
import sys
connection = sqlite3.connect(sys.argv[1])
connection.executescript("PRAGMA journal_mode=WAL; CREATE TABLE probe (n);")
connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
connection.execute("INSERT INTO probe VALUES (42)")
connection.commit()
print("ready", flush=True)
signal.pause()
PY
sqlite_pid=$!
for _ in {1..100}; do
  grep -q '^ready$' "$scratch/probe.log" && break
  kill -0 "$sqlite_pid"
  sleep 0.05
done
grep -q '^ready$' "$scratch/probe.log"
echo 'regular attachment' > "$state/nested/plain file"
ln -s 'plain file' "$state/nested/link"

integrity() {
  local root=$1 file count=0 result
  while IFS= read -r -d '' file; do
    if [[ "$file" == *.db ]] || cmp -s -n 16 -- "$file" <(printf 'SQLite format 3\0'); then
      result="$(sqlite3 -batch -readonly "$file" 'PRAGMA integrity_check;')" || return 1
      [ "$result" = ok ] || { echo "$file: $result" >&2; return 1; }
      count=$((count + 1))
    fi
  done < <(find "$root" -type f ! -name '*-wal' ! -name '*-shm' -print0)
  [ "$count" -gt 0 ] || return 1
  echo "$count"
}

# Plain cp can capture a coherent database and WAL by chance. Check all copies
# for integrity and require every copy to contain rows committed before it began.
failures=0
copy_errors=0
for n in {1..5}; do
  mkdir "$scratch/raw-$n"
  minimum="$(request "$url$cards" | jq -er length)"
  if ! cp -a "$state/." "$scratch/raw-$n/" 2>"$scratch/raw-$n.log"; then
    copy_errors=$((copy_errors + 1))
    continue
  fi
  if ! integrity "$scratch/raw-$n" >"$scratch/raw-$n.log" 2>&1 ||
     ! rows="$(sqlite3 -batch -readonly "$scratch/raw-$n/board.db" 'SELECT count(*) FROM cards;')" ||
     [ "$rows" -lt "$minimum" ] ||
     [ "$(sqlite3 -batch -readonly "$scratch/raw-$n/$probe" 'SELECT n FROM probe;')" != 42 ]; then
    failures=$((failures + 1))
    echo "RED: Plain cp attempt $n failed integrity or lost committed rows."
  fi
done
echo "Plain cp: $failures of 5 copies failed integrity or lost rows; $copy_errors copy errors."
[ "$failures" -gt 0 ] || echo "Plain cp race did not reproduce in this run."
cp -a "$state/$probe" "$scratch/main-only"
[ -z "$(sqlite3 -batch -readonly "$scratch/main-only" 'SELECT n FROM probe;')" ]
echo "RED: Copying only the main database file lost the committed WAL row."

before="$(cat "$scratch/writes")"
ENTROPY_STATE_DIR="$state" "$ROOT/scripts/backup.sh" "$scratch/backups" > "$scratch/backup.log"
backup="$(cat "$scratch/backups/latest")"
# A server that answers --version must be the version recorded in the manifest.
if reported="$("$ENTROPY_BIN" --version 2>/dev/null)"; then
  jq -e --arg version "$reported" \
    '.controller_version == $version' "$backup/MANIFEST.json" >/dev/null
fi
jq -e --arg probe "state/$probe" '
  (.timestamp | length > 0) and (.controller_version | length > 0) and
  any(.files[]; .path == $probe and .sqlite_integrity_check == "ok" and
    .size > 0 and (.sha256 | length == 64))
' "$backup/MANIFEST.json" >/dev/null
[ "$(sqlite3 -batch -readonly "$backup/state/$probe" 'SELECT n FROM probe;')" = 42 ]
[ "$(cat "$backup/state/workstations/$project/worker/home/note")" = "saved home" ]
[ "$(cat "$backup/state/workstations/$project/worker/upper/example")" = "saved overlay" ]
[ ! -e "$backup/state/workstations/$project/worker/runs" ]
[ ! -e "$backup/state/workstations/$cache_project" ]
[ ! -e "$backup/state/workstations/$project/temporary" ]
[ -z "$(find "$backup" \( -name '*-wal' -o -name '*-shm' \) -print -quit)" ]
after="$(cat "$scratch/writes")"
[ "$after" -gt "$before" ]
kill -0 "$writer_pid"
echo "Live backup: writer completed $((after - before)) cycles during backup; WAL-only row survived."

if ENTROPY_STATE_DIR="$restored" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/active.log" 2>&1; then
  echo "Restore did not block the running controller." >&2
  exit 1
fi
grep -qi 'controller.*running' "$scratch/active.log"
[ ! -e "$restored" ]
echo "Restore refused a running controller."
touch "$scratch/stop-writer"
wait "$writer_pid"
writer_pid=
stop "$controller_pid"
controller_pid=
stop "$sqlite_pid"
sqlite_pid=

cp -a "$backup" "$scratch/tampered"
echo 'changed' >> "$scratch/tampered/state/nested/plain file"
if ENTROPY_STATE_DIR="$restored" "$ROOT/scripts/restore.sh" "$scratch/tampered" > "$scratch/tampered.log" 2>&1; then
  echo "Restore did not block a changed file." >&2
  exit 1
fi
grep -qi 'checksum' "$scratch/tampered.log"
[ ! -e "$restored" ]
echo "Restore refused a changed file before writing state."

cp -a "$backup" "$scratch/damaged"
damaged="$scratch/damaged/state/$probe"
printf 'not a database\n' | dd of="$damaged" bs=16 conv=notrunc status=none
mv "$damaged" "$damaged.db"
sum="$(sha256sum < "$damaged.db")"
jq --arg path "state/$probe" --arg sha "${sum%% *}" \
  '(.files[] | select(.path == $path)) |= (.path += ".db" | .sha256 = $sha)' \
  "$backup/MANIFEST.json" > "$scratch/damaged/MANIFEST.json"
if ENTROPY_STATE_DIR="$restored" "$ROOT/scripts/restore.sh" "$scratch/damaged" > "$scratch/damaged.log" 2>&1; then
  echo "Restore did not block a damaged database with a matching checksum." >&2
  exit 1
fi
grep -qi 'SQLite check' "$scratch/damaged.log"
[ ! -e "$restored" ]
echo "Restore refused a damaged database with a matching checksum."

if ENTROPY_STATE_DIR="$scratch/damaged/state" "$ROOT/scripts/backup.sh" "$scratch/backups" > "$scratch/invalid.log" 2>&1; then
  echo "Backup did not reject the damaged source database." >&2
  exit 1
fi
grep -qi 'SQLite check or backup failed' "$scratch/invalid.log"
[ "$(cat "$scratch/backups/latest")" = "$backup" ]
echo "Backup refused the damaged source database and kept the previous latest pointer."

mkdir "$restored"
touch "$restored/board.db-wal"
if ENTROPY_STATE_DIR="$restored" "$ROOT/scripts/restore.sh" "$backup" > "$scratch/sidecar.log" 2>&1; then
  echo "Restore did not block a stale sidecar." >&2
  exit 1
fi
grep -qi 'existing SQLite sidecar' "$scratch/sidecar.log"
[ ! -e "$restored/board.db" ]
rm "$restored/board.db-wal"
rmdir "$restored"
echo "Restore refused to overwrite state with an existing SQLite sidecar."

export ENTROPY_LOG_DIR="$scratch/restored-logs"
ENTROPY_STATE_DIR="$restored" "$ROOT/scripts/restore.sh" "$scratch/backups/latest" > "$scratch/restore.log"
[ "$(cat "$ENTROPY_LOG_DIR/controller.log")" = 'scratch log' ]
[ "$(readlink "$restored/nested/link")" = 'plain file' ]
[ "$(cat "$restored/nested/link")" = 'regular attachment' ]
[ "$(sqlite3 -batch -readonly "$restored/$probe" 'SELECT n FROM probe;')" = 42 ]
[ "$(cat "$restored/workstations/$project/worker/home/note")" = "saved home" ]
mkdir "$scratch/restore-overlay-work"
bwrap --unshare-all --unshare-user --disable-userns --as-pid-1 \
  --ro-bind /usr /usr --ro-bind-try /lib64 /lib64 \
  --overlay-src /usr/local \
  --overlay "$restored/workstations/$project/worker/upper/local" "$scratch/restore-overlay-work" /usr/local \
  -- /usr/bin/test ! -e "$lower_file"
chmod u+rwx "$scratch/restore-overlay-work/work"
start "$restored"
request "$url/api/projects" | jq -e --arg id "$project" 'any(.[]; .id == $id)' >/dev/null
request "$url$cards" | jq -e --arg id "$card" 'any(.[]; .id == $id)' >/dev/null
request "$url/api/knowledge/notes?project=$project" |
  jq -e --arg id "$note_id" 'any(.[]; .id == $id)' >/dev/null
count="$(integrity "$restored")"
echo "Restored controller served GET /api/projects, the saved card and the saved note."
echo "Restored state: all $count SQLite databases passed integrity_check."

# Files that a managed command displaced are opaque, also when they look like
# a damaged database or a sidecar.
odd="$scratch/odd-state"
mkdir -p "$odd/command-quarantine/run" "$odd/command-originals/run" "$scratch/odd-logs"
printf 'SQLite format 3\0damaged' | tee "$odd/command-quarantine/run/data.sqlite3" \
  "$odd/command-originals/run/1" "$odd/command-recovery-1" >/dev/null
echo 'agent file' > "$odd/command-quarantine/run/note-wal"
mkfifo "$odd/command-quarantine/run/pipe"
python3 "$ROOT/scripts/backup-state.py" create "$odd" "$scratch/odd-logs" "$scratch/odd-backups" test
odd_backup="$(cat "$scratch/odd-backups/latest")"
python3 "$ROOT/scripts/backup-state.py" verify "$odd_backup" "$scratch/odd-restored" "$scratch/odd-logs"
cmp "$odd/command-recovery-1" "$odd_backup/state/command-recovery-1"
cmp "$odd/command-quarantine/run/data.sqlite3" "$odd_backup/state/command-quarantine/run/data.sqlite3"
[ "$(cat "$odd_backup/state/command-quarantine/run/note-wal")" = 'agent file' ]
[ ! -e "$odd_backup/state/command-originals" ]
echo "Displaced files are in the backup as they were."
