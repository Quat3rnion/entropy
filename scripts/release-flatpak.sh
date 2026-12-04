#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-flatpak.sh OUTPUT_DIRECTORY}")"
cd "$root"
scratch="${ENTROPY_FLATPAK_BUILD_DIR:-$(mktemp -d)}"
scratch="$(realpath -m "$scratch")"
mkdir -p "$scratch/source" "$output"
if [ -z "${ENTROPY_FLATPAK_BUILD_DIR:-}" ]; then
  trap 'rm -rf "$scratch"' EXIT
fi
manifest=software.lumina.Entropy.yml
cp "packaging/flatpak/$manifest" "$scratch/$manifest"

# Copy only release sources. Vendoring and package downloads happen before
# flatpak-builder, whose compile step has no network permission.
tar --exclude='web/dist' --exclude='web/node_modules' \
    --exclude='crates/desktop/bundle-input' --exclude='crates/desktop/gen/android' \
    -cf - Cargo.toml Cargo.lock LICENSE THIRD_PARTY_NOTICES.md crates docs clients/ts/src sdk web packaging/flatpak |
  tar -xf - -C "$scratch/source"
cd "$scratch/source"
mkdir -p .cargo
cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml
npm --prefix web ci --cache "$PWD/npm-cache" --ignore-scripts
rm -rf web/node_modules
cd "$scratch"
options=()
if [ "${ENTROPY_FLATPAK_NO_FUSE:-0}" = 1 ]; then options+=(--disable-rofiles-fuse); fi
# ENTROPY_FLATPAK_BUILDER selects the builder command, for example
# "flatpak run org.flatpak.Builder" on hosts with an old flatpak-builder.
read -r -a builder <<< "${ENTROPY_FLATPAK_BUILDER:-flatpak-builder}"
"${builder[@]}" --user --force-clean "${options[@]}" --state-dir="$scratch/state" \
  --repo="$scratch/repo" "$scratch/build" "$manifest"
flatpak build-bundle "$scratch/repo" "$output/entropy-linux-$(uname -m).flatpak" software.lumina.Entropy
