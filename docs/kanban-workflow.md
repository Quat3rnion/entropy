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

## Automatic project workflow

Auto-dispatch includes automatic triage, even if the project previously
disabled triage. To stop both, turn off auto-dispatch, then clear
**Enable automatic triage** in Control Center and save. You can also run
triage without auto-dispatch. A triage pass can specify one card, split larger work
into linked Todo cards, or ask the operator for clarification. The pass
cannot edit the checkout or use worker tools.
A split keeps its source card as a tracker; the child cards wait only for
their actual dependencies.

When one split child depends on another child's code change, the
controller must verify that change in the Git base for the next worker.
In a patch-only project, a child can reach Done before its patch lands.
The dependent card waits until the controller can verify the prerequisite
in its base. The controller does not apply or publish the patch to clear
the dependency.

An administrator selects a named specialist as the automatic reviewer.
If the specialist profile or agent definition changes, an administrator
must confirm it again. The normal worker policies still apply.
Automatic implementation edits use a card worktree, not the enrolled
source checkout.

A verified candidate goes to Review. The reviewer uses a new, read-only
session. It gets the approved review instructions, the exact verified patch
and its check results, and the card requirements. It does not read the
worker's transcript, use tools, or publish changes. If the
reviewer requests changes, the controller can start up to two rework rounds.
If the evidence is incomplete or unsafe to send, the result is unknown, or
the limit is reached, the card stays open for the operator. The controller
does not retry an unknown review.

If the reviewer or implementer definition, profile or route changes after the
run, the card stays in Review and you receive one notification. If the review
request cannot reach the reviewer, the controller tries again after 5 minutes.
The wait doubles after each try, up to 1 hour. A restart starts again at 5
minutes.

A draft pull request or merge request has no failure limit. If Entropy cannot
read it about 30 times in sequence, you receive one warning, and Entropy
continues to try.

Reviewer sign-off does not replace a publication policy or a required forge
check. For a patch-only project, an approved candidate can go directly to
Done. For a forge-backed project, the existing publication workflow still
checks the exact candidate and any required approvals or checks before Done.

After a merge, the controller fetches the target branch into
`refs/entropy/merged/<digest>/<branch>` in the enrolled checkout. The digest
names the forge, host and repository, so a project with a new remote does not
use old history. The controller moves the local default branch only as a clean
fast-forward, and records what it did, or why it left the branch alone, in a
`publish.base_*` card event. New card worktrees start from that ref when it
contains all commits of the local default branch.

The controller leaves the branch alone when:

- the project directory or remote changed after the merge,
- the ref or the branch is a symbolic ref,
- tracked files changed, or a filtered file looks changed (no filter runs),
- an untracked or ignored file is where the merge adds a file,
- a Git operation is in progress, or another worktree has the branch,
- a card run uses the enrolled checkout, or
- Git is older than 2.46.

It holds Git's ref locks during the update. In the enrolled checkout it locks
HEAD and the branch, then updates the files with `git read-tree`. A branch that
is not checked out moves only while the HEAD of each worktree is locked.
If the controller stops between the file update and the ref update, the new
files stay staged on the old branch. No commit is lost. Run `git status`, then
`git reset --hard` to return to the old branch tip.

While this follow-up runs, automatic dispatch of the project waits. A manual
Run does not wait. If it creates a worktree then, the card records the event
`worktree.base_during_merge` with its base.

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
- A rework that cannot start blocks its card. Unblock makes the same rework
  eligible again. It does not count toward the two automatic reworks.
- Unblock restores the source phase: review for review-origin work, `todo`
  while a parent is open, otherwise `ready`.
- Same-cause block/unblock/re-block recurrence limit is 2, after which the card
  goes to `triage`. The counter survives unblock and resets on completion.
- Spawn failures have a separate default limit of 2; protocol violations
  (clean exit with no terminal handoff) default to 3. Provider rate limits,
  5xx, timeouts and quota are neutral requeues; auth, model and TLS errors
  block immediately.

## Auto-dispatch

`ProjectSettings.auto_dispatch` is on by default. Projects saved before the
setting existed read it as true. Change it with `PATCH
/api/projects/{id}/settings`; the Control Center needs the Admin role.

