# Entropy work board

Run these commands from `web/` with Node.js 22.12 or later:

```sh
npm ci
ENTROPY_CONTROLLER=http://127.0.0.1:8080 npm run dev
npm test
npm run build
```

Set `ENTROPY_CONTROLLER` to the address of the running controller. Vite forwards `/api` requests to this address (default `http://127.0.0.1:8080`). For production, serve `dist/` and reverse proxy `/api/` to the controller on the same origin. Restrict access to trusted operators.

Create a project or enter its ID. The URL keeps the active project as `?project=<id>`. Select a card to inspect it. The board, settings, and selected record refresh every five seconds while the tab is visible. Reading the queue shows the controller's plan; **Run dispatch tick** asks the controller to reserve work.

| Request | Use |
| --- | --- |
| `POST /api/projects` | Create a project with `name`. |
| `GET /api/board?project=<id>` | Read cards and ordered decisions, including waiting reasons. |
| `GET /api/projects/:id/settings` | Display the publication policy and its enforcement source. The client cannot change this policy. |
| `POST /api/projects/:id/cards` | Create a draft with `title`, `body`, integer `priority`, and `dependencies`. |
| `GET /api/cards/:id` | Inspect the selected card. |
| `GET /api/cards/:id/{workspace,budget,patch,events,attempts}` | Read ownership, budget, changes, and history. |
| `GET /api/checks/:id` | Show recorded outcomes. An empty array means `not_run`. A failed request means unavailable. |
| `POST /api/cards/:id/{ready,pause,cancel,resume,review,done}` | Request a controller transition. |
| `POST /api/tick` | Dispatch work for `project_id`. |

Dependencies and dependent work link cards by ID. These links describe prerequisites; they do not establish delegated ownership.
