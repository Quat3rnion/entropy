// M7.29: Zen mode. One stored browser setting (ui.zen) shows only the answers; each run of thinking and tool calls becomes one collapsed line
// ("Worked · 2 tools · thought <1s") that expands to the usual rows. Approvals, errors, Model busy and Stop stay visible. Card and session
// transcripts follow the same setting. The stream is fed one event at a time through window.__sse (as in m726/m728); transcripts are mocked
// with page.route. Writes stay blocked.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm729');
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
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
// Zen on before the app reads its preferences (the harness seeds the same key with the board mode).
const ZEN_ON = () => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); if (!('zen' in v)) localStorage.setItem(k, JSON.stringify({...v, zen: true})); } catch {} };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function open(t, {zen = false, chat = {}} = {}) { await t.page.addInitScript(STREAM); if (zen) await t.page.addInitScript(ZEN_ON); H.fakeChat(t, chat); await chatOpen(t); }
async function ask(t, text) {
  await t.page.evaluate(() => { if (window.__sse) window.__sse.ctl = null; }); // a later turn must wait for its own stream
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], ...extra});
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));
const toggle = t => t.page.locator('.c-head [data-zen-toggle]');
const label = g => g.locator('[data-zen-label]').innerText().then(s => s.replace(/\s+/g, ' ').trim());
const stored = t => t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2') || '{}').zen);
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));

// One turn: thinking, two tools (the second fails), an answer, another tool, the final answer.
async function feed(t) {
  await ev(t, 'thinking', 'Plan the read.');
  await ev(t, 'tool_call', {id: 'r', name: 'read', arguments: {path: 'src/lib.rs'}}); await ev(t, 'tool_result', {id: 'r', name: 'read', output: '     1\tfn main() {}\n', truncated: false});
  await ev(t, 'tool_call', {id: 'g', name: 'grep', arguments: {pattern: 'todo'}}); await ev(t, 'tool_result', {id: 'g', name: 'grep', output: 'error: bad pattern', truncated: false});
  await ev(t, 'delta', 'First I looked at **lib.rs**.');
  await ev(t, 'tool_call', {id: 's', name: 'managed_shell', arguments: {command: 'cargo test -q'}}); await ev(t, 'tool_result', {id: 's', name: 'managed_shell', output: 'exit 0 applied [] denied []\nok\n', truncated: false});
  await ev(t, 'delta', 'All tests pass.');
  await ev(t, 'done', DONE('All tests pass.')); await done(t);
}

