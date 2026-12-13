#!/usr/bin/env python3
"""Check that the Flatpak staged sources cover every web import that leaves web/.

release-flatpak.sh tars a fixed member list into the builder's source tree. The
web build runs offline inside the sandbox, so an import that points outside the
staged members (for example the repo-root branding/ directory) fails to resolve
with no network to recover. This test parses the tar member list from the script
and resolves every relative import in web/src that escapes web/.
"""
import re
import sys
from pathlib import Path

root = Path(__file__).resolve().parent.parent
script = (root / "scripts" / "release-flatpak.sh").read_text()

match = re.search(r"-cf - (.+?) \|", script)
if not match:
    sys.exit("could not find the tar member list in scripts/release-flatpak.sh")
members = match.group(1).split()


def covered(path: str) -> bool:
    return any(path == m or path.startswith(m + "/") for m in members)


imports = re.compile(r"""(?:from|import)\s+['"](\.\./[^'"]+)['"]""")
failures = []
checked = 0
for source in sorted((root / "web" / "src").rglob("*")):
    if not source.is_file() or source.suffix not in {".svelte", ".ts", ".js"}:
        continue
    for line in source.read_text().splitlines():
        found = imports.search(line)
        if not found:
            continue
        target = found.group(1).split("?")[0]
        resolved = (source.parent / target).resolve()
        if resolved.is_relative_to(root / "web"):
            continue
        checked += 1
        if not resolved.is_relative_to(root):
            failures.append(f"{source.relative_to(root)}: {target} leaves the repository")
            continue
        relative = resolved.relative_to(root).as_posix()
        if not resolved.exists():
            failures.append(f"{source.relative_to(root)}: {target} does not exist")
        elif not covered(relative):
            failures.append(
                f"{source.relative_to(root)}: {target} -> {relative} is outside the staged members"
            )

for failure in failures:
    print(f"FAIL {failure}")
if failures:
    sys.exit(1)
if not checked:
    sys.exit("no external web imports checked")
print(f"PASS: all {checked} escaping web/ imports resolve inside the staged members")
