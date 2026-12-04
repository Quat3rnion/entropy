# Offer event-log memory as a profile option

Classic memory compresses work before the next run knows what to look for.
[The bitter lesson for agent memory](https://hatchery.build/blog/the-bitter-lesson-for-agent-memory)
proposes searching past events at the time of use. Entropy will offer that
approach without changing the default.

Classic memory, linked entries, user facts, and dreaming remain the default.
An operator can select event-log memory for a profile. Recording is a separate
controller setting, off by default. When it is on, the controller records
events from all profiles, regardless of their memory mode.

The event log (L2) is append-only, except for an Admin purge. The controller
keeps it in SQLite even when the original stores use SurrealDB. It redacts
credentials before storage and indexing. The original stores remain the
source of truth for chat, card state, approval, and recovery. A recording
failure does not stop work; the controller reports degraded recording.

An event-log run can describe, search, read, or query only events from its
own project and profile. The controller binds this scope; the prompt and
tool arguments do not grant access. Historical board rows have no trusted
profile. They remain in an operator-only stream. Agents see card history
only through their own run events.

This limit applies to the memory tools. An unconfined host shell can read
controller stores, including `event-memory.db`. Memory mode does not change
shell permissions. Each SQL call opens a new read-only snapshot of at most
4,000 events or 4 MiB from the run's scope. Search and sequence reads can
reach older events. Public sequence numbers are local to the scope.

Cited facts (L0) provide short context with references to L2. Model
proposals require operator acceptance. Newer evidence can make an
accepted fact stale; it does not delete the fact. Episode summaries (L1)
point to their source ranges. Event-log memory does not run dreams.

An Admin purge removes the event content and any facts or summaries that
cite it, and leaves a content-free tombstone. It does not change the
original transcript, journal, board record, or any earlier backup.
