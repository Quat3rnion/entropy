#!/usr/bin/env bash
# Pin the compiler used by both the CI smoke test and the release job.
# Digest: microsoft/winget-pkgs manifests/n/NSIS/NSIS/3.13/NSIS.NSIS.installer.yaml
set -euo pipefail
work="$(mktemp -d "$(cygpath -u "${RUNNER_TEMP:?}")/nsis.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT
digest=db9a1038bbc0e53fef24f423fd609979bd578e942f1be1198db186d1c42652a3
curl --fail --location --retry 3 --proto '=https' --proto-redir '=https' \
  'https://downloads.sourceforge.net/project/nsis/NSIS%203/3.13/nsis-3.13-setup.exe' \
  -o "$work/setup.exe"
printf '%s  %s\n' "$digest" "$work/setup.exe" | sha256sum --check -
MSYS_NO_PATHCONV=1 "$work/setup.exe" /S
compiler='/c/Program Files (x86)/NSIS'
test -f "$compiler/makensis.exe"
cygpath -w "$compiler" >> "${GITHUB_PATH:?}"
