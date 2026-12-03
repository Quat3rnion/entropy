# Entropy agent notes

## Source of truth

- `docs/plan.md` is the agreed milestone plan; `docs/product-scope.md` fixes the domain (development and sysadmin work).
- `README.md` is still the GitLab starter template and still says `entrpoy`; the project is `Entropy`. Trust `Cargo.toml`, `web/package.json`, `scripts/` and the docs over the README.
- Research and direction: `docs/harness-gap-review.md`, `docs/kanban-workflow.md`, `docs/ui-research.md`, `docs/commands-and-extensions-research.md`, `docs/visual-direction.md`.
- GitLab remote is `git@git.lumina.software:Quaternion/entropy.git` (project `Quaternion/entropy`). The API often times out; if an issue cannot be created, say so on the kanban card instead of retrying repeatedly.
- Commit and push every completed task before moving on. Subagents must leave their work unstaged and report it; the parent commits it after verification. Generated `web/dist` output is tracked here, so refresh it when the web build changes.

## Layout

- Rust workspace: `crates/harness` (library with all services), `crates/cli` (`entropy-cli`), `crates/server` (`entropy-server`).
- `Controller::open` uses SQLite by default. For an optional SurrealDB installation or storage test, see `docs/install.md` and `docs/evidence/M105-surrealdb.txt`. Board events stay in SQLite.
- `crates/harness/src/server.rs` is the API used by both CLI and web. `web/` is a Svelte 5 + Vite app; its browser suite is in `web/test/browser/`.
- Tests regenerate `docs/evidence/M1.5-gate.md`, `M2.5-gate.txt` and `M7.4-gate.md` with fresh IDs; commit them after the final verification run.

## Commands

- Full Rust suite: `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test --workspace`
- One integration test: `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test -p harness --test <name> -- --nocapture`
- Format check: `cargo fmt --all -- --check` (format with `cargo fmt --all`)
- Web: from `web/`, `npm ci`, `npm test`, `npm run build`, `npm run test:browser`
- Browser suite is read-only by default: non-GET `/api` requests fail the test. `BASE_URL` selects the target; `test/browser/scratch.sh` builds, seeds and runs against a scratch controller. See `web/test/browser/README.md`.
- Release install/backup/restore: `scripts/install.sh`, `scripts/backup.sh`, `scripts/restore.sh`. `ENTROPY_SKIP_SYSTEM=1` skips useradd/systemd when testing locally.

## Environment quirks

- Keep all scratch builds, fixtures and worktrees under `/arboretum`, never `/tmp`. Set `TMPDIR=/arboretum`. Target directories are large; delete old `entropy-*-target` directories before a full suite if disk is tight.
- `target/` is untracked and there is intentionally no `.gitignore` entry. Do not stage `target/`, `web/node_modules/` or `web/dist/` generated output. Stage `web/package.json`, `web/package-lock.json`, `web/src/` and `web/test/`.
- The server serves only `/api` by default. Set `ENTROPY_WEB_DIR` to `web/dist` for same-port hosting, or continue to use a separate proxy. The controller needs `ENTROPY_STATE_DIR`, `ENTROPY_LISTEN` and `ENTROPY_CAPACITY`.
- Agent shells run with `SCHED_IDLE` and the idle I/O class, and child processes inherit both, so every fsync waits behind other host I/O. Run timing tests (m51, m73) as a transient service: `systemd-run --user --collect --wait --pipe -p LimitNOFILE=65536 <cmd>`. A `--scope` still inherits the idle classes. Without `LimitNOFILE` a user unit gets 1024 open files, and the controller and m58 run out of SQLite handles. Start the long-running live host as user units, not from a shell: `systemd-run --user --unit=entropy-live --collect -p WorkingDirectory=$PWD -p LimitNOFILE=65536 -E ENTROPY_STATE_DIR=... -E ENTROPY_LISTEN=... -E ENTROPY_CAPACITY=... $PWD/target/release/entropy-server`, and do the same for the proxy (`entropy-live-proxy`). Restart with `systemctl --user restart entropy-live`.
- Latest crate versions are required. Check `cargo search <crate> --limit 1` before adding a dependency; workspace pins are already current.
- For tests with loopback fixtures, set `NO_PROXY=127.0.0.1,localhost` and `no_proxy=127.0.0.1,localhost` inside the transient `systemd-run` user service. Also pass `--setenv=PATH` (or `-E PATH`): the user manager's default PATH has no `~/.cargo/bin`, so m38 cannot find `rust-analyzer`.
- Use `Controller::open_fixture` in Rust tests. It seeds a local pricing catalog and disables downloads. For a spawned controller binary, seed with `Controller::seed_fixture_catalog` and set a loopback pricing URL. To check for accidental default pricing requests, run `python3 scripts/test-rust-offline-pricing.py`.

## Product rules that affect implementation

- Unit of work is a kanban card. Project knowledge (notes, todos, plans, artifacts) proposes and reviews work; it is not a second task tracker.
- A missing check must render `not_run`, never passed. No fake data in the UI; absent endpoints must say so.
- No manual ID entry anywhere in the UI. Every ID choice is a searchable select loaded from the controller API, with an honest empty state.
- UI subagents use model `anthropic/claude-sonnet-5-5`.
- Controller enforces trust and policy; the browser is a management surface only. SSH credentials stay on the host; clone URLs are validated and Git runs without a shell.
- Persist intent before effects, use stable effect keys, require worker heartbeats and a terminal handoff, and never replay an unknown effect automatically.
