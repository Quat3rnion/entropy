# Concepts: Context Options

Profiles have two optional context features: the turn meter and self-managed context. Both are off by default. They affect model requests, not saved history.

1. Keep `context_mode` at `compaction` to use the default context handling. Expected result: the controller uses its normal compaction behavior.
2. Turn on `turn_meter` to add a meter to a later model request. It reports measured context occupancy, the configured window, run totals, and elapsed time. Expected result: missing measurements show as unknown, not zero.
3. Select `self_managed` context mode to let the model view, drop, condense, or restore eligible working entries. Expected result: the controller changes the current working projection only.
4. Review the transcript and run evidence separately. Context edits do not rewrite transcript entries or the event log. Expected result: the saved record remains unchanged.

The tools `context_view` and `context_edit` operate on one model loop. The controller protects system instructions, inherited history, delegated input, loaded guidance and memory, recent user input, and pending tool exchanges. Self-management does not grant additional tool permissions.

Token counts can be estimates. The controller keeps the latest tool exchange intact and reports an error if protected context cannot fit. Restore uses the original entry from that run; it does not replay a tool or change a checkpoint.

The loopback checks passed, but they use synthetic token counts. The Halogen benchmark is `not_run`, so there is no measured model performance result. See [the context evidence](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/t_55cefa88-freehand.md) and [the v0.1.0 release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.1.0.md).
