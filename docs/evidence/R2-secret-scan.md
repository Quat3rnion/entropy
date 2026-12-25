# R2: Secret scan in CI

[`scripts/secret-scan.sh`](../../scripts/secret-scan.sh) runs gitleaks 8.30.1
with `--redact`. It downloads the pinned release and checks its SHA-256 sum.

- [The GitHub workflow](../../.github/workflows/secret-scan.yml) scans the
  outgoing commits of a pull request and the complete history on `main`. It
  has no path filter.
- The GitLab `merge-check` job scans the outgoing commits of a merge request.

The scan also reads the lines that a merge commit wrote itself
(`--diff-merges=remerge`). This adds no finding to the current history.

The script stops if the clone is shallow or git cannot read the range.
gitleaks alone reports success for a range that git cannot read.

## Known matches

[`.gitleaksignore`](../../.gitleaksignore) has 21 exact fingerprints
(commit, path, rule and line). The maintainer examined each match: each is a
test value or prose. [R1](R1-secret-scan.md) lists the older ones. In
`experiments/fleet.rs`, the match is error text. One fingerprint is from a
commit on a local backup branch, so a CI scan does not reach it. There are no
path or rule exceptions. Thus, a new value in the same file fails the scan.

A rebase or a squash gives a commit a new fingerprint.

## Limits

gitleaks does not detect the two Google installed-app credentials in
`crates/harness/src/provider_oauth/spec.rs` and
`crates/harness/src/provider_oauth/antigravity.rs`. They are public values
that Google ships in its own clients. There are no rules for them.

## Local proof

A disposable repository outside the project used random token-shaped values.

| Case | Exit code |
| --- | --- |
| New token in a Markdown file (value redacted in the output) | 1 |
| Same token after its exact fingerprint is in `.gitleaksignore` | 0 |
| Second token in the same file | 1 |
| Token that only a merge commit added | 1 |
| Scanner path does not exist | 127 |
| Scanner download fails | 7 |
| Range that git cannot read | 128 |
| Shallow clone | 2 |
