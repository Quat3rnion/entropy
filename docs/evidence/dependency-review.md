# Dependency reduction review

Snapshot: `main` at `3c2d31dd1f2e2e1c468252744c9214399411b60b`, 2026-12-05 UTC. Scope: dependencies declared by the six Rust workspace crates and the three JS packages. No change to dependency declarations, and no build or test.

## What the numbers mean

- Rust counts use the locked Linux x86-64 `cargo tree -e normal` for each binary, separately. Desktop uses `--features native`, as the desktop binary has no default feature set that builds it. `surrealdb` is off. A package is one Cargo name/version/source identity. Totals include workspace crates and proc macros reachable through normal edges. They are not counts of libraries linked into the final executable.
- **Cut** means the number of identities, including the direct package if applicable, for which **every** path from the root crosses the named declaration. Counts use the actual tree, not the size of the dependency's subtree. A zero can mean the package has another route or that the declaration is outside the graph. Counts are fixed-graph estimates: removing a declaration may also change unified features or require a replacement. Do not add cuts together; measure groups as a group.
- Commands: `cargo metadata --locked --format-version 1` (also with `--all-features` for optional package manifests); `cargo tree --locked -p <binary> -e normal [--features native]`; the same tree with `-i <crate>` (use `name@version` if ambiguous), `--duplicates`, and `--no-dedupe --prefix depth --format '{p}'`. For the calculation, keep the edge labels on each expanded path, intersect them over all occurrences of each identity, then tally the surviving labels. Cross-check against reachability after deleting the declaration edge. The supplemental build count uses `-e normal,build`. Cargo 1.99.1 and npm 12.2.3; `TMPDIR=/arboretum`, `CARGO_TARGET_DIR=/arboretum/entropy-depreview-target`.
- JS counts are lock entries reachable by dependency, optional dependency, or resolved peer, with Node's nearest-package lookup. They include optional entries for other platforms and count install locations separately from registry identities when they differ. “Production” means roots in `dependencies`; it is **not** a bundle census. The Svelte runtime is in the web bundle even though its declaration is a dev dependency. See the JS section for the two missing npm locks on `main`.

## Release graphs

| Binary | Normal identities | Third-party only | Distinct names | Normal plus build identities |
|---|---:|---:|---:|---:|
| Server | 310 | 308 | 299 | 331 |
| CLI | 371 | 368 | 360 | 391 |
| Desktop (native) | 460 | 457 | 443 | 491 |

The normal-graph union is **506** identities; **308** occur in all three. The server graph for `aarch64-linux-android` is **301**; its direct HTTP client uses native TLS there, not the Linux reqwest rustls configuration. This does not count the separate Android app shell. A standalone Linux `entropy-client` has **96**, the host Rust plugin SDK **6**, its `wasm32-wasip2` graph **34**, and standalone Linux harness with `surrealdb` **548**. The plain desktop library without `native` has **43** normal-plus-build identities.

### Multiple versions

| Graph | Different majors |
|---|---|
| All three | `bitflags` 1.3.2 / 2.13.2; `nom` 7.1.3 / 8.0.0; `syn` 2.0.119 / 3.0.10 |
| Desktop only | `indexmap` 1.9.3 / 2.14.2; `zbus` and `zbus_macros` 5.19.0 / 6.6.0 |

Additional incompatible pre-1.0 pairs in all three: `base64` 0.22.1 / 0.23.1, `block-buffer` 0.10.4 / 0.12.1, `cpufeatures` 0.2.17 / 0.3.1, `crypto-common` 0.1.7 / 0.2.2, `digest` 0.10.7 / 0.11.3, `hashbrown` 0.16.1 / 0.17.2, `heck` 0.4.1 / 0.5.0, and `sha2` 0.10.9 / 0.11.2. Desktop also has `hashbrown` 0.12.3, `getrandom` 0.3.4 / 0.4.3 and `miniz_oxide` 0.8.9 / 0.9.1. `cargo tree --duplicates` also prints some **same-version** host/target or different-feature copies; these are not different version identities.

Reverse edges identify useful consolidation points: `imap`/`imap-proto` use `nom` 7, `lettre` uses `nom` 8, and `imap` plus `charset` use `base64` 0.22. Cranelift uses `sha2` 0.10. `syn` 2 survives through several macros (including `openssl-macros`, `ouroboros_macro`, and `phf_macros`); do not force an incompatible version. The desktop notification plugin pulls `zbus` 5 directly and `zbus` 6 via `notify-rust`. Removing the harness's unused `syn` dev declaration will not remove a release version.

## Rust declarations

`S/C/D` = marginal cut in server/CLI/desktop release graphs. `B` = own build script; `b` = relevant build script below this edge; `P` = relevant proc macro in the subtree; `N` = native or vendored code; `FFI` = bindings to native libraries/kernel without bundled C in the direct package. A dash in Build means no direct build script/proc macro/native code or notable subtree item, not a guarantee that every shared descendant is pure Rust. Call sites are relative to the path printed above each table. Work estimates in lines are for changed code, before tests.

### `harness` (`crates/harness/`)

