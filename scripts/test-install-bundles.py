#!/usr/bin/env python3
"""Focused tests for the sandbox-install bundle helper.

Covers crates/harness/src/sandbox_install/bundles.py (the helper the Rust
wrapper embeds with include_str! and launches as
``/usr/bin/python3 -I -c SOURCE source name version resolved-json state-dir
project`` in a fresh private empty cwd with cleared environment).

Tests drive the helper exactly the way the controller launches it, plus one
module-level seam that injects a fake fetcher so the Playwright zip layout can
be checked without network access. Scratch stays under TMPDIR (default
/arboretum); nothing in the repository is modified.

Catalog contract under test (mirrors crates/harness/src/sandbox_install/bundles.rs):

    {state}/bundles/{project}/catalogs/{catalog}.json
    {state}/bundles/{project}/archives/{catalog}/{archive}

    {"catalog": "<catalog name>",
     "entries": {"<name>": {"<version>": {
         "archive": "<filename>", "sha256": "<64 hex>",
         "size": <optional exact bytes>, "root": <optional top-level dir>}}}}

Playwright pins: chromium-headless-shell revision 1208, Chrome for Testing
145.0.7632.6, fixed host/path
https://storage.googleapis.com/chrome-for-testing-public/145.0.7632.6/linux64/chrome-headless-shell-linux64.zip
"""
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import types
import zipfile

ROOT = Path(__file__).resolve().parent.parent
HELPER = ROOT / "crates" / "harness" / "src" / "sandbox_install" / "bundles.py"
PYTHON = "/usr/bin/python3"

REVISION = "1208"
BROWSER_VERSION = "145.0.7632.6"
CFT_URL = (
    "https://storage.googleapis.com/chrome-for-testing-public/"
    "145.0.7632.6/linux64/chrome-headless-shell-linux64.zip"
)
BROWSER_DIR = "chromium_headless_shell-1208"
EXECUTABLE = "chrome-headless-shell-linux64/chrome-headless-shell"


def scratch_dir():
    base = os.environ.get("TMPDIR") or "/arboretum"
    if not Path(base).is_dir():
        base = "/arboretum"
    return tempfile.mkdtemp(prefix="entropy-install-bundles-", dir=base)


