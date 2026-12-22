#!/usr/bin/env python3
"""Focused tests for the standalone registry installer helper.

Covers crates/harness/src/sandbox_install/registries.py:

* pure logic: semver ranges, PEP 440 specifiers, wheel tag compatibility,
  safe archive extraction;
* the CLI seam end to end against local fake registries (no outside network):
  npm (no lifecycle scripts), PyPI (compatible wheels only) and crates.io
  (build inside an unprivileged bwrap sandbox).

Run:  TMPDIR=/arboretum python3 scripts/test-install-registries.py
Exit: 0 when every test passes, 1 otherwise.
"""

import base64
import hashlib
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.normpath(
    os.path.join(HERE, os.pardir, "crates", "harness", "src", "sandbox_install", "registries.py")
)

FAILURES = []
PASSES = []


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)


def eq(actual, expected, msg):
    if actual != expected:
        raise AssertionError(f"{msg}: expected {expected!r}, got {actual!r}")


def test(fn):
    name = getattr(fn, "__name__", None)
    if name is None:
        name = getattr(getattr(fn, "func", fn), "__name__", repr(fn))
    try:
        fn()
    except Exception as exc:  # noqa: BLE001 - report and continue
        FAILURES.append((name, exc))
        print(f"FAIL {name}: {exc}")
    else:
        PASSES.append(name)
        print(f"ok   {name}")


def load_helper():
    spec = importlib.util.spec_from_file_location("registries", HELPER)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# --------------------------------------------------------------------------
# semver range unit tests (npm dependency ranges)
# --------------------------------------------------------------------------

def test_semver_satisfies_common_ranges():
    helper = load_helper()
    sat = helper.semver_satisfies
    cases = [
        ("^1.2.3", "1.2.3", True),
        ("^1.2.3", "1.9.9", True),
        ("^1.2.3", "2.0.0", False),
        ("^1.2.3", "1.2.2", False),
        ("^0.2.3", "0.2.9", True),
        ("^0.2.3", "0.3.0", False),
        ("^0.0.3", "0.0.3", True),
        ("^0.0.3", "0.0.4", False),
        ("~1.2.3", "1.2.9", True),
        ("~1.2.3", "1.3.0", False),
        ("~1.2", "1.2.9", True),
        ("~1", "1.9.9", True),
        ("~1", "2.0.0", False),
        (">=1.0.0", "1.0.0", True),
        (">=1.0.0", "0.9.0", False),
        (">1.0.0", "1.0.1", True),
        (">1.0.0", "1.0.0", False),
        ("<=2.0.0", "2.0.0", True),
        ("<2.0.0", "1.9.9", True),
        ("=1.2.3", "1.2.3", True),
        ("=1.2.3", "1.2.4", False),
        ("1.2.x", "1.2.9", True),
        ("1.2.x", "1.3.0", False),
        ("1.x", "1.9.9", True),
        ("1.x", "2.0.0", False),
        ("*", "0.1.0", True),
        ("1.2.3 - 1.3.4", "1.3.0", True),
        ("1.2.3 - 1.3.4", "1.3.5", False),
        ("1.2.3 - 1.3.4", "1.2.2", False),
        ("^1.0.0 || ^2.0.0", "2.5.0", True),
        ("^1.0.0 || ^2.0.0", "1.5.0", True),
        ("^1.0.0 || ^2.0.0", "3.0.0", False),
        (">=1.0.0 <1.5.0", "1.4.0", True),
        (">=1.0.0 <1.5.0", "1.5.0", False),
        ("^1.2.3", "1.2.3-beta.1", False),  # prerelease excluded by default
        ("^1.2.3-beta.1", "1.2.3-beta.2", True),
        ("^1.2.3-beta.1", "1.2.4", True),
    ]
    for rng, ver, expected in cases:
        eq(sat(rng, ver), expected, f"range {rng!r} vs {ver!r}")


def test_semver_unsupported_ranges_fail_closed():
    helper = load_helper()
    for rng in [
        "workspace:*",
        "file:../local",
        "git+https://example.com/x.git",
        "github:user/repo",
        "npm:other@1.0.0",
        "link:../pkg",
        "portal:./x",
        "",
        "not a range",
    ]:
        try:
            helper.semver_satisfies(rng, "1.0.0")
        except helper.UnsupportedRange:
            continue
        raise AssertionError(f"expected UnsupportedRange for {rng!r}")


def test_semver_pick_latest():
    helper = load_helper()
    versions = ["1.0.0", "1.2.0", "1.11.0", "2.0.0", "1.9.9-beta.1", "0.9.0"]
    eq(helper.pick_latest_version("^1.0.0", versions), "1.11.0", "caret range")
    eq(helper.pick_latest_version("~1.2.0", versions), "1.2.0", "tilde range")
    eq(helper.pick_latest_version(">=1.0.0 <2.0.0", versions), "1.11.0", "intersection")
    try:
        helper.pick_latest_version("^3.0.0", versions)
    except helper.NoMatchingVersion:
        pass
    else:
        raise AssertionError("expected NoMatchingVersion")


# --------------------------------------------------------------------------
# PEP 440 / PyPI unit tests
# --------------------------------------------------------------------------

def test_pep440_specifier():
    helper = load_helper()
    ok = helper.specifier_satisfies
    cases = [
        ("==1.2.3", "1.2.3", True),
        ("==1.2.3", "1.2.4", False),
        ("==1.0.*", "1.0.9", True),
        ("==1.0.*", "1.1.0", False),
        ("!=1.2.3", "1.2.4", True),
        ("!=1.2.3", "1.2.3", False),
        (">=1.0,!=1.0.5", "1.0.6", True),
        (">=1.0,!=1.0.5", "1.0.5", False),
        ("~=2.2", "2.9", True),
        ("~=2.2", "3.0", False),
        ("~=1.4.5", "1.4.9", True),
        ("~=1.4.5", "1.5.0", False),
        (">1.0", "1.0.1", True),
        ("<2.0", "1.9.9", True),
        ("<=2.0", "2.0", True),
    ]
    for spec, ver, expected in cases:
        eq(ok(spec, ver), expected, f"specifier {spec!r} vs {ver!r}")


def test_pep440_unsupported_fails_closed():
    helper = load_helper()
    for spec in ["==1.0,,", "~~1.0", "@1.0", "===<x>"]:
        try:
            helper.specifier_satisfies(spec, "1.0.0")
        except helper.UnsupportedSpecifier:
            continue
        raise AssertionError(f"expected UnsupportedSpecifier for {spec!r}")


