# Editor and client SDKs

`entropy-cli acp` connects an editor to a running Entropy controller. The
controller runs the model and tools, keeps the conversation, and checks roles
and tool permissions. The CLI uses standard input and standard output for
ACP. It sends diagnostics to standard error.

## Configure Zed

Install `entropy-cli` on the machine that runs Zed. Start the controller and
configure a provider and an `orchestrator` model route. Enroll the project.
If sign-in is on, use a session token with the Operator role or higher. A token
ends after 30 days without use; then sign in again.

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
  call `next().await` until `Done` or `Error`. `harness_notice` events arrive
  as `ChatEvent::Other` and do not end the stream.
- TypeScript: in `clients/ts`, run `npm ci --ignore-scripts`, `npm run build`,
  and `npm test`. The build and tests use Bun. Use `Client` from `@entropy/controller-client`. The `json`
  method takes a method and an OpenAPI path template. `chat` returns an async
  iterable of typed events. Set `token` for bearer authentication or use
  browser-managed cookies on the controller's origin.

A disconnect before a terminal chat event is an error, not a completed turn.
To stop a controller turn, send Stop; dropping the stream does not stop it.

## Use the terminal or desktop panel

Run `entropy-cli tui` and press `?` for the keyboard guide. Set `ENTROPY_URL`
to the panel address. If sign-in is on, set `ENTROPY_TOKEN` to a bearer token
or `ENTROPY_SESSION_COOKIE` to the value of `entropy_session`. The controller
checks the role. Viewers can read the board and session transcripts. Operators
can send chat messages, guide a live turn, and respond to requests.

### Set the terminal display

Workshop Powerline is the default. Use `--skin field-console` for plain
segments, thin rules, and a compact footer. To save preferences, set these
keys in `~/.config/entropy/tui.toml` (or `$XDG_CONFIG_HOME/entropy/tui.toml`):

```toml
skin = "workshop-powerline"
theme = "night"
glyphs = "auto"
motion = true
```

Use `--theme` with `night`, `day`, `firehouse`, or `firehouse-day`. Use
`--glyphs nerd` only if the terminal uses a Nerd Font. Auto uses Unicode
unless the terminal or locale indicates ASCII. `--glyphs ascii` also
escapes non-ASCII text. Flags override the file. Use `motion = false` or
`--no-motion` for a static activity label. The panel detects true colour and
256 colours. Use `--ansi16` to limit it to 16 colours. `--no-color` or a
non-empty `NO_COLOR` uses the terminal's default colours. The mouse wheel
scrolls chat or moves the current selection.

Use Left and Right to reach columns when the board shows fewer columns.
Press `t` to show or hide thinking. An approval shows the tool and target,
with a short change preview for edits. In the Inbox, press `a` to approve
once or `d` to deny. Press `A` to allow the matched resources for this project
only when the approval shows that option.

### Use the desktop panel

On Linux, build the desktop shell with
`cargo build -p entropy-desktop --features native`. It needs GTK 3, WebKitGTK
4.1 (WebKit 2.40 or later), and AppIndicator. Start `entropy-desktop
--controller https://entropy.example` to save the address. Use the address of
the panel, not an API-only server. Sign in in the desktop window. The shell
uses the panel cookie to read notifications and shows the unread count in its
tray menu. Its cookie store is private to the current user and separate for
each remote controller origin. If the controller is not reachable, the shell
tries again with a delay of up to one minute. The shell opens external links
in the system browser instead of navigating the panel to another origin.

### AppImage and Flatpak

Run the AppImage as an executable, or use `--appimage-extract-and-run` on a
host without FUSE. On first start, choose **Use this computer** or enter a
controller URL. Local mode starts a bundled controller on an OS-assigned
IPv4 loopback port. Complete the one-time owner setup in the panel. It
stores state under `$XDG_DATA_HOME/software.lumina.entropy/controller`
(normally `~/.local/share/software.lumina.entropy/controller`) and stops
the controller when you close the window or select **Quit**. Remote
AppImage mode hides the window on close; select **Quit** to exit. To
change modes later, start with `--local` or `--controller URL`.
Use local mode on a trusted workstation. Other local users can reach
the loopback port while you complete the first owner setup.

