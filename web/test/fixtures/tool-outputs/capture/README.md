# Captured tool outputs (M7.34)

Each `../<name>.json` is one real tool call: `{file, name, arguments, output, truncated, source, captured_with, note}`. `output` and
`truncated` are the `tool_result` frame of `POST /api/chat/stream` (normally up to 4000 characters; fetch and MCP have their own limits). `source` is `captured`
for a call made through a scratch controller, or `derived from <file:line>` when the tool could not run here.

To capture again (IDs, timings and paths change on every run):

    cd /arboretum/entropy-wt/renderers && TMPDIR=/arboretum CARGO_TARGET_DIR=/arboretum/entropy-wt-renderers-target cargo build -p entropy-server
    ENTROPY_BIN=/arboretum/entropy-wt-renderers-target/debug/entropy-server web/test/fixtures/tool-outputs/capture/setup.sh
    node web/test/fixtures/tool-outputs/capture/capture.cjs            # every call in plan.cjs, in order
    node web/test/fixtures/tool-outputs/capture/capture.cjs grep read  # only these files

`setup.sh` makes the fixture checkout (a small Rust crate, a node:test file, a vitest file and a pytest file, with staged, unstaged and
untracked changes) and starts the controller and `mock-provider.cjs`. The mock is a scripted OpenAI-protocol model: it calls the tool named
in the `CALL {...}` line of the user message, then answers. It also serves local fixtures for the network tools: a SearXNG JSON search,
a page for the browser and `web_fetch` (through the project's browser allowlist), OpenAI image generation and edit, Gemini grounded search,
and a streamable-HTTP MCP server. In the edit request, the mock checks the source image and returns a different image.
For Vitest captures, set `ENTROPY_CAPTURE_VITEST_DIR` to a local Vitest project
installed from its lockfile with `npm ci --ignore-scripts`.
Tools that wait for the operator are answered through `/api/interactions` while the turn runs. To capture only the M76 outputs:

    node web/test/fixtures/tool-outputs/capture/capture.cjs provider_image_edit-ok web_fetch-ok mcp-call-image
