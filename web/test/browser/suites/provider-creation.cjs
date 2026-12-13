// t_8e6b4a0b: 5.17 — provider creation reports the discovery outcome (failed probe, valid empty
// catalogue and successful discovery are distinct, the cause is sanitized, and the retry is the card's
// Refresh models, never a second provider) and 5.02 — on a phone Test and Edit lead the card actions,
// Delete sits in its own group, and the advanced sections are closed disclosures. The controller is
// MOCKED with page.route, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'provider-creation');
const {json} = require('./_shared.cjs');
const H = {addProvider: (...a) => require('./orchestrator.cjs').helpers.addProvider(...a)};

const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(250); };
const card = (t, id) => t.page.locator(`[data-provider="${id}"]`);
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };

const PRESETS = [
  {id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true},
  {id: 'local', name: 'Local server (custom URL)', kind: 'openai', base_url: '', auth: 'local', verified: true}
];

// Behaves like the controller's create path: the record is saved and the 201 carries the discovery
// outcome the test configures. `discovery: null` answers a record with no discovery field (older controller).
function fakeCreate(t, discovery, {seed = []} = {}) {
  const st = {list: seed.map(p => JSON.parse(JSON.stringify(p))), calls: [], next: 1};
  fake(t.page).route(['GET /api/providers/{id}/secret'], r => json(r, {present: false, state: null, stale: false, identity: null, created_at: null, updated_at: null}));
  fake(t.page).route(['GET /api/providers', 'POST /api/providers', 'POST /api/providers/{id}/models/refresh', 'PUT /api/providers/{id}', 'GET /api/providers/{id}/auth'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts.slice(1).join('/');
    if (m !== 'GET') st.calls.push({m, path: u.pathname.replace('/api', '')});
    if (!id && m === 'GET') return json(r, st.list);
    if (!id && m === 'POST') {
      const b = JSON.parse(req.postData() || '{}');
      const rec = {id: `prv-new-${st.next++}`, enabled: true, ...b, models: discovery?.models ?? []};
      st.list.push(rec);
      const body = {...rec};
      if (discovery) body.discovery = discovery;
      return json(r, body, 201);
    }
    if (sub === 'auth') return json(r, {status: 'present'});
    if (sub === 'models/refresh') { const p = st.list.find(x => x.id === id); if (p) p.models = ['retry-1']; return json(r, {id, ok: true, status: 200, models: p ? p.models : [], error: null}); }
    if (m === 'PUT') { const i = st.list.findIndex(p => p.id === id); st.list[i] = JSON.parse(req.postData() || '{}'); return json(r, st.list[i]); }
    return r.continue();
  });
  fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
  return st;
}

// Fill the custom-endpoint form and press Create provider. Returns the notice element.
async function createProvider(t, name) {
  await H.addProvider(t, 'custom');
  const form = t.page.locator('#pv-form');
  await form.getByLabel('Name (required)', {exact: true}).fill(name);
  await form.getByLabel('Model (required)', {exact: true}).fill('m-1');
  await form.getByLabel(/^Endpoint/).fill('https://new.example/v1');
  await form.getByRole('button', {name: 'Environment variable'}).click();
  await form.getByLabel(/Environment variable NAME/).fill('NEW_KEY');
  await form.getByRole('button', {name: 'Create provider'}).click();
  const notice = t.page.locator('.note.ok', {hasText: 'Provider created.'});
  await notice.waitFor();
  return notice;
}

const PV = {id: 'prv-seed-1', name: 'Seeded main', kind: 'hosted', model: 'big-1', endpoint: 'https://api.example/v1', protocol: 'openai', auth: {type: 'env', var: 'MAIN_KEY'}, models: ['big-1'], enabled: true};

