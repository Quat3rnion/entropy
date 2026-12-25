// Chat on a phone: the controls of a running turn stay in one row, Zen gives the screen to the messages, and no control wraps alone.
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

async function open(t, [width, height], {zen = true, spend = SPEND} = {}) {
  await t.page.setViewportSize({width, height});
  await t.page.addInitScript(STREAM); await t.page.addInitScript(PREFS, zen);
  const sessions = [H.SESS(SID, 'Operator chat', 'running')];
  H.fakeChat(t, {sessions, usage: {input_tokens: 1200, output_tokens: 5400, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 90000, records: 3, output_tokens_per_second: 52.8}});
  const F = fake(t.page);
  await F.route(['GET /api/context'], r => json(r, SNAP), {url: /\/api\/context\?/});
  await F.route(['GET /api/providers'], r => json(r, [PROVIDER]));
  await F.route(['GET /api/model-routes'], r => json(r, [{key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-c', model: 'gpt-6.1-codex'}, fallbacks: []}]));
  await F.route(['GET /api/projects/{id}/spending/chat', 'GET /api/sessions/{id}/spending'], r => json(r, {spend}));
  await F.route(['GET /api/sessions/{session}/injections'], r => json(r, []));
  await F.route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [{...base, id: 'general', name: 'general'}]}));
  await H.agentAuth(t, 'owner', false);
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
const CONTROLS = '[data-composer-toolbar] :is(button, [data-spend])';
const overlaps = (t, sel) => t.page.locator(sel).evaluateAll(es => {
  const b = es.map(e => ({r: e.getBoundingClientRect(), n: e.getAttribute('aria-label') || e.textContent.trim()})).filter(x => x.r.width > 1 && x.r.height > 1), bad = [];
  for (let i = 0; i < b.length; i++) for (let j = i + 1; j < b.length; j++) if (b[i].r.left < b[j].r.right - 0.5 && b[j].r.left < b[i].r.right - 0.5 && b[i].r.top < b[j].r.bottom - 0.5 && b[j].r.top < b[i].r.bottom - 0.5) bad.push(`${b[i].n} / ${b[j].n}`);
  return bad;
});
// The touch area of a control is its box, or the larger ::before area that takes the press for a small mark.
const small = (t, scope) => t.page.evaluate(([scope, min]) => [...document.querySelectorAll(scope)].filter(e => { const r = e.getBoundingClientRect(); return r.width > 1 && r.height > 1 && getComputedStyle(e).visibility !== 'hidden'; }).map(e => {
  const r = e.getBoundingClientRect(), b = getComputedStyle(e, '::before'), grow = b.content !== 'none' && b.position === 'absolute' ? -2 * parseFloat(b.top) : 0;
  return {n: e.getAttribute('aria-label') || e.textContent.trim(), w: Math.round(r.width + Math.max(0, grow)), h: Math.round(r.height + Math.max(0, grow))};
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
    {...spec, name: `phone-chat ${at}: Steer, Queue and Stop stay in one row, in at most two rows of controls, and Stop keeps its place`, fn: async t => {
      await open(t, size); await shoot(t, `${at}-zen-idle`); await run(t); await shoot(t, `${at}-zen-running`);
      assert.equal(await rows(t, ':is([data-steer], [data-queue], [data-stop])'), 1, 'a run control wraps to a line of its own');
      assert.ok(await rows(t, CONTROLS) <= 2, `the composer has ${await rows(t, CONTROLS)} rows of controls`);
      assert.deepEqual(await overlaps(t, CONTROLS), []);
      const stop = () => box(t, '[data-stop]'), before = await stop();
      await composer(t).fill('Use the second host.'); await t.page.waitForTimeout(150);
      const typed = await stop(); assert.ok(Math.abs(typed.right - before.right) < 1 && Math.abs(typed.top - before.top) < 1, `Stop moved: ${JSON.stringify([before, typed])}`);
      const foot = await box(t, '.foot'); assert.ok(typed.bottom <= foot.top, 'Stop is under the footer');
      await noOverflow(t);
    }},
    {...spec, name: `phone-chat ${at}: the text area starts with one line and grows with the text`, fn: async t => {
      await open(t, size); const one = (await box(t, 'textarea[role=combobox]')).height;
      assert.ok(one <= TOUCH + 1, `an empty text area is ${one}px high`);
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
      for (const loc of [pop.locator('[data-chat-density-toggle]'), pop.locator('[data-zen-toggle]'), pop.getByRole('button', {name: 'Minimize chat'}), pop.getByRole('combobox', {name: 'Chat profile'}), pop.locator('[data-speed]'), pop.getByRole('region', {name: 'Active jobs'})]) assert.ok(await loc.isVisible(), 'not in Chat options: ' + loc);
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
    {...spec, name: `phone-chat ${at}: controls are at least 44px, of one height, with a centred mark; the handle is in the centre`, fn: async t => {
      await open(t, size, {zen: false}); await run(t); await shoot(t, `${at}-running`);
      console.log(`    # ${at} running without Zen: messages ${((await share(t)) * 100).toFixed(1)}% of the web view`);
      assert.deepEqual(await small(t, '.topbar button, .console > .c-head button, [data-composer-toolbar] button'), []);
      const heights = await t.page.locator('.console > .c-head button:not(.info-btn)').evaluateAll(es => [...new Set(es.map(e => e.getBoundingClientRect().height).filter(Boolean).map(Math.round))]);
      assert.equal(heights.length, 1, 'header controls have different heights: ' + heights);
      const mark = await t.page.getByRole('button', {name: 'Minimize chat'}).evaluate(b => { const p = b.querySelector('path').getBoundingClientRect(), r = b.getBoundingClientRect(); return {x: p.left + p.width / 2 - r.left - r.width / 2, y: p.top + p.height / 2 - r.top - r.height / 2}; });
      assert.ok(Math.abs(mark.x) <= 1 && Math.abs(mark.y) <= 1, 'the minimize mark is off the centre: ' + JSON.stringify(mark));
      assert.equal(await t.page.locator('[data-role-chip]').first().evaluate(e => getComputedStyle(e).borderTopWidth), '0px', 'the role is a pill in a box');
      const g = await t.page.evaluate(() => { const h = document.querySelector('.composer [role=separator]').getBoundingClientRect(), c = document.querySelector('.composer').getBoundingClientRect(), u = document.querySelector('.chat-usage > summary').getBoundingClientRect(); return {off: h.left + h.width / 2 - c.left - c.width / 2, clear: u.left - (h.left + h.width / 2 + 16)}; });
      assert.ok(Math.abs(g.off) <= 1, `the handle is ${g.off}px from the centre`); assert.ok(g.clear > 0, 'the usage text covers the handle');
      assert.ok(await rows(t, CONTROLS) <= 2); assert.equal(await rows(t, '.console > .c-head :is(button, .badge)'), 2, 'the run state wraps to a line of its own'); await noOverflow(t);
    }},
    {...spec, name: `phone-chat ${at}: the model name, the cost and the session ID are short and honest`, fn: async t => {
      await open(t, size); await run(t);
      const label = t.page.locator('[data-picker-label]');
      assert.equal(await label.textContent(), 'gpt-6.1-codex \u00b7 Codex (ChatGPT subscription)');
      const seen = await label.evaluate(e => { const m = e.querySelector('[data-picker-model]')?.getBoundingClientRect(), r = e.getBoundingClientRect(); return m ? m.right <= r.right + 0.1 && e.firstElementChild.scrollWidth <= e.firstElementChild.clientWidth : false; });
      assert.ok(seen, 'the model name is cut');
      const free = await t.page.evaluate(() => { const row = [...document.querySelectorAll('[data-composer-toolbar] button')].filter(b => b.offsetParent), pick = row.find(b => b.getAttribute('aria-label')?.startsWith('Model:')).getBoundingClientRect(); const same = row.map(b => b.getBoundingClientRect()).filter(r => r.top < pick.bottom && r.bottom > pick.top); return document.querySelector('[data-composer-toolbar]').getBoundingClientRect().right - Math.max(...same.map(r => r.right)); });
      assert.ok(free <= 16, `${free}px of the picker row is free`);
      const cost = t.page.locator('[data-composer-toolbar] [data-spend]'); assert.equal((await cost.innerText()).replace(/\s+/g, ' '), '3 calls unpriced');
      assert.ok(await cost.evaluate(e => e.scrollHeight <= e.clientHeight + 1 && e.scrollWidth <= e.clientWidth + 1), 'the cost text is cut');
      await t.page.getByRole('button', {name: 'About the composer'}).click(); assert.match(await t.page.locator('[data-limit][data-open=true]').innerText(), /The cost is unknown: 3 calls have no price\./); await t.page.keyboard.press('Escape');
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
      assert.equal(await rows(t, ':is([data-steer], [data-queue], [data-stop])'), 1); await noOverflow(t);
    }}
  ];
}));
