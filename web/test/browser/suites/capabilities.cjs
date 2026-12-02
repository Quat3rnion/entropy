// M7.20: provider capabilities (the capability:<key> markers in a provider's models list), the Google (Antigravity) sign-in, the capability
// tools in Chat's @ list, the GitLab lists' Retry and the Language servers empty state. The controller is MOCKED with page.route: no test
// reaches Google or a model endpoint, and the read-only pass writes nothing.
const {suite, assert, BASE} = require('../lib.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const VP = ['desktop', 'tablet', 'mobile'];
const BLOB = {algorithm: 'AES-256-GCM', nonce: 'bm9uY2U', ciphertext: 'Y2lwaGVy'};
const LEAK = '1//0gLEAKEDrefreshTOKEN|rising-fact-p41fc';
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(300); };
const card = (t, id) => t.page.locator(`[data-provider="${id}"]`);

const GEM = {id: 'prv-gem-1', name: 'Gemini key', kind: 'hosted', model: 'gemini-2.5-flash', endpoint: 'https://generativelanguage.googleapis.com', protocol: 'gemini', auth: {type: 'inline', secret: BLOB}, models: ['gemini-2.5-flash', 'gemini-2.5-pro', 'capability:web_search'], enabled: true};
const OAI = {id: 'prv-oai-1', name: 'Images', kind: 'hosted', model: 'gpt-image-1', endpoint: 'https://img.example/v1', protocol: 'openai', auth: {type: 'env', var: 'IMG_KEY'}, models: ['gpt-image-1'], enabled: true};
const ANT = {id: 'prv-ant-1', name: 'Claude', kind: 'hosted', model: 'claude', endpoint: 'https://api.anthropic.com', protocol: 'anthropic', auth: {type: 'inline', secret: BLOB}, models: ['claude'], enabled: true};
const AGP = {id: 'prv-ag-1', name: 'Antigravity (Google)', kind: 'hosted', model: 'gemini-2.5-flash', endpoint: 'https://cloudcode-pa.googleapis.com', protocol: 'gemini', auth: {type: 'antigravity', refresh_pair: BLOB}, models: [], enabled: true};

// Behaves like c711d68: PUT replaces the record; refresh REPLACES models with what the endpoint lists (markers dropped); the Antigravity start
// answers a Google URL; exchange with name+endpoint creates a Gemini provider and never returns the pair; without them it returns the pair.
function fakeProv(t, seed, {exchange = 'create', exchangeFail = '', putFail = '', startUrl = null} = {}) {
  const st = {list: seed.map(p => JSON.parse(JSON.stringify(p))), calls: [], exchange, exchangeFail, putFail, opened: []};
  t.page.route(/\/api\/providers(\/.*)?(\?.*)?$/, async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), body = req.postData() ? JSON.parse(req.postData()) : null;
    if (m !== 'GET') st.calls.push({m, path: u.pathname.replace('/api', ''), body});
    if (!parts.length) return json(r, st.list);
    if (parts[0] === 'presets') return json(r, []);
    if (parts[0] === 'antigravity' && parts[1] === 'start') return json(r, {url: startUrl ?? `https://accounts.google.com/o/oauth2/v2/auth?client_id=x&state=eyJ2ZXJpZmllciI6InYifQ&project=${u.searchParams.get('project')}`, verifier: 'v', redirect_uri: 'http://localhost:51121/oauth-callback'});
    if (parts[0] === 'antigravity' && parts[1] === 'exchange') {
      if (st.exchangeFail) return json(r, {error: st.exchangeFail}, 400);
      if (!body.code || !body.state) return json(r, {error: 'code and state are required'}, 400);
      if (st.exchange === 'legacy') return json(r, {refresh_pair: LEAK, sensitive: 'store this in a provider auth immediately; it grants Google access', project_id: 'rising-fact-p41fc', email: 'op@example.com', expires_at: 1900000000});
      const p = {id: 'prv-ag-new', name: body.name, kind: 'hosted', model: body.model, endpoint: body.endpoint, protocol: 'gemini', auth: {type: 'antigravity', refresh_pair: BLOB}, models: [], enabled: true}; st.list.push(p);
      return json(r, {created: true, provider: p, project_id: 'rising-fact-p41fc', email: 'op@example.com'});
    }
    const p = st.list.find(x => x.id === parts[0]);
    if (parts[1] === 'auth') return json(r, p.auth.type === 'env' ? {status: 'missing', source: 'env:' + p.auth.var} : {status: 'present'});
    if (parts[1] === 'models' && parts[2] === 'refresh') { p.models = ['gemini-2.5-flash', 'gemini-2.5-pro', 'gemini-3-pro']; return json(r, {id: p.id, ok: true, status: 200, models: p.models, error: null}); }
    if (m === 'PUT') { if (st.putFail) return json(r, {error: st.putFail}, 400); const i = st.list.findIndex(x => x.id === parts[0]); st.list[i] = body; return json(r, body); }
    return r.continue();
  });
  return st;
}

