#!/usr/bin/env python3
"""GitLab API fixture for the production card publication adapter."""
import json
import os
from pathlib import Path
import sys
from urllib.parse import parse_qs, unquote, urlsplit

args = sys.argv[1:]
assert args[:3] == ["api", "--hostname", "gitlab.example"], args
assert "GITLAB_TOKEN" not in os.environ
root = Path(os.environ["M80_GITLAB_CLI_FIXTURE"])
endpoint = urlsplit(args[3])
path = unquote(endpoint.path)
query = parse_qs(endpoint.query)
project = "projects/test/publish"
base = (root / "base").read_text()
method = args[args.index("--method") + 1] if "--method" in args else "GET"
fields = dict(arg.split("=", 1) for i, arg in enumerate(args) if args[i - 1] in ("-f", "-F"))

if path == f"{project}/jobs/91/trace":
    print("fixture job failed")
    sys.exit(0)
if path == project:
    reply = {"id": 197, "merge_method": "merge", "squash_option": "default_off"}
elif path == f"{project}/repository/branches/main":
    reply = {"commit": {"id": base}}
else:
    pushed = root / "pushed"
    head, branch = pushed.read_text().splitlines() if pushed.exists() else ("", "")
    created = root / "created"
    merged = root / "merged"
    phase = root / "phase"
    status = phase.read_text() if phase.exists() else ""
    number = 9 if status == "failed" else 8 if (root / "manual").exists() else 7
    mr = {
        "iid": number, "sha": head, "source_branch": branch, "target_branch": "main",
        "source_project_id": 197, "target_project_id": 197, "project_id": 197,
        "draft": False, "state": "merged" if merged.exists() else "opened",
        "detailed_merge_status": "mergeable",
        "merge_commit_sha": "c" * 40 if merged.exists() else None,
        "head_pipeline": {"id": 81, "sha": head if status else base, "status": status or "success"},
    }
    if path == f"{project}/merge_requests" and method == "GET":
        assert "source_branch" in query
        reply = [mr] if created.exists() and query["source_branch"] == [branch] else []
    elif path == f"{project}/merge_requests" and method == "POST":
        assert not created.exists(), "duplicate MR"
        assert fields["source_branch"] == branch and fields["target_branch"] == "main"
        created.touch()
        sys.exit(1)  # An unknown write outcome must be reconciled by lookup.
    elif path == f"{project}/merge_requests/{number}" and method == "GET":
        assert created.exists()
        reply = mr
    elif path == f"{project}/pipelines/81/jobs":
        reply = [{"name": "test", "status": status,
                  "web_url": "https://gitlab.example/test/publish/-/jobs/91"}]
    elif path == f"{project}/merge_requests/{number}/merge" and method == "PUT":
        assert number == 7, "Entropy must not merge an approval-mode MR"
        assert status == "success", "stale pipeline authorized merge"
        assert fields["sha"] == head and fields["squash"] == "false"
        assert fields.get("auto_merge", "false") == "false"
        merged.touch()
        reply = {**mr, "state": "merged", "merge_commit_sha": "c" * 40}
    else:
        raise AssertionError(args)
print(json.dumps(reply))
