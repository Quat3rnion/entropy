# Functional gap review: Entropy plan and build vs open-source harnesses

Review only. No implementation was changed. Date: 2026-11-29.

## Scope and method

The agreed plan (`docs/plan.md`), the two research documents
(`docs/ui-research.md`, `docs/commands-and-extensions-research.md`) and the
current Rust sources under `crates/harness/src` were compared against official
documentation for Hermes Agent, OpenChamber/OpenCode and a broad set of
open-source coding agents (OpenHands, Aider, Cline, Continue, Goose,
SWE-agent). Reliability patterns were checked against Temporal, OpenHands and
OpenTelemetry GenAI conventions, and reproducibility against SWE-bench and
Aider's benchmark. Sources are linked inline; version caveats are recorded at
the end.

Current state: M1 through M8.3 plus the M9 backend work are implemented and
pushed; the M8.4 release gate remains open at issue #36. Implemented features
include atomic workspace claims, attribution, clean verification, durable
dispatch with recovery, budget ledgers, agent messaging, delegation and
assembly, publication policies, scoped memory and skills, operator API, CLI,
Svelte board, Discord bridge, agent identities, usage statistics, session
traces and live session injection.

## Priority gaps

P0 means the harness's core promise is weakened; P1 means a mainstream
capability an operator would expect is missing; P2 means useful but can wait.

