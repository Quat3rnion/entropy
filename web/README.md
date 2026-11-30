# Entropy operator UI

A Svelte 5 + Vite single-page operator console for the Entropy controller. Run these commands from `web/` with Node.js 22.12 or later:

```sh
npm ci
ENTROPY_CONTROLLER=http://127.0.0.1:8080 npm run dev
npm test
npm run build
```

Set `ENTROPY_CONTROLLER` to the address of the running controller. Vite forwards `/api` requests to this address (default `http://127.0.0.1:8080`). For production, serve `dist/` and reverse proxy `/api/` to the controller on the same origin. Restrict access to trusted operators.

## Layout

The look follows the Model Brewery workbench (`docs/visual-direction.md`): IBM Plex Sans (self-hosted through `@fontsource-variable/ibm-plex-sans`), a purple-tinted dark palette with a light theme of the same geometry, flat bordered panels, no general shadows, and `--s-1..--s-6` and `--r-sm..--r-pill` tokens in `src/style.css`.

- Sticky translucent header: brand mark, project picker, horizontally scrollable section tabs (Board, Chat, Queue, Activity, Files, Knowledge, Sessions, Control Center), a text connection status measured from `GET /api/health`, a Dark or Light segmented control, `Ctrl K` and **Dispatch**. When cards are running or sessions are live, an active-job strip sits under the header.
- Left rail: the project switcher (searchable list with name, short id, Current marker, directory and remote hints, arrow-key navigation, Enter opens; create, enroll and clone sit in the same panel), cards in work, sessions (pinned first). The header shows only the current project and moves focus to the rail search. The view is in the address (`?view=`), so Back and Forward move between views; switching project does not add history entries. Central work area: a vertical stack of `.panel` sections with dense tables that reflow to labelled blocks at 640px. Right drawer: card inspector with Overview, Workspace, Patch, Checks, Activity, Delegation, Publish and Knowledge tabs. On narrow screens the rail is a slide-over and the drawer is a full-screen sheet.
- Health footer: controller round trip, board read age, visible error count, live sessions and cache read share, with green, amber and red thresholds (`THRESHOLDS` in `src/lib/format.js`). These are interface thresholds, not controller policy.
- Control Center groups Health, Security, Action receipts, Publication policy, Agents, Extensions, Usage and Display. Security shows connection state, that the page holds no credential, that the controller enforces trust, and the log redaction policy.
- `Ctrl+K` (or `Cmd+K`) opens a command palette. `/` focuses search. `Esc` closes the drawer, rail or palette. Arrow keys move between rows and tabs.

Session pin and archive marks are browser preferences only; the controller has no endpoint for them. The activity feed polls per-card events every five seconds; there is no push stream. The usage ring shows cache read share because `GET /api/usage` reports no context window size. Action receipts live in memory for the tab.

M7.6 views. The Board has a Kanban, List and Graph layout switch (saved as `boardMode`). Kanban columns are the project's sections (`GET /api/projects/:id/sections`); with none saved, one default column per status is shown and labelled as not saved. A card moves by drag or by keyboard (Space to pick up, Left and Right to choose, Space to drop, Escape to cancel) or from the Workflow tab. The move is optimistic, goes through `POST /api/cards/:id/move`, and rolls back and shows the controller error when the controller refuses it. The controller owns the status rules, so most drops are refused. Section create, delete and rename (delete then create) are in the Sections panel; there is no reorder endpoint. The Graph layout draws dependencies as SVG connectors (no library), with pan, zoom and notes for cycles, missing parents and hidden connectors. The Files view lists the enrolled directory (`/api/fs/project`) and previews files (`/api/fs/read`) with truncation and redaction marks. Enroll and relocate choose a directory with a browse dialog (`/api/fs/roots`, `/api/fs/browse`); no path is typed. Names with spaces or special characters cannot be read because the controller does not decode query values; the UI marks them. Evidence: `docs/evidence/M7.6-explorer-kanban-graph.md`.

Markdown (M7.7). Agent text is rendered as Markdown in session transcripts, steer and queue text, notes, plans, artifact summaries and event and trace details (`src/lib/markdown.js`, `Markdown.svelte`; `marked` parses, `DOMPurify` cleans). Raw HTML is escaped and shown as text, images are never loaded, only http, https, same-origin paths and `#anchors` are linked (external links open with `rel="noopener noreferrer"`), headings are demoted below the page headings and code blocks show the language. Secrets are redacted before rendering. Notes, plans and the transcript have a Rendered / Source toggle; Edit always works on the raw text. If rendering fails or the text is over 200000 characters, the original text is shown as plain text with the reason.

Management (M7.8). Control Center has a Providers page and a working Extensions page. Providers (`/api/providers`) list kind, model, endpoint, enabled state and credential presence (`/auth`); create and edit send only a reference (an environment variable NAME or a credential file PATH on the controller host), and secret-looking text is refused in every reference field. Test (`/test`) checks enabled state and credential presence only; no model is called. Extensions (`/api/extensions`) have Installed, Catalog and Configuration views filtered by kind and scope; an entry is added to the catalog, installed with an explicit trust box and a nonblank note, enabled or disabled, tested (config-only) and removed. The browser never runs a skill or connects to an MCP server. Evidence: `docs/evidence/M7.8-management.md`.

