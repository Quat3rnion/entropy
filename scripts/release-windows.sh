#!/usr/bin/env bash
# Build the Windows desktop package: stage entropy-desktop.exe with the
# bundled controller beside it and compile the per-user NSIS installer.
# Mirrors release-tarball.sh. The staged layout is the contract
# crates/desktop/src/win.rs checks: entropy-server.exe next to the desktop
# executable and the web UI at <resource dir>/controller/web/index.html.
#
#   ENTROPY_WINDOWS_SKIP_BUILD=1  test lane: no cargo or npm; the inputs
#                                 must already exist under CARGO_TARGET_DIR
#                                 and in the panel build output directory.
#   ENTROPY_WINDOWS_WEB_DIST      panel build directory (test lane only).
#                                 The panel build always writes the fixed
#                                 target/entropy-web, independent of
#                                 CARGO_TARGET_DIR.
#   ENTROPY_WINDOWS_STAGE_DIR     keep a copy of the staged tree there.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-windows.sh OUTPUT_DIRECTORY}")"
cd "$root"
target="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
web_dist="${ENTROPY_WINDOWS_WEB_DIST:-target/entropy-web}"
version="${ENTROPY_RELEASE_TAG:?Set ENTROPY_RELEASE_TAG to the release tag.}"
version="${version#v}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || {
  echo "The release tag is not a version: $ENTROPY_RELEASE_TAG" >&2
  exit 1
}
numeric="${version%%-*}"

skip_build="${ENTROPY_WINDOWS_SKIP_BUILD:-0}"
if [ "$skip_build" = 1 ]; then
  for file in "$target/release/entropy-server.exe" \
              "$target/release/entropy-desktop.exe" \
              "$web_dist/index.html"; do
    [ -f "$file" ] || { echo "Missing build input: $file" >&2; exit 1; }
  done
else
  cargo build --locked --release -p entropy-server
  cargo build --locked --release -p entropy-desktop --features native
  npm --prefix web ci --ignore-scripts
  npm --prefix web run build
fi

if command -v cygpath >/dev/null 2>&1; then
  export TMPDIR="$(cygpath -u "${RUNNER_TEMP:-${TEMP:?}}")"
  if ! command -v makensis >/dev/null 2>&1; then
    export PATH="$PATH:/c/Program Files (x86)/NSIS"
  fi
fi
name="entropy-windows-x86_64"
build="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-windows.XXXXXX")"
stage="$build/$name"
cleanup() {
  if [ -n "${ENTROPY_WINDOWS_STAGE_DIR:-}" ]; then
    install -d "$ENTROPY_WINDOWS_STAGE_DIR"
    cp -a "$stage/." "$ENTROPY_WINDOWS_STAGE_DIR/"
  fi
  rm -rf "$build"
}
trap cleanup EXIT

install -d "$stage/controller/web"
install -m 0755 "$target/release/entropy-desktop.exe" "$stage/"
install -m 0755 "$target/release/entropy-server.exe" "$stage/"
cp -a "$web_dist/." "$stage/controller/web/"
install -m 0644 LICENSE NOTICE THIRD_PARTY_NOTICES.md "$stage/"
install -m 0644 crates/desktop/icons/icon.ico "$stage/"

installer="$output/$name-setup.exe"
if command -v makensis > /dev/null 2>&1; then
  # Git Bash needs cygpath for the Windows paths NSIS expects, and its
  # /D switches need MSYS_NO_PATHCONV. The Linux build only knows -D.
  to_windows() {
    if command -v cygpath > /dev/null 2>&1; then
      cygpath -w "$1"
    else
      printf '%s\n' "$1"
    fi
  }
  if command -v cygpath > /dev/null 2>&1; then
    switch=/D
    export MSYS_NO_PATHCONV=1
  else
    switch=-D
  fi
  install -d "$output"
  makensis \
    "$switch"'STAGE_DIR='"$(to_windows "$stage")" \
    "$switch"'INSTALLER='"$(to_windows "$installer")" \
    "$switch"'APP_VERSION='"$numeric" \
    "$switch"'VERSION_STR='"$version" \
    packaging/windows/entropy.nsi
  [ -s "$installer" ] || {
    echo "The NSIS compile did not produce $installer" >&2
    exit 1
  }
elif [ "$skip_build" = 1 ]; then
  printf 'NSIS compile: not_run (makensis not installed).\n'
else
  echo 'makensis is not installed; the release lane needs it.' >&2
  exit 1
fi
