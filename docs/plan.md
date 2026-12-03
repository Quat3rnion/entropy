# Software development harness: implementation plan

**First working release:** One maintainer can send a feature to a self-hosted Linux harness, leave, and come back to the completed feature and the evidence for the exact revision that will land. The unit of work is a kanban card, not a chat. Prefer Rust services and CLI, Svelte web client, and SurrealDB on one host. Own the agent loop and scheduler.

**Start here:** Link M1.1 to its GitLab issue and kanban card. The M1 tests need no model account, Discord bot, or forge credentials at runtime. The implementer needs GitLab access to track and push the work.

## GitLab workflow for every implementation task

1. **Before starting:** Create or reuse a dedicated GitLab issue for each task, including delegated subtasks and work discovered later. Link the issue to its kanban card and record the acceptance check. A milestone issue does not replace task issues.
2. **After completing each task:** Run its acceptance check, commit the task's changes (or its findings for research-only work), and immediately push the commit to the task or feature branch on GitLab. Reference the issue in the commit. Do not batch pushes at milestone boundaries. Pushing a branch does not authorize merging it.
3. **Before marking Done:** Confirm the commit is on GitLab and add its link and verification result to the issue. Only then close the issue and check off the task. If verification or the push fails, keep the issue open. Check off a milestone only when all its task issues meet this rule and its acceptance evidence is attached.

This rule governs development of the harness. It does not require end users running patch-only or offline projects to connect the harness to GitLab.

## Steps
- [x] M1 — Recover two independent patches from one dirty checkout without losing a human edit. [Evidence](evidence/M1.5-gate.md)
- [x] M2 — Dispatch a Ready card exactly once and recover its run after a crash. [Evidence](evidence/M2.5-gate.txt)
- [ ] M3 — Fix a real bug from the CLI and return a reproducible, verified patch.
  Not yet: qualify the full CLI bug-fix and trusted-host cases.
- [x] M4 — Assemble two agents' contributions into one tested feature candidate. [Evidence](evidence/M4.4-gate.md)
- [ ] M5 — Enforce project handoff policy and publish the verified revision on both forges.
  Not yet: qualify the remaining credential and draft-rework cases below.
- [x] M6 — Give workers scoped memory, reversible skills, and explicit extension boundaries. [Evidence](evidence/M6.4-gate.md)
- [ ] M7 — Operate the same sessions and tasks from the web board, CLI, and Discord.
  Not yet: qualify shared file ownership and the combined operator workflow.
- [ ] M8 — Install, restore, and qualify the full release on a single Linux host.
  Not yet: qualify restored publication and close the release gate below.

## M1 — Workspace correctness
**Depends on:** nothing. **Produces:** a Rust workspace service, a pinned test environment, and a repeatable race/crash suite.
- [x] M1.1 Create the Rust workspace and a disposable Git fixture with a committed baseline, an uncommitted maintainer edit, and two scripted workers. Write a failing regression: A and B request the same file concurrently; exactly one may change it. [Red](evidence/M1.1-red.txt), [green](evidence/M1.2-green.txt)
- [x] M1.2 Trial the Rust client and SurrealDB deployment mode on Linux. Implement atomic whole-file claims with an owner and generation. Verify distinct files can be claimed concurrently; reject a stale generation and require a fresh read on handoff. Record working versions and the transaction behavior tested. [Trial](evidence/M1.2-surreal-trial.md), [tests](evidence/M1.2-green.txt)
- [x] M1.3 Put all attributed edits through the workspace service. Capture the starting file version and each card's delta as it happens. Reconstruct A and B independently in clean checkouts. Reject a stale base, preserve the maintainer's edit, and report ambiguous attribution instead of guessing. [Evidence](evidence/M1.3-test.txt)
- [x] M1.4 Implement shared-tree default and project/card-selectable worktrees. Constrain child-process writes to claimed paths or run broad writers in isolation or an exclusive window. Test a formatter that touches several files. Choose the Linux isolation mechanism from this test. [Decision and results](evidence/M1.4-isolation.md)
- [x] M1.5 Kill the owner while its child process is still alive. Prevent reassignment until the old writer cannot write; restart and hand off. **Gate:** attach race results, both reconstructed diffs, and the original human diff. No stale process can alter the successor's output. [Evidence](evidence/M1.5-gate.md)

