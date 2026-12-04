#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-workflow-test.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT
workflow="$scratch/workflow.yml"

check() {
  bash scripts/check-github-workflows.sh "$workflow"
}

reject() {
  local diagnostic="$1"
  if check > "$scratch/output" 2>&1 || ! grep -Fq "$diagnostic" "$scratch/output"; then
    echo "Expected workflow rejection: $diagnostic" >&2
    cat "$scratch/output" >&2
    return 1
  fi
}

cat > "$workflow" <<'YAML'
jobs:
  build:
    steps:
      - 'uses': 'actions/checkout@v7'
YAML
reject 'full commit SHA'

sed -i 's/@v7/@4d101475d8b20a2381f78447822ac1eab6504dd8a/' "$workflow"
reject 'full commit SHA'

cat > "$workflow" <<'YAML'
jobs:
  release:
    uses: org/repo/.github/workflows/release.yml@main
YAML
reject 'full commit SHA'

cat > "$workflow" <<'YAML'
jobs:
  publish:
    permissions: {attestations: write, id-token: write}
    steps:
      - if: ${{ github.event.repository.private == false }}
        uses: actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8
      - run: cosign sign --yes example
YAML
reject 'public repository gate'

sed -i '/      - run: cosign/i\      - if: github.event.repository.private == false' "$workflow"
sed -i 's/^      - run: cosign/        run: cosign/' "$workflow"
check

sed -i "s/if: github.event.repository.private == false$/& || github.event_name == 'push'/" "$workflow"
reject 'public repository gate'

sed -i '/if: .* || /s/ ||.*//; /if: .* }}/d; s/^        uses:/      - uses:/' "$workflow"
reject 'public repository gate'

cat > "$workflow" <<'YAML'
jobs:
  publish:
    if: github.event.repository.private == false
    permissions:
      id-token: write
    steps:
      - run: cosign sign --yes example
YAML
check

cat > "$workflow" <<'YAML'
jobs:
  browser:
    steps:
      - run: npm run test:browser
YAML
reject 'only on a local host'
