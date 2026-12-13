// M773: subagents. The chat stream is fed one SSE event at a time through window.__sse (as in m726): two parallel subagents and one nested,
// the task tool call shown as the subagent block (subagent id = tool call id), approvals hoisted from a collapsed block, Zen, Stop through the
// controller (a Stop injection, mocked) with the stream read to its end, a sessionless chat adopting the parent session, a reloaded
// transcript whose child is read only when expanded, a read-only child session, the card transcript, the Sessions view, @agent completion,
// keyboard and 360px. Every write is mocked with page.route; nothing reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm773');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, aborted: 0, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.__sse.close = () => window.__sse.ctl.close();
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { window.__sse.aborted++; try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ZEN_ON = () => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); if (!('zen' in v)) localStorage.setItem(k, JSON.stringify({...v, zen: true})); } catch {} };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const close = t => t.page.evaluate(() => window.__sse.close());
async function open(t, {zen = false, chat = {}} = {}) { await t.page.addInitScript(STREAM); if (zen) await t.page.addInitScript(ZEN_ON); const st = H.fakeChat(t, chat); await chatOpen(t); return st; }
async function ask(t, text) {
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: ['task'], actions: [], commands: [], skills: [], ...extra});
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
const sub = (root, id) => root.locator(`[data-subagent="${id}"]`);
const subEv = (t, id, type, data) => ev(t, 'subagent_event', {id, event: {type, data}});
const nest = (t, id, type, data) => subEv(t, 'c-read', 'subagent_event', {id, event: {type, data}});
const task = (t, id, agent, description) => ev(t, 'tool_call', {id, name: 'task', arguments: {agent, prompt: `Please ${description.toLowerCase()}.`, description}});
const started = (t, id, agent, description, parent = 'ses-m773p', depth = 1) => ev(t, 'subagent_started', {id, parent_session: parent, session_id: 'ses-' + id, agent, description, depth});
const finished = (t, id, status, excerpt, usage = {tokens: 4200, cost: 0.031}) => ev(t, 'subagent_finished', {id, status, result_excerpt: excerpt, usage});

// Two parallel subagents (reader, writer); reader starts a nested one (grep). Returns when all three are running with some steps.
async function fanOut(t, parent = 'ses-m773p') {
  await ev(t, 'delta', 'I will split this.');
  await task(t, 'c-read', 'reader', 'Read the docs'); await task(t, 'c-write', 'writer', 'Draft notes');
  await started(t, 'c-read', 'reader', 'Read the docs', parent); await started(t, 'c-write', 'writer', 'Draft notes', parent);
  await subEv(t, 'c-read', 'thinking', 'Which files?'); await subEv(t, 'c-read', 'tool_call', {id: 'r1', name: 'read', arguments: {path: 'README.md'}});
  await subEv(t, 'c-write', 'delta', 'Drafting **now**.');
  // The real wire form: a grandchild's frames are wrapped in subagent_event under its immediate parent (c-read).
  await subEv(t, 'c-read', 'subagent_started', {id: 'c-grep', parent_session: 'ses-c-read', session_id: 'ses-c-grep', agent: 'grep', description: 'Find TODOs', depth: 2});
  await nest(t, 'c-grep', 'tool_call', {id: 'g1', name: 'grep', arguments: {pattern: 'TODO'}});
}

// The controller answers an injection with the stored Injection (crates/harness/src/server/openapi.json, schema Injection).
const injected = r => { const b = r.request().postDataJSON() ?? {}; return {id: 'inj-m773', session_id: r.params.session, kind: b.kind ?? 'stop', text: b.text ?? '', state: 'delivered', created_at: '2026-12-01T10:00:00Z'}; };

