#!/usr/bin/env bash
# Run the browser battery against a SCRATCH controller: build, start controller + `vite preview`, seed, run, stop.
# The live host is never touched. Scratch files live under SCRATCH_DIR (default /arboretum/entropy-zindex/scratch).
#   ENTROPY_BIN=/path/to/entropy-server  (default ../target/release/entropy-server)
#   ENTROPY_CAPACITY=12 (write tests dispatch their own cards and need room)
#   SERVE_ONLY=1  start and seed the stack, run no tests, and wait (for manual poking)
#   WITH_WRITES=1  also run the WRITE tests (second pass, ALLOW_WRITES=1, scratch controller only)
#   CONTROLLER_PORT=18090  WEB_PORT=18091  SCRATCH_DIR=...  SHOT_DIR=...  GREP=...
set -euo pipefail
WEB="$(cd "$(dirname "$0")/../.." && pwd)"
SCRATCH_DIR="${SCRATCH_DIR:-/arboretum/entropy-zindex/scratch}"
BIN="${ENTROPY_BIN:-$WEB/../target/release/entropy-server}"
CPORT="${CONTROLLER_PORT:-18090}"; WPORT="${WEB_PORT:-18091}"
[ -x "$BIN" ] || { echo "controller binary not found: $BIN (set ENTROPY_BIN)" >&2; exit 2; }
case "$SCRATCH_DIR" in /tmp/*) echo "refusing to use /tmp" >&2; exit 2;; esac
rm -rf "$SCRATCH_DIR"; mkdir -p "$SCRATCH_DIR/state" "$SCRATCH_DIR/tmp"
# Fixture checkouts for the Files view and the path picker. The controller may browse only inside FS_ROOT.
FS_ROOT="$SCRATCH_DIR/fs"; CHECKOUT="$FS_ROOT/checkout"
mkdir -p "$CHECKOUT/src/lib" "$CHECKOUT/docs" "$CHECKOUT/empty" "$CHECKOUT/my dir" "$FS_ROOT/second-checkout" "$FS_ROOT/plain-folder/nested"
git init -q "$CHECKOUT"; git init -q "$FS_ROOT/second-checkout"
printf '# Fixture\n\nA small project for the file explorer.\n' > "$CHECKOUT/README.md"
printf 'fn main() {\n    println!("hello");\n}\n' > "$CHECKOUT/src/main.rs"; printf 'pub fn util() -> u32 { 7 }\n' > "$CHECKOUT/src/lib/util.rs"
printf '# Notes\n\n- first\n- second\n' > "$CHECKOUT/docs/notes.md"
printf 'API_KEY=sk-test-abcdefghijklmnop1234567890\npassword=hunter2hunter2\nREGION=eu\n' > "$CHECKOUT/settings.conf"
: > "$CHECKOUT/empty.txt"; head -c 90000 /dev/zero | tr '\0' 'x' | fold -w 80 > "$CHECKOUT/big.log"
printf 'bin\000ary\000data' > "$CHECKOUT/data.bin"; printf 'name with a space\n' > "$CHECKOUT/my file.txt"; printf 'x\n' > "$CHECKOUT/my dir/in.txt"
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
cd "$WEB"
[ "${SKIP_BUILD:-0}" = 1 ] || npm run build >"$SCRATCH_DIR/build.log" 2>&1
# GitLab calls go to a local fake (started by the forge WRITE test), never to the real forge. The token variable holds a scratch-only value.
ENTROPY_GITLAB_API="${ENTROPY_GITLAB_API:-http://127.0.0.1:${GITLAB_MOCK_PORT:-18094}/api/v4}" ENTROPY_GITLAB_WEB="${ENTROPY_GITLAB_WEB:-http://127.0.0.1:${GITLAB_MOCK_PORT:-18094}}" ENTROPY_SCRATCH_GITLAB_TOKEN=scratch-secret-token GITLAB_TOKEN= \
  TMPDIR="$SCRATCH_DIR/tmp" ENTROPY_STATE_DIR="$SCRATCH_DIR/state" ENTROPY_FS_ROOTS="$FS_ROOT" ENTROPY_LISTEN="127.0.0.1:$CPORT" ENTROPY_CAPACITY="${ENTROPY_CAPACITY:-12}" "$BIN" >"$SCRATCH_DIR/controller.log" 2>&1 & PIDS+=($!)
ENTROPY_CONTROLLER="http://127.0.0.1:$CPORT" npx vite preview --host 127.0.0.1 --port "$WPORT" --strictPort >"$SCRATCH_DIR/preview.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null 2>&1 && break; sleep 0.3; done
curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null || { echo "scratch stack did not start; see $SCRATCH_DIR/*.log" >&2; exit 2; }
SEED_DIRECTORY="$CHECKOUT" SEED_API="http://127.0.0.1:$WPORT/api" node test/browser/seed.cjs
if [ "${SERVE_ONLY:-0}" = 1 ]; then echo "scratch stack ready on http://127.0.0.1:$WPORT/ (Ctrl-C to stop)"; wait; fi
set +e
# Pass 1: writes blocked. Any non-GET /api request fails the test, so this pass proves the read-only claims.
ALLOW_WRITES=0 BASE_URL="http://127.0.0.1:$WPORT/" node test/browser/run.cjs
code=$?
# Pass 2 (WITH_WRITES=1): only the tests named WRITE, which create their own cards on this scratch controller.
if [ "${WITH_WRITES:-0}" = 1 ]; then
  echo; echo "# pass 2: write tests (ALLOW_WRITES=1)"
  ALLOW_WRITES=1 GREP=WRITE REPORT="${REPORT_WRITES:-}" BASE_URL="http://127.0.0.1:$WPORT/" node test/browser/run.cjs || code=1
fi
exit $code
