// M7.22: agent model selects, the chat route switcher, queued work on Providers and the card auto-run control. Writes are MOCKED with page.route, so
// the read-only pass sends nothing to the controller; the "live read-only" tests read the real endpoints only.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm722');
const {json, light} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const P1 = {id: 'prv-m1', name: 'Main', kind: 'hosted', model: 'big-1', models: ['big-1', 'small-2', 'capability:vision'], endpoint: 'https://m.example/v1', protocol: 'openai', auth: {type: 'env', var: 'M'}, enabled: true};
const P2 = {id: 'prv-m2', name: 'Spare', kind: 'local', model: 'tiny-3', models: ['tiny-3'], endpoint: 'http://127.0.0.1:9/v1', protocol: 'openai', auth: {type: 'none'}, enabled: true};
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const provs = (t, list, status = 200) => fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], r => r.request().url().endsWith('/auth') ? json(r, {status: 'present'}) : status === 200 ? json(r, list) : json(r, {error: 'providers store is locked'}, status), {url: /\/api\/providers(\/[^/]+\/auth)?$/});
const options = t => t.page.locator('ul[role=listbox] [role=option] .o-l').allInnerTexts();
const routeModel = 'Model of the chat route orchestrator';
async function openRouteCombo(t) {
  await H.modelPop(t);
  // Opening the popover focuses the per-message model and opens its list.
  // Dismiss that list before clicking the route model below it.
  const messageModel = t.combo('Model for this chat');
  if (await messageModel.getAttribute('aria-expanded') === 'true') await messageModel.press('Escape');
  await t.combo(routeModel).click();
  return t.page.getByRole('listbox', {name: routeModel, exact: true});
}
async function pickRoute(t, name) {
  const list = await openRouteCombo(t);
  await list.getByRole('option', {name}).click();
}

function fakeRoutes(t, seed, {postError = '', readBack = null} = {}) {
  const st = {list: seed.map(r => JSON.parse(JSON.stringify(r))), calls: []};
  fake(t.page).route(['GET /api/model-routes', 'POST /api/model-routes', 'GET /api/model-routes/{key}'], r => {
    const req = r.request(), m = req.method(), key = decodeURIComponent(new URL(req.url()).pathname.split('/')[3] ?? '');
    if (m === 'GET' && !key) return json(r, st.list);
    if (m === 'GET') { const x = st.list.find(y => y.key === key); return x ? json(r, readBack ?? x) : json(r, {error: `not found: ${key}`}, 404); }
    const body = JSON.parse(req.postData() || '{}'); st.calls.push({m, body});
    if (postError) return json(r, {error: postError}, 400);
    st.list = [...st.list.filter(y => y.key !== body.key), body]; return json(r, body, 201);
  });
  return st;
}

function fakeQueue(t, depths, {status = 200, drain = {ran: 2, failed: 1}, drainStatus = 200} = {}) {
  const st = {depths, gets: 0, drains: 0};
  fake(t.page).route(['GET /api/queue', 'POST /api/queue/drain'], r => {
    const m = r.request().method();
    if (m === 'GET') { st.gets++; return status === 200 ? json(r, st.depths) : json(r, {error: 'queue store unavailable'}, status); }
    st.drains++; if (drainStatus !== 200) return json(r, {error: 'drain refused'}, drainStatus);
    st.depths = []; return json(r, drain);
  }, {url: /\/api\/queue(\/drain)?$/});
  return st;
}

// A card the auto-run control is offered for, from the live board.
const runnable = t => t.data.cards.find(c => !['done', 'canceled', 'archived', 'plan_ready', 'running', 'review'].includes(c.status));
function fakeAutoRun(t, card, outcome, {status = 200} = {}) {
  const st = {calls: [], card: {...card}};
  fake(t.page).route(['POST /api/cards/{card}/auto-run'], r => {
    st.calls.push({url: r.request().url(), body: JSON.parse(r.request().postData() || '{}')});
    if (status !== 200) return json(r, {error: 'the project has no enrolled directory'}, status);
    st.card.status = outcome.card_state; return json(r, {card_id: card.id, ...outcome});
  });
  // The detail read after the run follows the mocked state, as the controller would.
  fake(t.page).route(['GET /api/cards/{card}'], r => r.request().method() === 'GET' ? json(r, st.card) : r.continue(), {url: new RegExp(`/api/cards/${card.id}$`)});
  return st;
}
const openCard = async t => { const c = runnable(t); if (!c) throw new Skip('the controller has no card that can be run'); await t.open({view: 'board'}); await t.openDrawer(c.title); return c; };
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});

