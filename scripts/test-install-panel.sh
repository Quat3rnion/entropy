#!/usr/bin/env bash
# Test the panel contract of scripts/install.sh without building anything.
# The packaged lane (prebuilt binaries beside the script, as the release
# tarball stages them) installs the bundled panel from web/dist, and a
# missing panel fails the install instead of finishing without one.
set -euo pipefail
cd "$(dirname "$0")/.."

scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-install-panel.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

tree="$scratch/tree"
mkdir -p "$tree/scripts" "$tree/bin" "$tree/web/dist"
cp scripts/install.sh "$tree/scripts/install.sh"
printf 'fake-server\n' > "$tree/bin/entropy-server"
printf 'fake-cli\n' > "$tree/bin/entropy"
printf 'fake-worker\n' > "$tree/bin/entropy-experiment-worker"
chmod 0755 "$tree/bin/entropy-server" "$tree/bin/entropy" "$tree/bin/entropy-experiment-worker"
printf '<!doctype html>\n' > "$tree/web/dist/index.html"

run_lane() {
  ENTROPY_SKIP_SYSTEM=1 \
    PREFIX="$scratch/prefix" \
    ENTROPY_STATE_DIR="$scratch/state" \
    bash "$tree/scripts/install.sh"
}

# The packaged lane installs the bundled panel beside the prebuilt binaries.
run_lane
[ -x "$scratch/prefix/bin/entropy-server" ] && [ -x "$scratch/prefix/bin/entropy" ] || {
  echo 'Expected the prebuilt binaries in PREFIX/bin.' >&2
  exit 1
}
[ -x "$scratch/prefix/bin/entropy-experiment-worker" ] &&
  cmp -s "$tree/bin/entropy-experiment-worker" "$scratch/prefix/bin/entropy-experiment-worker" || {
  echo 'Expected the prebuilt experiment worker in PREFIX/bin.' >&2
  exit 1
}
[ -s "$scratch/prefix/web/index.html" ] || {
  echo 'Expected the packaged panel in PREFIX/web.' >&2
  exit 1
}

# The first install writes the service unit. An upgrade keeps the file, with
# the settings that an operator added.
unit="$scratch/entropy.service"
ENTROPY_UNIT_FILE="$unit" run_lane >/dev/null
grep -qx 'EnvironmentFile=-/etc/entropy/entropy.env' "$unit" || {
  echo 'Expected the unit to read the operator settings file.' >&2
  exit 1
}
echo 'Environment=ENTROPY_REQUIRE_AUTH=1' >> "$unit"
cp "$unit" "$scratch/unit.before"
ENTROPY_UNIT_FILE="$unit" run_lane > "$scratch/upgrade"
cmp -s "$unit" "$scratch/unit.before" && grep -q 'service unit kept' "$scratch/upgrade" || {
  echo 'Expected an upgrade to keep an edited service unit.' >&2
  exit 1
}

# A kept unit that starts another prefix gets a hint, and stays as it is.
if grep -q 'starts another' "$scratch/upgrade"; then
  echo 'Expected no hint for a unit of the same prefix.' >&2
  exit 1
fi
ENTROPY_SKIP_SYSTEM=1 PREFIX="$scratch/moved" ENTROPY_STATE_DIR="$scratch/state" \
  ENTROPY_UNIT_FILE="$unit" bash "$tree/scripts/install.sh" > "$scratch/moved.log"
cmp -s "$unit" "$scratch/unit.before" &&
  grep -q "starts another .*$scratch/prefix/bin/entropy-server" "$scratch/moved.log" &&
  grep -qF "ExecStart=$scratch/moved/bin/entropy-server" "$scratch/moved.log" || {
  echo 'Expected a hint about the unit that starts another prefix.' >&2
  cat "$scratch/moved.log" >&2
  exit 1
}

# A tree without a panel fails instead of installing silently without one.
rm -rf "$tree/web/dist"
if run_lane > "$scratch/reject" 2>&1; then
  echo 'Expected a missing panel to fail the install.' >&2
  cat "$scratch/reject" >&2
  exit 1
fi
grep -qi 'panel' "$scratch/reject" || {
  echo 'Expected the failure to name the missing panel.' >&2
  cat "$scratch/reject" >&2
  exit 1
}
echo 'install.sh panel contract OK.'
