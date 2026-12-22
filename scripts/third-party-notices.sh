#!/usr/bin/env bash
# Generate the notices from the locked Rust graph and the shipped panel modules.
set -euo pipefail
cd "$(dirname "$0")/.."
mode="${1:-write}"
case "$mode" in write|--check) ;; *) echo 'Usage: third-party-notices.sh [--check]' >&2; exit 2 ;; esac
about="${CARGO_ABOUT:-cargo-about}"
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT

generate() {
  "$about" about generate --fail --frozen --format json --config packaging/about.toml "$@"
}
generate --manifest-path crates/server/Cargo.toml \
  --target x86_64-unknown-linux-gnu > "$scratch/server.json"
generate --manifest-path crates/cli/Cargo.toml \
  --target x86_64-unknown-linux-gnu > "$scratch/cli.json"
generate --manifest-path crates/desktop/Cargo.toml --features native \
  --target x86_64-unknown-linux-gnu > "$scratch/desktop.json"
generate --manifest-path crates/server/Cargo.toml \
  --target aarch64-linux-android --target x86_64-linux-android > "$scratch/phone.json"
generate --manifest-path crates/desktop/Cargo.toml --features mobile \
  --target aarch64-linux-android --target x86_64-linux-android > "$scratch/app.json"

{
  cat <<'EOF'
# Third-party notices

These notices cover dependencies in the Entropy release binaries and web
panel. They do not change the licences of those dependencies or the licence
of Entropy itself. To regenerate this file, install cargo-about 0.9.3 and
run `cargo fetch --locked`, `npm --prefix web ci --ignore-scripts`, and
`bash scripts/third-party-notices.sh`.

The container image's Debian packages have their own notices in `/usr/share/doc`.

## Rust packages

The groups below list the applicable licence terms for the locked Linux and
Android release builds. Build-only and test-only dependencies are excluded.
EOF
  jq -sr '
    [.[] | .licenses[] | {id, text, used_by: [.used_by[].crate | select(.source != null or .name == "tiny_http") |
        "\(.name) \(.version)"]} | select(.used_by | length > 0)]
    | map(.text |= (gsub("\r\n"; "\n") | sub("[ \t\n]+$"; "")))
    | group_by([.id, .text])
    | .[]
    | "\n### \(.[0].id)\n\n\(map(.used_by[]) | unique | join(", "))\n\n" +
      ((.[0].text | rtrimstr("\n") | split("\n") |
        map(gsub("\t"; "    ") | sub("[\r ]+$"; "") |
          if length > 0 then "    " + . else "" end) | join("\n")) + "\n")
  ' "$scratch/server.json" "$scratch/cli.json" "$scratch/desktop.json" "$scratch/phone.json" "$scratch/app.json"
  (
    cd web
    node ../scripts/web-release-notices.mjs
  )
  cat <<'EOF'
## Android native Git transport

The Android package includes separate Git 2.56.1 programs under GPL-2.0-only.
Git's HTTPS helper uses curl 8.23.0 and OpenSSL 4.1.0. The APK has their
licence texts and source information in `assets/third-party/`.
Get the matching [Git source archive](https://github.com/Quat3rnion/entropy/releases)
from the same release as the APK: `entropy-android-git-source.tar.gz`.
It contains the upstream archives, the Android transport patch, and the
build script. Verify the archive with `SHA256SUMS` before you extract it.
EOF
} > "$scratch/THIRD_PARTY_NOTICES.md"

if [ "$mode" = --check ]; then
  if ! cmp -s THIRD_PARTY_NOTICES.md "$scratch/THIRD_PARTY_NOTICES.md"; then
    echo 'The third-party notices are stale. Run scripts/third-party-notices.sh.' >&2
    exit 1
  fi
else
  install -m 0644 "$scratch/THIRD_PARTY_NOTICES.md" THIRD_PARTY_NOTICES.md
fi
