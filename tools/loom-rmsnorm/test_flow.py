"""CPU-only exercise of the live pipeline. No replay binary or GPU is opened."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import monitor
import verify
import worker
from inputs import V, sha
from test_verifier import HERE, HAVE_INPUTS, job


@unittest.skipUnless(HAVE_INPUTS, "supply worker Git archive and data-only history")
class Pipeline(unittest.TestCase):
    def test_output_contract_with_cpu_hsa_double_and_real_historical_control_data(self):
        proof = Path(os.environ["ENTROPY_TEST_HISTORY"])
        with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as temp:
            root = Path(temp)
            spec, out = root/"job.json", root/"out"
            spec.write_text(json.dumps(job((proof/"winner/candidate.patch").read_text())))
            logs = (proof/"confirm-02/worker.log").read_text().splitlines()
            (root/"embedded.data").write_text(next(s.split(": ", 1)[1] for s in logs if s.startswith("embedded a:")))
            (root/"clock.data").write_text("\n".join((proof/"confirm-02/raw").read_text().splitlines()[1:9])+"\n")
            sdk = root/"cpu-sdk"
            sdk.mkdir()
            def script(path, text):
                path.write_text("#!/usr/bin/python3 -I\n" + text)
                path.chmod(0o500)
                return path.read_bytes()
            clock = script(root/"test-clock", f"print(open({str(root/'clock.data')!r}).read(), end='')\n")
            script(sdk/"loom-test", f"print(open({str(root/'embedded.data')!r}).read(), end='')\n")
            # Two non-executable tagged byte strings. Only the linked CPU
            # double reads them, never a loader or an imported executable.
            prefix = b"\x7fELF\x02\x01" + bytes(12) + b"\xe0\0"
            script(sdk/"loom-compile", "import pathlib,sys\n"
                   "src=pathlib.Path(sys.argv[1]).read_text()\n"
                   f"pathlib.Path(sys.argv[-1].removeprefix('--output=')).write_bytes({prefix!r}"
                   "+(b'B' if '%decode_row' in src else b'A'))\n")
            so = root/"cpu.so"
            subprocess.run(["cc", "-std=c11", "-O2", "-fPIC", "-shared", HERE/"native.c",
                            HERE/"tests/cpu_shim.c", "-o", so], check=True)
            assets = {"halo.tar": Path(os.environ["ENTROPY_TEST_ARCHIVE"]).read_bytes(), "clock": clock,
                      "native.so": so.read_bytes()}
            def supervised(action, end, stdout, stderr, allow_gpu=False, cpu=None):
                return monitor.supervise(action, end, stdout, stderr, pids=lambda: set())
            with patch.multiple(worker, SDK=sdk, SDK_HASHES={p.name:sha(p.read_bytes()) for p in sdk.iterdir()},
                    A_OBJECT=sha(prefix+b"A"), HSA="libc.so.6", bundle=lambda: ("fixture", {}, assets),
                    machine=lambda: {"boot":"boot", "clocksource":"tsc"}, idle=lambda: None,
                    value=lambda p: "tsc" if p == monitor.CLOCK else "boot", supervise=supervised), \
                 patch.object(os, "sched_setaffinity"), patch.dict(os.environ, {}, clear=True):
                rc = verify.main(spec, out)
            report = json.loads((out/"report.json").read_text())
            self.assertEqual(rc, 0, report)
            self.assertTrue(report["valid"])
            self.assertIsInstance(report["session_pass"], bool)
            self.assertTrue(all(s == "passed" for s in report["checks"].values()))
            self.assertEqual(len(report["guards"]), 3)
            for f, n in (("calibration.jsonl", 8), ("samples.jsonl", 32), ("comparisons.jsonl", 8)):
                records = list(map(json.loads, (out/f).read_text().splitlines()))
                self.assertEqual(len(records), n)
                self.assertTrue(all(r["version"] == V for r in records))
            self.assertEqual(json.loads((out/"exactness.json").read_text())["state"], "passed")
            prov = json.loads((out/"provenance.json").read_text())
            self.assertEqual(prov["id"], "attempt-1")
            self.assertGreater(prov["calibration_age_ns"], 0)
            self.assertLessEqual(prov["calibration_age_ns"], 120_000_000_000)
            self.assertEqual(prov["calibration_age_ns"],
                             prov["measurement_finished_monotonic_ns"]-prov["calibration_started_monotonic_ns"])
            for name, digest in report["files_sha256"].items():
                self.assertEqual(sha((out/name).read_bytes()), digest)
