# M770: Workstations UI and managed_shell footer chips

Kanban: t_e38a77be (subtask of t_bae8a13e). Branch `lane/workstation`. The backend was not ready, so the UI is built against mocks of the
agreed contract.

## What was built

| Part | Where | What it does |
| --- | --- | --- |
| Workstations view | `web/src/components/WorkstationsView.svelte`, `lib/nav.js` (Ops, after Sessions), `lib/prefs.js`, `App.svelte` | One `.item-card` per agent workstation of the open project. URL `?view=workstations`; it is in the rail and the palette. |
| Quota bar | `lib/workstations.js` `quotaOf`, `pctText`, `fmtBytes` | Home + overlay against the quota. Tone `ok` below 80%, `warn` at 80% or more, `bad` at 95% or more. A missing size is "unknown", never 0. No quota shows "no quota reported". `role=meter` with a value text. |
| Overlay fallback | view | `overlay_available: false` shows the warn badge "Overlay unavailable: sandbox fallback" and an InfoNote: only the home persists. A missing flag is unknown (no badge). |
| Terminals | view | Name, session link (opens Sessions on that session), folder, env change count, venv, last command, exit badge (ok/bad, or "no exit status"), and a "Recent commands" disclosure. |
| Reset | view | Part select (Overlay, Home, Everything) with a sentence of what is lost, and a two-step `ConfirmButton`. `POST /api/workstations/:project/:agent/reset {part}` through `submit`. A refused reset shows the controller text in the row (`data-row-error`). |
| Snapshot | view | `POST /api/workstations/:project/:agent/snapshot`; the returned `id` shows in a status note. |
| Roles | `lib/auth.js` | `workstations` added to `ADMIN_AREAS`. Reset, the part select and Snapshot are disabled for non-admins, with `RoleNeed` ("Needs the admin role"). Reads need viewer. |
| States | view | Loading, empty ("No agent has used a workstation in this project yet."), 404 (`.note.warn` status: "This controller has no workstations endpoint (404)."), other errors (`.note.bad` alert with Retry), `NoProject`. |
| Footer chips | `lib/workstations.js` `parseFooterLine`, `splitShellFooter`, `footerChips`; `ToolCallRow.svelte` | For `managed_shell`, a valid last line `[terminal NAME · cwd … · env +N · venv … · exit N]` becomes chips on the collapsed row (terminal, cwd, env, venv, exit with tone) and is removed from the terminal body. A malformed or non-final footer is not parsed and stays in the output. Raw is unchanged (exact output). The summary `aria-label` includes the chip text. |
| Copy | view, `RESET_PARTS` | Per the backend owner (task99): installs persist under `/usr/local`, `/opt` and the agent home; with the fallback only the home persists. |
| CSS | `web/src/style.css`, block "Workstations (M770)" | Tokens only, no shadows, no raw z-index. Reset row is one column at 760px or less. |
| Docs | `DESIGN.md` (Ops group row, M770 rule), `web/test/browser/README.md` | |

## Backend facts the UI follows

- Contract: `GET /api/workstations?project=<id>` → `{workstations: [...]}`; reset body `{part: 'home'|'overlay'|'all'}`; snapshot returns `{id}`.
- Backend owner confirmed on IRC: the footer format matches; GET needs viewer; reset and snapshot need admin, and `workstations` is being
  added to `minimum_role` in `server.rs`.

## Commands and output

```
$ cd web && npm test
ℹ tests 321
ℹ pass 321
ℹ fail 0

$ npm run build
✓ built in 1.10s
$ git checkout -- web/dist && git clean -fdq web/dist     # dist left unchanged
```

Browser suite (only m770, per the host RAM limit), against a scratch controller (`/arboretum/backup-test-build/release/entropy-server`,
state `/arboretum/m770-scratch/state`, one project, no cards) behind `vite preview` on port 18191:

```
$ BASE_URL=http://127.0.0.1:18191/ SUITES=m770 GREP='m770 ' SHOT_DIR=/arboretum/m770-scratch/shots node test/browser/run.cjs
# base http://127.0.0.1:18191/  writes blocked
# data: 1 project(s), open prj-1cbe2fbd-52aa-491c-839c-84a2325e508d, 0 cards (0 running), 0 sessions, 0 runs (0 live), 0 agents
# suite m770
ok 1 - m770 list: cards, quota tones, sizes, fallback badge, terminals and recent commands [desktop]
ok 2 - m770 list: cards, quota tones, sizes, fallback badge, terminals and recent commands [mobile]
ok 3 - m770 reset: part select, explanation, two-step confirm by keyboard, POST body; snapshot shows the id; a refused reset shows the error [desktop]
ok 4 - m770 reset: ... [mobile]
ok 5 - m770 viewer: reset and snapshot are disabled with the role reason, the list still reads
ok 6 - m770 states: empty, 404 and a failed read with Retry [desktop]
ok 7 - m770 states: empty, 404 and a failed read with Retry [mobile]
ok 8 - m770 chat: a managed_shell row shows the footer as chips, removes it from the output and keeps Raw exact; a malformed footer stays [desktop]
ok 9 - m770 chat: ... [mobile]
ok 10 - m770 keyboard and navigation: the rail by arrows, the palette entry and ?view=workstations; 360px has no sideways overflow [desktop]
ok 11 - m770 keyboard and navigation: ... [mobile]

# total 11  pass 11  fail 0  skip 0
```

## Test coverage

- Unit (`web/test/workstations.test.js`, 8 tests): byte formatting, quota math and the 80/95% thresholds, unknown and no-quota states,
  percent text, mapping and sorting (records without an agent dropped, bad fields unknown), paths, reset parts, exit text and tone, footer
  parsing (full, partial, negative values, malformed: missing `terminal`, unknown key, duplicate key, non-numeric env or exit, no closing
  bracket, the non-zero-exit hint line), `splitShellFooter` (only a final valid line is removed), and chips. `test/auth.test.js` counts 18
  admin areas.
- Browser (`suites/m770.cjs`): listed above. Mobile is 360x800; every mobile test runs `noOverflow`.

## Screenshots

`/arboretum/m770-scratch/shots/`: `m770-list-{desktop,mobile}.png`, `m770-actions-{desktop,mobile}.png`, `m770-404-{desktop,mobile}.png`,
`m770-chip-{desktop,mobile}.png` (collapsed row with chips), `m770-chat-{desktop,mobile}.png` (expanded, Raw).

## Files

Changed: `DESIGN.md`, `web/src/App.svelte`, `web/src/components/ToolCallRow.svelte`, `web/src/lib/auth.js`, `web/src/lib/nav.js`,
`web/src/lib/prefs.js`, `web/src/style.css`, `web/test/auth.test.js`, `web/test/browser/README.md`, `web/test/browser/lib.cjs` (VIEWS, 404
probe), `web/test/browser/run.cjs`, `web/test/browser/suites/alignment.cjs`, `web/test/browser/suites/views.cjs`.
New: `web/src/components/WorkstationsView.svelte`, `web/src/lib/workstations.js`, `web/test/workstations.test.js`,
`web/test/browser/suites/m770.cjs`, this file.

## Caveats

- Built against mocks; there is no live read-only test or WRITE test yet, because the endpoint does not exist on any controller. Add them
  when the backend lands.
- Only the m770 browser suite was run (host RAM). `views.cjs` and `alignment.cjs` now include the new view but were not run here.
- The workstations list is read on open, on project change and on Refresh; it is not polled.
- An unknown `overlay_available` (field missing) shows no badge.
