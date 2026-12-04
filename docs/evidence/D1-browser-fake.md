# D1: One shared fake controller for the browser suites

Kanban: t_38dcbfc3. Worktree: `lane/arch-d`, based on `a4a58af`.

## Result

- `web/test/browser/fake-controller.cjs` is the shared fake controller. Suites register
  fixtures by operation (method and path template from
  `crates/harness/src/server/openapi.json`).
- ajv 8.20.0 and ajv-formats 3.0.1 (the latest versions, from `npm view`) validate each
  fake response against the response schema of its operation. Object schemas are closed.
  A missing required field, a wrong type, an extra field, an undeclared status and an
  undeclared content type each fail the test. The failure message names the suite, the
  operation and the JSON path, for example
  `fake controller (m729 via orchestrator): GET /api/sessions -> 200: $[0].profile_id: missing required field`.
- An operation that is not in the catalogue fails when it is registered. A page request
  to an `/api` path that is not in the catalogue fails the test, also when no fixture
  answers it (`blockWrites` in `lib.cjs`).
- The read-only rule stays: non-GET `/api` requests fail unless `ALLOW_WRITES=1`.
  `route.continue()` in a fixture now goes to the next handler and then to the write
  guard. The second touch context in m725 now also uses the write guard.
- All 72 suites in `run.cjs` use the shared fake. Their assertions did not change.
  `npm test` fails when a suite calls `page.route` for `/api` directly, or when an
  `unroute` does not name the operations of a `route` call.

## Catalogue gaps

The catalogue does not declare some fields that the controller sends. The operator
approved option A: `web/test/browser/catalogue-gaps.json` adds them before validation.
Each entry cites its Rust source. `npm test` fails when the catalogue declares an entry,
so the file gets smaller as the catalogue is fixed. The coordinator files the crates card
for these fields and for the 357 untyped operations.

| Schema | Fields | Source |
| --- | --- | --- |
| Card | publish, waiting_on_model, waiting_on_forge, forge_block_reason, forge_unread, parent_id, owner, phone_workspace_notice | server.rs:4767-4796 `card_with_forge_wait` |
| Interaction | agent, created_at, answered_at | interactions.rs:42-48 |
| AuthSession | created_at; principal.id | auth.rs:36, auth.rs:45 (server.rs:390) |
| ApprovalDecision | agent, tool, arguments_hash, created_at, project, session, resources, remember_options | tool_permissions.rs:684-697 (server.rs:2015, 2022) |
| PluginRecord | source, config, error, installed_at, registrations; manifest.description, manifest.scope, manifest.settings | plugin_api.rs:39-48, 117-125; plugin_package.rs:49 |
| GET /api/attachments/{id}/content | 200 as image/png, image/jpeg, image/gif, image/webp | server.rs:5210-5214 |

A check of the real controller (main a4a58af, seeded scratch) validated 41 real GET
responses of typed operations (projects, cards, card detail and spending, sessions,
session detail, spending and injections, auth state, health, interactions, tool catalogue,
messaging, sign-in settings) with no failure.

## Fixtures fixed to the controller's real shape

| Operation | Wrong mock | Fix | Suites |
| --- | --- | --- | --- |
| GET /api/auth/state | no `env_forced` (and no `has_users` in m796, m797, m798) | added `env_forced: false`, `has_users: true` | m740, m766, m770, m772, m779, m780, m783, m784, m786, m787, m789, m790, m791, m792, m793, m794, m796, m797, m798 |
| GET /api/auth/state | no `route_hints` when nobody is signed in | `route_hints: null` (server.rs:4568) | m730 |
| POST /api/auth/login | `created_at: 'now'` | a date-time | m730 |
| GET and POST /api/sessions | no `profile_id` | `profile_id: 'general'` | orchestrator `SESS` (also used by alignment, console, uploads, routing, m727, m728, m729, m731, m732, m737, m766, m770, m773, m775), m724, m728, m729, m731, m736, m737, stacking |
| GET /api/sessions | no `agent`, `project`, `created_at`, `updated_at` | added | m799 |
| GET /api/cards/{id}/spending | `{}` from catch-all card fixtures | the real empty answer (`NO_SPEND` in `_shared.cjs`) | m725, m728, m729, m731, m737, m766, m773, m775 |
| GET /api/cards/{card}/run-stream | JSON `{}` with status 200 | 204 No Content, as for a card with no active stream (server.rs:5052) | m725, m775 |
| GET /api/projects/{project}/cards, GET /api/cards/{card} | no `body`, `dependencies`, `created_at` | added | m729, m766 |
| GET /api/projects/{project}/cards, GET /api/cards/{card} | `plan: null` | field left out (`skip_serializing_if`, board.rs:136) | m787, m789 |
| GET /api/projects | project without `created_at`, extra `cards: 0` | `created_at` added, `cards` removed | m733 |
| GET /api/tools/catalogue | no `input_schema` (no `description` for extension tools) | added | m740 |
| POST /api/permissions/approvals/{id}/approve and deny | `{state: 'ok'}` | `{id, state: 'approved' or 'denied'}` | m726, m773 |
| POST /api/sessions/{session}/inject | `{state: 'delivered'}` | a full Injection | m773 |
| GET /api/messaging, PUT /api/messaging/{platform}/users/{user} | no `retry_at`, no peer `platform` | added | m798 |
| GET /api/providers/oauth/attempts/{id} | no `id` | added | m797 |

## Checks

- `npm test` (web): 524 pass, 0 fail. `test/fake-controller.test.js` has 12 tests: an
  extra field, a missing field and a wrong type each fail with the suite, operation and
  JSON path; nested and `allOf` shapes are closed; undeclared statuses and content types
  fail; unknown operations fail; literal paths resolve before templates; gaps are cited and
  not stale; no suite mocks `/api` directly; every `unroute` matches a `route`.
- `npm run build`: passes. `web/dist` was restored after the build.

## Browser battery

Each suite ran alone on a fresh scratch controller (`ENTROPY_BIN` main a4a58af,
`SKIP_BUILD=1`, `WITH_WRITES=1`, ports 18590, 18591 and 18594, inside
`systemd-run --user --collect -p LimitNOFILE=65536`). The operator stopped the serial run
after 10 suites ("skip browser tests"). The other 62 suites did not run in a serial pass
after the last change.

| Suite | Read-only pass | WRITE pass |
| --- | --- | --- |
| stacking | 34 pass | none |
| picker | 9 pass | none |
| ids | 11 pass | none |
| evidence | 7 pass | none |
| views | 12 pass | none |
| a11y | 16 pass | none |
| enrollment | 7 pass | none |
| workflow | 22 pass, 7 skip | 6 pass |
| explorer | 42 pass, 3 skip | 2 pass, 1 fail (known timeout, t_2b019b8e) |
| markdown | 17 pass, 1 skip | 1 pass |
| 62 other suites | not run in the serial pass | not run |

Earlier parallel runs (4 shards at the same time, host load average 13 to 16) ran all 72
suites. The contract failures that they found are fixed above. Other failures in those
runs were timeouts, and a seed that failed with HTTP 502. The baseline run before the
migration had the same failures under the same load (orchestrator, console and explorer
WRITE, m738). A serial pass of all 72 suites is still needed before this lane is done.