Orchestrator surfaces (M7.9). **Chat** (`ChatView.svelte`) talks to `POST /api/chat`: the controller parses `/commands`, `$skills` and `@tool {json}`, applies the actions and answers. The view shows user, assistant, tool and system messages built only from those answers or a session transcript, tool results as their own bounded messages, and every action as an inspectable card. The endpoint does not call a model, so a plain message returns as an echo and is marked as one. Slash commands are loaded from the controller (`/help`) the first time `/` is typed; `$skill` names come from `GET /api/extensions?kind=skill&scope=project:<id>` plus the built-in orchestrator skill. **Tool permissions** (Control Center) edits the per-agent default and rules (`/api/permissions/:agent`, exact name beats longest prefix beats default) and decides pending approvals. **Providers** now has a preset picker (`/api/providers/presets`), a direct key field (sent once as `auth.inline`, stored encrypted by the controller, never shown again) beside environment-variable and file references, and a reference list of OAuth presets (no sign-in button). **Agents** shows the orchestrator singleton, global agents (inherited) and the agents of a chosen project separately, with overrides marked. Evidence: `docs/evidence/M7.9-orchestrator-ui.md`.

Chat console and token speed (M7.10). The Chat view is laid out as an operator console: a persistent header (project, session state, tool and skill counts, session select, token usage), flat message surfaces with a role accent (user, assistant, tool, system), tool cards that show status, arguments and a bounded output preview (Source or Rendered), action cards with a status and expandable JSON, a recent-actions rail, and a sticky composer with `/command`, `$skill` and `@tool` completion (tools from `GET /api/tools`). Output speed (tok/s) is the first usage tile in Chat, Control Center Usage and the footer, from `output_tokens_per_second` of `GET /api/usage` (all sessions) and `GET /api/usage?session=` (one session); a null value shows `unknown`, and a controller that omits the field gets the same ratio derived in the page and marked as derived. `GET /api/permissions/:agent` is read as the policy itself (no `{Ok}` unwrapping). Evidence: `docs/evidence/M7.10-chat-polish.md`.

The last project, view, filters, theme, density, pins and archive marks are kept in `localStorage` (`entropy.operator.v2`). The rail lists projects from `GET /api/projects` by name and refreshes every five seconds. If that request fails, the rail says so and falls back to projects remembered in this browser; it keeps the last good controller list while a later refresh fails. You can also open a project by ID.

The card inspector has a Workflow tab (actions valid for the card's status: specify, promote note, block with a typed kind, unblock with the expected restored phase, request changes, reopen review, complete with a summary and metadata, archive, completion contract) and a Links tab (parents and children, link and unlink). Block details, recurrence counts and the contract are read from the card's events because the API has no read endpoint for them. Archived cards are hidden by default (Show archived or the archived status filter reveals them).

Ids are never typed. Projects, cards, sessions, runs, agents, recipients, plans, notes and artifact owners are chosen from searchable selects (`Combo.svelte`) filled from the controller list endpoints. With no data, the select is disabled and says why. Effect keys cannot be looked up because the controller has no list of them.

## Rules the UI keeps

- A card with no recorded check shows `not_run`. A failed read shows "unavailable". Neither is shown as passed.
- Failed requests show their error text in the page. No data is invented: where the controller has no endpoint (skills and MCP catalog, delegation contract, publication candidate), the page says so.
- Event details, raw events, transcripts, trace events and extension configuration are shown through a redaction filter (`redactText`, `redactDeep`). It is a display filter and does not replace controller redaction.
- The page never enforces policy. The controller does; trust and publication policy are read-only here.

## API used

| Area | Requests |
| --- | --- |
| Projects and board | `GET/POST /api/projects`, `GET /api/board?project=`, `GET /api/projects/:id/settings`, `POST /api/projects/:id/cards`, `POST /api/tick` |
| Card | `GET /api/cards/:id`, `.../{workspace,budget,patch,events,attempts}`, `GET /api/checks/:id`, `POST /api/cards/:id/{ready,pause,cancel,resume,review,done}` |
| Knowledge | `GET/POST /api/knowledge/{notes,todos,plans,artifacts}`, `POST /api/knowledge/plans/:id/{review,edit}`, `GET /api/knowledge/search` |
| Sessions | `GET/POST /api/sessions`, `GET /api/sessions/:id/{transcript,injections}`, `POST /api/sessions/:id/{inject,stop}`, `GET /api/usage`, `GET /api/traces` and exports, `POST /api/messages/broadcast` |
| Runs | `GET /api/runs`, `GET /api/runs/:id`, `POST /api/runs/:id/{heartbeat,terminal}`, `POST /api/runs/reclaim`, `GET /api/effects/:key` |
| Agents | `GET/POST /api/agents`, `GET/PUT /api/agents/global` |
| Extensions | `GET /api/skills` and `GET /api/mcp` are probed; both return 404 today and the page says so. |

Dependencies and dependent work link cards by ID. These links describe prerequisites; they do not establish delegated ownership.
