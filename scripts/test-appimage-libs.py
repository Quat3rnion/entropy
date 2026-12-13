#!/usr/bin/env python3
"""Focused tests for scripts/appimage-libs.py.

Builds a native fixture AppDir on the build host (a small program that
links libm, a bundled module library, and a WebKit-helper-style binary),
copies it to a disposable scratch under /arboretum, runs the collector and
checks the runtime closure. All scratch stays under TMPDIR (default
/arborerum); nothing in the repository is modified.
"""
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "appimage-libs.py"

PROBE_C = r"""
#include <math.h>
#include <netdb.h>
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    struct addrinfo hints = {0}, *result = NULL;
    printf("%f\n", sin(1.0));
    getaddrinfo("localhost", "80", &hints, &result);
    freeaddrinfo(result);
    return 0;
}
"""

MODULE_C = r"""
#include <math.h>
double fixture_mod_sin(double x) { return sin(x); }
"""

FAKE_C = "int fixture_fake(void) { return 1; }\n"
FAKE_MAIN_C = "int main(void) { return 0; }\n"


def scratch_dir():
    base = os.environ.get("TMPDIR") or "/arboretum"
    if not Path(base).is_dir():
        base = "/arboretum"
    return tempfile.mkdtemp(prefix="entropy-appimage-libs-", dir=base)


def compile_fixture(appdir: Path, fake: bool = True):
    cc = shutil.which("cc") or shutil.which("gcc")
    if cc is None:
        raise SystemExit("test needs a C compiler (cc or gcc) for native fixtures")
    modules = appdir / "usr" / "lib" / "entropy" / "modules"
    webkit = appdir / "usr" / "lib" / "entropy" / "webkit"
    (appdir / "usr" / "bin").mkdir(parents=True)
    (appdir / "usr" / "lib").mkdir(parents=True)
    modules.mkdir(parents=True)
    webkit.mkdir(parents=True)
    build = Path(scratch_dir())
    try:
        # A bundled module library with its own DT_NEEDED (libm). It lives
        # flat in usr/lib, the only directory the bundled loader searches.
        (build / "mod.c").write_text(MODULE_C)
        subprocess.run([cc, "-shared", "-fPIC", "-Wl,-soname,libfixturemod.so.1",
                        "-o", str(appdir / "usr" / "lib" / "libfixturemod.so.1"),
                        str(build / "mod.c"), "-lm"], check=True)
        # The main binary links the module and libm.
        (build / "probe.c").write_text(PROBE_C)
        subprocess.run([cc, "-o", str(appdir / "usr" / "bin" / "entropy-probe"),
                        str(build / "probe.c"), "-lm",
                        str(appdir / "usr" / "lib" / "libfixturemod.so.1")],
                       check=True)
        # A WebKit-helper-style executable in a library subdirectory.
        shutil.copy2(appdir / "usr" / "bin" / "entropy-probe",
                     webkit / "entropy-web-probe")
        if not fake:
            return
        # A binary whose dependency exists nowhere: the collector must fail.
        (build / "fake.c").write_text(FAKE_C)
        subprocess.run([cc, "-shared", "-Wl,-soname,libnoexistfixture.so.9",
                        "-o", str(build / "libnoexistfixture.so.9"), str(build / "fake.c")],
                       check=True)
        (build / "fake_main.c").write_text(FAKE_MAIN_C)
        subprocess.run([cc, "-o", str(appdir / "usr" / "bin" / "entropy-fake"),
                        str(build / "fake_main.c"), "-Wl,--no-as-needed",
                        str(build / "libnoexistfixture.so.9")], check=True)
    finally:
        shutil.rmtree(build, ignore_errors=True)


def elfs(directory: Path):
    for path in sorted(directory.rglob("*")):
        if path.is_file() and not path.is_symlink():
            with path.open("rb") as handle:
                if handle.read(4) == b"\x7fELF":
                    yield path


def run(script_args, appdir):
    return subprocess.run([sys.executable, str(SCRIPT), *script_args, str(appdir)],
                          capture_output=True, text=True, timeout=300)


def check_loader_closure(appdir: Path):
    """Mirror of the refusal rule: nothing may resolve to a host path."""
    loader = appdir / "usr" / "lib" / "ld-linux-x86-64.so.2"
    libdir = str((appdir / "usr" / "lib").resolve())
    env = {k: v for k, v in os.environ.items()
           if k not in {"LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT"}}
    for elf in list(elfs(appdir / "usr" / "bin")) + list(elfs(appdir / "usr" / "lib")):
        result = subprocess.run(
            [str(loader), "--inhibit-cache", "--library-path", libdir, "--list", str(elf)],
            capture_output=True, text=True, env=env, timeout=60)
        assert result.returncode == 0, f"{elf}: loader refused: {result.stderr}"
        for line in result.stdout.splitlines():
            match = re.match(r"\s*(\S+) => (\S+) \(", line)
            if match:
                resolved = os.path.realpath(match.group(2))
                assert resolved.startswith(libdir + os.sep) or resolved == libdir, \
                    f"{elf}: {match.group(1)} resolved to host path {resolved}"


def main():
    assert SCRIPT.is_file(), f"missing {SCRIPT}"
    failures = []

    def case(name, fn):
        try:
            fn()
            print(f"ok {name}")
        except AssertionError as error:
            failures.append((name, str(error)))
            print(f"FAIL {name}: {error}")

    scratch = Path(scratch_dir())

    def positive():
        appdir = scratch / "appdir"
        compile_fixture(appdir, fake=False)
        result = run([], appdir)
        assert result.returncode == 0, f"collector failed: {result.stdout}{result.stderr}"
        libdir = appdir / "usr" / "lib"
        for name in ("ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6",
                     "libnss_files.so.2", "libnss_dns.so.2",
                     "libfixturemod.so.1"):
            assert (libdir / name).exists(), f"{name} missing from usr/lib"
        # Tray seed: present on this host, must be collected when resolvable.
        if shutil.which("ldconfig") and "libayatana-appindicator3.so.1" in \
                subprocess.run(["ldconfig", "-p"], capture_output=True, text=True).stdout:
            assert (libdir / "libayatana-appindicator3.so.1").exists(), \
                "appindicator tray seed missing"
        check_loader_closure(appdir)
        # Idempotent: a second run succeeds and changes no resolution.
        again = run([], appdir)
        assert again.returncode == 0, f"second run failed: {again.stdout}{again.stderr}"
        check_loader_closure(appdir)

    def missing_dependency():
        appdir = scratch / "missing"
        compile_fixture(appdir)
        result = run([], appdir)
        assert result.returncode != 0, "collector accepted an unresolvable dependency"
        assert "libnoexistfixture.so.9" in result.stdout + result.stderr, \
            "error did not name the missing library"

    def refuse_broken_library():
        appdir = scratch / "broken"
        compile_fixture(appdir, fake=False)
        first = run([], appdir)
        assert first.returncode == 0, first.stdout + first.stderr
        (appdir / "usr" / "lib" / "libfixturemod.so.1").write_bytes(b"")
        result = run([], appdir)
        assert result.returncode != 0, "collector accepted a corrupted library"

    case("collects closure, seeds and validates on a native fixture", positive)
    case("fails on an unresolvable dependency", missing_dependency)
    case("refuses a corrupted bundled library", refuse_broken_library)
    shutil.rmtree(scratch, ignore_errors=True)
    if failures:
        raise SystemExit(1)
    print("all appimage-libs tests passed")


if __name__ == "__main__":
    main()