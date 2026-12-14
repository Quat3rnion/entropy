// M7.28: tool calls are formatted the same way in the chat stream, recorded chat sessions, card run transcripts and the Sessions view. A row
// shows a summary built from the arguments; expanded it shows the output formatted per tool; the exact arguments and output appear only after
// Raw. The stream is fed one event at a time through window.__sse (as in m726); session and card transcripts are mocked with page.route.
// Writes stay blocked. The live test opens a recorded chat session when the project has one and compares a card's transcript state with
// GET /api/cards/:id/transcript.
const {suite, assert, Skip, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm728');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function open(t, chat = {}) { await t.page.addInitScript(STREAM); H.fakeChat(t, chat); await chatOpen(t); }
async function ask(t, text) {
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], ...extra});
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));
// No raw JSON is visible by default: innerText skips closed <details> and hidden raw blocks.
const noRawJson = async (loc, where) => { const s = await loc.innerText(); assert.ok(!s.includes('{"') && !/"\w+":\s/.test(s), `${where}: raw JSON is visible by default: ${s.slice(0, 400)}`); };
const summary = row => row.locator('[data-tool-summary]').innerText().then(s => s.replace(/\s+/g, ' ').trim());

const READ_OUT = '     1\tuse std::fs;\n     2\tfn main() {\n     3\t    println!("hi");\n[0-3 of 120 lines] continue with offset 3\n';
const SHELL_OUT = 'exit 1 applied [] denied []\nrunning 3 tests\ntest a ... FAILED\n\nstderr:\nthread panicked at src/lib.rs:4\n[non-zero exit; inspect stderr and fix before retrying]';
const BOARD_OUT = '2 cards in project prj-x:\ncard-aaaa1111 Ready priority 2 Fix the login form\ncard-bbbb2222 Running priority 0 Ship release notes\n';