When it is on, the background sweep (`auto_sweep_project_report`, run every
15 seconds) starts Ready cards in priority order, then by age, while
`active_dispatch_slots` is below capacity. It starts manual and triaged cards.
It uses the same reservation path as a manual Run: the dispatcher plans the
card, the controller claims the attempt, and the run takes the checkout fence,
spending admission, provider and offline policy and the resource guard. A
card that the operator moves, or a card with an open attempt, is not started.

The sweep skips recipe cards, cards with an active best-of run, cards that
have been reviewed (unless the operator asked for changes after the review),
cards with a pending question, and cards at their retry limit
(`auto_max_attempts` of the execution override, 3 by default, counted as
consecutive failed runs). Blocked cards are not Ready, so it does not see them.
A Todo card means "waiting on dependencies". It becomes Ready when its
dependencies are done, and auto-dispatch then starts it. The board page
(`GET /api/board`) and a targeted tick already do this promotion. The sweep
does it too (`promote_ready` at the start of each pass), so it works with no
browser open. The sweep skips an offline project, because an offline project
builds no model adapter, even with a local provider; Offline is not changed. It
also skips a local-only project that has no enabled local provider. Each skip
shows one notification that says why. An error on one card or one project is logged, shown
once as a notification, and the pass continues with the next card or project.

A card that you released (**Release**) or whose plan you approved with
"Approve plan only" is on hold: the sweep skips it and the card shows "On hold:
start it with Run". Run, Dispatch, a schedule start, a move to Ready or a
resume ends the hold. The hold is the pair of card events `dispatch.hold` and
`dispatch.hold_cleared`; the card API reports `auto_dispatch_hold`.

A card that waits for a free checkout or model slot stays Ready; this is not
a failure. Another card's unpublished edits in the shared checkout hold it
until the operator publishes or reconciles them.

No approved reviewer is needed. Without one, a finished card goes to Review
for a human. With an approved reviewer and `auto_triage` on, a triaged card
(single or child provenance) still uses the autonomous path and its reviewer
flow, as before. Manual cards always go to a human reviewer.

The per-card execution override `auto_run` is a legacy opt-in for projects
that keep auto-dispatch off. With auto-dispatch on, the new sweep also starts
those cards; the attempt claim is atomic, so a card never starts twice. The
override sweep stays in place and keeps working.

## Automatic retry

`ProjectSettings.auto_retry` is off by default. Change it with `PATCH
/api/projects/{id}/settings`. It works only while `auto_dispatch` is on. It
applies to blocks that the controller records after the setting was last
turned on.

The run that fails records the cause in its outcome (`retry_class`), only
where the code knows it. Block reason text and check output never decide. For
a full disk, the controller measures the free space of the scratch root and of
the check directory when a check fails.

| `retry_class` | Cause | Retried |
| --- | --- | --- |
| `checks_failed` | Verification ran to the end and the candidate failed its check. | Yes |
| `turn_limit` | The worker reached the project model turn limit. A card turn limit does not count. | Yes |
| `verification_unfinished` | The resource hold time limit or the resource guard stopped the check, or the check failed with less than 256 MiB free. | No. The controller cannot yet check the kept edits again without a model request. |

The work sweep unblocks the card when the card is Blocked by the block of its
latest attempt, the wait has passed, and the consecutive failed runs are
below the attempt limit of the card (`auto_max_attempts`, 3 by default). The
wait is 2 minutes after the first failure, 10 minutes after the second and 30
minutes after each later one. The retry is the same operation as
**Unblock**, and writes the event `auto_retry.unblocked`. It sends no model
request. Auto-dispatch then starts a new attempt, which receives the error,
the changed files and bounded check output of the earlier attempts.

The first retry of a series sends one notification, "Automatic retry". At the
attempt limit, the circuit breaker blocks the card and sends its
notification. While the retry applies, a repeated failure does not move the
card to Triage.

The controller never retries a provider error, an unknown outcome, a
denied-write loop, a permission or workspace error, a spending pause, a forge
wait, a rework, an operator block, a card on hold, or an attempt with a
session that the operator stopped. A stop of any session of the card after the
block also prevents the retry of that block. A later block is not affected.
An operator can always unblock a card.

