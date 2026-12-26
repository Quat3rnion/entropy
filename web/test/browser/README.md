# Browser test battery

Playwright (`playwright-core`) tests that drive headless Chromium against the built UI.
Run from `web/`. The runner uses Cargo to generate the route catalogue and
workflow fixtures in `../target/entropy-contracts/`. The scratch script
builds the panel in `../target/entropy-web/` unless you set `SKIP_BUILD=1`.

```
npm run test:browser                                   # BASE_URL, default http://127.0.0.1:18091/
BASE_URL=http://192.168.50.87:8081/ npm run test:browser   # live host, read-only
test/browser/scratch.sh                                # build, start a scratch controller, seed it, run (writes blocked), stop
WITH_WRITES=1 test/browser/scratch.sh                  # then also run the WRITE tests (second pass, ALLOW_WRITES=1)
```

## Safety: writes are off by default

Every context aborts non-GET `/api` requests and the test fails if one is attempted. Tests that
show error or accepted states mock the response in the browser (the shared fake controller, see below), so the server is
not touched. Set `ALLOW_WRITES=1` only for a scratch controller. `seed.cjs` writes through the
API and must only target a scratch controller.

## Shared fake controller

Suites do not call `page.route` for `/api`. They register fixtures through `fake-controller.cjs` by operation: the method and
path template of the controller's route catalogue (`target/entropy-contracts/openapi.json`).

```
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm729');
fake(t.page).route(['GET /api/queue', 'DELETE /api/queue/{id}'], r => json(r, ...));
fake(t.page).route({op: 'GET /api/model-routes/{key}', params: {key: 'orchestrator'}}, handler);
fake(t.page).route(['GET /api/board'], handler, {url: /\/api\/board\?/});   // narrowed to a query or one ID
fake(t.page).unroute(['GET /api/queue', 'DELETE /api/queue/{id}']);         // the same operations as the route call
```

Rules:

- An operation that is not in the catalogue fails at registration. A page request for an `/api` path that is not in the
  catalogue fails the test, also when no fixture answers it.
- Every fake response is validated with ajv against the operation's response schema. Object schemas are closed: a
  missing required field, a wrong type and an extra field fail. A status or content type that the operation does not
  declare fails. The failure names the suite (`m729 via orchestrator` for a helper of another suite file), the operation
  and the JSON path, and it fails the test even with `allowErrors`.
- Schemas that the catalogue leaves untyped (`{}`) accept any JSON value.
- `catalogue-gaps.json` lists the fields and media types that the controller sends but the catalogue does not declare yet.
  Each entry cites its Rust source. `npm test` fails when the catalogue declares an entry, so remove it then.
- `route.continue()` and `route.fallback()` go to the next handler and then to the harness write guard, so the read-only
  rule still applies. `route.fetch()` with a non-GET method fails unless `ALLOW_WRITES=1`.
- `npm test` (`test/fake-controller.test.js`) fails when a suite calls `page.route` for `/api` directly.

## Pointing it at a scratch controller

`scratch.sh` does it for you (controller binary from `ENTROPY_BIN`, default
`../target/release/entropy-server`; web server is `vite preview` with an `/api` proxy). By hand:

```
TMPDIR=<dir> ENTROPY_STATE_DIR=<dir> ENTROPY_LISTEN=127.0.0.1:18090 entropy-server &
ENTROPY_CONTROLLER=http://127.0.0.1:18090 npx vite preview --host 127.0.0.1 --port 18091 --strictPort &
SEED_API=http://127.0.0.1:18091/api node test/browser/seed.cjs
BASE_URL=http://127.0.0.1:18091/ npm run test:browser
```

Keep scratch files off `/tmp` on this host (use `/arboretum`).

## Environment

| Variable | Meaning |
| --- | --- |
| `BASE_URL` | Page origin. Default `http://127.0.0.1:18091/`. |
| `PROJECT_ID` | Project to open. Default: the project with the most cards. |
| `ALLOW_WRITES` | `1` lets non-GET `/api` requests through. |
| `CHROMIUM_PATH` | Chromium or chrome-headless-shell. Default: the newest `~/.cache/ms-playwright/chromium_headless_shell-*`. |
| `SHOT_DIR` | If set, tests save screenshots there (and `FAIL-*.png` for failures). |
| `GREP` | Run only tests whose name contains this text. |
| `SUITES` | Run only these comma-separated suite names (the filenames without `.cjs`). |
| `REPORT` | Write a JSON report to this path. |

