# Entropy Plugin API

Entropy plugins are Lua modules with a versioned manifest. The controller owns
every capability: a plugin receives only the SDK functions that an operator
granted at enable time. Plugins are distinct from the older extension catalog,
which still stores skill and MCP metadata.

The registration shape follows Hermes (`setup(context)`), the typed hook and
event model follows Pi, and the plugin storage follows OpenCode V2. Those
systems run plugin code with host process authority; Entropy runs Lua in a
sandbox and enforces grants in Rust.

## Manifest

```json
{
  "id": "release-watch",
  "name": "Release watch",
  "version": "1.0.0",
  "description": "Records notes during agent sessions",
  "capabilities": ["hooks:observe", "storage", "tools"],
  "scope": { "type": "project", "id": "demo" }
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | Stable identifier, also the storage namespace. |
| `name` | yes | Display name. |
| `version` | yes | Free-form version string. |
| `description` | no | Short purpose. |
| `capabilities` | no | Requested grants. Replaced by the operator's explicit grant list. |
| `scope` | no | `{"type":"global"}` or `{"type":"project","id":"..."}`. Defaults to global. |

Capabilities are grants, not declarations. The accepted values are
`hooks:observe`, `hooks:control`, `storage`, `tools`, `commands` and
`http:fetch`. Unknown values are refused. `hooks:control` is required for
hooks that block or rewrite a tool call, model request or permission decision.
`http:fetch` allows the plugin to make bounded HTTP GET requests through the
SDK; without it the `entropy.http` function is not present.

## Settings schema

A manifest declares `settings`: typed fields the web UI renders as a config
form, so plugin configuration never needs hand-edited files.

| Field | Meaning |
| --- | --- |
| `key` | Config key written to the plugin's config JSON. |
| `label` | Display label. |
| `kind` | `text`, `number`, `boolean`, `secret` or `select`. |
| `default` | Initial value. |
| `description` | Help text shown under the field. |
| `choices` | For `select`: the allowed values. |
| `required` | Validation refuses saves that leave this empty. |

```json
{"key": "provider", "label": "Search provider", "kind": "select",
 "default": "searxng", "choices": ["searxng", "brave", "tavily"],
 "required": true}
```

Saving config through `PUT /api/plugins/:id/config` validates every field
against this schema. Setting a field to `null` clears it; clearing a required
field is refused. A `secret` field's value is never returned: the API and UI
see `[configured]` while a value is stored, and the UI form leaves the field
blank on load and only sends a value when the operator types one.

## Install, trust and enable

A new plugin is stored as `proposed`: untrusted, disabled, and with no SDK
access. An operator grants capabilities explicitly:

```sh
curl -X POST /api/plugins \
  -d '{"manifest":{...},"source":"...","config":{}}'
curl -X POST /api/plugins/release-watch/enable \
  -d '{"trusted":true,"capabilities":["hooks:observe","storage"]}'
```

Enabling with `trusted: false` or an empty grant list keeps the plugin proposed.
Disabling keeps the stored source and configuration but stops execution until
re-enabled. Deleting a plugin removes its storage and receipts.

## Entrypoint

The Lua source is stored with the plugin. On each event the controller creates
a fresh Lua state, removes host-facing globals, exposes the granted SDK, loads
the source and calls an optional global `setup(entropy)` function.

```lua
function setup(entropy)
  entropy.on({
    event = "session_start",
    handler = function(event)
      entropy.log({ message = "session " .. event.session_id })
    end
  })
end
```

There is no in-memory state between events. Use `entropy.storage` for durable
state. No plugin keeps hidden state in a long-lived Lua VM.

## SDK reference

All SDK members are inside the global `entropy` table. Members that were not
granted are not present.

### `entropy.on(spec)`

Register an observer hook. `spec` is a table with `event` (string) and
`handler` (function). The handler receives one event table. Its return value is
ignored. Requires `hooks:observe`.

### `entropy.before(spec)`

Register a control hook with the same shape. The handler may return a table.
`{ block = true, reason = "..." }` blocks the operation. Any other returned
fields are available to the controller for event-specific modification.
Requires `hooks:control`.

### `entropy.register(spec)`

Register a tool or command. `spec` has `kind` (`tool` or `command`), `name`,
`description` and `input_schema` (a table). Requires `tools` or `commands`.
Registrations are reported in the hook outcome and recorded as receipts. The
controller owns execution; a Lua registration is a proposal until the
controller exposes it.

### `entropy.storage`

A table of three functions, each taking a table with `key`:

- `entropy.storage.get({key="last"})` returns the stored JSON value or nil.
- `entropy.storage.set({key="last", value="done"})` writes a value.
- `entropy.storage.remove({key="last"})` deletes a key.

Requires `storage`. Values are scoped to `(plugin id, plugin scope, key)`.
Writes are staged during the invocation and persisted afterwards, so a Lua
error cannot leave half-applied state.

### `entropy.http({url, headers, timeout})`

Make one bounded HTTP GET request. Requires the `http:fetch` capability. The
URL must start with `http://` or `https://`, at most 16 headers, timeout 1-30
seconds. Returns `{status, body}` with the body capped at 256 KB. There is no
POST, no raw sockets and no filesystem access; a plugin that needs more than
this should not be a plugin.

