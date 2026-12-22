"""Data-only admission and provenance for the fixed gfx1151 workload."""
import hashlib
import io
import json
import math
import os
from pathlib import Path
import re
import stat
import tarfile
import time

REV = "0100cf37fd5c5207f4bd8feb5bab083540c6a755"
ROOT = "crates/kernels/rms_norm.loom"
HERE = Path(__file__).resolve().parent
V = 1
ARCHIVE = "5c13aeeeb44dbf65ce95b2a40c69ae0eccabef8d4b5198f31fc5b6a6da311010"
A_OBJECT = "3498909e8181c7c1754712b50412cc398a5535585f30a8ce0a2d1352d17e5aaa"
SHIM = "crates/hsa-runtime/src/hsa.c"
SOURCE = {
    ROOT: "a497536fdf5ebc4fa624322dcdc0ea9587aa758b124af3b577f8095c7b2d2e53",
    SHIM: "9ef91f83a7bde76492afc3f5418091194da58d429b5084370321cac753a7a229",
    "crates/hsa-runtime/src/hsa_abi.h": "761c21e5922526fb74748831071872e28ea7896b27236a3a90281e8bb623f12f",
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as f:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_size <= limit, "invalid input file")
        data = f.read(limit + 1)
        require(len(data) <= limit, "input file too large")
        return data


def parse(data):
    def invalid(number):
        raise ValueError("non-finite JSON number")
    def finite(number):
        value = float(number)
        require(math.isfinite(value), "non-finite JSON number")
        return value
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), "duplicate JSON field")
        return obj
    return json.loads(data, object_pairs_hook=unique, parse_constant=invalid, parse_float=finite)


def record(path, data):
    with path.open("x", encoding="utf-8") as f:
        json.dump(data, f, allow_nan=False, sort_keys=True, separators=(",", ":"))
        f.write("\n")


def archive_files(data):
    require(sha(data) == ARCHIVE, "wrong worker baseline archive")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as t:
        require(t.pax_headers.get("comment") == REV, "archive revision mismatch")
        files = {name: t.extractfile(name).read() for name in SOURCE}
    require({p: sha(v) for p, v in files.items()} == SOURCE, "archive file mismatch")
    return files


# One approved GPU IR instruction per line. No strings, host records, symbols,
# calls, side modules, new entries, file IO, inline assembly or compiler flags.
OPS = frozenset("""
kernel.workgroup.id kernel.workitem.id kernel.workgroup.reduce kernel.barrier
index.constant index.assume index.cmp index.scale index.add index.sub index.mul
index.div index.rem index.madd index.cast index.min index.max
scalar.constant scalar.andi scalar.ori scalar.addf scalar.subf scalar.mulf scalar.divf
scalar.fmaf scalar.rsqrtf scalar.uitofp scalar.fptrunc scalar.extf
scf.if scf.for scf.yield scf.select buffer.view buffer.alloca view.load view.store
vector.splat vector.splatf vector.load vector.store vector.extract vector.insert vector.mulf
""".split())


def scoped_body(a, b):
    header = a[:a.index("  %row_id =")]
    suffix = a[a.index("  kernel.return\n}\n"):]
    require(b.startswith(header) and b.endswith(suffix), "changed ABI, sibling or embedded case")
    stack = []
    for raw in b[len(header):-len(suffix)].splitlines():
        line = raw.partition("//")[0].strip()
        if not line:
            continue
        if line in ("}", "} else {"):
            require(stack and (line == "}" or stack[-1] == "scf.if"), "unbalanced GPU body")
            if line == "}":
                stack.pop()
            continue
        require(re.fullmatch(r"[a-zA-Z0-9_%.,:\[\]()<> ={}+\-]+", line), "non-IR GPU operand")
        stmt = re.sub(r"^%\w+(?:, *%\w+)* *= *", "", line)
        ops = re.findall(r"(?<![\w%])[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+", stmt)
        require(len(ops) == 1 and ops[0] in OPS and stmt.startswith(ops[0]), "unsupported GPU instruction")
        block = ops[0] in ("scf.if", "scf.for")
        require("}" not in line and line.count("{") == int(block) and
                (not block or line.endswith("{")), "invalid GPU region")
        if block:
            stack.append(ops[0])
    require(not stack, "unclosed GPU region")