Tests that need data the controller does not have (running cards, sessions, runs, agents, more than
one project) are reported as `SKIP` with the reason. They are not counted as passes. The live host
has no sessions or runs, so populated session and run behaviour needs the scratch controller.

## Workflow tests

`suites/workflow.cjs` covers the kanban workflow UI (triage, todo, archived lanes; specify, block, unblock, request changes,
reopen review, complete, archive, contract, links). The read-only tests render the states the seed creates (`seed.cjs` makes a
card in every state). The tests named `WRITE ...` create their own cards through the API and need `ALLOW_WRITES=1`; they are
skipped otherwise, and `scratch.sh` runs them in a second pass only when `WITH_WRITES=1`. Never run them against a controller you keep.

The seed needs a controller where `POST /api/cards/:id/<operation>` reaches the typed handlers. Reading the board also runs the
dispatcher's promote step, so a todo card without an open parent becomes ready on the next read; tests ask the controller for the
current status instead of trusting the list read at start-up.

To check that the seed works with only one dispatch slot, use
`ENTROPY_CAPACITY=1 SEED_ONLY=1 test/browser/scratch.sh`. This starts a scratch
controller and checks that seeding succeeds. It does not start Chromium.

## Explorer, kanban and graph tests

`suites/explorer.cjs` covers the Files view, the directory picker, kanban columns, drag and keyboard moves, section management and
the dependency graph. The Files and picker tests need `ENTROPY_FS_ROOTS` on the controller and an enrolled directory; `scratch.sh`
creates fixtures under `$SCRATCH_DIR/fs` (a Git checkout with a large file, a file with fake secrets, a binary, names with spaces)
and passes the roots. Without them the tests are `SKIP` (`needs fs`, `needs directory`). The board opens in List mode in the battery
unless a test sets `boardMode: 'kanban'` or `'graph'`. Move refusals are mocked in the browser with `page.route`; only tests named
`WRITE ...` change controller data. `SERVE_ONLY=1 scratch.sh` starts and seeds the stack and waits, for manual checks.

## Markdown and navigation tests

`suites/markdown.cjs` mocks agent output in the browser (transcripts, injections, notes, artifacts, traces) and checks structure, the hostile
HTML payload (nothing may run: `window.__pwned` stays undefined), link rules, the source toggle, the plain-text fallback and redaction. One
`WRITE` test saves a note on a scratch controller. `suites/navigation.cjs` covers the rail project switcher (more than one project is
mocked), landmarks, headings, skip links, Back and Escape order, duplicate controls and 360px. Transcript tests need a session; the live host
has none, so they are `SKIP` there.

## Management tests

`suites/management.cjs` drives Providers against a small stateful fake of the controller installed with `page.route`, so the read-only pass
writes nothing. Two `WRITE` tests use the real endpoints on a scratch controller (the controller must be built from efc303c or later). The same
suite covers the M7.8 fixes: link spaces and entity decoding, Source mode of JSON output, and focus with no project list. On the live host
(older controller) `/api/providers` and `/api/extensions` answer 404; the harness ignores only those 404 console lines and the UI shows the error.

## Orchestrator tests

`suites/orchestrator.cjs` covers provider presets and inline keys, tool permissions and approvals, the Chat view and agent scopes. Controller answers are mocked with small stateful fakes
(`page.route`), so the read-only pass writes nothing; opening Chat only reads (`POST /api/chat` is sent only when the operator sends a message or first types `/`). The `WRITE` tests and the
two real-data reads (`needs m79`, `needs seed79`) need a scratch controller built from 991fd79 or later; `seed.cjs` adds a global agent with a project override, a tool policy and pending approvals.
Combos that sit low on the page are scrolled into view and given a moment before they are opened, because a scroll event that arrives after the list opened closes it by design.

## Console tests

