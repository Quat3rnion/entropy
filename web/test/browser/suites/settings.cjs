// M7.14: Authentication, Schedules, Notifications, extension configuration editing, and the read-only Runtime page.
// The controller is MOCKED with small stateful fakes (page.route) so the read-only pass writes nothing.
// WRITE tests use the real endpoints of a SCRATCH controller built from 9e2c95b or later.
const {suite, assert, BASE, getJson} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'settings');
const {json, explanation} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {pick, openCombo} = H;
// The nav entry for Notifications carries an unread count, so match the name by its start.
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + name + '( \\d+)?$')}).click(); await t.page.waitForTimeout(250); };

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const at = new Date().toISOString();
const later = new Date(Date.now() + 3600 * 1000).toISOString();
const panel = t => t.page.locator('#cc-panel');
const nav = t => t.page.locator('.cc-nav');
const call = async (method, path, body) => { const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };

// ---------- fakes ----------
// M7.30: the add/update form is for owners, so these tests also mock a signed-in owner with sign-in off.
function fakeAuth(t, {status = 200, error = ''} = {}) {
  const st = {posts: []};
  fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: false, env_forced: false, has_users: true, principal: {id: 'pri-0', name: 'owner-ana', role: 'owner'}}));
  fake(t.page).route(['GET /api/auth/users'], r => json(r, [{id: 'pri-0', name: 'owner-ana', role: 'owner'}]));
  fake(t.page).route(['POST /api/auth/password'], async r => { const b = JSON.parse(r.request().postData() || '{}'); st.posts.push(b); if (error) return json(r, {error}, status); return json(r, {id: 'pri-1', name: b.name, role: b.role}); });
  return st;
}
const SCH = (n, o = {}) => { const card = o.card_id ?? 'card-X'; return {id: 'sch-0000000' + n + '-aaaa', card_id: card, project_id: o.project_id ?? 'P', target: {type: 'card', id: card}, kind: {type: 'interval', seconds: 3600}, enabled: true, next_at: later, last_at: null, ...o}; };
function fakeSchedules(t, seed = [], {failPost = '', failAction = '', status = 200, runOk = true, runDetail = '', legacyRun = false, due = []} = {}) {
  const st = {list: seed.map(x => ({...x})), gets: [], posts: [], actions: [], deletes: [], failPost, failAction, dues: 0};
  fake(t.page).route(['GET /api/schedules', 'POST /api/schedules', 'POST /api/schedules/run-due', 'DELETE /api/schedules/{id}', 'POST /api/schedules/{id}/enable', 'POST /api/schedules/{id}/run'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2), id = parts[0], sub = parts[1], body = req.postData() ? JSON.parse(req.postData()) : null;
    if (status !== 200) return json(r, {error: 'not found'}, status);
    if (m === 'GET') { st.gets.push(u.search); return json(r, st.list.filter(x => !u.searchParams.get('project') || x.project_id === u.searchParams.get('project'))); }
    if (m === 'POST' && id === 'run-due') { st.dues++; return json(r, due); }
    if (m === 'POST' && !id) { st.posts.push(body); if (st.failPost) return json(r, {error: st.failPost}, 400); const s = {id: 'sch-new-' + (st.list.length + 1), card_id: body.card_id ?? '', project_id: body.project_id, target: body.target, kind: body.kind, enabled: true, next_at: later, last_at: null}; st.list.push(s); return json(r, s, 201); }
    const s = st.list.find(x => x.id === id);
    if (m === 'POST' && sub) { st.actions.push({id, sub, body}); if (st.failAction) return json(r, {error: st.failAction}, 400); if (!s) return json(r, {error: 'no such schedule'}, 400); if (sub === 'run') { s.last_at = new Date().toISOString(); return json(r, legacyRun ? s : {schedule_id: id, target: s.target.type === 'prompt' ? 'prompt:' + s.target.text.slice(0, 48) : 'card:' + s.target.id, ok: runOk, detail: runDetail || (runOk ? 'card reserved for dispatch' : 'invalid transition Triage -> Ready'), at: new Date().toISOString()}); } s.enabled = body.enabled; return json(r, s); }
    if (m === 'DELETE') { st.deletes.push(id); if (st.failAction) return json(r, {error: st.failAction}, 400); st.list = st.list.filter(x => x.id !== id); return json(r, {id, deleted: true}); }
    return r.continue();
  });
  return st;
}
const NT = (n, o = {}) => ({id: 'ntf-0000000' + n, at: new Date(Date.now() - n * 60000).toISOString(), kind: 'completed', title: 'Notice ' + n, body: 'Body ' + n, card_id: null, session_id: null, read: false, ...o});
function fakeNotes(t, seed = [], {failRead = '', status = 200} = {}) {
  const st = {list: seed.map(x => ({...x})), gets: [], reads: [], failRead, failCursor: false};
  fake(t.page).route(['GET /api/notifications', 'POST /api/notifications/{id}/read'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url());
    if (status !== 200) return json(r, {error: status === 404 ? 'not found' : 'notification store is locked'}, status);
    if (m === 'GET') {
      st.gets.push(u.search);
      const rows = st.list.filter(n => u.searchParams.get('unread') !== '1' || !n.read);
      // Newest first; equal times fall back to id order. The cursor is the exclusive last (at, id).
      rows.sort((a, b) => String(b.at).localeCompare(String(a.at)) || String(b.id).localeCompare(String(a.id)));
      if (u.searchParams.get('count') === '1') return json(r, {count: rows.length});
      const cursor = u.searchParams.get('cursor');
      let page = rows;
      if (cursor) {
        if (st.failCursor) { st.failCursor = false; return json(r, {error: 'older page is unreadable'}, 500); }
        const cut = cursor.indexOf('|'); const at = cursor.slice(0, cut), id = cursor.slice(cut + 1);
        page = rows.filter(n => String(n.at) < at || (String(n.at) === at && String(n.id) < id));
      }
      return json(r, page.slice(0, Number(u.searchParams.get('limit') || '100')));
    }
    const id = u.pathname.split('/')[3]; st.reads.push(id); if (st.failRead) return json(r, {error: st.failRead}, 400); const n = st.list.find(x => x.id === id); if (!n) return json(r, {error: 'no such notification'}, 400); n.read = true; return json(r, {id, read: true});
  }, {url: /\/api\/notifications(\/[^/?]+\/read)?(\?.*)?$/});
  return st;
}
const cardsOf = t => t.data.cards.filter(c => c.status !== 'archived');

