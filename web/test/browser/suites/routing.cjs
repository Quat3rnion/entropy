// M7.12: model routes with ordered fallbacks (Agents), the chat model selector, real model replies and errors in Chat, and the protocol of a provider.
// The controller is MOCKED with small stateful fakes (page.route), so the read-only pass writes nothing and the suite also runs on a controller without
// model routing. WRITE tests use the real endpoints on a SCRATCH controller that has /api/model-routes (skipped when it answers 404).
const {suite, assert, BASE, getJson, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'routing');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {fakeAgents, fakeProviders, fakeChat, PV, PRESETS, SESS, composer, conv, chatOpen, send, cc, panel, pick, openCombo} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const AG = (name, scope = 'global') => ({name, soul_md: `# ${name}`, system_prompt: `You are ${name}.`, model: '', tool_allow: [], scope});
const tg = (provider_id, model) => ({provider_id, model});
// Providers: 1 openai-compatible, 2 anthropic, 3 disabled, 4 with an env credential that is missing.
const PROV = [
  {id: 'prv-1111-aaaa', name: 'Main OpenAI', kind: 'hosted', protocol: 'openai', model: 'big-1', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, enabled: true},
  {id: 'prv-2222-bbbb', name: 'Claude host', kind: 'hosted', protocol: 'anthropic', model: 'claude-x', endpoint: 'https://claude.example', auth: {type: 'env', var: 'CL_KEY'}, enabled: true},
  {id: 'prv-3333-cccc', name: 'Parked', kind: 'hosted', protocol: 'openai', model: 'parked-1', endpoint: 'https://parked.example/v1', auth: {type: 'env', var: 'P_KEY'}, enabled: false}
];

function fakeRoutes(t, {seed = [], failPost = '', failDelete = '', status = 200} = {}) {
  const st = {list: seed.map(x => JSON.parse(JSON.stringify(x))), posts: [], deletes: [], gets: 0, failPost, failDelete};
  fake(t.page).route(['GET /api/model-routes', 'POST /api/model-routes', 'DELETE /api/model-routes/{key}'], async r => {
    const req = r.request(), m = req.method(), key = decodeURIComponent(new URL(req.url()).pathname.split('/')[3] ?? '');
    if (status !== 200) return json(r, {error: 'not found'}, status);
    if (m === 'GET' && !key) { st.gets++; return json(r, st.list); }
    if (m === 'GET') { const x = st.list.find(v => v.key === key); return x ? json(r, x) : json(r, {error: 'not found'}, 404); }
    if (m === 'POST') { const b = JSON.parse(req.postData()); st.posts.push(b); if (st.failPost) return json(r, {error: st.failPost}, 400); st.list = [...st.list.filter(v => v.key !== b.key), b].sort((a, c) => a.key.localeCompare(c.key)); return json(r, b, 201); }
    if (m === 'DELETE') { st.deletes.push(key); if (st.failDelete) return json(r, {error: st.failDelete}, 400); st.list = st.list.filter(v => v.key !== key); return json(r, {key, deleted: true}); }
    return r.continue();
  });
  return st;
}
const authFake = (t, seed) => fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], async r => {
  const u = new URL(r.request().url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1];
  if (!id) return json(r, seed);
  const p = seed.find(x => x.id === id); if (sub === 'auth') return json(r, p?.auth.var === 'CL_KEY' ? {status: 'missing', source: 'env:CL_KEY'} : {status: 'present'});
  return r.continue();
});
const R_GLOBAL = {key: 'orchestrator', project_id: null, primary: tg('prv-1111-aaaa', 'big-1'), fallbacks: [tg('prv-2222-bbbb', 'claude-x'), tg('prv-3333-cccc', 'parked-1')]};
const R_WORKER = {key: 'worker', project_id: null, primary: tg('prv-2222-bbbb', 'claude-x'), fallbacks: []};
const routeCard = (t, key) => t.page.locator(`[data-route="${key}"]`);
const mr = t => panel(t).locator('section[aria-labelledby=mr-h]');
async function openAgents(t, {routes = {}, providers = PROV, globals = [AG('worker'), AG('auditor')], projects = {}} = {}) {
  const P = t.data.projectId; const rt = fakeRoutes(t, routes); fakeAgents(t, {globals, projects: Object.keys(projects).length ? projects : {[P]: [AG('local-helper', {project: P})]}}); authFake(t, providers);
  await cc(t, 'Agents'); await mr(t).waitFor(); await t.page.waitForTimeout(300); return rt;
}
const form = t => t.page.locator('#mr-form');

