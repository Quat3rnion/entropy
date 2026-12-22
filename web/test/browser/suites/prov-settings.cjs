// t_98795a07: per-provider request settings on the Providers page. The read-only tests drive a stateful
// fake of the controller (the read-only pass writes nothing): the TLS toggle exists only for a local
// provider, the per-model editors offer known models through a searchable select, an empty model list is
// an honest empty state, and the controller's refusals are mirrored inline. The WRITE test configures a
// real scratch controller end to end: a manual model, a per-model context window and reasoning effort,
// custom headers (plus the real 400 for a reserved name), TLS skip on a local provider and the numerics.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'prov-settings');
const {json} = require('./_shared.cjs');
const {roles} = require('../../../../target/entropy-contracts/controller-route-hints.json');

const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(300); };
const card = (t, id) => t.page.locator(`[data-provider="${id}"]`);
const panel = (t, id) => card(t, id).locator(`[data-ps="${id}"]`);
const openPanel = async (t, id) => {
  const p = panel(t, id);
  await p.locator('summary').waitFor();
  if (!(await p.evaluate(e => e.open))) await p.locator('summary').click();
  await p.locator('[data-ps-save]').waitFor();
};
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
// Open one of the panel's model pickers and choose a model. The list is portaled to <body>.
const pickModel = async (t, scope, model) => {
  const input = scope.locator('input[role=combobox]');
  await input.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(150);
  await input.click(); await t.page.locator('ul[role=listbox]').waitFor(); await t.page.waitForTimeout(100);
  await t.page.locator('ul[role=listbox]').getByRole('option', {name: model}).first().click();
  await t.page.waitForTimeout(150);
};
const api = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let j; try { j = JSON.parse(text); } catch { j = text; }
  return {status: r.status, body: j};
};
const waitProvider = async (id, check, what) => {
  for (let i = 0; i < 60; i++) {
    const r = await fetch(BASE + 'api/providers'); const list = await r.json();
    const p = list.find(x => x.id === id);
    if (p && check(p)) return p;
    await new Promise(res => setTimeout(res, 250));
  }
  throw new Error(`timed out waiting for: ${what}`);
};

const base = (over = {}) => ({
  id: 'prv-ps-1', name: 'Settings local', kind: 'local', model: 'srv-default', endpoint: 'http://127.0.0.1:9/v1',
  protocol: 'openai', auth: {type: 'none'}, models: [], enabled: true, context_windows: {}, modalities: {},
  models_dev_provider: null, headers: {}, request_timeout_secs: null, max_retries: null, retry_base_delay_ms: null,
  reasoning_effort: {}, tls_skip_verify: false, ...over,
});

// A stateful fake: GET lists the seed, PUT replaces the record and returns it, the auth probe answers
// not_required for a none reference. Every call is recorded so a test can assert nothing was sent.
function fakeProviders(t, seed) {
  const st = {list: seed.map(p => JSON.parse(JSON.stringify(p))), calls: []};
  fake(t.page).route(['GET /api/providers', 'PUT /api/providers/{id}', 'GET /api/providers/{id}/auth'], async r => {
    const req = r.request(), m = req.method(), parts = new URL(req.url()).pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1];
    if (sub === 'auth') return json(r, {status: st.list.find(p => p.id === id)?.auth?.type === 'none' ? 'not_required' : 'present'});
    if (m === 'GET') return json(r, st.list);
    const body = JSON.parse(req.postData() || '{}'); st.calls.push({m, id, body});
    const i = st.list.findIndex(p => p.id === id); st.list[i] = body;
    return json(r, body);
  });
  return st;
}
const signedIn = (t, role, route_hints) => {
  const fakeAuth = fake(t.page);
  return fakeAuth.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: 'user', name: 'Sam', role}, route_hints
  }));
};