module.exports = suite('capabilities', [
  // ================= capabilities =================
  {name: 'capabilities: each Gemini or OpenAI-compatible provider shows the capabilities its protocol supports, checked from the markers; Anthropic shows none; markers are not listed as models; the grant is warning-toned', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProv(t, [GEM, OAI, ANT]); await cc(t, 'Providers'); const g = card(t, GEM.id); await g.locator('[data-caps]').waitFor();
    assert.deepEqual(await g.locator('[data-cap]').evaluateAll(es => es.map(e => [e.dataset.cap, e.querySelector('input').checked])), [['web_search', true], ['image_generate', false], ['image_edit', false]]);
    assert.match(await g.locator('[data-models-line]').innerText(), /^2 discovered/); assert.ok(!(await g.innerText()).includes('capability:web_search'), 'a marker is shown as a model');
    const grant = g.locator('[data-caps-grant]'); assert.match(await grant.innerText(), /credential grant[\s\S]*any agent can call the tool[\s\S]*this provider's endpoint with its credential/); assert.ok(await grant.evaluate(e => e.classList.contains('warn') && !e.classList.contains('bad')));
    assert.match(await g.locator('[data-caps-effect]').innerText(), /Agents can call provider_web_search with this provider now/);
    const o = card(t, OAI.id); assert.deepEqual(await o.locator('[data-cap]').evaluateAll(es => es.map(e => e.dataset.cap)), ['image_generate', 'image_edit']); assert.match(await o.locator('[data-caps-unsupported]').innerText(), /cannot do web search/);
    assert.equal(await card(t, ANT.id).locator('[data-caps]').count(), 0, 'Anthropic offers capabilities'); await t.shot(`cap-providers-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'capabilities: saving PUTs the whole record with the stored auth handed back, the discovered models kept in order and the chosen markers; the effect line says when agents cannot use them yet', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProv(t, [GEM, OAI]); await cc(t, 'Providers'); const g = card(t, GEM.id); await g.locator('[data-caps]').waitFor(); const save = g.locator('[data-caps-save]'); assert.ok(await save.isDisabled());
    await g.locator('[data-cap="image_generate"] input').check(); await g.locator('[data-cap="web_search"] input').uncheck(); await save.click(); await t.page.waitForTimeout(400);
    const put = st.calls.find(c => c.m === 'PUT'); assert.equal(put.path, `/providers/${GEM.id}`); assert.deepEqual(put.body.models, ['gemini-2.5-flash', 'gemini-2.5-pro', 'capability:image_generate']); assert.deepEqual(put.body.auth, {type: 'inline', secret: BLOB});
    assert.equal(put.body.protocol, 'gemini'); assert.equal(put.body.enabled, true); assert.match(await g.locator('[data-caps-effect]').innerText(), /provider_image_generate/);
    const o = card(t, OAI.id); await o.locator('[data-cap="image_edit"] input').check(); await o.locator('[data-caps-save]').click(); await t.page.waitForTimeout(400); assert.deepEqual(st.calls.at(-1).body.auth, {type: 'env', var: 'IMG_KEY'});
    assert.match(await o.locator('[data-caps-effect]').innerText(), /agents cannot use it yet: its credential is not usable/); await t.shot(`cap-saved-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'capabilities: a refused save shows the controller error in the card; a model refresh that drops the markers puts them back with one PUT and says so', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProv(t, [GEM], {putFail: 'models must be a list'}); await cc(t, 'Providers'); const g = card(t, GEM.id); await g.locator('[data-cap="image_edit"] input').check(); await g.locator('[data-caps-save]').click(); await g.locator('[data-caps-error]').waitFor();
    assert.match(await g.locator('[data-caps-error]').innerText(), /models must be a list \(400\)/); st.putFail = '';
    await g.getByRole('button', {name: /Refresh the models/}).click(); await g.locator('[data-caps-restored]').waitFor(); assert.match(await g.locator('[data-caps-restored]').innerText(), /dropped the capability markings \(web_search\)[\s\S]*put back/);
    const restore = st.calls.filter(c => c.m === 'PUT').at(-1); assert.deepEqual(restore.body.models, ['gemini-2.5-flash', 'gemini-2.5-pro', 'gemini-3-pro', 'capability:web_search']); assert.ok(await g.locator('[data-cap="web_search"] input').isChecked());
  }},
  {name: 'capabilities: editing a provider keeps its models and markers, a Gemini protocol and a Google sign-in; the edit form offers Keep Google sign-in only', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProv(t, [{...AGP, models: ['gemini-2.5-flash', 'capability:web_search']}]); await cc(t, 'Providers'); const a = card(t, AGP.id); await a.locator('[data-caps]').waitFor(); assert.match(await a.locator('[data-ref]').innerText(), /Google sign-in \(Antigravity\)/);
    await a.getByRole('button', {name: /^Edit provider/}).click(); const f = t.page.locator('#pv-form'); await f.waitFor(); const cred = f.getByRole('group', {name: 'Credential'}); assert.deepEqual(await cred.getByRole('button').allInnerTexts(), ['Keep Google sign-in']);
    assert.equal(await f.getByRole('group', {name: 'Protocol'}).locator('[aria-pressed=true]').innerText(), 'Gemini (generateContent)'); await f.getByLabel('Name').fill('Google renamed'); await f.getByRole('button', {name: 'Save changes'}).click(); await t.page.waitForTimeout(400);
    const put = st.calls.find(c => c.m === 'PUT'); assert.deepEqual(put.body.auth, {type: 'antigravity', refresh_pair: BLOB}); assert.equal(put.body.protocol, 'gemini'); assert.deepEqual(put.body.models, ['gemini-2.5-flash', 'capability:web_search']); assert.equal(put.body.name, 'Google renamed');
  }},

  // ================= Antigravity sign-in =================
  {name: 'antigravity: Open asks the controller for the Google URL and opens it in a new tab with a visible fallback link; pasting the callback address finds the code and state; Create sends {code, state, name, endpoint, model} and shows the account', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProv(t, [GEM]); await t.page.addInitScript(() => { window.__opened = []; window.open = (u, n, f) => { window.__opened.push([u, n, f]); return null; }; }); await cc(t, 'Providers'); const ag = t.page.locator('[data-antigravity]'); await ag.waitFor();
    await ag.locator('[data-ag-start]').click(); await ag.locator('[data-ag-opened]').waitFor(); const opened = await t.page.evaluate(() => window.__opened); assert.equal(opened.length, 1); assert.match(opened[0][0], /^https:\/\/accounts\.google\.com\//); assert.equal(opened[0][1], '_blank'); assert.match(opened[0][2], /noopener/);
    assert.match(opened[0][0], new RegExp('project=' + t.data.projectId)); const link = ag.locator('[data-ag-link]'); assert.equal(await link.getAttribute('rel'), 'noopener noreferrer'); assert.equal(await link.getAttribute('href'), opened[0][0]);
    const go = ag.locator('[data-ag-exchange]'); assert.ok(await go.isDisabled()); await ag.locator('[data-ag-paste]').fill('http://localhost:51121/oauth-callback?code=4/0Ab'); assert.match(await ag.locator('[data-problem]').innerText(), /no code and state/);
    await ag.locator('[data-ag-paste]').fill('http://localhost:51121/oauth-callback?state=eyJ2ZXJpZmllciI6InYifQ&code=4/0Ab-CODE&scope=email');
    await ag.locator('[data-ag-parsed]').waitFor(); await go.click(); await ag.locator('[data-ag-created]').waitFor();
    assert.deepEqual(st.calls.find(c => c.path.endsWith('/exchange')).body, {code: '4/0Ab-CODE', state: 'eyJ2ZXJpZmllciI6InYifQ', name: 'Antigravity (Google)', endpoint: 'https://cloudcode-pa.googleapis.com', model: 'gemini-2.5-flash'});
    assert.match(await ag.locator('[data-ag-created]').innerText(), /Signed in[\s\S]*Antigravity \(Google\)[\s\S]*op@example\.com[\s\S]*rising-fact-p41fc/); assert.equal(await ag.locator('[data-ag-paste]').inputValue(), '', 'the one-time code stays in the field');
    await card(t, 'prv-ag-new').locator('[data-caps]').waitFor(); assert.deepEqual(await card(t, 'prv-ag-new').locator('[data-cap]').evaluateAll(es => es.map(e => e.dataset.cap)), ['web_search', 'image_generate', 'image_edit']);
    assert.ok(!(await t.page.locator('main').innerText()).includes('Y2lwaGVy')); await t.shot(`cap-antigravity-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'antigravity: a legacy answer carrying the refresh pair is refused: it is never shown or kept, a warning says so, and no provider is claimed', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProv(t, [GEM], {exchange: 'legacy'}); await t.page.addInitScript(() => { window.open = () => null; }); await cc(t, 'Providers'); const ag = t.page.locator('[data-antigravity]');
    await ag.locator('[data-ag-paste]').fill('code=abc&state=def'); await ag.locator('[data-ag-exchange]').click(); await ag.locator('[data-ag-leaked]').waitFor();
    assert.match(await ag.locator('[data-ag-leaked]').innerText(), /sent a credential[\s\S]*discarded it without showing or storing it[\s\S]*No provider was created/); assert.equal(await ag.locator('[data-ag-created]').count(), 0);
    const html = await t.page.content(); assert.ok(!html.includes('LEAKEDrefresh'), 'the refresh pair is in the page'); assert.ok(!(await t.page.evaluate(() => JSON.stringify(localStorage) + JSON.stringify(sessionStorage))).includes('LEAKED'));
    const receipts = await t.page.evaluate(() => document.body.innerText); assert.ok(!receipts.includes('LEAKED')); await t.shot('cap-antigravity-legacy.png');
  }},
  {name: 'antigravity: a refused exchange shows the controller error; a start address that is not Google is not opened', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProv(t, [GEM], {exchangeFail: 'Google refused the code: invalid_grant', startUrl: 'https://evil.example/login'}); await t.page.addInitScript(() => { window.__opened = []; window.open = u => { window.__opened.push(u); return null; }; }); await cc(t, 'Providers'); const ag = t.page.locator('[data-antigravity]');
    await ag.locator('[data-ag-start]').click(); await ag.locator('[data-ag-start-error]').waitFor(); assert.match(await ag.locator('[data-ag-start-error]').innerText(), /not a Google sign-in page/); assert.deepEqual(await t.page.evaluate(() => window.__opened), []);
    await ag.locator('[data-ag-paste]').fill('code=abc&state=def'); await ag.locator('[data-ag-exchange]').click(); await ag.locator('[data-ag-error]').waitFor(); assert.match(await ag.locator('[data-ag-error]').innerText(), /invalid_grant \(400\)/);
  }},

  // ================= Chat @ list =================
  {name: 'chat: the capability tools come from GET /api/tools records like every other tool and appear in the @ list; nothing is added that the controller did not send', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const tools = [{name: 'read', description: 'Read a file', input_schema: {}}, {name: 'provider_web_search', description: 'Search', input_schema: {}}, {name: 'provider_image_generate', description: 'Generate', input_schema: {}}, {name: 'provider_image_edit', description: 'Edit', input_schema: {}}];
    H.fakeChat(t, {tools}); await H.chatOpen(t); await t.page.locator('[data-catalog]').waitFor({state: 'attached'}); assert.match(await t.page.locator('[data-catalog]').textContent(), / 4 tools/); await H.composer(t).fill('@provider'); const list = H.sugg(t, 'Tools'); await list.waitFor();
    assert.deepEqual(await list.locator('[role=option][data-sug-kind=tool]').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['@provider_image_edit', '@provider_image_generate', '@provider_web_search']); await t.shot('cap-chat-tools.png');
  }},
  {name: 'live read-only: the real tool list contains the three capability tools, and the Chat @ list shows exactly what the controller sends', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const r = await fetch(BASE + 'api/tools'); const real = (await r.json()).map(x => (typeof x === 'string' ? x : x.name)); const caps = ['provider_web_search', 'provider_image_generate', 'provider_image_edit'].filter(n => real.includes(n));
    if (!caps.length) throw Object.assign(new Error('this controller has no capability tools'), {skip: true}); await H.chatOpen(t); await H.composer(t).fill('@provider_'); const list = H.sugg(t, 'Tools'); await list.waitFor();
    assert.deepEqual(await list.locator('[role=option][data-sug-kind=tool]').evaluateAll(es => es.map(e => e.querySelector('b').textContent.slice(1))), [...caps].sort());
  }},

  // ================= small fixes =================
  {name: 'gitlab: a failed settings read is an alert with Retry, both in the connection panel and where the lists would be; Retry reads again', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let n = 0; await t.page.route(/\/api\/projects\/[^/]+\/forge$/, r => { n++; return n < 3 ? json(r, {error: 'forge store is locked'}, 500) : json(r, {project_id: t.data.projectId, gitlab_project: null, token_var: null, account: null, default_branch: null, updated_at: new Date().toISOString()}); });
    await t.page.route(/\/api\/projects\/[^/]+\/forge\/links$/, r => json(r, [])); await t.open({view: 'gitlab'}); const e = t.page.locator('[data-gl-lists-error]'); await e.waitFor();
    assert.equal(await e.getAttribute('role'), 'alert'); assert.ok(await e.evaluate(x => x.classList.contains('bad'))); assert.match(await e.innerText(), /need the GitLab settings[\s\S]*forge store is locked \(500\)/); assert.equal(await t.page.locator('[data-settings-error]').getAttribute('role'), 'alert');
    await t.shot(`cap-gitlab-retry-${t.vpName}.png`); await noOverflow(t); await e.getByRole('button', {name: 'Retry'}).click(); await t.page.waitForTimeout(300); await t.page.locator('[data-settings-retry]').click(); await t.page.locator('[data-forge-empty]').waitFor(); assert.equal(await e.count(), 0);
  }},
  {name: 'lsp: an empty language list says what to do next (install a server, for example rustup component add rust-analyzer, then Refresh); the 404 note stays separate', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.route(/\/api\/lsp$/, r => json(r, {servers: [], overrides: []})); await cc(t, 'Language servers'); const e = t.page.locator('[data-lsp-empty]'); await e.waitFor();
    assert.match(await e.innerText(), /No language servers are configured for this controller[\s\S]*rustup component add rust-analyzer[\s\S]*Refresh/); assert.equal(await t.page.locator('[data-lsp-error]').count(), 0); await t.shot(`cap-lsp-empty-${t.vpName}.png`); await noOverflow(t);
  }}
]);
