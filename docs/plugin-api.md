# Entropy Plugin API

Entropy plugins have a versioned manifest. The controller owns each SDK
capability. An administrator grants these capabilities when they enable the
plugin. Plugins do not use the skills and MCP catalog.

The registration shape follows Hermes (`setup(context)`), the typed hook and
event model follows Pi, and the plugin storage follows OpenCode V2. Those
systems run plugin code with host process authority. Entropy runs packaged
plugins in WebAssembly by default, with a separate, higher-trust mode for
plugins that need native code. Inline Lua plugins remain supported.

## Package a plugin

Put `manifest.json` at the root of a local directory or Git repository. Use
relative paths for `entry` and panel files. The controller copies the entry,
or builds the TypeScript entry, when you install the package. Later edits to
the source directory do not change the installed plugin.

| Runtime | Entry | Requirements |
| --- | --- | --- |
| `rust-wasm` (default) | Rust Wasm component | Build on a development machine with `wasm32-wasip2`. |
| `ts-wasm` | JS or TS module | Install Bun, Linux bwrap and the locked jco CLI on the controller. |
| `rust-process` | Native executable for the controller host | Build on a development machine; Linux bwrap on the controller. |
| `ts-process` | JS or TS module | Bun, Node and Linux bwrap on the controller. |
| `lua` | UTF-8 Lua script | No external tools. |

For a Rust component, use `entropy-plugin-sdk` in `crates/plugin-sdk-rust`.
See the `plugin-demo` example. Compile it with:

```sh
rustup target add wasm32-wasip2
cargo build -p entropy-plugin-sdk --example plugin-demo --target wasm32-wasip2
```

Copy `target/wasm32-wasip2/debug/examples/plugin_demo.wasm` into the package
and set `entry` to that file. A minimal manifest for this example is
`{"id":"rust-demo","name":"Rust demo","version":"1","entry":"plugin_demo.wasm","capabilities":["hooks:observe","storage","tools"]}`.
The component exports `setup` and `handle`.
In `setup`, register numeric callback IDs with `sdk::on`, `sdk::before` and
`sdk::register`. In `handle`, dispatch by ID. Use the Rust `json` or `Value`
helpers to read and write JSON. Call `granted` before registering optional
handlers. `config`, `meta`, `log` and JSON conversion do not need a grant.
The shared ABI is in `sdk/plugin-wit/entropy.wit`.

The TypeScript example is a complete package in `sdk/plugin-ts`; set the local
install path to that directory. A TS Wasm entry exports the `setup` and
`handle` functions from `definePlugin`. They use the same WIT interface as
Rust. Bun compiles and bundles the source inside bwrap before enable. The
controller then calls its provisioned jco CLI to build a StarlingMonkey
component with `--disable all`. Run `npm ci --ignore-scripts` in
`sdk/plugin-ts` to install the locked CLI. Set `ENTROPY_PLUGIN_JCO` to the
absolute path of `node_modules/.bin/jco` if it is not `/usr/bin/jco`. The controller does not
install package dependencies or use `npx`. Put all package dependencies in
the package directory before install. Bun and jco do not run on hook or tool
calls.

### Separate process

Use `servePlugin` from `sdk/plugin-ts/process.ts` or `process::serve` from
`entropy-plugin-sdk` (example `plugin-demo-process`). A process runs for one
invocation. bwrap mounts the immutable entry read-only, standard system
libraries, a private `/dev`, and a small temporary filesystem. There is no
host network, home, checkout, or inherited environment. SDK HTTP uses the
controller, not a socket in the guest. The controller refuses to start a
process if bwrap is unavailable and does not fall back to an unconfined run.
Bundle JavaScript dependencies at install. For a Rust executable, link
dependencies statically or use libraries from the controller's standard
system directories. The package directory is not mounted at runtime.

The wire format is newline-delimited JSON-RPC 2.0 on stdin/stdout. The
controller sends `setup` with `capabilities`, followed by `handle` with
`handler` and `input` for each selected callback. During either request, the
guest can send `on`, `before`, `register`, `storage.get`, `storage.set`,
`storage.remove`, `http`, `config`, `meta`, or `log` requests to the
controller. The controller matches numeric IDs and replies with a `result`
or an `error`. `register` takes `kind`, `name`, `description`, `schema` and
`handler`. `on` and `before` take `event` and `handler`. Use SDK logs; do not
write anything other than RPC frames to stdout. The controller closes stdin
after the invocation and requires a successful exit before it saves staged
writes.

