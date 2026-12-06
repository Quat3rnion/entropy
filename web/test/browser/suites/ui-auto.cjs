// UI review fixes for the automation and intelligence views (t_1a2950f1, findings AI-1 to AI-24). The controller is MOCKED with the shared fake
// controller, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'ui-auto');
const {json} = require('./_shared.cjs');

const at = new Date().toISOString();
const open = async (t, view) => { await t.open({view}); await t.page.waitForTimeout(350); };
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const shot = (t, name) => t.shot(`ui-auto-${name}-${t.vpName}.png`);

const SETTINGS = [
  {key: 'provider', label: 'Search provider', kind: 'select', default: 'searxng', description: 'The search engine to call.', choices: ['searxng', 'brave', 'tavily'], required: true},
  {key: 'base_url', label: 'Base URL', kind: 'text', default: null, description: 'Address of a self-hosted engine.', choices: [], required: false},
  {key: 'api_key', label: 'API key', kind: 'secret', default: null, description: 'Key for a paid engine.', choices: [], required: false},
  {key: 'default_count', label: 'Results per query', kind: 'number', default: 5, description: 'How many results to return.', choices: [], required: false}
];
const PLUGIN = (config = {api_key: '[configured]'}) => ({manifest: {id: 'web-search', name: 'Web search', version: '1.0.0', description: 'Search the web.', capabilities: ['http:fetch'], scope: {type: 'global'}, settings: SETTINGS},
  source: '', config, status: 'enabled', enabled: true, trusted: true, error: null, installed_at: at});

function fakePlugins(t, {reject = null} = {}) {
  const st = {list: [PLUGIN()], puts: []};
  fake(t.page).route(['GET /api/plugins', 'GET /api/plugins/receipts', 'PUT /api/plugins/{id}/config'], r => {
    const req = r.request(), u = new URL(req.url());
    if (u.pathname.endsWith('/receipts')) return json(r, []);
    if (req.method() === 'PUT') { const body = JSON.parse(req.postData()); st.puts.push(body); if (reject) return json(r, reject, 400); st.list[0].config = {...st.list[0].config, ...body.config}; return json(r, st.list[0]); }
    return json(r, st.list);
  });
  return st;
}

