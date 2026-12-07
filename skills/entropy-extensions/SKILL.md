---
name: entropy-extensions
description: "Use when writing Entropy skills, integrating MCP servers, or building Lua, Rust, or TypeScript plugins and their SDKs."
---

# Entropy extension development

Use this workflow for extension work. Read current source and release metadata first. Shipped features can differ from `docs/plan.md` and upstream material.

For controller work, prefer Entropy tools: native tools first, then trusted MCP tools. Use the HTTP API only as a fallback for outside clients without tools.

## 1. Select the extension type

Read `docs/skills-and-mcp.md` first. Keep skills, MCP servers, and plugins separate.

- A skill is a `SKILL.md` document. It contains guidance, not code or permissions. Entropy imports that file alone. Keep its workflow self-contained.
- MCP is an external server. It uses stdio or Streamable HTTP. Import does not connect or call tools. Trust is explicit. Connect discovers tools but does not call them. Tools stay blocked until an operator classifies them. Agents can call only approved read-only tools.
- A plugin is controller-managed code with capabilities and receipts. Package runtimes are `rust-wasm`, `ts-wasm`, `rust-process`, and `ts-process`. Inline Lua remains supported as `lua`. Check `docs/plugin-api.md` before choosing a runtime.

Done when the target type, runtime, current release support, and test boundary are clear.

## 2. Define the change and trust boundary

- Find the Kanban card. Confirm its files, checks, owner, dependencies, and privacy boundary. Read `AGENTS.md` and applicable instructions.
- Treat `docs/plan.md` as a plan, not proof that a feature shipped.
- Check source and package metadata before naming a capability, route, runtime, lifecycle, or SDK method. Preserve existing changes.
- Use the current file-claim workflow for shared paths. Keep card ownership separate from file ownership. Coordinate on conflicts.
- Never run an unreviewed or third-party candidate. Use a disposable fixture you wrote and reviewed. Keep test state under `/arboretum`. Keep live controllers and host systems out of write tests.
- Do not auto-trust or auto-grant. Request only the capabilities the test requires. Keep credentials out of packages, logs, fixtures, and board comments.

Done when the fixture, allowed effects, and least-privilege grants are explicit.

## 3. Build against the current interface

- For a text skill, use the required `name` and `description` fields. For `skills/<name>/SKILL.md`, match `name` to the lower-kebab directory. Use only required frontmatter. Use a double-quoted, one-line YAML `description`. Entropy loads at most 6,000 characters of skill guidance.
- Read `docs/plugin-api.md` and `sdk/plugin-wit/entropy.wit` for plugin interfaces.
- Use Rust examples `crates/plugin-sdk-rust/examples/plugin-demo.rs` and `crates/plugin-sdk-rust/examples/plugin-demo-process.rs`.
- Use TypeScript examples `sdk/plugin-ts/example/wasm.ts`, `sdk/plugin-ts/example/process.ts`, and `sdk/plugin-ts/example/demo.ts`.
- Keep requested capabilities separate from approved grants. An operator must review each new package or reinstall revision and grant access. Process mode needs separate, higher-trust approval.
- Treat plugin reinstall as a new revision, not a hot swap or rollback. Prior approval does not carry forward. Disable stops new calls but keeps the snapshot and configuration. Verify lifecycle behavior in current code before describing it.
- Verify receipts after a fixture invocation. Receipts record bounded outcomes. They do not prove external side effects were correct.

Done when the implementation matches the selected runtime, SDK, revision, and grants.

## 4. Test without crossing the boundary

- Test MCP discovery with a local protocol fixture such as `crates/harness/tests/m32_registry_mcp.rs`. Confirm that connect only discovers tools. Confirm unclassified, write, offline, and local-only calls stay blocked.
- Test plugins with the disposable controller and `crates/harness/tests/m96_plugins.rs`. Use `crates/harness/tests/m31_plugins.rs` for Lua hooks. Check ignored tests for required toolchains.
- Test Skills Hub changes with `crates/harness/tests/m99_user_model_skills.rs`. It covers reviewed installs, updates, and proposals, but not rollback.
- `crates/harness/tests/m6_skills.rs` covers legacy card-procedure rollback, not Hub rollback. Do not promise Hub rollback without a matching test.
- Test panel or management changes with mocked routes or the browser scratch harness.
- A plugin event test runs real hooks and granted effects. Use only a disposable controller and reviewed fixture.
- If a TypeScript plugin build needs its locked toolchain, run `npm ci --ignore-scripts` in `sdk/plugin-ts/`. Do not add dependencies unless the card approves them. Follow `AGENTS.md` for pins, cooldown checks, and audits.

Done when each changed runtime path has a test result, and no live or untrusted code ran.

## 5. Review and hand off

- Inspect the diff for scope, unrequested grants, secrets, and stale runtime claims. Check the candidate against the installed release.
- Record changed files, test commands, results, receipt evidence, dependencies, privacy notes, and `not_run` checks on the card. Request review. Publish or complete work only with authority and full evidence.

Done when the reviewer can reproduce the result without access to production data or credentials.