`suites/console.cjs` covers the Chat console surfaces and header, tool and action cards, the activity rail, `@tool` completion, output speed (tok/s) in Chat, Usage and the footer, and the 360px layout. `suites/uploads.cjs` (M7.11) covers the slim header, the `+` menu, uploads by picker, drop and paste against a stateful mock of `/api/chat/attachments`, limits, Office choice, inline chips, preview, reversible removal, references, keyboard rules, the floating decode speed and 360px; one WRITE test uses the real endpoints of a scratch controller built from 2e58c9a or later (skipped when `GET /api/chat/attachments` answers 404). `suites/routing.cjs` (M7.12) covers model route CRUD with fallbacks (stateful mock of `/api/model-routes`), the chat model selector, `model` and `error` on chat turns, the provider `protocol`, and one WRITE test against a controller that has model routes (skipped when `GET /api/model-routes` answers 404). `suites/memory.cjs` (M7.13) covers the Memory view against a stateful mock of `/api/memory/*` (map, list, filters, recall, chains, entry and link CRUD, keyboard, 360px), the provider live test and model refresh, discovered models in the route editor and the removed chat note; its WRITE tests use the real memory and provider endpoints of a scratch controller built from 10dbef5 or later (skipped when `GET /api/memory/stats` answers 404).

`suites/settings.cjs` (M7.14) covers Authentication, Schedules, Notifications, extension configuration, and Runtime against stateful mocks, plus one WRITE test on a controller that has `/api/schedules` (skipped when it answers 404). `suites/ui-auto.cjs` checks that the plan reviewer is read-only and that review requests do not send a name. `suites/m791.cjs` checks the typed recipe form and the run and schedule controls on desktop and mobile with the `fixture-report` recipe from `scratch.sh`.

`suites/alignment.cjs` audits every page, tab and Control Center panel at desktop, tablet and 360px: companion controls in one row must have the same height, responsive table cells carry a label, the Control Center nav keeps its groups, rule rows keep a column grid, and nothing overflows. Controller answers are
mocked (it reuses the fakes exported by `suites/orchestrator.cjs`); the `needs tools` tests and the WRITE test use the real controller (5938ccc or later). The `send` helper waits until the composer is
cleared, because Enter while a request is in flight is ignored by design.

## Layout

`lib.cjs` harness and geometry helpers, `run.cjs` entry, `seed.cjs`, `scratch.sh`, and `suites/`:
`stacking` (rectangles, topmost sampling, z-order, `--chrome-h`), `picker`, `ids`, `evidence`
(`not_run`, unavailable, visible errors), `views`, `a11y` (keyboard, focus, reduced motion, 360px),
`enrollment`, `workflow`, `explorer`, `markdown`, `navigation`, `management`, `orchestrator`, `console`, `uploads`, `routing`, `memory`, `settings`, `alignment`. The z-index scale is documented at the top of `src/style.css`.

## Skills, MCP servers, Plugins and coherence (M7.15)

`suites/catalog.cjs` covers the Skills and MCP servers pages (Installed and Browse), the consent copy, the untrusted-import flow, connect failure and success, per-tool access and the naming of the product.
`suites/coherence.cjs` covers Plugins (grant dialog, receipts, emit), Memory dream restore, the Get started checklist, saved and unsaved permissions, and the Control Center scope badges.
Both mock the controller with `page.route` (registry calls never reach a third-party site), so the read-only pass writes nothing. WRITE tests need a scratch controller built from 1b1ce71 or later; the MCP one starts
`fixtures/fake-mcp.cjs` as a real stdio server. The live pass (`BASE_URL`) only reads: it checks the index status against `/api/registry/stats` and that the pages load.

## GitLab (M7.17)

`suites/forge.cjs` covers the GitLab view, the GitLab section of the card inspector and the board forge badges. It mocks the controller's forge routes with `page.route`, so the read-only pass writes nothing and never contacts GitLab. `scratch.sh` starts the controller with `ENTROPY_GITLAB_API` pointed at `127.0.0.1:${GITLAB_MOCK_PORT:-18094}` and a scratch-only token in `ENTROPY_SCRATCH_GITLAB_TOKEN`. The WRITE test starts a fake GitLab on that port and drives settings, import, link, comments and sync end to end. The live pass reads the real settings and links and shows Test connection exactly as the controller answers it.

## Git (M7.18)

