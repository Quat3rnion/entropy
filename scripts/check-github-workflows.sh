#!/usr/bin/env bash
# Check GitHub workflow policy. Requires Python 3 and PyYAML.
set -eu
if [ "$#" -eq 0 ]; then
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
import re
import sys
from pathlib import Path

import yaml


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
for path in sys.argv[1:]:
    for error in check_workflow(path):
        print(f"{path}: {error}", file=sys.stderr)
        failed = True
sys.exit(int(failed))
PY
