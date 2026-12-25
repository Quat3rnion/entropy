#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-tarball.sh OUTPUT_DIRECTORY}")"
cd "$root"
target="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
build="$(mktemp -d)"
trap 'rm -rf "$build"' EXIT

cargo build --locked --release -p entropy-cli -p entropy-server -p harness \
  --bin entropy-cli --bin entropy-server --bin entropy-experiment-worker
npm --prefix web ci --ignore-scripts
npm --prefix web run build
name="entropy-linux-$(uname -m)"
package="$build/$name"
install -d "$output" "$package/bin" "$package/web/dist" "$package/scripts" "$package/docs/evidence"
install -s "$target/release/entropy-server" "$package/bin/entropy-server"
install -s "$target/release/entropy-cli" "$package/bin/entropy"
install -s "$target/release/entropy-experiment-worker" "$package/bin/entropy-experiment-worker"
install -m 0755 scripts/{install,backup,restore}.sh scripts/backup-state.py "$package/scripts/"
install -m 0644 LICENSE NOTICE THIRD_PARTY_NOTICES.md INSTALL.md "$package/"
install -m 0644 docs/install.md "$package/docs/"
install -m 0644 docs/evidence/M8.2-reconcile.md "$package/docs/evidence/"
cp -a target/entropy-web/. "$package/web/dist/"
git describe --tags --always > "$package/VERSION"
tar -C "$build" -czf "$output/$name.tar.gz" "$name"
