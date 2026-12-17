#!/usr/bin/env bash
# Run the prefixed-proxy battery (5.16): an isolated scratch controller behind prefixed-proxy.cjs,
# which strips /entropy/ and 404s everything else. Never touches the live host and never deletes a
# caller-provided path: the scratch state is a fresh mktemp child under /arboretum. Stops only its own PIDs.
#   DIST=<panel dir to serve> (default $WEB/../target/entropy-web)   SKIP_BUILD=1 serves an existing DIST without building
#   CONTROLLER_PORT=18095  PROXY_PORT=18096  ENTROPY_BIN=<controller binary>
# Without SKIP_BUILD the panel is built first, so a missing dist is not an error. The push test needs the
# build-time push settings; export VITE_* before building.
set -euo pipefail
WEB="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="${ENTROPY_BIN:-$WEB/../target/release/entropy-server}"
CPORT="${CONTROLLER_PORT:-18095}"; PPORT="${PROXY_PORT:-18096}"
DIST="${DIST:-$WEB/../target/entropy-web}"
[ -x "$BIN" ] || { echo "controller binary not found: $BIN (set ENTROPY_BIN)" >&2; exit 2; }
SCRATCH="$(mktemp -d /arboretum/entropy-prefix-XXXXXX)" || { echo "cannot create a scratch child under /arboretum" >&2; exit 2; }
mkdir -p "$SCRATCH/state" "$SCRATCH/tmp"
echo "scratch: $SCRATCH"
# The same empty local pricing catalog as Controller::open_fixture.
printf '%s\n' '{"fixture":{"models":{}}}' >"$SCRATCH/state/models-dev.json"
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
cd "$WEB"
if [ "${SKIP_BUILD:-0}" = 1 ]; then
  [ -f "$DIST/index.html" ] || { echo "panel not found at $DIST (build web or drop SKIP_BUILD)" >&2; exit 2; }
else
  npm run build >"$SCRATCH/build.log" 2>&1
fi
ENTROPY_GITLAB_API="http://127.0.0.1:1/api/v4" ENTROPY_GITLAB_WEB="http://127.0.0.1:1" GITLAB_TOKEN= \
  TMPDIR="$SCRATCH/tmp" ENTROPY_STATE_DIR="$SCRATCH/state" ENTROPY_LISTEN="127.0.0.1:$CPORT" ENTROPY_CAPACITY=12 \
  ENTROPY_MODELS_DEV_URL="http://127.0.0.1:0" ENTROPY_WEB_DIR="$DIST" \
  "$BIN" >"$SCRATCH/controller.log" 2>&1 & PIDS+=($!)
PREFIX="/entropy/" UPSTREAM="http://127.0.0.1:$CPORT" PORT="$PPORT" \
  node test/browser/prefixed-proxy.cjs >"$SCRATCH/proxy.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 120); do
  curl -fs "http://127.0.0.1:$PPORT/entropy/api/health" >/dev/null 2>&1 && break
  kill -0 "${PIDS[0]}" "${PIDS[1]}" 2>/dev/null || break
  sleep 0.5
done
curl -fs "http://127.0.0.1:$PPORT/entropy/api/health" >/dev/null || { echo "prefixed stack did not start; see $SCRATCH/*.log" >&2; exit 2; }
SEED_API="http://127.0.0.1:$PPORT/entropy/api" node test/browser/seed.cjs
ALLOW_WRITES=0 BASE_URL="http://127.0.0.1:$PPORT/entropy/" SUITES=prefixed-proxy node test/browser/run.cjs
