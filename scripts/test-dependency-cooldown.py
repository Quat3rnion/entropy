#!/usr/bin/env python3
"""Offline tests for the release-age gate."""

import io
import json
import unittest
from contextlib import redirect_stdout
from datetime import datetime, timezone
from unittest.mock import Mock

from dependency_cooldown import check_versions, security_fixes


class CooldownTest(unittest.TestCase):
    def test_registry_dates_are_compared_to_the_introduction_date(self):
        too_new = ("npm", "@test/new", "1.0.0")
        old_enough = ("cargo", "old", "2.0.0")
        baseline = ("npm", "grandfathered", "3.0.0")
        responses = {
            "https://registry.npmjs.org/@test%2Fnew": {"time": {"1.0.0": "2026-01-04T00:00:01Z"}},
            "https://crates.io/api/v1/crates/old/2.0.0": {"version": {"created_at": "2026-01-04T00:00:00Z", "yanked": False}},
        }
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(responses[request.full_url]).encode()))
        introduced = datetime(2026, 1, 11, tzinfo=timezone.utc)
        failures = check_versions({p: introduced for p in (too_new, old_enough, baseline)}, {baseline}, open_url)
        self.assertEqual(len(failures), 1)
        self.assertIn("@test/new@1.0.0", failures[0])
        self.assertIn("2026-01-11T00:00:01", failures[0])
        self.assertEqual(open_url.call_count, 2)

    def test_bootstrap_waiver_expires_and_cannot_cover_another_version(self):
        allowed = ("npm", "tar", "8.0.2")
        unlisted = ("npm", "tar", "8.0.3")
        introduced = datetime.fromisoformat("2026-12-05T03:12:00Z")
        expires = datetime.fromisoformat("2026-12-05T06:01:26.107Z")
        response = {"time": {"8.0.2": "2026-11-28T06:01:26.107Z", "8.0.3": "2026-11-28T06:01:26.107Z"}}
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(response).encode()))
        for now in (introduced, expires):
            with self.subTest(now=now):
                output = io.StringIO()
                with redirect_stdout(output):
                    failures = check_versions({allowed: introduced, unlisted: introduced}, set(), open_url, now=now)
                self.assertEqual(len(failures), 1)
                self.assertIn("tar@8.0.3", failures[0])
                self.assertEqual("one-time SDK lock waiver" in output.getvalue(), now < expires)
        self.assertEqual(len(check_versions({allowed: datetime.fromisoformat("2026-12-05T03:00:00Z")},
                                            set(), open_url, now=expires)), 1)

    def test_release_waiver_covers_exact_serde_versions_and_rejects_others(self):
        serde = ("cargo", "serde", "1.0.230")
        core = ("cargo", "serde_core", "1.0.230")
        derive = ("cargo", "serde_derive", "1.0.230")
        wrong_version = ("cargo", "serde", "1.0.231")
        unrelated = ("cargo", "unrelated", "1.0.0")
        introduced = datetime(2026, 12, 12, 12, tzinfo=timezone.utc)
        responses = {
            f"https://crates.io/api/v1/crates/{name}/{version}": {
                "version": {"created_at": "2026-12-08T22:29:31Z", "yanked": False}}
            for _, name, version in (serde, core, derive, wrong_version, unrelated)
        }
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(responses[request.full_url]).encode()))
        packages = dict.fromkeys((serde, core, derive, wrong_version, unrelated), introduced)
        output = io.StringIO()
        with redirect_stdout(output):
            failures = check_versions(packages, set(), open_url)
        reported = "\n".join(failures)
        self.assertEqual(len(failures), 2)
        self.assertIn("serde@1.0.231", reported)
        self.assertIn("unrelated@1.0.0", reported)
        for _, name, version in (serde, core, derive):
            self.assertNotIn(f"{name}@{version}", reported)
        self.assertEqual(output.getvalue().count("release waiver"), 3)

    def test_release_waiver_is_bounded_to_the_release_introductions(self):
        core = ("cargo", "serde_core", "1.0.230")
        introduced = datetime(2026, 12, 16, tzinfo=timezone.utc)
        response = {"version": {"created_at": "2026-12-14T00:00:00Z", "yanked": False}}
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(response).encode()))
        failures = check_versions({core: introduced}, set(), open_url)
        self.assertEqual(len(failures), 1)
        self.assertIn("serde_core@1.0.230", failures[0])

    def test_email_encoding_waiver_only_covers_the_existing_lock_introduction(self):
        package = ("cargo", "email-encoding", "0.4.4")
        response = {"version": {"created_at": "2026-12-09T13:54:25Z", "yanked": False}}
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(response).encode()))
        for day, expected in [(10, 1), (11, 0), (12, 1)]:
            introduced = datetime(2026, 12, day, tzinfo=timezone.utc)
            self.assertEqual(len(check_versions({package: introduced}, set(), open_url)), expected)

    def test_release_waiver_does_not_bypass_the_yank_policy(self):
        serde = ("cargo", "serde", "1.0.230")
        introduced = datetime(2026, 12, 12, 12, tzinfo=timezone.utc)
        response = {"version": {"created_at": "2026-12-08T22:29:31Z", "yanked": True}}
        open_url = Mock(side_effect=lambda request, **_: io.BytesIO(json.dumps(response).encode()))
        failures = check_versions({serde: introduced}, set(), open_url)
        self.assertEqual(len(failures), 1)
        self.assertIn("is yanked", failures[0])

    def test_patch_requires_cargo_deny_evidence_and_same_release_provenance(self):
        patch = ("cargo", "engine", "2.0.1")
        companion = ("cargo", "engine-core", "2.0.1")
        unrelated = ("cargo", "external", "2.0.1")
        introduced = datetime(2026, 1, 11, tzinfo=timezone.utc)
        advisory = "RUSTSEC-2026-0001"
        rule = {"crate": "engine", "previous": "2.0.0", "version": "2.0.1",
                "advisories": [advisory], "reason": "Fix a vulnerability.", "expiry": "2026-01-18"}
        vulnerable = {("engine", "2.0.0", advisory)}
        release = {"provider": "github", "repository": "example/engine", "sha": "abc"}
        provenance = {patch: release, companion: release, unrelated: {**release, "sha": "def"}}
        versions = dict.fromkeys(provenance, introduced)
        self.assertEqual(security_fixes(versions, [rule], vulnerable, set(), provenance.get),
                         {patch, companion})
        self.assertEqual(security_fixes(versions, [rule], vulnerable, vulnerable, provenance.get), set())
        self.assertEqual(security_fixes(versions, [rule], set(), set(), provenance.get), set())
        self.assertEqual(security_fixes(versions, [{**rule, "expiry": "2026-01-10"}],
                                        vulnerable, set(), provenance.get), set())


if __name__ == "__main__":
    unittest.main()
