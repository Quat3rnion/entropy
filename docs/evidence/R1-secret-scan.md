# R1: Full-history secret scan

Gitleaks 8.30.1 ran against the main Entropy repository. The scan read
all seven refs then present, including `refs/stash`. The ref values did
not change during the scan. The scan included root diffs and separate
diffs against each merge parent. The report contains only redacted data.
No Git history changed.

```sh
gitleaks git --redact=100 --log-opts='--all --diff-merges=separate --root' \
  --report-format=json --report-path="$SCRATCH/gitleaks-all-merges-redacted.json" \
  /home/quaternion/Projects/Entropy
```

Git listed 335 reachable commits. Gitleaks reported 334 scanned commits
and returned exit code 1 for 22 matches. The stash index commit `db86b5e`
has no added or changed lines. The 22 matches resolve to these 11 source
lines. All are false positives. The repeated matches occur in merge diffs,
including the stash. No credential was found in the matches.

The second scan, after the release prep commits through `ea7c6cf`, found
the same 22 matches across 343 scanned commits. The scan after rebase onto
`a4782de` covered 378 commits and found the same 22 matches. There were
no new findings. Scan the final refs again before the first mirror push.

| Commit | Path and line | Rule | Reason |
| --- | --- | --- | --- |
| `3a3c8f8b99` | `web/test/browser/scratch.sh:24` | `generic-api-key` | The script writes a test value to the scratch file-explorer checkout. |
| `69f808c2ca` | `web/test/browser/suites/management.cjs:211` | `generic-api-key` | A mock transcript contains a test value to check redaction in Source view. |
| `69f808c2ca` | `web/test/management.test.js:9` | `generic-api-key` | The unit test checks that the credential path field rejects a test value. |
| `8d30127d66` | `crates/harness/tests/m36_web_search.rs:227` | `generic-api-key` | The test supplies the name of a missing environment variable, not a provider key. |
| `9b3f30ff76` | `scripts/test-android-local.py:92` | `generic-api-key` | The test creates a temporary user on its own local controller. |
| `9cb35cd730` | `docs/evidence/M5.5-test.txt:7` | `generic-api-key` | The value is the result of `publisher.prepare` in the test. It identifies a candidate, not a credential. |
| `9f995560d0` | `web/test/browser/suites/forge.cjs:83` | `gitlab-pat` | A mock form test checks that the controller settings reject a token-shaped value. |
| `9f995560d0` | `web/test/forge.test.js:19` | `gitlab-pat` | A unit test checks that validation rejects a token-shaped value in a variable-name field. |
| `d3ebf38423` | `crates/harness/tests/m16_fs.rs:16` | `generic-api-key` | The test writes a dummy value into a temporary repository to check file redaction. |
| `ee799ea120` | `web/test/browser/suites/orchestrator.cjs:32` | `generic-api-key` | A mock provider form test checks how it handles a test key. No provider receives the value. |
| `ee799ea120` | `web/test/management.test.js:24` | `generic-api-key` | The unit test checks the request format for an inline key with a dummy value. |
