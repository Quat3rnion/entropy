#!/usr/bin/env bash
# Check GitHub workflow and dependency policy. Requires Python 3.11+ and PyYAML.
set -eu
if [ "$#" -eq 0 ]; then
  generated=$(git ls-files -- web/dist web/test/fixtures/controller-{route-hints,card-moves}.json \
    crates/harness/src/server/openapi.json clients/ts/src/generated.ts clients/ts/dist \
    target/entropy-contracts target/entropy-web)
  if [ -n "$generated" ]; then
    printf 'Remove generated files from the Git index:\n%s\n' "$generated" >&2
    exit 1
  fi
  shopt -s nullglob
  set -- .github/workflows/*.yml .github/workflows/*.yaml
fi
test "$#" -gt 0
if grep -Eil 'test:browser|playwright|xvfb|test/browser/scratch[.]sh|install.*chromium' "$@"; then
  printf '%s\n' 'Run browser suites only on a local host.' >&2
  exit 1
else
  status=$?
  [ "$status" -eq 1 ]
fi

python3 - "$@" <<'PY'
import json
import re
import subprocess
import sys
import tomllib
from datetime import date, datetime, timezone
from pathlib import Path

import yaml


EXACT_VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9a-zA-Z.-]+)?(?:\+[0-9a-zA-Z.-]+)?")
INSTALL_COMMAND = r"ci|add|install|instal|insta|inst|ins|in|i|isntall|isntal|isnta|isnt"
NPM_INSTALL = re.compile(
    r"(?<!`)\bnpm\s+(?:(?:--?[\w-]+(?:=(?:\"[^\"]*\"|'[^']*'|\S+))?)"
    rf"(?:\s+(?:\"[^\"]*\"|'[^']*'|(?!(?:{INSTALL_COMMAND})\b)[^-\s]+))?\s+)*"
    rf"(?P<command>{INSTALL_COMMAND})\b(?P<args>[^;&|\n]*)"
)


def check_npm_commands(text):
    text = re.sub(r"\\\n[ \t]*", " ", text)
    for line in text.splitlines():
        if line.lstrip().startswith("#"):
            continue
        for match in NPM_INSTALL.finditer(line):
            flags = match.group("args").split()
            if (match.group("command") != "ci" or
                    "--ignore-scripts" not in flags or
                    "--no-ignore-scripts" in flags or
                    any(flag.startswith("--ignore-scripts=") for flag in flags)):
                yield "Use npm ci --ignore-scripts with a committed lockfile."


def check_package(path):
    package = json.loads(Path(path).read_text(encoding="utf-8"))

    def check_versions(deps):
        for name, version in deps.items():
            if isinstance(version, dict):
                yield from check_versions(version)
            elif not isinstance(version, str) or not EXACT_VERSION.fullmatch(version):
                yield f"Pin {name} to an exact version (found {version!r})."

    for field in ("dependencies", "devDependencies", "optionalDependencies", "peerDependencies"):
        yield from check_versions(package.get(field, {}))
    yield from check_versions(package.get("overrides", {}))
    yield from check_npm_config(Path(path).with_name(".npmrc"))


def check_npm_config(path):
    if not path.is_file():
        yield f"Add {path} with ignore-scripts=true and save-exact=true."
        return
    values = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.lstrip().startswith(("#", ";")) and "=" in line:
            key, value = line.split("=", 1)
            values[key.strip()] = value.strip()
    if any(values.get(key) != "true" for key in ("ignore-scripts", "save-exact")):
        yield f"Set ignore-scripts=true and save-exact=true in {path}."


def check_deny_config(path):
    config = tomllib.loads(path.read_text(encoding="utf-8"))
    yank_path = path.with_name("dependency-yank-exceptions.toml")
    yanks = {}
    if yank_path.exists():
        for entry in tomllib.loads(yank_path.read_text(encoding="utf-8"))["exceptions"]:
            expiry = date.fromisoformat(entry["expiry"])
            yanks[entry["id"]] = expiry
    today = datetime.now(timezone.utc).date()
    for entry in config.get("advisories", {}).get("ignore", []):
        if isinstance(entry, dict) and "crate" in entry:
            spec, reason = entry["crate"], entry.get("reason", "")
            name, _, version = spec.partition("@")
            if name and EXACT_VERSION.fullmatch(version) and reason.strip() and spec in yanks:
                if yanks.pop(spec) <= today:
                    yield f"Yank exception for {spec} expired."
                continue
        if isinstance(entry, dict) and all(
            isinstance(entry.get(field), str) and entry[field].strip()
            for field in ("id", "reason", "expiry")
        ):
            expiry = entry["expiry"]
            try:
                if date.fromisoformat(expiry).isoformat() == expiry:
                    continue  # cargo-deny enforces the date.
            except ValueError:
                pass
        yield "Advisory exceptions require an id, reason, and expiry date (YYYY-MM-DD)."
    if yanks:
        yield f"{yank_path} has unmatched exceptions: {', '.join(sorted(yanks))}."
    about = path.with_name("about.toml")
    if about.exists() and config["licenses"]["allow"] != tomllib.loads(about.read_text(encoding="utf-8"))["accepted"]:
        yield f"Keep the licence allowlist in sync with {about}."


def writes_id_token(permissions):
    return permissions == "write-all" or (
        isinstance(permissions, dict) and permissions.get("id-token") == "write"
    )


def public_only(condition):
    if not isinstance(condition, str):
        return False
    condition = condition.strip()
    if condition.startswith("${{") and condition.endswith("}}"):
        condition = condition[3:-2].strip()
    return re.fullmatch(r"github\.event\.repository\.private\s*==\s*false", condition)


def uses_oidc_for_signing(step):
    action = step.get("uses", "").split("@", 1)[0].lower()
    return action in {"actions/attest", "actions/attest-build-provenance"} or bool(
        re.search(r"\bcosign\s+sign(?:-blob)?\b", step.get("run", ""))
    )


def check_workflow(path):
    workflow = yaml.safe_load(Path(path).read_text(encoding="utf-8"))
    if writes_id_token(workflow.get("permissions")):
        yield "Grant id-token: write only at job level."
    for name, job in workflow.get("jobs", {}).items():
        steps = job.get("steps", [])
        for step in steps:
            yield from check_npm_commands(step.get("run", ""))
        for entry in [job, *steps]:
            if "uses" in entry and not re.fullmatch(r"[^@\s]+@[0-9a-fA-F]{40}", entry["uses"]):
                yield f"{name}: Pin {entry['uses']} to a full commit SHA."
        if not writes_id_token(job.get("permissions")) or public_only(job.get("if")):
            continue
        # Minisign and APK signing use local keys, not a GitHub OIDC token.
        signing_steps = [step for step in steps if uses_oidc_for_signing(step)]
        if not signing_steps or any(not public_only(step.get("if")) for step in signing_steps):
            yield f"{name}: Add a public repository gate to the job or each OIDC signing step."


failed = False
def report(path, errors):
    global failed
    for error in errors:
        print(f"{path}: {error}", file=sys.stderr)
        failed = True


for path in sys.argv[1:]:
    report(path, check_workflow(path))
paths = subprocess.check_output(
    ["git", "ls-files", "-z", "--", ":(glob)**/package.json", ":(glob)**/*.sh",
     "scripts", ".gitlab-ci.yml", "Containerfile", "packaging/flatpak"]
).decode().split("\0")
for path in filter(None, paths):
    if Path(path).name == "package.json":
        report(path, check_package(path))
    elif path not in {"scripts/check-github-workflows.sh", "scripts/test-github-workflows.sh"}:
        report(path, check_npm_commands(Path(path).read_text(encoding="utf-8")))
deny_config = Path("packaging/deny.toml")
if deny_config.exists():
    report(deny_config, check_deny_config(deny_config))
report(".npmrc", check_npm_config(Path(".npmrc")))
sys.exit(int(failed))
PY
