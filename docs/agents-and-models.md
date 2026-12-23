# Agents, models, permissions and skills

## Agent definitions

An agent definition has a `name`, `soul_md`, `system_prompt`, `model`,
`tool_allow` and `scope`. Scopes are `global`, `project:<id>` and the legacy
`user` scope. The orchestrator is a separate singleton, not an inheritable
definition.

`upsert` keeps replacement semantics inside one scope. `upsert_global` refuses
duplicates and populates the inheritance list. `list_for_project` returns
effective global definitions with project overrides kept in their position,
plus project-only agents sorted by name. A project definition with the same
name as a global one is an override and is marked as such in the UI.

In Control Center, open **Agents** to add a global or project agent. Sign in
as an Operator, Admin, or Owner to use either create action. Choose a name
that is not already in use. Deleting a definition does not free its name
while standing work still refers to it. A global agent is available to every
project.
A project agent is available only in the selected project. The create
actions do not replace existing definitions or change the orchestrator.

An edit in the panel names the definition that you opened. If another person
changed it, the controller refuses the save. Your text stays, and you choose
what to keep. For the API field `before_revision`, see the
[API reference](api-reference.md).

An external (ACP) agent gets only the environment variables that its record
names in `env_names`. Entropy masks their values in transcripts and streams.
It does not mask a value shorter than 8 characters or the path of an existing
folder.

API:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/agents/definitions/global` | Inheritable global definitions. |
| POST | `/api/agents/definitions/global` | Create a global definition. |
| POST | `/api/agents/definitions/global/create` | Create a new global agent as Operator or higher. Does not replace a definition. |
| PATCH | `/api/agents/definitions` | Edit an existing global agent in place as a signed-in Admin or Owner. |
| GET | `/api/projects/:id/agents` | Effective project definitions. |
| POST | `/api/projects/:id/agents` | Save a project definition. |
| POST | `/api/projects/:id/agents/create` | Create a new agent in this project as Operator or higher. Does not replace a definition. |
| PATCH | `/api/projects/:id/agents` | Edit an existing agent in this project as a signed-in Operator or higher. |
| DELETE | `/api/agents/:name?scope=global\|<project>` | Remove one definition. |
| GET | `/api/agents/global` | Orchestrator singleton. `is_default` is true when its definition matches the built-in default. |
| PUT | `/api/agents/global` | Update the singleton. |
| POST | `/api/agents/global/reset` | Remove the saved singleton override and return the built-in definition. Requires the administrator role when sign-in is enabled. |

## Model routes

A model route binds a key, usually an agent name, to a primary provider and
model with an ordered list of fallbacks. Resolution is capability-based: a
target is usable only when its provider is enabled and has a usable credential.
The first usable target wins. All-unavailable returns an error; it never
silently invents a model.

A route can be global or scoped to a project. For orchestrator chat the keys
`orchestrator` and the project id are tried in order, after any explicit
`route_key` or `provider_id` in the request.

During chat and card runs, the current target can retry a transient error
twice. It waits for `Retry-After` when the delay is at most 30 seconds.
After the retries, or if the delay is longer, the run tries the next usable
target in the same route. It skips targets without a free provider slot and
keeps the new target for the rest of the run. A permanent error or a stream
that stops after content is received ends the run without replaying the turn.
Recorded sessions show the switch, and the usage report counts requests
under the model that received them.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/model-routes?project=` | List routes. |
| POST | `/api/model-routes` | Create or replace `{key, project_id, primary, fallbacks}`. |
| GET | `/api/model-routes/:key` | Read one route. |
| DELETE | `/api/model-routes/:key` | Delete one route. |

A target is `{provider_id, model}` and every provider id comes from the loaded
provider list in the UI. A route's model overrides the provider's default.

## Tool permissions

Each agent has a permission set with a `default` of `allow`, `ask` or `deny`,
an `order` and a list of `rules`. With `order: "last_match"`, the last matching
rule wins. The default applies when no rule matches. For example:

