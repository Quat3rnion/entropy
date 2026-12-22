# Entropy agent notes

## Source of truth

- Keep this file current when authorized work changes durable project rules or verification commands. Record only verified guidance. Put task status on the board.
- `docs/plan.md` is the agreed milestone plan; `docs/product-scope.md` fixes the domain (development and sysadmin work).
- `README.md` describes Entropy. Use `INSTALL.md` for the release packages and `docs/install.md` for a source install or advanced controller setup.
- Edit user docs in `wiki/` and run `python3 scripts/check-wiki.py`. The GitHub wiki is a generated mirror; do not edit it directly after setup.
- Research and direction: `docs/harness-gap-review.md`, `docs/kanban-workflow.md`, `docs/ui-research.md`, `docs/commands-and-extensions-research.md`, `docs/visual-direction.md`.
- GitLab remote is `ssh://git@git.space.home:2222/Quaternion/entropy.git` (project `Quaternion/entropy`). If an issue cannot be created, say so on the kanban card instead of retrying repeatedly.
- Commit and push every completed task before moving on. Subagents must leave their work unstaged and report it; the parent commits it after verification. Generated `web/dist` output is tracked here, so refresh it when the web build changes.

## Layout

- Rust workspace: `crates/harness` (library with all services), `crates/cli` (`entropy-cli`), `crates/server` (`entropy-server`).
- `Controller::open` uses SQLite by default. For an optional SurrealDB installation or storage test, see `docs/install.md` and `docs/evidence/M105-surrealdb.txt`. Board events stay in SQLite.
- `crates/harness/src/server.rs` is the API used by both CLI and web. `web/` is a Svelte 5 + Vite app; its browser suite is in `web/test/browser/`.
- Tests regenerate `docs/evidence/M1.5-gate.md`, `M2.5-gate.txt` and `M7.4-gate.md` with fresh IDs; commit them after the final verification run.

## Commands

- After changing controller routes or authorization, run `cargo test -p harness --lib panel_role_hints_match_authorization`. If the expected role hints changed, regenerate them with `managed_shell` arguments `{"command":"ENTROPY_UPDATE_PANEL_FIXTURES=1 cargo test -p harness --lib panel_role_hints_match_authorization","allowed":["web/test/fixtures/controller-route-hints.json"]}`. Review and include the fixture diff, then rerun the check without the update variable.
- Full Rust suite: `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test --workspace`
- One integration test: `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test -p harness --test <name> -- --nocapture`
- For experiment import changes, set `ENTROPY_TAILOR_PROOF` to the extracted standalone proof directory containing `SHA256SUMS`. Run `cargo test -p harness --test experiments -- --include-ignored` and `cargo test -p entropy-cli --test cli_experiments -- --include-ignored`. Keep imported evidence replay-only. Never execute a bundled job or use it as publication approval.
- For the offline handbook, set `ENTROPY_LOOM_KIT` to the vendored `.opencode/skills` directory and `ENTROPY_LOOM_SDK_BIN` to the trusted hrx-loom 0.3.0 SDK bin directory or its captured help fixture. Run `cargo test -p harness --lib handbook -- --include-ignored` and `cargo test -p harness --test experiment_handbook --test chat_visible_tools`.
- For storage changes, run the SurrealDB tests locally: `cargo test --locked -p harness --features surrealdb --lib storage --test m105_storage`. Run `cargo test --locked -p harness --features surrealdb --test m105_storage` separately to run the full integration matrix without the `storage` name filter.
- Format check: `cargo fmt --all -- --check` (format with `cargo fmt --all`)
- Web: from `web/`, run `npm ci --ignore-scripts`, `npm test`, `npm run build`, and `npm run test:browser`.
- TypeScript client: from `clients/ts/`, run `npm ci --ignore-scripts`, `npm test`, and `npm run build`. The tests and build use Bun.
- Dependency policy: run `bash scripts/check-github-workflows.sh`, `python3 scripts/test-dependency-cooldown.py`, and `cargo deny --locked --config packaging/deny.toml --features entropy-desktop/native,entropy-desktop/mobile check advisories licenses`.
- Browser suites run only locally, never on GitHub runners.

### Verifying a web change in a card run

- Build `web/dist` one time, then reuse it. Do not delete `web/dist/assets` and rebuild for each check. `npm run build` is slow and a card run has a turn limit.
- To check the UI, run the browser suite (`test/browser/scratch.sh` builds, seeds and runs against one scratch controller; or `BASE_URL=... npm run test:browser` against a controller that is already running). Do not write one-off Playwright probe scripts; add or change a suite in `web/test/browser/`.
- Keep one scratch controller for the whole check. Do not stop and start a controller between checks.
- The `attributed_edit` tool reports what each edit changed. Do not run `git status` or `git diff` after every edit to confirm it.
- Browser suite is read-only by default: non-GET `/api` requests fail the test. `BASE_URL` selects the target; `test/browser/scratch.sh` builds, seeds and runs against a scratch controller. See `web/test/browser/README.md`.
- Release install/backup/restore: `scripts/install.sh`, `scripts/backup.sh`, `scripts/restore.sh`. `ENTROPY_SKIP_SYSTEM=1` skips useradd/systemd when testing locally.

### Reproduce GitHub CI locally