def test_wheel_tag_compatibility():
    helper = load_helper()
    compat = helper.wheel_tag_compatible
    vi = sys.version_info
    cp = f"cp{vi[0]}{vi[1]}"  # e.g. cp314 on this host
    eq(compat(cp, cp, "manylinux_2_17_x86_64"), True, "native tag")
    eq(compat("py3", "none", "any"), True, "pure python wheel")
    eq(compat("py2", "none", "any"), False, "py2 wheel")
    eq(compat("py2.py3", "none", "any"), True, "dual py2/py3 wheel")
    eq(compat("cp39", "abi3", "manylinux2014_x86_64"), True, "abi3 wheel")
    eq(compat(f"cp{vi[0]}{vi[1] + 1}", "none", "any"), False, "future python tag")
    eq(compat(cp, "cp314t" if vi[:2] == (3, 14) else "whatever",
               "manylinux_2_17_x86_64"), False, "wrong ABI")
    eq(compat("pp311", "pp311", "manylinux_2_17_x86_64"), False, "pypy wheel")
    eq(compat(cp, cp, "win_amd64"), False, "wrong platform")


def test_wheel_filename_tags():
    helper = load_helper()
    eq(helper.wheel_filename_tags("foo-1.0-py3-none-any.whl"),
       [("py3", "none", "any")], "simple wheel name")
    eq(helper.wheel_filename_tags("foo-1.0-cp311-cp311-manylinux_2_39_x86_64.whl"),
       [("cp311", "cp311", "manylinux_2_39_x86_64")], "platform wheel name")
    try:
        helper.wheel_filename_tags("foo-1.0-.whl")
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError for malformed wheel name")


# --------------------------------------------------------------------------
# safe extraction unit tests
# --------------------------------------------------------------------------

