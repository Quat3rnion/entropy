"""Frame preflight and process supervision. The fleet owns both leases."""
import ctypes
import os
from pathlib import Path
import platform
import resource
import signal
import sys
import time

from inputs import require, sha

CLOCK = Path("/sys/devices/system/clocksource/clocksource0/current_clocksource")
KFD = Path("/sys/class/kfd/kfd/proc")
GPU = Path("/sys/class/kfd/kfd/topology/nodes/1")
DRM = Path("/sys/class/drm/card1/device")
HSA = Path("/opt/rocm/lib/libhsa-runtime64.so.1")
ROCR_SHA = "a1930c6c853509c3257ebbcf078abe2b8ced999d330cb06aaba500c155372f0a"


class ContentionError(ValueError):
    pass


def value(path):
    return Path(path).read_text().strip()


def kfd_pids():
    return {int(p.name) for p in KFD.iterdir()}


def exclusive(owners, expected=None):
    foreign = owners - ({expected} if expected is not None else set())
    if foreign:
        raise ContentionError(f"CONTENTION: unexpected KFD PIDs {sorted(foreign)}")


def machine():
    require(value("/proc/sys/kernel/hostname") == "frame", "unsupported host; Frame required")
    require("gfx_target_version 110501" in value(GPU/"properties").splitlines(), "wrong GPU")
    require(value(CLOCK) == "tsc", "unverified clocksource")
    runtime = sha(HSA.read_bytes())
    require(runtime == ROCR_SHA, "unverified HSA runtime")
    return dict(host="frame", gpu="gfx1151", gpu_id=value(GPU/"gpu_id"), rocm=value("/opt/rocm/.info/version"),
                kernel=platform.release(), driver=value("/sys/module/amdgpu/srcversion"),
                firmware=value(DRM/"vbios_version"), runtime_sha256=runtime,
                boot=value("/proc/sys/kernel/random/boot_id"), clocksource=value(CLOCK))


def idle():
    exclusive(kfd_pids())
    if not 0 <= int(value(DRM/"gpu_busy_percent")) <= 5:
        raise ContentionError("CONTENTION: GPU not idle")


def supervise(action, deadline, stdout, stderr, pids=kfd_pids, allow_gpu=False, cpu=None):
    """Only our direct child can own KFD; SDK checks are separate direct children.

    Stay in the fleet's process group/cgroup. Linux parent-death signal covers
    an abrupt supervisor exit; the fleet must also reap its entire job cgroup.
    """
    if time.monotonic() >= deadline:
        raise TimeoutError("verifier deadline expired")
    exclusive(pids())
    parent = os.getpid()
    sys.stdout.flush()
    sys.stderr.flush()
    with stdout.open("xb") as fout, stderr.open("xb") as ferr:
        pid = os.fork()
        if pid == 0:
            try:
                os.dup2(fout.fileno(), 1)
                os.dup2(ferr.fileno(), 2)
                with open(os.devnull, "rb") as devnull:
                    os.dup2(devnull.fileno(), 0)
                signal.signal(signal.SIGTERM, signal.SIG_DFL)
                require(ctypes.CDLL(None).prctl(1, signal.SIGKILL, 0, 0, 0) == 0 and
                        os.getppid() == parent, "cannot bind child lifetime")
                hard = resource.getrlimit(resource.RLIMIT_FSIZE)[1]
                cap = min(8*1024*1024, hard) if hard != resource.RLIM_INFINITY else 8*1024*1024
                resource.setrlimit(resource.RLIMIT_FSIZE, (cap, cap))
                if cpu is not None:
                    os.sched_setaffinity(0, {cpu})
                action()
                sys.stdout.flush()
                sys.stderr.flush()
                os._exit(0)
            except BaseException as e:
                print(f"{type(e).__name__}: {e}", file=sys.stderr, flush=True)
                os._exit(1)
        reaped = False
        try:
            while True:
                exclusive(pids(), pid if allow_gpu else None)
                if time.monotonic() >= deadline:
                    raise TimeoutError("verifier deadline expired")
                done, status = os.waitpid(pid, os.WNOHANG)
                if done:
                    reaped = True
                    break
                time.sleep(0.005)
            require(os.waitstatus_to_exitcode(status) == 0, f"child failed; see {stderr.name}")
            # KFD teardown can lag process exit. Never allow an unknown or
            # reused PID, and never carry a stale allowance into the next phase.
            drain = min(deadline, time.monotonic() + 0.2)
            while (owners := pids()):
                exclusive(owners, pid if allow_gpu and not Path(f"/proc/{pid}").exists() else None)
                require(time.monotonic() < drain, "KFD teardown did not finish")
                time.sleep(0.005)
        finally:
            if not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)
