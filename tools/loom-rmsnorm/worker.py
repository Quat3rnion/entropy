"""Live path. All executable bytes are worker assets or fresh SDK output."""
import ctypes
import io
import os
from pathlib import Path
import sys
import tempfile
import time
import zipfile

from inputs import A_OBJECT, ARCHIVE, REV, ROOT, V, apply_patch, archive_files, parse, read, record, require, sha
from measure import run_measure, verify_embedded, write_line
from monitor import CLOCK, HSA, idle, machine, supervise, value
from results import calibration, evaluate

SDK = Path("/arboretum/halo-infer-loom/.venv/bin")
SDK_HASHES = {
    "libiree.so": "99b699686b7a67dd44e50c1c90b7f0eb4e38cba3d494fec4f5dbcd02a1a72b3c",
    "libloomc.so": "ca096ab447d6933337cd2591175516f32569fc282b1eccb331c619b2538ec61e",
    "loom-test": "f8dfabc6e6a50c008da3be1404757e0009a020e402b7365397576d38c41c1bc7",
    "loom-compile": "778ba60e59e28174f48ba0b3a364f1799d0ac4d67f05686a26949f9a5477dfc5",
}


def phase(report, name):
    report["stage"] = name
    report["checks"][name] = "running"


def done(report):
    report["checks"][report["stage"]] = "passed"


def bundle():
    # No path, executable, shared library or compiler may come from the job.
    binary = read(Path(sys.argv[0]), 32 << 20)
    require(zipfile.is_zipfile(io.BytesIO(binary)), "build and register the worker verifier first")
    with zipfile.ZipFile(io.BytesIO(binary)) as z:
        build = parse(z.read("build.json"))
        assets = {name: z.read(name) for name in ("halo.tar", "clock", "native.so")}
    require(build["version"] == V and all(sha(v) == build["assets"][k] for k,v in assets.items()),
            "damaged verifier assets")
    return sha(binary), build, assets