A malformed input frame is reported as a bounded JSON-RPC error and never
invokes a callback: `malformed RPC frame` (code -32700) covers invalid JSON
and invalid UTF-8; `invalid RPC version`, `invalid RPC id` and `RPC frame
exceeds size limit` use code -32600. The reply names the frame's own id when
the frame still identifies one, and both SDKs resume at the next frame
boundary. An invalid envelope that reaches dispatch — `duplicate setup`,
`invalid setup parameters`, `invalid handler` or `unknown plugin RPC
operation` — is answered once with the frame's id and skipped. A frame cut
off by end of input ends the run with a non-zero exit; a fatal framing loss
nested inside an SDK call poisons the stream, so a callback that swallows the
error cannot resume mid-frame. A failed request is never replayed.

## Manifest

```json
{
  "id": "release-watch",
  "name": "Release watch",
  "version": "1.0.0",
  "description": "Records notes during agent sessions",
  "runtime": "rust-wasm",
  "entry": "release-watch.wasm",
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
| `runtime` | no | Package runtime. Defaults to `rust-wasm`. Inline source is always Lua. |
| `entry` | packages | Entry file, relative to the package root. |
| `capabilities` | no | Requested grants. The installed record has separate requested and approved grants. |
| `scope` | no | `{"type":"global"}` or `{"type":"project","id":"..."}`. Defaults to global. |
| `panels` | no | Panel declarations for JS/TS only; requires `ui:panels`. |

Capabilities are grants, not declarations. The accepted values are
`hooks:observe`, `hooks:control`, `storage`, `tools`, `commands` and
`http:fetch` and `ui:panels`. Unknown values are refused. `hooks:control` is
required for hooks that block a tool call, model request or permission decision.
`http:fetch` allows the plugin to make bounded HTTP GET requests through the
SDK; without it the `entropy.http` function is not present.

## Settings schema

A manifest can declare `settings`: typed fields for the plugin's configuration.
The controller includes these fields in `manifest.settings` in `GET /api/plugins`.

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

The `plugin_settings` agent tool accepts an optional `plugin_id`. Omit it to
list installed plugins in scope. The tool returns global and current-project
plugins only. It returns each field's `key`, `kind`, `choices`, and `required`
flag, and diagnostics for the stored configuration. It does not return
configuration values or defaults. The handler cannot save settings, grant
capabilities, or run plugin code directly. The usual authorized tool-call
hooks still apply.

Use the Admin-only `PUT /api/plugins/:id/config` to save changes. For a plugin
that declares settings, the controller checks the resulting configuration
against the schema. You cannot add or change undeclared keys. Omit an existing
undeclared key to keep its value, or set it to `null` to remove it. If you
resubmit an equivalent value, the controller keeps the stored representation.
For example, `1` can stand for `1.0`. To keep a large integer that your editor
cannot represent exactly, omit the key. The tool reports undeclared keys even
if the controller lets you keep them.
Plugins without settings keep their existing configuration behavior.
Successful GET and PUT responses include non-secret config values, including
legacy undeclared values. A field declared as `secret` is masked; leave
`[configured]` in place to keep its stored value.

On a schema error, the API returns HTTP 400 with `error` and a `diagnostics`
array. The `plugin_settings` tool uses the same diagnostic format. Each
diagnostic has a `code`: `unknown_setting`, `required`, `wrong_type`,
`invalid_choice`, `unknown_kind`, or `invalid_config`. A field diagnostic also
has a `key`. Diagnostics do not include the rejected values.

## Install, trust and enable

A new plugin or update stays `proposed`: untrusted, disabled, and with no
SDK access. In **Control Center → Plugins**, install from an absolute path
on the controller host or from a validated Git URL. Git accepts HTTPS
without credentials or SSH; it runs as an argument vector, does not run
checkout hooks or submodule commands, and does not prompt for a password.
Review the runtime and requested grants, then grant only what the plugin
needs. The install and enable routes require the admin role when sign-in is
on.

```sh
curl -X POST /api/plugins/install -d '{"path":"/packages/release-watch"}'
curl -X POST /api/plugins/release-watch/enable \
  -d '{"revision":"<revision from install>","trusted":true,"capabilities":["hooks:observe","storage"]}'