### `entropy.json.decode(text)` / `entropy.json.encode(table)`

Parse JSON text into a Lua table and serialise a table back. Always available;
parsing is data work with no authority.

### `entropy.args`

The argument table passed by the controller when it executes a plugin tool
function. Read-only.

### `entropy.log({message="..."})`

Append a structured log line to the hook outcome and receipt. Always available.

### `entropy.config`

A read-only table of the plugin's stored configuration.

### `entropy.meta`

A read-only table with `id`, `name` and `version`.

## Events

Observer events: `session_start`, `session_end`, `agent_start`, `agent_end`,
`turn_start`, `turn_end`, `message`, `tool_call`, `tool_result`,
`model_request`, `model_response`.

Control events: `tool_call`, `model_request`, `permission_evaluate`.

Every event is a JSON object with an `event` field plus stable additive fields.
Handlers must tolerate extra keys. Common fields are `session_id`, `agent`,
`project_id`, `card_id`, `tool`, `arguments`, `output`, `text` and `model`,
depending on the event. The controller supplies the source of truth; plugins
observe it.

Observer hooks are fail-open: a Lua error is recorded and the agent loop
continues. A control hook that errors is treated as "no change". A control hook
that returns `block = true` stops the operation and reports the reason.

## Ordering and isolation

Plugins are evaluated in stored order, sorted by manifest JSON. Each invocation
gets a fresh Lua 5.5 state. The globals `io`, `os`, `package`, `debug`,
`require`, `dofile`, `loadfile` and `load` are removed before source executes.
Plugins cannot open files, start processes, load modules or reach the network
except through controller-owned SDK functions.

Lua errors, log lines and handled counts are returned in the hook outcome and
recorded in `plugin_receipts`. The web UI reads receipts; it never executes
plugin code.

## Complete example

```lua
function setup(entropy)
  entropy.on({
    event = "tool_result",
    handler = function(event)
      if event.tool == "managed_shell" then
        entropy.storage.set({
          key = "last_shell",
          value = { output = event.output, tool = event.tool }
        })
      end
    end
  })

  entropy.before({
    event = "tool_call",
    handler = function(event)
      if event.tool == "managed_shell" and entropy.config.require_approval then
        return { block = true, reason = "shell needs approval" }
      end
    end
  })

  entropy.register({
    kind = "command",
    name = "last-shell",
    description = "Show the last shell output recorded by this plugin",
    input_schema = { type = "object", properties = {} }
  })
end
```

## Controller-executed plugin tools

A plugin registers a tool with `entropy.register`, and the controller executes
a plain global Lua function for each call. The bundled web-search plugin
exposes `entropy_search(args)`: the controller passes `{query, count, options,
resolved_key}` as `entropy.args`-style arguments, where `resolved_key` is the
provider API key resolved from the declared environment variable. Lua never
reads the environment itself; secrets arrive as data and are never stored.
The function returns `{provider, results, answer}` and the controller renders
it with the same citation and untrusted-data contract as built-in tools.

Trust gates execution: `call_function` refuses a plugin that is not trusted
and enabled, so capability grants control network access, not just intent.

## Controller API

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/plugins` | List plugin records. |
| POST | `/api/plugins` | Install or replace manifest, source and config. |
| POST | `/api/plugins/:id/enable` | Grant trust and capabilities. |
| POST | `/api/plugins/:id/disable` | Stop execution without deleting. |
| PUT | `/api/plugins/:id/config` | Update configuration. |
| DELETE | `/api/plugins/:id` | Remove plugin, storage and receipts. |
| GET | `/api/plugins/:id/receipts?limit=` | Receipts for one plugin. |
| GET | `/api/plugins/receipts?limit=` | All receipts. |
| POST | `/api/plugins/emit` | Dispatch one event: `{event, data}`. |

`POST /api/plugins/emit` rejects unknown event names with HTTP 400. It is the
safe way to exercise a plugin without waiting for the lifecycle event.

## Plugins, skills and MCP servers

Plugins are one of three separate concepts. Skills are SKILL.md knowledge
documents and MCP servers are external tool servers; both are stored in the
extension catalog behind `/api/extensions`, but they are managed on their own
pages and described in `docs/skills-and-mcp.md`. Executable plugin code belongs
here, in `plugins.db`, with explicit capability grants and receipts. A plugin
cannot grant trust to a skill or MCP server.
