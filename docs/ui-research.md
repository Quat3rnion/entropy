# Operator UI research: OpenChamber and Hermes WebUI

Research only. No implementation was changed. Tracked as kanban task
t_01a40e14 and deferred by the user until their Claude usage resets at 5AM.

## Method and scope

Official documentation and product pages were fetched and checked for the two
reference products. Claims below are tied to a source URL. Details drawn from
screenshots rather than written specification are marked as observation. No
formal accessibility conformance was claimed by either source set; that must be
tested for Entropy rather than assumed.

## OpenChamber: sourced patterns

- The sidebar groups work as Chats, optional Pinned, In work, then projects.
  Sessions can be listed per project or in one time-sorted list. A session row
  can expand to show subagents; worktrees group their sessions. Rows show
  running, new-reply and waiting-for-user states, with explanatory tooltips.
  https://docs.openchamber.dev/sidebar/
- The Issues and PRs board is a full page. One toolbar row holds the project
  picker, source tabs and filters. Selecting an item opens its preview beside
  the list, and the board remembers the last project, tab and repository.
  Filters combine status, people, labels and priority and persist per tab.
  https://docs.openchamber.dev/issues-and-prs/
- The board opens from the command palette or `Cmd+K` then `B` (`Ctrl+K`, `B`
  on Linux). Chat pickers use inline `/`, `$`, `#` and `@` prefixes with live
  filtering. https://docs.openchamber.dev/issues-and-prs/ and
  https://docs.openchamber.dev/chat-input/
- A pull-request preview places branch, diff size, checks, review and activity
  next to the primary actions. `Changes` opens the diff; `Walkthrough` opens a
  guided sequence of related edits. https://docs.openchamber.dev/issues-and-prs/
- Tool calls can be grouped into phases such as explore, edit and run, making
  long turns scannable. Permission cards explain why an action was held.
  Notifications cover finished sessions, errors, questions, permissions and
  completed subtasks. https://openchamber.dev/changelog/ ,
  https://docs.openchamber.dev/permissions/ ,
  https://docs.openchamber.dev/notifications/
- Themes support light and dark variants; guidance calls for subtle borders,
  distinct selected rows and readable inline-code colors. Typography and
  spacing tokens are not formally published.
  https://docs.openchamber.dev/themes/
- On phones the sidebar keeps the same list with two-line rows and swipe
  actions; the board has a phone entry point and moves Changes into a drawer.
  https://docs.openchamber.dev/mobile/
- Observation from the site screenshot: restrained dark surfaces, compact
  labels and small colored status accents. This is visual inference, not a
  documented palette. https://openchamber.dev

## Hermes WebUI: sourced patterns

Scope caveat: official docs distinguish the standalone `hermes dashboard`
(admin panel, Chat embeds the TUI over PTY), the gateway Webapp/Desktop, and a
separate `hermes-ui` Marketplace plugin. Do not treat them as one surface.
https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard ,
https://hermes-agent.nousresearch.com/docs/user-guide/desktop ,
https://hermes-agent.nousresearch.com/marketplace/hermes-ui

- The standalone dashboard uses page navigation: Status, Chat, Config, API
  Keys, Sessions, Logs, Analytics, Cron, Profiles, Skills, MCP, Webhooks,
  Pairing, Channels and System. Status refreshes every five seconds. Chat has
  a narrow right session rail that becomes a slide-over on narrow screens;
  detailed histories live on the Sessions page.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard
- Theme tokens are documented: default Hermes Teal uses dark teal `#041c1c`,
  cream `#ffe6cb` and a warm amber glow; system sans and mono stacks, 15px
  base, 1.55 line-height, 0.5rem radius. A three-layer palette derives the
  shadcn-style card, border, muted and status tokens through CSS `color-mix`.
  Density is compact/comfortable/spacious (0.85x/1x/1.2x). Layout variants are
  standard, cockpit (260px rail plus main) and tiled.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/extending-the-dashboard
- Sessions use full-text FTS5 search with highlighted snippets, filters for
  Chats/Automation/All and channel source, and transcripts with collapsible
  tool-call JSON. Config uses tabs, toggles, reset/save/import/export.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard
- Kanban uses explicit columns triage, todo, ready, running, blocked and done.
  Queue order is priority then oldest first, so the top card is next. Running
  tasks can group into profile lanes or a flat list. The top bar has search,
  tenant/assignee filters, lane toggle and a Nudge dispatcher control.
  Clicking a card opens a right drawer with run history: actor, outcome,
  duration, timestamp, summary and metadata.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban and
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban-tutorial
- The dashboard supports runtime themes and UI plugins through named shell
  slots, including a cockpit sidebar, header and footer. Components read CSS
  variables, so a theme swap restyles them without plugin changes.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/extending-the-dashboard