| Priority | Gap | Upstream evidence | Entropy status |
|---|---|---|---|
| P0 | Worker lifecycle contract: heartbeat/liveness, mandatory terminal handoff, bounded retries and a circuit breaker. Hermes workers call `kanban_heartbeat` and must end with complete, review or block; repeated failures auto-block. | Hermes [Kanban](https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban) | Journal recovery and leases exist, but no worker heartbeat or protocol-violation policy. A card blocks after an attempt rather than retrying under a bound. Plan M2.3/M2.4 only partially cover this. |
| P0 | Effect-level idempotency: intent/outcome recording without a stable idempotency key or reconciliation against the downstream source of truth. Temporal explicitly requires this because a worker can act then crash before replying. | Temporal [error handling](https://docs.temporal.io/develop/python/best-practices/error-handling), [reliable approvals](https://docs.temporal.io/guides/reliable-document-approvals) | Plan M2.3 requires reconciliation, and tool intents are persisted, but retry is heuristic and there is no per-effect key or compensation path. |
| P0 | Fencing and containment during execution: lease registry is in memory and process snapshots cover top-level regular files with post-run restore. A stale or nested writer can escape the check. | OpenHands [repository](https://github.com/OpenHands/OpenHands), [conversations and sandboxes](https://docs.openhands.dev/enterprise/conversations-and-sandboxes) | Plan M1.4/M1.5 require the behaviour; implementation demonstrates the test case but is not a general containment boundary. |
| P1 | First-class project knowledge: plans, notes, todos and artifacts with human review of plans and insight into todo state. | OpenChamber [notes/todos/plans](https://github.com/openchamber/openchamber/blob/main/packages/docs/content/docs/notes-todos-plans.mdx) | Not implemented. See the dedicated section below. |
| P1 | Per-task execution overrides: pin model/provider, skills, toolset and credentials on a card; inherit and enforce without weakening. | Hermes [Kanban](https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban), OpenCode [server API](https://opencode.ai/docs/server) | Agent definitions have model and tool allowlist and the loop enforces the allowlist, but cards do not pin model, skills, toolset or credentials. |
| P1 | Searchable session transcripts and explicit unknown session outcome. Hermes uses FTS search; a crashed turn stays unknown and is reconciled by an operator. | Hermes [sessions](https://hermes-agent.nousresearch.com/docs/user-guide/features/sessions), [dashboard](https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard) | Trace export and memory substring search exist. Session registry has no `unknown` state and no search/filter endpoint. |
| P1 | Multi-board isolation, tenants, archive and flat versus lane views. | Hermes [Kanban](https://hermes-agent.nousresearch.com/docs/user-guide/features/kanban) | Projects scope cards in one database. No board identity, tenant, archive or lane semantics. |
| P1 | Durable notification centre for failures, questions, permission requests, completions and subtasks. | OpenChamber [notifications](https://docs.openchamber.dev/notifications/), Hermes [dashboard](https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard) | Discord bridge relays questions and summaries; no subscription model or general notification centre. |
| P1 | Extension lifecycle: searchable catalog, install/test/enable/disable/remove/update for skills and MCP, with trust indicators and approval gates. | Hermes [dashboard](https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard), OpenChamber [skills catalog](https://docs.openchamber.dev/skills-catalog/), [MCP](https://docs.openchamber.dev/mcp/) | M6 covers on-demand skills and opt-in MCP but not catalog or management workflow. See `commands-and-extensions-research.md`. |
| P2 | Real read-only plan mode and per-action allow/ask/deny policy at the execution boundary. | Cline [plan and act](https://docs.cline.bot/core-workflows/plan-and-act), Continue [tool permissions](https://docs.continue.dev/cli/tool-permissions), OpenCode [permissions](https://opencode.ai/docs/permissions/) | Agent tool allowlist and network egress exist; no plan mode or general allow/ask/deny at each tool boundary. Publisher credentials are scoped but need enforcement evidence. |
| P2 | Repeatable benchmark/fixture suite and evidence bundle pinned to revision, dirty state, commands, outputs and model config. | [SWE-bench](https://www.swebench.com/SWE-bench), Aider [benchmark](https://github.com/Aider-AI/aider/blob/main/benchmark/README.md) | M3.4/M3.5 and M8 define clean red/green evidence; no automated matrix or portable bundle. |
| P2 | OTLP-compatible traces with GenAI semantic attributes correlated across model, tool and child runs. | OpenTelemetry [GenAI attributes](https://opentelemetry.io/docs/specs/semconv/registry/attributes/gen-ai/) | Custom trace store with JSONL/Markdown export and usage records; no standard spans or exporter. |
| P2 | Goal-mode and recurring loops, resume/fork and richer session export. | Hermes [goals](https://hermes-agent.nousresearch.com/docs/user-guide/features/goals), [loops](https://hermes-agent.nousresearch.com/docs/user-guide/features/loops), OpenCode [server API](https://opencode.ai/docs/server) | Sessions store a goal string; no goal lifecycle or loop scheduler. Trace export exists, session resume/fork does not. |
| P2 | Sysadmin work model: runbooks, scheduled maintenance, host health, service restarts, SSH/remote targets. | Hermes [dashboard](https://hermes-agent.nousresearch.com/docs/user-guide/features/web-dashboard) | Managed shell, budgets, cancellation, install/restore exist; no runbook or host model. |
| P3 | Terminal UI and desktop/remote client parity. | OpenChamber [desktop](https://docs.openchamber.dev/remote-instances/), Hermes [desktop](https://hermes-agent.nousresearch.com/docs/user-guide/desktop) | M7 targets CLI, web and Discord only. |

## Reliability and verification detail

The plan is unusually strong on durability: M1 leases and stale-writer
fencing, M2 intent/outcome separation and crash-point tests, M3 clean
verification, M4 parent-owned assembly, M5 stale-target invalidation and M8
restore reconciliation. The gaps are in making those promises general rather
than test-specific:

1. Add per-effect idempotency keys to intents and check the downstream source
   of truth before retrying. A record that an effect happened is not the same
   as a key that prevents it happening twice.
2. Persist leases and move confinement around the process tree, not just
   top-level files. Post-run restoration cannot prevent a stale child writing
   while the successor is active.
3. Add a heartbeat and terminal-handoff requirement to worker runs, with a
   bounded retry budget and circuit breaker. This is the largest difference
   from Hermes's worker protocol.
4. Represent an unknown session turn explicitly and require operator
   reconciliation; do not infer completion from the absence of an error.
5. Version the event schema and add replay/crash-point tests, following the
   event-sourced conversation model described for OpenHands.
6. Extend verification from per-card red/green runs to a fixture matrix with
   portable evidence bundles, as SWE-bench and Aider's benchmark do.

## Project knowledge gap

The user's requirement is first-class plans, notes and todos with artifacts,
so agents can show work, ask for human review of plans, and give insight into
todo lists and plans. Tracked as kanban task t_dd81fdb7. Entropy has no
equivalent today: `memory.rs` holds scoped facts, but there is no project
knowledge object model, no plan lifecycle and no artifact review surface.

### What OpenChamber ships

- Project knowledge is project-scoped and survives sessions: a right-side
  panel with Notes, Todo, Plans and optional Memory tabs. Search covers all
  sections in the active project with per-tab match counts.
  https://docs.openchamber.dev/notes-todos-plans/
- Notes are Markdown cards; the first line is a title and notes save while
  editing. A note saved from chat links back to its message. A note pinned to
  a session enters only that session's context.
- Todos are editable, reorderable checklist entries. A todo can link to a
  plan, depend on other todos in that plan, and be dispatched to the current
  session, a new session, or a new worktree session. A todo without a plan
  has no dependencies; an agent can ask for ready todos whose dependencies
  are complete.
- Plans are saved Markdown files. They can be imported from a file, opened
  for reading or editing, pinned to a session, and sent to a normal or
  worktree session with **Implement**. Plans can move to and from the
  repository's plans folder; notes and todos can be shared through
  `.openchamber/notes-todos.json` as an opt-in per-machine setting.
- Machine-readable progress comes from a `## Steps` heading with `- [ ]`
  items; only that section counts. An agent writes a plan, opens it in the
  panel, and the checklist ticks as implementation proceeds.
- Agents read and update the same objects through the project knowledge
  tool; agent-created notes are marked as such. Whole-object replacement
  can be refused if the content changed since the agent read it.
- Human review is line commenting on an open plan, followed by sending it to
  a session. The docs do not define an explicit approved/rejected state or
  a required approval gate. Agent Pages are a separate feature that can show
  charts, tables, diagrams, mockups, forms and reports, and collect an answer
  from named recipients with per-person links, but pages are not documented
  as attachments to notes, plans or todos.
  https://docs.openchamber.dev/agent-pages/

### Functional gaps for Entropy

1. No project-scoped knowledge objects. Add notes, todos and plans with
   stable IDs, source, scope, revision and a shared search index.
2. No executable plan representation. Borrow the `## Steps` convention but
   make it structured data so a plan's checklist can drive card dispatch and
   report progress from verified card state.
3. No plan review lifecycle. Add `proposed -> changes requested -> approved
   -> in progress -> verified` with reviewer, decision, rationale and the
   exact plan revision reviewed. Entropy should have the explicit gate that
   OpenChamber does not document.
4. No artifacts. The plan already has `docs/evidence/`, but that is a folder,
   not typed card data. Make evidence a first-class object: command and test
   output, log handles, commit/PR link, screenshot, timestamp, verifier
   identity and the revision it proves. Link evidence to checklist items.
5. No todo-to-card mapping. Define explicit rules between todo state, card
   state, dependencies and verification outcome instead of relying on a
   project-wide checklist as a second task tracker.
6. No concurrency protection for knowledge writes. Use the same
   expected-revision check already used for attributed file edits.
7. No session pinning for context. Borrow it, but keep it session-scoped and
   record what context was injected into each run.

Do not build a parallel task system. In Entropy the unit of work stays a
kanban card; project knowledge should propose, explain and review that work,
with artifacts bound to the exact candidate revision.

## Recommended sequence

1. Worker lifecycle contract, idempotency keys and durable fencing.
2. First-class project knowledge and plan review, because it changes how work
   is proposed and approved.
3. Per-task execution overrides and skill/MCP management with trust gates.
4. Session search, unknown outcomes and notifications.
5. Benchmark fixtures, portable evidence bundles and OTLP spans.
6. Sysadmin domain model and additional operator surfaces.

## Scout update, 2026-11-29

Three read-only scouts mapped the current tree after the management backends landed. Their concrete findings, beyond the priority table above:

- `Controller::tick` reserves a card and records an intent, but does not start `AgentLoop`; the CLI `bugfix` path runs the loop and verifier, and `Publisher` is still a separate service not wired into one automatic controller flow.
- `AgentLoop` receives adapters directly from `InferenceRouter`; the new `ProviderStore` and its credential references are not used by inference yet.
- HTTP `server.rs` has no general operator authentication; only delegated-work authorization, publication authorization and Discord thread/user checks exist.
- Slash commands, context compaction and image eviction are absent. `command.rs` is a command-log store, not a command parser.
- Multi-board isolation is project-scoped inside one database; there is no tenant identity or per-board store boundary.
- Recurring/scheduled work, OTLP export, and extension content materialisation or update are absent. Extension install is metadata-only by design.
- Attempt state has two supported persistence paths (`board.db` attempts via `Dispatcher::dispatch` and `lifecycle.db` via `Dispatcher::claim`); `Controller::tick` uses a fixed reconciliation observer.
- The web UI had stale copy claiming no skills/MCP endpoints, no provider management surface, and three confirmed interaction defects: Markdown link whitespace loss, transcript Source ignoring original JSON, and project-focus fallback missing with zero projects.
- `README.md` remains a GitLab template naming `entrpoy`; `docs/plan.md` checkboxes are still unchecked despite evidence; `docs/install.md` cites a `project create` CLI command that does not exist; backup scripts cover the state directory but offer no manifest, checksums, retention or restore rehearsal.

Status after the M19 fan-out (commit a3ee27e): slash commands, context
compaction with shake targets, operator auth, multi-board registry/tenants,
schedules, OTLP spans/export, and provider-credential gating in the agent loop
are implemented and covered by focused tests and API routes. The stale README
was replaced. Still open: one automatic controller flow that runs the agent
loop, verifier and publisher from a tick; extension content materialisation and
in-place update; M8.4 live-service evidence; and GitLab issue creation while
the API is unavailable.

## Caveats

Version drift matters. Roo Code's docs state the extension shut down on
2026-05-15; SWE-agent's repository recommends mini-SWE-agent; Cline's teams
feature is CLI/SDK rather than IDE. OpenChamber slash commands are saved
prompts, not a fixed built-in set. Some Hermes features are specific to the
dashboard, Bot Mode or Desktop rather than the standalone CLI. No claims here
are statements that Entropy implements a feature: status is based on the
current source and the agreed plan, both of which can change.

## Status after M23 (commit 15fda75)

Provider management now accepts inline AES-256-GCM credentials, exposes 38
inert presets with OAuth metadata, and persists the wire protocol. Per-agent
tool permissions are enforced inside the agent loop with an approval queue.
Operator chat calls real OpenAI-compatible and Anthropic Messages endpoints,
records token and latency usage, and reports an error instead of echoing when
no model is configured; slash commands keep deterministic control responses.
Model routes assign a primary and ordered fallbacks to agents and chat. Global
and per-project agent definitions inherit with explicit overrides.

Still open: one automatic controller flow that runs the agent loop, verifier
and publisher from a tick; extension content materialisation and in-place
update; M8.4 live forge and Discord evidence; GitLab issue creation while the
API is unavailable.

## Status after M25 (commit 10dbef5)

Agent memory is now durable and linked. Entries carry verbatim evidence,
source identifiers, kind, scope, salience, confidence and status; typed links
form a graph with bounded, cycle-safe chain traversal and ranked recall that
records access. Recalled entries are injected into chat as data, never as
instructions. The reference systems (OpenChamber memory and Muse-memory)
document evidence, scopes, pinning and tidy-up but not claim-to-claim links or
graph traversal, so link types and depth rules are Entropy design decisions.

Provider Test now sends a real authenticated models request and caches the
discovered model IDs on create or refresh. No credential is returned or stored
by the probe.

## Agent knowledge tools (commit ec08299)

Agents can call `memory` (add/patch/remove with scope control and invisible
character scanning), `dream` and `skill_manage`/`skills_list`/`skill_view`;
the agent and chat system prompts explain when to use them. Dreaming follows
OpenClaw's documented Light/REM/Deep sweep: bounded candidate staging, theme
grouping and deterministic consolidation, preview by default, `apply: true`
to write, and exact preimages with an operator restore endpoint. OpenClaw's
Deep phase uses a model completion for its decisions; Entropy's Deep phase is
deterministic and does not call a model, so it cannot invent content. Skills
follow Hermes' SKILL.md frontmatter shape and stay untrusted proposals until
an operator trusts and enables them.
