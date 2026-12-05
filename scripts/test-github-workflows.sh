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

cat > "$workflow" <<'YAML'
jobs:
  build:
    steps:
      - run: |
          npm --prefix "$RUNNER_TEMP/tools" \
            install --no-save example@1.0.0
YAML
reject 'Use npm ci --ignore-scripts'

cat > "$workflow" <<'YAML'
jobs:
  build:
    steps:
      - run: npm --prefix tools/ci ci
YAML
reject 'Use npm ci --ignore-scripts'
sed -i 's/tools\/ci ci$/tools\/ci ci --ignore-scripts/' "$workflow"
check

cat > "$workflow" <<'YAML'
jobs:
  build:
    steps:
      - run: npm --prefix tools/ci ci --ignore-scripts=false
YAML
reject 'Use npm ci --ignore-scripts'
sed -i 's/--ignore-scripts=false/--ignore-scripts/' "$workflow"

mkdir "$scratch/scripts"
cp scripts/check-github-workflows.sh "$scratch/scripts/"
(
  cd "$scratch"
  git init -q
  printf 'ignore-scripts=true\nsave-exact=true\n' > .npmrc
  for range in '^1.2.3' '~1.2.3' '*' 'latest' '1.x' '1.2' '>=1.2.3'; do
    printf '{"devDependencies":{"example":"%s"}}\n' "$range" > package.json
    git add -N package.json
    if check > output 2>&1 || ! grep -Fq 'Pin example to an exact version' output; then
      echo "Expected package.json rejection: $range" >&2
      cat output >&2
      exit 1
    fi
  done
  printf '%s\n' '{"dependencies":{"example":"1.2.3-next.0"}}' > package.json
  printf '%s\n' 'npm i -g example@1.2.3' > scripts/release-fixture.sh
  git add -N scripts/release-fixture.sh
  if check > output 2>&1 || ! grep -Fq 'scripts/release-fixture.sh: Use npm ci --ignore-scripts' output; then
    echo 'Expected release script rejection.' >&2
    cat output >&2
    exit 1
  fi
  printf '%s\n' 'npm ci --ignore-scripts' > scripts/release-fixture.sh
  check

  mkdir packaging
  cat > packaging/deny.toml <<'TOML'
[advisories]
ignore = [{ id = "RUSTSEC-2026-0001", reason = "Fixture only." }]
TOML
  if check > output 2>&1 || ! grep -Fq 'Advisory exceptions require an id, reason, and expiry date' output; then
    echo 'Expected advisory exception without an expiry date to fail.' >&2
    cat output >&2
    exit 1
  fi

  cat > packaging/deny.toml <<'TOML'
[advisories]
ignore = [{ crate = "example@1.2.3", reason = "Fixture only." }]
TOML
  cat > packaging/dependency-yank-exceptions.toml <<'TOML'
[[exceptions]]
id = "example@1.2.3"
expiry = "2000-01-01"
TOML
  if check > output 2>&1 || ! grep -Fq 'Yank exception for example@1.2.3 expired' output; then
    echo 'Expected expired yank exception to fail.' >&2
    cat output >&2
    exit 1
  fi
  sed -i 's/2000-01-01/2999-01-01/' packaging/dependency-yank-exceptions.toml
  check
)
