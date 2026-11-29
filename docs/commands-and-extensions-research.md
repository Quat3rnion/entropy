# Command set, context compaction and extensions management research

Research only. Tracked as kanban task t_6ab513c8. No commands, compaction
logic or UI were changed. The dates and source caveats below matter: several
projects ship commands through version drift.

## 1. Slash commands in other harnesses

Commands are documented as shipped unless marked otherwise. Availability can
depend on version, platform and configuration.

### Hermes Agent

- `/plan [task]` enters plan mode; the current reference calls it built-in,
  while older docs called it a skill. A skill colliding with a built-in name
  is invoked with `/skill <name>`.
  https://github.com/NousResearch/hermes-agent/blob/main/website/docs/reference/slash-commands.md
- `/bg <prompt>` runs work in a background session.
  https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/cli.md
- `/steer <message>` redirects active work, `/queue <message>` defers a
  message, and `/stop` cancels. `/sessions` or `/resume` switches sessions;
  `/branch` or `/fork` branches a conversation.
  https://github.com/NousResearch/hermes-agent/blob/main/ui-tui/README.md
- `/compress` compresses context, `/undo` removes the last exchange,
  `/skills`, `/tools`, `/reload-skills` and `/reload-mcp` manage capabilities,
  `/usage` and `/status` report state, and `/debug` produces a shareable
  report.
  https://github.com/NousResearch/hermes-agent/blob/main/ui-tui/README.md
  https://github.com/NousResearch/hermes-agent/blob/main/website/docs/reference/slash-commands.md

### OpenCode and OpenChamber

- `/compact` or `/summarize` compacts the session; `/new` or `/clear` starts a
  new one; `/sessions`, `/resume` and `/continue` switch sessions.
- `/undo` and `/redo` undo or redo a message and its file changes, requiring
  a Git repository. `/init` writes `AGENTS.md`; `/help`, `/details` and
  `/export` expose help, tool detail and transcript export.
  https://opencode.ai/docs/tui/
- OpenCode's server API can fork a session, abort a running session and run a
  slash command through API routes; those are not necessarily TUI commands.
  https://opencode.ai/docs/server
- OpenChamber has saved prompt commands rather than a fixed built-in set.
  `/summary` is non-destructive and takes an optional topic; `/explore` is
  another shipped prompt. Built-in `init` and `review` prompts can be reset
  but not deleted. Custom commands accept `$ARGUMENTS`, file contents and
  shell output.
  https://docs.openchamber.dev/chat-input/
  https://github.com/openchamber/openchamber/blob/main/CHANGELOG.md

### Claude Code, Codex and Aider

- Claude Code: `/clear` starts a fresh context while the session stays
  resumable; `/compact [instructions]`, `/resume [name]`, `/context`,
  `/memory`, `/cost`, `/usage`, `/doctor`, `/agents`, `/init` and `/config`.
  https://docs.anthropic.com/en/docs/claude-code/slash-commands
  https://docs.anthropic.com/en/docs/claude-code/sessions
- Codex: `/plan`, `/goal`, `/compact`, `/new`, `/resume`, `/fork`, `/stop`,
  `/ps`, `/diff`, `/review`, `/status`, `/usage` and `/debug-config`.
  https://developers.openai.com/codex/cli/slash-commands
  https://developers.openai.com/codex/cli/reference
  `/worktree` is documented for the app, not confirmed for the CLI catalog.
  https://developers.openai.com/codex/reference/slash-commands
- Aider: `/architect`, `/ask`, `/code`, `/add`, `/drop`, `/read-only`,
  `/clear`, `/reset`, `/tokens`, `/diff`, `/undo`, `/commit`, `/run` and
  `/test`. Its file-context commands are a useful model for claiming paths.
  https://aider.chat/docs/usage/commands

### Recommended minimum set for Entropy

- `/plan [goal]` and `/goal [text]`: keep decomposition separate from a
  persistent completion target; Codex documents both.
