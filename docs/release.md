# Release Entropy on GitHub

The GitLab repository remains `origin`. `Quat3rnion/entropy` is the GitHub
mirror. The commands below send `main` and the release tag to GitHub.
They do not send work branches or stash refs. Only the operator can
approve the first mirror push, create signing keys, and make the
repository and container package public.

## 1. Check the candidate

1. Merge the event-log memory and lane F changes. Check that the
   repository does not track `target/` or `web/node_modules/`.
   Check that `web/dist/` is tracked. Review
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
   separate registry token for the workflow. The image job uses its
   own `GITHUB_TOKEN` and requests a GitHub OIDC token for Cosign.

## 3. Push and tag the private mirror

1. Get operator approval for the mirror push. Check that `.gitignore`
   and repository hygiene changes are in the reviewed `main` commit.
   Check that the notes for this tag are in `docs/release-notes/`.
   The private run does not sign the image or contact the public Sigstore
   signing service. It still signs the checksums and APK.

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

2. After the branch run passes, create and send the annotated tag.

   ```sh
   git tag -a "$TAG" -m "Entropy $TAG" main &&
     git push "$MIRROR" "refs/tags/$TAG:refs/tags/$TAG"
   gh run list --repo "$REPO" --workflow release.yml --event push \
     --commit "$(git rev-parse "$TAG^{commit}")" --limit 5
   ```

   Expected: GitHub lists a Release run for the tag. If no run appears,
   check the tag in GitHub and confirm that Actions is enabled. Copy the
   run ID from the matching row; do not select a different tag's run.

3. Use the ID to watch the run. Replace `RELEASE_RUN_ID` with the number.

   ```sh
   gh run watch RELEASE_RUN_ID --repo "$REPO" --exit-status
   gh release view "$TAG" --repo "$REPO" --json isPrerelease,assets
   ```

   Expected: all jobs pass. The release has `isPrerelease: true`, four
   packages, `entropy-android-git-source.tar.gz`, `SHA256SUMS`, and
   `SHA256SUMS.minisig`. The image is in GHCR,
   not among the attached files. The notes list its full digest and say
   `Container image signature: unsigned (private rehearsal).`

## 4. Verify the published artifacts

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
2. Use [INSTALL.md](../INSTALL.md) to check the APK certificate and
   install each of the five artifacts. For the private run, pull the
   full image digest from the release notes and record that it was
   not signed. Cosign verification applies after the repository is
   public and the maintainer signs that digest. Compare the APK signer
   fingerprint with the operator's keystore. Use spare hosts or disposable
   instances. Check health, first sign-in, and the documented local and
   remote modes. Record the results on the release card. Do not make any
   resource public if a required rehearsal check fails or has no result.

## 5. Make the mirror public

1. Only the operator can approve and run this step. Check the final
   release card and the history scan. Keep the GitHub release marked
   as a pre-release.

   ```sh
   gh repo edit "$REPO" --visibility public --accept-visibility-change-consequences
   gh api --method PUT "repos/$REPO/private-vulnerability-reporting" --silent
   gh api "repos/$REPO/private-vulnerability-reporting" --jq .enabled
   ```

   Expected: the repository is public and the last command prints `true`.
2. Sign the private rehearsal image after the repository becomes public.
   The operator must approve recording the digest and workflow identity
   in the public Sigstore log. Do not delete or move the tag.

   ```sh
   gh workflow run release.yml --repo "$REPO" --ref "$TAG" -f sign_only=true
   gh run list --repo "$REPO" --workflow release.yml --event workflow_dispatch --limit 5
   ```

   Expected: a Release run for the tag. Watch its ID as in step 3 above.
   The workflow compares the tag's registry digest with the release notes.
   It signs only if they match. It does not build or replace assets.
   Expected after a pass: `Container image signature: signed with Cosign.`
   Verify the signature with the command in [INSTALL.md](../INSTALL.md).

3. In GitHub, open **Packages**, select the `entropy` container package,
   then use **Package settings** to change its visibility to **Public**.
   Repository visibility does not control the package's visibility.
   Confirm the change only after the operator approves it.
4. In a signed-out session, check the release page and the private
   reporting link in [SECURITY.md](../SECURITY.md). From a Docker client
   with no GHCR credentials, verify the image with Cosign as in
   [INSTALL.md](../INSTALL.md). Expected: the asset downloads and image
   signature are accessible without package credentials. GitHub may
   require users to sign in to file a private report.
