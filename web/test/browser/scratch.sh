#!/usr/bin/env bash
# Run the browser battery against a SCRATCH controller: build, start controller + `vite preview`, seed, run, stop.
# The live host is never touched. Scratch files live under SCRATCH_DIR (default /arboretum/entropy-zindex/scratch).
#   ENTROPY_BIN=/path/to/entropy-server  (default ../target/release/entropy-server)
#   ENTROPY_CAPACITY=12 (write tests dispatch their own cards and need room)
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
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
cd "$WEB"
[ "${SKIP_BUILD:-0}" = 1 ] || npm run build >"$SCRATCH_DIR/build.log" 2>&1
TMPDIR="$SCRATCH_DIR/tmp" ENTROPY_STATE_DIR="$SCRATCH_DIR/state" ENTROPY_LISTEN="127.0.0.1:$CPORT" ENTROPY_CAPACITY="${ENTROPY_CAPACITY:-12}" "$BIN" >"$SCRATCH_DIR/controller.log" 2>&1 & PIDS+=($!)
ENTROPY_CONTROLLER="http://127.0.0.1:$CPORT" npx vite preview --host 127.0.0.1 --port "$WPORT" --strictPort >"$SCRATCH_DIR/preview.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null 2>&1 && break; sleep 0.3; done
curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null || { echo "scratch stack did not start; see $SCRATCH_DIR/*.log" >&2; exit 2; }
SEED_API="http://127.0.0.1:$WPORT/api" node test/browser/seed.cjs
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
