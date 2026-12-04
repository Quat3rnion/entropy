#!/usr/bin/env bash
# Build the controller and its Git transport for both APK ABIs.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
ndk="${NDK_HOME:-${ANDROID_HOME:?}/ndk/29.0.14206865}"
export ANDROID_NDK_ROOT="$ndk"
toolchain="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
export PATH="$toolchain:$PATH"
target_dir="${CARGO_TARGET_DIR:?}"
cache="$target_dir/android-sources"
mkdir -p "$cache"
fetch() {
  local url="$1" sha="$2" file="$cache/${1##*/}"
  if [ ! -f "$file" ]; then
    curl -fLsS --retry 2 "$url" -o "$file.download"
    mv "$file.download" "$file"
  fi
  printf '%s  %s\n' "$sha" "$file" | sha256sum -c --
}
fetch https://www.kernel.org/pub/software/scm/git/git-2.56.1.tar.xz f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f
fetch https://curl.se/download/curl-8.23.0.tar.xz 8dadd7d2536a314f982ad05a651b713f426bf7d02cc2c76cffb9796f2218e6c5
fetch https://www.openssl.org/source/openssl-4.1.0.tar.gz 50c17baf54cb008f6ce42d50deb4b28050a1aad711636cabd4b241c7e90cc2fd

for triple in "${@}"; do
  case "$triple" in
    aarch64-linux-android) abi=arm64-v8a; openssl_arch=android-arm64 ;;
    x86_64-linux-android) abi=x86_64; openssl_arch=android-x86_64 ;;
    *) printf 'Unsupported Android target: %s\n' "$triple" >&2; exit 2 ;;
  esac
  work="$target_dir/android-native/$triple"
  sys="$work/prefix"
  libs="$root/crates/desktop/gen/android/app/src/main/jniLibs/$abi"
  mkdir -p "$work" "$libs"
  cc="$toolchain/${triple}24-clang"
  jobs="${CARGO_BUILD_JOBS:-2}"
  if [ ! -f "$sys/lib/libssl.a" ]; then
    tar -xf "$cache/openssl-4.1.0.tar.gz" -C "$work"
    (
      cd "$work/openssl-4.1.0"
      ./Configure "$openssl_arch" -D__ANDROID_API__=24 no-shared no-tests \
        --prefix="$sys" --libdir=lib
      make -j"$jobs" build_libs
      make install_dev
    )
  fi
  if [ ! -f "$sys/lib/libcurl.a" ]; then
    tar -xf "$cache/curl-8.23.0.tar.xz" -C "$work"
    (
      cd "$work/curl-8.23.0"
      CC="$cc" AR=llvm-ar RANLIB=llvm-ranlib PKG_CONFIG_LIBDIR="$sys/lib/pkgconfig" \
        ./configure --host="$triple" --prefix="$sys" --disable-shared --enable-static \
        --with-openssl="$sys" --without-ca-bundle --without-ca-path --without-libpsl \
        --without-libidn2 --without-brotli --without-zstd --without-nghttp2 \
        --disable-ldap --disable-manual --enable-websockets=no
      make -C lib -j"$jobs"
      make -C lib install
      make -C include install
    )
  fi
  if [ ! -f "$work/git-2.56.1/.entropy-patched" ]; then
    tar -xf "$cache/git-2.56.1.tar.xz" -C "$work"
    patch --batch --fuzz=0 -d "$work/git-2.56.1" -p1 < "$root/scripts/android-git-no-shell.patch"
    # Keep the host shell for the build generators, not the shipped binary.
    sed -i '/^BASIC_CFLAGS += -DSHELL_PATH=/cBASIC_CFLAGS += -DSHELL_PATH=\\\"/nonexistent\\\"' \
      "$work/git-2.56.1/Makefile"
    touch "$work/git-2.56.1/.entropy-patched"
  fi
  if [ -n "${ENTROPY_ANDROID_ASSETS:-}" ]; then
    licenses="$ENTROPY_ANDROID_ASSETS/third-party"
    mkdir -p "$licenses"
    install -m 0644 "$work/git-2.56.1/COPYING" "$licenses/git.txt"
    install -m 0644 "$work/curl-8.23.0/COPYING" "$licenses/curl.txt"
    install -m 0644 "$work/openssl-4.1.0/LICENSE.txt" "$licenses/openssl.txt"
    cat > "$licenses/source.txt" <<'EOF'
The bundled Git programs are built from Git 2.56.1:
https://www.kernel.org/pub/software/scm/git/git-2.56.1.tar.xz
Git's HTTPS helper links curl and OpenSSL:
https://curl.se/download/curl-8.23.0.tar.xz
https://www.openssl.org/source/openssl-4.1.0.tar.gz
Build instructions and the Android file transport patch are in
the Entropy source tree: scripts/build-android-native.sh and
scripts/android-git-no-shell.patch.
The matching source archive is entropy-android-git-source.tar.gz.
Download it from the same Entropy release as this APK:
https://github.com/Quat3rnion/entropy/releases
EOF
  fi
  make -C "$work/git-2.56.1" -j"$jobs" \
    CC="$cc" AR=llvm-ar RANLIB=llvm-ranlib V=1 \
    CFLAGS="-O2 -fPIE -I$sys/include" LDFLAGS="-pie -Wl,-z,max-page-size=16384 -L$sys/lib" \
    NO_GETTEXT=YesPlease NO_TCLTK=YesPlease NO_PERL=YesPlease NO_PYTHON=YesPlease NO_RUST=YesPlease \
    NO_ICONV=YesPlease NO_EXPAT=YesPlease NO_REGEX=YesPlease NO_PTHREADS=YesPlease \
    NO_SYS_POLL_H=YesPlease NO_SYS_SELECT_H=YesPlease \
    HAVE_SYNC_FILE_RANGE= CSPRNG_METHOD= NO_GECOS_IN_PWENT=YesPlease \
    SHELL_PATH=/bin/sh \
    CURLDIR="$sys" CURL_LDFLAGS="-lcurl -lssl -lcrypto -lz -ldl" \
    git git-remote-http
  for pair in "git libgit.so" "git-remote-http libgit_remote_https.so"; do
    read -r src dest <<<"$pair"
    install -m 0755 "$work/git-2.56.1/$src" "$libs/$dest"
    "$toolchain/llvm-strip" "$libs/$dest"
  done
  "$cc" -O2 -fPIE -pie -Wl,-z,max-page-size=16384 -s \
    "$root/scripts/android-git-askpass.c" -o "$libs/libgit_askpass.so"
  upper="${triple^^}"
  upper="${upper//-/_}"
  export "CARGO_TARGET_${upper}_LINKER=$cc" "CC_${triple//-/_}=$cc" \
    "AR_${triple//-/_}=$toolchain/llvm-ar" "RANLIB_${triple//-/_}=$toolchain/llvm-ranlib" \
    "${upper}_OPENSSL_DIR=$sys" "${upper}_OPENSSL_STATIC=1"
  args=()
  if [ "${ENTROPY_ANDROID_PROFILE:-debug}" = release ]; then args+=(--release); fi
  cargo build --locked -p entropy-server --target "$triple" "${args[@]}"
  install -m 0755 "$target_dir/$triple/${ENTROPY_ANDROID_PROFILE:-debug}/entropy-server" "$libs/libentropy_controller.so"
  "$toolchain/llvm-strip" "$libs/libentropy_controller.so"
done
