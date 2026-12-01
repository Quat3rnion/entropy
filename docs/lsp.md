# Language servers

The controller runs language servers so agents see real warnings and errors
while editing source. Servers are started per project directory, driven over
stdio JSON-RPC with Content-Length framing, and diagnostics are collected
from `textDocument/publishDiagnostics`.

## States

| State | Meaning |
| --- | --- |
| `installed` | The server resolved on the controller host and can start. |
| `missing` | No binary found; the row shows the install command. |
| `disabled` | An operator disabled the language; it never starts. |

`pending` in a tool result means the wait expired before diagnostics arrived —
the server may still be indexing, or a prerequisite is missing. A tool result
never claims "clean" just because nothing arrived.

## Registry

| Language | Server | Install (controller host) | Prerequisite |
| --- | --- | --- | --- |
| rust | rust-analyzer | `rustup component add rust-analyzer` | Rust toolchain for the project |
| typescript / javascript | typescript-language-server | `npm i -g typescript-language-server typescript` | Node.js; project TypeScript |
| python | pyright-langserver | `npm i -g pyright` | The project's Python environment |
| go | gopls | `go install golang.org/x/tools/gopls@latest` | Go toolchain and modules |
| c / cpp | clangd | `apt install clangd` (or platform LLVM) | compile_commands.json |
| shell | bash-language-server | `npm i -g bash-language-server` | ShellCheck on PATH |
| lua | lua-language-server | LuaLS release or package manager | — |
| html / css / json | vscode-*-language-server | `npm i -g vscode-langservers-extracted` | Node.js |
| yaml | yaml-language-server | `npm i -g yaml-language-server` | Node.js |

Installs happen on the controller host. The controller never runs install
commands implicitly.

## Overrides

`PUT /api/lsp/:language {command, enabled}` sets a per-language override. The
command is the program name (resolved on PATH) or an absolute path; sending an
empty string clears the override. Disabling a language stops the server from
starting and reports it as `disabled`.

## Agent use

- `diagnostics {path, text?}` — LSP diagnostics for one file.
- `diagnostics {}` — `cargo check` for the workspace (Rust fallback).

Diagnostics are truncated at 100 rows with an explicit notice.

## API

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/lsp` | Registry rows with state, resolved path, hints, overrides. |
| PUT | `/api/lsp/:language` | Set the command override and enabled flag. |
