#!/usr/bin/env python3
"""Stage one trusted bundle for an Entropy sandbox install.

The controller resolves a bundle before proposing it and again immediately
before executing it (crates/harness/src/sandbox_install/bundles.rs). After the
operator approves, the controller launches this helper in a fresh private empty
working directory with cleared environment, capped time and cancellation:

    /usr/bin/python3 -I -c SOURCE source name version resolved-json state-dir project

The helper never trusts the approved JSON blindly: it re-derives the expected
resolution from the controller state (catalog) or from the pins embedded below
(Playwright) and fails closed when the two differ. Nothing downloaded is ever
executed; the result is a portable tree at ./out (staged as ./out.partial and
renamed atomically), with strict size limits and archive validation.

Catalog contract (kept in sync with bundles.rs):

    {state}/bundles/{project}/catalogs/{catalog}.json
    {state}/bundles/{project}/archives/{catalog}/{archive}

    {"catalog": "<catalog name>",
     "entries": {"<name>": {"<version>": {
         "archive": "<filename>", "sha256": "<64 lowercase hex>",
         "size": <optional exact archive bytes>,
         "root": <optional sole top-level entry required inside the archive>}}}}

Playwright pins (kept in sync with bundles.rs and web/package.json's pinned
playwright-core 1.58.2): chromium-headless-shell revision 1208 maps to Chrome
for Testing 145.0.7632.6. The only trusted verification input is
web/node_modules/playwright-core/browsers.json, which the Rust resolver checks;
the download host and path below are fixed, and the archive layout is the one
Playwright's own registry expects:
<PLAYWRIGHT_BROWSERS_PATH>/chromium_headless_shell-1208/chrome-headless-shell-linux64/chrome-headless-shell
plus the INSTALLATION_COMPLETE marker the registry requires for new-style
browsers.
"""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import sys
import tarfile
import urllib.error
import urllib.request
import zipfile

# --- Playwright pins (mirror bundles.rs) -------------------------------------
PLAYWRIGHT_SOURCE = "playwright"
PLAYWRIGHT_NAME = "chromium-headless-shell"
PLAYWRIGHT_REVISION = "1208"
PLAYWRIGHT_BROWSER_VERSION = "145.0.7632.6"
CFT_URL = (
    "https://storage.googleapis.com/chrome-for-testing-public/"
    "145.0.7632.6/linux64/chrome-headless-shell-linux64.zip"
)
ZIP_ARCHIVE = "chrome-headless-shell-linux64.zip"
BROWSER_DIR = "chromium_headless_shell-1208"
EXECUTABLE = "chrome-headless-shell-linux64/chrome-headless-shell"
MARKER = "INSTALLATION_COMPLETE"

# --- strict limits -------------------------------------------------------------
IDENT_RE = re.compile(r"^[A-Za-z0-9._+\-]{1,128}$")
MAX_RESOLVED_JSON_BYTES = 64 * 1024
MAX_CATALOG_BYTES = 1024 * 1024
DEFAULT_ARCHIVE_LIMIT = 512 * 1024 * 1024
MAX_DOWNLOAD_BYTES = 512 * 1024 * 1024
MAX_EXTRACTED_BYTES = 2 * 1024 * 1024 * 1024
MAX_ENTRIES = 100_000
CHUNK = 1024 * 1024
DOWNLOAD_TIMEOUT_SEC = 60
USAGE_ENTRY_LIMIT = 10

STAGING_TREE = "out.partial"
STAGING_DOWNLOAD = "out.partial.zip"


class BundleError(Exception):
    """A bundle that must not be staged; the message is safe for stderr."""


def check_ident(value, label):
    if not isinstance(value, str) or not IDENT_RE.fullmatch(value) or value in (".", ".."):
        raise BundleError(f"invalid {label}: expected 1-128 chars of A-Z a-z 0-9 . _ + -")
    return value


def _safe_member_name(name):
    """Return the parts of a tar/zip member name, or raise when unsafe."""
    if not name or name.startswith("/") or name.startswith("\\"):
        raise BundleError(f"unsafe archive member name: {name!r}")
    parts = name.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise BundleError(f"unsafe archive member name: {name!r}")
    return parts


def read_json_limited(path, limit, label):
    try:
        with open(path, "rb") as handle:
            data = handle.read(limit + 1)
    except OSError as error:
        raise BundleError(f"cannot read {label} {path.name}: {error.strerror}") from error
    if len(data) > limit:
        raise BundleError(f"{label} {path.name} exceeds {limit} bytes")
    try:
        value = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BundleError(f"{label} {path.name} is not valid JSON") from error
    if not isinstance(value, dict):
        raise BundleError(f"{label} {path.name} is not a JSON object")
    return value


