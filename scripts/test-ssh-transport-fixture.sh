#!/usr/bin/env bash
# test-ssh-transport-fixture.sh - wrapper for the opt-in real fixture SSH
# transport regression (crates/harness/tests/ssh_transport_fixture.rs).
#
# Sets the ENTROPY_SSH_FIXTURE=1 gate and the /arboretum scratch locations,
# then runs the test under a wall-clock timeout. The test sets the fixture up
# itself and tears it down via its guard, so this wrapper adds no fixture
# lifecycle of its own.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/.." && pwd)
[ -d /arboretum ] || { echo "fixture: /arboretum is required (no /tmp fallback)" >&2; exit 1; }

export TMPDIR=/arboretum
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/arboretum/entropy-v040-target}
export ENTROPY_SSH_FIXTURE=1

timeout "${TIMEOUT:-600}" \
	cargo test --manifest-path "$REPO/crates/harness/Cargo.toml" \
	-p harness --test ssh_transport_fixture -- --nocapture