| Declaration | Use and call sites | S/C/D | Build | Option |
|---|---|---:|---|---|
| `aes-gcm` | Encrypts secrets with AES-256-GCM: `src/secret_store.rs:45,135` | 10/10/10 | b; Rust crypto with CPU intrinsics | Keep. Do not replace cryptography with local code. |
| `argon2` | Password PHC hash and verification: `src/auth.rs:105,144` | 5/5/5 | b; no vendored C | Keep. Preserve existing PHC hashes. |
| `base64` | Attachment encoding, PKCE URL-safe encoding, streaming transfer decode: `src/chat_attachments.rs:74`, `src/provider_oauth/grant.rs:7`, `src/server/transfers.rs:5` | 0/0/0 | — | Keep; let the mail stack determine whether the older branch can go. |
| `chrono` | Typed UTC board records, SQLite RFC3339 strings, OAuth epoch: `src/board.rs:105`, `src/checkpoints.rs:260`, `src/provider_oauth/grant.rs:524` | 0/0/0 | b via `num-traits`; platform clock | Replace with `time` plus a wire adapter or evaluate `jiff`. Use `SystemTime` for epoch-only code. Not a narrow rewrite: 80 `src` files match `DateTime` or `Utc`. See compatibility notes below. |
| `futures-executor` | Bridges synchronous multipart reads; also waits for a SurrealDB task: `src/server/transfers.rs:262,363`, `src/storage/surreal.rs:77` | 1/1/0 | — | Use the existing Tokio runtime where the bridge is needed, or drop the transfer caller with multipart. Estimate 20–50 lines after checking blocking/deadlock behavior. |
| `futures-util` | Adapts upload chunks and selects pricing shutdown: `src/server/transfers.rs:242`, `src/pricing.rs:384` | 0/0/0 | P if enabled through other edges | Keep for now; `tokio::select!` can replace the pricing use in 10–25 lines, but this removes no identity and can add a macro feature. |
| `glob` | Validates and matches instruction path components: `src/instructions.rs:216,255,274` | 1/1/0 | — | Keep. `globset` is a larger candidate; a narrow matcher (~60–120 lines) would need explicit grammar parity. |
| `httpdate` | Parses `Retry-After` dates: `src/chat_tools.rs:153` | 0/0/0 | — | Keep. Both HTTP and mail stacks pull it; no standard HTTP-date parser. |
| `imap` | Reads mail over a TLS stream: `src/messaging/gateway/adapters/email.rs:13,107,113` | 13/12/13 | P via `ouroboros` | Make email optional if not required by default. If retained, measure `async-imap` with the existing runtime; not known to be smaller once TLS and adapters are included. Do not implement IMAP by hand. |
| `lettre` | Builds and sends SMTP messages and validates addresses: `src/messaging/gateway/adapters/email.rs:83,221`, `src/messaging/gateway.rs:172` | 4/4/4 | b/P/N via native TLS | Keep when email is enabled; use its rustls feature for Linux if trust and SMTP mode parity pass. |
| `libc` (Linux/Android) | Parent-death signals, memfd and process-group signals: `src/environments/docker.rs:38`, `src/sandbox.rs:976`, `src/plugin_package.rs:379` | 0/0/0 | B, FFI | Keep until `rustix` or `std` covers a specific syscall safely; migrate individual wrappers, not the release graph. |
| `lsp-types` | Wire types for diagnostics, URI, open/change: `src/lsp.rs:529,573,668` | 4/4/3 | P via Serde/serde_repr | Replace with local Serde wire types (~60–120 lines), using existing `url` for file URI handling. Keep framing, escaping, severities and version behavior. |
| `mailparse` | MIME, attachment filtering and sender extraction: `src/messaging/gateway/adapters/email.rs:187,201,215` | 2/2/2 | — | Keep with email; `mail-parser` is an alternative to measure, not an assumed reduction. Do not parse untrusted MIME with local ad hoc code. |
| `mlua` | Lua plugin runtime and Serde bridge: `src/plugin_api.rs:9,963,1194` | 8/8/6 | b/P/N: `mlua-sys` builds vendored Lua 5.5; `lua-src` and `luajit-src` are in the graph, not two active VMs | Keep for Lua plugins or make Lua opt-in. System Lua removes vendoring, not the native dependency; changes release reproducibility. |
| `multer` | Bounded inbound file/JSON parts: `src/server/transfers.rs:241,253,261` | 2/2/2 | B | Keep parser unless product accepts dropping multipart in favor of the existing JSON lane. Do not substitute a boundary-splitting parser; keep limits and streaming. |
| `native-tls` | Creates the TLS stream for IMAP: `src/messaging/gateway/adapters/email.rs:13,109` | 0/0/0 | B/b/P/N: Linux system OpenSSL via `openssl-sys` | Use `rustls::StreamOwned` for IMAP alongside changes to SMTP and WebSocket; otherwise this is not a stack reduction. |
| `percent-encoding` | Decodes panel asset paths: `src/server/panel.rs:37` | 0/0/0 | — | Keep; trivial-looking, but untrusted path decoding is not a useful 0-cut rewrite. |
| `regex-lite` | Grep/HTML helper patterns, export redaction, event-memory tokens: `src/tools.rs:2016`, `src/server/trajectories.rs:240`, `src/event_memory.rs:519` | 1/1/1 | — | Keep. Already a low-dependency parser; do not rewrite redaction patterns just to drop one crate. |
| `reqwest` (all platforms; different TLS features) | OAuth, MCP and outbound multipart: `src/provider_oauth/grant.rs:62`, `src/mcp_runtime.rs:163`, `src/provider_capabilities.rs:369` | 30/0/0 | b/P/N: rustls/AWS-LC C and assembly on Linux; OpenSSL on Android | Keep for current blocking + async, streaming, proxy and multipart behavior. Measure scope-specific features first. `ureq` is a blocking candidate only, not a drop-in. Android cut is 22. |
| `rusqlite` | State and registry database access: `src/store.rs:9`, `src/registry_index.rs:244` | 5/5/5 | b/N: bundled SQLite via `libsqlite3-sys` | Keep. Review which hooks/limits/serialize features are necessary; a system SQLite variant trades vendoring for a system contract. |
| `rustix` (Linux/Android) | Directory-relative paths and `openat2` checks: `src/checkpoints.rs:6`, `src/workstation.rs:329`, `src/plugin_package.rs:409` | 0/0/0 | B, kernel ABI | Keep. Do not replace secure descriptor-relative open with path joins. |
| `scraper` | Parses HTML, selects page sections and walks the tree: `src/web_fetch.rs:359,373,383` | 22/20/2 | b/P via `html5ever`, `selectors` and PHF | Prototype `html5ever` with a small tree adapter and structural matching (~150–250 lines), then remeasure. Native desktop already has related HTML crates. |
| `serde` | MCP, provider and agent data types: `src/mcp_runtime.rs:10`, `src/provider_config.rs:11`, `src/agents.rs:4` | 0/0/0 | B/b/P (`serde_derive`) | Keep. |
| `serde_json` | Persists checkpoints and decodes provider responses: `src/checkpoints.rs:269,311`, `src/provider_capabilities.rs:166` | 0/0/0 | B/b | Keep. |
| `sha2` | Stable identifiers and PKCE SHA-256: `src/types.rs:21`, `src/provider_oauth/grant.rs:11`, `src/effect.rs:4` | 1/1/0 | Rust with CPU intrinsics | Keep. Cranelift's older digest stack is not fixed by removing this declaration. |
| `shlex` | SSH argv quoting and command splitting: `src/hosts/ssh.rs:241`, `src/formatters.rs:93`, `src/custom_commands.rs:134` | 1/1/1 | — | Keep; quoting is a trust boundary. |
| `surrealdb` (optional, non-Android) | Optional storage transaction and dynamic engine: `src/storage/surreal.rs:14–17` | 0/0/0 | B/b/P; optional storage and TLS stack | Keep opt-in. Its cut in `harness --features surrealdb` is 236, not a default release saving. |
| `thiserror` | No `thiserror` token found in harness Rust source, examples or tests; declaration only: `Cargo.toml:15` | 0/0/0 | B/P (`thiserror-impl`) | Remove unused declaration (1 line). Other dependencies retain the crate. Verify all features before merging. |
| `tiny_http` | Inbound request adapter, binding and replies: `src/server.rs:12,4789,4935` | 0/3/3 | No TLS backend enabled | Keep pending a server-stack decision. Do not hand-write HTTP parsing. |
| `tokio` | Bounded async work, pricing cancellation and subagent wakeups: `src/chat_tools.rs:198`, `src/pricing.rs:379`, `src/subagents.rs:77` | 0/0/0 | P for unified `macros`; OS I/O | Keep shared runtime. Reassess enabled features, not the direct package count. |
| `toml` | Formatter configuration, recipe loading and storage config: `src/formatters.rs:127`, `src/recipes.rs:297`, `src/storage.rs:369` | 6/0/0 | Rust parser/SerDe | Keep if TOML files remain a product interface; switching to JSON would require a migration, not a parser swap. |
| `tree-sitter` | Repo-map parser, language queries and progress checks: `src/repo_map.rs:16,644,658` | 2/2/2 | B/N: bundled C runtime | Keep if semantic repo maps are default. Make repo maps a feature or selectively gate grammars. |
| `tree-sitter-go` | Go parser and tags: `src/repo_map.rs:612–613` | 1/1/1 | B/N: generated C | Gate by enabled language. Keep fallback capability explicit. |
| `tree-sitter-javascript` | JS grammar and tags also used by TS: `src/repo_map.rs:561,592` | 1/1/1 | B/N: generated C and scanner | Keep with TS, or gate both; TS has a direct dependency on the JS query data in Entropy. |
| `tree-sitter-python` | Python grammar and tags: `src/repo_map.rs:607–608` | 1/1/1 | B/N: generated C and scanner | Gate by enabled language. |
| `tree-sitter-rust` | Rust grammar and tags: `src/repo_map.rs:587–588` | 1/1/1 | B/N: generated C and scanner | Keep in Rust-oriented distributions; gate only if fallback meets requirements. |
| `tree-sitter-typescript` | TS and TSX grammars: `src/repo_map.rs:597–603` | 1/1/1 | B/N: generated C and scanners | Gate TS and TSX together; this is one package. |
| `tungstenite` | WebSocket messaging and control frames: `src/messaging/gateway/adapters/socket.rs:63,73,129` | 2/2/2 | b/P/N via native TLS | Keep protocol library; try its `rustls-tls-native-roots` feature on Linux. `tokio-tungstenite` still pulls `tungstenite`. |
| `url` | URL and form encoding for OAuth and remote endpoint validation: `src/provider_oauth/grant.rs:15,98`, `src/git_projects.rs:80` | 0/0/0 | P in IDNA/ICU stack | Keep; it defines security-relevant URL parsing behavior. |
| `uuid` | OAuth IDs and validation: `src/provider_oauth/grant.rs:505`, `src/provider_oauth/mod.rs:205`, `src/server.rs:4486` | 1/0/0 | b; OS randomness | Keep and verify whether Serde features are used before narrowing. |
| `wasmtime` | Compiles components and binds WIT under store limits: `src/plugin_runtime.rs:19,238,286` | 0/0/0 | B/b/P/N: component macros, Cranelift, native fiber trampolines and JIT | Prefer an opt-in component runtime if product permits. Evaluate `winch` only after verifying component support and traps/fuel/limits parity. `wasmi` is not a drop-in replacement for WIT components and WASI P2. |
| `wasmtime-wasi` | Links WASI P2, builds scoped WASI state: `src/plugin_runtime.rs:243,330,363` | 4/3/4 | b/P/N via Wasmtime | Keep P2 for current guest contracts, or gate as a pair with `wasmtime`. Do not replace its deliberate import restrictions with a broad host interface. |
| `harness` self-edge (dev) | Enables test-only platform and fixture APIs: `src/platform.rs:195`, `src/controller.rs:176`, `tests/freehand.rs:87` | 0/0/0 | Same packages; no extra identities | Keep the test feature, not a release dependency. |
| `syn` (dev) | No `syn` token in harness Rust source/examples/tests; declaration only: `Cargo.toml:69` | 0/0/0 | Syntax parser used by macros elsewhere | Remove unused dev declaration (1 line) after checking dev/all-feature targets. Adds no new identity to the existing dev graph. |

