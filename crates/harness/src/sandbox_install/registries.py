#!/usr/bin/env python3
"""Standalone controller-owned registry installer.

Usage:  /usr/bin/python3 -I registries.py <source> <name> <version>

source is one of: npm, pypi, crates.io.  The helper is embedded by the Rust
wrapper via include_str! and runs with a cleared environment inside a fresh
empty private temporary directory (the caller owns time/size caps and
cancellation).  It downloads the pinned package and its dependencies from
fixed HTTPS registry origins only (no redirects, no arbitrary URLs, no agent
config, no secrets, no workspace access), never executes package code on the
host, and materialises a self-contained portable install tree at ./out.
Supporting data (archives, cargo home, sources) stays outside ./out.

Layout produced:
  npm       out/node_modules/<pkg>/... plus out/bin/<cmd> relative symlinks
  pypi      out/lib/python3.X/site-packages/... plus out/bin/<script> wrappers
  crates.io out/bin/<bin> (built inside an unprivileged bwrap sandbox)

Exit codes: 0 ok, 1 usage, 2 fetch/integrity, 3 resolution, 4 build/install,
5 internal.  Success prints short relative usage guidance on stdout; failure
prints one self-authored line on stderr and exits nonzero.  No remote message
content is echoed.
"""

import base64
import ctypes
import hashlib
import hmac
import io
import json
import os
import platform
import pwd
import re
import signal
import subprocess
import sys
import tarfile
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import zipfile

# --------------------------------------------------------------------------
# limits and configuration
# --------------------------------------------------------------------------

HTTP_TIMEOUT_SEC = 60
MAX_METADATA_BYTES = 128 * 1024 * 1024
MAX_FILE_BYTES = 256 * 1024 * 1024
MAX_UNPACKED_BYTES = 1024 * 1024 * 1024
MAX_FILES_EXTRACTED = 50000
MAX_PACKAGES = 800

# Aggregate caps shared across the whole resolution of one run (metadata
# responses, downloaded artifact bytes, unpacked bytes, extracted entries).
MAX_TOTAL_METADATA_BYTES = 512 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 2 * 1024 * 1024 * 1024
MAX_TOTAL_UNPACKED_BYTES = 4 * 1024 * 1024 * 1024
MAX_TOTAL_ENTRIES = 200000


class _RunLimits:
    def __init__(self):
        self.metadata_bytes = 0
        self.file_bytes = 0
        self.unpacked_bytes = 0
        self.entries = 0


LIMITS = _RunLimits()


def _reset_limits():
    global LIMITS
    LIMITS = _RunLimits()


def _charge_metadata(n):
    LIMITS.metadata_bytes += n
    if LIMITS.metadata_bytes > MAX_TOTAL_METADATA_BYTES:
        raise FetchError("total metadata size limit exceeded")


def _charge_file_bytes(n):
    LIMITS.file_bytes += n
    if LIMITS.file_bytes > MAX_TOTAL_FILE_BYTES:
        raise FetchError("total download size limit exceeded")


def _charge_unpacked(n):
    LIMITS.unpacked_bytes += n
    if LIMITS.unpacked_bytes > MAX_TOTAL_UNPACKED_BYTES:
        raise UnsafeArchive("total unpacked size limit exceeded")


def _charge_entry():
    LIMITS.entries += 1
    if LIMITS.entries > MAX_TOTAL_ENTRIES:
        raise UnsafeArchive("total entry limit exceeded")

USER_AGENT = "entropy-tools-installer/1.0"

DEFAULT_ORIGINS = (
    "https://registry.npmjs.org",
    "https://pypi.org",
    "https://files.pythonhosted.org",
    "https://crates.io",
    "https://static.crates.io",
)

DEFAULT_BASES = {
    "npm": "https://registry.npmjs.org",
    "pypi": "https://pypi.org",
    "crates-api": "https://crates.io",
    "crates-static": "https://static.crates.io",
}

BASE_ENV = {
    "npm": "ENTROPY_REG_NPM_BASE",
    "pypi": "ENTROPY_REG_PYPI_BASE",
    "crates-api": "ENTROPY_REG_CRATES_API_BASE",
    "crates-static": "ENTROPY_REG_CRATES_STATIC_BASE",
}

sys.setrecursionlimit(20000)


class InstallError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


class UsageError(InstallError):
    def __init__(self, message):
        super().__init__(1, message)


class FetchError(InstallError):
    def __init__(self, message):
        super().__init__(2, message)


class ResolutionError(InstallError):
    def __init__(self, message):
        super().__init__(3, message)


class BuildError(InstallError):
    def __init__(self, message):
        super().__init__(4, message)


class UnsupportedRange(ResolutionError):
    pass


class NoMatchingVersion(ResolutionError):
    pass


class UnsupportedSpecifier(ResolutionError):
    pass


class UnsupportedMarker(ResolutionError):
    pass


class UnsafeArchive(ResolutionError):
    def __init__(self, message):
        super().__init__("unsafe archive: " + message)


# --------------------------------------------------------------------------
# HTTP: fixed origins, no redirects, size caps
# --------------------------------------------------------------------------

def _configured_bases():
    bases = {}
    for key, default in DEFAULT_BASES.items():
        env_name = BASE_ENV[key]
        value = os.environ.get(env_name, "").strip()
        bases[key] = value or default
    return bases


_BASES = None


def _bases():
    global _BASES
    if _BASES is None:
        _BASES = _configured_bases()
    return _BASES


def _origin_of(url):
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("http", "https"):
        raise UsageError(f"unsupported url scheme in {url!r}")
    if not parts.netloc:
        raise UsageError(f"url has no origin: {url!r}")
    return parts.scheme + "://" + parts.netloc


def _allowed_origins():
    allowed = set(DEFAULT_ORIGINS)
    for base in _bases().values():
        allowed.add(_origin_of(base))
    return allowed


def _check_allowed_origin(url):
    origin = _origin_of(url)
    if origin not in _allowed_origins():
        raise FetchError(f"origin not allowed: {origin}")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = None


def _opener():
    global _OPENER
    if _OPENER is None:
        _OPENER = urllib.request.build_opener(
            _NoRedirect,
            urllib.request.ProxyHandler({}),
        )
    return _OPENER


def _open_url(url, headers=None, max_bytes=MAX_METADATA_BYTES, bucket="metadata"):
    _check_allowed_origin(url)
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT, **(headers or {})})
    try:
        resp = _opener().open(req, timeout=HTTP_TIMEOUT_SEC)
    except urllib.error.HTTPError as exc:
        if 300 <= exc.code < 400:
            raise FetchError(f"unexpected redirect from {url}") from None
        raise FetchError(f"http {exc.code} for {url}") from None
    except urllib.error.URLError as exc:
        raise FetchError(f"request failed for {url}") from None
    with resp:
        ctype = resp.headers.get("Content-Type", "")
        length = resp.headers.get("Content-Length")
        if length is not None:
            try:
                if int(length) > max_bytes:
                    raise FetchError(f"response too large for {url}")
            except ValueError:
                pass
        chunks = []
        total = 0
        while True:
            chunk = resp.read(65536)
            if not chunk:
                break
            total += len(chunk)
            if total > max_bytes:
                raise FetchError(f"response too large for {url}")
            chunks.append(chunk)
        data = b"".join(chunks)
    if bucket == "metadata":
        _charge_metadata(len(data))
    else:
        _charge_file_bytes(len(data))
    return data, ctype


def fetch_json(url, headers=None):
    data, _ = _open_url(url, headers=headers, max_bytes=MAX_METADATA_BYTES, bucket="metadata")
    try:
        return json.loads(data.decode("utf-8"))
    except (ValueError, UnicodeDecodeError):
        raise FetchError(f"invalid json from {url}") from None


def fetch_bytes(url, headers=None, max_bytes=MAX_FILE_BYTES):
    data, _ = _open_url(url, headers=headers, max_bytes=max_bytes, bucket="file")
    if not data:
        raise FetchError(f"empty response for {url}")
    return data


# --------------------------------------------------------------------------
# semver (npm ranges)
# --------------------------------------------------------------------------

_NPM_UNSUPPORTED_SPEC = re.compile(
    r"^(workspace:|catalog:|file:|link:|portal:|git\+|git:|github:|gitlab:|"
    r"bitbucket:|http://|https://|npm:|registry:|contract:|virtual:)"
)


def _parse_semver(text):
    """Return (major, minor, patch, pre_tuple_or_None). pre is a tuple of
    identifiers (int or str) per semver rules. Raises ValueError."""
    if not isinstance(text, str):
        raise ValueError("not a string")
    m = re.match(
        r"^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$",
        text.strip(),
    )
    if not m:
        raise ValueError(f"not a semver: {text!r}")
    major, minor, patch = int(m.group(1)), int(m.group(2)), int(m.group(3))
    pre = None
    if m.group(4) is not None:
        pre = tuple(
            int(part) if part.isdigit() else part for part in m.group(4).split(".")
        )
        if not all(isinstance(p, (int, str)) and p != "" for p in pre):
            raise ValueError(f"bad prerelease in {text!r}")
    return major, minor, patch, pre


def _cmp_prerelease(a, b):
    # a, b: tuples or None. None (no prerelease) sorts higher than any.
    if a is None and b is None:
        return 0
    if a is None:
        return 1
    if b is None:
        return -1
    for x, y in zip(a, b):
        if isinstance(x, int) and isinstance(y, int):
            if x != y:
                return -1 if x < y else 1
        elif isinstance(x, int):
            return -1  # numeric identifiers always have lower precedence
        elif isinstance(y, int):
            return 1
        else:
            if x != y:
                return -1 if x < y else 1
    if len(a) < len(b):
        return -1
    if len(a) > len(b):
        return 1
    return 0


