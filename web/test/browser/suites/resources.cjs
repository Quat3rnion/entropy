// Resource guard (t_07e2ebac, t_7a325c49): Control Center, Resource guard panel (GET /api/resources, PUT /api/resources/{name},
// PUT /api/resources/settings, DELETE /api/resources/{name}, POST /api/resources/tickets/{ticket}/cancel), the tool rows of resource_* tools and of a
// guarded shell command that waited, and the card inspector note for a run that waits for a slot. The controller is a stateful MOCK, so the
// read-only pass writes nothing. The live test reads what the real controller answers and compares the page with it.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'resources');
const {json, emptyCardRead} = require('./_shared.cjs');
const {roles} = require('../../../../target/entropy-contracts/controller-route-hints.json');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen} = H;

const VP = ['desktop', 'narrow', 'phone'];
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const call = async p => { const r = await fetch(BASE + 'api' + p); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const panel = async t => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Resource guard', exact: true}).click(); await t.page.locator('[data-resources]').waitFor(); await t.page.waitForTimeout(250); };
const res = (t, name) => t.page.locator(`[data-resource="${name}"]`);
const signedIn = (t, role) => { const fakeAuth = fake(t.page); return fakeAuth.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'user', name: 'Sam', role}, route_hints: roles[role].hints})); };

const now = Date.now(), iso = s => new Date(now - s * 1000).toISOString();
const TK = (o = {}) => ({id: 'tk-' + Math.random().toString(36).slice(2, 8), resource: 'build', run_id: 'run-rg-1', session_id: null, card_id: null, tool_call_id: null, exclusive: false, state: 'held',
  created_at: iso(300), granted_at: null, ended_at: null, deadline: null, position: null, wait_seconds: null, reason: null, ...o});