```

Set `allow_process: true` only if you approve the higher-trust process mode.
If you reinstall, even without a version bump, the new revision must be
approved again. The controller rejects approvals for a previous revision
and grants that the current package did not request. This includes widened
grants on update. Disabling keeps the snapshot and configuration but stops
new invocations. Deleting a plugin removes its storage and receipts.

## UI extensions

A JS/TS manifest may request `ui:panels` and declare HTML views and cards:

```json
{"id":"last-session","kind":"view","title":"Last session","path":"panel.html"}
```

Open the panel from the plugin's **UI extensions** list. Panels have an opaque
origin and cannot read the board or its cookies. The content policy blocks
fetches, remote subresources, forms and nested frames. A script can still
navigate its own frame. `window.entropyPanel.call(method, params)` uses a
private `postMessage` channel. The controller checks the current revision,
panel ID, admin role, and grant on each request.

Available methods: `meta`, `config` (only declared, non-secret settings),
`log`, and `storage.get`, `storage.set`, `storage.remove` with a `storage`
grant. No tool, hook, HTTP, or administrative calls are available to a
panel. Grant UI access only to packages you trust with the data these calls
return. See `sdk/plugin-ts/example/panel.html`.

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
`{ block = true, reason = "..." }` blocks the operation. Returning other
fields does not change the operation or widen an approval.
Requires `hooks:control`.

### `entropy.register(spec)`

Register a tool or command. `spec` has `kind` (`tool` or `command`), `name`,
`description` and `input_schema` (a table). Requires `tools` or `commands`.
Packaged tools are exposed under a plugin-specific name. `GET /api/tools`
lists the name and the input schema. A project-scoped tool is listed for
that project only. Model calls follow the existing allowlists, plan mode,
and CallPolicy approval and denial rules. The `/api/plugins/:id/call`
route is an admin SDK diagnostic, not a model dispatch route. A packaged Lua
registration calls a global function with the registered name. Inline Lua
registrations remain proposals.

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
seconds, limited further by the invocation time budget. Returns
`{status, body}` with the body capped at 256 KiB. The controller resolves and
pins public destinations; it refuses non-public addresses and does not
follow redirects or proxy settings. Project network restrictions still
apply. The built-in web search Lua source alone can use the administrator's
configured private SearXNG address. Other plugins cannot inherit that
exception, even with the same plugin ID.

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

Plugins run in stored order, sorted by manifest JSON. Lua gets a fresh state
with a memory and instruction limit. The controller removes `io`, `os`,
`package`, `debug`, `require`, `dofile`, `loadfile`, `load`, `print` and `warn`.
A Wasm invocation gets its own Wasmtime store, with 64 MiB of guest memory,
fuel, and a three-second epoch deadline. The WASI p2 adapter gets no
filesystem, sockets, inherited environment, or inherited stdio, and WASI
sleep is unavailable. A native process invocation has a three-second wall
clock limit and OS resource limits. A trap or failed process affects only
its invocation. Use SDK storage for durable state.

Errors, log lines and handled counts are returned in the hook outcome.
The controller records a bounded summary in `plugin_receipts`. The web
UI does not run controller guests. It runs only approved panel HTML in
isolated frames.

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

A packaged plugin registers a tool in `setup`. The controller runs the
registered callback after it applies tool policy. The bundled legacy Lua
web-search plugin exposes a global function `entropy_search(args)`: the
controller passes `{query, count, options,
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
| POST | `/api/plugins/install` | Propose a package from `path` or `git_url`. |
| POST | `/api/plugins` | Propose inline Lua source and config. |
| POST | `/api/plugins/:id/enable` | Grant trust and capabilities. |
| POST | `/api/plugins/:id/disable` | Stop execution without deleting. |
| PUT | `/api/plugins/:id/config` | Update configuration. |
| DELETE | `/api/plugins/:id` | Remove plugin, storage and receipts. |
| GET | `/api/plugins/:id/receipts?limit=` | Receipts for one plugin. |
| GET | `/api/plugins/receipts?limit=` | All receipts. |
| POST | `/api/plugins/emit` | Dispatch one event: `{event, data, control?}`. |
| POST | `/api/plugins/:id/call` | Call a registered tool or command for diagnostics. |
| POST | `/api/plugins/:id/ui` | Call a granted panel method for `{revision, panel, method, params}`. |

`POST /api/plugins/emit` rejects unknown event names with HTTP 400. For
events with both hook kinds, pass `"control":false` to exercise observers.
The route runs real hooks, including any effects their grants permit.
If `data.project_id` names a project, the tool call policy disables plugin
HTTP when the project is offline or local-only. Without a project ID, the
plugin's own grants determine whether the hook can use HTTP.

## Plugins, skills and MCP servers

Plugins are one of three separate concepts. Skills are SKILL.md knowledge
documents and MCP servers are external tool servers; both are stored in the
extension catalog behind `/api/extensions`, but they are managed on their own
pages and described in `docs/skills-and-mcp.md`. Executable plugin code belongs
here, in `plugins.db`, with explicit capability grants and receipts. A plugin
cannot grant trust to a skill or MCP server.
