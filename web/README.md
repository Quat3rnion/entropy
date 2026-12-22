# Entropy operator UI

A Svelte 5 + Vite single-page operator console for the Entropy controller. Run these commands from `web/` with Node.js 22.12 or later:

```sh
npm ci --ignore-scripts
ENTROPY_CONTROLLER=http://127.0.0.1:8080 npm run dev
npm test
npm run build
```

The unit and browser tests use Cargo to generate controller contracts. Before you run individual test files with Node, run `npm run contracts`. The generated files go to `../target/entropy-contracts/`.

Set `ENTROPY_CONTROLLER` to the address of the running controller. Vite forwards `/api` requests to this address (default `http://127.0.0.1:8080`). For production, serve `../target/entropy-web/` and reverse proxy `/api/` to the controller on the same origin. Restrict access to trusted operators.

## Web Push

Push is off by default. Build the panel with the public Firebase web app
settings `VITE_FIREBASE_API_KEY`, `VITE_FIREBASE_PROJECT_ID`,
`VITE_FIREBASE_APP_ID`, `VITE_FIREBASE_MESSAGING_SENDER_ID` and
`VITE_FIREBASE_VAPID_KEY` (public Web Push key). Never put service account
credentials in a Vite variable. Set `VITE_ENTROPY_PUSH_RELAY_ORIGIN` to an
independently trusted HTTPS origin without a path or trailing slash. The
controller must report the same origin. The relay must accept cross-origin
JSON POST requests and OPTIONS preflights from the panel without credentials.

Serve the built panel over HTTPS. Sign in and open **Control Center →
Notifications** to enable push or mute projects for this installation.
Sign out or disable push to remove it. The Linux desktop shell blocks web
workers. Use a browser that supports Web Push instead.

For the offline browser test, use a loopback scratch controller and preview
only. These placeholders are not deployment settings. Restore the default
build after the test.

```sh
VITE_ENTROPY_PUSH_RELAY_ORIGIN=https://relay.invalid VITE_FIREBASE_APP_ID=fixture \
VITE_FIREBASE_PROJECT_ID=fixture VITE_FIREBASE_API_KEY=fixture \
VITE_FIREBASE_VAPID_KEY=AAAA VITE_FIREBASE_MESSAGING_SENDER_ID=123 npm run build
BASE_URL=http://127.0.0.1:18947 SUITES=push PUSH_FIXTURE=1 npm run test:browser
npm run build
```

## Layout

Open **Automation → Recipes** to validate, run, or schedule a recipe in
the selected project. See [Recipes](../docs/recipes.md) for the TOML format.

Open **Automation → Hosts** to register a trusted SSH host, schedule health
probes, or review the dry-run plan and approve an apply. Sign-in must be on
to manage hosts. Host output is in the run's card evidence.

Open **Control Center → Profiles** to create a specialist and grant access
to approved skills and stored secret references. Select a profile in the
chat header, or start a message with `@ProfileName` and confirm the switch.
The transcript stays. The next turn uses the selected profile's memory.
Set the owner profile in a card's Overview, or select a profile for a prompt
schedule. General keeps the existing settings and memory. Once a controller
has a specialist, it requires isolation for worker commands to protect
profile data.

The look follows the Model Brewery workbench (`docs/visual-direction.md`): IBM Plex Sans (self-hosted through `@fontsource-variable/ibm-plex-sans`), a purple-tinted dark palette (Entropy Night) with a light theme of the same geometry (Entropy Day), 23 more built-in themes and custom themes (M7.35, `src/lib/themes.js`; see `DESIGN.md`, Theme), flat bordered panels, no general shadows, and `--s-1..--s-6` and `--r-sm..--r-pill` tokens in `src/style.css`.

