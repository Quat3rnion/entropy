#!/usr/bin/env python3
"""Collect the full ELF runtime closure of an AppDir into usr/lib.

Usage: python3 scripts/appimage-libs.py APPDIR

Run this after the AppDir is extracted and before wrapping the AppImage.
The script walks every ELF file under APPDIR/usr (binaries, bundled
modules and WebKit helpers), resolves each DT_NEEDED soname against the
build system (ldconfig cache, with an ld.so.conf scan as fallback), and
copies missing libraries into APPDIR/usr/lib. It also seeds the build
system's matching ld-linux-x86-64.so.2 and glibc, the NSS files/dns
modules glibc dlopen()s, and the appindicator tray libraries loaded at
runtime. Finally it validates every dynamic ELF with the bundled loader:

    APPDIR/usr/lib/ld-linux-x86-64.so.2 --inhibit-cache \
        --library-path APPDIR/usr/lib --list FILE

and refuses any resolution that falls back to a host path. Stdlib only;
no network access.
"""
import argparse
import glob
from pathlib import Path
import os
import re
import shutil
import struct
import subprocess
import sys

# glibc family: copied from the build system even when the AppDir already
# ships an older version, so the loader, libc and NSS modules stay paired.
GLIBC_FAMILY = (
    "ld-linux-x86-64", "libc.so", "libm.so", "libpthread", "libdl.so",
    "librt.so", "libanl", "libresolv", "libBrokenLocale", "libnss_",
)
# dlopen()ed by glibc for name resolution; not listed in any DT_NEEDED.
NSS_SEEDS = ("libnss_files.so.2", "libnss_dns.so.2")
# Tray libraries loaded dynamically by the desktop toolkit.
TRAY_SEEDS = (
    "libayatana-appindicator3.so.1",
    "libappindicator3.so.1",
    "libayatana-appindicator-gtk3.so.1",
)
LOADER = "ld-linux-x86-64.so.2"
DT_NULL, DT_NEEDED, DT_STRTAB, DT_SONAME = 0, 1, 5, 14
SHT_DYNAMIC = 6
PT_LOAD = 1
CLEAN_ENV_DROP = ("LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT")