### Binary and SDK declarations

| Owner and declaration | Use and call sites (repo-relative) | Cut | Build | Option |
|---|---|---:|---|---|
| Server: `harness` | Opens controller and uses API and platform detection: `crates/server/src/main.rs:3–5,84` | 300 S | b/P/N; see harness | Keep. Server is the controller; this is not an unused dependency. |
| Server: `tiny_http` | Binds listener before handing it to harness: `crates/server/src/main.rs:115` | 0 S | No TLS backend enabled | Could move bind behind a harness helper (~10–25 lines, 0 cut); keep signal/shutdown behavior. |
| Server: `signal-hook` (Unix) | SIGTERM/SIGINT shutdown: `crates/server/src/main.rs:121–123` | 3 S | B/b, FFI | Keep instead of local unsafe signal handling. |
| CLI: `harness` | Local controller, fixtures, Git tools: `crates/cli/src/main.rs:8,514,897` | 178 C | b/P/N; see harness | Consider a remote-only build flavor with a shared wire-types crate. Not a drop-in; local commands need a controller equivalent. |
| CLI: `clap` | CLI arguments/subcommands and TUI args: `crates/cli/src/main.rs:3`, `crates/cli/src/tui/display.rs:1` | 11 C | P (`clap_derive`) | Keep. `lexopt` is smaller, but matching help, completions and subcommands needs a substantial rewrite. |
| CLI: `serde` | TUI and ACP config types: `crates/cli/src/tui/display.rs:8`, `crates/cli/src/acp.rs:9` | 0 C | B/b/P | Keep. |
| CLI: `serde_json` | ACP JSON and controller command output: `crates/cli/src/acp.rs:34,420`, `crates/cli/src/main.rs:432` | 0 C | B/b | Keep. |
| CLI: `entropy-client` | Controller client and TUI chat stream: `crates/cli/src/main.rs:342,397`, `crates/cli/src/tui.rs:105` | 1 C | b/P/N via reqwest | Keep shared client rather than reimplement transport. |
| CLI: `agent-client-protocol` | Editor ACP stdio/JSON-RPC and receive dispatch: `crates/cli/src/acp.rs:2–4,136` | 19 C | P (`agent-client-protocol-derive`, Serde) | Keep for ACP; make ACP opt-in only if a minimal distribution can omit it. |
| CLI: `tokio` | ACP timeouts/runtime and TUI jobs: `crates/cli/src/acp.rs:86,185`, `crates/cli/src/tui.rs:401` | 0 C | P (`tokio-macros`), OS I/O | Keep. Check moving `macros` to dev if production code does not need it; already shared via other edges. |
| CLI: `ratatui` | Terminal UI backend, init/restore and rendering: `crates/cli/src/tui.rs:1118,1176`, `crates/cli/src/tui/view.rs:2` | 14 C | P in descendants; terminal I/O via crossterm | Keep. A line-mode flavor can omit it, but a hand-written TUI is not a reasonable replacement. |
| CLI: `crossterm` | Terminal events and input handling: `crates/cli/src/tui.rs:1`, `crates/cli/src/tui/tests.rs:6` | 0 C | OS terminal/TTY calls | Keep; same package also via Ratatui. Check features; removing direct import does not remove terminal code. |
| CLI: `toml` | Reads the display config: `crates/cli/src/tui/display.rs:80` | 0 C | — | Keep for config compatibility, even though there is one production parse call. |
| CLI: `tiny_http` (dev) | ACP/TUI HTTP fixtures: `crates/cli/tests/m95_acp.rs:14`, `crates/cli/src/tui/tests.rs:719` | 0 release; 0 extra dev IDs | No TLS backend enabled | Keep for fixtures or share a fixture server. |
| Rust client: `reqwest` | Async controller calls, errors and streamed response: `crates/client/src/lib.rs:344,385`, `crates/client/src/stream.rs:5` | 0 C/D; 82 standalone | b/P/N via AWS-LC | Keep; move client to minimal per-crate features (audit `blocking`, `multipart`, `query`) so independent client users do not inherit controller-only capabilities. |
| Rust client: `serde` | Request and event types: `crates/client/src/lib.rs:7`, `crates/client/src/stream.rs:29,34` | 0 C/D; 0 standalone | B/b/P | Keep. |
| Rust client: `serde_json` | Request body and chat event decoding: `crates/client/src/lib.rs:8`, `crates/client/src/stream.rs:30` | 0 C/D; 0 standalone | B/b | Keep. |
| Rust client: `thiserror` | One client error enum: `crates/client/src/lib.rs:11` | 0 C/D; 2 standalone | B/P | Replace with `std::fmt::Display` and `std::error::Error` (~25–45 lines), only if standalone client size matters; keep messages and conversions. |
| Desktop: `url` | Normalizes and validates controller URLs for CSP: `crates/desktop/src/lib.rs:29–35` | 0 D | P in IDNA/ICU stack | Keep; no local URL parser. |
| Desktop: `sha2` | Origin-keyed profile directories: `crates/desktop/src/lib.rs:91,93` | 0 D | Rust with CPU intrinsics | Keep. A replacement must preserve existing profile directory keys. |
| Desktop: `tauri` (native/mobile) | Desktop WebView shell and mobile entry: `crates/desktop/src/main.rs:137,361`, `crates/desktop/src/lib.rs:10–15` | 0 D | B/b/P/N: Tauri macros, Wry, system GTK/WebKit | Keep unless product accepts browser-only desktop or a distinct shell. `wry` is a smaller API but keeps the WebView and requires replacing shell features. A single-edge cut leaves the plugin's Tauri path. |
| Desktop: `entropy-client` (native Linux) | Polls and presents controller notifications: `crates/desktop/src/main.rs:21,390` | 1 D | b/P/N via reqwest | Keep if notifications stay; remove only together with client use. |
| Desktop: `harness` (native Linux) | Detects whether local sandbox is available: `crates/desktop/src/main.rs:24,124,430` | 140 D | b/P/N; see harness | Extract exact platform policy into a small shared crate/module (~80–160 lines plus tests), or use an equivalent controller capability when available without launching a local worker. Do not duplicate behavior. |
| Desktop: `tauri-plugin-notification` (native Linux) | Registers and sends system notifications: `crates/desktop/src/main.rs:138,349` | 32 D; 33 with build | B/b/P/FFI: D-Bus, `notify-rust`, `zbus` 5 and 6 | Measure a direct `notify-rust` or `zbus` portal adapter (~40–100 lines; alternative cut not measured). Keep denial, fallback and notification privacy behavior. |
| Desktop: `webkit2gtk` (native Linux) | Restricts WebView settings and handles native profiles: `crates/desktop/src/main.rs:43–47,77` | 0 D | b/N: system WebKitGTK via sys crate | Keep. Tauri/Wry still use it; remove direct reference only if equivalent settings and profile isolation remain. |
| Desktop: `gtk` (native Linux) | Warning label and controller chooser: `crates/desktop/src/main.rs:211,413,421` | 0 D | B/b/P/N: system GTK3 via sys crate | Keep; Tauri still requires it. |
| Desktop: `tauri-build` (native/mobile build) | Tauri build/context setup: `crates/desktop/build.rs:3` | 0 normal; 5 with build | It is a build dependency; b/P in subtree | Keep with Tauri. |
| Desktop: `tiny_http` (dev) | Loopback test server: `crates/desktop/src/main.rs:482` | 0 release; 0 extra dev IDs | No TLS backend enabled | Keep, or share the CLI fixture server if useful. |
| Rust plugin SDK: `serde_json` | Public SDK `json`/`Value` and process example: `crates/plugin-sdk-rust/src/lib.rs:3`, `crates/plugin-sdk-rust/examples/plugin-demo-process.rs:4` | 5 host / 0 wasm | B/b | Keep; it is part of the public API. |
| Rust plugin SDK: `wit-bindgen` (wasm32) | Generates guest ABI bindings: `crates/plugin-sdk-rust/src/guest.rs:1` | 0 host / 28 wasm | B/P (`wit-bindgen-rust-macro`) | Keep. Checked-in generated bindings would move, not eliminate, generator responsibility and require regeneration controls. |

