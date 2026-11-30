// M7.8: Providers and Extensions in Control Center, the three review fixes (link spaces and entities, Source mode of JSON output,
// focus when the project list is absent). The controller is MOCKED in the browser with page.route (a small stateful fake) so the
// read-only pass writes nothing. Tests named WRITE use a SCRATCH controller (ALLOW_WRITES=1) and the real endpoints.
const {suite, assert, Skip, BASE, VIEWS} = require('../lib.cjs');
const {json} = require('./_shared.cjs');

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
  t.page.route(/\/api\/providers(\/[^/?]+)?(\/(auth|test))?$/, async r => {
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
  t.page.route(/\/api\/providers\/presets(\/oauth)?$/, r => json(r, /oauth$/.test(r.request().url()) ? PRESETS.filter(p => typeof p.auth === 'object' && !p.auth.api_key) : PRESETS));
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
function fakeExt(t, seed) {
  const st = {list: seed.map(r => ({...r})), calls: [], gets: []};
  t.page.route(/\/api\/extensions(\/[^/?]+)?(\/(install|enable|test))?(\?.*)?$/, async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1];
    const body = req.postData() ? JSON.parse(req.postData()) : null; if (m === 'GET') st.gets.push(u.pathname + u.search); else st.calls.push({m, path: u.pathname.replace('/api', ''), body});
    const rec = st.list.find(x => x.id === id);
    if (!id && m === 'GET') { const k = u.searchParams.get('kind'), s = u.searchParams.get('scope'); return json(r, st.list.filter(x => (!k || x.kind === k) && (!s || (s === 'user' ? x.scope === 'user' : x.scope?.project === s.replace('project:', ''))))); }
    if (!id && m === 'POST') { const x = {id: 'ext-' + (st.list.length + 1), status: 'available', trusted: false, note: '', installed_at: null, ...body, scope: body.scope === 'user' ? 'user' : {project: body.scope.replace('project:', '')}}; st.list.push(x); return json(r, x, 201); }
    if (!rec) return json(r, {error: 'Extension was not found.'}, 400);
    if (sub === 'install') { if (!body.trusted || !String(body.note).trim()) return json(r, {error: 'Installing an extension requires explicit trust and a note.'}, 400); Object.assign(rec, {trusted: true, note: body.note, status: 'installed', installed_at: stamp}); return json(r, rec); }
    if (sub === 'enable') { if (!rec.trusted) return json(r, {error: 'Install the extension before changing whether it is enabled.'}, 400); rec.status = body.enabled ? 'enabled' : 'disabled'; return json(r, rec); }
    if (sub === 'test') return json(r, rec.config?.instructions || rec.config?.command || rec.config?.url ? {id, ok: true, detail: 'Configuration shape is valid. This check reads metadata only.'} : {id, ok: false, detail: 'Skill configuration requires nonblank instructions text.'});
    if (m === 'DELETE') { st.list = st.list.filter(x => x.id !== id); return json(r, {id, deleted: true}); }
    return r.continue();
  });
  return st;
}
const EX = [
  {id: 'ext-1', kind: 'skill', name: 'Review checklist', source: 'git:git.example/org/skills#review', scope: 'user', status: 'available', trusted: false, config: {instructions: 'Check the diff.'}, note: '', installed_at: null},
  {id: 'ext-2', kind: 'skill', name: 'Release notes', source: 'path:/srv/skills/release', scope: 'user', status: 'enabled', trusted: true, config: {instructions: 'Write notes. API_TOKEN=hunter2hunter2'}, note: 'Reviewed by the release owner.', installed_at: stamp},
  {id: 'ext-3', kind: 'skill', name: 'Project-only skill', source: 'git:x', scope: {project: 'PROJECT'}, status: 'disabled', trusted: true, config: {instructions: 'x'}, note: 'ok', installed_at: stamp},
  {id: 'ext-4', kind: 'mcp', name: 'Docs server', source: 'npm:docs-mcp', scope: 'user', status: 'available', trusted: false, config: {command: 'docs-mcp', args: ['--stdio']}, note: '', installed_at: null},
  {id: 'ext-5', kind: 'mcp', name: 'Broken server', source: 'npm:broken', scope: 'user', status: 'available', trusted: false, config: {}, note: '', installed_at: null}
];
const seedEx = t => EX.map(e => (e.scope?.project ? {...e, scope: {project: t.data.projectId}} : e));
const ext = (t, id) => t.page.locator(`[data-ext="${id}"]`);