def apply_patch(original, patch):
    """Apply exact, monotone unified hunks in memory; paths are never opened."""
    require(sha(original) == SOURCE[ROOT], "nonpinned RMSNorm baseline")
    if not patch:
        return original
    require(patch.isascii() and patch.endswith("\n") and
            not re.search(r"[\x00-\x08\x0b-\x1f\x7f]", patch), "invalid unified patch text")
    lines = patch.splitlines(keepends=True)
    i = 0
    if lines[:1] == [f"diff --git a/{ROOT} b/{ROOT}\n"]:
        i = 1
        if i < len(lines) and re.fullmatch(r"index [0-9a-f]{7,64}\.\.[0-9a-f]{7,64}(?: 100644)?\n", lines[i]):
            i += 1
    require(lines[i:i+2] == [f"--- a/{ROOT}\n", f"+++ b/{ROOT}\n"], "patch outside RMSNorm")
    i += 2
    a = original.decode("ascii")
    src, dest, cursor = a.splitlines(keepends=True), [], 0
    require(i < len(lines), "missing hunks")
    while i < len(lines):
        m = re.fullmatch(r"@@ -(\d{1,6})(?:,(\d{1,6}))? \+(\d{1,6})(?:,(\d{1,6}))? @@[^\n]*\n", lines[i])
        require(m, "invalid unified hunk")
        old, take, new, put = (int(s if s is not None else 1) for s in m.groups())
        start = old - bool(take)
        require(cursor <= start <= len(src) and take + put > 0, "invalid old hunk location")
        dest.extend(src[cursor:start])
        require(new - bool(put) == len(dest), "invalid new hunk location")
        cursor, i, size = start, i+1, len(dest)
        while i < len(lines) and not lines[i].startswith("@@ "):
            op, s = lines[i][0], lines[i][1:]
            require(op in " +-", "unexpected patch record")
            if op != "+":
                require(cursor < len(src) and s == src[cursor], "incorrect hunk context")
                cursor += 1
            if op != "-":
                dest.append(s)
            i += 1
        require(cursor-start == take and len(dest)-size == put, "hunk count mismatch")
    b = "".join(dest + src[cursor:])
    scoped_body(a, b)
    return b.encode("ascii")


def admit(raw, worker):
    j = parse(raw)
    require(isinstance(j, dict), "job must be an object")
    required = {"id", "project", "card", "variant", "revision", "patch", "contract"}
    require(required <= j.keys() <= (required | {"actor", "key"}), "unexpected job fields")
    for k in ("id", "project", "card", "variant", "actor", "key"):
        if k in j:
            require(isinstance(j[k], str) and 0 < len(j[k]) <= 512 and j[k].isprintable(),
                    f"invalid {k}")
    c = j["contract"]
    require(isinstance(c, dict) and c.get("baseline") == REV, "wrong baseline revision")
    require(c.get("worker") == worker and c.get("workload") == "rmsnorm"
            and c.get("verifier") == "loom", "wrong worker, workload or verifier")
    n = c.get("gpu_seconds")
    require(type(n) is int and 0 < n <= 2**32-1, "invalid reservation")
    if "max_gpu_seconds" in c:
        require(type(c["max_gpu_seconds"]) is int and n <= c["max_gpu_seconds"], "over budget")
    if "deadline" in c:
        require(type(c["deadline"]) is int and c["deadline"] > time.time(), "expired approval")
    if "tools" in c:
        require(type(c["tools"]) is list and "measure" in c["tools"], "measure not approved")
    if "edit_paths" in c:
        require(type(c["edit_paths"]) is list and ROOT in c["edit_paths"], "edit not approved")
    require(isinstance(j["patch"], str), "patch must be text")
    diff = j["patch"].encode("utf-8")
    require(len(diff) <= 256 * 1024 and j["revision"] == sha(diff), "patch revision mismatch")
    return j
