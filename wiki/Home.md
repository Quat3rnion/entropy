# Entropy project wiki

Entropy is a self-hosted system for development and system administration work. The controller assigns work from a kanban board and records runs, tool results, and review evidence.

Use this wiki to install Entropy, set up a project, run a card, and review its result. Start with [Getting Started](Getting-Started). Read [Install](Install) for the release package choices.

![Entropy web panel showing the board columns and cards.](https://raw.githubusercontent.com/Quat3rnion/entropy/main/docs/images/board.png)

## Important for v0.1.0

The v0.1.0 release is a pre-release for evaluation. Keep a backup of existing state. The M8.4 release gate remains open. Some release checks have not run, and some workflows still need qualification.

Treat `not_run` as missing evidence, not as a pass. The controller does not replay an effect when it cannot confirm that effect's result. Review [Known Gaps](Known-Gaps) before you rely on publication or recovery.

## Guides

- Start with [Getting Started](Getting-Started).
- Read [Cards and the Board](Concepts-Cards-and-the-Board), [Controller and Trust](Concepts-Controller-and-Trust), [Tool Call Policy](Concepts-Tool-Call-Policy), [Card Run Lifecycle](Concepts-Card-Run-Lifecycle), [Memory](Concepts-Memory), and [Context Options](Concepts-Context-Options).
- Install and configure: [Install](Install), [Set Up a Provider](Set-Up-a-Provider), and [Set Up a Project and Forge](Set-Up-a-Project-and-Forge).
- Run and review work: [Run a Card](Run-a-Card), [Review and Publish](Review-and-Publish), and [Hosts and Runbooks](Hosts-and-Runbooks).
- Manage extensions, clients, and recovery: [Plugins, Skills, and MCP](Plugins-Skills-and-MCP), [Desktop and Android](Desktop-and-Android), [Backup, Restore, and Upgrade](Backup-Restore-and-Upgrade), and [Verify a Release](Verify-a-Release).
- Read the [Configuration Reference](Configuration-Reference) for environment variables, Control Center settings, and profile fields.
- Use [Troubleshooting](Troubleshooting) and [FAQ](FAQ) for common questions and checks.

The developer reference remains in the repository's `docs/` directory. This wiki summarizes those documents and links to them for detail.