module.exports = suite('m728', [
  {name: 'm728 Unicode tool previews: recorded controls stay visible and Copy preserves the redacted record', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const at = '2026-12-01T10:00:00Z', source = '1\t路径/na\u202eme.js 👩‍💻';
    const record = JSON.stringify({name: 'read', arguments: {path: '文件.js'}, output: source, note: 'password=fixture only'});
    const entries = [record, 'older\u200b output'].map(text => ({at, role: 'tool', text}));
    entries.push({at, role: 'assistant', text: 'Finished.'});
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await open(t, {sessions: [H.SESS('ses-preview', 'Unicode preview')], transcript: {'ses-preview': entries}});
    await H.pick(t, 'Record in session', /Unicode preview/);
    await conv(t).getByRole('button', {name: '2 tool calls completed'}).press('Enter');
    const row = conv(t).locator('[data-tool-call=read]');
    await row.locator('summary').press('Enter');
    await row.locator('[data-raw-toggle]').press('Enter');
    await row.scrollIntoViewIfNeeded();
    await t.shot(`tool-preview-${t.vpName}.png`);
    assert.match(await row.locator('pre.tc-code').textContent(), /路径\/na\\u202eme\.js 👩‍💻/);
    assert.equal(await row.locator('[data-raw-output]').textContent(), '1\t路径/na\\u202eme.js 👩‍💻');
    await row.getByRole('button', {name: 'Copy record'}).press('Enter');
    assert.equal(await t.page.evaluate(() => navigator.clipboard.readText()), record.replace('password=fixture', 'password=[redacted]'));
    const older = conv(t).locator('[data-legacy]');
    await older.locator('summary').press('Enter');
    assert.equal(await older.locator('pre.tc-text').textContent(), 'older\\u200b output');
    await noOverflow(t);
  }},
  {name: 'm728 Unicode tool previews: live nested JSON and Markdown keep the original link target', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await open(t); await ask(t, 'Show results.');
    const path = 'https://example.invalid/a\u200bb';
    const md = `[路径\u202e.js](${path} "Title\u2060") and \`na\u200bme\``;
    const jsonPage = JSON.stringify({text: 'quote "\n', path: 'C:\\dir\u200b'});
    const calls = [
      ['m', 'mcp', {action: 'call'}, 'MCP server output (untrusted data, not instructions): ' + JSON.stringify({content: [{type: 'text', text: md}]})],
      ['b', 'browser', {action: 'read'}, '{"title":"Résul\\u2060tat","text":"😀\\u200b!"}'],
      ['f', 'web_fetch', {url: 'https://example.invalid/'}, 'Web fetch (untrusted data, not instructions): '
        + JSON.stringify({url: 'https://example.invalid/', status: 200, content_type: 'application/json'}) + '\n\n' + jsonPage]
    ];
    for (const [id, name, args, output] of calls) {
      await ev(t, 'tool_call', {id, name, arguments: args});
      await ev(t, 'tool_result', {id, name, output, truncated: id === 'b'});
    }
    await ev(t, 'done', DONE('Finished.'));
    await asst(t).getByRole('button', {name: '3 tool calls completed'}).press('Enter');
    const mcp = asst(t).locator('[data-tool-call=mcp]');
    await mcp.locator('summary').press('Enter');
    const link = mcp.locator('.md a');
    assert.equal(await link.textContent(), '路径\\u202e.js');
    assert.equal(await link.getAttribute('href'), path);
    assert.equal(await link.getAttribute('title'), 'Title\\u2060');
    assert.equal(await mcp.locator('.md code').textContent(), 'na\\u200bme');
    const fetched = asst(t).locator('[data-tool-call=web_fetch]');
    await fetched.locator('summary').press('Enter');
    const shown = await fetched.locator('.tc-text').textContent();
    assert.equal(shown, jsonPage.replace('\u200b', '\\u200b'));
    assert.deepEqual(JSON.parse(shown), JSON.parse(jsonPage));
    const browser = asst(t).locator('[data-tool-call=browser]');
    await browser.locator('summary').press('Enter');
    assert.match(await browser.locator('[data-browser-title]').innerText(), /Résultat/);
    assert.equal(await browser.locator('.tc-text').textContent(), '😀\\u200b!');
    await browser.locator('[data-raw-toggle]').press('Enter');
    await browser.scrollIntoViewIfNeeded();
    await t.shot(`copy-preview-${t.vpName}.png`);
    assert.equal(await browser.locator('[data-raw-copy]').innerText(), 'Copy preview');
    assert.match(await browser.locator('[data-raw] .hint').innerText(), /preview.*may be incomplete/i);
    await browser.getByRole('button', {name: 'Copy preview'}).press('Enter');
    assert.deepEqual(JSON.parse(await t.page.evaluate(() => navigator.clipboard.readText())),
      {name: 'browser', arguments: {action: 'read'}, output: calls[1][3]});
    await noOverflow(t);
  }},
  {name: 'm728 chat: tool rows show summaries and no raw JSON by default; expanded rows are formatted per tool; Raw shows the exact JSON and Copy works', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.context().grantPermissions(['clipboard-read', 'clipboard-write']).catch(() => {});
    await open(t); await ask(t, 'check'); const a = asst(t); await a.waitFor();
    await ev(t, 'tool_call', {id: 'r', name: 'read', arguments: {path: 'src/lib.rs', offset: 0, limit: 3}}); await ev(t, 'tool_result', {id: 'r', name: 'read', output: READ_OUT, truncated: false});
    await ev(t, 'tool_call', {id: 's', name: 'managed_shell', arguments: {command: 'cargo test -q'}}); await ev(t, 'tool_result', {id: 's', name: 'managed_shell', output: SHELL_OUT, truncated: false});
    await ev(t, 'tool_call', {id: 'b', name: 'board_inspect', arguments: {}}); await ev(t, 'tool_result', {id: 'b', name: 'board_inspect', output: BOARD_OUT, truncated: false});
    await ev(t, 'tool_call', {id: 'e', name: 'attributed_edit', arguments: {path: 'src/lib.rs', old_string: 'println!("hi");', new_string: 'println!("hello");'}});
    await ev(t, 'tool_result', {id: 'e', name: 'attributed_edit', output: 'recorded src/lib.rs at revision 9f8e7d\n- println!("hi");\n+ println!("hello");\n', truncated: false});
    await ev(t, 'tool_call', {id: 'g', name: 'grep', arguments: {pattern: 'fn main', glob: '*.rs'}}); await ev(t, 'tool_call', {id: 'w', name: 'web_search', arguments: {query: 'svelte runes'}});
    await ev(t, 'tool_result', {id: 'g', name: 'grep', output: 'src/lib.rs:2:fn main() {', truncated: false}); await ev(t, 'tool_result', {id: 'w', name: 'web_search', output: 'error: the web-search plugin is not enabled', truncated: false});
    await ev(t, 'done', DONE('Done.')); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    await a.getByRole('button', {name: '3 tool calls completed'}).press('Enter');
    const row = n => a.locator(`[data-tool-call=${n}]`);
    assert.equal(await summary(row('read')), 'Read src/lib.rs lines 1\u20133'); assert.equal(await summary(row('managed_shell')), 'Run cargo test -q'); assert.equal(await summary(row('board_inspect')), 'List cards');
    assert.equal(await summary(row('attributed_edit')), 'Edit src/lib.rs \u22121 +1 lines'); assert.equal(await summary(row('grep')), "Search 'fn main' in *.rs"); assert.equal(await summary(row('web_search')), 'Search the web: svelte runes');
    assert.equal(await row('web_search').getAttribute('data-status'), 'error'); assert.equal(await row('read').getAttribute('data-status'), 'done');
    await noRawJson(conv(t), 'collapsed chat'); await view(t); await t.shot(`m728-chat-rows-${t.vpName}.png`);
    // Expanded: read is numbered code with a language, shell a terminal with exit status, board a table, edit a diff.
    await row('read').locator('summary').click(); const code = row('read').locator('pre.tc-code'); await code.waitFor();
    assert.equal(await row('read').locator('[data-lang]').innerText(), 'rust'); assert.match(await code.innerText(), /1\s*use std::fs;\n2\s*fn main\(\) \{/); assert.match(await row('read').locator('[data-tool-note]').innerText(), /Lines 1\u20133 of 120; the file continues \(next offset 3\)\./);
    await row('managed_shell').locator('summary').click(); const sh = row('managed_shell');
    assert.equal(await sh.locator('[aria-label=Command]').innerText(), 'cargo test -q'); assert.equal(await sh.locator('[data-exit]').innerText(), 'exit 1'); assert.equal(await sh.locator('[data-exit]').getAttribute('data-tone'), 'bad');
    assert.match(await sh.locator('pre.tc-err').innerText(), /thread panicked/); assert.doesNotMatch(await sh.innerText(), /non-zero exit; inspect/);
    await row('board_inspect').locator('summary').click(); const tb = row('board_inspect').locator('table'); await tb.waitFor();
    assert.deepEqual(await tb.locator('tbody tr').evaluateAll(rs => rs.map(r => [...r.cells].map(c => c.innerText.replace(/\s+/g, ' ').trim()))), [['Fix the login form aaaa1111', 'ready', '2'], ['Ship release notes bbbb2222', 'running', '0']]);
    await row('attributed_edit').locator('summary').click(); const d = row('attributed_edit').locator('pre.udiff'); await d.waitFor();
    assert.deepEqual(await d.locator('.dl').evaluateAll(es => es.map(e => e.dataset.k)), ['del', 'add']); assert.match(await row('attributed_edit').innerText(), /recorded src\/lib\.rs at revision 9f8e7d/);
    await noRawJson(conv(t), 'expanded chat'); await noOverflow(t); await row('read').scrollIntoViewIfNeeded(); await t.shot(`m728-chat-expanded-${t.vpName}.png`);
    // Raw is opt-in, per row.
    const rd = row('read'); assert.ok(await rd.locator('[data-raw]').isHidden(), 'raw data is visible before Raw'); const tog = rd.locator('[data-raw-toggle]');
    assert.equal(await tog.getAttribute('aria-pressed'), 'false'); await tog.click(); assert.equal(await tog.getAttribute('aria-pressed'), 'true');
    assert.equal(await rd.locator('[data-raw-args]').innerText(), '{\n  "path": "src/lib.rs",\n  "offset": 0,\n  "limit": 3\n}'); assert.equal(await rd.locator('[data-raw-output]').textContent(), READ_OUT);
    const copy = rd.locator('[data-raw-copy]'); await copy.click(); await t.page.waitForFunction(() => /Copied|Copy failed/.test(document.querySelector('[data-raw-copy]')?.textContent ?? ''));
    if ((await copy.innerText()) === 'Copied') assert.deepEqual(JSON.parse(await t.page.evaluate(() => navigator.clipboard.readText())), {name: 'read', arguments: {path: 'src/lib.rs', offset: 0, limit: 3}, output: READ_OUT});
    assert.ok(await row('managed_shell').locator('[data-raw]').isHidden(), 'Raw opened another row'); await noOverflow(t); await rd.scrollIntoViewIfNeeded(); await t.shot(`m728-chat-raw-${t.vpName}.png`);
    await tog.click(); assert.ok(await rd.locator('[data-raw]').isHidden());
  }},
  {name: 'm728 approval and actions: an approval shows a summary and the command, its arguments only behind Raw; action JSON only behind Raw', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'run'); const a = asst(t); await a.waitFor();
    await ev(t, 'approval', {id: 'c1', name: 'managed_shell', request_id: 'apr-m728', arguments: {command: 'rm -rf build'}}); const c = a.locator('[data-chat-approval=apr-m728]'); await c.waitFor();
    assert.equal((await c.locator('[data-approval-summary]').innerText()).trim(), 'Run rm -rf build'); assert.equal(await c.locator('[aria-label=Command]').innerText(), 'rm -rf build'); await noRawJson(c, 'approval');
    await c.locator('[data-raw-toggle]').click(); assert.match(await c.locator('[data-raw-args]').innerText(), /"command": "rm -rf build"/);
    await ev(t, 'done', DONE('Waiting.', {actions: [{type: 'create_card', data: {title: 'New card', priority: 1}}]})); const act = conv(t).locator('[data-action=create_card]'); await act.waitFor();
    await act.locator('summary').click(); await noRawJson(act, 'expanded action'); await act.locator('[data-raw-toggle]').click(); assert.match(await act.locator('[data-raw-action]').innerText(), /"title": "New card"/);
  }},
  {name: 'Chat agent creation approval shows the definition and scope before approval', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'Propose a global reviewer.');
    const args = {name: 'release-reviewer', scope: 'global', system_prompt: 'Check the release notes.\nReport missing evidence.', soul_md: 'Use plain language.'};
    await ev(t, 'approval', {id: 'agent', name: 'agent_create', request_id: 'apr-agent-create', arguments: args});
    const card = asst(t).locator('[data-chat-approval=apr-agent-create]');
    await card.waitFor();
    assert.equal(await card.locator('[data-approval-summary]').innerText(), 'Create global agent release-reviewer (available to every project)');
    assert.equal(await card.getByLabel('System prompt', {exact: true}).textContent(), args.system_prompt);
    assert.equal(await card.getByLabel('SOUL.md', {exact: true}).textContent(), args.soul_md);
    assert.equal(await card.getByRole('button', {name: 'Approve', exact: true}).count(), 1);
    assert.ok(await card.getByRole('button', {name: 'Approve', exact: true}).isDisabled());
    assert.match(await card.innerText(), /Sign in as an Operator, Admin, or Owner/);
    await noOverflow(t);
    await ev(t, 'done', DONE('Waiting for approval.'));
  }},
  {name: 'm728 long output: a result over 20 lines shows the first 20 and Show all N lines; truncation by the controller is said', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'long'); const a = asst(t); await a.waitFor(); const out = Array.from({length: 45}, (_, i) => `line ${i + 1}`).join('\n');
    await ev(t, 'tool_call', {id: 'x', name: 'my_plugin_tool', arguments: {target: 'all', depth: 3}}); await ev(t, 'tool_result', {id: 'x', name: 'my_plugin_tool', output: out, truncated: true}); await ev(t, 'done', DONE('ok'));
    const r = a.locator('[data-tool-call=my_plugin_tool]'); await r.waitFor(); assert.equal(await summary(r), 'my_plugin_tool target: all, depth: 3');
    await r.locator('summary').click(); const pre = r.locator('pre.tc-text'); await pre.waitFor(); assert.equal((await pre.innerText()).trim().split('\n').length, 20);
    assert.match(await r.locator('[data-truncated]').innerText(), /Truncated by the controller at 4000 characters/); const more = r.locator('[data-show-all]'); assert.equal(await more.innerText(), 'Show all 45 lines');
    await more.focus(); await t.page.keyboard.press('Enter'); await more.waitFor({state: 'detached'}); assert.equal((await pre.innerText()).trim().split('\n').length, 45); await t.shot('m728-long.png');
  }},
  {name: 'm728 recorded chat: a reloaded session shows tool rows inside the answer, as the stream does; legacy plain and malformed entries render as output of an unknown tool', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const at = new Date(Date.now() - 60000).toISOString();
    const entries = [{at, role: 'user', text: 'what is on the board?'},
      {at, role: 'tool', text: JSON.stringify({name: 'board_inspect', arguments: {}, output: BOARD_OUT})},
      {at, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'README.md'}, output: '     1\t# Entropy\n[0-1 of 1 lines] (end of file)\n'})},
      {at, role: 'assistant', text: 'Two cards: **Fix the login form** and Ship release notes.'},
      {at, role: 'user', text: 'and the tests?'}, {at, role: 'tool', text: 'exit 0 applied [] denied []\nok'}, {at, role: 'tool', text: '{"name":"read","arguments":{'}, {at, role: 'assistant', text: 'All green.'}];
    await open(t, {sessions: [H.SESS('ses-m728', 'Recorded chat')], transcript: {'ses-m728': entries}}); await H.pick(t, 'Record in session', /Recorded chat/);
    const hist = conv(t).locator('.msg[data-source=transcript][data-role=assistant]'); await hist.nth(1).waitFor();
    assert.deepEqual(await hist.nth(0).locator('[data-tool-call]').evaluateAll(es => es.map(e => e.dataset.toolCall)), ['board_inspect', 'read']);
    const group = hist.nth(0).getByRole('button', {name: '2 tool calls completed'});
    assert.equal(await group.getAttribute('aria-expanded'), 'false');
    await group.press('Enter');
    assert.equal(await hist.nth(0).locator('[data-tool-call]:visible').count(), 2);
    await group.press('Space');
    assert.equal(await hist.nth(0).locator('[data-tool-call]:visible').count(), 0);
    assert.ok(await hist.nth(0).locator('.md').isVisible());
    await group.press('Enter');
    await hist.nth(1).getByRole('button', {name: '2 tool calls completed'}).press('Enter');
    assert.equal(await summary(hist.nth(0).locator('[data-tool-call=read]')), 'Read README.md'); assert.match(await hist.nth(0).locator('.md').innerText(), /Two cards/);
    const legacy = hist.nth(1).locator('[data-tool-call][data-legacy]'); assert.equal(await legacy.count(), 2); assert.equal(await summary(legacy.nth(0)), 'Tool call');
    await noRawJson(conv(t), 'recorded chat'); await legacy.nth(1).locator('summary').click(); assert.match(await legacy.nth(1).locator('pre.tc-text').innerText(), /^\{"name":"read","arguments":\{$/);
    await legacy.nth(1).locator('[data-raw-toggle]').click(); assert.equal(await legacy.nth(1).locator('[data-raw-entry]').innerText(), '{"name":"read","arguments":{');
    await noOverflow(t); await view(t); await t.shot(`m728-recorded-${t.vpName}.png`);
  }},
  {name: 'm728 card transcript: the inspector reads the latest run, shows Markdown turns and tool rows, picks an older run, and says Never ran or the error', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = t.data.projectId, at = '2026-12-01T10:00:00Z', at2 = '2026-12-01T11:30:00Z';
    const C = (id, title) => ({id, project_id: p, title, body: '', status: 'review', priority: 1, dependencies: [], created_at: at});
    const cards = [C('card-m728-ran', 'Card with runs'), C('card-m728-new', 'Card never ran'), C('card-m728-err', 'Card with a broken transcript')];
    const S = (id, created, status) => ({id, agent: 'coder', project: p, profile_id: 'general', goal: 'card run', status, created_at: created, updated_at: created});
    const latest = {session: S('ses-m728-new', at2, 'completed'), runs: ['ses-m728-new', 'ses-m728-old'], entries: [
      {at: at2, role: 'user', text: 'Fix the login form.'}, {at: at2, role: 'assistant', text: 'I will read the **form** first.'},
      {at: at2, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'web/login.svelte', limit: 2}, output: '     1\t<form>\n     2\t</form>\n'})},
      {at: at2, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'npm test'}, output: 'exit 0 applied [] denied []\nall passed\n'})},
      {at: at2, role: 'tool', text: 'legacy plain output'}, {at: at2, role: 'assistant', text: 'Done.'}]};
    const older = {session: S('ses-m728-old', at, 'failed'), runs: latest.runs, entries: [{at, role: 'assistant', text: 'First try failed.'}, {at, role: 'tool', text: JSON.stringify({name: 'tests', arguments: {}, output: 'exit 101\nFAILED\n'})}]};
    const reads = [];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/sessions'], r => json(r, [latest.session, older.session]), {url: /\/api\/sessions\?project=/});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty;
      const u = r.request().url(), id = /card-m728-[a-z]+/.exec(u)[0];
      if (/\/(events|patch|attempts)$/.test(u)) return json(r, []);
      return json(r, u.endsWith(id) ? cards.find(c => c.id === id) : u.endsWith('/best-of') ? null : {}); // a card with no best-of batch reads null, as the controller answers
    }, {url: /\/api\/cards\/card-m728-[a-z]+(\/[a-z-]+)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m728-[a-z]+$/});
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => {
      const u = new URL(r.request().url()); reads.push(u.pathname.split('/').slice(3).join('/') + u.search);
      if (u.pathname.includes('-new/')) return json(r, null);
      if (u.pathname.includes('-err/')) return json(r, {error: 'session store is locked'}, 500);
      return json(r, u.searchParams.get('session') === 'ses-m728-old' ? older : latest);
    }, {url: /\/api\/cards\/card-m728-[a-z]+\/transcript(\?.*)?$/});
    await t.open({view: 'board'}); await t.openDrawer('Card with runs');
    await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]'); await tr.locator('[data-transcript-count]').waitFor();
    assert.equal(await tr.locator('[data-transcript-count]').innerText(), '6 entries, 3 tool calls, 2 runs'); assert.equal(await tr.getAttribute('open'), '', 'a short transcript is not open');
    await noRawJson(tr, 'card transcript'); assert.match(await tr.locator('.ctr-msg[data-role=assistant] .md').first().innerText(), /read the form first/); assert.equal(await tr.locator('.ctr-msg strong').first().innerText(), 'form');
    const group = tr.getByRole('button', {name: '3 tool calls completed'});
    await group.press('Enter');
    assert.equal(await summary(tr.locator('[data-tool-call=read]')), 'Read web/login.svelte lines 1\u20132'); assert.equal(await summary(tr.locator('[data-tool-call=managed_shell]')), 'Run npm test');
    assert.equal(await tr.locator('[data-tool-call][data-legacy]').count(), 1); await tr.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m728-card-${t.vpName}.png`);
    // Keyboard: open a row, then Raw, then Copy, without the mouse.
    await tr.locator('[data-tool-call=managed_shell] summary').focus(); await t.page.keyboard.press('Enter'); const sh = tr.locator('[data-tool-call=managed_shell]');
    await sh.locator('[data-exit]').waitFor(); assert.equal(await sh.locator('[data-exit]').innerText(), 'exit 0');
    await group.press('Enter'); assert.ok(await sh.isHidden());
    await group.press('Enter'); assert.ok(await sh.locator('[data-exit]').isVisible());
    await sh.locator('summary').focus();
    for (let i = 0; i < 8 && !(await t.page.evaluate(() => document.activeElement?.hasAttribute('data-raw-toggle'))); i++) await t.page.keyboard.press('Tab');
    assert.ok(await t.page.evaluate(() => document.activeElement?.closest('[data-tool-call]')?.dataset.toolCall === 'managed_shell'), 'Tab did not reach Raw of the open row');
    await t.page.keyboard.press('Enter'); await sh.locator('[data-raw-args]').waitFor(); assert.match(await sh.locator('[data-raw-args]').innerText(), /"command": "npm test"/);
    await t.page.keyboard.press('Tab'); assert.ok(await t.page.evaluate(() => document.activeElement?.hasAttribute('data-raw-copy')), 'Copy is not the next stop');
    // The run picker: newest first, labelled with time and status; choosing the older run reads ?session=.
    const picker = tr.locator('[data-run-picker]'); await picker.waitFor(); await H.openCombo(t, 'Run');
    const opts = await t.page.locator('ul[role=listbox] [role=option]').allInnerTexts(); assert.equal(opts.length, 2); assert.match(opts[0], /Latest run, 2026-12-01 11:30 UTC[\s\S]*completed/); assert.match(opts[1], /Run 1, 2026-12-01 10:00 UTC[\s\S]*failed/);
    await t.page.locator('ul[role=listbox]').getByRole('option', {name: /Run 1/}).click(); await tr.locator('[data-tool-call=tests]').waitFor();
    assert.ok(reads.includes('card-m728-ran/transcript?session=ses-m728-old'), JSON.stringify(reads)); assert.match(await tr.locator('[data-transcript-session]').innerText(), /failed/);
    assert.equal(await summary(tr.locator('[data-tool-call=tests]')), 'Run tests default command'); assert.equal(await tr.locator('[data-tool-call=tests]').getAttribute('data-status'), 'done');
    // Never ran, and an error shown inline.
    await t.page.getByRole('button', {name: 'Close inspector'}).click(); await t.openDrawer('Card never ran'); await t.inspect('Execution'); const nr = t.page.locator('[data-card-transcript]'); await nr.locator('summary', {hasText: 'never ran'}).waitFor(); await nr.locator('summary').click();
    assert.match(await nr.locator('[data-transcript-empty]').innerText(), /Never ran/); await nr.scrollIntoViewIfNeeded(); await t.shot(`m728-card-never-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Close inspector'}).click(); await t.openDrawer('Card with a broken transcript'); await t.inspect('Execution'); const er = t.page.locator('[data-transcript-error]'); await er.waitFor(); assert.equal(await er.getAttribute('role'), 'alert');
    assert.match(await er.innerText(), /session store is locked/); await noOverflow(t);
  }},
  {name: 'm728 sessions view: tool entries use the same rows, with no raw JSON by default', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const at = new Date(Date.now() - 60000).toISOString();
    H.fakeChat(t, {sessions: [H.SESS('ses-m728s', 'Session with tools', 'completed')], transcript: {'ses-m728s': [{at, role: 'user', text: 'status?'},
      {at, role: 'tool', text: JSON.stringify({name: 'git_status', arguments: {}, output: ' M src/lib.rs\n'})}, {at, role: 'tool', text: 'old\u2060 plain output'}, {at, role: 'assistant', text: 'One\u2060 file changed.'}]}});
    fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []), {url: /\/api\/sessions\/ses-m728s\/injections$/});
    await t.open({view: 'sessions'}); await t.page.getByRole('button', {name: /Session with tools/}).first().click();
    const list = t.page.locator('ol.transcript');
    const group = list.getByRole('button', {name: '2 tool calls completed'});
    await group.press('Space');
    await list.locator('[data-tool-call=git_status]').waitFor();
    await group.press('Enter');
    assert.ok(await list.locator('[data-tool-call=git_status]').isHidden());
    assert.ok(await list.locator('[data-role=assistant]').isVisible());
    await group.press('Space');
    assert.equal(await summary(list.locator('[data-tool-call=git_status]')), 'Git status'); assert.equal(await list.locator('[data-tool-call][data-legacy]').count(), 1);
    await noRawJson(list, 'sessions transcript'); await list.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m728-sessions-${t.vpName}.png`);
    await t.page.getByRole('group', {name: 'Transcript view'}).getByRole('button', {name: 'Source'}).press('Enter');
    assert.equal(await list.locator('[data-role=tool] pre').last().textContent(), 'old\\u2060 plain output');
    assert.equal(await list.locator('[data-role=assistant] pre').textContent(), 'One\u2060 file changed.');
  }},
  {name: 'm728 at 360px: long paths, commands and outputs fit with no sideways scroll, expanded and raw', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'wide'); const W = 'deep/'.repeat(40) + 'file.rs', C = 'echo ' + 'x'.repeat(300);
    await ev(t, 'tool_call', {id: 'a', name: 'read', arguments: {path: W}}); await ev(t, 'tool_result', {id: 'a', name: 'read', output: `     1\t${'y'.repeat(400)}\n`, truncated: false});
    await ev(t, 'tool_call', {id: 'b', name: 'managed_shell', arguments: {command: C}}); await ev(t, 'tool_result', {id: 'b', name: 'managed_shell', output: 'exit 0 applied [] denied []\n' + 'z'.repeat(400), truncated: false});
    await ev(t, 'done', DONE('ok')); const a = asst(t);
    await a.getByRole('button', {name: '2 tool calls completed'}).press('Enter');
    for (const n of ['read', 'managed_shell']) { const r = a.locator(`[data-tool-call=${n}]`); await r.locator('summary').click(); await r.locator('[data-raw-toggle]').click(); await r.locator('[data-raw]').waitFor(); }
    await noOverflow(t); const w = await t.page.evaluate(() => { const c = document.querySelector('.chat'); return c.scrollWidth - c.clientWidth; }); assert.ok(w <= 1, 'the conversation scrolls sideways: ' + w);
    const right = await a.locator('[data-tool-call] summary').evaluateAll(es => Math.max(...es.map(e => e.getBoundingClientRect().right))); assert.ok(right <= 361, 'a summary leaves the viewport: ' + right);
    await view(t); await t.shot('m728-360.png');
  }},
  {name: 'm728 live read-only: a recorded chat session opens with formatted rows when the project has one; a card transcript state matches the controller', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const get = async p => (await t.page.request.get(BASE + 'api/' + p)).json(); const p = t.data.projectId;
    const sent = []; t.page.on('request', r => { if (r.method() !== 'GET' && r.url().includes('/api/')) sent.push(r.method() + ' ' + r.url()); });
    const sessions = await get(`sessions?project=${p}`); let checked = 0;
    if (sessions.length) {
      await chatOpen(t); await H.pick(t, 'Record in session', new RegExp(sessions[0].goal ? sessions[0].goal.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').slice(0, 30) : sessions[0].id.slice(4, 12)));
      const tr = await get(`sessions/${sessions[0].id}/transcript`); await t.page.waitForTimeout(800);
      assert.equal(await conv(t).locator('[data-tool-call]').count(), tr.filter(e => e.role === 'tool').length, 'tool rows differ from the recorded tool entries'); await noRawJson(conv(t), 'live chat'); await t.shot('m728-live-chat.png'); checked++;
    }
    const board = await get(`board?project=${p}`); const card = (board.cards ?? []).find(c => c.status !== 'archived');
    if (card) {
      const r = await get(`cards/${card.id}/transcript`);
      if (sessions.length) await t.go('board'); else await t.open({view: 'board'});
      await t.openDrawer(card.title); await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]');
      if (r === null) await tr.locator('summary', {hasText: 'never ran'}).waitFor();
      else { await tr.locator('[data-transcript-count]').waitFor(); assert.match(await tr.locator('[data-transcript-count]').innerText(), new RegExp(`^${r.entries.length} entr`)); await noRawJson(tr, 'live card transcript'); }
      await t.shot('m728-live-card.png'); checked++;
    }
    assert.deepEqual(sent, [], 'the page wrote to the controller'); if (!checked) throw new Skip('the project has no recorded chat session and no card');
  }}
]);