## M2 — Board, scheduler, and recovery
**Depends on:** M1. **Produces:** a controller API and headless CLI usable with a scripted worker.
- [x] M2.1 Persist projects, cards, dependency edges, priorities, attempts, and an ordered event history. Implement create, ready, inspect, pause, cancel, resume, and review operations. Test that creating or viewing a card never starts it. [Evidence](evidence/M2.1-test.txt)
- [x] M2.2 Implement dispatch: Ready authorizes work; completed dependencies and available capacity make it eligible. Pick highest priority, oldest Ready on ties. Atomically reserve one attempt and show why every other card waits. Reject dependency cycles. [Evidence](evidence/M2.2-trace.txt)
- [x] M2.3 Record tool intent and observed outcome separately. Restart the controller before dispatch, after claim, and after a tool takes effect but before its reply is recorded. Reconcile unknown outcomes before retrying. Recover the patch, prior checks, unread questions, and next action. [Evidence](evidence/M2.3-test.txt)
- [x] M2.4 Implement bounded and boundless runs. Count time, usage and retries across restarts; expose costs or explicitly report when unknown. Bounded runs pause at configured limits. Boundless runs have no hidden caps, remain cancellable, and release capacity on real blockers. [Evidence](evidence/M2.4-test.txt)
- [x] M2.5 **Gate:** enqueue blocked, tied, and higher-priority cards; disconnect the client; crash and restart the controller. Attach the dispatch trace showing ordering, a single effective run per claim, cancellation, and no duplicate side effects. [Evidence](evidence/M2.5-gate.txt)

## M3 — First useful bug fix
**Depends on:** M2. **Produces:** a patch and evidence bundle with no remote forge or third-party plugin required.
- [x] M3.1 Implement the model/tool loop in Rust with a scripted model for deterministic tests. Add one hosted adapter and one local adapter. Separate inference routing from tool egress. Refuse hosted fallback on local-only projects and all outbound access under offline policy. [Routing and tool tests](evidence/M3.1-test.txt), [provider tests](evidence/M19-final-test.txt), [network tests](evidence/M61-sandbox.txt)
- [ ] M3.2 Register built-ins for read, glob, grep, symbol navigation, diagnostics, attributed edit/patch, managed shell, tests, Git status/diff, web/docs lookup, and operator questions. Expose board/session operations. Show missing tools explicitly. Default commands to isolation; exercise explicit trusted-host opt-in without exposing publishing credentials.
  Not yet: record a trusted-host run that proves it does not expose the publisher credentials.
- [x] M3.3 Persist command, exit status, revision and full output; return a bounded excerpt and log handle to the model. Pause a headless question, release its slot, and resume on the answer without losing context. [Evidence](evidence/M3.3-test.txt)
- [x] M3.4 Build the clean verifier: reconstruct just the card's patch, run its regression first on the base then on the candidate, and identify each tested revision. Distinguish failed, passed, and not run. Test the negative case where unrelated dirty-tree changes make the shared checkout pass. [Evidence](evidence/M3.4-test.txt)
- [ ] M3.5 **Gate:** select a reproducible repository bug, mark it Ready from the CLI, disconnect, then return to the diff and failing-before/passing-after evidence. Attach the commands, revision IDs and logs. Exercise both adapters and an offline run.
  Not yet: apply the full CLI case to a real repository bug with both adapters; the existing CLI runs use one synthetic bug and scripted replies.