module.exports = suite('m773', [
  {name: 'm773 stream: two parallel subagents and a nested one render as blocks with live status; the task call is the block, not a tool row; done collapses with result, usage and Open session', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'split the work'); const a = asst(t); await a.waitFor(); await fanOut(t);
    const r = sub(a, 'c-read'), w = sub(a, 'c-write'); await r.waitFor(); await w.waitFor(); const g = sub(r, 'c-grep'); await g.locator('[data-tool-call=grep]').waitFor();
    assert.equal(await a.locator('[data-tool-call=task]').count(), 0, 'the task call shows as a separate tool row');
    assert.deepEqual(await a.locator('.m-body > [data-subagent]').evaluateAll(es => es.map(e => e.dataset.subagent)), ['c-read', 'c-write']);
    assert.equal(await g.getAttribute('data-depth'), '2'); assert.equal(await r.getAttribute('data-open'), 'true', 'a running block is collapsed');
    assert.equal(await r.locator('> .sub-h .spin').count(), 1, 'no spinner while running'); assert.match(await r.locator('> .sub-h').innerText(), /subagent\s+reader\s+Read the docs/i);
    assert.match(await w.locator('.m-text, [data-answer]').first().innerText(), /Drafting now\./); assert.equal(await w.locator('strong').innerText(), 'now');
    assert.equal(await r.locator('[data-thinking]').count(), 1); assert.equal(await r.locator('[data-tool-call=read] .spin').count(), 1);
    await noOverflow(t); await view(t); await t.shot(`m773-running-${t.vpName}.png`);
    await subEv(t, 'c-read', 'tool_result', {id: 'r1', name: 'read', output: '# Title\n'}); await nest(t, 'c-grep', 'tool_result', {id: 'g1', name: 'grep', output: 'src/a.rs:1: TODO'});
    // Keep the writer steps open while the operator is reading inside them.
    const focused = w.locator('> .sub-b .sub-prompt summary');
    await focused.focus();
    // Out of order: the nested block finishes after its parent block.
    await finished(t, 'c-read', 'done', 'The docs say **hello**.'); await subEv(t, 'c-read', 'subagent_finished', {id: 'c-grep', status: 'done', result_excerpt: '1 TODO', usage: {tokens: 120, cost: null}}); await finished(t, 'c-write', 'error', 'error: the provider refused', {tokens: 30, cost: 0});
    await ev(t, 'tool_result', {id: 'c-read', name: 'task', output: 'The docs say hello.'}); await ev(t, 'tool_result', {id: 'c-write', name: 'task', output: 'error: failed'});
    await ev(t, 'delta', 'Both returned.'); await ev(t, 'done', DONE('Both returned.')); await done(t);
    assert.equal(await r.getAttribute('data-status'), 'done'); assert.equal(await r.getAttribute('data-open'), 'false', 'a done block stays open');
    assert.equal(await w.getAttribute('data-status'), 'error'); assert.equal(await w.locator('[data-sub-status]').getAttribute('data-tone'), 'bad');
    assert(await focused.evaluate(el => el === document.activeElement));
    assert.equal(await r.locator('> .sub-h [data-sub-usage]').innerText(), '4.2k tokens · $0.03'); assert.equal(await a.locator('[data-tool-call=task]').count(), 0);
    // Expand by keyboard: the result, Open session, and the nested block with "cost unknown".
    await r.locator('> .sub-h .sub-t').focus(); await t.page.keyboard.press('Enter'); await r.locator('> .sub-b [data-sub-result]').waitFor();
    assert.match(await r.locator('> .sub-b > [data-sub-result]').innerText(), /Result\s+The docs say hello\./i); assert.equal(await g.locator('[data-sub-usage]').innerText(), '120 tokens · cost unknown');
    assert.equal(await r.locator('> .sub-b > .sub-f [data-sub-open]').count(), 1);
    await noOverflow(t); await view(t); await t.shot(`m773-done-${t.vpName}.png`);
  }},
  {name: 'm773 approval: an approval inside a nested child stays visible and actionable when its block is collapsed; Approve calls the endpoint', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const posted = []; await fake(t.page).route(['POST /api/permissions/approvals/{id}/approve'], r => { posted.push(new URL(r.request().url()).pathname); return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'}); }, {url: /\/api\/permissions\/approvals\/[^/]+\/(approve|deny)$/});
    await open(t); await ask(t, 'split'); const a = asst(t); await a.waitFor(); await fanOut(t);
    await nest(t, 'c-grep', 'approval', {id: 'x1', name: 'managed_shell', request_id: 'req-m773', arguments: {command: 'rm -rf build'}});
    const r = sub(a, 'c-read'); await r.locator('[data-chat-approval=req-m773]').waitFor();
    assert.equal(await t.page.locator('[data-run-state=waiting]').count(), 1, 'the header does not say waiting for approval');
    await r.locator('> .sub-h .sub-t').click(); assert.equal(await r.getAttribute('data-open'), 'false');
    const hoisted = r.locator('> [data-sub-hoisted] [data-chat-approval=req-m773]'); await hoisted.waitFor(); assert.ok(await hoisted.isVisible(), 'the hoisted approval is hidden');
    assert.match(await r.locator('> [data-sub-hoisted]').innerText(), /From subagent grep/); assert.equal(await r.locator('[data-chat-approval]').count(), 1, 'the approval is drawn twice');
    await noOverflow(t); await view(t); await t.shot(`m773-hoisted-${t.vpName}.png`);
    await hoisted.locator('[data-approve]').focus(); await t.page.keyboard.press('Enter'); await hoisted.locator('[data-decision]').waitFor();
    assert.deepEqual(posted, ['/api/permissions/approvals/req-m773/approve']); assert.equal(await t.page.locator('[data-run-state=waiting]').count(), 0);
  }},
  {name: 'm773 zen: subagents fold into the work line with a count; a pending approval from a child stays visible beside the collapsed line', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {zen: true}); await ask(t, 'split'); const a = asst(t); await a.waitFor(); await fanOut(t);
    const line = a.locator('[data-zen-work]').first(); await line.waitFor();
    assert.match((await line.locator('[data-zen-label]').innerText()).replace(/\s+/g, ' '), /^Working… · 2 subagents/); assert.equal(await line.getAttribute('data-live'), 'true');
    assert.equal(await a.locator('[data-subagent]').count(), 0, 'Zen shows the blocks while collapsed');
    await subEv(t, 'c-write', 'approval', {id: 'x2', name: 'write', request_id: 'req-zen', arguments: {path: 'NOTES.md'}});
    const pin = line.locator('[data-zen-pinned] [data-chat-approval=req-zen]'); await pin.waitFor(); assert.ok(await pin.isVisible());
    await noOverflow(t); await view(t); await t.shot(`m773-zen-${t.vpName}.png`);
    await line.locator('.zen-t').focus(); await t.page.keyboard.press('Enter'); await sub(a, 'c-write').waitFor(); assert.equal(await line.locator('[data-zen-pinned]').count(), 0);
    assert.equal(await a.locator('[data-chat-approval=req-zen]').count(), 1, 'the expanded line draws the approval twice');
    await subEv(t, 'c-read', 'subagent_finished', {id: 'c-grep', status: 'done', result_excerpt: 'ok', usage: null}); for (const id of ['c-read', 'c-write']) await finished(t, id, 'done', 'ok'); await ev(t, 'done', DONE('Done.')); await done(t);
    assert.match((await line.locator('[data-zen-label]').innerText()).replace(/\s+/g, ' '), /^Worked · 2 subagents/);
  }},
  {name: 'm773 stop: with a recorded session Stop injects into the parent, keeps reading, and the children end as stopped', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const stops = []; await fake(t.page).route(['POST /api/sessions/{session}/inject'], r => { stops.push([new URL(r.request().url()).pathname, r.request().postDataJSON()]); const body = injected(r); if (body.kind === 'stop') body.cleanup = {state: 'failed', error: 'database is locked'}; return json(r, body, 201); });
    await open(t, {chat: {sessions: [H.SESS('ses-m773p', 'Parent chat')], transcript: {'ses-m773p': []}}}); await H.pick(t, 'Record in session', /Parent chat/);
    await ask(t, 'split'); const a = asst(t); await a.waitFor(); await fanOut(t);
    assert.equal((await t.page.evaluate(() => window.__sse.calls))[0].session_id, 'ses-m773p');
    await H.sessionPop(t);
    assert.ok(await t.page.getByRole('button', {name: 'New chat', exact: true}).isDisabled());
    assert.ok(!(await t.page.getByRole('button', {name: 'Clear Record in session'}).isVisible()), 'clearing the session must not bypass the New chat guard');
    await t.page.getByRole('button', {name: /^Session:/}).click();
    await t.page.locator('[data-stop]').click(); await t.page.waitForFunction(() => document.querySelector('[data-stop]')?.textContent === 'Stopping...');
    assert.deepEqual(stops, [['/api/sessions/ses-m773p/inject', {kind: 'stop'}]]); assert.equal(await t.page.evaluate(() => window.__sse.aborted), 0, 'the fetch was aborted');
    // A committed stop with a failed cleanup keeps the warning and never repeats the request.
    const warning = t.page.locator('[data-stop-error]');
    await warning.waitFor();
    assert.match(await warning.innerText(), /resource cleanup failed: database is locked/i);
    assert.match(await warning.innerText(), /Inspect Resources/i);
    assert.equal(stops.length, 1, 'the stop was repeated');
    assert.equal(await t.page.locator('[data-run-state=stopping]').count(), 1);
    await subEv(t, 'c-read', 'subagent_finished', {id: 'c-grep', status: 'stopped', result_excerpt: '', usage: {tokens: 10, cost: null, estimated: true}});
    for (const id of ['c-read', 'c-write']) await finished(t, id, 'stopped', '', {tokens: 10, cost: null, estimated: true});
    await sub(a, 'c-write').and(t.page.locator('[data-status=stopped]')).waitFor(); await close(t); await done(t);
    for (const id of ['c-read', 'c-write']) assert.equal(await sub(a, id).getAttribute('data-status'), 'stopped');
    await sub(a, 'c-read').locator('> .sub-h .sub-t').click(); assert.equal(await sub(a, 'c-grep').getAttribute('data-status'), 'stopped');
    assert.equal(await sub(a, 'c-write').locator('[data-sub-usage]').innerText(), '~10 tokens · cost unknown');
    assert.match(await a.locator('[data-stopped-note]').innerText(), /controller stopped the run and its subagents/); assert.equal(await a.locator('[data-stream-error]').count(), 0);
    assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isVisible()); await view(t); await t.shot('m773-stopped.png');
  }},
  {name: 'm773 sessionless: the parent session from subagent_started is adopted once, noted, and used by the next turn and by Stop', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const stops = []; await fake(t.page).route(['POST /api/sessions/{session}/inject'], r => { stops.push(new URL(r.request().url()).pathname); return json(r, injected(r), 201); });
    await open(t); await ask(t, 'split'); const a = asst(t); await a.waitFor();
    assert.equal((await t.page.evaluate(() => window.__sse.calls))[0].session_id, undefined);
    await task(t, 'c1', 'reader', 'Read'); await started(t, 'c1', 'reader', 'Read', 'ses-m773new'); await a.locator('[data-recording-started]').waitFor();
    assert.match(await a.locator('[data-recording-started]').innerText(), /Recording started with this message\. A subagent needs a recorded session/); assert.equal(await t.page.locator('[data-session-label]').getAttribute('data-bound'), 'ses-m773new');
    await t.page.locator('[data-stop]').click(); await t.page.waitForFunction(() => document.querySelector('[data-stop]')?.textContent === 'Stopping...');
    assert.deepEqual(stops, ['/api/sessions/ses-m773new/inject']); await finished(t, 'c1', 'stopped', ''); await close(t); await done(t);
    await ask(t, 'again'); assert.equal((await t.page.evaluate(() => window.__sse.calls))[1].session_id, 'ses-m773new');
    await task(t, 'c2', 'reader', 'Read'); await started(t, 'c2', 'reader', 'Read', 'ses-m773new'); await finished(t, 'c2', 'done', 'ok'); await ev(t, 'done', DONE('ok')); await done(t);
    assert.equal(await conv(t).locator('[data-recording-started]').count(), 1, 'the note shows on more than the first recorded turn');
  }},
  {name: 'm773 sessionless done: a session_id on the done frame (root session recorded lazily) is adopted the same way', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'hello'); const a = asst(t); await a.waitFor(); await ev(t, 'done', DONE('Hi.', {tool_calls: [], session_id: 'ses-m773root'})); await done(t);
    await a.locator('[data-recording-started]').waitFor(); assert.equal(await t.page.locator('[data-session-label]').getAttribute('data-bound'), 'ses-m773root');
    await ask(t, 'again'); assert.equal((await t.page.evaluate(() => window.__sse.calls))[1].session_id, 'ses-m773root');
  }},
  {name: 'm773 reloaded: a recorded subagent entry shows its usage; the child transcript is read only when expanded; Open session shows it read-only with a link back', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const at = new Date(Date.now() - 60000).toISOString();
    const entry = {id: 'c-read', session_id: 'ses-m773c', agent: 'reader', description: 'Read the docs', status: 'done', result_excerpt: 'The docs say hello.', usage: {tokens: 4200, cost: 0.031}};
    // The controller records no task row for a task that started a child; a refused task (unknown agent) stays a generic row.
    const parent = [{at, role: 'user', text: 'split'}, {at, role: 'tool', text: JSON.stringify({name: 'task', arguments: {agent: 'ghost', prompt: 'Read', description: 'Ghost'}, output: 'error: unknown agent ghost'})},
      {at, role: 'subagent', text: JSON.stringify(entry)}, {at, role: 'subagent', text: JSON.stringify({id: 'c-old', session_id: 'ses-m773o', agent: 'writer', description: 'Left running', status: 'running', result_excerpt: '', usage: null})},
      {at, role: 'assistant', text: 'Reader is done.'}];
    const child = [{at, role: 'user', text: 'Read the docs'}, {at, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'README.md'}, output: '     1\t# Hello\n'})}, {at, role: 'assistant', text: 'The docs say hello.'}];
    const st = await open(t, {chat: {sessions: [H.SESS('ses-m773p', 'Parent chat'), {...H.SESS('ses-m773c', 'Read the docs', 'completed'), agent: 'reader', parent_id: 'ses-m773p'}], transcript: {'ses-m773p': parent, 'ses-m773c': child}}});
    await H.pick(t, 'Record in session', /Parent chat/);
    const s = sub(conv(t), 'c-read'); await s.waitFor(); assert.equal(await conv(t).locator('[data-tool-call=task]').getAttribute('data-status'), 'error', 'the refused task row is hidden');
    assert.equal(await s.getAttribute('data-recorded'), 'true'); assert.equal(await s.getAttribute('data-open'), 'false'); assert.equal(await s.locator('[data-sub-usage]').innerText(), '4.2k tokens · $0.03');
    const old = sub(conv(t), 'c-old'); assert.equal(await old.locator('.spin').count(), 0, 'a recorded running entry spins'); assert.equal(await old.locator('[data-sub-status]').innerText(), 'status unknown');
    assert.ok(!st.gets.includes('transcript ses-m773c'), 'the child transcript was read before the block was expanded');
    await s.locator('.sub-t').focus(); await t.page.keyboard.press('Enter'); await s.locator('[data-sub-transcript] [data-tool-call=read]').waitFor();
    assert.ok(st.gets.includes('transcript ses-m773c')); assert.match(await s.locator('[data-sub-result]').innerText(), /The docs say hello\./);
    await noOverflow(t); await view(t); await t.shot(`m773-reloaded-${t.vpName}.png`);
    await s.locator('[data-sub-open]').click(); const note = t.page.locator('[data-child-session]'); await note.waitFor();
    assert.match(await note.innerText(), /Subagent session: read-only\. Continue in the parent chat\./); assert.ok(await composer(t).isDisabled(), 'the composer takes messages in a child session');
    assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isDisabled()); await noOverflow(t); await t.shot(`m773-child-${t.vpName}.png`);
    await note.locator('[data-open-parent]').click(); await note.waitFor({state: 'detached'}); assert.ok(await composer(t).isEnabled()); await sub(conv(t), 'c-read').waitFor();
    await t.page.reload(); await sub(conv(t), 'c-read').waitFor({timeout: 2000});
  }},
  {name: 'm773 card transcript and Sessions view: subagent entries are blocks there too; Zen counts them; a child session in Sessions is read-only with a parent link', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const p = t.data.projectId, at = '2026-12-01T10:00:00Z';
    const entry = {id: 'c9', session_id: 'ses-m773k', agent: 'tester', description: 'Run the tests', status: 'stopped', result_excerpt: '', usage: {tokens: 900, cost: null}};
    const entries = [{at, role: 'user', text: 'Fix it.'}, {at, role: 'subagent', text: JSON.stringify(entry)}, {at, role: 'assistant', text: 'Stopped.'}];
    const cards = [{id: 'card-m773', project_id: p, title: 'Card with a subagent', body: '', status: 'review', priority: 1, dependencies: [], created_at: at}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/}); fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty; const u = r.request().url(); if (/\/transcript/.test(u)) return json(r, {session: {id: 'ses-m773r', status: 'stopped', created_at: at}, runs: ['ses-m773r'], entries}); if (/\/(events|patch|attempts)$/.test(u)) return json(r, []); if (/\/best-of$/.test(u)) return json(r, null); return json(r, /card-m773$/.test(u) ? cards[0] : {}); }, {url: /\/api\/cards\/card-m773(\/[a-z-]+)?(\?.*)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m773$/});
    H.fakeChat(t, {sessions: [{...H.SESS('ses-m773k', 'Run the tests', 'stopped'), agent: 'tester', parent_id: 'ses-m773r'}, H.SESS('ses-m773r', 'card run', 'stopped')], transcript: {'ses-m773k': [{at, role: 'assistant', text: 'Running.'}], 'ses-m773r': entries}});
    fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []));
    await t.open({view: 'board'}); await t.openDrawer('Card with a subagent'); await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]'); const s = sub(tr, 'c9'); await s.waitFor();
    assert.equal(await s.getAttribute('data-status'), 'stopped'); assert.equal(await s.locator('[data-sub-usage]').innerText(), '900 tokens · cost unknown');
    await s.locator('.sub-t').click(); await s.locator('[data-sub-transcript]').getByText('Running.').waitFor(); await tr.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m773-card-${t.vpName}.png`);
    await tr.locator('[data-zen-toggle]').click(); const line = tr.locator('[data-zen-work]'); await line.waitFor(); assert.match((await line.locator('[data-zen-label]').innerText()).replace(/\s+/g, ' '), /^Worked · 1 subagent$/); await tr.locator('[data-zen-toggle]').click();
    await s.locator('.sub-t').click(); await s.locator('[data-sub-open]').waitFor();
    // Open session leads to the Sessions view. A stopped child has no guidance controls.
    await s.locator('[data-sub-open]').click(); const note = t.page.locator('[data-child-session]'); await note.waitFor();
    assert.match(await note.innerText(), /Subagent transcript: read-only/); assert.equal(await t.page.getByRole('button', {name: 'Steer', exact: true}).count(), 0);
    await note.locator('[data-open-parent]').click(); const list = t.page.locator('ol.transcript'); await sub(list, 'c9').waitFor();
    await noOverflow(t); await t.shot(`m773-sessions-${t.vpName}.png`);
  }},
  {name: 'm773 @agent completion: @ lists the project and global agents (not the orchestrator) with their description before the tools; keyboard picks one; the text is sent as typed', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const AG = (name, scope, extra = {}) => ({name, soul_md: '', system_prompt: '', model: '', tool_allow: [], scope, ...extra});
    H.fakeAgents(t, {globals: [AG('reader', 'global', {system_prompt: 'You read files and report.'}), AG('orchestrator', 'global')], projects: {[t.data.projectId]: [AG('release-bot', {project: t.data.projectId}, {model: 'small'})]}});
    await open(t); await composer(t).fill('@re'); const list = H.sugg(t, 'Agents and tools'); await list.waitFor();
    const opts = (await list.locator('[role=option]').allInnerTexts()).map(x => x.replace(/\s+/g, ' ').trim());
    assert.match(opts[0], /^@reader agent You read files and report\.$/); assert.match(opts[1], /^@release-bot agent model small$/); assert.ok(opts.slice(2).every(o => / tool /.test(o + ' ')), JSON.stringify(opts));
    assert.ok(!opts.some(o => /orchestrator/.test(o)), 'the orchestrator is offered'); await noOverflow(t); await t.shot(`m773-mention-${t.vpName}.png`);
    await t.page.keyboard.press('ArrowDown'); assert.equal(await list.locator('[aria-selected=true]').innerText().then(s => s.split('\n')[0]), '@release-bot');
    await t.page.keyboard.press('Enter'); assert.equal(await composer(t).inputValue(), '@release-bot '); await t.page.keyboard.type('tag v1');
    await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => window.__sse.calls.length === 1);
    assert.equal((await t.page.evaluate(() => window.__sse.calls))[0].input, '@release-bot tag v1');
  }},
  {name: 'm773 at 360px: long agent names, descriptions and results wrap inside the blocks with no sideways scroll', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'wide'); const a = asst(t); await a.waitFor(); const L = 'very-long-agent-name-'.repeat(6), D = 'Describe ' + 'everything '.repeat(30);
    await task(t, 'w1', L, D); await started(t, 'w1', L, D); await subEv(t, 'w1', 'tool_call', {id: 'q', name: 'read', arguments: {path: 'deep/'.repeat(40) + 'x.rs'}});
    await finished(t, 'w1', 'done', 'z'.repeat(400), {tokens: 1234567, cost: 12.5}); await ev(t, 'done', DONE('ok')); await done(t);
    const s = sub(a, 'w1'); await s.locator('.sub-t').click(); await s.locator('[data-sub-result]').waitFor();
    await noOverflow(t); const w = await t.page.evaluate(() => { const c = document.querySelector('.chat'); return c.scrollWidth - c.clientWidth; }); assert.ok(w <= 1, 'the conversation scrolls sideways: ' + w);
    const right = await s.evaluate(e => e.getBoundingClientRect().right); assert.ok(right <= 361, 'the block leaves the viewport: ' + right);
    await view(t); await t.shot('m773-360.png');
  }}
]);
