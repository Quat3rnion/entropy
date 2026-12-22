#!/usr/bin/env bash
# Inspect the APK. For a runtime smoke, set ANDROID_SERIAL to a disposable
# emulator and ENTROPY_SERVER to the scratch controller binary.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
apk="$(realpath "${1:?Usage: test-release-android.sh APK}")"
tools="${ANDROID_HOME:?}/build-tools/36.0.0"
package=software.lumina.entropy
badging="$("$tools/aapt" dump badging "$apk")"
printf '%s\n' "$badging" | grep -E '^package:|^sdkVersion:|^targetSdkVersion:|^uses-permission:|^native-code:'
grep -q "package: name='$package'" <<< "$badging"
grep -q "sdkVersion:'24'" <<< "$badging"
grep -q "uses-permission: name='android.permission.INTERNET'" <<< "$badging"
grep -q "uses-permission: name='android.permission.POST_NOTIFICATIONS'" <<< "$badging"
grep -q "uses-permission: name='android.permission.FOREGROUND_SERVICE_SPECIAL_USE'" <<< "$badging"
for abi in arm64-v8a x86_64; do
  if grep -q "'$abi'" <<< "$badging"; then
    for lib in libentropy_controller.so libgit.so libgit_remote_https.so libgit_askpass.so; do
      unzip -p "$apk" "lib/$abi/$lib" >/dev/null
    done
  fi
done
"$tools/apksigner" verify --print-certs "$apk"

if [ -z "${ANDROID_SERIAL:-}" ]; then
  printf 'APK inspected only. Set ANDROID_SERIAL and ENTROPY_SERVER for the emulator smoke.\n'
  exit
