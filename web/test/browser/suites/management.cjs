// M7.8: Providers and Extensions in Control Center, the three review fixes (link spaces and entities, Source mode of JSON output,
// focus when the project list is absent). The controller is MOCKED in the browser with page.route (a small stateful fake) so the
// read-only pass writes nothing. Tests named WRITE use a SCRATCH controller (ALLOW_WRITES=1) and the real endpoints.
const {suite, assert, Skip, BASE, VIEWS} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'management');
const {json, explanation} = require('./_shared.cjs');
const H = {addProvider: (...a) => require('./orchestrator.cjs').helpers.addProvider(...a)};

const api = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let j; try { j = JSON.parse(text); } catch { j = text; }
  return {status: r.status, body: j};
};
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(250); };
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const panel = t => t.page.locator('#cc-panel');
const stamp = '2026-11-29T10:00:00Z';

// ---- fake provider API ----
function fakeProviders(t, seed, {authFor = {}, failAuth = false, status = 200} = {}) {
  const st = {list: seed.map(p => ({...p})), calls: []};
  fake(t.page).route(['GET /api/providers/{id}/secret'], r => json(r, {
    present: false, state: null, stale: false, identity: null, created_at: null, updated_at: null
  }));
  fake(t.page).route(['GET /api/providers', 'POST /api/providers', 'DELETE /api/providers/{id}', 'PUT /api/providers/{id}', 'GET /api/providers/{id}/auth', 'POST /api/providers/{id}/test'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1];
    const body = req.postData() ? JSON.parse(req.postData()) : null; if (m !== 'GET') st.calls.push({m, path: u.pathname.replace('/api', ''), body});
    if (status !== 200) return json(r, {error: 'boom'}, status);
    if (!id && m === 'GET') return json(r, st.list);
    if (!id && m === 'POST') { const p = {id: 'prv-' + (st.list.length + 1) + '-aaaa', enabled: true, ...body}; st.list.push(p); return json(r, p, 201); }
    if (sub === 'auth') { if (failAuth) return json(r, {error: 'auth probe failed'}, 500); return json(r, authFor[id] ?? (st.list.find(p => p.id === id)?.auth.type === 'none' ? {status: 'not_required'} : {status: 'present'})); }
    if (sub === 'test') { const p = st.list.find(x => x.id === id); return json(r, {id, ok: !!p?.enabled, auth: authFor[id] ?? {status: 'present'}}); }
    if (m === 'PUT') { const i = st.list.findIndex(p => p.id === id); st.list[i] = body; return json(r, body); }
    if (m === 'DELETE') { st.list = st.list.filter(p => p.id !== id); return json(r, {id, deleted: true}); }
    return r.continue();
  });
  fake(t.page).route(['GET /api/providers/presets'], r => json(r, /oauth$/.test(r.request().url()) ? PRESETS.filter(p => typeof p.auth === 'object' && !p.auth.api_key) : PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
  return st;
}
const PRESETS = [
  {id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true},
  {id: 'anthropic', name: 'Anthropic', kind: 'anthropic', base_url: 'https://api.anthropic.com', auth: {api_key: {header: 'x-api-key'}}, verified: true},
  {id: 'azure', name: 'Azure OpenAI', kind: 'openai', base_url: 'https://<resource>.openai.azure.com/openai/v1', auth: {api_key: {header: 'api-key'}}, verified: true},
  {id: 'local', name: 'Local server (custom URL)', kind: 'openai', base_url: '', auth: 'local', verified: true},
  {id: 'gemini-cli', name: 'Gemini CLI', kind: 'gemini', base_url: 'https://cloudcode-pa.googleapis.com', auth: {oauth_pkce: {authorize: 'https://accounts.google.com/o/oauth2/v2/auth', token: 'https://oauth2.googleapis.com/token', scope: 'cloud-platform'}}, verified: false},
  {id: 'codex', name: 'Codex', kind: 'openai', base_url: 'https://chatgpt.com/backend-api', auth: {oauth_device: {authorize: 'https://auth.example/a', device: 'https://auth.example/d', token: 'https://auth.example/t', scope: 'openid'}}, verified: true}
];
const PV = [
  {id: 'prv-1111-aaaa', name: 'Hosted main', kind: 'hosted', model: 'big-model-1', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, enabled: true},
  {id: 'prv-2222-bbbb', name: 'Local llama', kind: 'local', model: 'llama-8b', endpoint: null, auth: {type: 'none'}, enabled: false},
  {id: 'prv-3333-cccc', name: 'Hosted backup', kind: 'hosted', model: 'backup-1', endpoint: 'https://backup.example/v1', auth: {type: 'file', path: '/etc/entropy/backup.key'}, enabled: true}
];
const PV_AUTH = {'prv-1111-aaaa': {status: 'present'}, 'prv-2222-bbbb': {status: 'not_required'}, 'prv-3333-cccc': {status: 'missing', source: 'file:/etc/entropy/backup.key'}};

// ---- fake extension API (mirrors the controller rules: install needs trust and a note; enable needs an installed record) ----

const SPACE = '[report](<https://ci.example/Run notes.txt>) and [q](https://a.example/?a=1&amp;b=2&#38;c=3) and [bad](<java script:alert(1)>) and [bad2](java&#10;script:alert(1))';
const mockTranscript = async (t, entries) => {
  if (!t.data.sessions.length) throw new Skip('needs sessions');
  await fake(t.page).route(['GET /api/sessions/{session}/transcript'], r => json(r, entries), {url: '**/api/sessions/*/transcript'}); await fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []), {url: '**/api/sessions/*/injections'});
  await t.open({view: 'sessions'}); await t.page.locator('ul[aria-label=Sessions] .rowbtn').first().click(); await t.page.getByRole('list', {name: 'Transcript'}).waitFor();
};
const at = new Date().toISOString();

