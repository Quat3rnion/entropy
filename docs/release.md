# Release Entropy on GitHub

The GitLab repository remains `origin`. `Quat3rnion/entropy` is the GitHub
mirror. The commands below send `main` and the release tag to GitHub.
They do not send work branches or stash refs. Only the operator can
approve the first mirror push, create signing keys, and make the
repository and container package public.
Stop if a command fails or a result does not agree with the expected result.

## 1. Check the candidate

1. Merge the event-log memory and lane F changes. Check that the
   repository does not track `target/` or `web/node_modules/`.
   Build the panel from source. Keep `target/entropy-web/` out of Git. Review
   [the redacted history scan](evidence/R1-secret-scan.md) and rescan the
   final refs before the mirror push. Stop for a real credential; do not
   push or rewrite history without an operator decision.
2. From the clean main checkout, run these checks on a local host. Set
   `ENTROPY_BIN` to the controller binary built from this commit. Use
   `build-gate.sh quiet` on a shared host. See [AGENTS.md](../AGENTS.md)
   for the service and scratch requirements.

   ```sh
   cargo fmt --all -- --check
   python3 scripts/test-rust-offline-pricing.py cargo test --workspace --locked --no-fail-fast
   npm --prefix web ci
   npm --prefix web test
   npm --prefix web run build
   bash scripts/third-party-notices.sh --check
   WITH_WRITES=1 bash web/test/browser/scratch.sh
   actionlint
   bash scripts/test-github-workflows.sh
   bash scripts/check-github-workflows.sh
   ```

   Expected: Rust and web checks pass, and the pricing tripwire reports
   zero unexpected requests. Run all 72 browser suites locally and
   record failures and skips. Keep M8.4 open. GitHub CI does not run
   browser suites and is not a substitute for the local release gate.
   CI also omits Clippy: `cargo clippy --workspace --locked -- -D warnings`
   fails on existing harness lints, including an unused argument and a
   redundant closure.
   The notice check needs `jq`, cargo-about 0.9.3, and `cargo fetch --locked`
   before its first run on a clean host.
   The workflow checks need Python 3 and PyYAML.

## 2. Create the signing keys

1. Use a private shell on the operator's host. Use a secure directory
   outside the repository. Stop if it already contains keys. Do not
   share either private key or either password.

   ```sh
   umask 077
   export RELEASE_KEYS="$HOME/entropy-release-keys"
   mkdir -m 700 "$RELEASE_KEYS"
   minisign -G -p "$RELEASE_KEYS/entropy-release.pub" -s "$RELEASE_KEYS/entropy-release.key"
   keytool -genkeypair -keystore "$RELEASE_KEYS/entropy-release.jks" \
     -storetype JKS -alias entropy-release -keyalg RSA -keysize 3072 -validity 10000
   ```

   Expected: minisign writes a public key and an encrypted secret key.
   `keytool` writes the Android signing keystore. The operator chooses
   strong passwords and supplies the certificate details at the prompts.
   Store the keys and passwords in the operator's protected backup.
   Keep the Android key for in-place upgrades. Give users the minisign
   public key through a trusted channel.

2. Set the Actions secrets while the repository is private. Use the
   prompts for passwords. For the alias prompt, enter `entropy-release`.
   Use the same key password as the store password here only if you used
   that choice at the `keytool` prompt.

   ```sh
   export REPO=Quat3rnion/entropy
   gh secret set MINISIGN_SECRET_KEY --repo "$REPO" < "$RELEASE_KEYS/entropy-release.key"
   gh secret set MINISIGN_PASSWORD --repo "$REPO"
   base64 -w 0 "$RELEASE_KEYS/entropy-release.jks" |
     gh secret set ANDROID_KEYSTORE_B64 --repo "$REPO"
   gh secret set ANDROID_KEYSTORE_PASSWORD --repo "$REPO"
   gh secret set ANDROID_KEY_ALIAS --repo "$REPO"
   gh secret set ANDROID_KEY_PASSWORD --repo "$REPO"
   gh secret list --repo "$REPO"
   ```

   Expected: the list shows six names and no values. Do not set a
   separate registry token for the workflow. The image jobs use
   `GITHUB_TOKEN` for the registry.

