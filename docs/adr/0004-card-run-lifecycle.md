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
controller cannot reconstruct. The controller reports the stalled run
instead of attempting to reconstruct and retry it.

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

Publication remains separate. Review approval starts it through the
existing transactional enqueue. The handoff records the attempt's
publication key in that same approval transaction. The publisher owns
its forge seam, downstream effect keys, and recovery rules. Successful
verification is not approval.
