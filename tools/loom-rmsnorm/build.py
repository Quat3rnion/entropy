#!/usr/bin/python3 -I
"""Worker provisioning only. Build from Entropy source, never an evidence bundle."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from inputs import HERE, SHIM, V, archive_files, read, require, sha


def build(archive, output):
    output = Path(output).absolute()
    require(output.parent.is_relative_to("/arboretum") and not output.is_relative_to(HERE),
            "put the generated verifier outside the source tree, under /arboretum")
    data = read(archive, 51200)
    files = archive_files(data)  # Validate before the host compiler sees a byte.
    with tempfile.TemporaryDirectory(prefix="loom-provision.", dir=output.parent) as tmp:
        work = Path(tmp)
        for name in (SHIM, SHIM.rsplit("/", 1)[0] + "/hsa_abi.h"):
            (work / Path(name).name).write_bytes(files[name])
        env = {**os.environ, "TMPDIR": tmp}
        cc = shutil.which("cc")
        rust = shutil.which("rustc")
        require(cc and rust, "provisioning requires cc and rustc")
        commands = [
            [cc, "-std=c11", "-O2", "-fPIC", "-shared", "-Wl,-z,defs",
             str(HERE / "native.c"), "hsa.c", "-ldl", "-o", "native.so"],
            [rust, "--edition=2021", "-C", "opt-level=3", str(HERE / "calibration.rs"), "-o", "clock"],
        ]
        for cmd in commands:
            subprocess.run(cmd, cwd=work, env=env, check=True)
        assets = {"halo.tar": data, "native.so": (work/"native.so").read_bytes(),
                  "clock": (work/"clock").read_bytes(), "__main__.py": (HERE/"verify.py").read_bytes()}
        for name in ("inputs.py", "results.py", *RUNTIME_MODULES):
            assets[name] = (HERE/name).read_bytes()
        manifest = dict(version=V, assets={k: sha(v) for k, v in assets.items()},
                        host_sources={n: sha((HERE/n).read_bytes()) for n in ("native.c", "shim.h", "calibration.rs")},
                        cc=subprocess.check_output([cc, "--version"], text=True).splitlines()[0],
                        rustc=subprocess.check_output([rust, "-Vv"], text=True).strip(),
                        commands=commands)
        assets["build.json"] = json.dumps(manifest, sort_keys=True).encode()
        bundle = work / "verifier"
        bundle.write_bytes(b"#!/usr/bin/python3 -I\n")
        with zipfile.ZipFile(bundle, "a") as z:
            for name, value in assets.items():
                z.writestr(zipfile.ZipInfo(name), value)
        bundle.chmod(0o755)
        os.link(bundle, output)  # Full, immutable publication or EEXIST.
        print(f"{sha(output.read_bytes())}  {output}")


RUNTIME_MODULES = ("measure.py", "monitor.py", "worker.py")
if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: build.py WORKER_BASELINE.tar NEW_VERIFIER.pyz")
    build(*sys.argv[1:])