3. Check the operator's SSH signing key. Register its public key in
   GitHub as a signing key. It must match the key in
   [`.github/allowed_signers`](../.github/allowed_signers). Use it to
   sign new merge commits to `main` and public release tags. Do not
   rewrite the earlier history.

## 3. Rehearse the final commit in private

1. Get operator approval for the mirror push. Check that `.gitignore`
   and repository hygiene changes are in the reviewed `main` commit.
   Check that the notes for this tag are in `docs/release-notes/`.
   Check that the signing workflow and allowed signers file are in the
   candidate. The private run does not sign the image or make build
   provenance attestations. It still signs the checksums and APK.

   ```sh
   export MIRROR=git@github.com:Quat3rnion/entropy.git
   export TAG=v0.1.0
   test -z "$(git status --porcelain)" &&
     test "$(git branch --show-current)" = main &&
     test -s "docs/release-notes/$TAG.md" &&
     git push "$MIRROR" refs/heads/main:refs/heads/main
   ```

   Expected: GitHub `main` points to the candidate. Check the CI run
   for that commit. Do not force-push if Git reports a conflict.

2. After the branch run passes, check that any earlier rehearsal has
   finished. Save its check results. If an earlier rehearsal used this
   tag, delete its GitHub pre-release, its remote tag, and its local tag
   with operator approval. Do not do this for a public release.

   ```sh
   gh release delete "$TAG" --repo "$REPO" --yes
   git push "$MIRROR" ":refs/tags/$TAG"
   git tag -d "$TAG"
   ```

   Expected: the earlier pre-release and tags no longer exist. If there
   was no pre-release or local tag, omit its delete command.

3. Create and push the unsigned annotated tag on the final candidate.

   ```sh
   git tag --no-sign -a "$TAG" -m "Entropy $TAG" main &&
     git push "$MIRROR" "refs/tags/$TAG:refs/tags/$TAG"
   gh run list --repo "$REPO" --workflow release.yml --event push --branch "$TAG" \
     --commit "$(git rev-parse "$TAG^{commit}")" --limit 5
   ```

   Expected: GitHub lists a Release run for the tag. If no run appears,
   check the tag in GitHub and confirm that Actions is enabled. Copy the
   run ID from the matching row; do not select a different tag's run.

4. Use the ID to watch the run. Replace `RELEASE_RUN_ID` with the number.

   ```sh
   gh run watch RELEASE_RUN_ID --repo "$REPO" --exit-status
   gh release view "$TAG" --repo "$REPO" --json isPrerelease,assets
   ```

   Expected: the build and publish jobs pass. The image signing job
   and provenance steps are skipped. The release has `isPrerelease: true`,
   four packages, `entropy-android-git-source.tar.gz`, `SHA256SUMS`, and
   `SHA256SUMS.minisig`. The notes list the APK certificate fingerprint
   and the full image digest. The notes report that tag verification,
   the image signature, and provenance are absent.

## 4. Verify the rehearsal

1. Download the assets into a new test directory. Use your local copy
   of the minisign public key.

   ```sh
   mkdir "$HOME/entropy-verify-$TAG" &&
     cd "$HOME/entropy-verify-$TAG" &&
     gh release download "$TAG" --repo "$REPO" &&
     minisign -Vm SHA256SUMS -p "$RELEASE_KEYS/entropy-release.pub" &&
     sha256sum -c SHA256SUMS
   ```

   Expected: signature verified and five `OK` results. The fifth result
   is for the Android Git source archive.
2. Read the certificate fingerprint from the operator's keystore. Enter
   the keystore password at the prompt. Do not put it in the command.

   ```sh
   keytool -list -v -keystore "$RELEASE_KEYS/entropy-release.jks" -alias entropy-release
   ```

   Expected: the `SHA256` fingerprint matches the APK verifier output
   and the value in the GitHub release notes. Ignore letter case and
   colons in this comparison. Record the fingerprint on the release card.

