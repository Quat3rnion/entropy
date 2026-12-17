// M7.21: per-provider concurrency caps on the Providers page (GET /api/concurrency, PUT /api/concurrency/:provider_id {max}) and the chat
// "Model busy" answer. The controller is MOCKED with page.route, so the read-only pass writes nothing; the last test reads the live list only.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'concurrency');
const {json} = require('./_shared.cjs');
const {roles} = require('../../../../target/entropy-contracts/controller-route-hints.json');
const H = require('./orchestrator.cjs').helpers;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(300); };
const card = (t, id) => t.page.locator(`[data-provider="${id}"]`);
const conc = (t, id) => card(t, id).locator(`[data-conc="${id}"]`);
const input = o => o.locator('[data-conc-input]');
// 5.02: the cap form and counters live behind a disclosure; the state summary stays visible.
const openConc = async (t, id) => {
  const d = conc(t, id).locator('[data-conc-disclosure]');
  await d.locator('summary').waitFor();
  if (!(await d.evaluate(e => e.open))) await d.locator('summary').click();
};
const active = t => t.page.evaluate(() => Object.keys(document.activeElement.dataset).find(k => k.startsWith('conc')) ?? document.activeElement.tagName);
const signedIn = (t, role, route_hints) => {
  const fakeAuth = fake(t.page);
  return fakeAuth.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: 'user', name: 'Sam', role}, route_hints
  }));
};

const GEM = {id: 'prv-gem-1', name: 'Gemini key', kind: 'hosted', model: 'gemini-2.5-flash', endpoint: 'https://generativelanguage.googleapis.com', protocol: 'gemini', auth: {type: 'env', var: 'GEM_KEY'}, models: ['gemini-2.5-flash'], enabled: true};
const OAI = {id: 'prv-oai-1', name: 'Local vLLM', kind: 'local', model: 'qwen', endpoint: 'http://127.0.0.1:8000/v1', protocol: 'openai', auth: {type: 'none'}, models: ['qwen'], enabled: true};
const ANT = {id: 'prv-ant-1', name: 'Claude', kind: 'hosted', model: 'claude', endpoint: 'https://api.anthropic.com', protocol: 'anthropic', auth: {type: 'env', var: 'ANT_KEY'}, models: ['claude'], enabled: true};

// Behaves like f8c2861: GET lists only providers with a stored cap; PUT takes 0..10000 or null, answers 404 for an unknown provider and
// returns {provider_id, max}; a null max removes the row. `gone` holds ids the controller no longer knows (deleted in another tab).
function fakeGate(t, provs, {limits = [], gone = [], getStatus = 200} = {}) {
  fake(t.page).route(['GET /api/providers/{id}/secret'], r => json(r, {
    present: false, state: null, stale: false, identity: null, created_at: null, updated_at: null
  }));
  const st = {rows: limits.map(r => ({in_flight: 0, waiting: 0, ...r})), calls: [], gets: 0, gone: new Set(gone), counters: {}};
  fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], r => r.request().url().endsWith('/auth') ? json(r, {status: 'present'}) : json(r, provs), {url: /\/api\/providers(\/[^/]+\/auth)?$/});
  fake(t.page).route(['GET /api/concurrency', 'PUT /api/concurrency/{id}'], async r => {
    const req = r.request(), m = req.method(), id = decodeURIComponent(new URL(req.url()).pathname.split('/')[3] ?? '');
    if (m === 'GET') { st.gets++; if (getStatus !== 200) return json(r, {error: 'not found'}, getStatus); return json(r, st.rows.map(x => ({...x, ...(st.counters[x.provider_id] ?? {})}))); }
    const body = JSON.parse(req.postData() || '{}'); st.calls.push({m, id, body});
    if (body.max !== null && !(Number.isInteger(body.max) && body.max >= 0 && body.max <= 10000)) return json(r, {error: 'max must be a positive integer (0 pauses the provider)'}, 400);
    if (st.gone.has(id) || !provs.some(p => p.id === id)) return json(r, {error: `not found: ${id}`}, 404);
    st.rows = st.rows.filter(x => x.provider_id !== id); if (body.max !== null) st.rows.push({provider_id: id, max: body.max, in_flight: 0, waiting: 0});
    return json(r, {provider_id: id, max: body.max});
  });
  return st;
}

