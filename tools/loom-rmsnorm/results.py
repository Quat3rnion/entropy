"""Evaluate relative host latency. No device or archived executable is used."""
import json

from inputs import V, require

SHAPES = ((1, 2304), (1, 37), (2, 2304), (3, 2304))
TRIALS, SAMPLES, WARM, SEED = 8, 501, 100, 42


def median(values):
    require(type(values) is list and len(values) == SAMPLES and
            all(type(t) is int and 0 < t < 2**64 for t in values), "invalid integer ns samples")
    return sorted(values)[SAMPLES // 2]


def calibration(lines):
    require(len(lines) == TRIALS, "incomplete native calibration")
    records = []
    for i, line in enumerate(lines):
        ordinal, _, rest = line.partition(" ")
        require(ordinal == str(i), "calibration trial order")
        r = dict(version=V, trial=i, unit="ns")
        for key in ("read", "a", "b"):
            rest = rest.lstrip()
            r[key], end = json.JSONDecoder().raw_decode(rest)
            rest = rest[end:]
        x, y = median(r["a"]), median(r["b"])
        require(not rest.strip() and median(r["read"])*100 < x and abs(x-y)*100 <= 3*x,
                "unstable native calibration")
        records.append(r)
    return records


def summary(v):
    s = sorted(v)
    require(len(s) == TRIALS, "incomplete paired trials")
    return dict(trial_medians_ns=v, range_ns=[s[0], s[-1]], median_ns=(s[3]+s[4])/2,
                iqr_ns=s[5]-s[2])


def evaluate(records, control):
    names = [f"{r}x{w}" for r, w in SHAPES]
    require(len(records) == len(names)*TRIALS, "missing timing records")
    timings, guards = {}, {}
    passed = not control
    for s, name in enumerate(names):
        av, bv = [], []
        for trial, r in enumerate(records[s*TRIALS:(s+1)*TRIALS]):
            require(type(r["version"]) is int and r["version"] == V and
                    type(r["seed"]) is int and r["seed"] == SEED and r["exact"] is True and
                    r["shape"] == name and type(r["trial"]) is int and r["trial"] == trial and
                    r["order"] == ("AB" if trial % 2 == 0 else "BA"), "invalid timing record")
            a, b = median(r["a"]), median(r["b"])
            if control:
                require(abs(a-b)*100 <= 3*a, f"unstable A/A: {name}, trial {trial}")
            av.append(a)
            bv.append(b)
        a, b = summary(av), summary(bv)
        # Compare twice-medians as integers, including at exactly 3%.
        ma, mb = sum(sorted(av)[3:5]), sum(sorted(bv)[3:5])
        ratio = mb/ma
        timings[name] = dict(baseline=a, candidate=b, ratio=ratio,
                             paired_ratios=[y/x for x, y in zip(av, bv)])
        if s == 0:
            separated = max(bv) < min(av)
            target = all(y*100 < x*97 for x, y in zip(av, bv)) and mb*100 <= ma*97 and separated
            timings[name].update(ranges_separated=separated, passed=target and not control)
            passed &= target
        else:
            ok = mb*100 <= ma*103
            guards[name] = dict(passed=ok, ratio=ratio)
            passed &= ok
    return dict(session_pass=passed, timings=timings, guards=guards, control=control,
                unit="ns", boundary="host synchronous dispatch through observed completion",
                seed=SEED, warmups=WARM, samples_per_arm=SAMPLES, paired_trials=TRIALS)
