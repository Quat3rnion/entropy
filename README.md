# Entropy

Entropy is a self-hosted harness for software development and system
administration. A kanban card is the unit of work. It carries claims, deltas,
verification, review decisions and evidence pinned to a revision.

The Rust workspace implements the controller and API. The Svelte app is an
operator surface over the API. State lives in SQLite files under one state
directory. Entropy does not need an external database service.

## Layout

- `crates/harness` - core library: workspace claims, attribution, board,
  scheduler, dispatch, agent loop, tools, verification, publication, messaging,
  memory, skills, extensions, providers and the controller API.
- `crates/cli` - `entropy` operator CLI.
- `crates/server` - `entropy-server`, the HTTP API service.
- `web/` - Svelte 5 + Vite operator board with a Playwright browser battery.
- `docs/plan.md` - the milestone plan. `docs/product-scope.md` - product scope.
- `docs/plugin-api.md`, `docs/memory.md` - plugins and linked memory.
- `docs/agents-and-models.md`, `docs/providers.md`, `docs/chat.md` - agents and inference.
- `docs/schedules.md`, `docs/settings.md`, `docs/api-reference.md` - operations.
- `docs/harness-gap-review.md`, `docs/workflow-improvements.md` - reviews.
- `scripts/` - install, backup and restore.

## Features

- Card-based work with claims, attribution, verification and pinned evidence.
- Operator chat with real provider inference, slash commands, skills, tools,
  file attachments and token speed.
- Linked agent memory with provenance, typed links, recall, chains and
  deterministic dreaming.
- Agents, model routes with fallbacks, tool permissions and operator-trusted
  skills.
- Providers with encrypted inline credentials, presets, live model discovery
  and per-provider concurrency limits.
- Schedules that run cards or prompts, including schedules created by agents.
- GitLab integration: browse and import issues and merge requests as cards,
  link cards to items and report completion back to the forge.
- Skills and MCP servers with skills.sh and MCP registry indexing, operator
  trust, real MCP connections and read-only tool classification.
- Language server diagnostics for agents across 13 languages, with honest
  missing/disabled states and no implicit installs.
- Sandboxed Lua plugins with capability grants and lifecycle hooks.
- Control Center settings and a responsive operator board.

## Documentation

- `docs/plugin-api.md` - plugin SDK, events, grants and examples.
- `docs/skills-and-mcp.md` - skills, MCP servers, registry indexing and trust.
- `docs/git-and-gitlab.md` - GitLab issues, merge requests and card links.
- `docs/git-views.md` - commit timeline, branches, stashes and card worktrees.
- `docs/lsp.md` - language servers and agent diagnostics.
- `docs/memory.md` - linked memory, recall and dreaming.
- `docs/agents-and-models.md` - agents, routes, permissions and skills.
- `docs/providers.md` - credentials, presets and model discovery.
- `docs/chat.md` - orchestrator chat and attachments.
- `docs/schedules.md` - card and prompt schedules.
- `docs/settings.md` - every configurable surface.
- `docs/api-reference.md` - HTTP API by domain.
- `docs/install.md`, `docs/plan.md`, `docs/product-scope.md` - deployment and scope.

## Quick start

```sh
cargo build --release --workspace
ENTROPY_STATE_DIR=/var/lib/entropy ENTROPY_LISTEN=127.0.0.1:8080 \
  ./target/release/entropy-server
```

The server serves `/api` only. To view the board, serve `web/dist` through a
static host that proxies `/api` to the controller (see `docs/install.md` and
`AGENTS.md`). `scripts/install.sh` installs binaries and assets and writes a
systemd unit; it does not configure the static host.

## Verification

```sh
cargo fmt --all -- --check
TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/entropy-target cargo test --workspace
cd web && npm ci && npm test && npm run build
npm run test:browser             # see web/test/browser/README.md
```

Scratch builds, fixtures and worktrees belong under `/arboretum`, not `/tmp`.

## Status

See `docs/plan.md` and `docs/evidence/` for implementation and release status.
Known gaps are tracked in `docs/harness-gap-review.md` and on the kanban board.
