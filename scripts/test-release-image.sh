#!/usr/bin/env bash
# Use only a test image, a disposable container, and a disposable volume.
set -euo pipefail
runtime="${ENTROPY_CONTAINER_RUNTIME:-docker}"
image="${1:-entropy-controller:release-test}"
name="entropy-release-smoke-$$"
volume="$name"
cleanup() {
  "$runtime" rm -f "$name" >/dev/null 2>&1 || true
  "$runtime" volume rm "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT
"$runtime" volume create "$volume" >/dev/null
"$runtime" run -d --name "$name" -p 127.0.0.1::8080 -v "$volume:/var/lib/entropy" \
  -e ENTROPY_REQUIRE_AUTH=0 "$image" >/dev/null
wait_for_health() {
  url="http://$("$runtime" port "$name" 8080/tcp | head -1)"
  for ((i=0; i<80; i++)); do
    if curl -fsS --max-time 2 "$url/api/health" 2>/dev/null | grep -q '"status":"ok"'; then return; fi
    sleep .25
  done
  "$runtime" logs "$name" >&2
  return 1
}
wait_for_health
test "$("$runtime" exec "$name" id -u)" = 10001
curl -fsS "$url/" | grep -q '<title>Entropy operator</title>'
curl -fsS -H 'Content-Type: application/json' --data '{"name":"release-smoke-state"}' "$url/api/projects"
"$runtime" restart "$name" >/dev/null
wait_for_health
curl -fsS "$url/api/projects" | grep -q 'release-smoke-state'
printf '\nSame-port health and panel, UID 10001, and restart persistence passed.\n'
printf 'Sandbox probe under the engine default policy:\n'
curl -fsS "$url/api/sandbox"
printf '\nImage size in bytes: '
"$runtime" image inspect --format '{{.Size}}' "$image"
