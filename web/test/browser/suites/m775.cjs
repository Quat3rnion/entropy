// M775: agent messages as conversation lines, the Conversations view and child-card blocks. The chat stream is fed one SSE event at a time
// through window.__sse (as in m726). GET /api/messages, /api/messages/threads and /api/agents are mocked with page.route; POST /api/messages is
// mocked too, and the test reads its multipart body. Nothing reaches the controller's messaging. read_by lists only the recipients who read a
// message (read_at null: a legacy read, time unknown); the recipients are the denominator of the read state.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm775');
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
const ZEN_ON = () => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); if (!('zen' in v)) localStorage.setItem(k, JSON.stringify({...v, zen: true})); } catch {} };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function open(t, {zen = false, chat = {}} = {}) { await t.page.addInitScript(STREAM); if (zen) await t.page.addInitScript(ZEN_ON); const st = H.fakeChat(t, chat); await chatOpen(t); return st; }
async function ask(t, text) { await composer(t).fill(text); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000}); }
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = text => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: ['agent_message'], actions: [], commands: [], skills: []});
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));

const FILE = {name: 'report.txt', size: 2048, sha256: 'ab12', transfer_id: 'tr-1'};
const LONG = Array.from({length: 14}, (_, i) => `Line ${i + 1} of a long message.`).join('\n\n');
const SENT = {id: 41, direction: 'sent', sender: 'orchestrator', recipients: ['reader', 'tester'], channel: null, reply_to: 40, body_excerpt: 'Please read **the report**.', files: [FILE]};
const RECV = {id: 42, direction: 'received', sender: 'reader', recipients: ['orchestrator'], channel: null, reply_to: 41, body_excerpt: LONG, files: [{...FILE, name: 'notes.md', size: 300, transfer_id: 'tr-2'}], delivered_paths: ['~/inbox/42/notes.md']};
const SEND_ARGS = {tool: {tool: 'send', recipients: ['reader', 'tester'], body: 'Please read the report.', files: ['report.txt']}};
const at = (m) => `2026-12-01T10:${String(m).padStart(2, '0')}:00Z`;
// GET /api/messages rows: read_by lists only readers.
const ROW = (m, o = {}) => ({id: m.id, project: 'P', sender: m.sender, recipients: m.recipients, channel: m.channel, reply_to: m.reply_to, body: m.body_excerpt, files: m.files, created_at: at(1), read_by: [], ...o});

// Stateful messaging mock: threads, rows per thread, agents, and the POST bodies.
function fakeMessages(t, {threads = [], rows = [], byThread = {}, agents = ['reader', 'tester'], threadsStatus = 200, postStatus = 200} = {}) {
  const st = {gets: [], posts: []};
  fake(t.page).route(['GET /api/messages', 'POST /api/messages', 'GET /api/messages/threads'], async r => {
    const u = new URL(r.request().url());
    if (r.request().method() === 'POST') {
      st.posts.push({type: r.request().headers()['content-type'] || '', body: (r.request().postDataBuffer() || Buffer.alloc(0)).toString('latin1')});
      return postStatus === 200 ? json(r, {id: 77}, 201) : json(r, {error: 'recipient must be an agent in this project'}, postStatus);
    }
    st.gets.push(u.pathname + u.search);
    if (u.pathname.endsWith('/threads')) return threadsStatus === 200 ? json(r, threads) : json(r, {error: 'not found'}, threadsStatus);
    const th = u.searchParams.get('thread');
    return json(r, th ? (byThread[th] ?? []) : rows);
  }, {url: /\/api\/messages(\/threads)?(\?.*)?$/});
  fake(t.page).route(['GET /api/agents'], r => json(r, {agents: agents.map(name => ({name, model: 'm', tool_allow: [], scope: 'global'})), global: {name: 'orchestrator', model: 'm', tool_allow: []}}), {url: /\/api\/agents\?project=/});
  return st;
}

