#!/usr/bin/env bash
# Run the Android JVM unit tests. Needs JDK 21, ANDROID_HOME with platform 36
# and build-tools 36.0.0, and the Rust aarch64-linux-android target.
# The app sources use Kotlin and Gradle files that the Tauri build scripts
# generate. A Cargo check writes them; no NDK or native library is necessary.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
project="$root/crates/desktop/gen/android"
kotlin="$project/app/src/main/java/software/lumina/entropy/generated"
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK.}"
mkdir -p "$kotlin"
cd "$root"
TAURI_ANDROID_PROJECT_PATH="$project" \
  WRY_ANDROID_PACKAGE=software.lumina.entropy \
  WRY_ANDROID_LIBRARY=entropy_desktop \
  WRY_ANDROID_KOTLIN_FILES_OUT_DIR="$kotlin" \
  cargo check --locked -p entropy-desktop --features mobile --target aarch64-linux-android
cd "$project"
./gradlew --no-daemon :app:testUniversalDebugUnitTest