const SETTINGS = {quiet_enabled: true, build_commands: ['cargo build', 'cargo test', 'npm run build'], default_hold_seconds: 900, max_hold_seconds: 7200, max_wait_seconds: 600, backfill_seconds: 120};
function initial(p) {
  return {
    resources: [
      {name: 'build', capacity: 4, capacity_source: 'default', builtin: true,
        holders: [TK({id: 'tk-hold-1', card_id: 'card-rg-run', session_id: 'ses-rg-1', granted_at: iso(130), deadline: new Date(now + 770e3).toISOString()}), TK({id: 'tk-hold-2', session_id: 'ses-rg-2', granted_at: iso(40)})],
        queue: [TK({id: 'tk-q-2', state: 'waiting', position: 2, wait_seconds: 130, run_id: 'run-rg-3', session_id: 'ses-unknown-9'}), TK({id: 'tk-q-1', state: 'waiting', position: 1, wait_seconds: 45, card_id: 'card-rg-wait', run_id: 'run-rg-2'})],
        history: [TK({id: 'tk-h-1', state: 'released', granted_at: iso(900), ended_at: iso(600), created_at: iso(1000), card_id: 'card-rg-run'}), TK({id: 'tk-h-2', state: 'expired', ended_at: iso(500), created_at: iso(1100), reason: 'waited longer than 600 seconds'})]},
      {name: 'gpu', capacity: 1, capacity_source: 'default', builtin: true, holders: [], queue: [], history: []},
      {name: 'license-server', capacity: 2, capacity_source: 'saved', builtin: false, holders: [], queue: [], history: []}
    ],
    settings: {...SETTINGS}, settings_source: {quiet_enabled: 'default', build_commands: 'env', default_hold_seconds: 'saved', max_hold_seconds: 'default', max_wait_seconds: 'default', backfill_seconds: 'default'},
    settings_env: {build_commands: 'ENTROPY_BUILD_COMMANDS'}, p
  };
}
// Behaves like the controller: capacity 1..256, names /^[a-z][a-z0-9-]{0,39}$/ (not settings or tickets), builtins cannot be removed, settings bounds.
function fakeRes(t, {status = 200, failPut = '', body} = {}) {
  const st = initial(t.data.projectId); delete st.p; const calls = [];
  const snap = () => body ?? st;
  fake(t.page).route(['GET /api/resources', 'PUT /api/resources/{name}', 'DELETE /api/resources/{name}', 'PUT /api/resources/settings', 'POST /api/resources/tickets/{ticket}/cancel'], r => {
    const req = r.request(), m = req.method(), parts = new URL(req.url()).pathname.split('/').slice(3).map(decodeURIComponent);
    if (status !== 200) return json(r, {error: status === 404 ? 'not found' : 'storage is locked'}, status);
    if (m === 'GET') return json(r, snap());
    const b = JSON.parse(req.postData() || '{}'); calls.push({m, parts, body: b});
    const failure = typeof failPut === 'function' ? failPut(calls) : failPut;
    if (failure) return json(r, {error: failure}, 400);
    if (parts[0] === 'settings') {
      st.settings = {...b}; for (const k of Object.keys(b)) st.settings_source[k] = 'saved'; delete st.settings_env.build_commands; return json(r, st);
    }
    if (parts[0] === 'tickets') {
      const id = parts[1]; for (const x of st.resources) for (const k of ['holders', 'queue']) { const i = x[k].findIndex(y => y.id === id); if (i >= 0) { const [y] = x[k].splice(i, 1); x.history.unshift({...y, state: 'canceled', ended_at: new Date().toISOString(), reason: 'canceled by Sam', position: null, wait_seconds: null}); } }
      return json(r, st);
    }
    const name = parts[0], row = st.resources.find(x => x.name === name);
    if (m === 'DELETE') { if (row?.builtin) return json(r, {error: 'builtin resource cannot be removed'}, 400); st.resources = st.resources.filter(x => x.name !== name); return json(r, st); }
    if (!/^[a-z][a-z0-9-]{0,39}$/.test(name) || !(b.capacity >= 1 && b.capacity <= 256)) return json(r, {error: 'invalid'}, 400);
    if (row) { row.capacity = b.capacity; row.capacity_source = 'saved'; } else st.resources.push({name, capacity: b.capacity, capacity_source: 'saved', builtin: false, holders: [], queue: [], history: []});
    return json(r, st);
  });
  return {st, calls};
}
const C = (p, id, title, status) => ({id, project_id: p, title, body: '', status, priority: 1, dependencies: [], created_at: iso(3600)});
function fakeCards(t) {
  const p = t.data.projectId, cards = [C(p, 'card-rg-run', 'Build the release', 'running'), C(p, 'card-rg-wait', 'Run the GPU benchmark', 'running')];
  fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
  fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
  fake(t.page).route(['GET /api/sessions'], r => json(r, [{id: 'ses-rg-1', agent: 'coder', project: p, profile_id: 'general', goal: 'release build', status: 'running', created_at: iso(400), updated_at: iso(10)},
    {id: 'ses-rg-2', agent: 'reviewer', project: p, profile_id: 'general', goal: 'Check the docs', status: 'running', created_at: iso(400), updated_at: iso(10)}]), {url: /\/api\/sessions(\?.*)?$/});
  return cards;
}

