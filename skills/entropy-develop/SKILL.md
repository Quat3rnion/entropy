---
name: entropy-develop
description: "Use when changing Entropy core Rust services, CLI, Svelte panel, TypeScript client, shared API, tests, or build outputs."
---

# Entropy core development

Use this workflow for core source changes. Use `entropy-extensions` for skill, MCP, or plugin work.

For controller work, prefer Entropy tools: native tools first, then trusted MCP tools. Use the HTTP API only as a fallback for outside clients without tools.

## 1. Confirm scope

- Read `AGENTS.md` and applicable nested instructions. Read current release metadata and affected source. Treat `docs/plan.md` as a plan, not proof that a feature shipped.
- Find the Kanban card. Confirm its goal, file scope, owner, checks, dependencies, and privacy boundary. Use the board as the task record. Ask before broadening scope.
- Check `docs/product-scope.md` before you add a new product area.

Done when the change and checks fit the current release and approved card.

## 2. Trace and claim files

- Trace behavior through the controller and affected clients. Read code and tests before changing a contract.
- For API work, inspect `crates/harness/src/server/routes/` and `crates/harness/src/server/openapi_schemas.json`. Do not infer endpoints from the UI or an older release.
- Check the working tree before editing. Preserve existing changes. Use the repo file-claim mechanism for shared paths.
- A Kanban card claim and a workspace file claim are separate. Read `docs/kanban-workflow.md` for card handoff and `crates/harness/src/workspace.rs` for file-claim rules.

Done when every affected source, test, contract, and generated file has a clear owner.

## 3. Keep the change bounded

- Keep policy and state enforcement in the controller. The browser is a management surface, not a security boundary.
- Use real API data. Show unavailable endpoints honestly. Render missing checks as `not_run`.
- Keep credentials out of source, fixtures, logs, and board comments. Use dummy secrets in tests. Store scratch builds and fixtures under `/arboretum`.
- Use `Controller::open_fixture` for Rust tests that need a controller. Use a scratch controller for browser tests that write data.
- Keep dependencies unchanged unless the card approves a change. For approved changes, follow `AGENTS.md`. Pin direct npm dependencies and meet the seven-day cooldown. Use `npm ci --ignore-scripts`. Check locks and run required audits.

Done when the diff contains no unrelated files, permission, dependency, or secret changes.

## 4. Refresh generated contracts and assets

- When an API route or schema changes, update its source. Follow `docs/editor-and-sdk.md`.
  - Run `cargo run -p harness --example generate_openapi`.
  - Run `cargo test -p harness --test m95_openapi`.
  - Run `npm run generate` from `clients/ts/`.
- When a role or card transition changes, refresh the route-hint fixture.
  - Run `ENTROPY_UPDATE_PANEL_FIXTURES=1 cargo test -p harness --lib -- hint`.
- When web source changes, build it. Keep the tracked `web/dist/` output in sync.

Done when generated files, fixtures, and shipped assets match the source change.

## 5. Verify the changed surface

- Add the smallest regression for changed behavior. Run it first, then the relevant suite.
- For Rust changes, run `cargo fmt --all -- --check` and focused tests. Use `TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/<scratch> cargo test --workspace` for changes across workspace components.
- For web changes, run `npm ci --ignore-scripts`, `npm test`, and `npm run build` from `web/`. Run `npm run test:browser` only with mocks or a scratch controller. See `web/test/browser/README.md`.
- Browser tests block writes by default. Use `WITH_WRITES=1 test/browser/scratch.sh` for write cases. Never aim them at a controller you keep.
- For TypeScript client changes, run `npm ci --ignore-scripts`, `npm test`, and `npm run build` from `clients/ts/`. These commands use Bun.
- Select checks for changed code. Report skipped or unavailable checks as `not_run`. Tests can refresh evidence with new IDs. Tie required evidence to the final run.

Done when each changed surface has a passing result or a blocker. Do not report a check as passed without evidence.

## 6. Hand off

- Inspect the final diff and working tree. Confirm that the candidate revision contains only approved files and generated outputs.
- Record changed paths, exact commands, results, dependencies, privacy notes, and `not_run` checks on the card. Request review. Publish or complete work only with required authority and evidence.

Done when the reviewer can reproduce each reported result from the recorded candidate.
