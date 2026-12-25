// M7.27: transcript-first chat and context meters. The chat header is one row with no form fields, the transcript takes the rest of the
// height, and the composer is one bordered surface whose toolbar holds the model and route picker, attach, active skill chips, the context
// meter and Send. The meter reads GET /api/context (mocked here, except in the live test) and follows `event: context` on the stream, which
// is fed one event at a time through window.__sse as in m726. The board reads GET /api/projects/:id/context once (mocked) and shows a
// compact meter only on measured cards; the inspector shows a Context row. Writes stay blocked; nothing reaches the controller's chat.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm727');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, aborted: 0, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { window.__sse.aborted++; try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const NOW = new Date(Date.now() - 3 * 60000).toISOString();
const SNAP = (tokens, window = 262144, extra = {}) => ({scope: 'chat', scope_id: 'x', model: 'halogen-v2-abliterated', tokens, window, estimated: false, compactions: 0, recorded_at: NOW, ...extra});
const PROV = {id: 'prv-h', name: 'Halogen', kind: 'local', enabled: true, protocol: 'openai', endpoint: 'http://h/v1', auth: {type: 'none'}, model: 'halogen-v2-abliterated', models: ['halogen-v2-abliterated', 'decider-0.8b'],
  context_windows: {'halogen-v2-abliterated': 262144, 'decider-0.8b': 8192}};
