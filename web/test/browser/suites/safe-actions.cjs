// Actions whose effect or outcome the operator must see: Reclaim (scope and affected runs), long operations without an answer, the phone card
// sheet, unsaved Control Center forms, the default card worker route, the check names of a contract, and frames in an app that blocks inline
// scripts. All writes are answered by the shared fake controller, so the read-only pass writes nothing.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'safe-actions');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {pick, noOverflow, fakePerm} = H;

const ago = minutes => new Date(Date.now() - minutes * 60000).toISOString();
const RUN = (id, card, minutes, failures = 0) => ({id, card_id: card, attempt_id: `attempt-${id}`, worker: 'worker', state: 'active', terminal: null, failures, started_at: ago(60), last_heartbeat: ago(minutes)});
const section = (t, name) => t.page.locator('.cc-nav').getByRole('button', {name: new RegExp(`^${name}( \\d+)?$`)});
const current = t => t.page.locator('.cc-nav [aria-current=page]').innerText();
const cc = async (t, name) => { await t.open({view: 'settings'}); await section(t, name).click(); await t.page.waitForTimeout(300); };
const theme = (t, name) => t.page.addInitScript(name => localStorage.setItem('entropy.operator.v2', JSON.stringify({theme: name, themeFollow: false, boardMode: 'list', celebrate: false})), name);
// Record each question and answer it. `mode` is dismiss or accept.
function dialogs(t) { const d = {mode: 'dismiss', seen: []}; t.page.on('dialog', x => { d.seen.push(x.message()); return x[d.mode](); }); return d; }
// A request that the panel stops waiting for: an answer takes 60 s of controller time. A shorter limit of the panel ends the wait at once.
const slowWrites = t => t.page.addInitScript(() => {
  const limits = new WeakMap(), timeout = AbortSignal.timeout.bind(AbortSignal), fetch = window.fetch.bind(window);
  AbortSignal.timeout = ms => { const s = timeout(ms); limits.set(s, ms); return s; };
  window.fetch = (url, opts = {}) => (opts.method === 'POST' && (limits.get(opts.signal) ?? Infinity) < 60000
    ? new Promise((_, no) => setTimeout(() => no(new DOMException('signal timed out', 'TimeoutError')), 100)) : fetch(url, opts));
});
const SCH = (P, over = {}) => ({id: 'sch-long', card_id: '', project_id: P, profile_id: 'general', target: {type: 'prompt', text: 'Summarise the board'}, kind: {type: 'interval', seconds: 3600}, enabled: true, next_at: ago(-60), last_at: null, ...over});

