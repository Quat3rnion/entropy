# Entropy Plugin API

Entropy plugins replace the old metadata-only extension catalog. A plugin is a
versioned manifest plus a Lua module. The controller owns every capability; the
Lua module can only call the SDK functions that were granted at enable time.

This design takes the registration shape from Hermes (`register(ctx)`), the
typed hook/event model from Pi, and the explicit context APIs and plugin storage
from OpenCode V2. It does not copy their trust model: all three run plugin code
with host process authority, while Entropy plugins run in a Lua sandbox whose
functions are granted by the controller.

## Manifest

```json
{
  "id": "release-watch",
  "name": "Release watch",
  "version": "1.0.0",
  "description": "Observes releases and records a note",
  "capabilities": ["hooks:observe", "storage", "tools"],
  "scope": "project",
  "project_id": "demo"
}
```

Capabilities are grants, not declarations. An operator approves them at install
or enable time; the controller refuses to expose an SDK domain that was not
granted. `hooks:control` is required for hooks that may block or rewrite a tool
call or model request.

## Entrypoint

The Lua source is stored with the plugin. On load the controller calls an
optional global `setup(entropy)` function. A plugin with no `setup` is allowed
if it only declares metadata.

```lua
function setup(entropy)
  entropy.on("session_start", function(event)
    entropy.log("info", "session " .. event.session_id)
  end)

  entropy.tool({
    name = "release_note",
    description = "Record a release note",
    input_schema = { type = "object", properties = { text = { type = "string" } } },
    execute = function(args)
      entropy.storage.set("last", args.text)
      return { content = "stored" }
    end
  })
end
```

## SDK domains

- `entropy.on(event, handler)` - observer hook. Return value is ignored.
- `entropy.before(event, handler)` - control hook; requires `hooks:control`.
  Return `{ block = true, reason = "..." }` to refuse, or a table of changed
  fields to modify the event.
- `entropy.tool(spec)` - register a model-callable tool; requires `tools`.
- `entropy.command(spec)` - register an operator command; requires `commands`.
- `entropy.storage.get/set/remove` - plugin-scoped durable values; requires
  `storage`.
- `entropy.log(level, message)` - structured plugin log, always available.
- `entropy.config` - read-only plugin options.
- `entropy.meta` - read-only id, name, version and scope.

## Events

Observer events: `session_start`, `session_end`, `agent_start`, `agent_end`,
`turn_start`, `turn_end`, `message`, `tool_call`, `tool_result`, `model_request`,
`model_response`.

Control hooks: `tool_call`, `model_request`, `permission_evaluate`.

Every event carries stable fields plus additive fields. Handlers receive one
table and must tolerate unknown extra keys. Observer hooks are fail-open: a Lua
error is logged and the agent loop continues. Control hook errors are recorded
and treated as "no change" unless the operator configured fail-closed policy.

## Ordering and isolation

Plugins run in registration order, global before project. Registrations are
scoped to the plugin and removed on unload. Lua state is per plugin. There is no
filesystem, process, network or OS library in the sandbox; those effects happen
only through controller-owned SDK functions.

## Storage and receipts

Plugin storage is keyed by `(plugin_id, scope, key)`. Hook outcomes, tool
registrations and errors are recorded as receipts so the web UI can show what a
plugin did without executing plugin code in the browser.
