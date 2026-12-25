# ![Entropy](branding/entropy-banner.png)

Entropy is a self-hosted system for running agents on software development
and system administration tasks. The controller schedules work from a
kanban board and records run attempts, tool results, and review evidence.
Use the web panel or CLI to manage work. You can configure model providers,
set project limits, and review a patch before publication.

## Screenshots

![Entropy web panel with the kanban board of a demo project. Columns show cards in the triage, draft, ready, running and blocked states.](docs/images/board.png)

The kanban board. Each column is a project section for one card status.

| Screenshot | Caption |
| --- | --- |
| [![Card inspector with the Checks tab open. Two required checks show the not_run status.](docs/images/card-checks.png)](docs/images/card-checks.png) | Card evidence: a required check that has no record shows `not_run`, not passed. |
| [![Card inspector with the Activity tab open. The list shows the created, ready, blocked and commented events of a card.](docs/images/card-history.png)](docs/images/card-history.png) | Card history: every state change and comment is an event in the card log. |
| [![Chat view. The orchestrator calls the board_create_card tool and adds a draft card with the proposal label.](docs/images/orchestrator-chat.png)](docs/images/orchestrator-chat.png) | Orchestrator chat in plan mode creates a proposal card. A local fixture model gives the reply. |
| [![Control Center with the Agents page open. The page shows the orchestrator model route and two global agents.](docs/images/agents.png)](docs/images/agents.png) | Agent settings: model routes, global agents, and their tool allowlists. |
| [![Kanban board on a phone screen. The Triage column is open and the next column shows at the edge.](docs/images/mobile-board.png)](docs/images/mobile-board.png) | The board on a phone. Scroll sideways to see the next column. |

The screenshots come from a scratch controller with demo data. A local
fixture model gives the chat reply; no hosted model produced it.

## Install

Entropy pre-releases have five distribution formats:

- Container image for a Linux controller: `ghcr.io/quat3rnion/entropy`.
- AppImage for a Linux desktop.
- Flatpak bundle for a Linux desktop.
- Linux tarball with the controller, CLI, web panel, and install scripts.
- Android APK for a local controller or a connection to a remote controller.

See [INSTALL.md](INSTALL.md) for verification, installation, and first sign-in.
The [v0.3.0 release notes](docs/release-notes/v0.3.0.md) list the limits of this
pre-release. In particular, the [M8.4 release gate](docs/evidence/M8.4-release.md)
is still open: a live Discord bot has not driven the two-agent feature on the
installed candidate.

## Documentation

- [User and operator wiki](https://github.com/Quat3rnion/entropy/wiki)
- [Product scope](docs/product-scope.md) and [milestones](docs/plan.md)
- [Kanban workflow](docs/kanban-workflow.md) and [controller settings](docs/settings.md)
- [Model providers](docs/providers.md) and [agents and models](docs/agents-and-models.md)
- [HTTP API](docs/api-reference.md) and [plugin API](docs/plugin-api.md)
- [Agent skills for setup, operation, and development](docs/skills-and-mcp.md#entropy-task-skills)

Entropy uses the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE):
Copyright 2026 Quaternion.

Read [CONTRIBUTING.md](CONTRIBUTING.md) before you send a change. Follow the
[security reporting instructions](SECURITY.md) to report a vulnerability.
See [Third-party notices](THIRD_PARTY_NOTICES.md) for the release dependencies.
