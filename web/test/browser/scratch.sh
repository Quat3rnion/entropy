#!/usr/bin/env bash
# Run the browser battery against a SCRATCH controller: build, start controller + `vite preview`, seed, run, stop.
# The live host is never touched. Scratch files live under SCRATCH_DIR (default /arboretum/entropy-zindex/scratch).
#   ENTROPY_BIN=/path/to/entropy-server  (default ../target/release/entropy-server)
#   ENTROPY_CAPACITY=12 (write tests dispatch their own cards and need room)
#   SEED_ONLY=1  start and seed the stack, then stop without running Chromium
#   SERVE_ONLY=1  start and seed the stack, run no tests, and wait (for manual poking)
#   WITH_WRITES=1  also run the WRITE tests (second pass, ALLOW_WRITES=1, scratch controller only)
#   CONTROLLER_PORT=18090  WEB_PORT=18091  SCRATCH_DIR=...  SHOT_DIR=...  SUITES=...  GREP=...
#   SUITES with `checkout`: the controller serves the panel itself (no `vite preview`), because it allows host file edits and
#   terminals only to a direct loopback page.
set -euo pipefail
WEB="$(cd "$(dirname "$0")/../.." && pwd)"
SCRATCH_DIR="${SCRATCH_DIR:-/arboretum/entropy-zindex/scratch}"
BIN="${ENTROPY_BIN:-$WEB/../target/release/entropy-server}"
CPORT="${CONTROLLER_PORT:-18090}"; WPORT="${WEB_PORT:-18091}"
PANEL=""
case ",${SUITES:-}," in *,checkout,*) WPORT="$CPORT"; PANEL="$WEB/../target/entropy-web" ;; esac
[ -x "$BIN" ] || { echo "controller binary not found: $BIN (set ENTROPY_BIN)" >&2; exit 2; }
case "$SCRATCH_DIR" in /tmp/*) echo "refusing to use /tmp" >&2; exit 2;; esac
rm -rf "$SCRATCH_DIR"; mkdir -p "$SCRATCH_DIR/state" "$SCRATCH_DIR/tmp"
# Use the same empty local pricing catalog as Controller::open_fixture.
printf '%s\n' '{"fixture":{"models":{}}}' >"$SCRATCH_DIR/state/models-dev.json"
# A card recipe (not an SSH runbook) exercises the typed form in Recipes.
mkdir -p "$SCRATCH_DIR/state/recipes"
cat >"$SCRATCH_DIR/state/recipes/fixture-report.toml" <<'TOML'
name = "fixture-report"
version = 1
description = "Summarize a fixture report."
agent = "orchestrator"
prompt = "Summarize {{report}} at {{detail}} detail."

[parameters.report]
type = "string"

[parameters.detail]
type = "enum"
choices = ["brief", "full"]
default = "brief"
TOML
# Fixture checkouts for the Files view and the path picker. The controller may browse only inside FS_ROOT.
FS_ROOT="$SCRATCH_DIR/fs"; CHECKOUT="$FS_ROOT/checkout"
mkdir -p "$CHECKOUT/src/lib" "$CHECKOUT/docs" "$CHECKOUT/empty" "$CHECKOUT/my dir" "$FS_ROOT/second-checkout" "$FS_ROOT/plain-folder/nested"
printf 'Keep these notes.\n' > "$FS_ROOT/plain-folder/notes.txt"
git init -q "$CHECKOUT"; git init -q "$FS_ROOT/second-checkout"
printf '# Fixture\n\nA small project for the file explorer.\n' > "$CHECKOUT/README.md"
printf 'fn main() {\n    println!("hello");\n}\n' > "$CHECKOUT/src/main.rs"; printf 'pub fn util() -> u32 { 7 }\n' > "$CHECKOUT/src/lib/util.rs"
printf '# Notes\n\n- first\n- second\n' > "$CHECKOUT/docs/notes.md"
printf 'API_KEY=sk-test-abcdefghijklmnop1234567890\npassword=hunter2hunter2\nREGION=eu\n' > "$CHECKOUT/settings.conf"
: > "$CHECKOUT/empty.txt"; head -c 90000 /dev/zero | tr '\0' 'x' | fold -w 80 > "$CHECKOUT/big.log"
printf 'bin\000ary\000data' > "$CHECKOUT/data.bin"; printf 'name with a space\n' > "$CHECKOUT/my file.txt"; printf 'x\n' > "$CHECKOUT/my dir/in.txt"
# A real history for the Git view (M7.18): 26 commits on the main line, a merged feature branch (one merge commit), an unmerged branch,
# a tag, and a file with several revisions. Dates are fixed so the order is stable. The checkout ends clean on the default branch.
G() { git -C "$CHECKOUT" -c user.name="Fixture Bot" -c user.email=fixture@example.invalid -c commit.gpgsign=false "$@" >/dev/null; }
GD() { GIT_AUTHOR_DATE="2026-01-01T00:00:$1Z" GIT_COMMITTER_DATE="2026-01-01T00:00:$1Z" G "${@:2}"; }
G add -A; GD 00 commit -q -m "Initial fixture"
DEF="$(git -C "$CHECKOUT" rev-parse --abbrev-ref HEAD)"
for n in $(seq 1 12); do printf 'step %s\n' "$n" >> "$CHECKOUT/CHANGES.md"; G add CHANGES.md; GD "$(printf %02d "$n")" commit -q -m "Change log step $n"; done
G switch -q -c feature/merged; printf 'feature\n' > "$CHECKOUT/src/feature.rs"; G add -A; GD 20 commit -q -m "Add the feature module"
printf 'feature two\n' >> "$CHECKOUT/src/feature.rs"; G add -A; GD 21 commit -q -m "Extend the feature module"
G switch -q "$DEF"; GD 22 merge -q --no-ff -m "Merge branch feature/merged" feature/merged; G tag v0.1
for n in $(seq 23 34); do printf 'step %s\n' "$n" >> "$CHECKOUT/CHANGES.md"; G add CHANGES.md; GD "$n" commit -q -m "Change log step $n"; done
G switch -q -c feature/unmerged; printf 'wip\n' > "$CHECKOUT/docs/wip.md"; G add -A; GD 40 commit -q -m "Work in progress"; G switch -q "$DEF"
G switch -q -c feature/old "$DEF~3"; G switch -q "$DEF"
[ -z "$PANEL" ] || export ENTROPY_WEB_DIR="$PANEL"
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
cd "$WEB"
[ "${SKIP_BUILD:-0}" = 1 ] || npm run build >"$SCRATCH_DIR/build.log" 2>&1
# GitLab calls go to a local fake (started by the forge WRITE test), never to the real forge. The token variable holds a scratch-only value.
ENTROPY_GITLAB_API="${ENTROPY_GITLAB_API:-http://127.0.0.1:${GITLAB_MOCK_PORT:-18094}/api/v4}" ENTROPY_GITLAB_WEB="${ENTROPY_GITLAB_WEB:-http://127.0.0.1:${GITLAB_MOCK_PORT:-18094}}" ENTROPY_SCRATCH_GITLAB_TOKEN=scratch-secret-token GITLAB_TOKEN= \
  TMPDIR="$SCRATCH_DIR/tmp" ENTROPY_STATE_DIR="$SCRATCH_DIR/state" ENTROPY_FS_ROOTS="$FS_ROOT" ENTROPY_LISTEN="127.0.0.1:$CPORT" ENTROPY_CAPACITY="${ENTROPY_CAPACITY:-12}" \
  ENTROPY_MODELS_DEV_URL="http://127.0.0.1:0" "$BIN" >"$SCRATCH_DIR/controller.log" 2>&1 & PIDS+=($!)
if [ -z "$PANEL" ]; then
  ENTROPY_CONTROLLER="http://127.0.0.1:$CPORT" node node_modules/vite/bin/vite.js preview --host 127.0.0.1 --port "$WPORT" --strictPort --bypass-lock >"$SCRATCH_DIR/preview.log" 2>&1 & PIDS+=($!)
fi
for _ in $(seq 1 120); do
  curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null 2>&1 && break
  kill -0 "${PIDS[@]}" 2>/dev/null || break
  sleep 0.5
done
curl -fs "http://127.0.0.1:$WPORT/api/health" >/dev/null || { echo "scratch stack did not start; see $SCRATCH_DIR/*.log" >&2; exit 2; }
SEED_DIRECTORY="$CHECKOUT" SEED_API="http://127.0.0.1:$WPORT/api" node test/browser/seed.cjs
if [ "${SEED_ONLY:-0}" = 1 ]; then exit 0; fi
if [ "${SERVE_ONLY:-0}" = 1 ]; then echo "scratch stack ready on http://127.0.0.1:$WPORT/ (Ctrl-C to stop)"; wait; fi
set +e
# Pass 1: writes blocked. Any non-GET /api request fails the test, so this pass proves the read-only claims.
ALLOW_WRITES=0 SCRATCH_FIXTURES=1 BASE_URL="http://127.0.0.1:$WPORT/" node test/browser/run.cjs
code=$?
# Pass 2 (WITH_WRITES=1): only the tests named WRITE, which create their own cards on this scratch controller.
if [ "${WITH_WRITES:-0}" = 1 ]; then
  echo; echo "# pass 2: write tests (ALLOW_WRITES=1)"
  ALLOW_WRITES=1 SCRATCH_FIXTURES=1 GREP=WRITE REPORT="${REPORT_WRITES:-}" BASE_URL="http://127.0.0.1:$WPORT/" node test/browser/run.cjs || code=1
fi
exit $code