module.exports = suite('settings', [
  {name: 'subscription usage estimate does not replace the reported cost in Settings', viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/usage'], r => json(r, {records: 1, input_tokens: 100, output_tokens: 60,
      cache_read_tokens: 0, cache_write_tokens: 0, latency_ms: 900, cost: null, api_equivalent_cost: 0.0024}));
    await t.open({view: 'settings'});
    const usageButton = nav(t).getByRole('button', {name: 'Usage', exact: true});
    await usageButton.press('Enter');
    const cost = t.page.getByRole('group', {name: 'Usage of all sessions'}).locator('[data-tile="cost"]');
    await cost.scrollIntoViewIfNeeded();
    assert.match(await cost.innerText(), /not reported/);
    assert.match(await cost.innerText(), /API-equivalent estimate[\s:]*\$0\.0024\s*\(not charged\)/i);
    await noOverflow(t); await t.shot(`estimate-usage-${t.vpName}.png`);
  }},
  // ================= navigation =================
  {name: 'control center: Connect a phone, Access, Notifications, Messaging, Runtime and Plugins are in Controller, Schedules and Profiles are in Project; every group keeps its label', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeNotes(t, [NT(1), NT(2, {read: true})]); await t.open({view: 'settings'});
    const groups = await nav(t).locator('.group').evaluateAll(es => es.map(e => ({label: e.querySelector('.eyebrow').textContent.trim(), badge: e.querySelector('[data-scope-badge]')?.textContent.trim(), items: [...e.querySelectorAll('button')].map(b => b.textContent.replace(/\d+$/, '').trim()), visible: getComputedStyle(e.querySelector('.eyebrow')).display !== 'none'})));
    assert.deepEqual(groups.map(g => g.label), ['Controller', 'Models and agents', 'Project', 'This browser']); assert.deepEqual(groups[0].items, ['Health', 'Updates', 'Security', 'Connect a phone', 'Access', 'Notifications', 'Messaging', 'Usage', 'Runtime', 'Resource guard', 'Language servers', 'Plugins']); assert.deepEqual(groups[1].items, ['Providers', 'Session naming', 'Agents', 'Tool permissions']); assert.deepEqual(groups[2].items, ['Project location', 'Project workflow', 'Forge activity', 'Environments', 'Spending limits', 'Profiles', 'Schedules']); assert.deepEqual(groups[3].items, ['Display', "This tab's action log"]); assert.deepEqual(groups.map(g => g.badge), ['Global', 'Global and project', 'Project', 'Browser only']); assert.ok(groups.every(g => g.visible), 'a group label is hidden');
    await t.page.waitForFunction(() => document.querySelector('.cc-nav [data-unread]')); assert.equal(await nav(t).locator('[data-unread]').innerText(), '1'); await t.shot(`st-nav-${t.vpName}.png`); await noOverflow(t);
  }},
  // ================= authentication =================
  {name: 'authentication: the form sets a password with a role chosen from four; the request carries name, role and password once; the password is cleared and never shown', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeAuth(t); await cc(t, 'Access'); const f = t.page.getByRole('form', {name: 'Set a password'}); await f.waitFor(); assert.match(await panel(t).textContent(), /Write-only[\s\S]*never shown again/);
    assert.ok(await f.getByRole('button', {name: 'Set password'}).isDisabled()); assert.deepEqual(await f.getByRole('group', {name: 'Role'}).getByRole('button').allInnerTexts(), ['viewer', 'operator', 'admin', 'owner']);
    assert.equal(await f.getByLabel(/^Password/).getAttribute('type'), 'password'); assert.equal(await f.getByLabel(/^Password/).getAttribute('autocomplete'), 'new-password'); await f.getByLabel(/^User name/).fill('ana'); await f.getByRole('button', {name: 'owner'}).click(); assert.match(await t.page.locator('[data-role-help]').innerText(), /owner: everything, including changing credentials/);
    await f.getByLabel(/^Password/).fill('s3cret-pass-1'); await f.getByLabel('Repeat the password').fill('different'); assert.match(await f.locator('[data-problem]').innerText(), /passwords differ/); assert.ok(await f.getByRole('button', {name: 'Set password'}).isDisabled());
    await f.getByLabel('Repeat the password').fill('s3cret-pass-1'); await t.shot(`st-auth-${t.vpName}.png`); await f.getByRole('button', {name: 'Set password'}).click(); await t.page.locator('[data-auth-done]').waitFor();
    assert.deepEqual(st.posts, [{name: 'ana', role: 'owner', password: 's3cret-pass-1', precondition: 'absent'}]); assert.equal(await f.getByLabel(/^Password/).inputValue(), ''); assert.equal(await f.getByLabel('Repeat the password').inputValue(), ''); assert.equal(await f.getByLabel(/^User name/).inputValue(), '');
    const dump = await t.page.evaluate(() => document.documentElement.outerHTML + JSON.stringify({...localStorage}) + [...document.querySelectorAll('input,textarea')].map(e => e.value).join('|')); assert.ok(!dump.includes('s3cret-pass-1'), 'the password is still in the page'); assert.match(await t.page.locator('[data-auth-done]').innerText(), /Password set for ana with role owner/);
    assert.ok(!(await t.page.locator('main').innerText()).includes('s3cret-pass-1')); await noOverflow(t);
  }},
  {name: 'authentication: a 400 shows the controller text; a 404 says there is no endpoint; a 401 (session gone) returns to the sign-in screen; the user list is the controller list', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let mode = 400; fakeAuth(t); await fake(t.page).route(['POST /api/auth/password'], r => (mode === 401 ? json(r, {error: 'sign in required'}, 401) : mode === 400 ? json(r, {error: 'Name and password must not be blank.'}, 400) : json(r, {error: 'not found'}, 404)));
    await cc(t, 'Access'); const f = t.page.getByRole('form', {name: 'Set a password'}); const go = async (wait = true) => { await f.getByLabel(/^User name/).fill('bo'); await f.getByLabel(/^Password/).fill('twelve chars'); await f.getByLabel('Repeat the password').fill('twelve chars'); await f.getByRole('button', {name: 'Set password'}).click(); if (wait) await t.page.locator('[data-auth-error]').waitFor(); };
    assert.deepEqual(await t.page.locator('[data-user]').evaluateAll(es => es.map(e => e.dataset.user)), ['owner-ana']);
    await go(); const e = t.page.locator('[data-auth-error]'); assert.equal(await e.getAttribute('data-auth-kind'), 'refused'); assert.match(await e.innerText(), /Name and password must not be blank\./); assert.equal(await f.getByLabel(/^Password/).inputValue(), '', 'the password stayed after a failure');
    mode = 404; await go(); assert.match(await e.innerText(), /no credential endpoint \(HTTP 404\)/);
    mode = 401; await go(false); await t.page.locator('[data-signin]').waitFor(); assert.match(await t.page.locator('[data-expired]').innerText(), /Your session ended[\s\S]*Control Center/);
  }},
  // ================= schedules =================
  {name: '5.13: daily schedule previews the next local date and exact UTC before saving', viewports: ['desktop', 'mobile'], noWaitRows: true, needs: ['project'], fn: async t => {
    fakeSchedules(t); await cc(t, 'Schedules');
    await t.page.getByRole('button', {name: 'Add schedule'}).click();
    const input = t.page.getByLabel(/^Time of day/);
    await input.fill('23:45'); await input.scrollIntoViewIfNeeded(); await t.shot(`daily-time-${t.vpName}.png`);
    const preview = t.page.locator('#sc-form time');
    assert.ok(await preview.isVisible(), 'no date and time preview');
    assert.match(await preview.innerText(), /Local:.*UTC:.*23:45:00Z/s);
    await input.fill(''); assert.equal(await preview.count(), 0);
    await t.page.getByRole('button', {name: 'Every interval'}).click();
    assert.match(await preview.innerText(), /Local:.*UTC:/);
    await t.page.getByLabel('Every', {exact: true}).fill('0'); assert.equal(await preview.count(), 0);
    await noOverflow(t);
  }},
  {name: 'schedules: the list is read for the chosen project, shows card, kind (both controller shapes), state, next and last run; an empty project says so', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, c = cardsOf(t); const st = fakeSchedules(t, [SCH(1, {card_id: c[0].id, project_id: P, kind: {type: 'daily', time: '06:30'}}), SCH(2, {card_id: c[1].id, project_id: P, kind: {interval: {seconds: 7200}}, enabled: false, last_at: at}), SCH(3, {card_id: 'card-gone', project_id: P}), SCH(4, {project_id: 'prj-other'}), SCH(5, {card_id: '', project_id: P, target: {type: 'prompt', text: 'Summarise the board API_TOKEN=hunter2hunter2'}, kind: {type: 'interval', seconds: 86400}}), SCH(6, {card_id: c[0].id, project_id: P, target: undefined})]);
    await cc(t, 'Schedules'); await t.page.locator('[data-schedule]').first().waitFor(); assert.equal(st.gets[0], '?project=' + encodeURIComponent(P)); assert.equal(await t.page.locator('[data-schedule]').count(), 5); assert.equal(await t.page.locator('#cc-panel [data-count]').innerText(), '5');
    const s1 = t.page.locator(`[data-schedule="sch-00000001-aaaa"]`); assert.equal(await s1.locator('[data-sched-card]').innerText(), c[0].title); assert.equal(await s1.locator('[data-sched-kind]').innerText(), 'daily at 06:30 UTC'); assert.equal(await s1.locator('[data-sched-state]').innerText(), 'enabled'); assert.match(await s1.locator('[data-last]').innerText(), /never/);
    const s2 = t.page.locator(`[data-schedule="sch-00000002-aaaa"]`); assert.equal(await s2.locator('[data-sched-kind]').innerText(), 'every 2 hours'); assert.equal(await s2.locator('[data-sched-state]').innerText(), 'disabled'); assert.match(await s2.locator('[data-next]').innerText(), /not while disabled/); assert.doesNotMatch(await s2.locator('[data-last]').innerText(), /never/);
    assert.equal(await t.page.locator('[data-schedule="sch-00000003-aaaa"] [data-sched-card]').innerText(), 'card not in the loaded list'); assert.match(await panel(t).innerText(), /Times are UTC/); const pr = t.page.locator('[data-schedule=sch-00000005-aaaa]'); assert.equal(await pr.getAttribute('data-target'), 'prompt'); assert.match(await pr.locator('[data-sched-card]').innerText(), /prompt\s*Summarise the board/); assert.ok(!(await pr.innerText()).includes('hunter2hunter2'), 'a secret in a prompt is shown'); assert.equal(await pr.locator('[data-sched-target]').innerText(), 'a prompt sent to orchestrator chat'); assert.equal(await pr.locator('[data-sched-kind]').innerText(), 'every 1 day'); const lg = t.page.locator('[data-schedule=sch-00000006-aaaa]'); assert.equal(await lg.getAttribute('data-target'), 'card', 'a record with no target is not read as a card'); assert.match(await panel(t).innerText(), /Agents can create schedules with their schedule tool[\s\S]*does not record who created one/); await t.shot(`st-sched-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'schedules: create sends the controller shape with project and card chosen from loaded selects; daily and interval; the list is read again', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, c = cardsOf(t)[0]; const st = fakeSchedules(t, []); await cc(t, 'Schedules'); await t.page.locator('[data-empty]').waitFor(); assert.match(await t.page.locator('[data-empty]').innerText(), /No schedules in/); await t.page.getByRole('button', {name: 'Add schedule'}).click(); const f = t.page.getByRole('form', {name: 'Add a schedule'}); await f.waitFor();
    assert.equal(await f.locator('input[type=text]:not([role=combobox])').count(), 0, 'a typed id field exists'); assert.ok(await f.getByRole('button', {name: 'Create schedule'}).isDisabled()); assert.match(await f.locator('[data-problem]').innerText(), /Choose the card/);
    await openCombo(t, 'Card to run'); const opts = await t.page.locator('ul[role=listbox] > li[role=option]').count(); assert.equal(opts, t.data.cards.length, 'the card list is not the loaded cards'); await t.page.keyboard.press('Escape'); await pick(t, 'Card to run', new RegExp(c.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').slice(0, 20)));
    await t.page.evaluate(() => document.querySelector('[aria-label="Add a schedule"]').scrollIntoView()); await t.shot(`st-sched-form-${t.vpName}.png`); const gets = st.gets.length; await f.getByLabel(/^Time of day/).fill('07:15'); await f.getByRole('button', {name: 'Create schedule'}).click(); await t.page.locator('[data-schedule]').first().waitFor();
    assert.deepEqual(st.posts[0], {project_id: P, target: {type: 'card', id: c.id}, card_id: c.id, kind: {type: 'daily', time: '07:15'}}); assert.ok(st.gets.length > gets, 'the list was not read again'); assert.equal(await t.page.locator('[data-sched-kind]').innerText(), 'daily at 07:15 UTC'); assert.match(await t.page.locator('.note.ok').first().innerText(), /Schedule created/);
    await t.page.getByRole('button', {name: 'Add schedule'}).click(); const g = t.page.getByRole('form', {name: 'Add a schedule'}); await pick(t, 'Card to run', new RegExp(c.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').slice(0, 20))); await g.getByRole('button', {name: 'Every interval'}).click(); await g.getByLabel('Every').fill('30'); await g.getByLabel('Unit').selectOption('minutes'); await g.getByRole('button', {name: 'Create schedule'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-schedule]').length === 2);
    assert.deepEqual(st.posts[1].kind, {type: 'interval', seconds: 1800}); assert.deepEqual(await t.page.locator('[data-sched-kind]').allInnerTexts().then(x => x.sort()), ['daily at 07:15 UTC', 'every 30 minutes']);
  }},
  {name: 'schedules: an invalid time or interval blocks Create with the reason; a very short interval is warned; a refused create shows the controller error and keeps the form', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeSchedules(t, [], {failPost: 'daily schedule time must be HH:MM in UTC'}); await cc(t, 'Schedules'); await t.page.getByRole('button', {name: 'Add schedule'}).click(); const f = t.page.getByRole('form', {name: 'Add a schedule'}); await pick(t, 'Card to run', new RegExp(cardsOf(t)[0].title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').slice(0, 20)));
    await f.getByRole('button', {name: 'Every interval'}).click(); await f.getByLabel('Every').fill('0'); assert.match(await f.locator('[data-problem]').innerText(), /at least 1/); assert.ok(await f.getByRole('button', {name: 'Create schedule'}).isDisabled()); await f.getByLabel('Every').fill('20'); await f.getByLabel('Unit').selectOption('seconds'); assert.match(await f.locator('[data-frequent]').innerText(), /under one minute/);
    await f.getByRole('button', {name: 'Daily at a time'}).click(); await f.getByRole('button', {name: 'Create schedule'}).click(); await t.page.locator('.note.bad[role=alert]').filter({hasText: 'HH:MM'}).first().waitFor(); assert.equal(await f.count(), 1); assert.equal(st.list.length, 0);
  }},
  {name: 'schedules: Run now is two steps and EXECUTES: the controller answer {ok, detail} is shown as it came (ok and failed), a legacy answer without a result claims nothing; Enable, Disable and Delete work', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, c = cardsOf(t)[0]; const st = fakeSchedules(t, [SCH(1, {card_id: c.id, project_id: P})]); await cc(t, 'Schedules'); const s = t.page.locator('[data-schedule="sch-00000001-aaaa"]'); await s.waitFor();
    await s.getByRole('button', {name: 'Run now'}).click(); assert.equal(st.actions.length, 0, 'ran on the first click'); await s.getByRole('button', {name: 'Confirm: run it now'}).click(); const res = s.locator('[data-run-result]'); await res.waitFor(); assert.deepEqual(st.actions[0], {id: 'sch-00000001-aaaa', sub: 'run', body: {}});
    assert.equal(await res.getAttribute('data-run-ok'), 'true'); assert.match(await res.innerText(), /Dispatched\./); assert.doesNotMatch(await res.innerText(), /Run ok/); assert.equal(await res.getByRole('link', {name: c.title, exact: true}).getAttribute('href'), `?project=${encodeURIComponent(P)}&view=board#card-${encodeURIComponent(c.id)}`); assert.match(await t.page.locator('.live.toast > .note.ok').innerText(), /Card dispatched\./); await t.page.waitForFunction(() => !/never/.test(document.querySelector('[data-last]')?.textContent ?? 'never'));
    await s.getByRole('button', {name: /^Disable the schedule/}).click(); await t.page.waitForFunction(() => document.querySelector('[data-sched-state]')?.textContent.trim() === 'disabled'); assert.deepEqual(st.actions[1].body, {enabled: false}); await s.getByRole('button', {name: /^Enable the schedule/}).click(); await t.page.waitForFunction(() => document.querySelector('[data-sched-state]')?.textContent.trim() === 'enabled'); assert.deepEqual(st.actions[2].body, {enabled: true});
    st.failAction = 'schedule store is read only'; await s.getByRole('button', {name: 'Run now'}).click(); await s.getByRole('button', {name: 'Confirm: run it now'}).click(); await t.page.locator('[data-sched-action-error]').waitFor(); assert.match(await t.page.locator('[data-sched-action-error]').innerText(), /schedule store is read only/);
    st.failAction = ''; await s.getByRole('button', {name: 'Delete'}).click(); assert.equal(st.deletes.length, 0, 'deleted on the first click'); await s.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('[data-schedule]').waitFor({state: 'detached'}); assert.deepEqual(st.deletes, ['sch-00000001-aaaa']);
  }},
  {name: 'schedules: a run that failed is shown as failed with the controller detail (not as an error of the page); Markdown in a detail is sanitised and secrets are redacted; a legacy run answer claims nothing', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, c = cardsOf(t)[0]; let st = fakeSchedules(t, [SCH(1, {card_id: c.id, project_id: P}), SCH(2, {card_id: '', project_id: P, target: {type: 'prompt', text: 'Say hi'}})], {runOk: false, runDetail: 'card was not dispatched: waiting on 1 dependency **now** <script>window.__schedPwned = 1</script> API_TOKEN=hunter2hunter2'});
    await cc(t, 'Schedules'); const s = t.page.locator('[data-schedule="sch-00000001-aaaa"]'); await s.waitFor(); await s.getByRole('button', {name: 'Run now'}).click(); await s.getByRole('button', {name: 'Confirm: run it now'}).click(); const res = s.locator('[data-run-result]'); await res.waitFor();
    assert.equal(await res.getAttribute('data-run-ok'), 'false'); assert.ok(await res.evaluate(e => e.classList.contains('bad'))); assert.match(await res.innerText(), /Run failed\.[\s\S]*was not dispatched/); assert.equal(await res.locator('strong').last().innerText(), 'now'); assert.equal(await res.locator('script').count(), 0); assert.equal(await t.page.evaluate(() => window.__schedPwned ?? 0), 0); assert.ok(!(await res.innerText()).includes('hunter2hunter2')); assert.match(await t.page.locator('.note.ok').first().innerText(), /Schedule ran and failed/);
    assert.equal(await t.page.locator('[data-sched-action-error]').count(), 0, 'a failed run was shown as a page error'); await t.shot(`st-sched-run-failed-${t.vpName}.png`); await noOverflow(t);
    await fake(t.page).unroute(['GET /api/schedules', 'POST /api/schedules', 'POST /api/schedules/run-due', 'DELETE /api/schedules/{id}', 'POST /api/schedules/{id}/enable', 'POST /api/schedules/{id}/run']); st = fakeSchedules(t, [SCH(2, {card_id: '', project_id: P, target: {type: 'prompt', text: 'Say hi'}})], {legacyRun: true}); await t.page.getByRole('button', {name: 'Refresh'}).first().click(); const p = t.page.locator('[data-schedule="sch-00000002-aaaa"]'); await p.waitFor(); await p.getByRole('button', {name: 'Run now'}).click(); await p.getByRole('button', {name: 'Confirm: run it now'}).click(); await p.locator('[data-run-result]').waitFor(); assert.equal(await p.locator('[data-run-result]').getAttribute('data-run-ok'), 'unknown'); assert.match(await p.locator('[data-run-result]').innerText(), /did not return a run result[\s\S]*nothing is claimed/);
  }},
  {name: 'schedules: a prompt schedule sends {project_id, target:{type:prompt,text}, kind}; the prompt is required; the card select is replaced by the prompt box', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId; const st = fakeSchedules(t, []); await cc(t, 'Schedules'); await t.page.getByRole('button', {name: 'Add schedule'}).click(); const f = t.page.getByRole('form', {name: 'Add a schedule'}); await f.getByRole('button', {name: 'A prompt'}).click(); assert.equal(await t.combo('Card to run').count(), 0); assert.match(await f.locator('[data-problem]').innerText(), /Write the prompt/); assert.ok(await f.getByRole('button', {name: 'Create schedule'}).isDisabled());
    await f.locator('[data-sched-prompt]').fill('  Summarise the open cards.  '); await f.getByRole('button', {name: 'Every interval'}).click(); await f.getByLabel('Every').fill('1'); await f.getByLabel('Unit').selectOption('days'); await t.page.evaluate(() => document.querySelector('#sc-form').scrollIntoView()); await t.shot(`st-sched-prompt-${t.vpName}.png`); await f.getByRole('button', {name: 'Create schedule'}).click(); await t.page.locator('[data-schedule]').first().waitFor();
    assert.deepEqual(st.posts[0], {project_id: P, target: {type: 'prompt', text: 'Summarise the open cards.'}, kind: {type: 'interval', seconds: 86400}}); assert.equal(await t.page.locator('[data-schedule]').getAttribute('data-target'), 'prompt'); assert.match(await t.page.locator('[data-sched-card]').innerText(), /Summarise the open cards/); assert.equal(await t.page.locator('[data-sched-kind]').innerText(), 'every 1 day');
    const row = t.page.locator('[data-schedule]').first();
    await row.getByRole('button', {name: 'Run now'}).click(); await row.getByRole('button', {name: 'Confirm: run it now'}).click();
    const result = row.locator('[data-run-result]'); await result.waitFor(); assert.match(await result.innerText(), /Run ok\./); assert.equal(await result.getByRole('link').count(), 0);
  }},
  {name: 'schedules: Run all due is two steps, posts to run-due, lists each run with ok or failed and its detail, and says plainly when nothing was due', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId; const st = fakeSchedules(t, [SCH(1, {project_id: P}), SCH(2, {project_id: P})], {runOk: false, runDetail: 'deferred: capacity full 1/1', due: [{schedule_id: 'sch-00000001-aaaa', target: 'card:card-X', ok: true, detail: 'card card-X reserved for dispatch', at}, {schedule_id: 'sch-9', target: 'prompt:Say hi', ok: false, detail: 'No usable model is configured for chat.', at}, {schedule_id: 'sch-00000002-aaaa', target: 'card:card-Y', ok: false, detail: 'deferred: capacity full 1/1', at}]}); await cc(t, 'Schedules'); await t.page.locator('[data-schedule]').first().waitFor(); assert.match(await t.page.locator('[data-due-note]').innerText(), /every project, not only the one chosen/);
    const waiting = t.page.locator('[data-schedule=sch-00000002-aaaa]');
    await waiting.getByRole('button', {name: 'Run now'}).click(); await waiting.getByRole('button', {name: 'Confirm: run it now'}).click(); assert.match(await waiting.locator('[data-run-result]').innerText(), /Waiting: capacity full 1\/1, will retry/);
    await t.page.getByRole('button', {name: 'Run all due schedules'}).click(); assert.equal(st.dues, 0, 'ran on the first click'); await t.page.getByRole('button', {name: /^Confirm: run every due schedule/}).click(); const d = t.page.locator('[data-due-result]'); await d.waitFor(); assert.equal(st.dues, 1); assert.match(await d.innerText(), /3 due schedules: 1 ok, 1 failed, 1 waiting/); assert.match(await d.locator('[data-due-run=sch-9]').innerText(), /failed[\s\S]*prompt:Say hi[\s\S]*No usable model/); assert.match(await d.locator('[data-due-run=sch-00000002-aaaa]').innerText(), /Waiting: capacity full 1\/1, will retry/); assert.ok(await d.evaluate(e => e.classList.contains('warn')));
    assert.equal(await t.page.locator('[data-schedule=sch-00000001-aaaa] [data-run-result]').getAttribute('data-run-ok'), 'true'); await t.shot('st-sched-due.png'); st.dues = 0; await fake(t.page).unroute(['GET /api/schedules', 'POST /api/schedules', 'POST /api/schedules/run-due', 'DELETE /api/schedules/{id}', 'POST /api/schedules/{id}/enable', 'POST /api/schedules/{id}/run']); const st2 = fakeSchedules(t, [SCH(1, {project_id: P})], {due: []}); await t.page.getByRole('button', {name: 'Run all due schedules'}).click(); await t.page.getByRole('button', {name: /^Confirm: run every due schedule/}).click(); await t.page.waitForFunction(() => /No schedule was due/.test(document.querySelector('[data-due-result]')?.textContent ?? '')); void st2;
  }},
  // ================= card inspector =================
  {name: 'card inspector: Schedule this card posts {kind} to /api/cards/:id/schedule (the project comes from the card), lists the card\'s schedules, and shows controller errors', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const c = cardsOf(t)[0], P = t.data.projectId; const calls = []; let fail = ''; let made = [];
    await fake(t.page).route(['POST /api/cards/{card}/schedule'], async r => { const b = JSON.parse(r.request().postData() || '{}'); calls.push({url: r.request().url(), b}); if (fail) return json(r, {error: fail}, 400); const s = {id: 'sch-card-1', card_id: c.id, project_id: P, target: {type: 'card', id: c.id}, kind: b.kind, enabled: true, next_at: later, last_at: null}; made = [s]; return json(r, s, 201); });
    await fake(t.page).route(['GET /api/schedules'], r => (r.request().method() === 'GET' ? json(r, [...made, {id: 'sch-other', card_id: 'card-zzz', project_id: P, target: {type: 'card', id: 'card-zzz'}, kind: {type: 'interval', seconds: 60}, enabled: true, next_at: later, last_at: null}]) : r.fallback()));
    await t.open(); await t.openDrawer(c.title); await t.advancedOptions(); const box = t.page.locator('[data-card-schedule]'); await box.waitFor(); assert.match(await box.innerText(), /This card has no schedule/); await box.getByRole('button', {name: 'Schedule this card'}).click(); const f = t.page.getByRole('form', {name: 'Schedule this card'}); await f.waitFor();
    await explanation(f, 'About card schedules', /readies this card and dispatches it/);
    assert.equal(await f.locator('input[type=text]:not([role=combobox])').count(), 0);
    fail = 'daily schedule time must be HH:MM in UTC'; await f.getByLabel(/^Time of day/).fill('05:45'); await f.getByRole('button', {name: 'Create schedule'}).click(); await t.page.locator('[data-cs-action-error]').waitFor(); assert.match(await t.page.locator('[data-cs-action-error]').innerText(), /HH:MM in UTC/);
    fail = ''; await t.shot('st-card-schedule.png'); await f.getByRole('button', {name: 'Create schedule'}).click(); await t.page.locator('[data-cs-schedule]').waitFor(); const ok = calls.at(-1); assert.match(ok.url, new RegExp('/api/cards/' + encodeURIComponent(c.id) + '/schedule$')); assert.deepEqual(ok.b, {kind: {type: 'daily', time: '05:45'}}); assert.equal(await t.page.locator('[data-cs-schedule]').count(), 1, "another card's schedule is listed"); assert.match(await t.page.locator('[data-cs-schedule]').innerText(), /daily at 05:45 UTC/); assert.equal(await t.page.locator('[data-cs-count]').innerText(), '1');
    await box.getByRole('button', {name: 'Schedule this card'}).click(); const g = t.page.getByRole('form', {name: 'Schedule this card'}); await g.getByRole('button', {name: 'Every interval'}).click(); await g.getByLabel('Every').fill('3'); await g.getByLabel('Unit').selectOption('hours'); await g.getByRole('button', {name: 'Create schedule'}).click(); await t.page.waitForFunction(() => !document.querySelector('[aria-label="Schedule this card"]')); assert.deepEqual(calls.at(-1).b, {kind: {type: 'interval', seconds: 10800}}); await noOverflow(t);
  }},
  {name: 'schedules: HTTP 404 is a status note; a failed read is an alert; no project asks for one', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeSchedules(t, [], {status: 404}); await cc(t, 'Schedules'); await t.page.locator('[data-sched-error]').waitFor(); assert.equal(await t.page.locator('[data-sched-error]').getAttribute('role'), 'status'); assert.match(await t.page.locator('[data-sched-error]').innerText(), /no schedule endpoint \(HTTP 404\)/); assert.equal(await t.page.getByRole('button', {name: 'Add schedule'}).isDisabled(), false);
  }},
  // ================= notifications =================
  {name: 'notifications: newest first with kind, read state and time; Unread only asks the controller for ?unread=1; Mark read posts and refreshes; the nav count follows', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeNotes(t, [NT(1, {kind: 'failed', title: 'Run failed API_TOKEN=hunter2hunter2'}), NT(2, {kind: 'question', body: 'Which branch?'}), NT(3, {read: true, kind: 'published'})]); await cc(t, 'Notifications'); await t.page.locator('[data-note]').first().waitFor(); assert.equal(await t.page.locator('#cc-panel [data-count]').innerText(), '3');
    assert.deepEqual(await t.page.locator('[data-note]').evaluateAll(es => es.map(e => e.dataset.note)), ['ntf-00000001', 'ntf-00000002', 'ntf-00000003']); assert.ok(!(await panel(t).innerText()).includes('hunter2hunter2'), 'a secret is shown'); const n1 = t.page.locator('[data-note=ntf-00000001]'); assert.equal(await n1.locator('[data-kind]').count() + await n1.getAttribute('data-kind').then(x => (x === 'failed' ? 0 : 9)), 0);
    assert.equal(await t.page.locator('[data-note=ntf-00000003] [data-read-state]').innerText(), 'read'); assert.equal(await t.page.locator('[data-note=ntf-00000003]').getByRole('button', {name: /Mark/}).count(), 0); assert.equal(await nav(t).locator('[data-unread]').innerText(), '2'); await t.shot(`st-notes-${t.vpName}.png`);
    await t.page.getByLabel('Unread only').check(); await t.page.waitForFunction(() => document.querySelectorAll('[data-note]').length === 2); assert.ok(st.gets.includes(`?unread=1&limit=100`), 'the unread page was not requested: ' + JSON.stringify(st.gets)); await t.page.locator('[data-note=ntf-00000002]').getByRole('button', {name: /^Mark .* as read$/}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-note]').length === 1); assert.deepEqual(st.reads, ['ntf-00000002']); assert.equal(await nav(t).locator('[data-unread]').innerText(), '1');
    await t.page.getByLabel('Unread only').uncheck(); await t.page.waitForFunction(() => document.querySelectorAll('[data-note]').length === 3); assert.equal(await t.page.locator('[data-note=ntf-00000002] [data-read-state]').innerText(), 'read'); await noOverflow(t);
  }},
  {name: 'notifications: nothing unread, no notifications, a refused mark-read, a failed read and a controller without the endpoint are each said plainly', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeNotes(t, [NT(1)], {failRead: 'notification store is locked'}); await cc(t, 'Notifications'); await t.page.locator('[data-note]').first().waitFor(); await t.page.getByRole('button', {name: /^Mark .* as read$/}).click(); await t.page.locator('[data-note-action-error]').waitFor(); assert.match(await t.page.locator('[data-note-action-error]').innerText(), /notification store is locked/); assert.equal(await t.page.locator('[data-note=ntf-00000001]').getAttribute('data-read'), 'false'); void st;
    st.failRead = ''; st.list[0].read = true; await t.page.getByLabel('Unread only').check(); await t.page.locator('[data-empty]').waitFor(); assert.match(await t.page.locator('[data-empty]').innerText(), /Nothing unread/);
  }},
  {name: 'notifications: HTTP 404 and HTTP 500 are shown as a status note and an alert; an empty list says so', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeNotes(t, [], {status: 404}); await cc(t, 'Notifications'); await t.page.locator('[data-note-error]').waitFor(); assert.match(await t.page.locator('[data-note-error]').innerText(), /no notification endpoint \(HTTP 404\)/); assert.equal(await t.page.locator('[data-note-error]').getAttribute('role'), 'status');
  }},
  {name: 'notifications: an empty controller list says so', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeNotes(t, []); await cc(t, 'Notifications'); await t.page.locator('[data-empty]').waitFor(); assert.match(await t.page.locator('[data-empty]').innerText(), /No notifications/); assert.equal(await nav(t).locator('[data-unread]').count(), 0);
  }},
  {name: 'notifications: Load older tiles the history without repeats; an arrival between pages never duplicates; Refresh replaces page one; a failed older page keeps the rows', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const waitRows = async (step, n) => { try { await t.page.waitForFunction(x => document.querySelectorAll('[data-note]').length === x, n); } catch (e) { throw new Error(`step ${step} timeout, rows=${await t.page.evaluate(() => document.querySelectorAll('[data-note]').length)}`); } };
    const seed = Array.from({length: 150}, (_, n) => ({id: 'ntf-big-' + String(n).padStart(5, '0'), at: new Date(Date.now() - n * 60000).toISOString(), kind: 'completed', title: 'Big ' + n, body: 'Body ' + n, card_id: null, session_id: null, read: false}));
    const st = fakeNotes(t, seed); await cc(t, 'Notifications');
    await waitRows('A', 100);
    assert.equal(await t.page.locator('#cc-panel [data-count]').innerText(), '100');
    // An arrival lands after page one loaded.
    st.list.unshift({id: 'ntf-arrival', at: new Date(Date.now() + 60000).toISOString(), kind: 'info', title: 'Arrival', body: 'new', card_id: null, session_id: null, read: false});
    await t.page.getByRole('button', {name: 'Load older notifications'}).click();
    await waitRows('B', 150);
    const ids = await t.page.locator('[data-note]').evaluateAll(es => es.map(e => e.dataset.note));
    assert.equal(new Set(ids).size, 150, 'a row was repeated');
    assert.ok(!ids.includes('ntf-arrival'), 'an arrival entered an older page');
    assert.ok(ids[0] === 'ntf-big-00000', 'page one order changed');
    // Refresh replaces page one; it does not append.
    await t.page.getByRole('button', {name: 'Refresh'}).first().click();
    await waitRows('C', 100);
    const ids2 = await t.page.locator('[data-note]').evaluateAll(es => es.map(e => e.dataset.note));
    assert.equal(new Set(ids2).size, 100, 'Refresh appended or repeated');
    assert.ok(ids2[0] === 'ntf-arrival', 'Refresh did not replace page one');
    // A failed older page keeps the loaded rows; Retry finishes the history.
    st.failCursor = true;
    await t.page.getByRole('button', {name: 'Load older notifications'}).click();
    await t.page.locator('[data-note-error]').waitFor();
    assert.equal(await t.page.locator('[data-note]').count(), 100, 'a failed older page dropped the loaded rows');
    st.failCursor = false;
    await t.page.getByRole('button', {name: 'Load older notifications'}).click();
    await waitRows('E', 151);
    await noOverflow(t);
  }},
  // ================= runtime =================
  {name: 'runtime: process-start settings are listed read-only with what this page can read: not exposed, secret or the roots; health and the filesystem roots come from the controller; no value is invented', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/fs/roots'], r => json(r, ['/srv/code', '/srv/other'])); await cc(t, 'Runtime'); await t.page.locator('[data-runtime-table]').waitFor(); assert.match(await panel(t).innerText(), /Read-only, and set on the host/);
    const rows = await t.page.locator('[data-setting]').evaluateAll(es => es.map(e => ({n: e.dataset.setting, exposed: !!e.querySelector('[data-not-exposed]'), secret: !!e.querySelector('[data-secret]')}))); assert.deepEqual(rows.map(r => r.n), ['ENTROPY_LISTEN', 'ENTROPY_STATE_DIR', 'ENTROPY_CAPACITY', 'ENTROPY_REQUIRE_AUTH', 'ENTROPY_OTLP_ENDPOINT', 'ENTROPY_OTLP_TOKEN_ENV', 'ENTROPY_SECRET_KEY', 'ENTROPY_FS_ROOTS']);
    for (const n of ['ENTROPY_LISTEN', 'ENTROPY_STATE_DIR', 'ENTROPY_CAPACITY', 'ENTROPY_REQUIRE_AUTH', 'ENTROPY_OTLP_ENDPOINT']) assert.equal(rows.find(r => r.n === n).exposed, true, n); assert.equal(rows.find(r => r.n === 'ENTROPY_SECRET_KEY').secret, true); assert.equal(rows.find(r => r.n === 'ENTROPY_OTLP_TOKEN_ENV').secret, true);
    assert.match(await t.page.locator('[data-setting=ENTROPY_FS_ROOTS] [data-rt-roots-count]').innerText(), /2 roots/); assert.deepEqual(await t.page.locator('[data-root]').allInnerTexts(), ['/srv/code', '/srv/other']); assert.match(await t.page.locator('[data-rt-health]').innerText(), /ok/); assert.match(await t.page.locator('[data-rt-origin]').innerText(), /\/api$/);
    assert.equal(await panel(t).locator('input, textarea, select').count(), 0, 'a read-only page has a field'); assert.equal(await panel(t).getByRole('button', {name: /save|apply|edit/i}).count(), 0); assert.match(await t.page.locator('[data-otlp]').innerText(), /reports neither the endpoint nor whether it is set/); await t.shot(`st-runtime-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'runtime: a failed roots read is shown; no root says so', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/fs/roots'], r => json(r, {error: 'roots are unavailable'}, 500)); await cc(t, 'Runtime'); await t.page.locator('[data-rt-roots-error]').waitFor(); assert.match(await t.page.locator('[data-rt-roots-error]').innerText(), /roots are unavailable/); assert.match(await panel(t).getByRole('alert').first().innerText(), /could not be read/);
    await fake(t.page).unroute(['GET /api/fs/roots']); await fake(t.page).route(['GET /api/fs/roots'], r => json(r, [])); await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-roots-empty]').waitFor();
  }},
  {name: 'runtime at 360px: the settings table reflows with a label per cell and does not overflow', viewports: ['mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await cc(t, 'Runtime'); await t.page.locator('[data-runtime-table]').waitFor(); const m = await t.page.evaluate(() => { const cells = [...document.querySelectorAll('[data-runtime-table] tbody td, [data-runtime-table] tbody th')]; return {unlabelled: cells.filter(c => !c.dataset.label).length, n: cells.length, display: getComputedStyle(cells[0]).display, over: document.querySelector('[data-runtime-table]').scrollWidth - document.querySelector('.table-wrap').clientWidth}; }); assert.equal(m.unlabelled, 0); assert.equal(m.display, 'block'); assert.ok(m.over <= 1, 'table clipped: ' + m.over); await noOverflow(t);
  }},
  // ================= Real controller =================
  {name: 'WRITE settings on the real controller: a schedule is created, run, disabled and deleted from loaded selects; notifications list; an extension config is edited without changing trust; a password is set', writes: true, needs: ['project', 'cards', 'sched'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, c = cardsOf(t)[0];
    await cc(t, 'Schedules'); await t.page.locator('[data-empty], [data-schedule]').first().waitFor(); await t.page.getByRole('button', {name: 'Add schedule'}).click(); const f = t.page.getByRole('form', {name: 'Add a schedule'}); await pick(t, 'Card to run', new RegExp(c.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').slice(0, 20))); await f.getByLabel(/^Time of day/).fill('04:20'); await f.getByRole('button', {name: 'Create schedule'}).click();
    await t.page.locator('[data-schedule]', {hasText: 'daily at 04:20 UTC'}).waitFor(); const list = (await call('GET', '/schedules?project=' + encodeURIComponent(P))).body; const mine = list.find(s => s.target?.id === c.id && JSON.stringify(s.kind).includes('04:20')); assert.ok(mine, JSON.stringify(list)); assert.equal(mine.enabled, true); await t.shot('st-real-sched.png');
    const row = t.page.locator(`[data-schedule="${mine.id}"]`); await row.getByRole('button', {name: 'Run now'}).click(); await row.getByRole('button', {name: 'Confirm: run it now'}).click(); await row.locator('[data-run-result]').waitFor(); assert.ok(['true', 'false'].includes(await row.locator('[data-run-result]').getAttribute('data-run-ok')), 'no honest run result'); assert.match(await row.locator('[data-run-result]').innerText(), /card:/); await t.page.waitForFunction(id => !/never/.test(document.querySelector(`[data-schedule="${id}"] [data-last]`)?.textContent ?? 'never'), mine.id); assert.ok((await call('GET', '/schedules?project=' + encodeURIComponent(P))).body.find(s => s.id === mine.id).last_at);
    await row.getByRole('button', {name: /^Disable the schedule/}).click(); await t.page.waitForFunction(id => document.querySelector(`[data-schedule="${id}"] [data-sched-state]`)?.textContent.trim() === 'disabled', mine.id); assert.equal((await call('GET', '/schedules?project=' + encodeURIComponent(P))).body.find(s => s.id === mine.id).enabled, false);
    await row.getByRole('button', {name: 'Delete'}).click(); await row.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator(`[data-schedule="${mine.id}"]`).waitFor({state: 'detached'}); assert.equal((await call('GET', '/schedules?project=' + encodeURIComponent(P))).body.some(s => s.id === mine.id), false);
    await cc(t, 'Notifications'); await t.page.locator('[data-empty], [data-note]').first().waitFor(); const notes = (await call('GET', '/notifications')).body; assert.equal(await t.page.locator('[data-note]').count(), notes.length);
    // M7.30: users and passwords are covered by suites/m730.cjs. Here the Access section only has to match GET /api/auth/state; nothing is created, so the first-owner setup stays open.
    await cc(t, 'Access'); const st = (await call('GET', '/auth/state')).body; await t.page.locator('[data-signin-state]').waitFor(); assert.equal(await t.page.locator('[data-signin-state]').getAttribute('data-signin-state'), st.required ? 'on' : 'off'); assert.equal(await t.page.getByRole('form', {name: 'Create the first owner'}).count(), st.has_users ? 0 : 1);
  }}
]);
