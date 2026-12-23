# Concepts: Memory

Entropy offers classic memory and event-log memory. Classic memory remains the default. The event log is a separate recording option.

1. Use classic memory for linked facts, preferences, decisions, and references. Entries include provenance and links. Expected result: agents can recall active entries when a user or agent requests recall. Automatic recall adds only global memory and the memory of the current project.
2. Use dreaming to preview proposed links or consolidated entries. Preview is the default. Expected result: no memory changes until an operator applies the proposals. The agent `dream` tool covers one scope in each call. The run summary names each write that failed.
3. Enable event recording on the controller when you need a history of redacted events. Recording is off by default. When enabled, the controller records new events for all profiles. Expected result: new events are available; older sessions are not backfilled.
4. Select event-log memory for a profile to let its runs search scoped event records. Expected result: event-memory tools can read that run's project and profile data.
5. Review and accept cited facts before they enter run context. Expected result: accepted facts with current evidence can inform a run; stale facts cannot.

The event log is not the source of truth for card state, chat, approvals, or recovery. Event-log tools are read-only and limited to the run's project and profile. An unconfined host process can still read controller files.

Purging an event removes its content and dependent facts or summaries from the event store. A content-free tombstone remains. Purge does not erase the original transcript, board record, or earlier backup.

See [Linked agent memory](https://github.com/Quat3rnion/entropy/blob/main/docs/memory.md) and [ADR 0005](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0005-event-log-memory.md).
