# M773: subagent blocks in chat and transcripts (UI)

Kanban task t_8bbe03c6 (subtask of t_03459ff7). Worktree `/arboretum/entropy-wt/subagents`, branch `lane/subagents`. Work is unstaged.

## What was built

| Surface | Behaviour |
| --- | --- |
| `lib/chatstream.js` | `applyEvent` folds `subagent_started`, `subagent_event` and `subagent_finished` into `{kind: 'subagent'}` parts. A child's events run through the same reducer (recursion). Both wire forms work: nested frames wrapped in `subagent_event` under the immediate parent (the real backend form) and flat frames routed by `parent_session`. Out-of-order frames (finished or a nested event before started) create the block once and keep its status. The `task` tool call (id = subagent id) becomes the block. A task whose result arrives with no child (refused: unknown agent, too many siblings) turns back into a generic `task` row. At stream end, a running block becomes `stopped` (after Stop) or `no result`. |
| `lib/subagents.js` | Status labels and tones, `asksIn` (approvals and questions inside children, for hoisting), tokens and cost text (`~` when `usage.estimated`, "cost unknown" for null, never `$0` for unknown), `parseSubagentEntry` (a recorded `running` entry becomes `status unknown`), `agentCompletions` for `@`. |
| `SubagentBlock.svelte` | Header: status (spinner while running), agent, description, tokens and cost, an expand toggle (`aria-expanded`). Body: the task prompt (disclosure), the child's parts drawn by the page's own part renderer (thinking, `ToolCallRow`, approvals, interactions, nested blocks), the result excerpt, then Open session. Open while running, closed when done. Pending approvals and questions of a collapsed block show under its header. |
| `SubagentTranscript.svelte` | A recorded block reads `GET /api/sessions/:id/transcript` only when it is expanded. Nested recorded blocks recurse. |
| Chat (`ChatView.svelte`) | Live and reloaded blocks. The header state shows `waiting for approval` for a nested approval and `stopping` during Stop. Stop with a session posts `POST /api/sessions/:id/stop` `{project_id}` and keeps reading the stream until it ends, so `subagent_finished {status: stopped}` renders. A refused stop request, or a stream that does not end within 20 s, falls back to aborting the fetch. Without a session, Stop aborts as before. A sessionless chat adopts the parent session from `subagent_started.parent_session` or from `done.session_id`. Later turns, Stop and the session label use it, and the turn shows "Recording started with this message" once. Open session opens the child in Chat. A child session (`parent_id`) is read-only: a note with "Open the parent chat", and the composer is disabled. |
| Zen | Blocks fold into the work line ("Working… · 2 subagents"). Pending child approvals show under the collapsed line (`[data-zen-pinned]`). |
| Card transcript, Sessions view | `subagent` entries render as blocks and count in Zen. In Sessions, a child session shows the read-only note with links to the parent session and the parent chat; Steer and Queue are disabled. Stop session now sends `{project_id}`. |
| Composer | `@` lists the agents from `GET /api/agents?project=ID` (the global list is the fallback; the orchestrator is left out), each with a description (definition description, else the first line of the system prompt, else the model), then the tools. Agents and tools are ranked and capped apart. An agent is inserted as `@name ` and the text is sent as typed. |

## Backend facts the UI follows

From the backend owner (task103): the subagent id is the task tool call id. Descendant frames come wrapped recursively in `subagent_event`. The controller records no `task` row for a task that started a child, so a recorded `task` row is a refused task and is always shown (no count-based dedup). The persisted `subagent` entry has `usage` and is written as `running` before dispatch. `done` may carry `session_id`. Stop requires `{project_id}`. Child sessions are read-only for chat.

## Commands and output

```
$ cd web && npm test
ℹ pass 340
ℹ fail 0

$ TMPDIR=/arboretum ENTROPY_BIN=/arboretum/backup-test-build/release/entropy-server SCRATCH_DIR=/arboretum/entropy-m773/scratch \
  CONTROLLER_PORT=18290 WEB_PORT=18291 SHOT_DIR=/arboretum/entropy-m773/shots SUITES=m773 GREP='m773 ' test/browser/scratch.sh
# total 16  pass 16  fail 0  skip 0

$ ... SUITES=m773,m726,m728,m729,m731,m732,console,capabilities,orchestrator,uploads test/browser/scratch.sh
# total 222  pass 213  fail 3  skip 6
```

Two of the three failures in the regression run were the console `@tool` test, which now has agents ahead of the tools in the list. The test was updated to skip to the first tool. The rerun of `console,m728` gave `# total 36  pass 34  fail 1  skip 1`. The remaining failure, `m728 live read-only`, also fails on the unchanged base commit e9c7054 against the same controller binary (a 404 console line for `/api/checkpoints` from the older binary), so this change did not cause it.

`web/dist` was restored after each build (`git checkout -- web/dist && git clean -fdq web/dist`).

## Browser coverage (suite m773)

The stream is fed through `window.__sse`. Every write is mocked with `page.route`.

1. Two parallel subagents and one nested (recursive wire form). The task call is the block. Live spinner, out-of-order finish, error tone, usage, keyboard expand, result, Open session. Desktop and 360px.
2. An approval inside a nested child is hoisted under the collapsed block, and Approve works by keyboard (desktop and 360px).
3. Zen line with the count, and the pinned approval (desktop and 360px).
4. Stop: one `POST /api/sessions/ses-m773p/stop` with `{project_id}`, no abort, `stopping` state, children end `stopped`, `~10 tokens · cost unknown`.
5. A sessionless chat adopts `parent_session`, shows the note once, and Stop and the next turn use it.
6. A sessionless chat adopts `done.session_id`.
7. Reloaded: the usage shows, a refused `task` row stays visible, a recorded running entry shows `status unknown` with no spinner, and the child transcript is read only on expand. Open session gives the read-only child with a disabled composer, and the link goes back to the parent (desktop and 360px).
8. Card transcript and Sessions view blocks, Zen count, and the read-only child in Sessions (desktop and 360px).
9. `@` completion: project and global agents, no orchestrator, descriptions, ArrowDown and Enter, the text sent as typed (desktop and 360px).
10. At 360px: long names, descriptions and results cause no sideways scroll.

Screenshots: `/arboretum/entropy-m773/shots/m773-*.png` (running, done, hoisted, zen, stopped, reloaded, child, card, sessions, mention and 360, at desktop and mobile where listed).

## Files

New: `web/src/lib/subagents.js`, `web/src/components/SubagentBlock.svelte`, `web/src/components/SubagentTranscript.svelte`, `web/test/subagents.test.js`, `web/test/browser/suites/m773.cjs`.
Changed: `web/src/lib/chatstream.js`, `web/src/lib/zen.js`, `web/src/lib/toolfmt.js`, `web/src/lib/orchestrator.js`, `web/src/lib/store.svelte.js` (`ui.chatBound`), `web/src/components/ChatView.svelte`, `ChatComposer.svelte`, `ZenWork.svelte`, `CardTranscript.svelte`, `SessionsView.svelte`, `web/src/style.css` (M773 block), `web/test/browser/run.cjs`, `web/test/browser/suites/console.cjs` and `capabilities.cjs` (agents now share the `@` list).

## Caveats

- Everything was tested against mocks. The scratch controller binary (`/arboretum/backup-test-build`) does not have the M73 backend, so no real subagent stream was exercised.
- The adopted parent session of a sessionless chat (`ui.chatBound`) lasts only as long as the tab.
- Open session from a chat block opens the child in Chat. From a card or Sessions transcript it opens the Sessions view.
- `web/README.md` and DESIGN.md were not updated (out of scope for this lane).
