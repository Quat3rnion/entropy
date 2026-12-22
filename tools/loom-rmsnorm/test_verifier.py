import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

HERE = Path(__file__).resolve().parent
REV = "0100cf37fd5c5207f4bd8feb5bab083540c6a755"
ROOT = "crates/kernels/rms_norm.loom"
HAVE_INPUTS = bool(os.environ.get("ENTROPY_TEST_HISTORY") and os.environ.get("ENTROPY_TEST_ARCHIVE"))


def job(patch=""):
    return dict(id="attempt-1", project="project-1", card="card-1", variant="rowzero",
                revision=hashlib.sha256(patch.encode()).hexdigest(), patch=patch,
                contract=dict(worker="frame", baseline=REV, verifier="loom",
                              workload="rmsnorm", gpu_seconds=120))


class Contracts(unittest.TestCase):
    def test_strict_thresholds_and_invalid_raw_types(self):
        from results import evaluate
        rows = [dict(version=1, trial=i, seed=42, exact=True, order=("AB", "BA")[i % 2],
                     shape=shape, a=[10000]*501, b=[9699 if shape=="1x2304" else 10300]*501)
                for shape in ("1x2304", "1x37", "2x2304", "3x2304") for i in range(8)]
        self.assertTrue(evaluate(rows, False)["session_pass"])
        self.assertFalse(evaluate([dict(rows[0], b=[9700]*501)]+rows[1:], False)["session_pass"])
        for bad in (dict(version=True), dict(seed=42.0), dict(exact=False), dict(a=[0]*501)):
            with self.assertRaises(ValueError):
                evaluate([dict(rows[0], **bad)]+rows[1:], False)

    def test_contract_cannot_supply_programs_or_non_json_policy_values(self):
        from inputs import admit
        for j in (dict(job(), executable="measure"), dict(job(), patch="changed"),
                  dict(job(), contract=dict(job()["contract"], worker="other")),
                  dict(job(), contract=dict(job()["contract"], deadline=1)),
                  dict(job(), contract=dict(job()["contract"], extra=float("nan")))):
            with self.assertRaises(ValueError):
                admit(json.dumps(j).encode(), "frame")
        with self.assertRaises(ValueError):
            admit(json.dumps(dict(job(), contract=dict(job()["contract"], value="number"))).replace(
                '"number"', "1e999").encode(), "frame")

    def test_monitor_rejects_foreign_kfd_and_reaps_timed_out_child(self):
        from monitor import exclusive, supervise
        with self.assertRaisesRegex(ValueError, "CONTENTION"):
            exclusive({41, 42}, 41)
        exclusive({41}, 41)
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
            d = Path(tmp)
            def wait():
                (d/"pid").write_text(str(os.getpid()))
                time.sleep(5)
            with self.assertRaisesRegex(TimeoutError, "deadline"):
                supervise(wait, time.monotonic()+0.3, d/"stdout", d/"stderr", lambda: set())
            self.assertFalse(Path("/proc", (d/"pid").read_text()).exists())

    def test_contention_during_build_invalidates_quiet_not_exactness(self):
        from unittest.mock import patch
        import verify
        from monitor import exclusive
        def conflict(j, out, report, *rest):
            report["checks"].update(admission="passed", quiet="passed")
            verify.phase(report, "build")
            exclusive({22}, None)
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp, patch.object(verify, "live", conflict):
            d = Path(tmp)
            (d/"job.json").write_text(json.dumps(job()))
            self.assertNotEqual(verify.main(d/"job.json", d/"out"), 0)
            r = json.loads((d/"out/report.json").read_text())
            self.assertEqual(r["checks"]["quiet"], "failed")
            self.assertEqual(r["checks"]["exactness"], "not_run")

    def test_cpu_shim_runs_the_real_loop_and_saves_eight_bitwise_fixtures(self):
        from measure import run_measure
        from results import evaluate
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
            d = Path(tmp)
            so = d / "shim.so"
            subprocess.run(["cc", "-O2", "-std=c11", "-fPIC", "-shared", HERE/"native.c",
                            HERE/"tests/cpu_shim.c", "-o", so], check=True)
            run_measure(so, [b"A", b"B"], d)
            rows = [json.loads(s) for s in (d/"samples.jsonl").read_text().splitlines()]
            fixtures = [json.loads(s) for s in (d/"comparisons.jsonl").read_text().splitlines()]
            self.assertEqual(len(rows), 32)
            self.assertEqual(len(fixtures), 8)
            self.assertEqual(len(evaluate(rows, False)["timings"]), 4)
            for r in fixtures:
                self.assertEqual(r["baseline_sha256"], r["candidate_sha256"])
                self.assertTrue(r["passed"])
                self.assertIsNone(r["first_different_word"])

            # The CPU double flips a single output bit for the X tag. This
            # must leave mismatch evidence, never a qualifying trial.
            bad = d / "wrong"
            bad.mkdir()
            with self.assertRaisesRegex(ValueError, "bitwise mismatch"):
                run_measure(so, [b"A", b"X"], bad)
            mismatch = json.loads((bad/"comparisons.jsonl").read_text())
            self.assertFalse(mismatch["passed"])
            self.assertEqual(mismatch["first_different_word"], 0)
            self.assertEqual((bad/"samples.jsonl").stat().st_size, 0)

    @unittest.skipUnless(HAVE_INPUTS, "supply worker Git archive and data-only history")
    def test_worker_build_binds_own_host_code_and_pinned_archive_in_one_file(self):
        import zipfile
        proof = Path(os.environ["ENTROPY_TEST_HISTORY"])
        archive = Path(os.environ["ENTROPY_TEST_ARCHIVE"])
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
            d = Path(tmp)
            artifact = d / "loom.pyz"
            subprocess.run([sys.executable, "-IB", HERE / "build.py", archive, artifact],
                           check=True, cwd=d, stdout=subprocess.DEVNULL)
            with zipfile.ZipFile(artifact) as z:
                self.assertEqual(z.read("halo.tar"), archive.read_bytes())
                self.assertEqual(z.read("__main__.py"), (HERE / "verify.py").read_bytes())
                for n in ("clock", "native.so"):
                    self.assertTrue(z.read(n).startswith(b"\x7fELF"))
                self.assertFalse({"measure", "job", "candidate.hsaco"}.intersection(z.namelist()))
            # Exercise the actual registered entrypoint. FORCE refusal even on
            # Frame. This test must never open a GPU.
            spec = d/"job.json"
            spec.write_text(json.dumps(job((proof/"winner/candidate.patch").read_text())))
            out = d/"out"
            p = subprocess.run([artifact, spec, out], cwd=d,
                env={**os.environ, "HALO_ASYNC_DISPATCH": "0"}, capture_output=True)
            self.assertNotEqual(p.returncode, 0)
            report = json.loads((out/"report.json").read_text())
            self.assertIn("ASYNC", report["error"])
            self.assertEqual(report["checks"]["admission"], "passed")
            self.assertEqual(report["checks"]["calibration"], "not_run")
            self.assertFalse(report["valid"])
            provenance = json.loads((out/"provenance.json").read_text())
            self.assertEqual(provenance["candidate_source_sha256"],
                             "ac95611f92577ac2e1124e332b2e69b77b086d344526b82531541838f6641ff5")
            self.assertEqual(provenance["verifier_sha256"], hashlib.sha256(artifact.read_bytes()).hexdigest())
            self.assertEqual(json.loads((out/"exactness.json").read_text())["state"], "not_run")

    @unittest.skipUnless(HAVE_INPUTS, "supply worker Git archive and data-only history")
    def test_pinned_archive_and_the_verified_patch_leave_checks_and_host_code_immutable(self):
        from inputs import archive_files, apply_patch
        proof = Path(os.environ["ENTROPY_TEST_HISTORY"])
        archive = Path(os.environ["ENTROPY_TEST_ARCHIVE"]).read_bytes()
        a = archive_files(archive)[ROOT]
        patch = (proof / "winner/candidate.patch").read_text()
        b = apply_patch(a, patch)
        self.assertNotEqual(a, b)
        self.assertIn(b"%decode_row = scalar.andi", b)
        self.assertEqual(b[b.index(b"check.case public"):], a[a.index(b"check.case public"):])
        with self.assertRaises(ValueError):
            archive_files(archive + b"changed")
        import difflib
        def diff(changed):
            return "".join(difflib.unified_diff(a.decode().splitlines(True), changed.splitlines(True),
                           fromfile="a/" + ROOT, tofile="b/" + ROOT))
        for bad in (patch.replace("b/"+ROOT, "b/harness/runner.py"), patch + patch,
                    diff(a.decode().replace("1.9999996423721313", "2.0")),
                    diff(a.decode().replace("  %row_id =", "  kernel.return\n}\n  %row_id =", 1)),
                    diff(a.decode().replace("  %row_id =", "  check.return\n  %row_id =", 1))):
            with self.assertRaises(ValueError):
                apply_patch(a, bad)

    def test_cli_digest_mismatch_fails_before_build_or_device_use(self):
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
            d = Path(tmp)
            value = job()
            value["revision"] = "0" * 64
            spec = d / "job.json"
            spec.write_text(json.dumps(value))
            out = d / "out"
            p = subprocess.run([sys.executable, "-IB", HERE / "verify.py", spec, out],
                               cwd=d, capture_output=True)
            self.assertNotEqual(p.returncode, 0)
            report = json.loads((out / "report.json").read_text())
            self.assertFalse(report["valid"])
            self.assertFalse(report["session_pass"])
            self.assertIn("revision", report["error"])
            self.assertIsNone(report["timings"])
            self.assertEqual(report["checks"]["calibration"], "not_run")