- `/steer <text>`, `/queue <text>`, `/stop`: Entropy already has session
  injection with those exact three kinds; commands would be a front end.
- `/new`, `/resume [id]`, `/fork`: small session lifecycle.
- `/compact [focus]`, `/clear`, `/context`: context hygiene and diagnosis.
- `/undo`, `/redo`: only with a documented Git-backed safety contract.
- `/skills`, `/mcp`, `/tools`: capability discovery and diagnostics.
- `/diff`, `/review`: explicit inspection before publication.
- `/usage`, `/doctor`: cost/token visibility and first-line diagnosis.

Do not claim a command is implemented merely because another harness has it.
Treat `/worktree`, `/pr` and memory-management commands as optional until the
corresponding Entropy operations exist behind the command.

## 2. OMP.sh: `/shake` and compaction methods

OMP is Oh My Pi, an active coding-agent fork of Pi. Official site and repo:
https://omp.sh/ , https://github.com/can1357/oh-my-pi ,
https://github.com/can1357/oh-my-pi/releases

### `/shake`

Syntax `/shake [elide|images|thinking]`; bare `/shake` means `/shake elide`.
It removes heavy context without summarisation.

- `elide` replaces eligible command, search and file-read output and large
  fenced or XML-like blocks with placeholders. Where persistence allows, the
  originals become session artifacts and placeholders carry `artifact://`
  recovery references.
- `images` removes image blocks from the session.
- `thinking` removes stored reasoning blocks.
- Neither `images` nor `thinking` creates a recovery artifact, so those are
  destructive from active persisted content, not just a request-time filter.
  The docs warn to use them only when the content is no longer needed.
- Recovery details and protected-tail thresholds are implementation detail
  from source, not a documented user contract: automatic shake protects 16k
  tokens and needs 4k savings; manual shake protects 4k with no minimum
  saving. Skills are protected in both.
  https://omp.sh/docs/compaction
  https://omp.sh/docs/slash
  https://github.com/can1357/oh-my-pi/blob/main/packages/agent/src/compaction/shake.ts

### Compaction methods

Manual syntax: `/compact [focus]`, `/compact soft [focus]`,
`/compact remote [focus]`, `/compact snapcompact`, and `/handoff [focus
instructions]` (also `/compact handoff [focus]`). `snapcompact` rejects a
focus. Automatic fallback order is `remote -> snapcompact -> handoff -> shake
-> soft`, reordered by `compaction.methodOrder`.

- `remote`: provider-native compaction where available; falls back to `soft`.
- `snapcompact`: local deterministic archival into dense bitmap images,
  requiring a vision model. No LLM summary.
- `handoff`: model-generated structured recap of goals, decisions, progress
  and next steps, committed as a compaction entry in the same session.
- `shake`: mechanical elision with no summary call; recoverable only for
  `elide` when artifacts are available.
- `soft`: conventional local LLM summary that keeps a recent verbatim tail;
  focus text directs the summary.

Normal compaction leaves the old transcript persisted; the model sees a
replacement summary or archive plus the recent tail. `keepRecentTokens`
defaults to 20,000. Automatic maintenance is enabled by default, async and
mid-turn enabled, idle disabled.
https://omp.sh/docs/compaction
https://omp.sh/docs/handoff
https://github.com/can1357/oh-my-pi/blob/main/docs/compaction.md

### Related hygiene commands

`/clear` clears model context in place and appends a durable reset boundary;
the full transcript stays exportable. `/new` creates a fresh session. `/drop`
deletes a session and starts a new one, though some changelog entries use
`/delete`, so current syntax must be checked before copying it. `/tree`,
`/branch` and `/fork` navigate or branch without erasing other branches.
`/context` inspects the token budget. `/prune` appears in a changelog as
manual removal of stale tool results but was not in the current slash
reference, so do not treat it as confirmed. `/memory clear` clears persisted
memory, not conversation context.
https://omp.sh/docs/slash
https://omp.sh/docs/session-format
https://github.com/can1357/oh-my-pi/blob/main/packages/coding-agent/CHANGELOG.md