module.exports = suite('m722', [
  // ---------- 1. agent model select ----------
  {name: 'm722 agents: the orchestrator and agent model fields are searchable selects of provider models, never text inputs; saving sends the provider ID and the model', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await H.agentAuth(t, 'admin'); provs(t, [P1, P2]); fakeRoutes(t, []); const st = H.fakeAgents(t); await H.cc(t, 'Agents');
    const c = t.combo('Orchestrator model'); await c.waitFor(); assert.equal(await t.page.getByRole('textbox', {name: /^Model/}).count(), 0, 'a typed model field remains');
    await H.openCombo(t, 'Orchestrator model'); assert.deepEqual(await options(t), ['big-1 \u00b7 Main', 'small-2 \u00b7 Main', 'tiny-3 \u00b7 Spare'], 'options are the provider models without capability markers');
    await t.page.locator('ul[role=listbox]').getByRole('option', {name: /small-2/}).click(); assert.equal(await c.inputValue(), 'small-2 \u00b7 Main');
    await t.page.getByRole('button', {name: 'Save orchestrator'}).click(); await t.page.waitForTimeout(300);
    assert.equal(st.calls.at(-1).m, 'PUT'); assert.equal(st.calls.at(-1).body.model, 'prv-m1/small-2');
    await t.page.getByRole('button', {name: 'Add global agent'}).click(); const ac = t.combo('Agent model'); await ac.waitFor(); assert.equal(await ac.isDisabled(), false);
    await noOverflow(t); await ac.scrollIntoViewIfNeeded(); await t.shot(`m722-agent-model-${t.vpName}.png`);
  }},
  {name: 'm722 agents: an old bare model is marked; a route and a model name with a slash are saved so that card runs resolve them', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const HF = {...P1, id: 'prv-hf', name: 'Model hub', model: 'anthropic/claude-x', models: ['anthropic/claude-x', 'openai/gpt-y']};
    await H.agentAuth(t, 'admin'); provs(t, [HF, P2]); fakeRoutes(t, [{key: 'review', project_id: null, primary: {provider_id: P2.id, model: 'tiny-3'}, fallbacks: []}]);
    const agent = {name: 'reviewer', soul_md: '', system_prompt: 'Review.', model: 'anthropic/claude-x', tool_allow: [], scope: 'global'};
    const st = H.fakeAgents(t, {globals: [agent]}); await H.cc(t, 'Agents');
    const card = t.page.locator('[data-agent=reviewer][data-scope=global]').first(); await card.waitFor();
    await t.page.waitForFunction(() => /Not used by card runs/.test(document.querySelector('[data-agent=reviewer]')?.textContent));
    const edit = t.page.getByRole('button', {name: 'Edit global agent reviewer'}); await edit.click();
    const dialog = t.page.getByRole('dialog'), field = dialog.getByRole('combobox', {name: 'Agent model'}), warn = dialog.locator('[data-agent-model-unused]');
    await warn.waitFor(); assert.equal(await warn.innerText(), 'Not used by card runs. Choose again.'); assert.equal(await field.inputValue(), 'anthropic/claude-x');
    await warn.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`agent-model-old-value-${t.vpName}.png`);
    await H.openCombo(t, 'Agent model'); assert.deepEqual(await options(t), ['Route review', 'anthropic/claude-x \u00b7 Model hub', 'openai/gpt-y \u00b7 Model hub', 'tiny-3 \u00b7 Spare', 'anthropic/claude-x']);
    await t.shot(`agent-model-list-${t.vpName}.png`);
    await t.page.getByRole('option', {name: /^openai\/gpt-y \u00b7 Model hub/}).click(); assert.equal(await warn.count(), 0); assert.equal(await field.inputValue(), 'openai/gpt-y \u00b7 Model hub');
    await field.scrollIntoViewIfNeeded(); await t.shot(`agent-model-chosen-${t.vpName}.png`);
    await dialog.getByRole('button', {name: 'Save changes'}).click(); await dialog.waitFor({state: 'detached'}); assert.equal(st.calls.at(-1).body.model, 'prv-hf/openai/gpt-y');
    await card.getByText(/model openai\/gpt-y \u00b7 Model hub/).waitFor();
    await edit.click(); await H.pick(t, 'Agent model', /^Route review/); await dialog.getByRole('button', {name: 'Save changes'}).click(); await dialog.waitFor({state: 'detached'}); assert.equal(st.calls.at(-1).body.model, 'route:review');
    await light(t); await edit.click(); await field.waitFor(); await field.scrollIntoViewIfNeeded(); await t.shot(`agent-model-chosen-light-${t.vpName}.png`);
  }},
  {name: 'm722 agents: with no providers the model select is disabled and says "no providers configured" with a link to Providers; a failed read is an alert with Retry', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    provs(t, []); H.fakeAgents(t); await H.cc(t, 'Agents');
    const e = t.page.locator('[data-agent-model-empty]').first(); await e.waitFor(); assert.match(await e.innerText(), /No providers configured/); assert.ok(await t.combo('Orchestrator model').isDisabled());
    assert.equal(await e.getByRole('button', {name: 'Open Providers'}).count(), 1); await noOverflow(t); await e.scrollIntoViewIfNeeded(); await t.shot(`m722-agent-model-empty-${t.vpName}.png`);
    await e.getByRole('button', {name: 'Open Providers'}).click(); await t.page.locator('#pv-h').waitFor();
    await fake(t.page).unroute(['GET /api/providers', 'GET /api/providers/{id}/auth']); provs(t, [], 500); await H.cc(t, 'Agents');
    const bad = t.page.locator('[data-agent-model] .hint.bad-t').first(); await bad.waitFor(); assert.match(await bad.innerText(), /providers store is locked/);
    assert.equal(await t.page.locator('[data-agent-model]').first().getByRole('button', {name: 'Retry'}).count(), 1);
  }},
  // ---------- 2. chat route switcher ----------
  {name: 'm722 chat: the route switcher shows the orchestrator route with read-only fallbacks; switching POSTs the route with key, scope and fallbacks kept, then confirms with the read-back', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    provs(t, [P1, P2]); const st = fakeRoutes(t, [{key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'big-1'}, fallbacks: [{provider_id: P2.id, model: 'tiny-3'}]}]);
    await H.chatOpen(t); await H.modelPop(t); const box = t.page.locator('[data-chat-route]'); await box.locator('[data-chat-route-current]').waitFor();
    assert.equal(await box.locator('[data-chat-route-current]').innerText(), 'Main / big-1'); assert.match(await box.locator('[data-chat-route-fallbacks]').innerText(), /Spare \/ tiny-3/);
    assert.match(await box.locator('[data-chat-route-note]').innerText(), /next message uses the new model/); assert.ok(await box.locator('[data-chat-route-save]').isDisabled(), 'Switch is enabled with no change');
    const list = await openRouteCombo(t); await list.waitFor(); assert.deepEqual(await options(t), ['big-1 \u00b7 Main', 'small-2 \u00b7 Main', 'tiny-3 \u00b7 Spare']);
    await list.getByRole('option', {name: /tiny-3 \u00b7 Spare/}).click(); assert.match(await box.locator('[data-problem]').innerText(), /already a fallback/); assert.ok(await box.locator('[data-chat-route-save]').isDisabled());
    await pickRoute(t, /small-2 \u00b7 Main/); await box.locator('[data-chat-route-save]').click(); await box.locator('[data-chat-route-done]').waitFor();
    assert.deepEqual(st.calls.at(-1).body, {key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'small-2'}, fallbacks: [{provider_id: P2.id, model: 'tiny-3'}]});
    assert.match(await box.locator('[data-chat-route-done]').innerText(), /now uses Main \/ small-2 \(read back from the controller\)/); assert.equal(await box.locator('[data-chat-route-current]').innerText(), 'Main / small-2');
    await noOverflow(t); await box.scrollIntoViewIfNeeded(); await t.shot(`m722-chat-route-${t.vpName}.png`);
  }},
  {name: 'm722 chat: with no route the switcher creates the global orchestrator route; a refused save and a read-back mismatch are inline alerts', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    provs(t, [P1]); let st = fakeRoutes(t, []); await H.chatOpen(t); await H.modelPop(t); const box = t.page.locator('[data-chat-route]'); await box.locator('[data-chat-route-note]').waitFor({state: 'attached'});
    assert.match(await box.locator('[data-chat-route-note]').innerText(), /No chat route yet/); await pickRoute(t, /big-1 \u00b7 Main/);
    await box.getByRole('button', {name: 'Create route'}).click(); await box.locator('[data-chat-route-done]').waitFor(); assert.deepEqual(st.calls.at(-1).body, {key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'big-1'}, fallbacks: []});
    await fake(t.page).unroute(['GET /api/model-routes', 'POST /api/model-routes', 'GET /api/model-routes/{key}']); st = fakeRoutes(t, [{key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'big-1'}, fallbacks: []}], {postError: 'key, provider and model are required'});
    await H.chatOpen(t); await pickRoute(t, /small-2 \u00b7 Main/); await box.locator('[data-chat-route-save]').click();
    const e = box.locator('[data-chat-route-save-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /key, provider and model are required/); await t.shot('m722-chat-route-error.png');
    await fake(t.page).unroute(['GET /api/model-routes', 'POST /api/model-routes', 'GET /api/model-routes/{key}']); fakeRoutes(t, [{key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'big-1'}, fallbacks: []}], {readBack: {key: 'orchestrator', project_id: null, primary: {provider_id: P1.id, model: 'big-1'}, fallbacks: []}});
    await H.chatOpen(t); await pickRoute(t, /small-2 \u00b7 Main/); await box.locator('[data-chat-route-save]').click(); await e.waitFor(); assert.match(await e.innerText(), /reading it back shows Main \/ big-1/);
  }},
  // ---------- 3. queued work ----------
  {name: 'm722 providers: Queued work lists depths with provider names (an unknown id stays an id), says an older controller cannot cancel single items, and Drain shows ran/failed', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    provs(t, [P1, P2]); const st = fakeQueue(t, [{provider_id: P1.id, depth: 3}, {provider_id: 'prv-gone', depth: 1}]); await H.cc(t, 'Providers');
    const q = t.page.locator('[data-queued-work]'); await q.locator('[data-queue-row]').first().waitFor();
    assert.equal(await q.locator('[data-queue-total]').innerText(), '4'); assert.equal(await q.locator(`[data-queue-row="${P1.id}"] b`).innerText(), 'Main'); assert.equal(await q.locator(`[data-queue-row="${P1.id}"] [data-queue-depth]`).innerText(), '3');
    assert.match(await q.locator('[data-queue-row="prv-gone"]').innerText(), /prv-gone[\s\S]*not in the provider list/); assert.match(await q.locator('[data-queue-legacy]').innerText(), /single items cannot be cancelled here/); // M7.29: depths only means an older controller
    assert.equal(await q.getByRole('button', {name: /Remove/}).count(), 0, 'a per-item Remove was shown without an item list');
    await noOverflow(t); await q.scrollIntoViewIfNeeded(); await t.shot(`m722-queue-${t.vpName}.png`);
    await q.locator('[data-queue-drain]').click(); const res = q.locator('[data-queue-drain-result]'); await res.waitFor(); assert.equal(st.drains, 1);
    assert.match(await res.innerText(), /2 items processed, 1 failed and went back to the end of its queue/); assert.ok(await res.evaluate(e => e.classList.contains('warn'))); await q.locator('[data-queue-empty]').waitFor();
    await res.scrollIntoViewIfNeeded(); await t.shot(`m722-queue-drained-${t.vpName}.png`);
  }},
  {name: 'm722 providers: an empty queue says "No queued work" with Drain disabled; a failed read is an alert with Retry; a refused drain is an alert', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    provs(t, [P1]); fakeQueue(t, [{provider_id: P1.id, depth: 0}]); await H.cc(t, 'Providers'); const q = t.page.locator('[data-queued-work]');
    await q.locator('[data-queue-empty]').waitFor(); assert.match(await q.locator('[data-queue-empty]').innerText(), /No queued work/); assert.ok(await q.locator('[data-queue-drain]').isDisabled());
    await fake(t.page).unroute(['GET /api/queue', 'POST /api/queue/drain']); fakeQueue(t, [], {status: 500}); await q.locator('[data-queue-refresh]').click();
    const e = q.locator('[data-queue-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /queue store unavailable/); assert.equal(await e.getByRole('button', {name: 'Retry'}).count(), 1);
    await fake(t.page).unroute(['GET /api/queue', 'POST /api/queue/drain']); fakeQueue(t, [{provider_id: P1.id, depth: 2}], {drainStatus: 400}); await e.getByRole('button', {name: 'Retry'}).click(); await q.locator('[data-queue-row]').waitFor();
    await q.locator('[data-queue-drain]').click(); const d = q.locator('[data-queue-drain-error]'); await d.waitFor(); assert.match(await d.innerText(), /drain refused/);
  }},
  // ---------- 4. auto-run ----------
  {name: 'm722 card: explicit ACP runs use only the selected registration and advertised model, without fallback', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const F = fake(t.page), calls = [], models = '/api/projects/{project}/acp/models';
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.operator.hints;
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'op', name: 'Operator', role: 'operator'}, route_hints: hints});
    await F.json('GET /api/board/meta', {project: t.data.projectId, total: 0, cards: {}});
    let registry = ['first', 'second'].map(name => ({name, command: 'example', args: [], env_names: []}));
    await F.route('GET /api/acp/agents', r => json(r, registry));
    await F.route(`POST ${models}`, r => {
      assert.equal(r.params.project, c.project_id);
      assert.deepEqual(r.request().postDataJSON(), {agent: 'first', ...(c.owner_profile && {profile_id: c.owner_profile})});
      return json(r, {models: [{id: 'deep', name: 'Detailed'}], current_model_id: null});
    });
    await F.route('POST /api/cards/{card}/auto-run', r => {
      assert.equal(r.params.card, c.id);
      calls.push(r.request().postDataJSON());
      return json(r, {error: calls.length === 1 ? 'External ACP tools are unavailable in plan mode.' : 'Unknown ACP registration.'}, 400);
    });
    const c = await openCard(t), a = drawer(t).locator('[data-autorun]'), go = a.locator('[data-autorun-go]');
    await go.focus();
    await t.shot(`card-ACP-default-${t.vpName}.png`);
    const toggle = a.getByRole('checkbox', {name: 'Use an ACP agent'});
    await toggle.press('Space');
    assert.ok(await go.isDisabled());
    await H.pick(t, 'ACP agent', /first/);
    await a.getByRole('button', {name: 'Load models'}).press('Enter');
    await H.pick(t, 'ACP model', /Detailed/);
    await go.focus();
    await noOverflow(t);
    await t.shot(`card-ACP-selected-${t.vpName}.png`);
    await go.press('Enter');
    await a.getByText(/unavailable in plan mode/).waitFor();
    assert.deepEqual(calls, [{max_attempts: 3, acp: {agent: 'first', model_id: 'deep'}}]);
    await H.pick(t, 'ACP agent', /second/);
    assert.equal(await a.getByRole('combobox', {name: 'ACP model'}).count(), 0);
    await go.press('Enter');
    await a.getByText(/Unknown ACP registration/).waitFor();
    assert.deepEqual(calls.slice(1), [{max_attempts: 3, acp: {agent: 'second'}}]);
    await toggle.press('Space');
    assert.ok(await go.isEnabled());
    registry = [];
    await toggle.press('Space');
    await a.getByText('No ACP agents registered.').waitFor();
    assert.ok(await go.isDisabled());
    assert.equal(calls.length, 2);
  }},
  {name: 'm722 card: Run automatically POSTs max_attempts (default 3), a review outcome is success-toned with checks, and the status badge follows card_state', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const c = runnable(t); if (!c) throw new Skip('no runnable card'); const st = fakeAutoRun(t, c, {status: 'review', card_state: 'review', steps: 3, checks: {regression: 'passed', base: 'failed', shared_tree: 'failed', candidate_revision: 'abc123def456'}, error: null, steps_summary: [{tool: 'edit_file', output_bytes: 10}]});
    await openCard(t); const d = drawer(t), a = d.locator('[data-autorun]'); await a.waitFor(); assert.equal(await a.locator('[data-autorun-attempts]').inputValue(), '3');
    for (const bad of ['0', '11']) { await a.locator('[data-autorun-attempts]').fill(bad); assert.ok(await a.locator('[data-autorun-go]').isDisabled(), bad); }
    await a.locator('[data-autorun-attempts]').fill('5'); await a.locator('[data-autorun-go]').focus(); await t.page.keyboard.press('Enter');
    const r = a.locator('[data-autorun-result]'); await r.waitFor(); assert.deepEqual(st.calls[0].body, {max_attempts: 5}); assert.match(st.calls[0].url, new RegExp(`/api/cards/${c.id}/auto-run$`));
    assert.equal(await r.getAttribute('data-autorun-result'), 'ok'); assert.equal(await r.getAttribute('role'), 'status'); assert.match(await r.innerText(), /Run landed on review/);
    assert.equal(await r.locator('[data-autorun-check="regression"]').innerText(), 'passed'); assert.equal(await r.locator('[data-autorun-check="base"]').innerText(), 'failed');
    assert.equal(await r.locator('[data-autorun-check="shared_tree"]').innerText(), 'failed'); assert.match(await r.locator('[data-shared-tree-hint]').innerText(), /build log/);
    await t.page.waitForFunction(() => document.querySelector('[aria-label="Card inspector"] .badge[data-status]')?.dataset.status === 'review', null, {timeout: 5000});
    assert.equal(await a.locator('[data-autorun-go], [data-autorun-attempts]').count(), 0);
    await noOverflow(t); await r.scrollIntoViewIfNeeded(); await t.shot(`m722-autorun-review-${t.vpName}.png`);
  }},
  {name: 'm722 card: blocked is warning, circuit_broken is an error that explains the breaker, already_running is info, a missing check is not_run, a refused run is an alert', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const c = runnable(t); if (!c) throw new Skip('no runnable card');
    const cases = [
      [{status: 'blocked', card_state: 'blocked', steps: 2, checks: {regression: 'failed', base: 'passed', candidate_revision: ''}, error: null}, 'warn', /Run blocked the card/],
      [{status: 'circuit_broken', card_state: 'blocked', steps: 1, checks: {}, error: 'circuit breaker: 3 consecutive failed runs'}, 'bad', /Circuit breaker open[\s\S]*stopped retrying[\s\S]*3 consecutive failed runs/],
      [{status: 'already_running', card_state: 'running', steps: 0, checks: {}, error: 'the card is already reserved; a run is in progress'}, 'info', /Already running/]
    ];
    for (const [o, tone, re] of cases) {
      await fake(t.page).unroute(['POST /api/cards/{card}/auto-run']); await fake(t.page).unroute(['GET /api/cards/{card}']); fakeAutoRun(t, c, o);
      await openCard(t); const a = drawer(t).locator('[data-autorun]'); await a.locator('[data-autorun-go]').click(); const r = a.locator('[data-autorun-result]'); await r.waitFor();
      assert.equal(await r.getAttribute('data-autorun-result'), tone, o.status); assert.match(await r.innerText(), re);
      if (o.status === 'circuit_broken') { assert.equal(await r.locator('[data-autorun-check="regression"]').innerText(), 'not_run'); assert.equal(await r.locator('[data-autorun-check="shared_tree"]').innerText(), 'not_run'); await r.scrollIntoViewIfNeeded(); await t.shot('m722-autorun-circuit.png'); }
      if (o.status === 'blocked') await t.page.waitForFunction(() => document.querySelector('[aria-label="Card inspector"] .badge[data-status]')?.dataset.status === 'blocked', null, {timeout: 5000});
    }
    await fake(t.page).unroute(['POST /api/cards/{card}/auto-run']); await fake(t.page).unroute(['GET /api/cards/{card}']); fakeAutoRun(t, c, {}, {status: 400});
    await openCard(t); const a = drawer(t).locator('[data-autorun]'); await a.locator('[data-autorun-go]').click(); const e = a.locator('[data-autorun-error]'); await e.waitFor();
    assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /no enrolled directory/);
  }},
  // ---------- live ----------
  {name: 'm722 live read-only: Providers shows Queued work from GET /api/queue, Agents lists live provider models, Chat shows the live chat route state', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await H.cc(t, 'Providers'); const q = t.page.locator('[data-queued-work]'); await q.locator('[data-queue-empty], [data-queue-row], [data-queue-error], [data-queue-absent]').first().waitFor();
    assert.equal(await q.locator('[data-queue-error]').count(), 0, 'the live queue read failed'); await noOverflow(t); await q.scrollIntoViewIfNeeded(); await t.shot(`m722-live-queue-${t.vpName}.png`);
    await H.cc(t, 'Agents'); const c = t.combo('Orchestrator model'); await c.waitFor(); await t.page.waitForFunction(() => !document.querySelector('[data-agent-model] input[role=combobox]')?.disabled || document.querySelector('[data-agent-model-empty]'), null, {timeout: 8000});
    await noOverflow(t); await c.scrollIntoViewIfNeeded(); await t.shot(`m722-live-agents-${t.vpName}.png`);
    await H.chatOpen(t); await H.modelPop(t); const box = t.page.locator('[data-chat-route]'); await box.locator('[data-chat-route-state], [data-chat-route-absent], [data-chat-route-error]').first().waitFor();
    assert.equal(await box.locator('[data-chat-route-error]').count(), 0); await noOverflow(t); await t.shot(`m722-live-chat-${t.vpName}.png`);
  }}
]);