### Coupled cuts and migration checks

- **Desktop:** The Tauri/GTK/WebKit/notification group is **151** normal or **161** with build. `tauri` alone has a 246-identity normal subtree but a zero cut because the plugin also reaches it. This group is not a recommendation to remove the desktop shell. The harness edge alone is a more focused target.
- **Wasm:** `wasmtime` has an 89-identity normal subtree on the server; `wasmtime-wasi` has 142, including shared Tokio and Wasmtime code. Cutting both declarations removes **62/55/54**, or **63/58/58** with build. Cutting only Cranelift-internal paths removes just **4/3/4** in the fixed graph; a compiler swap must be re-resolved. Preserve WIT ABI, limited host imports, component limits, trap behavior and existing package compatibility.
- **Repo map:** The six tree-sitter entries together remove **8/8/8**. The more important gain is five generated-C grammar packages (TS and TSX in one) and one native parser runtime. Do not change language coverage without operator approval.
- **Mail and TLS:** The three email packages together remove **21/20/21**. OpenSSL is currently a system library on Linux, not a vendored feature. Routing all three uses of `native-tls` (direct IMAP, `lettre`, `tungstenite`) away from it removes six normal identities on each Linux target in the fixed graph: `native-tls`, `openssl`, `openssl-macros`, `openssl-sys`, `foreign-types`, `foreign-types-shared`. This retains rustls and reqwest's vendored AWS-LC backend; it does not make the build pure Rust. Check that `lettre` and `tungstenite` can share the same rustls provider and roots without enabling a second provider; test IMAP TLS, SMTP STARTTLS and implicit TLS as applicable, WebSocket validation and private roots. Keep Android separate: its reqwest backend intentionally uses system-root OpenSSL.
- **Chrono:** [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) says unmaintained; `t_5e33f6e2` tracks migration and requires byte-identical serialization. IMAP retains `chrono`, so changing our API alone has a zero cut. Removing both the direct Chrono and IMAP paths removes **15/14/15**; most of that is IMAP, not Chrono. Compare persisted SQL strings and API JSON independently: explicit `to_rfc3339()` and Serde output need not use the same UTC suffix. Cover fractional precision, zero offset, legacy reads and duration arithmetic. Check IMAP and optional SurrealDB paths before ending the advisory exception.
- **HTTP and async:** `reqwest` has **95/102/96** normal identities in its subtrees. Cutting all paths through `reqwest` removes **30/28/29**; cutting only one declaration leaves the other in CLI and desktop. Cutting all three harness Tokio/futures declarations removes just **1/1/0**. Change runtime ownership or crate features for a specific reason, not to improve a package count. `tiny_http` is an older pin and a network boundary; replacing it with `hyper` is architecture work, not a quick deletion.