def sha256_of(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def write_catalog(state_dir, project, catalog, entries):
    catalog_dir = Path(state_dir) / "bundles" / project / "catalogs"
    catalog_dir.mkdir(parents=True, exist_ok=True)
    (catalog_dir / f"{catalog}.json").write_text(
        json.dumps({"catalog": catalog, "entries": entries})
    )


def write_archive(state_dir, project, catalog, archive_name, data):
    arch_dir = Path(state_dir) / "bundles" / project / "archives" / catalog
    arch_dir.mkdir(parents=True, exist_ok=True)
    path = arch_dir / archive_name
    path.write_bytes(data)
    return path


def make_tar_gz(members):
    """members: list of dicts with name, data (bytes or None), mode, type."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for member in members:
            info = tarfile.TarInfo(member["name"])
            info.type = member.get("type", tarfile.REGTYPE)
            info.mode = member.get("mode", 0o644)
            if member.get("linkname"):
                info.linkname = member["linkname"]
            data = member.get("data")
            if data is not None and member.get("type", tarfile.REGTYPE) == tarfile.REGTYPE:
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))
            else:
                tf.addfile(info)
    return buf.getvalue()


def resolved_catalog(source, name, version, sha, archive, size=None, root=None):
    value = {
        "kind": "catalog",
        "source": source,
        "name": name,
        "version": version,
        "sha256": sha,
        "archive": archive,
    }
    if size is not None:
        value["size"] = size
    if root is not None:
        value["root"] = root
    return value


def resolved_playwright(browser_version=BROWSER_VERSION, version=REVISION, url=CFT_URL):
    return {
        "kind": "playwright",
        "source": "playwright",
        "name": "chromium-headless-shell",
        "version": version,
        "browserVersion": browser_version,
        "url": url,
        "archive": "chrome-headless-shell-linux64.zip",
    }


def run_helper(cwd, source, name, version, resolved, state_dir, project, timeout=60):
    """Launch the helper exactly like the controller: -I -c, cleared env."""
    assert HELPER.is_file(), f"helper missing: {HELPER}"
    return subprocess.run(
        [PYTHON, "-I", "-c", HELPER.read_text(), source, name, version,
         json.dumps(resolved), str(state_dir), project],
        cwd=str(cwd), env={}, capture_output=True, text=True, timeout=timeout,
    )


def new_workdir(scratch):
    path = Path(scratch) / f"run-{len(os.listdir(scratch))}-{os.getpid()}"
    path.mkdir()
    return path


def main():
    failures = []
    scratch = Path(scratch_dir())

    def case(name, fn):
        try:
            fn()
            print(f"ok {name}")
        except AssertionError as error:
            failures.append((name, str(error)))
            print(f"FAIL {name}: {error}")

    # --- catalog: happy path -------------------------------------------------
    def catalog_extracts_verified_tree():
        state = scratch / "state-ok"
        state.mkdir()
        script = b"#!/bin/sh\nexit 0\n"
        notes = b"hello bundle\n"
        archive = make_tar_gz([
            {"name": "tool-1.0.0", "type": tarfile.DIRTYPE, "mode": 0o755},
            {"name": "tool-1.0.0/run.sh", "data": script, "mode": 0o755},
            {"name": "tool-1.0.0/NOTES.txt", "data": notes, "mode": 0o644},
        ])
        archive_name = "tool-1.0.0.tar.gz"
        write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {
                "archive": archive_name,
                "sha256": sha256_of(state / "bundles/proj/archives/acme" / archive_name),
                "size": len(archive),
                "root": "tool-1.0.0",
            }}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0",
                                    sha256_of(state / "bundles/proj/archives/acme" / archive_name),
                                    archive_name, size=len(archive), root="tool-1.0.0")
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode == 0, f"helper failed: {result.stderr}"
        out = work / "out"
        assert (out / "tool-1.0.0" / "run.sh").read_bytes() == script
        assert (out / "tool-1.0.0" / "NOTES.txt").read_bytes() == notes
        mode = (out / "tool-1.0.0" / "run.sh").stat().st_mode
        assert stat.S_IMODE(mode) == 0o755, f"exec bit lost: {oct(stat.S_IMODE(mode))}"
        assert not (work / "out.partial").exists(), "staging left behind"
        stdout = result.stdout
        assert "./out" in stdout, f"stdout must point at ./out: {stdout!r}"
        assert str(work) not in stdout, f"stdout leaks host path: {stdout!r}"
        assert "tool" in stdout and "1.0.0" in stdout, stdout

    # --- catalog: integrity and pin enforcement ------------------------------
    def catalog_rejects_tampered_archive():
        state = scratch / "state-tamper"
        state.mkdir()
        archive = make_tar_gz([{"name": "tool/a.txt", "data": b"a", "mode": 0o644}])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
        path.write_bytes(archive + b"tampered")
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted a tampered archive"
        assert not (work / "out").exists(), "tampered run produced ./out"
        assert not (work / "out.partial").exists(), "tampered run left staging"
        assert result.stderr.strip(), "failure must explain on stderr"

    def catalog_rejects_size_mismatch():
        state = scratch / "state-size"
        state.mkdir()
        archive = make_tar_gz([{"name": "tool/a.txt", "data": b"a", "mode": 0o644}])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        good_sha = sha256_of(path)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": good_sha,
                               "size": len(archive) + 999}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", good_sha, archive_name,
                                    size=len(archive) + 999)
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted a size-mismatched archive"
        assert not (work / "out").exists()

    def catalog_rejects_manifest_change_after_approval():
        state = scratch / "state-swap"
        state.mkdir()
        archive = make_tar_gz([{"name": "tool/a.txt", "data": b"a", "mode": 0o644}])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        approved = sha256_of(path)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": approved}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", approved, archive_name)
        # The catalog changes after approval (new pin, same archive).
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": "0" * 64}}
        })
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper ran a bundle whose pin changed after approval"
        assert not (work / "out").exists()

    def catalog_rejects_unknown_bundle():
        state = scratch / "state-unknown"
        state.mkdir()
        write_catalog(state, "proj", "acme", {})
        work = new_workdir(scratch)
        resolved = resolved_catalog("acme", "tool", "1.0.0", "0" * 64, "tool.tar.gz")
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted an unknown bundle"
        assert not (work / "out").exists()

    # --- catalog: archive member safety --------------------------------------
    def catalog_rejects_unsafe_member_names():
        for bad_name in ("../escape.txt", "/absolute.txt"):
            state = scratch / f"state-unsafe-{abs(hash(bad_name))}"
            state.mkdir()
            archive = make_tar_gz([{"name": bad_name, "data": b"x", "mode": 0o644}])
            archive_name = "tool.tar.gz"
            path = write_archive(state, "proj", "acme", archive_name, archive)
            write_catalog(state, "proj", "acme", {
                "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
            })
            resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
            work = new_workdir(scratch)
            result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
            assert result.returncode != 0, f"helper accepted member {bad_name!r}"
            assert not (work / "out").exists()
            assert not (work.parent / "escape.txt").exists(), "escaped member was written"

    def catalog_rejects_special_files():
        state = scratch / "state-fifo"
        state.mkdir()
        archive = make_tar_gz([
            {"name": "tool", "type": tarfile.DIRTYPE, "mode": 0o755},
            {"name": "tool/pipe", "type": tarfile.FIFOTYPE, "mode": 0o644},
        ])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted a special file"
        assert not (work / "out").exists()

    def catalog_symlink_policy():
        # Contained symlink: allowed and preserved.
        state = scratch / "state-symlink-ok"
        state.mkdir()
        archive = make_tar_gz([
            {"name": "tool", "type": tarfile.DIRTYPE, "mode": 0o755},
            {"name": "tool/real.txt", "data": b"real", "mode": 0o644},
            {"name": "tool/link.txt", "type": tarfile.SYMTYPE, "linkname": "real.txt"},
        ])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode == 0, f"contained symlink rejected: {result.stderr}"
        link = work / "out" / "tool" / "link.txt"
        assert link.is_symlink(), "contained symlink was not preserved"
        assert link.read_text() == "real", "symlink does not resolve inside out"

        # A package must not redirect later writes via a directory alias.
        archive = make_tar_gz([
            {"name": "tool/lib", "type": tarfile.DIRTYPE, "mode": 0o755},
            {"name": "tool/alias", "type": tarfile.SYMTYPE, "linkname": "lib"},
            {"name": "tool/alias/content", "data": b"unexpected"},
        ])
        path.write_bytes(archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
        result = run_helper(new_workdir(scratch), "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "wrote a file through an archive symlink"

        # Escaping symlink: rejected.
        state2 = scratch / "state-symlink-bad"
        state2.mkdir()
        archive2 = make_tar_gz([
            {"name": "tool/escape", "type": tarfile.SYMTYPE, "linkname": "../../outside"},
        ])
        path2 = write_archive(state2, "proj", "acme", archive_name, archive2)
        write_catalog(state2, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path2)}}
        })
        resolved2 = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path2), archive_name)
        work2 = new_workdir(scratch)
        result2 = run_helper(work2, "acme", "tool", "1.0.0", resolved2, state2, "proj")
        assert result2.returncode != 0, "escaping symlink accepted"
        assert not (work2 / "out").exists()

    def catalog_root_mismatch_rejected():
        state = scratch / "state-root"
        state.mkdir()
        archive = make_tar_gz([{"name": "other/a.txt", "data": b"a", "mode": 0o644}])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path),
                               "root": "tool-1.0.0"}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name,
                                    root="tool-1.0.0")
        work = new_workdir(scratch)
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted an archive without the pinned root"
        assert not (work / "out").exists()

    # --- playwright: pre-download guards -------------------------------------
    def playwright_rejects_unpinned_revision():
        state = scratch / "state-pw"
        state.mkdir()
        work = new_workdir(scratch)
        result = run_helper(work, "playwright", "chromium-headless-shell", "9999",
                            resolved_playwright(version="9999"), state, "proj")
        assert result.returncode != 0, "helper accepted an unpinned revision"
        assert not (work / "out").exists()

    def playwright_rejects_wrong_name():
        state = scratch / "state-pw2"
        state.mkdir()
        work = new_workdir(scratch)
        result = run_helper(work, "playwright", "chromium", "1208",
                            resolved_playwright(), state, "proj")
        assert result.returncode != 0, "helper accepted a different browser name"

    def playwright_rejects_tampered_resolved_json():
        state = scratch / "state-pw3"
        state.mkdir()
        work = new_workdir(scratch)
        result = run_helper(work, "playwright", "chromium-headless-shell", "1208",
                            resolved_playwright(browser_version="144.0.0.0"), state, "proj")
        assert result.returncode != 0, "helper accepted a tampered resolved JSON"
        assert not (work / "out").exists()

    # --- playwright: tree layout via injected fetcher ------------------------
    def load_helper(module_name):
        # exec instead of the import machinery: no __pycache__ in the source tree.
        assert HELPER.is_file(), f"helper missing: {HELPER}"
        module = types.ModuleType(module_name)
        exec(compile(HELPER.read_text(), str(HELPER), "exec"), module.__dict__)
        return module

    def playwright_builds_registry_tree():
        module = load_helper("entropy_bundles")

        zip_buf = io.BytesIO()
        with zipfile.ZipFile(zip_buf, "w") as zf:
            # Real Chrome for Testing zips carry the chrome-headless-shell-linux64
            # top level; the helper extracts them inside the registry browser dir.
            info = zipfile.ZipInfo(EXECUTABLE)
            info.external_attr = (0o100755 << 16) | 0o100755
            zf.writestr(info, b"#!/bin/sh\nexit 0\n")
            lib = zipfile.ZipInfo("chrome-headless-shell-linux64/libffmpeg.so")
            lib.external_attr = (0o100644 << 16) | 0o100644
            zf.writestr(lib, b"fake-lib")
        zip_bytes = zip_buf.getvalue()

        def fake_fetch(url, dest, max_bytes):
            Path(dest).write_bytes(zip_bytes)

        work = new_workdir(scratch)
        stdout = io.StringIO()
        old_stdout = sys.stdout
        try:
            sys.stdout = stdout
            module.stage_playwright(resolved_playwright(), work, fake_fetch)
        finally:
            sys.stdout = old_stdout
        browser = work / "out" / BROWSER_DIR
        exe = browser / "chrome-headless-shell-linux64" / "chrome-headless-shell"
        assert exe.is_file(), "headless shell executable missing from the tree"
        assert stat.S_IMODE(exe.stat().st_mode) == 0o755, "executable bit not preserved"
        assert (browser / "INSTALLATION_COMPLETE").exists(), \
            "registry marker missing; playwright will treat the install as unused"
        assert not (work / "out.partial").exists(), "staging left behind"
        assert "PLAYWRIGHT_BROWSERS_PATH" in stdout.getvalue(), \
            f"stdout must explain PLAYWRIGHT_BROWSERS_PATH: {stdout.getvalue()!r}"
        assert BROWSER_DIR in stdout.getvalue(), stdout.getvalue()

    def playwright_rejects_zip_without_executable():
        module = load_helper("entropy_bundles2")
        zip_buf = io.BytesIO()
        with zipfile.ZipFile(zip_buf, "w") as zf:
            zf.writestr("chrome-headless-shell-linux64/notes.txt", b"no binary")
        zip_bytes = zip_buf.getvalue()

        def fake_fetch(url, dest, max_bytes):
            Path(dest).write_bytes(zip_bytes)

        work = new_workdir(scratch)
        try:
            module.stage_playwright(resolved_playwright(), work, fake_fetch)
        except module.BundleError:
            pass
        else:
            raise AssertionError("zip without the executable was accepted")
        assert not (work / "out").exists(), "failed run produced ./out"

    # --- contract hygiene -----------------------------------------------------
    def helper_requires_exact_argv():
        work = new_workdir(scratch)
        result = subprocess.run(
            [PYTHON, "-I", "-c", HELPER.read_text(), "playwright"],
            cwd=str(work), env={}, capture_output=True, text=True, timeout=60,
        )
        assert result.returncode != 0, "helper accepted wrong argv count"
        assert result.stderr.strip()

    def helper_refuses_existing_out():
        state = scratch / "state-existing"
        state.mkdir()
        archive = make_tar_gz([{"name": "tool/a.txt", "data": b"a", "mode": 0o644}])
        archive_name = "tool.tar.gz"
        path = write_archive(state, "proj", "acme", archive_name, archive)
        write_catalog(state, "proj", "acme", {
            "tool": {"1.0.0": {"archive": archive_name, "sha256": sha256_of(path)}}
        })
        resolved = resolved_catalog("acme", "tool", "1.0.0", sha256_of(path), archive_name)
        work = new_workdir(scratch)
        (work / "out").mkdir()
        result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper clobbered an existing ./out"
        assert not (work / "out.partial").exists()

    def helper_rejects_unsafe_identifiers():
        state = scratch / "state-ident"
        state.mkdir()
        work = new_workdir(scratch)
        resolved = resolved_catalog("acme", "tool", "1.0.0", "0" * 64, "tool.tar.gz")
        for project in ("../escape", "with space", ""):
            result = run_helper(work, "acme", "tool", "1.0.0", resolved, state, project)
            assert result.returncode != 0, f"helper accepted project {project!r}"
        result = run_helper(work, "../catalog", "tool", "1.0.0", resolved, state, "proj")
        assert result.returncode != 0, "helper accepted a catalog name with a slash"

    case("catalog: extracts a SHA-pinned archive and preserves the tree",
         catalog_extracts_verified_tree)
    case("catalog: rejects a tampered archive", catalog_rejects_tampered_archive)
    case("catalog: rejects a size-mismatched archive", catalog_rejects_size_mismatch)
    case("catalog: rejects a pin that changed after approval",
         catalog_rejects_manifest_change_after_approval)
    case("catalog: rejects an unknown bundle", catalog_rejects_unknown_bundle)
    case("catalog: rejects unsafe member names", catalog_rejects_unsafe_member_names)
    case("catalog: rejects special files", catalog_rejects_special_files)
    case("catalog: allows contained symlinks, rejects escaping ones",
         catalog_symlink_policy)
    case("catalog: rejects an archive without the pinned root",
         catalog_root_mismatch_rejected)
    case("playwright: rejects an unpinned revision", playwright_rejects_unpinned_revision)
    case("playwright: rejects a different browser name", playwright_rejects_wrong_name)
    case("playwright: rejects a tampered resolved JSON",
         playwright_rejects_tampered_resolved_json)
    case("playwright: builds the registry tree with marker and exec bit",
         playwright_builds_registry_tree)
    case("playwright: rejects a zip without the executable",
         playwright_rejects_zip_without_executable)
    case("contract: requires exact argv", helper_requires_exact_argv)
    case("contract: refuses to clobber an existing ./out", helper_refuses_existing_out)
    case("contract: rejects unsafe identifiers", helper_rejects_unsafe_identifiers)

    shutil.rmtree(scratch, ignore_errors=True)
    if failures:
        for name, message in failures:
            print(f"FAILED: {name}: {message}")
        raise SystemExit(1)
    print("all install-bundles tests passed")


if __name__ == "__main__":
    main()
