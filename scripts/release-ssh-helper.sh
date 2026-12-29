#!/usr/bin/env bash
# Build and stage the Linux SSH helper for one architecture. The binary is
# built natively on a host of that architecture, its ELF machine is verified
# against the label, and it ships with an adjacent sha256 checksum:
#
#   <OUTPUT>/bin/ssh-helpers/<arch>/entropy-ssh-helper
#   <OUTPUT>/bin/ssh-helpers/<arch>/entropy-ssh-helper.sha256
#
# The checksum uses sha256sum format and verifies with sha256sum -c from the
# helper directory; the controller installation treats it as the local trust
# manifest for the helper binary.
#
#   ENTROPY_SSH_HELPER_SKIP_BUILD=1  test lane: no cargo build; the input
#                                     binary must already exist under
#                                     CARGO_TARGET_DIR/release.
set -euo pipefail

arch="${1:?Usage: release-ssh-helper.sh ARCH OUTPUT_DIRECTORY}"
output="$(realpath -m "${2:?Usage: release-ssh-helper.sh ARCH OUTPUT_DIRECTORY}")"
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
target="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
binary="$target/release/entropy-ssh-helper"

case "$arch" in
  x86_64|aarch64) ;;
  *) echo "Unsupported helper architecture: $arch" >&2; exit 1 ;;
esac
command -v readelf >/dev/null 2>&1 || {
  echo 'readelf from binutils is required to verify the helper architecture.' >&2
  exit 1
}

if [ "${ENTROPY_SSH_HELPER_SKIP_BUILD:-0}" = 1 ]; then
  [ -f "$binary" ] || { echo "Missing build input: $binary" >&2; exit 1; }
else
  # Native builds only: a cross-built binary can carry a wrong label.
  [ "$(uname -m)" = "$arch" ] || {
    echo "The $arch helper must be built on a $arch host (found $(uname -m))." >&2
    exit 1
  }
  cargo build --locked --release -p entropy-server --bin entropy-ssh-helper
fi

# Verify the artifact architecture from the ELF header. LC_ALL=C keeps the
# readelf labels stable across host locales.
machine="$(LC_ALL=C readelf -h "$binary" 2>/dev/null |
  sed -n 's/^[[:space:]]*Machine:[[:space:]]*//p')"
case "$arch:$machine" in
  x86_64:'Advanced Micro Devices X86-64') ;;
  aarch64:AArch64) ;;
  *) echo "The helper binary is not $arch (ELF machine: ${machine:-unreadable})." >&2
     exit 1 ;;
esac

dir="$output/bin/ssh-helpers/$arch"
install -d "$dir"
install -m 0755 "$binary" "$dir/entropy-ssh-helper"
( cd "$dir" && sha256sum entropy-ssh-helper > entropy-ssh-helper.sha256 )
chmod 0644 "$dir/entropy-ssh-helper.sha256"
echo "Staged $dir/entropy-ssh-helper with its sha256 checksum."