# Browser release gate: t_aa7e1b91

Base: `b5e25f2`. No controller code changed.

| Case | Serial failure before the fix | Cause and check |
| --- | --- | --- |
| m738 Firehouse | Desktop reproduced the original blank frame. A first frame 16 ms behind `performance.now()` reproduced it on desktop and mobile. Both reported `CanvasGradient.addColorStop`: `undefined` is not a color. | Product bug. A negative elapsed time selected siren color index -1. The clock now advances from the last timestamp, never before it. The browser regression keeps the early first frame, pixel check and canvas removal check. |
| m792 mark read | Both viewports failed validation after the last event was read: `forge_unread` must be at least 1. | Fixture bug. `crates/harness/src/server.rs:4819-4820` emits this field only for `count > 0`. The fixture now omits it instead of sending zero. The schema is unchanged. |
| explorer enrollment | Did not reproduce on this base. | No change. The real picker rejected a plain folder with the expected Git error, then accepted the checkout. |
| explorer move | Drag succeeded; the keyboard receipt timed out. | Test bug. The default columns from Ready are Running, Plan ready, then Paused. Two Right presses selected Plan ready. The test now walks the displayed columns, checks the announced target before dropping, and verifies the persisted status and the three move requests. |
| orchestrator recorded chat | The transcript ended after `/goal`. The composer still held `/help`. | Test bug. Enter accepts the selected command when completion is open (`ChatComposer.svelte`, `keydown`). The exact-text send helper now presses Send. The real test checks the command results and recorded transcript. |
| console `@read` | The recorded tool reported `expected a project-relative path without parent components`. | Fixture bug. `crates/harness/src/tool_permissions.rs:549` rejects the absolute path before the file is opened. The test now reads the project's `README.md` and requests a nonexistent relative file for the negative case. Both results are checked in the UI. |

`npm test`: 526 passed, 0 failed. `npm run build`: passed. The generated distribution was copied to scratch for the battery, then `web/dist` was restored and cleaned.

## Serial battery

Each suite runs by itself on a freshly seeded controller. The first pass blocks writes. The second selects WRITE tests and permits writes. A skip is not a pass.

Configuration: `ENTROPY_BIN=/home/quaternion/Projects/Entropy/target/release/entropy-server`, `SKIP_BUILD=1`, `WITH_WRITES=1`, ports 28800 (controller), 28801 (preview), 28804 (mock forge). The scratch copy of `test/browser/scratch.sh` uses the lane's `web` directory and serves the scratch build with Vite `--outDir`. The controller, seed and test commands are unchanged. The loop runs under `systemd-run --user --collect --wait --pipe -p LimitNOFILE=65536 --setenv=PATH --setenv=NO_PROXY=127.0.0.1,localhost --setenv=no_proxy=127.0.0.1,localhost`.

The first full run found two additional read failures in m740 (desktop and mobile). The reset-aware `fakeAgents` uses `null` for no saved override. Spreading `null` into the allowlist fixture omitted all required agent fields. The fixed test supplies a complete override based on `defOrch`. Only this suite file changed after the full run. The table uses its full fresh-controller rerun.

