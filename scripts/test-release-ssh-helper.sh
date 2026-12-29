#!/usr/bin/env bash
# Test the Linux SSH helper packaging lanes on any host. The helper and
# tarball builds are stubbed with minimal ELF fixtures
# (ENTROPY_SSH_HELPER_SKIP_BUILD=1, ENTROPY_TARBALL_SKIP_BUILD=1), so the
# staged layout the controller expects -- bin/ssh-helpers/{x86_64,aarch64}/
# entropy-ssh-helper with an adjacent entropy-ssh-helper.sha256 -- and the
# architecture and checksum verification are checked without a cross toolchain.
set -euo pipefail
cd "$(dirname "$0")/.."

scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-ssh-helper-test.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT
target="$scratch/target"
mkdir -p "$target/release"

fail() {
  echo "$1" >&2
  exit 1
}

# Write a minimal ELF64 header with the given e_machine value. readelf reads
# the Machine line from this header, and it stands in for a real binary.
# Usage: gen_elf MACHINE PATH
gen_elf() {
  python3 - "$1" "$2" <<'PY'
import struct, sys
machine = int(sys.argv[1], 0)
hdr = b'\x7fELF' + bytes([2, 1, 1, 0]) + b'\x00' * 8
hdr += struct.pack('<HHIQQQIHHHHHH', 2, machine, 1, 0, 0, 0, 0, 64, 56, 0, 64, 0, 0)
with open(sys.argv[2], 'wb') as out:
    out.write(hdr)
PY
}

build_helper() { # build_helper ARCH OUTPUT_BINARY_PATH
  ENTROPY_SSH_HELPER_SKIP_BUILD=1 CARGO_TARGET_DIR="$target" \
    bash scripts/release-ssh-helper.sh "$1" "$2"
}

# 1. The helper lane stages one architecture with a working checksum.
gen_elf 0x3e "$target/release/entropy-ssh-helper"
build_helper x86_64 "$scratch/helpers-x86_64"
dir="$scratch/helpers-x86_64/bin/ssh-helpers/x86_64"
[ -x "$dir/entropy-ssh-helper" ] || fail 'The staged helper is not executable.'
[ -f "$dir/entropy-ssh-helper.sha256" ] || fail 'The helper checksum file is missing.'
grep -Eq '^[0-9a-f]{64}  entropy-ssh-helper$' "$dir/entropy-ssh-helper.sha256" \
  || fail 'The helper manifest must name exactly entropy-ssh-helper.'
( cd "$dir" && sha256sum -c entropy-ssh-helper.sha256 > /dev/null ) \
  || fail 'The staged helper checksum does not verify.'

gen_elf 0xb7 "$target/release/entropy-ssh-helper"
build_helper aarch64 "$scratch/helpers-aarch64"
dir="$scratch/helpers-aarch64/bin/ssh-helpers/aarch64"
[ -x "$dir/entropy-ssh-helper" ] || fail 'The staged aarch64 helper is not executable.'
( cd "$dir" && sha256sum -c entropy-ssh-helper.sha256 > /dev/null ) \
  || fail 'The staged aarch64 helper checksum does not verify.'

# 2. A binary whose ELF machine does not match the label is rejected.
gen_elf 0xb7 "$target/release/entropy-ssh-helper"
if build_helper x86_64 "$scratch/reject" > "$scratch/reject.log" 2>&1; then
  fail 'Expected a mislabeled helper to be rejected.'
fi
grep -Eiq 'architecture|machine' "$scratch/reject.log" \
  || { cat "$scratch/reject.log" >&2; fail 'The rejection must name the architecture problem.'; }

# 3. An unknown architecture and a missing build input both fail.
gen_elf 0x3e "$target/release/entropy-ssh-helper"
if build_helper riscv64 "$scratch/reject" > "$scratch/reject.log" 2>&1; then
  fail 'Expected an unsupported architecture to be rejected.'
fi
rm "$target/release/entropy-ssh-helper"
if build_helper x86_64 "$scratch/reject" > "$scratch/reject.log" 2>&1; then
  fail 'Expected a missing build input to fail the lane.'
fi

# 4. The tarball lane ships both helpers with their checksums, and the
#    extracted tree installs them next to the controller.
gen_elf 0x3e "$target/release/entropy-ssh-helper"
build_helper x86_64 "$scratch/helpers-x86_64"
gen_elf 0xb7 "$target/release/entropy-ssh-helper"
build_helper aarch64 "$scratch/helpers-aarch64"
helpers="$scratch/helpers"
install -d "$helpers/bin/ssh-helpers"
cp -a "$scratch/helpers-x86_64/bin/ssh-helpers/x86_64" "$helpers/bin/ssh-helpers/"
cp -a "$scratch/helpers-aarch64/bin/ssh-helpers/aarch64" "$helpers/bin/ssh-helpers/"

gen_elf 0x3e "$target/release/entropy-server"
gen_elf 0x3e "$target/release/entropy-cli"
gen_elf 0x3e "$target/release/entropy-experiment-worker"
web="$scratch/web-dist"
mkdir -p "$web"
printf '<!doctype html>' > "$web/index.html"
mkdir -p "$scratch/out"

run_tarball() { # run_tarball HELPERS_TREE OUT_DIR
  ENTROPY_TARBALL_SKIP_BUILD=1 CARGO_TARGET_DIR="$target" \
    ENTROPY_TARBALL_WEB_DIST="$web" ENTROPY_SSH_HELPERS="$1" \
    bash scripts/release-tarball.sh "$2"
}

