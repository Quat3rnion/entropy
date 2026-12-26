# Concepts: Context Options

Profiles have two optional context features: the turn meter and self-managed context. Both are off by default. They affect model requests, not saved history.

1. Keep `context_mode` at `compaction` to use the default context handling. Expected result: the controller uses its normal compaction behavior.
2. Turn on `turn_meter` to add a meter to a later model request. It reports measured context occupancy, the configured window, run totals, and elapsed time. Expected result: missing measurements show as unknown, not zero.
3. Select `self_managed` context mode to let the model view, drop, condense, or restore eligible working entries. Expected result: the controller changes the current working projection only.
4. Review the transcript and run evidence separately. Context edits do not rewrite transcript entries or the event log. Expected result: the saved record remains unchanged.

The panel shows how often the controller compacted a history. Chat shows the number for the session next to the context. A card shows **Compacted N×** on the board when one of its runs was compacted. The overview of the card gives the total and the number for each run. The count of a run includes its subagents. A child card has its own count. The number is unknown if the controller does not report it. An ACP agent keeps its own context and does not report compactions.

The tools `context_view` and `context_edit` operate on one model loop. The controller protects system instructions, inherited history, delegated input, loaded guidance and memory, recent user input, and pending tool exchanges. Self-management does not grant additional tool permissions.

Token counts can be estimates. The controller keeps the latest tool exchange intact and reports an error if protected context cannot fit. Restore uses the original entry from that run; it does not replay a tool or change a checkpoint.

The model gets at most 48 KiB of each tool result, or less for a small context window. This limit also applies to `read` and `managed_shell`. The limit does not change the tool result in saved history. If the prompt still exceeds a known context window after compaction, the controller stops before it sends the request. If the window is unknown, the controller uses an estimate to decide when to compact. The provider decides if the request fits.

In a later chat turn, the model also sees the tool calls and results of earlier turns, as far as the transcript records them. Entropy shortens a result of more than 2,000 bytes and marks the cut. When this traffic passes one quarter of the context window (24,000 estimated tokens for an unknown window), Entropy removes the oldest results, and then the oldest calls, until half of that limit remains. A call without a recorded result says that nothing proves that it succeeded. The saved transcript does not change. Entropy does not show again the tools that an operator ran. After a profile change or an ACP agent, earlier turns give only their text. A profile with self-managed context gets one eighth of the limit. If you change the provider in a session, the new provider receives these earlier results; local-only and offline projects still refuse hosted providers.

Within one turn, Entropy sends the reasoning data of the provider back to the same provider and model (Codex, Anthropic, Gemini, and OpenAI-compatible servers that send it). Entropy keeps this data in memory only.

`grep` searches text files, including minified files and generated output in `web/dist`. It excludes `.git/`, `target/`, and database paths ending in `.db`. It saves matching lines without clipping (per-file totals in count mode), masks common credential forms, and gives the match and file totals, the number of saved bytes, and the temporary `artifact://grep/` path. The preview contains at most 48 KiB and shows up to 480 characters per line. The preview limit (for example, `"head_limit": 30`) does not limit the search. Use a narrow `glob` to restrict the search.

The controller reports lines above 16 MiB, or files above 64 MiB in count mode, as not searched. It stops saving after 64 MiB per result or 256 MiB per model run. The preview reports incomplete searches and truncated files. An inline `@grep` in chat keeps only the excerpt.

Use the saved path in `read`, or as `grep`'s `glob`, during the same run. The controller removes the temporary file when the run ends. For a long line or a saved result, use `read` with byte paging, for example `{"byte_offset": 0, "max_bytes": 1024}`. Use the returned byte offset to continue without losing part of a UTF-8 character.

`web_fetch` and the browser `read` action also fit their pages to the model's result limit. If the result contains a continuation offset, pass that number as the next request's offset. Use the original URL for a `web_fetch` continuation, even if the result shows a shorter URL. For a smaller page, use `{"max_chars": 1024}` with `web_fetch` or `{"action": "read", "limit": 1024}` with `browser`. Browser offsets and limits use UTF-16 units.

The loopback checks passed, but they use synthetic token counts. The Halogen benchmark is `not_run`, so there is no measured model performance result. See [the context evidence](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/t_55cefa88-freehand.md) and [the v0.1.0 release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.1.0.md).