## M4 — Parallel agents, one feature
**Depends on:** M3. **Produces:** durable agent messaging and one parent-owned integration candidate.
- [x] M4.1 Add named worker addresses, project/feature channels, directed questions, correlated replies, mentions, unread cursors, and bounded wakeups. Expose these as built-in tools. Restart a recipient before delivery and recover the unanswered question without duplicate processing. External IRC is not required. [Message tests](evidence/M4.1-messaging.txt), [tool test](evidence/integration-wiring.txt)
- [x] M4.2 Implement delegation as linked child cards with explicit deliverables, file claims, and inherited authority and budgets. Name the integration owner on the parent. Link the accepted, versioned interface contract; distinguish a proposed change in chat from an accepted revision. [Delegation tests](evidence/M4.2-delegation.txt), [contract gate](evidence/M4.4-gate.md)
- [x] M4.3 Build the parent assembler. Collect child deltas into a feature candidate; prevent children from publishing to target independently. Make conflicts and missing dependencies visible to the owner. Retain standalone-card verification for unrelated changes. [Assembler tests](evidence/M4.3-assembler.txt), [publisher test](evidence/integration-wiring.txt)
- [x] M4.4 **Gate:** give separate workers the API and CLI halves of a feature. Change the API contract while the CLI worker is down. Show that two green child suites can produce a red parent test; restore the unread handoff, correct the mismatch, and pass the same end-to-end test. Attach both outcomes and their candidate IDs. [Evidence](evidence/M4.4-gate.md)

## M5 — Review and publish
**Depends on:** M3 verifier and M4 assembler. **Produces:** a separate publisher for GitHub and GitLab; local-only projects still need no accounts.
- [x] M5.1 Implement per-project policies: patch only, draft PR/MR, human approval, and automatic merge. Cards may tighten but never weaken requirements. Route edits to governing checks to a human under the prior policy. [Evidence](evidence/M5.5-gate.md)
- [ ] M5.2 Give only the publisher narrowly scoped forge credentials. Persist the target and candidate IDs plus required checks. If the target advances, invalidate the evidence and rebuild/recheck; do not merge using an earlier green result.
  Not yet: record project-scoped credentials for both live publishers and prove that worker commands cannot read them.
- [ ] M5.3 Implement the GitHub adapter. In a designated test repo, create a draft PR, return it for revision, and complete an authorized merge. Simulate losing the publish response; look up the existing remote result instead of opening another PR.
  Not yet: open a live GitHub draft PR and return it for revision; M80's live PRs were not drafts.
- [ ] M5.4 Implement the equivalent GitLab MR flow in its own test repo. Run the same acceptance cases, including denied credentials and an advanced target. M5.3 and M5.4 can proceed independently after M5.2.
  Not yet: run draft rework, denied credentials, and an advanced target against the live GitLab adapter.
- [x] M5.5 **Gate:** attach a verified merge result from each forge and a rejected stale-candidate run. Match the evidence to what landed. Demonstrate all four project policies, including patch-only with no network. [Live merges](evidence/M8.4-release.md), [stale candidate and policy cases](evidence/M5.5-gate.md)

## M6 — Memory, skills, and extensions
**Depends on:** M3 tool registry and identity model. Can run alongside M4/M5. **Produces:** inspectable context that survives a session without leaking to another project.
- [x] M6.1 Implement persistent project facts, private user preferences, intentionally shared global conventions, and separately searchable session history. Add source, scope, revision, inspect, correct, and forget. Test concurrent corrections and prevent automatic project-to-global promotion. [Evidence](evidence/M6.1-test.txt)
- [x] M6.2 Implement on-demand skill loading and automatic activation of versioned project skills. Record the originating card and consuming runs. Use a learned procedure on a later card, disable it, and roll it back. A skill cannot grant permissions or install executable code. [Evidence](evidence/M6.2-test.txt)
- [x] M6.3 Define the worker plugin interface from a lifecycle-hook prototype. Load explicitly installed trusted plugins inside workers only. Add opt-in MCP discovery and calls; account for external write capabilities instead of allowing untracked changes to the shared tree. [Evidence](evidence/M6.4-gate.md)
- [x] M6.4 **Gate:** seed private data in project B and inspect the actual context assembled for project A. Attach scope, conflicting-write, deletion, and skill-rollback results. Exercise an MCP tool and a worker plugin separately; rerun M3 with neither installed. [Evidence](evidence/M6.4-gate.md)