```json
{
  "default": "ask",
  "order": "last_match",
  "rules": [
    {"tool": "attributed_edit", "path": "src/**", "permission": "allow"},
    {"tool": "attributed_edit", "path": "src/private/**", "permission": "deny"},
    {"tool": "managed_shell", "command": "git push*", "permission": "deny"},
    {"tool": "mcp", "server": "docs", "name": "lookup_*", "permission": "allow"}
  ]
}
```

`*` matches zero or more characters, including `/`. `?` matches one character.
The match covers the full value. A rule with no resource fields matches the
tool alone. Old sets of `{pattern, permission}` rules load as `legacy`: exact
names beat prefixes, longer prefixes win, and the first rule wins a tie.

The controller resolves file paths relative to the project, follows symlinks
for matching, and rejects `..` and paths outside the project. Each shell
command part is checked separately. Any denial blocks the call. Shell rules
match command text, not all behavior of the program it runs. When a command
rule applies, the controller rejects unsupported syntax such as shell
substitution or control statements. Prefer a narrow allowlist. A Browser host
rule applies to the URL passed to Open. It does not
check redirect targets or later navigation; those follow the project's
browser allowlist. A `web_search` host rule matches the configured search
provider, not sites mentioned in queries or search results. `web_fetch` and
subagent target matching have no live dispatcher in this version.

`deny` blocks execution. `ask` makes the tool wait for the operator. A one-time
approval permits one matching call. Session and project approvals save exact
tool and resource matches when the request has a recognized resource and scope.
A project approval adds an Allow rule to the agent's policy for that project.
Remove or reorder the rule in Tool permissions. These decisions do not replace
the agent's `tool_allow` list or the project's sandbox rules.

Built-in plan roles are not stored agents. They run under the permission rules
of `worker`, and show as `worker` in traces, usage and approval requests. An
Ask waits 45 seconds on the Permissions page, then counts as a denial. An extra
plan role runs under the rules of its own agent.

