#!/usr/bin/env python3
"""Record the exact SSH push without contacting the mock GitLab host."""
import os
from pathlib import Path
import sys

args = sys.argv[1:]
remote = "ssh://git@gitlab.example/test/publish.git"
root = Path(__file__).resolve().parent
if remote not in args:
    git = (root / "real-git").read_text().strip()
    os.execv(git, [git, *args])
if "ls-remote" in args:
    sys.exit(0)
assert "push" in args, args
assert "-c" in args and "protocol.ssh.allow=always" in args
head, ref = args[-1].split(":")
assert len(head) == 40 and ref.startswith("refs/heads/entropy/"), args
assert f"--force-with-lease={ref}:" in args
(root / "pushed").write_text(f"{head}\n{ref.removeprefix('refs/heads/')}")
