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

- Left rail: projects, cards in work, live sessions, theme and density switches.
- Work area toolbar: project picker, view tabs (Board, Queue, Activity, Knowledge, Sessions, Settings), search, status/owner/priority filters, group toggle and **Dispatch**.
- Right drawer: card inspector with Overview, Workspace, Patch, Checks, Activity, Delegation, Publish and Knowledge tabs. On narrow screens the rail is a slide-over and the drawer is a full-screen sheet.
- `Ctrl+K` (or `Cmd+K`) opens a command palette. `/` focuses search. `Esc` closes the drawer, rail or palette. Arrow keys move between rows and tabs.

The last project, view, filters, theme and density are kept in `localStorage` (`entropy.operator.v2`). The controller's `GET /api/projects` returns an empty list, so projects you open or create are remembered in this browser; open one by ID from the rail.

## Rules the UI keeps

- A card with no recorded check shows `not_run`. A failed read shows "unavailable". Neither is shown as passed.
- Failed requests show their error text in the page. No data is invented: where the controller has no endpoint (skills and MCP catalog, delegation contract, publication candidate, injection list, run list), the page says so.
- The page never enforces policy. The controller does; trust and publication policy are read-only here.

## API used

| Area | Requests |
| --- | --- |
| Projects and board | `POST /api/projects`, `GET /api/board?project=`, `GET /api/projects/:id/settings`, `POST /api/projects/:id/cards`, `POST /api/tick` |
| Card | `GET /api/cards/:id`, `.../{workspace,budget,patch,events,attempts}`, `GET /api/checks/:id`, `POST /api/cards/:id/{ready,pause,cancel,resume,review,done}` |
| Knowledge | `GET/POST /api/knowledge/{notes,todos,plans,artifacts}`, `POST /api/knowledge/plans/:id/{review,edit}`, `GET /api/knowledge/search` |
| Sessions | `GET/POST /api/sessions`, `GET /api/sessions/:id/transcript`, `POST /api/sessions/:id/{inject,stop}`, `GET /api/usage`, `GET /api/traces` and exports, `POST /api/messages/broadcast` |
| Runs | `GET /api/runs/:id`, `POST /api/runs/:id/{heartbeat,terminal}`, `POST /api/runs/reclaim`, `GET /api/effects/:key` |
| Agents | `GET/POST /api/agents`, `GET/PUT /api/agents/global` |
| Extensions | `GET /api/skills` and `GET /api/mcp` are probed; both return 404 today and the page says so. |

Dependencies and dependent work link cards by ID. These links describe prerequisites; they do not establish delegated ownership.