def _cmp_semver(a, b):
    for i in range(3):
        if a[i] != b[i]:
            return -1 if a[i] < b[i] else 1
    return _cmp_prerelease(a[3], b[3])


class _Comparator:
    __slots__ = ("op", "version", "partial", "has_pre")

    def __init__(self, op, version, partial, has_pre):
        self.op = op
        self.version = version
        self.partial = partial
        self.has_pre = has_pre

    def allows_prerelease_of(self, major, minor, patch):
        return self.has_pre and self.version[:3] == (major, minor, patch)

    def matches(self, parsed):
        major, minor, patch, pre = parsed
        if pre is not None:
            if not any(
                c.allows_prerelease_of(major, minor, patch) for c in _CURRENT_COMPARATORS
            ):
                return False
        target = (major, minor, patch, pre)
        op = self.op
        ver = self.version
        if self.partial:
            # X-range comparators behave like >= lower and < upper bounds
            lower = (ver[0], ver[1] or 0, ver[2] or 0, None)
            if op in (">=", "="):
                if op == "=":
                    upper = _xrange_upper(ver)
                    return (_cmp_semver(target, lower) >= 0
                            and _cmp_semver(target, upper) < 0)
                return _cmp_semver(target, lower) >= 0
            if op in ("<", "<="):
                # <= on a partial range is the same continuous interval
                upper = _xrange_upper(ver)
                return _cmp_semver(target, upper) < 0
            if op == ">":
                lower2 = ((ver[0], (ver[1] or 0) + 1, 0, None)
                          if ver[1] is not None else (ver[0] + 1, 0, 0, None))
                return _cmp_semver(target, lower2) > 0
            raise ValueError("bad partial op")
        if op == ">=":
            return _cmp_semver(target, ver) >= 0
        if op == ">":
            return _cmp_semver(target, ver) > 0
        if op == "<=":
            return _cmp_semver(target, ver) <= 0
        if op == "<":
            return _cmp_semver(target, ver) < 0
        if op == "=":
            return _cmp_semver(target, ver) == 0
        raise ValueError("bad op")


_CURRENT_COMPARATORS = []


def _xrange_upper(ver):
    major, minor, patch = ver
    if minor is None:
        return (major + 1, 0, 0, None)
    if patch is None:
        return (major, minor + 1, 0, None)
    return (major, minor, patch + 1, None)


def _parse_comparator_token(tok):
    tok = tok.strip()
    if not tok:
        raise ValueError("empty comparator")
    m = re.match(r"^(<=|>=|<|>|=)?\s*(.*)$", tok)
    op = m.group(1) or "="
    rest = m.group(2).strip()
    if not rest:
        raise ValueError(f"empty comparator version: {tok!r}")
    pre = None
    if "-" in rest and not rest.startswith("-"):
        head, _, tail = rest.partition("-")
        if "+" in tail:
            tail = tail.split("+", 1)[0]
        if re.match(r"^[0-9A-Za-z.-]+$", tail):
            rest = head
            pre = tail
    if rest in ("*", "x", "X", ""):
        return _Comparator(">=", (0, None, None, None), True, False)
    if pre is not None:
        m2 = re.match(r"^v?(\d+)\.(\d+)\.(\d+)$", rest)
        if not m2:
            raise ValueError(f"bad prerelease comparator: {tok!r}")
        ver = (int(m2.group(1)), int(m2.group(2)), int(m2.group(3)),
               tuple(int(p) if p.isdigit() else p for p in pre.split(".")))
        if op not in (">=", ">", "<=", "<", "="):
            raise ValueError(f"bad op for prerelease comparator: {tok!r}")
        return _Comparator(op, ver, False, True)
    # partial or full version
    parts = rest.split(".")
    for part in parts:
        if part not in ("x", "X", "*") and not part.isdigit():
            raise ValueError(f"bad comparator: {tok!r}")
    nums = [None if p in ("x", "X", "*") else int(p) for p in parts]
    if len(nums) > 3:
        raise ValueError(f"bad comparator: {tok!r}")
    is_partial = any(n is None for n in nums)
    while len(nums) < 3:
        nums.append(None)
    nums = tuple(nums)
    if is_partial:
        if op not in (">=", "<", ">", "<=", "="):
            raise ValueError(f"bad op for partial comparator: {tok!r}")
        return _Comparator(op, nums, True, False)
    return _Comparator(op, (nums[0], nums[1], nums[2], None), False, False)


def _caret_bounds(major, minor, patch):
    """node-semver caret upper bound. minor/patch may be None (partial)."""
    if major != 0:
        return (major + 1, 0, 0, None)
    if minor is None:
        # ^0 or ^0.x
        if patch is None:
            return (1, 0, 0, None)
        return (0, 1, 0, None)
    if minor != 0:
        return (0, minor + 1, 0, None)
    # major == 0 and minor == 0
    if patch is None:
        return (0, 1, 0, None)
    if patch != 0:
        return (0, 0, patch + 1, None)
    return (0, 0, 1, None)


def _caret_comparators(text):
    rest = text[1:].strip()
    if rest in ("", "*", "x", "X"):
        return ([_Comparator(">=", (0, None, None, None), True, False)],
                _Comparator("<", (1, 0, 0, None), False, False))
    nums, has_pre = _split_pre(rest)
    parts = [None if p in ("x", "X", "*") else int(p) for p in nums.split(".")]
    if len(parts) > 3:
        raise ValueError(f"bad caret range: {text!r}")
    major = parts[0]
    if major is None:
        raise ValueError(f"bad caret range: {text!r}")
    minor = parts[1] if len(parts) > 1 else None
    patch = parts[2] if len(parts) > 2 else None
    lower_tuple = (major,
                   minor if minor is not None else 0,
                   patch if patch is not None else 0,
                   has_pre)
    lower = _Comparator(">=", lower_tuple, False, has_pre is not None)
    upper = _caret_bounds(major, minor, patch)
    return [lower], _Comparator("<", upper, False, False)


def _split_pre(rest):
    if "-" in rest:
        head, _, tail = rest.partition("-")
        if "+" in tail:
            tail = tail.split("+", 1)[0]
        if re.match(r"^[0-9A-Za-z.-]+$", tail) and head and all(
            p.isdigit() or p in ("x", "X", "*") for p in head.split(".")
        ):
            return head, tuple(int(p) if p.isdigit() else p for p in tail.split("."))
    return rest, None


def _tilde_comparators(text):
    rest = text[1:].strip()
    nums, has_pre = _split_pre(rest)
    parts = [None if p in ("x", "X", "*") else int(p) for p in nums.split(".")]
    if len(parts) > 3 or parts[0] is None:
        raise ValueError(f"bad tilde range: {text!r}")
    while len(parts) < 3:
        parts.append(None)
    major, minor, patch = parts
    lower_parts = (major,
                   minor if minor is not None else 0,
                   patch if patch is not None else 0,
                   has_pre)
    lower = _Comparator(">=", lower_parts, False, has_pre is not None)
    if minor is None:
        upper = (major + 1, 0, 0, None)
    else:
        upper = (major, minor + 1, 0, None)
    return [lower], _Comparator("<", upper, False, False)


def _hyphen_set(tokens):
    # tokens like ["1.2.3", "-", "1.3.4"]
    lower_src, upper_src = tokens[0], tokens[2]
    lower_nums, lower_pre = _split_pre(lower_src)
    upper_nums, upper_pre = _split_pre(upper_src)
    lparts = [None if p in ("x", "X", "*") else int(p) for p in lower_nums.split(".")]
    uparts = [None if p in ("x", "X", "*") else int(p) for p in upper_nums.split(".")]
    if len(lparts) > 3 or len(uparts) > 3 or lparts[0] is None:
        raise ValueError(f"bad hyphen range: {tokens!r}")
    while len(lparts) < 3:
        lparts.append(0)
    lower = (lparts[0], lparts[1], lparts[2], lower_pre)
    comparators = [_Comparator(">=", lower, False, lower_pre is not None)]
    if any(p is None for p in uparts):
        # partial upper: exclusive bound of that partial range
        upper = _xrange_upper((uparts[0], uparts[1], uparts[2]))
        comparators.append(_Comparator("<", upper, False, False))
        return comparators
    upper = (uparts[0], uparts[1], uparts[2], upper_pre)
    comparators.append(_Comparator("<=", upper, False, upper_pre is not None))
    return comparators


def _parse_range_set(text):
    """Parse one whitespace-separated comparator set (no ||)."""
    tokens = text.split()
    if not tokens:
        raise ValueError("empty range")
    if "-" in tokens and len(tokens) == 3 and tokens[1] == "-":
        return _hyphen_set(tokens)
    comparators = []
    for tok in tokens:
        if tok == "-":
            raise ValueError("stray hyphen in range")
        if tok.startswith("^"):
            lowers, upper = _caret_comparators(tok)
            comparators.extend(lowers)
            comparators.append(upper)
            continue
        if tok.startswith("~"):
            lowers, upper = _tilde_comparators(tok)
            comparators.extend(lowers)
            comparators.append(upper)
            continue
        comparators.append(_parse_comparator_token(tok))
    if not comparators:
        raise ValueError("empty range")
    return comparators


def semver_satisfies(rng, version):
    """True when `version` satisfies npm range `rng`.

    Raises UnsupportedRange for specs this helper cannot represent
    (workspace:, file:, git+, ... or malformed ranges): fail closed.
    """
    if not isinstance(rng, str) or not isinstance(version, str):
        raise UnsupportedRange(f"bad range or version types: {rng!r} {version!r}")
    rng = rng.strip()
    if not rng:
        raise UnsupportedRange("empty range")
    if _NPM_UNSUPPORTED_SPEC.match(rng):
        raise UnsupportedRange(f"unsupported dependency spec: {rng!r}")
    try:
        parsed_version = _parse_semver(version)
    except ValueError:
        raise ValueError(f"not a semver version: {version!r}") from None
    for set_text in rng.split("||"):
        set_text = set_text.strip()
        try:
            comparators = _parse_range_set(set_text)
        except ValueError:
            raise UnsupportedRange(f"unsupported dependency spec: {rng!r}") from None
        global _CURRENT_COMPARATORS
        saved = _CURRENT_COMPARATORS
        _CURRENT_COMPARATORS = comparators
        try:
            if all(c.matches(parsed_version) for c in comparators):
                return True
        except ValueError:
            raise UnsupportedRange(f"unsupported dependency spec: {rng!r}") from None
        finally:
            _CURRENT_COMPARATORS = saved
    return False


