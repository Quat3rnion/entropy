---
name: entropy-configure
description: "Use when you need to configure Entropy agents, profiles, providers, OAuth, model routes, project enrollment or policy, spending, permissions, memory, or context options."
---

# Entropy configuration

Prefer Entropy tools for controller work: native tools first, then trusted MCP tools. Use the HTTP API only as a fallback for outside clients without tools.

## Before you change settings

1. Confirm the controller version from the operator or install record. Use the matching tag or checkout.
2. Read the current value and scope: controller, global agent, project, profile, or browser. Select IDs from loaded lists.
3. Make only authorized changes. Keep current trust, network, and spending limits unless the change specifically covers them.

## Check readiness and project state

- Read `GET /api/health`, `GET /api/readiness`, and `GET /api/sandbox`. Setup can be ready even if worker isolation is unavailable. Do not start a worker that requires isolation until its sandbox is ready.

## Agents and profiles

- The orchestrator is a singleton. Global agents are inherited; a same-name project agent overrides one project only.
- Prompts shape behavior, not permission. The controller enforces tool allowlists, tool policies, project settings, and sandbox limits.
- `General` uses existing project settings. A specialist profile selects a project agent, models, trusted skills, and stored secret references.
- Profiles can restrict authority, not widen it. Specialist worker commands require a sandbox with worker network access disabled.
- Read back each saved profile and agent. A failed read does not prove a save succeeded.

## Providers, OAuth, and model routes

1. Inspect enabled providers, credentials, protocol, endpoint, and models before editing.
2. Choose a preset or compatible endpoint. Select its protocol and supported credential: none, host environment variable name, host file path, encrypted key, or OAuth.
3. Keep secret values out of chat, prompts, logs, and project files. Use the provider form or approved private secret flow. OAuth sign-in needs the operator role; API-key changes need the admin role.
4. Run **Test** only when authorized. It sends a real authenticated model-list request. Discovered or cached `models.dev` models do not prove inference.
5. Build routes with loaded provider and model choices. Order the primary first, then fallbacks. The controller uses the first enabled target with a usable credential.
6. Check the caller's route order. Ordinary chat checks a selected route key, then `orchestrator`, then the project key. Ordinary card routing checks card ID, then agent name, then project ID. Check explicit overrides and profile or phase bindings first.
7. Read back the provider and route. Verify inference only with an authorized test; otherwise record `not_run`.

## Enroll a project and preserve its limits

1. Use **Projects** to create, enroll, or clone. Use the controller's path picker for an existing checkout.
2. On a Linux controller, ask before confirming Git initialization for a plain folder. This does not stage, commit, add a remote, or push.
3. Verify the enrolled directory and repository state on the controller, not the client.
4. Preserve sandbox mode (`required`, `best_effort`, `off`), network (`none`, `host`), browser allowlist, `offline`, and `local_only`.
5. Keep offline and local-only restrictions. Tool egress and model routing are separate. Never broaden policy to fix an unavailable tool or route.
6. Bubblewrap is the default. Docker environments run setup per revision and use the image for card runs and checks. Review setup, network, and secret grants before selecting or rebuilding one.
7. Workstation overlays use curated system paths, separate from project worktrees. Do not add a live host mount.

## Permissions, caps, and usage

- Read the agent policy and order. `last_match` uses the last matching rule; legacy policies use exact-name and prefix priority.
- Check the exact tool and resource. Profiles can restrict policy, not widen it. Never add broad rules to clear a denial.
- Approve only the reviewed call and required scope. A one-time approval is narrower than a saved rule.
- A blank provider cap removes the limit. At the cap, chat can report `Model busy` and scheduled prompts wait. Check the current run path before assuming which work a cap covers.
- Read Usage or Stats after authorized work. Unknown costs are not zero; unpriced requests are not free.

## Optional memory and context

- Keep defaults unless requested: `classic` memory, `compaction` context, and turn meter off.
- `General` uses project memory. Specialist profiles can use separate memory.
- Event-log mode needs `ENTROPY_EVENT_LOG=1`. Check `event_log` in `/api/health` first. Recording covers new events for all profiles; its agent tools are read-only and scoped.
- `self_managed` context changes what the model keeps in its working context. The turn meter reports measured values when available; unknown is not zero.

## Verify the result

1. Read the saved setting again from the controller.
2. Check `/api/readiness` and `/api/health` again. With Viewer access, also check `/api/sandbox` and the project summary.
3. Report only confirmed results. Mark missing state unknown; do not claim a setting works without an observable result.

## Source references

`docs/agents-and-models.md`, `docs/providers.md`, `docs/settings.md`, `docs/memory.md`, `docs/api-reference.md`, `docs/install.md`, and `docs/skills-and-mcp.md`.
