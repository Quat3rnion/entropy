#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-android.sh OUTPUT_DIRECTORY [debug|release]}")"
mode="${2:-debug}"
cli="${ENTROPY_TAURI_CLI:?Set ENTROPY_TAURI_CLI to the Tauri 2.13 CLI script.}"
cd "$root"
export CARGO_TARGET_DIR="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
mkdir -p "$output"
case "$mode" in
  debug|release) ;;
  *) printf 'Use debug or release.\n' >&2; exit 2 ;;
esac
npm --prefix web ci
npm --prefix web run build
export ENTROPY_ANDROID_ASSETS="$CARGO_TARGET_DIR/android-assets"
assets="$ENTROPY_ANDROID_ASSETS/entropy-panel"
mkdir -p "$assets"
rsync -a --delete web/dist/ "$assets/"
native=(aarch64-linux-android x86_64-linux-android)
ENTROPY_ANDROID_PROFILE="$mode" bash scripts/build-android-native.sh "${native[@]}"
cd crates/desktop
dist=gen/android/app/build/outputs/apk/universal
config=()
if [ -n "${CI_COMMIT_TAG:-}" ]; then
  config+=(--config "$(node -p 'JSON.stringify({version: process.argv[1]})' "${CI_COMMIT_TAG#v}")")
fi
case "$mode" in
  debug)
    node "$cli" android build --ci --debug --apk --features mobile --target aarch64 x86_64 "${config[@]}" -- --locked
    node "$cli" android build --ci --debug --apk --split-per-abi --features mobile --target aarch64 x86_64 "${config[@]}" -- --locked
    install -m 0644 "$dist/debug/app-universal-debug.apk" "$output/entropy-android-debug.apk"
    for pair in 'arm64 arm64-v8a' 'x86_64 x86_64'; do
      read -r flavor abi <<<"$pair"
      install -m 0644 "gen/android/app/build/outputs/apk/$flavor/debug/app-$flavor-debug.apk" \
        "$output/entropy-android-$abi-debug.apk"
    done
    ;;
  release)
    : "${ENTROPY_ANDROID_KEYSTORE:?Set to a private keystore file.}"
    : "${ENTROPY_ANDROID_KEY_ALIAS:?Set to the key alias.}"
    : "${ENTROPY_ANDROID_STORE_PASSWORD:?Set to the keystore password.}"
    : "${ENTROPY_ANDROID_KEY_PASSWORD:?Set to the key password.}"
    signer="${ANDROID_HOME:?}/build-tools/36.0.0/apksigner"
    node "$cli" android build --ci --apk --features mobile --target aarch64 x86_64 "${config[@]}" -- --locked
    "$signer" sign --ks "$ENTROPY_ANDROID_KEYSTORE" --ks-key-alias "$ENTROPY_ANDROID_KEY_ALIAS" \
      --ks-pass env:ENTROPY_ANDROID_STORE_PASSWORD --key-pass env:ENTROPY_ANDROID_KEY_PASSWORD \
      --out "$output/entropy-android.apk" "$dist/release/app-universal-release-unsigned.apk"
    "$signer" verify "$output/entropy-android.apk"
    ;;
  *) printf 'Use debug or release.\n' >&2; exit 2 ;;
esac
