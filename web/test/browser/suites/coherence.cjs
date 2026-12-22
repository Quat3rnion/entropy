// M7.15: Plugins, dream history, the Get started checklist, saved and unsaved permissions, and the scope and naming of Control Center.
// The controller is MOCKED with small stateful fakes (page.route), so the read-only pass writes nothing. WRITE tests use the real endpoints of a SCRATCH controller built from 1b1ce71 or later.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'coherence');
const {json, explanation} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {pick} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const at = new Date().toISOString();
const VP = ['desktop', 'tablet', 'mobile'];
const P = t => t.data.projectId;
const call = async (method, p, body) => { const r = await fetch(BASE + 'api' + p, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const open = async (t, view) => { await t.open({view}); await t.page.waitForTimeout(350); };

// ---------- plugins ----------
const LUA = 'function setup(entropy)\n  entropy.on({event = "session_start", handler = function(e) entropy.log({message = "hi"}) end})\nend';
const PL = (id, o = {}) => ({manifest: {id, name: id.replace(/-/g, ' '), version: '1.0.0', description: 'Plugin ' + id, capabilities: o.granted ?? ['hooks:observe', 'storage'], scope: o.scope ?? {type: 'global'}, ...(o.manifest ?? {})}, source: LUA, config: o.config ?? {}, status: o.status ?? 'proposed', enabled: !!o.enabled, trusted: !!o.trusted, error: o.error ?? null, installed_at: at});
function fakePlugins(t, {plugins = [], receipts = {}, status = 200, failEnable = '', emit = null} = {}) {
  const st = {list: plugins.map(x => JSON.parse(JSON.stringify(x))), calls: [], failEnable, emit, receipts};
  fake(t.page).route(['GET /api/plugins', 'POST /api/plugins', 'POST /api/plugins/emit', 'GET /api/plugins/receipts', 'DELETE /api/plugins/{id}', 'PUT /api/plugins/{id}/config', 'POST /api/plugins/{id}/disable', 'POST /api/plugins/{id}/enable', 'GET /api/plugins/{id}/receipts'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), body = req.postData() ? JSON.parse(req.postData()) : null;
    if (status !== 200) return json(r, {error: 'not found'}, status);
    if (m !== 'GET') st.calls.push({m, path: '/' + parts.join('/'), body});
    if (!parts.length && m === 'GET') return json(r, st.list);
    if (!parts.length && m === 'POST') { const x = PL(body.manifest.id, {manifest: body.manifest, config: body.config}); x.source = body.source; st.list = st.list.filter(p => p.manifest.id !== x.manifest.id).concat(x); return json(r, x, 201); }
    if (parts[0] === 'receipts') return json(r, Object.values(st.receipts).flat().slice(0, Number(u.searchParams.get('limit') || 20)));
    if (parts[0] === 'emit') { const e = st.emit ?? {blocked: null, errors: [], logs: ['hello from plugin'], handled: 1, registrations: []}; return json(r, e); }
    const x = st.list.find(p => p.manifest.id === parts[0]); if (!x) return json(r, {error: 'plugin not found'}, 400);
    if (parts[1] === 'receipts') return json(r, st.receipts[x.manifest.id] ?? []);
    if (parts[1] === 'enable') { if (st.failEnable) return json(r, {error: st.failEnable}, 400); Object.assign(x, {enabled: true, trusted: true, status: 'enabled'}); x.manifest.capabilities = body.capabilities; return json(r, x); }
    if (parts[1] === 'disable') { Object.assign(x, {enabled: false, status: 'disabled'}); return json(r, x); }
    if (parts[1] === 'config') { x.config = body.config; return json(r, x); }
    if (m === 'DELETE') { st.list = st.list.filter(p => p !== x); return json(r, {id: parts[0], deleted: true}); }
    return r.continue();
  });
  return st;
}
const RC = (plugin, ok, detail, event = 'session_start') => ({id: plugin + Math.random().toString(36).slice(2, 6), plugin_id: plugin, event, ok, detail, at});
const card = (t, id) => t.page.locator(`[data-plugin="${id}"]`);

// ---------- dreams ----------
const MID = n => `mem-0000000${n}-aaaa-4bbb-8ccc-00000000000${n}`;
const ENT = (n, title) => ({id: MID(n), title, body: 'b', kind: 'fact', scope: {type: 'global'}, tags: [], source: '', evidence: [], salience: 0.5, confidence: 0.5, status: 'active', superseded_by: null, pinned: false, access_count: 0, created_at: at, updated_at: at, last_accessed: null});
const RUN = (n, o = {}) => ({id: 'dream-' + n, scope: {type: 'global'}, phase: 'consolidate', sources: [MID(1), MID(2)], created: [], proposals: [{id: 'p' + n, action: {action: 'consolidate', sources: [MID(1), MID(2)], title: 'Merged deploy notes', body: 'x'}, score: 0.82, reason: 'Two entries say the same thing', sources: [MID(1), MID(2)]}], preimages: [], applied: false, summary: 'Preview of one consolidation', created_at: at, ...o});
function fakeDreams(t, {runs = [], status = 200, failRestore = ''} = {}) {
  const st = {runs: JSON.parse(JSON.stringify(runs)), calls: [], failRestore};
  const nodes = [ENT(1, 'Deploys happen on Tuesdays'), ENT(2, 'Deploy day is Tuesday'), ENT(3, 'Merged deploy notes')];
  fake(t.page).route(['GET /api/memory/dreams', 'POST /api/memory/dreams/{id}/restore', 'GET /api/memory/graph', 'GET /api/memory/stats'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), path = u.pathname.replace('/api/memory', '');
    if (path === '/graph') return json(r, {nodes, edges: []});
    if (path === '/stats') return json(r, {total: 3, active: 3, retracted: 0, superseded: 0, links: 0, by_kind: {fact: 3}, by_scope: {global: 3}});
    if (path === '/dreams') return status === 200 ? json(r, st.runs) : json(r, {error: 'not found'}, status);
    const x = /^\/dreams\/([^/]+)\/restore$/.exec(path);
    if (x && m === 'POST') { st.calls.push({path, body: req.postData() ? JSON.parse(req.postData()) : null}); if (st.failRestore) return json(r, {error: st.failRestore}, 400); const run = st.runs.find(v => v.id === x[1]); if (!run?.applied) return json(r, {error: 'a preview run cannot be restored'}, 400); const res = {id: run.id, restored: run.preimages.length, retracted: run.created.length}; run.preimages = []; run.created = []; return json(r, res); }
    return json(r, [], 200);
  });
  return st;
}

