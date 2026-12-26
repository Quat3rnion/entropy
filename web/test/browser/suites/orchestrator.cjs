// M7.9: provider presets and inline keys, tool permissions with approvals, the Chat view, and agent scopes (global, project, override, orchestrator).
// Reads of the controller are MOCKED with small stateful fakes (page.route), so the read-only pass writes nothing and the suite also runs on a controller
// without the M7.9 endpoints. Tests named WRITE use the real endpoints on a SCRATCH controller built from 991fd79 or later (ALLOW_WRITES=1).
const {suite, assert, Skip, BASE, getJson, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'orchestrator');
const {json, explanation} = require('./_shared.cjs');

const call = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let j; try { j = JSON.parse(text); } catch { j = text; }
  return {status: r.status, body: j};
};
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(250); };
const panel = t => t.page.locator('#cc-panel');
const at = new Date().toISOString();
const uniq = p => `${p} ${Date.now().toString(36)}${Math.random().toString(36).slice(2, 5)}`;
// A combo near the bottom of the page is scrolled into view first and given a moment, because a scroll event that arrives after the list opened closes it by design.
// M7.27: the chat's session and model selects sit in compact popover panels (ChatPop). Open the panel that holds a hidden combo first.
const reveal = async (t, name) => {
  const c = t.combo(name); if (await c.isVisible().catch(() => false)) return c;
  const id = await t.page.evaluate(n => { for (const l of document.querySelectorAll('[data-chat-pop] label')) if (l.textContent.trim() === n) return l.closest('[data-chat-pop]').id; return ''; }, name);
  if (id) { await t.page.locator(`[aria-controls="${id}"]`).click(); await c.waitFor(); }
  return c;
};
// The session popover holds Start recorded session (M7.27).
const sessionPop = async t => { if (await t.page.locator('[data-session-pop]').isHidden()) await t.page.getByRole('button', {name: /^Session: /}).click(); await t.page.locator('[data-session-pop]').waitFor(); };
const modelPop = async t => { if (await t.page.locator('[data-model-pop]').isHidden()) await t.page.getByRole('button', {name: /^Model: /}).click(); await t.page.locator('[data-model-pop]').waitFor(); };
const startRecorded = async t => {
  await sessionPop(t);
  const session = t.combo('Record in session');
  if (await session.getAttribute('aria-expanded') === 'true') await session.press('Escape');
  const [response] = await Promise.all([
    t.page.waitForResponse(r => r.url() === `${BASE}api/sessions` && r.request().method() === 'POST'),
    t.page.getByRole('button', {name: 'Start recorded session'}).click()
  ]);
  assert.ok(response.ok(), `create session: HTTP ${response.status()}`);
  return response.json();
};
const openCombo = async (t, name) => { const c = await reveal(t, name); await c.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(200); await c.click(); await t.page.locator('ul[role=listbox]').waitFor(); await t.page.waitForTimeout(100); return c; };
// M7.40: Add provider opens a picker over the preset catalog; an entry (or 'custom') opens its setup.
const addProvider = async (t, id) => {
  const picker = t.page.locator('[data-provider-picker]');
  if (!(await picker.isVisible().catch(() => false))) {
    const change = t.page.locator('[data-change-preset]');
    if (await change.isVisible().catch(() => false)) await change.click(); else await t.page.getByRole('button', {name: 'Add provider', exact: true}).click();
  }
  await picker.locator(`[data-preset-pick="${id}"]`).click(); await t.page.locator('#pv-form, #provider-sign-in').first().waitFor();
};
const pick = async (t, combo, text) => { await openCombo(t, combo); await t.page.locator('ul[role=listbox]').getByRole('option', {name: text}).first().click(); await t.page.waitForTimeout(250); };

// ================= fakes =================
const PRESETS = [
  {id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true},
  {id: 'anthropic', name: 'Anthropic', kind: 'anthropic', base_url: 'https://api.anthropic.com', auth: {api_key: {header: 'x-api-key'}}, verified: true},
  {id: 'azure', name: 'Azure OpenAI', kind: 'openai', base_url: 'https://<resource>.openai.azure.com/openai/v1', auth: {api_key: {header: 'api-key'}}, verified: true},
  {id: 'local', name: 'Local server (custom URL)', kind: 'openai', base_url: '', auth: 'local', verified: true},
  {id: 'maybe', name: 'Maybe Cloud', kind: 'cohere', base_url: 'https://maybe.example/v1', auth: {api_key: {header: 'bearer'}}, verified: false},
  {id: 'gemini-cli', name: 'Gemini CLI', kind: 'gemini', base_url: 'https://cloudcode-pa.googleapis.com', auth: {oauth_pkce: {authorize: 'https://accounts.google.com/o/oauth2/v2/auth', token: 'https://oauth2.googleapis.com/token', scope: 'cloud-platform'}}, verified: false},
  {id: 'codex', name: 'Codex', kind: 'openai', base_url: 'https://chatgpt.com/backend-api', auth: {oauth_device: {authorize: 'https://auth.example/a', device: 'https://auth.example/d', token: 'https://auth.example/t', scope: 'openid'}}, verified: true}
];
const BLOB = {algorithm: 'AES-256-GCM', nonce: 'nonce-aaaa1111', ciphertext: 'ciphertext-blob-9f8e7d6c5b4a'};
const KEY = 'sk-live-0123456789abcdefghij';
const agentModels = t => fake(t.page).route(['GET /api/providers'], r => json(r, [{
  id: 'prv-agent-fixture', name: 'Agent fixture', model: 'm1', enabled: true,
  models: ['w-1', 'm1', 'm2', 'new', 'p-model', 'old', 'orch-model', 'g-model', 'g-model-2']
}]));

function fakeProviders(t, seed, {presets = PRESETS, presetStatus = 200, failCreate = '', failPut = ''} = {}) {
  const st = {list: seed.map(p => ({...p})), calls: [], presetGets: 0};
  fake(t.page).route(['GET /api/providers', 'POST /api/providers', 'DELETE /api/providers/{id}', 'PUT /api/providers/{id}', 'GET /api/providers/{id}/auth', 'POST /api/providers/{id}/test'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1];
    const body = req.postData() ? JSON.parse(req.postData()) : null; if (m !== 'GET') st.calls.push({m, path: u.pathname.replace('/api', ''), body});
    if (!id && m === 'GET') return json(r, st.list);
    if (!id && m === 'POST') {
      if (failCreate) return json(r, {error: failCreate}, 400);
      const a = body.auth.type === 'inline' ? {type: 'inline', secret: {...BLOB, ciphertext: BLOB.ciphertext + st.list.length}} : body.auth;
      const p = {id: 'prv-' + (st.list.length + 10) + '-aaaa', enabled: true, ...body, auth: a}; st.list.push(p); return json(r, p, 201);
    }
    const p = st.list.find(x => x.id === id);
    if (sub === 'auth') return json(r, !p ? {error: 'no provider'} : p.auth.type === 'none' ? {status: 'not_required'} : p.auth.type === 'inline' ? {status: 'present'} : {status: 'missing', source: 'env:' + (p.auth.var ?? 'X')}, p ? 200 : 400);
    if (sub === 'test') { const a = p.auth.type === 'none' ? {status: 'not_required'} : p.auth.type === 'inline' ? {status: 'present'} : {status: 'missing', source: 'env:X'}; return json(r, {id, ok: p.enabled && a.status !== 'missing', auth: a}); }
    if (m === 'PUT') { if (failPut) return json(r, {error: failPut}, 400); const i = st.list.findIndex(x => x.id === id); st.list[i] = body; return json(r, body); }
    if (m === 'DELETE') { st.list = st.list.filter(x => x.id !== id); return json(r, {id, deleted: true}); }
    return r.continue();
  });
  fake(t.page).route(['GET /api/providers/presets'], r => { st.presetGets++; if (presetStatus !== 200) return json(r, {error: 'not found'}, presetStatus); return json(r, /oauth$/.test(r.request().url()) ? presets.filter(p => typeof p.auth === 'object' && !p.auth.api_key) : presets); }, {url: /\/api\/providers\/presets(\/oauth)?$/});
  return st;
}
const PV = [
  {id: 'prv-1111-aaaa', name: 'Stored key provider', kind: 'hosted', model: 'big-1', endpoint: 'https://api.example/v1', auth: {type: 'inline', secret: BLOB}, enabled: true},
  {id: 'prv-2222-bbbb', name: 'Env provider', kind: 'hosted', model: 'big-2', endpoint: 'https://env.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, enabled: false}
];

const defOrch = {name: 'orchestrator', soul_md: '# Orchestrator', system_prompt: 'You coordinate.', model: '', tool_allow: [], scope: 'global'};
const agentAuth = (t, role, required = true) => fake(t.page).route(['GET /api/auth/state'], r => json(r, {
  required, env_forced: false, has_users: true, route_hints: null, principal: role ? {id: 'agent-tester', name: 'Agent tester', role} : null
}));
function fakeAgents(t, {globals = [], projects = {}, patchError = '', orch = null} = {}) {
  const st = {globals: globals.map(x => ({...x})), projects: JSON.parse(JSON.stringify(projects)), calls: [], orch};
  const merged = pid => { const own = st.projects[pid] ?? [], out = st.globals.map(g => own.find(o => o.name === g.name) ?? g); return [...out, ...own.filter(o => !st.globals.some(g => g.name === o.name))]; };
  const all = () => [...st.globals, ...Object.values(st.projects).flat()];
  fake(t.page).route(['PATCH /api/agents/definitions', 'PATCH /api/projects/{project}/agents'], r => {
    const body = r.request().postDataJSON(), pid = r.params.project;
    st.calls.push({m: 'PATCH', path: new URL(r.request().url()).pathname.slice(4), body});
    if (patchError) return json(r, {error: patchError}, 400);
    const rows = pid ? st.projects[pid] ?? [] : st.globals;
    const index = rows.findIndex(a => a.name === body.name);
    if (index < 0) return json(r, {error: 'No such named agent'}, 404);
    assert.deepEqual(body.scope, pid ? {project: pid} : 'global');
    rows[index] = body;
    return json(r, body);
  });
  fake(t.page).route(['POST /api/agents/definitions/global/create', 'POST /api/projects/{project}/agents/create'], r => {
    const path = new URL(r.request().url()).pathname.slice(4), body = r.request().postDataJSON();
    st.calls.push({m: 'POST', path, body});
    if (all().some(a => a.name === body.name)) return json(r, {error: 'Agent name already registered'}, 400);
    const pid = r.params.project;
    (pid ? (st.projects[pid] ??= []) : st.globals).push(body);
    return json(r, body, 201);
  });
  fake(t.page).route(['GET /api/agents', 'GET /api/agents/definitions/global', 'POST /api/agents/definitions/global', 'GET /api/agents/global', 'PUT /api/agents/global', 'DELETE /api/agents/{name}'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), path = u.pathname.replace('/api', ''), body = req.postData() ? JSON.parse(req.postData()) : null;
    if (m !== 'GET') st.calls.push({m, path: path + u.search, body});
    if (path === '/agents' && m === 'GET') return json(r, {agents: all(), global: st.orch ?? defOrch});
    if (path === '/agents/global') { if (m === 'PUT') { st.orch = body; return json(r, body); } return json(r, {...(st.orch ?? defOrch), is_default: st.orch === null}); }
    if (path === '/agents/definitions/global') {
      if (m === 'GET') return json(r, st.globals);
      if (st.globals.some(g => g.name === body.name)) return json(r, {error: `Global agent '${body.name}' already exists.`}, 400);
      st.globals.push(body); return json(r, body, 201);
    }
    const del = /^\/agents\/([^/]+)$/.exec(path);
    if (del && m === 'DELETE') { const name = decodeURIComponent(del[1]), scope = u.searchParams.get('scope'); if (scope === 'global') st.globals = st.globals.filter(g => g.name !== name); else st.projects[scope] = (st.projects[scope] ?? []).filter(x => x.name !== name); return json(r, {name, deleted: true}); }
    return r.continue();
  });
  fake(t.page).route(['GET /api/projects/{project}/agents', 'POST /api/projects/{project}/agents'], async r => {
    const req = r.request(), pid = new URL(req.url()).pathname.split('/')[3], body = req.postData() ? JSON.parse(req.postData()) : null;
    if (req.method() === 'POST') { st.calls.push({m: 'POST', path: `/projects/${pid}/agents`, body}); const d = {...body, scope: {project: pid}}; st.projects[pid] = [...(st.projects[pid] ?? []).filter(x => x.name !== d.name), d]; return json(r, d, 201); }
    return json(r, merged(pid));
  });
  return st;
}
const AG = (name, model = '', tools = [], scope = 'global') => ({name, soul_md: `# ${name}`, system_prompt: `You are ${name}.`, model, tool_allow: tools, scope});