The AppImage uses the host's Bubblewrap. If Bubblewrap cannot start, the
panel shows a warning and worker commands that request a sandbox fail.
Use a remote controller if you cannot enable host user namespaces.
To build the AppImage, install Tauri CLI 2.13 and the Linux desktop build
dependencies above. Set `ENTROPY_TAURI_CLI` to the CLI's `tauri.js` script
and run `bash scripts/release-appimage.sh OUTPUT_DIRECTORY`.

To install the Flatpak for the current user:

```sh
flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.gnome.Platform//50
flatpak install --user ./entropy-linux-x86_64.flatpak
flatpak run software.lumina.Entropy
```

The Flatpak defaults to connecting to a remote controller. Local state stays
in the app's XDG data directory under `~/.var/app/software.lumina.Entropy/`.
The Flatpak does not request home-directory access or a host command bridge.
It cannot start a nested Bubblewrap sandbox, so local worker commands are
refused. Use a remote controller for agent runs. The notification portal
replaces the system tray. Close the window to exit.

To build it, install `org.gnome.Sdk//50`,
`org.freedesktop.Sdk.Extension.rust-stable//25.08` and
`org.freedesktop.Sdk.Extension.node24//25.08` with `flatpak install --user`.
Run `bash scripts/release-flatpak.sh OUTPUT_DIRECTORY`. It vendors Cargo
sources and prepares the npm cache before starting the offline build.

### Android

Install `entropy-android.apk` and enter the panel's HTTPS URL. The Android
client keeps the panel in a WebView without app commands. It prevents
navigation and direct resource loads outside the controller origin. Android
does not call the resource hook for the later hops of a redirect, and the hook
does not cover WebSockets or WebRTC. Use a trusted controller. Set a
same-origin Content Security Policy on the controller's reverse proxy
to restrict resource loads that bypass the app's hook. On Android 13 or later,
grant notification permission to receive new unread notices while Entropy
is open. The client does not poll in the background.

For an emulator test, use the debug APK and
`http://10.0.2.2:PORT` to reach a controller on the host. The release APK
does not allow cleartext HTTP. Build with
`bash scripts/release-android.sh OUTPUT_DIRECTORY debug`; set
`ENTROPY_TAURI_CLI` to the installed Tauri CLI's `tauri.js` script.
Use JDK 21, Android SDK platform 36, Build Tools 36.0.0, NDK 29.0.14206865,
and the Rust `aarch64-linux-android` and `x86_64-linux-android` targets.
Run `bash scripts/test-release-android.sh APK` to check the package,
permissions and signature. Set `ANDROID_SERIAL` and `ENTROPY_SERVER` to
include the smoke check with a disposable emulator and controller.

## Export trajectories

With sign-in on, use an Operator token or a higher role:

```sh
entropy-cli export trajectories --project PROJECT --from 2026-11-01 --dry-run
entropy-cli export trajectories --project PROJECT --from 2026-11-01 > trajectories.jsonl
```

Use `--profile`, `--to`, `--outcome`, `--agent`, or `--model` to narrow the
result. Both date bounds include the UTC session creation day. Each JSONL
line has the session's trajectory, model and phase evidence, the session
outcome, and verification. A card run keeps its card ID. An absent check is
`not_run`. Dry run shows counts and does not return transcript data.

The raw session transcript includes display-only `harness_notice` rows.
Their `text` contains the same JSON object as the SSE event named
`harness_notice`, including its UUID. A `compaction` notice has
`before_tokens` and `after_tokens` estimates. A `plugin` notice has the
controller's hook event name and an outcome of `blocked` or `failed`, with
no plugin details. The controller saves each recorded notice before it sends
the event. These notices do not enter model input or trajectory exports.

The controller masks known stored credentials, credential patterns, email
addresses, and paths outside the checkout. It omits marked operator-profile
context and masks stored facts and evidence by default. `--include-user-model`
disables that last filter. Redaction is best effort; review the file before
you share it or use it for training.

### Change an HTTP route

Declare each operation in the route catalogue in
`crates/harness/src/server/routes/`. Add named wire schemas to
`crates/harness/src/server/openapi_schemas.json` and refer to them in the route
entry. To refresh the document and TypeScript types, run:

```sh
cargo run -p harness --example generate_openapi
cargo test -p harness --test m95_openapi
cd clients/ts
npm ci --ignore-scripts
npm run generate
```

Keep generated documents and types out of Git. To check a role or a card
transition and generate test inputs in `target/entropy-contracts/`, run
this command from the repository root:

```sh
npm --prefix web run contracts
```