- No WCAG or screen-reader conformance statement was found in the reviewed
  docs. Narrow-screen behaviour is documented; keyboard and contrast need
  direct testing. (dashboard and Kanban URLs above)

## Gap analysis of the current Entropy board

Evidence: `/arboretum/entropy-live/desktop.png`, `inspector.png`, `mobile.png`
and `web/src/App.svelte`, `web/src/Inspector.svelte`, `web/src/style.css`.

- No persistent navigation: the project is chosen by typing a UUID into an
  input. Neither reference product asks the operator to paste an internal ID
  as the primary way into work.
- One flat editorial page with a large serif "Work board" title, paper palette
  and wide spacing. Both references use compact, dense, status-accented rows
  and support a dark theme with derived tokens.
- Status lanes are equal-width boxes with substantial empty space; the queue
  is a plain numbered paragraph. Neither communicates priority, owner,
  attempt, blocker or evidence at a glance.
- The inspector is a long vertical stack of raw sections, including raw JSON
  for patches and full event rows. The references put primary actions and
  status near the top, group evidence in tabs, and keep raw activity
  collapsible under a readable summary.
- No command palette, filters, search, keyboard shortcuts, persisted view
  state, lane grouping, grouped activity phases or notifications.
- Mobile stacks every section vertically; it does not use a slide-over rail
  or a focused drawer.
- Checks are correctly shown as `not_run`, never passed, and focus outlines
  exist. Keep both behaviours in the redesign.

## Proposed direction for the later implementation

1. Shell: left rail for projects, pinned work and in-work sessions; centre
   work area; right contextual drawer. This combines the OpenChamber sidebar
   semantics with the Hermes cockpit layout.
2. Work area toolbar: project picker, view tabs (Board, Queue, Activity,
   Settings), search, filters for status/owner/priority, lane toggle and an
   explicit dispatch control. Remember the last project, view and filters.
3. Board rows: stable primary title, secondary line for owner, dependency and
   attempt, and a status accent at the trailing edge with a tooltip. Show
   queue precedence explicitly and group running cards by owner when wanted.
4. Inspector drawer: title and status pill with primary actions at the top;
   tabs for Overview, Workspace (file owner, mode, budget), Patch (real diff
   view, not JSON), Checks (explicit passed/failed/not_run), Activity (grouped
   phases with expandable raw events), Delegation (children and accepted
   contract) and Publish (target, candidate, policy, required checks).
5. Visual language: dark-first three-layer token palette with derived card,
   border, muted and status colors; compact/comfortable density switch; small
   type scale; restrained status accents; light theme supported. Avoid the
   oversized editorial heading.
6. Interactions: command palette (`Ctrl/Cmd+K`), inline quick actions,
   keyboard navigation, hover explanations for state marks, grouped run
   history, approval cards that explain what is held, and notifications for
   questions, blocks and finished runs.
7. Responsive: rail becomes a slide-over; drawer becomes a full-screen sheet
   on phones; two-line rows; preserve the mobile no-overflow behaviour.
8. Accessibility is a test requirement, not a claim: focus order, keyboard
   operation, contrast and screen-reader labels must be verified after the
   rebuild.

Suggested sequence when implementation resumes: tokens and shell, compact
board plus drawer, queue/filters/search, patch/checks/activity panels,
keyboard and command palette, themes and responsive, then an accessibility
pass. Keep the `not_run` rule and the same controller API throughout.

## Product direction: Hermes-shaped, development and sysadmin only

The user added a stronger direction than a visual refresh: Entropy should be
functionally very similar to Hermes, with the domain narrowed entirely to
software development and system administration. The interface should expose
that workflow, not merely imitate its look.

### What Entropy already has in common

- A durable board with explicit lifecycle states, a dispatcher, atomic claims,
  card comments/events and a CLI plus HTTP surface over the same state.
- Named workers with durable messaging, delegated child cards, scoped file
  claims, inherited budgets and a versioned accepted contract.
- Per-project policies, scoped forge credentials, target-bound verification
  evidence and stale-target invalidation for PR/MR publication.
- Scoped memory, reversible project skills, trusted worker plugins and opt-in
  read-only MCP.
- A two-way Discord bridge with explicit thread binding and privacy filtering.
- Single-host install, backup, restore and a clean verifier that rejects
  dirty-tree false positives.

Source for these claims: the implementation itself, under `crates/harness/src`
and `docs/evidence/`.

### Hermes-shaped gaps worth planning for

These are directions, not commitments. Each should be justified against the
development/sysadmin focus before implementation.

