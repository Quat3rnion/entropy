#!/usr/bin/env bash
# Run sshd instances inside an unprivileged user namespace (fake root), each
# chrooted into a disposable sandbox filesystem. Started by
# test-ssh-projects-fixture.sh as:
#   setsid unshare -Urpf --mount-proc --propagation private bash ns-run.sh <root>
#
# Sandbox layout (<root>/sandbox):
#   usr       read-only bind of the host /usr (runtime: sshd, sh, git-core, libs)
#   bin sbin lib lib64   symlinks into usr
#   dev       bound device nodes only (null, zero, full, random, urandom) plus
#             a private devpts instance at dev/pts with its own ptmx; the
#             kernel refuses devtmpfs dir binds and mknod in this namespace,
#             and no host console or tty node is exposed
#   proc      fresh proc mount
#   tmp       private tmpfs (session temp files stay inside the fixture)
#   fixture   only what the server needs, per-file/per-dir binds:
#             home       writable (session home, repos)
#             run        writable (sshd runtime: pid files only)
#             conf       read-only (sshd configs)
#             keys/host-target, keys/host-jump   read-only (host keys only;
#                      client keys never appear)
#             shim-idremap.so   read-only (LD_PRELOAD target)
#             Host-side control data (env.sh, ns.pid, seed/clone scratch) is
#             never mounted in.
#   etc/passwd etc/group  custom namespace users
#   usr/share/empty.sshd  tmpfs mask so the privsep dir looks root-owned
#
# Nothing else is visible: no real home, no project checkout, no other
# /arboretum paths. The LD_PRELOAD shim remaps the unmapped nobody id (65534)
# that sshd's privsep drop targets. When any sshd exits, all are killed.
set -euo pipefail
root=$1
sb=$root/sandbox

mkdir -p "$sb/etc" "$sb/fixture/home" "$sb/fixture/run" "$sb/fixture/keys" \
	"$sb/fixture/conf" "$sb/usr" "$sb/dev/pts" "$sb/proc" "$sb/tmp"

mount --bind /usr "$sb/usr"
mount -o remount,bind,ro "$sb/usr"
mount -t tmpfs -o mode=0755 tmpfs "$sb/usr/share/empty.sshd"
mount -t proc proc "$sb/proc"
mount -t tmpfs -o mode=1777 tmpfs "$sb/tmp"
touch "$sb/etc/passwd" "$sb/etc/group"
mount --bind "$root/passwd" "$sb/etc/passwd"
mount --bind "$root/group" "$sb/etc/group"

# Fixture content: writable home and runtime, read-only server files.
mount --bind "$root/home" "$sb/fixture/home"
mount --bind "$root/run-server" "$sb/fixture/run"
mount --bind "$root/conf" "$sb/fixture/conf"
mount -o remount,bind,ro "$sb/fixture/conf"
touch "$sb/fixture/keys/host-target" "$sb/fixture/keys/host-jump" \
	"$sb/fixture/shim-idremap.so"
mount --bind "$root/keys/host-target" "$sb/fixture/keys/host-target"
mount -o remount,bind,ro "$sb/fixture/keys/host-target"
mount --bind "$root/keys/host-jump" "$sb/fixture/keys/host-jump"
mount -o remount,bind,ro "$sb/fixture/keys/host-jump"
mount --bind "$root/shim-idremap.so" "$sb/fixture/shim-idremap.so"
mount -o remount,bind,ro "$sb/fixture/shim-idremap.so"

# Device nodes: bind the few nodes sshd/git need, one file at a time. A
# private devpts instance provides real PTYs; the sandbox ptmx is the master
# of that instance, so allocated pts files appear under dev/pts and no host
# console or tty is exposed.
for node in null zero full random urandom; do
	touch "$sb/dev/$node"
	mount --bind "/dev/$node" "$sb/dev/$node"
done
mount -t devpts -o newinstance,ptmxmode=0666 devpts "$sb/dev/pts"
touch "$sb/dev/ptmx"
mount --bind "$sb/dev/pts/ptmx" "$sb/dev/ptmx"

# Merge-usr layout: /lib and /lib64 are symlinks into usr on the host, so the
# sandbox mirrors them (the ELF interpreter /lib64/ld-linux-... must resolve).
ln -s usr/bin "$sb/bin"
ln -s usr/sbin "$sb/sbin"
ln -s usr/lib "$sb/lib"
ln -s usr/lib "$sb/lib64"

pids=()
cleanup() { kill -9 "${pids[@]}" 2>/dev/null || true; }
trap cleanup EXIT

for cfg in "$root"/conf/*.conf; do
	name=$(basename "$cfg")
	chroot "$sb" env LD_PRELOAD=/fixture/shim-idremap.so \
		/usr/sbin/sshd -D -e -f "/fixture/conf/$name" &
	pids+=("$!")
done

wait -n