## JavaScript declarations

`npm ls --all --package-lock-only` passed in `web`. It returned `ENOLOCK` in `clients/ts` and `sdk/plugin-ts` on `main`. `clients/ts` has a tracked `bun.lock`; its 33 dev install locations and cuts also agree with the draft npm lock in the supply-chain worktree for the same manifest. The plugin SDK has **no** lock on `main`. The draft npm lock in that worktree resolves a different JCO version (`1.42.0` with a `tar` override, versus `1.43.0` on `main`); its counts are a baseline, not a substitute for the missing lock. Both draft npm lock queries passed with `npm --prefix <draft directory> ls --all --package-lock-only`. No lock was made or changed for this review.

| Owner and declaration | Use and call sites | Production / all-roots cut | Builds, native code and assets | Option |
|---|---|---:|---|---|
| Web: `@fontsource-variable/ibm-plex-sans` | Imports a local variable font and names it first in the CSS stack: `web/src/main.js:2`, `web/src/style.css:6` | 1 / 1 | WOFF2 data and CSS; no native module | Switch to the system stack (~2–5 lines), or keep for cross-platform metrics. Self-hosted font does not call a CDN. Copying the font locally only trades the npm dependency for tracked assets and OFL notices. |
| Web: `dompurify` | Sanitizes potentially untrusted rendered HTML: `web/src/lib/markdown.js:7,74,115` | 2 / 2 | JS + optional `@types/trusted-types`; no install hook | Keep the sanitizer whenever an HTML string reaches the DOM. Remove only if output is plain text or a safe structured renderer no longer has an HTML string sink. |
| Web: `marked` | Parses GFM and applies the custom renderer: `web/src/lib/markdown.js:44–45,69` | 1 / 1 | JS; no install hook | Keep with DOMPurify, or evaluate `micromark` only if a new resolved tree and behavior checks show a benefit. Plain text can remove both. Do not write a local Markdown parser or drop sanitation. |
| Web: `qrcode-generator` | Local OAuth device QR image; URL link is already present: `web/src/components/ProviderSignIn.svelte:25–30,203` | 1 / 1 | JS; no native module or install hook | Remove the QR UI (~10–20 lines) if the link and code suffice, or lazy-load the existing library. Lazy loading does not remove a package. Do not send the device URL or code to a QR service. |
| Web: `@sveltejs/vite-plugin-svelte` (dev/build) | Compiles Svelte in the Vite build: `web/vite.config.js:2,5` | 0 / 4 | JS plugin. Reaches Vite's native build tools through peers; no direct install hook. | Keep with the current compiler and bundler. |
| Web: `ajv` (dev/browser tests) | Validates fake API request/response contracts using draft 2020-12: `web/test/browser/fake-controller.cjs:26,90` | 0 / 0 | JS; generates validators at runtime, no direct install hook | Keep; the direct import is real even though `ajv-formats` retains the package. |
| Web: `ajv-formats` (dev/browser tests) | Adds JSON Schema format checks: `web/test/browser/fake-controller.cjs:27,91` | 0 / 1 | JS; no install hook | Keep unless a schema-format census permits a narrow `addFormat` set, estimated 15–35 lines for two or three simple formats. Removing it must not weaken fake API validation. Together Ajv and its formats cut six dev paths. |
| Web: `playwright-core` (dev/browser tests) | Drives existing Chromium: `web/test/browser/lib.cjs:11,177` | 0 / 1 | JS driver; separate Chromium executable; no package install hook | Keep. A built-in Node subprocess is not a browser automation replacement. Upgrade with Chromium compatibility checks, not by deleting coverage. |
| Web: `svelte` (dev/build and bundled runtime) | Mounts the UI and compiles Svelte components: `web/src/main.js:1`, `web/vite.config.js:5` | 0 / 0 | JS compiler/runtime; no direct native module or install hook | Keep. Vite plugin peers keep the package even if the direct declaration is removed; the app still requires its runtime. |
| Web: `vite` (dev/build) | Dev server, preview, asset build: `web/package.json:8–10`, `web/vite.config.js:1,5` | 0 / 0 | Rolldown and Lightning CSS platform native packages, optional WASM; optional macOS `fsevents` install hook | Keep. Both peer/build tooling and scripts need it. A different bundler is not a one-package substitution. |
| TS client: `openapi-typescript` (dev/build) | Generates types and checks drift against controller OpenAPI: `clients/ts/package.json:9,11`, `clients/ts/src/generated.ts:2` | 0 / 32 | JS and Node tooling, no lock hook or platform binary | Keep pinned, or move generation to a controlled CI tool if local SDK installation must be smaller. Do not hand-maintain the generated contract. |
| TS client: `typescript` (dev/build) | Runs `tsc` and checks emitted type declarations: `clients/ts/package.json:9,15` | 0 / 0 | JS compiler; no lock hook or native binding | Keep; tooling also reaches it as a peer. |
| TS plugin SDK: `@bytecodealliance/jco` (dev/tool) | Dev pin; the controller uses a separately provisioned executable to componentize JS/TS: `sdk/plugin-ts/package.json:11`, `crates/harness/src/plugin_package.rs:320,338` | 0 / not resolved on `main`; draft removes 194 install paths (193 registry identities) | JCO uses prebuilt WASM and N-API platform packages (e.g. componentize and Oxc in the draft). No direct install hook. | Move this pin to a separately locked install-tool package (~10–30 lines of package/script wiring) if the SDK does not itself run it. That reduces SDK dev exposure only; the operator still needs a provisioned tool for `ts-wasm` installs. `jco-transpile` is not a componentizer substitute. |