`suites/git.cjs` reads the scratch controller's real fixture checkout (`scratch.sh` commits a history with fixed dates). Mocks are used only for states that a read-only pass cannot make: remote branches, a dirty switch, an unmerged refusal, a conflicted stash, and a dirty worktree. The `WRITE git` test changes the real checkout end to end: branch create, switch and delete, stashes, and a card worktree. It leaves the checkout clean. The alignment layout guard also opens a commit, the branches and the stashes at every viewport.

## Popup notes and the audit (M7.25)

`suites/m725.cjs` covers `InfoNote.svelte`: mouse hover with a delay, click, touch tap (a separate `hasTouch` context at 360px), Enter and
Space, Escape (focus stays on the trigger), a press outside and blur; every Chat note opens inside the viewport at 360px and desktop; a
sample of views carries "About ..." notes. It also covers stalled running cards: the job strip (warning tone, no pulse), the list's stalled
badge with its reason in a note, and the inspector's two-step Release (`POST /api/cards/:id/release`, mocked with `page.route`). The live
read-only test compares the chat route note and the stalled marks with `GET /api/model-routes`, `/api/runs` and
`/api/projects/:id/stalled`. Explanations now live in popups, so other suites read their text with `textContent()` or `innerText()`
and never wait for them to be visible.

## Streamed chat (M7.26)

`suites/m726.cjs` covers the streamed chat over `POST /api/chat/stream`. `page.route` delivers a body in one piece, so the test replaces
`fetch('/api/chat/stream')` in the page with a `ReadableStream` it feeds one SSE event at a time (`window.__sse`); nothing reaches the
controller's chat. It checks incremental deltas and the caret, Thinking (live, collapsed after the answer starts, keyboard toggle), tool rows
(spinner, order, expand, error tone, truncation), approval cards (approve and deny are mocked with `page.route`), Stop (the fetch is aborted),
auto-scroll with Jump to latest, code block Copy and table scrolling, Model busy and stream errors, and 360px. The live test only opens Chat.
`fakeChat` in `suites/orchestrator.cjs` answers `/api/chat/stream` with one `done` event built from the same reply as `/api/chat`, so the
older chat suites see the same turns.

## Transcript-first chat and context meters (M7.27)

`suites/m727.cjs` covers the slim chat: one header row with no form fields and nothing between it and the transcript, the composer toolbar
(model and route picker, attach, meter, Send), the picker popover by keyboard, the context meter (`GET /api/context` mocked; `event: context`
fed through `window.__sse` as in m726) with its neutral, warning and error tones, the estimated `~`, an unknown window and the session scope,
the board's compact meters from one mocked `GET /api/projects/:id/context` (kanban and list), the inspector Context row, and 360px. The live
test reads the project's real chat snapshot and checks the meter label. The session and model selects now sit in `ChatPop` panels:
`H.openCombo` and `H.pick` open the panel that holds a hidden combo (`H.reveal`), and `H.modelPop`, `H.sessionPop` and `H.startRecorded`
open them by hand.

## Tool calls (M7.28)

`suites/m728.cjs` covers `ToolCallRow`: summaries per builtin and no raw JSON by default (no `{"` in visible text), the expanded views (read
as numbered code with a language, shell as a terminal with the exit status, board_inspect as a table, edit as a diff), Raw with the exact JSON
and Copy, long output with Show all, approvals and actions behind Raw, a recorded chat session (tool rows inside the answer; legacy plain and
malformed entries), the card transcript in the inspector (`GET /api/cards/:id/transcript` mocked: run picker, older run by `?session=`, Never
ran, an inline error), the Sessions view, keyboard (Enter opens a row, Tab reaches Raw and Copy) and 360px. The stream is fed through
`window.__sse` as in m726. The live test opens a recorded chat session when the project has one, and compares one card's transcript state
with the controller. Tool rows now hide their output until expanded, so older suites click `.tcall summary` before they read the output.

## Zen mode and queued items (M7.29)