- Worker lifecycle protocol: Hermes gives workers `kanban_show`,
  `kanban_heartbeat`, `kanban_complete`, `kanban_request_review`,
  `kanban_block` and a terminal handoff rule, plus retry and circuit-breaker
  behaviour. Entropy has journal recovery and leases but no equivalent
  worker-facing lifecycle toolset or heartbeat/contract vocabulary.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban
- Explicit workspace kinds: scratch, `dir:<path>` and `worktree`, with
  declared artifacts copied into durable storage before cleanup. Entropy has
  shared-tree and card worktrees but no named workspace kinds or artifact
  declaration.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban
- Per-board isolation and multi-board switching: Hermes gives each board its
  own database, workspaces and logs, and a tenant soft filter inside a board.
  Entropy scopes by project in one controller state directory.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban
- Per-task model override, per-profile toolsets, skills pinned to a task, and
  profile-scoped credentials. Entropy has adapters and skills, but not
  per-task model pinning or toolset gating by worker identity.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban
- Searchable session history with highlighted matches and filters, plus
  notifications for questions, blocks and completions. Entropy has an ordered
  event history and a Discord bridge, but no operator-wide search or
  notification centre.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard
- Completion contract bound to the exact reviewed head and required checks,
  with refusal on missing, pending, stale or unreadable evidence. Entropy
  binds target and candidate IDs and invalidates stale evidence; the operator
  surface could make that contract explicit on the card.
  https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban

### What the narrow domain implies

The development half is already represented: worktrees, whole-file claims,
clean verification, diagnostics, tests, symbol navigation, attributed diffs,
PR/MR publication. The sysadmin half is thinner: managed shell with isolation,
long-command cancellation, budgets, logs and install/restore exist, but
runbooks, scheduled maintenance, host health, service restarts and SSH or
remote-target execution are not modelled. Those belong in a later scope
decision, and high-impact host actions would need the same human-approval and
credential-custody rules already used for publication.

For the UI, this means the operator board should expose run state, workspace,
evidence and approvals as first-class objects, with host/service work shown in
the same board language as code work. Avoid turning it into a generic chat
client: the unit of work stays a card with verifiable evidence.

## Additional operator requirements from the user

Stated on 2026-11-28, deferred with the UI work. These are requirements, not
yet designed or implemented:

- Multiple defined agents, each with its own system prompt and `SOUL.md`.
- A global `SOUL.md` and system prompt for the default orchestrator agent.
- Rich statistics: tokens used, cache hits and other useful usage data.
- Persisted session traces, viewing live sessions, and chatting with or
  injecting messages into an agent session.
- An operator interface over the internal messaging/IRC layer so information
  can be broadcast to agents.

### Sourced reference findings

**Agent identity.** OpenChamber agents are named OpenCode configurations with
description, model, temperature, standing prompt and tool rules. Definitions
can be project- or user-scoped, with `primary`, `subagent` or `all` modes;
permission rules are evaluated in order with the last match winning. Project
notes, todos and plans stay separate from agent identity; memory is off by
default and can be user-wide or project-scoped.
https://github.com/openchamber/openchamber/blob/main/packages/docs/content/docs/providers.mdx
https://github.com/openchamber/openchamber/blob/main/packages/web/server/lib/opencode/DOCUMENTATION.md
https://github.com/openchamber/openchamber/blob/main/packages/docs/content/docs/notes-todos-plans.mdx

Hermes gives each profile its own configuration, SOUL.md, memory, skills,
sessions, credentials and state database. SOUL.md is the primary identity;
without it Hermes uses a built-in identity. Project context files are a
separate prompt layer. A profile scopes Hermes state, not filesystem access.
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/profiles.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/features/context-files.md

Borrow: keep identity, prompt, model, tool permissions and scope explicit and
separate from session state and project memory. Do not present a SOUL.md as a
security boundary.

**Usage statistics.** OpenChamber shows provider quota windows, model
breakdown and pace on a Usage page, while the work-status panel shows context,
cost, cache-hit rate and turn statistics. Context percentage comes from the
latest round trip and cache-hit rate from that reply; session token totals are
separate. Refresh errors are stored apart from the last successful quota
sample.
https://github.com/openchamber/openchamber/blob/main/packages/docs/content/docs/usage.mdx
https://github.com/openchamber/openchamber/blob/main/packages/ui/src/components/chat/work-status/DOCUMENTATION.md
https://github.com/openchamber/openchamber/blob/main/packages/ui/src/stores/DOCUMENTATION.md

Hermes `/usage` reports tokens, cost, duration and provider limits; `/context`
gives a model-window breakdown; `/insights` gives historical analytics. Session
and per-model usage records are persisted in SQLite.
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/reference/slash-commands.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/developer-guide/session-storage.md

Borrow: show current context separately from cumulative tokens and cost, label
the model and quota window, and keep the last good sample when a refresh fails.