3. Use [INSTALL.md](../INSTALL.md) to check the APK signature and install
   each distribution format. For the private run, use the full image
   digest from the notes. Record that it has no Cosign signature or build
   provenance. Use spare hosts or disposable instances. Check health,
   first sign-in, and the documented local and remote modes. Record the
   results on the release card. Do not make a resource public if a
   required rehearsal check fails or has no result.

## 5. Make the mirror public

1. Only the operator can approve and run this procedure. Check the final
   release card and history scan. In the main checkout, record the exact
   rehearsed commit. Compare it with the successful private Release run.
   Check that the commit has the release workflow and belongs to GitHub
   `main`. Save the rehearsal notes and evidence before you remove the
   private pre-release and its tag.

   ```sh
   REHEARSED_COMMIT="$(git rev-parse "refs/tags/$TAG^{commit}")"
   git fetch "$MIRROR" refs/heads/main
   git merge-base --is-ancestor "$REHEARSED_COMMIT" FETCH_HEAD
   gh release delete "$TAG" --repo "$REPO" --yes
   git push "$MIRROR" ":refs/tags/$TAG"
   git tag -d "$TAG"
   ```

   Expected: the rehearsal tag is gone locally and on GitHub. No private
   pre-release remains. Keep `REHEARSED_COMMIT` for step 5.

2. Make the repository public. Then add the rulesets in step 3 at once.
   The GitHub free plan does not enable these rulesets in a private
   repository.

   ```sh
   gh repo edit "$REPO" --visibility public --accept-visibility-change-consequences
   gh api "repos/$REPO" --jq .visibility
   ```

   Expected: `public`. The GHCR package is still private.

3. Protect `main` from force pushes and deletion. Require verified
   signatures on new commits. Add two rulesets for `v*` tags: one allows
   only the operator to create tags, and the other prevents tag updates
   and deletion, with no bypass. Run these commands once.

   ```sh
   gh api --method POST "repos/$REPO/rulesets" --input - <<'JSON'
   {
     "name": "Protect main",
     "target": "branch",
     "enforcement": "active",
     "conditions": {"ref_name": {"include": ["refs/heads/main"], "exclude": []}},
     "rules": [{"type": "non_fast_forward"}, {"type": "deletion"}, {"type": "required_signatures"}]
   }
   JSON

   gh api --method POST "repos/$REPO/rulesets" --input - <<'JSON'
   {
     "name": "Release tag creation",
     "target": "tag",
     "enforcement": "active",
     "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
     "bypass_actors": [{"actor_type": "User", "actor_id": 81202811, "bypass_mode": "always"}],
     "rules": [{"type": "creation"}]
   }
   JSON

   gh api --method POST "repos/$REPO/rulesets" --input - <<'JSON'
   {
     "name": "Release tag immutability",
     "target": "tag",
     "enforcement": "active",
     "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
     "rules": [{"type": "update"}, {"type": "deletion"}]
   }
   JSON

   gh api "repos/$REPO/rulesets" --jq '.[] | {name, target, enforcement}'
   ```

   Expected: three active rulesets. In **Settings > Rules > Rulesets**,
   check that only `Quat3rnion` (user ID `81202811`) can bypass the tag
   creation rule. Check that the branch and tag immutability rulesets
   have no bypass. Stop if any rule is missing or incorrect.

4. Enable private vulnerability reporting.

   ```sh
   gh api --method PUT "repos/$REPO/private-vulnerability-reporting" --silent
   gh api "repos/$REPO/private-vulnerability-reporting" --jq .enabled
   ```

   Expected: the last command prints `true`.

5. Make sure `REHEARSED_COMMIT` is the verified commit from step 1.
   Create the SSH-signed tag on that exact commit and verify it before
   you push. Use the allowlist from `main`. The script does not create
   a release from an unsigned tag on a public repository.

   ```sh
   git -c gpg.format=ssh tag -s "$TAG" -m "Entropy $TAG" "${REHEARSED_COMMIT:?}" &&
     git -c gpg.ssh.allowedSignersFile=.github/allowed_signers verify-tag "refs/tags/$TAG" &&
     git push "$MIRROR" "refs/tags/$TAG:refs/tags/$TAG"
   gh run list --repo "$REPO" --workflow release.yml --event push --branch "$TAG" \
     --commit "$REHEARSED_COMMIT" --limit 5
   ```

   Expected: Git reports a good SSH signature for `quaternion@lumina.software`.
   GitHub lists a new Release run after the visibility change.