function fakePerm(t, {sets = {}, pending = [], agents = ['reviewer', 'worker'], putError = '', pendingStatus = 200, saved = {}} = {}) {
  const st = {sets: JSON.parse(JSON.stringify(sets)), pending: pending.map(x => ({...x})), calls: [], final: new Set(), gets: 0};
  fake(t.page).route(['GET /api/agents'], r => r.request().method() === 'GET' ? json(r, {agents: agents.map(n => AG(n)), global: defOrch}) : r.continue());
  fake(t.page).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny', 'GET /api/permissions/pending', 'GET /api/permissions/{agent}', 'PUT /api/permissions/{agent}', 'GET /api/permissions/{agent}/saved'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), path = u.pathname.replace('/api/permissions/', ''), body = req.postData() ? JSON.parse(req.postData()) : null;
    if (m !== 'GET') st.calls.push({m, path, body});
    if (path === 'pending') { st.gets++; return pendingStatus !== 200 ? json(r, {error: 'not found'}, pendingStatus) : json(r, st.pending); }
    const ap = /^approvals\/([^/]+)\/(approve|deny)$/.exec(path);
    if (ap) { const i = st.pending.findIndex(x => x.id === ap[1]); if (i < 0 || st.final.has(ap[1])) return json(r, {error: `approval request ${ap[1]} does not exist or is already final`}, 400); const [x] = st.pending.splice(i, 1); return json(r, {...x, state: ap[2] === 'approve' ? 'approved' : 'denied'}); }
    const sv = /^([^/]+)\/saved$/.exec(path); if (sv) return json(r, {agent: sv[1], saved: saved[sv[1]] ?? true});
    if (m === 'PUT') { if (putError) return json(r, {error: putError}, 400); st.sets[path] = body; return json(r, body); }
    return json(r, st.sets[path] ?? {default: 'deny', rules: []});
  });
  return st;
}
const PEND = [
  {id: 'ap-1111-aaaa', agent: 'reviewer', tool: 'bash', arguments_hash: 'sha256:aaaa1111', state: 'pending', created_at: at},
  {id: 'ap-2222-bbbb', agent: 'worker', tool: 'write_file', arguments_hash: 'sha256:bbbb2222', state: 'pending', created_at: at},
  {id: 'ap-3333-cccc', agent: 'reviewer', tool: 'bash', arguments_hash: 'sha256:cccc3333', state: 'pending', created_at: at}
];

// ---- chat ----
const HELP = ['/goal: Set a persistent goal: /goal <text>', '/plan: Request a plan: /plan <text>', '/stop: Request a stop', '/status: Show session status', '/skills: List available skills', '/help: List slash commands'].join('\n');
const SESS = (id, goal, status = 'running') => ({id, agent: 'orchestrator', project: 'P', profile_id: 'general', goal, status, created_at: at, updated_at: at});
const TOOLS = ['agent_message', 'ask_operator', 'bash_like', 'glob', 'grep', 'read', 'tests'];
function fakeChat(t, {sessions = [], transcript = {}, skills = [], respond = {}, chatError = '', skillsStatus = 200, tools = TOOLS, toolsStatus = 200, usage = null, compactions = {}} = {}) {
  const st = {calls: [], gets: []};
  const P = t.data.projectId;
  const drafts = new Map();
  // The draft routes mirror the controller: a PUT carries the version the client last saw and is
  // refused with 409 when a different draft is stored; a DELETE compares against the text it names.
  fake(t.page).route(['GET /api/sessions/{session}/draft', 'PUT /api/sessions/{session}/draft', 'DELETE /api/sessions/{session}/draft'], r => {
    const req = r.request(), id = r.params.session, url = new URL(req.url());
    if (url.searchParams.get('project') !== P) return json(r, {error: 'wrong project'}, 404);
    const body = req.postData() ? req.postDataJSON() : undefined;
    if (req.method() === 'PUT') {
      const current = drafts.get(id) ?? null;
      if ('expected' in body && current !== null && current !== (body.expected ?? null)) return json(r, {text: null}, 409);
      drafts.set(id, body.text);
    }
    if (req.method() === 'DELETE') {
      if (drafts.has(id) && body && drafts.get(id) !== body.text) return json(r, {text: null}, 409);
      drafts.delete(id);
    }
    return json(r, {text: drafts.get(id) ?? null});
  });
  // st.reply answers one chat body as {status, body}. POST /api/chat uses it directly; POST /api/chat/stream (M7.26) sends the same answer as
  // one SSE done event, or the error status as JSON, so the suites written for the non-streamed endpoint see the same turns.
  st.reply = body => {
    if (chatError && body.input !== '/help') return {status: 400, body: {error: chatError}};
    if (drafts.get(body.session_id) === body.input) drafts.delete(body.session_id);
    if (body.input === '/help') return {status: 200, body: {text: HELP, commands: ['/help'], skills: [], tool_calls: [], actions: [{type: 'none'}]}};
    const hit = respond[body.input]; if (hit) return {status: 200, body: typeof hit === 'function' ? hit(body) : hit};
    return {status: 200, body: {text: body.input, commands: [], skills: [], tool_calls: [], actions: []}};
  };
  fake(t.page).route(['POST /api/chat'], async r => { const body = JSON.parse(r.request().postData() || '{}'); st.calls.push(body); const o = st.reply(body); return json(r, o.body, o.status); });
  fake(t.page).route(['POST /api/chat/stream'], async r => {
    const body = JSON.parse(r.request().postData() || '{}'); st.calls.push(body); const o = st.reply(body);
    if (o.status !== 200) return json(r, o.body, o.status);
    return r.fulfill({status: 200, contentType: 'text/event-stream', body: `event: done\ndata: ${JSON.stringify(o.body)}\n\n`});
  });
  fake(t.page).route(['GET /api/sessions'], r => r.request().method() === 'GET' ? json(r, sessions.map(s => ({...s, project: P}))) : r.continue());
  // compactions: session ID -> the recorded compactions of that session. The test can change the lists.
  fake(t.page).route(['GET /api/sessions/{session}'], r => { const id = r.params.session, entries = compactions[id] ?? []; return json(r, {...(sessions.find(s => s.id === id) ?? SESS(id, 'Recorded chat')), project: P, compactions: {total: entries.length, entries}}); });
  fake(t.page).route(['GET /api/sessions/{session}/transcript'], r => { const id = r.request().url().split('/').slice(-2)[0]; st.gets.push('transcript ' + id); return json(r, transcript[id] ?? []); });
  fake(t.page).route(['GET /api/extensions'], r => { st.gets.push(new URL(r.request().url()).search); return skillsStatus !== 200 ? json(r, {error: 'not found'}, skillsStatus) : json(r, skills); }, {url: /\/api\/extensions\?/});
  fake(t.page).route(['GET /api/commands'], r => {
    st.gets.push('commands ' + new URL(r.request().url()).searchParams.get('project'));
    const list = HELP.split('\n').map(line => {
      const i = line.indexOf(': ');
      return {name: line.slice(0, i), description: line.slice(i + 2), source: 'builtin'};
    });
    return json(r, list);
  }, {url: /\/api\/commands\?/});
  fake(t.page).route(['GET /api/tools'], r => { st.gets.push('tools'); return toolsStatus !== 200 ? json(r, {error: 'not found'}, toolsStatus) : json(r, tools); });
  if (usage) fake(t.page).route(['GET /api/usage'], r => { const q = new URL(r.request().url()).searchParams.get('session'); st.gets.push('usage' + (q ? ' ' + q : '')); const u = typeof usage === 'function' ? usage(q) : usage; return u.__status ? json(r, {error: u.error}, u.__status) : json(r, u); });
  return st;
}
const SK = (name, source = 'git:x') => ({id: 'e-' + name, kind: 'skill', name, source, scope: {project: 'P'}, status: 'enabled', trusted: true, config: {instructions: 'x'}, note: 'ok', installed_at: at});
const composer = t => t.page.getByRole('combobox', {name: 'Message to the orchestrator'});
const conv = t => t.page.getByRole('list', {name: 'Conversation'});
const chatOpen = async t => { await t.open({view: 'chat'}); await composer(t).waitFor(); await t.page.waitForTimeout(200); };
// Enter while the previous request is still in flight is ignored by design, so wait until the composer has been cleared (the turn was accepted).
const send = async (t, text) => { await composer(t).fill(text); await t.page.getByRole('form', {name: 'Message composer'}).getByRole('button', {name: 'Send', exact: true}).click(); await t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000}); };
// The panel behind the context at the end of the line under the message box: context, compactions, cost, usage and keys.
const details = async t => { const pop = t.page.locator('[data-context-pop][data-chat-pop]'); if (await pop.isHidden()) await t.page.locator('[data-composer-line] .cpop-btn').last().click(); await pop.waitFor(); return pop; };
// A saved draft shows only in the + menu.
const draftSaved = (t, timeout = 5000) => t.page.locator('form.composer[data-draft=saved]').waitFor({timeout});
const sugg = (t, name) => t.page.getByRole('listbox', {name});

// In Zen on a phone, and on a short phone, the header controls of the chat are in Chat options. Open it when the control is not in view.
const headControl = async (t, sel) => {
  const c = t.page.locator('.c-head ' + sel); if (!(await c.isVisible())) await t.page.getByRole('button', {name: /^Chat options/}).click();
  await c.waitFor(); return c;
};

