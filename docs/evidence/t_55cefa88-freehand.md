# Freehand harness options

## Behavior

- Classic compaction and no turn meter remain the defaults for General and
  specialist profiles. The Profiles panel uses the route catalogue for
  write access. Enabling self-management does not grant tool permissions.
- The meter adds one `[meter]` line to the next model request, after the
  latest tool result or on the next user turn. It reports the previous
  model turn's context occupancy, the configured window, run totals, and
  elapsed time. `~` marks a context estimate. Missing measurements and cost
  are `unknown`. `cache reset` means an edit changed the request's prefix
  from the edited entry onward; it does not claim the provider flushed
  its entire cache. The controller does not save the line to history.
- The working context belongs to one model loop. Context entry IDs are
  local to that loop. A complete tool exchange is one entry so the model
  never receives a tool result without its call. The system prompt,
  inherited history, delegated input, loaded guidance and memory, the most
  recent user input, and pending tool exchanges are protected.
- A context edit changes only the working projection. The session trace
  records its agent, session, action, entry ID, and before/after token
  estimates. If event recording is on, the controller also appends a
  metadata-only event in the same project and profile. No edit rewrites or
  deletes an existing transcript entry, journal entry, or event. The
  controller omits replacement text from transcript, observer, and plugin
  audit arguments. The event-memory tools can find recorded original
  output in the run's normal scope.
- In self-managed mode, the safety net starts at the estimated input
  ceiling after reserving space for output and runtime context. It drops
  the oldest eligible exchanges, keeps the latest tool exchange intact,
  and reports an error if protected context alone cannot fit. An unknown
  window uses the adapter's existing budget. Restore uses a run-local
  original; it does not replay a tool or change a checkpoint.

## Built-in prompt

The baseline is `f83548d`. The compressed prompt is in `97dc0a2`.
Qwen2.5-0.5B-Instruct counted 925 → 827 tokens (98 fewer, 10.6%).
The prompt changed from 906 to 808 tokens. The SOUL stayed at 19 to
preserve its required `# Orchestrator` heading and exact role statement.
The count includes the two separator newlines and excludes special tokens
and runtime context. Saved orchestrators were not changed.
The [original prompt check](t_f537df11-orchestrator-prompt.md#built-in-orchestrator-prompt)
has the tokenizer command. To see the exact wording changes, run
`git diff f83548d 97dc0a2 -- crates/harness/prompts`.

## Benchmark

The ignored `freehand_benchmark` test pairs five arms across the same six
tasks: arithmetic, board inspection, file read, board and file lookup,
pruning an expendable read, and the plan-mode shell restriction. Arm A
loads the original prompt and SOUL from `f83548d`. Arms B–E use the
compressed prompt. The test emits a JSON record per task and arm with
input, output, cache-read, cost, model turns, success, and policy outcomes.
Loopback token counts are synthetic. They verify accounting and are not
evidence of model quality, savings, or cache performance.

**Loopback: passed.** All 30 task/arm pairs returned the expected answer
and evidence. Each arm denied the plan-mode shell call. Arms D and E each
allowed one context view and one drop in the pruning task. The fixture
reported no prices.

| Arm | Input tokens | Output tokens | Cache-read tokens | Turns | Success | Cost |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| A: original prompt | 32,722 | 266 | 896 | 13 | 6/6 | unknown |
| B: compressed prompt | 31,201 | 266 | 896 | 13 | 6/6 | unknown |
| C: B plus meter | 31,331 | 266 | 896 | 13 | 6/6 | unknown |
| D: B plus self-management | 41,492 | 331 | 1,152 | 15 | 6/6 | unknown |
| E: B plus both options | 41,663 | 331 | 1,152 | 15 | 6/6 | unknown |

**Halogen: `not_run`.** The service was down. The same test can use only the
configured private Halogen endpoint, without credentials or hosted fallback.
From the repository root, rerun:

```sh
df -h /
/home/quaternion/Projects/agent-resource-guarding/bin/build-gate.sh quiet \
  systemd-run --user --collect --wait --pipe -p LimitNOFILE=65536 \
  --working-directory="$PWD" --setenv=PATH \
  --setenv=NO_PROXY=127.0.0.1,localhost --setenv=no_proxy=127.0.0.1,localhost \
  --setenv=TMPDIR=/arboretum --setenv=CARGO_BUILD_JOBS=2 \
  --setenv=CARGO_TARGET_DIR=/arboretum/entropy-wt-freehand-target \
  --setenv=CARGO_PROFILE_TEST_DEBUG=0 --setenv=CARGO_PROFILE_DEV_DEBUG=0 \
  --setenv=CARGO_PROFILE_TEST_STRIP=debuginfo --setenv=CARGO_PROFILE_DEV_STRIP=debuginfo \
  --setenv=ENTROPY_FREEHAND_HALOGEN=1 \
  python3 scripts/test-rust-offline-pricing.py \
  cargo test --locked -p harness --test freehand freehand_benchmark -- --ignored --nocapture
```

Omit `--setenv=ENTROPY_FREEHAND_HALOGEN=1` to run the loopback fixture.

## Focused checks

- `cargo test --locked -p harness --features test-platform --test freehand --no-fail-fast`:
  7 passed. This includes persisted profile settings, policy rejection,
  meter isolation and unknown counters, the context window safety net,
  edit/restore behavior, and metadata-only event recording.
- `cargo test --locked -p harness --test m9_agents`: 7 passed. Existing
  identifier, prompt-size, and saved-orchestrator tests stayed unchanged.
- `cargo test --locked -p harness --test m95_openapi`: 3 passed.
- `npm test`: 526 passed. `npm run build` passed. Restored `web/dist` after
  the build.

## Workspace and generated contracts

- `cargo test --workspace --no-fail-fast --locked`: 741 passed, 18
  ignored, and none failed. This run regenerated the panel role fixture
  with `ENTROPY_UPDATE_PANEL_FIXTURES=1`; it did not check that fixture.
- After committing the role fixture in `83250bc`, ran
  `cargo test -p harness --locked --lib server::routes::tests` (2 passed)
  and `cargo test -p harness --locked --test m95_openapi` (3 passed)
  with the update flag unset. Neither generated file changed.
- The workspace run compiled before the removal of an unused recipe
  trace wiring line. On `83250bc`, reran
  `cargo test -p harness --locked --test freehand --test m91_recipes --test m9_agents --no-fail-fast`:
  22 passed and the benchmark was ignored in this run.
- The offline pricing wrapper observed zero unexpected requests in
  these runs. Restored the unrelated gate evidence after the workspace run.
