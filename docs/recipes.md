# Recipes

A recipe is a TOML file. Put `<name>.toml` in the project checkout at
`.entropy/recipes/` or in the controller state directory at `recipes/`.
The project file takes precedence when both exist. Review repository
changes as you would changes to build scripts. The Recipes page edits the
controller library. Use Git to edit project files.

Increase the positive integer `version` when you change a file. A run pins
the SHA-256 of the original file and all resolved sub-recipes. A later file
edit cannot change an existing card.

```toml
name = "review-report"
version = 1
description = "Inspect and summarize a report."
agent = "orchestrator"
prompt = "Inspect the report named {{report}}. Give a short assessment."
tools = ["read", "managed_shell"]

[parameters.report]
type = "string"

[parameters.detail]
type = "enum"
choices = ["brief", "full"]
default = "brief"

[permissions]
managed_shell = "ask"

[[steps]]
id = "summarize"
prompt = "Give a {{detail}} summary of the assessment."
approval = true

[checks]
checkout = "test -d .git || test -f .git"

[budget]
limit_usd = 0.10
```

The agent profile must already exist. The project and agent must already
permit the listed tools. An empty `tools` list means no tools. `permissions`
can set `deny`, `ask`, or `allow` for a listed tool. The controller refuses
an explicit rule that would widen the project's policy. A rule applies to
every resource, so resource-specific restrictions can make it too wide.
Omit the rule to inherit the current decision. A sub-recipe cannot add a
tool or override a restriction from its parent. The project also controls
network access, tool approvals, and process isolation.

The parameter types are `string`, `number`, `bool`, `enum`, `host`, and
`secret`. An absent parameter needs a value unless it has a valid `default`.
`host` selects a name from `<state>/recipe-hosts/<project-id>.toml`, whose
contents are `hosts = ["example.internal"]`. `secret` selects a name from
the project's saved secrets. A template receives the name, not the secret
value. Host and secret parameters cannot have defaults. A parameter is
replaced once in a prompt. Checks are literal commands: they do not expand
parameters or model output.

The top-level prompt runs first. Each `[[steps]]` entry has a unique `id`
and exactly one of:

- `prompt = "..."` to use the current recipe's agent.
- `recipe = "other"` to call another recipe. Give its inputs in
  `parameters = { item = "{{report}}" }`. A complete `{{parameter}}`
  reference passes the original typed value.
- `parallel = [{ id = "left", recipe = "left" },
  { id = "right", recipe = "right" }]` to run branches against the same
  prior outputs. Each result is passed to the next step under its branch
  ID. Parallel branches share the checkout; use independent operations.

Steps get prior outputs as data. A sub-recipe returns its last model
output. Put `approval = true` on a sequential step or a parallel group
to stop before it. Use **Approve and run** on the card to continue.
Rejecting an approval cancels the run. An optional `planner_model` and
`editor_model` select the read-only planning and execution models. Each is
either `{ route = "route-name" }` or
`{ provider_id = "provider-id", model = "model-id" }`. The planner's draft
is added to the editor's input. Set `environment` to the exact name of a
registered environment in this project. It overrides the project default
for tools and checks. A sub-recipe without a name uses its parent's
environment. The controller refuses an unknown name without using the host.

Checks require `managed_shell` and run only after the recipe's steps.
The inspector records the exit code and output. Empty or unavailable
checks show `not_run`. The smallest recipe budget in the pinned graph
limits aggregate model spend for the card, in addition to the project
and card spending limits. The controller does not resume unknown effects
after an interruption.

Use **Run recipe** or **Create draft card** on the Recipes page. In chat,
send `/recipe review-report {"report":"report.txt","detail":"brief"}`.
To repeat the workflow, create a recipe schedule from the page. It starts
a separate card at each due time. If the recipe or a sub-recipe changes,
create a new schedule after you review the change. Create, edit, run and
schedule operations need the operator role when sign-in is enabled.
