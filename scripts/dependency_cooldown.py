#!/usr/bin/env python3
"""Check that locked registry versions were seven days old when introduced."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timedelta, timezone
from functools import cache
import gzip
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from urllib.parse import quote
from urllib.request import Request, urlopen


BASE = "3c2d31dd1f2e2e1c468252744c9214399411b60b"
BASELINE = Path("packaging/dependency-cooldown-baseline.txt")
SECURITY_FIXES = Path("packaging/dependency-security-fixes.toml")
# These direct tool versions were already pinned at BASE but did not have an
# npm lockfile there. This does not include any of their transitive packages.
BASELINE_TOOL_PINS = {
    ("npm", "@ast-grep/cli", "0.51.3"),
    ("npm", "@tauri-apps/cli", "2.13.0"),
    ("npm", "@bytecodealliance/jco", "1.43.0"),
}
LOCK_NAMES = ("Cargo.lock", "package-lock.json", "bun.lock")
LOCK_PATHS = [f":(glob)**/{name}" for name in LOCK_NAMES]
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
COOLDOWN = timedelta(days=7)
# Operator-approved bootstrap for the initial plugin SDK lock. Ends at each
# exact version's normal eligibility; this is not part of the baseline.
BOOTSTRAP_START = datetime.fromisoformat("2026-12-05T03:11:44Z")
BOOTSTRAP_EXPIRY = {
    ("npm", "@bytecodealliance/jco-std", "0.11.1"): datetime.fromisoformat("2026-12-05T05:36:26.975Z"),
    ("npm", "tar", "8.0.2"): datetime.fromisoformat("2026-12-05T06:01:26.107Z"),
}


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def packages(path, text):
    if path.name == "Cargo.lock":
        for entry in tomllib.loads(text)["package"]:
            source = entry.get("source")
            if source == CRATES_IO:
                yield ("cargo", entry["name"], entry["version"])
            elif source is not None:
                raise ValueError(f"{path}: unsupported Cargo lockfile source {source}")
    elif path.name == "package-lock.json":
        for location, entry in json.loads(text)["packages"].items():
            if not location:
                continue
            name = entry.get("name") or location.rsplit("node_modules/", 1)[-1]
            version = entry["version"]
            tarball = f"https://registry.npmjs.org/{name}/-/{name.rsplit('/', 1)[-1]}-{version}.tgz"
            if entry.get("resolved") != tarball or not entry.get("integrity", "").startswith("sha512-"):
                raise ValueError(f"{path}: {location} must use an npm registry tarball with SHA-512 integrity")
            yield ("npm", name, version)
    else:
        # The original Bun lockfile is JSON with trailing commas. Preserve
        # quoted strings when removing them.
        text = re.sub(r'("(?:\\.|[^"\\])*")|,(?=\s*[]}])', lambda m: m[1] or "", text)
        for entry in json.loads(text)["packages"].values():
            name, version = entry[0].rsplit("@", 1)
            yield ("npm", name, version)


@cache
def blob_packages(path, oid):
    return frozenset(packages(PurePosixPath(path), git("cat-file", "blob", oid)))


def snapshot(ref):
    result = set()
    for item in git("ls-tree", "-rz", ref).split("\0"):
        if not item:
            continue
        info, path = item.split("\t", 1)
        if PurePosixPath(path).name in LOCK_NAMES:
            result.update(blob_packages(path, info.split()[2]))
    return result


def baseline_text():
    return f"# Lockfile versions at {BASE}\n" + "".join(
        "\t".join(package) + "\n" for package in sorted(snapshot(BASE) | BASELINE_TOOL_PINS)
    )


# Operator-approved v0.4.0 age waiver. Match only the recorded UTC introduction
# dates for the Serde replacement and the existing lettre dependency.
RELEASE_WAIVERS = {
    ("cargo", "serde", "1.0.230"): date(2026, 12, 12),
    ("cargo", "serde_core", "1.0.230"): date(2026, 12, 12),
    ("cargo", "serde_derive", "1.0.230"): date(2026, 12, 12),
    ("cargo", "email-encoding", "0.4.4"): date(2026, 12, 11),
}


def introduction_dates(versions):
    result = {}
    changes = git("log", "--full-history", "--topo-order", "--reverse", "--format=%H %cI",
                  f"{BASE}..HEAD", "--", *LOCK_PATHS)
    for line in changes.splitlines():
        commit, committed = line.split()
        for package in versions & snapshot(commit):
            result.setdefault(package, datetime.fromisoformat(committed))
        if result.keys() == versions:
            break
    if result.keys() != versions:
        raise ValueError(f"Could not find lockfile introductions for {sorted(versions - result.keys())}")
    return result


def security_fixes(introduced, rules, before, after, provenance):
    allowed = set()
    for rule in rules:
        patch = ("cargo", rule["crate"], rule["version"])
        if patch not in introduced:
            continue
        first_use = introduced[patch]
        expiry = date.fromisoformat(rule["expiry"])
        ids = set(rule["advisories"])
        if (not rule["reason"].strip() or not ids or
                any(not re.fullmatch(r"RUSTSEC-\d{4}-\d{4}", item) for item in ids)):
            raise ValueError(f"{patch}: security fix requires advisory IDs, a reason, and an expiry")
        if first_use.astimezone(timezone.utc).date() >= expiry:
            continue
        if not {(rule["crate"], rule["previous"], item) for item in ids} <= before:
            continue
        if any(item in ids for _, _, item in after):
            continue
        allowed.add(patch)
        # A coordinated upstream release can require new companion crates.
        # Accept only crates carrying the same crates.io trusted-publisher
        # repository and source commit, introduced with the fixed crate.
        release = provenance(patch)
        if release and all(release.get(field) for field in ("provider", "repository", "sha")):
            allowed.update(package for package, introduced_at in introduced.items()
                           if package[0] == "cargo" and introduced_at == first_use
                           and provenance(package) == release)
    return allowed


def vulnerability_report(deny, config, root):
    result = subprocess.run(
        [deny, "--locked", "--format", "json", "--config", str(config),
         "--features", "entropy-desktop/native,entropy-desktop/mobile",
         "check", "--audit-compatible-output", "advisories"],
        cwd=root, text=True, capture_output=True, check=False,
    )
    records = [json.loads(line) for line in result.stdout.splitlines()]
    details = [json.loads(line) for line in result.stderr.splitlines()]
    if not any(detail.get("type") == "summary" for detail in details):
        raise ValueError(f"cargo-deny did not complete the advisory scan:\n{result.stderr}")
    findings = {
        (item["package"]["name"], item["package"]["version"], item["advisory"]["id"])
        for record in records for item in record["vulnerabilities"]
    }
    return result.returncode, findings


def prove_security_fixes(deny, versions, rules):
    active = [rule for rule in rules if ("cargo", rule["crate"], rule["version"]) in versions]
    if active:
        config = Path("packaging/deny.toml").resolve()
        ignored = {item.get("id") for item in tomllib.loads(config.read_text())["advisories"]["ignore"]}
        if any(ignored.intersection(rule["advisories"]) for rule in active):
            raise ValueError("A cooldown exception cannot cite an ignored advisory.")
        for rule in active:
            target = f'{rule["crate"]}@{rule["version"]}'
            graph = subprocess.check_output(
                ["cargo", "tree", "--locked", "--features", "entropy-desktop/native,entropy-desktop/mobile",
                 "--invert", target],
                text=True,
            )
            if not graph.strip():
                raise ValueError(f"{target} is not in the cargo-deny graph.")
        status, after = vulnerability_report(deny, config, Path.cwd())
        if status != 0:
            raise ValueError("cargo-deny must pass before a security fix can skip the cooldown.")
        before = set()
        for ref in sorted({rule["reference"] for rule in active}):
            with tempfile.TemporaryDirectory(prefix="entropy-cooldown-") as scratch:
                # An older commit does not have each of these paths.
                paths = git("ls-tree", "--name-only", ref, "--", "Cargo.toml", "Cargo.lock", "crates",
                            "clients/ts/src", "sdk", "third_party").splitlines()
                archive = subprocess.Popen(
                    ["git", "archive", ref, *paths],
                    stdout=subprocess.PIPE,
                )
                with archive.stdout, tarfile.open(fileobj=archive.stdout, mode="r|") as source:
                    source.extractall(scratch, filter="data")
                if archive.wait() != 0:
                    raise ValueError(f"Could not extract the comparison graph at {ref}.")
                _, findings = vulnerability_report(deny, config, scratch)
                for rule in active:
                    if rule["reference"] == ref:
                        before.update(
                            (crate, version, advisory) for crate, version, advisory in findings
                            if (crate, version) == (rule["crate"], rule["previous"])
                        )
        return before, after
    return set(), set()


def check_versions(introduced, baseline, open_url=urlopen, *, rules=(), before=(), after=(), now=None):
    now = datetime.now(timezone.utc) if now is None else now

    @cache
    def metadata(url):
        request = Request(url, headers={
            "User-Agent": "Entropy dependency cooldown (https://github.com/Quat3rnion/entropy)",
            "Accept-Encoding": "gzip",
        })
        with open_url(request, timeout=30) as response:
            body = response.read()
            return json.loads(gzip.decompress(body) if body.startswith(b"\x1f\x8b") else body)

    def crate(package):
        _, name, version = package
        return metadata(f"https://crates.io/api/v1/crates/{quote(name, safe='')}/{quote(version, safe='')}")["version"]

    def provenance(package):
        info = crate(package).get("trustpub_data")
        if info:
            return {key: info.get(key) for key in ("provider", "repository", "sha")}
        return None

    pending = sorted(introduced.keys() - baseline)
    exceptions = security_fixes({p: introduced[p] for p in pending}, rules, before, after,
                                provenance)
    for registry, name, version in sorted(exceptions):
        print(f"{registry} {name}@{version}: verified security-fix exception.")

    def check(package):
        registry, name, version = package
        label = f"{registry} {name}@{version}"
        try:
            if registry == "cargo":
                data = crate(package)
                if data["yanked"]:
                    return f"{label} is yanked."
                published = data["created_at"]
            else:
                published = metadata(f"https://registry.npmjs.org/{quote(name, safe='@')}")["time"][version]
            eligible = datetime.fromisoformat(published) + COOLDOWN
            first_use = introduced[package]
            waived_date = RELEASE_WAIVERS.get(package)
            if first_use.astimezone(timezone.utc).date() == waived_date:
                print(f"{label}: v0.4.0 release waiver (introduced {waived_date.isoformat()}).")
                return None
            if eligible == BOOTSTRAP_EXPIRY.get(package) and BOOTSTRAP_START <= first_use < eligible:
                if first_use <= now < eligible:
                    print(f"{label}: one-time SDK lock waiver until {eligible.isoformat()}.")
                    return None
                # A historical bootstrap introduction is valid after expiry
                # only when the registry version actually passes the age check.
                first_use = max(first_use, now)
            if first_use < eligible and package not in exceptions:
                return f"{label} was introduced at {first_use.isoformat()}; eligible at {eligible.isoformat()}."
        except (KeyError, OSError, ValueError) as error:
            return f"{label}: could not verify publish time ({error})."
        return None

    # Keep crates.io requests sequential and parallelize npm packument lookups.
    failures = [check(package) for package in pending if package[0] == "cargo"]
    with ThreadPoolExecutor(max_workers=8) as pool:
        failures.extend(pool.map(check, (package for package in pending if package[0] == "npm")))
    return [failure for failure in failures if failure]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cargo-deny", default="cargo-deny", help="path to the verified cargo-deny binary")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--snapshot", action="store_true", help="print the fixed baseline from Git")
    mode.add_argument("--as-of", type=datetime.fromisoformat, help="check worktree lockfiles at this ISO 8601 timestamp")
    args = parser.parse_args()
    canonical = baseline_text()
    if args.snapshot:
        print(canonical, end="")
        return 0
    if BASELINE.read_text(encoding="utf-8") != canonical:
        raise ValueError(f"{BASELINE} differs from the lockfiles in the fixed baseline commit")
    baseline = {tuple(line.split("\t")) for line in canonical.splitlines()[1:]}
    if args.as_of:
        if args.as_of.tzinfo is None:
            parser.error("--as-of requires a time zone")
        versions = set()
        paths = git("ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *LOCK_PATHS)
        for filename in filter(None, paths.split("\0")):
            path = Path(filename)
            if "node_modules" not in path.parts and path.is_file():
                versions.update(packages(path, path.read_text(encoding="utf-8")))
        introduced = dict.fromkeys(versions - baseline, args.as_of)
    else:
        versions = snapshot("HEAD") - baseline
        introduced = introduction_dates(versions) if versions else {}
        if any(stamp > datetime.now(timezone.utc) for stamp in introduced.values()):
            raise ValueError("Lockfile introduction date is in the future.")
    rules = tomllib.loads(SECURITY_FIXES.read_text(encoding="utf-8"))["fixes"]
    before, after = prove_security_fixes(args.cargo_deny, introduced, rules)
    failures = check_versions(introduced, baseline, rules=rules, before=before, after=after)
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    print(f"Dependency cooldown: {len(introduced)} non-baseline versions verified.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