def pick_latest_version(rng, versions):
    """Highest version from `versions` satisfying `rng` (prereleases only when
    the range explicitly allows them). Raises NoMatchingVersion otherwise."""
    candidates = []
    for v in versions:
        try:
            _parse_semver(v)
        except ValueError:
            continue
        candidates.append(v)
    best = None
    for v in candidates:
        if semver_satisfies(rng, v):
            if best is None or _cmp_semver(_parse_semver(v), _parse_semver(best)) > 0:
                best = v
    if best is None:
        raise NoMatchingVersion(f"no version satisfies {rng!r}")
    return best


# --------------------------------------------------------------------------
# PEP 440 (PyPI version specifiers) and markers
# --------------------------------------------------------------------------

_PRE_RANK = {"a": 0, "b": 1, "rc": 2, "c": 2}

_PEP440_RE = re.compile(
    r"^v?(?P<release>\d+(?:\.\d+)*)"
    r"(?:[-_.]?(?P<pre>alpha|beta|candidate|rc|a|b|c|preview|pre)[-_.]?(?P<pre_n>\d+))?"
    r"(?:[-_.]?(?P<post>post|rev|r)[-_.]?(?P<post_n>\d+)?)?"
    r"(?:[-_.]?(?P<dev>dev)[-_.]?(?P<dev_n>\d+)?)?"
    r"(?:\+(?P<local>[a-z0-9]+(?:[-._][a-z0-9]+)*))?$",
    re.IGNORECASE,
)


def _parse_pep440(text):
    if not isinstance(text, str):
        raise ValueError("not a string")
    m = _PEP440_RE.match(text.strip())
    if not m:
        raise ValueError(f"not a PEP440 version: {text!r}")
    release = tuple(int(p) for p in m.group("release").split("."))
    pre = None
    if m.group("pre"):
        rank = _PRE_RANK.get(m.group("pre").lower())
        if rank is None:
            raise ValueError(f"bad prerelease: {text!r}")
        pre = (rank, int(m.group("pre_n") or 0))
    post = None
    if m.group("post"):
        post = int(m.group("post_n") or 0)
    dev = None
    if m.group("dev"):
        dev = int(m.group("dev_n") or 0)
    local = m.group("local")
    return (release, pre, post, dev, local)


def _cmp_pep440(a, b):
    ra, pre_a, post_a, dev_a, _ = a
    rb, pre_b, post_b, dev_b, _ = b
    length = max(len(ra), len(rb))
    ta = ra + (0,) * (length - len(ra))
    tb = rb + (0,) * (length - len(rb))
    if ta != tb:
        return -1 if ta < tb else 1
    # development releases sort before everything else with same release
    if (dev_a is not None) != (dev_b is not None):
        return -1 if dev_a is not None else 1
    if dev_a is not None and dev_a != dev_b:
        return -1 if dev_a < dev_b else 1
    if (pre_a is None) != (pre_b is None):
        # no prerelease sorts after any prerelease
        return 1 if pre_a is None else -1
    if pre_a is not None and pre_a != pre_b:
        return -1 if pre_a < pre_b else 1
    if (post_a is None) != (post_b is None):
        return 1 if post_a is not None else -1
    if post_a is not None and post_a != post_b:
        return -1 if post_a < post_b else 1
    return 0


def _wildcard_prefix_match(spec_prefix, version):
    """==1.0.* style: compare the given release prefix segments."""
    prefix = tuple(int(p) for p in spec_prefix.split("."))
    release = version[0]
    if len(release) < len(prefix):
        return False
    return release[: len(prefix)] == prefix


def specifier_satisfies(spec, version):
    """True when PEP 440 `version` satisfies comma-separated `spec`.

    Raises UnsupportedSpecifier for syntax this helper cannot evaluate.
    """
    if not isinstance(spec, str) or not isinstance(version, str):
        raise UnsupportedSpecifier("bad specifier or version types")
    spec = spec.strip()
    if not spec:
        raise UnsupportedSpecifier("empty specifier")
    parsed = _parse_pep440(version)
    for clause in spec.split(","):
        clause = clause.strip()
        if not clause:
            raise UnsupportedSpecifier(f"empty clause in {spec!r}")
        m = re.match(r"^(===|==|!=|~=|<=|>=|<|>)\s*(.+)$", clause)
        if not m:
            raise UnsupportedSpecifier(f"unsupported clause: {clause!r}")
        op, raw = m.group(1), m.group(2).strip()
        if op == "===":
            if not re.match(r"^[A-Za-z0-9_.+!-]+$", raw):
                raise UnsupportedSpecifier(f"unsupported clause: {clause!r}")
            if raw != version.strip():
                return False
            continue
        if raw.endswith(".*"):
            if op not in ("==", "!="):
                raise UnsupportedSpecifier(f"wildcard needs ==/!=: {clause!r}")
            match = _wildcard_prefix_match(raw[:-2], parsed)
            if (op == "==" and not match) or (op == "!=" and match):
                return False
            continue
        try:
            target = _parse_pep440(raw)
        except ValueError:
            raise UnsupportedSpecifier(f"unsupported clause: {clause!r}") from None
        cmp_result = _cmp_pep440(parsed, target)
        if op == "==" and cmp_result != 0:
            return False
        if op == "!=" and cmp_result == 0:
            return False
        if op == ">=" and cmp_result < 0:
            return False
        if op == "<=" and cmp_result > 0:
            return False
        if op == ">" and cmp_result <= 0:
            return False
        if op == "<" and cmp_result >= 0:
            return False
        if op == "~=":
            # compatible release: >= target and == (target minus last segment).*
            if cmp_result < 0:
                return False
            release = target[0]
            if len(release) < 2:
                raise UnsupportedSpecifier(f"~= needs two segments: {clause!r}")
            prefix = release[:-1]
            if not _wildcard_prefix_match(".".join(str(p) for p in prefix), parsed):
                return False
    return True


# ---- PEP 508 markers -------------------------------------------------------

def _current_marker_env():
    vi = sys.version_info
    machine = platform.machine().lower()
    if machine == "amd64":
        machine = "x86_64"
    return {
        "os_name": os.name,
        "sys_platform": sys.platform,
        "platform_system": platform.system(),
        "platform_machine": machine,
        "platform_python_implementation": platform.python_implementation(),
        "python_version": f"{vi[0]}.{vi[1]}",
        "python_full_version": f"{vi[0]}.{vi[1]}.{vi[2]}",
        "implementation_name": sys.implementation.name,
        "extra": "",
    }


_MARKER_TOKEN = re.compile(
    r"\s*(?P<token>"
    r'"[^"]*"|\'[^\']*\'|<=|>=|!=|==|<|>|\(|\)|,|[A-Za-z_][A-Za-z0-9_]*|[0-9]+(?:\.[0-9]+)*'
    r")"
)


def _tokenize_marker(text):
    tokens = []
    pos = 0
    while pos < len(text):
        if text[pos].isspace():
            pos += 1
            continue
        m = _MARKER_TOKEN.match(text, pos)
        if not m:
            raise UnsupportedMarker(f"cannot parse marker at {text[pos:]!r}")
        tokens.append(m.group("token"))
        pos = m.end()
    return tokens


class _MarkerParser:
    def __init__(self, tokens):
        self.tokens = tokens
        self.pos = 0

    def peek(self):
        return self.tokens[self.pos] if self.pos < len(self.tokens) else None

    def next(self):
        tok = self.peek()
        if tok is None:
            raise UnsupportedMarker("unexpected end of marker")
        self.pos += 1
        return tok

    def parse(self):
        value = self.parse_or()
        if self.peek() is not None:
            raise UnsupportedMarker(f"trailing marker input: {self.peek()!r}")
        return value

    def parse_or(self):
        value = self.parse_and()
        while self.peek() == "or":
            self.next()
            rhs = self.parse_and()
            value = value or rhs
        return value

    def parse_and(self):
        value = self.parse_atom()
        while self.peek() == "and":
            self.next()
            rhs = self.parse_atom()
            value = value and rhs
        return value

    def parse_atom(self):
        tok = self.next()
        if tok == "(":
            value = self.parse_or()
            if self.next() != ")":
                raise UnsupportedMarker("unbalanced parenthesis in marker")
            return value
        if tok not in _current_marker_env():
            raise UnsupportedMarker(f"unknown marker variable: {tok!r}")
        op = self.next()
        if op not in ("==", "!=", "<", "<=", ">", ">=", "in", "not"):
            raise UnsupportedMarker(f"unsupported marker operator: {op!r}")
        if op == "not":
            if self.next() != "in":
                raise UnsupportedMarker("expected 'in' after 'not'")
            op = "not in"
        value_tok = self.next()
        if value_tok.startswith(('"', "'")):
            if not (value_tok.endswith('"') or value_tok.endswith("'")) or len(value_tok) < 2:
                raise UnsupportedMarker(f"bad marker string: {value_tok!r}")
            value = value_tok[1:-1]
        elif re.match(r"^[0-9]+(?:\.[0-9]+)*$", value_tok):
            value = value_tok
        else:
            raise UnsupportedMarker(f"bad marker value: {value_tok!r}")
        left = _current_marker_env()[tok]
        if tok in ("python_version", "python_full_version"):
            left_v = _parse_pep440(left)
            right_v = _parse_pep440(value)
            cmp_result = _cmp_pep440(left_v, right_v)
        else:
            cmp_result = None
        if op in ("==", "!="):
            result = left == value
            if tok in ("python_version", "python_full_version"):
                result = cmp_result == 0
            return result if op == "==" else not result
        if op in ("in", "not in"):
            result = value in left if isinstance(left, str) else False
            return result if op == "in" else not result
        # ordering comparisons only make sense for versions
        if tok not in ("python_version", "python_full_version"):
            raise UnsupportedMarker(f"ordering marker on non-version variable: {tok!r}")
        if op == "<":
            return cmp_result < 0
        if op == "<=":
            return cmp_result <= 0
        if op == ">":
            return cmp_result > 0
        return cmp_result >= 0


