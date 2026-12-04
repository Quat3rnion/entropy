# Report a security issue

Use [GitHub private vulnerability reporting](https://github.com/Quat3rnion/entropy/security/advisories/new)
for this repository. This form is available after the maintainers make the
repository public and enable private reporting. Do not post a vulnerability
or a credential in a public issue.

Add the Entropy version, the distribution format, and the affected component
to your report. Describe the effect and add steps to reproduce it. Remove
credentials and private data from any files that you attach.

## Release signing identities

### Minisign key

The release workflow signs `SHA256SUMS` with this minisign key.
Key ID: `B9355460B493E6AF`.

```text
untrusted comment: minisign public key B9355460B493E6AF
RWSv5pO0YFQ1uT0PwuXWmrC7kaLy3kFClOpw6bHsWE1F4GQbRWaX6pLh
```

The same key is in `minisign.pub` at the root of the repository.

### SSH tag key

The operator signs public release tags with this SSH key. The principal
is `quaternion@lumina.software`. The allowlist is
[`.github/allowed_signers`](.github/allowed_signers) on the default branch.

```text
ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIO5udhVssIWXrYoEUNTwQMzteiUyb4tCaPcEaSWyBUCN
```

### Android signing certificate

The release workflow signs the APK with the operator's Android release
key. The GitHub release notes list the SHA-256 fingerprint of the
signing certificate. The operator compares it with the certificate in
the keystore before the public release.

### Cosign and build provenance

The GitHub OIDC issuer is `https://token.actions.githubusercontent.com`.
The Cosign signature and GitHub build provenance attestations use the
identity below. Replace `TAG` with the exact release tag.

```text
https://github.com/Quat3rnion/entropy/.github/workflows/release.yml@refs/tags/TAG
```

The private rehearsal has no Cosign signature or build provenance.
