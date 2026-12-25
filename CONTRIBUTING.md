# Contribute to Entropy

Do not report a security issue in a public issue or pull request. Use the
steps in [SECURITY.md](SECURITY.md).

## Set up

Use [the source install guide](docs/install.md) to build and run Entropy.
[AGENTS.md](AGENTS.md) gives the workspace layout, the product rules and the
environment requirements. Some paths and commands there apply only to the
maintainer's host.

## Make a change

1. Write a test that fails. Then make the change that makes it pass.
2. Run the checks for the area that you changed. The
   [Commands section of AGENTS.md](AGENTS.md#commands) lists them. It includes
   Rust tests and format, web and client tests, workflow and dependency
   checks, the Android unit tests and the secret scan.
3. For a user document, edit the files in `wiki/` or `docs/`, and run
   `python3 scripts/check-wiki.py` for wiki changes.

[GitHub CI](.github/workflows/ci.yml) does not run the browser suites. Run
them locally for a web change.

## Dependencies

Pin versions and obey the dependency cooldown: a new version must be public
for at least seven days. See
[Adding or bumping a dependency](AGENTS.md#adding-or-bumping-a-dependency).

## Commits and versions

- Write commit messages as
  [Conventional Commits](https://www.conventionalcommits.org/).
- Sign your commits. New commits on the public `main` branch must have a
  verified signature.
- Versions use [Semantic Versioning](https://semver.org/). A pre-release has
  a suffix, for example `v1.2.0-rc.1`. The
  [release procedure](docs/release.md) is for the operator.

## Licence

Entropy uses the [Apache License 2.0](LICENSE). Your contribution is under
the same licence.
