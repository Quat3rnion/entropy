# HTTP API reference

The controller serves `/api` only. A static host serves `target/entropy-web` and proxies
`/api` to the controller. Responses are JSON except for streams and file
content. Write requests take a JSON body unless noted. Identifiers in request bodies come from loaded lists in the
UI; no manually typed ID is required.

A path with braces, such as `/api/cards/:id/{triage,specify}`, is shorthand
for several routes that share the pattern. `:id` marks a path parameter.

Sign-in is off by default. An owner turns it on from the panel
(`PUT /api/auth/settings`), or the host forces it on with
`ENTROPY_REQUIRE_AUTH=1`. When sign-in is on, every route except
`/api/health`, `/api/auth/state`, `/api/auth/setup`, `/api/auth/login` and
`/api/auth/session` needs a session, and the role of the session must be high
enough. See [Authentication](#authentication) for the role table.

The controller also checks where a request comes from. See
[Request rules](#request-rules).

## Projects, cards and board

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/projects` | List or create projects. Create accepts an optional `root`; the controller creates the project folder inside that allowed root. |
| GET | `/api/boards`, `/api/boards/current` | Boards. |
| POST | `/api/boards`, `/api/boards/:slug/current`, `/api/boards/:slug/tenant` | Board and tenant control. |
| GET | `/api/projects/:id/cards` | Cards in a project. |
| POST | `/api/projects/:id/cards` | Create a card. |
| POST | `/api/cards/triage` | Create a triage card with `{project_id, title, body?, priority?}`. |
| GET | `/api/cards/:id` | Read a card. |
| POST | `/api/cards/:id/inspect` | Inspection record. |
| GET | `/api/cards/:id/events`, `/api/cards/:id/attempts` | History. |
| GET, PUT | `/api/cards/:id/execution` | Execution settings. |
| GET | `/api/cards/:id/workspace`, `/api/cards/:id/budget`, `/api/cards/:id/patch` | Card views. |
| GET | `/api/checks/:id` | Verification checks. |
| POST | `/api/cards/:id/move` | Move a card to another section. |
| POST | `/api/cards/:id/{ready,pause,cancel,resume,review,done}` | Card lifecycle actions. No body is necessary. The controller checks the source state. |
| POST | `/api/cards/:id/{specify,block,unblock,changes,reopen-review,archive,complete,contract,link,unlink}` | Card workflow. |
| GET, POST | `/api/cards/:id/review/comments` | Read the verified candidate, comments, and review history, or add a comment to the current attempt. |
| PATCH, DELETE | `/api/cards/:id/review/comments/:cid` | Set `resolved` to `true` or `false`. Only the author can edit `body` or delete the comment. |
| POST | `/api/cards/:id/review/{request-changes,approve}` | Request changes with `{summary}`, or approve with `{note?}`. |
| POST | `/api/cards/:id/auto-run` | Reserve, run and verify a card. Body `{max_attempts?}` (default 3, maximum 10). Returns the outcome and final card state. |
| GET | `/api/projects/:id/stalled?minutes=` | Running cards without recent worker activity, and stopped cards with an attempt that the controller could not close (`stopped: true`). Default age: 10 minutes; range: 0 to 1440. Returns rows with `card_id`, `title`, `attempt_id`, `last_seen` and `reason`. |
| POST | `/api/cards/:id/release` | Finish the open attempt and free the slot of a Running card. Returns the card to Ready; does not start a new attempt. For a stopped card, it closes the attempt that the controller left open and keeps the card status. |
| POST | `/api/tick` | Start eligible cards and reconcile intents. To reserve work without starting controller agents, set `external_worker` to `true`. |
| GET | `/api/board` | Full board state. |
| GET, PUT, PATCH | `/api/projects/:id/settings` | Get or update project settings. Writes require the admin role when sign-in is on. See [Project formatter settings](#project-formatter-settings). |
| GET | `/api/projects/:id/sections` | Sections. |
| POST | `/api/projects/:id/sections` | Create a section. |
| DELETE | `/api/sections/:id` | Delete a section. |

### Card review and publication

To add a comment, send `{attempt_id, body, path?, line?, side?}`. Use the path
and line in the verified diff. `side` defaults to `new`; use `old` for a
deleted line. Omit the path and line to add a general comment. The controller
sets the author. It retains comments on prior attempts and sets `outdated`
when the line no longer matches the current diff. Review writes require the
operator role when sign-in is on.

Both decisions accept `attempt_id` to reject a stale form. Request changes
returns the card to Ready if automatic runs are enabled and no parent blocks
it. Otherwise the card goes to Todo. The next run receives the summary and
unresolved comments, with a bounded diff excerpt for each inline comment.

Project settings include `publish_policy`. An admin can change it with
`PATCH /api/projects/:id/settings`. Values are `patch_only` (default),
`draft_pr`, `approval`, and `auto_merge`. Approve accepts `publish_policy`
to reject a decision if the policy changed. With `patch_only`, approval
completes the card if its completion contract is satisfied. In the other modes,
approval records a publication request and keeps the card in Review. It does
not start a forge operation.

### Project formatter settings

The settings object includes `formatters: {enabled, overrides, disabled}`.
The default is `{"enabled":true,"overrides":{},"disabled":[]}`. A `PATCH`
updates only the formatter fields it contains. A `PUT` without `formatters`
keeps the saved formatter settings. Read the saved values with `GET`.

Use `disabled` to list formatter names to skip. Use `overrides` to map a file
extension to a command, for example `{"rs":"rustfmt --edition 2024"}`. The
controller splits a command into arguments; it does not start a shell to
interpret them. It appends the path of a private copy to the arguments. The
command must update that copy in place. These commands run without network
access and can write only the copy and sandbox scratch files. A failed formatter
does not discard the edit. The tool reports its failure or a missing program.

## Filesystem and cloning

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/fs/roots`, `/api/fs/browse`, `/api/fs/project`, `/api/fs/read` | Browse enrolled roots. |
| POST | `/api/fs/access` | Check editor and terminal access for `project`. |
| POST | `/api/fs/edit` | Load the original `text` and `version` for `project` and `path`. Do not use a redacted preview as the source for a save. |
| POST | `/api/fs/save` | Send `project`, `path`, `version` and `text`. If the version changed, reload the file and reconcile the edits. |
| POST | `/api/terminal/open` | Start a host shell in the project directory. Send `project`, `cols` and `rows`. Keep the returned `session` private. |
| POST | `/api/terminal/input`, `/api/terminal/poll` | Send `project` and `session`. Input takes base64 `data`. Poll returns base64 `output` and `exited`. |
| POST | `/api/terminal/resize`, `/api/terminal/close` | Send `project` and `session`. Resize also takes `cols` and `rows`. |
| GET | `/api/fs/enrollment?path=…` | Check a folder under an allowed browse root. Returns `kind: "checkout"` or `kind: "plain"` without writing. |
| GET | `/api/fs/project-roots` | Report the project roots for the Projects page. Operator role. Each row carries `path`, `can_create`, `can_import` and a `problem` reason. |
| POST | `/api/projects/clone` | Clone a repository. |
| POST | `/api/projects/:id/location` | Set the project directory. Send `directory`; set `initialize_git: true` only after the operator confirms Git initialization in a plain folder. |

When sign-in is on, use an Admin or Owner session for the editor and terminal.
When sign-in is off, a session does not give access to them. Connect directly to the controller on loopback. Send a matching Host
and Origin with each request and retain the cookie from `/api/fs/access`.
Do not proxy this unauthenticated connection. The shell runs outside the
worker sandbox as the controller account. File edits require an existing
UTF-8 text file of at most 4 MiB. A stale version returns HTTP 409.

The enrollment check and write require the Operator role when sign-in is on.
Initialization is available on Linux. If Git initialization succeeds but
saving the project location fails, the response reports the partial result.
Inspect the folder before retrying; do not automatically repeat an
initialization with an unknown result.

## Agents, models and tools

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/agents` | Worker agents. |
| GET | `/api/agents/global` | Orchestrator singleton. |
| PUT | `/api/agents/global` | Update the singleton. |
| GET, POST | `/api/agents/definitions/global` | Global definitions. Each GET row has a `revision`. |
| POST | `/api/agents/definitions/global/create` | Create a fresh global agent. Requires Operator or higher. |
| PATCH | `/api/agents/definitions` | Replace an existing named global definition in place. Requires a signed-in Admin or Owner. With the optional `before_revision`, answers 409 if the stored definition changed. |
| GET, POST | `/api/projects/:id/agents` | Effective project definitions. Each GET row has a `revision`. |
| POST | `/api/projects/:id/agents/create` | Create a fresh agent in this project. Requires Operator or higher. |
| PATCH | `/api/projects/:id/agents` | Replace an existing definition in this exact project. Requires a signed-in Operator or higher. With the optional `before_revision`, answers 409 if the stored definition changed. |
| DELETE | `/api/agents/:name?scope=` | Delete a definition. |
| GET, POST | `/api/model-routes` | List or save model routes with fallbacks. |
| GET, DELETE | `/api/model-routes/:key` | Read or delete one route. |
| GET, PUT | `/api/permissions/:agent` | Name-based policy with `{default, order, rules}`. Writes require Admin or Owner when sign-in is enabled. See [Tool permissions](agents-and-models.md#tool-permissions). |
| POST | `/api/permissions/:agent/request` | Create an approval request. |
| GET | `/api/permissions/pending?agent=` | Pending approvals. Signed-in Operators or higher also get exact previews for pending agent edits and deletions. |
| POST | `/api/permissions/approvals/:id/{approve,deny}` | Decide. Approval accepts `{"remember":"once"}` (default), `session`, or `project`, as listed in `remember_options`. For an exact agent change, approve once and send `reviewed_hash` equal to the pending row's `arguments_hash`. Definition changes require a signed-in Operator or higher. Name-wide tool policy proposals require a signed-in Admin or Owner to approve. |
| GET | `/api/tools` | Tool names and input schemas. |
| GET | `/api/tools/catalogue?project=&profile=` | Tool inventory for the selected project and profile. The inventory does not authorize calls. |

A `resource_run` command that the controller cannot analyse offers only `once`
in `remember_options`.

The two `create` routes and the two `PATCH` routes accept a new `model` value
only if it is empty, `route:<key>`, or `<provider-id>/<model-id>` from the
provider list. A stored value stays valid until you change it.

### Board tool catalogue

`board_inspect {card_id?}` lists the run's project cards or reads one card.
The model can pass IDs from these results to the board tools:

| Name | JSON arguments |
| --- | --- |
| `board_create_card` | `{title, goal?, acceptance_checks?, priority?, labels?, parent_id?}` |
| `board_update_card` | `{card_id, title?, goal?, acceptance_checks?, priority?, labels?}` |
| `board_comment` | `{card_id, text}` |
| `board_move_card` | `{card_id, status}`; use the dedicated tools for Ready and Archived. |
| `board_ready_card` | `{card_id}` |
| `board_link` | `{card_id, dependency_id, action}`; action is `add` or `remove`. |
| `board_archive_card` | `{card_id}` |

Priority is a signed 32-bit integer. Acceptance checks and labels are arrays of
strings. The normal card endpoints include those fields when present.
Successful writes return `{id, status, allowed_moves}`. Move hints do not
override a permission rule or a dependency. Card history is available at
`GET /api/cards/:id/events`.

## Providers

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/providers` | List or create providers. |
| PUT, DELETE | `/api/providers/:id` | Update or delete. |
| GET | `/api/providers/:id/auth` | Credential presence only. |
| GET | `/api/providers/:id/models` | Discovered model ids. |
| POST | `/api/providers/:id/models/refresh` | Probe and refresh. |
| POST | `/api/providers/:id/test` | Real authenticated probe. |
| GET | `/api/providers/presets`, `/api/providers/presets/oauth` | Inert preset metadata. |
| GET | `/api/providers/antigravity/start?project=` | Start Antigravity OAuth. Returns `{url, verifier, redirect_uri}`. The authorization URL contains the state. |
| POST | `/api/providers/antigravity/exchange` | Exchange `{code, state}`. Include `name` and `endpoint` (and optional `model`) to create a provider with an encrypted credential. Without them the response contains a sensitive `refresh_pair`; do not log it. |
| POST | `/api/providers/:id/antigravity/refresh` | Test the saved OAuth credential. Returns project, expiry and an email hint, not the credential. |

`reasoning_effort` in a provider record maps a model ID to `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. The controller sends the level only when it is set.

Provider writes and tests need the Admin role when sign-in is on. The API does
not return stored key material.

## Chat and commands

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/api/chat` | Chat; optional `provider_id`, `route_key`, `session_id`, `attachment_ids`. See "Attachments" below. |
| GET | `/api/commands?project=ID` | List built-in, project and global slash commands. Omit `project` to list built-in and global commands. |
| GET | `/api/commands/:name?project=ID` | Return `{name, body}` for a custom command. `body` is the template without frontmatter or expansion. |
| GET | `/api/commands/catalog` | Legacy built-in slash command catalog. |
| POST | `/api/commands/parse` | Parse a built-in command without applying it. |
| POST | `/api/compaction`, `/api/compaction/shake` | Context compaction. |
| GET, POST | `/api/chat/attachments` | List upload records (optional `?session=`), or upload with `{session_id, name, mime, data}`. `data` is base64. |
| DELETE | `/api/chat/attachments/:id` | Delete one attachment. |
| GET | `/api/attachments/:id` | One attachment record, or 404. |
| GET | `/api/attachments/:id/content` | The bytes of an attachment. See "Attachments" below. |
| POST | `/api/chat/stream` | Chat as `text/event-stream`. Same body as `/api/chat`. See "Stream frames" below. |

Each command has `name` (with `/`), `description`, `argument_hint`, `source`
(`builtin`, `project` or `global`), `path`, `agent` and `model`. The entry
includes `conflict` if the controller finds a naming or template error. For
preview, use the name without `/`, for example `review%3Asecurity`, and send
the project ID. See [Custom slash commands](chat.md#custom-slash-commands).

### Attachments

- A record is `{id, session_id, name, mime, size, sha256, path, created_at, kind}`. The kind is `upload` (sent by the operator),
  `generated` (made by `provider_image_generate` or `provider_image_edit`) or `screenshot` (made by the `browser` tool). The path is
  local to the controller host.
- `GET /api/attachments/:id/content` sends PNG, JPEG, WebP and GIF images inline. It sends other files as a download
  (`Content-Disposition: attachment`). Reads need the viewer role, as other reads.
- Send files with a message as `attachment_ids: [id, ...]` on `POST /api/chat` and `POST /api/chat/stream`. Do not put file paths in
  `input`: the controller tells the model about the files. `input` can be empty when `attachment_ids` is not empty. An unknown ID gives
  400 with a message that names it.
- A recorded session writes an entry with the role `attachments` and the text JSON `{"ids": [...]}` immediately after the user entry.
- An answer embeds an image as Markdown `![alt](attachment:ID)`. The web UI loads only `attachment:ID`,
  `/api/attachments/ID/content` and `/api/screenshots/shot-<uuid>` images. It does not load other image addresses (http, https,
  data); it shows them as a line with the address.
- Tool output: the `browser` screenshot JSON has `attachment_id`. The text output of `provider_image_generate` and
  `provider_image_edit` has the lines `attachment_id: <id>` and `embed: ![...](attachment:<id>)`.

### Stream frames

`POST /api/chat/stream` sends these events: `thinking`, `delta`, `tool_call`, `tool_result`, `instructions`, `approval`, `context`, `interaction`,
`interaction_resolved`, `model_switched`, `correction`, `done` and `error`.

- Each frame contains an `event:` line, a `data:` line with JSON, and a blank line. The controller sends an HTTP JSON error for invalid
  input or failed authorization before it opens the stream.
- `thinking` and `delta` carry JSON strings. `tool_call` carries `{id, name, arguments}`. `tool_result` carries
  `{id, name, output, truncated}`. The stream sends at most 4000 characters of each tool result.
- `approval` carries `{id, name, request_id, arguments, resources, remember_options}`. Use `request_id` to decide the request. `resources` contains the normalized match values, and `remember_options` lists the available scopes.
- `context` carries `{tokens, window, estimated, compactions}`. See [Context occupancy](#context-occupancy).
- `correction` carries `{text}`. The controller sends it when a reply has an `openui-lang` block that the panel cannot draw and it asks
  the agent to correct the block. See [Operator interactions](#operator-interactions). The `delta` events after it belong to the new reply.
- `model_switched` carries `{from, to, reason}`. The first two fields are
  `provider:model` labels. Future context frames use the new model's window.
- `event: instructions` has the data `{"paths": [...]}`. It lists the guidance files loaded at the start of a turn or after a file tool result.
- The `done` frame, `POST /api/chat` and the card auto-run response include `instructions`, an array of paths. The global file appears as `<state>/AGENTS.md`. All other paths are relative to the checkout.
- `event: interaction` has the data `{id, kind, payload}`. The kind is `question`, `render` or `secret`. The payload is the same as in
  the interaction row.
- `event: interaction_resolved` has the data `{id, state}`. The state is `answered` or `declined` when the operator answers while the
  run waits. It is `pending` when the wait times out. A display-only render (`await` is `none`) sends `answered` immediately. A render
  with `await` set to `later` sends no resolution frame. Read the row to get its state.
- A recorded transcript has the role `interaction` with the text JSON `{id, kind, title}`. The title is the first question header,
  the render title or the secret label. Read the row by ID to get the payload and the outcome.
- `subagent_started` carries `{id, parent_session, session_id, agent, description, depth}`. The `id` matches the `task` call ID.
  `subagent_event` carries `{id, event: {type, data}}` and uses the chat event names and payloads, recursively for a grandchild.
  `subagent_finished` carries `{id, status, result_excerpt, usage: {tokens, cost}}`. The status is `done`, `error` or `stopped`.
  Cost can be null. An estimated usage count also includes `estimated: true`. If a chat started without a session and recorded
  one to run a task, the `done` response includes the recorded `session_id`.
- A model can report that its reply is not the end of its turn. Then the controller sends at most 3 follow-up requests in a row without a tool call, and `delta` separates the parts with a blank line. After the limit, the transcript has a `system` entry that says so. The trace event `turn.ended` records `final_answer`, `followup_limit`, `stopped`, or the error.
- `done` carries the same response object as `POST /api/chat`. `error` carries a JSON error string. If the client disconnects, the
  controller stops sending frames, but does not stop the run.

### Context occupancy

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/context?card=`, `/api/context?session=`, `/api/context?project=` | Latest snapshot for one card, session or project's chat. Supply one of the three filters. Returns `null` if not measured. |
| GET | `/api/projects/:id/context` | `{chat, cards, compactions}` for the project. `chat` is a snapshot or `null`. `cards` is a map keyed by the ID of each measured card. `compactions` is a map keyed by card ID: `{total, runs: [{session_id, started_at, count}]}`. A card or run without a compaction has no entry. |

A snapshot is `{scope, scope_id, model, tokens, window, estimated, compactions, recorded_at}`. `tokens` counts the prompt and
completion of the latest request, not the sum of all tool rounds. `estimated` marks a local count. `window` is `null` if the model
limit is unknown. `compactions` in a snapshot and in the `context` event counts the current run only.

`GET /api/sessions/:id` includes `compactions: {total, entries: [{id, at, before_tokens, after_tokens}]}` for the whole session, oldest
first. The totals count the recorded `harness_notice` rows with the kind `compaction`. They leave out rows that an undo took back. The
total of a card includes all its runs. A subagent counts in the run that started it. A child card has its own total.

### Repository guidance

Chat and card runs with an enrolled checkout load the state directory `AGENTS.md`, then the checkout root `AGENTS.md`. They use the
root `CLAUDE.md` only if the root `AGENTS.md` is absent. They then load the configured files and globs. A successful read, edit or
grep match loads `AGENTS.md` files from the file's parent directories. The model gets at most 16 KiB per file and 48 KiB of
guidance in total. Recorded sessions keep the loaded text for later turns. Use a new session to load current copies of those files.
The loader fails closed if the host cannot safely open files beneath the checkout or state directory. The guidance cannot change
operator permissions or approvals.

`POST /api/cards/:id/auto-run` adds evidence from at most the two previous attempts to a retry goal. The board event
`attempt.run_outcome` stores the attempt ID, guidance paths, changed paths, error and failed checks. Each check excerpt contains
at most the last 60 lines and 4 KiB. The controller masks common credential formats, but checks must not write secrets to their
output. The retry also includes available operator change requests.

## Operator interactions

An agent asks the operator through the tools `question`, `ask_operator`, `render` and `secret_request`. The controller stores each
request as a row: `{id, kind, project_id, card_id, session_id, agent, payload, state, answer, summary, created_at, answered_at}`. The
state is `pending`, `answered`, `declined` or `expired`. The fields `card_id`, `session_id`, `answer`, `summary` and `answered_at` can
be null. Reads need the viewer role. Answers need the operator role.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/interactions?project=&card=&session=&state=` | List rows. The filters are optional and intersect. `state` is `pending` (default) or `all`. |
| GET | `/api/interactions/:id` | One row, or 404. |
| POST | `/api/interactions/:id/answer` | Answer a question or a render. Body `{answer, summary?}`. Returns the row. |
| POST | `/api/interactions/:id/decline` | Decline. No body is necessary. Returns the row. |
| POST | `/api/interactions/:id/secret` | Body `{value}`. Secret rows only. The response `answer` is `{name}`; it never contains the value. |

- Payloads: a question is `{questions: [{question, header, options: [{label, description}], multiple?}]}` with 1 to 4 questions. A
  render is `{title, html | ui, await}`, where `ui` is an openui-lang program and `await` is `now`, `later` or `none`. A secret is
  `{label, reason, env, placeholder?, save_as?}`; it has no value field.
- A question answer is `{answers: [string | [labels]], note?}`, with one entry for each question. A string is free text. An array
  holds the chosen option labels: one label unless `multiple` is true, and each label must be an option of that question.
- `render` refuses a `ui` program that the panel cannot draw completely: a parse error, an unknown name, a limit or an unsupported
  component. The tool result gives the line and the reason. The controller makes no interaction and sends no notification.
- A chat reply can have `openui-lang` fenced blocks. When a turn of a recorded session ends with a block that the panel cannot draw, the
  controller adds a `system` transcript row that starts with `Interface block check:` and sends it to the model as a user message. It does
  this at most two times for each operator message. It does not do this when the turn stopped or failed, when a limit of the run or a
  spending limit is reached, or when a message waits in the queue. When the correction request itself fails, the turn ends normally:
  the controller adds a `system` row that starts with `Interface block correction failed:`, and `done` holds the first reply. Card runs, child sessions, ACP agents and messaging platform turns get
  no correction request.
- The `done` answer of a corrected turn holds only the last reply. The transcript keeps each reply.
- A render answer can be any JSON. The web UI sends `{button, value?, values}` from an openui-lang page, and the data that a page gives
  to `window.entropy.submit(data, summary)` from an HTML page.
- Errors: 400 for invalid data or the wrong endpoint for the kind, 404 for an unknown ID, 409 when the row is no longer pending.
- Card runs: an automatic run that asks the operator returns the status `waiting_for_operator`, and the card becomes blocked with a
  "waiting for the operator" reason. An answer or a decline makes the card eligible again. It does not start the card. The next run
  receives `Operator answers:` in its goal.

### Root requests

The tool `root_request` makes a row of the kind `root`. See [Root requests](install.md#root-requests). Its payload holds
`machine`, `login`, `reason`, `undo`, `digest` and `spec` (the target, the exact script, the files with their SHA-256 and the
time limit). The generic answer and decline routes refuse this kind. All routes below need a signed-in Admin or Owner. While
sign-in is off, they answer 403. An approval with a password sets the session cookie
`entropy_stepup`. `use_held` needs it, with the same sign-in. Over a connection that is not
loopback or HTTPS, a password and `use_held` get 403, and the view has `encrypted: false`.

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/api/root-requests/:id` | Approve. Body `{digest, password?, use_held?}`. It returns at once; the row stays `pending` with `answer.run` = `running`. |
| POST | `/api/root-requests/:id/view` | `needs_password`, `held_until`, `running`, the card title and the readable file contents. |
| POST | `/api/root-requests/:id/decline` | Body `{note?}`. |
| POST | `/api/root-requests/:id/stop` | Stop the run. |
| POST | `/api/root-requests/:id/forget` | Forget the held password. |

The finished `answer` has `run` (`done`, `failed` or `unknown`), `exit_code`, `stdout`, `stderr`, `approved_by`,
`approved_at`, `digest` and, when it applies, `message`. The card history records `root.approved`, `root.finished`,
`root.declined` and `root.password_refused`.

## Browser screenshots

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/screenshots/:id` | The PNG of a `browser` tool screenshot. The ID has the form `shot-<uuid>`. Same sign-in and role check as other reads (viewer). |

The `browser` tool output is JSON text. `open` gives `{title}`, `read` gives `{title, text, offset, next_offset}` and `screenshot`
gives `{id, path, title, attachment_id}`. The path is local to the controller host; use the ID with this route, or
`attachment_id` with `/api/attachments/:id/content`.

## Memory and dreaming

See `docs/memory.md` for payload shapes.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/memory/graph`, `/api/memory/stats` | Graph and counts. |
| GET | `/api/memory/recall` | Ranked recall for `q`. |
| GET | `/api/memory/explain/:id`, `/api/memory/chain/:id` | Explanation and path. |
| GET | `/api/memory/links` | Links for one entry. |
| POST | `/api/memory/entries` | Create an entry. |
| GET, PUT, DELETE | `/api/memory/entries/:id` | Read, update or delete one entry. PUT takes an optional `expected_updated_at`: 409 if the entry changed, 404 if it was deleted. |
| POST | `/api/memory/entries/:id/retract` | Retract. |
| POST | `/api/memory/links`, `/api/memory/links/remove` | Link CRUD. |
| GET | `/api/memory/dreams` | Dream runs. |
| POST | `/api/memory/dreams/:id/restore` | Restore preimages. |

## Plugins and extensions

See `docs/plugin-api.md` for the plugin SDK and payload shapes.

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/plugins` | List or install plugins. |
| POST | `/api/plugins/:id/{enable,disable}` | Grant or stop. |
| PUT | `/api/plugins/:id/config` | Update config. |
| DELETE | `/api/plugins/:id` | Delete. |
| GET | `/api/plugins/receipts`, `/api/plugins/:id/receipts` | Receipts. |
| GET, PUT | `/api/plugins/:id/storage` | Read scoped storage with `?scope=` or write `{scope?, entries}`. Default scope: `global`. |
| POST | `/api/plugins/:id/call` | Call an exported function with `{function, arguments?}` and return `{result}`. |
| POST | `/api/plugins/emit` | Dispatch one event. |
| GET, POST | `/api/extensions` | Extension metadata catalog. |
| PUT | `/api/extensions/:id/config` | Update config without granting trust. |
| POST | `/api/extensions/:id/{install,enable,test}` | Trust, enable and test. |
| DELETE | `/api/extensions/:id` | Remove. |

## Git and GitLab

See `docs/git-and-gitlab.md` for setup and the trust model.

| Method | Path | Purpose |
| --- | --- | --- |
| GET, PUT | `/api/projects/:id/forge` | Project forge settings. |
| GET, PUT | `/api/projects/:id/forge/gitlab/credential` | PAT presence or replacement for the project's exact GitLab origin. Signed-in Admin or Owner only. |
| POST | `/api/projects/:id/forge/gitlab/credential/remove` | Remove the stored GitLab PAT. Signed-in Admin or Owner only. |
| GET | `/api/forge/whoami?project=` | Test the current GitLab connection. |
| GET | `/api/forge/projects`, `/api/forge/issues`, `/api/forge/merge_requests`, `/api/forge/branches`, `/api/forge/comments` | Paged GitLab listings. |
| POST | `/api/cards/:id/forge/link` | Link a card to an issue or merge request. |
| POST | `/api/cards/:id/forge/import` | Create a card from an item and link it. |
| GET | `/api/cards/:id/forge`, `/api/projects/:id/forge/links` | Links. |
| DELETE | `/api/forge/links/:id` | Unlink. |
| POST | `/api/projects/:id/forge/sync` | Refresh link states. Post completion comments only when using a token. |

For projects enrolled on `github.com`, GitHub item lists and links use the
project PAT if present, or the controller host's `gh` sign-in. These routes
do not configure the publisher or Git transport.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/projects/:id/forge/github/whoami` | Test the selected GitHub connection. |
| GET | `/api/projects/:id/forge/github/issues`, `/api/projects/:id/forge/github/pulls` | Browse the enrolled repository. |
| GET, PUT | `/api/projects/:id/forge/github/credential` | Read presence or save a project PAT. Signed-in Admin or Owner only. |
| POST | `/api/projects/:id/forge/github/credential/remove` | Remove the stored GitHub PAT. Signed-in Admin or Owner only. |

## Git views and card worktrees

See `docs/git-views.md` for the safety model and shapes.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/projects/:id/git/remotes` | Remote names and display-only fetch and push URLs from the enrolled checkout. |
| GET | `/api/git/overview?project=` | Timeline, branches, stashes and status in one call. |
| GET | `/api/git/timeline?project=&since=&first_parent=&branch=` | Bounded, topologically stable commit page. `branch` and `since` take a branch name or an object ID only. |
| GET | `/api/git/commit?project=&sha=` | Commit summary and bounded patch. |
| GET | `/api/git/file_history?project=&path=` | Commits touching one file. |
| GET | `/api/git/branches`, `/api/git/stashes?project=` | Branch and stash listings. |
| POST | `/api/git/branches` | create, checkout_new, checkout, delete (merged only). |
| POST | `/api/git/stashes` | push, apply, pop, drop. |
| GET | `/api/cards/:id/worktree` | Provision or show the card's isolated worktree. It uses an existing card branch again. |
| DELETE | `/api/cards/:id/worktree?force=1` | Remove it and keep the card branch. Without force, refuses uncommitted files or commits on no branch. |

The remotes response is `{remotes: [{name, fetch, push}]}`. `fetch` and `push`
are lists. If the local config has no push URLs for a remote, `push` is the
same as `fetch`. The controller removes user details, queries, and fragments
from display URLs and shows `[hidden]` for unsafe values. It does not follow
config includes or rewrite URLs. A checkout with no remotes returns an empty
list. A missing or unavailable checkout returns `404`. This endpoint does not
select a forge.

## Language servers

See `docs/lsp.md` for states and the registry.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/lsp` | Registry rows with state, resolved path, hints, overrides. |
| PUT | `/api/lsp/:language` | Set the command override and enabled flag. |

## Provider concurrency

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/concurrency` | Per-provider limits and live counters. |
| PUT | `/api/concurrency/:provider_id` | Set or clear `{max}`; `0` pauses the provider. |
| GET | `/api/queue` | Provider queue rows: `{provider_id, depth, items}`. Items appear in drain order. |
| POST | `/api/queue/drain` | Try to run queued work where capacity is available. Returns a report. |
| DELETE | `/api/queue/:id` | Remove one waiting item. Returns `{id, removed}`. It does not stop a run that already started. |

Each queue item is `{id, provider_id, kind, target_id, project_id, enqueued_at}`.

## Skills, MCP servers and registry index

See `docs/skills-and-mcp.md` for the trust model.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/skills`, `/api/mcp` | Catalog records of one kind. |
| POST | `/api/mcp/:id/connect` | Trust-gated handshake and tool listing; never calls a tool. |
| PUT | `/api/mcp/:id/access` | Classify one tool `read_only` or `blocked`. |
| GET | `/api/registry/stats` | Entry counts and last sync per source. |
| POST | `/api/registry/sync` | Index `skills.sh`, `mcp-registry` or `mcpmarket`; returns `next`. |
| GET | `/api/registry/search` | Search the local index: `q`, `source`, `kind`, `limit`, `offset`. |
| GET | `/api/registry/skills/preview?key=` | Inert SKILL.md preview from GitHub raw. |
| POST | `/api/registry/skills/import` | Create an untrusted skill record. |
| GET | `/api/registry/mcp/detail?key=` | One MCP Market page, on demand. |
| POST | `/api/registry/mcp/import` | Create an untrusted MCP record from the official registry. |
| GET | `/api/readiness` | First-run checklist. |
| GET | `/api/permissions/:agent/saved` | Whether an operator saved a policy. |

## Schedules

See `docs/schedules.md` for target and cadence shapes.

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/schedules` | List or create. Writes need `admin`. |
| POST | `/api/schedules/run-due` | Execute all due schedules. Needs `admin`. |
| POST | `/api/cards/:id/schedule` | Create a card target from a card. Needs `operator`. |
| POST | `/api/schedules/:id/run` | Execute one schedule. Needs `admin`. |
| POST | `/api/schedules/:id/enable` | Enable or disable. Needs `admin`. |
| DELETE | `/api/schedules/:id` | Delete. Needs `admin`. |
| GET | `/api/projects/:project/recipes/schedules` | List recipe schedules. Needs `viewer`. |
| POST | `/api/projects/:project/recipes/:name/schedule` | Create a recipe schedule. Needs `operator`. |
| POST | `/api/projects/:project/recipes/schedules/:id/run` | Execute one recipe schedule. Needs `operator`. |
| POST | `/api/projects/:project/recipes/schedules/:id/enable` | Enable or disable. Needs `operator`. |
| DELETE | `/api/projects/:project/recipes/schedules/:id/delete` | Delete. Needs `operator`. |

Recipe schedules need `operator` for writes; the general schedules above need
`admin`. See [Roles](#roles).

## Sessions, runs and messaging

On Linux, the messaging gateway uses Rustls and the controller host's
certificate roots for secure WebSockets, IMAP on port 993, and implicit TLS
SMTP on port 465. If the controller uses `SSL_CERT_FILE` or `SSL_CERT_DIR`,
include all the certificates it must trust in standard PEM format in the
selected trust paths. The server certificate must identify the configured
host in a Subject Alternative Name. A matching Common Name alone is not
sufficient.
Android's TLS configuration is unchanged.

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/sessions` | List or create sessions. |
| GET | `/api/sessions/search`, `/api/sessions/:id`, `/api/sessions/:id/transcript`, `/api/sessions/:id/injections` | Session views. Search matches goals, titles and transcripts; it folds ASCII case only and treats `%` as any run of characters and `_` as one character. `limit` (1–1000) pages results newest first; `cursor` continues exclusively from a previous page's last `updated_at|id` pair and needs a `limit`. |
| GET | `/api/cards/:id/transcript?session=` | `{session, entries, runs}` for a card run; `null` if none was recorded. `runs` contains session IDs. An omitted or unknown `session` selects the latest run. |
| GET | `/api/cards/:id/build-logs` | Redacted verification previews by attempt and phase, newest attempt first. With both `attempt` and `phase` (`base`, `candidate`, or `shared_tree`), returns `{output}` for that card only. |
| POST | `/api/sessions/:id/{inject,stop,reconcile}` | Session control. |
| GET | `/api/messages?project=&card=&session=&channel=&thread=&participant=&unread_for=` | List messages in a project. The project is required. Other filters are optional. Viewer. |
| GET | `/api/messages/threads?project=&card=&session=` | List thread summaries in a project. The project is required. Card and session are optional. Viewer. |
| POST | `/api/messages` | Send a message with files to agents in the project. Operator. |
| POST | `/api/messages/broadcast` | Broadcast a message. |
| GET | `/api/transfers/:id/content` | Download a transferred file by `transfer_id`. Viewer. |
| GET | `/api/transfers/stats` | Controller store totals: `{blobs, bytes, references}`. Viewer. |
| GET | `/api/runs`, `/api/runs/:id` | Worker runs. The list holds every open run and the 200 newest closed runs, newest first. Add `?finished=N` for another number of closed runs, or `?attempt=` to get the newest run of one attempt. |
| POST | `/api/runs/:id/heartbeat`, `/api/runs/:id/terminal`, `/api/runs/reclaim` | Run lifecycle. Reclaim marks each active run without a report for `timeout_secs` (default 600) as failed. `project_id` limits it to one project. |
| GET | `/api/effects/:key` | Effect ledger. |

The message list returns rows with `id`, `project`, `sender`, `recipients`,
`channel`, `reply_to`, `body`, `files`, `created_at` and `read_by`, newest
first. Each transferred file has `name`, `size`, `sha256` and `transfer_id`.
`read_by` contains `{address, read_at}` for each recipient who read or
acknowledged the message. An absent address has not read it. A `null`
`read_at` is a legacy read with no known time. The HTTP list does not mark
messages as read. Old rows can lack a timestamp or card or session scope.

The card and session filters match the send scope or a session that read the
message through `agent_message`. The `thread` filter takes the root message
ID, not the ID of a reply. `participant` matches the sender or any recipient.
`unread_for` matches messages delivered to the specified address but not yet
read by that address. The filters apply together. Viewers and operators can
read project conversations. The agent tool only reads the caller's own Inbox
in its project.

The threads endpoint returns `{root_id, channel, participants, last_at,
count, unread_count, subject}`, newest first. The subject is the root's first
line, limited to 2 KiB. The counts and participants describe the messages in
the requested scope. `unread_count` counts messages with at least one unread
recipient, not the number of unread recipients.

A successful `agent_message` send or read adds a `message` transcript
entry. Its `text` is JSON with `id`, `direction` (`sent` or `received`),
`sender`, `recipients`, `channel`, `reply_to`, `body_excerpt`, and `files`.
A received message with transferred files also has `delivered_paths`.
The UTF-8 excerpt is at most 2 KiB. Chat streams the same JSON as `event:
message`, nested in `subagent_event` when a subagent makes the call. The
model's tool result is unchanged.

To send, specify `project`, `recipient` (or `recipients`), and optionally
`body`, `card`, `session`, `channel` and `reply_to`. A `reply_to` is the
numeric ID of a message in the same project. A missing or out-of-project
target returns 400. For `multipart/form-data`, put this
JSON in the first field, `metadata`. Put each file in a `files` part with a
file name. For JSON requests up to 16 MiB, set `files` to a list of
`{name, data_base64}` objects. The response is `201` with `{id}`.

The project settings `transfers.max_file_bytes`,
`transfers.max_message_bytes` and `transfers.retention_days` default to
2,000,000,000, 10,000,000,000 and 30. Retention starts after the last
message reference goes away. Backups include the transfer store.

Child sessions expose `parent_id` and, for card runs, `card_id`. They do not appear as separate card runs in `runs`. The parent
transcript has a `subagent` entry for each child. A child card created by the
delegation service has a `child_card` entry in its parent's run transcript.
Its JSON text has `card_id`, `title`, `status`, `assignee`, `result_excerpt`
and `usage`. The last two can be `null`. When present, usage has `tokens`,
`cost` (`null` if unknown), and optional `estimated: true`. The entry keeps
its index when a transcript read refreshes it. This is a card transcript
snapshot, not a chat SSE event. An operator can send `{"project_id":"..."}` to `POST /api/sessions/:id/stop`
to require that project; the request returns 404 if the session belongs to another project. Stop also stops active descendants.

## Knowledge, usage and traces

| Method | Path | Purpose |
| --- | --- | --- |
| GET, POST | `/api/knowledge/notes`, `/api/knowledge/todos`, `/api/knowledge/plans`, `/api/knowledge/artifacts` | Knowledge objects. |
| POST | `/api/knowledge/plans/:id/{review,edit}` | Plan actions. |
| POST | `/api/knowledge/pin` | Pin an entry. |
| GET | `/api/knowledge/pinned`, `/api/knowledge/search` | Pins and search. |
| GET | `/api/usage`, `/api/usage/export` | Usage summary and records. |
| GET | `/api/traces`, `/api/traces/:id`, `/api/traces/:id/export/:format` | Traces. |
| GET | `/api/notifications` | List inbox entries. |
| POST | `/api/notifications/:id/read` | Mark an inbox entry as read. |
| POST | `/api/otlp/export` | Force an OTLP export. |
| POST | `/api/maintenance/prune` | Prune history with `{keep_days?}` (default 30, range 1 to 3650). Returns a report. Unlike the automatic operational sweep, this can prune usage. |

## Statistics and prices

The Stats view (web, M7.33) uses these routes. The full contract and the accounting rules are in
`docs/evidence/M60-stats.txt`.

| Method | Path | Role | Purpose |
| --- | --- | --- | --- |
| GET | `/api/stats` | viewer | Usage statistics for a range: totals, series, groups, tools and a daily heatmap. |
| GET | `/api/pricing` | viewer | Catalog status (`fetched_at`, `last_error`, `providers_known`, `models_known`) and the `overrides`. |
| GET | `/api/pricing/lookup?provider=ID&model=ID` | viewer | The price that applies now: `{price, source, priced}`. |
| PUT | `/api/pricing/overrides` | admin | Add or replace an override. Returns the override. |
| DELETE | `/api/pricing/overrides?provider=ID&model=ID` | admin | Remove an override. Returns `{deleted}`. |
| POST | `/api/pricing/refresh` | admin | Start a models.dev download. Returns 202 `{queued}`; `false` means a refresh is already running. |

`GET /api/stats` query parameters. Encode each value with `encodeURIComponent`:

| Parameter | Values |
| --- | --- |
| `from`, `to` | RFC 3339 or `YYYY-MM-DD` (UTC midnight). Both bounds are inclusive. The default is the last 30 days. |
| `range` | `all` for all history. Do not send `from` or `to` with it. `from=all` is not valid. |
| `project` | A project ID, or `all`. |
| `provider`, `model` | A provider ID and a bare model ID. |
| `kind` | `chat`, `card` or `schedule`. |
| `bucket` | `hour`, `day` or `week`. The default comes from the range: 2 days or less `hour`, 90 days or less `day`, else `week`. |

A bad value, a reversed range, or more than 400 days without `range=all` gives 400 `{error}`.

Response rules:

- Buckets and heatmap dates are UTC. Weeks start on Monday. There is no time zone parameter.
- `totals.cost` and `by_model[].cost` are `{input, output, cache_read, cache_write, reasoning, total}`. Each field is a
  number in USD or `null`. In `series`, `series_by_model[].points`, `heatmap` and the other groups, `cost` is a number
  or `null`.
- Unknown is `null`, never 0. A group that has only unpriced requests has `cost: null`. A group with some unpriced
  requests has the known subtotal; `totals.unpriced_requests` and `series[].unpriced` give the count. An empty bucket
  has cost 0.
- Ratios (`error_rate`, `cache_hit_rate`, `priced_share`) are 0 to 1, or `null` when there is no denominator.
- `tokens` is `input + output + cache_read + cache_write`.
- `by_model[].price_source` is `models.dev:<provider>/<model>`, `override`, `reported` or `unknown`.
  `by_model[].priced` is true when a record of the model has a known cost.
- `by_project[].project_id` is `null` for work with no project ("Unassigned").
- Prices are USD per 1M tokens.

## Authentication

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/auth/state` | Public. Returns `{required, env_forced, has_users, principal}`. `principal` is `{id, name, role}` or `null`. |
| POST | `/api/auth/setup` | Public, only while no user exists. Body `{name, password}`; the password has at least 12 characters. Creates the first owner, signs it in and returns `{token, principal, created_at}`. A second call returns 409. |
| POST | `/api/auth/login` | Body `{name, password}`. Returns `{token, principal, created_at}`. A wrong name or password returns 401 `{"error": "invalid credentials"}`. After 5 wrong passwords in 10 minutes from one address, each new try from that address waits 1, 2 and then 4 seconds. When 4 tries from the address wait already, the answer is 429 with `Retry-After`. |
| POST | `/api/auth/logout` | Revokes the session and clears the cookie. |
| PUT | `/api/auth/settings` | Owner. Body `{required}`, a boolean and no other field; any other body returns 400. Returns `{required}`. To turn sign-in off, an Owner session is necessary if an owner exists. Returns 409 when you turn sign-in on and no owner exists. Returns 409 when you turn it off while `ENTROPY_REQUIRE_AUTH` is set, while hosts are enrolled, or on a network listener without `ENTROPY_ALLOW_OPEN_LISTEN=1`. |
| GET | `/api/auth/users` | Signed-in Owner, even when sign-in is optional. Returns `[{id, name, role}]`. It never returns password data. |
| DELETE | `/api/auth/users/:name` | Signed-in Owner, even when sign-in is optional. Removes one user. Removal of the last owner returns 409. |
| PATCH | `/api/auth/users/:name/role` | Signed-in Owner, even when sign-in is optional. Body `{role}`. Returns `{id, name, role}`. The password does not change. A lower role ends the user's sessions. A promotion or the same role keeps them. Returns 404 if the user does not exist and 409 if the user is the last Owner and the new role is lower. |
| POST | `/api/auth/password` | Signed-in Owner after the first owner exists, even when sign-in is optional. Body `{name, password, role}`; the password has at least 12 characters. Creates a user or changes the password and role of a user. Changes end the user's sessions. The last Owner cannot change to a lower role. |
| GET | `/api/auth/session?token=` | Public. Returns the principal for the token, or 401. |
| POST | `/api/auth/revoke` | Body `{token}`. Revokes that token and returns `{revoked: true}`. |
| GET | `/api/health` | Public health check. |

A new password has at least 12 characters, also through an account link
(`POST /api/auth/redeem`). Stored passwords are not changed. The controller
checks at most 4 passwords at the same time. When all places are in use, the
sign-in, setup, password and redeem routes return 503 with `Retry-After`.

### Sessions

`POST /api/auth/login` and `POST /api/auth/setup` set the cookie
`entropy_session` (`HttpOnly`, `SameSite=Strict`, `Path=/`). The web panel
uses this cookie. Same-origin requests send it automatically, and scripts in the
page cannot read it. Other clients, such as the CLI, send the `token` from the
JSON body in the header `Authorization: Bearer <token>`. When a request has
both, the controller uses the bearer token.

A session ends after 30 days without use. The cookie has the `Secure`
attribute when a proxy sends `X-Forwarded-Proto: https`.

### Roles

When sign-in is on, the controller compares the role of the session with the
least role that the request needs. The roles are ordered:
`viewer` < `operator` < `admin` < `owner`.

| Request | Least role |
| --- | --- |
| `GET` and `HEAD` on any route | `viewer` |
| Writes to cards, chat, runs, the queue, projects, and `/api/permissions/approvals/...` | `operator` |
| Writes to `providers`, `permissions`, `plugins`, `mcp`, `extensions`, `registry`, `skills`, `schedules`, `model-routes`, `concurrency`, `lsp`, `agents`, `otlp`, `maintenance`, `settings`, `sections` and `pricing` | `admin` |
| `/api/auth/password`, `/api/auth/settings` and `/api/auth/users` (all methods) | `owner` |

Verified exceptions (t_f6adc678; the route catalogue is the source of truth):

- Recipe schedules and card-target schedules need `operator` for writes, not
  `admin`: `POST /api/projects/:project/recipes/:name/schedule`,
  `POST /api/projects/:project/recipes/schedules/:id/run`,
  `POST /api/projects/:project/recipes/schedules/:id/enable` and
  `DELETE /api/projects/:project/recipes/schedules/:id/delete`, and
  `POST /api/cards/:id/schedule`. Only the general `/api/schedules` writes
  need `admin`. Their reads need `viewer`.
- Board event memory reads need `operator`, not `viewer`:
  `GET /api/projects/:project/event-memory/events`. Profile event-memory reads
  (`.../profiles/:profile/event-memory...`) need `viewer`. Event-memory purges
  (`DELETE .../event-memory/events/:seq`, both scopes) need `admin`.
- Anonymous: with sign-in on, every route in these families returns 401
  without a session. With sign-in off, they are open.

A request without a session returns 401 `{"error": "sign in required"}`. A
role that is too low returns 403, for example
`{"error": "the admin role is required", "required": "admin", "role": "operator"}`.
When sign-in is off, routes that explicitly require sign-in still check roles.

### Request rules

These rules apply to each `/api` request, including streams and file uploads.
A refused request returns 403, or 415 for the content type.

The server also limits each request. The request head can have 64 KiB and 128
headers. The server refuses an unclear body length. A caller without access can
send at most 256 KiB. A route accepts at most 64 MiB, unless the route states
another limit. A connection that sends nothing closes after 3 minutes.

While sign-in is off:

- The request must come from the controller host.
- `Host` must be a loopback address (`127.0.0.0/8` or `[::1]`) or `localhost`,
  with any port.
- A browser request must be same-origin. The controller reads
  `Sec-Fetch-Site`. If the browser does not send it, `Origin` must name the
  same host and port as `Host`. The provider sign-in callback is the only
  exception.
- A write with a body must send `Content-Type: application/json`.
  `POST /api/messages` also accepts `multipart/form-data`. For a write without
  a body, or for an upload, the same-origin rule protects the request.

While sign-in is off, and `ENTROPY_ALLOW_OPEN_LISTEN` is not set, the
controller also refuses a request that has a forwarding header, such as
`X-Forwarded-For` or `Forwarded`. A proxy that adds
no such header is not detected. Turn sign-in on before you use a reverse proxy.

With `ENTROPY_ALLOW_OPEN_LISTEN=1`, the controller also accepts clients on
other hosts, and a `Host` that is an IP address or the host name in
`ENTROPY_LISTEN`. It refuses other names.

While sign-in is on, `Host` can be any name. A request that changes state
without an `Authorization: Bearer` header must be same-origin. A reverse proxy
must pass `Host` or send `X-Forwarded-Host`, if the browser does not send
`Sec-Fetch-Site`. When the proxy sends `X-Forwarded-Proto: https`, an `Origin`
that starts with `http://` is not the same origin.

The service does not start on a non-loopback address while sign-in is off. Set
`ENTROPY_REQUIRE_AUTH=1`, or set `ENTROPY_ALLOW_OPEN_LISTEN=1` to let every
client that reaches the address control the controller.

The controller runs at most 32 of the panel's repeated reads at the same time,
for example board, session, transcript, run and usage reads. When all places are
in use, such a read gets `503` with `Retry-After`. Health, sign-in, streams,
terminals, uploads, writes and worker or phone control have no such limit.
