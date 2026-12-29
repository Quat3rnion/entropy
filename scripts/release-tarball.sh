#!/usr/bin/env bash
set -euo pipefail

# Build the Linux release tarball. The SSH helper tree must be staged
# beforehand with scripts/release-ssh-helper.sh for both architectures:
#
#   ENTROPY_SSH_HELPERS  directory holding bin/ssh-helpers/{x86_64,aarch64}/
#                        entropy-ssh-helper plus its .sha256 manifest. The
#                        checksums and ELF machines are verified here.
#   ENTROPY_TARBALL_SKIP_BUILD=1  test lane: no cargo or npm; the release
#                        binaries must exist under CARGO_TARGET_DIR/release
#                        and ENTROPY_TARBALL_WEB_DIST must point at a web dist.
root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-tarball.sh OUTPUT_DIRECTORY}")"
cd "$root"
target="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
helpers="${ENTROPY_SSH_HELPERS:?Set ENTROPY_SSH_HELPERS to the helper tree.}"
skip_build="${ENTROPY_TARBALL_SKIP_BUILD:-0}"
# Scratch base: an explicit TMPDIR (locally /arboretum), else the CI runner
# temp directory, else the mktemp default. Never assume a fixed path exists.
tmp_base="${TMPDIR:-${RUNNER_TEMP:-}}"
[ -n "$tmp_base" ] && [ -d "$tmp_base" ] || tmp_base=
if [ -n "$tmp_base" ]; then
  build="$(mktemp -d "$tmp_base/entropy-tarball.XXXXXX")"
else
  build="$(mktemp -d)"
fi
trap 'rm -rf "$build"' EXIT

if [ "$skip_build" = 1 ]; then
  web_dist="${ENTROPY_TARBALL_WEB_DIST:?Set ENTROPY_TARBALL_WEB_DIST for the test lane.}"
  for bin in entropy-server entropy-cli entropy-experiment-worker; do
    [ -f "$target/release/$bin" ] || {
      echo "Missing build input: $target/release/$bin" >&2
      exit 1
    }
  done
else
  cargo build --locked --release -p entropy-cli -p entropy-server -p harness \
    --bin entropy-cli --bin entropy-server --bin entropy-experiment-worker
  npm --prefix web ci --ignore-scripts
  npm --prefix web run build
  web_dist="target/entropy-web"
fi
name="entropy-linux-$(uname -m)"
package="$build/$name"
install -d "$output" "$package/bin" "$package/web/dist" "$package/scripts" "$package/docs/evidence"
if [ "$skip_build" = 1 ]; then
  # The test lane uses fixtures that strip cannot handle.
  install -m 0755 "$target/release/entropy-server" "$package/bin/entropy-server"
  install -m 0755 "$target/release/entropy-cli" "$package/bin/entropy"
  install -m 0755 "$target/release/entropy-experiment-worker" "$package/bin/entropy-experiment-worker"
else
  install -s "$target/release/entropy-server" "$package/bin/entropy-server"
  install -s "$target/release/entropy-cli" "$package/bin/entropy"
  install -s "$target/release/entropy-experiment-worker" "$package/bin/entropy-experiment-worker"
fi
command -v readelf >/dev/null 2>&1 || {
  echo 'readelf from binutils is required to verify the helper architectures.' >&2
  exit 1
}
for arch in x86_64 aarch64; do
  src="$helpers/bin/ssh-helpers/$arch"
  [ -f "$src/entropy-ssh-helper" ] && [ -f "$src/entropy-ssh-helper.sha256" ] || {
    echo "Missing helper input for $arch under $helpers" >&2
    exit 1
  }
  # Never use paths supplied by the manifest. Compare its entire contents
  # with the single canonical entry for the artifact we are packaging.
  ( cd "$src" && sha256sum entropy-ssh-helper | cmp -s - entropy-ssh-helper.sha256 ) || {
    echo "The $arch helper checksum manifest must name exactly entropy-ssh-helper and match its contents." >&2
    exit 1
  }
  machine="$(LC_ALL=C readelf -h "$src/entropy-ssh-helper" 2>/dev/null |
    sed -n 's/^[[:space:]]*Machine:[[:space:]]*//p')"
  case "$arch:$machine" in
    x86_64:'Advanced Micro Devices X86-64') ;;
    aarch64:AArch64) ;;
    *) echo "The helper for $arch is mislabeled (ELF machine: ${machine:-unreadable})." >&2
       exit 1 ;;
  esac
  install -D -m 0755 "$src/entropy-ssh-helper" "$package/bin/ssh-helpers/$arch/entropy-ssh-helper"
  install -D -m 0644 "$src/entropy-ssh-helper.sha256" \
    "$package/bin/ssh-helpers/$arch/entropy-ssh-helper.sha256"
done
install -m 0755 scripts/{install,backup,restore}.sh scripts/backup-state.py "$package/scripts/"
install -m 0644 LICENSE NOTICE THIRD_PARTY_NOTICES.md INSTALL.md "$package/"
install -m 0644 docs/install.md "$package/docs/"
install -m 0644 docs/evidence/M8.2-reconcile.md "$package/docs/evidence/"
cp -a "$web_dist/." "$package/web/dist/"
git describe --tags --always > "$package/VERSION"
tar -C "$build" -czf "$output/$name.tar.gz" "$name"
