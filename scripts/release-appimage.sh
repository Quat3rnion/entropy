#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-appimage.sh OUTPUT_DIRECTORY}")"
cli="${ENTROPY_TAURI_CLI:?Set ENTROPY_TAURI_CLI to the locked Tauri CLI script.}"
cd "$root"
CARGO_TARGET_DIR="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
export CARGO_TARGET_DIR
input=crates/desktop/bundle-input
test ! -e "$input"
mkdir "$input"
trap 'rm -rf "$root/$input"' EXIT
cargo build --locked --release -p entropy-server -p harness \
  --bin entropy-server --bin entropy-experiment-worker
triple="$(rustc --print host-tuple)"
install -s "$CARGO_TARGET_DIR/release/entropy-server" "$input/entropy-server-$triple"
install -s "$CARGO_TARGET_DIR/release/entropy-experiment-worker" "$input/entropy-experiment-worker-$triple"
npm --prefix web ci --ignore-scripts
npm --prefix web run build
cd crates/desktop
config=(--config tauri.appimage.conf.json)
tag="${ENTROPY_RELEASE_TAG:-${CI_COMMIT_TAG:-}}"
if [ -n "$tag" ]; then
  config+=(--config "$(node -p 'JSON.stringify({version: process.argv[1]})' "${tag#v}")")
fi
XDG_CACHE_HOME="${XDG_CACHE_HOME:-$(dirname "$cli")/.cache}" \
  node "$cli" build --ci --no-sign --features native,tauri/tray-icon "${config[@]}" -- --locked
install -d "$output"
set -- "$CARGO_TARGET_DIR"/release/bundle/appimage/*.AppImage
[ "$#" -eq 1 ] && [ -f "$1" ]
work=$(mktemp -d)
trap 'rm -rf "$root/$input" "$work"' EXIT
(cd "$work" && "$1" --appimage-extract >/dev/null)
bash "$root/scripts/pack-appimage.sh" "$1" "$work/squashfs-root" "$output/entropy-$(uname -m).AppImage"