module.exports = suite('prov-settings', [
  {name: 'prov-settings: a local provider card offers the settings panel with the TLS toggle and its danger note; a hosted card has no toggle; a provider with no models shows the honest empty state and the pickers only offer known models', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const LOCAL = base({id: 'prv-local-1'});
    const HOSTED = base({id: 'prv-hosted-1', name: 'Settings hosted', kind: 'hosted', endpoint: 'https://hosted.example/v1', models: ['hosted-model']});
    fakeProviders(t, [LOCAL, HOSTED]); await cc(t, 'Providers');
    await openPanel(t, LOCAL.id);
    const lp = panel(t, LOCAL.id);
    assert.ok(await lp.locator('[data-tls]').isVisible(), 'the local card has the TLS toggle');
    assert.match(await lp.locator('[data-tls-note]').innerText(), /self-signed certificate/);
    assert.ok(await lp.locator('[data-ps-no-models]').isVisible(), 'no models: the honest empty state');
    assert.equal(await lp.locator('[data-ctx] input[role=combobox]').count(), 0, 'no picker without a model');
    await lp.scrollIntoViewIfNeeded(); await t.shot(`prov-settings-local-empty-${t.vpName}.png`);
    await openPanel(t, HOSTED.id);
    const hp = panel(t, HOSTED.id);
    assert.equal(await hp.locator('[data-tls]').count(), 0, 'a hosted provider never shows the TLS toggle');
    assert.equal(await hp.locator('[data-ps-no-models]').count(), 0, 'the hosted provider has a model');
    // The per-model editor offers the known model through a searchable select: no manual id entry.
    const combo = hp.locator('[data-ctx] input[role=combobox]');
    assert.ok(await combo.isVisible(), 'a known model gets a picker');
    await combo.scrollIntoViewIfNeeded(); await combo.click(); await t.page.locator('ul[role=listbox]').waitFor();
    const opts = await t.page.locator('ul[role=listbox] li[role=option]').allInnerTexts();
    assert.deepEqual(opts.map(x => x.split('\n')[0]), ['hosted-model'], 'only the known model is offered');
    await t.page.keyboard.press('Escape');
    await hp.scrollIntoViewIfNeeded(); await t.shot(`prov-settings-hosted-${t.vpName}.png`);
    await noOverflow(t);
  }},
  {name: 'prov-settings: reserved header names and out-of-range numerics are refused inline and block Save; a valid header saves with the rest of the record handed back unchanged', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = base({id: 'prv-val-1', models: ['m1']});
    const st = fakeProviders(t, [P]); await cc(t, 'Providers'); await openPanel(t, P.id);
    const p = panel(t, P.id), save = p.locator('[data-ps-save]');
    // Reserved names, whatever the case.
    for (const reserved of ['Authorization', 'content-type', 'Content-Length', 'host']) {
      await p.locator('[data-hdr-add]').click();
      await p.locator('[data-hdr-name]').last().fill(reserved);
      const problem = p.locator('[data-hdr-problem]').last();
      await problem.waitFor();
      assert.match(await problem.innerText(), /controller sets/i, reserved);
      assert.ok(await save.isDisabled(), reserved + ' must block Save');
      await p.locator('[data-hdr-remove]').last().click();
    }
    // A space is outside the HTTP token set.
    await p.locator('[data-hdr-add]').click();
    await p.locator('[data-hdr-name]').last().fill('bad name');
    assert.match(await p.locator('[data-hdr-problem]').last().innerText(), /HTTP token set/);
    await p.locator('[data-hdr-remove]').last().click();
    // A C1 control character in a value (U+0085) is refused inline too: the controller refuses the
    // whole Unicode Cc range (char::is_control), so the panel must show the error before sending.
    await p.locator('[data-hdr-add]').click();
    await p.locator('[data-hdr-name]').last().fill('X-Entropy-C1');
    await p.locator('[data-hdr-value]').last().fill('a\u0085b');
    await p.locator('[data-hdr-value-problem]').last().waitFor();
    assert.match(await p.locator('[data-hdr-value-problem]').last().innerText(), /control characters/i);
    assert.ok(await save.isDisabled(), 'a control character in a value must block Save');
    await p.locator('[data-hdr-remove]').last().click();
    await p.locator('[data-hdr-value-problem]').last().waitFor({state: 'detached'});
    // Numerics outside the controller bounds.
    const timeout = p.locator('[data-timeout]');
    await timeout.fill('0');
    assert.match(await p.locator('[data-timeout-problem]').innerText(), /between 1 and 86400/);
    assert.ok(await save.isDisabled());
    await timeout.fill('999999');
    assert.ok(await save.isDisabled());
    await timeout.fill('');
    const retries = p.locator('[data-retries]');
    await retries.fill('11');
    assert.match(await p.locator('[data-retries-problem]').innerText(), /between 0 and 10/);
    await retries.fill('');
    assert.deepEqual(st.calls, [], 'nothing was sent while the form is broken');
    // Keyboard: the new controls sit in a sensible Tab order (the model list's own controls come after).
    await p.locator('[data-timeout]').focus();
    const seen = [];
    for (let i = 0; i < 4; i++) {
      await t.page.keyboard.press('Tab');
      seen.push(await t.page.evaluate(() => {
        const d = document.activeElement?.dataset ?? {};
        return Object.keys(d).find(k => ['timeout', 'retries', 'delay', 'tls', 'mdp'].includes(k)) ?? document.activeElement?.tagName;
      }));
    }
    assert.deepEqual(seen, ['retries', 'delay', 'tls', 'mdp'], 'tab order through the panel');
    // A valid header: the PUT hands the whole record back, with the empty settings fields cleared.
    await p.locator('[data-hdr-add]').click();
    await p.locator('[data-hdr-name]').last().fill('X-Entropy-Check');
    await p.locator('[data-hdr-value]').last().fill('yes-123');
    assert.ok(await save.isEnabled(), 'a valid header enables Save');
    const [response] = await Promise.all([
      t.page.waitForResponse(r => r.request().method() === 'PUT' && r.url().includes('/api/providers/')),
      save.click(),
    ]);
    assert.ok(response.ok(), `the settings PUT failed: HTTP ${response.status()}`);
    await t.page.waitForFunction(() => !document.querySelector('[data-ps-error]'));
    assert.equal(st.calls.length, 1, 'exactly one PUT');
    const put = st.calls[0];
    assert.deepEqual(put.body.headers, {'X-Entropy-Check': 'yes-123'}, 'header values are shown, not secrets, and are sent');
    assert.equal(put.body.request_timeout_secs, null);
    assert.equal(put.body.max_retries, null);
    assert.equal(put.body.retry_base_delay_ms, null);
    assert.equal(put.body.tls_skip_verify, false);
    assert.equal(put.body.models_dev_provider, null);
    assert.deepEqual(put.body.auth, {type: 'none'});
    assert.equal(put.body.id, P.id);
    await noOverflow(t); await p.scrollIntoViewIfNeeded(); await t.shot('prov-settings-valid-header.png');
  }},
  {name: 'prov-settings access: a viewer gets the controls disabled and the reason, and nothing is sent', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'viewer', roles.viewer.hints);
    const st = fakeProviders(t, [base({id: 'prv-view-1', models: ['m1']})]);
    await cc(t, 'Providers'); await openPanel(t, 'prv-view-1');
    const p = panel(t, 'prv-view-1');
    for (const sel of ['[data-hdr-add]', '[data-timeout]', '[data-retries]', '[data-delay]', '[data-mdp]', '[data-model-add-input]', '[data-model-add]', '[data-ps-save]']) {
      assert.ok(await p.locator(sel).isDisabled(), sel + ' must be disabled for a viewer');
    }
    // The per-model pickers are mutating controls too: a viewer must not be able to select a model
    // and add a draft row it could never edit, remove or save.
    for (const block of ['ctx', 'mod', 'eff']) {
      const picker = p.locator(`[data-${block}] input[role=combobox]`);
      assert.ok(await picker.isVisible(), `the ${block} picker is rendered for a known model`);
      assert.ok(await picker.isDisabled(), `the ${block} model picker must be disabled for a viewer`);
    }
    const why = p.locator('[data-role-need="admin"]');
    await why.waitFor();
    assert.match(await why.textContent(), /Needs the admin role/);
    assert.deepEqual(st.calls, [], 'a viewer sent nothing');
    await p.scrollIntoViewIfNeeded(); await t.shot('prov-settings-viewer.png');
  }},
  {name: 'WRITE prov-settings: on a scratch controller add a manual model, set a per-model context window and reasoning effort, save custom headers (a reserved name is refused by the controller too), skip TLS on the local provider (absent on the hosted one) and set the retry count', writes: true, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const made = [];
    try {
      const mk = async body => { const r = await api('POST', '/providers', body); if (r.status !== 201) throw new Error('provider create failed: ' + JSON.stringify(r.body)); made.push(r.body.id); return r.body; };
      const L = await mk({name: 'Settings local ' + Date.now(), kind: 'local', model: 'srv-default', endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'none'}});
      const H = await mk({name: 'Settings hosted ' + Date.now(), kind: 'hosted', model: 'hosted-default', endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'none'}});
      await cc(t, 'Providers');
      const lp = panel(t, L.id), hp = panel(t, H.id);
      // 1. The manual model list: the path for a local server that does not list its models.
      await openPanel(t, L.id);
      assert.ok(await lp.locator('[data-models-caveat]').isVisible(), 'the refresh caveat is visible');
      assert.match(await lp.locator('[data-models-caveat]').innerText(), /replaces this list/i);
      await lp.locator('[data-models-empty]').waitFor();
      await lp.locator('[data-model-add-input]').fill('halogen-v2-abliterated');
      await lp.locator('[data-model-add]').click();
      await lp.locator(`[data-model-row="halogen-v2-abliterated"]`).waitFor();
      await lp.locator('[data-ps-save]').click();
      await waitProvider(L.id, p => p.models.includes('halogen-v2-abliterated'), 'the manual model to persist');
      await lp.locator('summary').waitFor(); // the panel resynced from the reloaded record
      await t.shot('prov-settings-w-manual-model.png');
      // 2. Per-model settings: the model comes from the searchable select, never typed by hand.
      await openPanel(t, L.id);
      await pickModel(t, lp.locator('[data-ctx]'), 'halogen-v2-abliterated');
      await lp.locator('[data-ctx-input="halogen-v2-abliterated"]').fill('131072');
      await pickModel(t, lp.locator('[data-eff]'), 'halogen-v2-abliterated');
      await lp.locator('[data-eff-select="halogen-v2-abliterated"]').selectOption('high');
      await lp.locator('[data-ps-save]').click();
      await waitProvider(L.id, p => p.context_windows['halogen-v2-abliterated'] === 131072 && p.reasoning_effort['halogen-v2-abliterated'] === 'high', 'the per-model settings to persist');
      // 3. Custom headers: saved in clear, and the controller refuses a reserved name too.
      await openPanel(t, L.id);
      await lp.locator('[data-hdr-add]').click();
      await lp.locator('[data-hdr-name]').last().fill('X-Entropy-Check');
      await lp.locator('[data-hdr-value]').last().fill('yes-123');
      await lp.locator('[data-ps-save]').click();
      await waitProvider(L.id, p => p.headers['X-Entropy-Check'] === 'yes-123', 'the header to persist');
      await openPanel(t, L.id);
      await lp.locator('[data-hdr-add]').click();
      await lp.locator('[data-hdr-name]').last().fill('Authorization');
      await lp.locator('[data-hdr-problem]').last().waitFor();
      assert.match(await lp.locator('[data-hdr-problem]').last().innerText(), /controller sets/i);
      assert.ok(await lp.locator('[data-ps-save]').isDisabled(), 'the inline refusal blocks Save');
      await lp.locator('[data-hdr-remove]').last().click(); // clear the refused row before the next step
      await lp.locator('[data-hdr-problem]').last().waitFor({state: 'detached'});
      const cur = (await (await fetch(BASE + 'api/providers')).json()).find(p => p.id === L.id);
      const refused = await api('PUT', `/providers/${L.id}`, {...cur, headers: {...cur.headers, Authorization: 'x'}});
      assert.equal(refused.status, 400, 'the controller refuses a reserved header name');
      // 4. TLS: the local provider can skip verification; the hosted provider never sees the toggle.
      await openPanel(t, L.id);
      await lp.locator('[data-tls]').check();
      await lp.locator('[data-ps-save]').click();
      await waitProvider(L.id, p => p.tls_skip_verify === true, 'the TLS opt-in to persist');
      await openPanel(t, H.id);
      assert.equal(await hp.locator('[data-tls]').count(), 0, 'the hosted provider has no TLS toggle');
      await lp.scrollIntoViewIfNeeded(); await t.shot('prov-settings-w-tls.png');
      // 5. Numerics: out of range is refused inline; a valid count saves.
      await openPanel(t, L.id);
      await lp.locator('[data-retries]').fill('11');
      await lp.locator('[data-retries-problem]').waitFor();
      assert.ok(await lp.locator('[data-ps-save]').isDisabled());
      await lp.locator('[data-retries]').fill('2');
      await lp.locator('[data-ps-save]').click();
      await waitProvider(L.id, p => p.max_retries === 2, 'the retry count to persist');
      const stored = await waitProvider(L.id, p => p.max_retries === 2, 'the stored record');
      assert.equal(stored.context_windows['halogen-v2-abliterated'], 131072, 'earlier settings survived the later save');
      assert.equal(stored.headers['X-Entropy-Check'], 'yes-123');
      assert.equal(stored.tls_skip_verify, true);
      await noOverflow(t);
    } finally {
      for (const id of made) await api('DELETE', `/providers/${id}`);
    }
  }}
]);