def marker_applies(marker):
    """Evaluate a PEP 508 marker against this interpreter (no extras)."""
    marker = (marker or "").strip()
    if not marker:
        return True
    tokens = _tokenize_marker(marker)
    if not tokens:
        raise UnsupportedMarker("empty marker")
    return _MarkerParser(tokens).parse()


def parse_requires_dist(entry):
    """Split a requires_dist string into (name, spec_or_None, marker_or_None,
    extras_or_None).

    Supports PEP 508 'name[extras] (spec); marker', the common unparenthesised
    'name>=1.0; marker' form and legacy 'name (spec); marker'.
    Raises UnsupportedSpecifier for malformed entries.
    """
    entry = entry.strip()
    if not entry:
        raise UnsupportedSpecifier("empty requires_dist entry")
    marker = None
    if ";" in entry:
        entry, _, marker = entry.partition(";")
        entry = entry.strip()
        marker = marker.strip() or None
    extras = None
    if "[" in entry:
        name, _, rest = entry.partition("[")
        if "]" not in rest:
            raise UnsupportedSpecifier(f"bad extras in {entry!r}")
        extras_txt, _, rest = rest.partition("]")
        extras = [e.strip() for e in extras_txt.split(",") if e.strip()]
        entry = (name + rest).strip()
    spec = None
    if "(" in entry:
        left = entry.index("(")
        right = entry.rfind(")")
        if right < left:
            raise UnsupportedSpecifier(f"bad parenthesised spec in {entry!r}")
        name = entry[:left].strip()
        spec = entry[left + 1:right].strip()
        trailing = entry[right + 1:].strip()
        if trailing:
            raise UnsupportedSpecifier(f"trailing text after spec in {entry!r}")
    else:
        m = re.match(r"^([A-Za-z0-9._-]+)\s*(.*)$", entry)
        if not m:
            raise UnsupportedSpecifier(f"bad package name: {entry!r}")
        name = m.group(1)
        tail = m.group(2).strip()
        if tail:
            if not re.match(r"^(===|==|!=|~=|<=|>=|<|>)", tail):
                raise UnsupportedSpecifier(f"bad spec in {entry!r}")
            spec = tail
    if not name:
        raise UnsupportedSpecifier(f"missing package name in {entry!r}")
    if not re.match(r"^[A-Za-z0-9][A-Za-z0-9._-]*$", name):
        raise UnsupportedSpecifier(f"bad package name: {name!r}")
    if spec is not None and not re.match(r"^[A-Za-z0-9<>!=~^ .,*_+-]+$", spec):
        raise UnsupportedSpecifier(f"bad spec: {spec!r}")
    return name, spec, marker, extras


# --------------------------------------------------------------------------
# wheel tags
# --------------------------------------------------------------------------

def _glibc_version():
    try:
        libc = ctypes.CDLL("libc.so.6")
        libc.gnu_get_libc_version.restype = ctypes.c_char_p
        raw = libc.gnu_get_libc_version()
        if raw:
            text = raw.decode()
            m = re.match(r"^(\d+)\.(\d+)", text)
            if m:
                return int(m.group(1)), int(m.group(2))
    except OSError:
        pass
    family, version = platform.libc_ver()
    if family == "glibc" and version:
        m = re.match(r"^(\d+)\.(\d+)", version)
        if m:
            return int(m.group(1)), int(m.group(2))
    return None


def _platform_wheel_tags():
    if os.name != "posix" or platform.system() != "Linux":
        raise BuildError("wheel installation requires linux x86_64/aarch64")
    machine = platform.machine().lower()
    if machine == "amd64":
        machine = "x86_64"
    if machine not in ("x86_64", "aarch64"):
        raise BuildError(f"unsupported wheel platform machine: {machine}")
    glibc = _glibc_version()
    if glibc is None:
        raise BuildError("cannot determine glibc version for wheel tags")
    major, minor = glibc
    tags = []
    if major == 2:
        for m in range(minor, 4, -1):
            tags.append(f"manylinux_2_{m}_{machine}")
    tags.append(f"manylinux2014_{machine}")
    tags.append(f"manylinux2010_{machine}")
    tags.append(f"manylinux1_{machine}")
    tags.append(f"linux_{machine}")
    return tags


def wheel_tag_compatible(python_tag, abi_tag, platform_tag):
    """True when the tag triple can be installed by this interpreter."""
    vi = sys.version_info
    if sys.implementation.name != "cpython" or platform.system() != "Linux":
        # fall back to a conservative generic check
        return (python_tag, abi_tag, platform_tag) in (
            ("py3", "none", "any"), ("py2.py3", "none", "any"))
    cp = f"cp{vi[0]}{vi[1]}"
    plat_tags = _platform_wheel_tags()
    # pure python
    if abi_tag == "none":
        if python_tag == "py3" and platform_tag == "any":
            return True
        if python_tag == "py2.py3" and platform_tag == "any":
            return True
    # exact interpreter + platform
    if python_tag == cp and abi_tag == cp and platform_tag in plat_tags:
        return True
    # abi3: wheels built for an older CPython stable ABI work here
    m = re.match(r"^cp(\d+)$", python_tag)
    if m and abi_tag == "abi3" and platform_tag in plat_tags:
        digits = m.group(1)
        if len(digits) >= 2:
            # tag form is cp<major><minor> concatenated, e.g. cp39 = 3.9
            declared_major = int(digits[0])
            declared_minor = int(digits[1:])
            if declared_major == vi[0] and declared_minor <= vi[1]:
                return True
    return False


def wheel_filename_tags(filename):
    """Return the list of (python, abi, platform) tag triples of a wheel
    filename. Raises ValueError for malformed names."""
    if not isinstance(filename, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.+-]{1,250}\.whl", filename):
        raise ValueError(f"not a wheel: {filename!r}")
    stem = filename[:-4]
    parts = stem.split("-")
    if len(parts) == 6:
        parts = parts[:2] + parts[3:]  # drop build tag
    elif len(parts) != 5:
        raise ValueError(f"malformed wheel name: {filename!r}")
    python_tags, abi_tags, plat_tags = parts[2], parts[3], parts[4]
    if not (python_tags and abi_tags and plat_tags):
        raise ValueError(f"malformed wheel name: {filename!r}")
    triples = []
    for py in python_tags.split("."):
        for abi in abi_tags.split("."):
            for plat in plat_tags.split("."):
                if not (py and abi and plat):
                    raise ValueError(f"malformed wheel name: {filename!r}")
                for token in (py, abi, plat):
                    if not re.match(r"^[A-Za-z0-9_.]+$", token):
                        raise ValueError(f"malformed wheel name: {filename!r}")
                triples.append((py, abi, plat))
    if not triples:
        raise ValueError(f"malformed wheel name: {filename!r}")
    return triples


def pick_wheel_file(files):
    """Choose an installable wheel from PyPI file metadata.

    `files` is the list of file dicts for one release. Returns the chosen
    file dict or raises NoMatchingVersion with a self-authored reason.
    """
    candidates = []
    for f in files:
        if f.get("packagetype") != "bdist_wheel":
            continue
        filename = f.get("filename", "")
        try:
            tags = wheel_filename_tags(filename)
        except ValueError:
            continue
        compatible = [t for t in tags if wheel_tag_compatible(*t)]
        if not compatible:
            continue
        candidates.append((f, compatible))
    if not candidates:
        has_sdist = any(f.get("packagetype") == "sdist" for f in files)
        reason = "sdist builds are disabled" if has_sdist else "no wheel files"
        raise NoMatchingVersion(f"no compatible wheel ({reason})")
    # prefer: exact interpreter platform wheels, then abi3, then pure python
    def rank(item):
        f, compatible = item
        best = 3
        for py, abi, plat in compatible:
            if abi == "none" and plat == "any":
                continue  # pure python: lowest preference
            if abi != "none":
                best = min(best, 0)
                break
        else:
            if any(plat == "any" for _, _, plat in compatible):
                best = min(best, 2)
        return (best, f.get("filename", ""))
    candidates.sort(key=rank)
    return candidates[0][0]


# --------------------------------------------------------------------------
# safe extraction
# --------------------------------------------------------------------------

def _validate_rel_name(name):
    if not name or name.startswith("/") or "\\" in name:
        return False
    for part in name.split("/"):
        if part in ("", ".", ".."):
            return False
    return True


def _safe_join(dest, name):
    if not _validate_rel_name(name):
        raise UnsafeArchive(f"unsafe path: {name!r}")
    path = os.path.normpath(os.path.join(dest, name))
    if path != dest and not path.startswith(dest + os.sep):
        raise UnsafeArchive(f"path escapes destination: {name!r}")
    return path


def _open_excl(path):
    """Open for writing, rejecting overlaps with an existing filesystem entry."""
    try:
        return os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        raise UnsafeArchive(f"file overlap: {path}") from None
    except OSError as exc:
        raise UnsafeArchive(f"cannot create {path}") from None


