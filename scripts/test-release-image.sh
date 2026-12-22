#!/usr/bin/env bash
# Use only a test image, a disposable container, and a disposable volume.
# Set ENTROPY_SMOKE_BIND_PROJECT=1 to also run the bind-mount lane: a
# disposable host checkout binds into the container, enrolls through the API,
# and survives a restart while host files, modes, and ownership stay fixed.
# Images without the enrollment preview route answer 404; the lane then
# fails, unless ENTROPY_SMOKE_ALLOW_MISSING_PREVIEW=1 turns it into not_run.
set -euo pipefail
runtime="${ENTROPY_CONTAINER_RUNTIME:-docker}"
image="${1:-entropy-controller:release-test}"
name="entropy-release-smoke-$$"
volume="$name"
bind_name="$name-bind"
bind_volume="$name-bind-state"
bind_fixture=""
# The controller must never refresh prices from models.dev. Seed the same
# empty local catalog that Controller::seed_fixture_catalog writes for Rust
# tests, bind it read-only into the state volume of every smoke container, and
# keep any stale refresh on a dead loopback unless the caller already set a
# URL (the offline pricing tripwire sets one).
offline_scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-offline-pricing.XXXXXX")"
printf '%s' '{"fixture":{"models":{}}}' >"$offline_scratch/models-dev.json"
pricing_mount="$offline_scratch/models-dev.json:/var/lib/entropy/models-dev.json:ro"
pricing_env="ENTROPY_MODELS_DEV_URL=${ENTROPY_MODELS_DEV_URL:-http://127.0.0.1:0}"
cleanup() {
  "$runtime" rm -f "$name" >/dev/null 2>&1 || true
  "$runtime" volume rm "$volume" >/dev/null 2>&1 || true
  "$runtime" rm -f "$bind_name" >/dev/null 2>&1 || true
  "$runtime" volume rm "$bind_volume" >/dev/null 2>&1 || true
  if [ -n "$bind_fixture" ]; then rm -rf "$bind_fixture"; fi
  rm -rf "$offline_scratch"
}
trap cleanup EXIT
"$runtime" volume create "$volume" >/dev/null
"$runtime" run -d --name "$name" -p 127.0.0.1::8080 -v "$volume:/var/lib/entropy" \
  -v "$pricing_mount" -e ENTROPY_REQUIRE_AUTH=0 -e ENTROPY_ALLOW_OPEN_LISTEN=1 -e "$pricing_env" "$image" >/dev/null
wait_for_health() {
  container="$1"
  url="http://$("$runtime" port "$container" 8080/tcp | head -1)"
  for ((i=0; i<80; i++)); do
    if curl -fsS --max-time 2 "$url/api/health" 2>/dev/null | grep -q '"status":"ok"'; then return; fi
    sleep .25
  done
  "$runtime" logs "$container" >&2
  return 1
}
wait_for_health "$name"
test "$("$runtime" exec "$name" id -u)" = 10001
# The worker has no --help or --version. Without arguments it must start,
# report the missing flag and exit with its usage status (64).
worker_status=0
worker_output="$("$runtime" exec "$name" /usr/local/bin/entropy-experiment-worker 2>&1)" || worker_status=$?
test "$worker_status" = 64
grep -Fq 'entropy-experiment-worker: --transport is required' <<<"$worker_output"
# The image has the CLI, which registers workers. Without a session token the
# fleet command must stop at its argument check.
"$runtime" exec "$name" entropy --version | grep -q '^entropy '
cli_status=0
cli_output="$("$runtime" exec -e ENTROPY_TOKEN= "$name" entropy experiment fleet --dir /var/lib/entropy 2>&1)" || cli_status=$?
test "$cli_status" = 1
grep -Fq 'ENTROPY_TOKEN must hold the operator session token.' <<<"$cli_output"
curl -fsS "$url/" | grep -Eq '<title>Entropy( operator)?</title>'
curl -fsS -H 'Content-Type: application/json' --data '{"name":"release-smoke-state"}' "$url/api/projects"
"$runtime" restart "$name" >/dev/null
wait_for_health "$name"
curl -fsS "$url/api/projects" | grep -q 'release-smoke-state'
printf '\nSame-port health and panel, UID 10001, and restart persistence passed.\n'
printf 'Sandbox probe under the engine default policy:\n'
curl -fsS "$url/api/sandbox"
printf '\nImage size in bytes: '
"$runtime" image inspect --format '{{.Size}}' "$image"