def catalog_manifest_path(state_dir, project, catalog):
    return Path(state_dir) / "bundles" / project / "catalogs" / f"{catalog}.json"


def catalog_archive_path(state_dir, project, catalog, archive):
    return Path(state_dir) / "bundles" / project / "archives" / catalog / archive


def resolve_catalog(state_dir, project, catalog, name, version):
    """Re-derive the catalog resolution from controller state (never from argv JSON)."""
    manifest_path = catalog_manifest_path(state_dir, project, catalog)
    manifest = read_json_limited(manifest_path, MAX_CATALOG_BYTES, "catalog manifest")
    if manifest.get("catalog") != catalog:
        raise BundleError("catalog manifest does not match the requested catalog")
    entries = manifest.get("entries")
    if not isinstance(entries, dict):
        raise BundleError("catalog manifest has no entries object")
    by_name = entries.get(name)
    if not isinstance(by_name, dict):
        raise BundleError(f"catalog {catalog} has no bundle {name}")
    entry = by_name.get(version)
    if not isinstance(entry, dict):
        raise BundleError(f"catalog {catalog} has no {name} {version}")
    archive = entry.get("archive")
    if not isinstance(archive, str) or not IDENT_RE.match(archive) or archive in (".", ".."):
        raise BundleError(f"catalog entry {name} {version} has no plain archive name")
    sha = entry.get("sha256")
    if not isinstance(sha, str) or not re.match(r"^[a-f0-9]{64}$", sha):
        raise BundleError(f"catalog entry {name} {version} has no valid sha256 pin")
    expected = {
        "kind": "catalog",
        "source": catalog,
        "name": name,
        "version": version,
        "sha256": sha,
        "archive": archive,
    }
    size = entry.get("size")
    if size is not None:
        if isinstance(size, bool) or not isinstance(size, int) or size < 0:
            raise BundleError(f"catalog entry {name} {version} has an invalid size pin")
        expected["size"] = size
    root = entry.get("root")
    if root is not None:
        check_ident(root, "root")
        expected["root"] = root
    return expected


def compare_approved(resolved_arg, expected):
    """The approved JSON must equal what this helper resolves right now.

    Accepts the raw argv text (production) or an already-parsed object (tests).
    """
    if isinstance(resolved_arg, str):
        if len(resolved_arg) > MAX_RESOLVED_JSON_BYTES:
            raise BundleError("resolved-json argument is too large")
        try:
            resolved = json.loads(resolved_arg)
        except json.JSONDecodeError as error:
            raise BundleError("resolved-json is not valid JSON") from error
    else:
        resolved = resolved_arg
    if not isinstance(resolved, dict):
        raise BundleError("resolved-json is not a JSON object")
    if resolved != expected:
        raise BundleError(
            "approved bundle no longer matches the current resolution; re-approve it")
    return resolved


def _check_out_free(workdir):
    if (Path(workdir) / "out").exists():
        raise BundleError("refusing to overwrite an existing ./out")


def _cleanup_staging(workdir):
    shutil.rmtree(Path(workdir) / STAGING_TREE, ignore_errors=True)
    try:
        os.unlink(Path(workdir) / STAGING_DOWNLOAD)
    except OSError:
        pass


def _write_limited(reader, dest, state):
    """Stream one member into dest, enforcing the global extracted-byte cap."""
    with open(dest, "xb") as out:
        while True:
            chunk = reader.read(CHUNK)
            if not chunk:
                break
            state["written"] += len(chunk)
            if state["written"] > MAX_EXTRACTED_BYTES:
                raise BundleError("extracted tree exceeds the size limit")
            out.write(chunk)


def _member_mode(member, default):
    mode = getattr(member, "mode", 0) or 0
    mode &= 0o777
    return mode if mode else default