When board tools are permitted, create, update, comment, link, and ordinary
moves follow the profile's tool permissions. In the default Allow policy,
`board_ready_card`, `board_archive_card`, and `board_move_card` with
`status: "canceled"` require approval unless a matching rule explicitly
allows them. An ordered rule can match cancellation with
`{"tool":"board_move_card","name":"canceled","permission":"ask"}`.
An explicit denial or a stricter inherited policy still applies.
Plan mode limits board writes to proposals. See
[Agent board tools](kanban-workflow.md#agent-board-tools).

To let a project agent propose an agent change within its project, add an
ordered rule. Set `"tool":"agent_edit"`, `"project"` to the current project
ID, `"agent"` to the target name, and `"permission":"allow"`. Use a separate
rule for `agent_delete`. The grant allows a proposal, not the change.
Inherited restrictions still apply.

An ordinary `agent_edit` changes the definition. To propose a policy change,
use `agent_edit` with a `permissions` property and no definition fields. Send
the complete policy. The property uses the same `{default, rules, order?}`
shape as `PUT /api/permissions/:agent`. This replaces the policy for the agent
name; it does not merge rules. The policy is not project-specific. It also
applies to any definition with the same name in another project or global
scope.

The pending preview identifies `policy_scope: "agent_name"`. It shows the
exact `before_revision`, `before: {saved, policy}`, and `after: {saved, policy}`
values.

Policy proposals cannot change built-in names or names shared by legacy
definitions. Use **Control Center > Agents** settings to change those policies.

An approved policy proposal changes only the policy. It does not change the
agent definition. If the definition or policy changed after the preview, the
proposal is stale. The controller writes no policy and leaves the definition
unchanged. The agent must request a new approval.

`provider_models_list` is a read-only tool and can be permitted in plan mode.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/permissions/:agent` | Read the name-keyed policy. |
| PUT | `/api/permissions/:agent` | Write `{default, order, rules}`. Requires Admin or Owner when sign-in is enabled. Old payloads still work. |
| POST | `/api/permissions/:agent/request` | Create `{tool, arguments_hash}`. |
| GET | `/api/permissions/pending?agent=` | Pending approvals. Signed-in Operators and higher can read exact proposal previews. |
| POST | `/api/permissions/approvals/:id/approve` | Decide. `remember` accepts `once`, `session` or `project`; an empty body means `once`. Exact proposals need `reviewed_hash` equal to the pending row's `arguments_hash`. |
| POST | `/api/permissions/approvals/:id/deny` | Deny. |

A `resource_run` command that the controller cannot analyse asks each time.
You can approve it only once. A remembered approval for such a command does not
match.

For an ordinary `agent_edit` definition proposal or `agent_delete` proposal,
a signed-in Operator or higher can approve the exact preview once. A policy
proposal needs one signed-in Admin or Owner approval. Operators can read or
decline policy proposals.

`agent_message` binds the sender and project to the caller. It cannot read or
advance a different worker's inbox. A question can name another worker in the
same project. A feature channel must belong to the caller's card.

To send a file, call `agent_message` with
`{"tool":{"tool":"send","recipient":"reviewer","body":"Build log","files":["results.log"]}}`.
Use `recipients` for more than one agent. Use `operator` to address the
operator. The message API lists these files. The Files panel shows the
files for its card or session.
The paths must resolve within your worktree or home. Use `~/` for a path in
your home. Call `read` or `unread` to receive files. The tool lists the paths
under `~/inbox/<message-id>/`. The inbox is read-only in a confined
workstation. To edit a file, copy it out of the inbox first. A read does not
advance the inbox cursor. Use `process` with `delivery: "ack"` to advance it.

## Language servers

Agents get real compiler and language-server diagnostics through the
`diagnostics` tool: with a `path` it starts the language server for that
file's language, opens the document and returns published diagnostics with
line, column, severity and message. Without a path it runs `cargo check` for
whole-workspace Rust checks.

The controller manages servers per language with a declarative registry
(rust-analyzer, typescript-language-server, pyright, gopls, clangd,
bash-language-server, LuaLS, vscode-langservers-extracted,
yaml-language-server). An operator can override the binary path or disable a
language in Control Center; the controller never installs servers implicitly.
A missing server is reported with its install command and declared
prerequisite (rust-analyzer needs a toolchain, clangd needs
compile_commands.json, Shell needs ShellCheck), and diagnostics states are
honest: `ok`, `pending` (with the reason), or unavailable. See `docs/lsp.md`.

## Skills

A skill is a read-on-demand knowledge document, not executable plugin code. It
is stored as an extension record of kind `skill`. Its `config.instructions`
must contain a SKILL.md document with YAML frontmatter that includes `name` and
`description`. Optional frontmatter includes `version`, `platforms` and
`metadata.hermes`. Recommended body sections are When to Use, Procedure,
Pitfalls and Verification.

Agent tools:

- `skill_manage` with `action` `create`, `patch`, `delete`, `write_file` or
  `remove_file`, plus `name`, optional `scope`, `content`, `old_string`,
  `new_string`, `file_path` and `file_content`.
- `skills_list` returns names, scope, status and trust.
- `skill_view` returns instructions and files for one skill.

`skill_manage` changes only skills of the current project. It can also create a
proposal with user scope. A change to an approved skill removes its approval. It
cannot delete an approved skill. See
[Skills, MCP servers and plugins](skills-and-mcp.md#skills).

A skill created by an agent is a proposal. Its status is `available` and its
`trusted` flag is false. An operator must trust, install and enable it before
it becomes active. Editing config never grants trust. Supporting files are
stored in `config.files`; paths must be relative and cannot contain `..`.

MCP servers share the catalog storage but are a different concept; see
`docs/skills-and-mcp.md`. Executable plugin code belongs in the plugin API
described in `docs/plugin-api.md`.
