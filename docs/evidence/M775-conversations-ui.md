# M775: message rows, Conversations view and child-card blocks (UI)

Task: t_26c2a5f9 (subtask of t_bdd279be). Worktree `/arboretum/entropy-wt/convo`, branch `lane/convo`. All changes are unstaged.

## What was built

| Part | Where | What |
| --- | --- | --- |
| Message line | `MessageRow.svelte` | `sender → recipients` or `→ #channel`, id, time, "sent"/"received" label with a different bar and tint, Markdown clamped to six lines with "more", "↳ reply to #id" (it scrolls to the message on the page, or opens Conversations at it), file chips (name, size, download from `/api/transfers/:id/content`, inbox path for received files), read state with the readers in an `InfoNote` |
| agent_message call | `MessageCall.svelte` | The call's messages as lines, plus Raw and Copy for the exact call. `join`, `take_wake` and `ack` draw as a muted system line ("joined #release", "acknowledged #42") |
| Pairing | `lib/messages.js`, `lib/chatstream.js`, `lib/toolfmt.js` | Live: a `message` frame goes to the earliest pending `agent_message` call that can make that direction (send/post/ask/process: sent; read/unread: received). `tool_result` confirms or corrects the pairing from the ids in its output. When the pairing is ambiguous, the message stands alone. Recorded: ids in the call outputs decide first, then position within the run |
| Read state | `readState` | `read_by` lists only readers. `recipients` is the denominator: `✓ delivered`, `✓✓ 2/3 read`, `✓✓ read`. A `read_at` of null is a read with "time unknown". Transcripts read it once from `GET /api/messages?project&card` or `&session` |
| Zen | `lib/zen.js` | Messages fold into the work line: `Worked · 1 tool · 2 messages` |
| Conversations | `ConversationsView.svelte` | Ops view `?view=conversations`, card inspector tab, session detail tab. Thread list (subject, channel, participant chips, count, unread badge, last time). Filters: Channel, Participant (agents plus thread participants), Unread only. Thread with reply nesting (depth capped at 4), files and read state. Reply (`reply_to`) or New message, multipart `POST /api/messages`, operator role (`RoleNeed` for a viewer). States: loading, empty, no match, error with Retry, 404. Without the thread endpoint, threads are grouped from the message list |
| Child card | `ChildCardBlock.svelte` | The `.sub` look: status badge, title, assignee, usage (`~` when estimated), result excerpt, Open card (`selectCard`). It stays visible in Zen |
| Docs | `DESIGN.md` | Ops group row; one "Agent messages and conversations (M775)" component rule |

## Backend facts the UI follows (from the M75 backend owner on IRC)

- `message` SSE comes after `tool_call` and before `tool_result`. A recorded message row comes before its `tool` row. The tool_call frames of one provider batch all arrive first.
- `ask`, `post` and a `process` that replies each emit a `sent` message. `join`, `take_wake` and `ack` emit none.
- `POST /api/messages`: JSON or multipart metadata, `recipient`, non-blank `body`, optional numeric `reply_to` (400 when the target is not in the project), answer 201 `{id}`. The UI also accepts a bare id.

## Commands and results

```
$ cd web && npm test
ℹ pass 356
ℹ fail 0
$ node --test test/messages.test.js
ℹ tests 16  pass 16  fail 0
$ npm run build
✓ built in 1.42s
$ TMPDIR=/arboretum ENTROPY_BIN=/arboretum/backup-test-build/release/entropy-server SCRATCH_DIR=/arboretum/entropy-m775/scratch \
  CONTROLLER_PORT=18390 WEB_PORT=18391 SHOT_DIR=/arboretum/entropy-m775/shots SUITES=m775 GREP='m775 ' SKIP_BUILD=1 test/browser/scratch.sh
# total 17  pass 17  fail 0  skip 0
$ ... SUITES=m770,m775 ... test/browser/scratch.sh
# total 28  pass 28  fail 0  skip 0
$ ... SUITES=m726,m728,m729,m731,m732,m770,m773,views,navigation,alignment ... test/browser/scratch.sh
# total 181  pass 172  fail 9  skip 0
```

The 9 failures in the regression run: 2 were in m770. It expected ArrowDown from Sessions to reach Workstations. The new rail entry
sits between those views, so the test now presses ArrowDown twice; it passes. The other 7 are console 404s for `/api/checkpoints`.
The scratch binary (`/arboretum/backup-test-build`) has no checkpoint endpoint, and the card and chat transcripts read it before this
change. These 7 are not caused by M775.

## Test coverage

- Unit (`test/messages.test.js`): entry parse and defaults, route text, read state with recipients as the denominator and legacy reads,
  unread for an address, pairing (batch of calls with the earliest pending call, correction by the result id, ambiguity, recorded order
  with message rows before tool rows, `process`), system lines, `resultIds`, `transcriptItems` and `chatHistory`, Zen counts, thread
  paths, mapping, grouping, filters, options, reply tree, and the child-card model.
- Browser (`suites/m775.cjs`, 17 runs): see `web/test/browser/README.md`, section Conversations (M775).

## Screenshots

`/arboretum/entropy-m775/shots/`: `m775-live-{desktop,mobile}.png`, `m775-batch.png`, `m775-zen.png`, `m775-reloaded-{desktop,mobile}.png`,
`m775-card-{desktop,mobile}.png`, `m775-inspector-{desktop,mobile}.png`, `m775-conversations-{desktop,mobile}.png`,
`m775-sent-{desktop,mobile}.png`, `m775-refused.png`, `m775-sessions-{desktop,mobile}.png`, `m775-360.png`.

## Caveats

- Everything was tested against mocks. The scratch binary does not have the M75 backend, so no real message stream, thread endpoint or
  reply POST was exercised in the browser. Rebuild the server from `lane/convo` and run `GREP='m775 '` with a live read-only test before release.
- `GET /api/messages` rows have no `direction`. The Conversations view treats a message as sent when the signed-in operator (or `operator`) wrote it.
- `resultIds` reads a bare id, `{id}`, `{message_id}`, `{reply_id}` and lists of them. A result in another shape leaves the positional pairing as it is.
- The child-card entry is refreshed only when the card transcript is read again (`ui.transcriptRev`). There is no live card SSE.