def extract_tar(archive_file, staging, root):
    staging.mkdir(parents=True)
    links = []
    members = 0
    state = {"written": 0}
    try:
        with tarfile.open(archive_file, "r:*") as tf:
            for member in tf:
                members += 1
                if members > MAX_ENTRIES:
                    raise BundleError("archive has too many entries")
                parts = _safe_member_name(member.name)
                if root is not None and parts[0] != root:
                    raise BundleError(
                        f"archive does not match the pinned root {root!r}")
                target = Path(staging) / PurePosixPath(*parts)
                target.parent.mkdir(parents=True, exist_ok=True)
                kind = member.type
                if kind == tarfile.DIRTYPE:
                    target.mkdir(parents=True, exist_ok=True)
                    os.chmod(target, _member_mode(member, 0o755))
                    continue
                if kind == tarfile.REGTYPE:
                    handle = tf.extractfile(member)
                    if handle is None:
                        raise BundleError(f"cannot read archive member {member.name!r}")
                    with handle:
                        _write_limited(handle, target, state)
                    os.chmod(target, _member_mode(member, 0o644))
                    continue
                if kind == tarfile.SYMTYPE:
                    link = member.linkname
                    if not link or link.startswith("/"):
                        raise BundleError(f"unsafe symlink target in {member.name!r}")
                    candidate = os.path.normpath(os.path.join(os.path.dirname(member.name), link))
                    if candidate.startswith("../") or candidate == "..":
                        raise BundleError(f"symlink escapes ./out in {member.name!r}")
                    links.append((link, target))
                    continue
                raise BundleError(f"special file in archive: {member.name!r}")
    except tarfile.TarError as error:
        raise BundleError(f"archive is not a readable tar archive: {type(error).__name__}")
    if members == 0:
        raise BundleError("archive is empty")
    # Never extract through a link, including a chain of directory aliases.
    # The controller also checks the finished tree using RESOLVE_BENEATH.
    for link, target in links:
        os.symlink(link, target)


def copy_pinned_archive(path, dest):
    digest = hashlib.sha256()
    remaining = DEFAULT_ARCHIVE_LIMIT
    with open(path, "rb") as handle, open(dest, "xb") as output:
        while True:
            chunk = handle.read(CHUNK)
            if not chunk:
                break
            remaining -= len(chunk)
            if remaining < 0:
                raise BundleError("catalog archive exceeds the size limit")
            digest.update(chunk)
            output.write(chunk)
    return digest.hexdigest()


def stage_catalog(state_dir, project, catalog, name, version, resolved_arg, workdir):
    expected = resolve_catalog(state_dir, project, catalog, name, version)
    compare_approved(resolved_arg, expected)
    _check_out_free(workdir)
    archive_file = catalog_archive_path(state_dir, project, catalog, expected["archive"])
    try:
        meta = archive_file.stat()
    except OSError as error:
        raise BundleError(f"catalog archive is missing: {error.strerror}") from error
    if not stat.S_ISREG(meta.st_mode):
        raise BundleError("catalog archive is not a regular file")
    pinned_size = expected.get("size")
    if pinned_size is not None:
        if meta.st_size != pinned_size:
            raise BundleError("catalog archive size does not match the catalog pin")
    elif meta.st_size > DEFAULT_ARCHIVE_LIMIT:
        raise BundleError("catalog archive exceeds the size limit")
    verified = Path(workdir) / STAGING_DOWNLOAD
    if copy_pinned_archive(archive_file, verified) != expected["sha256"]:
        raise BundleError("catalog archive does not match the pinned SHA-256")
    staging = Path(workdir) / STAGING_TREE
    extract_tar(verified, staging, expected.get("root"))
    verified.unlink()
    os.rename(staging, Path(workdir) / "out")
    entries = sorted(p.name for p in (Path(workdir) / "out").iterdir())
    shown = ", ".join(entries[:USAGE_ENTRY_LIMIT])
    if len(entries) > USAGE_ENTRY_LIMIT:
        shown += f", ... (+{len(entries) - USAGE_ENTRY_LIMIT} more)"
    print(f"Bundle {catalog}/{name} {version} is ready in ./out.")
    print(f"Top-level entries under ./out: {shown if shown else '(none)'}")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise BundleError("browser download redirect refused")


def fetch_url_to_file(url, dest, max_bytes):
    """Download one fixed https URL to dest, enforcing the byte cap."""
    if url != CFT_URL:
        raise BundleError("unexpected browser source")
    request = urllib.request.Request(url, headers={"User-Agent": "entropy-bundle-helper"})
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
        with opener.open(request, timeout=DOWNLOAD_TIMEOUT_SEC) as response:
            remaining = max_bytes
            with open(dest, "wb") as out:
                while True:
                    chunk = response.read(CHUNK)
                    if not chunk:
                        break
                    remaining -= len(chunk)
                    if remaining < 0:
                        os.unlink(dest)
                        raise BundleError("download exceeds the size limit")
                    out.write(chunk)
    except BundleError:
        raise
    except urllib.error.HTTPError as error:
        raise BundleError(f"download failed with HTTP {error.code}") from error
    except OSError as error:
        raise BundleError(f"download failed: {error.strerror or type(error).__name__}") from error


def zip_member_mode(info, name):
    if name == EXECUTABLE:
        return 0o755
    recorded = (info.external_attr >> 16) & 0o777
    if recorded & 0o111:
        return recorded
    return 0o644


