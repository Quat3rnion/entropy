#!/usr/bin/env bash
# Regression: the controller client reproduces from clean sources with no
# tracked generated output, and the published types resolve from an installed
# consumer.
#
# Usage: bash test/clean-build.sh   (run from clients/ts or anywhere)
#
# Contract input: by default the pipeline regenerates the contract with
#   cargo run --locked -p harness --example generate_openapi   (repo root)
#   and reads target/entropy-contracts/openapi.json from there.
# On a shared host, run cargo stages under the build gate (build-gate.sh).
set -euo pipefail
cd "$(dirname "$0")/.."

SCRATCH=$(mktemp -d "${TMPDIR:-/arboretum}/entropy-ts.XXXXXX")
trap 'rm -rf -- "$SCRATCH"' EXIT
CONSUMER=$SCRATCH/consumer
PACK=$SCRATCH/pack
rm -rf dist
mkdir -p "$PACK"

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# 1. Do not let stale generated source mask a broken consumer import.
[ ! -e src/generated.ts ] || fail "src/generated.ts present; the build must not depend on a local generated copy"

# 2. Clean dependency install from the lockfile.
npm ci --ignore-scripts

# 3. Tests pass with no generated files present at all.
npm test

# 4. Generation writes declarations into the ignored dist directory.
bun run generate
[ -f dist/generated.d.ts ] || fail "generate did not write dist/generated.d.ts"

# 5. Build regenerates and type-checks the published surface.
npm run build
for f in dist/index.js dist/index.d.ts dist/sse.js dist/sse.d.ts dist/generated.d.ts; do
  [ -f "$f" ] || fail "build did not emit $f"
done

# 6. The packed package resolves from a clean consumer: strict tsc against
#    the installed types, then a runtime import of the published entry.
TARBALL=$(npm pack --pack-destination "$PACK" | tail -n 1)
TSC="$PWD/node_modules/.bin/tsc"
mkdir -p "$CONSUMER"
cd "$CONSUMER"
printf '{"name":"consumer","type":"module"}\n' > package.json
mkdir -p node_modules/@entropy/controller-client
tar -xzf "$PACK/$TARBALL" --strip-components=1 -C node_modules/@entropy/controller-client

cat > tsconfig.json <<'EOF'
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "NodeNext",
    "moduleResolution": "NodeNext",
    "strict": true,
    "noEmit": true,
    "lib": ["ES2022", "DOM", "DOM.Iterable"]
  },
  "include": ["consumer.ts"]
}
EOF

cat > consumer.ts <<'EOF'
import { Client } from "@entropy/controller-client";
import type { components } from "@entropy/controller-client";

const client = new Client({ url: "http://127.0.0.1:9/" });
const request: components["schemas"]["ChatRequest"] = { project_id: "alpha", input: "hi" };

async function main(): Promise<void> {
  const projects = await client.projects();
  void projects.length;
  for await (const event of client.chat(request)) {
    void event.event;
  }
}
void main();
EOF

"$TSC" -p tsconfig.json \
  || fail "consumer type check failed: published types do not resolve"

cat > runtime-check.mjs <<'EOF'
import * as mod from "@entropy/controller-client";
if (typeof mod.Client !== "function") {
  console.error("published runtime entry is missing Client");
  process.exit(1);
}
console.log("consumer runtime entry ok");
EOF
node runtime-check.mjs || fail "consumer runtime check failed"

printf 'clean-build regression passed\n'