module.exports = suite('ui-auto', [
  {name: 'AI-1 and AI-2: with sign-in off, Hosts gives one plain reason and Open Access opens the Access page', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await open(t, 'hosts'); const note = t.page.locator('[data-signin-needed]'); await note.waitFor();
    assert.equal(await t.page.locator('[data-hosts] [data-role-need]').count(), 0, 'a role explanation with an empty name is shown while sign-in is off');
    assert.match(await note.innerText(), /sign-in is off/); await shot(t, 'hosts');
    await note.getByRole('button', {name: 'Open Access'}).click(); await t.page.waitForTimeout(250); await t.openRail?.();
    const current = t.page.locator('.cc-nav [aria-current=page]'); await current.waitFor(); assert.equal((await current.innerText()).trim(), 'Access');
  }},
  {name: 'AI-6: plugin settings render as typed fields with descriptions; the stored secret is masked and kept; server diagnostics show at the field', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakePlugins(t, {reject: {error: "invalid plugin: 'Search provider' must be one of: searxng, brave, tavily", diagnostics: [{key: 'provider', code: 'invalid_choice'}]}});
    await open(t, 'plugins'); const row = t.page.locator('[data-plugin="web-search"]'); await row.waitFor(); await row.locator('summary', {hasText: 'Configuration'}).click();
    const form = row.locator('[data-plugin-settings]');
    const provider = form.getByLabel(/^Search provider/); assert.equal(await provider.inputValue(), 'searxng'); assert.deepEqual(await provider.locator('option').allInnerTexts(), ['Choose a value', 'searxng', 'brave', 'tavily']);
    assert.match(await form.locator('[data-setting=provider]').innerText(), /The search engine to call/);
    const key = form.getByLabel(/^API key/); assert.equal(await key.getAttribute('type'), 'password'); assert.equal(await key.inputValue(), '', 'a stored secret was put in the field');
    assert.match(await form.locator('[data-setting=api_key]').innerText(), /A value is stored\. It is not shown/);
    assert.equal(await form.getByLabel(/^Results per query/).inputValue(), '5');
    await form.getByLabel(/^Results per query/).fill(''); await form.getByLabel(/^Base URL/).fill(' '); assert.ok(!(await form.getByRole('button', {name: 'Save configuration'}).isDisabled()));
    await provider.selectOption(''); assert.ok(await form.getByRole('button', {name: 'Save configuration'}).isDisabled(), 'a required select left empty can be saved'); assert.match(await form.locator('[data-setting=provider]').innerText(), /required/);
    await form.getByLabel(/^Results per query/).fill('8'); await provider.selectOption('brave'); await shot(t, 'plugin-settings');
    await form.getByRole('button', {name: 'Save configuration'}).click(); await form.locator('[data-setting=provider] [data-setting-error]').waitFor();
    assert.deepEqual(st.puts[0], {config: {provider: 'brave', base_url: null, default_count: 8}}, 'the masked secret must be left out so the controller keeps it');
    assert.match(await form.locator('[data-setting=provider] [data-setting-error]').innerText(), /Choose one of: searxng, brave, tavily/);
    assert.equal(await provider.getAttribute('aria-invalid'), 'true'); await shot(t, 'plugin-settings-error');
    await form.getByRole('button', {name: 'JSON (advanced)'}).click(); assert.match(await form.locator('[data-plugin-config]').inputValue(), /\[configured\]/);
    await noOverflow(t);
  }},
  {name: 'AI-7: the registry sync position survives a reload', viewports: ['desktop'], needs: ['project'], noWaitRows: true, fn: async t => {
    const posts = [], stats = [{source: 'mcp-registry', kind: 'mcp', entries: 50, last_fetched: at}];
    fake(t.page).route(['GET /api/registry/stats', 'GET /api/registry/search', 'POST /api/registry/sync'], r => {
      const req = r.request(); if (req.method() === 'POST') { posts.push(JSON.parse(req.postData())); return json(r, {source: 'mcp-registry', fetched: 50, stored: 50, next: 'cur-' + (posts.length + 1), error: null}); }
      return json(r, new URL(req.url()).pathname.endsWith('/stats') ? stats : []);
    });
    await open(t, 'mcp'); await t.page.evaluate(() => localStorage.removeItem('entropy.registry.cursor.mcp-registry')); await t.page.reload(); await open(t, 'mcp'); await t.page.getByRole('tab', {name: 'Browse registries'}).click(); const sync = t.page.locator('[data-sync]'); await t.page.locator('[data-index-status]').waitFor();
    assert.equal((await sync.innerText()).trim(), 'Sync the first page again'); await t.page.locator('[data-sync-position]').waitFor();
    await sync.click(); await t.page.locator('[data-sync-result]').waitFor(); assert.doesNotMatch(await t.page.locator('[data-sync-result]').innerText(), /cur-2/, 'the raw cursor is shown (AI-19)');
    await t.page.reload(); await open(t, 'mcp'); await t.page.getByRole('tab', {name: 'Browse registries'}).click(); await t.page.locator('[data-index-status]').waitFor();
    assert.equal((await sync.innerText()).trim(), 'Sync the next page'); await sync.click(); await t.page.waitForFunction(() => document.querySelector('[data-sync-result]'));
    assert.deepEqual(posts[1], {source: 'mcp-registry', limit: 50, cursor: 'cur-2'});
  }},
  {name: 'AI-4 and AI-13: Memory and Knowledge start with a view heading; the memory map comes before operator facts', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await open(t, 'memory'); await t.page.getByRole('heading', {name: 'Memory', exact: true}).waitFor();
    const order = await t.page.evaluate(() => { const y = s => document.querySelector(s)?.getBoundingClientRect().top ?? -1; return {map: y('#mm-h'), facts: y('#mem-more')}; });
    assert.ok(order.map > 0 && order.map < order.facts, 'the map is not above the operator facts: ' + JSON.stringify(order)); await shot(t, 'memory');
    await open(t, 'knowledge'); await t.page.getByRole('heading', {name: 'Knowledge', exact: true}).waitFor(); await shot(t, 'knowledge');
  }},
  {name: 'AI-12 and AI-14: Edit on a note selects it and focuses the title; a locked plan says why it cannot be edited', viewports: ['desktop'], needs: ['project'], noWaitRows: true, fn: async t => {
    const P = t.data.projectId;
    const note = {id: 'note-ui-1', project_id: P, title: 'Dispatcher invariants', body: 'Keep it **simple**.', source: 'human', chat_ref: null, revision: 'rev-1', created_at: at, updated_at: at};
    const plan = {id: 'plan-ui-1', project_id: P, title: 'Rollout plan', markdown: '## Steps\n- [ ] One\n', status: 'in_progress', revision: 'r2', reviewed_revision: 'r2', reviewer: 'Sam', rationale: 'ok', created_at: at, updated_at: at};
    fake(t.page).route(['GET /api/knowledge/notes'], r => json(r, [note]), {url: /\/api\/knowledge\/notes\?/});
    fake(t.page).route(['GET /api/knowledge/plans'], r => json(r, [plan]), {url: /\/api\/knowledge\/plans\?/});
    fake(t.page).route(['GET /api/knowledge/artifacts'], r => json(r, []), {url: /\/api\/knowledge\/artifacts\?/});
    await open(t, 'knowledge'); await t.page.locator('#kn-notes').click();
    await t.page.getByRole('button', {name: 'Edit note Dispatcher invariants'}).click(); await t.page.waitForTimeout(150);
    assert.equal(await t.page.getByRole('combobox', {name: 'Edit an existing note'}).inputValue(), 'Dispatcher invariants');
    assert.equal(await t.page.evaluate(() => document.activeElement?.closest('label')?.textContent.trim()), 'Title');
    await t.page.locator('#kn-plans').click(); await t.page.getByRole('button', {name: /Rollout plan/}).click();
    const lock = t.page.locator('[data-plan-locked]'); await lock.waitFor(); assert.equal(await lock.innerText(), 'Plans that are In progress cannot be edited.');
    assert.ok(await t.page.getByRole('button', {name: 'Edit markdown'}).isDisabled());
  }},
  ...[false, true].map(required => ({
    name: `AI-15: the plan reviewer is read-only with sign-in ${required ? 'on' : 'off'}`,
    needs: ['project'], noWaitRows: true, fn: async t => {
      const reviewer = required ? 'Ada' : 'operator';
      const principal = required ? {id: 'ada', name: reviewer, role: 'operator'} : null;
      let plan = {id: 'plan-ui-review', project_id: t.data.projectId, title: 'Plan to review',
        markdown: '## Steps\n- [ ] One\n', status: 'proposed', revision: 'r1', created_at: at, updated_at: at};
      const calls = [];
      await t.page.addInitScript(() => localStorage.setItem('entropy.reviewer', 'Old browser name'));
      const fakeReview = fake(t.page);
      await fakeReview.route('GET /api/auth/state', r => json(r, {
        required, env_forced: false, has_users: required, principal, route_hints: required ? [] : null
      }));
      await fakeReview.route('GET /api/knowledge/plans', r => json(r, [plan]));
      await fakeReview.route('GET /api/knowledge/artifacts', r => json(r, []));
      await fakeReview.route('POST /api/knowledge/plans/{plan_id}/review', r => {
        calls.push(r.request().postDataJSON());
        plan = {...plan, status: 'approved', reviewed_revision: plan.revision, reviewer};
        return json(r, plan);
      });
      await t.open({view: 'knowledge'});
      await t.page.getByRole('button', {name: /Plan to review/}).click();
      const field = t.page.getByRole('textbox', {name: 'Reviewer', exact: true});
      const approve = t.page.getByRole('button', {name: 'Approve revision'});
      assert.equal(await field.inputValue(), reviewer);
      assert.equal(await field.isEditable(), false);
      assert.ok(await approve.isDisabled());
      await t.page.getByRole('textbox', {name: /^Rationale/}).fill('Scope reviewed.');
      await approve.click();
      await t.page.getByRole('button', {name: 'Start work'}).waitFor();
      assert.deepEqual(calls, [{status: 'approved', rationale: 'Scope reviewed.', revision: 'r1'}]);
    }
  }))
]);