Web has **5 production metadata locations** (four direct plus DOMPurify's optional types) and **77** with dev/build and all optional platforms, with no duplicate resolved name at distinct versions. The TS client has **0 production** and **33** dev locations. The TS plugin SDK has **0 production**. Its draft npm graph has **194** dev locations with **117** platform-tagged entries; it includes `@emnapi/core` and `@emnapi/runtime` 1.x / 2.0 beta, `@emnapi/wasi-threads` 1.x / 2.x, `@napi-rs/wasm-runtime` 0.2 / 1.x and the registry identity `@bytecodealliance/componentize-js` 0.19 / 0.23 (one under an alias). There are also incompatible 0.x Oxc type versions and matching-minor JCO filesystem patch duplicates. Main's JCO registry manifest changes `jco-std`, `jco-transpile` and `preview2-shim` requirements and adds `preview3-shim`; an exact 1.43.0 dev graph cannot be inferred from the 1.42.0 draft.

## Maintenance and publication risk

Evidence: [crates.io owner API](https://crates.io/api/v1/crates/chrono/owners) (substitute each crate name), cached [crates.io sparse index](https://index.crates.io/) `pubtime`, and [npm registry metadata](https://registry.npmjs.org/dompurify) (`maintainers`, `versions`, `time`, `dist-tags`). The tables show the resolved or pinned release and a prior publish to establish cadence. Rust “prior” is the previous dated, non-yanked publication, not necessarily the prior stable or same-major release. The path dependencies, `harness` and `entropy-client`, are Entropy-owned at workspace version 0.1.0, with change history in this repository rather than registry history.

**Bus-factor proxy:** one named account is concentrated publication access; several named accounts or a team are a broader visible publication path; a bot or org account makes the human count unknown. Registry owners or maintainers alone do not establish the real maintainer bus factor, response time or operational continuity. For projects with one named account plus a team, count the team as visible backup, not a verified headcount. Do not infer maintenance status from dates alone; Chrono is an exception because it has an explicit advisory.

| Rust dependency | Visible owner or team | Locked version @ date | Prior publish @ date |
|---|---|---|---|
| `aes-gcm` | tarcieri; RustCrypto AEADs | 0.11.1 @ 2026-08-21 | 0.11.0 @ 2026-06-28 |
| `agent-client-protocol` | benbrandt, agu-z; ACP Rust maintainers | 5.6.1 @ 2026-11-25 | 5.6.0 @ 2026-11-24 |
| `argon2` | newpavlov; RustCrypto KDFs | 0.6.0 @ 2026-08-27 | 0.6.0-rc.8 @ 2026-03-22 |
| `base64` | alicemaz, marshallpierce | 0.23.1 @ 2026-08-04 | 0.23.0 @ 2026-07-23 |
| `chrono` | lifthrasiir; Chronotope release manager | 0.4.45 @ 2026-06-04 | 0.4.44 @ 2026-02-23 |
| `clap` | kbknapp; Rust CLI and Clap teams | 4.6.10 @ 2026-11-24 | 4.6.9 @ 2026-11-20 |
| `crossterm` | TimonPost | 0.29.0 @ 2025-04-05 | 0.28.1 @ 2024-08-01 |
| `futures-executor`, `futures-util` | rust-lang-owner | 0.3.34 @ 2026-08-11 | 0.3.33 @ 2026-07-18 |
| `glob` | rust-lang-owner | 0.3.4 @ 2026-07-21 | 0.3.3 @ 2025-08-11 |
| `gtk` | GuillaumeGomez, sdroege, bilelmoussaoui, kelnos; gtk-rs | 0.19.0 @ 2026-09-08 | 0.18.2 @ 2024-12-09 |
| `httpdate` | pyfisch | 1.0.3 @ 2023-08-13 | 1.0.2 @ 2021-11-17 |
| `imap` | mattnenterprise, jonhoo | 3.0.0-alpha.15 @ 2025-02-08 | 3.0.0-alpha.14 @ 2024-03-31 |
| `lettre` | amousset; Lettre release team | 0.11.25 @ 2026-12-02 | 0.11.24 @ 2026-11-17 |
| `libc` | rust-lang-owner | 0.2.191 @ 2026-10-16 | 0.2.190 @ 2026-10-02 |
| `lsp-types` | Marwes, Xanewok, autozimu | 0.97.0 @ 2024-06-04 | 0.96.0 @ 2024-05-17 |
| `mailparse` | staktrace | 0.19.0 @ 2026-11-21 | 0.18.0 @ 2026-10-05 |
| `mlua` | khvzak | 0.12.3 @ 2026-11-22 | 0.12.2 @ 2026-10-03 |
| `multer` | SergioBenitez, rousan | 4.0.0-rc.1 @ 2026-11-24 | 3.1.0 @ 2024-05-04 |
| `native-tls` | sfackler, kornelski | 0.2.18 @ 2026-02-18 | 0.2.16 @ 2026-02-13 |
| `percent-encoding` | SimonSapin; Servo teams | 2.3.2 @ 2025-08-21 | 2.3.1 @ 2023-11-22 |
| `ratatui` | orhun, kdheepak, joshka; Ratatui core | 0.30.2 @ 2026-06-19 | 0.30.1 @ 2026-06-05 |
| `regex-lite` | rust-lang-owner | 0.1.9 @ 2026-02-03 | 0.1.8 @ 2025-10-11 |
| `reqwest` | seanmonstar | 0.13.5 @ 2026-09-08 | 0.13.4 @ 2026-05-25 |
| `rusqlite` | thomcc, gwenn | 0.43.0 @ 2026-11-15 | 0.42.0 @ 2026-11-11 |
| `rustix` | sunfishcode | 1.1.6 @ 2026-10-27 | 1.1.5 @ 2026-09-16 |
| `scraper` | causal-agent, adamreichold, cfvescovo | 0.29.0 @ 2026-10-21 | 0.27.0 @ 2026-05-11 |
| `serde` | dtolnay; Serde publish team | 1.0.229 @ 2026-07-18 | 1.0.228 @ 2025-09-27 |
| `serde_json` | dtolnay; Serde publish team | 1.0.154 @ 2026-10-11 | 1.0.153 @ 2026-10-11 |
| `sha2` | tarcieri, newpavlov; RustCrypto hashes | 0.11.2 @ 2026-11-25 | 0.11.1 @ 2026-10-12 |
| `shlex` | comex, fenhl | 2.0.1 @ 2026-05-17 | 2.0.0 @ 2026-05-16 |
| `signal-hook` | vorner; rust-bus maintainers | 0.4.6 @ 2026-10-31 | 0.4.5 @ 2026-10-04 |
| `surrealdb` | tobiemh; repository under SurrealDB org | 4.0.2 @ 2026-12-02 | 4.0.1 @ 2026-11-09 |
| `syn` | dtolnay | 3.0.10 @ 2026-11-09 | 3.0.9 @ 2026-10-12 |
| `tauri` | tauri-bot; Tauri project | 2.13.0 @ 2026-11-28 | 2.12.7 @ 2026-11-18 |
| `tauri-build` | tauri-bot; Tauri project | 2.8.0 @ 2026-11-28 | 2.7.6 @ 2026-11-18 |
| `tauri-plugin-notification` | tauri-bot; Tauri project | 2.8.1 @ 2026-11-10 | 2.8.0 @ 2026-10-28 |
| `thiserror` | dtolnay | 2.0.21 @ 2026-09-23 | 2.0.20 @ 2026-08-08 |
| `tiny_http` | tomaka, frewsxcv, bradfier | 0.12.0 @ 2022-10-06 | 0.11.0 @ 2022-02-25 |
| `tokio` | carllerche, Darksonn; Tokio core | 1.54.1 @ 2026-10-21 | 1.53.3 @ 2026-10-13 |
| `toml` | epage; TOML maintainers | 1.2.3 @ 2026-11-25 | 1.2.2 @ 2026-11-21 |
| `tree-sitter` | maxbrunsfeld, amaanq; Tree-sitter core | 0.27.2 @ 2026-11-07 | 0.27.1 @ 2026-10-08 |
| `tree-sitter-go` | dcreager, maxbrunsfeld | 0.25.0 @ 2025-08-29 | 0.23.4 @ 2024-11-24 |
| `tree-sitter-javascript` | dcreager, maxbrunsfeld | 0.25.0 @ 2025-09-01 | 0.23.1 @ 2024-11-10 |
| `tree-sitter-python` | dcreager, maxbrunsfeld | 0.25.0 @ 2025-09-11 | 0.23.6 @ 2024-12-22 |
| `tree-sitter-rust` | dcreager, maxbrunsfeld | 0.24.2 @ 2026-03-27 | 0.24.1 @ 2026-03-19 |
| `tree-sitter-typescript` | dcreager, maxbrunsfeld, patrickt | 0.23.2 @ 2024-11-11 | 0.23.1 @ 2024-11-11 |
| `tungstenite` | agalakhov, daniel-abramov | 0.30.0 @ 2026-07-11 | 0.29.0 @ 2026-03-17 |
| `url` | SimonSapin, Hoverbear, seanmonstar; Servo teams | 2.5.9 @ 2026-11-20 | 2.5.8 @ 2026-01-05 |
| `uuid` | KodrAus | 1.29.3 @ 2026-11-17 | 1.29.2 @ 2026-11-09 |
| `wasmtime`, `wasmtime-wasi` | wasmtime-publish; Bytecode Alliance | 51.0.0 @ 2026-11-20 | 36.0.23 @ 2026-11-19 (parallel line); 51.0.1 published after the pin |
| `webkit2gtk` | GuillaumeGomez, antoyo, tauri-bot | 3.1.0 @ 2026-12-02 | 3.0.0 @ 2026-11-19 |
| `wit-bindgen` | wasmtime-publish; Bytecode Alliance repository | 0.64.0 @ 2026-12-02 | 0.63.0 @ 2026-10-14 |

| JS dependency | Visible maintainer or org | Pin @ date | Prior publish @ date |
|---|---|---|---|
| `@bytecodealliance/jco` | tschneidereit, cfallin, rvolosatovs, vados | 1.43.0 @ 2026-11-30 | 1.42.0 @ 2026-11-13 |
| `@fontsource-variable/ibm-plex-sans` | jwr1, lotusdevshack; IBM designs the font, Fontsource packages it | 5.3.0 @ 2026-07-19 | 5.2.8 @ 2025-09-17 |
| `@sveltejs/vite-plugin-svelte` | rich_harris, svelte-admin, conduitry | 7.3.2 @ 2026-11-23 | 7.3.1 @ 2026-09-23 |
| `ajv` | blakeembrey, esp | 8.20.0 @ 2026-04-24 | 6.15.0 @ 2026-04-23 (parallel line) |
| `ajv-formats` | esp, jason-green, additiveamateur | 3.0.1 @ 2024-03-30 | 3.0.0 @ 2024-03-30 |
| `dompurify` | cure53 (org account) | 3.5.0 @ 2026-11-22 | 3.4.18 @ 2026-11-14 |
| `marked` | chjj, styfle, amidknight, tonybrix | 18.3.0 @ 2026-11-24 | 18.2.1 @ 2026-11-16 |
| `openapi-typescript` | drewpowers, gzm0 | 7.13.0 @ 2026-02-11 | 7.12.0 @ 2026-02-08 |
| `playwright-core` | pavelfeldman, yurys, dgozman-ms; Microsoft accounts | 1.58.2 @ 2026-02-06 | 1.58.2 beta @ 2026-02-06 |
| `qrcode-generator` | kazuhikoarase | 2.0.4 @ 2025-08-07 | 2.0.2 @ 2025-06-27 |
| `svelte` | rich_harris, conduitry, svelte-admin | 5.59.2 @ 2026-11-25 | 5.59.1 @ 2026-11-20 |
| `typescript` | weswigham, andrewbranch, jakebailey; Microsoft accounts | 5.9.3 @ 2025-09-30 | 6.0.0-dev.20250930 @ 2025-09-30 |
| `vite` | sapphi-red, yyx990803, vitebot | 8.4.0 @ 2026-11-26 | 8.4.0-beta.2 @ 2026-11-25 |

## Quick wins and ranked choices

**Unused:** Remove the harness `thiserror` and `syn` declarations after checking optional and dev targets. This removes two declarations, not two release identities. **Narrow call sites:** `lsp-types` (one module), desktop `harness` (platform policy only), panel QR (one view), `httpdate` (one call, zero cut), CLI `toml` (one parse call, zero cut), and client `thiserror` (one enum, two standalone identities only). The last three are poor edits if the only goal is the default binary size.

Ranking balances the number of reachable packages, externally supplied input handled, native or publication risk, scope of migration and loss of operator features. “Measure” means re-resolve the lock and compare graphs before promising a net cut.

| Rank | Candidate | Reduction and effort |
|---:|---|---|
| 1 | Extract desktop platform policy from `harness` | **140** desktop normal identities behind one narrow seam; medium effort. Preserve local/remote sandbox choice, Android behavior and probe outcomes. |
| 2 | Replace Chrono and clear the IMAP reverse edge | Explicit maintenance advisory and time-limited exception; medium to high effort. Preserve the stored and wire formats exactly, then verify no vendor path still pulls it. |
| 3 | Replace `lsp-types` with local wire types | **4/4/3**; low effort and one module. Review URI encoding and wire fixtures before approval. |
| 4 | Make Linux desktop notifications optional or use a direct adapter | **32** normal, **33** with build before any replacement; low to medium effort. Can retire both plugin-specific D-Bus paths or at least the older one. |
| 5 | Remove the two unused harness declarations | Very low effort; no release identity cut. Prevent accidental direct reliance. |
| 6 | Gate email or replace the IMAP path | **21/20/21** for all three email declarations; medium effort. Aging alpha protocol dependency and external MIME input. Keep SMTP/MIME where the feature is still needed. |
| 7 | Consolidate Linux TLS | Target six OpenSSL-side identities and one native security boundary; medium effort. Test trust behavior, leave Android unchanged. |
| 8 | Isolate JS componentization tooling | **194** dev lock paths in the separate 1.42.0 draft; 0 production. Low to medium effort. Get a matching reviewed lock for the chosen version. |
| 9 | Make Wasmtime and WASI P2 opt-in as a pair | **62/55/54**; medium to high effort and product approval. Maintain limits and current plug-in compatibility in the full build. |
| 10 | Narrow `scraper` to a parser and structural traversal | Up to **22/20/2** before adding a replacement; medium effort. Measure malformed HTML, entity and URL behavior. |
| 11 | Gate repo-map grammars | **8/8/8** for the group; low to medium effort. Pays mainly in generated native parser code; decide supported languages first. |
| 12 | Make Lua opt-in | **8/8/6** and vendored Lua C; medium effort. Keep an existing compatible plug-in lane. |
| 13 | Remove local QR UI if it is not needed | **1** web runtime package; very low effort, but a visible usability trade. Decide separately whether to use system fonts for another one-package cut. |
| 14 | Minimize `reqwest` features in the client | No measured binary cut as-is, but useful for standalone users; low to medium effort. Keep controller behavior. Measure the full HTTP stack before evaluating `ureq`. |
| 15 | Keep multipart or retire it in favor of existing JSON uploads | **2** multer identities and at most **1** additional async-executor identity on Linux defaults; medium effort with a wire-format change. Keep rather than build a parser. |

**Operator choices:** Approve the two unused-declaration removals and the focused LSP replacement for a small first batch. In parallel, decide whether to fund desktop platform extraction and the Chrono/IMAP migration; those address the largest avoidable desktop edge and an explicit advisory. Choose which features must remain in the default distribution before gating email, Wasm, Lua or repo maps. Keep TLS validation, HTML sanitation, and browser/schema checks unless a replacement preserves their guarantees.