def live(j, out, rep, prov, exact, started):
    digest, build, assets = bundle()
    a = archive_files(assets["halo.tar"])[ROOT]
    b = apply_patch(a, j["patch"])
    prov.update(verifier_sha256=digest, build=build, archive_sha256=ARCHIVE, baseline=REV,
                baseline_source_sha256=sha(a), candidate_source_sha256=sha(b),
                dispatch=dict(kernel="inkling_rms_norm", target="amdgpu:gfx1151", dtype="f32",
                              weighted=1, round_bf16=0, epsilon=1e-6,
                              workgroups=["rows", 1, 1], workgroup_size=[32, 1, 1]))
    if "verifier_digest" in j["contract"]:
        require(j["contract"]["verifier_digest"] == digest, "verifier digest mismatch")
    (out/"candidate.patch").write_bytes(j["patch"].encode())
    done(rep)  # Both the job and the actual applied source have passed admission.
    phase(rep, "quiet")
    require("HALO_ASYNC_DISPATCH" not in os.environ, "HALO_ASYNC_DISPATCH must be unset")
    require(not any(os.environ.get(k) for k in ("LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH")),
            "worker must launch with a clean loader environment")
    prov["machine"] = machine()
    idle()
    os.sched_setaffinity(0, {7})
    sdk = SDK.resolve(strict=True)
    for name, expected in SDK_HASHES.items():
        require(sha(read(sdk/name, 64 << 20)) == expected, f"wrong pinned SDK asset: {name}")
    prov.update(sdk_sha256=SDK_HASHES, monitor_cpu=7, dispatch_cpu=6, kfd_poll_ms=5)
    done(rep)
    end = started + j["contract"]["gpu_seconds"]
    if "deadline" in j["contract"]:
        end = min(end, time.monotonic() + j["contract"]["deadline"] - time.time())

    with tempfile.TemporaryDirectory(prefix="loom-worker.", dir=out.parent) as private:
        work = Path(private)
        env = dict(PATH="/usr/bin:/bin", LANG="C", HOME=private, TMPDIR=private,
                   LD_LIBRARY_PATH=f"{sdk}:/opt/rocm/lib")
        for key in ("native.so", "clock"):
            (work/key).write_bytes(assets[key])
        (work/"clock").chmod(0o500)

        def command(label, program, args, gpu=False):
            # No shell, job-derived flags, PATH search, or inherited job environment.
            argv = [str(program), *map(str, args)]
            def child():
                os.chdir(private)
                os.execve(argv[0], argv, env)
            supervise(child, end, out/f"{label}.stdout", out/f"{label}.stderr",
                      allow_gpu=gpu, cpu=6)

        phase(rep, "build")
        objects = []
        for arm, source in (("a", a), ("b", b)):
            (work/"rms_norm.loom").write_bytes(source)
            (out/f"{arm}.loom").write_bytes(source)
            command(f"compile-{arm}", sdk/"loom-compile", [
                work/"rms_norm.loom", "--target=amdgpu:gfx1151", "--root=inkling_rms_norm",
                "--format=amdgpu-hsaco", f"--output={work}/generated.hsaco"])
            obj = read(work/"generated.hsaco", 8 << 20)
            (work/"generated.hsaco").unlink()
            require(obj[:6] == b"\x7fELF\x02\x01" and obj[18:20] == b"\xe0\x00", "not an AMDGPU code object")
            if arm == "a":
                require(sha(obj) == A_OBJECT, "baseline machine code differs from pinned build")
            objects.append(obj)
            (out/f"{arm}.hsaco").write_bytes(obj)
            prov[f"{arm}_hsaco_sha256"] = sha(obj)
        require(a != b or objects[0] == objects[1], "inconsistent A/A compilation")
        done(rep)

        phase(rep, "calibration")
        prov["calibration_started_monotonic_ns"] = time.monotonic_ns()
        end = min(end, prov["calibration_started_monotonic_ns"]/1e9 + 120)
        idle()
        command("clock", work/"clock", [])
        controls = calibration(read(out/"clock.stdout", 2 << 20).decode().splitlines())
        with (out/"calibration.jsonl").open("x") as f:
            for row in controls:
                write_line(f, row)
        done(rep)

        phase(rep, "exactness")
        idle()
        for arm in ("a", "b"):
            # All four frozen check.case records run on the actual target.
            command(f"embedded-{arm}", sdk/"loom-test",
                    [out/f"{arm}.loom", "--device=amdgpu", "--target=amdgpu:gfx1151"], gpu=True)
            evidence = parse(read(out/f"embedded-{arm}.stdout", 1 << 20))
            verify_embedded(evidence)
            exact["embedded"][arm] = evidence

        def measure():
            os.chdir(private)
            os.environ.clear()
            os.environ.update(env)
            # Preload the exact inspected ROCr, not a job-supplied library.
            rocr = ctypes.CDLL(str(HSA))
            run_measure(work/"native.so", objects, out)
            del rocr
        supervise(measure, end, out/"measure.stdout", out/"measure.stderr", allow_gpu=True, cpu=6)
        prov["measurement_finished_monotonic_ns"] = time.monotonic_ns()
        prov["calibration_age_ns"] = (prov["measurement_finished_monotonic_ns"] -
                                      prov["calibration_started_monotonic_ns"])
        comparisons = [parse(s) for s in read(out/"comparisons.jsonl", 1 << 20).splitlines()]
        expected = [(name, i) for name in ("1x2304", "1x37", "2x2304", "3x2304") for i in range(2)]
        require([(r["shape"], r["fixture"]) for r in comparisons] == expected and
                all(r["version"] == V and r["passed"] is True and r["seed"] == 42 and
                    r["candidate_sha256"] == r["baseline_sha256"] for r in comparisons),
                "incomplete independent bitwise comparisons")
        exact.update(fixtures=comparisons, post_block_check="bitwise against baseline fixture 1",
                     native_guards="input/gamma unchanged; output red zones and finite stores checked")
        done(rep)

        phase(rep, "timing")
        require(time.monotonic() <= end and value(CLOCK) == prov["machine"]["clocksource"] and
                value("/proc/sys/kernel/random/boot_id") == prov["machine"]["boot"],
                "expired calibration or changed machine")
        rows = [parse(s) for s in read(out/"samples.jsonl", 2 << 20).splitlines()]
        rep.update(evaluate(rows, control=objects[0] == objects[1]))
        done(rep)
        rep["valid"] = True