| Suite | Read pass | Read fail | Read skip | WRITE pass | WRITE fail | WRITE skip |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| stacking | 34 | 0 | 0 | 0 | 0 | 0 |
| picker | 9 | 0 | 0 | 0 | 0 | 0 |
| ids | 11 | 0 | 0 | 0 | 0 | 0 |
| evidence | 7 | 0 | 0 | 0 | 0 | 0 |
| views | 12 | 0 | 0 | 0 | 0 | 0 |
| a11y | 16 | 0 | 0 | 0 | 0 | 0 |
| enrollment | 7 | 0 | 0 | 0 | 0 | 0 |
| workflow | 22 | 0 | 7 | 6 | 0 | 0 |
| explorer | 42 | 0 | 3 | 3 | 0 | 0 |
| markdown | 17 | 0 | 1 | 1 | 0 | 0 |
| navigation | 35 | 0 | 0 | 0 | 0 | 0 |
| management | 17 | 0 | 1 | 1 | 0 | 0 |
| orchestrator | 51 | 0 | 4 | 4 | 0 | 0 |
| console | 23 | 0 | 1 | 1 | 0 | 0 |
| uploads | 36 | 0 | 1 | 1 | 0 | 0 |
| routing | 32 | 0 | 1 | 1 | 0 | 0 |
| memory | 51 | 0 | 2 | 2 | 0 | 0 |
| settings | 30 | 0 | 1 | 1 | 0 | 0 |
| alignment | 34 | 0 | 0 | 0 | 0 | 0 |
| catalog | 44 | 0 | 1 | 1 | 0 | 0 |
| coherence | 33 | 0 | 3 | 3 | 0 | 0 |
| forge | 31 | 0 | 1 | 1 | 0 | 0 |
| git | 32 | 0 | 1 | 1 | 0 | 0 |
| lsp | 11 | 0 | 0 | 0 | 0 | 0 |
| capabilities | 13 | 0 | 0 | 0 | 0 | 0 |
| concurrency | 13 | 0 | 1 | 0 | 0 | 0 |
| m722 | 15 | 0 | 0 | 0 | 0 | 0 |
| m723 | 8 | 0 | 0 | 0 | 0 | 0 |
| m724 | 10 | 0 | 0 | 0 | 0 | 0 |
| m725 | 14 | 0 | 0 | 0 | 0 | 0 |
| m726 | 18 | 0 | 0 | 0 | 0 | 0 |
| m727 | 12 | 0 | 0 | 0 | 0 | 0 |
| m728 | 12 | 0 | 0 | 0 | 0 | 0 |
| m729 | 12 | 0 | 0 | 0 | 0 | 0 |
| m730 | 9 | 0 | 1 | 1 | 0 | 0 |
| m731 | 17 | 0 | 0 | 0 | 0 | 0 |
| m732 | 14 | 0 | 0 | 0 | 0 | 0 |
| m733 | 17 | 0 | 0 | 0 | 0 | 0 |
| m765 | 2 | 0 | 0 | 0 | 0 | 0 |
| m766 | 4 | 0 | 0 | 0 | 0 | 0 |
| egg | 5 | 0 | 0 | 0 | 0 | 0 |
| m770 | 11 | 0 | 0 | 0 | 0 | 0 |
| m772 | 3 | 0 | 0 | 0 | 0 | 0 |
| m773 | 16 | 0 | 0 | 0 | 0 | 0 |
| m775 | 17 | 0 | 0 | 0 | 0 | 0 |
| m734 | 12 | 0 | 0 | 0 | 0 | 0 |
| m735 | 6 | 0 | 0 | 0 | 0 | 0 |
| m736 | 15 | 0 | 0 | 0 | 0 | 0 |
| m737 | 11 | 0 | 0 | 0 | 0 | 0 |
| m738 | 9 | 0 | 0 | 0 | 0 | 0 |
| m739 | 4 | 0 | 0 | 0 | 0 | 0 |
| m779 | 6 | 0 | 0 | 0 | 0 | 0 |
| m778 | 3 | 0 | 0 | 0 | 0 | 0 |
| m780 | 4 | 0 | 0 | 0 | 0 | 0 |
| m781 | 4 | 0 | 0 | 0 | 0 | 0 |
| m782 | 3 | 0 | 0 | 0 | 0 | 0 |
| m783 | 5 | 0 | 0 | 0 | 0 | 0 |
| m784 | 8 | 0 | 0 | 0 | 0 | 0 |
| m785 | 4 | 0 | 0 | 0 | 0 | 0 |
| m786 | 4 | 0 | 0 | 0 | 0 | 0 |
| m787 | 4 | 0 | 0 | 0 | 0 | 0 |
| m789 | 5 | 0 | 0 | 0 | 0 | 0 |
| m790 | 5 | 0 | 0 | 0 | 0 | 0 |
| m791 | 4 | 0 | 0 | 0 | 0 | 0 |
| m792 | 5 | 0 | 0 | 0 | 0 | 0 |
| m793 | 4 | 0 | 0 | 0 | 0 | 0 |
| m794 | 6 | 0 | 0 | 0 | 0 | 0 |
| m796 | 3 | 0 | 0 | 0 | 0 | 0 |
| m797 | 6 | 0 | 0 | 0 | 0 | 0 |
| m740 | 13 | 0 | 0 | 0 | 0 | 0 |
| m799 | 6 | 0 | 0 | 0 | 0 | 0 |
| m798 | 4 | 0 | 0 | 0 | 0 | 0 |
| **Total** | 1042 | 0 | 30 | 28 | 0 | 0 |
