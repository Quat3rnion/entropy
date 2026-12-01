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

API:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/agents/definitions/global` | Inheritable global definitions. |
| POST | `/api/agents/definitions/global` | Create a global definition. |
| GET | `/api/projects/:id/agents` | Effective project definitions. |
| POST | `/api/projects/:id/agents` | Create a project definition. |
| DELETE | `/api/agents/:name?scope=global\|<project>` | Remove one definition. |
| GET | `/api/agents/global` | Orchestrator singleton. |
| PUT | `/api/agents/global` | Update the singleton. |

## Model routes

A model route binds a key, usually an agent name, to a primary provider and
model with an ordered list of fallbacks. Resolution is capability-based: a
target is usable only when its provider is enabled and has a usable credential.
The first usable target wins. All-unavailable returns an error; it never
silently invents a model.

A route can be global or scoped to a project. For orchestrator chat the keys
`orchestrator` and the project id are tried in order, after any explicit
`route_key` or `provider_id` in the request.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/model-routes?project=` | List routes. |
| POST | `/api/model-routes` | Create or replace `{key, project_id, primary, fallbacks}`. |
| GET | `/api/model-routes/:key` | Read one route. |
| DELETE | `/api/model-routes/:key` | Delete one route. |

A target is `{provider_id, model}` and every provider id comes from the loaded
provider list in the UI. A route's model overrides the provider's default.

## Tool permissions

Each agent has a permission set: a `default` of `allow`, `ask` or `deny`, plus
ordered rules of `{pattern, permission}`. The most specific matching pattern
wins; exact matches beat wildcards, and longer patterns beat shorter ones.

`deny` returns an error before execution. `ask` creates an approval request and
defers the tool until an operator approves or denies it. `allow` executes
immediately. The agent's `tool_allow` list is enforced first; permissions and
approvals are enforced in the agent loop for every tool call.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/permissions/:agent` | Read the policy. |
| PUT | `/api/permissions/:agent` | Write `{default, rules}`. |
| POST | `/api/permissions/:agent/request` | Create `{tool, arguments_hash}`. |
| GET | `/api/permissions/pending?agent=` | Pending approvals. |
| POST | `/api/permissions/approvals/:id/approve` | Approve. |
| POST | `/api/permissions/approvals/:id/deny` | Deny. |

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

A skill created by an agent is a proposal. Its status is `available` and its
`trusted` flag is false. An operator must trust, install and enable it before
it becomes active. Editing config never grants trust. Supporting files are
stored in `config.files`; paths must be relative and cannot contain `..`.

MCP servers share the catalog storage but are a different concept; see
`docs/skills-and-mcp.md`. Executable plugin code belongs in the plugin API
described in `docs/plugin-api.md`.
