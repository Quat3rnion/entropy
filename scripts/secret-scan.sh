#!/usr/bin/env bash
# Scan Git history for secrets. Findings are redacted.
# Usage: secret-scan.sh [BASE..HEAD]. Without a range, scan all history of HEAD.
# Known test values are in .gitleaksignore, one exact fingerprint per line.
# GITLEAKS selects an installed scanner. Without it, the script downloads the
# pinned release (Linux x86_64) and checks its SHA-256 sum.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

version=8.30.1
sha256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
range="${1:-HEAD}"

# gitleaks reports success when git cannot read the range. Check it first.
[[ "$range" != -* && "$range" != *' '* && "$range" != ..* && "$range" != *.. ]] || { echo "Not a commit range: $range" >&2; exit 2; }
[[ "$(git rev-parse --is-shallow-repository)" == false ]] || {
  echo 'The secret scan needs the complete history.' >&2
  exit 2
}
git rev-list --count "$range" -- > /dev/null

gitleaks="${GITLEAKS:-}"
if [[ -z "$gitleaks" ]]; then
  scratch="$(mktemp -d)"
  trap 'rm -rf -- "$scratch"' EXIT
  archive="gitleaks_${version}_linux_x64.tar.gz"
  curl --fail --silent --show-error --location \
    "https://github.com/gitleaks/gitleaks/releases/download/v$version/$archive" \
    --output "$scratch/$archive"
  printf '%s  %s\n' "$sha256" "$scratch/$archive" | sha256sum --check
  tar -xzf "$scratch/$archive" -C "$scratch" gitleaks
  gitleaks="$scratch/gitleaks"
fi

# remerge adds the lines that a merge commit itself wrote.
"$gitleaks" git --redact --no-banner --log-opts="--full-history --diff-merges=remerge $range" .