@unittest.skipUnless(os.environ.get("ENTROPY_TEST_HISTORY"), "supply the data-only proof directory")
class History(unittest.TestCase):
    def data(self, session):
        # Only recorded text is used. No file in an imported bundle is run.
        raw = (Path(os.environ["ENTROPY_TEST_HISTORY"]) / session / "raw").read_text().splitlines()
        self.assertEqual(raw[-1], "EXCLUSIVE")
        return raw[1:9], [dict(version=1, **json.loads(s)) for s in raw[9:-1]]

    def test_native_controls_and_all_archived_confirmation_medians(self):
        from results import calibration, evaluate
        for name, a, b, expected in [("aa3", 7805, 7805, False),
                                     ("confirm-02", 7759.5, 5795.5, True),
                                     ("confirm-03", 7805, 5846, True)]:
            clock, rows = self.data(name)
            self.assertEqual(len(calibration(clock)), 8)
            result = evaluate(rows, control=name == "aa3")
            self.assertEqual(result["session_pass"], expected)
            self.assertEqual(result["timings"]["1x2304"]["baseline"]["median_ns"], a)
            self.assertEqual(result["timings"]["1x2304"]["candidate"]["median_ns"], b)
            self.assertTrue(all(s["passed"] for s in result["guards"].values()))

    def test_archived_embedded_evidence_fails_closed_for_skips_and_missing_expectations(self):
        from measure import verify_embedded
        log = (Path(os.environ["ENTROPY_TEST_HISTORY"])/"confirm-03"/"worker.log").read_text()
        for arm in ("a", "b"):
            logged = next(line for line in log.splitlines() if line.startswith(f"embedded {arm}: "))
            r = json.loads(logged.split(": ", 1)[1])
            verify_embedded(r)
            with self.assertRaises(ValueError):
                verify_embedded(dict(r, skipped_case_count=1))
            r["samples"][-1]["expectations"]["passed_count"] = 0
            with self.assertRaises(ValueError):
                verify_embedded(r)

    def test_wrong_order_missing_sample_and_regressed_guard_cannot_win(self):
        from results import calibration, evaluate
        clock, rows = self.data("confirm-02")
        with self.assertRaises(ValueError):
            calibration(clock[1:])
        with self.assertRaises(ValueError):
            evaluate(rows[:-1], False)
        with self.assertRaises(ValueError):
            evaluate([dict(rows[0], order="BA")] + rows[1:], False)
        with self.assertRaises(ValueError):
            evaluate([dict(rows[0], b=rows[0]["b"][:-1])] + rows[1:], False)
        for r in rows:
            if r["shape"] == "1x37":
                r["b"] = [10**7] * 501
        result = evaluate(rows, False)
        self.assertFalse(result["session_pass"])
        self.assertFalse(result["guards"]["1x37"]["passed"])


if __name__ == "__main__":
    unittest.main()