const SPACE = '[report](<https://ci.example/Run notes.txt>) and [q](https://a.example/?a=1&amp;b=2&#38;c=3) and [bad](<java script:alert(1)>) and [bad2](java&#10;script:alert(1))';
const mockTranscript = async (t, entries) => {
  if (!t.data.sessions.length) throw new Skip('needs sessions');
  await t.page.route('**/api/sessions/*/transcript', r => json(r, entries)); await t.page.route('**/api/sessions/*/injections', r => json(r, []));
  await t.open({view: 'sessions'}); await t.page.locator('ul[aria-label=Sessions] .rowbtn').first().click(); await t.page.getByRole('list', {name: 'Transcript'}).waitFor();
};
const at = new Date().toISOString();

module.exports = suite('management', [
  // ================= Providers =================
  {name: 'Providers: the list shows kind, model, endpoint, enabled state and credential presence from the controller; no secret value anywhere', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); const items = t.page.locator('[data-provider]'); await items.nth(2).waitFor();
    assert.equal(await items.count(), 3); const a = items.nth(0), b = items.nth(1), c = items.nth(2);
    assert.match(await a.innerText(), /hosted[\s\S]*enabled[\s\S]*credential present[\s\S]*big-model-1[\s\S]*https:\/\/api\.example\/v1[\s\S]*env MAIN_KEY/i); assert.equal(await a.locator('[data-auth]').getAttribute('data-tone'), 'ok');
    assert.match(await b.innerText(), /local[\s\S]*disabled[\s\S]*no credential needed[\s\S]*none \(local provider\)/i); assert.equal(await c.locator('[data-auth]').getAttribute('data-tone'), 'bad'); assert.match(await c.innerText(), /credential missing \(file:\/etc\/entropy\/backup\.key\)/);
    assert.match(await panel(t).innerText(), /Secrets stay on the controller host/); assert.match(await panel(t).innerText(), /sends a real authenticated request/); await noOverflow(t); await t.shot(`mg-providers-${t.vpName}.png`);
  }},
  {name: 'Providers: references refuse secret-shaped text (variable NAME, file PATH, endpoint); the only secret field is the key input in key mode', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); await t.page.getByRole('button', {name: 'Add provider'}).click(); const form = t.page.locator('#pv-form');
    assert.equal(await form.locator('input[type=password]').count(), 1, 'key mode has one password input'); assert.equal(await form.locator('textarea').count(), 0); await form.getByRole('button', {name: 'Environment variable'}).click(); assert.equal(await form.locator('input[type=password]').count(), 0, 'a password input is shown outside key mode');
    const labels = await form.locator('label.field > span').allInnerTexts(); assert.deepEqual(labels.map(x => x.replace(/\s+/g, ' ')), ['Start from a preset (optional)', 'Name', 'Model', 'Endpoint (required)', 'Environment variable NAME on the controller host']);
    await form.getByLabel('Name', {exact: true}).fill('P'); await form.getByLabel('Model').fill('m'); await form.getByLabel(/^Endpoint/).fill('https://x.example/v1'); const env = form.getByLabel(/Environment variable NAME/), go = form.getByRole('button', {name: 'Create provider'});
    for (const secret of ['sk-abcdefghijklmnop1234', 'ghp_abcdefghijklmnop1234', 'KEY=abc123', 'AbCdEfGhIjKlMnOpQrStUvWxYz0123456789']) { await env.fill(secret); assert.ok(await go.isDisabled(), 'Create enabled for a secret-shaped value: ' + secret); assert.match(await form.locator('.hint.bad-t').innerText(), /secret|NAME|equals/i); }
    await env.fill('MY_KEY'); assert.ok(!(await go.isDisabled())); await form.getByRole('button', {name: 'File', exact: true}).click(); const file = form.getByLabel(/Credential file PATH/); await file.fill('sk-abcdefghijklmnop1234'); assert.ok(await go.isDisabled()); await file.fill('relative.key'); assert.ok(await go.isDisabled()); await file.fill('/etc/entropy/p.key'); assert.ok(!(await go.isDisabled()));
    await form.getByLabel(/^Endpoint/).fill('https://user:pw@x.example/v1'); assert.ok(await go.isDisabled()); assert.match(await form.locator('#pe-' + await form.getByLabel(/^Endpoint/).getAttribute('aria-describedby').then(x => x.replace('pe-', ''))).innerText(), /user name or password/);
    assert.equal(st.calls.length, 0, 'a request was sent while the form was invalid'); await t.shot(`mg-provider-form-${t.vpName}.png`);
  }},
  {name: 'Providers: create sends only references; edit sends id and the enabled flag; disable, test and delete use their endpoints (fake controller)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV, {authFor: PV_AUTH}); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(2).waitFor();
    await t.page.getByRole('button', {name: 'Add provider'}).click(); const form = t.page.locator('#pv-form'); await form.getByLabel('Name', {exact: true}).fill('New one'); await form.getByLabel('Model').fill('m-1'); await form.getByLabel(/^Endpoint/).fill('https://new.example/v1');
    await form.getByRole('button', {name: 'Environment variable'}).click(); await form.getByLabel(/Environment variable NAME/).fill('NEW_KEY'); await form.getByRole('button', {name: 'Create provider'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider created.'}).waitFor();
    assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/providers', body: {name: 'New one', kind: 'hosted', model: 'm-1', endpoint: 'https://new.example/v1', auth: {type: 'env', var: 'NEW_KEY'}, protocol: 'openai'}}); assert.equal(await t.page.locator('[data-provider]').count(), 4);
    await t.page.getByRole('button', {name: 'Edit provider Hosted main'}).click(); const f2 = t.page.locator('#pv-form'); assert.equal(await f2.getByLabel('Model').inputValue(), 'big-model-1'); assert.equal(await f2.getByLabel(/Environment variable NAME/).inputValue(), 'MAIN_KEY'); await f2.getByLabel('Model').fill('big-model-2'); await f2.getByRole('button', {name: 'Save changes'}).click();
    await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); const put = st.calls.at(-1); assert.equal(put.m, 'PUT'); assert.equal(put.path, '/providers/prv-1111-aaaa'); assert.deepEqual(put.body, {name: 'Hosted main', kind: 'hosted', model: 'big-model-2', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, protocol: 'openai', id: 'prv-1111-aaaa', enabled: true});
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
    let release; const gate = new Promise(r => { release = r; }); await t.page.route('**/api/providers', async r => { await gate; return json(r, []); });
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Providers', exact: true}).click(); assert.match(await panel(t).innerText(), /Loading providers/); release(); await t.page.getByRole('heading', {name: 'No providers'}).waitFor();
    await t.page.unroute('**/api/providers'); await t.page.route('**/api/providers', r => json(r, {error: 'not found'}, 404)); await t.page.getByRole('button', {name: 'Refresh'}).click(); assert.match(await t.page.locator('#cc-panel .note.bad[role=alert]').innerText(), /no provider endpoint \(HTTP 404\)/);
    await t.page.unroute('**/api/providers'); await t.page.route('**/api/providers', r => json(r, {error: 'database is locked'}, 500)); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.waitForTimeout(200); assert.match(await t.page.locator('#cc-panel .note.bad[role=alert]').innerText(), /could not be read[\s\S]*database is locked/); await t.shot('mg-provider-error.png');
    await t.page.unroute('**/api/providers'); fakeProviders(t, PV, {failAuth: true}); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-provider]').first().waitFor(); await t.page.waitForTimeout(300);
    assert.equal(await t.page.locator('[data-auth]', {hasText: 'credential state unavailable'}).count(), 3); assert.equal(await t.page.locator('[data-auth][data-tone=ok]').count(), 0, 'a failed probe looked healthy');
  }},
  // ================= Extensions =================
  {name: 'Extensions: Installed and Catalog list records by scope and kind with scope, source, status, trust decision and note; no stale "no endpoint" copy', viewports: ['desktop', 'mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    const st = fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.locator('[data-ext]').first().waitFor(); const txt = await panel(t).innerText();
    assert.doesNotMatch(txt, /no \/api\/skills endpoint|has no catalog endpoint|exposes no management endpoint|read-only for now/i); assert.equal(await panel(t).locator('button[disabled]').count(), 0, 'a placeholder disabled control is shown');
    assert.deepEqual(await t.page.locator('[data-ext]').evaluateAll(es => es.map(e => e.dataset.ext)), ['ext-2', 'ext-3']); const r2 = ext(t, 'ext-2');
    assert.equal(await r2.locator('[data-scope]').innerText(), 'user'); assert.equal(await r2.locator('[data-status]').getAttribute('data-status'), 'enabled'); assert.equal(await r2.locator('[data-trust]').innerText(), 'trusted'); assert.match(await r2.innerText(), /git|path:\/srv\/skills\/release/); assert.equal(await r2.locator('[data-note]').innerText(), 'Reviewed by the release owner.');
    assert.match(await ext(t, 'ext-3').locator('[data-scope]').innerText(), /^project /); assert.equal(await ext(t, 'ext-3').locator('[data-status]').getAttribute('data-status'), 'disabled');
    await r2.locator('summary').click(); const cfg = await r2.locator('pre').innerText(); assert.doesNotMatch(cfg, /hunter2hunter2/); assert.match(cfg, /\[redacted\]/);
    await t.page.locator('#ex-catalog').click(); assert.deepEqual(await t.page.locator('[data-ext]').evaluateAll(es => es.map(e => e.dataset.ext)), ['ext-1']); const r1 = ext(t, 'ext-1'); assert.equal(await r1.locator('[data-trust]').innerText(), 'not trusted'); assert.match(await r1.locator('[data-status]').innerText(), /available, not installed/);
    assert.ok(st.gets.some(g => g.includes('kind=skill')) && !st.gets.some(g => g.includes('kind=mcp')), JSON.stringify(st.gets)); await noOverflow(t); await t.shot(`mg-extensions-${t.vpName}.png`);
  }},
  {name: 'Extensions: the kind and scope selectors become controller query parameters', allowResourceErrors: true, needs: ['project'], fn: async t => {
    const st = fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.locator('[data-ext]').first().waitFor(); const sel = t.page.locator('#ex-h').locator('xpath=ancestor::header');
    await sel.getByLabel('Type').selectOption('mcp'); await t.page.waitForTimeout(250); assert.ok(st.gets.at(-1).endsWith('?kind=mcp'), st.gets.at(-1)); await t.page.locator('#ex-catalog').click(); assert.deepEqual(await t.page.locator('[data-ext]').evaluateAll(es => es.map(e => e.dataset.ext)), ['ext-4', 'ext-5']);
    await sel.getByLabel('Scope').selectOption('user'); await t.page.waitForTimeout(250); assert.ok(st.gets.at(-1).endsWith('?kind=mcp&scope=user'), st.gets.at(-1)); await sel.getByLabel('Type').selectOption('skill'); await sel.getByLabel('Scope').selectOption('project'); await t.page.waitForTimeout(250);
    assert.equal(st.gets.at(-1), `/api/extensions?kind=skill&scope=project:${t.data.projectId}`); await t.page.locator('#ex-installed').click(); assert.deepEqual(await t.page.locator('[data-ext]').evaluateAll(es => es.map(e => e.dataset.ext)), ['ext-3']);
    await sel.getByLabel('Search').fill('zzz-nothing'); assert.match(await panel(t).innerText(), /No installed entry matches the search/);
  }},
  {name: 'Extensions: install needs the trust checkbox and a nonblank note; the request carries both; a refusal shows the controller error', viewports: ['desktop', 'mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    const st = fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.locator('#ex-catalog').click(); const r = ext(t, 'ext-1'); const install = r.getByRole('button', {name: 'Install Review checklist'}), box = r.getByRole('checkbox'), note = r.getByLabel(/Trust note/);
    assert.ok(await install.isDisabled()); assert.match(await r.innerText(), /Tick the trust box/); await box.check(); assert.ok(await install.isDisabled()); assert.match(await r.innerText(), /Write a note/); await note.fill('   '); assert.ok(await install.isDisabled(), 'enabled for a blank note'); await box.uncheck(); await note.fill('Reviewed the source'); assert.ok(await install.isDisabled(), 'enabled without trust');
    await box.check(); assert.ok(!(await install.isDisabled())); await t.shot(`mg-install-${t.vpName}.png`); await install.click(); await t.page.locator('.note.ok', {hasText: 'Installed Review checklist with an explicit trust decision.'}).waitFor();
    assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/extensions/ext-1/install', body: {trusted: true, note: 'Reviewed the source'}}); assert.equal(await ext(t, 'ext-1').count(), 0, 'it stayed in the catalog'); await t.page.locator('#ex-installed').click(); const done = ext(t, 'ext-1'); assert.equal(await done.locator('[data-status]').getAttribute('data-status'), 'installed'); assert.equal(await done.locator('[data-note]').innerText(), 'Reviewed the source');
  }},
  {name: 'Extensions: a refused install shows the controller error and the entry stays in the catalog (mocked 400)', allowResourceErrors: true, needs: ['project'], fn: async t => {
    fakeExt(t, seedEx(t)); await t.page.route(/\/api\/extensions\/ext-1\/install/, rt => json(rt, {error: 'Installing an extension requires explicit trust and a note.'}, 400)); await cc(t, 'Extensions'); await t.page.locator('#ex-catalog').click(); const r = ext(t, 'ext-1');
    await r.getByRole('checkbox').check(); await r.getByLabel(/Trust note/).fill('because'); await r.getByRole('button', {name: 'Install Review checklist'}).click(); const bad = t.page.locator('.note.bad[role=alert]'); await bad.waitFor(); assert.match(await bad.innerText(), /requires explicit trust and a note/); assert.equal(await ext(t, 'ext-1').count(), 1); assert.equal(await t.page.locator('.note.ok').count(), 0);
  }},
  {name: 'Extensions: enable and disable, test (config-only result) and remove use their endpoints; Remove needs a second click', viewports: ['desktop', 'mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    const st = fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); const r = ext(t, 'ext-2'); await r.waitFor();
    await r.getByRole('button', {name: 'Disable Release notes'}).click(); await t.page.locator('.note.ok', {hasText: 'Release notes disabled.'}).waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/extensions/ext-2/enable', body: {enabled: false}}); assert.equal(await r.locator('[data-status]').getAttribute('data-status'), 'disabled');
    await r.getByRole('button', {name: 'Enable Release notes'}).click(); await t.page.locator('.note.ok', {hasText: 'Release notes enabled.'}).waitFor(); assert.equal(st.calls.at(-1).body.enabled, true);
    await r.getByRole('button', {name: 'Test Release notes'}).click(); const res = r.locator('[data-test]'); await res.waitFor(); assert.match(await res.innerText(), /Configuration looks valid\.[\s\S]*Config-only check: nothing was run and no connection was made\./); assert.ok(await res.evaluate(e => e.classList.contains('ok'))); assert.equal(st.calls.at(-1).path, '/extensions/ext-2/test');
    await r.getByRole('button', {name: 'Remove'}).click(); assert.equal(st.calls.filter(c => c.m === 'DELETE').length, 0); await r.getByRole('button', {name: 'Confirm remove'}).click(); await t.page.locator('.note.ok', {hasText: 'Removed Release notes.'}).waitFor(); assert.equal(st.calls.at(-1).path, '/extensions/ext-2'); assert.equal(await ext(t, 'ext-2').count(), 0);
    await t.page.locator('#ex-catalog').click(); await t.page.locator('#ex-catalog').click(); await t.shot(`mg-ext-actions-${t.vpName}.png`);
  }},
  {name: 'Extensions: a failing test is shown as a problem, never as success (MCP entry without command or url)', allowResourceErrors: true, needs: ['project'], fn: async t => {
    fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.getByLabel('Type').selectOption('mcp'); await t.page.locator('#ex-catalog').click(); const r = ext(t, 'ext-5'); await r.getByRole('button', {name: 'Test Broken server'}).click(); const res = r.locator('[data-test]'); await res.waitFor();
    assert.ok(await res.evaluate(e => e.classList.contains('bad'))); assert.match(await res.innerText(), /Configuration problem\./);
  }},
  {name: 'Extensions: Add catalog entry validates like the controller and sends kind, name, source, scope and config; secrets are not asked for', viewports: ['desktop', 'mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    const st = fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.locator('#ex-catalog').click(); await t.page.getByRole('button', {name: 'Add catalog entry'}).click(); const form = t.page.getByRole('form', {name: 'Add catalog entry'}), go = form.getByRole('button', {name: 'Add to catalog'});
    assert.ok(await go.isDisabled()); assert.equal(await form.locator('input[type=password]').count(), 0); await form.getByLabel('Type').selectOption('mcp'); await form.getByLabel('Name', {exact: true}).fill('Search server'); await form.getByLabel(/^Source/).fill('npm:search-mcp'); await form.getByLabel(/^Command/).fill('two words'); assert.ok(await go.isDisabled()); assert.match(await form.innerText(), /no spaces or shell characters/);
    await form.getByLabel(/^Command/).fill('search-mcp'); await form.getByLabel(/^Arguments/).fill('--stdio\n--quiet'); assert.ok(!(await go.isDisabled())); assert.match(await form.innerText(), /Environment variables and secrets are not entered here/); await form.getByLabel('Scope').selectOption('project'); await t.shot(`mg-ext-add-${t.vpName}.png`); await go.click();
    await t.page.locator('.note.ok', {hasText: 'Added Search server to the catalog. It is not installed.'}).waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/extensions', body: {kind: 'mcp', name: 'Search server', source: 'npm:search-mcp', scope: 'project:' + t.data.projectId, config: {command: 'search-mcp', args: ['--stdio', '--quiet']}}});
    assert.ok(await ext(t, 'ext-6').isVisible(), 'the new entry is not in the catalog'); assert.equal(await ext(t, 'ext-6').locator('[data-trust]').innerText(), 'not trusted');
  }},
  {name: 'Extensions: Configuration tab picks an entry from a searchable list (no typed id) and shows redacted config read-only', allowResourceErrors: true, needs: ['project'], fn: async t => {
    fakeExt(t, seedEx(t)); await cc(t, 'Extensions'); await t.page.locator('#ex-config').click(); assert.match(await panel(t).innerText(), /Saving changes the configuration only/); const c = t.combo('Entry'); await c.click(); await t.page.getByRole('option', {name: /Release notes/}).click();
    const pre = t.page.getByLabel('Configuration of Release notes', {exact: true}); await pre.waitFor(); const txt = await pre.innerText(); assert.doesNotMatch(txt, /hunter2hunter2/); assert.match(txt, /instructions/); assert.equal(await panel(t).locator('pre[aria-label^="Configuration of"]').count(), 1, 'the redacted view is missing'); assert.equal(await panel(t).locator('textarea').count(), 1, 'only the configuration editor takes text'); assert.equal(await panel(t).locator('[data-config-text]').inputValue(), '', 'a secret-shaped config was put in the editor');
    await t.page.getByRole('button', {name: 'Test configuration'}).click(); await t.page.locator('[data-test]').waitFor();
  }},
  {name: 'Extensions: states are visible: loading, empty, failed read, 404 from an older controller (mocked)', allowResourceErrors: true, needs: ['project'], fn: async t => {
    await cc(t, 'Extensions'); await t.page.unroute('**/api/extensions*').catch(() => {});
    await t.page.route(/\/api\/extensions\?/, r => json(r, [])); await t.page.getByLabel('Type').selectOption('mcp'); await t.page.getByRole('heading', {name: 'Nothing installed'}).waitFor(); await t.page.locator('#ex-catalog').click(); await t.page.getByRole('heading', {name: 'Catalog is empty'}).waitFor();
    await t.page.unroute(/\/api\/extensions\?/); await t.page.route(/\/api\/extensions\?/, r => json(r, {error: 'not found'}, 404)); await t.page.getByLabel('Type').selectOption('skill'); await t.page.locator('#cc-panel .note[role=alert]').waitFor(); assert.match(await t.page.locator('#cc-panel .note[role=alert]').innerText(), /no extension endpoint \(HTTP 404\)/);
    await t.page.unroute(/\/api\/extensions\?/); await t.page.route(/\/api\/extensions\?/, r => json(r, {error: 'disk full'}, 500)); await t.page.getByLabel('Type').selectOption('mcp'); await t.page.waitForTimeout(250); assert.match(await t.page.locator('#cc-panel .note.bad[role=alert]').innerText(), /could not be read[\s\S]*disk full/); await t.shot('mg-ext-error.png');
  }},
  {name: 'Control Center lists Providers between Agents and Extensions, and both pages reach 360px without overflow', viewports: ['mobile'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    fakeProviders(t, PV, {authFor: PV_AUTH}); fakeExt(t, seedEx(t)); await t.open({view: 'settings'}); const names = await t.page.locator('.cc-nav button').allInnerTexts(); const ix = x => names.findIndex(n => new RegExp('^' + x).test(n)); assert.ok(ix('Agents') >= 0 && ix('Agents') < ix('Providers') && ix('Providers') + 1 === ix('Extensions'), names.join('|'));
    for (const n of ['Providers', 'Extensions']) { await t.page.locator('.cc-nav').getByRole('button', {name: n, exact: true}).click(); await t.page.waitForTimeout(300); await noOverflow(t); }
  }},
  // ================= WRITE (scratch controller) =================
  {name: 'WRITE providers on the real controller: create with a reference, missing credential reported, edit, disable, delete; no secret reaches the API', writes: true, allowResourceErrors: true, fn: async t => {
    const name = 'Scratch provider ' + Date.now().toString(36), varName = 'ENTROPY_UI_TEST_MISSING_' + Date.now().toString(36).toUpperCase(); const bodies = []; t.page.on('request', r => { if (r.method() !== 'GET' && /\/api\/providers/.test(r.url())) bodies.push(r.postData() ?? ''); });
    await cc(t, 'Providers'); await t.page.getByRole('button', {name: 'Add provider'}).click(); const f = t.page.locator('#pv-form'); await f.getByLabel('Name', {exact: true}).fill(name); await f.getByLabel('Model').fill('scratch-model'); await f.getByLabel(/^Endpoint/).fill('https://scratch.example/v1'); await f.getByRole('button', {name: 'Environment variable'}).click(); await f.getByLabel(/Environment variable NAME/).fill(varName); await f.getByRole('button', {name: 'Create provider'}).click();
    const item = t.page.locator('[data-provider]', {hasText: name}); await item.waitFor(); await item.locator('[data-auth]', {hasText: 'credential missing'}).waitFor(); assert.match(await item.locator('[data-auth]').innerText(), new RegExp('env:' + varName));
    await item.getByRole('button', {name: /^Test provider/}).click(); const v = item.locator('[data-test]'); await v.waitFor(); assert.ok(await v.evaluate(e => e.classList.contains('bad')), 'a missing credential passed the test'); assert.equal(await v.getAttribute('data-live'), 'yes'); assert.equal(await v.locator('[data-test-status]').innerText(), 'no HTTP response'); assert.match(await v.innerText(), /No request was sent[\s\S]*credential/i);
    await item.getByRole('button', {name: /^Edit provider/}).click(); await t.page.locator('#pv-form').getByLabel('Model').fill('scratch-model-2'); await t.page.locator('#pv-form').getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); assert.match(await item.innerText(), /scratch-model-2/);
    await item.getByRole('button', {name: /^Disable provider/}).click(); await t.page.locator('.note.ok', {hasText: 'Provider disabled.'}).waitFor(); const list = (await api('GET', '/providers')).body; const rec = list.find(p => p.name === name); assert.equal(rec.enabled, false); assert.deepEqual(rec.auth, {type: 'env', var: varName}); assert.ok(bodies.every(b => !/password|secret|api_key|"key"|value/i.test(b)), bodies.join(' | '));
    await t.shot('mg-provider-real.png'); await item.getByRole('button', {name: 'Delete'}).click(); await item.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider removed.'}).waitFor(); assert.equal((await api('GET', '/providers')).body.some(p => p.name === name), false);
  }},
  {name: 'WRITE extensions on the real controller: the API refuses install without trust and note, the UI installs with both, enables, tests, disables and removes', writes: true, allowResourceErrors: true, needs: ['project'], fn: async t => {
    const name = 'Scratch skill ' + Date.now().toString(36); const made = await api('POST', '/extensions', {kind: 'skill', name: name + ' api', source: 'path:/x', scope: 'user', config: {instructions: 'x'}}); assert.equal(made.status, 201);
    assert.equal((await api('POST', `/extensions/${made.body.id}/install`, {trusted: false, note: 'n'})).status, 400); assert.equal((await api('POST', `/extensions/${made.body.id}/install`, {trusted: true, note: '  '})).status, 400); assert.equal((await api('POST', `/extensions/${made.body.id}/enable`, {enabled: true})).status, 400, 'enabled without install'); await api('DELETE', '/extensions/' + made.body.id);
    await cc(t, 'Extensions'); await t.page.locator('#ex-catalog').click(); await t.page.getByRole('button', {name: 'Add catalog entry'}).click(); const form = t.page.getByRole('form', {name: 'Add catalog entry'}); await form.getByLabel('Name', {exact: true}).fill(name); await form.getByLabel(/^Source/).fill('path:/srv/skills/scratch'); await form.getByLabel(/^Instructions/).fill('Say hello. API_TOKEN=hunter2hunter2'); await form.getByRole('button', {name: 'Add to catalog'}).click();
    const r = t.page.locator('[data-ext]', {hasText: name}); await r.waitFor(); assert.equal(await r.locator('[data-trust]').innerText(), 'not trusted'); await r.getByRole('checkbox').check(); await r.getByLabel(/Trust note/).fill('scratch test trust'); await r.getByRole('button', {name: /^Install/}).click(); await t.page.locator('.note.ok', {hasText: 'with an explicit trust decision'}).waitFor();
    await t.page.locator('#ex-installed').click(); const inst = t.page.locator('[data-ext]', {hasText: name}); await inst.waitFor(); assert.equal(await inst.locator('[data-status]').getAttribute('data-status'), 'installed'); assert.equal(await inst.locator('[data-note]').innerText(), 'scratch test trust');
    await inst.getByRole('button', {name: /^Enable/}).click(); await t.page.locator('.note.ok', {hasText: 'enabled.'}).waitFor(); assert.equal(await inst.locator('[data-status]').getAttribute('data-status'), 'enabled'); await inst.getByRole('button', {name: /^Test/}).click(); await inst.locator('[data-test]').waitFor(); assert.match(await inst.locator('[data-test]').innerText(), /Configuration looks valid/);
    await inst.locator('summary').click(); assert.doesNotMatch(await inst.locator('pre').innerText(), /hunter2hunter2/); await t.shot('mg-ext-real.png'); await inst.getByRole('button', {name: /^Disable/}).click(); await t.page.locator('.note.ok', {hasText: 'disabled.'}).waitFor(); assert.equal(await inst.locator('[data-status]').getAttribute('data-status'), 'disabled');
    await inst.getByRole('button', {name: 'Remove'}).click(); await inst.getByRole('button', {name: 'Confirm remove'}).click(); await t.page.locator('.note.ok', {hasText: 'Removed'}).waitFor(); assert.equal((await api('GET', '/extensions?kind=skill')).body.some(x => x.name === name), false);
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
    await grp.getByRole('button', {name: 'Rendered'}).click(); const lis = tr.locator('li'); assert.match(await lis.nth(0).innerText(), /Shown exactly as sent[\s\S]*12345678901234567890/); assert.doesNotMatch(await lis.nth(0).innerText(), /12345678901234567000/); assert.equal(await lis.nth(0).locator('details').count(), 0);
    await lis.nth(1).locator('summary').click(); assert.equal((await lis.nth(1).locator('details pre').innerText()), JSON.stringify(JSON.parse(small), null, 2), 'small JSON keeps the pretty view in Rendered mode'); await t.shot(`mg-sessions-source-${t.vpName}.png`);
  }},
  {name: 'first install: with no project, Go to the project list and both skip links move focus to the always-present Create, enroll or clone control', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.route('**/api/projects', r => r.request().method() === 'GET' ? json(r, []) : r.continue()); await t.open({project: ''}); const focusId = () => t.page.evaluate(() => document.activeElement?.id ?? '');
    assert.equal(await t.page.locator('#rail-project-search').count(), 0, 'no project list was expected'); await t.page.getByRole('button', {name: 'Go to the project list', exact: true}).click(); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-create-summary');
    assert.ok(await t.page.evaluate(() => { const r = document.querySelector('.rail').getBoundingClientRect(); return r.left >= 0 && r.right > 100; }), 'the rail is not on screen'); assert.equal(await t.page.locator('nav.rail details.mini').getAttribute('open') !== null, true, 'the create form did not open on first install');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); await t.page.evaluate(() => document.activeElement.blur()); await t.page.locator('.proj-now').click(); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-create-summary', 'header button');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); await t.page.evaluate(() => document.activeElement.blur()); await t.page.locator('a.skip2').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(450); assert.equal(await focusId(), 'rail-create-summary', 'skip link'); await t.page.keyboard.press('Space'); await t.page.keyboard.press('Space'); await t.shot(`mg-first-install-${t.vpName}.png`);
  }},
  {name: 'projects still loading: the same controls focus the Create, enroll or clone control instead of doing nothing (delayed list)', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let release; const gate = new Promise(r => { release = r; }); await t.page.route('**/api/projects', async r => { if (r.request().method() !== 'GET') return r.continue(); await gate; return json(r, []); });
    await t.page.goto(t.BASE); await t.page.locator('.topbar').waitFor(); assert.equal(await t.page.locator('#rail-project-search').count(), 0); await t.page.locator('a.skip2').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(150); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'rail-create-summary'); release();
    
  }},
  {name: 'with projects, the same controls focus the project search (no regression)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.page.locator('.proj-now').click(); await t.page.waitForTimeout(450); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'rail-project-search');
  }}
]);
