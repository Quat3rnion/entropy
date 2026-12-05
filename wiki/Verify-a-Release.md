# Verify a Release

Verify a release before you install it. Stop if an identity, signature, checksum, fingerprint, or provenance check fails.

1. Check the release tag against the SSH signing key in `SECURITY.md`. Expected result: Git reports a valid signature for the expected release identity.
2. Download the selected release files into a new directory. Verify `SHA256SUMS` with the trusted minisign public key. Expected result: the signature verifies.
3. Check the checksum entry for each file you plan to install. Expected result: each selected file reports `OK`.
4. For a public release, verify GitHub build provenance for the selected files. For a container image, verify its Cosign signature and provenance for the same digest. Expected result: the source tag and workflow identity match the release.
5. For an Android APK, check the APK signature and compare its certificate fingerprint with the release notes. Expected result: the signature is valid and the fingerprints match.
6. Install only the verified artifact, then check controller health and first sign-in. Expected result: the controller returns a healthy result and the owner can sign in.

Do not use a private rehearsal artifact as a verified public release. Private rehearsals do not include a container signature or build provenance. Record a check as `not_run` if it did not run; do not treat it as passed.

Use the exact commands and expected output in [INSTALL.md](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md). Read [SECURITY.md](https://github.com/Quat3rnion/entropy/blob/main/SECURITY.md) to confirm the public keys. Read the notes for your tag on the [releases page](https://github.com/Quat3rnion/entropy/releases) for its artifact signatures and build provenance.
