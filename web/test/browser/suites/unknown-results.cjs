// A write that gets no answer can be complete in the controller. Each view says that the result is not known, reads the state again, keeps what the
// user entered and sends nothing again. A refusal keeps its own words. All answers are mocked, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow, cc} = H;
const fake = t => controller(t.page, 'unknown-results');

const at = '2026-12-01T10:00:00Z', TEXT = 'typed-sentinel-52c';
const spec = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
const FALSE_CLAIM = /not (sent|saved|recorded)|refused|did not stop/i;
async function unknown(t, note, shot) {
  await note.waitFor({timeout: 8000}); const text = await note.innerText();
  assert.match(text, /^Result not known\. \S/); assert.match(text, /[Cc]heck/); assert.doesNotMatch(text, FALSE_CLAIM);
  await show(note); await noOverflow(t); await t.shot(`${shot}-${t.vpName}.png`);
}

const STREAM = () => {
  const real = window.fetch.bind(window), enc = new TextEncoder();
  window.__sse = {calls: 0, ctl: null, lost: false, send: (name, data) => window.__sse.ctl.enqueue(enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`))};
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls++;
    if (window.__sse.lost) return Promise.reject(new TypeError('network error'));
    return Promise.resolve(new Response(new ReadableStream({start(c) { window.__sse.ctl = c; }}), {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const DONE = text => ({text, model: 'local:small', thinking: null, tool_calls: [], actions: [], commands: [], skills: []});
async function ask(t) {
  await t.page.addInitScript(STREAM); H.fakeChat(t); await chatOpen(t);
  await composer(t).fill('go'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => window.__sse.ctl);
}

module.exports = suite('unknown-results', [
  {...spec, name: 'a question without an answer from the controller: the result is not known, the state is read again and the text stays', fn: async t => {
    const row = {id: 'intr-1', kind: 'question', state: 'pending', answer: null, summary: null, card_id: null, session_id: null, project_id: t.data.projectId, agent: 'orchestrator', created_at: at, answered_at: null,
      payload: {questions: [{question: 'Which name?', header: 'Name', options: []}]}}, posts = []; let reads = 0, refuse = false;
    await fake(t).route(['GET /api/interactions'], r => json(r, row.state === 'pending' ? [row] : []));
    await fake(t).route(['GET /api/interactions/{id}'], r => { reads++; return json(r, row); });
    await fake(t).route(['POST /api/interactions/{id}/answer'], r => { posts.push(r.request().postDataJSON()); return refuse ? json(r, {error: 'the answer is too long'}, 400) : r.abort('connectionreset'); });
    await ask(t); await ev(t, 'interaction', {id: row.id, kind: row.kind, payload: row.payload});
    const c = conv(t).locator('[data-interaction="intr-1"]'), text = c.locator('[data-ia-text]'), err = c.locator('[data-ia-error]'); await text.fill(TEXT);
    const n = reads; await c.locator('[data-ia-send]').click(); await unknown(t, err, 'unknown-question');
    assert.equal(posts.length, 1); assert.ok(reads > n, 'the state was not read again'); assert.equal(await text.inputValue(), TEXT); assert.match(await err.innerText(), /still shows this request as waiting/);
    // A refusal keeps its words.
    refuse = true; await c.locator('[data-ia-send]').click(); await err.filter({hasText: 'Not sent: the answer is too long'}).waitFor(); assert.equal(await text.inputValue(), TEXT);
    // The answer did arrive: the check shows it and the note goes.
    refuse = false; await c.locator('[data-ia-send]').click(); const check = err.getByRole('button', {name: 'Check the state'}); await check.waitFor();
    Object.assign(row, {state: 'answered', answer: posts.at(-1).answer, answered_at: at});
    await check.press('Enter'); await c.locator('[data-ia-answers]').waitFor(); assert.equal(await err.count(), 0); assert.equal(posts.length, 3);
  }},
  {...spec, name: 'a button of an interface block without an answer: the result is not known and the choices stay', fn: async t => {
    await ask(t); const text = '```openui-lang\nroot = Stack([Input("notes", "Notes", "type here"), Button("Accept", "primary", "yes")])\n```';
    await ev(t, 'done', DONE(text)); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    const b = conv(t).locator('.oui').first(); await b.getByLabel('Notes').fill(TEXT); await t.page.evaluate(() => { window.__sse.lost = true; });
    await b.getByRole('button', {name: 'Accept'}).click(); await unknown(t, b.locator('[data-openui-send-error]'), 'unknown-block');
    assert.equal(await b.getByLabel('Notes').inputValue(), TEXT); assert.equal(await b.locator('[data-openui-sent]').count(), 0); assert.equal(await t.page.evaluate(() => window.__sse.calls), 2);
  }},
  {...spec, name: 'a chat approval without an answer: the result is not known and the card says if the request still waits', fn: async t => {
    let pending = [{id: 'apr-1', agent: 'orchestrator', tool: 'bash', arguments_hash: 'sha256:aaaa', state: 'pending', created_at: at}], posts = 0;
    await ask(t);
    await fake(t).route(['GET /api/permissions/pending'], r => json(r, pending));
    await fake(t).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => { posts++; return r.abort('connectionreset'); });
    await ev(t, 'approval', {id: 'c1', name: 'bash', request_id: 'apr-1', arguments: {command: 'ls'}});
    const c = conv(t).locator('[data-chat-approval="apr-1"]'), err = c.locator('[data-decision-error]'); await c.waitFor();
    await c.locator('[data-approve]').click(); await err.filter({hasText: 'still shows this request as waiting'}).waitFor({timeout: 8000}).catch(() => {}); await unknown(t, err, 'unknown-approval');
    assert.match(await err.innerText(), /still shows this request as waiting/); assert.equal(posts, 1);
    pending = []; await c.locator('[data-deny]').click(); await err.filter({hasText: 'does not wait for a decision any more'}).waitFor(); assert.equal(posts, 2);
  }},
  {...spec, name: 'a stop without an answer is not shown as a refusal', fn: async t => {
    await ask(t); await fake(t).route(['POST /api/sessions/{session}/inject'], r => r.abort('connectionreset'));
    await ev(t, 'session_started', {session_id: 'ses-52c'}); await ev(t, 'delta', 'Partial answer.'); await conv(t).getByText('Partial answer.').waitFor();
    await t.page.locator('[data-stop]').click(); await unknown(t, t.page.locator('[data-stop-error]'), 'unknown-stop');
  }},
  {...spec, name: 'Tool permissions: a decision without an answer names the request, and the list is read again', fn: async t => {
    const st = H.fakePerm(t, {pending: [{id: 'ap-1', agent: 'reviewer', tool: 'bash', arguments_hash: 'sha256:aaaa', state: 'pending', created_at: at}]}); let posts = 0;
    await fake(t).route(['POST /api/permissions/approvals/{id}/deny'], r => { posts++; return r.abort('connectionreset'); });
    await cc(t, 'Tool permissions'); await t.page.locator('[data-approval]').waitFor(); const n = st.gets;
    await t.page.getByRole('button', {name: 'Deny bash for reviewer'}).click(); const err = t.page.locator('[data-decide-error]'); await err.waitFor(); await t.page.waitForTimeout(300);
    await unknown(t, err, 'unknown-permission'); assert.match(await err.innerText(), /Deny bash for reviewer/); assert.ok(st.gets > n); assert.equal(posts, 1);
  }},
  {...spec, name: 'a configuration save without an answer keeps the text and compares it with the saved configuration', fn: async t => {
    const row = {id: 'ext-1', kind: 'mcp', name: 'Server 1', source: 'mcp-registry:acme/srv-1', scope: 'user', status: 'enabled', trusted: true, note: 'ok', installed_at: at, config: {command: 'npx', args: ['x'], env_names: [], tools: [], access: {}}}, puts = []; let store = false;
    await fake(t).route(['GET /api/mcp'], r => json(r, [row]));
    await fake(t).route(['PUT /api/extensions/{id}/config'], r => { puts.push(r.request().postDataJSON()); if (store) row.config = puts.at(-1).config; return r.abort('connectionreset'); });
    await t.open({view: 'mcp'}); await t.page.locator('[data-rec="ext-1"]').getByRole('button', {name: 'Edit configuration'}).click();
    const f = t.page.locator('[data-config-form]'), box = f.locator('[data-config-text]'), text = JSON.stringify({command: TEXT, args: ['y'], env_names: [], tools: [], access: {}});
    await box.fill(text); await f.getByRole('button', {name: 'Save configuration'}).click(); const err = f.locator('[data-config-error]'); await err.waitFor(); await t.page.waitForTimeout(300);
    await unknown(t, err, 'unknown-config'); assert.match(await err.innerText(), /not the text in the box yet/); assert.equal(await f.locator('[data-config-hint]').innerText(), 'Valid.'); assert.equal(await box.inputValue(), text); assert.equal(puts.length, 1);
    store = true; await f.getByRole('button', {name: 'Save configuration'}).click(); const found = f.locator('[data-config-found]'); await found.waitFor(); assert.equal(await err.count(), 0); assert.equal(await box.inputValue(), text); assert.equal(puts.length, 2);
    await show(found); await noOverflow(t); await t.shot(`unknown-config-found-${t.vpName}.png`);
  }},
  {...spec, name: 'Providers: a test and a model refresh without an answer do not say that they failed', fn: async t => {
    let posts = 0, refuse = false;
    await H.agentAuth(t, 'admin'); H.fakeAgents(t);
    await fake(t).route(['GET /api/providers'], r => json(r, [{id: 'prv-52c', name: 'Main', kind: 'local', protocol: 'openai', model: 'big', endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'none'}, models: ['big'], enabled: true}]));
    await fake(t).json('GET /api/providers/{id}/auth', {status: 'not_required'});
    await fake(t).json('GET /api/model-routes', [{key: 'worker', project_id: null, primary: {provider_id: 'prv-52c', model: 'big'}, fallbacks: []}]);
    await fake(t).route(['POST /api/providers/{id}/test', 'POST /api/providers/{id}/models/refresh'], r => { posts++; return refuse ? json(r, {error: 'the endpoint is not allowed'}, 400) : r.abort('connectionreset'); });
    await cc(t, 'Providers'); const card = t.page.locator('[data-provider="prv-52c"]'), test = card.getByRole('button', {name: 'Test provider Main'}), again = card.getByRole('button', {name: 'Refresh the models of Main'});
    await test.click(); await unknown(t, card.locator('[data-test-failed]'), 'unknown-provider-test'); await again.click(); await unknown(t, card.locator('[data-refresh-error]'), 'unknown-provider-refresh');
    assert.doesNotMatch(await card.innerText(), /failed|could not/i); assert.equal(posts, 2);
    refuse = true; await test.click(); await card.locator('[data-test-failed]').filter({hasText: 'Test failed. the endpoint is not allowed'}).waitFor();
    // The same refresh in the form of a model route.
    refuse = false; await cc(t, 'Agents'); await t.page.getByRole('button', {name: 'Edit the route for worker'}).click(); const form = t.page.locator('#mr-form'), note = form.locator('[data-refresh-note]');
    await form.getByRole('button', {name: 'Refresh the models of Main'}).click(); await unknown(t, note, 'unknown-route-refresh'); assert.doesNotMatch(await note.innerText(), /failed/i);
  }},
  {...spec, name: 'an MCP connection test without an answer does not say that it failed', fn: async t => {
    await fake(t).json('GET /api/mcp', [{id: 'ext-1', kind: 'mcp', name: 'Server 1', source: 'manual', scope: 'user', status: 'enabled', trusted: true, note: 'ok', installed_at: at, config: {command: 'npx', args: ['x'], env_names: [], tools: [], access: {}}}]);
    await fake(t).route(['POST /api/mcp/{id}/connect'], r => r.abort('connectionreset'));
    await t.open({view: 'mcp'}); await t.page.locator('[data-connect]').click(); const note = t.page.locator('[data-connect-error]'); await unknown(t, note, 'unknown-connect'); assert.doesNotMatch(await note.innerText(), /failed/i);
  }},
  {...spec, name: 'a chat message that only a proxy answered is not shown as refused', viewports: ['desktop'], fn: async t => {
    await t.page.addInitScript(() => { const real = window.fetch.bind(window); window.fetch = (url, o) => (String(url).endsWith('/api/chat/stream') ? Promise.resolve(new Response('<h1>Bad gateway</h1>', {status: 502})) : real(url, o)); });
    H.fakeChat(t); await chatOpen(t); await composer(t).fill('go'); await t.page.keyboard.press('Enter');
    await conv(t).locator('[data-chat-unknown]').waitFor({timeout: 5000}); assert.equal(await conv(t).locator('[data-chat-error]').count(), 0); await t.shot('unknown-chat-proxy.png');
  }},
]);