const THREADS = [
  {root_id: 40, channel: null, participants: ['orchestrator', 'reader', 'tester'], last_at: at(9), count: 3, unread_count: 1, subject: 'Read the report'},
  {root_id: 50, channel: 'release', participants: ['builder', 'operator'], last_at: at(5), count: 1, unread_count: 0, subject: 'Tag v1.2'},
  {root_id: 60, channel: null, participants: ['tester'], last_at: at(2), count: 1, unread_count: 0, subject: ''}
];
const T40 = [
  {id: 40, project: 'P', sender: 'operator', recipients: ['orchestrator'], channel: null, reply_to: null, body: 'Read the report', files: [], created_at: at(1), read_by: [{address: 'orchestrator', read_at: at(2)}]},
  {id: 41, project: 'P', sender: 'orchestrator', recipients: ['reader', 'tester'], channel: null, reply_to: 40, body: 'Please read **the report**.', files: [FILE], created_at: at(3), read_by: [{address: 'reader', read_at: null}]},
  {id: 42, project: 'P', sender: 'reader', recipients: ['operator'], channel: null, reply_to: 41, body: LONG, files: [], created_at: at(9), read_by: []}
];

module.exports = suite('m775', [
  {name: 'scope guard: composer survives a poll but not a project switch', needs: ['multiproject'], fn: async t => {
    const st = fakeMessages(t), page = t.page, next = t.data.projects.find(p => p.id !== t.data.projectId).id;
    await t.open({view: 'conversations'});
    const form = page.locator('[data-composer=new]'), start = page.locator('[data-new-message]');
    await start.click();
    await H.pick(t, 'To agent', /^tester/);
    const text = form.locator('[data-compose-body]'), files = form.locator('[data-compose-files]');
    await text.fill('Private draft');
    await files.setInputFiles({name: 'private.txt', mimeType: 'text/plain', buffer: Buffer.from('private')});
    await page.waitForResponse(/messages\/threads/);
    assert.equal(await text.inputValue(), 'Private draft');
    assert.equal(await files.evaluate(el => el.files.length), 1);
    assert.ok(await form.locator('[data-compose-send]').isEnabled());
    const loaded = page.waitForResponse(r => r.url().includes('messages/threads') && r.url().includes(next));
    await t.rail().locator(`[data-project="${next}"]`).click(); await loaded;
    assert.equal(await form.count(), 0);
    await start.click();
    assert.equal(await text.inputValue(), '');
    assert.equal(await files.evaluate(el => el.files.length), 0);
    await text.fill('New draft');
    assert.ok(await form.locator('[data-compose-send]').isDisabled());
    assert.equal(st.posts.length, 0);
  }},
  {name: 'm775 paired tool output escapes the message and file labels without changing destinations or Conversations', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const filename = '記録\u202e.md', href = 'https://example.invalid/a\u200bb';
    const msg = {...RECV, files: [{...FILE, name: filename}], delivered_paths: ['inbox/' + filename],
      body_excerpt: `[na\u2060me](${href}) password=fixture\n\n\`a\0b\`\n\n\`\`\`txt\nc\\d\0e\n\`\`\``};
    fakeMessages(t, {threads: [THREADS[0]], byThread: {40: [ROW(msg)]}});
    await open(t); await ask(t, 'Read the message.');
    await ev(t, 'tool_call', {id: 'read', name: 'agent_message', arguments: {tool: {tool: 'read'}}});
    await ev(t, 'message', msg); await ev(t, 'tool_result', {id: 'read', name: 'agent_message', output: '[42]'});
    await ev(t, 'done', DONE('Finished.')); await done(t);
    const paired = asst(t).locator('[data-message-call] .msgl');
    await paired.scrollIntoViewIfNeeded(); await t.shot(`paired-output-${t.vpName}.png`);
    const body = paired.locator('[data-msg-body]'), link = body.locator('a'), file = paired.locator('[download]');
    assert.equal(await link.textContent(), 'na\\u2060me');
    assert.equal(await link.getAttribute('href'), href);
    assert.match(await body.textContent(), /password=\[redacted\]/);
    assert.equal(await file.textContent(), '記録\\u202e.md');
    assert.equal(await file.getAttribute('download'), filename);
    assert.equal(await file.getAttribute('href'), '/api/transfers/tr-1/content');
    assert.match(await file.getAttribute('aria-label'), /記録\\u202e\.md/);
    assert.equal(await paired.locator('[data-inbox-path]').textContent(), 'inbox/記録\\u202e.md');
    assert.deepEqual(await body.locator('code').allTextContents(), ['a\\u0000b', 'c\\\\d\\u0000e']);
    await noOverflow(t);
    await t.go('conversations'); await t.page.locator('[data-thread="40"]').click();
    const direct = t.page.locator('[data-conversations="cv"] .msgl[data-msg-id="42"]');
    assert.equal(await direct.locator('[data-msg-body] a').textContent(), 'na\u2060me');
    assert.equal(await direct.locator('[download]').textContent(), filename);
  }},
  {name: 'm775 live: an agent_message send is a conversation line with files, a received message has its inbox path, Raw keeps the call, long text clamps', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeMessages(t); await open(t); await ask(t, 'message the team'); const a = asst(t); await a.waitFor();
    await ev(t, 'tool_call', {id: 'm1', name: 'agent_message', arguments: SEND_ARGS});
    await ev(t, 'message', SENT); await ev(t, 'tool_result', {id: 'm1', name: 'agent_message', output: '41'});
    await ev(t, 'message', RECV); await ev(t, 'delta', 'Sent and read.'); await ev(t, 'done', DONE('Sent and read.')); await done(t);
    assert.equal(await a.locator('[data-tool-call=agent_message]').count(), 0, 'agent_message is a generic tool row');
    const s = a.locator('.msgl[data-msg-id="41"]'), r = a.locator('.msgl[data-msg-id="42"]');
    assert.equal(await s.getAttribute('data-direction'), 'sent'); assert.equal(await r.getAttribute('data-direction'), 'received');
    assert.match(await s.locator('[data-msg-route]').innerText(), /orchestrator\s*→\s*(to\s*)?reader, tester/);
    assert.match(await s.locator('[data-msg-dir]').innerText(), /sent/i); assert.match(await r.locator('[data-msg-dir]').innerText(), /received/i);
    assert.equal(await s.locator('strong').innerText(), 'the report', 'the text is not Markdown');
    assert.equal(await s.locator('[data-read]').innerText(), '✓ delivered');
    assert.equal(await r.locator('[data-read]').count(), 0, 'a received line has a read state');
    const link = s.locator('[data-msg-file="report.txt"] a'); assert.equal(await link.getAttribute('href'), '/api/transfers/tr-1/content'); assert.match(await s.locator('[data-msg-file]').innerText(), /2\.0 KiB/);
    assert.equal(await r.locator('[data-inbox-path]').innerText(), '~/inbox/42/notes.md'); assert.equal(await s.locator('[data-inbox-path]').count(), 0);
    assert.equal(await r.locator('[data-reply-to]').innerText(), '↳ reply to #41');
    // Clamp: six lines and "more", by keyboard.
    const more = r.locator('[data-msg-more]'); await more.waitFor(); assert.equal(await more.getAttribute('aria-expanded'), 'false');
    const h0 = await r.locator('[data-msg-body]').evaluate(e => e.clientHeight); await more.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await more.getAttribute('aria-expanded'), 'true'); assert.ok(await r.locator('[data-msg-body]').evaluate(e => e.clientHeight) > h0, 'more does not expand');
    // Raw of the call.
    const call = a.locator('[data-message-call]'); assert.equal(await call.locator('[data-raw]').isVisible(), false, 'Raw is visible by default');
    assert.ok(!/\{"/.test(await a.innerText()), 'raw JSON is visible by default');
    await call.locator('[data-raw-toggle]').click(); assert.match(await call.locator('[data-raw-args]').innerText(), /"tool": "send"/); assert.equal(await call.locator('[data-raw-output]').innerText(), '41');
    assert.equal(await call.locator('[data-raw-copy]').innerText(), 'Copy preview');
    // The reply link scrolls to #41 on this page and focuses it.
    await r.locator('[data-reply-to]').click(); assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.msgId), '41');
    await noOverflow(t); await view(t); await t.shot(`m775-live-${t.vpName}.png`);
  }},
  {name: 'm775 batch: tool_calls of one batch come first; each message joins the earliest pending call; join is a muted system line, not a conversation row', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeMessages(t); await open(t); await ask(t, 'batch'); const a = asst(t); await a.waitFor();
    await ev(t, 'tool_call', {id: 'b1', name: 'agent_message', arguments: {tool: {tool: 'send', recipient: 'reader', body: 'one'}}});
    await ev(t, 'tool_call', {id: 'b2', name: 'agent_message', arguments: {tool: {tool: 'join', channel: 'release'}}});
    await ev(t, 'tool_call', {id: 'b3', name: 'agent_message', arguments: {tool: {tool: 'ask', recipient: 'tester', body: 'two'}}});
    await ev(t, 'message', {...SENT, id: 51, recipients: ['reader'], reply_to: null, files: [], body_excerpt: 'one'}); await ev(t, 'tool_result', {id: 'b1', name: 'agent_message', output: '51'});
    await ev(t, 'tool_result', {id: 'b2', name: 'agent_message', output: '{"joined":"release"}'});
    await ev(t, 'message', {...SENT, id: 52, recipients: ['tester'], reply_to: null, files: [], body_excerpt: 'two'}); await ev(t, 'tool_result', {id: 'b3', name: 'agent_message', output: '52'});
    await ev(t, 'delta', 'ok'); await ev(t, 'done', DONE('ok')); await done(t);
    const calls = a.locator('[data-message-call]'); assert.equal(await calls.count(), 3);
    assert.equal(await calls.nth(0).locator('.msgl').getAttribute('data-msg-id'), '51'); assert.equal(await calls.nth(2).locator('.msgl').getAttribute('data-msg-id'), '52');
    assert.equal(await calls.nth(1).getAttribute('data-system'), 'true'); assert.equal(await calls.nth(1).locator('.msgl').count(), 0);
    assert.equal(await calls.nth(1).locator('[data-system-line]').innerText(), 'joined #release');
    await calls.nth(1).locator('[data-raw-toggle]').click(); assert.match(await calls.nth(1).locator('[data-raw-args]').innerText(), /"join"/);
    await view(t); await t.shot('m775-batch.png');
  }},
  {name: 'm775 zen: message lines fold into the work line as "· 2 messages" and expand to the same lines', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeMessages(t); await open(t, {zen: true}); await ask(t, 'zen'); const a = asst(t); await a.waitFor();
    await ev(t, 'tool_call', {id: 'g', name: 'grep', arguments: {pattern: 'x'}}); await ev(t, 'tool_result', {id: 'g', name: 'grep', output: 'a:1'});
    await ev(t, 'tool_call', {id: 'm1', name: 'agent_message', arguments: SEND_ARGS}); await ev(t, 'message', SENT); await ev(t, 'tool_result', {id: 'm1', name: 'agent_message', output: '41'});
    await ev(t, 'message', RECV); await ev(t, 'delta', 'ok'); await ev(t, 'done', DONE('ok')); await done(t);
    const line = a.locator('[data-zen-work]'); await line.waitFor(); assert.equal(await line.count(), 1);
    assert.equal((await line.locator('[data-zen-label]').innerText()).replace(/\s+/g, ' ').trim(), 'Worked · 1 tool · 2 messages');
    assert.equal(await a.locator('.msgl').count(), 0, 'messages show while the line is collapsed');
    await line.locator('.zen-t').focus(); await t.page.keyboard.press('Enter'); await a.locator('.msgl[data-msg-id="42"]').waitFor();
    assert.equal(await a.locator('.msgl').count(), 2); await t.shot('m775-zen.png');
  }},
  {name: 'm775 reloaded: a recorded session pairs the message with its call; read state comes from GET /api/messages (2/2, partial, legacy read with time unknown)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const A = at(0);
    const tr = [{at: A, role: 'user', text: 'message the team'},
      {at: A, role: 'tool', text: JSON.stringify({name: 'agent_message', arguments: JSON.stringify(SEND_ARGS), output: '41'})},
      {at: A, role: 'message', text: JSON.stringify(SENT)},
      {at: A, role: 'message', text: JSON.stringify({...SENT, id: 43, recipients: ['reader'], reply_to: null, body_excerpt: 'Second', files: []})},
      {at: A, role: 'assistant', text: 'Sent.'}];
    const st = fakeMessages(t, {rows: [ROW(SENT, {read_by: [{address: 'reader', read_at: at(4)}, {address: 'tester', read_at: null}]}), ROW({...SENT, id: 43, recipients: ['reader']}, {read_by: []})]});
    await open(t, {chat: {sessions: [H.SESS('ses-m775', 'Messages')], transcript: {'ses-m775': tr}}}); await H.pick(t, 'Record in session', /Messages/);
    const s = conv(t).locator('.msgl[data-msg-id="41"]'); await s.waitFor();
    assert.equal(await conv(t).locator('[data-tool-call=agent_message]').count(), 0); assert.equal(await conv(t).locator('[data-message-call] .msgl').count(), 1, 'the message is not paired with its call');
    const call = conv(t).locator('[data-message-call]');
    await call.locator('[data-raw-toggle]').press('Enter');
    assert.equal(await call.locator('[data-raw-copy]').innerText(), 'Copy record');
    await call.locator('[data-raw-toggle]').press('Enter');
    await s.locator('[data-read="read"]').waitFor(); assert.equal(await s.locator('[data-read]').innerText(), '✓✓ read');
    assert.ok(st.gets.some(g => /\/api\/messages\?project=.*&session=ses-m775/.test(g)), 'read state was not read by session: ' + st.gets.join(','));
    assert.equal(await conv(t).locator('.msgl[data-msg-id="43"] [data-read]').innerText(), '✓ delivered', 'a recipient missing from read_by is unread');
    const trig = s.locator('.msgl-read-btn'); await trig.focus(); await t.page.keyboard.press('Enter');
    const pop = s.locator('[data-msg-readers]'); await pop.waitFor({state: 'visible'});
    assert.match(await pop.innerText(), /reader read it/); assert.match(await pop.innerText(), /tester read it \(time unknown\)/);
    await t.page.keyboard.press('Escape'); await noOverflow(t); await view(t); await t.shot(`m775-reloaded-${t.vpName}.png`);
  }},
  {name: 'm775 partial read: read_by with one of three recipients shows "✓✓ 1/3 read" and names the unread ones', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const M = {...SENT, recipients: ['reader', 'tester', 'builder']};
    fakeMessages(t, {threads: [THREADS[0]], byThread: {40: [ROW(M, {read_by: [{address: 'tester', read_at: at(5)}]})]}});
    await t.open({view: 'conversations'}); await t.page.locator('[data-thread="40"]').click();
    const s = t.page.locator('.msgl[data-msg-id="41"]'); await s.waitFor(); assert.equal(await s.locator('[data-read]').innerText(), '✓✓ 1/3 read');
    assert.match(await s.locator('[data-msg-readers]').textContent(), /tester read it .*not read yet: reader, builder/);
  }},
  {name: 'm775 card transcript: message lines and a child-card block (estimated usage, result, Open card selects it); the inspector Conversations tab', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const p = t.data.projectId, A = at(0);
    const child = {card_id: 'card-m775c', title: 'Child: run the tests', status: 'review', assignee: 'tester', result_excerpt: 'All **green**.', usage: {tokens: 1234, cost: null, estimated: true}};
    const entries = [{at: A, role: 'user', text: 'Fix it.'}, {at: A, role: 'tool', text: JSON.stringify({name: 'agent_message', arguments: JSON.stringify(SEND_ARGS), output: '41'})},
      {at: A, role: 'message', text: JSON.stringify(SENT)}, {at: A, role: 'child_card', text: JSON.stringify(child)}, {at: A, role: 'assistant', text: 'Waiting for the child.'}];
    const cards = [{id: 'card-m775', project_id: p, title: 'Parent with messages', body: '', status: 'running', priority: 1, dependencies: [], created_at: A},
      {id: 'card-m775c', project_id: p, title: 'Child: run the tests', body: '', status: 'review', priority: 1, dependencies: [], created_at: A}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/}); fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/run-stream', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty; const u = r.request().url(); if (/\/transcript/.test(u)) return /card-m775c\//.test(u) ? json(r, null) : json(r, {session: {id: 'ses-m775r', status: 'running', created_at: A}, runs: ['ses-m775r'], entries}); if (/\/best-of$/.test(u)) return json(r, null); if (/\/(events|patch|attempts)$/.test(u)) return json(r, []); return json(r, cards.find(c => u.includes(c.id + '?') || u.endsWith(c.id)) ?? {}); }, {url: /\/api\/cards\/card-m775c?(\/[a-z-]+)?(\?.*)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m775c?$/});
    const st = fakeMessages(t, {threads: [THREADS[0]], byThread: {40: T40}, rows: [ROW(SENT, {read_by: [{address: 'reader', read_at: at(4)}]})]});
    await t.open({view: 'board'}); await t.openDrawer('Parent with messages'); await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]');
    const s = tr.locator('.msgl[data-msg-id="41"]'); await s.waitFor(); assert.equal(await tr.locator('[data-tool-call=agent_message]').count(), 0);
    await s.locator('[data-read="partial"]').waitFor(); assert.equal(await s.locator('[data-read]').innerText(), '✓✓ 1/2 read');
    assert.ok(st.gets.some(g => /card=card-m775(&|$)/.test(g)), 'read state was not read for the card');
    const b = tr.locator('[data-child-card="card-m775c"]'); await b.waitFor();
    assert.equal(await b.locator('[data-cc-status]').innerText(), 'review'); assert.equal(await b.locator('[data-cc-assignee]').innerText(), 'tester');
    assert.equal(await b.locator('[data-cc-usage]').innerText(), '~1.2k tokens · cost unknown');
    await b.locator('.sub-t').focus(); await t.page.keyboard.press('Enter'); assert.match(await b.locator('[data-cc-result]').innerText(), /All green\./);
    await tr.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m775-card-${t.vpName}.png`);
    // Zen: the message folds, the child card stays visible.
    await tr.locator('[data-zen-toggle]').click(); const line = tr.locator('[data-zen-work]'); await line.waitFor();
    assert.match((await line.locator('[data-zen-label]').innerText()).replace(/\s+/g, ' '), /^Worked · 1 message$/); assert.equal(await tr.locator('[data-child-card]').count(), 1);
    await tr.locator('[data-zen-toggle]').click();
    // The inspector's Conversations tab reads the card scope.
    await t.inspect('Conversations'); const cv = t.page.locator('[data-conversations="cvc"]'); await cv.locator('[data-thread="40"]').waitFor();
    assert.ok(st.gets.some(g => /\/threads\?project=.*&card=card-m775$/.test(g)), 'threads not read for the card: ' + st.gets.join(','));
    await cv.locator('[data-thread="40"]').click(); await cv.locator('.msgl[data-msg-id="42"]').waitFor(); await noOverflow(t); await t.shot(`m775-inspector-${t.vpName}.png`);
    // Open card selects the child in the inspector.
    await t.inspect('Execution'); await b.locator('[data-cc-open]').click();
    await t.page.waitForFunction(() => document.querySelector('#insp-title')?.textContent === 'Child: run the tests');
  }},
  {name: 'm775 conversations view: thread list, filters (channel, participant, unread), a nested thread with files and read state, operator reply as multipart with reply_to', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeMessages(t, {threads: THREADS, byThread: {40: T40}});
    await t.open({view: 'conversations'}); const cv = t.page.locator('[data-conversations="cv"]'); await cv.locator('[data-thread]').first().waitFor();
    assert.ok(new URL(t.page.url()).searchParams.get('view') === 'conversations');
    assert.deepEqual(await cv.locator('[data-thread]').evaluateAll(es => es.map(e => e.dataset.thread)), ['40', '50', '60']);
    const r40 = cv.locator('[data-thread="40"]'); assert.equal(await r40.locator('[data-thread-subject]').innerText(), 'Read the report');
    assert.deepEqual(await r40.locator('[data-participant]').allInnerTexts(), ['orchestrator', 'reader', 'tester']); assert.equal(await r40.locator('[data-unread]').innerText(), '1 unread');
    assert.match(await r40.innerText(), /3 messages/); assert.equal(await cv.locator('[data-thread="60"] [data-thread-subject]').innerText(), 'Thread #60');
    assert.equal(await cv.locator('[data-thread="50"] [data-thread-channel]').innerText(), '#release');
    await t.page.locator('[data-unread-only]').check(); assert.deepEqual(await cv.locator('[data-thread]').evaluateAll(es => es.map(e => e.dataset.thread)), ['40']); await t.page.locator('[data-unread-only]').uncheck();
    await H.pick(t, 'Channel', '#release'); assert.deepEqual(await cv.locator('[data-thread]').evaluateAll(es => es.map(e => e.dataset.thread)), ['50']);
    assert.match(await cv.locator('[data-thread-count]').innerText(), /1 of 3/);
    await cv.getByRole('button', {name: 'Clear Channel'}).click(); assert.equal(await cv.locator('[data-thread]').count(), 3, 'Clear Channel does not show every thread');
    await H.pick(t, 'Participant', /^tester/); assert.deepEqual(await cv.locator('[data-thread]').evaluateAll(es => es.map(e => e.dataset.thread)), ['40', '60']);
    // Open thread 40 by keyboard.
    await r40.focus(); await t.page.keyboard.press('Enter'); const list = cv.locator('[data-thread-messages]'); await list.waitFor();
    assert.ok(st.gets.some(g => /\/api\/messages\?project=.*&thread=40$/.test(g)));
    assert.deepEqual(await list.locator('> li').evaluateAll(es => es.map(e => [e.querySelector('[data-msg-id]').dataset.msgId, e.dataset.depth])), [['40', '0'], ['41', '1'], ['42', '2']]);
    assert.equal(await list.locator('.msgl[data-msg-id="40"] [data-read]').innerText(), '✓✓ read');
    assert.equal(await list.locator('.msgl[data-msg-id="41"] [data-read]').innerText(), '✓✓ 1/2 read');
    assert.match(await list.locator('.msgl[data-msg-id="41"] [data-msg-readers]').textContent(), /reader read it \(time unknown\).*not read yet: tester/);
    assert.equal(await list.locator('.msgl[data-msg-id="41"] [data-msg-file="report.txt"] a').getAttribute('href'), '/api/transfers/tr-1/content');
    await noOverflow(t); await t.shot(`m775-conversations-${t.vpName}.png`);
    // Reply to #42 with a file: multipart with metadata first, reply_to and the file part.
    await list.locator('.msgl[data-msg-id="42"] [data-msg-reply]').click(); const form = cv.locator('[data-composer=reply]'); await form.waitFor();
    assert.match(await form.locator('[data-replying]').innerText(), /Replying to #42 from reader\./);
    assert.equal(await form.locator('[data-compose-send]').isDisabled(), true, 'Send is enabled with no text');
    await form.locator('[data-compose-files]').setInputFiles({name: 'only.txt', mimeType: 'text/plain', buffer: Buffer.from('x')});
    assert.equal(await form.locator('[data-compose-send]').isDisabled(), true, 'Send is enabled with a file and no text (the controller needs text)');
    await form.locator('[data-compose-body]').fill('Thanks, see the log.');
    await form.locator('[data-compose-files]').setInputFiles({name: 'run.log', mimeType: 'text/plain', buffer: Buffer.from('ok\n')});
    await form.locator('[data-compose-send]').click(); await cv.locator('[data-sent-note]').waitFor();
    assert.equal(st.posts.length, 1); const p = st.posts[0]; assert.match(p.type, /^multipart\/form-data; boundary=/);
    const meta = JSON.parse(p.body.match(/name="metadata"\r\n(?:[^\r\n]*\r\n)*?\r\n([^\r\n]*)\r\n/)[1]);
    assert.deepEqual(meta, {project: t.data.projectId, recipient: 'reader', body: 'Thanks, see the log.', reply_to: 42});
    assert.ok(p.body.indexOf('name="metadata"') < p.body.indexOf('name="files"'), 'metadata is not the first field');
    assert.match(p.body, /name="files"; filename="run\.log"\r\nContent-Type: text\/plain\r\n\r\nok\n/);
    assert.match(await cv.locator('[data-sent-note]').innerText(), /Message #77 sent to reader\./);
    await noOverflow(t); await t.shot(`m775-sent-${t.vpName}.png`);
  }},
  {name: 'm775 conversations: new message to an agent; refused send shows the controller text in the form; empty, error and 404 fallback states', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeMessages(t, {threads: [], postStatus: 400});
    await t.open({view: 'conversations'}); const cv = t.page.locator('[data-conversations="cv"]'); await cv.locator('[data-cv-empty]').waitFor();
    await cv.locator('[data-new-message]').click(); const form = cv.locator('[data-composer=new]'); await form.waitFor();
    assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.composeBody !== undefined), true, 'focus is not in the message field');
    await H.pick(t, 'To agent', /^tester/); await form.locator('[data-compose-body]').fill('Hello'); await form.locator('[data-compose-send]').click();
    await form.locator('[data-row-error]').waitFor(); assert.match(await form.locator('[data-row-error]').innerText(), /recipient must be an agent in this project/);
    const meta = JSON.parse(st.posts[0].body.match(/name="metadata"\r\n(?:[^\r\n]*\r\n)*?\r\n([^\r\n]*)\r\n/)[1]); assert.deepEqual(meta, {project: t.data.projectId, recipient: 'tester', body: 'Hello'}, 'a new conversation sends reply_to');
    await t.shot('m775-refused.png');
  }},
  {name: 'm775 conversations fallback: no thread endpoint (404) groups the message list here; a read error shows Retry', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeMessages(t, {threadsStatus: 404, rows: T40, byThread: {}});
    await t.open({view: 'conversations'}); const cv = t.page.locator('[data-conversations="cv"]'); await cv.locator('[data-cv-grouped]').waitFor();
    assert.deepEqual(await cv.locator('[data-thread]').evaluateAll(es => es.map(e => e.dataset.thread)), ['40']);
    assert.equal(await cv.locator('[data-thread="40"] [data-unread]').innerText(), '1 unread', 'operator is a recipient of #42 and missing from its read_by');
    await cv.locator('[data-thread="40"]').click(); assert.equal(await cv.locator('[data-thread-messages] > li').count(), 3);
    await t.page.unrouteAll({behavior: 'ignoreErrors'}).catch(() => {});
    await fake(t.page).route(['GET /api/messages', 'POST /api/messages', 'GET /api/messages/threads'], r => json(r, {error: 'database is locked'}, 500), {url: /\/api\/messages(\/threads)?(\?.*)?$/});
    await cv.getByRole('button', {name: 'Refresh'}).click(); await cv.locator('[data-cv-error]').waitFor(); assert.match(await cv.locator('[data-cv-error]').innerText(), /database is locked/);
  }},
  {name: 'm775 roles: a viewer reads conversations; New message and Reply are disabled with the reason', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'v', name: 'vera', role: 'viewer'}}));
    fakeMessages(t, {threads: THREADS, byThread: {40: T40}});
    await t.open({view: 'conversations'}); const cv = t.page.locator('[data-conversations="cv"]'); await cv.locator('[data-thread="40"]').click(); await cv.locator('.msgl[data-msg-id="42"]').waitFor();
    assert.ok(await cv.locator('[data-new-message]').isDisabled()); assert.equal(await cv.locator('[data-role-need]').count(), 1);
    assert.equal(await cv.locator('[data-msg-reply], [data-reply-last]').count(), 0, 'a viewer gets Reply');
  }},
  {name: 'm775 sessions view: message lines in the transcript and a Conversations tab in the session detail', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const A = at(0), tr = [{at: A, role: 'message', text: JSON.stringify(RECV)}, {at: A, role: 'assistant', text: 'Read it.'}];
    H.fakeChat(t, {sessions: [H.SESS('ses-m775s', 'Reader session', 'completed')], transcript: {'ses-m775s': tr}}); fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []));
    const st = fakeMessages(t, {threads: [THREADS[0]], byThread: {40: T40}, rows: [ROW(RECV)]});
    await t.open({view: 'sessions'}); await t.page.locator('.rowbtn', {hasText: 'Reader session'}).click();
    const row = t.page.locator('ol.transcript .msgl[data-msg-id="42"]'); await row.waitFor(); assert.equal(await row.locator('[data-inbox-path]').innerText(), '~/inbox/42/notes.md');
    await t.page.locator('#sdt-conversations').click(); const cv = t.page.locator('[data-conversations="cvs"]'); await cv.locator('[data-thread="40"]').waitFor();
    assert.ok(st.gets.some(g => /\/threads\?project=.*&session=ses-m775s$/.test(g)));
    await noOverflow(t); await t.shot(`m775-sessions-${t.vpName}.png`);
  }},
  {name: 'm775 at 360px with the keyboard: long names, paths and text wrap; Tab reaches the thread, Reply, and the composer', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const L = 'very-long-agent-name-'.repeat(5), P = '~/inbox/' + 'deep/'.repeat(30) + 'file-with-a-long-name.txt';
    const th = [{root_id: 40, channel: 'channel-' + 'x'.repeat(60), participants: [L, 'reader'], last_at: at(9), count: 2, unread_count: 2, subject: 'Subject '.repeat(20)}];
    const rows = [{...T40[0], sender: L, recipients: ['reader'], body: 'word'.repeat(80), files: [{...FILE, name: 'n'.repeat(90) + '.txt'}]}, {...T40[2], id: 41, reply_to: 40}];
    fakeMessages(t, {threads: th, byThread: {40: rows}, agents: ['reader']});
    await t.open({view: 'conversations'}); const cv = t.page.locator('[data-conversations="cv"]'); const row = cv.locator('[data-thread="40"]'); await row.waitFor();
    await row.focus(); await t.page.keyboard.press('Enter'); await cv.locator('.msgl[data-msg-id="41"]').waitFor();
    await noOverflow(t); const right = await cv.evaluate(e => Math.max(...[...e.querySelectorAll('.msgl, .cv-thread, .msgl-file')].map(x => x.getBoundingClientRect().right)));
    assert.ok(right <= 361, 'content leaves the viewport: ' + right);
    // Tab from the first message reaches its Reply, then onward.
    const reply = cv.locator('.msgl[data-msg-id="40"] [data-msg-reply]'); await reply.focus(); await t.page.keyboard.press('Enter');
    await cv.locator('[data-composer=reply]').waitFor(); assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.composeBody !== undefined), true);
    await t.page.keyboard.type('ok'); await t.page.keyboard.press('Tab'); assert.equal(await t.page.evaluate(() => document.activeElement?.type), 'file');
    await noOverflow(t); await t.shot('m775-360.png');
  }}
]);
