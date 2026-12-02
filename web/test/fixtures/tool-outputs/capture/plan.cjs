// The tool calls capture.cjs makes, one fixture file each.
const M = process.env.MOCK_PORT || 18097;
const allowPage = (call, ctx) => call('PATCH', `/projects/${ctx.project}/settings`, {
  sandbox: {mode: 'required', network: 'host', browser_allowlist: [`127.0.0.1:${M}`]},
});
async function imageProvider(call) {
  const models = ['img-1', 'capability:image_generate', 'capability:image_edit'];
  let p = (await call('GET', '/providers')).find(x => x.name === 'capture-images');
  if (!p) p = await call('POST', '/providers', {name: 'capture-images', kind: 'hosted', model: 'img-1', endpoint: `http://127.0.0.1:${M}/v1`, auth: {type: 'env', var: 'CAPTURE_KEY'}, protocol: 'openai', models});
  await call('PUT', `/providers/${p.id}`, {...p, models});
}
async function mcpServer(call) {
  let x = (await call('GET', '/mcp')).find(r => r.name === 'capture-docs-http');
  if (!x) x = await call('POST', '/extensions', {kind: 'mcp', name: 'capture-docs-http', source: `http://127.0.0.1:${M}/mcp`, scope: 'user', config: {url: `http://127.0.0.1:${M}/mcp`}});
  await call('POST', `/extensions/${x.id}/install`, {trusted: true, note: 'capture fixture'});
  await call('POST', `/extensions/${x.id}/enable`, {enabled: true});
  await call('POST', `/mcp/${x.id}/connect`, {});
  for (const tool of ['search_docs', 'get_logo']) await call('PUT', `/mcp/${x.id}/access`, {tool, access: 'read_only'});
}
module.exports = () => [
  {file: 'read', name: 'read', arguments: {path: 'src/lib.rs', offset: 0, limit: 12}},
  {file: 'read-eof', name: 'read', arguments: {path: 'README.md'}},
  {file: 'glob', name: 'glob', arguments: {pattern: '*.rs'}},
  {file: 'glob-empty', name: 'glob', arguments: {pattern: '*.zig'}},
  {file: 'grep', name: 'grep', arguments: {pattern: 'add', glob: '*.rs'}},
  {file: 'grep-context', name: 'grep', arguments: {pattern: 'fn ', context: 1}},
  {file: 'grep-files', name: 'grep', arguments: {pattern: 'test', mode: 'files_with_matches'}},
  {file: 'grep-count', name: 'grep', arguments: {pattern: 'fn', mode: 'count'}},
  {file: 'grep-none', name: 'grep', arguments: {pattern: 'zzzz_nothing'}},
  {file: 'symbol_navigation', name: 'symbol_navigation', arguments: {pattern: 'add'}},
  {file: 'ast-search', name: 'ast', arguments: {action: 'search', pattern: 'add($A, $B)', lang: 'rs'}},
  {file: 'ast-rewrite', name: 'ast', arguments: {action: 'rewrite', pattern: 'add($A, $B)', rewrite: 'add($B, $A)', lang: 'rs'}},
  {file: 'diagnostics-lsp', name: 'diagnostics', arguments: {path: 'src/lib.rs'}},
  {file: 'diagnostics-cargo', name: 'diagnostics', arguments: {}},
  {file: 'attributed_edit', name: 'attributed_edit', arguments: {path: 'src/greet.js', old_string: 'export function shout(s) { return s.toUpperCase(); }', new_string: 'export function shout(s) {\n  return s.toUpperCase() + "!";\n}'}},
  {file: 'attributed_edit-error', name: 'attributed_edit', arguments: {path: 'src/greet.js', old_string: 'no such text', new_string: 'x'}},
  {file: 'managed_shell', name: 'managed_shell', arguments: {command: 'ls src && echo done'}},
  {file: 'managed_shell-fail', name: 'managed_shell', arguments: {command: 'echo to-out; echo to-err >&2; exit 3'}},
  {file: 'tests-cargo', name: 'tests', arguments: {command: 'cargo test --quiet'}},
  {file: 'tests-cargo-verbose', name: 'tests', arguments: {command: 'cargo test'}},
  {file: 'tests-node', name: 'tests', arguments: {command: 'node --test tests/'}},
  {file: 'tests-pytest', name: 'tests', arguments: {command: 'PYTHONPATH=.pylib python3 -m pytest -q -p no:cacheprovider py'}},
  {file: 'tests-pytest-rs', name: 'tests', arguments: {command: 'PYTHONPATH=.pylib python3 -m pytest -rA -p no:cacheprovider py'}},
  {file: 'tests-vitest', name: 'tests', arguments: {command: 'node node_modules/vitest/vitest.mjs run tests/vmath.test.js'}},
  {file: 'git_status', name: 'git_status', arguments: {}},
  {file: 'git_diff', name: 'git_diff', arguments: {}},
  {file: 'web_search', name: 'web_search', arguments: {query: 'svelte 5 runes'}},
  {file: 'web_lookup', name: 'web_lookup', arguments: {query: 'svelte 5 runes'}},
  {file: 'provider_web_search', name: 'provider_web_search', arguments: {query: 'svelte 5 runes'}},
  {file: 'browser-open', name: 'browser', arguments: {action: 'open', url: 'https://example.com/'}},
  {file: 'board_inspect', name: 'board_inspect', arguments: {}, before: async (call, ctx) => { const cards = await call('GET', `/projects/${ctx.project}/cards`); if (cards.length < 2) { await call('POST', `/projects/${ctx.project}/cards`, {title: 'Fix the login form', priority: 2}); await call('POST', `/projects/${ctx.project}/cards`, {title: 'Ship release notes', priority: 0}); } }},
  {file: 'board_inspect-card', name: 'board_inspect', arguments: {card_id: 'CARD'}, before: async (call, ctx, spec) => { spec.arguments.card_id = (await call('GET', `/projects/${ctx.project}/cards`))[0].id; }},
  {file: 'schedule-create', name: 'schedule', arguments: {action: 'create', target: {type: 'prompt', text: 'Check the nightly build'}, kind: {type: 'interval', seconds: 86400}}},
  {file: 'schedule-list', name: 'schedule', arguments: {action: 'list'}},
  {file: 'session_recover', name: 'session_recover', arguments: {}},
  {file: 'memory-add', name: 'memory', arguments: {target: 'memory', operations: [{action: 'add', content: 'The demo crate uses edition 2021.', title: 'Demo edition', tags: ['demo']}, {action: 'add', content: 'Tests run with cargo test --quiet.'}]}},
  {file: 'memory-patch', name: 'memory', arguments: {target: 'memory', operations: [{action: 'patch', old_text: 'edition 2021', content: 'edition 2024'}, {action: 'remove', old_text: 'cargo test --quiet'}]}},
  {file: 'memory-error', name: 'memory', arguments: {target: 'memory', operations: [{action: 'patch', old_text: 'nothing like this', content: 'x'}]}},
  {file: 'dream', name: 'dream', arguments: {scope: 'project', limit: 5}},
  {file: 'skill_manage-create', name: 'skill_manage', arguments: {action: 'create', name: 'demo-release', content: '---\nname: demo-release\ndescription: Release the demo crate.\n---\n# Release\n\n1. Run `cargo test`.\n2. Tag the version.\n'}},
  {file: 'skills_list', name: 'skills_list', arguments: {}},
  {file: 'skill_view', name: 'skill_view', arguments: {name: 'demo-release'}},
  {file: 'skill_manage-patch', name: 'skill_manage', arguments: {action: 'patch', name: 'demo-release', old_string: 'Tag the version.', new_string: 'Tag the version and push the tag.'}},
  {file: 'mcp-list', name: 'mcp', arguments: {action: 'list'}},
  {file: 'mcp-call-error', name: 'mcp', arguments: {action: 'call', server: 'fake', tool: 'echo', arguments: {text: 'hi'}}},
  {file: 'notify', name: 'notify', arguments: {title: 'Build finished', body: 'cargo test passed', level: 'info'}},
  {file: 'agent_message-unread', name: 'agent_message', arguments: {tool: {tool: 'unread', limit: 5}}},
  {file: 'agent_message-send', name: 'agent_message', arguments: {tool: {tool: 'send', recipient: 'builder', body: 'Please run the tests.'}}},
  {file: 'provider_image_generate', name: 'provider_image_generate', arguments: {prompt: 'a small red square'}},
  {file: 'terminal-list', name: 'terminal', arguments: {action: 'list'}},
  // Network tools against local fixtures served by mock-provider.cjs (loopback is allowed through the project's browser allowlist).
  {file: 'web_search-ok', name: 'web_search', arguments: {query: 'svelte 5 runes'}, before: async call => {
    await call('PUT', '/plugins/web-search/config', {config: {provider: 'searxng', base_url: `http://127.0.0.1:${M}`, default_count: 3}});
    await call('POST', '/plugins/web-search/enable', {trusted: true, capabilities: ['hooks:observe', 'tools', 'http:fetch']}); }},
  {file: 'browser-open-ok', name: 'browser', arguments: {action: 'open', url: `http://127.0.0.1:${M}/page`}, before: allowPage},
  {file: 'web_fetch-ok', name: 'web_fetch', arguments: {url: `http://127.0.0.1:${M}/article`, max_chars: 125}, before: allowPage},
  {file: 'browser-read', name: 'browser', arguments: {action: 'read'}},
  {file: 'browser-click', name: 'browser', arguments: {action: 'click', selector: '#go'}},
  {file: 'browser-type', name: 'browser', arguments: {action: 'type', selector: '#q', text: 'runes'}},
  {file: 'browser-screenshot', name: 'browser', arguments: {action: 'screenshot'}},
  {file: 'browser-close', name: 'browser', arguments: {action: 'close'}},
  {file: 'provider_image_generate-ok', name: 'provider_image_generate', arguments: {prompt: 'a small red square'}, before: imageProvider},
  {file: 'provider_image_edit-ok', name: 'provider_image_edit', arguments: {image_path: 'source.png', prompt: 'Make the red square blue'}, before: imageProvider},
  {file: 'provider_web_search-ok', name: 'provider_web_search', arguments: {query: 'svelte 5 runes'}, before: async call => {
    const ps = await call('GET', '/providers'); if (!ps.some(p => p.name === 'capture-gemini')) await call('POST', '/providers', {name: 'capture-gemini', kind: 'hosted', model: 'gem-1', endpoint: `http://127.0.0.1:${M}`, auth: {type: 'env', var: 'CAPTURE_KEY'}, protocol: 'gemini', models: ['gem-1', 'capability:web_search']}); const p = (await call('GET', '/providers')).find(x => x.name === 'capture-gemini'); await call('PUT', `/providers/${p.id}`, {...p, protocol: 'gemini', model: 'gem-1', models: ['gem-1', 'capability:web_search']}); }},
  {file: 'mcp-list-ok', name: 'mcp', arguments: {action: 'list'}, before: mcpServer},
  {file: 'mcp-call-text', name: 'mcp', arguments: {action: 'call', server: 'capture-docs-http', tool: 'search_docs', arguments: {q: 'runes'}}},
  {file: 'mcp-call-image', name: 'mcp', arguments: {action: 'call', server: 'capture-docs-http', tool: 'get_logo', arguments: {}}, before: mcpServer},
  {file: 'question', name: 'question', arguments: {questions: [{question: 'Which test runner should the demo use?', header: 'Runner', options: [{label: 'cargo', description: 'Rust only'}, {label: 'nextest', description: 'Faster, parallel'}]}]},
    answer: (call, r) => call('POST', `/interactions/${r.id}/answer`, {answer: {answers: [['nextest']], note: 'CI has it'}})},
  {file: 'question-declined', name: 'question', arguments: {questions: [{question: 'Delete the old branch?', header: 'Branch', options: [{label: 'Yes', description: 'Delete it'}, {label: 'No', description: 'Keep it'}]}]},
    answer: (call, r) => call('POST', `/interactions/${r.id}/decline`, {})},
  {file: 'ask_operator', name: 'ask_operator', arguments: {prompt: 'Which branch is the release branch?'}, answer: (call, r) => call('POST', `/interactions/${r.id}/answer`, {answer: {answers: ['release/2026']}})},
  {file: 'secret_request', name: 'secret_request', arguments: {label: 'Registry token', reason: 'Push the demo crate to the local registry.', env: 'REGISTRY_TOKEN'},
    answer: (call, r) => call('POST', `/interactions/${r.id}/secret`, {value: 'capture-secret-value-123'})},
  {file: 'render-now', name: 'render', arguments: {title: 'Pick a colour', ui: 'root = Stack([b])\nb = Button("Red", "red")', await: 'now'},
    answer: (call, r) => call('POST', `/interactions/${r.id}/answer`, {answer: {button: 'Red', value: 'red', values: {}}, summary: 'Red'})},
  {file: 'web_lookup-ok', name: 'web_lookup', arguments: {query: 'svelte 5 runes'}},
  {file: 'attributed_edit-format', name: 'attributed_edit', arguments: {path: 'src/lib.rs', old_string: 'pub fn unused_warning() {\n    let x = 5;\n}', new_string: 'pub fn unused_warning( )   {\n  let _x=5;\n}'}},
  {file: 'attributed_edit-whole', name: 'attributed_edit', arguments: {path: 'notes.txt', after: 'scratch\nmore notes\n'}},
  {file: 'managed_shell-long', name: 'managed_shell', arguments: {command: 'seq 1 2000'}},
  {file: 'terminal-show', name: 'terminal', arguments: {action: 'show'}},
  {file: 'memory-add-related', name: 'memory', arguments: {target: 'memory', operations: [{action: 'add', content: 'Release builds of the demo crate run cargo test before tagging.', title: 'Release runs tests', tags: ['release']}, {action: 'add', content: 'Release tags of the demo crate follow v0.x.y and run cargo test first.', title: 'Release tags', tags: ['release']}]}},
  {file: 'dream-candidates', name: 'dream', arguments: {scope: 'project', limit: 10, min_score: 0, min_recall: 0, max_age_days: 3650}},
  {file: 'diagnostics-lsp-empty', name: 'diagnostics', arguments: {path: 'src/lib.rs', text: 'pub fn add(a: u32, b: u32) -> u32 {\n    a + "b"\n}\n\npub fn unused() {\n    let x = 5;\n}\n'}},
  // A type error in a second file, for error-level diagnostics; the file is removed again after both captures.
  {file: 'diagnostics-cargo-error', name: 'diagnostics', arguments: {}, before: async (call, ctx) => { require('fs').writeFileSync(`${ctx.cap}/fs/demo/src/broken.rs`, 'pub fn broken() -> u32 {\n    "text"\n}\n'); const lib = `${ctx.cap}/fs/demo/src/lib.rs`; const fs = require('fs'); if (!fs.readFileSync(lib, 'utf8').includes('mod broken;')) fs.appendFileSync(lib, '\nmod broken;\n'); }},
  {file: 'diagnostics-lsp-error', name: 'diagnostics', arguments: {path: 'src/broken.rs'}},
  {file: 'cleanup', skip: true, before: async (call, ctx) => { const fs = require('fs'); fs.rmSync(`${ctx.cap}/fs/demo/src/broken.rs`, {force: true}); const lib = `${ctx.cap}/fs/demo/src/lib.rs`; fs.writeFileSync(lib, fs.readFileSync(lib, 'utf8').replace(/\nmod broken;\n$/, '')); }},
  {file: 'render-none', name: 'render', arguments: {title: 'Build summary', ui: 'root = Stack([t])\nt = TextContent("All green")', await: 'none'}},
  {file: 'ast-apply', name: 'ast', arguments: {action: 'rewrite', pattern: 'add($A, $B)', rewrite: 'add($B, $A)', lang: 'rs', apply: true}},
];
