// A save that sends a complete stored record, or its version, does not put back old values. The record changes after a form opened it: the first
// press writes nothing, keeps what the user typed, names what changed and shows no "Request failed." The next press saves. All answers are
// mocked, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow, cc, panel, PV} = H;
const fake = t => controller(t.page, 'record-conflicts');

const at = '2026-12-01T10:00:00Z', TYPED = 'typed-sentinel-53c', OTHER = 'other-sentinel-53c';
const spec = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
const button = (scope, name, exact = true) => scope.getByRole('button', {name, exact});
const openAll = scope => scope.locator('details').evaluateAll(all => all.forEach(d => { d.open = true; }));

const PROVIDER = {id: 'prv-53c', name: 'Main', kind: 'local', model: 'big', endpoint: 'http://127.0.0.1:9/v1', protocol: 'openai', auth: {type: 'none'}, models: ['big'], enabled: true, context_windows: {}, modalities: {},
  models_dev_provider: null, headers: {}, request_timeout_secs: null, max_retries: null, retry_base_delay_ms: null, reasoning_effort: {}, tls_skip_verify: false};
const providers = async (t, st) => {
  st.row = {...PROVIDER};
  await fake(t).route(['GET /api/providers', 'PUT /api/providers/{id}'], r => { if (r.request().method() === 'PUT') st.put(r); return json(r, r.request().method() === 'PUT' ? st.row : [st.row]); });
  await fake(t).json('GET /api/providers/{id}/auth', {status: 'not_required'});
};
// Each form: st.row is the stored record; other() is the save of another user; open() returns the scope, the edited field and the Save button.
const FORMS = [
  {name: 'project note', refused: true, newer: 'Title', async mock(t, st) {
    st.row = {id: 'note-1', project_id: t.data.projectId, title: 'Deploys', body: 'Old body.', source: 'human', chat_ref: null, revision: 'rev-1', created_at: at, updated_at: at};
    await fake(t).route(['GET /api/knowledge/notes', 'POST /api/knowledge/notes'], r => {
      if (r.request().method() === 'GET') return json(r, [st.row]);
      st.writes.push(r.request().postDataJSON());
      if (new URL(r.request().url()).searchParams.get('expected') !== st.row.revision) return json(r, {error: 'the note changed; read it again'}, 400);
      st.row = {...st.writes.at(-1), revision: st.row.revision + 'x'}; return json(r, st.row);
    });
    st.other = () => { st.row = {...st.row, title: OTHER, revision: 'rev-2'}; };
  }, async open(t) {
    await t.open({view: 'knowledge'}); await t.page.getByRole('tab', {name: /^Notes/}).click(); await button(t.page, 'Edit note Deploys').click();
    const scope = t.page.locator('section[aria-labelledby=nf-h]'); return {scope, field: scope.getByLabel('Body', {exact: true}), save: button(scope, 'Save note')};
  }, check: b => assert.deepEqual([b.title, b.body], [OTHER, TYPED])},
  {name: 'handwritten plan', refused: true, newer: 'Markdown', kept: true, async mock(t, st) {
    st.row = {id: 'plan-53c', project_id: t.data.projectId, title: 'Ship it', markdown: 'Old plan.', status: 'draft', reviewed_revision: null, reviewer: null, rationale: null, revision: 'rev-1', created_at: at, updated_at: at};
    await fake(t).route(['GET /api/knowledge/plans'], r => json(r, [st.row]));
    await fake(t).route(['POST /api/knowledge/plans/{plan_id}/edit'], r => {
      const {markdown, revision} = r.request().postDataJSON(); st.writes.push({markdown, revision});
      if (revision !== st.row.revision) return json(r, {error: 'plan changed since it was read'}, 400);
      st.row = {...st.row, markdown, revision: revision + 'x'}; return json(r, st.row);
    });
    st.other = () => { st.row = {...st.row, markdown: OTHER, revision: 'rev-2'}; };
  }, async open(t) {
    await t.open({view: 'knowledge'}); await t.page.locator('[data-kn-plans]').getByRole('button', {name: /^Ship it/}).click();
    const scope = t.page.locator('section[aria-labelledby=plan-title]'); await button(scope, 'Edit markdown').or(button(scope, 'Edit')).or(button(scope, 'Edit plan')).first().click();
    return {scope, field: scope.getByLabel('Markdown', {exact: true}), save: button(scope, 'Save plan')};
  }, check: b => assert.deepEqual(b, {markdown: TYPED, revision: 'rev-2'})},
  {name: 'orchestrator', newer: 'System prompt', async mock(t, st) {
    H.fakeAgents(t); st.row = {name: 'orchestrator', soul_md: 'Old soul.', system_prompt: 'Old prompt.', model: '', tool_allow: ['read'], scope: 'global', is_default: false};
    await fake(t).route(['GET /api/agents/global', 'PUT /api/agents/global'], r => { if (r.request().method() === 'PUT') st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, system_prompt: OTHER}; };
  }, async open(t) {
    await cc(t, 'Agents'); const scope = t.page.getByRole('form', {name: 'Orchestrator'}); return {scope, field: scope.getByLabel('SOUL.md'), save: button(scope, 'Save orchestrator')};
  }, check: b => assert.deepEqual([b.soul_md, b.system_prompt], [TYPED, OTHER])},
  {name: 'provider', newer: 'Endpoint', async mock(t, st) { await providers(t, st); st.other = () => { st.row = {...st.row, endpoint: 'http://127.0.0.1:7/v1', models: ['big', 'new']}; }; },
    async open(t) {
      await cc(t, 'Providers'); await button(t.page, 'Edit provider Main').click(); const scope = t.page.locator('#pv-form');
      return {scope, field: scope.getByLabel('Name (required)'), save: button(scope, 'Save changes')};
    }, check: b => assert.deepEqual([b.name, b.endpoint, b.models], [TYPED, 'http://127.0.0.1:7/v1', ['big', 'new']])},
  {name: 'provider request settings', newer: 'Maximum retries', typed: '77', async mock(t, st) { await providers(t, st); st.other = () => { st.row = {...st.row, max_retries: 4, endpoint: 'http://127.0.0.1:7/v1'}; }; },
    async open(t) {
      await cc(t, 'Providers'); const scope = t.page.locator('[data-ps="prv-53c"]'); await scope.locator('summary').click();
      return {scope, field: scope.locator('[data-timeout]'), save: scope.locator('[data-ps-save]')};
    }, check: b => assert.deepEqual([b.request_timeout_secs, b.max_retries, b.endpoint], [77, 4, 'http://127.0.0.1:7/v1'])},
  {name: 'model route', newer: 'Primary target', click: true, async mock(t, st) {
    H.fakeAgents(t); await fake(t).json('GET /api/providers', [PROVIDER]); await fake(t).json('GET /api/providers/{id}/auth', {status: 'not_required'});
    st.row = {key: 'worker', project_id: null, primary: {provider_id: PROVIDER.id, model: 'big'}, fallbacks: [{provider_id: PROVIDER.id, model: 'small'}]};
    await fake(t).route(['GET /api/model-routes', 'POST /api/model-routes'], r => { if (r.request().method() === 'POST') st.put(r); return json(r, r.request().method() === 'POST' ? st.row : [st.row]); });
    st.other = () => { st.row = {...st.row, primary: {provider_id: PROVIDER.id, model: OTHER}}; };
  }, async open(t) {
    await cc(t, 'Agents'); await button(t.page, 'Edit the route for worker').click(); const scope = t.page.getByRole('form', {name: 'Model route'});
    return {scope, field: button(scope, 'Remove fallback 1'), save: button(scope, 'Save changes')};
  }, check: b => assert.deepEqual([b.primary.model, b.fallbacks], [OTHER, []])},
  {name: 'standing goal', newer: 'Objective', async mock(t, st) {
    st.row = {id: 'goal-53c', title: 'Release', objective: 'Old objective.', owner: 'Keeper', status: 'active', last_heartbeat: null, schedule: {kind: {type: 'interval', seconds: 3600}, enabled: true, next_at: null}, notes: [], limit_usd: null,
      criteria: [{id: 1, text: 'Build passes', checked: false}], cards: [], spend: {known_usd: 0, priced_calls: 0, unpriced_calls: 0}};
    await fake(t).json('GET /api/projects/{project}/agents', [{name: 'Keeper'}]);
    await fake(t).route(['GET /api/projects/{project}/goals'], r => json(r, [st.row]));
    await fake(t).route(['PUT /api/goals/{id}'], r => { const b = r.request().postDataJSON(); st.writes.push(b); Object.assign(st.row, {title: b.title, objective: b.objective}); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, objective: OTHER}; };
  }, async open(t) {
    await t.open(); const scope = t.page.locator('[data-goals]'); await scope.locator('[data-goal-row]').click(); await button(scope, 'Edit goal').click();
    return {scope, field: scope.getByLabel('Goal title'), save: button(scope, 'Save goal')};
  }, check: b => assert.deepEqual([b.title, b.objective], [TYPED, OTHER])},
  {name: 'environment', newer: 'Variables', async mock(t, st) {
    st.row = {id: 'env-53c', name: 'Rust', image: 'alpine:3.23', dockerfile: null, setup: 'true', caches: [], variables: {A: '1'}, secrets: {}};
    await fake(t).route(['GET /api/projects/{project}/environments'], r => json(r, [st.row])); await fake(t).json('GET /api/projects/{project}/environments/secret-refs', []); await fake(t).json('GET /api/projects/{project}/environment', {environment_id: null});
    await fake(t).route(['PUT /api/projects/{project}/environments/{id}'], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, variables: {A: '2'}}; };
  }, async open(t) {
    await cc(t, 'Environments'); const scope = t.page.locator('[data-environments]'); await button(scope, 'Edit Rust').click();
    return {scope, field: scope.locator('form').getByLabel(/^Setup/), save: button(scope, 'Save environment')};
  }, check: b => assert.deepEqual([b.setup, b.variables], [TYPED, {A: '2'}])},
  {name: 'profile', newer: 'Tool rules', async mock(t, st) {
    st.row = {id: 'prof-53c', project_id: t.data.projectId, name: 'Build', description: 'Old.', avatar: '', agent: null, archived: false, auto_assign: false, assignment_required: false, assignment_rules: [], skill_ids: [], secret_refs: [],
      permissions: {default: 'deny', order: 'last_match', rules: [{tool: 'read', permission: 'allow'}]}};
    await fake(t).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [st.row], schedules: []})); await fake(t).json('GET /api/projects/{project}/profiles/choices', {agents: [], orchestrator: 'orchestrator', skills: [], secret_refs: []});
    await fake(t).route(['PUT /api/projects/{project}/profiles/{id}'], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, permissions: {...st.row.permissions, rules: [{tool: 'read', permission: 'deny'}]}}; };
  }, async open(t) {
    await cc(t, 'Profiles'); await t.page.locator('[data-profile="prof-53c"]').getByRole('button', {name: 'Edit', exact: true}).click(); const scope = t.page.locator('#profile-editor');
    return {scope, field: scope.getByLabel(/^Description/), save: button(scope, 'Save profile')};
  }, check: b => assert.deepEqual([b.description, b.permissions.rules], [TYPED, [{tool: 'read', permission: 'deny'}]])},
  {name: 'ACP registration', newer: 'Arguments', async mock(t, st) {
    st.row = {name: 'tester', command: 'example', args: ['one'], env_names: []};
    await fake(t).route(['GET /api/acp/agents'], r => json(r, [st.row])); await fake(t).route(['PUT /api/acp/agents/{name}'], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, args: [OTHER]}; };
  }, async open(t) {
    await t.open({view: 'sessions'}); await t.page.locator('#st-acp').click(); const scope = t.page.locator('section[aria-labelledby=acp-registry]'); await button(scope, 'Edit').click();
    return {scope, field: scope.getByLabel('Executable'), save: button(scope, 'Save agent')};
  }, check: b => assert.deepEqual([b.command, b.args], [TYPED, [OTHER]])},
  {name: 'language server command', newer: 'Command', kept: true, async mock(t, st) {
    st.row = {language: 'rust', command: null, enabled: true};
    await fake(t).route(['GET /api/lsp', 'PUT /api/lsp/{language}'], r => {
      if (r.request().method() === 'PUT') { st.put(r); return json(r, st.row); }
      return json(r, {servers: [{language: 'rust', command: 'rust-analyzer', installed: false, resolved_path: '', install_hint: null, prerequisite: ''}], overrides: [st.row]});
    });
    st.other = () => { st.row = {...st.row, command: OTHER, enabled: false}; };
  }, async open(t) {
    await cc(t, 'Language servers'); const scope = t.page.locator('[data-lsp-row="rust"]'); return {scope, field: scope.locator('[data-lsp-input]'), save: scope.locator('[data-lsp-save]')};
  }, check: b => assert.deepEqual(b, {command: TYPED, enabled: false})},
  {name: 'resource guard', newer: 'Maximum wait for a slot', typed: '901', async mock(t, st) {
    st.row = {quiet_enabled: true, build_commands: ['cargo build'], default_hold_seconds: 900, max_hold_seconds: 7200, max_wait_seconds: 600, backfill_seconds: 120};
    const snap = () => ({resources: [], settings: st.row, settings_source: {}, settings_env: {}});
    await fake(t).route(['GET /api/resources', 'PUT /api/resources/settings'], r => { if (r.request().method() === 'PUT') { st.writes.push(r.request().postDataJSON()); st.row = st.writes.at(-1); } return json(r, snap()); });
    st.other = () => { st.row = {...st.row, max_wait_seconds: 300}; };
  }, async open(t) {
    await cc(t, 'Resource guard'); const scope = t.page.locator('[data-resource-settings]'); return {scope, field: scope.locator('[data-setting=default_hold_seconds] input'), save: scope.locator('[data-settings-save]')};
  }, check: b => assert.deepEqual([b.default_hold_seconds, b.max_wait_seconds], [901, 300])},
  {name: 'recipe', newer: 'Recipe', kept: true, async mock(t, st) {
    const recipe = {name: 'inspect', version: 2, description: 'Inspect.', parameters: {}}; st.row = {recipe, origin: 'library', hash: 'a'.repeat(64), source: 'version = 2'};
    await fake(t).json('GET /api/projects/{project}/recipes', {recipes: [{...recipe, origin: 'library'}]}); await fake(t).json('GET /api/projects/{project}/recipes/schedules', []); await fake(t).json('GET /api/projects/{project}/recipes/references', {hosts: [], secrets: []});
    await fake(t).route(['GET /api/projects/{project}/recipes/{name}', 'PUT /api/projects/{project}/recipes/{name}'], r => { if (r.request().method() === 'PUT') st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, source: OTHER}; };
  }, async open(t) {
    await t.open({view: 'recipes'}); await H.pick(t, 'Recipe', /inspect/); const scope = t.page.locator('[data-recipes]'); await button(scope, 'Edit library recipe').click();
    const editor = scope.locator('section.panel', {has: t.page.getByRole('heading', {name: 'Edit library recipe'})}); return {scope: editor, field: editor.locator('textarea'), save: button(editor, 'Save recipe')};
  }, check: b => assert.equal(b.source, TYPED)},
  {name: 'price override', newer: 'Output', typed: '7', async mock(t, st) {
    st.row = {provider_id: PROVIDER.id, model_id: 'big', input: 1, output: 2, cache_read: null, cache_write: null, reasoning: null, free: false};
    await fake(t).json('GET /api/providers', [PROVIDER]); await fake(t).json('GET /api/pricing/lookup', {price: null, source: 'unknown', priced: false});
    await fake(t).route(['GET /api/pricing'], r => json(r, {fetched_at: at, last_error: null, providers_known: 1, models_known: 1, overrides: [st.row]}));
    await fake(t).route(['PUT /api/pricing/overrides'], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, output: 5}; };
  }, async open(t) {
    await t.open(); await t.go('stats'); const p = t.page.locator('[data-prices]'); await p.locator('[data-override]').getByRole('button', {name: 'Edit', exact: true}).click(); const scope = p.locator('[data-override-form]');
    return {scope, field: scope.locator('input[data-price=input]'), save: scope.locator('[data-override-save]')};
  }, check: b => assert.deepEqual([b.input, b.output], [7, 5])},
  {name: 'plugin configuration', newer: 'Region', async mock(t, st) {
    st.row = {manifest: {id: 'plug', name: 'Plug', version: '1.0.0', description: 'd', capabilities: ['storage'], scope: {type: 'global'}, settings: [{key: 'label', label: 'Label', kind: 'text'}, {key: 'region', label: 'Region', kind: 'text'}]},
      source: 'function setup() end', config: {label: 'old', region: 'eu'}, status: 'enabled', enabled: true, trusted: true, error: null, installed_at: at};
    await fake(t).json('GET /api/plugins/receipts', []);
    await fake(t).route(['GET /api/plugins', 'PUT /api/plugins/{id}/config'], r => { if (r.request().method() === 'PUT') { st.writes.push(r.request().postDataJSON().config); st.row = {...st.row, config: st.writes.at(-1)}; return json(r, st.row); } return json(r, [st.row]); });
    st.other = () => { st.row = {...st.row, config: {label: 'old', region: OTHER}}; };
  }, async open(t) {
    await t.open({view: 'plugins'}); await t.page.locator('[data-plugin=plug]').locator('summary', {hasText: 'Configuration'}).click(); const scope = t.page.locator('[data-plugin-settings=plug]');
    return {scope, field: scope.locator('[data-setting=label] input'), save: button(scope, 'Save configuration')};
  }, check: b => assert.deepEqual([b.label, b.region], [TYPED, OTHER])},
  {name: 'extension configuration', newer: 'Configuration', kept: true, typed: `{"instructions": "${TYPED}"}`, async mock(t, st) {
    st.row = {id: 'ext-1', kind: 'skill', name: 'Skill 1', source: 'manual', scope: 'user', status: 'enabled', trusted: true, config: {instructions: 'Old.'}, note: 'ok', installed_at: at};
    await fake(t).route(['GET /api/skills'], r => json(r, [st.row])); await fake(t).route(['PUT /api/extensions/{id}/config'], r => { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, config: st.writes.at(-1).config}; return json(r, st.row); });
    st.other = () => { st.row = {...st.row, config: {instructions: OTHER}}; };
  }, async open(t) {
    await t.open({view: 'skills'}); await t.page.locator('[data-rec="ext-1"]').getByRole('button', {name: 'Edit configuration'}).click(); const scope = t.page.locator('[data-config-form]');
    return {scope, field: scope.locator('[data-config-text]'), save: button(scope, 'Save configuration')};
  }, check: b => assert.equal(b.config.instructions, TYPED)},
  {name: 'paired messaging user', newer: 'Account role', click: true, async mock(t, st) {
    st.row = {id: 'peer-1', platform: 'discord', user: 'Sample account', allowed: false, role: 'viewer', preferences: {}};
    await fake(t).route(['GET /api/messaging'], r => json(r, {platforms: [{platform: 'discord', credentials: [{name: 'token', stored: true}], state: 'connected', paired_users: [st.row], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: {project_id: t.data.projectId}}]}));
    await fake(t).route(['PUT /api/messaging/{platform}/users/{user}'], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, role: 'operator'}; };
  }, async open(t) {
    await cc(t, 'Messaging'); const scope = t.page.locator('[data-messaging-user]'); return {scope, field: scope.getByLabel('Allow this account'), save: button(scope, 'Save user settings')};
  }, check: b => assert.deepEqual([b.allowed, b.role], [true, 'operator'])},
  {name: 'GitLab connection', role: 'operator', newer: 'Default branch', typed: 'GITLAB_WORK_TOKEN', async mock(t, st) {
    const F = fake(t); st.row = {project_id: t.data.projectId, gitlab_project: '42', token_var: 'GITLAB_TOKEN', account: 'ana', default_branch: 'main', updated_at: at};
    await F.json('GET /api/projects/{project}/forge/source', {github: null, connected: null}); await F.json('GET /api/projects/{project}/forge/links', []); await F.json('GET /api/forge/issues', {items: [], next: null}); await F.json('GET /api/forge/merge_requests', {items: [], next: null});
    await F.route(['GET /api/projects/{project}/forge', 'PUT /api/projects/{project}/forge'], r => { if (r.request().method() === 'PUT') st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, default_branch: 'release'}; };
  }, async open(t) {
    await t.open({view: 'gitlab'}); const scope = t.page.locator('[data-forge-connection]'); await button(scope, 'Edit settings').click(); return {scope, field: scope.locator('[data-token-input]'), save: scope.locator('[data-save-settings]')};
  }, check: b => assert.deepEqual([b.token_var, b.default_branch], ['GITLAB_WORK_TOKEN', 'release'])},
  {name: 'cited fact', newer: 'Cited events', async mock(t, st) {
    const base = '/api/projects/{project}/profiles/{profile}/event-memory', F = fake(t); st.row = {id: 'fact-1', text: 'Old fact.', citations: [1], status: 'accepted', stale_seq: null};
    await F.json('GET /api/projects/{project}/profiles', {profiles: [{id: 'general', name: 'general', archived: false}], schedules: []}); await F.json('GET /api/projects/{project}/profiles/{id}/user-model', {facts: [], jobs: [], auto_accept: false});
    await F.json(`GET ${base}`, {memory_mode: 'event_log', recording: {state: 'on'}, has_history: true}); await F.json(`GET ${base}/episodes`, []); await F.json(`GET ${base}/events`, {hits: [1, 2].map(seq => ({seq, kind: 'user', at, snippet: `Event ${seq}`})), truncated: false});
    await F.route([`GET ${base}/facts`], r => json(r, [st.row])); await F.route([`PUT ${base}/facts/{fact}`], r => { st.put(r); return json(r, st.row); });
    st.other = () => { st.row = {...st.row, citations: [1, 2]}; };
  }, async open(t) {
    await t.open({view: 'memory'}); const scope = t.page.locator('section[aria-labelledby=em-heading]'); await scope.getByText('Old fact.').waitFor(); await button(scope, 'Edit').click();
    return {scope, field: scope.getByLabel('Fact', {exact: true}), save: button(scope, 'Save fact')};
  }, check: b => assert.deepEqual([b.text, b.citations], [TYPED, [1, 2]])},
];

