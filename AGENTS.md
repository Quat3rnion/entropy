# Entropy agent notes

## Source of truth

- Keep this file current when authorized work changes durable project rules or verification commands. Record only verified guidance. Put task status on the board.
- `docs/plan.md` is the agreed milestone plan; `docs/product-scope.md` fixes the domain (development and sysadmin work).
- `README.md` describes Entropy. Use `INSTALL.md` for the release packages and `docs/install.md` for a source install or advanced controller setup.
- Edit user docs in `wiki/` and run `python3 scripts/check-wiki.py`. The GitHub wiki is a generated mirror; do not edit it directly after setup.
- Research and direction: `docs/harness-gap-review.md`, `docs/kanban-workflow.md`, `docs/ui-research.md`, `docs/commands-and-extensions-research.md`, `docs/visual-direction.md`.
- Remotes: `origin` is GitLab (`ssh://git@git.space.home:2222/Quaternion/entropy.git`, project `Quaternion/entropy`) and `github` is GitHub (`git@github.com:Quat3rnion/entropy.git`). Whenever pushing `main` or completed work, push to both `origin` and `github`. If a GitLab issue cannot be created, say so on the kanban card instead of retrying repeatedly.
- Commit and push every completed task (to both `origin` and `github`) before moving on. Subagents must leave their work unstaged and report it; the parent commits it after verification. Commit source inputs and lockfiles, not generated output.

## Layout

- Rust workspace: `crates/harness` (library with all services), `crates/cli` (`entropy-cli`), `crates/server` (`entropy-server`).
- `Controller::open` uses SQLite by default. For an optional SurrealDB installation or storage test, see `docs/install.md` and `docs/evidence/M105-surrealdb.txt`. Board events stay in SQLite.
- `crates/harness/src/server.rs` is the API used by both CLI and web. `web/` is a Svelte 5 + Vite app; its browser suite is in `web/test/browser/`.
- Keep the historical reports in `docs/evidence/`. Use `cargo test ... -- --show-output` for fresh gate reports.

## Commands

- After changing controller routes or authorization, run `cargo test --locked -p harness --test m95_openapi` and `npm --prefix web run contracts`. The latter checks role hints and card transitions and writes test inputs under `target/entropy-contracts/`. Web tests run this step automatically.
- In a card worker, keep the supplied `CARGO_HOME`, `TMPDIR` and `CARGO_TARGET_DIR`. Run `cargo test --locked -p harness --lib <filter>` or `cargo test --locked -p harness --test <name>`. The sandbox supplies cached dependencies and a writable checkout target. Do not redirect builds to host paths. For a long build, set `timeout` in the `managed_shell` arguments (up to 900 seconds).
- On the host only, use `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test --workspace` for the full Rust suite.
- For experiment import changes, set `ENTROPY_TAILOR_PROOF` to the extracted standalone proof directory containing `SHA256SUMS`. Run `cargo test -p harness --test experiments -- --include-ignored` and `cargo test -p entropy-cli --test cli_experiments -- --include-ignored`. Keep imported evidence replay-only. Never execute a bundled job or use it as publication approval.
- For the offline handbook, set `ENTROPY_LOOM_KIT` to the vendored `.opencode/skills` directory and `ENTROPY_LOOM_SDK_BIN` to the trusted hrx-loom 0.3.0 SDK bin directory or its captured help fixture. Run `cargo test -p harness --lib handbook -- --include-ignored` and `cargo test -p harness --test experiment_handbook --test chat_visible_tools`.
- For storage changes, run the SurrealDB tests locally: `cargo test --locked -p harness --features surrealdb --lib storage --test m105_storage`. Run `cargo test --locked -p harness --features surrealdb --test m105_storage` separately to run the full integration matrix without the `storage` name filter.
- Before you push a change to the sandbox, a terminal, a process or a shared struct, check the Windows build on the host: `cargo check --locked --target x86_64-pc-windows-gnu -p harness -p entropy-server -p entropy-cli`. GitHub CI runs the Windows tests.
- Format check: `cargo fmt --all -- --check` (format with `cargo fmt --all`)
- Secret scan: `bash scripts/secret-scan.sh` (all history of `HEAD`) or `bash scripts/secret-scan.sh BASE..HEAD`. A new false match needs its exact fingerprint in `.gitleaksignore`.
- Android unit tests: `ANDROID_HOME=~/Android/Sdk bash scripts/test-android-unit.sh` with JDK 21 and the Rust `aarch64-linux-android` target.
- Web: from `web/`, run `npm ci --ignore-scripts`, `npm test`, `npm run build`, and `npm run test:browser`.
- TypeScript client: from `clients/ts/`, run `npm ci --ignore-scripts`, `npm test`, and `npm run build`. The tests and build use Bun.
- Dependency policy: run `bash scripts/check-github-workflows.sh`, `python3 scripts/test-dependency-cooldown.py`, and `cargo deny --locked --config packaging/deny.toml --features entropy-desktop/native,entropy-desktop/mobile check advisories licenses`.
- Browser suites run only locally, never on GitHub runners.
- GitLab runs the `merge-check` job in `.gitlab-ci.yml` for each merge request, on the Docker runners. A merge needs a passing pipeline. Version tags run the release jobs only. After a change to this file, check it with `glab api --hostname git.space.home -X POST projects/196/ci/lint`.