def parse_elf(data: bytes):
    """Return (dynamic, needed, soname) for an ELF image, or None if not ELF."""
    if len(data) < 64 or data[:4] != b"\x7fELF":
        return None
    cls, endian_byte = data[4], data[5]
    if cls not in (1, 2) or endian_byte not in (1, 2):
        return None
    e = "<" if endian_byte == 1 else ">"
    bits = 64 if cls == 2 else 32
    if bits == 64:
        phoff, shoff = struct.unpack_from(e + "QQ", data, 0x20)
        phentsize, phnum = struct.unpack_from(e + "HH", data, 0x36)
        shentsize, shnum = struct.unpack_from(e + "HH", data, 0x3a)
    else:
        phoff, shoff = struct.unpack_from(e + "II", data, 0x1c)
        phentsize, phnum = struct.unpack_from(e + "HH", data, 0x2a)
        shentsize, shnum = struct.unpack_from(e + "HH", data, 0x2e)
    segments = []
    for i in range(phnum):
        base = phoff + i * phentsize
        if bits == 64:
            p_type, _ = struct.unpack_from(e + "II", data, base)
            p_offset, p_vaddr, _, p_filesz = struct.unpack_from(e + "QQQQ", data, base + 8)[:4]
        else:
            p_type, = struct.unpack_from(e + "I", data, base)
            p_offset, p_vaddr, _, p_filesz = struct.unpack_from(e + "IIII", data, base + 4)[:4]
        if p_type == PT_LOAD:
            segments.append((p_offset, p_vaddr, p_filesz))

    def vaddr_to_offset(vaddr):
        for offset, base, size in segments:
            if base <= vaddr < base + size:
                return offset + (vaddr - base)
        return None

    dyn_off = dyn_size = None
    for i in range(shnum):
        base = shoff + i * shentsize
        sh_type, = struct.unpack_from(e + "I", data, base + 4)
        if sh_type == SHT_DYNAMIC:
            if bits == 64:
                dyn_off, dyn_size = struct.unpack_from(e + "QQ", data, base + 0x18)
            else:
                dyn_off, dyn_size = struct.unpack_from(e + "II", data, base + 0x10)
            break
    if dyn_off is None:
        return (False, [], None)
    entry_size = 16 if bits == 64 else 8
    needed_offsets, soname_offset, strtab = [], None, None
    for i in range(dyn_size // entry_size):
        base = dyn_off + i * entry_size
        if bits == 64:
            tag, val = struct.unpack_from(e + "qQ", data, base)
        else:
            tag, val = struct.unpack_from(e + "iI", data, base)
        if tag == DT_NULL:
            break
        if tag == DT_NEEDED:
            needed_offsets.append(val)
        elif tag == DT_STRTAB:
            strtab = val
        elif tag == DT_SONAME:
            soname_offset = val

    def string(offset):
        if offset is None or strtab is None:
            return None
        start = vaddr_to_offset(strtab)
        if start is None:
            return None
        start += offset
        end = data.find(b"\0", start)
        if end < 0:
            return None
        return data[start:end].decode("utf-8", "replace")

    needed = [string(offset) for offset in needed_offsets]
    if any(name is None for name in needed):
        needed = [name for name in needed if name is not None]
    return (True, needed, string(soname_offset))


def read_elf(path: Path):
    try:
        data = path.read_bytes()
    except OSError:
        return None
    return parse_elf(data)


def is_x86_64_elf(path: Path) -> bool:
    try:
        with path.open("rb") as handle:
            ident = handle.read(5)
    except OSError:
        return False
    return len(ident) == 5 and ident[:4] == b"\x7fELF" and ident[4] == 2


def ldconfig_map():
    """soname -> path for x86-64 entries of the ldconfig cache."""
    try:
        result = subprocess.run(["ldconfig", "-p"], capture_output=True,
                                text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return {}
    candidates = {}
    for line in result.stdout.splitlines():
        match = re.match(r"\s*(\S+)\s+\(([^)]*)\)\s+=>\s+(\S+)\s*$", line)
        if match and "x86-64" in match.group(2):
            candidates.setdefault(match.group(1), []).append(match.group(3))
    return {name: sorted(paths, key=lambda p: (not p.startswith("/usr/lib/"), p))[0]
            for name, paths in candidates.items()}


def ld_so_conf_dirs():
    dirs, seen_files = [], set()

    def collect(conf_path):
        try:
            lines = Path(conf_path).read_text().splitlines()
        except OSError:
            return
        for line in lines:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("include "):
                for pattern in line[len("include "):].split():
                    for included in sorted(glob.glob(pattern)):
                        if included not in seen_files:
                            seen_files.add(included)
                            collect(included)
            elif line not in dirs:
                dirs.append(line)

    collect("/etc/ld.so.conf")
    for default in ("/lib64", "/lib", "/usr/lib64", "/usr/lib"):
        if default not in dirs:
            dirs.append(default)
    return dirs


class Collector:
    def __init__(self, appdir: Path):
        self.appdir = appdir
        self.usr = appdir / "usr"
        self.libdir = self.usr / "lib"
        self.errors = []
        self.copied = []
        self._copied_set = set()
        self._cache = ldconfig_map()
        self._dirs = None
        self.existing = set()

    def note(self, message):
        self.errors.append(message)

    def refresh_existing(self):
        self.existing = {p.name for p in self.usr.rglob("*") if p.is_file()}

    def scan_dirs(self):
        if self._dirs is None:
            self._dirs = [Path(d) for d in ld_so_conf_dirs()]
        return self._dirs

    def lookup(self, soname):
        """Resolve a soname on the build system without a shell."""
        path = self._cache.get(soname)
        if path and Path(path).exists():
            return Path(path)
        for directory in self.scan_dirs():
            candidate = directory / soname
            if candidate.exists() and is_x86_64_elf(candidate):
                return candidate
        if soname == LOADER:
            libc = self.lookup("libc.so.6")
            if libc:
                sibling = libc.parent / LOADER
                if sibling.exists():
                    return sibling
        return None

    def copy(self, soname, src: Path, overwrite: bool):
        dest = self.libdir / soname
        if dest.exists() and not overwrite:
            return dest
        shutil.copy2(src, dest)
        if soname not in self._copied_set:
            self._copied_set.add(soname)
            self.copied.append(soname)
        self.existing.add(soname)
        return dest

    def collect_seed(self, soname, overwrite):
        src = self.lookup(soname)
        if src is None:
            if overwrite:
                self.note(f"cannot resolve seed {soname} on the build system")
            return None
        return self.copy(soname, src, overwrite)

    def gather(self):
        """Walk the AppDir, seed the loader/glibc/NSS/tray, close DT_NEEDED."""
        self.libdir.mkdir(parents=True, exist_ok=True)
        self.refresh_existing()
        elfs = []
        for path in sorted(self.usr.rglob("*")):
            if path.is_file() and not path.is_symlink():
                info = read_elf(path)
                if info and info[0]:
                    elfs.append((path, info[1]))
        seeds = [(name, True) for name in GLIBC_SEED_NAMES] + \
                [(name, True) for name in NSS_SEEDS] + \
                [(name, False) for name in TRAY_SEEDS]
        queue = [soname for _path, needed in elfs for soname in needed]
        for name, overwrite in seeds:
            if name in self.existing and not overwrite:
                continue
            dest = self.collect_seed(name, overwrite)
            if dest is not None:
                info = read_elf(dest)
                if info:
                    queue.extend(info[1])
        visited = set()
        while queue:
            soname = queue.pop()
            if soname in visited or soname in self.existing:
                continue
            visited.add(soname)
            src = self.lookup(soname)
            if src is None:
                self.note(f"unresolvable dependency {soname}")
                continue
            dest = self.copy(soname, src, overwrite=False)
            info = read_elf(dest)
            if info:
                queue.extend(info[1])
        self.refresh_existing()
        return elfs

    def validate(self, elfs):
        """Run every dynamic ELF under the bundled loader; refuse host paths."""
        loader = self.libdir / LOADER
        if not loader.exists():
            self.note(f"{loader} missing; cannot validate")
            return
        env = {k: v for k, v in os.environ.items() if k not in CLEAN_ENV_DROP}
        libdir = str(self.libdir.resolve())
        checked = 0
        for path, _needed in elfs:
            result = subprocess.run(
                [str(loader), "--inhibit-cache", "--library-path", libdir,
                 "--list", str(path)],
                capture_output=True, text=True, env=env, timeout=120)
            if result.returncode != 0:
                self.note(f"{path}: loader failed: {result.stderr.strip()}")
                continue
            checked += 1
            for line in result.stdout.splitlines():
                if "=>" not in line:
                    continue  # linux-vdso and other kernel-provided entries
                match = re.match(r"\s*(\S+) => (\S+) \(", line)
                if not match:
                    self.note(f"{path}: unexpected loader output: {line.strip()}")
                    continue
                resolved = os.path.realpath(match.group(2))
                if resolved != libdir and not resolved.startswith(libdir + os.sep):
                    self.note(f"{path}: {match.group(1)} resolved to host path "
                              f"{resolved}; refusing host fallback")


GLIBC_SEED_NAMES = ("ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6",
                    "libpthread.so.0", "libdl.so.2", "librt.so.1",
                    "libanl.so.1", "libresolv.so.2", "libBrokenLocale.so.1")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("appdir", type=Path, help="extracted AppDir to fix up")
    args = parser.parse_args(argv)
    appdir = args.appdir.resolve()
    if not appdir.is_dir():
        parser.error(f"{appdir} is not a directory")
    collector = Collector(appdir)
    elfs = collector.gather()
    collector.validate(elfs)
    for message in collector.errors:
        print(message, file=sys.stderr)
    for soname in collector.copied:
        print(f"copied {soname} into usr/lib")
    print(f"checked {len(elfs)} ELF files; copied {len(collector.copied)} libraries")
    if collector.errors:
        return 1
    print("runtime closure complete; no host fallback")
    return 0


if __name__ == "__main__":
    sys.exit(main())