def extract_zip(zip_file, browser_dir):
    """Validate and extract a Chrome for Testing zip into the browser directory.

    The archive layout is fixed: every member lives under
    ``chrome-headless-shell-linux64/`` and the headless shell executable must be
    present. Extraction is streaming, size-capped and CRC-checked; the result
    gets the INSTALLATION_COMPLETE marker Playwright's registry requires.
    """
    browser_dir.mkdir(parents=True)
    members = 0
    total = 0
    state = {"written": 0}
    names = set()
    with zipfile.ZipFile(zip_file) as zf:
        infos = zf.infolist()
        if len(infos) > MAX_ENTRIES:
            raise BundleError("archive has too many entries")
        for info in infos:
            parts = _safe_member_name(info.filename)
            if parts[0] != "chrome-headless-shell-linux64":
                raise BundleError(f"unexpected archive layout: {info.filename!r}")
            if info.is_dir():
                continue
            names.add(info.filename)
            total += info.file_size
            if total > MAX_EXTRACTED_BYTES:
                raise BundleError("uncompressed archive exceeds the size limit")
        if EXECUTABLE not in names:
            raise BundleError("archive does not contain the headless shell executable")
        for info in infos:
            parts = _safe_member_name(info.filename)
            target = Path(browser_dir) / PurePosixPath(*parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            if info.is_dir():
                os.chmod(target, 0o755)
                continue
            with zf.open(info) as handle:
                _write_limited(handle, target, state)
            os.chmod(target, zip_member_mode(info, info.filename))
    marker = Path(browser_dir) / MARKER
    marker.write_bytes(b"")
    os.chmod(marker, 0o644)


def playwright_expected():
    return {
        "kind": "playwright",
        "source": PLAYWRIGHT_SOURCE,
        "name": PLAYWRIGHT_NAME,
        "version": PLAYWRIGHT_REVISION,
        "browserVersion": PLAYWRIGHT_BROWSER_VERSION,
        "url": CFT_URL,
        "archive": ZIP_ARCHIVE,
    }


def stage_playwright(resolved_arg, workdir, fetch):
    """Resolve against the embedded pins, download, validate and stage the tree.

    ``resolved_arg`` is the raw approved JSON text; ``fetch(url, dest, max_bytes)``
    is injectable so tests can stage a fixture archive without network access.
    """
    expected = playwright_expected()
    compare_approved(resolved_arg, expected)
    _check_out_free(workdir)
    staging = Path(workdir) / STAGING_TREE
    download = Path(workdir) / STAGING_DOWNLOAD
    fetch(CFT_URL, download, MAX_DOWNLOAD_BYTES)
    try:
        extract_zip(download, staging / BROWSER_DIR)
    except BaseException:
        _cleanup_staging(workdir)
        raise
    os.rename(staging, Path(workdir) / "out")
    os.unlink(download)
    print(
        f"{PLAYWRIGHT_NAME} revision {PLAYWRIGHT_REVISION} "
        f"(Chrome for Testing {PLAYWRIGHT_BROWSER_VERSION}) is ready in ./out.")
    print(
        "Set PLAYWRIGHT_BROWSERS_PATH to ./out (the registry root); the browser is then found at")
    print(f"{BROWSER_DIR}/{EXECUTABLE} relative to that directory.")


def main(argv):
    if len(argv) != 6:
        raise BundleError(
            "usage: source name version resolved-json state-dir project")
    source, name, version, resolved_arg, state_arg, project = argv
    check_ident(source, "source")
    check_ident(name, "name")
    check_ident(version, "version")
    check_ident(project, "project")
    if not state_arg:
        raise BundleError("state-dir must not be empty")
    workdir = Path(".")
    if source == PLAYWRIGHT_SOURCE:
        if name != PLAYWRIGHT_NAME:
            raise BundleError(
                f"unsupported playwright bundle {name!r}; "
                f"only {PLAYWRIGHT_NAME} is supported")
        if version != PLAYWRIGHT_REVISION:
            raise BundleError(
                f"unsupported {PLAYWRIGHT_NAME} revision {version!r}; "
                f"only {PLAYWRIGHT_REVISION} is supported")
        try:
            stage_playwright(resolved_arg, workdir, fetch_url_to_file)
        except BaseException:
            _cleanup_staging(workdir)
            raise
        return
    try:
        stage_catalog(state_arg, project, source, name, version, resolved_arg, workdir)
    except BaseException:
        _cleanup_staging(workdir)
        raise


def run(argv):
    try:
        main(argv)
    except BundleError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except Exception as error:  # noqa: BLE001 - the helper must stay quiet and safe
        print(f"error: unexpected {type(error).__name__}: {str(error)[:200]}",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(run(sys.argv[1:]))