### Verifying a web change in a card run

- Reuse seeded `web/node_modules/` in a card run. `npm ci` removes it before downloading replacements. Build once with `npm --prefix web run build` and reuse `target/entropy-web/` with `SKIP_BUILD=1` for the scratch suite. If Chromium is missing and `request_install` is available, request the pinned browser and wait for the operator decision.
- To check the UI, run the browser suite (`test/browser/scratch.sh` builds, seeds and runs against one scratch controller; or `BASE_URL=... npm run test:browser` against a controller that is already running). Do not write one-off Playwright probe scripts; add or change a suite in `web/test/browser/`.
- Keep one scratch controller for the whole check. Do not stop and start a controller between checks.
- The `attributed_edit` tool reports what each edit changed. Do not run `git status` or `git diff` after every edit to confirm it.
- Browser suite is read-only by default: non-GET `/api` requests fail the test. `BASE_URL` selects the target; `test/browser/scratch.sh` builds, seeds and runs against a scratch controller. See `web/test/browser/README.md`.
- For a change to a form or a save path, also run its suites with `WITH_WRITES=1 bash web/test/browser/scratch.sh`. The read pass uses mocked answers and cannot show how the real controller stores a record and then reports an error.
- Release install/backup/restore: `scripts/install.sh`, `scripts/backup.sh`, `scripts/restore.sh`. `ENTROPY_SKIP_SYSTEM=1` skips useradd/systemd when testing locally.

### Reproduce GitHub CI locally