**Session traces.** Hermes SQLite stores session metadata, system-prompt
snapshots, message history, tool calls and results, and token counts. Sessions
can be browsed, searched, resumed and exported as JSONL, Markdown, HTML or
trace formats. A crash mid-turn is marked unknown and is not replayed
automatically; the operator resolves it.
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/sessions.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/developer-guide/session-storage.md

OpenChamber shows live sessions and subagents in a status panel and documents
Markdown session export; a richer multi-format export proposal is not evidence
of a shipped feature.
https://github.com/openchamber/openchamber/releases/tag/v2.7.3
https://github.com/openchamber/openchamber/issues/5231

Borrow: store structured events and rendered text, retain parent/child links
and explicit completed, failed and unknown outcomes, and redact before export.

**Live sessions and injection.** OpenChamber separates steer, queue and
immediate follow-up, and exposes stop on the active turn.
https://github.com/openchamber/openchamber/blob/main/packages/ui/src/components/chat/work-status/DOCUMENTATION.md
https://github.com/openchamber/openchamber/issues/1766

Hermes `/steer` injects after the next tool call, `/queue` schedules the next
turn and `/stop` interrupts; a crash never justifies replay because actions may
already have run. Steering has documented edge cases around clarification and
turn completion, so it must not be treated as infallible.
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/reference/slash-commands.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/sessions.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/bot-mode.md

Borrow: acknowledge each send mode with delivery state, keep stop distinct
from queue and steer, and represent ambiguous completion as unknown.

**Operator messaging.** OpenChamber's verified model is hierarchical leads and
subagents; no verified first-party shared agent room or broadcast feature was
found.
https://github.com/openchamber/openchamber/releases/tag/v2.8.0
https://github.com/openchamber/openchamber/issues/2164

Hermes Bot Mode has group rooms with named members, mentions, `@all`,
serial rounds and per-member sessions. Bot-to-bot messages are attributed and
delivered through `message_agent`, with target validation, bounded rounds,
duplicate rejection, explicit delivery outcomes and authorization controls.
Group rooms are a Bot Mode/gateway surface, not the standalone dashboard.
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/bot-mode.md
https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/messaging/feishu.md

Borrow: model operator messages as durable attributed events with explicit
recipients, receipts and pending/failed states. Treat mentions as structured
routing, make broadcast scope explicit and deduplicate with stable IDs.

Tracked as kanban task t_ce5ee161.

## Reuse opportunity: tokomotive authentication and tracing

The user authorized reusing authentication and tracing logic from their
`quaternion/tokomotive` project. The local checkout is at
`/home/quaternion/Projects/llm-accounting`. Relevant areas found so far include
`src/oauth.rs`, `src/web/oauth.rs`, `docs/adr/0004-legacy-codex-oauth.md`,
`migrations/0005_session_password.sql`, `migrations/0012_session_affinity.sql`,
`migrations/0022_traces.sql` and `tests/attempt_traces.rs`.

Evaluation under kanban task t_04b435af found:

- Password auth uses Argon2 with a random salt, opaque 32-byte cookies stored
  as SHA-256 hashes, HttpOnly/SameSite=Strict cookies, account-version
  invalidation, owner/admin/viewer roles and Fetch Metadata same-origin checks.
  These are reusable concepts, but the implementation is tied to Axum, SQLx and
  tokomotive's account domain; Entropy needs its own identity and privilege
  model. Do not reuse the legacy Codex OAuth: it is a provider path that the
  tokomotive ADR warns may violate terms.
  https://github.com/quaternion/tokomotive/blob/main/docs/adr/0004-legacy-codex-oauth.md
- Tracing records a bounded, ordered timeline of attempts with status, error
  classification, latency, time to first token and token/cache classes.
  Sensitive body capture is off by default, redacted, encrypted, size-capped,
  retention-limited and role-gated. This shape is worth borrowing for agent
  sessions; the domain-specific failover and routing fields are not.
- The OTLP encoder is hand-built, not an OpenTelemetry SDK, and is tied to
  Tokio and tokomotive's provider-attempt model. Map Entropy's own session and
  tool events first rather than copying it unchanged.
- Licence is `MIT OR Apache-2.0`, copyright 2026 quaternion. Copied code must
  retain the source attribution and MIT notice; Entropy's MIT declaration does
  not replace it.

No tokomotive code has been copied yet. Implementation now proceeds with
Entropy-shaped backend modules; see the tasks linked from t_ce5ee161.

## Caveats

This document records research and direction only. Visual details inferred
from screenshots are labelled. The Hermes product variants are not
interchangeable, and no accessibility conformance was verified from the
sources. The Hermes-shaped gaps are candidates for a later scope decision,
not accepted work. No UI source files were changed.
