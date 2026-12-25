#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
output="$(realpath -m "${1:?Usage: release-android.sh OUTPUT_DIRECTORY [debug|unsigned|release]}")"
mode="${2:-debug}"
cli="${ENTROPY_TAURI_CLI:?Set ENTROPY_TAURI_CLI to the locked Tauri CLI script.}"
cd "$root"
CARGO_TARGET_DIR="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
export CARGO_TARGET_DIR
mkdir -p "$output"
case "$mode" in
  debug|unsigned|release) ;;
  *) printf 'Use debug, unsigned, or release.\n' >&2; exit 2 ;;
esac
if [ "$mode" = release ]; then
  : "${ENTROPY_ANDROID_KEYSTORE:?Set to a private keystore file.}"
  : "${ENTROPY_ANDROID_KEY_ALIAS:?Set to the key alias.}"
  : "${ENTROPY_ANDROID_STORE_PASSWORD:?Set to the keystore password.}"
  : "${ENTROPY_ANDROID_KEY_PASSWORD:?Set to the key password.}"
fi
npm --prefix web ci --ignore-scripts
npm --prefix web run build
export ENTROPY_ANDROID_ASSETS="$CARGO_TARGET_DIR/android-assets"
assets="$ENTROPY_ANDROID_ASSETS/entropy-panel"
mkdir -p "$assets"
rsync -a --delete target/entropy-web/ "$assets/"
install -m 0644 LICENSE NOTICE THIRD_PARTY_NOTICES.md "$ENTROPY_ANDROID_ASSETS/"
native=(aarch64-linux-android x86_64-linux-android)
profile=release
if [ "$mode" = debug ]; then profile=debug; fi
ENTROPY_ANDROID_PROFILE="$profile" bash scripts/build-android-native.sh "${native[@]}"
cd crates/desktop
dist=gen/android/app/build/outputs/apk/universal
config=()
tag="${ENTROPY_RELEASE_TAG:-${CI_COMMIT_TAG:-}}"
if [ -n "$tag" ]; then
  config+=(--config "$(node -p 'JSON.stringify({version: process.argv[1]})' "${tag#v}")")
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
  unsigned|release)
    node "$cli" android build --ci --apk --features mobile --target aarch64 x86_64 "${config[@]}" -- --locked
    unsigned="$dist/release/app-universal-release-unsigned.apk"
    # Include the exact sources used for the shipped Git programs and their
    # statically linked dependencies. The native build already checked these
    # archives against its pinned SHA-256 sums.
    tar -czf "$output/entropy-android-git-source.tar.gz" \
      -C "$CARGO_TARGET_DIR/android-sources" \
      git-2.56.1.tar.xz curl-8.23.0.tar.xz openssl-4.1.0.tar.gz \
      -C "$root" scripts/android-git-no-shell.patch scripts/build-android-native.sh \
      scripts/android-git-askpass.c
    if [ "$mode" = unsigned ]; then
      install -m 0644 "$unsigned" "$output/entropy-android-unsigned.apk"
      exit
    fi
    signer="${ANDROID_HOME:?}/build-tools/36.0.0/apksigner"
    "$signer" sign --ks "$ENTROPY_ANDROID_KEYSTORE" --ks-key-alias "$ENTROPY_ANDROID_KEY_ALIAS" \
      --ks-pass env:ENTROPY_ANDROID_STORE_PASSWORD --key-pass env:ENTROPY_ANDROID_KEY_PASSWORD \
      --out "$output/entropy-android.apk" "$unsigned"
    "$signer" verify "$output/entropy-android.apk"
    ;;
esac
