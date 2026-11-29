# Entropy

A self-hosted software-development and sysadmin harness. The unit of work is a
kanban card: it carries claims, deltas, clean verification, review decisions and
evidence pinned to a revision. The controller owns its agent loop and scheduler.

The Rust workspace is the implementation; the Svelte app is an operator surface
over the same controller API used by the CLI and Discord bridge. State lives in
SQLite files under one state directory; no external database service is needed.

## Layout

- `crates/harness` - core library: workspace claims, attribution, board,
  scheduler, dispatch, agent loop, tools, verification, publication, messaging,
  memory, skills, extensions, providers and the controller API.
- `crates/cli` - `entropy` operator CLI.
- `crates/server` - `entropy-server`, the HTTP API service.
- `web/` - Svelte 5 + Vite operator board with a Playwright browser battery.
- `docs/plan.md` - the agreed milestone plan. `docs/product-scope.md` - scope.
- `docs/harness-gap-review.md`, `docs/workflow-improvements.md` - reviews.
- `scripts/` - install, backup and restore.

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

Milestones M1-M8.3 and the follow-on backend/UI work are implemented. The M8.4
release gate remains open because live forge merges and a live Discord bot were
not available; see `docs/evidence/M8.4-release.md`. Known remaining gaps are
tracked in `docs/harness-gap-review.md` and on the kanban board.
