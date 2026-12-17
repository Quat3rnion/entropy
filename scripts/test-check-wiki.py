#!/usr/bin/env python3
"""Test the wiki check against a fixture and the real source catalogues."""

import os
from pathlib import Path
from subprocess import run
import sys
from tempfile import TemporaryDirectory
import unittest


ROOT = Path(__file__).resolve().parents[1]
BAD_PAGE = """\
# Invalid references

Set `ENTROPY_WIKI_FIXTURE_TYPO=1`.
Open `/api/wiki-fixture/missing`.
Use the tool `board_fixture_missing`.
See [Missing page](Missing-Page).
"""


class CheckWikiTest(unittest.TestCase):
    def check(self, text):
        with TemporaryDirectory(dir=os.environ.get("TMPDIR", "/arboretum")) as directory:
            (Path(directory) / "Home.md").write_text(text, encoding="utf-8")
            return run(
                [sys.executable, ROOT / "scripts/check-wiki.py", directory],
                capture_output=True, text=True,
            )

    def test_fixture_reports_all_four_errors(self):
        result = self.check(BAD_PAGE)
        self.assertEqual(result.returncode, 1, result.stderr)
        lines = result.stderr.splitlines()
        self.assertEqual(len(lines), 4, result.stderr)
        for line, expected in zip(lines, [
            "Home.md:3: unknown environment variable `ENTROPY_WIKI_FIXTURE_TYPO`",
            "Home.md:4: unknown API route `/api/wiki-fixture/missing`",
            "Home.md:5: unknown identifier `board_fixture_missing`",
            "Home.md:6: missing wiki page `Missing-Page`",
        ]):
            self.assertIn(expected, line)

    def test_real_identifiers_and_links_pass(self):
        result = self.check("""\
# Valid references

Set `ENTROPY_ACP_PROFILE=general` or `ENTROPY_BWRAP` when applicable.
Open `/api/cards/{id}/attempts` or `/api/cards/example/attempts`.
Use `board_create_card`, `context_view`, `ready`, `not_run`, `ask`, `deny`,
or the profile field `turn_meter`. See `scripts/backup.sh`.
See [[Home]], [Home](Home#valid-references), and [Install](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md).
![Board](https://raw.githubusercontent.com/Quat3rnion/entropy/main/docs/images/board.png)
""")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_panel_routes_include_streams_but_not_native_launch_controls(self):
        result = self.check("Open `/api/chat/stream` and `/api/phone/status`.")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(len(result.stderr.splitlines()), 1, result.stderr)
        self.assertIn("Home.md:1: unknown API route `/api/phone/status`", result.stderr)

    def test_missing_files_and_other_identifiers_fail(self):
        result = self.check("""\
See `scripts/missing.sh`, `plan_readdy`, and `turn_metre`.
See [Missing file](https://github.com/Quat3rnion/entropy/blob/main/docs/missing.md).
![Missing image](https://raw.githubusercontent.com/Quat3rnion/entropy/main/docs/images/missing.png)
""")
        self.assertEqual(result.returncode, 1, result.stderr)
        for identifier in (
            "scripts/missing.sh", "plan_readdy", "turn_metre",
            "docs/missing.md", "docs/images/missing.png",
        ):
            self.assertIn(f"`{identifier}`", result.stderr)


if __name__ == "__main__":
    unittest.main()
