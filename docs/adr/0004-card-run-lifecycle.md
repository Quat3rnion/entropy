# The card run lifecycle records intent before effects

## Context

The dispatcher reserves capacity, the controller runs the worker, and the
board stores review and pause decisions. A restart must not treat the absence
of a result as proof that a worker did not run.

## Decision

Store one card run lifecycle row for each tracked attempt in `board.db`.
The row records its step, effect key, and progress. Commit it in the same
SQLite transaction as related card and attempt changes. Board status still
describes the card, not its historical attempts: a later operator action or
another attempt can move the card.

Save `Prepared` and the stable effect key first. Then claim `Prepared` as
`Started` in a write transaction before calling the adapter. On resume,
`Prepared` is proof that the claim never committed. The adapter can run if
the attempt still owns the reservation and the caller can supply the original
inputs. If the claim committed, the effect is unknown until observed. This
includes a stop immediately after the claim and before dispatch. Do not
repeat it or advance it on the assumption that it ran. A live caller can
advance after it observes the result; a restart cannot infer that result.
An interrupted model or verifier can have in-memory inputs that the
controller cannot reconstruct. The controller never reconstructs
and retries it. It closes the attempt as described in "Stopped work", or
reports the stalled run when it cannot prove that the worker ended.

The board transaction cannot also commit the worker and session stores.
Record the worker reservation in the board first. Record the required
terminal status before closing the attempt. Apply those records after the
commit. Startup and sweeps reconcile a lagging projection without running
an adapter, moving the lifecycle backward, or overriding an operator stop.

Keep worker heartbeats and the terminal handoff. Keep the existing board
block, queue, grant, and unblock paths. A resumed queued model phase has a
new attempt. The old attempt and its effect keys are not reused. Attempts
from before this change have no lifecycle row. Observe and report them
through the existing recovery paths; never adopt them to repeat an effect.

Persistent card worktree enrollment is card-keyed and precedes reservation.
Setup covers only attempt-owned work such as the child checkout, session,
and environment. A running attempt does not invoke enrollment on restart.

Spend admission stays at the model request or paid capability, not at card
reservation. The board owns the durable block and single-request grant.
Before a paid call, the usage store records a request intent. The existing
checkpoint store records the pre-tool snapshot for a workspace write.
Neither an incomplete usage intent nor an incomplete checkpoint authorizes
a replay.
The grant and usage intent are in separate stores. An interruption after
consuming a Resume Once grant and before recording the request can use up
the grant without sending the request. The operator can grant it again
(t_9225c2d6).

## Stopped work

An open attempt used to stay open after its worker ended. The card then
stayed Running and held a capacity slot with no result. Now the controller
closes such an attempt as outcome unknown: it releases the attempt, moves
the card to Blocked, ends the worker run and resource holds, and notifies
the operator. It runs nothing again. An unblock permits a new attempt with
a new ID and new effect keys. The failure does not count toward block
recurrence triage.

This happens in two places:

- At the one boundary of a single-agent card run, when the worker returns an
  error or panics after it reserved the card, and the run recorded no
  outcome. This covers a manual Run, both automatic run sweeps, the dispatch
  worker, automatic rework, and a resumed queued model phase. It also covers
  a claim that commits and then cannot be recorded. The return of the worker
  function in the same process shows that the worker ended. Each way out of a
  command ends and reaps its process group. The boundary also stops the
  cached language servers that no call is using, because a server outlives
  its run and can write to the workspace. A run that waits for a model, the
  operator, the forge, its children or a spending grant did not fail, so it
  is not settled. The caller of a manual run still gets the error.
- An external (ACP) agent is a separate process. After a panic, or without
  the Required sandbox on Linux or Android, its end is not proven. The
  attempt stays open and the operator receives one notification.
- At controller start, for a tracked single-agent attempt on a Running card.

The safety condition is that the old worker cannot write to the workspace.
At controller start, all of these must be true:

- The controller holds the state directory lock (`controller.lock`) alone.
  Each controller holds a shared lock on this file while it is alive. An
  exclusive lock therefore shows that no controller process or instance
  that could own the attempt is alive, and recovery ends before any sweep
  or request starts.
- The host is Linux or Android, and the lifecycle row records that the
  attempt was confined. Commands then run in a sandbox that ends with the
  controller. The reservation records this from the project sandbox mode.
  Commands read that mode each time they run, so a change to another mode
  while the attempt is open clears the record for good. A row without the
  record gives no proof.
- The attempt has an open card run lifecycle row.

If one condition is false, the attempt stays open and the operator receives
one notification. The controller does not touch a card when a session of
the attempt is Stopped by the operator, or when the card is not Running. A
queued or parked model phase has no open attempt.

The same exclusive start settles one-time claims that have no result. An
automatic triage claim becomes a failed triage. A review claim becomes
`needs_operator`. Neither request is sent again.

The boundary settles only the attempt that the failed run reserved. It
finds an operator stop through the session that the lifecycle row and the
run binding record. A language server stop
does not write to the server. When a process does not end in time, the
attempt stays open.

The server timer threads catch a panic at the pass boundary. They write it to
standard error, notify the operator once for each thread and controller run,
and run the next pass at the normal interval.

## Scope

This change tracks single-agent card attempts, including those started by
controller dispatch. Other entry paths retain their existing rules:

- Explicit external dispatch reserves a worker for the external caller
  without starting a controller agent. It does not replay a stalled attempt.
- Pinned recipes use their own durable step intents, approval gates, and
  explicit retry rules.
- Best-of siblings use durable batch and candidate claims. Restart marks
  open siblings unknown; it does not retry them.
- Delegated assembly waits for committed child deliverables and then
  reserves an assembly attempt. An interrupted attempt remains subject
  to the existing stalled-attempt and operator release path.

Explicit external dispatch, pinned recipes, best-of siblings, delegated
assembly, and attempts without a lifecycle row are outside "Stopped work".

Publication remains separate. Review approval starts it through the
existing transactional enqueue. The handoff records the attempt's
publication key in that same approval transaction. The publisher owns
its forge seam, downstream effect keys, and recovery rules. Successful
verification is not approval.