fi
: "${ENTROPY_SERVER:?Set to a built entropy-server binary.}"
# The smoke controller serves the panel built into the fixed output directory.
panel="$root/target/entropy-web"
[ -s "$panel/index.html" ] || {
  echo "Build the panel first: npm --prefix web ci --ignore-scripts && npm --prefix web run build" >&2
  exit 1
}
[[ "$ANDROID_SERIAL" =~ ^emulator-[0-9]+$ ]]
adb="$ANDROID_HOME/platform-tools/adb"
scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-android-smoke.XXXXXX")"
cleanup() {
  "$adb" shell am force-stop "$package" >/dev/null 2>&1 || true
  "$adb" shell rm -f /sdcard/entropy-smoke.xml >/dev/null 2>&1 || true
  if [ -n "${controller_pid:-}" ]; then
    kill "$controller_pid" 2>/dev/null || true
    wait "$controller_pid" 2>/dev/null || true
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT
# The scratch controller must never refresh prices from models.dev. Seed the
# same empty local catalog that Controller::seed_fixture_catalog writes for
# Rust tests and web/test/browser/scratch.sh, and keep any stale refresh on a
# dead loopback unless the caller already set a URL (the offline pricing
# tripwire sets one).
mkdir -p "$scratch/state"
printf '%s' '{"fixture":{"models":{}}}' >"$scratch/state/models-dev.json"
ENTROPY_STATE_DIR="$scratch/state" ENTROPY_WEB_DIR="$panel" \
  ENTROPY_LISTEN=127.0.0.1:0 ENTROPY_REQUIRE_AUTH=0 ENTROPY_LOCAL_APP=0 \
  ENTROPY_MODELS_DEV_URL="${ENTROPY_MODELS_DEV_URL:-http://127.0.0.1:0}" \
  "$ENTROPY_SERVER" > "$scratch/controller.log" 2>&1 &
controller_pid=$!
for ((i=0; i<300; i++)); do
  port="$(sed -n 's/.*listening on 127[.]0[.]0[.]1:\([0-9]*\).*/\1/p' "$scratch/controller.log")"
  [ -z "$port" ] || break
  kill -0 "$controller_pid" 2>/dev/null || break
  sleep .1
done
if [ -z "$port" ]; then
  printf 'The scratch controller did not report a port.\n' >&2
  cat "$scratch/controller.log" >&2
  exit 1
fi
host="http://127.0.0.1:$port"
for ((i=0; i<100; i++)); do
  if curl -fsS "$host/api/health" >/dev/null 2>&1; then break; fi
  sleep .1
done
curl -fsS -H 'Content-Type: application/json' --data '{"name":"Entropy Emulator Smoke"}' "$host/api/projects"
"$adb" install -r -g "$apk"
"$adb" shell pm clear "$package" >/dev/null
"$adb" shell pm grant "$package" android.permission.POST_NOTIFICATIONS
"$adb" shell am start -W -n "$package/.MainActivity"

dump() {
  "$adb" shell uiautomator dump /sdcard/entropy-smoke.xml >/dev/null
  "$adb" exec-out cat /sdcard/entropy-smoke.xml > "$scratch/ui.xml"
}
tap() {
  local text="$1" coordinates
  coordinates="$(python3 - "$scratch/ui.xml" "$text" <<'PY'
import re
import sys
import xml.etree.ElementTree as ET

nodes = list(ET.parse(sys.argv[1]).iter("node"))
target = sys.argv[2].casefold()
node = next((n for n in nodes if n.get("enabled") == "true" and target in (
    n.get("text", "").casefold(), n.get("class", "").casefold(), n.get("content-desc", "").casefold()
)), None)
if node is None:
    raise SystemExit("Missing UI control: " + sys.argv[2])
x1, y1, x2, y2 = map(int, re.findall(r"\d+", node.attrib["bounds"]))
print((x1 + x2) // 2, (y1 + y2) // 2)
PY
)"
  read -r x y <<< "$coordinates"
  "$adb" shell input tap "$x" "$y"
}
dump
tap 'Run on this phone'
for ((i=0; i<100; i++)); do
  if "$adb" shell run-as "$package" test -s cache/phone-smoke.json >/dev/null 2>&1; then break; fi
  sleep .2
done
"$adb" shell run-as "$package" test -s cache/phone-smoke.json
dump
tap 'Controller menu'
dump
tap 'Saved controllers'
dump
tap android.widget.EditText
"$adb" shell input text "http://10.0.2.2:$port"
dump
tap 'Check address'
for ((i=0; i<10; i++)); do
  dump
  if grep -Eq 'text="Connect"[^>]*enabled="true"' "$scratch/ui.xml"; then break; fi
done
tap 'Connect'
dump
tap 'Connect anyway'
for ((i=0; i<10; i++)); do
  dump
  if grep -q 'No project open. Go to the project list' "$scratch/ui.xml"; then break; fi
done
tap 'No project open. Go to the project list'
for ((i=0; i<10; i++)); do
  dump
  if grep -iq 'Entropy Emulator Smoke' "$scratch/ui.xml"; then
    printf '\nEmulator loaded the seeded scratch controller through 10.0.2.2.\n'
    break
  fi
done
if ! grep -iq 'Entropy Emulator Smoke' "$scratch/ui.xml"; then
  cat "$scratch/ui.xml"
  exit 1
fi
if "$adb" shell run-as "$package" test -e cache/phone-smoke.json >/dev/null 2>&1; then
  printf 'The idle local controller did not stop on the switch to remote mode.\n' >&2
  exit 1
fi
printf 'The app switched from its local controller to the remote controller.\n'

# Wait for the native poller's baseline, then add one fixture notice to the
# disposable controller's database. The app must post it through Android.
sleep 6
python3 - "$scratch/state/notifications.db" <<'PY'
import datetime
import sqlite3
import sys

with sqlite3.connect(sys.argv[1]) as db:
    db.execute("INSERT INTO notifications (id, at, kind, title, body) VALUES (?, ?, ?, ?, ?)", (
        "note-android-smoke", datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "info", "Entropy native notification smoke", "Notification from the scratch controller.",
    ))
PY
for ((i=0; i<30; i++)); do
  "$adb" shell dumpsys notification --noredact > "$scratch/notifications.txt"
  if grep -q 'Entropy native notification smoke' "$scratch/notifications.txt"; then
    printf 'Android posted the seeded native notification.\n'
    exit 0
  fi
  sleep .5
done
printf 'Android did not post the seeded native notification.\n' >&2
exit 1
