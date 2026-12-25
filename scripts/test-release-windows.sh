#!/usr/bin/env bash
# Test the Windows packaging lane on any host. The build is stubbed with
# fake executables (ENTROPY_WINDOWS_SKIP_BUILD=1), so the staged layout the
# desktop expects -- entropy-server.exe and controller/web/index.html beside
# entropy-desktop.exe -- is checked without a Windows toolchain. The NSIS
# compile is not_run unless makensis is installed; when it is, the installer
# is compiled and inspected with 7z.
set -euo pipefail
cd "$(dirname "$0")/.."

if grep -Eq 'NSISdl::download|ExecWait' packaging/windows/entropy.nsi; then
  echo 'The installer must not download and run an unchecked executable.' >&2
  exit 1
fi

# The uninstall must refuse a running app instead of reporting false success.
# A real uninstall needs Windows, so check the source contract here.
if ! grep -Fq 'FindWindow $R0 "" "Entropy"' packaging/windows/entropy.nsi; then
  echo 'The uninstall must check for a running app window.' >&2
  exit 1
fi
if ! awk '
  /^Section Uninstall/ { uninstall = 1 }
  uninstall && /IfFileExists .*entropy-desktop.exe.*uninstall_failed/ { desktop = 1 }
  uninstall && /IfFileExists .*entropy-server.exe.*uninstall_failed/ { server = 1 }
  uninstall && /Delete .*Uninstall Entropy.exe/ { retry = desktop && server }
  END { exit !retry }
' packaging/windows/entropy.nsi; then
  echo 'Check both executables before deleting the uninstaller.' >&2
  exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-windows-test.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

stage="$scratch/stage"
target="$scratch/target"
web="$scratch/web-dist"
out="$scratch/out"
mkdir -p "$target/release" "$web" "$out"
printf 'MZ-fake-server' > "$target/release/entropy-server.exe"
printf 'MZ-fake-desktop' > "$target/release/entropy-desktop.exe"
printf '<!doctype html>' > "$web/index.html"

run_lane() {
  ENTROPY_WINDOWS_SKIP_BUILD=1 \
    ENTROPY_WINDOWS_STAGE_DIR="$stage" \
    ENTROPY_WINDOWS_WEB_DIST="$web" \
    CARGO_TARGET_DIR="$target" \
    ENTROPY_RELEASE_TAG="$1" \
    bash scripts/release-windows.sh "$2"
}

# The tag gates the installer version.
if run_lane "main" "$out" > "$scratch/reject" 2>&1; then
  echo 'Expected a non-version tag to be rejected.' >&2
  cat "$scratch/reject" >&2
  exit 1
fi
grep -Fq 'not a version' "$scratch/reject" || {
  echo 'Expected the rejection to name the tag problem.' >&2
  exit 1
}

# A missing staged input fails instead of shipping a partial package.
rm "$target/release/entropy-server.exe"
if run_lane "v9.9.9" "$out" > "$scratch/reject" 2>&1; then
  echo 'Expected a missing entropy-server.exe to fail the lane.' >&2
  cat "$scratch/reject" >&2
  exit 1
fi
printf 'MZ-fake-server' > "$target/release/entropy-server.exe"

run_lane "v9.9.9" "$out"

# The staged layout is the contract crates/desktop/src/win.rs checks.
for file in entropy-desktop.exe entropy-server.exe controller/web/index.html \
            LICENSE NOTICE THIRD_PARTY_NOTICES.md icon.ico; do
  [ -s "$stage/$file" ] || {
    echo "Missing staged file: $file" >&2
    exit 1
  }
done
[ -s "$stage/controller/web/index.html" ]
grep -q doctype "$stage/controller/web/index.html"

# Without the override the lane must stage the repository's fixed panel build
# output, target/entropy-web, byte for byte.
default_panel="$scratch/repo/target/entropy-web"
mkdir -p "$default_panel"
cp --parents scripts/release-windows.sh LICENSE NOTICE THIRD_PARTY_NOTICES.md \
  crates/desktop/icons/icon.ico packaging/windows/entropy.nsi "$scratch/repo/"
printf '<!doctype html> default panel fixture\n' > "$default_panel/index.html"
ENTROPY_WINDOWS_SKIP_BUILD=1 \
  ENTROPY_WINDOWS_STAGE_DIR="$stage" \
  CARGO_TARGET_DIR="$target" \
  ENTROPY_RELEASE_TAG="v9.9.9" \
  bash "$scratch/repo/scripts/release-windows.sh" "$out"
cmp -s "$stage/controller/web/index.html" "$default_panel/index.html" || {
  echo 'The default lane did not stage target/entropy-web.' >&2
  exit 1
}

if command -v makensis > /dev/null 2>&1; then
  # The lane compiled the installer above; inspect it when a tool exists.
  [ -s "$out/entropy-windows-x86_64-setup.exe" ] || {
    echo 'Expected a compiled installer.' >&2
    exit 1
  }
  if command -v 7z > /dev/null 2>&1; then
    7z x -y -o"$scratch/extract" "$out/entropy-windows-x86_64-setup.exe" \
      > "$scratch/7z" || {
      echo 'Expected 7z to read the NSIS installer.' >&2
      cat "$scratch/7z" >&2
      exit 1
    }
    [ -f "$scratch/extract/Uninstall Entropy.exe" ] || {
      echo 'Expected the uninstaller inside the installer.' >&2
      exit 1
    }
  fi
else
  printf 'NSIS compile: not_run (makensis not installed).\n'
fi
echo 'Windows packaging lane OK.'