Each automatic start reads the current attempt limit. A card that already has
that many consecutive failed runs stays Ready.

## Run budget

Each project saves a run budget for card runs in `ProjectSettings`:
`max_turns` (default 200, range 1 to 10000), `max_minutes` (null or 0 means not
used, maximum 10080) and `max_cost_usd` (null or 0 means not used). Set them
with `PATCH /api/projects/{id}/settings`. A run stops at the first limit it
reaches, and the block reason names the limit and its value:

- `stopped after 200 model turns (project limit)`
- `stopped after 45 minutes (project time limit)`
- `stopped at $5.00 (project cost limit)`

The turn count covers the planner and editor phases of one run. The time limit
uses the run's cancellation token, so it also ends a long tool call or model
wait. The cost limit sums the priced spend that the usage ledger recorded for the
attempt (read by the indexed attempt ID) before each model request. It counts
completed model requests and completed capability calls (web search, image).
A request that is still in flight, for example for a parallel subagent, or that
failed with no usage, for example a retried 503, adds nothing and is not
unpriced. A completed call whose model or capability has no price has an unknown
cost, and the controller does not count it as zero: a run with a cost limit
stops and names the model. Subagents of a card run share the turn count and the
deadline of their parent run. Recipe steps use the same budget.

Scheduled prompts are unattended runs, so they use the same budget. They get a
cancellation token for the time limit, and the schedule sweep runs each prompt
on its own thread, so a long prompt does not stall the card sweep, the forge
waits or the pruning.

Interactive chat has no turn, time or cost limit and ends only through Stop.
Subagents started from chat follow chat. Goals keep their own heartbeat limit. The
project spending limits (total and daily caps) are a separate control and
apply as before.

## Claims and liveness

**Dispatch** promotes eligible work and starts controller runs for Ready cards
in the project, up to the available capacity. Each worker claims its attempt
before it runs the card owner's agent. If a card cannot start, the tick reports
the reason and tries the next eligible card. **Run automatically** targets
only the selected card. With auto-dispatch on, the background sweep also
starts Ready cards. The autonomous dispatcher runs the reviewer flow for work
admitted by automatic triage and review.

When an implementation card has more than one acceptance check, the worker
must describe the evidence for each check in order. Each line starts with
`IMPLEMENTED 1:`, `IMPLEMENTED 2:`, and so on. If the handoff is incomplete,
the worker continues in the same attempt. A second incomplete handoff without
another edit blocks the attempt before verification. These statements are
not test results and do not replace independent verification or review.

Only one controller run at a time can use a shared checkout. Use separate
card worktrees for parallel runs. Projects on different folders of the same
Git worktree share this limit. If another card left unpublished edits in
the shared Git checkout, the next card waits. Publish the edits or reconcile
the checkout before dispatching a different card. If the first model has no provider slot,
the tick leaves the card Ready and reports that it is waiting for capacity.

An external worker can request reservation only by sending
`{"project_id":"…","external_worker":true}` to `POST /api/tick`. That worker
must send heartbeats and a terminal handoff through the run API. Without this
flag, the controller runs the agent and the response lists admitted cards in
`reserved`. It does not wait for their results.

Workers send heartbeats and end with one terminal handoff: complete, request
review, or block. The controller reports a run that stops sending heartbeats as
stalled. It does not use a stalled heartbeat to infer an effect's result or
replay an unknown effect. Inspect the attempt before you release it.

## Stopped work

The controller settles work that stopped without a result. It never sends a
model request, tool effect, or paid call again for that work.