## M7 — Operator clients and Discord
**Depends on:** M2 API for the board, M4 for session routing, M5/M6 for full qualification. **Produces:** one operator workflow across three clients.
- [ ] M7.1 Build the Svelte board on the same API as the CLI. Expose create/Ready, queue order and blockers, child work, file owner, budget, patch, checks and review. Wire project settings to the policies actually enforced by the controller.
  Not yet: show the active file owner from the controller; the workspace endpoint returns no owner.
- [ ] M7.2 Exercise enqueue, steer, pause, cancel, resume and review from web and CLI. Reload mid-run and compare both clients' state against the same task events. A missing check must never display as passed.
  Not yet: compare the web and CLI after a mid-run reload on the same task and event history.
- [ ] M7.3 Build the two-way Discord bridge. Bind each thread explicitly to one orchestrator session; authorize stable user IDs, acknowledge promptly and deduplicate replayed events. Relay instructions and questions. Send summaries/links by default and keep secrets, private context and high-impact approvals off the channel.
  Not yet: demonstrate two live Discord threads bound to different orchestrator sessions.
- [ ] M7.4 **Gate:** bind two threads to different sessions. Start and steer the M4 feature from one, replay an event, then lock the thread. Verify one run, no cross-thread delivery, no private memory in replies, and recoverable delivery failure in the board. Restore delivery and report the result to the originating thread.
  Not yet: steer the actual M4 feature from Discord; the thread fixture dispatches a placeholder card.

## M8 — Install, restore, and release
**Depends on:** M1–M7. **Produces:** a release candidate a maintainer can install and recover.
- [x] M8.1 Package the single-host Linux services, Svelte assets and CLI; document first start, project enrollment, provider configuration, database migrations, and how to stop or roll back. Test installation on a clean host. [Install guide](install.md), [clean install](evidence/M8.1-install.txt), [Linux package tests](evidence/M101-release-flavours.txt)
- [ ] M8.2 Back up the database, recoverable Git objects, logs, contracts, and skill revisions. Restore an in-flight feature on a fresh instance. Reconcile claims and remote effects before dispatch resumes; confirm that no restored worker repeats a publish.
  Not yet: resume the restored feature on a fresh controller and demonstrate that it reconciles a remote publish without repeating it.
- [x] M8.3 Inspect operator-visible logs, stored tool output, and Discord summaries for seeded dummy secrets. Test cancellation during a long command and confirm a blocked or cancelled card releases capacity. [Audit](evidence/M8.3-privacy.md), [tests](evidence/M8.3-test.txt)
- [ ] M8.4 **Release gate:** on the installed candidate, rerun the CLI single-bug case and the Discord two-agent feature case. Link red/green evidence, crash/recovery traces, privacy checks and both forge merge records to the release card. Leave the release unchecked if any required path was skipped.
  Not yet: drive the two-agent feature on the installed candidate through a live Discord bot. M98 proves the bot can connect, pair, send notifications, and relay an approval, but did not drive that feature.

## Design references
[Hermes memory](https://hermes-agent.nousresearch.com/docs/user-guide/features/memory) and [Discord](https://hermes-agent.nousresearch.com/docs/user-guide/messaging/discord); [Pi agent core](https://github.com/earendil-works/pi/tree/main/packages/agent); [OpenCode tools](https://opencode.ai/docs/tools/); [Aider test loop](https://aider.chat/docs/usage/lint-test.html); [OpenHands sandbox lifecycle](https://docs.openhands.dev/enterprise/conversations-and-sandboxes); [Codex headless runs](https://developers.openai.com/codex/noninteractive); [Git worktrees](https://git-scm.com/docs/git-worktree); [A2A specification](https://a2a-protocol.org/latest/specification/); [Discord interactions](https://docs.discord.com/developers/interactions/receiving-and-responding); [GitHub merge queues](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue); [GitLab merge trains](https://docs.gitlab.com/ci/pipelines/merge_trains/).