// The chat request body as the UI sends it now. A turn without a session asks the controller to record one (record_session, the steer
// and queue change in 2fb9dab), and every turn names the chat profile (abbc54b): with no choice that is the General profile, which the
// controller always has. Tests list the other fields they expect; nothing else may be sent.
const chatBody = (t, fields) => ({project_id: t.data.projectId, ...(fields.session_id ? {} : {record_session: true}), profile_id: 'general', ...fields});
const SUITE = suite('orchestrator', [
  // ================= Providers: presets and inline keys =================
  {name: 'presets: Add provider lists every catalog preset with its sign-in method and badges, filters as you type, and choosing one opens its filled form', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV); await cc(t, 'Providers'); await t.page.getByRole('button', {name: 'Add provider', exact: true}).click(); const pk = t.page.locator('[data-provider-picker]'); await pk.locator('[data-preset-pick=openai]').waitFor();
    assert.equal(await pk.locator('[data-preset-pick]').count(), PRESETS.length + 1, 'every preset and the custom endpoint');
    const row = id => pk.locator(`[data-preset-pick="${id}"]`).innerText().then(x => x.replace(/\s+/g, ' '));
    assert.match(await row('openai'), /OpenAI API key official openai protocol/); assert.match(await row('maybe'), /unverified/); assert.match(await row('gemini-cli'), /OAuth sign-in no sign-in here/); assert.match(await row('custom'), /Custom endpoint/);
    await pk.getByLabel('Search providers').fill('anthro'); assert.deepEqual(await pk.locator('[data-preset-pick]').evaluateAll(es => es.map(e => e.dataset.presetPick)), ['anthropic', 'custom']);
    await pk.locator('[data-preset-pick=anthropic]').click(); const form = t.page.locator('#pv-form'); await form.waitFor(); assert.equal(await pk.count(), 0, 'the picker stayed open');
    assert.equal(await form.getByLabel('Name (required)', {exact: true}).inputValue(), 'Anthropic'); assert.equal(await form.getByLabel(/^Endpoint/).inputValue(), 'https://api.anthropic.com'); assert.equal(await form.getByRole('button', {name: 'Hosted'}).getAttribute('aria-pressed'), 'true'); assert.equal(await form.getByRole('button', {name: 'API key'}).getAttribute('aria-pressed'), 'true');
    const det = form.locator('[data-preset=anthropic]'); assert.match(await det.innerText(), /anthropic[\s\S]*https:\/\/api\.anthropic\.com[\s\S]*API key \(x-api-key header\)[\s\S]*verified[\s\S]*not a live check/); await t.shot(`or-preset-${t.vpName}.png`);
    await addProvider(t, 'local'); assert.equal(await form.getByRole('button', {name: 'Local'}).getAttribute('aria-pressed'), 'true'); assert.equal(await form.getByRole('button', {name: 'None'}).getAttribute('aria-pressed'), 'true');
    await noOverflow(t);
  }},
  {name: 'presets: an unverified preset says so; a placeholder URL blocks Create until replaced; an OAuth preset this controller cannot sign in to says so', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV); await cc(t, 'Providers'); const form = t.page.locator('#pv-form'), go = form.getByRole('button', {name: 'Create provider'});
    await addProvider(t, 'maybe'); assert.match(await form.locator('[data-preset=maybe]').innerText(), /unverified/); await form.getByLabel('Model').fill('m'); await form.getByLabel(/API key/).fill(KEY); assert.ok(!(await go.isDisabled()));
    await addProvider(t, 'azure'); assert.match(await form.innerText(), /placeholder in angle brackets/); await form.getByLabel('Model').fill('m'); await form.getByLabel(/API key/).fill(KEY); assert.ok(await go.isDisabled(), 'Create enabled with a placeholder URL'); await form.getByLabel(/^Endpoint/).fill('https://acme.openai.azure.com/openai/v1'); assert.ok(!(await go.isDisabled()));
    await addProvider(t, 'gemini-cli'); assert.match(await form.innerText(), /cannot run the sign-in for this provider/);
    assert.equal(await form.locator('[data-preset-protocol]').innerText(), 'gemini');
  }},
  {name: 'presets: a failed or missing preset catalog is shown and a custom endpoint still works (404 and 500, mocked)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, PV, {presetStatus: 404}); await cc(t, 'Providers'); await t.page.getByRole('button', {name: 'Add provider', exact: true}).click(); const pk = t.page.locator('[data-provider-picker]');
    await pk.locator('[data-presets-absent]').waitFor(); assert.match(await pk.locator('[data-presets-absent]').innerText(), /no provider catalog/); assert.equal(await pk.locator('[data-preset-pick]').count(), 1);
    await addProvider(t, 'custom'); const form = t.page.locator('#pv-form');
    await form.getByLabel('Name (required)', {exact: true}).fill('Manual'); await form.getByLabel('Model').fill('m'); await form.getByLabel(/^Endpoint/).fill('https://m.example/v1'); await form.getByLabel(/API key/).fill(KEY); assert.ok(!(await form.getByRole('button', {name: 'Create provider'}).isDisabled()));
  }},
  {name: 'inline key: the key is typed in a password field, sent once as auth.inline, never displayed again; only presence is shown', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers'); await addProvider(t, 'openai'); const form = t.page.locator('#pv-form'), key = form.getByLabel(/^API key/);
    assert.equal(await key.getAttribute('type'), 'password'); assert.equal(await key.getAttribute('autocomplete'), 'new-password'); await form.getByLabel('Model').fill('gpt-x'); const go = form.getByRole('button', {name: 'Create provider'});
    assert.ok(await go.isDisabled()); await key.fill(' ' + KEY); assert.ok(await go.isDisabled(), 'a key with edge spaces was accepted'); await key.fill(KEY); assert.ok(!(await go.isDisabled())); await t.shot(`or-key-form-${t.vpName}.png`); await go.click(); await t.page.locator('.note.ok', {hasText: 'Provider created.'}).waitFor();
    const sent = st.calls.at(-1); assert.equal(sent.m, 'POST'); assert.equal(sent.path, '/providers'); assert.deepEqual(sent.body.auth, {type: 'inline', value: KEY}); assert.equal(sent.body.name, 'OpenAI');
    assert.equal(await t.page.locator('input[type=password]').count(), 0, 'the form stayed open with the key'); const dump = await t.page.evaluate(() => document.documentElement.outerHTML + JSON.stringify({...localStorage}) + [...document.querySelectorAll('input,textarea')].map(e => e.value).join('|'));
    assert.ok(!dump.includes(KEY), 'the key is still in the page'); assert.ok(!dump.includes(BLOB.ciphertext), 'the encrypted blob is displayed'); assert.ok(!dump.includes(BLOB.nonce));
    const card = t.page.locator('[data-provider]', {has: t.page.locator('b', {hasText: /^OpenAI$/})}); assert.match(await card.locator('[data-ref]').innerText(), /key stored encrypted on the controller \(never shown\)/); await card.locator('[data-auth][data-tone=ok]').waitFor(); assert.match(await card.locator('[data-auth]').innerText(), /credential present/);
    await t.go('settings'); await t.page.locator('.cc-nav').getByRole('button', {name: /action log/}).click(); assert.ok(!(await t.page.locator('#cc-panel').innerText()).includes(KEY), 'the key reached the receipts'); await noOverflow(t);
  }},
  {name: 'inline key: a refused create shows the controller error, does not echo the key and keeps nothing in the list (mocked 400)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV, {failCreate: 'invalid provider: hosted providers require an endpoint'}); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); await addProvider(t, 'custom'); const form = t.page.locator('#pv-form');
    await form.getByLabel('Name (required)', {exact: true}).fill('X'); await form.getByLabel('Model').fill('m'); await form.getByLabel(/^Endpoint/).fill('https://x.example'); await form.getByLabel(/^API key/).fill(KEY); await form.getByRole('button', {name: 'Create provider'}).click();
    const bad = t.page.locator('.note.bad[role=alert]'); await bad.first().waitFor(); assert.match(await bad.first().innerText(), /hosted providers require an endpoint/); assert.ok(!(await t.page.locator('main').innerText()).includes(KEY)); assert.equal(await t.page.locator('[data-provider]').count(), 2); assert.equal(st.calls.length, 1);
  }},
  {name: 'inline key: Edit offers Keep and Replace; keeping sends the stored blob back untouched and never a value; the blob is not displayed', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); await t.page.getByRole('button', {name: 'Edit provider Stored key provider'}).click(); const form = t.page.locator('#pv-form');
    assert.equal(await form.getByRole('button', {name: 'Keep stored key'}).getAttribute('aria-pressed'), 'true'); assert.equal(await form.locator('input[type=password]').count(), 0); assert.match(await form.locator('[data-kept]').innerText(), /cannot be shown or read back/); assert.ok(!(await form.innerText()).includes(BLOB.ciphertext));
    await form.getByLabel('Model').fill('big-1b'); await form.getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); const put = st.calls.at(-1); assert.equal(put.m, 'PUT'); assert.equal(put.path, '/providers/prv-1111-aaaa'); assert.deepEqual(put.body.auth, {type: 'inline', secret: BLOB}); assert.ok(!JSON.stringify(put.body).includes('"value"')); assert.equal(put.body.model, 'big-1b');
    await t.page.getByRole('button', {name: 'Disable provider Stored key provider'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider disabled.'}).waitFor(); assert.deepEqual(st.calls.at(-1).body.auth, {type: 'inline', secret: BLOB}); assert.equal(st.calls.at(-1).body.enabled, false);
  }},
  {name: 'inline key: Replace key writes the new key in place with one PUT; the record keeps its id and enabled state, and no second record appears (fake controller)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor();
    const card = t.page.locator('[data-provider]', {has: t.page.locator('b', {hasText: /^Stored key provider$/})});
    await card.getByRole('button', {name: /^Test provider/}).click(); await card.locator('[data-test]').waitFor();
    assert.deepEqual(st.calls.splice(0).map(c => `${c.m} ${c.path}`), ['POST /providers/prv-1111-aaaa/test']);
    await t.page.getByRole('button', {name: 'Edit provider Stored key provider'}).click(); const form = t.page.locator('#pv-form'); await form.getByRole('button', {name: 'Replace key'}).click();
    const key = form.getByLabel(/^API key/); assert.match(await form.innerText(), /in place/); assert.ok(await form.getByRole('button', {name: 'Save changes'}).isDisabled()); await key.fill('sk-new-0123456789abcdefgh'); await form.getByRole('button', {name: 'Save changes'}).click();
    await t.page.locator('.note.ok', {hasText: 'Key replaced.'}).waitFor(); assert.deepEqual(st.calls.map(c => c.m + ' ' + c.path), ['PUT /providers/prv-1111-aaaa']); assert.equal(st.calls[0].body.id, 'prv-1111-aaaa'); assert.deepEqual(st.calls[0].body.auth, {type: 'inline', value: 'sk-new-0123456789abcdefgh'}); assert.equal(st.calls[0].body.enabled, true); assert.equal(st.calls[0].body.model, 'big-1');
    assert.equal(await t.page.locator('[data-provider]').count(), 2); assert.ok(!(await t.page.locator('main').innerText()).includes('sk-new-0123456789abcdefgh'));
    assert.equal(await t.page.locator('[data-test]').count(), 0, 'the stale test result survived the key rotation');
  }},
  {name: 'inline key: a failed replace keeps the disabled provider untouched, shows the controller error and echoes no key (mocked 400)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, [{...PV[0], enabled: false}], {failPut: 'provider store unavailable'}); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(0).waitFor(); await t.page.getByRole('button', {name: 'Edit provider Stored key provider'}).click(); const form = t.page.locator('#pv-form'); await form.getByRole('button', {name: 'Replace key'}).click();
    const key = form.getByLabel(/^API key/); await key.fill('sk-new-0123456789abcdefgh'); await form.getByRole('button', {name: 'Save changes'}).click();
    const bad = t.page.locator('.note.bad[role=alert]'); await bad.first().waitFor(); assert.match(await bad.first().innerText(), /provider store unavailable/); assert.deepEqual(st.calls.map(c => c.m + ' ' + c.path), ['PUT /providers/prv-1111-aaaa']);
    const card = t.page.locator('[data-provider]', {has: t.page.locator('b', {hasText: /^Stored key provider$/})}); assert.equal(await card.count(), 1); assert.match(await card.innerText(), /disabled/); assert.ok(!(await t.page.locator('main').innerText()).includes('sk-new-0123456789abcdefgh'));
  }},
  {name: 'inline key: switching an inline provider to an environment variable reference sends a reference and no blob (fake controller)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, PV); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); await t.page.getByRole('button', {name: 'Edit provider Stored key provider'}).click(); const form = t.page.locator('#pv-form');
    await form.getByRole('button', {name: 'Environment variable'}).click(); await form.getByLabel(/Environment variable NAME/).fill('MY_KEY'); await form.getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider updated.'}).waitFor(); assert.deepEqual(st.calls.at(-1).body.auth, {type: 'env', var: 'MY_KEY'});
  }},
  {name: 'WRITE inline key on the real controller: created from a preset, presence reported, the key and the blob never shown, live Test fails on loopback', writes: true, needs: ['m79'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const name = uniq('Scratch inline'), bodies = []; t.page.on('request', r => { if (r.method() !== 'GET' && /\/api\/providers/.test(r.url())) bodies.push(r.postData() ?? ''); });
    await cc(t, 'Providers'); await addProvider(t, 'openai'); const form = t.page.locator('#pv-form');
    const endpoint = form.getByLabel(/^Endpoint/), loopback = 'http://127.0.0.1:0/v1';
    assert.equal(await endpoint.inputValue(), 'https://api.openai.com/v1');
    await endpoint.fill(loopback);
    await form.getByLabel('Name (required)', {exact: true}).fill(name); await form.getByLabel('Model').fill('scratch-model'); await form.getByLabel(/^API key/).fill(KEY); await form.getByRole('button', {name: 'Create provider'}).click();
    const item = t.page.locator('[data-provider]', {hasText: name}); await item.waitFor(); await item.locator('[data-auth][data-tone=ok]').waitFor(); assert.match(await item.locator('[data-ref]').innerText(), /never shown/);
    const rec = (await call('GET', '/providers')).body.find(p => p.name === name); assert.equal(rec.auth.type, 'inline'); assert.ok(!JSON.stringify(rec).includes(KEY), 'the controller returned the plaintext key'); assert.deepEqual((await call('GET', `/providers/${rec.id}/auth`)).body, {status: 'present'});
    assert.equal(rec.endpoint, loopback, 'never test a remote provider');
    const dump = await t.page.evaluate(() => document.documentElement.outerHTML + JSON.stringify({...localStorage})); assert.ok(!dump.includes(KEY)); assert.deepEqual(rec.auth.secret, {stored: true}, 'the controller returned the encrypted blob');
    await item.getByRole('button', {name: /^Test provider/}).click(); const v = item.locator('[data-test]'); await v.waitFor(); assert.equal(await v.getAttribute('data-live'), 'yes', 'the test is not a live request'); assert.match(await v.innerText(), /Live request:/); assert.ok(!(await v.innerText()).includes(KEY), 'the key is shown in the test result'); assert.ok(!(await v.evaluate(e => e.classList.contains('ok'))), 'a made-up key passed a live test'); assert.equal(bodies.filter(b => b.includes(KEY)).length, 1, 'the key was sent exactly once');
    await t.shot('or-key-real.png'); await item.getByRole('button', {name: 'Delete'}).click(); await item.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Provider removed.'}).waitFor();
  }},
  // ================= Tool permissions =================
  {name: 'permissions: the agent select is loaded from the controller; the policy, rules and the longest-pattern explanation are shown', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePerm(t, {sets: {reviewer: {default: 'ask', rules: [{pattern: 'read*', permission: 'allow'}, {pattern: 'read_file', permission: 'deny'}]}}, pending: PEND}); await cc(t, 'Tool permissions');
    assert.match(await panel(t).innerText(), /controller enforces tool permissions/); assert.match(await panel(t).innerText(), /Choose an agent to read and edit/); await openCombo(t, 'Agent'); const opts = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts(); assert.deepEqual(opts.map(x => x.split('\n')[0]), ['orchestrator', 'reviewer', 'worker']); await t.page.locator('ul[role=listbox]').getByRole('option', {name: /reviewer/}).click();
    const ex = panel(t).locator('[data-explain]'); await ex.waitFor(); const txt = await ex.innerText(); assert.match(txt, /exact name wins[\s\S]*longest prefix wins[\s\S]*first rule wins[\s\S]*default applies/i); assert.match(txt, /Only a trailing/);
    assert.equal(await panel(t).getByLabel('Default when no rule matches').inputValue(), 'ask'); assert.deepEqual(await panel(t).locator('.rule input').evaluateAll(es => es.map(e => e.value)), ['read*', 'read_file']); assert.deepEqual(await panel(t).locator('.rule select').evaluateAll(es => es.map(e => e.value)), ['allow', 'deny']);
    await noOverflow(t); await t.shot(`or-perm-${t.vpName}.png`);
  }},
  {name: 'permissions: an agent with no saved policy shows default deny (the controller wraps it in Ok) and the page says it cannot tell it from a saved deny-all', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePerm(t); await cc(t, 'Tool permissions'); await pick(t, 'Agent', /worker/); assert.equal(await panel(t).getByLabel('Default when no rule matches').inputValue(), 'deny'); assert.match(await panel(t).innerText(), /No rules\. Every tool gets the default/); await explanation(panel(t), 'About tool permissions', /asks the controller which one it is/);
  }},
  {name: 'permissions: add, reorder and remove rules; patterns are validated like the controller; Save sends exactly the edited policy', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePerm(t, {sets: {reviewer: {default: 'deny', rules: []}}}); await cc(t, 'Tool permissions'); await pick(t, 'Agent', /reviewer/); const save = panel(t).getByRole('button', {name: 'Save policy'}); assert.ok(await save.isDisabled(), 'Save is enabled without a change');
    await panel(t).getByLabel('Default when no rule matches').selectOption('ask'); assert.ok(!(await save.isDisabled())); assert.match(await panel(t).innerText(), /Unsaved changes/);
    await panel(t).getByRole('button', {name: 'Add rule'}).click(); await panel(t).getByRole('button', {name: 'Add rule'}).click(); const rows = panel(t).locator('.rule');
    await rows.nth(0).getByLabel('Tool pattern').fill('re ad'); assert.ok(await save.isDisabled(), 'saved with a pattern that has a space'); assert.match(await panel(t).innerText(), /without spaces/); await rows.nth(0).getByLabel('Tool pattern').fill('read*'); await rows.nth(0).getByLabel('Permission').selectOption('allow');
    await rows.nth(1).getByLabel('Tool pattern').fill('read'); await rows.nth(1).getByLabel('Permission').selectOption('deny'); await rows.nth(1).locator('summary').click(); await rows.nth(1).getByRole('textbox', {name: 'Path', exact: true}).fill('src/private/**');
    await rows.nth(1).getByRole('button', {name: 'Move rule 2 up'}).click(); assert.deepEqual(await panel(t).getByLabel('Tool pattern').evaluateAll(es => es.map(e => e.value)), ['read', 'read*']); assert.ok(await panel(t).getByRole('button', {name: 'Move rule 1 up'}).isDisabled());
    await save.click(); await t.page.locator('.note.ok', {hasText: 'Permissions saved for reviewer.'}).waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'PUT', path: 'reviewer', body: {default: 'ask', order: 'last_match', rules: [{tool: 'read', path: 'src/private/**', permission: 'deny'}, {tool: 'read*', permission: 'allow'}]}});
    assert.ok(await save.isDisabled(), 'still dirty after saving'); await panel(t).getByRole('button', {name: 'Remove rule 2'}).click(); assert.ok(!(await save.isDisabled())); await panel(t).getByRole('button', {name: 'Discard changes'}).click(); await panel(t).locator('.rule').nth(1).waitFor(); assert.equal(await panel(t).locator('.rule').count(), 2);
  }},
  {name: 'permissions: the preview picks the winning rule exactly like the controller: exact, longest prefix, first of equals, default', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePerm(t, {sets: {reviewer: {default: 'ask', rules: [{pattern: 'read*', permission: 'allow'}, {pattern: 'read_file', permission: 'deny'}, {pattern: 'read_f*', permission: 'ask'}, {pattern: 'bash*', permission: 'deny'}, {pattern: 'bash*', permission: 'allow'}]}}}); await cc(t, 'Tool permissions'); await pick(t, 'Agent', /reviewer/);
    const probe = panel(t).getByLabel('Tool name'), v = panel(t).locator('[data-verdict]'); const check = async (name, re) => { await probe.fill(name); assert.match(await v.innerText(), re, name); };
    await check('read_file', /^deny: exact rule 2 \(read_file\)/); await check('read_files', /^ask: longest matching prefix, rule 3 \(read_f\*\)/); await check('reader', /^allow: longest matching prefix, rule 1/); await check('bash_run', /^deny: .*rule 4/); await check('other', /^ask: no rule matches, so the default applies/); await t.shot('or-perm-preview.png');
  }},
  {name: 'permissions: a refused save shows the controller error and keeps the edits (mocked 400); a failed read shows the error', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePerm(t, {sets: {reviewer: {default: 'deny', rules: []}}, putError: 'unknown variant `bogus`, expected one of `allow`, `ask`, `deny`'}); await cc(t, 'Tool permissions'); await pick(t, 'Agent', /reviewer/); await panel(t).getByLabel('Default when no rule matches').selectOption('allow'); await panel(t).getByRole('button', {name: 'Save policy'}).click();
    const bad = t.page.locator('.note.bad[role=alert]'); await bad.first().waitFor(); assert.match(await bad.first().innerText(), /unknown variant/); assert.equal(await panel(t).getByLabel('Default when no rule matches').inputValue(), 'allow', 'the edit was lost'); assert.equal(await t.page.locator('.note.ok').count(), 0);
    await fake(t.page).unroute(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny', 'GET /api/permissions/pending', 'GET /api/permissions/{agent}', 'PUT /api/permissions/{agent}', 'GET /api/permissions/{agent}/saved']); await fake(t.page).route(['GET /api/permissions/{agent}', 'GET /api/permissions/{agent}/saved'], r => json(r, {error: 'policy store is locked'}, 400), {url: /\/api\/permissions\/(?!pending).*$/}); t.page.once('dialog', d => d.accept()); await pick(t, 'Agent', /worker/); await t.page.waitForTimeout(250); assert.match(await panel(t).innerText(), /Could not read the policy for worker: .*policy store is locked/);
  }},
  {name: 'approvals: pending requests list agent, tool, arguments hash and age; Approve needs a second click, both decisions use their endpoints and refresh the list', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePerm(t, {pending: [{...PEND[0], project: t.data.projectId, resources: [{command: 'ls -la'}], remember_options: ['once', 'session', 'project']}, ...PEND.slice(1)]}); await cc(t, 'Tool permissions'); const items = t.page.locator('[data-approval]'); await items.nth(2).waitFor(); assert.equal(await items.count(), 3); assert.match(await items.nth(0).innerText(), /pending[\s\S]*reviewer[\s\S]*asks to run[\s\S]*bash[\s\S]*sha256:aaaa1111/); await t.shot(`or-approvals-${t.vpName}.png`);
    const a = items.nth(0); assert.match(await a.getByRole('list', {name: 'Permission resources'}).innerText(), /command: ls -la/); await a.getByLabel('Approve for').selectOption('project'); await a.getByRole('button', {name: 'Approve'}).click(); assert.equal(st.calls.length, 0, 'approved on the first click');
    await a.locator('[data-grant-text]').waitFor({timeout: 2500});
    assert.match(await a.locator('[data-grant-text]').innerText(), /bash.*reviewer.*until an Admin/);
    await a.getByRole('button', {name: 'Confirm approve for this project'}).click(); await t.page.locator('.note.ok', {hasText: 'Approved bash for reviewer.'}).waitFor();
    assert.deepEqual(st.calls.at(-1), {m: 'POST', path: 'approvals/ap-1111-aaaa/approve', body: {remember: 'project'}}); assert.equal(await t.page.locator('[data-approval]').count(), 2); assert.equal(await t.page.locator('[data-approval="ap-1111-aaaa"]').count(), 0);
    await t.page.getByRole('button', {name: 'Deny write_file for worker'}).click(); await t.page.locator('.note.ok', {hasText: 'Denied write_file for worker.'}).waitFor(); assert.equal(st.calls.at(-1).path, 'approvals/ap-2222-bbbb/deny'); assert.equal(await t.page.locator('[data-approval]').count(), 1);
    await t.page.getByRole('button', {name: 'Deny bash for reviewer'}).click(); await t.page.getByRole('heading', {name: 'Nothing is waiting'}).waitFor(); await noOverflow(t);
  }},
  {name: 'approvals: a decision the controller refuses shows its error and the list is read again (already final, mocked)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePerm(t, {pending: PEND}); await cc(t, 'Tool permissions'); await t.page.locator('[data-approval]').nth(2).waitFor(); st.final.add('ap-2222-bbbb'); const before = st.gets;
    await t.page.locator('[data-approval="ap-2222-bbbb"]').getByRole('button', {name: /^Deny/}).click(); const err = t.page.locator('[data-decide-error]'); await err.waitFor(); assert.match(await err.innerText(), /does not exist or is already final/); assert.ok(st.gets > before, 'the list was not read again'); assert.equal(await t.page.locator('.note.ok').count(), 0);
  }},
  {name: 'approvals: the agent filter narrows the list; an old controller (404) and a failed read are visible (mocked)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePerm(t, {pending: PEND}); await cc(t, 'Tool permissions'); await t.page.locator('[data-approval]').nth(2).waitFor(); await t.page.getByLabel('Show agent').selectOption('worker'); assert.equal(await t.page.locator('[data-approval]').count(), 1); await t.page.getByLabel('Show agent').selectOption('all');
    await fake(t.page).unroute(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny', 'GET /api/permissions/pending', 'GET /api/permissions/{agent}', 'PUT /api/permissions/{agent}', 'GET /api/permissions/{agent}/saved']); await fake(t.page).route(['GET /api/permissions/pending'], r => json(r, {error: 'not found'}, 404), {url: /\/api\/permissions\/pending/}); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.waitForTimeout(250); assert.match(await t.page.locator('[aria-labelledby=pa-h] .note.bad').innerText(), /no approvals endpoint \(HTTP 404\)/);
    await fake(t.page).unroute(['GET /api/permissions/pending']); await fake(t.page).route(['GET /api/permissions/pending'], r => json(r, {error: 'database is locked'}, 500), {url: /\/api\/permissions\/pending/}); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.waitForTimeout(250); assert.match(await t.page.locator('[aria-labelledby=pa-h] .note.bad').innerText(), /could not be read[\s\S]*database is locked/);
  }},
  {name: 'approvals: a filter whose agent has nothing left falls back to all agents, and the count matches the scope (1.03, mocked)', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePerm(t, {pending: PEND}); await cc(t, 'Tool permissions'); const items = t.page.locator('[data-approval]'); await items.nth(2).waitFor();
    const count = t.page.locator('#pa-h .count'), show = t.page.getByLabel('Show agent');
    assert.equal((await count.innerText()).trim(), '3');
    await show.selectOption('reviewer'); assert.equal(await items.count(), 2); assert.match(await count.innerText(), /^2 of 3$/); assert.equal(await count.getAttribute('aria-label'), '2 shown of 3 pending');
    await t.page.getByRole('button', {name: 'Deny bash for reviewer'}).first().click(); await t.page.locator('.note.ok', {hasText: 'Denied bash for reviewer.'}).waitFor(); assert.equal(await items.count(), 1); assert.match(await count.innerText(), /^1 of 2$/);
    assert.ok(await show.isVisible(), 'the selector that hides worker requests is not reachable'); assert.equal(await show.inputValue(), 'reviewer');
    await t.page.getByRole('button', {name: 'Deny bash for reviewer'}).click(); await t.page.locator('[data-approval="ap-2222-bbbb"]').waitFor();
    assert.equal(await items.count(), 1, 'the remaining worker request is hidden by the old filter'); assert.equal((await count.innerText()).trim(), '1');
    assert.match(await t.page.locator('[data-filter-cleared]').innerText(), /No request from reviewer is waiting\. Showing all agents\./); await t.shot(`or-approvals-cleared-${t.vpName}.png`);
    assert.equal(await t.page.getByText('No pending approval for this agent.').count(), 0); assert.equal(st.calls.length, 2);
    // A request decided in another place clears the filter on the next read too.
    st.pending.push({...PEND[0]}); await t.page.getByRole('button', {name: 'Refresh'}).click(); await show.waitFor(); await show.selectOption('worker'); assert.equal(await t.page.locator('[data-filter-cleared]').count(), 0, 'the old notice stays after a new choice');
    st.pending.splice(st.pending.findIndex(x => x.agent === 'worker'), 1); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-approval="ap-1111-aaaa"]').waitFor();
    assert.equal(await items.count(), 1); assert.match(await t.page.locator('[data-filter-cleared]').innerText(), /No request from worker is waiting/); assert.equal(await show.count(), 0, 'a selector with one agent and no filter is shown'); await noOverflow(t);
  }},
  {name: 'permissions: the rule rows are reachable and operable by keyboard alone', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePerm(t, {sets: {reviewer: {default: 'deny', rules: []}}}); await cc(t, 'Tool permissions'); await t.combo('Agent').focus(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter'); await t.page.getByLabel('Default when no rule matches').waitFor();
    await t.page.getByRole('button', {name: 'Add rule'}).focus(); await t.page.keyboard.press('Enter'); await t.page.getByLabel('Tool pattern').focus(); await t.page.keyboard.type('bash*'); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Space'); await t.page.keyboard.press('Escape');
    await t.page.locator('.rule select').selectOption('allow'); await t.page.getByRole('button', {name: 'Save policy'}).focus(); await t.page.keyboard.press('Enter'); await t.page.locator('.note.ok', {hasText: 'Permissions saved'}).waitFor(); assert.deepEqual(st.calls.at(-1).body.rules, [{tool: 'bash*', permission: 'allow'}]);
  }},
  {name: 'WRITE permissions and approvals on the real controller: a saved policy reads back, a pending request is approved and another denied', writes: true, needs: ['m79'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const agent = uniq('perm-agent').replace(/\s/g, '-'); await call('POST', '/agents/definitions/global', AG(agent)); await call('PUT', `/permissions/${agent}`, {default: 'ask', rules: []});
    const r1 = (await call('POST', `/permissions/${agent}/request`, {tool: 'bash', arguments_hash: 'sha256:' + Date.now()})).body, r2 = (await call('POST', `/permissions/${agent}/request`, {tool: 'write_file', arguments_hash: 'sha256:x' + Date.now()})).body;
    await cc(t, 'Tool permissions'); await pick(t, 'Agent', new RegExp('^' + agent)); await panel(t).getByRole('button', {name: 'Add rule'}).click(); await panel(t).getByLabel('Tool pattern').fill('read*'); await panel(t).locator('.rule select').selectOption('allow'); await panel(t).getByRole('button', {name: 'Save policy'}).click(); await t.page.locator('.note.ok', {hasText: 'Permissions saved'}).waitFor();
    const read = (await call('GET', `/permissions/${agent}`)).body; assert.deepEqual(read, {default: 'ask', order: 'last_match', rules: [{tool: 'read*', permission: 'allow'}]});
    const a = t.page.locator(`[data-approval="${r1.id}"]`); await a.waitFor(); await a.getByRole('button', {name: 'Approve'}).click(); await a.getByRole('button', {name: 'Confirm approve'}).click(); await t.page.locator('.note.ok', {hasText: 'Approved bash'}).waitFor(); assert.equal(await t.page.locator(`[data-approval="${r1.id}"]`).count(), 0);
    await t.page.locator(`[data-approval="${r2.id}"]`).getByRole('button', {name: /^Deny/}).click(); await t.page.locator('.note.ok', {hasText: 'Denied write_file'}).waitFor(); const left = (await call('GET', `/permissions/pending?agent=${agent}`)).body; assert.deepEqual(left, []);
    await t.page.locator(`[data-approval="${r1.id}"]`).count(); const again = await call('POST', `/permissions/approvals/${r1.id}/approve`); assert.equal(again.status, 400); assert.match(again.body.error, /already final/); await t.shot('or-approvals-real.png'); await call('DELETE', `/agents/${agent}?scope=global`);
  }},
  // ================= Chat =================
  {name: 'chat: Chat is in the main navigation; opening it only reads; messages need a project', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t, {skills: [SK('review')]}); await chatOpen(t); assert.equal(await t.page.locator('#view-chat').getAttribute('aria-current'), 'page'); assert.deepEqual(await t.page.locator('nav[aria-label=Views] [data-view]').evaluateAll(es => es.map(e => e.textContent.trim())).then(x => x.slice(0, 4)), ['Board', 'Plans', 'Chat', 'Queue']);
    assert.equal(st.calls.length, 0, 'opening the view sent a chat request'); assert.match(await t.page.getByRole('heading', {name: /^Chat/}).first().innerText(), /Chat/); assert.equal(await t.page.getByText('The controller handles every message').count(), 0, 'the removed chat note is back'); assert.doesNotMatch(await t.page.locator('main').innerText(), /handles every message/); assert.match(await conv(t).innerText(), /No messages yet/); await noOverflow(t); await t.shot(`ch-empty-${t.vpName}.png`);
  }},
  {name: 'chat: with no project the view says so and links to the project list', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, []) : r.continue()); await t.open({project: '', view: 'chat'}); await t.page.getByRole('heading', {name: 'No project open'}).waitFor(); assert.equal(await composer(t).count(), 0);
  }},
  {name: 'chat: a plain message goes to the controller as {project_id, record_session, profile_id, input}; the answer is shown as it came, marked as an echo, never invented', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t); await chatOpen(t); await send(t, 'hello **there**'); await conv(t).locator('.msg[data-role=assistant]').waitFor(); assert.deepEqual(st.calls.at(-1), chatBody(t, {input: 'hello **there**'}));
    assert.equal(await conv(t).locator('.msg[data-role=user]').innerText().then(x => x.includes('hello **there**')), true, 'the user message is plain text'); const a = conv(t).locator('.msg[data-role=assistant]'); assert.equal(await a.locator('strong').innerText(), 'there'); assert.equal(await a.locator('[data-echo]').count(), 1);
    assert.equal(await conv(t).locator('.msg').count(), 2, 'extra messages appeared'); assert.equal(await composer(t).inputValue(), ''); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox', 'focus left the composer'); await noOverflow(t); await t.shot(`ch-echo-${t.vpName}.png`);
  }},
  {name: 'chat: the four roles are shown: user, assistant, tool and system (actions); a tool result is its own message with the tool name and bounded output', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const long = 'x'.repeat(3000);
    const st = fakeChat(t, {respond: {
      '@read {"path":"a"}': {text: '@read {"path":"a"}\nread succeeded: first line of the file\nsecond line', commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {path: 'a'}}}]},
      '@read {"path":"big"}': {text: '@read {"path":"big"}\nread succeeded: ' + long, commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {path: 'big'}}}]}}});
    await chatOpen(t); await send(t, '@read {"path":"a"}'); const tool = conv(t).locator('.msg[data-role=tool]'); await tool.waitFor(); assert.equal(await tool.getAttribute('data-tool'), 'read'); await tool.locator('.tcall summary').click(); assert.match(await tool.innerText(), /tool[\s\S]*@read[\s\S]*succeeded[\s\S]*first line of the file\s*second line/i); assert.equal(await tool.locator('[data-tool-status]').innerText(), 'succeeded');
    assert.equal(await conv(t).locator('.msg[data-role=assistant]').count(), 1); assert.doesNotMatch(await conv(t).locator('.msg[data-role=assistant]').innerText(), /first line of the file/, 'the tool output stayed in the assistant text');
    const sys = conv(t).locator('.msg[data-role=system]'); await sys.waitFor(); assert.match(await sys.innerText(), /actions[\s\S]*applied by the controller[\s\S]*Run tool[\s\S]*@read: Read a/i);
    await send(t, '@read {"path":"big"}'); await conv(t).locator('.msg[data-role=tool]').nth(1).waitFor(); const big = conv(t).locator('.msg[data-role=tool]').nth(1); assert.ok((await big.locator('[data-tool-output]').innerText()).length <= 300, 'output shown before the row is expanded'); await big.locator('.tcall summary').click(); assert.equal((await big.locator('pre.tc-text').innerText()).trim().length, 3000, 'M7.28: the expanded row shows the whole output the controller sent');
    assert.deepEqual(await conv(t).locator('.msg').evaluateAll(es => [...new Set(es.map(e => e.dataset.role))].sort()), ['assistant', 'system', 'tool', 'user']); await t.shot(`ch-tool-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'chat: orchestrator actions are inspectable cards: goal, dispatch, create card, unknown command and an approval request each show what the controller said', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: {'/goal ship it': {text: 'Goal update requested: ship it', commands: ['/goal'], skills: [], tool_calls: [], actions: [{type: 'set_goal', data: 'ship it'}]},
      'multi': {text: 'multi', commands: [], skills: [], tool_calls: [], actions: [{type: 'dispatch'}, {type: 'create_card', data: {title: 'New idea', body: 'b', priority: 3}}, {type: 'ready_card', data: 'card-abcdef123456'}, {type: 'ask_approval', data: {id: 'ap-9999-zzzz'}}, {type: 'cancel'}, {type: 'none'}]},
      '/nope': {text: 'Unknown slash command "/nope".\nCommand /nope was not executed', commands: [], skills: [], tool_calls: [], actions: [{type: 'unknown_command', data: '/nope'}]}}});
    await chatOpen(t); await send(t, '/goal ship it'); const g = conv(t).locator('[data-action=set_goal]'); await g.waitFor(); assert.match(await g.innerText(), /Set goal[\s\S]*requested, outcome not reported[\s\S]*ship it/); assert.equal(await conv(t).locator('.msg[data-role=assistant] [data-command]').innerText(), '/goal');
    await g.locator('summary').click(); await g.getByRole('button', {name: 'Raw', exact: true}).click();
    assert.match(await g.locator('[data-raw-action]').innerText(), /"type": "set_goal"[\s\S]*"data": "ship it"/); assert.match(await g.innerText(), /does not report whether it worked/);
    await send(t, 'multi'); await conv(t).locator('[data-action=dispatch]').waitFor(); assert.deepEqual(await conv(t).locator('.msg.actions').last().locator('[data-action]').evaluateAll(es => es.map(e => e.dataset.action)), ['dispatch', 'create_card', 'ready_card', 'ask_approval', 'cancel'], 'none must be hidden and the others kept in order');
    assert.match(await conv(t).locator('[data-action=create_card]').innerText(), /New idea \(priority 3\)/); await send(t, '/nope'); const u = conv(t).locator('[data-action=unknown_command]'); await u.waitFor(); assert.match(await u.innerText(), /Unknown command[\s\S]*not executed[\s\S]*\/nope was not executed/);
    const ap = conv(t).locator('[data-action=ask_approval]'); await ap.locator('summary').click(); await ap.getByRole('button', {name: 'Open tool permissions'}).click(); await t.page.getByRole('heading', {name: 'Tool permissions'}).first().waitFor(); assert.equal(await t.page.locator('#view-settings').getAttribute('aria-current'), 'page');
  }},
  {name: 'chat: assistant Markdown is sanitised and tool output stays plain text', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const evil = '## Result\n\n- **bold** item\n\n```sh\nmake check\n```\n\n<script>window.__pwned = 1</script><img src=x onerror="window.__pwned = 2">\n\n[bad](javascript:window.__pwned=3) [ok](https://example.com/a b)';
    fakeChat(t, {respond: {'go': {text: evil + '\nread succeeded: ## tool **md** <img src=x onerror="window.__pwned = 4">', commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {}}}]}}}); await chatOpen(t); await send(t, 'go');
    const a = conv(t).locator('.msg[data-role=assistant]'); await a.locator('.md').waitFor(); assert.equal(await a.locator('h4').first().innerText(), 'Result');
    assert.equal(await a.getByRole('button', {name: 'Copy sh code'}).count(), 1);
    assert.equal(await a.locator('script, img, iframe').count(), 0); assert.deepEqual(await a.locator('a').evaluateAll(es => es.map(e => e.getAttribute('href'))), ['https://example.com/a'], 'only the plain autolinked address may be a link'); assert.equal(await a.locator('.md-badlink').count(), 1);
    const tool = conv(t).locator('.msg[data-role=tool] [data-tool-call]'); await tool.locator('summary').click();
    assert.match(await tool.locator('[data-tool-result]').innerText(), /## tool \*\*md\*\*/); assert.equal(await tool.locator('img, script, strong').count(), 0);
    await t.page.waitForTimeout(300); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
  }},
  {name: 'chat: a refused message shows the controller error as a system message; no assistant reply is made up', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {chatError: 'project prj-x does not exist'}); await chatOpen(t); await composer(t).fill('anything'); await t.page.keyboard.press('Enter'); const e = conv(t).locator('[data-chat-error]'); await e.waitFor(); assert.match(await e.innerText(), /refused this message: .*project prj-x does not exist/); assert.equal(await conv(t).locator('.msg[data-role=assistant]').count(), 0); assert.equal(await conv(t).locator('.msg[data-role=user]').count(), 1); assert.equal(await composer(t).inputValue(), 'anything', 'a refused message was dropped from the composer');
  }},
  {name: 'chat: slash commands are loaded from the controller the first time "/" is typed, listed with their descriptions, and accepted with the keyboard', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t, {skills: [SK('review')]}); await chatOpen(t); assert.ok(!st.gets.some(x => x.startsWith('commands '))); const box = composer(t); await box.click(); await box.fill('/'); const list = sugg(t, 'Slash commands'); await list.waitFor(); assert.ok(st.gets.includes('commands ' + t.data.projectId)); assert.deepEqual(st.calls, [], 'the catalog must not send a chat message');
    assert.deepEqual(await list.getByRole('option').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['/goal', '/plan', '/stop', '/status', '/skills', '/help']); assert.match(await list.getByRole('option').first().innerText(), /Set a persistent goal/); assert.equal(await box.getAttribute('aria-expanded'), 'true'); await t.shot(`ch-suggest-${t.vpName}.png`);
    const cov = await t.page.evaluate(coveredShare, '.suggest'); assert.equal(cov.ok, cov.total, 'the list is covered by ' + cov.bad.join(', ')); await box.fill('/s'); assert.deepEqual(await list.getByRole('option').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['/stop', '/status', '/skills']);
    await t.page.keyboard.press('ArrowDown'); assert.equal(await list.getByRole('option').nth(1).getAttribute('aria-selected'), 'true'); assert.equal(await box.getAttribute('aria-activedescendant'), await list.getByRole('option').nth(1).getAttribute('id')); await t.page.keyboard.press('Enter');
    assert.equal(await box.inputValue(), '/status '); assert.equal(await sugg(t, 'Slash commands').count(), 0); assert.equal(st.calls.length, 0, 'Enter accepted the suggestion and also sent the message'); await box.fill('/go'); await t.page.keyboard.press('Tab'); assert.equal(await box.inputValue(), '/goal ');
    assert.equal(await sugg(t, 'Slash commands').count(), 0, 'a suggestion list opened for the argument'); await box.fill('say /go'); assert.equal(await sugg(t, 'Slash commands').count(), 0, 'commands are only suggested at the start');
  }},
  {name: 'chat: Escape closes the suggestion list and keeps the text; Enter sends; Shift+Enter adds a line; a click chooses a suggestion', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t); await chatOpen(t); const box = composer(t); await box.fill('/pl'); await sugg(t, 'Slash commands').waitFor(); await t.page.keyboard.press('Escape'); assert.equal(await sugg(t, 'Slash commands').count(), 0); assert.equal(await box.inputValue(), '/pl'); assert.equal(await t.page.locator('#view-chat').getAttribute('aria-current'), 'page');
    await box.fill('/p'); await sugg(t, 'Slash commands').waitFor(); await sugg(t, 'Slash commands').getByRole('option', {name: /\/plan/}).click(); assert.equal(await box.inputValue(), '/plan '); await box.fill('a'); await t.page.keyboard.press('Shift+Enter'); await t.page.keyboard.type('b'); assert.equal(await box.inputValue(), 'a\nb'); assert.equal(st.calls.filter(c => c.input !== '/help').length, 0);
    await t.page.keyboard.press('Enter'); await conv(t).locator('.msg[data-role=user]').waitFor(); assert.deepEqual(st.calls.at(-1).input, 'a\nb'); await box.fill('   '); assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isDisabled(), 'Send is enabled for a blank message');
  }},
  {name: 'chat: $skill suggestions come from the project skill catalog (GET /api/extensions) plus the built-in orchestrator skill', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t, {skills: [SK('review-notes'), SK('release'), {...SK('docs'), kind: 'mcp'}]}); await chatOpen(t); assert.ok(st.gets.some(g => g === `?kind=skill&scope=project:${t.data.projectId}`), JSON.stringify(st.gets)); const box = composer(t); await box.fill('use $re'); const list = sugg(t, 'Skills'); await list.waitFor();
    assert.deepEqual(await list.getByRole('option').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['$release', '$review-notes']); await box.fill('use $'); assert.deepEqual(await list.getByRole('option').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['$orchestrator', '$release', '$review-notes']);
    await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter'); assert.equal(await box.inputValue(), 'use $release '); await box.fill('price$5'); assert.equal(await sugg(t, 'Skills').count(), 0, 'a $ inside a word opened the list'); assert.match(await t.page.locator('[data-catalog]').textContent(), /3 skills and 7 tools from the controller/);
  }},
  {name: 'chat: a failed skill or command catalog is said so and chat still works (404 and 500, mocked)', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {skillsStatus: 404}); await chatOpen(t); assert.match(await t.page.locator('main').innerText(), /Skills could not be loaded, so only the built-in skill is suggested/); await composer(t).fill('$'); assert.deepEqual(await sugg(t, 'Skills').getByRole('option').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['$orchestrator']);
    await fake(t.page).unroute(['GET /api/commands']); await fake(t.page).route(['GET /api/commands'], r => json(r, {error: 'catalog is unavailable'}, 500), {url: /\/api\/commands\?/}); await composer(t).fill('/'); await t.page.getByText(/Slash commands could not be loaded.*catalog is unavailable/).waitFor(); assert.equal(await sugg(t, 'Slash commands').count(), 0);
    await composer(t).fill('plain text'); assert.ok(!(await t.page.getByRole('button', {name: 'Send', exact: true}).isDisabled()));
  }},
  {name: 'chat: a recorded session is chosen from the loaded sessions; its transcript is read from the controller with user, assistant and system roles; the request carries session_id', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const s1 = SESS('ses-chat-1', 'Operator chat'), tr = {'ses-chat-1': [{role: 'user', text: 'hello', at}, {role: 'assistant', text: 'hello', at}, {role: 'user', text: '/goal ship', at}, {role: 'assistant', text: 'Goal update requested: ship', at}, {role: 'system', text: 'goal: ship', at}]};
    const st = fakeChat(t, {sessions: [s1, SESS('ses-chat-2', 'Other')], transcript: tr}); await chatOpen(t); assert.match(await conv(t).innerText(), /No messages yet/); await openCombo(t, 'Record in session'); assert.deepEqual((await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]), ['Operator chat', 'Other']); await t.page.locator('ul[role=listbox]').getByRole('option', {name: /Operator chat/}).click();
    await conv(t).locator('.msg[data-source=transcript]').first().waitFor(); assert.deepEqual(await conv(t).locator('.msg').evaluateAll(es => es.map(e => e.dataset.role)), ['user', 'assistant', 'user', 'assistant', 'system']); assert.equal(await conv(t).locator('.msg[data-role=assistant]').first().locator('[data-echo]').count(), 1); assert.equal(await conv(t).locator('.msg[data-role=assistant]').nth(1).locator('[data-echo]').count(), 0);
    assert.ok(st.gets.includes('transcript ses-chat-1')); await send(t, 'next'); await conv(t).locator('.msg[data-source=turn][data-role=user]').waitFor(); assert.deepEqual(st.calls.at(-1), chatBody(t, {session_id: 'ses-chat-1', input: 'next'})); assert.equal(await conv(t).locator('.msg').count(), 7);
    await t.shot(`ch-session-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'chat: Start recorded session creates an orchestrator session through the sessions endpoint and selects it (fake)', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t, {sessions: []}); let made = null; await fake(t.page).route(['POST /api/sessions'], async r => { if (r.request().method() !== 'POST') return r.fallback(); made = JSON.parse(r.request().postData()); st.sessions = [SESS('ses-new-1', 'Operator chat')]; return json(r, SESS('ses-new-1', 'Operator chat'), 201); });
    await chatOpen(t); await startRecorded(t); await t.page.waitForTimeout(400); assert.deepEqual(made, {agent: 'orchestrator', project: t.data.projectId, goal: 'Operator chat'});
  }},
  {name: 'chat: switching project clears the conversation and the selected session', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t); await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, [...t.data.projects, {id: 'prj-zzzzzzzz-9999-4999-8999-zzzzzzzzzzzz', name: 'Other project', created_at: at, directory: null, git_url: null, default_branch: null}]) : r.continue());
    await chatOpen(t); await send(t, 'in first project'); await conv(t).locator('.msg').first().waitFor(); await t.openRail(); await t.rail().locator('.proj-item', {hasText: 'Other project'}).click(); await t.page.waitForTimeout(400); assert.match(await conv(t).innerText(), /No messages yet/);
  }},
  {name: 'chat at 360px: long unbroken tool output, a long message and the suggestion list stay inside the viewport', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const wide = 'W'.repeat(400);
    fakeChat(t, {respond: {[wide]: {text: wide + '\nread succeeded: ' + wide, commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {path: wide}}}]}}}); await chatOpen(t); await send(t, wide); await conv(t).locator('.msg[data-role=tool]').waitFor(); await noOverflow(t); await composer(t).fill('/'); await sugg(t, 'Slash commands').waitFor(); await noOverflow(t);
    const m = await t.page.evaluate(() => { const c = document.querySelector('.chat'), r = c.getBoundingClientRect(); return {w: c.scrollWidth - c.clientWidth, right: r.right}; }); assert.ok(m.w <= 1 && m.right <= 361, JSON.stringify(m)); await t.shot('ch-mobile-wide.png');
  }},
  {name: 'WRITE chat on the real controller: a recorded session records the turn; /goal, /help, an unknown command, a skill and a tool run are answered by the controller and shown', writes: true, needs: ['m79', 'project'], allowResourceErrors: true, fn: async t => {
    await chatOpen(t); const sess = await startRecorded(t); await t.page.getByRole('button', {name: /^Session: Operator chat/}).waitFor();
    // M7.12: a plain message goes to a model. The scratch controller has no provider and no route, so the controller answers with an error and no reply; nothing is an echo any more.
    await send(t, 'hello controller'); await conv(t).locator('[data-model-failed]').waitFor(); assert.match(await conv(t).locator('[data-chat-model-error]').innerText(), /No usable model is configured for chat/); assert.equal(await conv(t).locator('.msg[data-role=assistant]').count(), 0); assert.equal(await conv(t).locator('[data-echo]').count(), 0);
    await send(t, '/goal ship the release'); await conv(t).locator('[data-action=set_goal]').waitFor(); await send(t, '/help'); await conv(t).locator('.msg[data-role=assistant]').nth(1).waitFor(); assert.match(await conv(t).locator('.msg[data-role=assistant]').nth(1).innerText(), /\/goal[\s\S]*\/help/); assert.equal(await conv(t).locator('.msg[data-role=assistant] [data-model-state=control]').count(), 2);
    await send(t, '/nope'); await conv(t).locator('[data-action=unknown_command]').waitFor();
    // The orchestrator prompt is not a skill. Register a project skill without granting trust or enabling it.
    const skill = uniq('chat-skill').replace(/\s/g, '-');
    const proposal = await call('POST', '/extensions', {kind: 'skill', name: skill, scope: `project:${t.data.projectId}`, source: 'path:/scratch/chat', config: {instructions: 'Check the release.'}});
    assert.equal(proposal.status, 201);
    try {
      await send(t, `use $${skill} and $missing`);
      const failed = conv(t).locator('[data-model-failed]').nth(1); await failed.waitFor();
      assert.deepEqual(await failed.locator('[data-skill]').allInnerTexts(), [`$${skill}`]);
    } finally {
      assert.ok((await call('DELETE', `/extensions/${proposal.body.id}`)).status < 300);
    }
    // The checkout must exist: a missing root fails admission before read can report a missing leaf.
    assert.ok(t.data.directory, 'Seed a checkout with SEED_DIRECTORY for the real chat read.');
    const missing = `does-not-exist-${Date.now()}`;
    await send(t, `@read ${JSON.stringify({path: missing})}`);
    const tool = conv(t).locator('.msg[data-role=tool]'); await tool.waitFor(); assert.match(await tool.innerText(), /@read[\s\S]*failed/); assert.equal(await tool.getAttribute('data-ok'), 'false');
    await tool.locator('.tcall summary').click();
    assert.match(await tool.locator('[data-tool-result]').innerText(), new RegExp(`^bad arguments: file not found: ${missing}\\. Use glob to locate the file\\.$`));
    await t.shot('ch-real.png');
    assert.equal(sess.goal, 'Operator chat'); assert.equal(sess.agent, 'orchestrator'); const tr = (await call('GET', `/sessions/${sess.id}/transcript`)).body;
    assert.ok(tr.some(m => m.role === 'user' && m.text === 'hello controller')); assert.ok(tr.some(m => m.role === 'system' && m.text === 'goal: ship the release'), 'the goal was not recorded as a system message'); assert.ok(tr.filter(m => m.role === 'user').length >= 6);
    const [restored] = await Promise.all([
      t.page.waitForResponse(r => r.url() === `${BASE}api/sessions/${sess.id}/transcript` && r.request().method() === 'GET'),
      t.page.reload()
    ]);
    assert.ok(restored.ok(), `reopen recorded transcript: HTTP ${restored.status()}`);
    await t.page.getByRole('button', {name: /^Session: Operator chat/}).waitFor();
    await conv(t).getByText('hello controller', {exact: true}).waitFor();
  }},
  // ================= Agents =================
  {name: 'agents: definition editor is a scoped modal with keyboard focus and draft protection', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await agentAuth(t, 'admin'); await agentModels(t);
    await fake(t.page).route(['GET /api/tools/catalogue'], r => json(r, ['read', 'grep'].map(name => ({name, description: name, source: {kind: 'builtin'}, input_schema: {type: 'object'}}))));
    const st = fakeAgents(t, {globals: [AG('auditor', 'm1', ['read'])]});
    await cc(t, 'Agents');
    const edit = t.page.getByRole('button', {name: 'Edit global agent auditor'});
    await edit.focus(); await edit.press('Enter');
    await t.page.getByRole('form', {name: 'Agent definition'}).waitFor();
    await t.shot(`agent-editor-${t.vpName}.png`);
    const dialog = t.page.getByRole('dialog', {name: 'Edit global agent auditor'});
    assert.ok(await dialog.isVisible(), 'Edit must open the agent definition in a named modal.');
    const definition = dialog.getByRole('form', {name: 'Agent definition'});
    assert.deepEqual(await definition.locator('fieldset > legend').allTextContents(), ['Identity & instructions', 'Model', 'Tool permissions']);
    assert.match(await dialog.getByRole('group', {name: 'Tool permissions'}).innerText(), /allowlist does not grant permission/i);
    const close = dialog.getByRole('button', {name: 'Close'}), cancel = dialog.getByRole('button', {name: 'Cancel'});
    await close.focus(); await t.page.keyboard.press('Shift+Tab'); assert.ok(await cancel.evaluate(b => b === document.activeElement));
    await t.page.keyboard.press('Tab'); assert.ok(await close.evaluate(b => b === document.activeElement));
    await pick(t, 'Agent model', /^m2 \u00b7 Agent fixture/);
    const allowlist = dialog.getByRole('combobox', {name: 'Tool allowlist'});
    await allowlist.scrollIntoViewIfNeeded();
    await t.page.waitForTimeout(200); // A pending scroll closes a newly opened list (see openCombo).
    await allowlist.click(); await allowlist.fill('grep');
    await dialog.getByRole('option', {name: /^grep\b/}).click();
    await dialog.getByRole('button', {name: 'Remove grep'}).waitFor();
    const prompt = dialog.getByLabel(/^System prompt/);
    await prompt.fill('Review this change.\n'.repeat(24));
    const bounds = await dialog.boundingBox();
    assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= t.vp.width && bounds.y >= 0 && bounds.y + bounds.height <= t.vp.height);
    assert.ok(await dialog.evaluate(d => d.scrollWidth <= d.clientWidth));
    t.page.once('dialog', d => d.dismiss()); await prompt.press('Escape');
    assert.equal(await prompt.inputValue(), 'Review this change.\n'.repeat(24));
    t.page.once('dialog', d => d.accept()); await cancel.click();
    await dialog.waitFor({state: 'detached'});
    assert.ok(await edit.evaluate(b => b === document.activeElement)); assert.deepEqual(st.calls, []);
    await edit.press('Enter'); assert.equal(await prompt.inputValue(), 'You are auditor.');
    await prompt.press('Escape'); await dialog.waitFor({state: 'detached'});
  }},
  {name: 'agents: create and edit require the correct signed-in role even when panel sign-in is optional', needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId;
    fakeAgents(t, {globals: [AG('global-worker')], projects: {[P]: [AG('project-worker', '', [], {project:P})]}});
    for (const role of [null, 'viewer', 'operator']) {
      await agentAuth(t, role, false); await cc(t, 'Agents');
      for (const scope of ['global', 'project']) {
        assert.equal(await panel(t).getByRole('button', {name: `Add ${scope} agent`, exact: true}).isEnabled(), role === 'operator');
        if (!role) { await panel(t).getByText(`Sign in as an Operator or higher for creating a ${scope} agent.`).waitFor(); assert.ok(await panel(t).locator('[data-signin-hint] [data-open-access]').first().isVisible(), 'CC-22: the sign-in hint offers Open Access'); }
        if (role === 'viewer') await explanation(panel(t), `About why creating a ${scope} agent is disabled`, /Needs the operator role/);
        // CC-6: an agent this principal cannot save opens as View, read-only, with Close instead of Save.
        const canSave = role === 'operator' && scope === 'project';
        await panel(t).getByRole('button', {name: `${canSave ? 'Edit' : 'View'} ${scope} agent ${scope}-worker`}).click();
        const dialog = t.page.getByRole('dialog');
        if (canSave) {
          assert.ok(await dialog.getByRole('button', {name: 'Save changes'}).isEnabled());
          assert.ok(await dialog.getByLabel('SOUL.md').evaluate(e => e === document.activeElement), 'CC-23: Edit focuses the first editable field');
          await dialog.getByRole('button', {name:'Cancel'}).click();
        } else {
          assert.equal(await dialog.getByRole('button', {name: 'Save changes'}).count(), 0);
          assert.ok(await dialog.getByLabel('SOUL.md').isDisabled(), 'a read-only agent has editable fields');
          await dialog.locator('[data-agent-view-only]').waitFor();
          await dialog.getByRole('button', {name:'Close', exact: true}).last().click();
        }
      }
    }
  }},
  {name: 'agents: signed-in Operator can create in either scope and edit project definitions but not global definitions, deletions, or the singleton', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId;
    await agentAuth(t, 'operator');
    const st = fakeAgents(t, {globals: [AG('existing')], projects: {[P]: [AG('local', '', [], {project: P})], other: [AG('taken', '', [], {project: 'other'})]}});
    await cc(t, 'Agents');
    assert.ok(await panel(t).getByRole('button', {name: 'Save orchestrator'}).isDisabled());
    for (const [scope, existing, path] of [['global', 'existing', '/agents/definitions/global/create'], ['project', 'local', `/projects/${P}/agents/create`]]) {
      const card = panel(t).locator(`[data-agent="${existing}"]:not([data-kind=inherited])`);
      assert.ok(await card.getByRole('button', {name: 'Delete'}).isDisabled());
      await card.getByRole('button', {name: `${scope === 'project' ? 'Edit' : 'View'} ${scope} agent ${existing}`}).click();
      const form = t.page.getByRole('dialog');
      assert.equal(await form.getByRole('button', {name: 'Save changes'}).count(), scope === 'project' ? 1 : 0);
      await form.getByRole('button', {name: scope === 'project' ? 'Cancel' : 'Close', exact: true}).last().press('Enter');
      const add = panel(t).getByRole('button', {name: `Add ${scope} agent`, exact: true});
      await add.scrollIntoViewIfNeeded();
      await t.shot(`agent-${scope}-add-${t.vpName}.png`);
      assert.ok(await add.isEnabled(), `${scope} create must be enabled for an Operator`);
      await add.focus(); await t.page.keyboard.press('Enter');
      const name = `${scope}-writer`;
      await form.getByLabel(/^Name/).fill(scope === 'project' ? 'taken' : name);
      await form.getByLabel(/^System prompt/).fill('Write release notes.');
      if (scope === 'project') {
        await form.getByRole('button', {name: 'Create agent'}).click();
        await form.getByRole('alert').filter({hasText: 'Agent name already registered'}).waitFor();
        await form.getByLabel(/^Name/).fill(name);
      }
      await noOverflow(t);
      const create = form.getByRole('button', {name: 'Create agent'});
      await create.focus(); await t.shot(`agent-${scope}-form-${t.vpName}.png`); await t.page.keyboard.press('Enter');
      await panel(t).locator(`[data-agent="${name}"][data-kind="${scope}"]`).waitFor();
      assert.deepEqual(st.calls.at(-1), {m: 'POST', path, body: {name, soul_md: '', system_prompt: 'Write release notes.', model: '', tool_allow: [], scope: scope === 'project' ? {project: P} : 'global'}});
      // An Operator cannot edit a global agent, so after create the dialog turns read-only (CC-6).
      await t.page.getByRole('dialog', {name: `${scope === 'project' ? 'Edit' : 'View'} ${scope} agent ${name}`}).getByRole('button', {name: scope === 'project' ? 'Cancel' : 'Close', exact: true}).last().click();
    }
  }},
  {name: 'agents: the orchestrator is a separate singleton; global agents, project agents and inherited agents are three separate lists', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeAgents(t, {globals: [AG('auditor', 'a-model', ['read']), AG('planner')], projects: {[t.data.projectId]: [AG('auditor', 'project-model', ['read', 'write'], {project: t.data.projectId}), AG('local-helper', '', [], {project: t.data.projectId})]}}); await cc(t, 'Agents');
    const orch = panel(t).locator('section[aria-labelledby=ao-h]'); await orch.getByRole('form', {name: 'Orchestrator'}).waitFor(); assert.match(await orch.innerText(), /single, not a named agent/); assert.equal(await orch.locator('[data-agent]').count(), 0);
    await explanation(orch, 'About the default orchestrator', /not in the global or project lists/);
    const glob = panel(t).locator('section[aria-labelledby=ag-h]'); await glob.locator('[data-agent]').first().waitFor(); assert.deepEqual(await glob.locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent)), ['auditor', 'planner']);
    const proj = panel(t).locator('section[aria-labelledby=ap-h]'); await proj.locator('[data-agent]').first().waitFor(); assert.deepEqual(await proj.getByRole('list', {name: 'Project agents'}).locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent + ':' + e.dataset.kind)), ['auditor:override', 'local-helper:project']); assert.deepEqual(await proj.getByRole('list', {name: 'Inherited agents'}).locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent)), ['planner']);
    assert.match(await proj.locator('[data-agent=auditor][data-kind=override]').innerText(), /overrides global[\s\S]*model project-model/); assert.equal(await proj.locator('[data-kind=project] [data-override]').count(), 0, 'a project-only agent is marked as an override'); assert.equal(await proj.getByRole('list', {name: 'Inherited agents'}).getByRole('button').count(), 0, 'inherited agents are editable here');
    assert.match(await proj.getByRole('list', {name: 'Inherited agents'}).innerText(), /Edit it under Global agents/); await noOverflow(t); await t.shot(`or-agents-${t.vpName}.png`);
  }},
  {name: 'agents: the project is chosen from the loaded projects; switching it reloads that project\'s agents (project ids are never typed)', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const other = 'prj-oooooooo-1111-4111-8111-oooooooooooo'; await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, [...t.data.projects, {id: other, name: 'Other project', created_at: at, directory: null, git_url: null, default_branch: null}]) : r.continue());
    fakeAgents(t, {globals: [AG('auditor')], projects: {[t.data.projectId]: [AG('mine', '', [], {project: t.data.projectId})], [other]: [AG('theirs', '', [], {project: other})]}}); await cc(t, 'Agents'); const proj = panel(t).locator('section[aria-labelledby=ap-h]'); await proj.locator('[data-agent=mine]').waitFor();
    assert.equal(await proj.locator('input:not([role=combobox])').count(), 0, 'a typed project field exists'); await pick(t, 'Project', /Other project/); await proj.locator('[data-agent=theirs]').waitFor(); assert.equal(await proj.locator('[data-agent=mine]').count(), 0);
  }},
  ...['create', 'edit'].map(mode => ({name: `agents: project ${mode} keeps its target if the background project changes`, needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const original = t.data.projectId, other = 'prj-other-target';
    await agentAuth(t, 'admin');
    await fake(t.page).route(['GET /api/projects'], r => json(r, [...t.data.projects, {id: other, name: 'Other target', created_at: at, directory: null, git_url: null, default_branch: null}]));
    const st = fakeAgents(t, {projects: {[original]: [AG('mine', '', [], {project: original})]}});
    await cc(t, 'Agents');
    await t.page.getByRole('button', {name: mode === 'edit' ? 'Edit project agent mine' : 'Add project agent'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.getByLabel(/^System prompt/).fill('Only update the original project.');
    // The modal makes the background inert. Simulate an out-of-band scope change through the real project picker.
    const project = t.page.locator('section[aria-labelledby=ap-h] input[role=combobox]');
    await project.dispatchEvent('keydown', {key: 'ArrowDown'});
    await project.evaluate(input => input.value = 'Other target');
    await project.dispatchEvent('input');
    await t.page.locator('[role=listbox] [role=option]').filter({hasText: 'Other target'}).dispatchEvent('click');
    await t.page.waitForFunction(() => document.querySelector('section[aria-labelledby=ap-h] input[role=combobox]')?.value === 'Other target');
    const caption = await dialog.innerText();
    if (mode === 'create') {
      await dialog.getByLabel(/^Name/).fill('mine');
      assert.match(await dialog.innerText(), /This project already has an agent with this name/);
      await dialog.getByLabel(/^Name/).fill('new-agent');
    }
    await dialog.getByRole('button', {name: mode === 'edit' ? 'Save changes' : 'Create agent'}).click();
    if (mode === 'create') await t.page.getByRole('dialog', {name: 'Edit project agent new-agent'}).getByRole('button', {name: 'Cancel'}).click();
    await dialog.waitFor({state: 'detached'});
    assert.equal(st.calls.at(-1).path, `/projects/${original}/agents${mode === 'create' ? '/create' : ''}`);
    assert.deepEqual(st.calls.at(-1).body.scope, {project: original});
    assert.ok(!caption.includes('Defined in Other target.'));
  }})),
  {name: 'agents: add a global agent; reject duplicate names; edit without deletion; confirm explicit deletion', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    await agentAuth(t, 'admin');
    await agentModels(t);
    const st = fakeAgents(t, {globals: [AG('auditor', 'm1', ['read'])]}); await cc(t, 'Agents'); const glob = panel(t).locator('section[aria-labelledby=ag-h]'); await glob.locator('[data-agent=auditor]').waitFor();
    await glob.getByRole('button', {name: 'Add global agent'}).click(); const form = t.page.getByRole('dialog'); await form.getByLabel(/^Name/).fill('auditor'); assert.match(await form.innerText(), /A global agent with this name exists/); assert.ok(await form.getByRole('button', {name: 'Create agent'}).isDisabled());
    await form.getByLabel(/^Name/).fill('bad name'); assert.match(await form.innerText(), /Use letters, digits/); assert.ok(await form.getByRole('button', {name: 'Create agent'}).isDisabled()); await form.getByLabel(/^Name/).fill('writer'); await pick(t, 'Agent model', /^w-1 \u00b7 Agent fixture/); await form.getByLabel('SOUL.md').fill('# Writer'); await form.getByLabel(/^System prompt/).fill('Write.'); await form.getByLabel(/Tool allowlist/).fill('read, write');
    await form.getByRole('button', {name: 'Create agent'}).click(); await t.page.locator('.note.ok', {hasText: 'Global agent writer saved.'}).waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/agents/definitions/global/create', body: {name: 'writer', soul_md: '# Writer', system_prompt: 'Write.', model: 'prv-agent-fixture/w-1', tool_allow: ['read', 'write'], scope: 'global'}});
    await t.page.getByRole('dialog', {name: 'Edit global agent writer'}).getByRole('button', {name: 'Cancel'}).click();
    await glob.getByRole('button', {name: 'Edit global agent auditor'}).click(); assert.equal(await form.getByLabel(/^Name/).getAttribute('aria-readonly'), 'true'); await pick(t, 'Agent model', /^m2 \u00b7 Agent fixture/); await form.getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Global agent auditor saved.'}).waitFor();
    assert.deepEqual(st.calls.slice(1), [{m: 'PATCH', path: '/agents/definitions', body: AG('auditor', 'prv-agent-fixture/m2', ['read'])}]);
    const card = glob.locator('[data-agent=writer]'); await card.getByRole('button', {name: 'Delete'}).click(); assert.equal(st.calls.filter(c => c.m === 'DELETE').length, 0, 'deleted without the second click'); await card.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Global agent writer removed.'}).waitFor(); assert.equal(await glob.locator('[data-agent=writer]').count(), 0);
  }},
  {name: 'agents: a refused edit leaves the saved definition intact and retains the draft without compensating writes', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    await agentAuth(t, 'admin');
    await agentModels(t);
    const st = fakeAgents(t, {globals: [AG('auditor', 'keep-me', ['read'])], patchError: 'invalid agent definition'}); await cc(t, 'Agents'); const glob = panel(t).locator('section[aria-labelledby=ag-h]'); await glob.locator('[data-agent=auditor]').waitFor();
    await glob.getByRole('button', {name: 'Edit global agent auditor'}).click(); const af = t.page.getByRole('dialog'); await pick(t, 'Agent model', /^new \u00b7 Agent fixture/); await af.getByRole('button', {name: 'Save changes'}).click(); await af.getByRole('alert').filter({hasText: 'invalid agent definition'}).waitFor(); assert.equal(await af.getByRole('combobox', {name: 'Agent model'}).inputValue(), 'new \u00b7 Agent fixture');
    assert.deepEqual(st.calls.map(c => c.m), ['PATCH']); assert.deepEqual(st.globals, [AG('auditor', 'keep-me', ['read'])]);
  }},
  {name: 'agents: project creation rejects a global name; deleting a legacy override restores the inherited global agent', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    await agentAuth(t, 'admin');
    const P = t.data.projectId, st = fakeAgents(t, {globals: [AG('auditor', 'g-model', ['read'])], projects: {[P]: [AG('auditor', 'p-model', [], {project: P})]}}); await cc(t, 'Agents'); const proj = panel(t).locator('section[aria-labelledby=ap-h]');
    await proj.getByRole('button', {name: 'Add project agent'}).click(); const form = t.page.getByRole('dialog'); await form.getByLabel(/^Name/).fill('auditor'); await form.getByLabel(/^System prompt/).fill('Audit.');
    assert.match(await form.innerText(), /A global agent with this name exists/); assert.ok(await form.getByRole('button', {name: 'Create agent'}).isDisabled()); t.page.once('dialog', d => d.accept()); await form.getByRole('button', {name: 'Cancel'}).click();
    const ov = proj.locator('[data-agent=auditor][data-kind=override]'); await ov.waitFor(); assert.equal(await proj.getByRole('list', {name: 'Inherited agents'}).locator('[data-agent=auditor]').count(), 0, 'the overridden global agent is still listed as inherited'); assert.match(await proj.innerText(), /Every global agent is overridden in this project/); await t.shot('or-override.png');
    await ov.getByRole('button', {name: 'Delete'}).click(); await ov.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Project agent auditor removed.'}).waitFor(); assert.equal(st.calls.at(-1).path, `/agents/auditor?scope=${P}`); await proj.getByRole('list', {name: 'Inherited agents'}).locator('[data-agent=auditor]').waitFor();
  }},
  {name: 'agents: editing a project agent keeps its name and replaces its definition; the orchestrator form saves through PUT /agents/global', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    await agentAuth(t, 'admin');
    await agentModels(t);
    const P = t.data.projectId, local = {...AG('local-helper', 'old', [], {project:P}), planner_model:{route:'architect'}, editor_model:{provider_id:'fixture', model:'editor-model'}};
    const st = fakeAgents(t, {projects: {[P]: [local]}}); await cc(t, 'Agents'); const proj = panel(t).locator('section[aria-labelledby=ap-h]'); await proj.locator('[data-agent=local-helper]').waitFor();
    await proj.getByRole('button', {name: 'Edit project agent local-helper'}).click(); const f = t.page.getByRole('dialog'); assert.equal(await t.combo('Agent model').inputValue(), 'old'); await pick(t, 'Agent model', /^new \u00b7 Agent fixture/); await f.getByRole('button', {name: 'Save changes'}).click(); await t.page.locator('.note.ok', {hasText: 'Project agent local-helper saved.'}).waitFor(); assert.deepEqual(st.calls, [{m:'PATCH', path:`/projects/${P}/agents`, body:{...local, model:'prv-agent-fixture/new'}}]);
    const o = panel(t).getByRole('form', {name: 'Orchestrator'}); await pick(t, 'Orchestrator model', /^orch-model \u00b7 Agent fixture/); await o.getByRole('button', {name: 'Save orchestrator'}).click(); await t.page.locator('.note.ok', {hasText: 'Orchestrator saved.'}).waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'PUT', path: '/agents/global', body: {...defOrch, model: 'prv-agent-fixture/orch-model', tool_allow: []}});
  }},
  {name: 'agents: orchestrator reset requires confirmation and reloads the built-in prompt', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    const st = fakeAgents(t, {orch: {...defOrch, system_prompt: 'Saved custom prompt.'}});
    await fake(t.page).route(['POST /api/agents/global/reset'], r => {
      st.calls.push({m: r.request().method(), path: '/agents/global/reset'});
      st.orch = null;
      return json(r, {...defOrch, is_default: true});
    });
    await cc(t, 'Agents');
    const o = panel(t).getByRole('form', {name: 'Orchestrator'});
    assert.equal(await o.getByLabel('System prompt').inputValue(), 'Saved custom prompt.');
    await o.getByRole('button', {name: 'Reset to default'}).click();
    assert.deepEqual(st.calls, []);
    await o.getByRole('button', {name: 'Confirm reset'}).click();
    await t.page.locator('.note.ok', {hasText: 'Orchestrator reset to default.'}).waitFor();
    assert.deepEqual(st.calls, [{m: 'POST', path: '/agents/global/reset'}]);
    assert.equal(await o.getByLabel('System prompt').inputValue(), defOrch.system_prompt);
    assert.equal(await o.getByRole('button', {name: 'Reset to default'}).count(), 0);
  }},
  {name: 'agents: failed reads are visible per section; an old controller (404) is named (mocked)', allowResourceErrors: true, noWaitRows: true, needs: ['project'], fn: async t => {
    await fake(t.page).route(['GET /api/agents/definitions/global', 'POST /api/agents/definitions/global'], r => json(r, {error: 'not found'}, 404)); await fake(t.page).route(['GET /api/projects/{project}/agents', 'POST /api/projects/{project}/agents'], r => json(r, {error: 'database is locked'}, 500)); await cc(t, 'Agents');
    await t.page.locator('section[aria-labelledby=ag-h] .note.bad').waitFor(); assert.match(await t.page.locator('section[aria-labelledby=ag-h] .note.bad').innerText(), /no global agent endpoint \(HTTP 404\)/); await t.page.locator('section[aria-labelledby=ap-h] .note.bad').waitFor(); assert.match(await t.page.locator('section[aria-labelledby=ap-h] .note.bad').innerText(), /could not be read[\s\S]*database is locked/);
  }},
  {name: 'agents on the real controller: the seeded global agent, its project override, the project-only agent and the inherited one are grouped correctly', needs: ['m79', 'seed79', 'project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await cc(t, 'Agents'); const glob = panel(t).locator('section[aria-labelledby=ag-h]'); await glob.locator('[data-agent]').first().waitFor(); const names = await glob.locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent)); assert.ok(names.includes('auditor') && names.includes('planner'), names.join());
    const proj = panel(t).locator('section[aria-labelledby=ap-h]'); await proj.locator('[data-agent]').first().waitFor(); const own = await proj.getByRole('list', {name: 'Project agents'}).locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent + ':' + e.dataset.kind)); assert.ok(own.includes('auditor:override') && own.includes('local-helper:project'), own.join());
    assert.match(await proj.locator('[data-agent=auditor][data-kind=override]').innerText(), /project-audit-model/); assert.ok((await proj.getByRole('list', {name: 'Inherited agents'}).locator('[data-agent]').evaluateAll(es => es.map(e => e.dataset.agent))).includes('planner')); await t.shot('or-agents-real.png');
  }},
  {name: 'WRITE agents on an optional-sign-in scratch controller: deleting a legacy override restores inheritance; anonymous edit is disabled', writes: true, needs: ['m79', 'project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await agentModels(t);
    const name = uniq('scope-agent').replace(/\s/g, '-'), P = t.data.projectId;
    assert.equal((await call('POST', '/agents/definitions/global', AG(name, 'g-model'))).status, 201);
    assert.equal((await call('POST', `/projects/${P}/agents`, AG(name, 'p-model', [], {project: P}))).status, 201);
    await cc(t, 'Agents'); const glob = panel(t).locator('section[aria-labelledby=ag-h]'), proj = panel(t).locator('section[aria-labelledby=ap-h]');
    const ov = proj.locator(`[data-agent="${name}"][data-kind=override]`); await ov.waitFor(); assert.match(await ov.innerText(), /p-model/); assert.equal((await call('GET', `/projects/${P}/agents`)).body.find(a => a.name === name).scope.project, P, 'the server did not force project scope');
    await t.shot('or-override-real.png'); await ov.getByRole('button', {name: 'Delete'}).click(); await ov.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'Project agent'}).waitFor(); await proj.getByRole('list', {name: 'Inherited agents'}).locator(`[data-agent="${name}"]`).waitFor();
    assert.equal(await glob.getByRole('button', {name: `Edit global agent ${name}`}).count(), 0);
    await glob.getByRole('button', {name: `View global agent ${name}`}).click();
    const f = t.page.getByRole('dialog'); await f.locator('[data-agent-view-only]').waitFor();
    assert.ok(await f.getByLabel('SOUL.md').isDisabled());
    assert.equal(await f.getByRole('button', {name: 'Save changes'}).count(), 0);
    await f.getByRole('button', {name: 'Close', exact: true}).last().click();
    assert.equal((await call('GET', '/agents/definitions/global')).body.find(a => a.name === name).model, 'g-model'); const card = glob.locator(`[data-agent="${name}"]`); await card.getByRole('button', {name: 'Delete'}).click(); await card.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: 'removed'}).first().waitFor();
    assert.equal((await call('GET', '/agents/definitions/global')).body.some(a => a.name === name), false);
  }}
]);
SUITE.helpers = {chatBody, headControl, addProvider, reveal, modelPop, sessionPop, startRecorded, fakeAgents, agentAuth, fakeProviders, PV, PRESETS, defOrch, BLOB, fakeChat, fakePerm, SESS, SK, TOOLS, composer, conv, chatOpen, send, sugg, details, draftSaved, openCombo, pick, noOverflow, cc, panel, call, HELP};
module.exports = SUITE;