- Sticky translucent header, one row at every width: Menu (760px or less), brand mark, the current project, the current view's name, a text connection status measured from `GET /api/health`, and a Dark or Light segmented control, all in one row (M7.11). **Dispatch** and **Commands** (`Ctrl K` still works) moved to the left sidebar. When cards are running or sessions are live, an active-job strip sits under the header. It holds no view tabs and never scrolls sideways (M7.18).
- Left rail navigation (M7.18, `RailNav.svelte`): every view in four groups (Work, Code, Intelligence, Ops; `NAV_GROUPS` in `src/lib/nav.js`). The current view has `aria-current="page"`. The nav is one tab stop: arrows move, and Enter opens a view. At 760px or less it is in the rail drawer that Menu opens. The palette lists the same views. See `../DESIGN.md`, Navigation.
- Left rail: the project switcher (searchable list with name, short id, Current marker, directory and remote hints, arrow-key navigation, Enter opens; create, enroll and clone sit in the same panel), cards in work, sessions (pinned first). The header shows only the current project and moves focus to the rail search. The view is in the address (`?view=`), so Back and Forward move between views; switching project does not add history entries. Central work area: a vertical stack of `.panel` sections with dense tables that reflow to labelled blocks at 640px. Right drawer: card inspector with Overview, Workspace, Patch, Checks, Activity, Delegation, Publish and Knowledge tabs. On narrow screens the rail is a slide-over and the drawer is a full-screen sheet.
- Health footer: controller round trip, board read age, visible error count, live sessions and cache read share, with green, amber and red thresholds (`THRESHOLDS` in `src/lib/format.js`). These are interface thresholds, not controller policy.
- Control Center keeps configuration only, in four groups with a scope badge each: Controller (Global), Models and agents (Global and project), Project, and This browser (Browser only, including this tab's action log). Skills, MCP servers and Plugins are pages of their own in the main navigation. Security shows connection state, that the page holds no credential, that the controller enforces trust, and the log redaction policy.
- `Ctrl+K` (or `Cmd+K`) opens a command palette. `/` focuses search. `Esc` closes the drawer, rail or palette. Arrow keys move between rows and tabs.

Session pin and archive marks are browser preferences only; the controller has no endpoint for them. The activity feed polls per-card events every five seconds; there is no push stream. The usage ring shows cache read share because `GET /api/usage` reports no context window size. Action receipts live in memory for the tab.

M7.6 views. The Board has a Kanban, List and Graph layout switch (saved as `boardMode`). Kanban columns are the project's sections (`GET /api/projects/:id/sections`); with none saved, one default column per status is shown and labelled as not saved. A card moves by drag or by keyboard (Space to pick up, Left and Right to choose, Space to drop, Escape to cancel) or from the Workflow tab. The move is optimistic, goes through `POST /api/cards/:id/move`, and rolls back and shows the controller error when the controller refuses it. The controller owns the status rules, so most drops are refused. Section create, delete and rename (delete then create) are in the Sections panel; there is no reorder endpoint. The Graph layout draws dependencies as SVG connectors (no library), with pan, zoom and notes for cycles, missing parents and hidden connectors. The Files view lists the enrolled directory (`/api/fs/project`) and previews files (`/api/fs/read`) with truncation and redaction marks. Enroll and relocate choose a directory with a browse dialog (`/api/fs/roots`, `/api/fs/browse`); no path is typed. Names with spaces or special characters cannot be read because the controller does not decode query values; the UI marks them. Evidence: `docs/evidence/M7.6-explorer-kanban-graph.md`.

Standing goals (M86). The **Goals** section on the Board shows progress, heartbeat times, the next action, linked cards and recorded spending. Choose the owner and linked cards from the project lists. To let the owner update the goal, grant `goal_update` in Tool permissions and include it in the owner's tool allowlist if that list is restricted. The controller counts model calls from both heartbeats and linked cards against the goal limit. Pausing the schedule stops automatic heartbeats; **Run heartbeat now** is still available unless a spending limit blocks it. Only an operator can complete or abandon a goal.

Markdown (M7.7). Agent text is rendered as Markdown in session transcripts, steer and queue text, notes, plans, artifact summaries and event and trace details (`src/lib/markdown.js`, `Markdown.svelte`; `marked` parses, `DOMPurify` cleans). Raw HTML is escaped and shown as text, only controller images are loaded (M7.32: `attachment:ID`, `/api/attachments/ID/content`, `/api/screenshots/shot-<uuid>`; any other image is a line with its address), only http, https, same-origin paths and `#anchors` are linked (external links open with `rel="noopener noreferrer"`), headings are demoted below the page headings and code blocks show the language. Secrets are redacted before rendering. Notes, plans and the transcript have a Rendered / Source toggle; Edit always works on the raw text. If rendering fails or the text is over 200000 characters, the original text is shown as plain text with the reason.

Management (M7.8). Control Center has a Providers page. (Its Extensions page was split in M7.15 into the Skills, MCP servers and Plugins pages.) Providers (`/api/providers`) list kind, model, endpoint, enabled state and credential presence (`/auth`); create and edit send only a reference (an environment variable NAME or a credential file PATH on the controller host), and secret-looking text is refused in every reference field. Test (`/test`) checks enabled state and credential presence only; no model is called. Extensions (`/api/extensions`) have Installed, Catalog and Configuration views filtered by kind and scope; an entry is added to the catalog, installed with an explicit trust box and a nonblank note, enabled or disabled, tested (config-only) and removed. The browser never runs a skill or connects to an MCP server. Evidence: `docs/evidence/M7.8-management.md`.

Orchestrator surfaces (M7.9). **Chat** (`ChatView.svelte`) talks to `POST /api/chat`: the controller parses `/commands`, `$skills` and `@tool {json}`, applies the actions and answers. The view shows user, assistant, tool and system messages built only from those answers or a session transcript, tool results as their own bounded messages, and every action as an inspectable card. The endpoint does not call a model, so a plain message returns as an echo and is marked as one. Slash commands are loaded from the controller (`/help`) the first time `/` is typed; `$skill` names come from `GET /api/extensions?kind=skill&scope=project:<id>` plus the built-in orchestrator skill. **Tool permissions** (Control Center) edits the per-agent default and rules (`/api/permissions/:agent`, exact name beats longest prefix beats default) and decides pending approvals. **Providers** now has a preset picker (`/api/providers/presets`), a direct key field (sent once as `auth.inline`, stored encrypted by the controller, never shown again) beside environment-variable and file references, and a reference list of OAuth presets (no sign-in button). **Agents** shows the orchestrator singleton, global agents (inherited) and the agents of a chosen project separately, with overrides marked. Evidence: `docs/evidence/M7.9-orchestrator-ui.md`.

Chat console and token speed (M7.10). The Chat view is laid out as an operator console: a persistent header (project, session state, tool and skill counts, session select, token usage), flat message surfaces with a role accent (user, assistant, tool, system), tool cards that show status, arguments and a bounded output preview (Source or Rendered), action cards with a status and expandable JSON, a recent-actions rail, and a sticky composer with `/command`, `$skill` and `@tool` completion (tools from `GET /api/tools`). Output speed (tok/s) is the first usage tile in Chat, Control Center Usage and the footer, from `output_tokens_per_second` of `GET /api/usage` (all sessions) and `GET /api/usage?session=` (one session); a null value shows `unknown`, and a controller that omits the field gets the same ratio derived in the page and marked as derived. `GET /api/permissions/:agent` is read as the policy itself (no `{Ok}` unwrapping). Evidence: `docs/evidence/M7.10-chat-polish.md`.

Chat uploads and composer (M7.11). The global header is one slim row. Chat keeps the project, session state, tool and skill counts and a recent-actions strip inside the console; the strip scrolls sideways and does not take a column. The composer (`ChatComposer.svelte`, pure helpers in `lib/attachments.js`) follows OpenChamber's chat input: a `+` menu (attach a local file, reference a project file, reference a card), file picker, drag and drop and pasted images upload through `POST /api/chat/attachments` (JSON base64, 1 byte to 10 MB; the page refuses empty, oversized, dotted and path-like names before sending). Each upload is an inline `[file: name]` chip at the caret with a preview (record, SHA-256, stored path; the image or the first 4000 characters only while this page still holds the bytes, because the controller never returns them) and reversible removal; only chips still in the text are sent; M7.32 removes them from the text and sends their IDs as `attachment_ids` (no path is sent), and the sent message shows image thumbnails and file chips. The list is read again after upload and removal and errors are shown. Office documents and PDFs ask for the original or text; text conversion is stated as unavailable, because nothing can extract it. Uploads need a recorded session. Keys: Enter, Ctrl+Enter and Cmd+Enter send, Shift+Enter adds a line, Up and Down recall history at the text edges, pickers move with arrows or Ctrl+N and Ctrl+P, Enter or Tab select, Esc closes. A small floating decode-speed indicator sits on the composer (tok/s or `unknown`); the detailed breakdown stays in Control Center Usage. Dialogs are native `<dialog>` elements. Evidence: `docs/evidence/M7.11-chat-uploads.md`.

Model routes and real chat (M7.12). **Agents** has a *Model routes* section (`ModelRoutes.svelte`, helpers in `lib/routing.js`) over `GET/POST /api/model-routes` and `DELETE /api/model-routes/:key`: global and project routes, the agent each applies to, a primary target and ordered fallbacks that can be added, removed and moved, with a state per target (provider enabled, credential present or missing). Agent keys, providers, models and projects come from loaded selects; no id is typed. The first usable target wins and all-unavailable is an error. Chat has a *Model* select (routes and enabled providers from `GET /api/model-routes` and `GET /api/providers`) sent as `route_key` or `provider_id` on each `POST /api/chat`; each assistant turn names the `model` that answered (or `unknown`), a non-null `error` is shown as *No model answered* with no reply made up (tools that still ran are shown), slash commands are labelled *control response*, and the echo badge remains only for an unchanged echo from a controller that reports no model. The Providers preset picker saves `protocol` (`openai` or `anthropic`) derived from the preset kind, and the list shows it. Evidence: `docs/evidence/M7.12-model-routing.md`.

Memory, live provider tests and models (M7.13). **Memory** is a main view (`MemoryView.svelte`, `MemoryMap.svelte`, `MemoryDetail.svelte`, `MemoryEntryForm.svelte`, helpers in `lib/memory.js`) over `/api/memory/*`: an SVG map with a deterministic layout (nodes sorted by id, a fixed spiral start and a fixed number of force steps, then a label-spacing pass), arrowed edges coloured and dashed by link kind (relates to, supports, contradicts, derives from, depends on, precedes, supersedes, duplicates), a legend, and an accessible list as the same data. A node is one tab stop; arrows move to the nearest node, Enter or Space opens it, Escape closes it. Filters: scope, kind and tag selects, status (Active, All, Superseded, Retracted) and a load limit; the controller reads a scope sent empty as global and does not decode URLs, so an empty scope is never sent and recall words are sent as ASCII tokens joined by `+`. The detail panel shows evidence, salience and confidence, access count, incoming and outgoing links, supersession, and edit, retract, delete, add or remove a link, mark superseded. A chain picks a start and an optional target from loaded entries and shows the ordered path (a link followed against its arrow is marked), or what is in reach when there is no path. Recall runs only on request because the controller counts each recall as an access. Providers: **Test** now shows the real request outcome (HTTP status, ok or failed, controller error, discovered models); **Refresh models** calls `POST /api/providers/:id/models/refresh`; the edit form and the model route editor offer the discovered models as a select. The chat page no longer carries the "controller handles every message" note. Evidence: `docs/evidence/M7.13-memory-ui.md`.

Settings gaps and alignment (M7.14). Control Center gained **Authentication** (`AuthPanel.svelte`: `POST /api/auth/password` with a role of viewer, operator, admin or owner; the password is write-only and cleared as the request ends; a 401 says an owner session is required, because with `ENTROPY_REQUIRE_AUTH` on the controller reads an owner session from the `entropy_session` cookie and this page has no sign-in form; there is no list-users endpoint, so none is shown), **Schedules** (`SchedulesPanel.svelte`: daily at HH:MM UTC or every N seconds to days, the project and the card chosen from loaded selects, Run now, Enable or Disable, two-step Delete), **Notifications** (`NotificationsPanel.svelte`: newest first, Unread only sent as `?unread=1`, Mark read, an unread count in the nav; an action surface, not a form) and **Runtime** (`RuntimePanel.svelte`: read-only process-start settings; each row says "not exposed" or "secret, never shown" because no endpoint reports them; filesystem roots from `GET /api/fs/roots`). Extensions' Configuration tab edits a record's config with `PUT /api/extensions/:id/config` and says that trust, the trust note and enabled state do not change (a config that holds a secret-shaped value is not put in the editor). Display holds the browser-only **reviewer name**, shared with the Knowledge view through `ui.reviewer` and kept under the same local-storage key as before. Publication policy, per-card budgets and memory history keep their read-only homes. Alignment: control heights are tokens (`--ctl`, `--ctl-sm`, `--ctl-bar`, `--ctl-dense`; 34/28/32/30 px, and 40/34/40/40 px at 360px), a button beside a field takes the field height (`:has()` rule), `.chat` and `.composer` have one base and one mobile declaration, `.rule` is a three-column grid that becomes one column by container width, the Control Center nav keeps labelled groups on narrow screens, and `.split`, `.c-model` and `.mem-grid` use `minmax(0, ...)` tracks or container queries. Evidence: `docs/evidence/M7.14-settings-alignment.md`.

The last project, view, filters, theme, density, pins and archive marks are kept in `localStorage` (`entropy.operator.v2`). The rail lists projects from `GET /api/projects` by name and refreshes every five seconds. If that request fails, the rail says so and falls back to projects remembered in this browser; it keeps the last good controller list while a later refresh fails. You can also open a project by ID.

The card inspector has a Workflow tab (actions valid for the card's status: specify, promote note, block with a typed kind, unblock with the expected restored phase, request changes, reopen review, complete with a summary and metadata, archive, completion contract) and a Links tab (parents and children, link and unlink). Block details, recurrence counts and the contract are read from the card's events because the API has no read endpoint for them. Archived cards are hidden by default (Show archived or the archived status filter reveals them).

Best-of (M7.87). Select **Start best-of** on a Ready or Todo card to queue two to four attempts from the same Git revision. Select an optional agent profile and a model or route for each attempt. If the card needs a plan, select **Approve plan only** before you start the batch. The attempts share the card's spending limit. In **Compare attempts**, inspect each diff and its checks, then pick and confirm one verified attempt. That attempt goes to the Workflow tab for review. The other attempts stay in the comparison and cannot enter publication.

Planner and editor (M7.89). An operator can set phase models in the agent profile or in the card's **Workspace** tab. Card choices override profile choices. Set both to use a read-only planner and an editor. The editor receives the plan, not the planner's tool history. Plan mode still requires approval. If provider capacity is not available, the controller queues the phase and continues when a slot is available. The transcript and live run show the phase and model. Select a phase in **Stats** to see its usage and cost.

Plan review, ultra-plan mode (card t_91ba88ec). Open **Work → Plans** to review the plan artifacts the planning agents draft for the project (`PlansView.svelte`, rules in `lib/planReview.js`). **Draft a plan with agents** takes a title and a source prompt and starts one draft run; the view shows each plan's state (Drafting, Ready for review, Approved, Rejected, Revision requested), the deliverable Markdown, its sections and steps, the recorded draft runs with their model and outcome, and the cost ceiling and spend. Only a plan Ready for review can be edited or decided; edits carry the revision the panel last saw, and a stale one shows the conflict and adopts the server copy. Approve, Reject and Request revision are Operator-gated by the controller's route hints; reject and request revision need a recorded reason, and the reviewer is the signed-in principal. The controller records every decision. On an approved plan, **Preview card graph** renders the proposed tree as a ghost graph (the board's GraphView in ghost mode: dashed "proposed" nodes, nothing written); **Confirm & generate** then writes exactly that tree, carrying the reviewed revision the preview showed — a plan that moved on is refused with a 409 and the server copy is shown. Generation is Operator-gated; the plan records the created card ids and links to the board, and re-running it is a no-op because the controller reuses the same ids. A plan without steps says generation would write nothing. For a handwritten plan with todos, select **Knowledge → Plans → Write a plan**. This does not start an agent run.

Project environments (M7.90). Open **Control Center → Environments** to create, edit, or build a Docker environment for the open project. Select it as the project default, or select a different environment in a card's **Workspace** tab. The card shows the image revision used by its last recorded run. Bubblewrap stays the default. Setup runs without stored secrets. Select stored secret references to give them to commands and checks at run time. Docker commands do not keep terminal state or run language servers. To build without network access, use a base image that is already on the controller. A repository Dockerfile build needs network permission and uses committed files.

Ids are never typed. Projects, cards, sessions, runs, agents, recipients, plans, notes and artifact owners are chosen from searchable selects (`Combo.svelte`) filled from the controller list endpoints. With no data, the select is disabled and says why. Effect keys cannot be looked up because the controller has no list of them.

Operator interactions (M7.31). Agents ask the operator with the `question`, `render` and `secret_request` tools (`GET/POST /api/interactions*`). `InteractionCard.svelte` draws one request the same way in the chat stream (`event: interaction`), recorded chats and card transcripts (role `interaction`, read by ID), the inspector of a blocked card (`CardInteractions.svelte`) and the header **Inbox** (pending requests of the project, read with each board load). A question is a form with Recommended options marked and an "Other answer" in your own words; a render is an openui-lang block or agent HTML in `HtmlFrame.svelte` (`sandbox="allow-scripts"` only, a strict CSP, a checked `postMessage` bridge `window.entropy.submit`); a secret is a password field that is cleared before Save is sent. Answering needs the operator role. Answer text with ```` ```openui-lang ```` fences renders in place (`OpenUI.svelte`, `lib/openui.js`); a Button sends its label, value and the block's values as the next chat message. The browser tool row shows its screenshot from `GET /api/screenshots/:id`. Evidence: `docs/evidence/M7.31-interactions.md`.

## Rules the UI keeps

- A card with no recorded check shows `not_run`. A failed read shows "unavailable". Neither is shown as passed.
- Failed requests show their error text in the page. No data is invented: where the controller has no endpoint (skills and MCP catalog, delegation contract, publication candidate), the page says so.
- Event details, raw events, transcripts, trace events and extension configuration are shown through a redaction filter (`redactText`, `redactDeep`). It is a display filter and does not replace controller redaction.
- The page never enforces policy. The controller does; trust and publication policy are read-only here.

## API used

| Area | Requests |
| --- | --- |
| Projects and board | `GET/POST /api/projects`, `GET /api/board?project=`, `GET /api/projects/:id/settings`, `POST /api/projects/:id/cards`, `POST /api/tick` |
| Standing goals | `GET/POST /api/projects/:id/goals`, `GET/PUT /api/goals/:id`, `POST /api/goals/:id/{note,pause,resume,run,complete,abandon}` |
| Card | `GET /api/cards/:id`, `.../{workspace,budget,patch,events,attempts}`, `GET /api/checks/:id`, `POST /api/cards/:id/{ready,pause,cancel,resume,review,done}` |
| Knowledge | `GET/POST /api/knowledge/{notes,todos,plans,artifacts}`, `POST /api/knowledge/plans/:id/{review,edit}`, `GET /api/knowledge/search` |
| Plan artifacts | `GET/POST /api/projects/:id/plans`, `GET /api/plans/:id`, `POST /api/plans/:id/{draft,edit,review}`, `GET /api/plans/:id/card-graph`, `POST /api/plans/:id/generate` |
| Sessions | `GET/POST /api/sessions`, `GET /api/sessions/:id/{transcript,injections}`, `POST /api/sessions/:id/{inject,stop}`, `GET /api/usage`, `GET /api/traces` and exports, `POST /api/messages/broadcast` |
| Runs | `GET /api/runs`, `GET /api/runs/:id`, `POST /api/runs/:id/{heartbeat,terminal}`, `POST /api/runs/reclaim`, `GET /api/effects/:key` |
| Agents | `GET/POST /api/agents`, `GET/PUT /api/agents/global` |
| Skills, MCP | `GET /api/skills`, `GET /api/mcp`, `POST/PUT/DELETE /api/extensions...`, `POST /api/mcp/:id/connect`, `PUT /api/mcp/:id/access`, `GET /api/registry/{stats,search,skills/preview,mcp/detail}`, `POST /api/registry/{sync,skills/import,mcp/import}` |
| Plugins | `GET/POST /api/plugins`, `POST /api/plugins/:id/{enable,disable}`, `PUT /api/plugins/:id/config`, `GET /api/plugins/{receipts,:id/receipts}`, `POST /api/plugins/emit` |
| Memory dreams | `GET /api/memory/dreams`, `POST /api/memory/dreams/:id/restore` |
| Operator facts | `/api/projects/:project/profiles/:profile/user-model` and its extraction and fact routes |
| Skills Hub | `/api/projects/:project/skills-hub` and its source, catalogue, pinned skill and proposal routes |
| GitLab | `GET/PUT /api/projects/:id/forge`, `GET /api/forge/{whoami,projects,branches,issues,merge_requests,comments}`, `GET /api/projects/:id/forge/links`, `POST /api/projects/:id/forge/sync`, `GET /api/cards/:id/forge`, `POST /api/cards/:id/forge/{link,import}`, `DELETE /api/forge/links/:id` |
| Git | `GET /api/git/{overview,timeline,commit,file_history,branches,stashes}`, `POST /api/git/branches`, `POST /api/git/stashes`, `GET/DELETE /api/cards/:id/worktree`, `GET/PUT /api/cards/:id/execution` |
| Language servers | `GET /api/lsp`, `PUT /api/lsp/:language` |
| Onboarding, permissions | `GET /api/readiness`, `GET /api/permissions/:agent/saved` |

Dependencies and dependent work link cards by ID. These links describe prerequisites; they do not establish delegated ownership.

One model for three things (M7.15). **Skills** are SKILL.md knowledge documents: an approved skill is loaded into chat only when a message names it with `$skill`, agents read it with `skill_view`, and it is never executed. **MCP servers** are external tool servers: a record is only metadata until an operator trusts it, connects it (a stdio server runs a process on the controller host, an http server contacts a network endpoint) and marks single tools read-only; agents can call only read-only tools, through the `mcp` tool, and every tool starts blocked. **Plugins** are sandboxed Lua hook code (`docs/plugin-api.md`) that can do only what the operator grants, capability by capability. `/api/extensions` stays as the API path of the first two, but the interface never calls them extensions. Every imported or hand-added record is an untrusted proposal: nothing is trusted or enabled automatically. The registry browsers (`RegistryBrowser.svelte`) read a local index kept by the controller (skills.sh from its public sitemap, the Official MCP Registry, and the MCP Market sitemap, which has no public API and whose terms do not authorise bulk scraping, so its detail is fetched only when one entry is opened). Registry keys come from search results, are sent raw (the controller does not percent-decode) and are never typed. A skill preview is shown as inert, sanitised text with its sha256. The Memory view has a Dreams tab (`DreamHistory.svelte`) with a restore that lists what will be written back and retracted. The "Get started" checklist (`Readiness.svelte`) reads `/api/readiness`; its dismissal is kept in `localStorage` per set of open steps. Permissions tell "no saved policy (deny-all default)" from a saved deny with `/api/permissions/:agent/saved`. Evidence: `docs/evidence/M7.15-skills-mcp-coherence.md`.

GitLab (M7.17). The **GitLab** view (`GitLabView.svelte`, after Files in the navigation) works on the open project. The **Connection** panel (`ForgeConnection.svelte`) shows the state from `GET /api/projects/:id/forge` and has **Test connection** (`GET /api/forge/whoami`). It shows the account, or the controller error as it is, for example `no token: set GITLAB_TOKEN on the controller host`. The settings form takes the NAME of an environment variable on the controller host, never a token value (a value that looks like a token is refused before any request). Save sends all three fields with `PUT`, and the controller verifies the token at once. The controller stores the settings before it verifies them, so a refused token is shown as "saved, but not verified", never as the old account. The GitLab project and the default branch are chosen from lists the controller loads from GitLab (`/api/forge/projects`, `/api/forge/branches`). The project is stored by its numeric id, because query values go to the controller raw.

**Issues** and **Merge requests** (`ForgeItems.svelte`) filter by state (and by label for issues; a label that cannot be sent raw is listed, but it is not offered as a filter). They page with the controller's `next`. Each row has **Create card** (`POST /api/cards/new/forge/import`: the path card id is not used, and the new card quotes the remote description as untrusted text) and **Link to card** (a card chosen from the loaded list). The iid is taken from the row and is never typed. Opening a row shows its description and comments (`ForgeDetail.svelte`) as sanitised Markdown with secrets redacted.

**Links** (`ForgeLinksTab.svelte`) lists every link with its card and has **Sync**: per row, it shows "completion comment posted" or the controller's suggestion. Sync rows are matched to links by card and remote item, because the controller answers with new link ids. Close, reopen, label and merge are supported by the controller client, but no route exposes them, so the page has no buttons for them and says so.

The card inspector's Links tab has a GitLab section (`ForgeCardLinks.svelte`). Board cards and list rows show a badge per link (`ForgeBadges.svelte`). These read `GET /api/projects/:id/forge/links` once per board refresh (`ui.forgeLinks`), never once per card. In browser tests, the forge routes are mocked. The scratch runner points the controller at a local fake GitLab (`ENTROPY_GITLAB_API`), so no test contacts a real forge. Evidence: `docs/evidence/M7.17-git-forge.md`.

Git (M7.18). The page system is documented in `../DESIGN.md`: layout, tokens, components, interaction rules, the testing contract, and a new page checklist. The **Git** view (`GitView.svelte`, between Files and GitLab) reads the enrolled checkout of the open project. Without a directory, it shows the controller's error and links to Project location.

- **Timeline** (`GitTimeline.svelte`): commit rows and graph lanes (`GitGraphCell.svelte`; lanes from `layoutGraph()` in `lib/git.js`).
  - First parent is on by default, and the page explains it. The branch filter is a loaded select, and you can choose 20, 40 or 100 per page.
  - Load more uses the controller's `since` cursor only with first parent on and the current branch, where the cursor is exact. Otherwise it asks again with a bigger limit, up to 200.
  - A row opens the commit (`GitCommit.svelte`): the files table and the bounded unified diff (`GitDiff.svelte`, text in `pre.udiff`). Each file links to its history.
- **Branches** (`GitBranches.svelte`): local and remote-tracking groups, inferred from upstream names. Create (the name is checked like the controller checks it), create and switch, switch (a dialog warns about uncommitted changes), and delete (two steps; git's refusal of an unmerged branch is shown). Reset, clean, rebase and force-push are not offered, and the page says so.
- **Stashes** (`GitStashes.svelte`): push, apply (the default), pop (a dialog asks first) and drop (two steps). Actions use the list position as the stash index, because the controller reports index 0 for every stash.

The card inspector's Workspace tab has a **Worktree** section (`CardWorktree.svelte`).
- It finds an existing worktree read-only in the branch list, because `GET /api/cards/:id/worktree` provisions one.
- Provisioning happens only on request. The section shows the path, branch and base.
- Remove is two steps, and a dirty refusal is explained. No forced removal is offered.
- The run settings (worktree on or off, and the base branch from a loaded select) are saved with `PUT /api/cards/:id/execution`. The other override fields are sent back unchanged.
- The board shows no worktree badge, because the board data has no worktree field.

`scratch.sh` gives the fixture checkout a real history: 28 commits, a merged and an unmerged branch, and a tag. Evidence: `docs/evidence/M7.18-git-ui.md`.

Language servers (M7.19). Control Center, Controller group, **Language servers** (`LspPanel.svelte`).
- **Table:** one row per language the controller declares, with its server command, a state chip (Installed, Not installed, Disabled), the resolved path as text, the install command as copyable `code`, and the declared prerequisite as a warning note.
- **Not installed** is an honest state, not an error. The controller never runs an install command.
- **Disabled** comes from the override list, because a disabled language also reads as not installed in the server list.
- **Writes:** Enable/Disable and the command override both send `PUT /api/lsp/:language` with both fields. A toggle keeps the saved command, and an emptied command field is sent as `null`, which clears the override; the controller would store an empty string as a command that never resolves. Helpers are `lspRows`, `lspPayload` and `lspCommandProblem` in `lib/settings.js`.
- Evidence: `docs/evidence/M7.19-lsp-settings.md`.

Provider capabilities and Google sign-in (M7.20).
- **Capabilities** (`ProviderCapabilities.svelte`, `lib/capabilities.js`): each Gemini or OpenAI-compatible provider card has checkboxes for the capabilities its protocol supports. Gemini supports web search, image generation and image editing. OpenAI-compatible supports image generation and image editing. Anthropic supports none, so its card has no section.
- **Markers:** the checkboxes are the literal `capability:<key>` markers in the provider's `models` list. Save PUTs the whole record with the stored auth handed back. The markers are never shown or offered as models (provider cards, the model Combo, model routes).
- **Credential grant:** a warning note says that a capability is a credential grant. The effect line says which tools agents can call, or why they cannot yet.
- **Refresh drops the markers:** the controller's model refresh replaces the list, so the page puts the markings back with one PUT and says so.
- **Edit keeps more now:** editing a provider keeps its models, a Gemini protocol and a Google sign-in. `keepAuth` handles `antigravity`.
- **Sign in with Google (Antigravity)** (`AntigravitySignIn.svelte`):
  - The page gets the Google URL from the controller, then opens it in a new tab (with a fallback link). It refuses a non-Google address.
  - You paste the `localhost:51121/oauth-callback` address; only `code` and `state` are read.
  - The exchange always sends `name`, `endpoint` and `model`, so the controller creates the Gemini provider and keeps the refresh pair encrypted.
  - A legacy answer that carries a refresh pair is discarded, with a warning.
- Evidence: `docs/evidence/M7.20-capabilities.md`.

Provider concurrency caps (M7.21).
- **Concurrency** (`ProviderConcurrency.svelte`, `lib/concurrency.js`): every provider card has a Concurrency section under Capabilities. ProvidersView reads `GET /api/concurrency` once; a card shows the row whose `provider_id` matches, and a provider with no row has no limit.
- **Edit:** the field takes a whole number from 0 to 10000. Save PUTs `{max}` to `/api/concurrency/:provider_id`; an empty field or Clear sends `{max: null}`. 0 pauses the provider. A PUT error (for example a 404 for a provider removed elsewhere) shows in that card.
- **Counters:** a card with a cap shows `in_flight` and `waiting` as the controller reported them, with Refresh. A failed read is an alert with Retry; a 404 is a status note.
- **Chat:** a "Model busy" answer (the provider is at its cap) is a warning-toned system message, apart from "No model answered".
- Evidence: `docs/evidence/M7.21-concurrency.md`.

Models, queue and automatic runs (M7.22).
- **Agent model** (`AgentModelField.svelte`, `agentModelOptions` in `lib/routing.js`): the orchestrator and agent model fields are searchable selects of the models that `GET /api/providers` lists (record model and discovered models, no `capability:` markers). The agent stores `route:<key>` or `<provider-id>/<model>` (the first `/` ends the provider ID). A bare model name from an older panel is not used by card runs, and the panel says so. Empty means that card runs read the routes: the card, then the agent name (`worker` for a card that names no agent), then the project. Chat reads `orchestrator`, then the project. With no providers the select is disabled and links to Providers.
- **Chat route** (`ChatRouteSwitch.svelte`): chat resolves its model from route `orchestrator`, then from the route keyed by the project id. The switcher changes that route's primary with `POST /api/model-routes` (key, scope and fallbacks kept) and confirms with `GET /api/model-routes/:key`. With no route it creates the global `orchestrator` route.
- **Queued work** (`QueuedWork.svelte`, `lib/queue.js`): a Providers panel with `GET /api/queue` depths and `POST /api/queue/drain` (`{ran, failed}`). The API lists no queued items, so single items are not removed here.
- **Run automatically** (`CardAutoRun.svelte`, `lib/autorun.js`): the card inspector posts `{max_attempts}` (1 to 10, default 3) to `/api/cards/:id/auto-run` and shows the outcome; the status badge follows `card_state`.
- Evidence: `docs/evidence/M7.22-ui-models-queue.md`.

Chat images (M7.32). Uploads go out as `attachment_ids`; the user message shows image thumbnails (160px high, lazy) and other files as chips with Download, rebuilt from the `attachments` transcript entry after a reload. Answers draw `![alt](attachment:ID)`; external images are never loaded. Generated images and screenshots show in their tool rows (a small preview on the summary) and as a thumbnail strip on the Zen line. Every image opens one lightbox with arrow keys, Open original and Download (`ChatImage.svelte`, `AttachmentList.svelte`, `Lightbox.svelte`, `lib/images.js`). Evidence: `docs/evidence/M7.32-images.md`.

Chat density (M7.37). A Comfy / Compact choice (`chatDensity`, default Comfy) beside Zen in the chat header, the card Transcript and the Sessions transcript, in the palette and in Control Center → Display. Comfy is the block layout and is unchanged (markup snapshots in `test/fixtures/m737-comfy-*.html`). Compact draws one IRC style line per message, `HH:MM nick> text`, with a fixed nick column tinted per role or agent, no message cards and a hairline between turns; tool rows, thinking, subagent blocks, message rows, cards and image thumbnails stay inline under the text column (`LineHead.svelte`, `ChatDensityToggle.svelte`, `lib/chatline.js`). Evidence: `docs/evidence/M7.37-density.md`.

Celebrate completed cards (M7.38). When this browser sees a card move to done between two board reads of the same project, a 2.6 s fireworks show in the theme's `--chart-1`..`--chart-6` colours plays on a full-viewport canvas (`Fireworks.svelte`, `--z-celebrate`, pointer-events none, removed when idle, skipped in a hidden tab) and a polite toast names the card with a link ("Card done: <title>", or "N cards done"). Cards already done at load, after a project switch, a failed read or a gap of more than 30 s never celebrate (`lib/celebrate.js`). Control Center → Display has "Celebrate completed cards" (`celebrate`, on by default); reduced motion shows only the toast. A Firehouse theme adds a faint siren wash and a helmet-shaped burst. Evidence: `docs/evidence/M7.38-fireworks.md`.

Plan mode (M83). In Control Center, open Publication policy to set the project default. In a card's Workspace tab, use Plan mode to inherit that setting or override it. An enabled card first runs with read-only tools. The card then shows Plan ready. In the inspector, edit the steps, files, and checks, approve the current revision to run it, or reject it with a comment to request a new plan. An operator must make these decisions. The controller records them in Activity and in the planning transcript. Steer and Queue are available during planning. Evidence: `docs/evidence/M83-plan-mode.txt`.

Spending limits (M84). Operators set project limits in Control Center → Spending limits and card limits in the inspector's Overview tab. A blank amount means no limit. The daily project limit uses UTC. Project spend includes chat and card model calls. Card spend includes delegated children and subagents. The board warns at 80%; the controller pauses a card before the next model call when the limit is reached. Raise the limit or select Resume once to allow one more request. The UI asks for confirmation if a paused delegated child had unsaved edits that cannot carry over to a new attempt. If some model calls cannot be priced, the context meter shows the known lower bound and the count of unpriced calls. By default, unpriced calls warn but do not block. Evidence: `docs/evidence/M84-spend-limits.txt`.

Forge activity (M92). In a card's **Links** tab, select a forge item from the project. In **Activity**, read events for each linked issue or change, open them on the forge, or mark them read. The board shows the unread count. **Control Center → Forge activity** sets the polling interval and the optional people allowlist for the open project. Only operators can save these settings. Events from people outside the list stay visible and notify the operator, but do not guide a run or return a card to Ready. Evidence: `docs/evidence/M92-forge-feed.txt`.

### Messaging (M98)

In **Control Center → Messaging**, select a platform and a project. An
Admin or Owner adds, replaces, or removes each credential in the panel.
The controller encrypts the value and the panel shows only that it is
stored; it never shows the value again, and saving never connects to the
platform. The Matrix homeserver and the email address and IMAP and SMTP
hostnames are nonsecret destinations that the panel also sets, under
Host settings. A credential stays bound to the destination it was stored
under: changing a destination invalidates the credential until you remove
it and store it again under the new destination.

You can also provision a value on the controller host with the same state
directory and secret key as the server. Read the value from a private
file, not from a command argument:

```sh
ENTROPY_STATE_DIR=/var/lib/entropy entropy-server messaging-secret telegram token < private-file
```

The panel lists the required fields. Discord needs a bot token and direct messages.
Telegram needs a bot token and a bot without a webhook. Slack needs a bot
token (`im:history`, `chat:write`), an app token (`connections:write`),
Socket Mode, the `message.im` event and interactivity. Matrix needs a bot
access token and HTTPS homeserver origin. Invite the bot to an invite-only,
unencrypted two-member room with history visible to joined members only.
Email needs an address for a dedicated
mailbox, an IMAP hostname and password (TLS on port 993), and an SMTP
hostname and password (TLS on port 465). Both services use the mailbox
address as the user name.

Connect the platform, create a pairing code, and send its command from the
account to pair. Then allow the account in the panel and select its
notification types. Viewers can receive notifications. Operators can also
chat with Entropy and, if enabled, decide questions and tool approvals.
An `@Profile` at the start of an operator message asks for confirmation
before switching the chat. The gateway does not send secret requests.
Email requires the private key from the panel on each inbound email and
does not reply to a sender it cannot verify.

**Send test message** queues a message; it does not confirm that the
recipient received it. The controller retries a known temporary refusal
and waits after a platform rate limit. It does not retry when the platform
might already have accepted a send. Disconnecting removes the platform's
pairings and queued messages. Connect again and pair the accounts again.
Disconnect before you change the bot account or mailbox.
