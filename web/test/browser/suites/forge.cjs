// M7.17: the GitLab page (connection, settings, issues, merge requests, links and sync, comments), the GitLab section of the card inspector and the forge
// badges on board cards. The controller's forge endpoints are MOCKED with a small stateful fake (page.route), so the read-only pass writes nothing and no
// test ever reaches GitLab. WRITE tests use the real endpoints of a SCRATCH controller built from f462d68 or later, pointed at a local fake GitLab
// (scratch.sh sets ENTROPY_GITLAB_API to it; the fake is started inside the test).
const http = require('node:http');
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'forge');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {pick} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const VP = ['desktop', 'tablet', 'mobile'];
const at = new Date(Date.now() - 3 * 3600e3).toISOString();
const P = t => t.data.projectId;
const C = t => t.data.cards.find(c => c.status !== 'archived');
const call = async (method, p, body) => { const r = await fetch(BASE + 'api' + p, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const gl = async t => { await t.open({view: 'gitlab'}); await t.page.locator('[data-forge-connection]').waitFor(); await t.page.waitForTimeout(300); };

const EVIL = '## Steps\n\n1. **open** it\n\n<script>window.__forgePwned = 1</script><img src=x onerror="window.__forgePwned = 2">\n\n[bad](javascript:window.__forgePwned=3) API_TOKEN=hunter2hunter2';
const ISSUE = (iid, o = {}) => ({iid, title: `Issue ${iid}`, description: `Body of issue ${iid}`, state: 'opened', labels: [], author: 'ana', assignees: [], web_url: `https://git.example/grp/app/-/issues/${iid}`, created_at: at, updated_at: at, milestone: null, ...o});
const MR = (iid, o = {}) => ({iid, title: `Merge request ${iid}`, description: `Body of MR ${iid}`, state: 'opened', source_branch: `feature/${iid}`, target_branch: 'main', draft: false, merged: false, labels: [], author: 'bo', web_url: `https://git.example/grp/app/-/merge_requests/${iid}`, created_at: at, updated_at: at, merge_status: 'can_be_merged', has_conflicts: false, pipeline_status: 'success', ...o});
const PROJECTS = [{id: 42, name: 'app', path_with_namespace: 'grp/app', name_with_namespace: 'Grp / App', default_branch: 'main'}, {id: 43, name: 'docs', path_with_namespace: 'grp/docs', name_with_namespace: 'Grp / Docs', default_branch: 'main'}];
const BRANCHES = [{name: 'main', default: true, merged: false, protected: true, last_commit: 'abc'}, {name: 'release', default: false, merged: false, protected: true, last_commit: 'def'}];

// A stateful stand-in for the controller's forge routes. `token` decides whether the token works: a string error makes whoami, save and every list fail with it.
function fakeForge(t, {settings = null, token = null, issues = [], mrs = [], links = [], comments = {}, perPage = 20, failImport = '', failLink = '', sync = null, settingsStatus = 200} = {}) {
  fake(t.page).json('GET /api/projects/{project}/forge/source', {github: null, connected: null});
  const st = {settings: {project_id: P(t), gitlab_project: null, token_var: null, account: null, default_branch: null, updated_at: at, ...(settings ?? {})}, token, issues, mrs, links: links.map(l => ({...l})), comments, calls: [], gets: [], failImport, failLink, sync, n: 0};
  const err = r => json(r, {error: st.token}, 400);
  const paged = (list, pg) => { const p = Number(pg || 1), s = (p - 1) * perPage, items = list.slice(s, s + perPage); return {items, next: s + perPage < list.length ? p + 1 : null}; };
  const mkLink = (card_id, kind, gitlab_project, iid) => { const src = (kind === 'issue' ? st.issues : st.mrs).find(x => x.iid === iid); const l = {id: 'flnk-' + (++st.n), card_id, project_id: P(t), kind, gitlab_project, iid, web_url: src?.web_url ?? '', title: src?.title ?? '', state: src?.merged ? 'merged' : src?.state ?? 'opened', created_at: new Date().toISOString(), updated_at: new Date().toISOString()}; st.links.push(l); return l; };
  fake(t.page).route(['POST /api/cards/{card}/forge/import', 'POST /api/cards/{card}/forge/link', 'GET /api/forge/branches', 'GET /api/forge/comments', 'GET /api/forge/issues', 'DELETE /api/forge/links/{id}', 'GET /api/forge/merge_requests', 'GET /api/forge/projects', 'GET /api/forge/whoami', 'GET /api/projects/{project}/forge', 'PUT /api/projects/{project}/forge', 'GET /api/projects/{project}/forge/links', 'POST /api/projects/{project}/forge/sync'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), p = u.pathname.replace('/api', ''), q = u.searchParams, body = req.postData() ? JSON.parse(req.postData()) : null;
    if (m === 'GET') st.gets.push(p + u.search); else st.calls.push({m, path: p, body});
    let x;
    if ((x = /^\/projects\/[^/]+\/forge$/.exec(p))) {
      if (settingsStatus !== 200) return json(r, {error: 'not found'}, settingsStatus);
      if (m === 'GET') return json(r, st.settings);
      Object.assign(st.settings, {gitlab_project: body.gitlab_project, token_var: body.token_var, default_branch: body.default_branch, updated_at: new Date().toISOString()});
      if (body.token_var && typeof st.token === 'string') return err(r);
      if (body.token_var && st.token) st.settings.account = st.token.username; return json(r, st.settings);
    }
    if (p.endsWith('/forge/links') && p.startsWith('/projects/')) return json(r, st.links);
    if (p.endsWith('/forge/sync')) { if (typeof st.token === 'string') return err(r); const rows = typeof st.sync === 'function' ? st.sync(st) : st.links.map(l => ({id: l.id, card_id: l.card_id, kind: l.kind, iid: l.iid, web_url: l.web_url, title: l.title, state: l.state})); return json(r, rows); }
    if (p === '/forge/whoami') return typeof st.token === 'string' ? err(r) : st.token ? json(r, st.token) : json(r, {error: 'no token: set GITLAB_TOKEN on the controller host'}, 400);
    if (p.startsWith('/forge/links/') && m === 'DELETE') { const id = p.split('/').pop(); st.links = st.links.filter(l => l.id !== id); return json(r, {id, deleted: true}); }
    if (typeof st.token === 'string' || !st.token) return json(r, {error: typeof st.token === 'string' ? st.token : 'no token: set GITLAB_TOKEN on the controller host'}, 400);
    if (p === '/forge/projects') { const s = (q.get('search') || '').toLowerCase(); return json(r, paged(PROJECTS.filter(x => !s || x.path_with_namespace.includes(s)), q.get('page'))); }
    if (p === '/forge/branches') return json(r, {items: BRANCHES, next: null});
    if (p === '/forge/issues') { const s = q.get('state') || 'all', lab = q.get('labels'); return json(r, paged(st.issues.filter(i => (s === 'all' || i.state === s) && (!lab || i.labels.includes(lab))), q.get('page'))); }
    if (p === '/forge/merge_requests') { const s = q.get('state') || 'all'; return json(r, paged(st.mrs.filter(i => s === 'all' || (s === 'merged' ? i.merged : i.state === s && !i.merged)), q.get('page'))); }
    if (p === '/forge/comments') { const list = st.comments[`${q.get('kind')}:${q.get('iid')}`]; if (typeof list === 'string') return json(r, {error: list}, 400); return json(r, paged(list ?? [], q.get('page'))); }
    if ((x = /^\/cards\/([^/]+)\/forge\/link$/.exec(p))) { if (st.failLink) return json(r, {error: st.failLink}, 400); return json(r, mkLink(x[1], body.kind, body.gitlab_project, body.iid), 201); }
    if ((x = /^\/cards\/([^/]+)\/forge\/import$/.exec(p))) {
      if (st.failImport) return json(r, {error: st.failImport}, 400); const src = (body.kind === 'issue' ? st.issues : st.mrs).find(i => i.iid === body.iid);
      const card = {id: 'card-imp-' + (++st.n) + '-0000-4000-8000-000000000000', project_id: body.project_id, title: src.title, body: `Imported from GitLab ${body.kind} !${src.iid} by ${src.author}, state ${src.state}.\nSource: ${src.web_url}\n\n---\n${src.description}`, priority: src.labels.includes('critical') ? 1 : src.labels.includes('high') ? 3 : 5, status: 'triage', dependencies: [], created_at: new Date().toISOString()};
      st.importedCard = card; return json(r, {card, link: mkLink(card.id, body.kind, body.gitlab_project, body.iid)}, 201);
    }
    if ((x = /^\/cards\/([^/]+)\/forge$/.exec(p))) return json(r, st.links.filter(l => l.card_id === x[1]));
    return r.continue();
  }, {url: /\/api\/(projects\/[^/]+\/forge(\/links|\/sync)?|forge\/.*|cards\/[^/]+\/forge(\/link|\/import)?)(\?.*)?$/});
  return st;
}
const OK_TOKEN = {username: 'ana', name: 'Ana Admin'};
const cred = '/api/projects/{project}/forge/gitlab/credential';
const credOps = [`GET ${cred}`, `PUT ${cred}`, `POST ${cred}/remove`];
async function panelAuth(t, role, required = true) {
  await fake(t.page).json('GET /api/projects/{project}/forge/gitlab/legacy-token',
    {present: false, state: null, stale: false, identity: null, created_at: null, updated_at: null});
  const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles[role].hints;
  await fake(t.page).json('GET /api/auth/state', {required, has_users: true, env_forced: false, principal: {id: role, name: role, role}, route_hints: hints});
}
const CONFIGURED = {gitlab_project: '42', token_var: 'GITLAB_TOKEN', account: 'ana', default_branch: 'main'};
const issues = n => Array.from({length: n}, (_, i) => ISSUE(n - i, {labels: i % 3 === 0 ? ['bug'] : i % 3 === 1 ? ['high', 'needs review'] : [], state: i % 4 === 3 ? 'closed' : 'opened', updated_at: new Date(Date.now() - i * 3600e3).toISOString()}));

module.exports = suite('forge', [
  {name: '5.11 retry GitLab settings without testing and open a linked issue without importing', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const card = C(t);
    const st = fakeForge(t, {settings: CONFIGURED, token: {username: 'ana'}, issues: [ISSUE(7)], links: [{
      id: 'link-7', card_id: card.id, project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 7,
      web_url: ISSUE(7).web_url, title: 'Issue 7', state: 'opened', created_at: at, updated_at: at,
    }]});
    let reads = 0;
    await fake(t.page).route(['GET /api/projects/{project}/forge'], r => ++reads === 1 ? json(r, {error: 'Unavailable'}, 503) : json(r, st.settings));
    await panelAuth(t, 'admin');
    await fake(t.page).route(credOps, r => json(r, {origin: 'https://gitlab.example', stored: r.request().method() === 'PUT'}));
    await gl(t);
    await t.page.getByRole('button', {name: 'Retry settings'}).press('Enter');
    await t.page.getByRole('button', {name: 'Edit settings'}).press('Enter');
    const draft = t.page.locator('[data-token-input]');
    await draft.fill('MY_TOKEN_VARIABLE');
    const credentials = t.page.getByRole('region', {name: 'Personal access token'});
    await credentials.getByRole('button', {name: 'Add token'}).press('Enter');
    await credentials.getByLabel('New access token').fill('fixture-only');
    await credentials.getByRole('button', {name: 'Save token'}).press('Enter');
    await credentials.getByText('Token stored.', {exact: true}).waitFor();
    assert.equal(await draft.inputValue(), 'MY_TOKEN_VARIABLE');
    await t.page.locator('[data-refresh-items]').press('Enter');
    const row = t.page.locator('[data-item="7"]');
    await row.getByRole('button', {name: /Create another card/}).press('Enter');
    await row.getByRole('button', {name: 'Confirm second import'}).waitFor();
    await row.getByRole('button', {name: 'Cancel import'}).press('Enter');
    assert.equal(await draft.inputValue(), 'MY_TOKEN_VARIABLE');
    assert(!st.gets.some(path => path.includes('whoami')));
    await row.getByRole('button', {name: `Open linked card: ${card.title}`}).press('Enter');
    await t.page.getByRole('tab', {name: /^Links/}).waitFor();
    assert.deepEqual(st.calls, []);
  }},
  // ================= navigation and the empty state =================
  {name: 'gitlab: Forge is a main view after Git; older controllers show GitLab setup', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeForge(t); await fake(t.page).json('GET /api/projects/{project}/forge/source', {error: 'not found'}, 404);
    await gl(t); const tabs = await t.page.locator('nav[aria-label=Views] [data-view]').evaluateAll(es => es.map(e => e.textContent.trim())); assert.equal(tabs[tabs.indexOf('Git') + 1], 'Forge'); assert.match(t.page.url(), /view=gitlab|project=/);
    const panel = t.page.locator('[data-forge-connection]'); assert.match(await panel.innerText(), /GITLAB_TOKEN[\s\S]*glab auth login[\s\S]*Test connection/);
    assert.match(await panel.innerText(), /signed-in Admin or Owner/); assert.equal(await panel.locator('input').count(), 0);
    assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'not tested'); assert.match(await t.page.locator('[data-lists-wait]').innerText(), /Test connection/); assert.ok(await t.page.locator('[data-choose-project]').isVisible());
    await t.shot(`gl-empty-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'gitlab: Test connection shows the controller reason (redacted, without the request path), then shows the verified account', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {token: 'GitLab refused the token glpat-abcdefghijklmnop'}); await gl(t); await t.page.locator('[data-test-connection]').click(); const e = t.page.locator('[data-whoami-error]'); await e.waitFor(); assert.match(await e.innerText(), /Test failed\./);
    assert.equal(await e.locator('[data-whoami-reason]').innerText(), 'GitLab refused the token [redacted]'); assert.ok(!(await e.innerText()).includes('glpat-')); assert.ok(!(await e.innerText()).includes('/forge/whoami')); assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'test failed'); assert.ok(st.gets.some(g => g === `/forge/whoami?project=${P(t)}`), st.gets.join());
    await t.shot(`gl-whoami-error-${t.vpName}.png`); st.token = OK_TOKEN; await t.page.locator('[data-test-connection]').click(); await t.page.locator('[data-whoami-ok]').waitFor(); assert.equal(await t.page.locator('[data-account]').innerText(), 'ana'); assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'connected as ana');
  }},

  // ================= settings =================
  {name: 'gitlab credential: add, verify, replace and remove a project token without sending it elsewhere', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const st = fakeForge(t);
    // A valid session grants access even when the controller does not require everyone to sign in.
    await panelAuth(t, t.vpName === 'desktop' ? 'admin' : 'owner', t.vpName === 'mobile');
    const origin = 'https://gitlab.example:9443', sample = 'fixture-' + require('node:crypto').randomUUID();
    let stored = false, saves = 0, removes = 0, leaks = 0;
    t.page.on('request', req => { if ((req.url() + (req.postData() ?? '')).includes(sample) && !(req.method() === 'PUT' && req.url().endsWith(`/api/projects/${P(t)}/forge/gitlab/credential`))) leaks++; });
    await fake(t.page).route(credOps, r => {
      const req = r.request();
      if (req.method() === 'PUT') {
        assert.deepEqual(req.postDataJSON(), {origin, token: sample + saves}); saves++; stored = true; st.token = OK_TOKEN;
      } else if (req.method() === 'POST') { assert.deepEqual(req.postDataJSON(), {origin}); removes++; stored = false; }
      return json(r, {origin, stored});
    });
    await gl(t); const box = t.page.getByRole('region', {name: 'Personal access token'}), field = box.getByLabel('New access token');
    await box.getByRole('button', {name: 'Add token'}).click({timeout: 2500}); assert.equal(await field.getAttribute('type'), 'password'); assert.equal(await field.inputValue(), '');
    assert.equal(await field.getAttribute('autocomplete'), 'off'); await field.fill(sample + saves); await field.press('Tab'); await t.shot(`gl-token-entry-${t.vpName}.png`); await t.page.keyboard.press('Enter');
    await box.getByText('Token stored.', {exact: true}).waitFor(); assert.equal(saves, 1); assert.equal(await field.count(), 0); assert.ok(!st.gets.some(g => g.startsWith('/forge/')));
    await t.page.getByRole('button', {name: 'Test connection'}).click(); await t.page.locator('[data-whoami-ok]').waitFor(); await pick(t, 'GitLab project', /grp\/app/); await pick(t, 'Default branch', /^main/);
    await noOverflow(t); await t.shot(`gl-project-token-${t.vpName}.png`);
    await box.getByRole('button', {name: 'Replace token'}).click(); assert.equal(await field.inputValue(), ''); await field.fill(sample + saves);
    await box.getByRole('button', {name: 'Save replacement'}).click(); await box.getByText('Token stored.', {exact: true}).waitFor(); assert.equal(saves, 2);
    assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'not tested'); assert.equal(await t.combo('GitLab project').count(), 0);
    await box.getByRole('button', {name: 'Remove token'}).click(); assert.equal(removes, 0);
    await box.getByRole('button', {name: 'Confirm removal'}).click(); await box.getByText('No token stored.', {exact: true}).waitFor();
    assert.equal(removes, 1); assert.equal(st.gets.filter(g => g.startsWith('/forge/whoami')).length, 1); assert.equal(leaks, 0);
    assert.ok(!await t.page.evaluate(v => [location.href, document.body.innerText, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some(s => s.includes(v)), sample));
  }},
  {name: 'gitlab credential: with sign-in off the token section says token management needs sign-in and opens Access (CD-6)', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    fakeForge(t, {token: OK_TOKEN}); await fake(t.page).json('GET /api/auth/state', {required: false, has_users: false, env_forced: false, principal: null, route_hints: null});
    await gl(t); const box = t.page.getByRole('region', {name: 'Personal access token'}); const note = box.locator('[data-forge-auth-off]'); await note.waitFor();
    assert.match(await note.innerText(), /Sign-in is off[\s\S]*not available/); assert.equal(await box.locator('input').count(), 0); await t.shot(`gl-auth-off-${t.vpName}.png`); await noOverflow(t);
    await box.locator('[data-open-access]').click(); await t.page.waitForTimeout(300); assert.match(t.page.url(), /settings|cc=auth/); assert.ok(await t.page.getByRole('heading', {name: /Access|Sign-in/}).first().isVisible());
  }},
  {name: 'gitlab credential: a signed-in Operator can test host sign-in but cannot read or change the project token', needs: ['project'], noWaitRows: true, fn: async t => {
    fakeForge(t, {token: OK_TOKEN}); await panelAuth(t, 'operator'); let reads = 0;
    await fake(t.page).route(credOps, r => { reads++; return json(r, {origin: 'https://gitlab.example', stored: false}); });
    await gl(t); const box = t.page.getByRole('region', {name: 'Personal access token'});
    await box.getByText(/signed-in Admin or Owner/).waitFor(); assert.equal(await box.locator('button, input').count(), 0);
    await t.page.getByRole('button', {name: 'Test connection'}).click(); await t.page.locator('[data-whoami-ok]').waitFor(); assert.equal(reads, 0);
  }},
  {name: 'gitlab credential: an older endpoint or an unconfirmed save has no editor until the status is refreshed', needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    fakeForge(t); await panelAuth(t, 'owner');
    const origin = 'https://gitlab.example', sample = 'fixture-' + require('node:crypto').randomUUID();
    let available = false, writes = 0;
    await fake(t.page).route(credOps, r => {
      if (r.request().method() === 'GET') return available ? json(r, {origin, stored: false}) : json(r, {error: 'not found'}, 404);
      writes++; return json(r, {error: sample}, 400);
    });
    await gl(t); const box = t.page.getByRole('region', {name: 'Personal access token'});
    await box.getByText(/unavailable on this controller/).waitFor(); assert.equal(await box.locator('input').count(), 0);
    available = true; await box.getByRole('button', {name: 'Refresh token status'}).click(); await box.getByRole('button', {name: 'Add token'}).click();
    await box.getByLabel('New access token').fill(sample); await box.getByRole('button', {name: 'Save token'}).click();
    await box.getByText(/could not confirm the change/).waitFor(); assert.ok(!(await t.page.locator('body').innerText()).includes(sample));
    await box.getByRole('button', {name: 'Refresh token status'}).click(); await box.getByRole('button', {name: 'Add token'}).click(); assert.equal(await box.getByLabel('New access token').inputValue(), ''); assert.equal(writes, 1);
  }},
  {name: 'gitlab credential: a late save on the old project cannot change the new project or expire its session', needs: ['project', 'multiproject'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {token: OK_TOKEN}); await panelAuth(t, 'admin');
    const first = P(t), next = t.data.projects.find(p => p.id !== first).id;
    const gates = Promise.withResolvers();
    await fake(t.page).route(credOps, async r => {
      if (r.request().method() === 'GET') return json(r, {origin: `https://${r.params.project}.example`, stored: false});
      assert.equal(r.params.project, first); await gates.promise; return json(r, {error: 'old session expired'}, 401);
    });
    await gl(t); const box = t.page.getByRole('region', {name: 'Personal access token'}), add = box.getByRole('button', {name: 'Add token'});
    await add.click(); const field = box.getByLabel('New access token'), old = await field.elementHandle();
    await field.fill('scratch-only-value'); const pending = t.page.waitForRequest(q => q.method() === 'PUT' && q.url().endsWith('/gitlab/credential'));
    await box.getByRole('button', {name: 'Save token'}).click(); await pending;
    await t.rail().locator(`[data-project="${next}"]`).click(); await add.waitFor();
    assert.ok(await old.evaluate(el => !el.isConnected && !el.value)); assert.ok(await box.getByText(`https://${next}.example`, {exact: true}).isVisible());
    const test = t.page.getByRole('button', {name: 'Test connection'}); assert.ok(await test.isEnabled());
    const settled = t.page.waitForResponse(r => r.request().method() === 'PUT' && r.url().endsWith('/gitlab/credential'));
    gates.resolve(); await settled; await test.click(); await t.page.locator('[data-whoami-ok]').waitFor();
    assert.ok(st.gets.includes(`/forge/whoami?project=${next}`)); assert.ok(await add.isVisible()); assert.equal(await box.getByRole('alert').count(), 0);
  }},
  {name: 'gitlab settings: an existing legacy reference accepts only a variable name', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: {token_var: 'OLD_TOKEN'}}); await gl(t); await t.page.getByRole('button', {name:'Edit settings'}).click(); const f = t.page.getByRole('form', {name: 'GitLab settings'}), inp = f.locator('[data-token-input]'), go = f.locator('[data-save-settings]');
    await inp.fill('glpat-abcdefghijklmnop1234'); assert.match(await f.locator('[data-problem]').innerText(), /looks like a secret value/); assert.ok(await go.isDisabled()); await inp.fill('GITLAB TOKEN'); assert.match(await f.locator('[data-problem]').innerText(), /letters, digits and underscores/);
    await inp.fill('GITLAB_TOKEN'); assert.equal(await f.locator('[data-problem]').count(), 0); assert.ok(!(await go.isDisabled())); assert.equal(st.calls.length, 0);
  }},
  {name: 'gitlab settings: host sign-in needs no token variable; Test connection loads project and branch choices', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {token: OK_TOKEN}); await gl(t); assert.ok(!st.gets.some(g => g.startsWith('/forge/'))); await t.page.getByRole('button', {name: 'Test connection'}).click();
    const g = t.page.getByRole('form', {name: 'GitLab settings'}); await pick(t, 'GitLab project', /^grp\/app/); await pick(t, 'Default branch', /^main/); await g.locator('[data-save-settings]').click(); await t.page.locator('[data-saved]').waitFor();
    assert.deepEqual(st.calls.at(-1).body, {gitlab_project: '42', token_var: null, default_branch: 'main'}); assert.match(await t.page.locator('[data-gitlab-project]').innerText(), /grp\/app/); assert.ok(st.gets.some(g => /\/forge\/branches\?project=.*&gitlab_project=42/.test(g)), st.gets.join());
    await t.shot(`gl-settings-saved-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'gitlab settings: a refused legacy reference does not expose its error body or claim the cached account', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: {token_var: 'OLD_TOKEN', account: 'old-user'}, token: 'the token was refused (401); check its scope'}); await gl(t); assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'not tested');
    await t.page.getByRole('button', {name: 'Edit settings'}).click(); const f = t.page.getByRole('form', {name: 'GitLab settings'}); await f.locator('[data-token-input]').fill('NEW_GITLAB_TOKEN'); await f.locator('[data-save-settings]').click(); await t.page.locator('[data-save-error]').waitFor();
    assert.match(await t.page.locator('[data-save-error]').innerText(), /did not confirm the settings/); assert.equal(await t.page.locator('[data-conn-state]').innerText(), 'not tested'); assert.equal(st.settings.token_var, 'NEW_GITLAB_TOKEN'); await t.shot(`gl-settings-refused-${t.vpName}.png`);
  }},
  {name: 'gitlab settings: HTTP 404 from an older controller is a status note; a failed read is an alert and the lists do not load', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeForge(t, {settingsStatus: 404}); await gl(t); const e = t.page.locator('[data-settings-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'status'); assert.match(await e.innerText(), /no GitLab endpoint \(HTTP 404\)/);
  }},

  // ================= issues =================
  {name: 'gitlab issues: rows show ref, title, author, labels, state and time; the state filter and the label filter go to the controller raw; Load the next page appends with next', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, issues: issues(28)}); await gl(t); const rows = t.page.locator('[data-forge-items=issue] [data-item]'); await rows.first().waitFor();
    assert.ok(st.gets.some(g => g === `/forge/issues?project=${P(t)}&gitlab_project=42&state=opened`), st.gets.join()); assert.equal(await rows.count(), 20); const first = rows.first(); assert.match(await first.innerText(), /#28[\s\S]*Issue 28[\s\S]*opened[\s\S]*by ana[\s\S]*updated/); assert.match(await t.page.locator('[data-page-info]').innerText(), /20 shown, more on GitLab/);
    await t.page.locator('[data-next-page]').click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-forge-items=issue] [data-item]').length === 21); assert.ok(st.gets.at(-1).endsWith('&page=2'), st.gets.at(-1)); assert.match(await t.page.locator('[data-page-info]').innerText(), /all loaded/);
    await t.page.getByRole('group', {name: 'State'}).getByRole('button', {name: 'closed'}).click(); await t.page.waitForFunction(() => [...document.querySelectorAll('[data-forge-items=issue] [data-item]')].every(e => e.dataset.state === 'closed')); assert.ok(st.gets.at(-1).includes('state=closed'));
    await t.page.getByRole('group', {name: 'State'}).getByRole('button', {name: 'all'}).click(); await t.page.waitForTimeout(300); await pick(t, 'Label', /^bug$/); await t.page.waitForTimeout(400); assert.ok(st.gets.at(-1).includes('&labels=bug'), st.gets.at(-1));
    for (const e of await rows.all()) assert.match(await e.locator('[data-labels]').innerText(), /bug/); assert.match(await t.page.locator('[data-unsafe-labels]').innerText(), /needs review/);
    await t.shot(`gl-issues-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'gitlab issues: a GitLab error from the controller is an alert; an empty answer says what filter found nothing', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, issues: []}); await gl(t); await t.page.locator('[data-no-items]').waitFor(); assert.match(await t.page.locator('[data-no-items]').innerText(), /No opened issues/);
    st.token = 'GitLab returned HTTP 403: forbidden'; await t.page.locator('[data-refresh-items]').click(); await t.page.locator('[data-items-error]').waitFor(); assert.match(await t.page.locator('[data-items-error]').innerText(), /HTTP 403: forbidden/);
  }},
  {name: 'gitlab detail: opening an item shows its description and comments as sanitised Markdown with author and time; hostile remote text never runs; a comment error is shown', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, issues: [ISSUE(7, {description: EVIL, labels: ['bug'], assignees: ['bo'], milestone: 'v1'}), ISSUE(8)], comments: {'issue:7': [{id: 1, author: 'bo', body: '**First** reply', created_at: at}, {id: 2, author: 'cy', body: EVIL, created_at: at}], 'issue:8': 'GitLab returned HTTP 500: boom'}});
    await gl(t); await t.page.locator('[data-item="7"] .fr-open').click(); const d = t.page.locator('[data-forge-detail="7"]'); await d.locator('[data-comment]').first().waitFor();
    assert.ok(st.gets.some(g => g === `/forge/comments?project=${P(t)}&gitlab_project=42&kind=issue&iid=7`), st.gets.join()); assert.match(await d.locator('[data-untrusted]').innerText(), /untrusted text/); assert.equal(await d.locator('[data-comment-count]').innerText(), '2');
    assert.match(await d.locator('[data-comment="1"]').innerText(), /bo[\s\S]*ago[\s\S]*First reply/); assert.equal(await d.locator('[data-comment="1"] strong').innerText(), 'First'); assert.equal(await d.locator('script').count(), 0); assert.equal(await d.locator('a[href^="javascript"]').count(), 0);
    assert.equal(await t.page.evaluate(() => window.__forgePwned ?? 0), 0, 'remote HTML ran'); assert.ok(!(await d.innerText()).includes('hunter2hunter2'), 'a secret in remote text was not redacted'); assert.match(await d.innerText(), /Assignees[\s\S]*bo[\s\S]*Milestone[\s\S]*v1/);
    assert.equal(await d.locator('[data-web-url]').getAttribute('rel'), 'noopener noreferrer'); await t.shot(`gl-detail-${t.vpName}.png`); await noOverflow(t);
    await t.page.locator('[data-item="8"] .fr-open').click(); await t.page.locator('[data-comments-error]').waitFor(); assert.match(await t.page.locator('[data-comments-error]').innerText(), /HTTP 500: boom/);
  }},

  // ================= actions =================
  {name: 'gitlab import: Create card posts {project_id, kind, gitlab_project, iid} copied from the row, the new card quotes the remote description, is linked and shows a forge badge on the board', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, issues: [ISSUE(7, {labels: ['high'], description: 'Steps to reproduce'})]}); await gl(t); const row = t.page.locator('[data-item="7"]'); await row.waitFor(); assert.match(await t.page.locator('[data-forge-items=issue]').innerText(), /never typed/);
    await row.locator('[data-import-item]').click(); await row.locator('[data-imported]').waitFor(); const c = st.calls.find(x => x.path.endsWith('/forge/import')); assert.deepEqual(c.body, {project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 7, gitlab_origin: 'https://git.example'});
    assert.match(st.importedCard.body, /Imported from GitLab issue !7 by ana[\s\S]*Source: https:\/\/git\.example[\s\S]*---\nSteps to reproduce/); assert.equal(st.importedCard.priority, 3); assert.match(await row.locator('[data-imported]').innerText(), /Created card Issue 7 \(priority 3\)[\s\S]*untrusted source text/);
    await row.locator('[data-linked]').waitFor(); await t.shot(`gl-imported-${t.vpName}.png`);
  }},
  {name: 'gitlab link: Link to card chooses a card from the loaded list and posts {kind, gitlab_project, iid} to that card; the row then says where it is linked; a refusal shows the controller error', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, mrs: [MR(3, {draft: true, has_conflicts: true, pipeline_status: 'failed'}), MR(4, {state: 'merged', merged: true})]}); await gl(t); await t.page.locator('#gl-merge_requests').click(); const row = t.page.locator('[data-forge-items=merge_request] [data-item="3"]'); await row.waitFor();
    assert.match(await row.innerText(), /!3[\s\S]*draft[\s\S]*conflicts[\s\S]*pipeline failed[\s\S]*feature\/3 → main/); await row.locator('[data-link-toggle]').click(); const card = C(t); await pick(t, 'Card to link !3 to', new RegExp('^' + card.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
    await row.locator('[data-link-confirm]').click(); await row.locator('[data-linked-ok]').waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: `/cards/${card.id}/forge/link`, body: {kind: 'merge_request', gitlab_project: '42', iid: 3, gitlab_origin: 'https://git.example'}}); await row.getByRole('button', {name: `Open linked card: ${card.title}`}).waitFor();
    await t.page.getByRole('group', {name: 'State'}).getByRole('button', {name: 'merged'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-forge-items=merge_request] [data-item]').length === 1); assert.ok(st.gets.at(-1).includes('state=merged'));
    st.failLink = 'not found: projects/42/merge_requests/4'; const r4 = t.page.locator('[data-item="4"]'); await r4.locator('[data-link-toggle]').click(); await pick(t, 'Card to link !4 to', /./); await r4.locator('[data-link-confirm]').click(); await r4.locator('[data-row-error]').waitFor(); assert.match(await r4.locator('[data-row-error]').innerText(), /not found: projects\/42\/merge_requests\/4/);
    await t.shot(`gl-mrs-${t.vpName}.png`); await noOverflow(t);
  }},

  // ================= links and sync =================
  {name: 'gitlab links: every link lists its card, item and state; Sync shows per-row results (completion comment posted, suggest close) and Unlink is two steps', viewports: VP, needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const [a, b] = t.data.cards.filter(c => c.status !== 'archived');
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, links: [{id: 'flnk-a', card_id: a.id, project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 7, web_url: 'https://git.example/grp/app/-/issues/7', title: 'Issue 7', state: 'opened', created_at: at, updated_at: at}, {id: 'flnk-b', card_id: b.id, project_id: P(t), kind: 'merge_request', gitlab_project: '42', iid: 3, web_url: '', title: 'MR 3', state: 'opened', created_at: at, updated_at: at}],
      sync: s => [{...s.links[0], comment_posted: true}, {...s.links[1], state: 'merged', suggest: 'remote item closed while the card is not done'}]});
    await gl(t); await t.page.locator('#gl-links').click(); const l = t.page.locator('[data-forge-links]'); await l.locator('[data-link]').first().waitFor(); assert.equal(await l.locator('[data-link-count]').innerText(), '2'); assert.match(await l.locator('[data-api-only]').innerText(), /no API route exposes them/);
    assert.match(await l.locator('[data-link="flnk-a"]').innerText(), new RegExp(a.title.slice(0, 15).replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '[\\s\\S]*Issue #7[\\s\\S]*opened')); assert.match(await l.locator('[data-sync-row="flnk-a"]').innerText(), /not run in this tab/);
    await l.locator('[data-sync]').click(); await l.locator('[data-sync-result]').waitFor(); assert.match(await l.locator('[data-sync-result]').innerText(), /Synced 2 links: 1 completion comment posted, 1 suggestion/); assert.ok(await l.locator('[data-sync-row="flnk-a"] [data-comment-posted]').isVisible()); assert.match(await l.locator('[data-sync-row="flnk-b"] [data-suggest]').innerText(), /remote item closed while the card is not done/);
    assert.equal(st.calls.filter(c => c.path.endsWith('/forge/sync')).length, 1); await t.shot(`gl-links-sync-${t.vpName}.png`); await noOverflow(t);
    await l.locator('[data-link="flnk-b"]').getByRole('button', {name: 'Unlink'}).click(); assert.equal(st.calls.filter(c => c.m === 'DELETE').length, 0); await l.locator('[data-link="flnk-b"]').getByRole('button', {name: 'Confirm unlink'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-forge-links] [data-link]').length === 1); assert.deepEqual(st.calls.at(-1), {m: 'DELETE', path: '/forge/links/flnk-b', body: null});
  }},
  {name: 'gitlab links: a sync the controller refuses shows its error; with no links Sync is off and the empty state says how to make one', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN}); await gl(t); await t.page.locator('#gl-links').click(); await t.page.locator('[data-no-links]').waitFor(); assert.ok(await t.page.locator('[data-sync]').isDisabled());
    st.links.push({id: 'flnk-x', card_id: C(t).id, project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 1, web_url: '', title: 'x', state: 'opened', created_at: at, updated_at: at}); st.token = 'no token: set GITLAB_TOKEN on the controller host'; await t.page.locator('[data-forge-links]').getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-link]').waitFor();
    await t.page.locator('[data-sync]').click(); await t.page.locator('[data-sync-error]').waitFor(); assert.match(await t.page.locator('[data-sync-error]').innerText(), /Sync stopped\.[\s\S]*no token: set GITLAB_TOKEN on the controller host/);
  }},

  // ================= inspector and board =================
  {name: 'card inspector: the Links tab lists the card GitLab links with kind, ref and state, unlinks in two steps, and links or imports an open item chosen from the loaded list', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const card = C(t); const st = fakeForge(t, {settings: CONFIGURED, token: OK_TOKEN, issues: [ISSUE(7), ISSUE(9, {title: 'Ninth issue'})], links: [{id: 'flnk-a', card_id: card.id, project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 7, web_url: 'https://git.example/grp/app/-/issues/7', title: 'Issue 7', state: 'opened', created_at: at, updated_at: at}]});
    await t.open(); await t.openDrawer(card.title); await t.page.locator('#insp-links').click(); const s = t.page.locator('[data-card-forge]'); await s.locator('[data-card-link]').waitFor(); await t.combo('Open issue').waitFor(); assert.equal(await s.locator('[data-card-link-count]').innerText(), '1'); assert.match(await s.locator('[data-card-link]').innerText(), /Issue #7[\s\S]*opened[\s\S]*Issue 7/);
    assert.match(await s.innerText(), /never typed/); await pick(t, 'Open issue', /^#9 Ninth issue/); await s.locator('[data-card-link-confirm]').click(); await s.locator('[data-card-link="flnk-1"]').waitFor(); assert.deepEqual(st.calls.at(-1), {m: 'POST', path: `/cards/${card.id}/forge/link`, body: {kind: 'issue', gitlab_project: '42', iid: 9, gitlab_origin: 'https://git.example'}});
    await t.shot(`gl-inspector-${t.vpName}.png`); await noOverflow(t);
    await s.locator('[data-card-link="flnk-a"]').getByRole('button', {name: 'Unlink'}).click(); await s.locator('[data-card-link="flnk-a"]').getByRole('button', {name: 'Confirm unlink'}).click(); await t.page.waitForFunction(() => !document.querySelector('[data-card-link="flnk-a"]')); assert.deepEqual(st.calls.at(-1), {m: 'DELETE', path: '/forge/links/flnk-a', body: null});
    await s.getByRole('group', {name: 'Kind'}).getByRole('button', {name: 'Merge request'}).click(); await t.page.waitForTimeout(300); assert.ok(st.gets.some(g => g.startsWith('/forge/merge_requests') && g.includes('state=opened')));
  }},
  {name: 'card inspector: without a saved GitLab project the section says so and points to the GitLab page; no forge list is requested', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const st = fakeForge(t); await t.open(); await t.openDrawer(C(t).title); await t.page.locator('#insp-links').click(); await t.page.locator('[data-card-no-gitlab]').waitFor(); assert.match(await t.page.locator('[data-no-card-links]').innerText(), /No forge items are linked to this card/); // forge-neutral since GitHub links (70d025f)
    assert.ok(!st.gets.some(g => /\/forge\/(issues|merge_requests)/.test(g))); await t.page.locator('[data-card-no-gitlab]').getByRole('button', {name: 'Forge page'}).click(); await t.page.waitForTimeout(300); assert.ok(await t.page.locator('[data-gitlab]').isVisible());
  }},
  {name: 'board: a card with GitLab links shows a badge per link (issue #iid, merge request !iid) in kanban and list, from one project-wide link request, not one per card', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, boardMode: 'kanban', fn: async t => {
    const card = C(t); const st = fakeForge(t, {links: [{id: 'flnk-a', card_id: card.id, project_id: P(t), kind: 'issue', gitlab_project: '42', iid: 7, web_url: '', title: 'Issue 7', state: 'opened', created_at: at, updated_at: at}, {id: 'flnk-b', card_id: card.id, project_id: P(t), kind: 'merge_request', gitlab_project: '42', iid: 3, web_url: '', title: 'MR 3', state: 'merged', created_at: at, updated_at: at}]});
    await t.open(); const k = t.page.locator(`.k-card[data-card="${card.id}"]`); await k.locator('[data-forge]').first().waitFor(); const got = await k.locator('[data-forge]').evaluateAll(es => es.map(e => [e.dataset.forge, e.textContent.replace(/\s+/g, ' ').trim()])); assert.deepEqual(got, [['issue', 'GitLab issue #7'], ['merge_request', 'GitLab merge request !3']], JSON.stringify(got));
    assert.equal(await k.locator('[data-forge] svg').count(), 2); assert.equal(st.gets.filter(g => /\/cards\/[^/]+\/forge$/.test(g)).length, 0, 'a per-card forge request was made'); assert.ok(st.gets.some(g => g === `/projects/${P(t)}/forge/links`));
    await t.shot(`gl-board-badges-${t.vpName}.png`); await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'List'}).click(); await t.page.waitForTimeout(300); assert.equal(await t.page.locator('table.data [data-forge]').count(), 2); await noOverflow(t);
  }},

  // ================= real controller =================
  {name: 'live read-only: the GitLab page reads the real settings and links; Test connection shows the controller answer as it is', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const s = await call('GET', `/projects/${P(t)}/forge`); if (s.status === 404) throw Object.assign(new Error('the controller has no forge endpoint'), {skip: true}); assert.equal(s.status, 200);
    await gl(t); const who = await call('GET', `/forge/whoami?project=${P(t)}`); await t.page.locator('[data-test-connection]').click(); await t.page.locator('[data-whoami-error], [data-whoami-ok]').first().waitFor({timeout: 30000});
    if (who.status === 200) assert.equal(await t.page.locator('[data-account]').innerText(), who.body.username); else assert.match(await t.page.locator('[data-whoami-error]').innerText(), /Test failed/);
    const links = await call('GET', `/projects/${P(t)}/forge/links`); await t.page.locator('#gl-links').click(); await t.page.locator('[data-link], [data-no-links]').first().waitFor(); assert.equal(await t.page.locator('[data-link]').count(), links.body.length); await t.shot(`gl-live-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'WRITE gitlab on the real controller with a local fake GitLab: a missing token variable fails the save with the controller error; a working one is verified; issues list, import makes a linked card quoting the description, link to an existing card, comments, sync posts a completion comment for a done card', writes: true, needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const port = Number(process.env.GITLAB_MOCK_PORT || 18094), gl2 = fakeGitLab(); await new Promise((ok, no) => { gl2.server.once('error', no); gl2.server.listen(port, '127.0.0.1', ok); });
    try {
      const before = await call('GET', `/projects/${P(t)}/forge`); if (before.status === 404) throw Object.assign(new Error('the controller has no forge endpoint'), {skip: true});
      const tv = process.env.SCRATCH_GITLAB_TOKEN_VAR || 'ENTROPY_SCRATCH_GITLAB_TOKEN';
      assert.equal((await call('PUT', `/projects/${P(t)}/forge`, {token_var: tv})).status, 200);
      await gl(t); await t.page.getByRole('button', {name: 'Edit settings'}).click();
      await t.page.locator('[data-token-input]').fill('M717_NO_SUCH_GITLAB_TOKEN'); await t.page.locator('[data-save-settings]').click(); await t.page.locator('[data-save-error]').waitFor(); assert.match(await t.page.locator('[data-save-error]').innerText(), /did not confirm the settings/);
      await t.page.locator('[data-token-input]').fill(tv); await t.page.locator('[data-save-settings]').click(); await t.page.locator('[data-saved]').waitFor({timeout: 30000});
      await t.page.locator('[data-test-connection]').click(); await t.page.locator('[data-whoami-ok]').waitFor(); await t.page.getByRole('button', {name: 'Edit settings'}).click(); await pick(t, 'GitLab project', /^scratch\/app/); await pick(t, 'Default branch', /^main/); await t.page.locator('[data-save-settings]').click(); await t.page.locator('[data-saved]').waitFor();
      const saved = (await call('GET', `/projects/${P(t)}/forge`)).body; assert.equal(saved.gitlab_project, '77'); assert.equal(saved.token_var, tv); assert.equal(saved.account, 'scratch-bot'); assert.equal(saved.default_branch, 'main'); assert.ok(!JSON.stringify(saved).includes('scratch-secret'), 'the token value leaked');
      const row = t.page.locator('[data-forge-items=issue] [data-item="11"]'); await row.waitFor({timeout: 30000}); await row.locator('[data-import-item]').click(); await row.locator('[data-imported]').waitFor({timeout: 30000});
      const links = (await call('GET', `/projects/${P(t)}/forge/links`)).body; const imp = links.find(l => l.iid === 11); assert.ok(imp, JSON.stringify(links)); const card = (await call('GET', `/cards/${imp.card_id}`)).body; assert.match(card.body, /Imported from GitLab issue !11 by gina, state opened\.[\s\S]*---\nCrash on \*\*save\*\*/); assert.equal(card.priority, 1);
      await t.page.locator('[data-item="12"] .fr-open').click(); await t.page.locator('[data-forge-detail="12"] [data-comment], [data-forge-detail="12"] [data-comments-error]').first().waitFor({timeout: 30000}); 
      const target = t.data.cards.find(c => c.status === 'done') ?? t.data.cards.find(c => c.status !== 'archived' && c.id !== imp.card_id); const r12 = t.page.locator('[data-item="12"]'); await r12.locator('[data-link-toggle]').click(); await pick(t, 'Card to link #12 to', new RegExp('^' + target.title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))); await r12.locator('[data-link-confirm]').click(); await r12.locator('[data-linked-ok]').waitFor({timeout: 30000});
      assert.ok((await call('GET', `/cards/${target.id}/forge`)).body.some(l => l.iid === 12)); await t.shot('gl-real-items.png');
      // Sync: the done card's open item gets a completion comment; then the imported card's item closes upstream while its card is not done, so the controller suggests finishing it.
      await t.page.locator('#gl-links').click(); const lk = t.page.locator('[data-forge-links]'); await lk.locator('[data-sync]').click(); await lk.locator('[data-sync-result]').waitFor({timeout: 40000});
      const l12 = (await call('GET', `/cards/${target.id}/forge`)).body.find(l => l.iid === 12);
      if (target.status === 'done') { assert.ok(await lk.locator(`[data-sync-row="${l12.id}"] [data-comment-posted]`).isVisible(), await lk.innerText()); assert.equal(gl2.notes.length, 1); assert.match(gl2.notes[0].body, new RegExp(target.id)); }
      await t.shot('gl-real-sync.png'); gl2.issues[11].state = 'closed'; await lk.locator('[data-sync]').click(); await lk.locator(`[data-sync-row="${imp.id}"] [data-suggest]`).waitFor({timeout: 40000}); assert.match(await lk.locator(`[data-sync-row="${imp.id}"]`).innerText(), /remote item closed while the card is not done/);
      assert.equal(await lk.locator(`[data-link="${imp.id}"] [data-link-state]`).innerText(), 'closed'); await t.shot('gl-real-sync-suggest.png');
    } finally { gl2.server.close(); for (const l of (await call('GET', `/projects/${P(t)}/forge/links`)).body ?? []) if (l.gitlab_project === '77') await call('DELETE', `/forge/links/${l.id}`); await call('PUT', `/projects/${P(t)}/forge`, {gitlab_project: null, token_var: null, default_branch: null}); }
  }}
]);

// A local stand-in for GitLab's REST API, enough for the controller's client: user, projects, branches, issues, merge requests, notes.
function fakeGitLab() {
  const issues = {11: {iid: 11, title: 'Crash on save', description: 'Crash on **save**', state: 'opened', labels: ['critical'], author: {username: 'gina'}, assignees: [], web_url: 'http://127.0.0.1/scratch/app/-/issues/11', created_at: new Date().toISOString(), updated_at: new Date().toISOString(), milestone: null},
    12: {iid: 12, title: 'Slow search', description: 'Search takes 3s', state: 'opened', labels: [], author: {username: 'hal'}, assignees: [], web_url: 'http://127.0.0.1/scratch/app/-/issues/12', created_at: new Date().toISOString(), updated_at: new Date().toISOString(), milestone: null}};
  const notes = []; const self = {issues, notes};
  self.server = http.createServer((req, res) => {
    const u = new URL(req.url, 'http://x'), p = u.pathname.replace(/^\/api\/v4/, ''), send = (code, body) => { res.writeHead(code, {'Content-Type': 'application/json'}); res.end(JSON.stringify(body)); };
    if (req.headers['private-token'] !== 'scratch-secret-token') return send(401, {message: '401 Unauthorized'});
    let body = ''; req.on('data', d => { body += d; }); req.on('end', () => {
      if (p === '/user') return send(200, {username: 'scratch-bot', name: 'Scratch Bot'});
      if (p === '/projects') return send(200, [{id: 77, name: 'app', path_with_namespace: 'scratch/app', name_with_namespace: 'Scratch / App', default_branch: 'main'}]);
      if (p === '/projects/77/repository/branches') return send(200, [{name: 'main', default: true, merged: false, protected: true, commit: {id: 'abc'}}]);
      if (p === '/projects/77/issues') return send(200, Object.values(issues));
      if (p === '/projects/77/merge_requests') return send(200, []);
      let m; if ((m = /^\/projects\/77\/issues\/(\d+)$/.exec(p))) return issues[m[1]] ? send(200, issues[m[1]]) : send(404, {message: '404'});
      if (p.endsWith('/notes')) { if (req.method === 'POST') { notes.push({path: p, body: JSON.parse(body || '{}').body}); return send(201, {id: notes.length}); } return send(200, [{id: 1, system: false, body: 'I can reproduce it', author: {username: 'hal'}, created_at: new Date().toISOString()}, {id: 2, system: true, body: 'changed the label', author: {username: 'hal'}, created_at: new Date().toISOString()}]); }
      send(404, {message: '404 Not found ' + p});
    });
  });
  return self;
}
