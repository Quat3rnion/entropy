# Workflow improvements from OpenCode session history

Research only. No implementation was changed by this report. Date: 2026-11-29.

## Evidence and scope

OpenCode history was inspected read-only at
`~/.local/share/opencode/opencode.db` and
`~/.local/share/opencode/log/opencode.log`. Entropy sessions were identified by
project directory `/home/quaternion/Projects/Entropy`; 36 recent sessions were
reviewed, including the main implementation session and child sessions. No raw
message data, credentials or private content is copied into this report.

## How the work actually happened

- Work was organised by milestone: create a kanban card, file a GitLab issue,
  delegate a focused slice, integrate it, run targeted tests, then push and
  close the issue. One session created 36 linked GitLab issues.
- Delegation used `task`, `scout`, `researcher`, `reviewer` and `ui` agents.
  Scouts and researchers commonly used the Luna-class model; UI work used
  `claude-sonnet-5-5` after the user confirmed that identifier.
- Verification was repeated at three levels: focused integration tests, full
  workspace tests, and a growing browser battery under `web/test/browser/`.
  Evidence files under `docs/evidence/` were regenerated after final runs.
- The main cost was parallel integration. Several agents edited shared files
  (`server.rs`, `discord.rs`) at once, Cargo builds contended for locks, and
  some delegates delivered code that compiled in isolation but left the seam
  unwired for the parent to fix.
- The M8.4 gate was deliberately left open because live forge and Discord
  paths were unavailable. That honesty is worth preserving.

## Ranked changes that would help this workflow

1. **Single-owner map for integration hotspots.** Add a short section to
   `AGENTS.md` naming `crates/harness/src/server.rs`, `lib.rs`, `controller.rs`
   and `web/src/App.svelte` as integrator-owned: delegates may propose changes
   there only when explicitly assigned. Every other delegated task gets a list
   of files it owns and files it must not touch. This directly addresses the
   repeated route-order, import and shared-file collisions.

2. **Delegation handoff template.** Add `docs/delegation-template.md` with the
   required fields: task id, owned paths, API contract, integration point,
   acceptance command, evidence path, and an explicit "what I did not wire"
   line. Require delegates to report the exact command and output. Most
   integration surprises came from missing that last line.

3. **One final verification script.** Add `scripts/verify.sh` that runs, in
   order: `cargo fmt --all -- --check`, `cargo test --workspace`, web
   `npm ci && npm test && npm run build`, then the browser battery with a
   scratch controller. It should set `TMPDIR=/arboretum`, use a dedicated
   `CARGO_TARGET_DIR`, and refresh `docs/evidence/M1.5-gate.md`,
   `M2.5-gate.txt` and `M7.4-gate.md` only at the end. This avoids stale or
   mismatched evidence after intermediate runs.

4. **Resource-aware focused test helper.** Add `scripts/test-focused.sh <test>`
   that wraps the prescribed `TMPDIR`/`CARGO_TARGET_DIR` invocation and
   accepts an explicit target dir, so parallel agents do not share Cargo
   locks. Document that broad suites are for the integrator, not delegates.

5. **Route and query regression suite.** The project already hit two routing
   bugs: query stripping in `serve()` and a generic card action shadowing
   typed workflow actions. Keep a focused `m15_api`-style test for route order
   and a browser test that query values survive to the controller, and run
   both in the final verification script.

6. **GitLab issue helper with failure recording.** Add
   `scripts/gitlab-issue.sh` that creates an issue with retry/backoff, prints
   the URL, and on failure writes a compact marker to the kanban card rather
   than looping. GitLab API timeouts repeatedly blocked the plan's issue-first
   rule; the current workaround of noting the failure on each card is sound
   but manual.

7. **Stale-document check.** Add `scripts/docs-check.sh` (or a CI job) that
   fails when `README.md` still contains the GitLab starter markers or the
   misspelling `entrpoy`, when `docs/install.md` cites CLI commands absent
   from `main.rs`, or when plan checkboxes disagree with closed GitLab issues.
   Today those contradictions are known but only caught by reading docs.

8. **Evidence manifest.** Add `docs/evidence/MANIFEST.md` listing each gate,
   its source command, its artifact and its current status (including M8.4
   open). This makes the release gate reviewable without reconstructing which
   of dozens of logs are authoritative.

9. **Kanban deduplication rule.** Several duplicate cards were created during
   long sessions. Add an `AGENTS.md` rule to list tasks by title before
   creating and to link the new card to its issue in one step. Keep issue
   failures visible on the card, as is now done.

10. **CI parity.** Add a minimal `.gitlab-ci.yml` running the same formatting,
    Rust tests, web build and browser smoke suite as `scripts/verify.sh`. The
    project currently relies on manual local verification; the repeated
    route and evidence defects are exactly what CI would catch early.

## What to keep doing

- Leave gates open when evidence is missing; record missing checks as
  `not_run`, never as passed.
- Keep scratch builds and fixtures under `/arboretum`, not `/tmp`.
- Use the configured model for UI agents and confirm exact model IDs rather
  than guessing.
- Prefer OpenCode edit tools for source edits; use the shell for tests and
  scripts.
- Verify delegated claims yourself, including reading the evidence file and
  rerunning the acceptance command.

## Caveats

This is a workflow analysis from local session history, not a claim that the
recommended scripts or CI jobs already exist. The session database may not
include every interaction, and counts are approximate where only summaries
were available.