module.exports = suite('management', [
  // ================= Providers =================
  {name: 'Providers: the list shows kind, model, endpoint, enabled state and credential presence from the controller; no secret value anywhere', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); const items = t.page.locator('[data-provider]'); await items.nth(2).waitFor();
    assert.equal(await items.count(), 3); const a = items.nth(0), b = items.nth(1), c = items.nth(2);
    assert.match(await a.innerText(), /hosted[\s\S]*enabled[\s\S]*credential present[\s\S]*big-model-1[\s\S]*https:\/\/api\.example\/v1[\s\S]*env MAIN_KEY/i); assert.equal(await a.locator('[data-auth]').getAttribute('data-tone'), 'ok');
    assert.match(await b.innerText(), /local[\s\S]*disabled[\s\S]*no credential needed[\s\S]*none\. Requests are not sent to this provider until an endpoint is set/i); assert.equal(await c.locator('[data-auth]').getAttribute('data-tone'), 'bad'); assert.match(await c.innerText(), /credential missing \(file:\/etc\/entropy\/backup\.key\)/);
    assert.match(await panel(t).innerText(), /Secrets stay on the controller host/); await explanation(panel(t), 'About provider credentials and tests', /sends a real request with the credential/); await noOverflow(t); await t.shot(`mg-providers-${t.vpName}.png`);
  }},
  {name: 'Providers: references refuse secret-shaped text (variable NAME, file PATH, endpoint); the only secret field is the key input in key mode', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); await H.addProvider(t, 'custom'); const form = t.page.locator('#pv-form');
    assert.equal(await form.locator('input[type=password]').count(), 1, 'key mode has one password input'); assert.equal(await form.locator('textarea').count(), 0); await form.getByRole('button', {name: 'Environment variable'}).click(); assert.equal(await form.locator('input[type=password]').count(), 0, 'a password input is shown outside key mode');
    const labels = await form.locator('label.field > span').allInnerTexts(); assert.deepEqual(labels.map(x => x.replace(/\s+/g, ' ')), ['Name (required)', 'Model (required)', 'Endpoint (required)', 'Environment variable NAME on the controller host']);
    await form.getByLabel('Name (required)', {exact: true}).fill('P'); await form.getByLabel('Model').fill('m'); await form.getByLabel(/^Endpoint/).fill('https://x.example/v1'); const env = form.getByLabel(/Environment variable NAME/), go = form.getByRole('button', {name: 'Create provider'});
    for (const secret of ['sk-abcdefghijklmnop1234', 'ghp_abcdefghijklmnop1234', 'KEY=abc123', 'AbCdEfGhIjKlMnOpQrStUvWxYz0123456789']) { await env.fill(secret); assert.ok(await go.isDisabled(), 'Create enabled for a secret-shaped value: ' + secret); assert.match(await form.locator('.hint.bad-t').innerText(), /secret|NAME|equals/i); }
    await env.fill('MY_KEY'); assert.ok(!(await go.isDisabled())); await form.getByRole('button', {name: 'File', exact: true}).click(); const file = form.getByLabel(/Credential file PATH/); await file.fill('sk-abcdefghijklmnop1234'); assert.ok(await go.isDisabled()); await file.fill('relative.key'); assert.ok(await go.isDisabled()); await file.fill('/etc/entropy/p.key'); assert.ok(!(await go.isDisabled()));
    await form.getByLabel(/^Endpoint/).fill('https://user:pw@x.example/v1'); assert.ok(await go.isDisabled()); assert.match(await form.locator('#pe-' + await form.getByLabel(/^Endpoint/).getAttribute('aria-describedby').then(x => x.replace('pe-', ''))).innerText(), /user name or password/);
    assert.equal(st.calls.length, 0, 'a request was sent while the form was invalid'); await t.shot(`mg-provider-form-${t.vpName}.png`);
  }},
  {name: 'Providers: endpoint is required for create and edit, including local servers and cleared presets', viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers');
    const form = t.page.locator('#pv-form'), endpoint = form.getByRole('textbox', {name: /^Endpoint/});
    const create = form.getByRole('button', {name: 'Create provider'}), save = form.getByRole('button', {name: 'Save changes'});
    await H.addProvider(t, 'local'); await form.getByLabel('Model (required)', {exact: true}).fill('local-model');
    await endpoint.click(); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Shift+Tab');
    assert.ok(await endpoint.evaluate(e => e === document.activeElement));
    await t.shot(`provider-endpoint-${t.vpName}.png`);
    assert.equal(await endpoint.evaluate(e => e.labels[0].innerText.trim()), 'Endpoint (required)');
    assert.ok(await endpoint.evaluate(e => e.validity.valueMissing));
    assert.ok(await create.isDisabled());
    await endpoint.fill('  http://127.0.0.1:1234/v1  '); await create.click();
    await form.waitFor({state: 'detached'}); assert.equal(st.calls.at(-1).body.endpoint, 'http://127.0.0.1:1234/v1');

    await t.page.getByRole('button', {name: 'Edit provider Local llama'}).click();
    assert.ok(await endpoint.evaluate(e => e.validity.valueMissing));
    await endpoint.fill('   '); assert.ok(await save.isDisabled());
    await endpoint.fill('http://localhost:8088/v1'); await save.click();
    await form.waitFor({state: 'detached'}); assert.equal(st.calls.at(-1).body.endpoint, 'http://localhost:8088/v1');

    await H.addProvider(t, 'openai'); await form.getByLabel('Model (required)', {exact: true}).fill('hosted-model');
    await form.getByRole('button', {name: 'None', exact: true}).click();
    assert.equal(await endpoint.inputValue(), 'https://api.openai.com'); assert.ok(await create.isEnabled());
    await endpoint.fill(''); assert.ok(await create.isDisabled()); assert.ok(await endpoint.evaluate(e => e.validity.valueMissing));
    assert.deepEqual(st.calls.map(c => c.m), ['POST', 'PUT']); await noOverflow(t);
  }},
  {name: 'Providers: create sends only references; edit sends id and the enabled flag; disable, test and delete use their endpoints (fake controller)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(2).waitFor();
    await H.addProvider(t, 'custom'); const form = t.page.locator('#pv-form'); await form.getByLabel('Name (required)', {exact: true}).fill('New one'); await form.getByLabel('Model').fill('m-1'); await form.getByLabel(/^Endpoint/).fill('https://new.example/v1');
    await form.getByRole('button', {name: 'Environment variable'}).click(); await form.getByLabel(/Environment variable NAME/).fill('NEW_KEY'); await form.getByRole('button', {name: 'Create provider'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider created.'}).waitFor();
    assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/providers', body: {name: 'New one', kind: 'hosted', model: 'm-1', endpoint: 'https://new.example/v1', auth: {type: 'env', var: 'NEW_KEY'}, protocol: 'openai'}}); assert.equal(await t.page.locator('[data-provider]').count(), 4);
    await t.page.getByRole('button', {name: 'Edit provider Hosted main'}).click(); const f2 = t.page.locator('#pv-form'); assert.equal(await f2.getByLabel('Model').inputValue(), 'big-model-1'); assert.equal(await f2.getByLabel(/Environment variable NAME/).inputValue(), 'MAIN_KEY'); await f2.getByLabel('Model').fill('big-model-2'); await f2.getByRole('button', {name: 'Save changes'}).click();
    await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); const put = st.calls.at(-1); assert.equal(put.m, 'PUT'); assert.equal(put.path, '/providers/prv-1111-aaaa'); assert.deepEqual(put.body, {name: 'Hosted main', kind: 'hosted', model: 'big-model-2', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, protocol: 'openai', id: 'prv-1111-aaaa', enabled: true, models: []}, 'an edit keeps the models list (M7.20: PUT replaces the record, and models default to empty)');
    await t.page.getByRole('button', {name: 'Disable provider Hosted main'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider disabled.'}).waitFor(); assert.equal(st.calls.at(-1).body.enabled, false); assert.equal(st.calls.at(-1).body.auth.var, 'MAIN_KEY');
    await t.page.getByRole('button', {name: 'Test provider Hosted backup'}).click(); const v = t.page.locator('[data-test="prv-3333-cccc"]'); await v.waitFor(); assert.match(await v.innerText(), /Configuration check:[\s\S]*credential check failed[\s\S]*Nothing was called/); assert.ok(await v.evaluate(e => e.classList.contains('bad')));
    await t.page.getByRole('button', {name: 'Test provider Hosted main'}).click(); assert.match(await t.page.locator('[data-test="prv-1111-aaaa"]').innerText(), /The provider is disabled/);
    const del = t.page.locator('[data-provider="prv-2222-bbbb"]').getByRole('button', {name: 'Delete'}); await del.click(); assert.equal(st.calls.filter(c => c.m === 'DELETE').length, 0, 'delete sent without the second click'); await t.page.locator('[data-provider="prv-2222-bbbb"]').getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider removed.'}).waitFor();
    assert.equal(st.calls.at(-1).path, '/providers/prv-2222-bbbb'); assert.equal(await t.page.locator('[data-provider="prv-2222-bbbb"]').count(), 0); await t.shot('mg-provider-test.png');
  }},
  {name: 'Providers: a passing test says it is a configuration check and that no request went to the model (fake controller)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); await t.page.getByRole('button', {name: 'Test provider Hosted main'}).click(); const v = t.page.locator('[data-test="prv-1111-aaaa"]'); await v.waitFor();
    assert.match(await v.innerText(), /Enabled and credential present\. This is a configuration check; no request was sent to the model\./); assert.ok(await v.evaluate(e => e.classList.contains('ok')));
  }},
  {name: 'Providers: states are visible: loading, empty, failed read, 404 from an older controller, failed auth probe (mocked)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const refresh = t.page.locator('section[aria-labelledby=pv-h]').getByRole('button', {name: 'Refresh', exact: true});
    let release; const gate = new Promise(r => { release = r; }); await fake(t.page).route(['GET /api/providers'], async r => { await gate; return json(r, []); });
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Providers', exact: true}).click(); assert.match(await panel(t).innerText(), /Loading providers/); release(); await t.page.getByRole('heading', {name: 'No providers'}).waitFor();
    await fake(t.page).unroute(['GET /api/providers']); await fake(t.page).route(['GET /api/providers'], r => json(r, {error: 'not found'}, 404)); await refresh.click(); const absent = t.page.locator('#cc-panel [data-providers-absent][role=status]'); await absent.waitFor(); assert.match(await absent.innerText(), /This controller cannot manage providers/); assert.match(await absent.locator('details').textContent(), /\/providers answered HTTP 404/);
    await fake(t.page).unroute(['GET /api/providers']); await fake(t.page).route(['GET /api/providers'], r => json(r, {error: 'database is locked'}, 500)); await refresh.click(); await t.page.waitForTimeout(200); assert.match(await t.page.locator('#cc-panel .note.bad[role=alert]').innerText(), /Could not read the providers\.[\s\S]*database is locked/); await t.shot('mg-provider-error.png');
    await fake(t.page).unroute(['GET /api/providers']); fakeProviders(t, PV, {failAuth: true}); await refresh.click(); await t.page.locator('[data-provider]').first().waitFor(); await t.page.waitForTimeout(300);
    assert.equal(await t.page.locator('[data-auth]', {hasText: 'credential state unavailable'}).count(), 3); assert.equal(await t.page.locator('[data-auth][data-tone=ok]').count(), 0, 'a failed probe looked healthy');
  }},
  {name: 'Control Center lists Providers and Agents in Models and agents; Extensions is gone from the page', viewports: ['mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    fakeProviders(t, PV, {authFor: PV_AUTH}); await t.open({view: 'settings'}); const names = await t.page.locator('.cc-nav button').allInnerTexts(); assert.ok(!names.some(n => /Extensions/.test(n)), names.join('|')); assert.ok(names.findIndex(n => /^Providers/.test(n)) < names.findIndex(n => /^Agents/.test(n)), names.join('|'));
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Providers', exact: true}).click(); await t.page.waitForTimeout(300); await noOverflow(t);
  }},
  // ================= WRITE (scratch controller) =================
  {name: 'WRITE providers on the real controller: create with a reference, missing credential reported, edit, disable, delete; no secret reaches the API', writes: true, allowResourceErrors: true, fn: async t => {
    const name = 'Scratch provider ' + Date.now().toString(36), varName = 'ENTROPY_UI_TEST_MISSING_' + Date.now().toString(36).toUpperCase(); const bodies = []; t.page.on('request', r => { if (r.method() !== 'GET' && /\/api\/providers/.test(r.url())) bodies.push(r.postData() ?? ''); });
    await cc(t, 'Providers'); await H.addProvider(t, 'custom'); const f = t.page.locator('#pv-form'); await f.getByLabel('Name (required)', {exact: true}).fill(name); await f.getByLabel('Model').fill('scratch-model'); await f.getByLabel(/^Endpoint/).fill('https://scratch.example/v1'); await f.getByRole('button', {name: 'Environment variable'}).click(); await f.getByLabel(/Environment variable NAME/).fill(varName); await f.getByRole('button', {name: 'Create provider'}).click();
    const item = t.page.locator('[data-provider]', {hasText: name}); await item.waitFor(); await item.locator('[data-auth]', {hasText: 'credential missing'}).waitFor(); assert.match(await item.locator('[data-auth]').innerText(), new RegExp('env:' + varName));
    await item.getByRole('button', {name: /^Test provider/}).click(); const v = item.locator('[data-test]'); await v.waitFor(); assert.ok(await v.evaluate(e => e.classList.contains('bad')), 'a missing credential passed the test'); assert.equal(await v.getAttribute('data-live'), 'yes'); assert.equal(await v.locator('[data-test-status]').textContent(), 'no HTTP response'); assert.match(await v.innerText(), /No request was sent[\s\S]*credential/i);
    await item.getByRole('button', {name: /^Edit provider/}).click(); await t.page.locator('#pv-form').getByLabel('Model').fill('scratch-model-2'); await t.page.locator('#pv-form').getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); assert.match(await item.innerText(), /scratch-model-2/);
    await item.getByRole('button', {name: /^Disable provider/}).click(); await t.page.locator('.note.ok', {hasText: 'Provider disabled.'}).waitFor(); const list = (await api('GET', '/providers')).body; const rec = list.find(p => p.name === name); assert.equal(rec.enabled, false); assert.deepEqual(rec.auth, {type: 'env', var: varName}); assert.ok(bodies.every(b => !/password|secret|api_key|"key"|value/i.test(b)), bodies.join(' | '));
    await t.shot('mg-provider-real.png'); await item.getByRole('button', {name: 'Delete'}).click(); await item.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider removed.'}).waitFor(); assert.equal((await api('GET', '/providers')).body.some(p => p.name === name), false);
  }},
  // ================= Review fixes =================
  {name: 'Markdown link: a valid destination keeps its spaces; entity-decoded query values reach the browser as written (&amp; means &)', viewports: ['desktop', 'mobile'], fn: async t => {
    await mockTranscript(t, [{role: 'assistant', text: SPACE, at}]); const md = t.page.getByRole('list', {name: 'Transcript'}).locator('.md');
    const a = md.locator('a[href^="https://ci.example"]'); assert.equal(await a.getAttribute('href'), 'https://ci.example/Run notes.txt', 'the space was removed from the href'); assert.equal(await a.evaluate(e => e.href), 'https://ci.example/Run%20notes.txt'); assert.equal(await a.getAttribute('target'), '_blank'); assert.match(await a.getAttribute('rel'), /noopener/);
    const q = md.locator('a[href^="https://a.example"]'); assert.equal(await q.getAttribute('href'), 'https://a.example/?a=1&b=2&c=3'); assert.deepEqual(await q.evaluate(e => [...new URL(e.href).searchParams.entries()]), [['a', '1'], ['b', '2'], ['c', '3']]);
    assert.equal(await md.locator('a').count(), 2, 'a dangerous destination became a link'); assert.equal(await md.locator('.md-badlink').count(), 2); assert.equal(await t.page.evaluate(() => window.__pwned), undefined); await t.shot(`mg-md-links-${t.vpName}.png`);
  }},
  {name: 'Sessions Source mode shows the redacted original text of JSON output: formatting, key order and large integers are unchanged', viewports: ['desktop', 'mobile'], fn: async t => {
    const compact = '{"id":12345678901234567890,"ratio":1.50,"list":[1,2,   3],\n"token":"sk-abcdefghijklmnop1234"}', small = '{"a":1,"b":[1,2]}';
    await mockTranscript(t, [{role: 'tool', text: compact, at}, {role: 'tool', text: small, at}]); const tr = t.page.getByRole('list', {name: 'Transcript'}), grp = t.page.getByRole('group', {name: 'Transcript view'});
    await grp.getByRole('button', {name: 'Source'}).click(); const pres = tr.locator('pre.md-plain'); assert.equal(await pres.count(), 2); assert.equal(await tr.locator('details').count(), 0, 'a structured disclosure was shown in Source mode');
    assert.equal(await pres.nth(0).innerText(), compact.replace('sk-abcdefghijklmnop1234', '[redacted]')); assert.match(await pres.nth(0).innerText(), /12345678901234567890/); assert.doesNotMatch(await pres.nth(0).innerText(), /12345678901234567000/); assert.equal(await pres.nth(1).innerText(), small, 'compact JSON was pretty-printed in Source mode');
    await grp.getByRole('button', {name: 'Rendered'}).click(); const rows = tr.locator('[data-tool-call]');
    await tr.getByRole('button', {name: '2 tool calls completed'}).press('Enter');
    await rows.nth(0).locator('summary').click(); const largeOut = await rows.nth(0).locator('[data-tool-result]').innerText();
    assert.match(largeOut, /12345678901234567890/); assert.doesNotMatch(largeOut, /12345678901234567000/);
    await rows.nth(1).locator('summary').click(); assert.equal((await rows.nth(1).locator('[data-tool-result] pre').innerText()).trim(), JSON.stringify(JSON.parse(small), null, 2), 'small JSON keeps the pretty view in Rendered mode'); await t.shot(`mg-sessions-source-${t.vpName}.png`);
  }},
  {name: 'first install: with no project, Go to the project list and both skip links move focus to the always-present All projects link, which opens the Projects page with the create form open', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, []) : r.continue()); await fake(t.page).route(['GET /api/projects/summary'], r => json(r, [])); await t.open({project: ''}); const focusId = () => t.page.evaluate(() => document.activeElement?.id ?? '');
    assert.equal(await t.page.locator('#rail-project-search').count(), 0, 'no project list was expected'); await t.page.getByRole('button', {name: 'Go to the project list', exact: true}).click(); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-all-projects');
    assert.ok(await t.page.evaluate(() => { const r = document.querySelector('.rail').getBoundingClientRect(); return r.left >= 0 && r.right > 100; }), 'the rail is not on screen');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); await t.page.evaluate(() => document.activeElement.blur()); await t.page.locator('.proj-now').click(); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-all-projects', 'header button');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); await t.page.evaluate(() => document.activeElement.blur()); await t.page.locator('a.skip2').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-all-projects', 'skip link'); await t.page.keyboard.press('Enter'); await t.page.locator('[data-pj-empty]').waitFor();
    assert.equal(await t.page.locator('[data-pj-create] details').getAttribute('open') !== null, true, 'the create form did not open on first install'); await t.shot(`mg-first-install-${t.vpName}.png`);
  }},
  {name: 'projects still loading: the same controls focus the All projects link instead of doing nothing (delayed list)', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let release; const gate = new Promise(r => { release = r; }); await fake(t.page).route(['GET /api/projects'], async r => { if (r.request().method() !== 'GET') return r.continue(); await gate; return json(r, []); });
    await t.page.goto(t.BASE); await t.page.locator('.topbar').waitFor(); assert.equal(await t.page.locator('#rail-project-search').count(), 0); await t.page.locator('a.skip2').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(150); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'rail-all-projects'); release();
    
  }},
  {name: 'with projects, the same controls focus the project search (no regression)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.page.locator('.proj-now').click(); await t.page.waitForTimeout(450); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'rail-project-search');
  }}
]);
