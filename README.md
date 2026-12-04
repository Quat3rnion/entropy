# Entropy

Entropy is a self-hosted system for running agents on software development
and system administration tasks. The controller schedules work from a
kanban board and records run attempts, tool results, and review evidence.
Use the web panel or CLI to manage work. You can configure model providers,
set project limits, and review a patch before publication.

## Install

The v0.1.0 pre-release has five distribution formats:

- Container image for a Linux controller: `ghcr.io/quat3rnion/entropy`.
- AppImage for a Linux desktop.
- Flatpak bundle for a Linux desktop.
- Linux tarball with the controller, CLI, web panel, and install scripts.
- Android APK for a local controller or a connection to a remote controller.

See [INSTALL.md](INSTALL.md) for verification, installation, and first sign-in.
The [release notes](docs/release-notes/v0.1.0.md) list the limits of this
pre-release. In particular, the [M8.4 release gate](docs/evidence/M8.4-release.md)
is still open: a live Discord bot has not driven the two-agent feature on the
installed candidate.

## Documentation

- [Product scope](docs/product-scope.md) and [milestones](docs/plan.md)
- [Kanban workflow](docs/kanban-workflow.md) and [controller settings](docs/settings.md)
- [Model providers](docs/providers.md) and [agents and models](docs/agents-and-models.md)
- [HTTP API](docs/api-reference.md) and [plugin API](docs/plugin-api.md)

Entropy uses the [Apache License 2.0](LICENSE). Follow the
[security reporting instructions](SECURITY.md) to report a vulnerability.
See [Third-party notices](THIRD_PARTY_NOTICES.md) for the release dependencies.
