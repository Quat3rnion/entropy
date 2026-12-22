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

When a card leaves Running while its worker runs, the controller closes the
attempt as an operator stop, after it proves that the worker cannot write. If
it cannot prove this, the attempt stays open and the operator receives one
notification.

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

When a card leaves Running while its worker runs, the controller closes the
attempt as an operator stop, after it proves that the worker cannot write. If
it cannot prove this, the attempt stays open and the operator receives one
notification.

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

In the running controller, the return of the worker is enough only for a
confined attempt. A command of a run without confinement can leave a
background process. Such an attempt is settled only when, at that moment, no
registered process group of a worker is alive and, on Linux, no other process
has its working directory inside the directory that the attempt ran in. The
lifecycle row records that directory when the run opens it. Without the
record, without a readable answer, or on another platform, the attempt stays
open and the operator receives one notification.

The operator's stop of a card session is a board event,
`card.session_stopped`. The session registry writes it before it changes the
session, and it takes the board lock only before its own locks. The
settlement transaction reads the event, so a stop that arrives while the
settlement waits for processes keeps the attempt open.

At controller start, all of these must be true:

- The controller holds the state directory lock (`controller.lock`) alone.
  Each controller holds a shared lock on this file while it is alive. An
  exclusive lock therefore shows that no controller process or instance
  that could own the attempt is alive, and recovery ends before any sweep
  or request starts.
- One of two proofs holds. The first: the host is Linux or Android, and
  the lifecycle row records that the attempt was confined. The second is
  the "Service proof" below. For the first proof, commands run in a sandbox that ends with the
  controller. The reservation records this from the project sandbox mode.
  Commands read that mode each time they run, so a change to another mode
  while the attempt is open clears the record for good. A row without the
  record gives no proof.
- The attempt has an open card run lifecycle row.

If one condition is false, the attempt stays open and the operator receives
one notification. It names why the service proof did not hold. The controller does not touch a card when a session of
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

## Service proof

A run without sandbox confinement never passes the confinement test, so a
restart cannot free its capacity slot. The service proof is a second test.
The controller computes it one time at start, while it holds the state lock
alone and before recovery starts a Git command. All of these must be true:

1. The host is Linux with a unified cgroup v2 hierarchy, and the controller
   runs in the control group of a systemd `.service` unit.
2. Each controller instance that held the state directory since the last
   reset recorded the same control group path. Each open records it, also a
   quiet CLI open, and an open fails when it cannot. The record is
   `controller-instances` in the state directory. A missing, damaged or
   different entry gives no proof. A new record starts with an unknown
   entry, so the first start after this change gives no proof.
3. The control group and its child groups contain only the controller.
4. No other process has its working directory inside a watched directory.
   The watched directories are the scratch root and, for each open attempt
   of a Running card, the directory that the lifecycle row records for it.
   The current project directory does not count: the project can move while
   an attempt is open. An attempt without a record is not settled. A process
   of another user is not visible to this test.

The automatic child, split-base, rework and verification checkouts are all
under the scratch root.

An external (ACP) agent that a card run starts is a child of the controller
in the Required sandbox. It is in the service control group, so condition 3
covers it. The same applies to each command without sandbox. A Docker worker
container is outside the group. The controller removes its recorded
containers each time it opens, before it computes the proof.

After a completed recovery, the controller replaces the record with its own
entry. It does this only if the proof held or no attempt stays open. If not,
the next start could accept a proof for an attempt that an instance in
another control group ran.

These can still escape the proof: a command that starts its own unit or
moves to another one and works outside the watched directories, a container
that a command starts itself, and work that an already running daemon does
(for example a terminal multiplexer). A controller binary that is older than
this record adds no entry. After a downgrade, delete the record.