`suites/m729.cjs` covers Zen mode: the header toggle (`aria-pressed`, stored in `entropy.operator.v2`, kept across a reload, keyboard and
palette), one collapsed line per run of thinking and tool calls (`[data-zen-work]`, `Working…` with a spinner while the turn streams, error
tone and "1 error"), expanding a line to the usual rows with Raw, approvals, Model busy, stream errors and Stop staying visible, a recorded chat
session, the card transcript and the Sessions view following the same setting, Zen off rendering the same DOM as before, and 360px. The stream
is fed through `window.__sse` as in m726. It also covers the queued items on Providers (`GET /api/queue` with `items`, `GET /api/schedules`
and card lists mocked; `DELETE /api/queue/:id` mocked, so writes stay blocked): drain order, names resolved from schedules and cards, a failed
card read, the two-step Cancel by keyboard, a refused Cancel at the row, and the empty state.

## Panel sign-in (M7.30)

`suites/m730.cjs` covers optional sign-in. The read-only tests mock `GET /api/auth/state` (and the login, logout and refusals they need)
with `page.route`: the sign-in screen in place of the app (360px, keyboard only, a wrong password inline), a 401 while the app runs (the
screen comes back and keeps the view), a viewer (admin and operator actions disabled with an "About why ... is disabled" note, a 403 shown
in the normal error note, the header menu by keyboard, Sign out), and Control Center, Access for no user, an owner, `env_forced` and a
non-owner. The live test reads the real `GET /api/auth/state` and checks the gate against it. The `WRITE` test needs a scratch controller
with **no user**: it creates the first owner, which closes `POST /api/auth/setup` for good, so never run it against a controller you keep.
It turns sign-in on, adds a viewer, signs in as the viewer in a second context, gets a real 403, signs out, has the last-owner removal
refused (409), removes the viewer and turns sign-in off again. Other suites assume sign-in is off.

## Operator interactions and openui-lang (M7.31)

