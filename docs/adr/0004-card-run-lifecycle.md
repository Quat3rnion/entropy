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

The board transaction cannot also commit the worker and session stores.
Record their required terminal status before closing the attempt. Apply
those records after the commit. Startup and sweeps reconcile a lagging
projection without running an adapter, moving the lifecycle backward, or
overriding an operator stop.

Keep worker heartbeats and the terminal handoff. Keep the existing board
block, queue, grant, and unblock paths. A resumed queued model phase has a
new attempt. The old attempt and its effect keys are not reused. Attempts
from before this change have no lifecycle row. Observe and report them
through the existing recovery paths; never adopt them to repeat an effect.

Persistent card worktree enrollment is card-keyed and precedes reservation.
Setup covers only attempt-owned work such as the child checkout, session,
and environment. A running attempt does not invoke enrollment on restart.

## Scope

This change tracks single-agent card attempts. Other entry paths retain
their existing rules pending t_0eb212ae:

- Generic dispatch stores a reservation and worker. It reports a stalled
  attempt for operator release; it does not replay the worker.
- Pinned recipes use their own durable step intents, approval gates, and
  explicit retry rules.
- Best-of siblings use durable batch and candidate claims. Restart marks
  open siblings unknown; it does not retry them.
- Delegated assembly waits for committed child deliverables and then
  reserves an assembly attempt. An interrupted attempt remains subject
  to the existing stalled-attempt and operator release path.

Publication remains separate. Review approval starts it through the
existing transactional enqueue. The publisher owns its forge seam,
effect keys, and recovery rules. Successful verification is not approval.
