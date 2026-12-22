#!/usr/bin/python3 -I
"""Fleet entry point: verify.py JOB.json EMPTY_OUTPUT_DIRECTORY."""
import os
from pathlib import Path
import signal
import sys
import time

# In isolated mode the job directory is never an import location.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from inputs import HERE, V, admit, read, record, require, sha
from monitor import ContentionError
from worker import live, phase


def main(job_file, out):
    started = time.monotonic()
    os.umask(0o077)
    out = Path(out).absolute()
    require(out == out.resolve() and out.is_relative_to("/arboretum") and not out.is_relative_to(HERE),
            "expected a real worker output directory under /arboretum")
    out.mkdir(exist_ok=True, mode=0o700)
    require(not any(out.iterdir()), "output directory is not empty; never retry over an attempt")
    report = dict(version=V, valid=False, session_pass=False, timings=None, guards=None,
                  checks={k: "not_run" for k in ("admission", "build", "quiet", "calibration", "exactness", "timing")})
    prov = dict(version=V, origin="worker", start_unix_ns=time.time_ns())
    exact = dict(version=V, state="not_run", tolerance="bitwise FP32", embedded={})
    def cancelled(sig, frame):
        raise InterruptedError("cancelled by fleet")
    original = signal.signal(signal.SIGTERM, cancelled)
    try:
        phase(report, "admission")
        raw = read(job_file, 1024 * 1024)
        prov["job_sha256"] = sha(raw)
        j = admit(raw, os.environ.get("ENTROPY_LOOM_WORKER", "frame"))
        identity = {k: j[k] for k in ("id", "project", "card", "variant", "revision")}
        report.update(identity)
        prov.update(identity, contract=j["contract"])
        live(j, out, report, prov, exact, started)
    except Exception as e:
        report["valid"] = report["session_pass"] = False
        report["checks"][report["stage"]] = "failed"
        if isinstance(e, ContentionError):
            report["checks"]["quiet"] = "failed"
            if report["stage"] != "quiet":
                report["checks"][report["stage"]] = "incomplete"
        report["error"] = str(e)[:1000]
    finally:
        signal.signal(signal.SIGTERM, original)
    exact["state"] = report["checks"]["exactness"]
    prov.update(end_unix_ns=time.time_ns(), elapsed_ns=round((time.monotonic()-started)*1e9))
    report["gpu_seconds"] = (prov["elapsed_ns"] + 999999999)//1000000000
    record(out / "exactness.json", exact)
    record(out / "provenance.json", prov)
    report["files_sha256"] = {p.name: sha(read(p, 8 << 20)) for p in sorted(out.iterdir())}
    record(out / "report.json", report)
    return 0 if report["valid"] else 1


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: verify.py JOB.json OUTPUT_DIRECTORY")
    raise SystemExit(main(*sys.argv[1:]))