def make_tar_bytes(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, data, typ in entries:
            info = tarfile.TarInfo(name)
            if typ == "dir":
                info.type = tarfile.DIRTYPE
                tf.addfile(info)
            elif typ == "file":
                raw = data.encode()
                info.size = len(raw)
                tf.addfile(info, io.BytesIO(raw))
            elif typ == "symlink":
                info.type = tarfile.SYMTYPE
                info.linkname = data
                tf.addfile(info)
    return buf.getvalue()


def test_safe_tar_rejects_traversal_and_specials(tmp_root):
    helper = load_helper()
    good = make_tar_bytes([("package/a.txt", "hello", "file"), ("package/sub", "", "dir")])
    outdir = os.path.join(tmp_root, "t1")
    helper.extract_tar_safe(good, outdir, strip_prefix="package/")
    eq(open(os.path.join(outdir, "a.txt")).read(), "hello", "file content")
    check(os.path.isdir(os.path.join(outdir, "sub")), "dir extracted")

    evil = make_tar_bytes([("../escape.txt", "x", "file")])
    try:
        helper.extract_tar_safe(evil, os.path.join(tmp_root, "t2"), strip_prefix="")
    except helper.UnsafeArchive:
        pass
    else:
        raise AssertionError("expected UnsafeArchive for ../ escape")

    evil2 = make_tar_bytes([("/abs.txt", "x", "file")])
    try:
        helper.extract_tar_safe(evil2, os.path.join(tmp_root, "t3"), strip_prefix="")
    except helper.UnsafeArchive:
        pass
    else:
        raise AssertionError("expected UnsafeArchive for absolute path")

    evil3 = make_tar_bytes([("lnk", "/etc/passwd", "symlink")])
    try:
        helper.extract_tar_safe(evil3, os.path.join(tmp_root, "t4"), strip_prefix="")
    except helper.UnsafeArchive:
        pass
    else:
        raise AssertionError("expected UnsafeArchive for escaping symlink")


def test_safe_zip_rejects_traversal(tmp_root):
    helper = load_helper()
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        zf.writestr("ok.txt", "data")
        zf.writestr("../escape.txt", "x")
    try:
        helper.extract_zip_safe(buf.getvalue(), os.path.join(tmp_root, "z1"))
    except helper.UnsafeArchive:
        pass
    else:
        raise AssertionError("expected UnsafeArchive for ../ in zip")

    buf2 = io.BytesIO()
    with zipfile.ZipFile(buf2, "w") as zf:
        zf.writestr("pkg/__init__.py", "")
    helper.extract_zip_safe(buf2.getvalue(), os.path.join(tmp_root, "z2"))
    check(os.path.isfile(os.path.join(tmp_root, "z2", "pkg", "__init__.py")), "zip file extracted")


# --------------------------------------------------------------------------
# fake registry server
# --------------------------------------------------------------------------

def tar_gz(files):
    """files: dict path->bytes (or None for dir). Returns .tar.gz bytes with
    a top-level 'package/' prefix like npm tarballs."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for path, data in files.items():
            name = "package/" + path
            info = tarfile.TarInfo(name)
            if data is None:
                info.type = tarfile.DIRTYPE
                tf.addfile(info)
            else:
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def crate_tar_gz(root_name, version, files):
    """Real .crate archives carry a '{name}-{version}/' top-level directory."""
    prefix = f"{root_name}-{version}"
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for path, data in files.items():
            name = f"{prefix}/{path}"
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def wheel_bytes(dist, version, entries, entry_points=None, data_scripts=None):
    dist_info = f"{dist}-{version}.dist-info"
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        for path, data in entries.items():
            zf.writestr(path, data)
        zf.writestr(f"{dist_info}/METADATA",
                    f"Metadata-Version: 2.1\nName: {dist}\nVersion: {version}\n")
        if entry_points:
            zf.writestr(f"{dist_info}/entry_points.txt", entry_points)
        if data_scripts:
            for name, data in data_scripts.items():
                zf.writestr(f"{dist}-{version}.data/scripts/{name}", data)
    return buf.getvalue()


def npm_integrity(data, algo="sha512"):
    digest = hashlib.new(algo, data).digest()
    return f"{algo}-" + base64.b64encode(digest).decode()


class FakeRegistry:
    """Localhost HTTP server faking npm, PyPI and crates.io endpoints."""

    def __init__(self):
        self.npm_packages = {}    # name -> packument dict
        self.npm_tarballs = {}    # url path -> bytes
        self.pypi = {}            # (name, version-or-None) -> payload dict
        self.pypi_files = {}      # url path -> bytes
        self.crates_api = {}      # (name, version) -> payload dict
        self.crates_index = {}    # sparse path -> [lines dicts]
        self.crates_files = {}    # url path -> bytes
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def _send(self, code, body, ctype="application/json"):
                if isinstance(body, str):
                    body = body.encode()
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                path = self.path.split("?", 1)[0]
                try:
                    code, body, ctype = outer.route(path, self.headers)
                except KeyError:
                    code, body, ctype = 404, "not found", "text/plain"
                self._send(code, body, ctype)

            def do_HEAD(self):
                self.do_GET()

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def route(self, path, headers):
        # exact file routes first (tarballs, wheels, .crate bytes)
        if path in self.npm_tarballs:
            return 200, self.npm_tarballs[path], "application/octet-stream"
        if path in self.pypi_files:
            return 200, self.pypi_files[path], "application/octet-stream"
        if path in self.crates_files:
            return 200, self.crates_files[path], "application/octet-stream"
        # crates sparse registry config and index files
        if path == "/config.json":
            return 200, json.dumps({
                "dl": f"http://127.0.0.1:{self.port}/crates",
                "api": f"http://127.0.0.1:{self.port}",
            }).encode(), "application/json"
        idx_path = path[1:] if path.startswith("/") else path
        if idx_path in self.crates_index:
            lines = "".join(json.dumps(line) + "\n" for line in self.crates_index[idx_path])
            return 200, lines, "application/json"
        # crates.io API: /api/v1/crates/<name>/<version>
        if path.startswith("/api/v1/crates/"):
            parts = path.split("/")
            if len(parts) == 6:
                key = (parts[4], parts[5])
                if key in self.crates_api:
                    return 200, json.dumps(self.crates_api[key]).encode(), "application/json"
            raise KeyError(path)
        # PyPI JSON endpoints
        if path.startswith("/pypi/") and path.endswith("/json"):
            rest = path[len("/pypi/"):-len("/json")]
            parts = rest.split("/")
            if len(parts) == 1:
                key = (parts[0], None)
            elif len(parts) == 2:
                key = (parts[0], parts[1])
            else:
                raise KeyError(path)
            if key in self.pypi:
                return 200, json.dumps(self.pypi[key]).encode(), "application/json"
            raise KeyError(path)
        # npm packuments: /<name> (scope percent-encoded as-is)
        if path[1:] in self.npm_packages:
            body = json.dumps(self.npm_packages[path[1:]]).encode()
            return 200, body, "application/json"
        raise KeyError(path)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()


def base_url(reg):
    return f"http://127.0.0.1:{reg.port}"


def run_helper(source, name, version, reg=None, cwd=None, expect_ok=True):
    env = {
        "PATH": "/usr/bin:/bin",
        "ENTROPY_REG_NPM_BASE": base_url(reg),
        "ENTROPY_REG_PYPI_BASE": base_url(reg),
        "ENTROPY_REG_CRATES_API_BASE": base_url(reg),
        "ENTROPY_REG_CRATES_STATIC_BASE": base_url(reg),
        "ENTROPY_REG_CRATES_INDEX_BASE": base_url(reg),
        "ENTROPY_CARGO_SOURCE_CRATES_IO": f"sparse+http://127.0.0.1:{reg.port}/",
    }
    proc = subprocess.run(
        [sys.executable, "-I", HELPER, source, name, version],
        cwd=cwd, env=env, capture_output=True, text=True, timeout=600,
    )
    if expect_ok:
        eq(proc.returncode, 0, f"helper failed: {proc.stderr}")
    return proc


def fresh_scratch(root, label):
    path = os.path.join(root, label)
    os.makedirs(path)
    return path


# --------------------------------------------------------------------------
# npm CLI seam
# --------------------------------------------------------------------------

def add_npm_package(reg, name, version, deps=None, optional=None, bins=None,
                     os_field=None, cpu_field=None, extra_versions=None):
    dist = {"integrity": None, "tarball": f"{base_url(reg)}/{name}/-/{name.split('/')[-1]}-{version}.tgz"}
    ver = {
        "name": name,
        "version": version,
        "dist": dist,
        "dependencies": deps or {},
        "optionalDependencies": optional or {},
    }
    if bins:
        ver["bin"] = bins
    if os_field is not None:
        ver["os"] = os_field
    if cpu_field is not None:
        ver["cpu"] = cpu_field
    packument = reg.npm_packages.get(name, {"name": name, "dist-tags": {}, "versions": {}})
    packument["versions"][version] = ver
    reg.npm_packages[name] = packument
    for v in extra_versions or []:
        packument["versions"].setdefault(v, {"name": name, "version": v, "dist": {"integrity": "sha512-AAAA"}})
    return ver


def test_npm_cli_installs_tree_and_bins(tmp_root):
    reg_holder = {}
    with FakeRegistry() as reg:
        reg_holder["reg"] = reg
        # dependency: a library with a tarball
        dep_files = {"index.js": b"module.exports = 1;\n"}
        dep_data = tar_gz(dep_files)
        add_npm_package(reg, "dep-lib", "1.4.0")
        reg.npm_tarballs[f"/dep-lib/-/dep-lib-1.4.0.tgz"] = dep_data
        reg.npm_packages["dep-lib"]["versions"]["1.4.0"]["dist"]["integrity"] = npm_integrity(dep_data)

        root_data = tar_gz({
            "index.js": b"const dep = require('dep-lib');\nmodule.exports = dep;\n",
            "cli.js": b"#!/usr/bin/env node\nconsole.log('hi', require('dep-lib'));\n",
        })
        ver = add_npm_package(reg, "cool-cli", "2.0.0",
                              deps={"dep-lib": "^1.0.0"}, bins={"cool": "cli.js"})
        ver["dist"]["integrity"] = npm_integrity(root_data)
        reg.npm_tarballs["/cool-cli/-/cool-cli-2.0.0.tgz"] = root_data

        scratch = fresh_scratch(tmp_root, "npm-cli")
        proc = run_helper("npm", "cool-cli", "2.0.0", reg, cwd=scratch)
        check("cool-cli@2.0.0" in proc.stdout, f"guidance missing: {proc.stdout!r}")
        check("out/bin/cool" in proc.stdout, "bin guidance missing")
        # tree layout
        check(os.path.isfile(os.path.join(scratch, "out", "node_modules", "dep-lib", "index.js")),
              "dependency installed")
        check(os.path.isfile(os.path.join(scratch, "out", "node_modules", "cool-cli", "cli.js")),
              "root package installed")
        link = os.path.join(scratch, "out", "bin", "cool")
        check(os.path.islink(link), "bin must be a symlink")
        target = os.readlink(link)
        check(not os.path.isabs(target), f"bin link must be relative: {target}")
        resolved = os.path.realpath(link)
        check(resolved.startswith(os.path.realpath(os.path.join(scratch, "out"))),
              f"bin link escapes out tree: {resolved}")
        # manifest outside out
        manifest_path = os.path.join(scratch, "manifest.json")
        check(os.path.isfile(manifest_path), "manifest.json missing")
        manifest = json.load(open(manifest_path))
        eq(manifest["source"], "npm", "manifest source")
        eq(manifest["name"], "cool-cli", "manifest name")
        eq(manifest["version"], "2.0.0", "manifest version")
        names = sorted(p["name"] for p in manifest["packages"])
        eq(names, ["cool-cli", "dep-lib"], "manifest packages")
        # the installed CLI actually runs (node present?)
        node = shutil.which("node")
        if node:
            run = subprocess.run([node, os.path.realpath(link)], capture_output=True, text=True, timeout=60)
            eq(run.returncode, 0, f"installed CLI failed: {run.stderr}")


def test_npm_integrity_mismatch_fails(tmp_root):
    with FakeRegistry() as reg:
        data = tar_gz({"index.js": b"x\n"})
        ver = add_npm_package(reg, "bad-integ", "1.0.0")
        ver["dist"]["integrity"] = npm_integrity(b"other bytes")
        reg.npm_tarballs["/bad-integ/-/bad-integ-1.0.0.tgz"] = data
        scratch = fresh_scratch(tmp_root, "npm-integ")
        proc = run_helper("npm", "bad-integ", "1.0.0", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "must fail on integrity mismatch")
        check("integrity" in proc.stderr.lower(), f"stderr must mention integrity: {proc.stderr!r}")
        check(not os.path.exists(os.path.join(scratch, "out", "node_modules", "bad-integ")),
              "partial tree must not be left behind")


def test_npm_unsupported_dependency_spec_fails_closed(tmp_root):
    with FakeRegistry() as reg:
        data = tar_gz({"index.js": b"x\n"})
        ver = add_npm_package(reg, "weird-deps", "1.0.0", deps={"evil": "workspace:*"})
        ver["dist"]["integrity"] = npm_integrity(data)
        reg.npm_tarballs["/weird-deps/-/weird-deps-1.0.0.tgz"] = data
        scratch = fresh_scratch(tmp_root, "npm-weird")
        proc = run_helper("npm", "weird-deps", "1.0.0", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "must fail closed on unsupported dep spec")
        check("workspace:*" in proc.stderr or "unsupported" in proc.stderr.lower(),
              f"stderr must explain: {proc.stderr!r}")


def test_npm_missing_version_fails(tmp_root):
    with FakeRegistry() as reg:
        add_npm_package(reg, "ghost", "1.0.0")
        scratch = fresh_scratch(tmp_root, "npm-ghost")
        proc = run_helper("npm", "ghost", "9.9.9", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "must fail when pinned version absent")


def test_npm_optional_dependency_skipped_when_unresolvable(tmp_root):
    with FakeRegistry() as reg:
        data = tar_gz({"index.js": b"x\n"})
        ver = add_npm_package(reg, "opt-dep", "1.0.0",
                              optional={"fsevents": "^2.0.0"})
        ver["dist"]["integrity"] = npm_integrity(data)
        reg.npm_tarballs["/opt-dep/-/opt-dep-1.0.0.tgz"] = data
        scratch = fresh_scratch(tmp_root, "npm-opt")
        proc = run_helper("npm", "opt-dep", "1.0.0", reg, cwd=scratch)
        check(proc.returncode == 0, f"optional dep must not break install: {proc.stderr}")
        check(not os.path.exists(os.path.join(scratch, "out", "node_modules", "fsevents")),
              "unresolvable optional dep must be skipped")


def _add_simple_npm_package(reg, name, version, deps=None, optional=None,
                             bins=None, data=None):
    if data is None:
        pkg_json = json.dumps({"name": name, "version": version}).encode()
        data = tar_gz({"package.json": pkg_json,
                       "index.js": b"module.exports = {};\n"})
    ver = add_npm_package(reg, name, version, deps=deps, optional=optional, bins=bins)
    ver["dist"]["integrity"] = npm_integrity(data)
    reg.npm_tarballs[f"/{name}/-/{name.split('/')[-1]}-{version}.tgz"] = data
    return data


def test_npm_optional_failure_keeps_required_dependencies(tmp_root):
    # an optional subtree that cannot resolve must be dropped without taking
    # any required package (including the root) down with it
    with FakeRegistry() as reg:
        _add_simple_npm_package(reg, "ghost-lib", "1.0.0")  # only 1.0.0 exists
        _add_simple_npm_package(reg, "dep-bad", "1.0.0", deps={"ghost-lib": "^9.0.0"})
        _add_simple_npm_package(reg, "dep-ok", "1.0.0")
        root_data = _add_simple_npm_package(
            reg, "keep-root", "1.0.0",
            deps={"dep-ok": "^1.0.0"}, optional={"dep-bad": "^1.0.0"})
        scratch = fresh_scratch(tmp_root, "npm-opt-rollback")
        proc = run_helper("npm", "keep-root", "1.0.0", reg, cwd=scratch)
        check(proc.returncode == 0, f"required deps must survive: {proc.stderr}")
        check(os.path.isfile(os.path.join(scratch, "out", "node_modules",
                                           "dep-ok", "index.js")),
              "required dependency must stay installed")
        check(not os.path.exists(os.path.join(scratch, "out", "node_modules", "dep-bad")),
              "failed optional subtree must be absent")
        check(not os.path.exists(os.path.join(scratch, "out", "node_modules", "ghost-lib")),
              "unresolvable optional dep must be absent")


def test_npm_optional_cannot_displace_required_dependency(tmp_root):
    # a nested optional subtree claims leaf@2 first; a later REQUIRED path
    # needs leaf@1: the optional contribution must be evicted, not the
    # required dependency rejected
    with FakeRegistry() as reg:
        _add_simple_npm_package(reg, "leaf", "1.0.0")
        _add_simple_npm_package(reg, "leaf", "2.0.0")
        _add_simple_npm_package(reg, "branch-a", "1.0.0", optional={"leaf": "^2.0.0"})
        _add_simple_npm_package(reg, "branch-b", "1.0.0", deps={"leaf": "^1.0.0"})
        _add_simple_npm_package(reg, "dep-mid", "1.0.0",
                                 deps={"branch-a": "^1.0.0", "branch-b": "^1.0.0"})
        _add_simple_npm_package(reg, "evict-root", "1.0.0", deps={"dep-mid": "^1.0.0"})
        scratch = fresh_scratch(tmp_root, "npm-evict")
        proc = run_helper("npm", "evict-root", "1.0.0", reg, cwd=scratch)
        check(proc.returncode == 0, f"required path must win: {proc.stderr}")
        leaf_pkg = os.path.join(scratch, "out", "node_modules", "leaf", "package.json")
        check(os.path.isfile(leaf_pkg), "leaf must be installed for the required path")
        leaf_meta = json.load(open(leaf_pkg))
        eq(leaf_meta["version"], "1.0.0", "required range must select leaf 1.x")


def test_npm_transitive_bad_name_fails_before_paths(tmp_root):
    # a hostile packument must not be able to steer writes outside out/
    with FakeRegistry() as reg:
        _add_simple_npm_package(reg, "hostile-root", "1.0.0",
                                 deps={"../../evil": "^1.0.0"})
        scratch = fresh_scratch(tmp_root, "npm-hostile")
        proc = run_helper("npm", "hostile-root", "1.0.0", reg, cwd=scratch,
                          expect_ok=False)
        check(proc.returncode != 0, "invalid transitive name must fail closed")
        check("invalid" in proc.stderr.lower(), f"stderr must explain: {proc.stderr!r}")
        check(not os.path.exists(os.path.join(scratch, "out")), "no out/ on failure")
        check(not os.path.exists(os.path.join(scratch, "out-build")),
              "no partial tree on failure")
        check(not os.path.exists(os.path.join(scratch, "..", "evil")),
              "no writes outside the scratch dir")


def test_npm_bin_collision_rejected(tmp_root):
    with FakeRegistry() as reg:
        _add_simple_npm_package(reg, "pkg-a", "1.0.0", bins={"tool": "cli.js"},
                                 data=tar_gz({"cli.js": b"#!/usr/bin/env node\n"}))
        _add_simple_npm_package(reg, "pkg-b", "1.0.0", bins={"tool": "cli.js"},
                                 data=tar_gz({"cli.js": b"#!/usr/bin/env node\n"}))
        _add_simple_npm_package(reg, "collision-root", "1.0.0",
                                 deps={"pkg-a": "^1.0.0", "pkg-b": "^1.0.0"})
        scratch = fresh_scratch(tmp_root, "npm-collision")
        proc = run_helper("npm", "collision-root", "1.0.0", reg, cwd=scratch,
                          expect_ok=False)
        check(proc.returncode != 0, "bin name collision must fail closed")
        check("collision" in proc.stderr.lower(), f"stderr must explain: {proc.stderr!r}")


def test_npm_aggregate_download_limit_enforced(tmp_root):
    # shared aggregate caps apply across the whole resolution, not per file
    helper = load_helper()
    with FakeRegistry() as reg:
        # incompressible content so the gzip tarball really exceeds the cap
        blob = os.urandom(20000)
        big = tar_gz({"index.js": blob})
        check(len(big) > 1024, "fixture tarball must exceed the test cap")
        ver = add_npm_package(reg, "big-pkg", "1.0.0")
        ver["dist"]["integrity"] = npm_integrity(big)
        reg.npm_tarballs["/big-pkg/-/big-pkg-1.0.0.tgz"] = big
        scratch = fresh_scratch(tmp_root, "npm-limit")
        os.environ["ENTROPY_REG_NPM_BASE"] = base_url(reg)
        saved_limit = helper.MAX_TOTAL_FILE_BYTES
        try:
            helper._reset_limits()
            helper.MAX_TOTAL_FILE_BYTES = 1024
            try:
                helper.install_npm("big-pkg", "1.0.0", scratch)
            except helper.FetchError as exc:
                check("limit" in exc.message, f"error must cite the limit: {exc.message}")
            else:
                raise AssertionError("expected aggregate download limit failure")
        finally:
            helper.MAX_TOTAL_FILE_BYTES = saved_limit
            os.environ.pop("ENTROPY_REG_NPM_BASE", None)
        check(not os.path.exists(os.path.join(scratch, "out")), "no out/ on limit failure")


def test_npm_os_constraint_required_dep(tmp_root):
    with FakeRegistry() as reg:
        data = tar_gz({"index.js": b"x\n"})
        # win32-only required dependency on a linux host must fail closed
        add_npm_package(reg, "win-only", "1.0.0", os_field=["win32"])
        reg.npm_packages["win-only"]["versions"]["1.0.0"]["dist"]["integrity"] = npm_integrity(b"z")
        reg.npm_tarballs["/win-only/-/win-only-1.0.0.tgz"] = b"z"
        ver = add_npm_package(reg, "needs-win", "1.0.0", deps={"win-only": "^1.0.0"})
        ver["dist"]["integrity"] = npm_integrity(data)
        reg.npm_tarballs["/needs-win/-/needs-win-1.0.0.tgz"] = data
        scratch = fresh_scratch(tmp_root, "npm-os")
        proc = run_helper("npm", "needs-win", "1.0.0", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "win32-only required dep must fail on linux")


# --------------------------------------------------------------------------
# PyPI CLI seam
# --------------------------------------------------------------------------

def add_pypi_release(reg, name, version, files):
    norm = name.lower().replace("_", "-")
    payload = {
        "info": {
            "name": name,
            "version": version,
            "requires_dist": [],
            "requires_python": None,
            "yanked": False,
        },
        "releases": {version: files},
        "urls": files,
    }
    reg.pypi[(norm, version)] = payload
    reg.pypi[(norm, None)] = payload


def test_wheel_metadata_is_never_a_directory_path():
    helper = load_helper()
    for name in ("../tool", "path/tool", "/opt/tool", "bad\\tool"):
        try:
            helper.wheel_filename_tags(f"{name}-1.0-py3-none-any.whl")
        except ValueError:
            continue
        raise AssertionError("unsafe wheel name accepted")


def test_pypi_wheel_installs_and_console_script_runs(tmp_root):
    with FakeRegistry() as reg:
        # dependency wheel (pure python)
        dep_whl = wheel_bytes("depwalk", "0.3.0", {
            "depwalk/__init__.py": "VALUE = 41\n",
        })
        # root wheel with a console script
        root_whl = wheel_bytes("walkcli", "1.2.0", {
            "walkcli/__init__.py": "from depwalk import VALUE\n",
            "walkcli/main.py": (
                "import sys\n"
                "from depwalk import VALUE\n"
                "def main():\n"
                "    print('walking', VALUE + 1)\n"
                "    return 0\n"
            ),
        }, entry_points="[console_scripts]\nwalk = walkcli.main:main\n")
        def pypi_entry(files, version, requires_dist=None):
            return {
                "info": {"name": "x", "version": version, "requires_dist": requires_dist or [],
                         "requires_python": None, "yanked": False},
                "releases": {version: files},
                "urls": files,
            }
        # register dep wheel
        dep_norm = "depwalk"
        reg.pypi[(dep_norm, "0.3.0")] = pypi_entry(
            [{"filename": "depwalk-0.3.0-py3-none-any.whl",
              "url": f"{base_url(reg)}/files/depwalk-0.3.0-py3-none-any.whl",
              "packagetype": "bdist_wheel", "python_version": "py3",
              "digests": {"sha256": hashlib.sha256(dep_whl).hexdigest()},
              "yanked": False, "size": len(dep_whl)}],
            "0.3.0")
        reg.pypi[(dep_norm, None)] = reg.pypi[(dep_norm, "0.3.0")]
        reg.pypi_files["/files/depwalk-0.3.0-py3-none-any.whl"] = dep_whl
        # register root wheel with dependency on depwalk
        reg.pypi[("walkcli", "1.2.0")] = pypi_entry(
            [{"filename": "walkcli-1.2.0-py3-none-any.whl",
              "url": f"{base_url(reg)}/files/walkcli-1.2.0-py3-none-any.whl",
              "packagetype": "bdist_wheel", "python_version": "py3",
              "digests": {"sha256": hashlib.sha256(root_whl).hexdigest()},
              "yanked": False, "size": len(root_whl)}],
            "1.2.0", requires_dist=["depwalk>=0.2"])
        reg.pypi[("walkcli", None)] = reg.pypi[("walkcli", "1.2.0")]
        reg.pypi_files["/files/walkcli-1.2.0-py3-none-any.whl"] = root_whl

        scratch = fresh_scratch(tmp_root, "pypi-cli")
        proc = run_helper("pypi", "walkcli", "1.2.0", reg, cwd=scratch)
        check("walkcli@1.2.0" in proc.stdout, f"guidance missing: {proc.stdout!r}")
        site = None
        libdir = os.path.join(scratch, "out", "lib")
        for entry in os.listdir(libdir):
            if entry.startswith("python3"):
                site = os.path.join(libdir, entry, "site-packages")
        check(site and os.path.isdir(site), "site-packages tree missing")
        check(os.path.isfile(os.path.join(site, "depwalk", "__init__.py")),
              "dependency wheel not installed")
        check(os.path.isfile(os.path.join(site, "walkcli", "main.py")),
              "root wheel not installed")
        script = os.path.join(scratch, "out", "bin", "walk")
        check(os.path.isfile(script), "console script missing")
        mode = os.stat(script).st_mode
        check(stat.S_IMODE(mode) & stat.S_IXUSR, "console script must be executable")
        wrapper_text = open(script, encoding="utf-8").read()
        check("version_info" in wrapper_text,
              "wrapper must carry an interpreter-version guard")
        run = subprocess.run([script], capture_output=True, text=True, timeout=60)
        eq(run.returncode, 0, f"console script failed: {run.stderr}")
        eq(run.stdout.strip(), "walking 42", "console script output")


def test_pypi_no_compatible_wheel_fails(tmp_root):
    with FakeRegistry() as reg:
        whl = wheel_bytes("onlywin", "1.0.0", {"onlywin/__init__.py": ""})
        files = [
            {"filename": "onlywin-1.0.0-cp311-cp311-win_amd64.whl",
             "url": f"{base_url(reg)}/files/onlywin.whl",
             "packagetype": "bdist_wheel", "python_version": "cp311",
             "digests": {"sha256": hashlib.sha256(whl).hexdigest()},
             "yanked": False, "size": len(whl)},
            {"filename": "onlywin-1.0.0.tar.gz",
             "url": f"{base_url(reg)}/files/onlywin.tar.gz",
             "packagetype": "sdist", "python_version": "source",
             "digests": {"sha256": hashlib.sha256(b"sdist").hexdigest()},
             "yanked": False, "size": 5},
        ]
        reg.pypi[("onlywin", "1.0.0")] = {
            "info": {"name": "onlywin", "version": "1.0.0", "requires_dist": [],
                     "requires_python": None, "yanked": False},
            "releases": {"1.0.0": files},
            "urls": files,
        }
        reg.pypi[("onlywin", None)] = reg.pypi[("onlywin", "1.0.0")]
        reg.pypi_files["/files/onlywin.whl"] = whl
        scratch = fresh_scratch(tmp_root, "pypi-nowheel")
        proc = run_helper("pypi", "onlywin", "1.0.0", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "must fail when no compatible wheel")
        check("wheel" in proc.stderr.lower(), f"stderr must explain: {proc.stderr!r}")


def test_pypi_requires_dist_marker_skips_extra(tmp_root):
    with FakeRegistry() as reg:
        whl = wheel_bytes("markcli", "1.0.0", {"markcli/__init__.py": ""})
        files = [
            {"filename": "markcli-1.0.0-py3-none-any.whl",
             "url": f"{base_url(reg)}/files/markcli.whl",
             "packagetype": "bdist_wheel", "python_version": "py3",
             "digests": {"sha256": hashlib.sha256(whl).hexdigest()},
             "yanked": False, "size": len(whl)},
        ]
        reg.pypi[("markcli", "1.0.0")] = {
            "info": {"name": "markcli", "version": "1.0.0",
                     "requires_dist": [
                         "pytest-mock; extra == \"test\"",
                         "black; extra == \"dev\"",
                         "six; python_version < \"3\"",
                     ],
                     "requires_python": None, "yanked": False},
            "releases": {"1.0.0": files},
            "urls": files,
        }
        reg.pypi[("markcli", None)] = reg.pypi[("markcli", "1.0.0")]
        reg.pypi_files["/files/markcli.whl"] = whl
        scratch = fresh_scratch(tmp_root, "pypi-marker")
        proc = run_helper("pypi", "markcli", "1.0.0", reg, cwd=scratch)
        eq(proc.returncode, 0, f"marker-gated deps must be skipped: {proc.stderr}")
        site = None
        for entry in os.listdir(os.path.join(scratch, "out", "lib")):
            site = os.path.join(scratch, "out", "lib", entry, "site-packages")
        check(not os.path.exists(os.path.join(site, "six")), "py2-only dep must be skipped")
        check(not os.path.exists(os.path.join(site, "pytest_mock")),
              "extra-gated (test) dep must be skipped")
        check(not os.path.exists(os.path.join(site, "black")),
              "extra-gated (dev group) dep must be skipped")


def add_pypi_wheel(reg, name, version, entries, requires_dist=None):
    """Register a pure-python wheel for name@version on the fake registry."""
    norm = name.lower().replace("_", "-")
    whl = wheel_bytes(name, version, entries)
    # PEP 427 escapes distribution-name hyphens in the wheel filename.
    filename = f"{name.replace('-', '_')}-{version}-py3-none-any.whl"
    url_path = f"/files/{filename}"
    file_meta = {
        "filename": filename,
        "url": f"{base_url(reg)}{url_path}",
        "packagetype": "bdist_wheel",
        "python_version": "py3",
        "digests": {"sha256": hashlib.sha256(whl).hexdigest()},
        "yanked": False,
        "size": len(whl),
    }
    reg.pypi_files[url_path] = whl
    reg.pypi[(norm, version)] = {
        "info": {"name": name, "version": version,
                 "requires_dist": requires_dist or [],
                 "requires_python": None, "yanked": False},
        "releases": {version: [file_meta]},
        "urls": [file_meta],
    }
    full = reg.pypi.get((norm, None))
    if full is None:
        full = {"info": {"name": name, "version": version, "requires_dist": [],
                         "requires_python": None, "yanked": False},
                "releases": {}, "urls": []}
        reg.pypi[(norm, None)] = full
    full["releases"].setdefault(version, []).append(file_meta)
    return whl


def test_pypi_version_constraint_honored(tmp_root):
    # a normal ">=2.0,<2.5" constraint must select 2.0.0, never 3.0.0 or 1.0.0
    with FakeRegistry() as reg:
        for v in ("1.0.0", "2.0.0", "3.0.0"):
            add_pypi_wheel(reg, "shared", v,
                           {"shared/__init__.py": f"V = '{v}'\n".encode()})
        add_pypi_wheel(reg, "cons-root", "1.0.0",
                       {"consroot/__init__.py": b""},
                       requires_dist=["shared>=2.0,<2.5"])
        scratch = fresh_scratch(tmp_root, "pypi-constraint")
        proc = run_helper("pypi", "cons-root", "1.0.0", reg, cwd=scratch)
        site = None
        for entry in os.listdir(os.path.join(scratch, "out", "lib")):
            site = os.path.join(scratch, "out", "lib", entry, "site-packages")
        check(os.path.isdir(os.path.join(site, "shared-2.0.0.dist-info")),
              "constraint-compliant version must be installed")
        check(not os.path.isdir(os.path.join(site, "shared-3.0.0.dist-info")),
              "upper bound must exclude 3.0.0")
        check(not os.path.isdir(os.path.join(site, "shared-1.0.0.dist-info")),
              "lower bound must exclude 1.0.0")


def test_pypi_conflicting_constraints_fail_closed(tmp_root):
    with FakeRegistry() as reg:
        for v in ("1.0.0", "2.0.0", "3.0.0"):
            add_pypi_wheel(reg, "shared", v,
                           {"shared/__init__.py": f"V = '{v}'\n".encode()})
        add_pypi_wheel(reg, "parent-a", "1.0.0", {"parenta/__init__.py": b""},
                       requires_dist=["shared>=2.0"])
        add_pypi_wheel(reg, "parent-b", "1.0.0", {"parentb/__init__.py": b""},
                       requires_dist=["shared<2.0"])
        add_pypi_wheel(reg, "conf-root", "1.0.0", {"confroot/__init__.py": b""},
                       requires_dist=["parent-a", "parent-b"])
        scratch = fresh_scratch(tmp_root, "pypi-conflict")
        proc = run_helper("pypi", "conf-root", "1.0.0", reg, cwd=scratch,
                          expect_ok=False)
        check(proc.returncode != 0, "conflicting constraints must fail closed")
        check("conflict" in proc.stderr.lower(), f"stderr must explain: {proc.stderr!r}")
        check(not os.path.exists(os.path.join(scratch, "out")), "no out/ on failure")


def test_pypi_file_overlap_rejected(tmp_root):
    # two wheels shipping the same file path must be rejected, not overwritten
    with FakeRegistry() as reg:
        add_pypi_wheel(reg, "walkdep", "1.0.0",
                       {"clash.txt": b"dep", "walkdep/__init__.py": b""})
        add_pypi_wheel(reg, "walkroot", "1.0.0",
                       {"clash.txt": b"root", "walkroot/__init__.py": b""},
                       requires_dist=["walkdep"])
        scratch = fresh_scratch(tmp_root, "pypi-overlap")
        proc = run_helper("pypi", "walkroot", "1.0.0", reg, cwd=scratch,
                          expect_ok=False)
        check(proc.returncode != 0, "file overlap must fail closed")
        check("overlap" in proc.stderr.lower(), f"stderr must explain: {proc.stderr!r}")
        check(not os.path.exists(os.path.join(scratch, "out")), "no out/ on failure")


# --------------------------------------------------------------------------
# crates.io CLI seam (needs cargo + bwrap + a rust toolchain)
# --------------------------------------------------------------------------

def crates_available():
    if not shutil.which("bwrap"):
        return False, "bwrap missing"
    home = os.path.expanduser("~")
    rustup = os.path.join(home, ".rustup")
    if not os.path.isdir(os.path.join(rustup, "toolchains")):
        return False, "rustup toolchains missing"
    settings = os.path.join(rustup, "settings.toml")
    default = None
    if os.path.isfile(settings):
        import re
        text = open(settings).read()
        m = re.search(r'default_toolchain\s*=\s*"([^"]+)"', text)
        if m:
            default = m.group(1)
    if default is None:
        entries = os.listdir(os.path.join(rustup, "toolchains"))
        if len(entries) != 1:
            return False, "cannot determine default toolchain"
        default = entries[0]
    tc = os.path.join(rustup, "toolchains", default)
    if not os.path.isfile(os.path.join(tc, "bin", "cargo")):
        return False, "toolchain cargo missing"
    return True, tc


def test_crates_io_builds_cli_in_sandbox(tmp_root):
    ok, info = crates_available()
    if not ok:
        print(f"     (skip: {info})")
        return
    with FakeRegistry() as reg:
        # dependency crate
        dep_crate = crate_tar_gz("sandbox-dep", "0.1.0", {
            "Cargo.toml": b'[package]\nname = "sandbox-dep"\nversion = "0.1.0"\nedition = "2021"\n',
            "src/lib.rs": b"pub fn answer() -> u32 { 42 }\n",
        })
        # root CLI crate depending on it
        lock = f'''version = 4
[[package]]
name = "sandbox-cli"
version = "0.1.0"
dependencies = ["sandbox-dep"]

[[package]]
name = "sandbox-dep"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{hashlib.sha256(dep_crate).hexdigest()}"
'''
        root_crate = crate_tar_gz("sandbox-cli", "0.1.0", {
            "Cargo.lock": lock.encode(),
            "build.rs": b'''fn main() {
                let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
                assert!(std::fs::write(source.join("should-be-read-only"), "x").is_err());
            }''',
            "Cargo.toml": (b'[package]\nname = "sandbox-cli"\nversion = "0.1.0"\n'
                           b'edition = "2021"\n\n[dependencies]\n'
                           b'sandbox-dep = "0.1"\n'),
            "src/main.rs": b"fn main() {\n    println!(\"sandbox says {}\\n\", sandbox_dep::answer());\n}\n",
        })
        def index_line(name, version, data, deps):
            return {"name": name, "vers": version, "deps": deps,
                    "cksum": hashlib.sha256(data).hexdigest(),
                    "features": {}, "features10": {}, "yanked": False,
                    "v": None, "audit_hash": None}
        reg.crates_index["sa/nd/sandbox-dep"] = [
            index_line("sandbox-dep", "0.1.0", dep_crate, [])]
        reg.crates_index["sa/nd/sandbox-cli"] = [
            index_line("sandbox-cli", "0.1.0", root_crate,
                       [{"name": "sandbox-dep", "req": "^0.1", "features": [],
                         "optional": False, "uses_deprecated_registry": None,
                         "target": None, "registry": None, "kind": None,
                         "rename": None, "path": None}])]
        reg.crates_files[f"/crates/sandbox-dep/0.1.0/download"] = dep_crate
        reg.crates_files["/crates/sandbox-dep/sandbox-dep-0.1.0.crate"] = dep_crate
        reg.crates_files[f"/crates/sandbox-cli/0.1.0/download"] = root_crate
        # static.crates.io style path used for the root crate download
        reg.crates_files[f"/crates/sandbox-cli/sandbox-cli-0.1.0.crate"] = root_crate
        reg.crates_api[("sandbox-cli", "0.1.0")] = {
            "version": {"num": "0.1.0", "checksum": hashlib.sha256(root_crate).hexdigest(),
                        "yanked": False, "bin_names": ["sandbox-cli"]},
            "dependencies": [],
        }
        scratch = fresh_scratch(tmp_root, "crates-cli")
        proc = run_helper("crates.io", "sandbox-cli", "0.1.0", reg, cwd=scratch)
        binary = os.path.join(scratch, "out", "bin", "sandbox-cli")
        check(os.path.isfile(binary), f"built binary missing: {proc.stdout!r}")
        with open(binary, "rb") as fh:
            eq(fh.read(4), b"\x7fELF", "output must be an ELF binary")
        mode = os.stat(binary).st_mode
        check(stat.S_IMODE(mode) & stat.S_IXUSR, "binary must be executable")
        run = subprocess.run([binary], capture_output=True, text=True, timeout=60)
        eq(run.returncode, 0, f"built binary failed: {run.stderr}")
        check("sandbox says 42" in run.stdout, "built binary output wrong")


def test_crates_io_checksum_mismatch_fails(tmp_root):
    ok, _ = crates_available()
    if not ok:
        print("     (skip: no rust toolchain)")
        return
    with FakeRegistry() as reg:
        root_crate = crate_tar_gz("tamper-cli", "0.1.0", {
            "Cargo.toml": b'[package]\nname = "tamper-cli"\nversion = "0.1.0"\nedition = "2021"\n',
            "src/main.rs": b"fn main() {}\n",
        })
        reg.crates_api[("tamper-cli", "0.1.0")] = {
            "version": {"num": "0.1.0", "checksum": "0" * 64, "yanked": False},
            "dependencies": [],
        }
        reg.crates_files["/crates/tamper-cli/tamper-cli-0.1.0.crate"] = root_crate
        scratch = fresh_scratch(tmp_root, "crates-tamper")
        proc = run_helper("crates.io", "tamper-cli", "0.1.0", reg, cwd=scratch, expect_ok=False)
        check(proc.returncode != 0, "checksum mismatch must fail")
        check("checksum" in proc.stderr.lower() or "integrity" in proc.stderr.lower(),
              f"stderr must explain: {proc.stderr!r}")


# --------------------------------------------------------------------------
# CLI contract tests
# --------------------------------------------------------------------------

def test_cli_rejects_bad_arguments(tmp_root):
    scratch = fresh_scratch(tmp_root, "cli-args")
    proc = subprocess.run([sys.executable, "-I", HELPER], cwd=scratch,
                          env={"PATH": "/usr/bin:/bin"}, capture_output=True, text=True)
    check(proc.returncode != 0, "no args must fail")
    check(proc.stderr.strip() != "", "must explain on stderr")
    proc = subprocess.run([sys.executable, "-I", HELPER, "gem", "foo", "1.0.0"],
                          cwd=scratch, env={"PATH": "/usr/bin:/bin"},
                          capture_output=True, text=True)
    check(proc.returncode != 0, "unknown source must fail")
    check("source" in proc.stderr.lower(), "must mention source")


def main():
    tmp_root = tempfile.mkdtemp(prefix="install-registries-tests-",
                                dir=os.environ.get("TMPDIR", "/arboretum"))
    try:
        import functools
        tests = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
        for fn in tests:
            import inspect
            params = inspect.signature(fn).parameters
            if "tmp_root" in params:
                test(functools.partial(fn, tmp_root))
            else:
                test(fn)
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)
    print(f"\n{len(PASSES)} passed, {len(FAILURES)} failed")
    for name, exc in FAILURES:
        print(f"  FAILED {name}: {exc}")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
