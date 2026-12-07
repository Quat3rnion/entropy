---
name: entropy-workflow
description: "Use when you need to plan, schedule, delegate, run, verify, review, or publish Entropy card work, standing goals, recipes, or host runbooks."
---

# Entropy workflow

Use this skill for authorized Entropy work. The card is the work record.

Prefer Entropy tools for controller work: native tools first, then trusted MCP tools. Use the HTTP API only as a fallback for outside clients without tools.

## Before you act

1. Confirm the installed controller version with its operator or install record. Use the matching source tag. `GET /api/health` does not identify the binary version.
2. Read `docs/skills-and-mcp.md` from that source tag. Its procedures and options can differ from the installed controller.
3. Read the project, card, current attempt, and recorded evidence before changing state. Use IDs from controller-loaded lists.
4. Treat the user's request and the card's accepted goal and checks as the authority boundary. Ask before writes outside that boundary or any live host, approval, or publication action.
5. Keep controller policy, project limits, and parent authority in force. Stop if the work needs broader authority.

## Read state honestly

- `not_run` means a check has no recorded result. It does not mean pass.
- `unknown` means the controller could not report state or confirm an effect. It is not zero or success.
- If an effect is `unknown`, inspect its target before any retry. Never replay an uncertain effect automatically.
- Read `GET /api/health` for controller status. With Viewer access, read `GET /api/readiness` and `GET /api/sandbox`.
- A healthy listener does not prove that the worker sandbox, provider, or project is ready.

## Work through cards

1. Inspect the card's goal, acceptance checks, dependencies, latest attempt, files, and evidence.
2. Keep task state on the card. Notes, todos, plans, and artifacts give context; map plan items to cards explicitly.
3. If project or card plan mode is on, inspect the generated plan. Wait for operator approval before workspace changes.
4. Split work only when each child has a separate deliverable. Limit each child to the required files, tools, and budget within its parent's authority.
5. Review project sandbox, network, environment, model route, and spending limits before a run. Do not loosen a limit to make a blocked action work.
6. Ready or run a card only when the user authorized that action. Creating or viewing a card does not start it.
7. A Ready card can still wait for capacity, dependencies, provider access, or sandbox readiness. Check the reported reason instead of repeating the action.
8. Review each child result before assembly. Verify the assembled candidate against the card's checks.

## Plans, goals, schedules, and recipes

- Use project knowledge plans for reviewed intent. Review the current revision, reviewer, and rationale. An edit clears its prior review.
- Use a standing goal for long-running work. Set a measurable objective, distinct success criteria, an owner from the project agent list, and an authorized cadence. Link related cards and inspect heartbeat results and next action.
- Only an operator can complete or abandon a goal. Pause, resume, edit, or run a heartbeat only with user authority.
- Before scheduling, confirm the target and cadence. A card schedule readies its card on a later tick. A schedule tool `run` records a run for the next sweep; it does not execute immediately.
- Review a recipe and its pinned sub-recipes before running it. Check its agent, tools, permissions, inputs, environment, checks, and budget. A step approval pauses the card until an operator continues it.
- Review project recipe files like build scripts. A project recipe takes precedence over a controller library recipe with the same name.

## Verify, review, and publish

1. Inspect the candidate and the revision that each check tested.
2. Report each check's actual command, result, and evidence. Run missing checks when authorized; keep absent results as `not_run`.
3. Request review with a concise summary when the card is ready. Do not mark the card complete yourself.
4. Let an authorized human review the exact candidate, evidence, and publication target. Verification and approval are separate decisions.
5. Publish only after explicit authorization and review approval. The controller applies the project's publication policy; do not change that policy as part of a card run.

## Host runbooks

1. Use `docs/recipes.md` from the matching source tag. Confirm the host and allowed controller-library or bundled runbook.
2. Confirm the pinned SSH host fingerprint through a trusted channel. Never read, copy, or send the SSH key.
3. Start a read-only dry run. Review its plan, target fingerprint, and age before approval.
4. An operator must approve that exact result and select **Apply changes**. Approval alone does not apply changes.
5. Check the recorded health result and redacted card evidence. Repeat the dry run if its result is too old or the fingerprint changed.
6. For a failed apply, prepare rollback and review the recorded change before an operator confirms it.
7. If apply or rollback is `unknown`, stop. Inspect the host manually; this controller cannot reconcile an unknown SSH effect.

A permitted General agent can start a typed read-only dry run. It cannot read SSH keys, approve, apply, or roll back.

## Source references

`docs/kanban-workflow.md`, `docs/product-scope.md`, `docs/memory.md`, `docs/schedules.md`, `docs/recipes.md`, `docs/git-and-gitlab.md`, and `docs/api-reference.md`.