const ROUTES = [{key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-h', model: 'halogen-v2-abliterated'}, fallbacks: []}];

// The chat's reads: context snapshot (per scope), providers and routes. Returns the list of context paths read.
function fakeCtx(t, {ctx = SNAP(4248), providers = [PROV], routes = ROUTES} = {}) {
  const st = {reads: []};
  fake(t.page).route(['GET /api/context'], r => { const q = new URL(r.request().url()).search; st.reads.push(q); return json(r, typeof ctx === 'function' ? ctx(q) : ctx); }, {url: /\/api\/context\?/});
  fake(t.page).route(['GET /api/providers'], r => json(r, providers));
  fake(t.page).route(['GET /api/model-routes'], r => json(r, routes));
  fake(t.page).route({op: 'GET /api/model-routes/{key}', params: {key: 'orchestrator'}}, r => json(r, routes[0] ?? {}));
  return st;
}
async function open(t, opts = {}) { await t.page.addInitScript(STREAM); H.fakeChat(t, opts.chat ?? {}); const st = fakeCtx(t, opts); await chatOpen(t); return st; }
const meter = t => t.page.locator('[data-composer-toolbar] [data-context-meter]');
const label = async t => (await meter(t).locator('[data-context-label]').innerText()).trim();

module.exports = suite('m727', [
  {name: 'm727 layout: the chat header is one row with no form fields; nothing sits between it and the transcript; the composer toolbar holds the picker, attach, meter and Send', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t);
    const g = await t.page.evaluate(() => {
      const head = document.querySelector('.console > .c-head'), chat = document.querySelector('.chat'), wrap = document.querySelector('.chat-wrap');
      const vis = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(e).visibility !== 'hidden'; };
      const fields = [...document.querySelectorAll('.console input, .console select, .console textarea')].filter(vis).filter(e => e.getBoundingClientRect().bottom <= chat.getBoundingClientRect().top + 1);
      const between = []; for (let e = head.nextElementSibling; e && e !== wrap; e = e.nextElementSibling) if (vis(e)) between.push(e.className);
      const kids = [...head.children].filter(vis).map(e => e.getBoundingClientRect());
      return {fields: fields.map(e => e.outerHTML.slice(0, 80)), between, strip: !!document.querySelector('.c-strip, [aria-label="Recent actions"]'), headH: head.getBoundingClientRect().height,
        oneRow: Math.max(...kids.map(r => r.top)) < Math.min(...kids.map(r => r.bottom)), chatH: chat.getBoundingClientRect().height, vh: innerHeight};
    });
    assert.deepEqual(g.fields, [], 'form fields above the transcript'); assert.deepEqual(g.between, [], 'something sits between the header and the transcript'); assert.equal(g.strip, false, 'the Recent actions strip is back');
    if (t.vpName === 'desktop') { assert.ok(g.oneRow && g.headH <= 52, 'header is not one compact row: ' + JSON.stringify(g)); assert.ok(g.chatH >= g.vh * 0.45, `transcript is short: ${g.chatH} of ${g.vh}`); }
    const bar = t.page.locator('[data-composer-toolbar]');
    assert.equal(await bar.locator('[data-model-pop]').count(), 1); assert.ok(await bar.getByRole('button', {name: /^Model: /}).isVisible(), 'picker button');
    assert.ok(await bar.getByRole('button', {name: 'Attach or reference'}).isVisible()); assert.ok(await bar.getByRole('button', {name: 'Send'}).isVisible());
    await meter(t).waitFor(); assert.equal(await label(t), '4.2k / 262k \u00b7 2%'); assert.deepEqual(st.reads, [`?project=${t.data.projectId}`]);
    assert.match(await bar.locator('[data-picker-label]').textContent(), /^halogen-v2-abliterated \u00b7 Halogen$/);
    const order = await bar.evaluate(b => { const x = s => b.querySelector(s).getBoundingClientRect(); return {picker: x('[data-model-pop]'), plus: x('.plus-wrap'), meter: x('[data-context-meter]'), send: x('.c-bar-r .btn.primary')}; });
    if (t.vpName === 'desktop') { assert.ok(order.picker.left < order.plus.left && order.plus.right < order.meter.left && order.meter.right <= order.send.left, JSON.stringify(order)); }
    assert.equal(await t.page.getByRole('list', {name: 'Built-in tools'}).count(), 0, 'every tool is listed as a chip');
    await noOverflow(t); await t.shot(`m727-chat-${t.vpName}.png`);
  }},
  {name: 'm727 picker: the model button opens a popover by keyboard with the model select, its window and the route switcher; a choice updates the button; Escape returns focus', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const btn = t.page.getByRole('button', {name: /^Model: /}); await btn.focus(); await t.page.keyboard.press('Enter');
    const pop = t.page.getByRole('dialog', {name: 'Model and route'}); await pop.waitFor();
    assert.equal(await t.page.evaluate(() => document.activeElement.closest('[data-chat-pop]')?.getAttribute('aria-label') ?? ''), 'Model and route', 'focus did not move into the popover');
    assert.ok(await pop.locator('[data-model-select]').isVisible()); assert.ok(await pop.locator('[data-chat-route]').isVisible(), 'the route switcher is not in the popover');
    assert.match(await pop.locator('[data-model-window]').innerText(), /262k context/); assert.match(await pop.locator('[data-chat-route-current]').innerText(), /Halogen \/ halogen-v2-abliterated/);
    const r = await pop.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= t.vp.width + 0.5, 'popover leaves the viewport: ' + JSON.stringify(r)); await t.shot(`m727-picker-${t.vpName}.png`);
    // The combo opens on focus; Down and Enter choose the direct provider.
    await t.page.locator('ul[role=listbox]').waitFor(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => /Halogen/.test(document.querySelector('[data-picker-label]')?.textContent ?? '') && document.querySelector('[data-model-pop] [role=combobox]')?.value.includes('Halogen'));
    await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'}); assert.equal(await btn.evaluate(b => b === document.activeElement), true, 'focus did not return to the picker');
    assert.match(await btn.getAttribute('title'), /Direct provider: Halogen \/ halogen-v2-abliterated\. 262k context\./);
    await btn.click(); await pop.waitFor(); await conv(t).click({position: {x: 5, y: 5}}); await pop.waitFor({state: 'hidden'}); await noOverflow(t);
  }},
  {name: 'm727 meter live: context events update the meter while the answer streams; 75% is warning-toned, 90% error-toned; the done answer sets the recorded snapshot; the popover opens by keyboard', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await meter(t).waitFor();
    await composer(t).fill('$orchestrator go'); await t.page.locator('[data-active-skill=orchestrator]').waitFor(); assert.equal(await t.page.locator('[data-active-skill]').count(), 1, 'only skills named in the message are chips');
    await t.page.getByRole('button', {name: 'Remove skill orchestrator from the message'}).click(); assert.equal(await composer(t).inputValue(), 'go');
    await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '');
    await ev(t, 'context', {tokens: 9000, window: 262144, estimated: true, compactions: 0}); await t.page.waitForFunction(() => /~9k/.test(document.querySelector('[data-context-label]')?.textContent ?? ''));
    assert.equal(await label(t), '~9k / 262k \u00b7 3%'); assert.equal(await meter(t).getAttribute('data-tone'), 'neutral');
    assert.equal(await t.page.locator('[data-run-state=running]').count(), 1, 'the header does not say running');
    await ev(t, 'context', {tokens: 196608, window: 262144, estimated: false, compactions: 0}); await t.page.waitForFunction(() => document.querySelector('[data-composer-toolbar] [data-context-meter]')?.dataset.tone === 'warn');
    assert.equal(await label(t), '197k / 262k \u00b7 75%'); await t.shot(`m727-meter-warn-${t.vpName}.png`);
    const m = t.page.locator('[data-composer-toolbar] [role=meter]'); assert.equal(await m.getAttribute('aria-valuenow'), '196608'); assert.equal(await m.getAttribute('aria-valuemax'), '262144');
    await ev(t, 'context', {tokens: 240000, window: 262144, estimated: false, compactions: 1}); await t.page.waitForFunction(() => document.querySelector('[data-composer-toolbar] [data-context-meter]')?.dataset.tone === 'bad');
    assert.equal(await label(t), '240k / 262k \u00b7 92%'); await t.shot(`m727-meter-bad-${t.vpName}.png`);
    const done = SNAP(120000, 262144, {compactions: 2, recorded_at: new Date().toISOString()});
    await ev(t, 'done', {text: 'Done.', model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [{type: 'set_goal', data: 'ship it'}], commands: [], skills: [], context: done});
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]')); assert.equal(await label(t), '120k / 262k \u00b7 46%'); assert.equal(await meter(t).getAttribute('data-tone'), 'neutral');
    assert.equal(await conv(t).locator('[data-action=set_goal]').count(), 1, 'the done actions are not shown in the turn');
    const trig = meter(t).getByRole('button'); await trig.focus(); await t.page.keyboard.press('Enter'); const pop = t.page.locator('[data-context-pop]'); await pop.waitFor();
    const txt = await pop.innerText(); for (const re of [/halogen-v2-abliterated/, /120,000 \(reported by the provider\)/, /262,144 tokens/, /46%/, /compacted 2 times/, /compacts the history at 75% of a known window/]) assert.match(txt, re);
    const r = await pop.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= t.vp.width + 0.5 && r.y >= 0, 'popover outside the viewport ' + JSON.stringify(r)); await t.shot(`m727-meter-pop-${t.vpName}.png`);
    await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'}); await noOverflow(t);
  }},
  {name: 'm727 meter unknown: a snapshot without a window shows tokens only with a popover that says the limit is unknown; no snapshot shows nothing in the toolbar; a session reads its own scope', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t, {chat: {sessions: [H.SESS('ses-m727', 'Context chat')]}, ctx: q => (q.includes('session=') ? null : SNAP(4248, null, {estimated: true}))});
    await meter(t).waitFor(); assert.equal(await label(t), '~4.2k tokens'); assert.equal(await meter(t).getAttribute('data-state'), 'unknown'); assert.equal(await t.page.locator('[data-composer-toolbar] [role=meter]').count(), 0, 'a meter role without a window');
    await meter(t).getByRole('button').click(); const pop = t.page.locator('[data-context-pop]'); await pop.waitFor(); assert.match(await pop.locator('[data-unknown-window]').innerText(), /limit is unknown[\s\S]*Providers/);
    assert.doesNotMatch(await pop.innerText(), /\b0%/); await t.shot(`m727-meter-unknown-${t.vpName}.png`); await t.page.keyboard.press('Escape');
    await H.pick(t, 'Record in session', /Context chat/); await t.page.waitForFunction(() => !document.querySelector('[data-composer-toolbar] [data-context-meter]'));
    assert.ok(st.reads.includes('?session=ses-m727'), 'the session scope was not read: ' + st.reads.join(',')); assert.equal(await t.page.locator('[data-session-label]').innerText(), 'Context chat'); await noOverflow(t);
  }},
  {name: 'm727 board: one context read per board load; only measured cards carry a compact meter (kanban and list); the inspector has a Context row with the full meter or "not measured"', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], boardMode: 'kanban', allowResourceErrors: true, fn: async t => {
    const cards = t.data.cards.filter(c => c.status !== 'archived'); if (cards.length < 2) throw Object.assign(new Error('needs two cards'), {skip: true});
    const [a, b] = cards; let reads = 0;
    await fake(t.page).route(['GET /api/projects/{project}/context'], r => { reads++; return json(r, {chat: null, cards: {[a.id]: SNAP(240000, 262144, {scope: 'card', scope_id: a.id})}}); });
    await fake(t.page).route(['GET /api/context'], r => json(r, null), {url: /\/api\/context\?card=/});
    await t.open(); const tileA = t.page.locator(`.k-card[data-card="${a.id}"]`), tileB = t.page.locator(`.k-card[data-card="${b.id}"]`);
    // Only the columns in view render their cards, so bring each column into view before reading it.
    const meters = [];
    for (const status of new Set(cards.map(c => c.status))) {
      await t.revealColumn(status); const column = t.page.locator(`.k-col[data-status="${status}"]`); await column.locator('.k-card').first().waitFor();
      meters.push(...await column.locator('.k-card:has([data-context-meter])').evaluateAll(es => es.map(e => e.dataset.card)));
    }
    assert.deepEqual(meters, [a.id], 'only the measured card carries a meter');
    await t.revealColumn(a.status); await tileA.locator('[data-context-meter]').waitFor();
    assert.equal(await tileA.locator('[data-context-meter]').getAttribute('data-tone'), 'bad'); assert.equal((await tileA.locator('.cm-l').innerText()).trim(), '92%');

    assert.ok(reads >= 1 && reads <= 2, 'context reads per board load: ' + reads); await noOverflow(t); await t.shot(`m727-board-${t.vpName}.png`);
    await tileA.click(); const insp = t.page.getByRole('complementary', {name: 'Card inspector'}); await insp.waitFor(); const row = insp.locator('[data-card-context]'); await row.locator('[data-context-meter]').waitFor();
    assert.equal((await row.locator('[data-context-label]').innerText()).trim(), '240k / 262k \u00b7 92%'); await row.getByRole('button').click(); await t.page.locator('[data-context-pop]').first().waitFor({state: 'visible'});
    assert.match(await t.page.locator('[data-context-pop][data-open=true]').innerText(), /Card context[\s\S]*240,000[\s\S]*Measured/); await t.shot(`m727-inspector-${t.vpName}.png`); await t.page.keyboard.press('Escape');
    await t.page.getByRole('button', {name: 'Close inspector'}).click(); await t.revealColumn(b.status); await tileB.waitFor(); assert.equal(await tileB.locator('[data-context-meter]').count(), 0, 'an unmeasured card shows a meter'); await tileB.click(); await insp.locator('[data-card-context]').waitFor(); await t.page.waitForTimeout(200);
    assert.equal((await insp.locator('[data-card-context]').innerText()).trim(), 'not measured'); await noOverflow(t);
    await t.page.getByRole('button', {name: 'Close inspector'}).click(); await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'List'}).click();
    const rowA = t.page.locator('table.data tbody tr').filter({has: t.page.getByRole('button', {name: a.title, exact: true})}); await rowA.locator('[data-context-meter]').waitFor();
    assert.equal(await t.page.locator('table.data [data-context-meter]').count(), 1); await noOverflow(t); await t.shot(`m727-board-list-${t.vpName}.png`);
  }},
  {name: 'm727 live read-only: the chat meter shows the controller snapshot of the project chat; nothing is sent', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const sent = []; t.page.on('request', r => { if (r.method() !== 'GET' && r.url().includes('/api/')) sent.push(r.method() + ' ' + r.url()); });
    const real = await (await fetch(`${t.BASE}api/context?project=${encodeURIComponent(t.data.projectId)}`)).json();
    await chatOpen(t); if (!real) { assert.equal(await meter(t).count(), 0, 'a meter without a snapshot'); return; }
    await meter(t).waitFor(); const txt = await label(t); console.log(`    live snapshot: ${JSON.stringify(real)} -> "${txt}"`);
    if (real.window) assert.match(txt, new RegExp(`/ ${Math.round(real.window / 1000)}k`)); assert.deepEqual(sent, [], 'the page wrote to the controller'); await noOverflow(t); await t.shot(`m727-live-${t.vpName}.png`);
  }}
]);