module.exports = suite('record-conflicts', [
  ...FORMS.map(f => ({...spec, name: `${f.name}: a newer record is shown first, the typed value stays, and the next press saves both`, fn: async t => {
    const st = {writes: [], put(r) { const b = r.request().postDataJSON(); st.writes.push(b); st.row = {...st.row, ...b}; }}, typed = f.typed ?? TYPED;
    await H.agentAuth(t, f.role ?? 'admin'); await f.mock(t, st); const {scope, field, save} = await f.open(t);
    await field.waitFor({timeout: 8000}); await show(field); await t.page.waitForTimeout(150);
    if (f.click) await field.click(); else await field.fill(typed);
    const alerts = await scope.locator('[role=alert]').count(); st.other(); const before = JSON.stringify(st.row); await save.click();
    const note = scope.locator('[data-edit-conflict]'); await note.waitFor({timeout: 5000}).catch(() => {});
    assert.equal(JSON.stringify(st.row), before, `the form wrote over the newer record: ${JSON.stringify(st.writes)}`); await note.waitFor();
    assert.equal(st.writes.length, f.refused ? 1 : 0); assert.equal(await note.locator(`[data-newer-field="${f.newer}"]`).getAttribute('data-kept'), String(!!f.kept));
    if (!f.click) assert.equal(await field.inputValue(), typed, 'the typed value was lost');
    assert.equal(await t.page.locator('.fail-banner').count(), 0, 'a second message is above the conflict'); assert.equal(await scope.locator('[role=alert]').count(), alerts, 'the form shows an error beside the note');
    assert.ok(await note.evaluate(e => e === document.activeElement), 'the focus did not move to the note'); await show(note); await noOverflow(t); await t.shot(`conflict-${f.name.toLowerCase().replaceAll(' ', '-')}-${t.vpName}.png`);
    const n = st.writes.length; await save.press('Enter'); for (let i = 0; i < 50 && st.writes.length === n; i++) await t.page.waitForTimeout(100);
    assert.equal(st.writes.length, n + 1, 'the next press did not save'); f.check(st.writes.at(-1)); await note.waitFor({state: 'detached', timeout: 5000});
  }})),
  {...spec, name: 'one switch of a stored record keeps the fields that changed meanwhile', viewports: ['desktop'], fn: async t => {
    const st = {writes: [], put(r) { const b = r.request().postDataJSON(); st.writes.push(b); st.row = {...st.row, ...b}; }}; await H.agentAuth(t, 'admin'); await providers(t, st); await cc(t, 'Providers');
    const off = button(t.page, 'Disable provider Main'); await off.waitFor(); st.row = {...st.row, endpoint: 'http://127.0.0.1:7/v1'}; await off.click(); await button(t.page, 'Enable provider Main').waitFor();
    assert.deepEqual([st.writes.length, st.writes[0].enabled, st.writes[0].endpoint], [1, false, 'http://127.0.0.1:7/v1']);
    let todo = {id: 'todo-1', project_id: t.data.projectId, text: 'Old text', done: false, plan_id: null, dependencies: [], created_at: at, updated_at: at}; const todos = [];
    await fake(t).route(['GET /api/knowledge/todos', 'POST /api/knowledge/todos'], r => { if (r.request().method() === 'GET') return json(r, [todo]); todos.push(r.request().postDataJSON()); todo = todos.at(-1); return json(r, todo); });
    await t.go('knowledge'); await t.page.getByRole('tab', {name: /^Todos/}).click(); const box = t.page.getByLabel('Old text'); await box.waitFor(); todo = {...todo, text: OTHER}; await box.click(); await t.page.getByLabel(OTHER).waitFor();
    assert.deepEqual([todos.length, todos[0].text, todos[0].done], [1, OTHER, true]);
  }},
  {...spec, name: 'a save without an answer that did arrive ends the edit and is not sent again', viewports: ['desktop'], fn: async t => {
    const f = FORMS.find(x => x.name === 'project note'), st = {writes: []}; await H.agentAuth(t, 'admin'); await f.mock(t, st);
    await fake(t).route(['POST /api/knowledge/notes'], r => { st.writes.push(r.request().postDataJSON()); st.row = {...st.writes.at(-1), revision: 'rev-9'}; return r.abort('connectionreset'); });
    const {scope, field, save} = await f.open(t); await field.fill(TYPED); await save.click(); await scope.getByRole('heading', {name: 'New note'}).waitFor({timeout: 5000}); assert.equal(st.writes.length, 1); assert.equal(await t.page.locator('.fail-banner').count(), 0);
  }},
  {...spec, name: 'price override: a reload of the list during an edit does not hide the newer record', fn: async t => {
    const f = FORMS.find(x => x.name === 'price override'), st = {writes: [], put(r) { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, ...st.writes.at(-1)}; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st);
    const {scope, field, save} = await f.open(t); await field.fill('7'); st.other(); await button(t.page.locator('[data-prices]'), 'Reload').click(); await t.page.locator('[data-prices] [data-override]').getByText(/Output \$5/).waitFor();
    await save.click(); const note = scope.locator('[data-edit-conflict]'); await note.waitFor({timeout: 5000}).catch(() => {}); assert.deepEqual(st.writes, [], 'the form wrote over the newer record'); assert.equal(await scope.locator('input[data-price=output]').inputValue(), '5');
    await save.click(); await scope.waitFor({state: 'detached'}); f.check(st.writes[0]);
  }},
  {...spec, name: 'profile: old rules without an order keep the old order, and the form names it', fn: async t => {
    const f = FORMS.find(x => x.name === 'profile'), st = {writes: [], put(r) { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, ...st.writes.at(-1)}; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st);
    st.row.permissions = {default: 'deny', rules: [{pattern: 'bash', permission: 'deny'}, {pattern: 'b*', permission: 'allow'}]};
    const {scope, field, save} = await f.open(t); await field.fill(TYPED); const order = scope.locator('[data-rule-order]');
    if (await order.count()) { assert.equal(await order.innerText(), 'An exact name wins, then the longest prefix.'); await show(order); await noOverflow(t); await t.shot(`profile-rule-order-${t.vpName}.png`); }
    await save.click(); await scope.waitFor({state: 'detached'}); assert.equal(st.writes[0].permissions.order, 'legacy', 'the rules changed their meaning');
  }},
  ...[
    // The controller stores the same record in its own form: sorted, trimmed, with a mask or with defaults.
    ['environment', async ({scope}) => { await button(scope, 'Add variable').click(); await scope.locator('form').getByLabel(/Variable \d+ name/).last().fill('AA'); await scope.locator('form').getByLabel(/^Setup/).fill(TYPED); },
      st => { st.row = {...st.row, variables: Object.fromEntries(Object.entries(st.row.variables).sort())}; }],
    ['provider request settings', async ({scope, field}) => { await field.fill('77'); for (const [i, name] of ['X-Z', 'X-A'].entries()) { await scope.locator('[data-hdr-add]').click(); await scope.locator(`[data-hdr-name="${i}"]`).fill(name); await scope.locator(`[data-hdr-value="${i}"]`).fill('1'); } },
      st => { st.row = {...st.row, headers: Object.fromEntries(Object.entries(st.row.headers).sort())}; }],
    ['plugin configuration', async ({field}) => field.fill(`  ${TYPED}  `), () => {}],
  ].map(([name, type, store]) => ({...spec, viewports: ['desktop'], name: `${name}: a save that arrived without an answer is complete, also when the controller stores it in another form`, fn: async t => {
    const f = FORMS.find(x => x.name === name), st = {writes: [], put(r) { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, ...st.writes.at(-1)}; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st);
    if (name === 'environment') st.row.variables = {Z: '1'};
    const op = {environment: 'PUT /api/projects/{project}/environments/{id}', 'provider request settings': 'PUT /api/providers/{id}', 'plugin configuration': 'PUT /api/plugins/{id}/config'}[name];
    await fake(t).route([op], r => { const b = r.request().postDataJSON(); st.writes.push(b); st.row = name === 'plugin configuration' ? {...st.row, config: b.config} : {...st.row, ...b}; store(st); return r.abort('connectionreset'); });
    const o = await f.open(t); await o.field.waitFor(); await type(o); await o.save.click(); for (let i = 0; i < 50 && !st.writes.length; i++) await t.page.waitForTimeout(100); await t.page.waitForTimeout(400);
    assert.equal(st.writes.length, 1); assert.equal(await t.page.locator('[data-edit-conflict]').count(), 0, 'a complete save is shown as not saved'); assert.equal(await t.page.locator('.fail-banner').count(), 0);
  }})),
  // The list of the page still has the record that another user deleted. The first press says so, the next one makes the record.
  ...[['model route', 'edit'], ['model route', 'new'], ['price override', 'edit'], ['price override', 'new'], ['ACP registration', 'edit']].map(([name, how]) => ({...spec, name: `${name} (${how} form): after "was deleted" the next press creates it`, fn: async t => {
    const f = FORMS.find(x => x.name === name), st = {writes: [], gone: false, put(r) { st.writes.push(r.request().postDataJSON()); st.gone = false; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st);
    const list = () => (st.gone ? [] : [st.row]);
    if (name === 'model route') await fake(t).route(['GET /api/model-routes'], r => json(r, list()));
    if (name === 'price override') await fake(t).route(['GET /api/pricing'], r => json(r, {fetched_at: at, last_error: null, providers_known: 1, models_known: 1, overrides: list()}));
    if (name === 'ACP registration') await fake(t).route(['GET /api/acp/agents'], r => json(r, list()));
    const {scope, field, save} = await f.open(t); let press = save;
    if (how === 'new' && name === 'model route') {
      await button(scope, 'Cancel').click(); await button(t.page, 'Add model route').click(); await H.pick(t, 'Agent this route is for', /Card worker/); await H.pick(t, 'Primary provider', /Main/); await scope.locator('[data-replace]').waitFor();
    } else if (how === 'new') {
      await button(scope, 'Cancel').click(); await t.page.locator('#pr-add').click(); await H.pick(t, 'Override provider', /Main/); await H.pick(t, 'Override model', /big/); await field.fill('7'); await scope.locator('input[data-price=output]').fill('8');
    } else if (f.click) await field.click(); else await field.fill(f.typed ?? TYPED);
    if (name === 'model route') press = scope.locator('button.primary');
    st.gone = true; await press.click(); const said = scope.getByText(/was deleted after you opened it/); await said.first().waitFor(); assert.deepEqual(st.writes, []);
    if (name === 'model route') { await scope.getByRole('button', {name: 'Save route'}).waitFor(); await show(said.first()); await noOverflow(t); await t.shot(`route-deleted-${how}-${t.vpName}.png`); }
    await press.press('Enter'); for (let i = 0; i < 30 && !st.writes.length; i++) await t.page.waitForTimeout(100); assert.equal(st.writes.length, 1, 'the next press did not create the record');
    await said.first().waitFor({state: 'detached', timeout: 5000}); if (name === 'model route') assert.equal(st.writes[0].key, 'worker');
  }})),
  {...spec, name: 'environment: an edited source keeps its own base when another user changed the base', viewports: ['desktop'], fn: async t => {
    const f = FORMS.find(x => x.name === 'environment'), st = {writes: [], put(r) { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, ...st.writes.at(-1)}; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st); st.row.image = 'alpine';
    const {scope, field, save} = await f.open(t); await field.waitFor(); await scope.locator('form select').first().selectOption('dockerfile'); st.row = {...st.row, image: 'debian'}; await save.click(); await scope.locator('[data-edit-conflict]').waitFor();
    assert.deepEqual([await scope.locator('form select').first().inputValue(), await scope.getByLabel('Dockerfile path').inputValue()], ['dockerfile', 'alpine'], 'the form mixes two bases');
  }},
  // Fields that only have a meaning together stay together: the value that the note promises is the value that the next press sends.
  ...[
    ['price override', () => {}, async ({scope}) => { await scope.locator('input[data-price=output]').fill('9'); }, st => { st.row = {...st.row, input: 0, output: 0, free: true}; },
      b => assert.deepEqual([b.free ?? false, b.input, b.output], [false, 1, 9])],
    ['price override', () => {}, async ({scope}) => { await scope.locator('[data-price-free]').check(); }, st => { st.row = {...st.row, cache_read: 2}; },
      b => assert.equal(b.free, true), 'price override (edited to free)', /replaces the newer [^.]*Cache read/],
    ['standing goal', () => {}, async ({scope}) => { await scope.getByLabel('Interval in seconds').fill('7200'); }, st => { st.row = {...st.row, schedule: {...st.row.schedule, kind: {type: 'daily', time: '06:00'}}}; },
      b => assert.deepEqual(b.kind, {type: 'interval', seconds: 7200})],
    ['profile', st => Object.assign(st.row, {agent: 'Keeper', auto_assign: true, assignment_rules: ['title:build']}), async ({scope}) => { await scope.getByLabel('Require a specialist for matching cards').check(); }, st => { st.row = {...st.row, auto_assign: false}; },
      b => assert.deepEqual([b.auto_assign, b.assignment_required], [true, true])]
  ].map(([name, start, edit, other, check, title = name, note = /./]) => ({...spec, name: `${title}: an edited part stays complete when another user changed the rest of it`, viewports: ['desktop'], fn: async t => {
    const f = FORMS.find(x => x.name === name), st = {writes: [], put(r) { st.writes.push(r.request().postDataJSON()); st.row = {...st.row, ...st.writes.at(-1)}; }}; await H.agentAuth(t, 'admin'); await f.mock(t, st); start(st);
    const form = await f.open(t); await form.field.waitFor(); await edit(form); other(st); await form.save.click(); await form.scope.locator('[data-edit-conflict]').waitFor();
    assert.match(await form.scope.locator('[data-edit-conflict]').innerText(), note); assert.equal(st.writes.length, 0, 'the first press wrote'); await form.save.click(); for (let i = 0; i < 50 && !st.writes.length; i++) await t.page.waitForTimeout(100);
    assert.equal(st.writes.length, 1); check(st.writes[0]);
  }}))
]);
