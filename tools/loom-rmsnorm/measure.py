"""Trusted measurement child. No job input, command runner, or bundle loader."""
import ctypes as c
import json
import random
import struct

from inputs import V, require, sha
from results import SEED, SHAPES, SAMPLES, TRIALS, WARM


class Native:
    def __init__(self, lib, objects):
        self.lib = lib
        self.objects = objects  # Retain the code object bytes until HSA unload.
        lib.harness_open.argtypes = [c.c_char_p, c.c_size_t] * 2
        lib.harness_open.restype = None
        lib.harness_block.argtypes = [c.c_uint] * 3 + [c.c_char_p] * 2 + [c.c_uint, c.POINTER(c.c_uint64)]
        lib.harness_block.restype = c.c_void_p
        lib.harness_close.argtypes = []
        lib.harness_close.restype = None
        a, b = objects
        lib.harness_open(a, len(a), b, len(b))

    def block(self, arm, dims, x, w, n, timed):
        rows, width = dims
        require(len(x) == rows*width*4 and len(w) == width*4, "incorrect f32 buffer size")
        ns = (c.c_uint64 * n)() if timed else None
        y = self.lib.harness_block(arm, rows, width, x, w, n, ns)
        return c.string_at(y, len(x)), list(ns) if timed else []


def fixture(rng, rows, width):
    def vector(n):
        return struct.pack(f"<{n}f", *(4.0*rng.random()-2.0 for _ in range(n)))
    return vector(rows*width), vector(width)


def write_line(f, record):
    f.write(json.dumps({**record, "version": V}, separators=(",", ":")) + "\n")
    f.flush()


def comparison(f, expected, actual, **info):
    passed = actual == expected
    diff = None
    if not passed:
        diff = next(i for i, (a, b) in enumerate(zip(struct.iter_unpack("<I", expected),
                    struct.iter_unpack("<I", actual))) if a != b)
    write_line(f, dict(**info, baseline_sha256=sha(expected), candidate_sha256=sha(actual),
                       passed=passed, first_different_word=diff))
    require(passed, f"bitwise mismatch at word {diff} in {info['shape']}")


def run_measure(native_so, objects, out):
    native = Native(c.CDLL(str(native_so)), objects)
    try:
        with (out/"samples.jsonl").open("x") as trials, (out/"comparisons.jsonl").open("x") as checks:
            rng = random.Random(SEED)
            for dims in SHAPES:
                shape = "x".join(map(str, dims))
                for i in range(2):
                    x, w = fixture(rng, *dims)
                    expected, _ = native.block(0, dims, x, w, 1, False)
                    actual, _ = native.block(1, dims, x, w, 1, False)
                    comparison(checks, expected, actual, shape=shape, fixture=i, seed=SEED,
                               input_sha256=sha(x), gamma_sha256=sha(w))
                for trial in range(TRIALS):
                    order = "AB" if trial % 2 == 0 else "BA"
                    data = {}
                    for n, timed in ((WARM, False), (SAMPLES, True)):
                        for arm in order:
                            actual, ns = native.block(int(arm == "B"), dims, x, w, n, timed)
                            if actual != expected:
                                comparison(checks, expected, actual, shape=shape, trial=trial, arm=arm)
                            if timed:
                                data[arm.lower()] = ns
                    write_line(trials, dict(shape=shape, seed=SEED, trial=trial, order=order,
                                            exact=True, **data))
    finally:
        native.lib.harness_close()


def verify_embedded(r):
    counts = {"rms_norm_weighted": 1, "rms_norm_hidden_width": 1,
              "bank_norm_reversed_and_current": 1, "rms_pair_rows_preserves_source_and_token": 7}
    require(r["format"] == "loom.test.v0" and r["case_count"] == r["sample_count"] == len(r["samples"]) == 4
            and all(r[k] == 0 for k in ("failed_sample_count", "skipped_case_count", "planning_issue_count",
                                        "xfail_count", "xpass_count", "xfail_mismatch_count")),
            "incomplete embedded checks")
    for sample in r["samples"]:
        count = counts.pop(sample["case"], None)
        e = sample["expectations"]
        require(count is not None and sample["passed"] is True and sample["sample_ordinal"] == 0
                and (e["expectation_count"], e["passed_count"], e["failure_count"], e["failures"])
                == (count, count, 0, []), "failed embedded case")
