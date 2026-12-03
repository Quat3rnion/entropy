# Entropy product scope

Decision recorded on 2026-11-29 from user direction. Entropy should be
functionally very similar to Hermes Agent, with the domain narrowed entirely
to software development and system administration.

## Unit of work

The unit of work is a kanban card, not a chat. A card carries a goal, claims,
a verifiable candidate, evidence pinned to a revision, and a review decision.
Chat, sessions, Discord and the web board are surfaces over that card, not a
parallel task tracker.

Project knowledge (notes, todos, plans, artifacts) proposes and explains
work, records review decisions, and shows progress. It does not replace card
state; explicit rules map a plan checklist and its todos to cards and
verification outcomes. See `docs/harness-gap-review.md`.

## In scope: software development

- Worktrees, whole-file claims, attributed edits and stale-base rejection.
- Clean base-versus-candidate verification with commands, revisions and logs.
- Diagnostics, tests, symbol navigation, diffs, PR/MR publication with stale
  evidence invalidation and narrowly scoped credentials.
- Multiple named agents with system prompts, SOUL.md, tool permissions and
  per-task execution overrides.
- Parent-owned delegation: child cards, inherited authority and budgets,
  accepted versioned contracts, assembly and a red/green parent test.

## In scope: system administration

- Managed shell with isolation by default, cancellation, budgets and durable
  logs.
- Host-level operations modelled as cards with approval gates and credential
  custody equal to publication.
- SSH hosts, including VM guests and Docker hosts. Versioned runbooks
  require a read-only dry run and operator approval before they make changes.
  Scheduled health probes alert the operator. Host work and its evidence
  are on cards. No hypervisor or Docker TLS API is used.

## Cross-cutting capabilities

- Durable board, scheduler and recovery: intents, outcomes, leases, heartbeats,
  terminal handoff, bounded retries, circuit breakers and idempotent effects.
- Scoped memory, reversible skills, trusted plugins and opt-in MCP.
- Controller API shared by CLI, web board and Discord bridge.
- Usage statistics, structured traces, live session inspection and message
  injection.
- Slash commands including `/goal`, context compaction and extension
  management. See `docs/commands-and-extensions-research.md`.

## Explicitly out of scope

- General-purpose personal assistant work, chat-only productivity, and
  consumer tasks unrelated to code or host operations.
- Treating a personality file or a UI toggle as a security boundary.
- Automatic publication or host mutation from a child card without the
  integration owner's authorization.
- Silent replay of an uncertain tool effect after a crash.

## Priority order

1. Reliability: worker lifecycle, effect idempotency, durable fencing.
2. First-class project knowledge and plan review.
3. Operator UI redesigned toward OpenChamber/Hermes patterns.
4. Per-task model/skill/tool overrides and skill/MCP management.
5. Session search, unknown outcomes and notifications.
6. Benchmark fixtures, portable evidence bundles and OTLP spans.
7. Sysadmin domain model and further operator surfaces.

Items 1 and 2 are implemented; item 3 is in progress; the rest are queued from
the gap review. This ordering follows the user's stated direction and the
review in `docs/harness-gap-review.md`.
