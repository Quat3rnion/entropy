# Editor and client SDKs

`entropy-cli acp` connects an editor to a running Entropy controller. The
controller runs the model and tools, keeps the conversation, and checks roles
and tool permissions. The CLI uses standard input and standard output for
ACP. It sends diagnostics to standard error.

## Configure Zed

Install `entropy-cli` on the machine that runs Zed. Start the controller and
configure a provider and an `orchestrator` model route. Enroll the project.
If sign-in is on, use a session token with the Operator role or higher.

Add a [custom external agent](https://zed.dev/docs/ai/external-agents#custom-agents)
to your Zed settings:

```json
{
  "agent_servers": {
    "Entropy": {
      "type": "custom",
      "command": "/absolute/path/to/entropy-cli",
      "args": ["acp"],
      "env": {
        "ENTROPY_URL": "https://entropy.example",
        "ENTROPY_ACP_PROJECT": "project-id-from-the-controller"
      }
    }
  }
}
```

Set `ENTROPY_TOKEN` in the environment that starts Zed. Do not put a token in a
shared Zed settings file or repository. You can also pass `acp --config
/absolute/path/to/private.json`. The JSON keys are `url`, `token`, `project`,
`profile`, and `provider`. Restrict access to this file. Environment variables
take precedence: `ENTROPY_URL`, `ENTROPY_TOKEN`, `ENTROPY_ACP_PROJECT`,
`ENTROPY_ACP_PROFILE`, and `ENTROPY_ACP_PROVIDER`. The default URL is
`http://127.0.0.1:8080`. Leave `project` unset to match the editor folder to an
enrolled checkout with the same absolute path. If the controller has a different
checkout path, set `project` explicitly. The default profile is General.

Open the Agent Panel, select Entropy, and start a new conversation. ACP
supports new sessions and text prompts. The editor shows answer chunks,
thinking, plans, tool status, and one-time permission decisions. Stop cancels
the active controller turn. Use the controller's interaction inbox for
questions, rendered pages, and secrets. This adapter does not load old ACP
sessions or accept editor-supplied MCP servers.

`read` and `attributed_edit` use the controller checkout. `editor_read` and
`editor_write` are separate tools for editor buffers. They appear only if the
editor advertises the matching capability and the controller policy permits
them. They use paths relative to the editor's working folder. The controller
checks its tool policy first; the editor still controls local file access.
Text read from an editor buffer, including unsaved changes, can go to the
controller and its configured model. Use tool permission rules to restrict
these tools by name or relative path.

Protocol references: [ACP v1 overview](https://agentclientprotocol.com/protocol/v1/overview),
[prompt turns and cancellation](https://agentclientprotocol.com/protocol/v1/prompt-turn),
[tool permissions](https://agentclientprotocol.com/protocol/v1/tool-calls),
and [file operations](https://agentclientprotocol.com/protocol/v1/file-system).
The adapter uses the `agent-client-protocol` Rust SDK.

## Use the controller API

The controller serves an OpenAPI 3.1 document at `/api/openapi.json`. Use a
bearer session token or the `entropy_session` cookie if sign-in is on. Use HTTPS
for remote access. The document covers all router operations; main resources
have concrete wire schemas, while other operations use generic JSON.

- Rust: use the `entropy-client` workspace crate. Construct a `Client` with
  `Auth::Bearer`, `Auth::SessionCookie`, or `Auth::None`. Use `projects`, `cards`,
  `sessions`, and `new_session` for typed data. `chat` returns a `ChatStream`;
  call `next().await` until `Done` or `Error`.
- TypeScript: in `clients/ts`, run `bun install`, `bun run build`, and
  `bun test`. Use `Client` from `@entropy/controller-client`. The `json`
  method takes a method and an OpenAPI path template. `chat` returns an async
  iterable of typed events. Set `token` for bearer authentication or use
  browser-managed cookies on the controller's origin.

A disconnect before a terminal chat event is an error, not a completed turn.
To stop a controller turn, send Stop; dropping the stream does not stop it.

### Change an HTTP route

The router check reads the Rust match arms. It fails if the OpenAPI route list
differs from the controller router. Keep route declarations in those matches.
To refresh the document and TypeScript types, run:

```sh
ENTROPY_UPDATE_OPENAPI=1 cargo test -p harness --test m95_openapi
cd clients/ts
bun run generate
```

Define new typed wire schemas in `crates/harness/tests/m95_openapi_schemas.json`
and bind them to their operations in `m95_openapi.rs`. Update both generated
files when you change a route or its schema.