module.exports = suite('provider-creation', [
  {name: '5.17: a create whose discovery found models says how many, and the record is listed', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeCreate(t, {ok: true, status: 200, models: ['m-1', 'm-2'], error: null});
    await cc(t, 'Providers');
    const notice = await createProvider(t, 'Fresh discovery');
    assert.match(await notice.innerText(), /2 models were discovered/);
    assert.doesNotMatch(await notice.innerText(), /discovery failed|listed no models/i);
    const item = t.page.locator('[data-provider]', {hasText: 'Fresh discovery'}); await item.waitFor();
    assert.equal(st.calls.filter(c => c.m === 'POST' && c.path === '/providers').length, 1, 'exactly one create request');
    await t.shot('pc-created-with-models.png'); await noOverflow(t);
  }},
  {name: '5.17: a valid empty catalogue is not reported as a failure and keeps the typed model', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCreate(t, {ok: true, status: 200, models: [], error: null});
    await cc(t, 'Providers');
    const notice = await createProvider(t, 'Quiet endpoint');
    assert.match(await notice.innerText(), /endpoint answered but listed no models[\s\S]*model you chose is used/);
    assert.doesNotMatch(await notice.innerText(), /discovery failed/i);
    await t.shot('pc-created-empty.png'); await noOverflow(t);
  }},
  {name: '5.17: a failed probe says so with the sanitized cause; Retry discovery is the card Refresh models and never creates a second provider', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeCreate(t, {ok: false, status: 401, models: [], error: 'upstream said: invalid api key [redacted]'});
    await cc(t, 'Providers');
    const notice = await createProvider(t, 'Broken endpoint');
    assert.match(await notice.innerText(), /provider is saved, but discovery failed[\s\S]*invalid api key/);
    assert.match(await notice.innerText(), /Refresh models on the provider card/);
    const item = t.page.locator('[data-provider]', {hasText: 'Broken endpoint'}); await item.waitFor();
    // The provider stays editable.
    assert.equal(await item.getByRole('button', {name: 'Edit'}).count(), 1);
    // Retry discovery through the card: one models/refresh POST, no second create.
    await item.getByRole('button', {name: 'Refresh the models of Broken endpoint'}).click();
    const note = item.locator('[data-refresh]').first(); await note.waitFor();
    assert.match(await note.innerText(), /Model refresh worked/);
    assert.deepEqual(st.calls.filter(c => c.m === 'POST'), [{m: 'POST', path: '/providers'}, {m: 'POST', path: '/providers/prv-new-1/models/refresh'}], 'retry discovery posted only to the refresh endpoint');
    assert.equal(st.list.length, 1, 'no duplicate provider');
    await t.shot('pc-create-failed-retry.png'); await noOverflow(t);
  }},
  {name: '5.02: at 360px Test and Edit lead the card actions inside the viewport, Delete sits in its own group, and the advanced sections are closed', viewports: ['mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCreate(t, null, {seed: [PV]});
    await cc(t, 'Providers');
    const item = card(t, PV.id); await item.waitFor();
    const actions = item.locator('[data-provider-actions]');
    const names = await actions.locator('button').evaluateAll(es => es.map(e => e.textContent.trim()));
    assert.deepEqual(names.slice(0, 2), ['Test', 'Edit'], 'Test and Edit are not the first actions');
    for (const [label, re] of [['Test', /^Test provider/], ['Edit', /^Edit provider/]]) {
      const b = actions.getByRole('button', {name: re});
      await b.scrollIntoViewIfNeeded();
      const box = await b.boundingBox();
      assert.ok(box.x >= 0 && box.x + box.width <= 360, `${label} is clipped at 360px`);
    }
    const danger = item.locator('[data-provider-danger]');
    assert.equal(await danger.getByRole('button', {name: 'Delete'}).count(), 1, 'Delete is not in its own group');
    assert.equal(await actions.getByRole('button', {name: 'Delete'}).count(), 0, 'Delete shares the everyday actions');
    // The advanced sections are disclosures, closed by default: the card stays short.
    for (const sel of [`[data-caps-disclosure="${PV.id}"]`, `[data-conc-disclosure]`]) {
      const d = item.locator(sel); await d.waitFor();
      assert.equal(await d.evaluate(e => e.open), false, `${sel} is open by default`);
    }
    await item.scrollIntoViewIfNeeded(); await t.shot('pc-card-mobile.png'); await noOverflow(t);
  }}
]);