`suites/m731.cjs` covers the interaction tooling. Answer text with ```` ```openui-lang ```` blocks is fed through `window.__sse` (as in
m726): every component draws, a parse error shows its source, Tabs and the radio work by keyboard, a Button sends one chat message with the
block's values, and Buttons in several Cards are collected (Send choices sends early). The interactions API is a stateful mock
(`page.route` on `/api/interactions*`), so answers, declines and secrets never reach the controller: a question answers by keyboard and
another declines; a render `ui` page answers with its button; an `html` page runs with `sandbox="allow-scripts"` only and the CSP first,
cannot read `parent.document` or storage, sizes itself and submits through `window.entropy.submit`; a secret is saved and its value is in no
field or DOM text afterwards; Zen keeps the cards visible; a recorded `interaction` entry is read by ID. The board test mocks a blocked card:
the inspector shows its pending question and "eligible again" after the answer, the header Inbox counts and links (Escape returns focus),
and the card transcript shows the entry. The browser tool row shows a mocked `/api/screenshots/:id` image. The live test only reads
`GET /api/interactions` and compares the Inbox count (the empty state when nothing waits). `GET /api/interactions` answers 404 on older
controllers; the harness ignores that console line.

## Chat images (M7.32)

`suites/m732.cjs` covers images in the chat. A real PNG is made in the test and served through `page.route` for
`/api/attachments/:id/content`; `/api/chat/attachments` and `/api/attachments/:id` are a stateful mock, so nothing reaches the
controller. It checks that an upload is sent as `attachment_ids` with no path text (the intercepted body), the 160px thumbnail under the
user message, a reloaded session that rebuilds thumbnails from its `attachments` entry (a text file as a chip, a removed file), the
lightbox (arrows within one message, Tab trapped, Escape and a press outside, focus return), `attachment:` images in an answer and no
request to an external image host, generated and screenshot tool rows (the screenshot uses `attachment_id`), the Zen thumbnail strip,
the loading skeleton with the final natural size, "Image unavailable" for 404 and 500, and 360px. The stream is fed through
`window.__sse` as in m726. `suites/uploads.cjs` now expects `attachment_ids` instead of `attachment "name": /path` text.

## Workstations (M770)

`suites/m770.cjs` covers the Workstations view (Ops) and the `managed_shell` terminal footer. `GET /api/workstations` and the reset and
snapshot writes are mocked with `page.route`, so the read-only pass writes nothing. It checks the agent cards, the quota tones (ok, warn at
80%, bad at 95%), the sizes, the "Overlay unavailable: sandbox fallback" badge, terminals and recent commands, the session link, the two-step
reset with its part select (the POST body is asserted), a refused reset in the row, the snapshot ID, a viewer (disabled with the admin
reason), the empty, 404 and error states, the footer chips in a recorded chat tool row (removed from the output, kept in Raw; a malformed
footer stays), the rail, palette and `?view=workstations`, Tab order and 360px. `GET /api/workstations` answers 404 on older controllers;
the harness ignores that console line.

## Conversations (M775)

`suites/m775.cjs` covers agent messages and the Conversations view. The chat stream is fed through `window.__sse` (as in m726).
`GET /api/messages`, `GET /api/messages/threads` and `GET /api/agents` are a stateful mock, and `POST /api/messages` is mocked; the test
reads its multipart body (metadata first, `reply_to` only for a reply, the file part). It checks live and reloaded message lines (route,
sent and received tint, Markdown, the six-line clamp with "more", files with the download link and the inbox path, "reply to #id", Raw of the
`agent_message` call), batch pairing (each message goes to the earliest pending call; `join` is a muted system line), read state (`read_by`
lists only readers; `✓ delivered`, `✓✓ 1/3 read`, `✓✓ read`, "time unknown"), Zen folding (`· 2 messages`), the card transcript with a
child-card block (`~` usage, result, Open card), the inspector and session Conversations tabs, the Ops view with filters, a nested thread,
the operator reply, a refused send, the thread-endpoint 404 fallback, a read error, a viewer, and 360px by keyboard.

## Tool call families (M7.34)

`suites/m734.cjs` renders every tool family from real outputs captured on a scratch controller (`test/fixtures/tool-outputs/*.json`;
`capture/README.md` there says how to capture them again). Each fixture goes through `window.__sse` as a `tool_call` and a
`tool_result` (as in m726); attachment and screenshot images are served by `page.route`, so the pass writes nothing. It checks the row
anatomy (family icon and accent, status, summary, chips), keyboard expand, Raw exactness against the captured output, the per-family
bodies (failing tests first, diagnostics by severity, grep highlights, git groups, web cards, memory changes, MCP content types), side by
side diffs at desktop and unified only at 360px, honest empty and error states, Zen folding, and no sideways overflow at 360px. A row
holds one `summary`; tests use `row.locator(':scope > summary')`.

## Themes (M7.35)

`suites/m735.cjs` covers the theme engine. It switches every built-in theme with the palette command ("Theme: <name>", keyboard
only), checks every token on `:root`, the page background and the Files family accent, and saves a chat and a board screenshot per theme
(`m735-<id>-chat.png`, `m735-<id>-board.png`; the chat turn is fed through `window.__sse` as in m726). Follow system uses
`page.emulateMedia({colorScheme})`. The no-flash checks hold the app bundle back with `page.route` and read the page right after
the document loads, so only `public/theme-init.js` can have set the theme. It also covers export and import (a download and the pasted
file give the same tokens; a bad file lists every error), the editor (an inline contrast warning, the preview painted with the draft,
an invalid value, the confirm below AA, the AAA block for a high contrast theme), the header switch, and 360px by keyboard. Themes
live in `localStorage`, so the suite writes nothing to the controller.

## Projects page and grouped sessions (M7.36)

`suites/m736.cjs` covers the Projects page and Sessions grouped by project. `GET /api/projects/summary`, `GET /api/stats` and
`GET /api/sessions` are mocked with `page.route`, so the read-only pass writes nothing. It checks the rows (folder, branch, dirty and clean,
status chips, running, stalled, sessions, waiting requests, sandbox; unknown is never 0), the lazy 7-day cost (one stats request per row on
screen, partial and failed costs), the toolbar alignment, search, sort and the browser-only archived filter, a status chip and a row that
open the board, the rail's All projects link, keyboard and the palette, the 404 fallback, an error with Retry and the empty state with the
create form open, the grouped sessions (order, counts, nested children with the subagent badge, collapse by keyboard, project filter) and
the flat switch kept across a reload. The live test compares the rows with the real summary. Create, enroll and clone moved to the Projects
page, so `t.openCreateForm()` opens that page and `t.createForm()` is the form's panel.

## Chat density (M7.37)

`suites/m737.cjs` covers the Comfy / Compact chat density. The stream is fed through `window.__sse` (as in m726); card and session
transcripts and an image are mocked with `page.route`, so the pass writes nothing. It checks the header toggle (`aria-pressed`, stored as
`chatDensity` in `entropy.operator.v2`, kept across a reload, apart from the board `density`), the palette entries and Control Center →
Display; that Comfy markup equals the snapshots in `test/fixtures/m737-comfy-live.html` and `m737-comfy-recorded.html` (ids, times and
durations normalised); the compact metrics for 12 short turns (rows per viewport against Comfy, line height, one line per message, no
card border, background, padding or radius, an aligned text column, nick colours and `>` / `*` markers, a hairline between turns); inline
blocks under the text column (thinking, a one-line tool row, a subagent, a message row, an approval, an image thumbnail), a hanging indent,
Zen on top; 360px (time visually hidden but kept in `<time>` and the title, a narrow nick column, no overflow) and the keyboard; nick
contrast in Entropy Night and Catppuccin Latte; and the card and Sessions transcripts. The snapshots were recorded from the build before
this change (the tracked `web/dist` of main 411fa21). Record them again only when the Comfy layout changes on purpose:
`M737_RECORD=1 GREP='m737 comfy' npm run test:browser` against that reference build.


## Celebrate completed cards (M7.38)

`suites/m738.cjs` covers the fireworks. `GET /api/board` is passed through `page.route` with chosen cards forced to a status, so a test
moves a card to done between two polls and nothing is written to the controller. The harness stores `celebrate: false` in
`entropy.operator.v2` for every test (other suites never animate); a test sets `celebrate: true` in its definition to turn it on. It
checks the canvas (fixed, `--z-celebrate`, pointer-events none, the viewport size, the device pixel ratio cap, pixels drawn) and the toast
("Card done: <title>", polite, a link that opens the card), a real click on a row under the running show, removal after the show, a card
already done at load, two cards in one read (one show, four bursts, "2 cards done"), reduced motion (toast only), a hidden tab (no show),
the setting off and Control Center → Display by keyboard (kept across a reload), Firehouse Night, and 360px. A page-side
`MutationObserver` counts the shows (`window.__fw`).

## Rule pickers and Providers copy (M7.40)

`suites/m740.cjs` covers `RulePicker.svelte` and the Providers notes. `GET /api/tools`, `GET /api/mcp`, the permissions, agents,
profiles and providers routes are mocked with `page.route`, so the pass writes nothing. It checks the tool pattern picker on Tool
permissions (grouped list, type to filter, "Use pattern" with its matches, keyboard choice, saved rules sent back unchanged), the MCP
server and MCP tool name fields, the probe, a missing (404) and a failed tool list with Retry, the agent tool allowlist (chips, names
that are not listed, Backspace, the exact saved list), the profile tool rule rows with the JSON switch, and the Providers page: no
HTTP status, API path or cipher name in visible text, the warnings kept, and the detail in Details disclosures. `M740_BEFORE=1
GREP='m740 providers: visible'` saves only the full-page Providers screenshot (used for the before image).
The `m740 providers layout` test covers the restructured page: configured providers only, the Add provider picker (badges, search, keyboard, Escape), and the setup each entry opens. Other suites open the form with `H.addProvider(t, presetId | 'custom')` from `suites/orchestrator.cjs`.

## Pill tab rows (t_6310847e)

`suites/pillnav.cjs` covers the segmented pill tab rows. A row whose tabs fit is vertically centered with the track's symmetric 2px and
no dead bottom gap; a row narrowed until it scrolls carries `.overflowing` (set by `lib/overflow.js`), keeps the 8px overlay-scrollbar
room (GitHub issue #3) and keeps every label inside the track; the card inspector's wrapped drawer rows keep 2px and wrap into rows.

## Worker sandbox control (t_cec49131)

`suites/sandbox-mode.cjs` covers the worker sandbox control in Control Center → Project workflow. The read-only pass mocks
`GET`/`PATCH /api/projects/{project}/settings` with a fake that merges a partial `sandbox` object and echoes the merged
settings back, like the controller: it checks the saved values show in the pickers, one partial PATCH for mode and network,
the echo confirmation before success, the keyboard path, the viewer and operator gating, the unavailable
state, a rejected save, and unsaved edits surviving a board poll. The `WRITE` test uses the real scratch controller: it
switches a project from required/none to off/host through the UI, reads the settings back to prove persistence, and checks
the read-only row on the Projects page shows the same posture.

`suites/effective-sandbox.cjs` covers the setting that applies now (`effective_sandbox`) in the same panel: each reason of the controller,
refused commands, an older controller, the warning before a save, the links to the cause, and that the answer of the save is used when the
next read fails. The `WRITE` test sets the project offline on the scratch controller and checks the panel against the real answer.

## Workspace checkout (opt-in)

`SUITES=checkout WITH_WRITES=1 test/browser/scratch.sh` runs `suites/checkout.cjs`: it saves files and opens real host terminals in the
fixture checkout. The controller allows these only to a signed-in administrator or a direct loopback page, so for this suite
`scratch.sh` makes the controller serve the built panel itself.

## Automatic retry

`suites/auto-retry.cjs` covers the Automatic retry control in Control Center → Project workflow and the card history labels of
`auto_retry.unblocked` and the `publish.base_*` events. The settings routes are a stateful mock that also sends the controller-owned
`auto_retry_mark`, so the pass writes nothing. It checks the default (off), the note while auto-dispatch is off, one PATCH that holds only
`auto_retry`, a refused save (the control returns to the saved value), the viewer and operator gating, and an older controller without
the field.

## Pairing code (t_d49d563f)

`suites/pairing.cjs` covers the Control Center → Connect a phone section. The section reads nothing from the controller, so
the tests need no mocks: they check the section renders with the scan code and the address text (which must be exactly the
page origin, so no token or cookie can ride along), the Copy button puts the address on the clipboard, and the loopback and
plain-HTTP notes match the origin the browser uses (both show on the scratch controller, which is http on 127.0.0.1). One
test decodes the rendered code with `zbarimg` and compares it with the expected `entropy-controller:` payload; it skips when
zbarimg is not installed.

## Board refresh stability (t_b6d47873)

`suites/refresh-flash.cjs` covers the board and the card drawer against the 5s controller poll. With unchanged data it
records every mutation (MutationObserver) inside the board panel, the goals panel and an open drawer, and fails when a watched
card node, column or drawer section is re-created or moved, when a loading, empty or unavailable state appears even briefly,
or when the drawer loses its scroll position or focused element. It proves the window spanned real polls by counting
`GET /api/board` requests. The `WRITE` test creates a card through the API, marks it ready through the API and asserts only
that card's row updates. Needs a scratch controller (the read-only pass, and `WITH_WRITES=1` for the WRITE test);
screenshots go to `SHOT_DIR` when set.

## Card forms and the board poll

`suites/poll-forms.cjs` covers unsaved input in the card inspector against the 5 s poll. Each test types or chooses a value, waits for full
polls (the board, the card and what the form reads), and then checks the value, the open form and the focus. It covers the review form, the
restore dialog, the run settings, the schedule form, the owner profile, the Links tab and a card conversation. The review tests also bring
a new attempt and a new revision while text is typed: the text stays, and nothing can be sent until the operator chooses. The composer test
checks Steer, Queue and Stop at 360x570 during a followed run. All answers are mocked, so the read-only pass writes nothing.

## Writes without an answer

`suites/unknown-results.cjs` ends a write without an answer (mocked) in the interaction cards, interface blocks, chat approvals, Stop, Tool permissions
and the configuration editor. Each view must say "Result not known", read the state again, keep the input and send nothing again.
It also covers the provider test, the model refresh, an MCP connection test and a chat message that only a proxy answered.

## A record that changed while a form was open

`suites/record-conflicts.cjs` opens each form that sends a complete stored record or its version, changes the stored record, and presses Save.
The first press writes nothing over the newer record, keeps the typed value and names what changed; the next press saves both. It also checks
that no "Request failed." message is above the note. Add a row to `FORMS` for a new form of this kind. The card run settings and the card run
budget share one record and are in `suites/run-budget.cjs`. The logic is `saveOver()` in `src/lib/editConflict.js` (`test/edit-conflict.test.js`).