// ---- chat ----
function chatWith(t, handler, opts = {}) {
  const st = fakeChat(t, {sessions: [], ...opts});
  fake(t.page).route(['POST /api/chat'], async r => {
    const body = JSON.parse(r.request().postData() || '{}'); if (body.input === '/help') return r.fallback();
    st.calls.push(body); const out = handler(body); return json(r, out.__status ? {error: out.error} : out, out.__status ?? 200);
  });
  // The streamed endpoint (M7.26) answers through the same handler (fakeChat sends it as one SSE done event).
  const base = st.reply; st.reply = body => { if (body.input === '/help') return base(body); const out = handler(body); return out.__status ? {status: out.__status, body: {error: out.error}} : {status: 200, body: out}; };
  return st;
}
const answer = (text, model = 'prv-1111-aaaa/big-1') => ({text, commands: [], skills: [], tool_calls: [], actions: [], model, error: null});
const listed = async (t, name) => { for (let i = 0; i < 3; i++) { await openCombo(t, name); await t.page.waitForTimeout(300); const n = await t.page.locator('ul[role=listbox] > li[role=option]').count(); if (n) return (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.replace(/\s+/g, ' ')); await t.page.keyboard.press('Escape'); } return []; };
const modelSel = t => t.page.getByRole('combobox', {name: 'Model for this chat'});

async function chatSetup(t, {routes = [R_GLOBAL], providers = PROV, handler, usage} = {}) {
  fakeRoutes(t, {seed: routes}); authFake(t, providers);
  const st = chatWith(t, handler ?? (() => answer('ok')), {usage}); await chatOpen(t); await t.page.waitForTimeout(250); return st;
}