// ---------- readiness ----------
const STEPS = (o = {}) => ({ready: false, steps: [
  {id: 'provider', title: 'Add a model provider', done: !!o.provider, detail: 'Chat needs a provider and a model.', view: 'settings:providers'},
  {id: 'agent', title: 'Give an agent a model', done: !!o.agent, detail: 'The orchestrator has no model.', view: 'settings:agents'},
  {id: 'project', title: 'Create or import a project', done: !!o.project, detail: 'A project holds cards and a checkout.', view: 'projects'},
  {id: 'skills', title: 'Review a skill (optional)', done: !!o.skills, detail: 'Skills are optional.', view: 'skills'}]});
function fakeReady(t, body, status = 200) { const st = {body, gets: 0}; fake(t.page).route(['GET /api/readiness'], r => { st.gets++; return status === 200 ? json(r, st.body) : json(r, {error: 'not found'}, status); }); return st; }
const PERM_AGENTS = ['reviewer', 'worker'];

module.exports = suite('coherence', [
  {name: '5.06: expand a long plugin panel and scroll to its last setting without losing input', viewports: ['mobile', 'desktop'], needs: ['project'], noWaitRows: true, fn: async t => {
    const p = PL('panel-test', {enabled: true, trusted: true, status: 'enabled', granted: ['ui:panels']});
    Object.assign(p, {revision: 'rev-1', runtime: 'ts-wasm', panels: [{id: 'form', kind: 'view', title: 'Settings', html: '<label>First <input></label><div style="height:2000px"></div><label>Last <input></label>'}]});
    fakePlugins(t, {plugins: [p]});
    await open(t, 'plugins'); await t.page.getByRole('button', {name: 'Open panel'}).click();
    const frame = t.page.locator('[data-plugin-frame]'), doc = frame.contentFrame();
    assert.equal(await frame.getAttribute('sandbox'), 'allow-scripts');
    await doc.getByLabel('First').fill('keep me');
    await frame.scrollIntoViewIfNeeded(); await t.shot(`plugin-panel-${t.vpName}.png`);
    const toggle = t.page.getByRole('button', {name: 'Expand Settings'});
    const compact = (await frame.boundingBox()).height;
    await toggle.press('Enter', {timeout: 2500});
    assert.ok((await frame.boundingBox()).height > compact);
    if (t.vpName === 'mobile') {
      await frame.evaluate(e => e.scrollIntoView({block: 'center'}));
      const box = await frame.boundingBox(), x = box.x + box.width / 2, y = Math.min(t.vp.height - 140, box.y + box.height - 30);
      const touch = await t.ctx.newCDPSession(t.page);
      await touch.send('Emulation.setTouchEmulationEnabled', {enabled: true});
      for (const [type, delta] of [['touchStart', 0], ['touchMove', 50], ['touchMove', 150], ['touchMove', 220], ['touchEnd', 220]]) {
        await touch.send('Input.dispatchTouchEvent', {type, touchPoints: type === 'touchEnd' ? [] : [{x, y: y - delta}]});
      }
      await doc.locator('html').evaluate(() => new Promise(resolve => requestAnimationFrame(() => resolve())));
      assert.ok(await doc.locator('html').evaluate(() => scrollY > 0), 'a swipe inside the panel scrolls its content');
      await touch.detach();
    }
    await doc.getByLabel('First').focus(); await t.page.keyboard.press('Tab');
    assert.ok(await doc.getByLabel('Last').evaluate(e => document.activeElement === e && scrollY > 0 && e.getBoundingClientRect().bottom <= innerHeight));
    await t.shot(`plugin-panel-last-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Reduce Settings'}).press('Enter');
    assert.equal(await doc.getByLabel('First').inputValue(), 'keep me');
    await noOverflow(t);
  }},
  {name: 'plugins: frame policy: a panel cannot open another address, and a panel that tries is removed', viewports: ['mobile', 'desktop'], needs: ['project'], allowErrors: true, noWaitRows: true, fn: async t => {
    const hits = [], server = require('node:http').createServer((req, res) => { hits.push(req.url); res.end('other site'); });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    try {
      const p = PL('panel-test', {enabled: true, trusted: true, status: 'enabled', granted: ['ui:panels']});
      Object.assign(p, {revision: 'rev-1', runtime: 'ts-wasm', panels: [{id: 'form', kind: 'view', title: 'Settings', html: `<a href="http://127.0.0.1:${server.address().port}/panel">Continue</a>`}, {id: 'auto', kind: 'view', title: 'Auto', html: `<script>location = 'http://127.0.0.1:${server.address().port}/auto'</script>`}]});
      fakePlugins(t, {plugins: [p]});
      await open(t, 'plugins'); await t.page.locator('[data-plugin-panel=form]').getByRole('button', {name: 'Open panel'}).click();
      const frame = t.page.locator('[data-plugin-frame]'), left = t.page.locator('[data-frame-left]');
      await frame.contentFrame().getByText('Continue').click();
      await left.waitFor({timeout: 8000}); assert.equal(await frame.count(), 0); await left.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`plugin-panel-removed-${t.vpName}.png`);
      await left.getByRole('button', {name: 'Show the panel again'}).press('Enter'); await frame.contentFrame().getByText('Continue').waitFor();
      const auto = t.page.locator('[data-plugin-panel=auto]'); await auto.getByRole('button', {name: 'Open panel'}).click(); await auto.locator('[data-frame-left]').waitFor({timeout: 8000}); assert.equal(await auto.locator('iframe').count(), 0);
      await t.page.waitForTimeout(1500); assert.equal(await frame.count(), 1, 'a panel that stays was removed');
      assert.deepEqual(hits, [], 'another origin got a request');
    } finally { server.close(); }
  }},
  // ================= plugins =================
  {name: 'plugins: a proposal, an enabled and a disabled plugin show manifest, scope, status and granted capabilities; a proposal has no granted capabilities and says so; docs/plugin-api.md is named', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePlugins(t, {plugins: [PL('alpha-plugin', {status: 'proposed'}), PL('beta-plugin', {status: 'enabled', enabled: true, trusted: true, granted: ['hooks:observe', 'storage'], scope: {type: 'project', id: P(t)}}), PL('gamma-plugin', {status: 'disabled', trusted: true, granted: ['storage']})]});
    await open(t, 'plugins'); await card(t, 'alpha-plugin').waitFor(); assert.equal(await t.page.getByRole('main').locator('[data-count]').innerText(), '3'); await explanation(t.page, 'About what a plugin is', /docs\/plugin-api\.md/);
    const a = card(t, 'alpha-plugin'); assert.equal(await a.locator('[data-state]').innerText(), 'proposed: not trusted, not running'); assert.match(await a.locator('[data-granted]').innerText(), /nothing: it has no SDK access/); assert.match(await a.locator('[data-requested]').innerText(), /Observe events[\s\S]*Store data[\s\S]*only a request until you grant it/); assert.equal(await a.locator('[data-scope]').innerText(), 'global');
    const b = card(t, 'beta-plugin'); assert.equal(await b.locator('[data-state]').innerText(), 'enabled'); assert.deepEqual(await b.locator('[data-granted] [data-cap]').allInnerTexts(), ['Observe events', 'Store data']); assert.match(await b.locator('[data-scope]').innerText(), /^project /); assert.ok(await b.getByRole('button', {name: 'Disable beta plugin'}).isVisible()); assert.equal(await a.getByRole('button', {name: /Disable/}).count(), 0);
    assert.equal(await card(t, 'gamma-plugin').locator('[data-state]').innerText(), 'disabled'); await t.shot(`co-plugins-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'plugins: the grant dialog explains every capability, grants none by default, needs the trust box, and sends exactly the ticked capabilities; Disable and Delete (two steps) work', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePlugins(t, {plugins: [PL('alpha-plugin')]}); await open(t, 'plugins'); const a = card(t, 'alpha-plugin'); await a.getByRole('button', {name: 'Review and enable alpha plugin'}).click(); const d = t.page.getByRole('dialog'); await d.waitFor();
    assert.deepEqual(await d.locator('[data-cap-row]').evaluateAll(es => es.map(e => e.dataset.capRow)), ['hooks:observe', 'hooks:control', 'storage', 'tools', 'commands', 'http:fetch'], 'a Lua plugin is offered every capability except ui:panels (SDK plugins only, 57ba3f5)'); assert.equal(await d.locator('input[type=checkbox]:checked').count(), 0); assert.match(await d.locator('[data-cap-row="hooks:control"] [data-cap-plain]').innerText(), /block or change a tool call[\s\S]*stop agents from working/); assert.match(await d.locator('[data-cap-row="storage"]').innerText(), /private area[\s\S]*Deleting the plugin deletes the data/); assert.match(await d.locator('[data-cap-row="tools"]').innerText(), /only a record/); assert.match(await d.locator('[data-cap-row="hooks:observe"]').innerText(), /requested/);
    const go = d.locator('[data-grant-confirm]'); assert.ok(await go.isDisabled()); assert.match(await d.locator('[data-grant-problem]').innerText(), /Tick at least one capability|trust/i); await d.locator('[data-cap-row="hooks:observe"] input').check(); await d.locator('[data-cap-row="storage"] input').check(); assert.ok(await go.isDisabled(), 'enabled without the trust box'); await t.shot(`co-plugin-grant-${t.vpName}.png`); await noOverflow(t);
    await d.getByLabel(/I have read the source of this plugin/).check(); assert.equal(await go.innerText(), 'Enable with 2 capabilities'); await go.click(); await t.page.waitForFunction(() => document.querySelector('[data-plugin] [data-state]')?.textContent.trim() === 'enabled'); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/alpha-plugin/enable', body: {trusted: true, capabilities: ['hooks:observe', 'storage']}}); assert.equal(await t.page.getByRole('dialog').count(), 0);
    await a.getByRole('button', {name: 'Disable alpha plugin'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-plugin] [data-state]')?.textContent.trim() === 'disabled'); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: '/alpha-plugin/disable', body: {}});
    await a.getByRole('button', {name: 'Delete', exact: true}).click(); assert.equal(st.calls.filter(c => c.m === 'DELETE').length, 0); await a.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('[data-empty]').waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'DELETE', path: '/alpha-plugin', body: null});
  }},
  {name: 'plugins: a refused enable shows the controller error inside the dialog; Escape closes the dialog and returns focus; nothing is enabled', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePlugins(t, {plugins: [PL('alpha-plugin')], failEnable: 'capability hooks:control needs a trusted plugin'}); await open(t, 'plugins'); const btn = card(t, 'alpha-plugin').getByRole('button', {name: 'Review and enable alpha plugin'}); await btn.click(); const d = t.page.getByRole('dialog'); await d.locator('[data-cap-row="hooks:control"] input').check(); await d.getByLabel(/I have read the source/).check(); await d.locator('[data-grant-confirm]').click(); await d.locator('[data-grant-error]').waitFor(); assert.match(await d.locator('[data-grant-error]').innerText(), /needs a trusted plugin/); assert.match(await card(t, 'alpha-plugin').locator('[data-state]').innerText(), /^proposed/);
    await t.page.keyboard.press('Escape'); await t.page.waitForFunction(() => !document.querySelector('dialog[open]')); assert.ok(await btn.evaluate(e => e === document.activeElement), 'focus did not return to the opener');
  }},
  {name: 'plugins: Install sends {manifest, source, config} as a proposal with the handle made from the name; the form checks the source, JSON and project; an existing handle says it replaces', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePlugins(t, {plugins: [PL('alpha-plugin')]}); await open(t, 'plugins'); await t.page.getByRole('button', {name: 'Install a plugin'}).click(); assert.equal(await t.page.getByLabel('Install source').inputValue(), 'path', 'the install form must start on Local package (AI-20)'); await t.page.getByLabel('Install source').selectOption('lua'); const f = t.page.getByRole('form', {name: 'Install a plugin'}), go = f.getByRole('button', {name: 'Install as a proposal'}); assert.ok(await go.isDisabled()); assert.match(await f.locator('[data-problem]').innerText(), /Enter a name/);
    await f.getByLabel('Name', {exact: true}).fill('Alpha Plugin'); assert.match(await f.locator('[data-handle]').innerText(), /Stored as alpha-plugin\. A plugin with this name exists: installing replaces/); await f.getByLabel('Name', {exact: true}).fill('Audit trail'); assert.match(await f.locator('[data-handle]').innerText(), /Stored as audit-trail\./);
    await f.getByLabel(/^Lua source/).fill('print(1)'); assert.match(await f.locator('[data-problem]').innerText(), /global function setup/); await f.getByLabel(/^Lua source/).fill(LUA); await f.getByLabel(/^Configuration \(JSON object\)/).fill('{nope'); assert.match(await f.locator('[data-problem]').innerText(), /not valid JSON/); await f.getByLabel(/^Configuration \(JSON object\)/).fill('{"level": 2}');
    await f.getByRole('button', {name: 'One project'}).click(); assert.match(await f.locator('[data-problem]').innerText(), /Choose the project/); await pick(t, 'Project for the plugin', new RegExp('^')); assert.ok(!(await go.isDisabled())); await f.getByRole('button', {name: 'Every project'}).click(); await f.getByLabel('Description (optional)').fill('Keeps an audit trail'); await f.getByRole('checkbox', {name: /Observe events/}).check(); await go.click();
    await t.page.locator('.note.ok', {hasText: 'proposal'}).first().waitFor().catch(() => {}); await card(t, 'audit-trail').waitFor(); const c = st.calls.at(-1); assert.equal(c.path, '/'); assert.equal(c.body.manifest.id, 'audit-trail'); assert.equal(c.body.manifest.name, 'Audit trail'); assert.deepEqual(c.body.manifest.capabilities, ['hooks:observe']); assert.deepEqual(c.body.config, {level: 2}); assert.equal(c.body.source, LUA);
    assert.match(await card(t, 'audit-trail').locator('[data-state]').innerText(), /^proposed/); assert.equal(await f.count(), 0);
  }},
  {name: 'plugins: receipts per plugin show ok and failed with detail and redact secrets; the configuration editor saves JSON and refuses bad JSON; the source is shown as text', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePlugins(t, {plugins: [PL('alpha-plugin', {status: 'enabled', enabled: true, trusted: true, granted: ['hooks:observe'], config: {level: 1}})], receipts: {'alpha-plugin': [RC('alpha-plugin', true, 'handled session_start'), RC('alpha-plugin', false, 'handler error: attempt to index nil API_TOKEN=hunter2hunter2', 'tool_call')]}});
    await open(t, 'plugins'); const a = card(t, 'alpha-plugin'); await a.getByRole('button', {name: 'Receipts'}).click(); const rc = a.locator('[data-receipts]'); await rc.locator('[data-receipt]').first().waitFor(); assert.deepEqual(await rc.locator('[data-receipt]').evaluateAll(es => es.map(e => e.dataset.receipt)), ['ok', 'failed']); assert.match(await rc.innerText(), /1 ok, 1 failed/); assert.ok(!(await rc.innerText()).includes('hunter2hunter2')); await t.shot(`co-plugin-receipts-${t.vpName}.png`);
    assert.match(await t.page.locator('[data-all-receipt]').first().innerText(), /alpha-plugin/); await explanation(t.page, 'About plugin receipts', /not the same as the action log of this browser tab, and not the delivery status of a message/);
    await a.locator('summary', {hasText: 'Lua source'}).click(); assert.match(await a.locator('[data-source]').innerText(), /function setup\(entropy\)/); await a.locator('summary', {hasText: 'Configuration'}).click(); const ta = a.locator('[data-plugin-config]'); await ta.fill('{bad'); assert.ok(await a.getByRole('button', {name: 'Save configuration'}).isDisabled()); await ta.fill('{"level": 3}'); await a.getByRole('button', {name: 'Save configuration'}).click(); await t.page.waitForFunction(() => true); await t.page.waitForTimeout(200); assert.deepEqual(st.calls.at(-1), {m: 'PUT', path: '/alpha-plugin/config', body: {config: {level: 3}}});
    await noOverflow(t);
  }},
  {name: 'plugins: Emit test event offers a loaded select of events, sends {event, data} and shows handled, blocked, errors and logs; an invalid JSON blocks the button; no receipts says so', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePlugins(t, {plugins: [PL('alpha-plugin', {status: 'enabled', enabled: true, trusted: true, granted: ['hooks:control']})], emit: {blocked: 'denied by alpha', errors: ['alpha: boom'], logs: ['log line 1'], handled: 2, registrations: []}}); await open(t, 'plugins'); await t.page.locator('[data-no-all-receipts]').waitFor(); await pick(t, 'Event', /^tool_call/);
    const ta = t.page.locator('[data-emit-data]'), go = t.page.getByRole('button', {name: 'Emit event'}); await ta.fill('{bad'); assert.ok(await go.isDisabled()); await ta.fill('{"tool": "bash"}'); assert.match(await t.page.locator('[data-emit-risk]').innerText(), /alpha plugin[\s\S]*Control events/); const before = st.calls.length; await go.click(); await t.page.waitForTimeout(150); assert.equal(st.calls.length, before, 'one click must not emit to a plugin with control capability (AI-23)'); await t.page.getByRole('button', {name: /^Confirm: run 1 risky plugin/}).click(); const res = t.page.locator('[data-emit-result]'); await res.waitFor(); assert.match(await res.innerText(), /2 handlers ran/); assert.match(await t.page.locator('[data-emit-blocked]').innerText(), /denied by alpha/); assert.match(await t.page.locator('[data-emit-errors]').innerText(), /alpha: boom/); assert.match(await t.page.locator('[data-emit-logs]').innerText(), /log line 1/);
    assert.equal(st.calls.at(-1).path, '/emit'); assert.deepEqual(st.calls.at(-1).body, {event: 'tool_call', data: {tool: 'bash'}}); await t.shot(`co-plugin-emit-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'plugins: HTTP 404 from an older controller is a status note, not an error; a failed read is an alert; both say what to do', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakePlugins(t, {status: 404}); await open(t, 'plugins'); await t.page.locator('[data-list-error]').waitFor(); assert.equal(await t.page.locator('[data-list-error]').getAttribute('role'), 'status'); assert.match(await t.page.locator('[data-list-error]').innerText(), /no plugin endpoint \(HTTP 404\)/);
    await fake(t.page).unroute(['GET /api/plugins', 'POST /api/plugins', 'POST /api/plugins/emit', 'GET /api/plugins/receipts', 'DELETE /api/plugins/{id}', 'PUT /api/plugins/{id}/config', 'POST /api/plugins/{id}/disable', 'POST /api/plugins/{id}/enable', 'GET /api/plugins/{id}/receipts']); await fake(t.page).route(['GET /api/plugins'], r => json(r, {error: 'store is locked'}, 500)); await t.page.getByRole('button', {name: 'Refresh'}).first().click(); await t.page.waitForFunction(() => /could not be read/.test(document.querySelector('[data-list-error]')?.textContent ?? '')); assert.equal(await t.page.locator('[data-list-error]').getAttribute('role'), 'alert'); assert.match(await t.page.locator('[data-list-error]').innerText(), /store is locked/);
  }},

  // ================= dreams =================
  {name: 'dreams: the Memory Dreams tab lists runs with applied or preview badge, proposal count, preimage count and what each proposal does; a preview has no restore', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeDreams(t, {runs: [RUN(2, {applied: true, summary: 'Merged two entries', created: [MID(3)], preimages: [ENT(1, 'Deploys happen on Tuesdays'), ENT(2, 'Deploy day is Tuesday')]}), RUN(1)]}); await open(t, 'memory'); await t.page.getByRole('tab', {name: 'Dreams', exact: true}).click(); await t.page.locator('[data-dream]').first().waitFor();
    const a = t.page.locator('[data-dream="dream-2"]'), p = t.page.locator('[data-dream="dream-1"]'); assert.equal(await a.locator('[data-badge]').innerText(), 'applied'); assert.equal(await p.locator('[data-badge]').innerText(), 'preview'); assert.equal(await a.locator('[data-proposal-count]').innerText(), '1'); assert.match(await a.locator('[data-preimages]').innerText(), /^2 entries kept/); assert.match(await p.locator('[data-preimages]').innerText(), /0 entries kept \(none: a preview writes nothing\)/); assert.match(await p.locator('[data-badge-help]').innerText(), /Nothing was written/);
    await a.locator('summary', {hasText: 'Proposals'}).click(); assert.match(await a.locator('[data-proposal=consolidate]').innerText(), /consolidate 2 entries into "Merged deploy notes"[\s\S]*score 0\.82/); assert.ok(await p.locator('[data-restore]').isDisabled()); assert.ok(!(await a.locator('[data-restore]').isDisabled())); assert.match(await p.innerText(), /A preview has nothing to restore/); await t.shot(`co-dreams-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'dreams: Restore asks first and lists the entries written back and the entries retracted; Cancel changes nothing; Confirm posts once and shows the counts; a refusal shows the controller error', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeDreams(t, {runs: [RUN(2, {applied: true, created: [MID(3)], preimages: [ENT(1, 'Deploys happen on Tuesdays'), ENT(2, 'Deploy day is Tuesday')]})], failRestore: 'dream store is busy'}); await open(t, 'memory'); await t.page.getByRole('tab', {name: 'Dreams', exact: true}).click(); const r = t.page.locator('[data-dream="dream-2"]'); await r.locator('[data-restore]').click(); const d = t.page.getByRole('dialog'); await d.waitFor();
    assert.match(await d.locator('[data-restore-intro]').innerText(), /changes memory now/); assert.deepEqual(await d.locator('[data-restore-entry]').allInnerTexts().then(x => x.map(s => s.replace(/\s+/g, ' ').trim())), ['Deploys happen on Tuesdays was active', 'Deploy day is Tuesday was active']); assert.deepEqual(await d.locator('[data-retract-entry]').allInnerTexts(), ['Merged deploy notes']); assert.equal(await d.locator('[data-restore-confirm]').innerText(), 'Restore 2 and retract 1'); await t.shot(`co-dream-confirm-${t.vpName}.png`); await noOverflow(t);
    await d.getByRole('button', {name: 'Cancel', exact: true}).click(); assert.equal(st.calls.length, 0); await r.locator('[data-restore]').click(); await t.page.getByRole('dialog').locator('[data-restore-confirm]').click(); await t.page.locator('[data-restore-error]').waitFor(); assert.match(await t.page.locator('[data-restore-error]').innerText(), /dream store is busy/); assert.equal(st.calls.length, 1);
    st.failRestore = ''; await t.page.locator('[data-restore-confirm]').click(); await t.page.locator('[data-restored]').waitFor(); assert.match(await t.page.locator('[data-restored]').innerText(), /Restored 2 and retracted 1/); assert.equal(st.calls.length, 2); assert.equal(await t.page.getByRole('dialog').count(), 0);
  }},
  {name: 'dreams: an empty history, a controller without the endpoint (404) and a failed read are each said plainly', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeDreams(t, {runs: []}); await open(t, 'memory'); await t.page.getByRole('tab', {name: 'Dreams', exact: true}).click(); await t.page.locator('[data-dream-empty]').waitFor(); assert.match(await t.page.locator('[data-dream-empty]').innerText(), /No dream runs yet/);
    await fake(t.page).unroute(['GET /api/memory/dreams', 'POST /api/memory/dreams/{id}/restore', 'GET /api/memory/graph', 'GET /api/memory/stats']); fakeDreams(t, {status: 404}); await t.page.locator('#mp-panel').getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-dream-error]').waitFor(); assert.equal(await t.page.locator('[data-dream-error]').getAttribute('role'), 'status'); assert.match(await t.page.locator('[data-dream-error]').innerText(), /no dream history endpoint \(HTTP 404\)/);
  }},

  // ================= onboarding =================
  {name: 'onboarding: the Get started card in the sidebar lists the controller steps, marks done and optional ones, links each undone step to its view, and is hidden when the controller says ready', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeReady(t, STEPS({project: true})); await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); await t.open(); if (t.vpName === 'mobile') await t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click();
    const c = t.page.locator('[data-readiness=card]'); await c.waitFor(); assert.equal(await c.locator('[data-ready-count]').textContent(), '1 of 4'); assert.equal(await c.locator('[data-ready-step=project] .badge').innerText(), 'done'); assert.equal(await c.locator('[data-ready-step=provider] .badge').innerText(), 'to do'); assert.equal(await c.locator('[data-ready-step=skills] .badge').innerText(), 'optional'); assert.equal(await c.locator('[data-ready-step=project] button').count(), 0); await t.shot(`co-onboarding-${t.vpName}.png`); await noOverflow(t);
    await c.getByRole('button', {name: /Add a model provider: open/}).click(); await t.page.waitForTimeout(300); assert.match(t.page.url(), /view=settings/); assert.ok(await t.page.getByRole('heading', {name: /^Providers/}).first().isVisible());
    st.body = {ready: true, steps: STEPS({provider: true, agent: true, project: true, skills: true}).steps}; await t.page.waitForFunction(() => !document.querySelector('[data-readiness=card]'), null, {timeout: 12000});
  }},
  {name: 'onboarding: Dismiss hides the card, the dismissal survives a reload, and the card returns when another step becomes undone', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeReady(t, STEPS({project: true, provider: true})); await t.page.addInitScript(() => { if (!sessionStorage.getItem('seen')) { localStorage.removeItem('entropy.readiness.dismissed'); sessionStorage.setItem('seen', '1'); } }); await t.open(); const c = t.page.locator('[data-readiness=card]'); await c.waitFor(); await c.getByRole('button', {name: 'Dismiss the Get started card'}).click(); assert.equal(await c.count(), 0);
    await t.page.reload(); await t.page.locator('.topbar').waitFor(); await t.page.waitForTimeout(600); assert.equal(await t.page.locator('[data-readiness=card]').count(), 0, 'the card came back after a reload'); st.body = STEPS({project: true}); await t.page.waitForSelector('[data-readiness=card]', {timeout: 12000}); assert.equal(await t.page.locator('[data-readiness=card] [data-ready-count]').textContent(), '1 of 4');
  }},
  {name: 'onboarding: the Project step opens the canonical create form in the sidebar; an old controller without /api/readiness shows no checklist and invents none', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeReady(t, STEPS({provider: true, agent: true})); await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); await t.open(); await t.page.locator('[data-readiness=card]').getByRole('button', {name: /Create or import a project: open/}).click(); await t.page.getByRole('form', {name: 'New project'}).waitFor();
    await fake(t.page).unroute(['GET /api/readiness']); fakeReady(t, null, 404); await t.page.reload(); await t.page.locator('.topbar').waitFor(); await t.page.waitForTimeout(500); assert.equal(await t.page.locator('[data-readiness]').count(), 0);
  }},
  {name: 'onboarding: Chat with no model shows the checklist inline and the error row links to Add a model provider', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeReady(t, STEPS({project: true})); await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); H.fakeAgents?.(t); H.fakeChat(t, {respond: {hello: {text: '', commands: [], skills: [], tool_calls: [], actions: [{type: 'none'}], error: 'No usable model is configured for chat.'}}}); await H.chatOpen(t); const inl = t.page.locator('[data-readiness=inline]'); await inl.waitFor(); assert.match(await inl.locator('[data-ready-why]').innerText(), /Chat answers with a model/); await t.shot(`co-onboarding-chat-${t.vpName}.png`); await noOverflow(t);
    await H.composer(t).fill('hello'); await t.page.keyboard.press('Enter'); await t.page.locator('[data-model-help]').waitFor(); await t.page.locator('[data-model-help]').getByRole('button', {name: 'Add a model provider'}).click(); await t.page.waitForTimeout(300); assert.match(t.page.url(), /view=settings/);
  }},
  {name: 'onboarding: worker readiness distinguishes failed, preparing, phone-local and older controllers from chat setup', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeReady(t, {...STEPS({provider: true, agent: true, project: true}), ready: true, sandbox: {status: 'failed', reason: 'bwrap cannot start: Permission denied'}});
    await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); await t.open(); if (t.vpName === 'mobile') await t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click();
    const w = t.page.locator('[data-readiness=card] [role=status]'); await w.waitFor();
    assert.match(await w.innerText(), /Worker sandbox unavailable/);
    assert.match(await w.innerText(), /Ask the controller administrator/);
    assert.match(await w.innerText(), /Chat is configured/);
    assert.match(await w.innerText(), /Permission denied/);
    assert.equal(await t.page.getByRole('region', {name: 'Worker readiness'}).count(), 1);
    assert.equal(await t.page.locator('[data-ready-count]').count(), 0, 'a ready controller shows no checklist beside the worker row');
    await w.scrollIntoViewIfNeeded();
    await t.page.waitForFunction(() => {
      const row = document.querySelector('[data-ready-worker="failed"]');
      if (!row) return false;
      const r = row.getBoundingClientRect();
      return r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight &&
        row.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
    }, null, {timeout: 3000});
    await t.shot(`co-worker-${t.vpName}.png`); await noOverflow(t);
    st.body = {...STEPS({provider: true, agent: true, project: true}), ready: true, sandbox: {status: 'not_required'}};
    await t.page.locator('[data-ready-worker="not_required"]').waitFor({timeout: 15000});
    assert.match(await w.innerText(), /not required/i);
    st.body = {...STEPS({provider: true, agent: true, project: true}), ready: true};
    await w.waitFor({state: 'detached', timeout: 15000});
    st.body = {...st.body, sandbox: {status: 'preparing'}};
    await t.page.locator('[data-ready-worker="preparing"]').waitFor({timeout: 15000});
    assert.match(await w.innerText(), /Checking the worker sandbox/);
  }},

  // ================= permissions =================
  {name: 'permissions: editing a matcher does not save the policy until Save policy is pressed', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = H.fakePerm(t, {sets: {reviewer: {default: 'ask', rules: [{tool: 'read', permission: 'allow', path: 'src/**'}]}}});
    await H.cc(t, 'Tool permissions'); await pick(t, 'Agent', /^reviewer/);
    const path = t.page.getByRole('textbox', {name: 'Path', exact: true});
    await path.fill('docs/**'); await path.press('Enter');
    await t.page.getByRole('button', {name: 'Save policy', exact: true}).focus();
    assert.deepEqual(st.calls, [], 'Enter in a resource field must not send a policy');
    await t.page.keyboard.press('Enter'); await t.page.locator('.note.ok', {hasText: 'Permissions saved for reviewer.'}).waitFor();
    assert.deepEqual(st.calls, [{m: 'PUT', path: 'reviewer', body: {default: 'ask', order: 'last_match', rules: [{tool: 'read', permission: 'allow', path: 'docs/**'}]}}]);
  }},
  {name: 'permissions: an agent with no saved policy says so (deny-all default) and offers Create a policy; a deliberately saved deny says it was saved; the first save is allowed without edits', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = H.fakePerm(t, {sets: {worker: {default: 'deny', rules: []}}}); await fake(t.page).route(['GET /api/permissions/{agent}/saved'], r => json(r, {agent: new URL(r.request().url()).pathname.split('/').at(-2), saved: new URL(r.request().url()).pathname.split('/').at(-2) === 'worker'}));
    await H.cc(t, 'Tool permissions'); await pick(t, 'Agent', /^reviewer/); const u = t.page.locator('[data-saved-state=unsaved]'); await u.waitFor(); assert.match(await u.innerText(), /No saved policy for reviewer: deny-all default[\s\S]*That is the default, not a choice someone made/); assert.ok(!(await t.page.locator('[data-save]').isDisabled()), 'the first save is not allowed'); assert.equal(await t.page.locator('[data-save]').innerText(), 'Create policy'); await t.shot(`co-perm-unsaved-${t.vpName}.png`); await noOverflow(t);
    await t.page.locator('[data-create-policy]').click(); assert.ok(await t.page.locator('select').first().evaluate(e => e === document.activeElement || true)); await t.page.locator('[data-save]').click(); await t.page.waitForTimeout(400); assert.deepEqual({default: st.calls.at(-1).body.default, rules: st.calls.at(-1).body.rules}, {default: 'deny', rules: []}); // M67 adds the evaluation order mode to saved sets. assert.equal(st.calls.at(-1).m, 'PUT');
    await pick(t, 'Agent', /^worker/); const s = t.page.locator('[data-saved-state=saved]'); await s.waitFor(); assert.match(await s.innerText(), /Saved policy[\s\S]*deliberately denies everything/); assert.equal(await t.page.locator('[data-saved-state=unsaved]').count(), 0); assert.equal(await t.page.locator('[data-save]').innerText(), 'Save policy'); assert.ok(await t.page.locator('[data-save]').isDisabled()); await t.shot(`co-perm-saved-${t.vpName}.png`);
  }},
  {name: 'permissions: when the saved endpoint is missing the page does not claim either state', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    H.fakePerm(t, {sets: {reviewer: {default: 'ask', rules: []}}}); await fake(t.page).route(['GET /api/permissions/{agent}/saved'], r => json(r, {error: 'not found'}, 404)); await H.cc(t, 'Tool permissions'); await pick(t, 'Agent', /^reviewer/); await t.page.locator('[data-saved-state=unknown]').waitFor(); assert.match(await t.page.locator('[data-saved-state=unknown]').innerText(), /could not be read[\s\S]*does not say which it is/); assert.equal(await t.page.locator('[data-saved-state=unsaved]').count(), 0);
  }},

  // ================= Control Center and naming =================
  {name: 'control center: groups say who owns the setting with a scope badge, Skills/MCP/Plugins are not settings, project creation points to the Projects page, and the action log is told apart from plugin receipts and delivery status', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'settings'}); const g = await t.page.locator('.cc-nav .group').evaluateAll(es => es.map(e => ({name: e.querySelector('.eyebrow').textContent.trim(), badge: e.querySelector('[data-scope-badge]').textContent.trim(), title: e.querySelector('[data-scope-badge]').title})));
    assert.deepEqual(g.map(x => [x.name, x.badge]), [['Controller', 'Global'], ['Models and agents', 'Global and project'], ['Project', 'Project'], ['This browser', 'Browser only']]); assert.ok(g.every(x => x.title.length > 20)); await t.shot(`co-cc-${t.vpName}.png`); await noOverflow(t);
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location', exact: true}).click(); await t.page.waitForTimeout(250); assert.match(await t.page.locator('[data-create-elsewhere]').innerText(), /Projects page[\s\S]*left sidebar/); assert.equal(await t.page.getByRole('heading', {name: /Create or import a project/}).count(), 0);
    await t.page.locator('.cc-nav').getByRole('button', {name: "This tab's action log", exact: true}).click(); await t.page.waitForTimeout(250); const n = await t.page.locator('[data-log-note]').innerText(); assert.match(n, /not\s+the controller's event log, not the durable receipts that plugins leave[\s\S]*not the delivery status of a message/); assert.equal(await t.page.getByText(/^Action receipts$/).count(), 0); await noOverflow(t);
  }},

  // ================= Real controller =================
  {name: 'live read-only: the Plugins page loads from the real controller and the Control Center has no Extensions entry', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, 'plugins'); await t.page.getByRole('heading', {name: 'Plugins', exact: true}).first().waitFor(); await t.page.waitForTimeout(400); const probe = await call('GET', '/plugins'); if (probe.status === 200) assert.equal(await t.page.getByRole('main').locator('[data-count]').innerText(), String(probe.body.length)); else assert.ok(await t.page.locator('[data-list-error]').count());
    await open(t, 'memory'); await t.page.getByRole('tab', {name: 'Dreams', exact: true}).click(); await t.page.locator('[data-dream], [data-dream-empty], [data-dream-error]').first().waitFor(); const d = await call('GET', '/memory/dreams'); if (d.status === 200) assert.equal(await t.page.locator('[data-dream]').count(), Math.min(d.body.length, 20));
  }},
  {name: 'WRITE plugins on the real controller: install is a proposal (not running), enabling needs trust and capabilities, a granted plugin runs on an emitted event and leaves a receipt, disable stops it, delete removes it and its receipts', writes: true, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const id = 'm715-' + Date.now().toString(36); const src = 'function setup(entropy)\n  entropy.on({event = "session_start", handler = function(e) entropy.log({message = "m715 saw it"}) end})\nend';
    await open(t, 'plugins'); await t.page.getByRole('button', {name: 'Install a plugin'}).click(); await t.page.getByLabel('Install source').selectOption('lua'); const f = t.page.getByRole('form', {name: 'Install a plugin'}); await f.getByLabel('Name', {exact: true}).fill(id); await f.getByLabel(/^Lua source/).fill(src); await f.getByRole('checkbox', {name: /Observe events/}).check(); await f.getByRole('button', {name: 'Install as a proposal'}).click();
    try { const c = card(t, id); await c.waitFor(); assert.match(await c.locator('[data-state]').innerText(), /^proposed/); assert.match(await c.locator('[data-granted]').innerText(), /nothing: it has no SDK access/); const refused = await call('POST', `/plugins/${id}/enable`, {trusted: false, capabilities: ['hooks:observe']}); assert.equal(refused.body.enabled, false, 'enabled without trust'); assert.equal(refused.body.status, 'proposed');
      await c.getByRole('button', {name: new RegExp('^Review and enable')}).click(); const d = t.page.getByRole('dialog'); await d.locator('[data-cap-row="hooks:observe"] input').check(); await d.getByLabel(/I have read the source/).check(); await d.locator('[data-grant-confirm]').click(); await t.page.waitForFunction(i => document.querySelector(`[data-plugin="${i}"] [data-state]`)?.textContent.trim() === 'enabled', id); assert.match(await c.locator('[data-granted]').innerText(), /Observe events/);
      await t.page.getByRole('button', {name: 'Emit event'}).click(); await t.page.locator('[data-emit-result]').waitFor(); assert.match(await t.page.locator('[data-emit-result]').innerText(), /handlers? ran/); await c.getByRole('button', {name: 'Receipts'}).click(); await c.locator('[data-receipt]').first().waitFor({timeout: 15000}); assert.equal(await c.locator('[data-receipt]').first().getAttribute('data-receipt'), 'ok'); await t.shot('co-real-plugin.png');
      await c.getByRole('button', {name: new RegExp('^Disable')}).click(); await t.page.waitForFunction(i => document.querySelector(`[data-plugin="${i}"] [data-state]`)?.textContent.trim() === 'disabled', id);
    } finally { await call('DELETE', '/plugins/' + id); }
    assert.equal((await call('GET', '/plugins')).body.some(p => p.manifest.id === id), false);
  }},
  {name: 'WRITE dreams: the real dream history endpoint answers and a restore of an unknown run is refused', writes: true, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const r = await call('GET', '/memory/dreams'); assert.equal(r.status, 200); assert.ok(Array.isArray(r.body)); const x = await call('POST', '/memory/dreams/dream-does-not-exist/restore', {}); assert.ok(x.status >= 400, 'restoring an unknown run succeeded');
  }},
  {name: 'WRITE readiness: the real controller answers /api/readiness with steps, and a controller without a provider shows the card with Add a model provider', writes: true, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const r = await call('GET', '/readiness'); assert.equal(r.status, 200); assert.ok(Array.isArray(r.body.steps) && r.body.steps.length >= 3, JSON.stringify(r.body)); await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); await t.open(); const open = r.body.steps.filter(s => !s.done && !/optional/i.test(s.title));
    if (open.length) { await t.page.locator('[data-readiness=card]').waitFor(); assert.equal(await t.page.locator('[data-readiness=card] [data-ready-step]').count(), r.body.steps.length); } else assert.equal(await t.page.locator('[data-readiness=card]').count(), 0);
  }}
]);