function fakeCardDetail(t, cards) {
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending', 'GET /api/cards/{card}/run-stream'], r => {
      const empty = emptyCardRead(r); if (empty) return empty;
      const u = r.request().url(), id = /card-rg-[a-z]+/.exec(u)[0];
      if (/\/(events|patch|attempts)$/.test(u)) return json(r, []);
      return json(r, u.endsWith(id) ? cards.find(c => c.id === id) : u.endsWith('/best-of') ? null : {});
    }, {url: /\/api\/cards\/card-rg-[a-z]+(\/[a-z-]+)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-rg-[a-z]+$/});
}

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    return Promise.resolve(new Response(new ReadableStream({start(c) { window.__sse.ctl = c; }}), {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);

module.exports = suite('resources', [
  {name: 'resources: a run that the run list no longer holds is read one time for each ID, not at each poll', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCardDetail(t, fakeCards(t)); fakeRes(t); const reads = [];
    await fake(t.page).route(['GET /api/runs'], r => json(r, []));
    await fake(t.page).route(['GET /api/runs/{run_id}'], r => { reads.push(r.params.run_id); return r.params.run_id === 'run-rg-2' ? json(r, {error: 'not found: run-rg-2'}, 404)
      : json(r, {id: r.params.run_id, card_id: 'card-rg-run', attempt_id: 'attempt-rg', worker: 'worker-rg', state: 'terminated', terminal: 'completed', last_heartbeat: iso(500), failures: 0}); });
    await panel(t); const held = res(t, 'build').locator('[data-ticket=tk-hold-1]'); await held.getByText(/worker-rg/).waitFor();
    await t.page.waitForTimeout(11000);
    assert.deepEqual(reads.sort(), ['run-rg-1', 'run-rg-2']); assert.match(await held.innerText(), /worker-rg/);
  }},
  {name: 'resources: the panel lists every resource with capacity and its source, holders by name, the queue in order with positions and estimates, and the history', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCardDetail(t, fakeCards(t)); fakeRes(t); await panel(t);
    assert.deepEqual(await t.page.locator('[data-resource]').evaluateAll(es => es.map(e => e.dataset.resource)), ['build', 'gpu', 'license-server']);
    const b = res(t, 'build');
    assert.equal(await b.locator('[data-resource-usage]').innerText(), '2 of 4 in use, 2 waiting');
    assert.match(await b.locator('[data-capacity-source]').innerText(), /Current 4, from default/);
    assert.match(await res(t, 'gpu').locator('[data-capacity-source]').innerText(), /Current 1, from default/);
    assert.match(await res(t, 'license-server').locator('[data-capacity-source]').innerText(), /saved setting/);
    // Owners by name: the card title and the session goal; an unknown session falls back to a labelled short ID, never a bare raw ID.
    const holders = b.locator('[data-ticket-state=held]');
    assert.equal(await holders.nth(0).locator('[data-owner-card]').innerText(), 'Build the release');
    assert.equal(await holders.nth(1).locator('[data-owner-session]').innerText(), 'Check the docs');
    const q = b.locator('[data-ticket-state=queued]');
    assert.deepEqual(await q.evaluateAll(es => es.map(e => e.dataset.ticket)), ['tk-q-1', 'tk-q-2']);
    assert.match(await q.nth(0).locator('[data-queue-text]').innerText(), /^position 1, about 45s/);
    assert.match(await q.nth(1).locator('[data-queue-text]').innerText(), /^position 2, about 2m 10s/);
    assert.match(await q.nth(1).locator('[data-owner-session]').innerText(), /^session /);
    await b.locator('.hist summary').click();
    assert.match(await b.locator('[data-ticket=tk-h-1]').innerText(), /released[\s\S]*waited 1m 40s, held 5m/);
    assert.match(await b.locator('[data-ticket=tk-h-2]').innerText(), /expired[\s\S]*waited longer than 600 seconds/);
    assert.match(await res(t, 'gpu').locator('[data-holders-empty]').innerText(), /No work holds a GPU lease/);
    assert.equal(await res(t, 'gpu').locator('[data-queue-empty]').innerText(), 'Nothing waits.');
    // Builtins cannot be removed; a custom resource can.
    assert.equal(await res(t, 'build').getByRole('button', {name: /^Remove/}).count(), 0);
    assert.equal(await res(t, 'license-server').getByRole('button', {name: 'Remove license-server'}).count(), 1);
    await res(t, 'build').scrollIntoViewIfNeeded().catch(() => {}); await t.page.locator('[data-resources]').evaluate(e => e.scrollIntoView({block: 'start'}));
    await t.shot(`resources-panel-${t.vpName}.png`); await noOverflow(t);
    await holders.nth(0).locator('[data-owner-card]').click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
    await t.page.waitForFunction(() => /Build the release/.test(document.querySelector('#insp-title')?.textContent ?? ''), null, {timeout: 8000});
  }},
  {name: 'resources: settings show the current value and its source, check bounds before saving, and save the full object', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); const {calls} = fakeRes(t); signedIn(t, 'admin'); await panel(t);
    const f = t.page.locator('[data-resource-settings]'), save = f.locator('[data-settings-save]');
    assert.match(await f.locator('#bc-help').innerText(), /environment seed:\s*ENTROPY_BUILD_COMMANDS/);
    assert.equal(await f.locator('textarea').inputValue(), 'cargo build\ncargo test\nnpm run build');
    assert.match(await f.locator('[data-setting=default_hold_seconds]').innerText(), /saved setting[\s\S]*Current: 15m/);
    assert.match(await f.locator('[data-setting=max_hold_seconds]').innerText(), /default[\s\S]*Current: 2h/);
    assert.ok(await save.isDisabled(), 'save is on with nothing changed');
    const field = k => f.locator(`[data-setting=${k}] input`);
    await field('max_hold_seconds').fill('600');
    assert.match(await f.locator('[data-setting=default_hold_seconds] [data-problem]').innerText(), /cannot be more than the maximum/); assert.ok(await save.isDisabled());
    await field('max_hold_seconds').fill('86401'); assert.match(await f.locator('[data-setting=max_hold_seconds] [data-problem]').innerText(), /1 to 86400/);
    await field('max_hold_seconds').fill('3600'); await field('backfill_seconds').fill('121'); assert.match(await f.locator('[data-setting=backfill_seconds] [data-problem]').innerText(), /0 to 120/);
    await field('backfill_seconds').fill('0'); await field('max_wait_seconds').fill('0'); assert.match(await f.locator('[data-setting=max_wait_seconds] [data-problem]').innerText(), /1 to 86400/);
    await field('max_wait_seconds').fill('1200'); assert.equal(calls.length, 0, 'a request went out before the input was valid');
    await f.locator('textarea').fill('cargo build\ncargo nextest, make\n\ncargo build');
    await f.locator('[data-setting=quiet_enabled] input').uncheck();
    await t.page.locator('[data-resource-settings]').evaluate(e => e.scrollIntoView({block: 'start'})); await t.shot(`resources-settings-edit-${t.vpName}.png`);
    await save.click(); await f.locator('[data-settings-saved]').waitFor();
    assert.deepEqual(calls.at(-1), {m: 'PUT', parts: ['settings'], body: {quiet_enabled: false, build_commands: ['cargo build', 'cargo nextest', 'make'], default_hold_seconds: 900, max_hold_seconds: 3600, max_wait_seconds: 1200, backfill_seconds: 0}});
    assert.match(await f.locator('#bc-help').innerText(), /saved setting/); assert.ok(await save.isDisabled());
    await noOverflow(t);
  }},
  {name: 'resources: raising a capacity saves at once; lowering asks first and says holders finish and new tickets wait; Keep cancels', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); const {calls} = fakeRes(t); signedIn(t, 'admin'); await panel(t);
    const g = res(t, 'gpu'); await g.locator('[data-capacity-input]').fill('2'); await g.locator('[data-capacity-save]').click(); await g.locator('[data-capacity-saved]').waitFor();
    assert.deepEqual(calls.at(-1), {m: 'PUT', parts: ['gpu'], body: {capacity: 2}}); assert.match(await g.locator('[data-capacity-source]').innerText(), /Current 2, from saved setting/);
    const b = res(t, 'build'), inp = b.locator('[data-capacity-input]');
    await inp.fill('0'); assert.match(await b.locator('[data-problem]').innerText(), /1 to 256/); assert.ok(await b.locator('[data-capacity-save]').isDisabled());
    await inp.fill('1'); await b.locator('[data-capacity-save]').click();
    const dlg = b.locator('[data-capacity-confirm]'); await dlg.waitFor();
    assert.ok(await dlg.locator('[data-capacity-confirm-no]').evaluate(e => e === document.activeElement));
    assert.match(await dlg.innerText(), /Lower build from 4 to 1\? 2 holders have a build slot now\. They finish normally; no work is stopped\. New tickets wait until fewer than 1 slot is in use\./);
    assert.equal(calls.length, 1, 'the decrease was sent before confirmation');
    await b.locator('[data-capacity-confirm]').evaluate(e => e.scrollIntoView({block: 'center'})); await t.shot(`resources-decrease-${t.vpName}.png`);
    await b.locator('[data-capacity-confirm-no]').click(); assert.equal(await dlg.count(), 0); assert.equal(calls.length, 1);
    await b.locator('[data-capacity-save]').click(); await b.locator('[data-capacity-confirm-yes]').click(); await b.locator('[data-capacity-saved]').waitFor();
    assert.deepEqual(calls.at(-1), {m: 'PUT', parts: ['build'], body: {capacity: 1}}); assert.match(await b.locator('[data-resource-usage]').innerText(), /2 of 1 in use/);
  }},
  {name: 'resources: capacity can be corrected and saved after a rejected change', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); signedIn(t, 'admin');
    const {calls} = fakeRes(t, {failPut: calls => calls.length === 1 ? 'Capacity save refused' : ''});
    await panel(t);
    const g = res(t, 'gpu'), input = g.locator('[data-capacity-input]'), save = g.locator('[data-capacity-save]');
    await input.fill('2'); await save.click();
    await g.locator('[data-problem]').getByText(/Capacity save refused/).waitFor();
    assert.match(await input.getAttribute('aria-describedby'), /cap-problem/);
    await input.fill('3');
    assert.ok(await save.isEnabled(), 'changing the value must clear the previous error');
    await save.click(); await g.locator('[data-capacity-saved]').waitFor();
    assert.equal(calls.at(-1).body.capacity, 3);
  }},
  {name: 'resources: add a custom resource with name checks, remove one after confirmation, and cancel a stuck ticket after confirmation', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); const {calls} = fakeRes(t); signedIn(t, 'admin'); await panel(t);
    const name = t.page.locator('[data-add-name]'), add = t.page.locator('[data-add-save]'), prob = t.page.locator('form.add [data-problem]');
    await name.fill('Big'); assert.match(await prob.innerText(), /lowercase letter first/); assert.ok(await add.isDisabled());
    await name.fill('settings'); assert.match(await prob.innerText(), /reserved/);
    await name.fill('gpu'); assert.match(await prob.innerText(), /exists/);
    await name.fill('db-fixture'); await t.page.locator('[data-add-capacity]').fill('300'); assert.match(await prob.innerText(), /1 to 256/);
    await t.page.locator('[data-add-capacity]').fill('3'); assert.equal(calls.length, 0);
    await add.click(); await res(t, 'db-fixture').waitFor();
    assert.deepEqual(calls.at(-1), {m: 'PUT', parts: ['db-fixture'], body: {capacity: 3}}); assert.equal(await name.inputValue(), '');
    const rm = res(t, 'license-server').getByRole('button', {name: 'Remove license-server'}); await rm.click();
    assert.equal(calls.length, 1, 'remove was sent without confirmation'); await res(t, 'license-server').getByRole('button', {name: 'Confirm remove'}).click();
    await res(t, 'license-server').waitFor({state: 'detached'}); assert.deepEqual(calls.at(-1), {m: 'DELETE', parts: ['license-server'], body: {}});
    const tk = res(t, 'build').locator('[data-ticket=tk-q-2][data-ticket-state=queued]'); await tk.getByRole('button', {name: 'Cancel ticket'}).click(); assert.equal(calls.length, 2);
    await tk.getByRole('button', {name: 'Confirm cancel'}).click(); await tk.waitFor({state: 'detached'});
    assert.deepEqual(calls.at(-1), {m: 'POST', parts: ['tickets', 'tk-q-2', 'cancel'], body: {}});
    assert.match(await res(t, 'build').locator('[data-resource-usage]').innerText(), /1 waiting/);
  }},
  {name: 'resources: an Operator or Viewer reads the values; every change control is disabled with the reason; an Admin can change', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); fakeRes(t); signedIn(t, 'operator'); await panel(t);
    assert.match(await t.page.locator('[data-resources-readonly]').innerText(), /Signed in as Sam \(operator\)[\s\S]*Changes need a signed-in Admin or Owner/);
    assert.ok(await res(t, 'build').locator('[data-capacity-input]').isDisabled()); assert.ok(await res(t, 'build').locator('[data-capacity-save]').isDisabled());
    assert.ok(await res(t, 'license-server').getByRole('button', {name: 'Remove license-server'}).isDisabled());
    assert.ok(await res(t, 'build').locator('[data-ticket=tk-q-1]').getByRole('button', {name: 'Cancel ticket'}).isDisabled());
    assert.ok(await t.page.locator('[data-add-name]').isDisabled()); assert.ok(await t.page.locator('[data-resource-settings] fieldset').evaluate(e => e.disabled)); assert.ok(await t.page.locator('[data-setting=max_wait_seconds] input').evaluate(e => e.matches(':disabled'))); assert.ok(await t.page.locator('[data-settings-save]').isDisabled());
    assert.ok(await t.page.locator('[data-role-need=admin]').count() >= 3, 'the reason is not shown next to the disabled controls');
    assert.equal(await res(t, 'build').locator('[data-capacity-input]').inputValue(), '4', 'the value is hidden from a reader');
    await t.page.locator('[data-resources]').evaluate(e => e.scrollIntoView({block: 'start'})); await t.shot(`resources-operator-${t.vpName}.png`); await noOverflow(t);
    await fake(t.page).unroute('GET /api/auth/state'); signedIn(t, 'admin'); await panel(t);
    assert.equal(await t.page.locator('[data-resources-readonly]').count(), 0); assert.ok(await res(t, 'build').locator('[data-capacity-input]').isEnabled());
  }},
  {name: 'resources: with sign-in off and nobody signed in, the values are readable and changes ask for an Admin or Owner session once, with Open Access', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCards(t); fakeRes(t); const fakeAuth = fake(t.page); fakeAuth.route('GET /api/auth/state', r => json(r, {required: false, env_forced: false, has_users: true, principal: null, route_hints: null}));
    await panel(t); const b = t.page.locator('[data-resources-readonly]'); await b.waitFor();
    assert.match(await b.innerText(), /Changes need a signed-in Admin or Owner, also when sign-in is off[\s\S]*Sign in as an Admin or higher/);
    assert.equal(await t.page.locator('[data-resources] [data-open-access]').count(), 1, 'the sign-in hint repeats at every control');
    assert.ok(await res(t, 'gpu').locator('[data-capacity-input]').isDisabled()); assert.equal(await res(t, 'gpu').locator('[data-capacity-input]').inputValue(), '1');
  }},
  {name: 'resources: an older controller without the route says so (404); a failed read is an alert; a snapshot without settings says the settings are not reported', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeRes(t, {status: 404}); await panel(t); const e = t.page.locator('[data-resources-error]'); await e.waitFor();
    assert.equal(await e.getAttribute('role'), 'status'); assert.match(await e.innerText(), /no resource guard \(HTTP 404\)/); assert.equal(await t.page.locator('[data-resource]').count(), 0);
    await t.shot(`resources-404-${t.vpName}.png`);
    await fake(t.page).unroute(['GET /api/resources', 'PUT /api/resources/{name}', 'DELETE /api/resources/{name}', 'PUT /api/resources/settings', 'POST /api/resources/tickets/{ticket}/cancel']);
    fakeRes(t, {status: 500}); await t.page.getByRole('button', {name: 'Refresh', exact: true}).click(); await t.page.waitForFunction(() => document.querySelector('[data-resources-error]')?.getAttribute('role') === 'alert');
    assert.match(await e.innerText(), /could not be read/);
  }},
  {name: 'resources: chat tool rows say "waiting for a build slot, position N" while a guarded command waits and "waited" after; resource_* tools read as summaries', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.addInitScript(STREAM); H.fakeChat(t); await chatOpen(t);
    await composer(t).fill('build it'); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
    const a = conv(t).locator('.msg[data-role=assistant]').last(); await a.waitFor();
    await ev(t, 'tool_call', {id: 's1', name: 'managed_shell', arguments: {command: 'cargo build --release'}});
    await ev(t, 'resource_wait', {id: 's1', name: 'managed_shell', resource: 'build', ticket: 'tk-9', exclusive: false, state: 'waiting', position: 3, wait_seconds: 130, waited_seconds: 4});
    const sh = a.locator('[data-tool-call=managed_shell]'), w = sh.locator('[data-resource-wait]'); await w.waitFor();
    assert.equal(await w.innerText(), 'Waiting for a build slot, position 3, about 2m 10s'); assert.equal(await w.getAttribute('data-resource-wait'), 'waiting');
    assert.match(await sh.locator('summary').getAttribute('aria-label'), /Waiting for a build slot, position 3/);
    await a.evaluate(e => e.scrollIntoView({block: 'start'})); await t.shot(`resources-chat-waiting-${t.vpName}.png`);
    await ev(t, 'resource_wait', {id: 's1', name: 'managed_shell', resource: 'build', ticket: 'tk-9', exclusive: false, state: 'granted', waited_seconds: 130});
    await ev(t, 'tool_result', {id: 's1', name: 'managed_shell', output: 'exit 0 applied [] denied []\nFinished release\n', truncated: false, resource_wait: {resource: 'build', ticket: 'tk-9', exclusive: false, waited_seconds: 130}});
    await t.page.waitForFunction(() => document.querySelector('[data-tool-call=managed_shell] [data-resource-wait]')?.dataset.resourceWait === 'waited');
    assert.equal(await w.innerText(), 'Waited 2m 10s for a build slot');
    await ev(t, 'tool_call', {id: 'r1', name: 'resource_acquire', arguments: {resource: 'gpu'}});
    await ev(t, 'tool_result', {id: 'r1', name: 'resource_acquire', output: JSON.stringify(TK({id: 'tk-g', resource: 'gpu', created_at: '2026-12-06T10:00:00Z', granted_at: '2026-12-06T10:00:45Z', deadline: '2026-12-06T10:15:45Z'})), truncated: false});
    await ev(t, 'tool_call', {id: 'r2', name: 'resource_status', arguments: {}});
    await ev(t, 'tool_result', {id: 'r2', name: 'resource_status', output: JSON.stringify({resources: initial().resources.slice(0, 2), settings: SETTINGS}), truncated: false});
    await ev(t, 'done', {text: 'Built.', model: 'm', thinking: null, tool_calls: [], actions: [], commands: [], skills: []}); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    await a.getByRole('button', {name: '3 tool calls completed'}).press('Enter');
    const acq = a.locator('[data-tool-call=resource_acquire]');
    await acq.waitFor();
    assert.equal((await acq.locator('[data-tool-summary]').innerText()).replace(/\s+/g, ' ').trim(), 'Ask for a slot on gpu');
    assert.equal(await acq.locator('[data-chip=resource]').innerText(), 'held');
    await acq.locator('summary').focus(); await t.page.keyboard.press('Enter');
    assert.match(await acq.locator('[data-tool-result]').innerText(), /Resource\s+gpu[\s\S]*Waited\s+45s/);
    const stat = a.locator('[data-tool-call=resource_status]'); assert.equal(await stat.locator('[data-chip=resource]').innerText(), '2 waiting');
    await stat.locator('summary').click(); assert.match(await stat.locator('[data-tool-result]').innerText(), /build\s+2 of 4 in use, 2 waiting/);
    await a.evaluate(e => e.scrollIntoView({block: 'start'})); await t.shot(`resources-chat-done-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'resources: the card inspector notes a run that waits for a slot, and the card transcript shows how long a recorded command waited', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const cards = fakeCards(t); fakeRes(t); const at = iso(200);
    fakeCardDetail(t, cards);
    const S = {id: 'ses-rg-w', agent: 'coder', project: t.data.projectId, profile_id: 'general', goal: 'card run', status: 'running', created_at: at, updated_at: at};
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {session: S, runs: ['ses-rg-w'], entries: [
      {at, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'cargo test'}, output: 'exit 0 applied [] denied []\nok\n', resource_wait: {resource: 'build', ticket: 'tk-x', exclusive: false, waited_seconds: 75}})},
      {at, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'ls'}, output: 'exit 0 applied [] denied []\na\n'})}]}), {url: /\/api\/cards\/card-rg-[a-z]+\/transcript(\?.*)?$/});
    await t.open({view: 'board'}); await t.openDrawer('Run the GPU benchmark');
    const note = t.page.locator('[data-card-resource-wait=build]'); await note.waitFor();
    assert.match(await note.innerText(), /A run of this card waits for a build slot \(position 1, about 45s\)\. It continues when a slot is free\./);
    await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]'); await tr.locator('[data-transcript-count]').waitFor();
    const rows = tr.locator('[data-tool-call=managed_shell]');
    assert.equal(await rows.nth(0).locator('[data-resource-wait]').innerText(), 'Waited 1m 15s for a build slot'); assert.equal(await rows.nth(1).locator('[data-resource-wait]').count(), 0);
    await note.scrollIntoViewIfNeeded(); await t.shot(`resources-inspector-${t.vpName}.png`);
    await note.getByRole('button', {name: 'Open Resource guard'}).click(); await t.page.locator('[data-resources]').waitFor();
    await t.page.goBack().catch(() => {});
    await t.open({view: 'board'}); await t.openDrawer('Build the release'); await t.page.waitForTimeout(600);
    assert.equal(await t.page.locator('[data-card-resource-wait]').count(), 0, 'a card that holds a slot shows a wait note');
  }},
  {name: 'live read-only: the Resource guard panel shows what the real controller reports (resources and settings, or the 404 note) and writes nothing', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const real = await call('/resources'); await panel(t);
    if (real.status !== 200) { await t.page.locator('[data-resources-error]').waitFor(); assert.match(await t.page.locator('[data-resources-error]').innerText(), new RegExp(`\\(${real.status}\\)|could not be read`)); }
    else {
      await t.page.locator('[data-resource]').first().waitFor();
      assert.deepEqual(await t.page.locator('[data-resource]').evaluateAll(es => es.map(e => e.dataset.resource)), real.body.resources.map(r => r.name));
      for (const r of real.body.resources) assert.equal(await res(t, r.name).locator('[data-capacity-input]').inputValue(), String(r.capacity), r.name);
      assert.ok(real.body.resources.some(r => r.name === 'build' && r.builtin), 'the controller has no builtin build resource');
      if (real.body.settings) assert.equal(await t.page.locator('[data-setting=max_wait_seconds] input').inputValue(), String(real.body.settings.max_wait_seconds));
    }
    await t.shot(`resources-live-${t.vpName}.png`); await noOverflow(t);
  }}
]);
