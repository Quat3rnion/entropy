// Chat on a phone: the composer is one box in one row and one small line under it, Zen gives the screen to the messages, and no control wraps alone.
// The same layout has the desktop control sizes from 761px.
// 528x950 is the web view of an Android phone with a small display size; 360x800 is the smallest phone that the panel supports.
const {suite, assert, rectOf} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'phone-chat');
const {json, light} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {composer, chatOpen} = H;
const noOverflow = async t => { const [w, vw] = await t.page.evaluate(() => [document.documentElement.scrollWidth, innerWidth]); assert.ok(w <= vw, `the page is ${w}px wide in ${vw}px`); };

const SID = 'ses-57e8669b-4f28-44cf-85d7-0440988c821c', TOUCH = 44;
const SIZES = [[528, 950], [360, 800]];
const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    return Promise.resolve(new Response(new ReadableStream({start(c) { window.__sse.ctl = c; }}), {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const PREFS = zen => { const k = 'entropy.operator.v2', v = JSON.parse(localStorage.getItem(k) || '{}'); if (!('zen' in v)) localStorage.setItem(k, JSON.stringify({...v, zen, chatDensity: 'compact'})); };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const PROVIDER = {id: 'prv-c', name: 'Codex (ChatGPT subscription)', kind: 'hosted', enabled: true, protocol: 'openai', endpoint: 'https://c.example/v1', auth: {type: 'none'}, model: 'gpt-6.1-codex', models: ['gpt-6.1-codex'], context_windows: {'gpt-6.1-codex': 272000}};
const SPEND = {known_usd: 0, priced_calls: 0, unpriced_calls: 3};
const SNAP = {scope: 'chat', scope_id: 'x', model: 'gpt-6.1-codex', tokens: 11000, window: 272000, estimated: false, compactions: 0, recorded_at: new Date().toISOString()};
const base = {archived: false, description: '', avatar: '', agent: null, skill_ids: [], secret_refs: [], schedules: []};

async function open(t, [width, height], {zen = true, spend = SPEND, role = 'owner', compactions = {}} = {}) {
  await t.page.setViewportSize({width, height});
  await t.page.addInitScript(STREAM); await t.page.addInitScript(PREFS, zen);
  const sessions = [H.SESS(SID, 'Operator chat', 'running')];
  H.fakeChat(t, {sessions, compactions, usage: {input_tokens: 1200, output_tokens: 5400, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 90000, records: 3, output_tokens_per_second: 52.8}});
  const F = fake(t.page);
  await F.route(['GET /api/context'], r => json(r, SNAP), {url: /\/api\/context\?/});
  await F.route(['GET /api/providers'], r => json(r, [PROVIDER]));
  await F.route(['GET /api/model-routes'], r => json(r, [{key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-c', model: 'gpt-6.1-codex'}, fallbacks: []}]));
  await F.route(['GET /api/projects/{id}/spending/chat', 'GET /api/sessions/{id}/spending'], r => json(r, {spend}));
  await F.route(['GET /api/sessions/{session}/injections'], r => json(r, []));
  await F.route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [{...base, id: 'general', name: 'general'}]}));
  await H.agentAuth(t, role, role === 'viewer');
  // The seeded running cards count as stalled after some minutes. They are not part of these tests.
  await F.route(['GET /api/projects/{project}/stalled'], r => json(r, []));
  await chatOpen(t); await t.page.locator('[data-composer-toolbar] [data-context-meter]').waitFor();
}
async function run(t) {
  await composer(t).fill('Help me set up this project as our base of operations for managing our homelab'); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '');
  await ev(t, 'session_started', {session_id: SID});
  for (const [i, path] of ['a.md', 'b.md', 'c.md'].entries()) { await ev(t, 'tool_call', {id: 'r' + i, name: 'read', arguments: {path}}); await ev(t, 'tool_result', {id: 'r' + i, name: 'read', output: 'x', truncated: false}); }
  await t.page.locator('[data-recording-started]').waitFor(); await t.page.locator('[data-stop]').waitFor();
  await t.page.waitForFunction(() => !!document.querySelector('[data-composer-toolbar] [data-spend]'));
  await t.page.waitForTimeout(200);
}
const box = (t, sel) => t.page.evaluate(rectOf, sel);
const share = async t => { const vh = await t.page.evaluate(() => innerHeight); return (await box(t, '.chat')).height / vh; };
// The rows that a set of boxes makes: a box starts a new row when it lies below the row before it.
const rows = (t, sel) => t.page.locator(sel).evaluateAll(es => {
  const out = [];
  for (const r of es.map(e => e.getBoundingClientRect()).filter(r => r.width > 1 && r.height > 1).sort((a, b) => a.top - b.top)) {
    const row = out.at(-1); if (row && r.top < row.bottom - 1) row.bottom = Math.max(row.bottom, r.bottom); else out.push({top: r.top, bottom: r.bottom});
  }
  return out.length;
});
const CONTROLS = '[data-composer-surface] button', LINE = '[data-composer-line] .cpop-btn';
const actions = t => t.page.locator('[data-composer-actions] .c-act').evaluateAll(es => es.map(e => e.getAttribute('aria-label') || e.textContent.trim()));
// The box and the line as one height, and the height of the whole composer.
const measure = t => t.page.evaluate(() => { const r = s => document.querySelector(s).getBoundingClientRect(), box = r('[data-composer-surface]'), line = r('[data-composer-line]'); return {box: box.height, line: line.height, both: line.bottom - box.top, composer: r('form.composer').height}; });
// The area in which a press lands on each control, through its middle.
const press = (t, sel) => t.page.locator(sel).evaluateAll(es => es.map(e => { const r = e.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2, on = (a, b) => e.contains(document.elementFromPoint(a, b)), run = (dx, dy) => { let n = 0; while (on(x + dx * (n + 1), y + dy * (n + 1))) n++; return n; };
  return {n: e.getAttribute('aria-label') || e.textContent.trim(), w: run(-1, 0) + run(1, 0) + 1, h: run(0, -1) + run(0, 1) + 1}; }));
// How high the area is in which a press on this control lands, at its middle.
const reach = (t, sel) => t.page.locator(sel).evaluateAll(es => es.map(e => { const r = e.getBoundingClientRect(), x = r.left + r.width / 2, hit = y => e.contains(document.elementFromPoint(x, y)); let a = r.top + r.height / 2, b = a; while (hit(a - 1)) a--; while (hit(b + 1)) b++; return Math.round(b - a) + 1; }));
const overlaps = (t, sel) => t.page.locator(sel).evaluateAll(es => {
  const b = es.map(e => ({r: e.getBoundingClientRect(), n: e.getAttribute('aria-label') || e.textContent.trim()})).filter(x => x.r.width > 1 && x.r.height > 1), bad = [];
  for (let i = 0; i < b.length; i++) for (let j = i + 1; j < b.length; j++) if (b[i].r.left < b[j].r.right - 0.5 && b[j].r.left < b[i].r.right - 0.5 && b[i].r.top < b[j].r.bottom - 0.5 && b[j].r.top < b[i].r.bottom - 0.5) bad.push(`${b[i].n} / ${b[j].n}`);
  return bad;
});
// The touch area of a control is its box, or the larger ::before area that takes the press for a small mark.
const small = (t, scope) => t.page.evaluate(([scope, min]) => [...document.querySelectorAll(scope)].filter(e => { const r = e.getBoundingClientRect(); return r.width > 1 && r.height > 1 && getComputedStyle(e).visibility !== 'hidden'; }).map(e => {
  const r = e.getBoundingClientRect(), b = getComputedStyle(e, '::before'), area = b.content !== 'none' && b.position === 'absolute', px = k => (area ? -parseFloat(b[k]) || 0 : 0);
  return {n: e.getAttribute('aria-label') || e.textContent.trim(), w: Math.round(r.width + Math.max(0, px('left') + px('right'))), h: Math.round(r.height + Math.max(0, px('top') + px('bottom')))};
}).filter(x => x.h < min || x.w < min), [scope, TOUCH]);
// Screenshots of one state in both themes, only when SHOT_DIR asks for them.
async function shoot(t, name, again) {
  if (!process.env.SHOT_DIR) return;
  await t.shot(`${name}-dark.png`); await light(t); if (again) await again();
  await t.page.waitForTimeout(150); await t.shot(`${name}-light.png`);
  await t.page.evaluate(() => document.activeElement?.blur?.()); await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
  await t.page.keyboard.type('Use dark theme'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
  if (again) await again();
}

const spec = {viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
module.exports = suite('phone-chat', SIZES.flatMap(size => {
  const at = size.join('x'), minShare = size[1] > 900 ? 0.55 : 0.5;
  return [
    {...spec, name: `phone-chat ${at}: the composer is one row and one small line, shows only the actions that fit the state, and Stop keeps its place`, fn: async t => {
      await open(t, size); await shoot(t, `${at}-zen-idle`); const idle = await measure(t); console.log(`    # ${at} idle: box and line ${idle.both}px, composer ${idle.composer}px`);
      assert.ok(idle.both <= 76 && idle.line <= 25, `the box and the line are too high: ${JSON.stringify(idle)}`); assert.deepEqual(await actions(t), ['Send']);
      await run(t); await shoot(t, `${at}-zen-running`); assert.deepEqual(await actions(t), ['Stop']); assert.ok(Math.abs((await measure(t)).both - idle.both) < 1, 'the run changes the height');
      const stop = () => box(t, '[data-stop]'), before = await stop();
      await composer(t).fill('Use the second host.'); await t.page.waitForTimeout(150); await shoot(t, `${at}-zen-typing`);
      assert.deepEqual(await actions(t), ['Queue', 'Other ways to send', 'Stop']); assert.equal(await rows(t, CONTROLS), 1, 'a control of the box wraps'); assert.deepEqual(await overlaps(t, CONTROLS), []);
      const same = async when => { const now = await stop(); assert.ok(Math.abs(now.right - before.right) < 1 && Math.abs(now.top - before.top) < 1, `${when}: Stop moved: ${JSON.stringify([before, now])}`); return now; };
      const typed = await same('one line'); const part = (await box(t, 'textarea[role=combobox]')).width / (await box(t, '[data-composer-surface]')).width; assert.ok(part >= 0.55, `the text has ${(part * 100).toFixed(1)}% of the box`); console.log(`    # ${at} typing during a run: the text has ${(part * 100).toFixed(1)}% of the box`);
      assert.equal(await t.page.locator('[data-queue] .c-queue-t').evaluate(e => e.getBoundingClientRect().width > 1), size[0] > 420, 'the word Queue'); assert.match(await t.page.getByRole('button', {name: 'Queue', exact: true}).getAttribute('title'), /^Queue\b/);
      const area = await press(t, CONTROLS); assert.deepEqual(area.filter(a => a.w < TOUCH || a.h < TOUCH), [], 'a control is hard to press');
      await composer(t).fill('/goal one\ntwo\nthree'); await t.page.waitForTimeout(150); await same('a command and three lines');
      const foot = await box(t, '.foot'); assert.ok(typed.bottom <= foot.top, 'Stop is under the footer');
      await noOverflow(t);
    }},
    {...spec, name: `phone-chat ${at}: Queue sends at once, Steer is in the menu next to it, and Stop shows that it works`, fn: async t => {
      const sent = []; let release; const held = new Promise(resolve => { release = resolve; });
      await open(t, size); await fake(t.page).route(['POST /api/sessions/{session}/inject'], async r => { const b = r.request().postDataJSON(); sent.push([b.kind, b.text]); if (b.kind === 'stop') await held; return json(r, {id: 'inj-' + sent.length, session_id: SID, kind: b.kind, text: b.text ?? '', state: 'pending', created_at: SNAP.recorded_at}, 201); });
      await run(t); const empty = () => t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]').value === '');
      await composer(t).fill('first'); await t.page.locator('[data-queue]').click(); await empty(); assert.ok(await composer(t).evaluate(e => e === document.activeElement), 'the focus left the text');
      await composer(t).fill('second'); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab');
      const more = t.page.locator('[data-queue-more]'); assert.ok(await more.evaluate(e => e === document.activeElement)); await t.page.keyboard.press('Enter');
      const menu = t.page.getByRole('menu', {name: 'Other ways to send'}); await menu.waitFor(); await shoot(t, `${at}-zen-steer`, async () => { if (await menu.count() === 0) await more.click(); await menu.waitFor(); });
      if (await menu.count() === 0) await more.press('Enter'); await menu.waitFor(); await t.page.locator('[data-steer]').focus();
      const r = await menu.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= size[0] && r.y >= 0, 'the menu leaves the screen'); assert.ok(r.height >= TOUCH);
      await t.page.keyboard.press('Escape'); await menu.waitFor({state: 'detached'}); assert.ok(await more.evaluate(e => e === document.activeElement), 'focus did not return'); assert.equal(sent.length, 1);
      await t.page.keyboard.press('Enter'); await t.page.locator('[data-steer]').press('Enter'); await empty();
      const place = () => t.page.evaluate(() => { const s = document.querySelector('[data-stop]').getBoundingClientRect(), b = document.querySelector('[data-composer-surface]').getBoundingClientRect(); return [Math.round(b.right - s.right), Math.round(b.bottom - s.bottom), Math.round(s.width), Math.round(s.height)]; }), at0 = await place(); await t.page.locator('[data-stop]').click(); await t.page.getByRole('button', {name: 'Stopping...', exact: true}).waitFor();
      assert.ok(await t.page.locator('[data-stop]').isDisabled()); assert.deepEqual(await place(), at0); await composer(t).fill('late'); assert.ok(await t.page.locator('[data-queue]').isDisabled(), 'Queue works while the run stops'); await shoot(t, `${at}-zen-stopping`);
      release(); assert.deepEqual(sent, [['queue', 'first'], ['steer', 'second'], ['stop', undefined]]);
    }},
    {...spec, name: `phone-chat ${at}: the text area starts with one line and grows with the text`, fn: async t => {
      await open(t, size); const one = (await box(t, 'textarea[role=combobox]')).height;
      assert.ok(one <= TOUCH + 1, `an empty text area is ${one}px high`);
      await composer(t).focus(); const ring = await t.page.evaluate(() => { const c = s => getComputedStyle(document.querySelector(s)), b = c('[data-composer-surface]'); return {box: b.outlineStyle + b.outlineWidth, text: c('[data-composer-surface] textarea').outlineStyle}; }); assert.deepEqual(ring, {box: 'solid2px', text: 'none'}, 'the focus shows on the box, one time');
      await composer(t).fill('one\ntwo\nthree\nfour'); await t.page.waitForTimeout(100); const four = (await box(t, 'textarea[role=combobox]')).height;
      assert.ok(four >= one + 40, `four lines are ${four}px high`);
      await composer(t).fill(Array(40).fill('line').join('\n')); await t.page.waitForTimeout(100);
      assert.ok((await box(t, 'textarea[role=combobox]')).height <= size[1] * 0.3, 'a long text pushes the messages out'); await noOverflow(t);
      await shoot(t, `${at}-zen-long-text`);
      await composer(t).fill(''); await t.page.waitForTimeout(100); assert.equal((await box(t, 'textarea[role=combobox]')).height, one);
    }},
    {...spec, name: `phone-chat ${at}: Zen gives most of the screen to the messages with a header of one row, and one control holds the rest`, fn: async t => {
      await open(t, size); await run(t);
      const got = await share(t); console.log(`    # ${at} Zen running: messages ${(got * 100).toFixed(1)}% of the web view`);
      assert.equal(await rows(t, '.console > .c-head :is(button, .badge)'), 1, 'the chat header has more than one row');
      assert.ok(got >= minShare, `messages take ${(got * 100).toFixed(1)}% of the web view`);
      assert.equal(await box(t, '.chrome .jobs'), null, 'the strip of active jobs repeats the open session');
      const head = t.page.locator('.console > .c-head'); assert.match(await head.innerText(), /running/);
      const more = t.page.getByRole('button', {name: /^Chat options/}); await more.focus(); await t.page.keyboard.press('Enter');
      const pop = t.page.getByRole('dialog', {name: 'Chat options'}); await pop.waitFor();
      for (const loc of [pop.locator('[data-chat-density-toggle]'), pop.locator('[data-zen-toggle]'), pop.getByRole('button', {name: 'Minimize chat'}), pop.getByRole('combobox', {name: 'Chat profile'}), pop.getByRole('region', {name: 'Active jobs'})]) assert.ok(await loc.isVisible(), 'not in Chat options: ' + loc);
      assert.equal(await t.page.evaluate(() => document.activeElement.tagName), 'BUTTON', 'the options open the phone keyboard');
      const r = await pop.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= size[0]); await noOverflow(t);
      await shoot(t, `${at}-zen-options`, async () => { if (await pop.isHidden()) await more.click(); await pop.waitFor(); }); await more.focus();
      await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'}); assert.ok(await more.evaluate(e => e === document.activeElement), 'focus did not return');
      // The way out: Zen goes off by keyboard, and the focus stays on the switch.
      await t.page.keyboard.press('Enter'); await pop.locator('[data-zen-toggle]').focus(); await t.page.keyboard.press('Enter'); await more.waitFor({state: 'detached'});
      assert.ok(await t.page.locator('.c-head [data-zen-toggle]').evaluate(e => e === document.activeElement), 'the focus is lost when Zen goes off');
      await t.page.keyboard.press('Enter'); await more.waitFor(); assert.ok(await more.evaluate(e => e === document.activeElement), 'the focus is lost when Zen goes on');
      await more.click(); await pop.getByRole('button', {name: 'Minimize chat'}).click(); await t.page.getByRole('region', {name: 'Mini chat'}).waitFor();
    }},
    {...spec, name: `phone-chat ${at}: controls are at least 44px, of one height, with a centred mark; the line under the box is small to see and large to press`, fn: async t => {
      await open(t, size, {zen: false}); await run(t); await shoot(t, `${at}-running`);
      console.log(`    # ${at} running without Zen: messages ${((await share(t)) * 100).toFixed(1)}% of the web view`);
      assert.deepEqual(await small(t, '.topbar button, .console > .c-head button, [data-composer-toolbar] button'), []);
      const heights = await t.page.locator('.console > .c-head button:not(.info-btn)').evaluateAll(es => [...new Set(es.map(e => e.getBoundingClientRect().height).filter(Boolean).map(Math.round))]);
      assert.equal(heights.length, 1, 'header controls have different heights: ' + heights);
      const mark = await t.page.getByRole('button', {name: 'Minimize chat'}).evaluate(b => { const p = b.querySelector('path').getBoundingClientRect(), r = b.getBoundingClientRect(); return {x: p.left + p.width / 2 - r.left - r.width / 2, y: p.top + p.height / 2 - r.top - r.height / 2}; });
      assert.ok(Math.abs(mark.x) <= 1 && Math.abs(mark.y) <= 1, 'the minimize mark is off the centre: ' + JSON.stringify(mark));
      assert.equal(await t.page.locator('[data-role-chip]').first().evaluate(e => getComputedStyle(e).borderTopWidth), '0px', 'the role is a pill in a box');
      const line = await reach(t, LINE); assert.equal(line.length, 2); assert.ok(line.every(h => h >= TOUCH), 'a control of the line has a press area of ' + line); assert.ok((await measure(t)).line <= 25);
      // The press areas of the line take nothing from the box: its lower edge still belongs to its own controls.
      assert.deepEqual(await t.page.locator(CONTROLS).evaluateAll(es => es.filter(e => { const r = e.getBoundingClientRect(); return !e.contains(document.elementFromPoint(r.left + r.width / 2, r.bottom - 1)); }).map(e => e.textContent)), []);
      assert.equal(await rows(t, CONTROLS), 1); assert.equal(await rows(t, '.console > .c-head :is(button, .badge)'), 2, 'the run state wraps to a line of its own'); await noOverflow(t);
    }},
    {...spec, name: `phone-chat ${at}: the model name, the cost and the session ID are short and honest`, fn: async t => {
      await open(t, size); await run(t);
      const label = t.page.locator('[data-picker-label]');
      assert.equal(await label.textContent(), 'gpt-6.1-codex \u00b7 Codex (ChatGPT subscription)');
      const seen = await label.evaluate(e => { const m = e.querySelector('[data-picker-model]')?.getBoundingClientRect(), r = e.getBoundingClientRect(); return m ? m.right <= r.right + 0.1 && e.firstElementChild.scrollWidth <= e.firstElementChild.clientWidth : false; });
      assert.ok(seen, 'the model name is cut');
      const free = await t.page.evaluate(() => { const row = [...document.querySelectorAll('[data-composer-toolbar] button')].filter(b => b.offsetParent), pick = row.find(b => b.getAttribute('aria-label')?.startsWith('Model:')).getBoundingClientRect(); const same = row.map(b => b.getBoundingClientRect()).filter(r => r.top < pick.bottom && r.bottom > pick.top); return document.querySelector('[data-composer-toolbar]').getBoundingClientRect().right - Math.max(...same.map(r => r.right)); });
      assert.ok(free <= 16, `${free}px of the picker row is free`);
      const btn = t.page.locator(LINE).last(); assert.equal((await btn.innerText()).trim(), '4%'); assert.match(await btn.getAttribute('aria-label'), /^Chat context: 11k \/ 272k \u00b7 4%\. Details$/);
      await btn.focus(); await t.page.keyboard.press('Enter'); const pop = t.page.getByRole('dialog', {name: 'Chat details'}); await pop.waitFor();
      assert.equal(await pop.locator('[data-spend]').innerText(), '3 calls unpriced'); assert.match(await pop.locator('[data-cost]').innerText(), /The cost is unknown: 3 calls have no price\./);
      assert.match(await pop.locator('[data-speed]').innerText(), /52\.8\s*tok\/s/); await pop.getByText('Keys, skills and files').click(); assert.match(await pop.locator('[data-limit]').innerText(), /Enter sends, or queues while the agent runs/);
      const r = await pop.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= size[0] && r.y >= 0, 'the details leave the screen'); await noOverflow(t);
      await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'}); assert.ok(await btn.evaluate(e => e === document.activeElement), 'focus did not return');
      const note = t.page.locator('[data-recording-started]'); assert.match(await note.innerText(), /in session 57e8669b\./); assert.doesNotMatch(await note.innerText(), /0440988c821c/);
      assert.match(await note.getAttribute('title'), new RegExp(SID)); await noOverflow(t);
    }},
    {...spec, name: `phone-chat ${at}: an approval request and the open keyboard keep the decision and Stop in reach`, fn: async t => {
      await open(t, size); await run(t);
      await ev(t, 'approval', {id: 'c1', name: 'managed_shell', request_id: 'apr-phone', arguments: {command: 'systemctl restart caddy'}});
      const card = t.page.locator('[data-chat-approval=apr-phone]'); await card.waitFor(); await t.page.waitForTimeout(200); await shoot(t, `${at}-zen-approval`);
      assert.equal(await t.page.locator('.console > .c-head [data-run-state=waiting]').isVisible(), true); assert.equal(await rows(t, '.console > .c-head :is(button, .badge)'), 1);
      assert.deepEqual(await small(t, '[data-chat-approval=apr-phone] .btn'), []);
      await t.page.setViewportSize({width: size[0], height: size[1] - 320}); await composer(t).focus(); await t.page.waitForTimeout(250); await shoot(t, `${at}-zen-keyboard`);
      const foot = await box(t, '.foot'), stop = await box(t, '[data-stop]'), list = await box(t, '.chat'), form = await box(t, 'form.composer');
      assert.ok(stop.bottom <= foot.top + 0.5 && stop.top >= 0, 'Stop is not in view'); assert.ok(list.height >= 80, `the messages have ${list.height}px`); assert.ok(form.top >= list.bottom - 0.5, 'the composer covers the messages');
      assert.equal(await rows(t, CONTROLS), 1); await noOverflow(t); assert.ok((await reach(t, LINE)).every(h => h >= TOUCH), 'the line is hard to press with the keyboard open: ' + await reach(t, LINE));
    }},
    {...spec, name: `phone-chat ${at}: the compactions of the whole session show in the line and in the details, and a new one counts one time`, fn: async t => {
      const row = (id, before, after) => ({id, at: SNAP.recorded_at, before_tokens: before, after_tokens: after}), record = {[SID]: [row('c1', 393000, 7000), row('c2', 120000, 9000)]};
      await open(t, size, {compactions: record}); const btn = t.page.locator(LINE).last(); assert.doesNotMatch(await btn.innerText(), /compacted/, 'an unrecorded chat shows a count');
      await run(t); await btn.getByText('compacted 2\u00d7').waitFor();
      // The context event counts the current run only.
      await ev(t, 'harness_notice', {id: 'c3', kind: 'compaction', before_tokens: 81000, after_tokens: 6500}); await ev(t, 'context', {tokens: 6500, window: 272000, estimated: false, compactions: 1}); await btn.getByText('compacted 3\u00d7').waitFor();
      record[SID].push(row('c3', 81000, 6500)); await ev(t, 'harness_notice', {id: 'c3', kind: 'compaction', before_tokens: 81000, after_tokens: 6500});
      await ev(t, 'done', {text: 'Done.', model: 'Codex:gpt-6.1-codex', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], session_id: SID, context: {...SNAP, tokens: 6500, compactions: 1}});
      await t.page.getByRole('button', {name: 'Send', exact: true}).waitFor(); await t.page.waitForTimeout(300); assert.match(await btn.innerText(), /compacted 3\u00d7/, 'the end of the turn counts it again');
      await btn.click(); const pop = t.page.getByRole('dialog', {name: 'Chat details'}); await pop.waitFor(); const items = pop.locator('[data-compaction-list] li');
      assert.equal(await items.count(), 3); assert.match(await items.last().innerText(), /393k to 7k tokens/); await items.first().click(); assert.ok(await pop.isVisible(), 'a press on the text of the panel closes it'); assert.match(await items.first().innerText(), /81k to 6\.5k tokens/); assert.match(await pop.locator('[data-fact=compaction]').innerText(), /compacted 3 times/);
      await shoot(t, `${at}-zen-details`, async () => { if (await pop.isHidden()) await btn.click(); await pop.waitFor(); }); await noOverflow(t);
      const label = t.page.locator('[data-picker-model]'); assert.ok(await label.evaluate(e => e.scrollWidth <= e.clientWidth), 'the count cuts the model name');
      await t.page.reload(); await btn.getByText('compacted 3\u00d7').waitFor();
    }}
  ];
}).concat([
  ...[[390, 844], [1024, 768], [1440, 900]].map(size => ({...spec, viewports: [size[0] > 760 ? 'desktop' : 'mobile'], name: `phone-chat ${size.join('x')}: the same composer in every state, with the control sizes of the screen`, fn: async t => {
    const at = size.join('x'), phone = size[0] <= 760; await open(t, size, {zen: false}); await shoot(t, `${at}-idle`); const idle = await measure(t); console.log(`    # ${at} idle: box and line ${idle.both}px, composer ${idle.composer}px`);
    assert.ok(idle.both <= (phone ? 76 : 66) && idle.line <= 25, JSON.stringify(idle)); assert.deepEqual(await actions(t), ['Send']);
    await run(t); await shoot(t, `${at}-running`); assert.deepEqual(await actions(t), ['Stop']); const before = await box(t, '[data-stop]');
    await composer(t).fill('Use the second host.'); await t.page.waitForTimeout(150); await shoot(t, `${at}-typing`); assert.deepEqual(await actions(t), ['Queue', 'Other ways to send', 'Stop']);
    assert.equal(await rows(t, CONTROLS), 1); assert.deepEqual(await box(t, '[data-stop]'), before); await noOverflow(t); if (phone) assert.deepEqual((await press(t, CONTROLS)).filter(a => a.w < TOUCH || a.h < TOUCH), [], 'a control is hard to press');
    assert.equal(await t.page.locator('[data-queue] .c-queue-t').evaluate(e => e.getBoundingClientRect().width > 1), !phone, 'the word Queue');
  }})),
  {...spec, name: 'phone-chat 360x800: text at 200% stays readable and nothing overlaps', fn: async t => {
    await open(t, [360, 800]); await run(t); await t.page.addStyleTag({content: 'html { font-size: 200% !important; }'}); await composer(t).fill('Use it'); await t.page.waitForTimeout(200); await shoot(t, '360x800-zen-text200');
    await noOverflow(t); assert.deepEqual(await overlaps(t, `${CONTROLS}, ${LINE}, textarea[role=combobox]`), []);
    const cut = await t.page.locator('[data-composer-line] .cm-l, textarea[role=combobox]').evaluateAll(es => es.filter(e => e.scrollWidth > e.clientWidth + 1 || (e.tagName === 'TEXTAREA' && e.scrollHeight > e.clientHeight + 1)).map(e => e.className || e.tagName)); assert.deepEqual(cut, []);
  }},
  {...spec, viewports: ['desktop', 'mobile'], name: 'phone-chat roles: a viewer sees the reason next to a disabled action, idle and during a run', fn: async t => {
    const size = [t.vp.width, t.vp.height]; await open(t, size, {role: 'viewer'}); await composer(t).fill('hello'); assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isDisabled());
    await t.page.getByRole('button', {name: 'About why Send is disabled'}).waitFor(); assert.deepEqual(await overlaps(t, CONTROLS), []); assert.equal(await rows(t, CONTROLS), 1); await noOverflow(t); await shoot(t, `${size.join('x')}-viewer`);
  }},
  {...spec, viewports: ['desktop', 'mobile'], name: 'phone-chat mini: the mini chat has the same composer, and its line is easy to press', fn: async t => {
    const size = [t.vp.width, t.vp.height]; await open(t, size, {zen: false}); await run(t); await t.page.getByRole('button', {name: 'Minimize chat'}).click(); const mini = t.page.getByRole('region', {name: 'Mini chat'}); await mini.waitFor(); await t.page.waitForTimeout(300); await shoot(t, `${size.join('x')}-mini`);
    const m = await measure(t); assert.ok(m.both <= (size[0] <= 760 ? 76 : 66), JSON.stringify(m)); assert.equal(await rows(t, CONTROLS), 1); assert.deepEqual(await overlaps(t, `${CONTROLS}, ${LINE}`), []);
    if (size[0] <= 760) assert.ok((await reach(t, LINE)).every(h => h >= TOUCH), 'press areas: ' + await reach(t, LINE));
    await t.page.locator(LINE).first().click(); const pop = t.page.getByRole('dialog', {name: 'Model and route'}); await pop.waitFor(); const r = await pop.boundingBox(); assert.ok(r.x >= 0 && r.x + r.width <= size[0] && r.y >= 0, 'the picker leaves the screen'); await noOverflow(t);
  }}
]));