run_tarball "$helpers" "$scratch/out"
name="entropy-linux-$(uname -m)"
listing="$(tar -tzf "$scratch/out/$name.tar.gz")"
# grep without -q: it reads the whole listing, so tar never sees SIGPIPE
# under pipefail and a match cannot fail spuriously.
has_path() {
  printf '%s\n' "$listing" | grep -Fx "$1" > /dev/null
}
has_path "$name/bin/ssh-helpers/x86_64/entropy-ssh-helper" \
  || fail 'The tarball must carry the x86_64 helper.'
has_path "$name/bin/ssh-helpers/aarch64/entropy-ssh-helper" \
  || fail 'The tarball must carry the aarch64 helper.'
has_path "$name/bin/ssh-helpers/x86_64/entropy-ssh-helper.sha256" \
  || fail 'The tarball must carry the x86_64 helper checksum.'
has_path "$name/bin/ssh-helpers/aarch64/entropy-ssh-helper.sha256" \
  || fail 'The tarball must carry the aarch64 helper checksum.'

extract="$scratch/extract"
mkdir -p "$extract"
tar -xzf "$scratch/out/$name.tar.gz" -C "$extract" --one-top-level 2>/dev/null \
  || tar -xzf "$scratch/out/$name.tar.gz" -C "$extract"
root="$extract/$name"
[ -d "$extract/$name" ] || root="$extract"
for arch in x86_64 aarch64; do
  ( cd "$root/bin/ssh-helpers/$arch" && sha256sum -c entropy-ssh-helper.sha256 > /dev/null ) \
    || fail "The extracted $arch helper checksum does not verify."
  grep -Eq '^[0-9a-f]{64}  entropy-ssh-helper$' "$root/bin/ssh-helpers/$arch/entropy-ssh-helper.sha256" \
    || fail "The extracted $arch helper manifest must name exactly entropy-ssh-helper."
  LC_ALL=C readelf -h "$root/bin/ssh-helpers/$arch/entropy-ssh-helper" \
    | grep -Eq 'Machine:[[:space:]]*(Advanced Micro Devices X86-64|AArch64)' \
    || fail "The extracted $arch helper is not a valid Linux ELF."
done

PREFIX="$scratch/prefix" ENTROPY_SKIP_SYSTEM=1 ENTROPY_STATE_DIR="$scratch/state" \
  bash "$root/scripts/install.sh" > "$scratch/install.log" 2>&1 \
  || { cat "$scratch/install.log" >&2; fail 'The install script failed on the tarball layout.'; }
for arch in x86_64 aarch64; do
  [ -x "$scratch/prefix/bin/ssh-helpers/$arch/entropy-ssh-helper" ] \
    || fail "The install must place bin/ssh-helpers/$arch/entropy-ssh-helper next to the controller."
  [ -f "$scratch/prefix/bin/ssh-helpers/$arch/entropy-ssh-helper.sha256" ] \
    || fail "The install must place the $arch helper checksum."
done

# 5. A tampered helper fails the tarball instead of shipping a bad manifest.
tampered="$scratch/helpers-tampered"
cp -a "$helpers" "$tampered"
printf 'x' >> "$tampered/bin/ssh-helpers/aarch64/entropy-ssh-helper"
if run_tarball "$tampered" "$scratch/out-tampered" > "$scratch/tampered.log" 2>&1; then
  fail 'Expected a tampered helper to fail the tarball.'
fi
grep -Eiq 'checksum' "$scratch/tampered.log" \
  || { cat "$scratch/tampered.log" >&2; fail 'The tamper rejection must name the checksum.'; }

# 6. A missing architecture fails instead of shipping a partial package.
partial="$scratch/helpers-partial"
cp -a "$helpers" "$partial"
rm -rf "$partial/bin/ssh-helpers/aarch64"
if run_tarball "$partial" "$scratch/out-partial" > "$scratch/partial.log" 2>&1; then
  fail 'Expected a missing helper architecture to fail the tarball.'
fi
if run_tarball "$scratch/no-such-dir" "$scratch/out-missing" > "$scratch/missing.log" 2>&1; then
  fail 'Expected a missing helper tree to fail the tarball.'
fi

# 7. A manifest that verifies against an arbitrary sibling still fails: it
#    must name exactly entropy-ssh-helper.
sibling="$scratch/helpers-sibling"
cp -a "$helpers" "$sibling"
sib_dir="$sibling/bin/ssh-helpers/aarch64"
cp "$sib_dir/entropy-ssh-helper" "$sib_dir/sibling-copy"
printf '%s  sibling-copy\n' \
  "$(sha256sum "$sib_dir/sibling-copy" | cut -d' ' -f1)" \
  > "$sib_dir/entropy-ssh-helper.sha256"
( cd "$sib_dir" && sha256sum -c entropy-ssh-helper.sha256 > /dev/null ) \
  || fail 'The sibling manifest should verify on its own terms.'
if run_tarball "$sibling" "$scratch/out-sibling" > "$scratch/sibling.log" 2>&1; then
  fail 'Expected a sibling-named manifest to fail the tarball.'
fi
grep -Fq 'must name exactly entropy-ssh-helper' "$scratch/sibling.log" \
  || { cat "$scratch/sibling.log" >&2; fail 'The sibling rejection must name the manifest problem.'; }

( cd "$sib_dir" && sha256sum entropy-ssh-helper >> entropy-ssh-helper.sha256 )
if run_tarball "$sibling" "$scratch/out-multiple" > "$scratch/multiple.log" 2>&1; then
  fail 'Expected a manifest with an extra file to fail the tarball.'
fi

echo 'SSH helper packaging lanes OK.'