- Run the [Ubuntu 24.04 Podman recipe](docs/evidence/t_20b2a5c0-ubuntu-ci.md#reproduce-github-ci-locally) before spending runner minutes on Rust CI failures. Use the format and Rust test commands from `.github/workflows/ci.yml`; keep Docker inside the disposable runner.

### Adding or bumping a dependency

- Pin each direct npm dependency to an exact version. Resolve lockfile changes with `npm install --package-lock-only --ignore-scripts --before="$(date -u -d '7 days ago' +%FT%TZ)"`. Use `npm ci --ignore-scripts` to install. No install scripts are approved.
- Select versions that have been public for at least seven days, including transitive versions. Check the uncommitted locks with `python3 scripts/dependency_cooldown.py --as-of "$(date -u +%FT%TZ)"`. CI uses the introducing commit's date. Keep the main-branch baseline unchanged.
- A Rust security fix can skip the cooldown only when cargo-deny confirms it fixes the listed RustSec advisories. In `packaging/dependency-security-fixes.toml`, record the exact versions, comparison commit, advisory IDs, reason and last date before the exception expires. The expiry limits when the version can first enter a lockfile.
- Keep build and dependency artifacts out of Git: `clients/ts/node_modules/`, `clients/ts/dist/`, `sdk/plugin-ts/node_modules/` and `tools/ci/node_modules/` are ignored. The only tracked generated client output is `clients/ts/src/generated.ts`; regenerate it with `bun run generate` from `clients/ts` and never hand-edit it. The client build enforces this with `generate --check`.
- Run `npm audit signatures` and `npm audit --audit-level=high` in the affected npm packages. Every Rust advisory exception in `packaging/deny.toml` needs an ID, a reason, and a `YYYY-MM-DD` expiry date. For a yank, use the exact crate and version as the ID and put the expiry in `packaging/dependency-yank-exceptions.toml`.

## Environment quirks

- Keep all scratch builds, fixtures and worktrees under `/arboretum`, never `/tmp`. Set `TMPDIR=/arboretum`. Target directories are large; delete old `entropy-*-target` directories before a full suite if disk is tight.
- Keep `target/`, `web/node_modules/`, and generated Tauri schemas out of Git. Keep `web/dist/` tracked and refresh it when web source changes.
- The server serves only `/api` by default. Set `ENTROPY_WEB_DIR` to `web/dist` for same-port hosting, or continue to use a separate proxy. The controller needs `ENTROPY_STATE_DIR`, `ENTROPY_LISTEN` and `ENTROPY_CAPACITY`.
- Agent shells run with `SCHED_IDLE` and the idle I/O class, and child processes inherit both, so every fsync waits behind other host I/O. Run timing tests (m51, m73) as a transient service: `systemd-run --user --collect --wait --pipe -p LimitNOFILE=65536 <cmd>`. A `--scope` still inherits the idle classes. Without `LimitNOFILE` a user unit gets 1024 open files, and the controller and m58 run out of SQLite handles. Start the long-running live host as user units, not from a shell: `systemd-run --user --unit=entropy-live --collect -p WorkingDirectory=$PWD -p LimitNOFILE=65536 -E ENTROPY_STATE_DIR=... -E ENTROPY_LISTEN=... -E ENTROPY_CAPACITY=... $PWD/target/release/entropy-server`, and do the same for the proxy (`entropy-live-proxy`). Restart with `systemctl --user restart entropy-live`.
- Use the newest crate version that meets the dependency cooldown. Check `cargo search <crate> --limit 1` before adding a crate.
- For tests with loopback fixtures, set `NO_PROXY=127.0.0.1,localhost` and `no_proxy=127.0.0.1,localhost` inside the transient `systemd-run` user service. Also pass `--setenv=PATH` (or `-E PATH`): the user manager's default PATH has no `~/.cargo/bin`, so m38 cannot find `rust-analyzer`.
- Use `Controller::open_fixture` in Rust tests. It seeds a local pricing catalog and disables downloads. For a spawned controller binary, seed with `Controller::seed_fixture_catalog` and set a loopback pricing URL. To check for accidental default pricing requests, run `python3 scripts/test-rust-offline-pricing.py`.

## Product rules that affect implementation

- Unit of work is a kanban card. Project knowledge (notes, todos, plans, artifacts) proposes and reviews work; it is not a second task tracker.
- A missing check must render `not_run`, never passed. No fake data in the UI; absent endpoints must say so.
- No manual ID entry anywhere in the UI. Every ID choice is a searchable select loaded from the controller API, with an honest empty state.
- UI subagents use model `anthropic/claude-sonnet-5-5`.
- Controller enforces trust and policy; the browser is a management surface only. SSH credentials stay on the host; clone URLs are validated and Git runs without a shell.
- Persist intent before effects, use stable effect keys, require worker heartbeats and a terminal handoff, and never replay an unknown effect automatically.
- Agent prompts and prompt caching: build the system prompt one time per run. It names the agent and the run-start model, and it does not change after the first request. Never edit older messages; only compaction and checkpoint cuts can remove them. Send changing context (event-memory facts, skills, the turn meter, guidance loaded during the run) as user messages, never as `ModelMessage::System`, because the Anthropic, Codex and Gemini adapters merge all system messages into the provider system field. `crates/harness/tests/stable_system_prompt.rs` checks these rules.