module.exports = suite('m729', [
  {name: '5.08 completing a tool preserves the focused Raw output', needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await open(t); await ask(t, 'Inspect both files');
    await ev(t, 'tool_call', {id: 'a', name: 'read', arguments: {path: 'first.txt'}});
    await ev(t, 'tool_result', {id: 'a', name: 'read', output: 'First file'});
    await ev(t, 'tool_call', {id: 'b', name: 'grep', arguments: {pattern: 'word'}});
    const row = asst(t).locator('[data-tool-call=grep]');
    await row.locator('summary').first().press('Enter');
    await row.locator('[data-raw-toggle]').press('Enter');
    const output = row.locator('[data-raw-output]');
    await output.focus();
    await ev(t, 'tool_result', {id: 'b', name: 'grep', output: Array.from({length: 200}, (_, i) => `second.txt:${i + 1}: word`).join('\n')});
    await t.page.waitForFunction(() => document.querySelector('[data-tool-call=grep]')?.dataset.status === 'done');
    assert(await output.isVisible() && await output.evaluate(el => el === document.activeElement), 'completion hid the focused output');
    await t.page.keyboard.press('ArrowDown');
    await t.page.waitForFunction(() => document.activeElement.matches('[data-raw-output]') && document.activeElement.scrollTop > 0);
  }},
  {name: 'Chat workspace: starters fill without sending and completed tools fold separately from errors and replies', viewports: ['desktop','laptop','mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await open(t);
    const box = composer(t);
    await t.shot(`chat-empty-${t.vpName}.png`);
    await ask(t, 'What changed in the scheduler?');
    for (const [id, name, args] of [['a','git_status',{}], ['b','read',{path:'src/scheduler.rs'}], ['c','grep',{pattern:'lease'}]]) {
      await ev(t, 'tool_call', {id, name, arguments: args});
      await ev(t, 'tool_result', {id, name, output: id === 'c' ? 'error: bad pattern' : 'ok', truncated: false});
    }
    const reply = 'The **scheduler** now retries expired jobs. The search failed, so I could not verify lease handling.';
    await ev(t, 'delta', reply); await ev(t, 'done', DONE(reply)); await done(t);
    await asst(t).locator('strong').first().waitFor();
    await t.shot(`chat-tools-${t.vpName}.png`);
    const group = asst(t).locator('[data-tool-group]');
    assert.equal(await group.count(), 1);
    const toggle = group.getByRole('button', {name: /2 tool calls/});
    assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(await group.locator('[data-tool-call]:visible').count(), 0);
    assert.ok(await asst(t).locator('[data-tool-call=grep][data-status=error]').isVisible());
    assert.ok(await asst(t).locator('strong').isVisible());
    await noOverflow(t); await t.shot(`chat-folded-${t.vpName}.png`);
    await toggle.press('Space');
    assert.equal(await group.locator('[data-tool-call]:visible').count(), 2);
    const tool = group.locator('[data-tool-call=read]');
    await tool.locator('summary').first().press('Enter');
    await tool.locator('[data-raw-toggle]').press('Enter');
    await tool.locator('[data-raw-output]').focus();
    assert(await tool.locator('[data-raw-output]').evaluate(el => el === document.activeElement));
    await t.page.reload(); await box.waitFor();
    const starter = conv(t).getByRole('button', {name: 'Plan next steps'});
    await starter.press('Enter');
    assert.match(await box.inputValue(), /next steps/i);
    assert.ok(await box.evaluate(el => document.activeElement === el));
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 0);
    await box.fill('An unfinished draft');
    assert.ok(await starter.isDisabled());
    assert.equal(await box.inputValue(), 'An unfinished draft');
  }},
  {name: 'm729 toggle: Zen is off by default, persists across a reload, works by keyboard and from the palette', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const z = toggle(t);
    assert.equal(await z.getAttribute('aria-pressed'), 'false'); assert.equal(await z.innerText(), 'Zen');
    await z.focus(); await t.page.keyboard.press('Space'); assert.equal(await z.getAttribute('aria-pressed'), 'true'); assert.equal(await stored(t), true);
    await t.page.reload(); await composer(t).waitFor(); assert.equal(await toggle(t).getAttribute('aria-pressed'), 'true', 'Zen did not survive a reload');
    await noOverflow(t); await t.shot(`m729-header-${t.vpName}.png`);
    await H.headControl(t, '[data-zen-toggle]');
    const head = await t.page.locator(t.vpName === 'mobile' ? '[data-more-pop]' : '.c-head').boundingBox(), zb = await toggle(t).boundingBox(); assert.ok(zb.x + zb.width <= t.vp.width, 'the toggle leaves the viewport'); assert.ok(zb.y >= head.y && zb.y + zb.height <= head.y + head.height + 1, 'the toggle is not in the header row');
    await toggle(t).focus(); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.querySelector('.c-head [data-zen-toggle]')?.getAttribute('aria-pressed') === 'false'); assert.equal(await stored(t), false);
    if (t.vpName === 'desktop') {
      await t.page.keyboard.press('Control+k'); await t.page.getByRole('combobox', {name: 'Command'}).fill('zen');
      assert.match(await t.page.locator('#pal-list').innerText(), /Turn Zen mode on/); await t.page.keyboard.press('Enter');
      assert.equal(await toggle(t).getAttribute('aria-pressed'), 'true'); assert.equal(await stored(t), true);
    }
  }},
  {name: 'm729 zen chat: only the answers and one line per run of work; Working… while streaming; an error tints the line; expanding shows the rows in order with Raw', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {zen: true}); await ask(t, 'check'); const a = asst(t); await a.waitFor();
    await ev(t, 'thinking', 'Plan the read.'); await ev(t, 'tool_call', {id: 'r', name: 'read', arguments: {path: 'src/lib.rs'}});
    const g1 = a.locator('[data-zen-work]').first(); await g1.locator('[data-zen-label]', {hasText: '1 tool'}).waitFor();
    assert.equal(await g1.getAttribute('data-live'), 'true'); assert.match(await label(g1), /^Working… · 1 tool · thought/); assert.equal(await g1.locator('.spin').count(), 1, 'no spinner while working');
    assert.equal(await a.locator('[data-waiting]').count(), 0, 'Waiting for the model shows beside Working…'); assert.equal(await a.locator('[data-tool-call], [data-thinking]').count(), 0, 'rows are visible in Zen');
    await view(t); await t.shot(`m729-working-${t.vpName}.png`);
    await ev(t, 'tool_result', {id: 'r', name: 'read', output: '     1\tfn main() {}\n', truncated: false});
    assert.equal(await g1.getAttribute('data-live'), 'true', 'between two steps the line stays live while the turn streams');
    await ev(t, 'tool_call', {id: 'g', name: 'grep', arguments: {pattern: 'todo'}}); await ev(t, 'tool_result', {id: 'g', name: 'grep', output: 'error: bad pattern', truncated: false});
    await ev(t, 'delta', 'First I looked at **lib.rs**.'); await t.page.waitForFunction(() => document.querySelector('[data-zen-work]')?.dataset.live === 'false');
    await ev(t, 'tool_call', {id: 's', name: 'managed_shell', arguments: {command: 'cargo test -q'}}); await ev(t, 'tool_result', {id: 's', name: 'managed_shell', output: 'exit 0 applied [] denied []\nok\n', truncated: false});
    await ev(t, 'delta', 'All tests pass.'); await ev(t, 'done', DONE('All tests pass.')); await done(t);
    const groups = a.locator('[data-zen-work]'); assert.equal(await groups.count(), 2);
    assert.match(await label(groups.nth(0)), /^Worked · 2 tools · thought (<1s|\d+s) · 1 error$/); assert.equal(await label(groups.nth(1)), 'Worked · 1 tool');
    assert.equal(await groups.nth(0).getAttribute('data-tone'), 'bad'); assert.equal(await groups.nth(1).getAttribute('data-tone'), null);
    const red = await groups.nth(0).locator('.zen-t').evaluate(e => getComputedStyle(e).color), bad = await t.page.evaluate(() => { const s = document.createElement('span'); s.style.color = 'var(--bad)'; document.body.append(s); const c = getComputedStyle(s).color; s.remove(); return c; });
    assert.equal(red, bad, 'the error line is not in the error tone');
    // Only the answer text, as Markdown, and the two lines. No model chip and no visible time; the role keeps them in its title.
    const order = await a.locator('.m-body > *').evaluateAll(es => es.map(e => ('zenWork' in e.dataset ? 'work' : 'answer' in e.dataset ? 'text' : e.tagName.toLowerCase())));
    assert.deepEqual(order, ['work', 'text', 'work', 'text']); assert.equal(await a.locator('strong').innerText(), 'lib.rs');
    assert.equal(await a.locator('[data-model]').count(), 0, 'the model chip shows in Zen'); assert.equal(await a.locator('.m-head time.faint').count(), 0, 'the time shows in Zen'); assert.equal(await a.locator('.m-head time.sr').count(), 1, 'screen readers lost the time');
    assert.match(await a.locator('.m-role').getAttribute('title'), /Halogen:halogen-v2-abliterated/);
    assert.equal(await conv(t).locator('.msg[data-role=user] .m-body').innerText(), 'check', 'the user message changed');
    await noOverflow(t); await view(t); await t.shot(`m729-zen-on-${t.vpName}.png`);
    // Expand by keyboard: the thinking block and both rows, in order; Raw is still opt-in.
    const btn = groups.nth(0).locator('.zen-t'); await btn.focus(); await t.page.keyboard.press('Enter'); assert.equal(await btn.getAttribute('aria-expanded'), 'true');
    const body = groups.nth(0).locator('.zen-b'); assert.deepEqual(await body.locator(':scope > *').evaluateAll(es => es.map(e => e.dataset.toolCall ?? ('thinking' in e.dataset ? 'thinking' : e.className))), ['thinking', 'read', 'grep']);
    const g = body.locator('[data-tool-call=grep]'); assert.equal(await g.getAttribute('data-status'), 'error'); await g.locator('summary').click();
    assert.ok(await g.locator('[data-raw]').isHidden(), 'Raw data is visible before Raw'); await g.locator('[data-raw-toggle]').click(); assert.match(await g.locator('[data-raw-args]').innerText(), /"pattern": "todo"/);
    await noOverflow(t); const w = await t.page.evaluate(() => { const c = document.querySelector('.chat'); return c.scrollWidth - c.clientWidth; }); assert.ok(w <= 1, 'the conversation scrolls sideways: ' + w);
    await groups.nth(0).scrollIntoViewIfNeeded(); await t.shot(`m729-zen-expanded-${t.vpName}.png`);
    await t.page.keyboard.press('Shift+Tab'); for (let i = 0; i < 12 && !(await btn.evaluate(e => e === document.activeElement)); i++) await t.page.keyboard.press('Shift+Tab');
    await t.page.keyboard.press('Space'); assert.equal(await btn.getAttribute('aria-expanded'), 'false'); assert.equal(await body.locator('[data-tool-call]').count(), 0);
  }},
  {name: 'm729 zen off: the turn renders exactly as before; turning Zen on and off again restores the same DOM', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'check'); const a = asst(t); await a.waitFor(); await feed(t);
    assert.equal(await a.locator('[data-zen-work]').count(), 0); assert.deepEqual(await a.locator('[data-tool-call]').evaluateAll(es => es.map(e => e.dataset.toolCall)), ['read', 'grep', 'managed_shell']);
    assert.equal(await a.locator('[data-thinking]').count(), 1); assert.equal(await a.locator('[data-model]').innerText(), 'model Halogen:halogen-v2-abliterated'); assert.ok(await a.locator('.m-head time').isVisible());
    assert.ok(await conv(t).locator('.msg[data-role=user] .m-head .mono').isVisible(), 'the turn number is gone with Zen off');
    await noOverflow(t); await view(t); await t.shot(`m729-zen-off-${t.vpName}.png`);
    const html = () => conv(t).evaluate(e => e.innerHTML.replace(/ (id|aria-controls)="[^"]*"/g, ''));
    const before = await html(); await toggle(t).click(); assert.equal(await a.locator('[data-zen-work]').count(), 2); await (await H.headControl(t, '[data-zen-toggle]')).click();
    assert.equal(await html(), before, 'Zen off does not restore the earlier rendering');
  }},
  {name: 'm729 zen keeps blocking and failure states visible: approval cards, Model busy, stream errors and Stop', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {zen: true}); await ask(t, 'run'); let a = asst(t); await a.waitFor();
    await ev(t, 'tool_call', {id: 'c0', name: 'read', arguments: {path: 'a.rs'}}); await ev(t, 'tool_result', {id: 'c0', name: 'read', output: 'x', truncated: false});
    await ev(t, 'approval', {id: 'c1', name: 'managed_shell', request_id: 'apr-m729', arguments: {command: 'rm -rf build'}});
    const c = a.locator('[data-chat-approval=apr-m729]'); await c.waitFor(); assert.ok(await c.isVisible(), 'the approval is hidden in Zen');
    assert.ok(await c.locator('[data-approve]').isVisible() && await c.locator('[data-deny]').isVisible()); assert.equal(await a.locator('[data-zen-work]').count(), 1);
    assert.deepEqual(await a.locator('.m-body > *').evaluateAll(es => es.slice(0, 2).map(e => ('zenWork' in e.dataset ? 'work' : 'chatApproval' in e.dataset ? 'approval' : e.tagName))), ['work', 'approval']);
    await view(t); await t.shot('m729-approval.png');
    await ev(t, 'error', 'provider stream reset'); await a.locator('[data-stream-error]').waitFor(); assert.ok(await a.locator('[data-stream-error]').isVisible());
    // Model busy
    await ask(t, 'busy'); a = asst(t); const msg = 'provider Local (prv-1) is at its concurrency limit (2); the request was not started';
    await ev(t, 'done', {text: 'Model busy: ' + msg, error: msg, actions: [], commands: [], skills: [], tool_calls: []}); await t.page.locator('[data-model-busy]').last().waitFor();
    assert.ok(await t.page.locator('[data-model-busy] [data-chat-busy]').last().isVisible());
    // Stop: the pending call folds into the line; the stopped badge and note stay.
    await ask(t, 'stop me'); a = asst(t); await a.waitFor(); await ev(t, 'tool_call', {id: 'p', name: 'read', arguments: {path: 'b.rs'}}); await a.locator('[data-zen-work][data-live=true]').waitFor();
    await t.page.locator('[data-stop]').click(); await a.locator('[data-stopped-note]').waitFor(); assert.ok(await a.locator('[data-stream-state=stopped]').isVisible());
    assert.equal(await a.locator('[data-zen-work]').getAttribute('data-live'), 'false'); await view(t); await t.shot('m729-states.png');
  }},
  {name: 'm729 recorded chat in zen: tool rows before an answer fold into one line', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const at = new Date(Date.now() - 60000).toISOString();
    const entries = [{at, role: 'user', text: 'board?'}, {at, role: 'tool', text: JSON.stringify({name: 'board_inspect', arguments: {}, output: '0 cards'})},
      {at, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'x'}, output: 'error: no such file'})}, {at, role: 'assistant', text: 'The board is **empty**.'}];
    await open(t, {zen: true, chat: {sessions: [H.SESS('ses-m729', 'Recorded zen')], transcript: {'ses-m729': entries}}}); await H.pick(t, 'Record in session', /Recorded zen/);
    const m = conv(t).locator('.msg[data-source=transcript][data-role=assistant]'); await m.waitFor();
    assert.equal(await m.locator('[data-tool-call]').count(), 0); assert.equal(await label(m.locator('[data-zen-work]')), 'Worked · 2 tools · 1 error'); assert.equal(await m.locator('strong').innerText(), 'empty');
    await m.locator('.zen-t').click(); assert.deepEqual(await m.locator('[data-tool-call]').evaluateAll(es => es.map(e => e.dataset.toolCall)), ['board_inspect', 'read']);
  }},
  {name: 'm729 a glob miss renders without errors in recorded Chat and card transcripts', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const card = t.data.cards.find(c => c.status !== 'archived');
    const session = 'ses-m729-glob', pattern = 'src/**/missing*.rs', at = '2026-12-01T10:00:00Z';
    const output = `No files match "${pattern}". Use ** across directories, * and ? within a segment.`;
    const recorded = H.SESS(session, 'Find a missing file', 'completed');
    const entries = [{at, role: 'user', text: 'Find a file.'},
      {at, role: 'tool', text: JSON.stringify({name: 'glob', arguments: {pattern}, output})},
      {at, role: 'assistant', text: 'No results.'}];
    const errors = [];
    t.page.on('pageerror', error => errors.push(error.message));
    t.page.on('console', msg => { if (msg.type() === 'error' && !msg.text().startsWith('Failed to load resource')) errors.push(msg.text()); });
    H.fakeChat(t, {sessions: [recorded], transcript: {[session]: entries}});
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {
      session: {...recorded, project: t.data.projectId}, runs: [session], entries,
    }), {url: `**/api/cards/${card.id}/transcript`});
    async function check(where) {
      const row = where.locator('[data-tool-call="glob"]');
      await row.locator('summary').waitFor({timeout: 4000}).catch(error => { throw new Error(`${error.message}\nBrowser errors: ${errors.join('; ')}`); });
      assert.match(await row.locator('summary').innerText(), /No files match/);
      assert.doesNotMatch(await row.locator('summary').innerText(), /\b1 file\b/);
      await row.locator('summary').press('Enter');
      await row.getByText(output, {exact: true}).waitFor();
      assert.deepEqual(errors, []);
    }
    await H.chatOpen(t);
    await H.pick(t, 'Record in session', /Find a missing file/);
    await check(H.conv(t));
    await t.go('board');
    await t.openDrawer(card.title);
    await t.inspect('Execution'); const transcript = t.page.locator('[data-card-transcript]');
    await transcript.locator('[data-transcript-count]').waitFor();
    if ((await transcript.getAttribute('open')) === null) await transcript.locator(':scope > summary').click();
    await check(transcript);
  }},
  {name: 'm729 card transcript and Sessions follow the same setting; each place can change it', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await t.page.addInitScript(ZEN_ON);
    const p = t.data.projectId, at = '2026-12-01T10:00:00Z';
    const cards = [{id: 'card-m729-ran', project_id: p, title: 'Card in zen', body: '', status: 'review', priority: 1, dependencies: [], created_at: at}];
    const S = {id: 'ses-m729-run', agent: 'coder', project: p, profile_id: 'general', goal: 'card run', status: 'completed', created_at: at, updated_at: at};
    const entries = [{at, role: 'user', text: 'Fix the login form.'}, {at, role: 'assistant', text: 'I will read the **form** first.'},
      {at, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'web/login.svelte'}, output: '     1\t<form>\n'})},
      {at, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'npm test'}, output: 'error: exit 1'})},
      {at, role: 'tool', text: 'legacy plain output'},
      {at, role: 'tool_approval', text: JSON.stringify({request_id: 'apr-history', name: 'bash', arguments: {command: 'check later'}, state: 'denied'})},
      {at, role: 'assistant', text: 'Done.'}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty; const u = r.request().url(); return json(r, /\/(events|patch|attempts)$/.test(u) ? [] : u.endsWith('card-m729-ran') ? cards[0] : u.endsWith('/best-of') ? null : {}); }, {url: /\/api\/cards\/card-m729-ran(\/[a-z-]+)?$/}); // a card with no best-of batch reads null, as the controller answers
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m729-ran$/});
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {session: S, runs: [S.id], entries}), {url: /\/api\/cards\/card-m729-ran\/transcript(\?.*)?$/});
    await t.open({view: 'board'}); await t.openDrawer('Card in zen');
    await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]'); await tr.locator('[data-transcript-count]').waitFor();
    if ((await tr.getAttribute('open')) === null) await tr.locator(':scope > summary').click();
    const decided = tr.locator('[data-card-approval=apr-history]');
    await decided.locator('summary').waitFor();
    assert.match(await decided.locator('summary').innerText(), /bash[\s\S]*denied/);
    assert.equal(await decided.getByLabel('Command', {exact: true}).isVisible(), false);
    await decided.locator('summary').press('Space');
    assert.equal(await decided.getByLabel('Command', {exact: true}).innerText(), 'check later');
    const zt = tr.locator('[data-zen-toggle]'); assert.equal(await zt.getAttribute('aria-pressed'), 'true');
    assert.equal(await tr.locator('[data-tool-call]').count(), 0); assert.equal(await tr.locator('[data-zen-work]').count(), 1); assert.equal(await label(tr.locator('[data-zen-work]')), 'Worked · 3 tools · 1 error');
    assert.equal(await tr.locator('[data-zen-work]').getAttribute('data-tone'), 'bad'); assert.equal(await tr.locator('.ctr-msg strong').innerText(), 'form'); assert.equal(await tr.locator('.ctr-msg').count(), 3);
    await tr.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m729-card-on-${t.vpName}.png`);
    await tr.locator('.zen-t').click(); assert.deepEqual(await tr.locator('[data-tool-call]').evaluateAll(es => es.map(e => e.dataset.toolCall)), ['read', 'managed_shell', 'unknown']);
    await zt.focus(); await t.page.keyboard.press('Enter'); assert.equal(await zt.getAttribute('aria-pressed'), 'false'); assert.equal(await stored(t), false);
    assert.equal(await tr.locator('[data-zen-work]').count(), 0); assert.equal(await tr.locator('[data-tool-call]').count(), 3); await tr.scrollIntoViewIfNeeded(); await t.shot(`m729-card-off-${t.vpName}.png`);
    await zt.click(); assert.equal(await stored(t), true);
    // Sessions view, same setting.
    H.fakeChat(t, {sessions: [H.SESS('ses-m729s', 'Session in zen', 'completed')], transcript: {'ses-m729s': [{at, role: 'user', text: 'status?'},
      {at, role: 'tool', text: JSON.stringify({name: 'git_status', arguments: {}, output: ' M src/lib.rs\n'})}, {at, role: 'tool', text: 'old plain output'},
      {at, role: 'tool_approval', text: JSON.stringify({request_id: 'apr-session', name: 'bash', arguments: {command: 'git status'}, state: 'approved', remembered: true})},
      {at, role: 'assistant', text: 'One file changed.'}]}});
    fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []), {url: /\/api\/sessions\/ses-m729s\/injections$/});
    if (t.vp.width <= 760) await t.page.getByRole('button', {name: 'Close inspector'}).click().catch(() => {});
    await t.go('sessions'); await t.page.getByRole('button', {name: /Session in zen/}).first().click();
    const list = t.page.locator('ol.transcript'); await list.locator('[data-zen-work]').waitFor();
    const st = t.page.locator('section[aria-labelledby=tr-h] [data-zen-toggle]'); assert.equal(await st.getAttribute('aria-pressed'), 'true');
    assert.equal(await label(list.locator('[data-zen-work]')), 'Worked · 2 tools'); assert.equal(await list.locator('[data-tool-call]').count(), 0); assert.match(await list.innerText(), /One file changed\./);
    assert.match(await list.locator('[data-card-approval=apr-session] summary').innerText(), /approved.*remembered/);
    await list.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m729-sessions-on-${t.vpName}.png`);
    await st.click(); assert.equal(await list.locator('[data-tool-call]').count(), 2); assert.equal(await stored(t), false); await t.shot(`m729-sessions-off-${t.vpName}.png`);
  }},

  // ---------- queued items (backend 82cfdfa): each provider's items in drain order, named, with a two-step Cancel ----------
  {name: 'm729 queue: items are listed oldest first with kind, a resolved name, the project and a relative time; Cancel is two-step, calls DELETE /api/queue/:id and reloads', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const p = t.data.projectId, old = new Date(Date.now() - 3 * 3600e3).toISOString(), mid = new Date(Date.now() - 20 * 60e3).toISOString(), now = new Date(Date.now() - 30e3).toISOString();
    const P1 = {id: 'prv-q1', name: 'Main', kind: 'hosted', model: 'm', models: ['m'], endpoint: 'https://m.example/v1', protocol: 'openai', auth: {type: 'none'}, enabled: true};
    fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], r => (r.request().url().endsWith('/auth') ? json(r, {status: 'present'}) : json(r, [P1, P2])), {url: /\/api\/providers(\/[^/]+\/auth)?$/});
    const st = {deletes: [], gets: 0, items: [
      {id: 'q-1', provider_id: P1.id, kind: 'schedule', target_id: 'sch-prompt', project_id: p, enqueued_at: old},
      {id: 'q-2', provider_id: P1.id, kind: 'schedule', target_id: 'sch-card', project_id: p, enqueued_at: mid},
      {id: 'q-3', provider_id: P1.id, kind: 'schedule', target_id: 'sch-gone', project_id: 'prj-elsewhere99', enqueued_at: now}]};
    const P2 = {...P1, id: 'prv-q2', name: 'Spare'}, other = [{id: 'q-9', provider_id: P2.id, kind: 'card', target_id: 'card-far', project_id: 'prj-broken0001', enqueued_at: now}];
    fake(t.page).route(['GET /api/queue', 'DELETE /api/queue/{id}'], r => {
      const m = r.request().method(), u = new URL(r.request().url());
      if (m === 'DELETE') { const id = decodeURIComponent(u.pathname.split('/').pop()); st.deletes.push(id); if (id === 'q-3') return json(r, {error: 'queue store is locked'}, 500); st.items = st.items.filter(i => i.id !== id); return json(r, {id, removed: true}); }
      if (u.pathname.endsWith('/queue')) { st.gets++; return json(r, [{provider_id: P1.id, depth: st.items.length, items: st.items}, {provider_id: P2.id, depth: other.length, items: other}]); }
      return r.fallback();
    });
    fake(t.page).route(['GET /api/schedules'], r => json(r, [{id: 'sch-prompt', project_id: p, target: {type: 'prompt', text: 'Summarise the review lane for the standup'}, kind: {type: 'daily', time: '09:00'}, enabled: true},
      {id: 'sch-card', project_id: p, card_id: 'card-m729q', target: {type: 'card', id: 'card-m729q'}, kind: {type: 'daily', time: '10:00'}, enabled: true}]));
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [{id: 'card-m729q', project_id: p, title: 'Nightly dependency audit', body: '', status: 'ready', priority: 1, dependencies: [], created_at: '2026-12-01T10:00:00Z'}]), {url: new RegExp(`/api/projects/${p}/cards$`)});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, {error: 'card store is locked'}, 500), {url: /\/api\/projects\/prj-broken0001\/cards$/});
    await H.cc(t, 'Providers'); const q = t.page.locator('[data-queued-work]'); await q.locator('[data-queue-item]').first().waitFor(); await q.locator('[data-queue-item="q-1"] [data-queue-name]:text("Summarise")').waitFor();
    assert.deepEqual(await q.locator('[data-queue-row="prv-q1"] [data-queue-item]').evaluateAll(es => es.map(e => e.dataset.queueItem)), ['q-1', 'q-2', 'q-3'], 'not in drain order');
    const it = id => q.locator(`[data-queue-item="${id}"]`), txt = (id, sel) => it(id).locator(sel).innerText().then(s => s.trim());
    assert.equal(await txt('q-1', '[data-queue-kind]'), 'scheduled prompt'); assert.equal(await txt('q-1', '[data-queue-name]'), '\u201cSummarise the review lane for the standup\u201d');
    assert.equal(await txt('q-2', '[data-queue-kind]'), 'scheduled card'); assert.equal(await txt('q-2', '[data-queue-name]'), 'Nightly dependency audit');
    assert.equal(await txt('q-3', '[data-queue-name]'), 'A schedule that no longer exists'); assert.ok(!/sch-gone/.test(await txt('q-3', '[data-queue-name]')), 'a raw id is the main label');
    assert.notEqual(await txt('q-1', '[data-queue-project]'), p, 'the project shows as a raw id'); assert.match(await txt('q-1', '[data-queue-at]'), /^3h ago$/);
    assert.equal(await q.locator('[data-queue-total]').innerText(), '4'); assert.equal(await q.locator('[data-queue-legacy]').count(), 0);
    const ce = q.locator('[data-queue-cards-error]'); await ce.waitFor(); assert.match(await ce.innerText(), /card store is locked/); assert.equal(await ce.getAttribute('role'), 'alert'); assert.ok(!/elsewhere/.test(await ce.innerText()), 'cards were read for a project no card item needs');
    assert.equal(await txt('q-9', '[data-queue-name]'), 'A card whose title is not loaded'); assert.equal(await txt('q-9', 'code'), 'far'); assert.match(await txt('q-1', '.qw-meta'), / · queued 3h ago$/);
    await noOverflow(t); await q.scrollIntoViewIfNeeded(); await t.shot(`m729-queue-${t.vpName}.png`);
    // Two steps, by keyboard: the first press arms, the second sends DELETE; the list reloads.
    const b = it('q-2').getByRole('button', {name: 'Cancel'}); await b.focus(); await t.page.keyboard.press('Enter'); assert.equal(await it('q-2').locator('.btn').innerText(), 'Confirm cancel'); assert.deepEqual(st.deletes, [], 'one press deleted');
    const gets = st.gets; await t.page.keyboard.press('Enter'); await it('q-2').waitFor({state: 'detached'});
    assert.deepEqual(st.deletes, ['q-2']); assert.ok(st.gets > gets, 'the queue was not read again'); assert.match(await q.locator('[data-queue-cancel-result]').innerText(), /Cancelled Nightly dependency audit\./);
    // A refused cancel shows the controller's error at the row.
    await it('q-3').getByRole('button', {name: 'Cancel'}).click(); await it('q-3').getByRole('button', {name: 'Confirm cancel'}).click();
    const e = it('q-3').locator('[data-row-error]'); await e.waitFor(); assert.match(await e.innerText(), /queue store is locked/); assert.equal(await it('q-3').count(), 1);
    // Last item gone: the empty state.
    await it('q-1').getByRole('button', {name: 'Cancel'}).click(); await it('q-1').getByRole('button', {name: 'Confirm cancel'}).click(); await it('q-1').waitFor({state: 'detached'});
    st.items = []; other.length = 0; await q.locator('[data-queue-refresh]').click(); await q.locator('[data-queue-empty]').waitFor(); await noOverflow(t); await t.shot(`m729-queue-empty-${t.vpName}.png`);
  }}
]);