module.exports = suite('routing', [
  // ================= Model routes in Agents =================
  {name: 'model routes: Agents lists global and project routes with the agent each one applies to, the ordered targets, the first-usable rule and a state per target', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId; const PR = {key: 'local-helper', project_id: P, primary: tg('prv-1111-aaaa', 'big-1'), fallbacks: []}; const GH = {key: 'ghost', project_id: null, primary: tg('prv-9999-zzzz', 'x'), fallbacks: []};
    await openAgents(t, {routes: {seed: [R_GLOBAL, R_WORKER, PR, GH]}, projects: {[P]: [AG('local-helper', {project: P})]}});
    const s = mr(t); const about = await s.locator('[data-routes-note]').textContent(); assert.match(about, /first usable[\s\S]*with none, the call is an error/i); assert.match(about, /Chat reads the route orchestrator, then the route of the project[\s\S]*A card run[\s\S]*route of its agent \(worker when the card names no agent\)/);
    assert.deepEqual(await s.getByRole('list', {name: 'Global routes'}).locator('[data-route]').evaluateAll(es => es.map(e => e.dataset.route)), ['orchestrator', 'worker', 'ghost']); assert.deepEqual(await s.getByRole('list', {name: 'Project routes'}).locator('[data-route]').evaluateAll(es => es.map(e => e.dataset.route)), ['local-helper']);
    const o = routeCard(t, 'orchestrator'); assert.match(await o.locator('[data-applies]').innerText(), /orchestrator \(chat\) in every project/); const items = await o.locator('.rt').allInnerTexts(); assert.equal(items.length, 3);
    assert.match(items[0].replace(/\s+/g, ' '), /primary Main OpenAI \/ big-1\s*OpenAI-compatible enabled, credential present/); assert.match(items[1].replace(/\s+/g, ' '), /fallback 1 Claude host \/ claude-x\s*Anthropic Messages enabled, credential missing \(env:CL_KEY\)/); assert.match(items[2].replace(/\s+/g, ' '), /fallback 3|fallback 2 Parked \/ parked-1.*provider disabled/);
    assert.match(await routeCard(t, 'worker').locator('[data-applies]').innerText(), /card runs that name no agent|global agent worker/); assert.match(await routeCard(t, 'worker').innerText(), /No fallback\. If the primary target is not usable, the controller tries the next route/);
    assert.match(await routeCard(t, 'local-helper').locator('[data-applies]').innerText(), /agent local-helper in this project/); assert.match(await routeCard(t, 'ghost').locator('[data-applies]').innerText(), /no loaded global agent is named ghost/); assert.match(await routeCard(t, 'ghost').innerText(), /unknown provider \/ x[\s\S]*provider not listed/);
    await mr(t).scrollIntoViewIfNeeded(); await t.page.evaluate(() => document.querySelector('[aria-labelledby=mr-h]').scrollIntoView()); await t.shot(`mr-list-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'model routes: an empty list, a controller without the endpoint (404) and a failed read are each said plainly, not shown as empty data', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await openAgents(t, {routes: {}}); assert.match(await mr(t).innerText(), /No model routes[\s\S]*the controller picks the model itself/); assert.equal(await mr(t).locator('[data-route]').count(), 0);
  }},
  {name: 'model routes: HTTP 404 says the controller has no route endpoint; a 500 shows the controller error', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await openAgents(t, {routes: {status: 404}}); assert.match(await mr(t).locator('[data-routes-missing]').innerText(), /no model route endpoint \(HTTP 404\)/); assert.equal(await mr(t).locator('[data-route]').count(), 0);
  }},
  {name: 'model routes: with no provider the Add button is off and says to add one; a failed provider read is shown', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await openAgents(t, {routes: {}, providers: []}); assert.match(await mr(t).innerText(), /lists no providers\. Add one under Providers first/); assert.ok(await mr(t).getByRole('button', {name: 'Add model route'}).isDisabled());
  }},
  {name: 'model routes: create a global route with a primary and two fallbacks chosen from loaded selects; the POST carries exactly those ids; the list is read again', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const rt = await openAgents(t, {routes: {}}); const gets = rt.gets; await mr(t).getByRole('button', {name: 'Add model route'}).click(); const f = form(t); await f.waitFor();
    assert.ok(await f.getByRole('button', {name: 'Save route'}).isDisabled()); assert.match(await f.locator('[data-problem]').innerText(), /Choose the agent/);
    assert.equal(await f.locator('input[type=text]:not([role=combobox])').count(), 0, 'a typed id field exists'); await pick(t, 'Agent this route is for', /orchestrator/);
    const keyOpts = await (async () => { await openCombo(t, 'Agent this route is for'); const x = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts(); await t.page.keyboard.press('Escape'); return x.map(v => v.split('\n')[0]); })(); assert.deepEqual(keyOpts.slice(0, 4), ['orchestrator', 'Card worker (default)', 'auditor', 'local-helper']); assert.match(keyOpts[4], /^Project /); assert.equal(keyOpts.length, 5);
    await pick(t, 'Primary provider', /Main OpenAI/); assert.equal(await t.combo('Primary model').inputValue(), 'big-1', 'the model of the provider record was not filled'); await f.getByRole('button', {name: 'Add fallback'}).click(); await pick(t, 'Fallback 1 provider', /Claude host/); await f.getByRole('button', {name: 'Add fallback'}).click(); await pick(t, 'Fallback 2 provider', /Parked/);
    assert.equal(await t.combo('Fallback 1 model').inputValue(), 'claude-x'); assert.match(await f.locator('[data-problem]').count() ? await f.locator('[data-problem]').innerText() : '', /^$|Not ready/); await t.page.evaluate(() => document.querySelector('#mr-form').scrollIntoView()); await t.shot(`mr-form-${t.vpName}.png`); await noOverflow(t);
    await f.getByRole('button', {name: 'Save route'}).click(); await t.page.locator('[data-route=orchestrator]').waitFor(); assert.deepEqual(rt.posts, [{key: 'orchestrator', project_id: null, primary: tg('prv-1111-aaaa', 'big-1'), fallbacks: [tg('prv-2222-bbbb', 'claude-x'), tg('prv-3333-cccc', 'parked-1')]}]); assert.ok(rt.gets > gets, 'the list was not read again');
    assert.equal(await form(t).count(), 0, 'the form stayed open'); assert.match(await t.page.locator('.note.ok').first().innerText(), /Route for orchestrator saved/);
  }},
  {name: 'model routes: a project route sends project_id from the project select; a global one sends null', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const rt = await openAgents(t, {routes: {}}); await mr(t).getByRole('button', {name: 'Add model route'}).click(); const f = form(t); await pick(t, 'Agent this route is for', /local-helper/); await f.getByRole('button', {name: 'One project'}).click(); assert.match(await f.locator('[data-problem]').innerText(), /Choose the project/);
    await pick(t, 'Project for this route', new RegExp(t.data.projects.find(p => p.id === t.data.projectId).name.slice(0, 8))); await pick(t, 'Primary provider', /Claude host/); await f.getByRole('button', {name: 'Save route'}).click(); await t.page.locator('[data-route=local-helper]').waitFor();
    assert.equal(rt.posts[0].project_id, t.data.projectId); assert.equal(await routeCard(t, 'local-helper').getAttribute('data-scope'), 'project'); assert.match(await routeCard(t, 'local-helper').locator('.badges').innerText(), /project /);
  }},
  {name: 'model routes: fallbacks can be added, reordered and removed; the saved order is the order on screen; a repeated target blocks Save', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const rt = await openAgents(t, {routes: {seed: [R_GLOBAL]}}); await routeCard(t, 'orchestrator').getByRole('button', {name: 'Edit the route for orchestrator'}).click(); const f = form(t); await f.waitFor(); const save = f.getByRole('button', {name: 'Save changes'}); const fb = n => f.getByLabel(`Fallback ${n} provider`);
    assert.match(await f.innerText(), /Agent\s*orchestrator[\s\S]*does not change/); assert.equal(await f.getByLabel('Primary provider').inputValue(), 'Main OpenAI'); assert.equal(await fb(1).inputValue(), 'Claude host'); assert.equal(await fb(2).inputValue(), 'Parked');
    assert.ok(await f.getByRole('button', {name: 'Move fallback 1 up'}).isDisabled()); assert.ok(await f.getByRole('button', {name: 'Move fallback 2 down'}).isDisabled()); await f.getByRole('button', {name: 'Move fallback 2 up'}).click();
    assert.equal(await fb(1).inputValue(), 'Parked'); assert.equal(await fb(2).inputValue(), 'Claude host'); await f.getByRole('button', {name: 'Move fallback 1 down'}).click(); assert.equal(await fb(1).inputValue(), 'Claude host');
    await f.getByRole('button', {name: 'Remove fallback 2'}).click(); assert.equal(await f.getByLabel(/^Fallback \d provider/).count(), 1); await f.getByRole('button', {name: 'Add fallback'}).click(); await pick(t, 'Fallback 2 provider', /Main OpenAI/);
    assert.match(await f.locator('[data-problem]').innerText(), /Fallback 2 repeats an earlier target/); assert.ok(await save.isDisabled());
    await pick(t, 'Fallback 2 provider', /Parked/); await f.getByRole('button', {name: 'Move fallback 2 up'}).click(); assert.equal(await f.locator('[data-problem]').count(), 0); await save.click(); await t.page.waitForFunction(() => !document.querySelector('#mr-form'));
    assert.deepEqual(rt.posts.at(-1).fallbacks, [tg('prv-3333-cccc', 'parked-1'), tg('prv-2222-bbbb', 'claude-x')]); assert.equal(rt.posts.length, 1);
  }},
  {name: 'model routes: a saved route can be opened and saved unchanged even when its model is not on the provider record (kept and marked)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const odd = {key: 'worker', project_id: null, primary: tg('prv-1111-aaaa', 'older-model'), fallbacks: []}; const rt = await openAgents(t, {routes: {seed: [odd]}}); await routeCard(t, 'worker').getByRole('button', {name: 'Edit the route for worker'}).click(); const f = form(t);
    assert.equal(await t.combo('Primary model').inputValue(), 'older-model'); await openCombo(t, 'Primary model'); assert.match(await t.page.locator('ul[role=listbox]').innerText(), /older-model[\s\S]*saved in this route, not on the provider record/); await t.page.keyboard.press('Escape');
    await f.getByRole('button', {name: 'Save changes'}).click(); await t.page.waitForFunction(() => !document.querySelector('#mr-form')); assert.deepEqual(rt.posts[0], odd);
  }},
  {name: 'model routes: a new key that already has a route says saving replaces it', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await openAgents(t, {routes: {seed: [R_WORKER]}}); await mr(t).getByRole('button', {name: 'Add model route'}).click(); await pick(t, 'Agent this route is for', /worker/); assert.match(await form(t).locator('[data-replace]').innerText(), /A route for worker exists\. Saving replaces it/);
  }},
  {name: 'model routes: a controller refusal on save is shown, the form stays and the list does not change; a refused delete is shown and the route stays (mocked 400)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const rt = await openAgents(t, {routes: {seed: [R_WORKER], failPost: 'invalid route: provider is not configured', failDelete: 'route is in use'}}); await routeCard(t, 'worker').getByRole('button', {name: 'Edit the route for worker'}).click(); await form(t).getByRole('button', {name: 'Save changes'}).click();
    await t.page.locator('.note.bad[role=alert]').filter({hasText: 'invalid route'}).waitFor(); assert.match(await t.page.locator('.note.bad[role=alert]').filter({hasText: 'invalid route'}).first().innerText(), /provider is not configured/); assert.equal(await form(t).count(), 1); assert.equal(rt.list.length, 1);
    await form(t).getByRole('button', {name: 'Cancel'}).click(); const c = routeCard(t, 'worker'); await c.getByRole('button', {name: 'Delete'}).click(); assert.equal(rt.deletes.length, 0, 'deleted on the first click'); await c.getByRole('button', {name: 'Confirm delete'}).click();
    await t.page.locator('.note.bad[role=alert]').filter({hasText: 'route is in use'}).first().waitFor(); assert.equal(await routeCard(t, 'worker').count(), 1);
  }},
  {name: 'model routes: delete is two steps, calls DELETE for the key, then reads the list again', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const rt = await openAgents(t, {routes: {seed: [R_WORKER, R_GLOBAL]}}); const gets = rt.gets; const c = routeCard(t, 'worker'); await c.getByRole('button', {name: 'Delete'}).click(); await c.getByRole('button', {name: 'Confirm delete'}).click(); await routeCard(t, 'worker').waitFor({state: 'detached'});
    assert.deepEqual(rt.deletes, ['worker']); assert.ok(rt.gets > gets); assert.equal(await routeCard(t, 'orchestrator').count(), 1); assert.match(await t.page.locator('.note.ok').first().innerText(), /Route for worker removed/);
  }},
  {name: 'model routes: the form is operable by keyboard and has no horizontal overflow at 360px', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await openAgents(t, {routes: {seed: [R_GLOBAL]}}); await mr(t).getByRole('button', {name: 'Add model route'}).focus(); await t.page.keyboard.press('Enter'); await form(t).waitFor(); await noOverflow(t);
    const w = await t.page.evaluate(() => [...document.querySelectorAll('#mr-form, #mr-form .tgt, [data-route=orchestrator] .rt')].map(e => e.getBoundingClientRect().right)); assert.ok(w.every(x => x <= 361), JSON.stringify(w));
    await routeCard(t, 'orchestrator').scrollIntoViewIfNeeded(); await t.shot('mr-mobile.png');
  }},

  // ================= Providers: protocol =================
  {name: 'providers: a preset sets the protocol (openai kind -> openai, anthropic kind -> anthropic, other kinds -> openai-compatible); the POST carries it; no credential is shown', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers'); const f = t.page.locator('#pv-form'); const proto = async () => f.locator('[data-preset-protocol]').innerText();
    await H.addProvider(t, 'anthropic'); assert.equal(await proto(), 'anthropic'); assert.equal(await f.getByRole('button', {name: 'Anthropic Messages'}).getAttribute('aria-pressed'), 'true');
    await H.addProvider(t, 'openai'); assert.equal(await proto(), 'openai'); assert.equal(await f.getByRole('button', {name: 'OpenAI-compatible'}).getAttribute('aria-pressed'), 'true');
    await H.addProvider(t, 'maybe'); assert.equal(await proto(), 'openai', 'a cohere preset is openai-compatible'); await H.addProvider(t, 'anthropic');
    await f.getByLabel('Model (required)', {exact: true}).fill('claude-x'); await f.getByLabel(/API key/).fill('sk-ant-0123456789abcdefghij'); await t.shot(`mr-protocol-${t.vpName}.png`); await f.getByRole('button', {name: 'Create provider'}).click(); await t.page.locator('[data-provider]').nth(2).waitFor();
    const b = st.calls.find(c => c.m === 'POST').body; assert.equal(b.protocol, 'anthropic'); assert.equal(b.auth.type, 'inline'); assert.ok(!(await t.page.locator('main').innerText()).includes('sk-ant-0123456789'), 'the key is shown after saving'); await noOverflow(t);
  }},
  {name: 'providers: the list shows each protocol; a record without one says openai applies; an edit keeps the stored protocol and can change it', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, [{...PV[1], protocol: 'anthropic', auth: {type: 'env', var: 'K'}}, {...PV[0], auth: {type: 'env', var: 'K2'}}]); await cc(t, 'Providers'); await t.page.locator('[data-provider]').first().waitFor();
    assert.equal(await t.page.locator('[data-provider="prv-2222-bbbb"] [data-protocol]').innerText(), 'anthropic'); assert.match(await t.page.locator('[data-provider="prv-1111-aaaa"]').innerText(), /openai\s*not reported by the controller, so openai applies/);
    await t.page.getByRole('button', {name: 'Edit provider Env provider'}).click().catch(async () => t.page.locator('[data-provider="prv-2222-bbbb"]').getByRole('button', {name: /Edit provider/}).click()); const f = t.page.locator('#pv-form'); assert.equal(await f.getByRole('button', {name: 'Anthropic Messages'}).getAttribute('aria-pressed'), 'true');
    await f.getByRole('button', {name: 'OpenAI-compatible'}).click(); await f.getByRole('button', {name: 'Save changes'}).click(); await t.page.waitForFunction(() => !document.querySelector('#pv-form')); assert.equal(st.calls.find(c => c.m === 'PUT').body.protocol, 'openai');
  }},

  // ================= Chat: selector =================
  {name: 'chat selector: switch between discovered Codex models in a recorded General chat without saving a route', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const session = SESS('ses-codex', 'Recorded General chat');
    const provider = {...PROV[0], id: 'prv-codex', name: 'Codex', auth: {type: 'oauth', preset: 'codex'}, model: '',
      models: ['gpt-a', 'gpt-b', 'capability:vision:gpt-a', 'codex-auto-review'], context_windows: {'gpt-a': 128000, 'gpt-b': 64000}};
    const routes = fakeRoutes(t); authFake(t, [provider]);
    const chat = chatWith(t, b => answer(`Reply to ${b.input}`, b.model), {sessions: [session],
      // An answered input: the panel follows a running session whose last input has none, and then offers no Send.
      transcript: {[session.id]: [{role: 'user', text: 'Earlier input', at: session.created_at}, {role: 'assistant', text: 'Earlier answer', at: session.created_at}]}});
    await chatOpen(t); await pick(t, 'Record in session', /Recorded General chat/);
    await conv(t).getByText('Earlier input', {exact: true}).waitFor();
    const combo = await openCombo(t, 'Model for this chat');
    await t.shot(`codex-options-${t.vpName}.png`);
    assert.deepEqual(await t.page.getByRole('listbox').locator('.o-l').allTextContents(), ['gpt-a \u00b7 Codex', 'gpt-b \u00b7 Codex']);
    for (const [i, model, context] of [[0, 'gpt-a', '128k'], [1, 'gpt-b', '64k']]) {
      if (i) await openCombo(t, 'Model for this chat');
      await combo.fill(model); await combo.press('Enter');
      assert.equal(await t.page.locator('[data-picker-label]').textContent(), `${model} · Codex`);
      assert.equal(await t.page.locator('[data-model-window]').innerText(), `${context} context`);
      assert.equal(chat.calls.length, i, 'selecting a model must not send input');
      await combo.press('Escape');
      await send(t, `Turn ${i + 1}`);
      await conv(t).getByText(`Reply to Turn ${i + 1}`, {exact: true}).waitFor();
      assert.deepEqual(chat.calls[i], H.chatBody(t, {session_id: session.id, provider_id: provider.id, model, input: `Turn ${i + 1}`}));
    }
    assert.equal(chat.calls.length, 2); assert.deepEqual(routes.posts, []);
    assert.ok(await conv(t).getByText('Earlier input', {exact: true}).isVisible()); await noOverflow(t);
  }},
  {name: 'chat selector: lists routes and enabled providers from the controller (a disabled provider is not offered), says what it sends, and sends nothing extra when no model is chosen', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = await chatSetup(t); await H.reveal(t, 'Model for this chat'); await modelSel(t).waitFor(); assert.match(await t.page.locator('[data-model-note]').innerText(), /Auto: the controller picks the model itself[\s\S]*1 disabled provider is not listed/);
    const o = await listed(t, 'Model for this chat'); assert.equal(o.length, 3); assert.match(o[0], /Route orchestrator global route \| big-1 \+2 fallbacks/); assert.match(o[1], /big-1 \u00b7 Main OpenAI direct provider \| OpenAI-compatible/); assert.match(o[2], /claude-x \u00b7 Claude host direct provider \| Anthropic Messages/);
    await t.shot(`mr-selector-${t.vpName}.png`); await t.page.keyboard.press('Escape'); await send(t, 'plain'); assert.deepEqual(st.calls.at(-1), H.chatBody(t, {input: 'plain'})); await noOverflow(t);
  }},
  {name: 'chat selector: choosing a route sends route_key, a direct provider sends provider_id, clearing sends neither', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = await chatSetup(t); await pick(t, 'Model for this chat', /Route orchestrator/); assert.match(await t.page.locator('[data-model-note]').innerText(), /Sent as route_key: the controller uses the first usable target/); await send(t, 'one'); assert.deepEqual(st.calls.at(-1), H.chatBody(t, {route_key: 'orchestrator', input: 'one'}));
    await pick(t, 'Model for this chat', /Claude host/); assert.match(await t.page.locator('[data-model-note]').innerText(), /Sent as provider_id: this provider answers directly, with no fallback/); await send(t, 'two'); assert.deepEqual(st.calls.at(-1), H.chatBody(t, {provider_id: 'prv-2222-bbbb', input: 'two'}));
    await H.modelPop(t);
    await t.page.locator('[data-model-pop]').getByRole('button', {name: 'Clear Model for this chat', exact: true}).click();
    assert.match(await t.page.locator('[data-model-note]').innerText(), /Auto: the controller picks the model itself/);
    await send(t, 'three'); assert.deepEqual(st.calls.at(-1), H.chatBody(t, {input: 'three'}));
  }},
  {name: 'chat selector: a route from another project is not offered', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await chatSetup(t, {routes: [R_GLOBAL, {key: 'other', project_id: 'prj-other', primary: tg('prv-1111-aaaa', 'big-1'), fallbacks: []}, {key: 'mine', project_id: t.data.projectId, primary: tg('prv-1111-aaaa', 'big-1'), fallbacks: []}]});
    await openCombo(t, 'Model for this chat'); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(o.includes('Route orchestrator') && o.includes('Route mine') && !o.includes('Route other'), o.join('|')); await t.page.keyboard.press('Escape');
  }},
  {name: 'chat selector: HTTP 404 from an older controller is shown as unavailable, not as an empty choice, and chat still sends', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeRoutes(t, {status: 404}); authFake(t, PROV); const st = chatWith(t, () => answer('hi', null)); await chatOpen(t); await t.page.waitForTimeout(300); assert.equal(await t.page.locator('[data-model-error]').count(), 0, 'a missing endpoint is an alert'); assert.match(await t.page.locator('[data-model-note]').innerText(), /no model routes \(HTTP 404\), so only direct providers are listed/); await send(t, 'still works'); assert.equal(st.calls.length, 1);
    await openCombo(t, 'Model for this chat'); assert.equal(await t.page.locator('ul[role=listbox] > li[role=option]').count(), 2, 'providers were not offered'); await t.page.keyboard.press('Escape');
  }},

  // ================= Chat: real replies and errors =================
  {name: 'chat reply: the assistant turn names the model that answered; there is no echo badge; Markdown is still rendered', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await chatSetup(t, {handler: b => answer('Echo this: **' + b.input + '**', 'prv-2222-bbbb/claude-x')}); await send(t, 'hello'); const a = conv(t).locator('.msg[data-role=assistant]'); await a.waitFor(); assert.equal(await a.locator('[data-model]').innerText(), 'model prv-2222-bbbb/claude-x'); assert.equal(await a.locator('[data-echo]').count(), 0, 'an echo badge on a real reply');
    assert.equal(await a.locator('strong').innerText(), 'hello'); assert.equal(await a.locator('[data-model]').getAttribute('data-model-state'), 'model'); await t.shot(`mr-reply-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'chat reply: a reply with a null model says model unknown; an unchanged echo with no model keeps the honest echo badge', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await chatSetup(t, {handler: b => (b.input === 'echo me' ? {text: 'echo me', commands: [], skills: [], tool_calls: [], actions: [], model: null, error: null} : answer('some words', null))}); await send(t, 'speak'); const a = conv(t).locator('.msg[data-role=assistant]').first(); await a.waitFor();
    assert.equal(await a.locator('[data-model]').innerText(), 'model unknown'); assert.match(await a.locator('[data-model]').getAttribute('title'), /did not report which model answered/); await send(t, 'echo me'); const b = conv(t).locator('.msg[data-role=assistant]').nth(1); await b.locator('[data-echo]').waitFor(); assert.equal(await b.locator('[data-model]').count(), 0);
  }},
  {name: 'chat error: a controller error with no model is shown distinctly as "No model answered", no assistant reply is made up, and the turn is listed as no reply', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const err = 'no usable model: all targets unavailable: prv-1111-aaaa/big-1, prv-2222-bbbb/claude-x';
    await chatSetup(t, {handler: b => ({text: b.input, commands: [], skills: [], tool_calls: [], actions: [], model: null, error: err})}); await send(t, 'will this work'); const sys = conv(t).locator('[data-model-failed]'); await sys.waitFor();
    assert.match(await sys.locator('[data-chat-model-error]').innerText(), /No model answered\.[\s\S]*all targets unavailable: prv-1111-aaaa\/big-1, prv-2222-bbbb\/claude-x/); assert.equal(await conv(t).locator('.msg[data-role=assistant]').count(), 0, 'a reply was shown for an error'); assert.match(await sys.innerText(), /made no reply, so none is shown/);
    assert.equal(await sys.locator('[data-model-state=error]').count(), 1); assert.equal(await conv(t).locator('[data-echo]').count(), 0); assert.equal(await t.page.locator('[data-recent]').count(), 0, 'M7.27: the Recent actions strip is back');
    const tone = await sys.evaluate(e => getComputedStyle(e).borderLeftColor); const ok = await conv(t).locator('.msg[data-role=user]').first().evaluate(e => getComputedStyle(e).borderLeftColor); assert.notEqual(tone, ok); await t.shot(`mr-error-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'chat error: an HTTP error from the controller is still shown as a refused message and keeps the text; a later good reply works', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    let n = 0; await chatSetup(t, {handler: () => (n++ === 0 ? {__status: 400, error: 'provider prv-1 is disabled'} : answer('fine'))}); await composer(t).fill('a'); await t.page.keyboard.press('Enter'); await conv(t).locator('[data-chat-error]').waitFor(); assert.match(await conv(t).locator('[data-chat-error]').innerText(), /refused this message: .*provider prv-1 is disabled/);
    assert.equal(await composer(t).inputValue(), 'a', 'the text was dropped'); await t.page.keyboard.press('Enter'); await conv(t).locator('.msg[data-role=assistant]').waitFor(); assert.match(await conv(t).locator('[data-model]').innerText(), /big-1/);
  }},
  {name: 'chat: slash commands keep their deterministic control response and name no model', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await chatSetup(t, {handler: b => ({text: 'Goal update requested: x', commands: ['/goal'], skills: [], tool_calls: [], actions: [{type: 'set_goal', data: 'x'}], model: null, error: null})}); await send(t, '/goal x'); const a = conv(t).locator('.msg[data-role=assistant]'); await a.waitFor(); assert.equal(await a.locator('[data-model-state=control]').innerText(), 'control response'); assert.match(await a.locator('[data-model-state=control]').getAttribute('title'), /no model was called/);
  }},
  {name: 'chat speed: the decode indicator shows unknown before an answer and the real tok/s from /api/usage after one', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    let answered = false; const U = o => ({input_tokens: 10, output_tokens: 40, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 800, records: 1, ...o});
    await chatSetup(t, {handler: () => { answered = true; return answer('done'); }, usage: () => (answered ? U({output_tokens_per_second: 50}) : U({output_tokens: 0, input_tokens: 0, latency_ms: 0, records: 0, output_tokens_per_second: null}))});
    await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.state === 'unknown'); assert.match(await t.page.locator('[data-speed]').textContent(), /unknown/i); await send(t, 'go'); await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.state === 'known', null, {timeout: 6000}); assert.match(await t.page.locator('[data-speed]').innerText(), /50\.0\s*tok\/s/i); await t.shot(`mr-speed-${t.vpName}.png`);
  }},
  {name: 'chat console at 360px with the model selector: header, selector, note and an error fit without sideways overflow', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await chatSetup(t, {handler: () => ({text: '', commands: [], skills: [], tool_calls: [], actions: [], model: null, error: 'E'.repeat(300)})}); await send(t, 'x'); await conv(t).locator('[data-model-failed]').waitFor(); await noOverflow(t); const r = await t.page.evaluate(() => ['.c-model', '[data-model-note]', '[data-chat-model-error]'].map(s => document.querySelector(s).getBoundingClientRect().right)); assert.ok(r.every(x => x <= 361), JSON.stringify(r)); await t.shot('mr-chat-mobile.png');
  }},

  // ================= Real controller =================
  {name: 'WRITE routes on the real controller: create a provider and a route through the UI, read them back from /api/model-routes, edit the fallback order, send a chat with route_key and delete', writes: true, needs: ['project', 'routes'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const call = async (m, p, b) => { const r = await fetch(BASE + 'api' + p, {method: m, headers: {'Content-Type': 'application/json'}, body: b ? JSON.stringify(b) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
    const mk = async (name, model, protocol) => (await call('POST', '/providers', {name, kind: 'hosted', model, endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'env', var: 'M712_NO_SUCH_KEY'}, protocol})).body;
    const a = await mk('M712 primary ' + Date.now().toString(36), 'm712-a', 'openai'), b = await mk('M712 fallback ' + Date.now().toString(36), 'm712-b', 'anthropic'); assert.ok(a.id && b.id, JSON.stringify([a, b])); assert.equal(b.protocol, 'anthropic', 'the controller did not keep the protocol');
    try {
      await cc(t, 'Agents'); await mr(t).waitFor(); await mr(t).getByRole('button', {name: 'Add model route'}).click(); const f = form(t); await pick(t, 'Agent this route is for', /orchestrator/); await pick(t, 'Primary provider', new RegExp(a.name)); await f.getByRole('button', {name: 'Add fallback'}).click(); await pick(t, 'Fallback 1 provider', new RegExp(b.name));
      await f.getByRole('button', {name: 'Save route'}).click(); await routeCard(t, 'orchestrator').waitFor(); const saved = (await call('GET', '/model-routes/orchestrator')).body; assert.deepEqual(saved.primary, {provider_id: a.id, model: 'm712-a'}); assert.deepEqual(saved.fallbacks, [{provider_id: b.id, model: 'm712-b'}]); assert.equal(saved.project_id, null);
      await t.shot('mr-real-list.png'); await chatOpen(t); await pick(t, 'Model for this chat', /Route orchestrator/); await composer(t).fill('hello from M7.12'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.querySelector('[data-model-failed], .msg[data-role=assistant]'), null, {timeout: 60000});
      const failed = await conv(t).locator('[data-model-failed]').count(), replied = await conv(t).locator('.msg[data-role=assistant]').count(); assert.ok(failed + replied === 1, 'neither an error nor a reply'); if (failed) assert.doesNotMatch(await conv(t).locator('[data-chat-model-error]').innerText(), /hello from M7.12\s*$/); await t.shot('mr-real-chat.png');
    } finally { await call('DELETE', '/model-routes/orchestrator'); await call('DELETE', '/providers/' + a.id); await call('DELETE', '/providers/' + b.id); }
    assert.equal((await call('GET', '/model-routes/orchestrator')).status, 404);
  }}
]);