def extract_tar_safe(data, dest, strip_prefix=None):
    """Only regular files and directories. Never extract through a link."""
    os.makedirs(dest, exist_ok=True)
    archive_total = 0
    archive_count = 0
    try:
        tf = tarfile.open(fileobj=io.BytesIO(data), mode="r:*")
    except (tarfile.TarError, OSError):
        raise UnsafeArchive("cannot open tar archive") from None
    with tf:
        for member in tf:
            archive_count += 1
            _charge_entry()
            if archive_count > MAX_FILES_EXTRACTED:
                raise UnsafeArchive("too many entries")
            name = member.name.rstrip("/")
            if strip_prefix:
                if not name.startswith(strip_prefix):
                    raise UnsafeArchive(f"entry outside prefix {strip_prefix!r}: {name!r}")
                name = name[len(strip_prefix):]
            if not name:
                continue
            if member.issym():
                raise UnsafeArchive("symlink in registry archive")
            if member.isdir():
                path = _safe_join(dest, name)
                try:
                    os.makedirs(path, exist_ok=True)
                except FileExistsError:
                    raise UnsafeArchive(f"file overlap: {path}") from None
                continue
            if not member.isreg():
                raise UnsafeArchive(f"special file not allowed: {name!r}")
            path = _safe_join(dest, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            mode = member.mode & 0o777
            if mode == 0:
                mode = 0o644
            archive_total += member.size
            if archive_total > MAX_UNPACKED_BYTES:
                raise UnsafeArchive("unpacked size limit exceeded")
            _charge_unpacked(member.size)
            src = tf.extractfile(member)
            if src is None:
                raise UnsafeArchive(f"cannot read member: {name!r}")
            fd = _open_excl(path)
            with os.fdopen(fd, "wb") as out:
                while True:
                    chunk = src.read(65536)
                    if not chunk:
                        break
                    out.write(chunk)
            os.chmod(path, mode)
    return True


def extract_zip_safe(data, dest):
    """Extract a zip archive safely (no traversal, no symlinks); overlapping
    destinations are rejected. Raises UnsafeArchive."""
    os.makedirs(dest, exist_ok=True)
    archive_total = 0
    try:
        zf = zipfile.ZipFile(io.BytesIO(data))
    except (zipfile.BadZipFile, OSError):
        raise UnsafeArchive("cannot open zip archive") from None
    with zf:
        infos = zf.infolist()
        if len(infos) > MAX_FILES_EXTRACTED:
            raise UnsafeArchive("too many entries")
        for info in infos:
            _charge_entry()
            name = info.filename
            if name.endswith("/"):
                path = _safe_join(dest, name[:-1])
                try:
                    os.makedirs(path, exist_ok=True)
                except FileExistsError:
                    raise UnsafeArchive(f"file overlap: {path}") from None
                continue
            mode = (info.external_attr >> 16) & 0xFFFF
            if mode and (mode & 0xF000) == 0xA000:
                raise UnsafeArchive(f"symlink not allowed in zip: {name!r}")
            path = _safe_join(dest, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            archive_total += info.file_size
            if archive_total > MAX_UNPACKED_BYTES:
                raise UnsafeArchive("unpacked size limit exceeded")
            _charge_unpacked(info.file_size)
            fd = _open_excl(path)
            with os.fdopen(fd, "wb") as out:
                with zf.open(info) as src:
                    while True:
                        chunk = src.read(65536)
                        if not chunk:
                            break
                        out.write(chunk)
            file_mode = (info.external_attr >> 16) & 0o777
            os.chmod(path, file_mode if file_mode else 0o644)
    return True


# --------------------------------------------------------------------------
# npm
# --------------------------------------------------------------------------

_NPM_NAME_RE = re.compile(r"^(@[a-z0-9-~][a-z0-9-._~]*/)?[a-z0-9-~][a-z0-9-._~]*$", re.IGNORECASE)


def _npm_url_path(name):
    return urllib.parse.quote(name, safe="")


def fetch_npm_packument(name):
    base = _bases()["npm"].rstrip("/")
    path = _npm_url_path(name)
    url = f"{base}/{path}"
    try:
        data, ctype = _open_url(url, headers={"Accept": "application/vnd.npm.install-v1+json"},
                                max_bytes=MAX_METADATA_BYTES)
        if "json" not in ctype.lower():
            raise FetchError(f"unexpected content type for packument {name}")
        return json.loads(data.decode("utf-8"))
    except FetchError:
        data, _ = _open_url(url, headers={"Accept": "application/json"},
                            max_bytes=MAX_METADATA_BYTES)
        try:
            return json.loads(data.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            raise FetchError(f"invalid packument for {name}") from None


def _npm_platform_ok(meta):
    sysmap = {"linux": "linux", "darwin": "darwin", "win32": "win32"}
    current_os = sysmap.get(sys.platform)
    if current_os is None:
        return False
    os_list = meta.get("os")
    if os_list:
        if isinstance(os_list, str):
            os_list = [os_list]
        allowed = False
        excluded = False
        for entry in os_list:
            if not isinstance(entry, str):
                return False
            if entry.startswith("!"):
                if entry[1:] == current_os:
                    excluded = True
            elif entry == current_os:
                allowed = True
        if os_list and not excluded and not allowed:
            return False
    cpu_list = meta.get("cpu")
    if cpu_list:
        if isinstance(cpu_list, str):
            cpu_list = [cpu_list]
        machine = platform.machine().lower()
        current_cpu = "x64" if machine in ("x86_64", "amd64") else (
            "arm64" if machine == "aarch64" else machine)
        allowed = False
        excluded = False
        for entry in cpu_list:
            if not isinstance(entry, str):
                return False
            if entry.startswith("!"):
                if entry[1:] == current_cpu:
                    excluded = True
            elif entry == current_cpu:
                allowed = True
        if cpu_list and not excluded and not allowed:
            return False
    return True


def _verify_integrity(data, integrity):
    if not isinstance(integrity, str) or "-" not in integrity:
        raise FetchError("missing or malformed integrity")
    algo, _, b64 = integrity.partition("-")
    algo = algo.lower()
    if algo not in ("sha512", "sha384", "sha256"):
        raise FetchError(f"unsupported integrity algorithm: {algo}")
    try:
        expected = base64.b64decode(b64, validate=True)
    except (ValueError, TypeError):
        raise FetchError("malformed integrity digest") from None
    actual = hashlib.new(algo, data).digest()
    if not hmac.compare_digest(expected, actual):
        raise FetchError("integrity mismatch")
    return True


def _npm_bin_entries(meta):
    """Yield (cmd, target_path) pairs declared by a package.json."""
    bin_field = meta.get("bin")
    if not bin_field:
        return []
    pkg_name = meta.get("name", "")
    base = pkg_name.split("/")[-1] if pkg_name else ""
    if isinstance(bin_field, str):
        if not base:
            raise ResolutionError("package has bin string but no usable name")
        return [(base, bin_field)]
    if isinstance(bin_field, dict):
        entries = []
        for cmd, target in bin_field.items():
            if not isinstance(cmd, str) or not isinstance(target, str):
                raise ResolutionError("malformed bin field")
            entries.append((cmd, target))
        return entries
    raise ResolutionError("malformed bin field")


def install_npm(name, version, workdir):
    if not _NPM_NAME_RE.match(name):
        raise UsageError(f"invalid npm package name: {name!r}")
    if not re.match(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$", version):
        raise UsageError(f"invalid npm version: {version!r}")

    out_build = os.path.join(workdir, "out-build")
    node_modules = os.path.join(out_build, "node_modules")
    bin_dir = os.path.join(out_build, "bin")

    chosen = {}          # name -> version
    packuments = {}
    planned = []         # (name, version) in install order; root first
    optional_marks = []  # completed optional subtrees: {pkg, start, end}

    def get_packument(pkg):
        # Validate every name (including transitive ones) before any fetch or
        # path creation: a hostile packument must not steer filesystem writes.
        if not isinstance(pkg, str) or not _NPM_NAME_RE.match(pkg):
            raise ResolutionError(f"invalid package name in registry metadata: {pkg!r}")
        if pkg not in packuments:
            packuments[pkg] = fetch_npm_packument(pkg)
        return packuments[pkg]

    def _rollback_partial(start, mark_chosen):
        del planned[start:]
        chosen.clear()
        chosen.update(mark_chosen)

    def _evict_optional(target):
        """Drop the optional-only subtree that introduced `target` so a
        required path can install its own version instead. Only entries of
        that one subtree are removed; later required entries survive.
        Returns True when something was evicted."""
        entry = (target, chosen.get(target))
        try:
            idx = planned.index(entry)
        except ValueError:
            return False
        for i in range(len(optional_marks) - 1, -1, -1):
            mark = optional_marks[i]
            if mark["start"] <= idx < mark["end"]:
                start, end = mark["start"], mark["end"]
                removed = planned[start:end]
                del planned[start:end]
                for name, _ver in removed:
                    chosen.pop(name, None)
                # marks that lived inside the removed range are gone too
                optional_marks[:] = [
                    m for m in optional_marks
                    if m["end"] <= start or m["start"] >= end
                ]
                return True
        return False

    def _range_allows(rng, pkg):
        try:
            return semver_satisfies(rng, chosen[pkg])
        except (ResolutionError, ValueError):
            return False

    def visit_core(pkg, ver):
        """Resolve `pkg@ver` and its REQUIRED deps (hard failures), then try
        its optional deps (best effort: failures roll back their subtree)."""
        if len(planned) >= MAX_PACKAGES:
            raise ResolutionError("dependency graph too large")
        if pkg in chosen:
            return
        packument = get_packument(pkg)
        versions = packument.get("versions") or {}
        meta = versions.get(ver)
        if meta is None:
            raise ResolutionError(f"{pkg}: version {ver} not found in registry")
        if not _npm_platform_ok(meta):
            raise ResolutionError(f"{pkg}@{ver}: incompatible os/cpu")
        chosen[pkg] = ver
        planned.append((pkg, ver))
        deps = meta.get("dependencies") or {}
        optional = meta.get("optionalDependencies") or {}
        if not isinstance(deps, dict) or not isinstance(optional, dict):
            raise ResolutionError(f"{pkg}@{ver}: malformed dependency maps")
        bundled = meta.get("bundledDependencies") or meta.get("bundleDependencies") or []
        if isinstance(bundled, bool) or not isinstance(bundled, list):
            bundled = []
        bundled_set = set(bundled)

        # required dependencies: authoritative, resolved before any optional
        for dep_name in sorted(deps):
            dep_range = deps[dep_name]
            if dep_name in bundled_set:
                continue  # shipped inside this tarball
            if not isinstance(dep_range, str):
                raise ResolutionError(f"{pkg}@{ver}: dependency {dep_name!r}: bad range")
            if not _NPM_NAME_RE.match(dep_name):
                raise ResolutionError(
                    f"{pkg}@{ver}: invalid dependency name {dep_name!r}")
            try:
                resolved = pick_latest_version(
                    dep_range,
                    list((get_packument(dep_name).get("versions") or {}).keys()))
            except (ResolutionError, FetchError, ValueError) as exc:
                raise ResolutionError(
                    f"{pkg}@{ver}: dependency {dep_name} {dep_range!r}: "
                    f"{getattr(exc, 'message', str(exc))}") from None
            if dep_name in chosen:
                if _range_allows(dep_range, dep_name):
                    continue  # diamond: reuse the selected version
                if _evict_optional(dep_name):
                    pass  # required path wins over optional contributions
                else:
                    raise ResolutionError(
                        f"{pkg}@{ver}: dependency conflict for {dep_name}")
            visit_core(dep_name, resolved)

        # optional dependencies: never displace required work
        for dep_name in sorted(optional):
            if dep_name in deps or dep_name in bundled_set:
                continue
            dep_range = optional[dep_name]
            if not isinstance(dep_range, str):
                continue  # malformed optional ranges are best effort
            if not _NPM_NAME_RE.match(dep_name):
                continue
            try:
                resolved = pick_latest_version(
                    dep_range,
                    list((get_packument(dep_name).get("versions") or {}).keys()))
            except (ResolutionError, FetchError, ValueError):
                continue  # unresolvable optional dependency: skip
            if dep_name in chosen:
                continue  # present already (compatible or claimed elsewhere)
            mark_planned = len(planned)
            mark_chosen = dict(chosen)
            try:
                visit_core(dep_name, resolved)
            except (ResolutionError, FetchError, ValueError):
                # roll back only this optional subtree; required entries that
                # existed before it are never dropped
                _rollback_partial(mark_planned, mark_chosen)
                continue
            optional_marks.append({"pkg": dep_name,
                                   "start": mark_planned,
                                   "end": len(planned)})

    visit_core(name, version)
    if len(planned) > MAX_PACKAGES:
        raise ResolutionError("dependency graph too large")

    # fetch, verify, extract every planned package
    installed_bins = {}
    for pkg, ver in planned:
        if not isinstance(pkg, str) or not _NPM_NAME_RE.match(pkg):
            raise ResolutionError(f"invalid package name: {pkg!r}")
        packument = packuments[pkg]
        meta = packument["versions"][ver]
        dist = meta.get("dist") or {}
        integrity = dist.get("integrity")
        if not integrity:
            raise FetchError(f"{pkg}@{ver}: no dist integrity in registry metadata")
        file_base = pkg.split("/")[-1]
        expected_path = f"/{pkg}/-/{file_base}-{ver}.tgz"
        tarball_url = dist.get("tarball")
        if tarball_url:
            parts = urllib.parse.urlsplit(tarball_url)
            if parts.path != expected_path or parts.query:
                raise FetchError(f"{pkg}@{ver}: tarball URL does not match fixed origin path")
        base = _bases()["npm"].rstrip("/")
        url = f"{base}{expected_path}"
        data = fetch_bytes(url)
        _verify_integrity(data, integrity)
        target_dir = os.path.normpath(os.path.join(node_modules, *pkg.split("/")))
        if not (target_dir == node_modules
                or target_dir.startswith(node_modules + os.sep)):
            raise ResolutionError(f"{pkg}@{ver}: install path escapes node_modules")
        os.makedirs(target_dir, exist_ok=True)
        extract_tar_safe(data, target_dir, strip_prefix="package/")
        # bin links (relative, inside out/)
        for cmd, target in _npm_bin_entries(meta):
            if not isinstance(cmd, str) or not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.+-]{0,127}", cmd):
                raise ResolutionError(f"{pkg}@{ver}: malformed bin command {cmd!r}")
            if cmd in installed_bins:
                raise ResolutionError(f"bin command collision: {cmd}")
            rel_target = target[2:] if target.startswith("./") else target
            if not _validate_rel_name(rel_target):
                raise ResolutionError(f"{pkg}@{ver}: bin target escapes package: {target!r}")
            abs_target = os.path.normpath(os.path.join(target_dir, rel_target))
            if not abs_target.startswith(os.path.normpath(target_dir) + os.sep):
                raise ResolutionError(f"{pkg}@{ver}: bin target escapes package: {target!r}")
            if not os.path.isfile(abs_target):
                raise ResolutionError(f"{pkg}@{ver}: bin target missing: {target!r}")
            installed_bins[cmd] = True
            os.makedirs(bin_dir, exist_ok=True)
            link_path = os.path.join(bin_dir, cmd)
            try:
                os.symlink(os.path.relpath(abs_target, bin_dir), link_path)
            except FileExistsError:
                raise ResolutionError(f"bin command collision: {cmd}") from None

    os.rename(out_build, os.path.join(workdir, "out"))

    bins = sorted(installed_bins)
    _write_manifest(workdir, "npm", name, version,
                    [{"name": p, "version": v} for p, v in planned], bins)
    lines = [f"installed npm {name}@{version} into out/"]
    if bins:
        for cmd in bins:
            lines.append(f"executable: out/bin/{cmd}")
    else:
        lines.append("no executables; library code: out/node_modules/" + name)
    return "\n".join(lines)


# --------------------------------------------------------------------------
# PyPI
# --------------------------------------------------------------------------

def _pep503_normalize(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def fetch_pypi_release(name, version):
    """Version-specific metadata: /pypi/<norm>/<version>/json."""
    base = _bases()["pypi"].rstrip("/")
    norm = _pep503_normalize(name)
    url = f"{base}/pypi/{norm}/{urllib.parse.quote(version)}/json"
    payload = fetch_json(url)
    info = payload.get("info") or {}
    if info.get("version") != version:
        raise FetchError(f"{name}: registry returned version {info.get('version')!r}")
    return payload


def fetch_pypi_all_versions(name):
    base = _bases()["pypi"].rstrip("/")
    norm = _pep503_normalize(name)
    url = f"{base}/pypi/{norm}/json"
    return fetch_json(url)


def _sort_pep440_desc(versions):
    def key(v):
        try:
            return _parse_pep440(v)
        except ValueError:
            return None
    parsed = [(key(v), v) for v in versions]
    good = [(k, v) for k, v in parsed if k is not None]
    good.sort(key=lambda kv: kv[0], reverse=True)
    return [v for _, v in good]


def install_pypi(name, version, workdir):
    if not re.match(r"^[A-Za-z0-9][A-Za-z0-9._-]*$", name):
        raise UsageError(f"invalid pypi package name: {name!r}")
    if not version or version != version.strip():
        raise UsageError("invalid pypi version")

    out_build = os.path.join(workdir, "out-build")
    site_packages = os.path.join(out_build, "lib",
                                 f"python{sys.version_info[0]}.{sys.version_info[1]}",
                                 "site-packages")
    bin_dir = os.path.join(out_build, "bin")
    share_dir = os.path.join(out_build, "share")
    os.makedirs(site_packages, exist_ok=True)
    os.makedirs(bin_dir, exist_ok=True)

    # Only requires_dist is consumed. Requirements gated by environment
    # markers for extras or dependency groups (dev/test groups, PEP 508
    # `extra == "..."`) evaluate to false here and are skipped: runtime
    # installs never contain them.

    # root release
    root_payload = fetch_pypi_release(name, version)
    root_info = root_payload.get("info") or {}
    requires_python = root_info.get("requires_python")
    if requires_python:
        _check_requires_python(name, requires_python)
    root_files = root_payload.get("urls") or []

    constraints = {}   # normalized name -> list of spec strings (all must pass)
    selected = {}      # normalized name -> version
    plan = []          # (name, version, file)

    def add_constraint(dep_name, spec):
        norm = _pep503_normalize(dep_name)
        constraints.setdefault(norm, [])
        if spec:
            constraints[norm].append(spec)

    def choose_version(dep_name):
        norm = _pep503_normalize(dep_name)
        if norm in selected:
            return selected[norm]
        payload = fetch_pypi_all_versions(dep_name)
        releases = payload.get("releases") or {}
        specs = constraints.get(norm, [])
        best = None
        for v in _sort_pep440_desc(list(releases.keys())):
            try:
                ok = all(specifier_satisfies(s, v) for s in specs)
            except UnsupportedSpecifier:
                raise ResolutionError(f"{dep_name}: unsupported version constraint") from None
            if not ok:
                continue
            files = releases.get(v) or []
            live = [f for f in files if not f.get("yanked")]
            if not live:
                continue
            try:
                chosen_file = pick_wheel_file(live)
            except NoMatchingVersion:
                continue
            best = (v, chosen_file)
            break
        if best is None:
            raise NoMatchingVersion(f"{dep_name}: no compatible wheel for constraints")
        selected[norm] = best[0]
        return best[0]

    def visit(dep_name, spec):
        norm = _pep503_normalize(dep_name)
        if not re.match(r"^[A-Za-z0-9][A-Za-z0-9._-]*$", dep_name):
            raise ResolutionError(f"invalid dependency name in registry metadata: {dep_name!r}")
        add_constraint(dep_name, spec)
        v = choose_version(dep_name)
        if any(p[0] == norm for p in plan):
            # already planned with a version satisfying earlier constraints;
            # re-verify against every constraint recorded so far
            for s in constraints[norm]:
                try:
                    ok = specifier_satisfies(s, v)
                except UnsupportedSpecifier:
                    raise ResolutionError(
                        f"{dep_name}: unsupported version constraint") from None
                if not ok:
                    raise ResolutionError(
                        f"{dep_name}@{v}: conflicts with dependency constraints")
            return
        if len(plan) >= MAX_PACKAGES:
            raise ResolutionError("dependency graph too large")
        payload = fetch_pypi_release(dep_name, v)
        info = payload.get("info") or {}
        files = payload.get("urls") or []
        live = [f for f in files if not f.get("yanked")]
        chosen_file = pick_wheel_file(live)
        plan.append((norm, v, chosen_file))
        for entry in info.get("requires_dist") or []:
            try:
                dep, dep_spec, marker, _extras = parse_requires_dist(entry)
            except UnsupportedSpecifier as exc:
                raise ResolutionError(f"{dep_name}: {exc.message}") from None
            if marker and not marker_applies(marker):
                continue
            visit(dep, dep_spec)

    root_norm = _pep503_normalize(name)
    add_constraint(name, None)
    # seed the selection so a dependency cycle back to the root reuses the
    # pinned version instead of re-resolving it
    selected[root_norm] = version
    try:
        root_files_live = [f for f in root_files if not f.get("yanked")]
        chosen_root = pick_wheel_file(root_files_live)
    except NoMatchingVersion as exc:
        raise ResolutionError(f"{name}@{version}: {exc.message}") from None
    plan.append((root_norm, version, chosen_root))
    for entry in root_info.get("requires_dist") or []:
        try:
            dep, dep_spec, marker, _extras = parse_requires_dist(entry)
        except UnsupportedSpecifier as exc:
            raise ResolutionError(f"{name}: {exc.message}") from None
        if marker and not marker_applies(marker):
            continue
        try:
            visit(dep, dep_spec)
        except NoMatchingVersion as exc:
            raise ResolutionError(f"{name}: dependency {exc.message}") from None

    # download + extract every planned wheel
    script_names = set()
    for norm, v, f in plan:
        url = f.get("url") or ""
        if _origin_of(url) not in {"https://files.pythonhosted.org", _origin_of(_bases()["pypi"])}:
            raise FetchError("unapproved wheel origin")
        filename = f["filename"]
        if _pep503_normalize(filename.split("-")[0]) != norm:
            raise FetchError("wheel does not match the requested distribution")
        digests = f.get("digests") or {}
        sha256 = digests.get("sha256")
        if not sha256:
            raise FetchError(f"{norm}@{v}: no sha256 digest in registry metadata")
        data = fetch_bytes(url)
        if hashlib.sha256(data).hexdigest() != sha256.lower():
            raise FetchError(f"{norm}@{v}: sha256 mismatch")
        extract_zip_safe(data, site_packages)
        # split the wheel's .data directory (named after the wheel file)
        data_dir_path = None
        filename = f.get("filename") or ""
        if filename.endswith(".whl"):
            parts = filename[:-4].split("-")
            if len(parts) >= 2:
                candidate = os.path.join(site_packages, f"{parts[0]}-{parts[1]}.data")
                if os.path.isdir(candidate):
                    data_dir_path = candidate
        if data_dir_path:
            scripts_dir = os.path.join(data_dir_path, "scripts")
            if os.path.isdir(scripts_dir):
                for script in sorted(os.listdir(scripts_dir)):
                    src = os.path.join(scripts_dir, script)
                    dst = os.path.join(bin_dir, script)
                    if script in script_names or os.path.lexists(dst):
                        raise InstallError(3, f"file overlap in out/bin: {script}")
                    script_names.add(script)
                    if not os.path.isfile(src):
                        raise UnsafeArchive("expected a regular wheel script")
                    _move_no_overwrite(src, dst)
                    os.chmod(dst, 0o755)
                os.rmdir(scripts_dir)
            inner_data = os.path.join(data_dir_path, "data")
            if os.path.isdir(inner_data):
                for item in sorted(os.listdir(inner_data)):
                    src = os.path.join(inner_data, item)
                    dst = os.path.join(site_packages, item)
                    _move_no_overwrite(src, dst)
                os.rmdir(inner_data)
            wheel_share = os.path.join(share_dir, norm)
            for item in sorted(os.listdir(data_dir_path)):
                if item in ("scripts", "data"):
                    continue
                src = os.path.join(data_dir_path, item)
                dst = os.path.join(wheel_share, item)
                os.makedirs(wheel_share, exist_ok=True)
                _move_no_overwrite(src, dst)
            os.rmdir(data_dir_path)
        # remove the empty share root when nothing landed there
        try:
            os.rmdir(share_dir)
        except OSError:
            pass

    # console scripts from every installed dist-info
    _generate_console_scripts(site_packages, bin_dir, script_names)

    bins = sorted(os.listdir(bin_dir))
    os.rename(out_build, os.path.join(workdir, "out"))
    _write_manifest(workdir, "pypi", name, version,
                    [{"name": p, "version": v} for p, v, _ in plan], bins)
    lines = [f"installed pypi {name}@{version} into out/"]
    for cmd in bins:
        lines.append(f"executable: out/bin/{cmd}")
    lines.append(f"library path: out/lib/python{sys.version_info[0]}.{sys.version_info[1]}/site-packages")
    return "\n".join(lines)


def _move_no_overwrite(src, dst):
    if os.path.lexists(dst):
        raise InstallError(3, f"file overlap: {dst}")
    os.rename(src, dst)


def _check_requires_python(name, requires_python):
    spec = requires_python.strip()
    if not spec:
        return
    current = f"{sys.version_info[0]}.{sys.version_info[1]}.{sys.version_info[2]}"
    try:
        if not specifier_satisfies(spec, current):
            raise BuildError(f"{name}: requires python {spec!r}, running {current}")
    except UnsupportedSpecifier:
        raise BuildError(f"{name}: unsupported requires_python {spec!r}") from None


def _generate_console_scripts(site_packages, bin_dir, taken_names):
    import configparser as _cp
    generated = set(taken_names)
    for dirpath, dirnames, filenames in os.walk(site_packages):
        base = os.path.basename(dirpath)
        if not base.endswith(".dist-info"):
            continue
        if "entry_points.txt" not in filenames:
            continue
        parser = _cp.ConfigParser(strict=False)
        try:
            parser.read(os.path.join(dirpath, "entry_points.txt"))
        except _cp.Error:
            raise ResolutionError(f"malformed entry_points.txt in {base}") from None
        if not parser.has_section("console_scripts"):
            continue
        for cmd, value in parser.items("console_scripts"):
            cmd = cmd.strip()
            if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.+-]{0,127}", cmd):
                raise ResolutionError(f"malformed console script name in {base}")
            if cmd in generated:
                raise ResolutionError(f"console script name collision: {cmd}")
            generated.add(cmd)
            module, _, attr = value.partition(":")
            module = module.strip()
            attr = attr.strip()
            if attr.endswith("]"):
                attr = attr.split("[", 1)[0].strip()
            if not re.match(r"^[A-Za-z_]\w*(\.[A-Za-z_]\w*)*$", module):
                raise ResolutionError(f"bad console script module for {cmd}")
            if not re.match(r"^[A-Za-z_]\w*(\.[A-Za-z_]\w*)*$", attr):
                raise ResolutionError(f"bad console script target for {cmd}")
            _write_console_wrapper(bin_dir, cmd, module, attr)


def _write_console_wrapper(bin_dir, cmd, module, attr):
    interpreter = os.path.realpath(sys.executable)
    vi = sys.version_info
    # entry point "module:attr" becomes a pip-style import + call; dotted
    # attributes import the head and walk the rest
    head, _, tail = attr.partition(".")
    call = head + ("." + tail if tail else "")
    content = (
        f"#!{interpreter}\n"
        "# Generated by the entropy registry installer.\n"
        "import glob, os, sys\n"
        f"if sys.version_info[:2] != ({vi[0]}, {vi[1]}):\n"
        f"    sys.stderr.write('error: console script requires python "
        f"{vi[0]}.{vi[1]}\\n')\n"
        "    sys.exit(1)\n"
        "_root = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))\n"
        "for _p in sorted(glob.glob(os.path.join(_root, 'lib', 'python3*', 'site-packages'))):\n"
        "    sys.path.insert(0, _p)\n"
        f"from {module} import {head}\n"
        "if __name__ == '__main__':\n"
        f"    sys.exit({call}())\n"
    )
    path = os.path.join(bin_dir, cmd)
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except FileExistsError:
        raise ResolutionError(f"file overlap in out/bin: {cmd}") from None
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(content)
    os.chmod(path, 0o755)


# --------------------------------------------------------------------------
# crates.io
# --------------------------------------------------------------------------

_CRATE_NAME_RE = re.compile(r"^[A-Za-z0-9_+-]+$")


def _find_rust_toolchain():
    candidates = []
    env_home = os.environ.get("RUSTUP_HOME", "").strip()
    if env_home:
        candidates.append(env_home)
    try:
        candidates.append(os.path.join(pwd.getpwuid(os.getuid()).pw_dir, ".rustup"))
    except (KeyError, AttributeError):
        pass
    candidates.append("/usr/lib/rustup")
    for home in candidates:
        tc_root = os.path.join(home, "toolchains")
        if not os.path.isdir(tc_root):
            continue
        default = None
        settings = os.path.join(home, "settings.toml")
        if os.path.isfile(settings):
            try:
                text = open(settings, encoding="utf-8", errors="replace").read()
                m = re.search(r'^\s*default_toolchain\s*=\s*"([^"]+)"', text, re.MULTILINE)
                if m:
                    default = m.group(1)
            except OSError:
                pass
        if default:
            tc = os.path.join(tc_root, default)
            if os.path.isfile(os.path.join(tc, "bin", "cargo")):
                return tc
            default = None
        if default is None:
            entries = sorted(
                e for e in os.listdir(tc_root)
                if os.path.isfile(os.path.join(tc_root, e, "bin", "cargo"))
            )
            if len(entries) == 1:
                return os.path.join(tc_root, entries[0])
    raise BuildError("no rust toolchain with cargo found")


def _vendor_locked(src, vendor, name, version):
    # Never run host Cargo on a package-controlled manifest or lockfile.
    # Download only fixed crates.io coordinates. The offline build checks
    # that this exact lock satisfies the package manifest.
    lock = os.path.join(src, "Cargo.lock")
    if not os.path.isfile(lock) or os.path.getsize(lock) > 4 * 1024 * 1024:
        raise ResolutionError("CLI package needs a published Cargo.lock")
    with open(lock, "rb") as f:
        packages = tomllib.load(f)["package"]
    if not 1 <= len(packages) <= MAX_PACKAGES:
        raise ResolutionError("invalid crate count")
    os.mkdir(vendor)
    pins = []
    for package in packages:
        dep, ver = package["name"], package["version"]
        if (dep, ver) == (name, version) and "source" not in package:
            continue
        checksum = package.get("checksum", "")
        if (package.get("source") != "registry+https://github.com/rust-lang/crates.io-index"
                or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", dep)
                or not re.fullmatch(r"[0-9][0-9A-Za-z+._-]{0,79}", ver)
                or not re.fullmatch(r"[0-9a-f]{64}", checksum)):
            raise ResolutionError("only checksummed crates.io dependencies are supported")
        key = f"{dep}-{ver}"
        url = _bases()["crates-static"].rstrip("/") + f"/crates/{dep}/{key}.crate"
        data = fetch_bytes(url)
        if hashlib.sha256(data).hexdigest() != checksum:
            raise FetchError("dependency checksum mismatch")
        dest = os.path.join(vendor, key)
        os.mkdir(dest)
        extract_tar_safe(data, dest, strip_prefix=key + "/")
        with open(os.path.join(dest, ".cargo-checksum.json"), "x") as f:
            json.dump({"files": {}, "package": checksum}, f)
        pins.append({"name": dep, "version": ver, "sha256": checksum})
    return pins


def _build_cli(toolchain, src, vendor, dest):
    # No writable host mounts. Keep scratch in a bounded tmpfs and receive
    # only the installed binaries through a bounded, untrusted output pipe.
    cmd = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--clearenv",
           "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
           "--ro-bind", "/lib", "/lib", "--dev", "/dev", "--proc", "/proc",
           "--ro-bind", toolchain, "/rust", "--ro-bind", src, "/src",
           "--ro-bind", vendor, "/vendor", "--size", str(2 * 1024**3), "--tmpfs", "/tmp",
           "--chdir", "/tmp", "--setenv", "PATH", "/rust/bin:/usr/bin:/bin",
           "--setenv", "HOME", "/tmp", "--setenv", "CARGO_HOME", "/tmp/cargo",
           "--setenv", "CARGO_TARGET_DIR", "/tmp/target"]
    if os.path.exists("/lib64"):
        cmd += ["--ro-bind", "/lib64", "/lib64"]
    cmd += ["/bin/sh", "-ec", """
        cargo --config 'source.crates-io.replace-with="vendored"' \
              --config 'source.vendored.directory="/vendor"' \
              install --frozen --no-track --path /src --root /tmp/install >/dev/null 2>&1
        tar -C /tmp/install -cf - bin
    """]
    with subprocess.Popen(cmd, env={}, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as proc:
        data = proc.stdout.read(MAX_FILE_BYTES + 1)
        if len(data) > MAX_FILE_BYTES:
            proc.kill()
            raise BuildError("CLI build output is too large")
        if proc.wait() != 0:
            raise BuildError("isolated locked build failed")
    bins = []
    os.makedirs(os.path.join(dest, "bin"))
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        for entry in archive:
            if entry.isdir() and entry.name == "bin":
                continue
            if (not entry.isreg() or entry.issparse() or len(bins) >= 128
                    or not re.fullmatch(r"bin/[A-Za-z0-9_][A-Za-z0-9._+-]{0,127}", entry.name)):
                raise BuildError("invalid CLI build output")
            _charge_unpacked(entry.size)
            path = os.path.join(dest, entry.name)
            with archive.extractfile(entry) as f, open(path, "xb") as out:
                if f.read(4) != b"\x7fELF":
                    raise BuildError("expected an ELF executable")
                out.write(b"\x7fELF")
                while chunk := f.read(65536):
                    out.write(chunk)
            os.chmod(path, 0o755)
            bins.append(os.path.basename(path))
    if not bins:
        raise BuildError("CLI package produced no executable")
    return bins


def install_crates(name, version, workdir):
    if not _CRATE_NAME_RE.match(name):
        raise UsageError(f"invalid crates.io package name: {name!r}")
    if not re.match(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$", version):
        raise UsageError(f"invalid crates.io version: {version!r}")

    toolchain = _find_rust_toolchain()
    # 1. pinned version metadata from the crates.io API
    api_base = _bases()["crates-api"].rstrip("/")
    from urllib.parse import quote
    api_url = f"{api_base}/api/v1/crates/{quote(name)}/{quote(version)}"
    payload = fetch_json(api_url)
    vmeta = payload.get("version") or {}
    if vmeta.get("num") != version:
        raise FetchError(f"{name}: registry returned version {vmeta.get('num')!r}")
    checksum = vmeta.get("checksum")
    if not checksum or not re.match(r"^[0-9a-f]{64}$", checksum):
        raise FetchError(f"{name}@{version}: no valid checksum in registry metadata")

    # 2. download the root .crate from the fixed static origin and verify it
    static_base = _bases()["crates-static"].rstrip("/")
    crate_url = f"{static_base}/crates/{quote(name)}/{quote(name)}-{quote(version)}.crate"
    data = fetch_bytes(crate_url)
    if hashlib.sha256(data).hexdigest() != checksum.lower():
        raise FetchError(f"{name}@{version}: checksum mismatch")

    # 3. Verify the package identity before fetching locked dependencies.
    src_dir = os.path.join(workdir, "crates-src", name)
    os.makedirs(src_dir, exist_ok=True)
    extract_tar_safe(data, src_dir, strip_prefix=f"{name}-{version}/")
    manifest_path = os.path.join(src_dir, "Cargo.toml")
    if not os.path.isfile(manifest_path):
        raise BuildError(f"{name}@{version}: not a rust package (no Cargo.toml)")
    with open(manifest_path, "rb") as f:
        package = tomllib.load(f)["package"]
    if package.get("name") != name or package.get("version") != version:
        raise ResolutionError("package identity mismatch")
    vendor = os.path.join(workdir, "vendor")
    dependencies = _vendor_locked(src_dir, vendor, name, version)
    out_build = os.path.join(workdir, "out-build")
    bins = _build_cli(toolchain, src_dir, vendor, out_build)
    os.rename(out_build, os.path.join(workdir, "out"))
    _write_manifest(workdir, "crates.io", name, version,
                    [{"name": name, "version": version, "sha256": checksum}, *dependencies], bins)
    lines = [f"installed crates.io {name}@{version} into out/"]
    for cmd_name in bins:
        lines.append(f"executable: out/bin/{cmd_name}")
    return "\n".join(lines)


# --------------------------------------------------------------------------
# manifest, main
# --------------------------------------------------------------------------

def _write_manifest(workdir, source, name, version, packages, bins):
    manifest = {
        "schema": 1,
        "source": source,
        "name": name,
        "version": version,
        "packages": packages,
        "bins": bins,
    }
    path = os.path.join(workdir, "manifest.json")
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(manifest, fh, indent=1, sort_keys=True)
        fh.write("\n")


def main(argv):
    _reset_limits()
    if len(argv) != 4:
        raise UsageError("usage: registries.py <npm|pypi|crates.io> <name> <version>")
    source, name, version = argv[1], argv[2], argv[3]
    if source not in ("npm", "pypi", "crates.io"):
        raise UsageError(f"unknown source: {source!r} (expected npm, pypi or crates.io)")
    if not name or name != name.strip():
        raise UsageError("invalid name")
    if not version or version != version.strip():
        raise UsageError("invalid version")
    workdir = os.getcwd()
    if source == "npm":
        return install_npm(name, version, workdir)
    if source == "pypi":
        return install_pypi(name, version, workdir)
    return install_crates(name, version, workdir)


def _install_sigterm_handler():
    def handler(signum, frame):
        os._exit(128 + signum)
    try:
        signal.signal(signal.SIGTERM, handler)
        signal.signal(signal.SIGINT, handler)
    except (ValueError, OSError):
        pass


if __name__ == "__main__":
    _install_sigterm_handler()
    try:
        guidance = main(sys.argv)
    except InstallError as exc:
        sys.stderr.write("error: " + exc.message + "\n")
        sys.exit(exc.code)
    except Exception as exc:  # noqa: BLE001 - never leak remote content
        sys.stderr.write(f"error: unexpected failure ({type(exc).__name__})\n")
        sys.exit(5)
    else:
        sys.stdout.write(guidance + "\n")
        sys.exit(0)