| What you see | What happened | How to continue |
| --- | --- | --- |
| Blocked: "The controller stopped while this attempt was running." | The controller restarted during a card run. | Inspect the kept edits, then **Unblock**. A new attempt starts. |
| Blocked: "The automatic worker stopped while this attempt was running." | The automatic worker or rework returned an error or panicked. | Inspect the attempt, then **Unblock**. |
| Blocked: "The card run stopped while this attempt was running." | A manual Run, an automatic run of the card, a dispatch worker or a resumed model phase returned an error or panicked. | Inspect the attempt, then **Unblock**. |
| Running, with the notification "Running card needs a release" | An external (ACP) agent run panicked, or failed without the Required sandbox. | Make sure that the agent process ended, then release the card. |
| Running, with the notification "Running card needs a release" | A run without the Required sandbox failed, and a process still works in its directory, or the controller cannot tell. The notification gives the reason. | End the process, then release the card. |
| Running, with the notification "Running card needs a release" | The controller restarted and cannot prove that the worker ended: an external worker, an older attempt, or a run that could use commands outside the sandbox without the service proof. The notification gives the reason. | Make sure that the worker ended, then release the card. |
| Paused, canceled or blocked, with the notification "Stopped card keeps an open attempt" | You stopped the card during a run, and the controller cannot prove that the worker ended. The notification gives the reason. | Make sure that the worker ended, then release the card. The card keeps its status, and can run again. The board shows **release needed** on such a card. |
| Triage, "The controller stopped during automatic triage." | The triage request may have run. | Specify the card manually. |
| Review, result "needs operator": "The controller stopped during the automatic review." | The review request may have run. | Review the card yourself, or select **Retry review**. |
| Blocked, "... Unblock this card to make the rework eligible again." | A requested rework could not start. No rework was used. You receive a notification. | Correct the cause, then **Unblock**. |

A run that can use commands outside the sandbox is settled after a restart
only when the service proof holds. The controller must run as a systemd
service, every controller and CLI process since the last recovery must have
run in that service, and no other process can be in the service or work in
the card's directories. A CLI command from a terminal on the same state
directory stops the proof until no attempt stays open at a later start. See
[ADR 0004](adr/0004-card-run-lifecycle.md#service-proof).

A run that waits (for a model, the operator, the forge, child cards or a
spending grant) did not fail and is not settled.

A background sweep that panics does not stop. You receive the notification
"Background sweep failed" once for that sweep, and it runs again at its next
interval.

Recovery at start runs only when no other controller or CLI process has the
state directory open. The controller waits up to 5 seconds for it. If the
process stays, the controller starts without recovery. It prints one line that
names `controller.lock`, and you receive the notification "Startup recovery was
skipped". Stop the other process, then restart the controller.

A card that is not Running can have an open attempt, for example when you
canceled the card and the controller stopped before the worker ended. At each
start, the controller reports such an attempt one time with "Stopped card keeps
an open attempt". It closes nothing. Make sure that the worker ended, then
release the card. Recipe cards and best-of runs keep their own rules.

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

## Agent board tools

Chat and card agents can use `board_inspect` to find cards in their project.
The tools use card IDs returned by the controller. The panel does not ask
the operator to type an ID.

| Tool | Operation |
| --- | --- |
| `board_create_card` | Create a draft. Give `parent_id` to file a child that waits on its parent. |
| `board_update_card` | Change the title, goal, acceptance checks, priority, or labels. Omit a field to keep it. |
| `board_comment` | Add a comment to card history. This is not a review decision. |
| `board_link` | Add or remove a dependency. Existing dependency gates still apply. |
| `board_move_card` | Move to a status listed in `allowed_moves`. Cancel requires approval by default. |
| `board_ready_card` | Move to Ready when allowed. This makes the card eligible for dispatch and requires approval by default. |
| `board_archive_card` | Archive a card when allowed. This requires approval by default. |

The controller refuses changes to a card with an active attempt. A worker
can file a new child under its own card without changing the parent. Agents
cannot start an attempt, complete a card, or approve a review with these
tools. The controller checks that every card in a call belongs to the run's
project. Cross-project grants are not available.

In plan mode, the only board writes are an unlinked draft and a proposal
comment. Drafts have the `proposal` label and do not dispatch. The Events tab
shows the agent name and session ID on each change. It identifies proposals
as such. A retried call returns its first result without repeating the
change. Read the card again before acting on the state of an earlier result.

## Entropy status

Board, dispatch, delegation and lifecycle already cover parts of this. The
gaps being implemented now are triage/todo/archive states, specification and
decomposition, typed blockers with recurrence, dependency demotion/promotion,
request-changes and reopen-review, completion contracts with handoff metadata,
classified failures and terminal-handoff enforcement. Multi-board hard
isolation, tenant namespaces and profile allowlisting remain queued from the
gap review.
