# Hermes-style kanban workflow for Entropy

Sourced from https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban ,
the Kanban tutorial, worker-lanes documentation and CLI reference. Research was
done on 2026-11-29; this is the target workflow, not a statement that every
piece is implemented.

## Statuses

`triage -> todo -> ready -> running -> review|blocked|done -> archived`.
`canceled` remains for operator cancellation. Done cards are not reopened:
archive a card and create a remediation child linked to it.

## Triage and decomposition

- A raw idea enters `triage`. `specify` rewrites goal, approach and acceptance
  criteria and promotes it to `todo`.
- Decomposition creates child cards linked parent -> child. A child stays
  `todo` until every parent is done or archived. Parents are not completed
  merely because children finish; the orchestrator decides.
- The child worker receives the parent's most recent completion summary and
  structured metadata.

## Dependencies

- `link(parent, child)` records the edge, emits `dependency_wait` and demotes a
  ready child to `todo` when the parent is open.
- `unlink(parent, child)` releases the gate and promotes the child to `ready`
  when no parent remains open.
- Linking a running child is refused because the edge cannot serialize a claim
  already taken. Cycles and cross-board links are rejected.

## Blockers

Kinds: `dependency`, `needs_input`, `capability`, `transient`.

- A dependency block with an open parent waits in `todo` and auto-resumes when
  the parent completes. Without an open parent it is stored as `needs_input`.
- Other kinds move the card to `blocked` for a human.
- Unblock restores the source phase: review for review-origin work, `todo`
  while a parent is open, otherwise `ready`.
- Same-cause block/unblock/re-block recurrence limit is 2, after which the card
  goes to `triage`. The counter survives unblock and resets on completion.
- Spawn failures have a separate default limit of 2; protocol violations
  (clean exit with no terminal handoff) default to 3. Provider rate limits,
  5xx, timeouts and quota are neutral requeues; auth, model and TLS errors
  block immediately.

## Claims and liveness

The dispatcher promotes ready work, claims atomically, spawns the assignee and
reclaims stale or dead workers. Leases have a TTL, but reclaim requires a dead
process. A live worker extends its lease even without tool calls. A stale
timeout plus a heartbeat window handles long-running work. `expected_run_id`
fences a reclaimed worker. Each worker must end with exactly one terminal call:
complete, request review, or block.

## Review and completion

- `request_review(summary, metadata, reviewer?)` closes the implementation run
  and moves the card to `review`; a reviewer may be dispatched.
- `request_changes(reason)` closes the review run and routes the card back to
  the original implementer without consuming a block recurrence.
- A reviewer's `complete` finalizes the card.
- `complete` requires a summary; recommended machine-readable metadata covers
  changed files, verification, dependencies, blocked reason, retry notes and
  residual risk. Artifacts are copied to durable storage before scratch
  cleanup, and a missing declared artifact keeps the card in flight.
- A completion contract can bind the card to an exact target, PR and required
  checks. Missing, pending, failed, stale or unreadable checks refuse
  completion and leave the card active for retry.

## Human operations

Create, show, list, comment, link, unlink, block, unblock, complete, archive,
assign, edit, promote, request review, request changes, reopen review, inspect
runs and attachments, plus bulk complete/block/unblock/archive/reopen-review.
Archive is the recoverable path; dashboard hard delete is a separate
destructive API.

## Entropy status

Board, dispatch, delegation and lifecycle already cover parts of this. The
gaps being implemented now are triage/todo/archive states, specification and
decomposition, typed blockers with recurrence, dependency demotion/promotion,
request-changes and reopen-review, completion contracts with handoff metadata,
classified failures and terminal-handoff enforcement. Multi-board hard
isolation, tenant namespaces and profile allowlisting remain queued from the
gap review.
