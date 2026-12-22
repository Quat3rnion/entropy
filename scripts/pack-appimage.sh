#!/usr/bin/env bash
# Reuse Tauri's static type-2 runtime. The AppDir is disposable.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
image=$(realpath "$1")
app=$(realpath "$2")
output=$(realpath -m "$3")
offset=$("$image" --appimage-offset)
[[ $offset =~ ^[1-9][0-9]*$ ]]
static_elf() {
  local headers
  headers=$(readelf -lW "$1")
  if [[ $headers == *INTERP* ]]; then
    echo "Host ELF interpreter required by $1" >&2
    exit 1
  fi
}
static_elf "$image"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cc -Wall -Wextra -Werror -Os -static-pie -s "$root/packaging/appimage-launch.c" -o "$work/launcher"
static_elf "$work/launcher"
rm -f "$app/AppRun" "$app/AppRun.wrapped"
install -m755 "$work/launcher" "$app/AppRun"
lib="$app/usr/lib"
shopt -s nullglob
webkit=("$lib"/webkit2gtk-4.1 "$lib"/*/webkit2gtk-4.1)
for dir in "${webkit[@]}"; do
  [[ -d $dir ]] || continue
  # Some linuxdeploy versions only copy the web and network helpers.
  gpu=${dir#"$app"}/WebKitGPUProcess
  if [[ -f $gpu && ! -e $dir/WebKitGPUProcess ]]; then
    install -m755 "$gpu" "$dir/"
  fi
done
helpers=("$lib"/webkit2gtk-4.1/WebKit*Process "$lib"/*/webkit2gtk-4.1/WebKit*Process)
[[ ${helpers[*]} == *WebKitWebProcess* && ${helpers[*]} == *WebKitNetworkProcess* ]]
python3 "$root/scripts/appimage-libs.py" "$app"
for bin in "$app"/usr/bin/entropy-{desktop,server,experiment-worker} "${helpers[@]}"; do
  [[ -f $bin && ! -L $bin ]]
  mv "$bin" "$bin.real"
  install -m755 "$work/launcher" "$bin"
done
if [[ -f /usr/share/doc/libc6/copyright ]]; then
  install -Dm644 /usr/share/doc/libc6/copyright "$app/usr/share/doc/libc6/copyright"
  install -Dm644 /usr/share/common-licenses/LGPL-2.1 "$app/usr/share/common-licenses/LGPL-2.1"
fi
mksquashfs "$app" "$work/data" -noappend -all-root -no-progress -comp zstd -processors 4
head -c "$offset" "$image" > "$work/image"
cat "$work/data" >> "$work/image"
chmod +x "$work/image"
# Check the final filesystem, not just the build tree.
cd "$work"
./image --appimage-extract >/dev/null
cmp squashfs-root/AppRun launcher
cmp squashfs-root/usr/lib/libc.so.6 "$lib/libc.so.6"
cmp squashfs-root/usr/lib/ld-linux-x86-64.so.2 "$lib/ld-linux-x86-64.so.2"
for name in libc.so.6 ld-linux-x86-64.so.2; do
  mv "squashfs-root/usr/lib/$name" missing
  status=0
  squashfs-root/AppRun --invalid 2>error || status=$?
  [[ $status == 126 ]]
  grep -Fq "/usr/lib/$name:" error
  mv missing "squashfs-root/usr/lib/$name"
done
install -m755 image "$output"