# Optional bind-mount lane. It proves that a host project checkout can bind
# into the container, enroll through the API, and survive a restart while
# host files, modes, and ownership stay unchanged.
if [ "${ENTROPY_SMOKE_BIND_PROJECT:-0}" = "1" ]; then
  command -v git >/dev/null 2>&1 || { echo "git is required for the bind-mount lane." >&2; exit 1; }
  bind_fixture="$(mktemp -d)"
  bind_state="$bind_fixture/state"
  bind_project="$bind_fixture/project"
  mkdir -p "$bind_state" "$bind_project"
  chmod 700 "$bind_state"
  printf 'entropy bind-mount smoke\n' >"$bind_project/smoke.txt"
  if ! git -C "$bind_project" init -q -b main 2>/dev/null; then
    git -C "$bind_project" init -q
    git -C "$bind_project" symbolic-ref HEAD refs/heads/main
  fi
  git -C "$bind_project" add smoke.txt
  git -C "$bind_project" -c user.name=entropy-smoke -c user.email=smoke@localhost \
    -c commit.gpgsign=false commit -q -m "bind-mount smoke"
  host_before="$(stat -c '%a %u:%g' "$bind_project" "$bind_project/smoke.txt" "$bind_project/.git";
                sha256sum "$bind_project/smoke.txt")"

  if [ "$runtime" = "podman" ]; then
    # Rootless Podman maps the host user onto the image user, so host files
    # keep the host owner. The named state volume stays the default.
    "$runtime" run -d --name "$bind_name" -p 127.0.0.1::8080 \
      --userns=keep-id:uid=10001,gid=10001 \
      -v "$bind_volume:/var/lib/entropy" \
      -v "$pricing_mount" \
      -v "$bind_project:/projects" \
      -e ENTROPY_REQUIRE_AUTH=0 -e ENTROPY_ALLOW_OPEN_LISTEN=1 -e ENTROPY_FS_ROOTS=/projects -e "$pricing_env" \
      "$image" >/dev/null
  else
    # Docker without user-namespace remapping: run as the host owner so the
    # container can write the host binds. State uses a dedicated bind here.
    "$runtime" run -d --name "$bind_name" -p 127.0.0.1::8080 \
      --user "$(id -u):$(id -g)" \
      -v "$bind_state:/var/lib/entropy" \
      -v "$pricing_mount" \
      -v "$bind_project:/projects" \
      -e ENTROPY_REQUIRE_AUTH=0 -e ENTROPY_ALLOW_OPEN_LISTEN=1 -e ENTROPY_FS_ROOTS=/projects -e "$pricing_env" \
      "$image" >/dev/null
  fi
  wait_for_health "$bind_name"

  # The picker offers the project bind only; controller state stays outside.
  roots="$(curl -fsS "$url/api/fs/roots")"
  case "$roots" in
    *'"/projects"'*) ;;
    *) echo "picker roots do not include /projects: $roots" >&2; exit 1 ;;
  esac
  case "$roots" in
    *'"/var/lib/entropy"'*) echo "controller state leaked into picker roots: $roots" >&2; exit 1 ;;
  esac

  # Enrollment preview. Older images lack the route; that is not_run only
  # when the operator allows it.
  preview_code="$(curl -s -o /dev/null -w '%{http_code}' "$url/api/fs/enrollment?path=/projects")"
  case "$preview_code" in
    200) printf 'Enrollment preview passed.\n' ;;
    404)
      if [ "${ENTROPY_SMOKE_ALLOW_MISSING_PREVIEW:-0}" = "1" ]; then
        printf 'Enrollment preview: not_run (image lacks GET /api/fs/enrollment).\n'
      else
        echo "Enrollment preview route is missing; set ENTROPY_SMOKE_ALLOW_MISSING_PREVIEW=1 to accept not_run." >&2
        exit 1
      fi ;;
    *) echo "Enrollment preview returned HTTP $preview_code." >&2; exit 1 ;;
  esac

  # Enroll the bind-mounted checkout through the API.
  project_id="$(curl -fsS -H 'Content-Type: application/json' \
    --data '{"name":"release-smoke-bind"}' "$url/api/projects" \
    | grep -o '"id":"[^"]*"' | head -1 | sed 's/^"id":"//; s/"$//')"
  [ -n "$project_id" ] || { echo "could not read the new project id." >&2; exit 1; }
  curl -fsS -H 'Content-Type: application/json' \
    --data '{"directory":"/projects"}' \
    "$url/api/projects/$project_id/location" >/dev/null
  curl -fsS "$url/api/fs/project?project=$project_id&path=" | grep -q 'smoke.txt'

  # The enrollment survives a container restart.
  "$runtime" restart "$bind_name" >/dev/null
  wait_for_health "$bind_name"
  curl -fsS "$url/api/projects" | grep -q 'release-smoke-bind'
  curl -fsS "$url/api/fs/project?project=$project_id&path=" | grep -q 'smoke.txt'

  # Host files, modes, and ownership are unchanged.
  host_after="$(stat -c '%a %u:%g' "$bind_project" "$bind_project/smoke.txt" "$bind_project/.git";
                sha256sum "$bind_project/smoke.txt")"
  [ "$host_before" = "$host_after" ] || { echo "host checkout changed during the bind-mount lane." >&2; exit 1; }

  printf '\nBind-mount lane passed: /projects bind enrolled, state outside picker roots, enrollment persisted across restart, host files unchanged.\n'
fi