module.exports = suite('safe-actions', [
  {name: 'reclaim shows and sends its scope and the runs that it marks, never a healthy run', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], noWaitRows: true, fn: async t => {
    const [a, b] = t.data.cards; if (!b) throw new Skip('needs two cards');
    const posts = [], runs = [RUN('run-fresh', a.id, 2), RUN('run-silent', b.id, 24, 1), RUN('run-other', 'card-of-another-project', 30)];
    await fake(t.page).route(['GET /api/runs'], r => json(r, runs));
    await fake(t.page).route(['POST /api/runs/reclaim'], r => { posts.push(r.request().postDataJSON()); return json(r, posts.at(-1).project_id ? {reclaimed: [], blocked: [b.id], failed_runs: 1} : {reclaimed: ['card-of-another-project'], blocked: [b.id], failed_runs: 2}); });
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click();
    const rc = t.page.locator('section[aria-labelledby=rc-h]'), go = rc.getByRole('button', {name: 'Reclaim', exact: true});
    await rc.locator('[data-reclaim-run]').first().waitFor();
    assert.equal(await rc.getByLabel('Stale after (seconds)').inputValue(), '600');
    assert.deepEqual(await rc.locator('[data-reclaim-run]').evaluateAll(es => es.map(e => e.dataset.reclaimRun)), ['run-silent']);
    assert.match(await rc.locator('[data-reclaim-affected]').innerText(), /1 run matches now[\s\S]*marks each one as failed and stops its guarded commands[\s\S]*will be blocked/);
    assert.doesNotMatch(await rc.innerText(), /every project|outside this list/);
    assert.ok(!(await go.isDisabled()), 'a run of another project keeps Reclaim off');
    await rc.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`reclaim-project-${t.vpName}.png`);
    await rc.getByLabel('Stale after (seconds)').press('Enter'); assert.deepEqual(posts, [], 'Enter in a field sent the request');
    // In the project scope the request names the project, so the controller leaves the runs of other projects alone.
    await go.click(); await rc.getByRole('button', {name: 'Confirm reclaim'}).click(); await rc.locator('[data-reclaimed]').waitFor();
    assert.deepEqual(posts.splice(0), [{timeout_secs: 600, failure_limit: 2, project_id: t.data.projectId}]);
    await t.page.locator('section[aria-labelledby=rn-h] select').selectOption('all');
    assert.equal(await rc.locator('[data-reclaim-run]').count(), 2); assert.match(await rc.innerText(), /not in this project/);
    await rc.scrollIntoViewIfNeeded(); await t.shot(`reclaim-all-${t.vpName}.png`);
    // A run that starts to match after the operator read the list stops the request.
    runs[0].last_heartbeat = ago(11);
    await go.click(); await rc.getByRole('button', {name: 'Confirm reclaim'}).click();
    await t.page.waitForTimeout(400);
    if (await rc.locator('[data-reclaim-note]').count()) assert.deepEqual(posts, []);
    runs[0].last_heartbeat = ago(1); await t.page.waitForTimeout(3500);
    if (!posts.length) { await go.click(); await rc.getByRole('button', {name: 'Confirm reclaim'}).click(); }
    await rc.locator('[data-reclaimed]').filter({hasText: 'Marked 2'}).waitFor();
    assert.deepEqual(posts, [{timeout_secs: 600, failure_limit: 2}]);
    assert.equal(await rc.locator('[data-reclaimed]').innerText(), 'Marked 2 stale runs as failed. 1 card keeps its status until you release it. Blocked 1 card at the failure limit.');
  }},
  {name: 'a model route can be made for the default card worker, and the note gives the real order', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const posts = [], provider = {id: 'prv-safe', name: 'Main', kind: 'hosted', protocol: 'openai', model: 'big-1', models: ['big-1'], endpoint: 'https://api.example.test', enabled: true, auth: {type: 'none'}};
    H.fakeAgents(t, {globals: [], projects: {}});
    await fake(t.page).route(['GET /api/providers'], r => json(r, [provider]));
    await fake(t.page).route(['GET /api/providers/{id}/auth'], r => json(r, {status: 'not_required'}));
    await fake(t.page).route(['GET /api/model-routes', 'POST /api/model-routes'], r => {
      if (r.request().method() === 'GET') return json(r, posts);
      posts.push(r.request().postDataJSON()); return json(r, posts.at(-1));
    });
    await cc(t, 'Agents');
    const panel = t.page.locator('section[aria-labelledby=mr-h]'); await panel.waitFor();
    const about = await panel.locator('[data-routes-note]').textContent();
    assert.match(about, /route of the card, then the route of its agent \(worker when the card names no agent\), then the route of the project/);
    assert.match(about, /Card runs do not read orchestrator/);
    await panel.getByRole('button', {name: 'Add model route'}).click();
    await pick(t, 'Agent this route is for', /Card worker \(default\)/); await pick(t, 'Primary provider', /Main/);
    await t.page.locator('#mr-form').scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`route-worker-form-${t.vpName}.png`);
    await t.page.locator('#mr-form').getByRole('button', {name: 'Save route'}).click();
    const row = t.page.locator('[data-route=worker]'); await row.waitFor();
    assert.equal(posts[0].key, 'worker'); assert.match(await row.locator('[data-applies]').innerText(), /card runs that name no agent/);
    await row.scrollIntoViewIfNeeded(); await t.shot(`route-worker-${t.vpName}.png`);
  }},
  {name: 'a section, view or link asks before it removes an unsaved Control Center form', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const d = dialogs(t);
    await cc(t, 'Profiles'); await t.page.getByRole('button', {name: 'Create profile'}).click();
    const name = t.page.getByLabel('Profile name'); await name.fill('release-builder');
    await section(t, 'Schedules').click(); await t.page.waitForTimeout(200);
    assert.equal(d.seen.length, 1, 'a section change did not ask'); assert.match(d.seen[0], /profile/);
    assert.equal(await current(t), 'Profiles'); assert.equal(await name.inputValue(), 'release-builder');
    // The command palette opens a section without the section list.
    await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor(); await t.page.keyboard.type('Schedules'); await t.page.waitForTimeout(200); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(300);
    assert.equal(d.seen.length, 2, 'the palette did not ask'); assert.equal(await current(t), 'Profiles'); assert.equal(await name.inputValue(), 'release-builder');
    await t.go('activity'); assert.equal(d.seen.length, 3, 'a view change did not ask'); assert.match(t.page.url(), /view=settings/); assert.equal(await name.inputValue(), 'release-builder');
    if (t.vp.width <= 760 && await t.page.locator('.rail.open').count()) { await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(260); }
    d.mode = 'accept'; await section(t, 'Schedules').click(); await t.page.locator('#sc-h').waitFor();
    assert.equal(await current(t), 'Schedules');
    // A clean form does not ask.
    const asked = d.seen.length; await section(t, 'Profiles').click(); await t.page.locator('#profiles-heading').waitFor();
    await t.page.getByRole('button', {name: 'Create profile'}).click(); assert.equal(await t.page.getByLabel('Profile name').inputValue(), '');
    await section(t, 'Schedules').click(); await t.page.locator('#sc-h').waitFor(); assert.equal(d.seen.length, asked, `a clean form asked: ${d.seen.at(-1)}`);
  }},
  {name: 'each Control Center editor asks before its section is removed; unchanged sections do not', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const d = dialogs(t); fakePerm(t, {sets: {reviewer: {default: 'deny', rules: []}, worker: {default: 'deny', rules: []}}});
    await t.open({view: 'settings'});
    const cases = {
      Schedules: async () => { await t.page.getByRole('button', {name: 'Add schedule'}).click(); await t.page.getByRole('button', {name: 'A prompt', exact: true}).click(); await t.page.locator('[data-sched-prompt]').fill('Draft'); },
      Environments: async () => { await t.page.getByRole('button', {name: 'Create environment'}).click(); await t.page.getByLabel('Environment name').fill('Draft'); },
      Agents: async () => { await t.page.getByRole('form', {name: 'Orchestrator'}).getByLabel('SOUL.md').fill('Draft'); },
      'Tool permissions': async () => { await pick(t, 'Agent', /reviewer/); await t.page.getByLabel('Default when no rule matches').selectOption('ask'); },
      'Project workflow': async () => { const f = t.page.getByRole('region', {name: 'Repository map'}).getByRole('spinbutton'); await f.fill('1234'); },
      'Spending limits': async () => { await t.page.getByLabel('Project limit (USD)', {exact: true}).fill('12'); }
    };
    const lost = [], noisy = [];
    for (const [name, edit] of Object.entries(cases)) {
      d.mode = 'accept'; await section(t, name).click(); await t.page.waitForTimeout(500);
      let before = d.seen.length; await section(t, 'Health').click(); await t.page.waitForTimeout(150); if (d.seen.length !== before) noisy.push(`${name}: ${d.seen.at(-1)}`);
      await section(t, name).click(); await t.page.waitForTimeout(500); await edit();
      before = d.seen.length; d.mode = 'dismiss'; await section(t, 'Health').click(); await t.page.waitForTimeout(200);
      if (d.seen.length !== before + 1 || await current(t) !== name) lost.push(name);
    }
    assert.deepEqual({lost, noisy}, {lost: [], noisy: []});
  }},
  {name: 'another agent in Tool permissions does not drop edited rules without a question', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const d = dialogs(t); fakePerm(t, {sets: {reviewer: {default: 'deny', rules: []}, worker: {default: 'deny', rules: []}}});
    await cc(t, 'Tool permissions'); await pick(t, 'Agent', /reviewer/);
    const def = t.page.getByLabel('Default when no rule matches'); await def.selectOption('ask');
    await pick(t, 'Agent', /worker/); assert.equal(d.seen.length, 1); assert.equal(await t.combo('Agent').inputValue(), 'reviewer'); assert.equal(await def.inputValue(), 'ask');
    d.mode = 'accept'; await pick(t, 'Agent', /worker/); assert.match(await t.combo('Agent').inputValue(), /worker/); await t.page.waitForFunction(() => document.querySelector('.policy-fields select')?.value === 'deny');
  }},
  {name: 'Run now waits for a long prompt run, says that it is still running, and shows the result', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await slowWrites(t); const P = t.data.projectId; let sent = 0, finish;
    await fake(t.page).route(['GET /api/schedules'], r => json(r, [SCH(P)]));
    await fake(t.page).route(['POST /api/schedules/{id}/run'], async r => { sent++; await new Promise(ok => { finish = ok; }); return json(r, {schedule_id: 'sch-long', target: 'prompt', ok: true, detail: 'Three cards are ready.', at: new Date().toISOString()}); });
    await cc(t, 'Schedules'); const row = t.page.locator('[data-schedule=sch-long]'); await row.waitFor();
    await row.getByRole('button', {name: 'Run now'}).click(); await row.getByRole('button', {name: 'Confirm: run it now'}).click();
    await row.locator('[data-run-active]').waitFor(); assert.match(await row.locator('[data-run-active]').innerText(), /Still running\. The controller continues/);
    assert.ok(await row.getByRole('button', {name: 'Run now'}).isDisabled()); assert.ok(!await t.page.getByRole('button', {name: 'Add schedule'}).isDisabled(), 'a long run blocked the panel');
    await row.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`schedule-running-${t.vpName}.png`);
    // The state survives another section: the store keeps the request.
    await section(t, 'Health').click(); await section(t, 'Schedules').click(); await row.locator('[data-run-active]').waitFor();
    await section(t, 'Schedules').click(); finish(); await row.locator('[data-run-active]').waitFor({state: 'detached'});
    assert.equal(sent, 1); assert.equal(await t.page.locator('.fail-banner').count(), 0);
  }},
  {name: 'Run now without an answer is not a failure: the list is read again and the run is not sent again', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (t.vpName === 'mobile') await theme(t, 'light');
    const P = t.data.projectId; let sent = 0, gets = 0, last = null;
    await fake(t.page).route(['GET /api/schedules'], r => { gets++; return json(r, [SCH(P, {last_at: last})]); });
    await fake(t.page).route(['POST /api/schedules/{id}/run'], r => { sent++; return r.abort('connectionreset'); });
    await cc(t, 'Schedules'); const row = t.page.locator('[data-schedule=sch-long]'); await row.waitFor(); const before = gets;
    await row.getByRole('button', {name: 'Run now'}).click(); await row.getByRole('button', {name: 'Confirm: run it now'}).click();
    const unknown = row.locator('[data-run-unknown]'); await unknown.waitFor();
    assert.match(await unknown.innerText(), /Result not known[\s\S]*can still be active/); assert.ok(gets > before, 'the list was not read again');
    assert.equal(await t.page.locator('[data-sched-action-error]').count(), 0, 'an unknown outcome is shown as an error');
    const banner = t.page.locator('.fail-banner'); assert.match(await banner.innerText(), /^Result not known\./); assert.doesNotMatch(await banner.innerText(), /failed|try again/i);
    await row.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`schedule-unknown-${t.vpName}.png`);
    last = new Date().toISOString(); await t.page.waitForFunction(() => /The run ended/.test(document.querySelector('[data-run-unknown]')?.textContent ?? ''), null, {timeout: 9000});
    assert.equal(sent, 1);
  }},
  {name: 'a restore without an answer is not a failure, and the same restore sends the same request ID', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (t.vpName === 'mobile') await theme(t, 'light');
    const P = t.data.projectId, posts = [], id = 'ws-d44f0c1f-65f5-45e9-9e41-dfd44b9553d8'; let reads = 0;
    await fake(t.page).route(['GET /api/workstations'], r => json(r, {workstations: [{project: P, agent: 'builder', home_bytes: 4e9, overlay_bytes: 1e8, quota_bytes: 5e9, overlay_available: true, terminals: []}]}));
    await fake(t.page).route(['GET /api/workstations/{project}/{agent}/snapshots'], r => { reads++; return json(r, {snapshots: [{id, created_at: ago(600), size_bytes: 4e9, scope: 'home_and_overlay'}]}); });
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/snapshots/restore'], r => {
      posts.push(r.request().postDataJSON());
      return posts.length === 1 ? r.abort('connectionreset') : json(r, {error: posts.length === 2 ? 'The workstation is in use.' : 'This restore request was already recorded. It will not run again.'}, 409);
    });
    await t.open({view: 'workstations'}); await t.page.locator('[data-workstation=builder]').click(); await t.page.getByRole('tab', {name: /^Snapshots/}).click();
    const row = t.page.locator('[data-ws-snapshot-row]'), restore = async () => { await row.getByRole('button', {name: 'Restore snapshot'}).click(); await t.page.getByRole('dialog').getByRole('button', {name: 'Confirm restore'}).click(); };
    await row.waitFor(); const before = reads; await restore();
    const unknown = t.page.locator('[data-ws-unknown]'); await unknown.waitFor();
    assert.match(await unknown.innerText(), /not known[\s\S]*does not run it twice/); assert.equal(await t.page.locator('[data-row-error]').count(), 0, 'an unknown outcome is shown as failed');
    await row.waitFor(); assert.ok(reads > before, 'the snapshots were not read again'); assert.equal(posts.length, 1, 'the restore was sent again');
    await unknown.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`restore-unknown-${t.vpName}.png`);
    await restore(); await t.page.locator('[data-row-error]').waitFor(); await restore(); await t.page.locator('[data-ws-done]').waitFor();
    assert.match(await t.page.locator('[data-ws-done]').innerText(), /did not run it again/);
    assert.equal(new Set(posts.map(p => p.request_id)).size, 1, 'an unconfirmed restore got a new request ID');
  }},
  {name: 'a snapshot can take longer than 12 seconds', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await slowWrites(t); const P = t.data.projectId;
    await fake(t.page).route(['GET /api/workstations'], r => json(r, {workstations: [{project: P, agent: 'builder', home_bytes: 4e9, overlay_bytes: 1e8, quota_bytes: 5e9, overlay_available: true, terminals: []}]}));
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/snapshot'], async r => { await new Promise(ok => setTimeout(ok, 600)); return json(r, {id: 'ws-new'}); });
    await t.open({view: 'workstations'}); await t.page.getByRole('button', {name: 'Take snapshot'}).click();
    await t.page.locator('[data-ws-running]').waitFor(); await t.page.locator('[data-ws-snapshot]').waitFor(); assert.equal(await t.page.locator('[data-ws-running], [data-row-error]').count(), 0);
  }},
  {name: 'on a phone the card sheet shows and announces the result of a card action', viewports: ['mobile', 'phone'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    if (t.vpName === 'phone') await theme(t, 'light');
    const card = t.data.cards.find(c => c.status === 'ready'); if (!card) throw new Skip('needs a ready card');
    let refuse = true;
    await fake(t.page).route(['POST /api/cards/{card}/pause'], r => (refuse ? json(r, {error: 'A worker still writes files for this card. Wait for it to stop.'}, 409) : json(r, {...card, status: 'paused'})));
    await t.open(); await t.openDrawer(card.title);
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'}), pause = drawer.getByRole('button', {name: 'Pause', exact: true});
    await pause.click();
    const alert = drawer.getByRole('alert').filter({hasText: 'A worker still writes files'}); await alert.waitFor();
    const seen = () => t.page.evaluate(() => { const e = document.querySelector('.drawer [data-sheet-outcome] .note'), b = e.getBoundingClientRect(), top = document.elementFromPoint(b.left + b.width / 2, b.top + 8); return b.top >= 0 && b.bottom <= innerHeight && e.contains(top) && !e.closest('[inert]'); });
    assert.ok(await seen(), 'the reason is covered or outside the screen'); await noOverflow(t); await t.shot(`sheet-refused-${t.vpName}.png`);
    await drawer.evaluate(e => e.scrollTo(0, 400)); await t.page.waitForTimeout(150); assert.ok(await seen(), 'the reason scrolls away');
    await alert.getByRole('button', {name: 'Dismiss'}).click(); assert.equal(await alert.count(), 0);
    refuse = false; await drawer.evaluate(e => e.scrollTo(0, 0)); await pause.click();
    const ok = drawer.locator('[data-sheet-outcome] [role=status]').filter({hasText: 'Accepted.'}); await ok.waitFor(); assert.ok(await seen());
    await t.shot(`sheet-accepted-${t.vpName}.png`);
  }},
  {name: 'the contract names the checks that Entropy records and warns about a check that it does not record', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status === 'ready') ?? t.data.cards[0];
    await fake(t.page).route({op: 'GET /api/cards/{card}/events', params: {card: card.id}}, r => json(r, [{seq: 1, card_id: card.id, at: ago(5), kind: 'completion.contract_set', detail: JSON.stringify(['regression', 'unit-tests'])}]));
    await t.open(); await t.openDrawer(card.title); await t.inspect('Workflow');
    const editor = t.page.getByRole('region', {name: 'Contract editor'}); await editor.locator('[data-recorded-checks]').waitFor();
    assert.match(await editor.locator('[data-recorded-checks]').innerText(), /Entropy records regression and base for a verified candidate\. A published pull request adds[\s\S]*Other names stay not_run and block completion/);
    const warn = editor.locator('[data-uncounted-checks]'); assert.match(await warn.innerText(), /does not record unit-tests/); assert.doesNotMatch(await warn.innerText(), /regression/);
    await editor.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`contract-${t.vpName}.png`);
  }},
  {name: 'the contract editor offers regression and base before the card has a check', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status === 'ready') ?? t.data.cards[0];
    await fake(t.page).route({op: 'GET /api/cards/{card}/events', params: {card: card.id}}, r => json(r, []));
    await fake(t.page).route({op: 'GET /api/checks/{card}', params: {card: card.id}}, r => json(r, []));
    await t.open(); await t.openDrawer(card.title); await t.inspect('Workflow');
    const names = t.combo('Required checks'); await names.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(200); await names.click();
    const options = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts();
    assert.deepEqual(options.map(o => o.split('\n')[0].trim()), ['regression', 'base']); assert.ok(options.every(o => /Entropy records it/.test(o)), options.join(' | '));
    await noOverflow(t); await t.shot(`contract-options-${t.vpName}.png`);
  }},
  ...[true, false].map(blocked => ({name: `a rendered page ${blocked ? 'says that it needs a browser where the app blocks inline scripts' : 'has no such note in a browser'}`, viewports: blocked ? ['desktop', 'mobile'] : ['desktop'], needs: ['project', 'cards'], allowErrors: true, allowResourceErrors: true, fn: async t => {
    if (blocked) await t.page.route(u => u.pathname === '/', async r => { const res = await r.fetch(); return r.fulfill({response: res, headers: {...res.headers(), 'content-security-policy': "script-src 'self'"}}); });
    const card = t.data.cards.find(c => c.status === 'blocked'); if (!card) throw new Skip('needs a blocked card');
    const row = {id: 'intr-static', kind: 'render', project_id: t.data.projectId, card_id: card.id, session_id: null, agent: 'worker', payload: {title: 'Layout choice', html: '<h2>Choose a layout</h2><button onclick="entropy.submit(1)">Use this</button>', await: 'now'}, state: 'pending', answer: null, summary: null, created_at: ago(1), answered_at: null};
    await fake(t.page).route(['GET /api/interactions'], r => json(r, [row]));
    await t.open(); await t.openDrawer(card.title);
    const frame = t.page.locator('.drawer [data-render-frame]'), note = t.page.locator('.drawer [data-frame-static]'); await frame.waitFor();
    if (!blocked) { await t.page.waitForTimeout(1800); assert.equal(await note.count(), 0); return; }
    await note.waitFor({timeout: 5000}); assert.match(await note.innerText(), /does not run its controls[\s\S]*To answer, open the panel in a browser: http/);
    await note.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`frame-static-${t.vpName}.png`);
  }}))
]);
