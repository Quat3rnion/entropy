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

Checks require `managed_shell` and run only after the recipe's steps. A check
has the same workspace rules and host grants as the recipe's agent. In a
Managed workspace, a check that reads a file which the agent cannot read fails.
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

## Host runbooks

In Control Center, Access, turn on sign-in. The controller keeps sign-in on
while a host is enrolled. An operator can add a host on the **Hosts** page.
Install a dedicated SSH key file in `ssh-keys/` in the controller state
directory. The directory must have mode 0700, and the key file must have mode
0600 and be owned by the controller account. Do not put the key in a project,
an agent secret, or a transcript. The page lists file names, not key contents.
The controller refuses unconfined worker commands while this directory
contains keys.

On the Hosts page, select the key and the runbooks that may run on the host.
Use the `vm` tag for a VM guest and optionally select its hypervisor from the
same project. Scan the host's Ed25519 key and compare its fingerprint through
a trusted channel. Confirm only an exact match. Entropy pins the key and will
not replace it on a later scan.

Only controller-library and bundled recipes can operate on hosts. A project
recipe cannot add or replace host authority. The bundled recipes are
`apt-upgrade` and `compose-update`. To adapt a sample, create a library recipe
with a new name, then allow it when you add the host. The file uses the
usual `name`, `version`, and `description` fields, `agent = "orchestrator"`,
an empty `prompt`, and these typed sections:

| Section | APT example | Compose example |
| --- | --- | --- |
| `[runbook.dry_run]` | `type = "apt_upgrade"` | `type = "compose_update"` plus `directory` and `service` |
| `[runbook.apply]` | `type = "apt_upgrade"` | `type = "compose_recreate"` |
| `[[runbook.health]]` | `type = "systemd"`, `unit = "ssh.service"` | `type = "container"`, `container = "compose-web-1"` |
| `[runbook.rollback]` | `type = "apt_restore"` | `type = "compose_restore"` |

APT simulates an upgrade using existing package indexes. It does not refresh
indexes on a dry run. It upgrades only the exact planned package versions.
The host account needs `sudo -n` for installation. Rollback only works if
the old versions are still available from APT. Compose needs Docker Compose,
Buildx, a single existing container for the selected service, a registry
image, and a health check in the service. The dry run reads the registry
manifest digest without pulling the image. Apply pulls only the selected
service, checks the digest, and recreates it if it changed. Compose rollback
uses the previous local image, so keep that image until you accept the run.

Start a dry run to create a recipe card with the plan and target fingerprint.
Approve the exact result, then select **Apply changes**. Approval alone never
starts a change. If the result is older than the host's age limit, or the
target fingerprint changed, start a new dry run. Apply then checks health.
A package upgrade or package restore can run for 60 minutes. A Compose pull,
recreate or restore can run for 30 minutes. After that, the run is `unknown`.
A failure can offer the recorded rollback. Select **Prepare rollback**,
review the recorded change, then select **Confirm rollback**.

The controller records bounded, redacted SSH output in the card's recipe
evidence. If an apply or rollback loses its outcome, the card is blocked as
`unknown`. The controller does not replay it. Treat the host as needing
manual inspection: this version has no in-panel reconciliation for an
unknown SSH effect or replacement for a pinned host key.

Health probes can run on an interval or a UTC daily schedule (API).
HTTP checks the response status, does not follow redirects, and uses the
registered host address. TCP tests a connection. Systemd and container
probes run fixed SSH commands. The Hosts page shows the last results;
the controller sends a notification when a probe first fails or fails
again after recovery.

Agents with permission to use `runbook` can list their project's trusted
hosts, start a typed read-only dry run, and read a run's plan and state.
They cannot pass SSH commands or flags, read SSH keys, approve, apply, or
roll back. SSH output stays on the card and is not sent to the model.
Only General can use this tool. Specialists cannot use it to run controller
network commands. Probe schedules are stored under General but run in the
controller, with no agent profile context.