- Run the [Ubuntu 24.04 Podman recipe](docs/evidence/t_20b2a5c0-ubuntu-ci.md#reproduce-github-ci-locally) before spending runner minutes on Rust CI failures. Use the format and Rust test commands from `.github/workflows/ci.yml`; keep Docker inside the disposable runner.

### Adding or bumping a dependency

- Pin each direct npm dependency to an exact version. Resolve lockfile changes with `npm install --package-lock-only --ignore-scripts --before="$(date -u -d '7 days ago' +%FT%TZ)"`. Use `npm ci --ignore-scripts` to install. No install scripts are approved.
- Select versions that have been public for at least seven days, including transitive versions. Check the uncommitted locks with `python3 scripts/dependency_cooldown.py --as-of "$(date -u +%FT%TZ)"`. CI uses the introducing commit's date. Keep the main-branch baseline unchanged.
- A Rust security fix can skip the cooldown only when cargo-deny confirms it fixes the listed RustSec advisories. In `packaging/dependency-security-fixes.toml`, record the exact versions, comparison commit, advisory IDs, reason and last date before the exception expires. The expiry limits when the version can first enter a lockfile.
- Keep dependencies and generated types out of Git. Edit the route catalogue and `openapi_schemas.json`, then run `npm run build` in `clients/ts/`.
- Run `npm audit signatures` and `npm audit --audit-level=high` in the affected npm packages. Every Rust advisory exception in `packaging/deny.toml` needs an ID, a reason, and a `YYYY-MM-DD` expiry date. For a yank, use the exact crate and version as the ID and put the expiry in `packaging/dependency-yank-exceptions.toml`.

## Environment quirks

- On the host, keep scratch builds, fixtures and worktrees under `/arboretum`, never `/tmp`. Set `TMPDIR=/arboretum` on the host only. A sandbox has its own private temporary directory.
- Keep `target/`, `web/node_modules/`, and generated Tauri schemas out of Git.
- The server serves only `/api` by default. Set `ENTROPY_WEB_DIR` to `target/entropy-web` for same-port hosting, or use a separate proxy. The controller needs `ENTROPY_STATE_DIR`, `ENTROPY_LISTEN` and `ENTROPY_CAPACITY`.
- Agent shells run with `SCHED_IDLE` and the idle I/O class, and child processes inherit both, so every fsync waits behind other host I/O. Run timing tests (m51, m73) as a transient service: `systemd-run --user --collect --wait --pipe -p LimitNOFILE=65536 <cmd>`. A `--scope` still inherits the idle classes. Without `LimitNOFILE` a user unit gets 1024 open files, and the controller and m58 run out of SQLite handles. Start the long-running live host as user units, not from a shell: `systemd-run --user --unit=entropy-live --collect -p WorkingDirectory=$PWD -p LimitNOFILE=65536 -E ENTROPY_STATE_DIR=... -E ENTROPY_LISTEN=... -E ENTROPY_CAPACITY=... $PWD/target/release/entropy-server`, and do the same for the proxy (`entropy-live-proxy`). Restart with `systemctl --user restart entropy-live`.
- To replace the live binary, stop `entropy-live-proxy` first and then `entropy-live`. The proxy unit wants the controller, so a proxy that restarts starts the old binary again. After the start, compare `sudo sha256sum /proc/<MainPID>/exe` with the new binary. The server process is not dumpable, so without root its `/proc` files are not readable. The controller holds `controller.lock` in the state directory while it runs; stop every older binary on that state before the start.
- Do not let two worktrees build into one `CARGO_TARGET_DIR` at the same time. Cargo can link the `harness` library of the other worktree into your test binaries, and the results are then false. Use one target directory per worktree, or hold one lock for the whole build and test and `touch` the changed sources first.
- The full `cargo test -p harness` build needs about 30 GiB for the test binaries. When the disk is short, run the integration tests in batches with `--test <name>` and delete each batch's binaries from `debug/deps`.
- Use the newest crate version that meets the dependency cooldown. Check `cargo search <crate> --limit 1` before adding a crate.
- In Rust tests, give a wait for something that must come at least 60 seconds (`TEST_WAIT`), and date fixture events some minutes ahead. A loaded disk makes shorter limits fail. Keep `TMPDIR` short: a socket path has a limit of about 108 characters.
- Start test commands of a script in the foreground. A background job of a shell script ignores SIGINT, and the interrupt test of `project-clone` then fails.
- `scripts/test-release-desktop.py` starts the packaged app. On a developer host, unset `WAYLAND_DISPLAY`, use `xvfb-run -a dbus-run-session --`, and give the Flatpak its own `HOME`. If you do not, the test opens on the real desktop and changes the real app profile.
- `lsp::stop_idle_servers` and similar process-wide functions affect tests that run at the same time. Tests that call them must share a lock.
- For tests with loopback fixtures, set `NO_PROXY=127.0.0.1,localhost` and `no_proxy=127.0.0.1,localhost` inside the transient `systemd-run` user service. Also pass `--setenv=PATH` (or `-E PATH`): the user manager's default PATH has no `~/.cargo/bin`, so m38 cannot find `rust-analyzer`.
- Use `Controller::open_fixture` in Rust tests. It seeds a local pricing catalog and disables downloads. For a spawned controller binary, seed with `Controller::seed_fixture_catalog` and set a loopback pricing URL. To check for accidental default pricing requests, run `python3 scripts/test-rust-offline-pricing.py`.

## Product rules that affect implementation

- Unit of work is a kanban card. Project knowledge (notes, todos, plans, artifacts) proposes and reviews work; it is not a second task tracker.
- A missing check must render `not_run`, never passed. No fake data in the UI; absent endpoints must say so.
- No manual ID entry anywhere in the UI. Every ID choice is a searchable select loaded from the controller API, with an honest empty state.
- UI subagents use model `anthropic/claude-sonnet-5-5`.
- Controller enforces trust and policy; the browser is a management surface only. SSH credentials stay on the host; clone URLs are validated and Git runs without a shell.
- Persist intent before effects, use stable effect keys, require worker heartbeats and a terminal handoff, and never replay an unknown effect automatically.
- Parallel tool calls in `agent.rs` are restricted strictly to pure read-only, idempotent tools; workspace, board, memory, schedule, subagent, plugin, shell, and network-mutation tools run serially so `EffectLedger` and ordering invariants hold.
- Agent prompts and prompt caching: build the system prompt one time per run. It names the agent and the run-start model, and it does not change after the first request. Never edit older messages; only compaction and checkpoint cuts can remove them. Send untrusted or changing context (repo-sourced `AGENTS.md`/`CLAUDE.md`, per-turn memory recall, non-hub `$skill` bodies, Linux `[terminal brief]`, event-memory facts, skills, the turn meter, and guidance loaded during the run) as delimited `ModelMessage::Context` messages (escaping literal closing tags), never as `ModelMessage::System`, because the Anthropic, Codex and Gemini adapters merge all system messages into the provider system field. Keep each copy at its place in every later request; only compaction removes it. Claude gets context inside the last tool result, and its turn meter is kept too, because Claude refuses thinking blocks after an earlier message changed. For other providers the turn meter is a trailing request-only item (a `developer` item on the Responses API). `crates/harness/tests/stable_system_prompt.rs` checks these rules.
