# Git and GitLab integration

Entropy links cards to GitLab issues and merge requests, imports them as cards,
and reports card completion back to the forge. The controller talks to GitLab
over its REST API v4; git operations on a project checkout run with argument
vectors, never a shell.

## Setup

1. Create a GitLab personal access token with `api` scope. Put it in the
   controller host environment, for example `GITLAB_TOKEN`.
2. In the GitLab page, set the token variable name (`GITLAB_TOKEN`), the
   GitLab project and the default branch, and save. Saving verifies the token
   immediately with a `whoami` call and caches the account name.
3. The token value is never stored in the controller state, never returned by
   an API response and never written to a log.

Endpoints default to `https://git.lumina.software/api/v4`. Set
`ENTROPY_GITLAB_API` and `ENTROPY_GITLAB_WEB` to point at another instance,
such as a test mirror.

## What the integration does

| Capability | How |
| --- | --- |
| Browse projects, issues, merge requests, branches | Paged lists filtered by state and label. |
| Import an issue or merge request as a card | Creates a new card that quotes the remote description as untrusted source text, maps `critical`/`high` labels to priority, and links the card to the item. |
| Link a card to an existing item | One card can hold several links. |
| Comment on an issue or merge request | As the token's identity, plain Markdown. |
| Update issue labels and state | API client capability; API-only today, no UI buttons. |
| Accept a merge request | API client capability; API-only today, refuses on a failing pipeline. |
| Sync links | Refreshes each link's state and posts a completion comment when the card is done and the remote item is still open. When the remote closes first, the row suggests closing the card. |
| Read local worktree state | Branch, upstream, ahead/behind, dirty file count and HEAD for the project directory. |
| Recent commits and diffs | From the local checkout for change payloads. |

## Data model

- `ForgeSettings` per project: `gitlab_project` (id or URL-encoded path),
  `token_var` (environment variable NAME), `default_branch` and the cached
  `account`. Stored in `forge.db`.
- `ForgeLink`: card to item, with `kind` (`issue` or `merge_request`),
  `gitlab_project`, `iid`, `web_url`, `title` and `state`. Relinking the same
  item updates the link instead of duplicating it.

A link never copies remote content into controller state except the title and
URL shown in the UI.

## Untrusted content

Issue and merge request text is third-party input. It is quoted into card
bodies with an explicit source header, rendered in the UI through the
sanitised Markdown renderer, and sent to models only as ordinary project data.
Nothing from GitLab is executed, and no remote instruction can change trust.

## API

| Method | Path | Purpose |
| --- | --- | --- |
| GET, PUT | `/api/projects/:id/forge` | Read or save settings; save verifies the token. |
| GET | `/api/forge/whoami?project=` | Token identity. |
| GET | `/api/forge/projects?project=&search=&page=` | Projects the token can see. |
| GET | `/api/forge/issues?project=&gitlab_project=&state=&labels=&page=` | Issues. |
| GET | `/api/forge/merge_requests?project=&gitlab_project=&state=&page=` | Merge requests. |
| GET | `/api/forge/branches?project=&gitlab_project=` | Branches. |
| GET | `/api/forge/comments?project=&gitlab_project=&kind=&iid=&page=` | Discussion notes, system notes filtered out. |
| POST | `/api/cards/:card_id/forge/link` | Link a card to an item. |
| POST | `/api/cards/:card_id/forge/import` | Create a card from an item and link it. |
| GET | `/api/cards/:card_id/forge` | Links for one card. |
| GET | `/api/projects/:id/forge/links` | Links for a project. |
| DELETE | `/api/forge/links/:id` | Unlink. |
| POST | `/api/projects/:id/forge/sync` | Refresh states and post completion comments. |

Errors are honest and specific: a missing token returns
`no token: set GITLAB_TOKEN on the controller host`; a refused token returns
`the token was refused (401); check its scope`. Rate limiting is surfaced as
HTTP 429 rather than retried silently.