module.exports = suite('concurrency', [
  {name: 'concurrency: every provider card (Gemini, OpenAI-compatible local, Anthropic) has a Concurrency section under Capabilities; the cap is matched by provider_id, empty means No limit; the semantics and the starvation warning are shown', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeGate(t, [GEM, OAI, ANT], {limits: [{provider_id: OAI.id, max: 1, in_flight: 1, waiting: 3}]}); await cc(t, 'Providers'); await conc(t, GEM.id).locator('[data-conc-disclosure] summary').waitFor();
    for (const p of [GEM, OAI, ANT]) await openConc(t, p.id);
    assert.equal(st.gets, 1, 'the cap list is read once for all cards');
    for (const p of [GEM, OAI, ANT]) { const c = conc(t, p.id); assert.equal((await c.locator('legend').innerText()).trim(), 'Concurrency'); assert.ok(await c.locator('[data-conc-input]').isVisible(), p.name); }
    const g = conc(t, GEM.id); assert.equal(await g.locator('[data-conc-input]').inputValue(), ''); assert.equal(await g.locator('[data-conc-input]').getAttribute('placeholder'), 'No limit'); assert.match(await g.locator('[data-conc-summary]').innerText(), /^No limit/);
    assert.equal(await g.locator('[data-conc-live]').count(), 0, 'counters shown without a cap'); assert.ok(await g.locator('[data-conc-clear]').isDisabled());
    const o = conc(t, OAI.id); assert.equal(await o.locator('[data-conc-input]').inputValue(), '1'); assert.match(await o.locator('[data-conc-counters]').innerText(), /1 of 1 in flight, 3 waiting/);
    assert.match(await g.locator('[data-conc-about]').textContent(), /bounds the chat and scheduled-prompt requests[\s\S]*same time[\s\S]*card runs do not check the cap[\s\S]*chat fails fast with "Model busy"[\s\S]*scheduled prompt is queued[\s\S]*0 pauses chat and scheduled prompts[\s\S]*empty field means no limit/);
    assert.equal(await g.locator('[data-conc-warn]').count(), 0, 'CC-17: the low-cap warning shows without a cap');
    const w = o.locator('[data-conc-warn]'); assert.match(await w.innerText(), /low cap makes chat answer "Model busy"/); assert.ok(await w.evaluate(e => e.classList.contains('warn') && !e.classList.contains('bad')), 'the warning is not warning-toned');
    const order = await card(t, GEM.id).evaluate(e => { const c = e.querySelector('[data-caps]'), n = e.querySelector('[data-conc]'); return c && n ? !!(c.compareDocumentPosition(n) & Node.DOCUMENT_POSITION_FOLLOWING) : 'missing'; }); assert.equal(order, true, 'Concurrency is not under Capabilities');
    await noOverflow(t); await o.scrollIntoViewIfNeeded(); await t.shot(`conc-cards-${t.vpName}.png`);
  }},
  {name: 'concurrency access: an owner can save and clear the selected provider cap; invalid text blocks Save with a reason', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'owner');
    const st = fakeGate(t, [GEM, OAI]); await cc(t, 'Providers'); const g = conc(t, GEM.id), input = g.locator('[data-conc-input]'), save = g.locator('[data-conc-save]'); await openConc(t, GEM.id); await input.waitFor(); assert.ok(await save.isDisabled());
    for (const bad of ['-1', '2.5', '10001', 'four']) { await input.fill(bad); assert.ok(await save.isDisabled(), bad); assert.ok((await g.locator('[data-conc-problem]').innerText()).length > 0); assert.equal(await input.getAttribute('aria-invalid'), 'true'); }
    assert.equal(st.calls.length, 0);
    await input.fill('4'); assert.ok(await save.isEnabled(), 'Save cap is disabled for the owner'); await input.press('Enter'); await g.locator('[data-conc-live]').waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'PUT', id: GEM.id, body: {max: 4}});
    assert.match(await g.locator('[data-conc-summary]').innerText(), /At most 4 concurrent inference requests/); assert.match(await g.locator('[data-conc-counters]').innerText(), /0 of 4 in flight, 0 waiting/); assert.equal(await input.inputValue(), '4');
    assert.equal(await conc(t, OAI.id).locator('[data-conc-live]').count(), 0, 'the cap leaked to another provider'); await g.scrollIntoViewIfNeeded(); await t.shot(`conc-saved-${t.vpName}.png`);
    await g.locator('[data-conc-clear]').click(); await g.locator('[data-conc-live]').waitFor({state: 'detached'}); assert.deepEqual(st.calls.at(-1), {m: 'PUT', id: GEM.id, body: {max: null}});
    assert.equal(await input.inputValue(), ''); assert.match(await g.locator('[data-conc-summary]').innerText(), /^No limit/); assert.equal(await g.locator('[data-conc-error]').count(), 0); await noOverflow(t);
  }},
  ...['denied', 'missing'].map(state => ({
    name: `concurrency access: ${state} cap permission blocks writes and shows a selectable reason`, viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
      const role = state === 'denied' ? 'operator' : 'owner';
      const hints = roles[role].hints.filter(h => state !== 'missing' || h.method !== 'PUT' || h.path !== '/api/concurrency/{id}');
      await signedIn(t, role, hints);
      const st = fakeGate(t, [GEM], {limits: [{provider_id: GEM.id, max: 2}]});
      await cc(t, 'Providers');
      const g = conc(t, GEM.id);
      await openConc(t, GEM.id);
      await input(g).fill('3');
      assert.ok(await g.getByRole('button', {name: 'Save cap'}).isDisabled());
      assert.ok(await g.getByRole('button', {name: 'Clear cap'}).isDisabled());
      await input(g).press('Enter');
      const why = g.getByRole('status');
      assert.ok(await why.isVisible(), 'the access diagnostic is not visible beside the cap controls');
      const text = await why.innerText();
      if (state === 'missing') {
        assert.match(text, /controller did not report access/i);
        assert.match(text, /reload/i);
        assert.match(text, /matching versions/i);
        assert.doesNotMatch(text, /Control Center, Access/);
      } else {
        assert.match(text, /needs the admin role/i);
        assert.match(text, /operator/);
        assert.doesNotMatch(text, /matching versions/i);
      }
      await why.click({clickCount: 3});
      assert.equal(await t.page.evaluate(() => getSelection().toString().trim()), text.trim());
      assert.deepEqual(st.calls, []);
      await noOverflow(t); await t.shot(`conc-access-${state}-${t.vpName}.png`);
    }
  })),
  {name: 'concurrency: 0 is a pause, not No limit: it is sent as max 0 and the card says the controller refuses every request; emptying the field sends null', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeGate(t, [OAI]); await cc(t, 'Providers'); const o = conc(t, OAI.id), input = o.locator('[data-conc-input]'); await openConc(t, OAI.id); await input.waitFor();
    await input.fill('0'); await o.locator('[data-conc-save]').click(); await o.locator('[data-conc-live]').waitFor(); assert.deepEqual(st.calls.at(-1).body, {max: 0});
    assert.match(await o.locator('[data-conc-summary]').innerText(), /Paused \(cap 0\)[\s\S]*refuses every inference request/); assert.equal(await input.inputValue(), '0'); await o.scrollIntoViewIfNeeded(); await t.shot('conc-paused.png');
    await input.fill(''); await o.locator('[data-conc-save]').click(); await o.locator('[data-conc-live]').waitFor({state: 'detached'}); assert.deepEqual(st.calls.at(-1).body, {max: null});
  }},
  {name: 'concurrency: Refresh reads the counters again and shows what the controller reports, with no invented values', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeGate(t, [OAI], {limits: [{provider_id: OAI.id, max: 3, in_flight: 0, waiting: 0}]}); await cc(t, 'Providers'); const o = conc(t, OAI.id); await openConc(t, OAI.id); await o.locator('[data-conc-counters]').waitFor();
    assert.match(await o.locator('[data-conc-counters]').innerText(), /0 of 3 in flight, 0 waiting/); const before = st.gets;
    st.counters[OAI.id] = {in_flight: 3, waiting: 5}; await o.getByRole('button', {name: `Refresh the request counters of ${OAI.name}`}).focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => /3 of 3 in flight, 5 waiting/.test(document.querySelector('[data-conc-counters]')?.textContent ?? '')); assert.equal(st.gets, before + 1); assert.equal(st.calls.length, 0, 'Refresh wrote something');
  }},
  {name: 'concurrency: a PUT for a provider the controller no longer knows shows the 404 in that card as an alert; the field keeps the typed value', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeGate(t, [GEM, OAI], {gone: [GEM.id]}); await cc(t, 'Providers'); const g = conc(t, GEM.id), input = g.locator('[data-conc-input]'); await openConc(t, GEM.id); await input.waitFor();
    await input.fill('2'); await g.locator('[data-conc-save]').click(); const e = g.locator('[data-conc-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.ok(await e.evaluate(x => x.classList.contains('bad')));
    assert.match(await e.innerText(), new RegExp(`not found: ${GEM.id}[\\s\\S]*404`)); assert.equal(await input.inputValue(), '2'); assert.equal(await conc(t, OAI.id).locator('[data-conc-error]').count(), 0, 'the error leaked to another card');
    await noOverflow(t); await e.scrollIntoViewIfNeeded(); await t.shot(`conc-404-${t.vpName}.png`);
  }},
  {name: 'concurrency: a failed cap read is an alert with Retry in each card; a controller without the endpoint (404) gets a status note, not an error', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeGate(t, [OAI], {getStatus: 500}); await cc(t, 'Providers'); const o = conc(t, OAI.id), e = o.locator('[data-conc-read-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.equal(await o.locator('[data-conc-input]').count(), 0, 'a cap form is shown with no data');
    await o.scrollIntoViewIfNeeded(); await t.shot('conc-read-error.png'); await fake(t.page).unroute(['GET /api/concurrency', 'PUT /api/concurrency/{id}']); await fake(t.page).unroute(['GET /api/providers', 'GET /api/providers/{id}/auth']); fakeGate(t, [OAI], {getStatus: 404}); await e.getByRole('button', {name: 'Retry'}).click();
    const a = o.locator('[data-conc-absent]'); await a.waitFor(); assert.equal(await a.getAttribute('role'), 'status'); assert.match(await a.innerText(), /does not offer concurrency caps/);
  }},
  {name: 'concurrency: at 360px the field and the Save and Clear buttons wrap inside the card; the buttons are the field height; the controls are reachable by Tab', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.setViewportSize({width: 360, height: 780}); fakeGate(t, [OAI], {limits: [{provider_id: OAI.id, max: 1, in_flight: 1, waiting: 2}]}); await cc(t, 'Providers'); const o = conc(t, OAI.id); await openConc(t, OAI.id); await o.locator('[data-conc-input]').waitFor(); await o.scrollIntoViewIfNeeded();
    const box = await o.boundingBox(), cb = await card(t, OAI.id).boundingBox(); assert.ok(box.x >= cb.x - 1 && box.x + box.width <= cb.x + cb.width + 1, 'the section leaves the card');
    for (const s of ['[data-conc-input]', '[data-conc-save]', '[data-conc-clear]', '[data-conc-refresh]']) { const b = await o.locator(s).boundingBox(); assert.ok(b.x >= 0 && b.x + b.width <= 360, s + ' is clipped'); }
    const h = await o.locator('[data-conc-input]').evaluate(e => e.getBoundingClientRect().height), hb = await o.locator('[data-conc-clear]').evaluate(e => e.getBoundingClientRect().height); assert.ok(Math.abs(h - hb) <= 1, `button ${hb} vs field ${h}`);
    await o.locator('[data-conc-input]').focus(); const seen = [await active(t)]; for (let i = 0; i < 2; i++) { await t.page.keyboard.press('Tab'); seen.push(await active(t)); }
    assert.deepEqual(seen, ['concInput', 'concClear', 'concRefresh'], 'tab order (Save is disabled until the value changes)'); await input(o).fill('3'); await t.page.keyboard.press('Tab'); assert.equal(await active(t), 'concSave');
    await noOverflow(t); await t.shot('conc-360.png');
  }},
  {name: 'concurrency: a high cap is not shown as a failure and cap 0 clearly warns about the pause', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeGate(t, [OAI], {limits: [{provider_id: OAI.id, max: 8, in_flight: 0, waiting: 0}]}); await cc(t, 'Providers'); const o = conc(t, OAI.id); await o.locator('[data-conc-summary]').waitFor();
    assert.equal(await o.locator('[data-conc-warn]').count(), 0, 'a high cap looks like a failure');
    assert.match(await o.locator('[data-conc-summary]').innerText(), /^At most 8 concurrent inference requests/);
    await openConc(t, OAI.id); await input(o).fill('0'); await o.locator('[data-conc-save]').click(); const w = o.locator('[data-conc-warn][data-conc-state=paused]'); await w.waitFor();
    assert.match(await w.innerText(), /Paused \(cap 0\)[\s\S]*refuses every inference request/);
    assert.ok(await w.evaluate(e => e.classList.contains('warn') && !e.classList.contains('bad')), 'the pause warning is not error-toned');
    await o.scrollIntoViewIfNeeded(); await t.shot('conc-high-and-paused.png');
  }},
  {name: 'chat: a "Model busy" answer at the cap is its own warning-toned message, distinct from other model failures, with the controller text and a way to Providers', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const msg = 'provider Local vLLM (prv-oai-1) is at its concurrency limit (2); waited 0ns — the request was not started';
    H.fakeChat(t, {respond: {'hello busy': {text: 'Model busy: ' + msg, error: msg, commands: [], skills: [], tool_calls: [], actions: []}, 'hello broken': {text: '', error: 'provider returned HTTP 401', commands: [], skills: [], tool_calls: [], actions: []}}});
    await H.chatOpen(t); await H.send(t, 'hello busy'); const busy = t.page.locator('[data-model-busy]'); await busy.waitFor();
    const n = busy.locator('[data-chat-busy]'); assert.equal(await n.getAttribute('role'), 'alert'); assert.ok(await n.evaluate(e => e.classList.contains('warn') && !e.classList.contains('bad')), 'busy is not warning-toned');
    assert.match(await n.innerText(), /^Model busy\.[\s\S]*Local vLLM \(prv-oai-1\) is at its concurrency limit \(2\)/); assert.equal(await busy.locator('[data-model-state]').getAttribute('data-model-state'), 'busy'); const bg = await busy.evaluate(e => getComputedStyle(e).backgroundColor), bgOther = () => t.page.locator('[data-model-failed]:not([data-model-busy])').evaluate(e => getComputedStyle(e).backgroundColor);
    assert.match(await busy.innerText(), /concurrency cap[\s\S]*did not start this request/); assert.equal(await busy.getByRole('button', {name: 'Open Control Center, Providers'}).count(), 1); await t.shot(`conc-chat-busy-${t.vpName}.png`);
    await H.send(t, 'hello broken'); const other = t.page.locator('[data-model-failed]:not([data-model-busy])'); await other.waitFor();
    assert.match(await other.innerText(), /No model answered\.[\s\S]*HTTP 401/); assert.equal(await other.locator('[data-chat-busy]').count(), 0); assert.equal(await other.locator('[data-model-state]').getAttribute('data-model-state'), 'error'); assert.notEqual(await bgOther(), bg, 'busy and failed turns look the same'); await noOverflow(t);
  }},
  {name: 'live read-only: each provider card shows the cap the controller stores for its provider_id, or No limit', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const r = await fetch(BASE + 'api/concurrency'); if (r.status === 404) throw Object.assign(new Error('this controller has no concurrency endpoint'), {skip: true});
    const rows = await r.json(), provs = await (await fetch(BASE + 'api/providers')).json(); if (!provs.length) throw Object.assign(new Error('this controller has no providers'), {skip: true});
    await cc(t, 'Providers'); await conc(t, provs[0].id).locator('[data-conc-disclosure] summary').waitFor();
    for (const p of provs) { await openConc(t, p.id); const row = rows.find(x => x.provider_id === p.id && x.max != null), c = conc(t, p.id); assert.equal(await c.locator('[data-conc-input]').inputValue(), row ? String(row.max) : '', p.name); assert.equal(await c.locator('[data-conc-live]').count(), row ? 1 : 0, p.name); }
    await t.shot('conc-live.png');
  }}
]);