### Mapping to Entropy (design inference)

Keep the append-only journal separate from the active model projection.
Represent compaction as a journal boundary plus summary or preserved data;
build each model request from system, summary, retained tail and later
messages, while transcript views and exports still show everything. For
`shake`, elide only projected content or record an overlay keyed by stable
message/block IDs, persist removed payload as addressable artifacts where
recovery is promised, and make `images` and `thinking` explicitly destructive
with confirmation. Track protected tails, savings thresholds, tool
call/result pairing, provider exclusions, and a distinct reset boundary so
compaction never crosses a `/clear`. An `enum` such as
`Remote | Snapcompact | Handoff | Shake | Soft` plus an order config and
capability checks records method, boundary, token estimate and artifact refs.
This is an adaptation of the documented pattern, not a tested Rust design.

## 3. Visual skills and MCP management

### Hermes dashboard

The Skills page searches and filters installed skills and toolsets, toggles
skills, browses a skill hub, installs with a live log, and updates all
installed skills. The MCP page adds, tests, enables/disables and removes
servers, and installs from a curated catalog; disabled servers remain
configured. A profile switcher selects whose settings are changed. `--isolated`
is explicitly not a security boundary. Community taps get a security scan and
a third-party warning on first install; trusted taps require explicit
trusted-repo designation.
https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard
https://hermes-agent.nousresearch.com/docs/user-guide/features/skills

MCP entries accept HTTP/SSE URL or stdio command, args and environment
variables. Catalog installs prompt for API keys stored in `.env`; secret-shaped
values are redacted in lists. MCP config also documents headers, timeouts,
tool filters and resource/prompt settings. `MCP Test` connects, lists tools
and disconnects. Enable/disable takes effect after a gateway restart; skills
take effect next session. MCP tools are discovered at startup and
`/reload-mcp` exists. Stdio servers run as local subprocesses; docs warn to
limit tool exposure and filter dangerous tool surfaces.
https://hermes-agent.nousresearch.com/docs/reference/mcp-config-reference
https://hermes-agent.nousresearch.com/docs/guides/use-mcp-with-hermes
https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp

### OpenChamber

Settings -> Skills creates skills with name, description, instructions,
supporting files and personal or project placement. The Skills Catalog browses
and installs from built-in or user-added Git sources, with private sources
using machine credentials. Settings -> MCP adds local-command or remote-URL
servers and turns them off without deleting them. The docs do not specify MCP
test/health controls or a skill-removal workflow on those pages. Authentication
failures in the catalog are reported rather than silently failing.
https://docs.openchamber.dev/skills
https://docs.openchamber.dev/skills-catalog
https://docs.openchamber.dev/mcp

Extensions docs distinguish a sandboxed extension page from a local service
running with full user access, require a one-time permissions review, and keep
a version requesting more permissions off pending approval. Those warnings
concern extensions/plugins, not necessarily skill or MCP installation.
https://docs.openchamber.dev/extensions
https://docs.openchamber.dev/integrations/

### What Entropy should borrow

Provide Installed, Catalog and Configuration views with searchable lists,
scope badges, enable/disable, explicit remove and update, and visible install
progress. Show scope and origin before any install: user/project/global,
source and ref, and whether the item runs code or only contributes
instructions. For MCP, expose transport-specific fields, redact secrets by
default, and offer a connection check reporting discovered tools and
actionable errors. The UI is a management surface, not a trust boundary: the
controller must enforce permissions, trust policy, secret handling and
runtime enablement, with approval gates for installs that execute code or
request more permissions. Show reload requirements next to each change.

## Caveats

This document records research only. Version drift is real: `/prune` and
`/drop` are not confirmed in current OMP slash docs, and OpenChamber commands
are saved prompts rather than a fixed built-in list. No command, compaction or
management UI was implemented.