6. Watch the new public Release run. Use its ID, not the private run ID.

   ```sh
   gh run watch PUBLIC_RUN_ID --repo "$REPO" --exit-status
   gh release view "$TAG" --repo "$REPO" --json isPrerelease,assets,body
   ```

   Expected: the public build and publish jobs pass. The release remains
   a pre-release. The notes and run summary report a verified SSH tag
   signature, signed checksums, a verified APK signature, a Cosign image
   signature, and build provenance for all files and the image digest.

7. In GitHub, open **Packages**, select the `entropy` container package,
   then use **Package settings** to change its visibility to **Public**.
   Repository visibility does not control the package's visibility.
   Confirm the change only after the operator approves it. Expected:
   the package page shows **Public**.

8. Verify the signed tag from a fresh clone as in [INSTALL.md](../INSTALL.md).
   Repeat the checksum and APK checks in section 4 with a new download
   directory. Then verify provenance for every attached file:

   ```sh
   (
     for file in entropy-linux-x86_64.tar.gz entropy-x86_64.AppImage \
       entropy-linux-x86_64.flatpak entropy-android.apk entropy-android-git-source.tar.gz \
       SHA256SUMS SHA256SUMS.minisig; do
       gh attestation verify "$file" --repo "$REPO" \
         --signer-workflow "$REPO/.github/workflows/release.yml" \
         --source-ref "refs/tags/$TAG" --source-digest "$REHEARSED_COMMIT" || exit 1
     done
   )
   ```

   Expected: seven checks pass. Stop if a check fails.

9. With no GHCR credentials, verify the image with Cosign and
   `gh attestation verify` as in [INSTALL.md](../INSTALL.md). Compare
   the verified image digest with the value in the release notes.
   Check the registry copy of the attestation too.

   ```sh
   gh attestation verify "oci://$ENTROPY_IMAGE" --repo "$REPO" \
     --signer-workflow "$REPO/.github/workflows/release.yml" \
     --source-ref "refs/tags/$TAG" --source-digest "$REHEARSED_COMMIT" \
     --bundle-from-oci
   ```

   Expected: the digest matches, and the repository and registry
   attestations both pass. In a signed-out browser, check that the
   release page and its assets are available. Check the reporting link
   in [SECURITY.md](../SECURITY.md). GitHub can require sign-in to file
   a private report. Record the results on the release card.

## Set up the GitHub wiki

1. In the GitHub mirror, open **Settings > General > Features** and enable
   **Wikis**.
2. Open the **Wiki** tab and save the first page as **Home**. GitHub creates
   the wiki Git repository only after you save that page.
3. On `main`, run **Publish wiki** from the **Actions** tab. Check that the
   wiki shows the `Home` page from `wiki/Home.md`.

After setup, edit pages in `wiki/`. A push to `main` that changes `wiki/`
publishes the pages. The wiki commit message records the source commit SHA.
The workflow leaves other pages in place. To retire a page, remove its source
file and list its exact Markdown filename in `wiki/.retired`, one filename
per line. Do not edit the generated wiki pages on GitHub.

## Repair an image signature or attestation

Use this procedure only for a public release that has a valid SSH tag
and a published pre-release. Get operator approval before you run it.
Do not delete or move the tag.

```sh
gh workflow run release.yml --repo "$REPO" --ref "$TAG" -f sign_only=true
gh run list --repo "$REPO" --workflow release.yml --event workflow_dispatch \
  --branch "$TAG" --limit 5
```

Expected: GitHub lists a Release run for the tag. Watch its ID. The
workflow checks that the registry tag digest matches the release notes.
It signs and attests only that image digest. It does not build the image
again or replace the attached files or their attestations. After a
successful run, the notes report the new image signature and attestation.
Repeat the image checks in section 5, step 9.
