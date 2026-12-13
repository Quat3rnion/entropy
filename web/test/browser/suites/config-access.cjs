// 5.03 (audit 10caff9, t_9f6b5519): configuration controls follow the controller's route hints for anonymous (sign-in off),
// viewer, operator and admin; each blocked section gives the controller's reason once; a refused write keeps the safe input
// next to its field, shows the reason once (not also in the global banner) and never echoes a credential.
// The controller is MOCKED through the shared fake controller; the read-only pass writes nothing to the scratch controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'config-access');

const ROLES = [null, 'viewer', 'operator', 'admin'];
const at = '2026-01-01T00:00:00Z';
const BLOB = {algorithm: 'AES-256-GCM', nonce: 'bm9uY2U', ciphertext: 'Y2lwaGVy'};
const GEM = {id: 'prv-gem-1', name: 'Gemini key', kind: 'hosted', model: 'gemini-2.5-flash', endpoint: 'https://generativelanguage.googleapis.com', protocol: 'gemini', auth: {type: 'inline', secret: BLOB}, models: ['gemini-2.5-flash', 'capability:web_search'], enabled: true};
const MAIN = {id: 'prv-1111-aaaa', name: 'Main OpenAI', kind: 'hosted', protocol: 'openai', model: 'big-1', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, models: ['big-1'], enabled: true};
const ROUTE = {key: 'worker', project_id: null, primary: {provider_id: MAIN.id, model: 'big-1'}, fallbacks: []};
const ENDPOINT = 'https://mcp.acme.example/mcp';
const HTTP = {id: 'ext-mh', kind: 'mcp', name: 'Remote Server', source: 'mcp-registry:acme/remote', scope: 'user', status: 'enabled', trusted: true, installed_at: at, config: {url: ENDPOINT, env_names: ['ACME_TOKEN'], access: {}}, note: 'Reviewed by the owner'};
const PROFILES = [{id: 'general', name: 'general', archived: false}];
const label = role => role ?? 'anonymous';

// Sign-in on with a principal of this role (route hints come from the controller fixture), or sign-in off and nobody signed in.
const signedIn = (t, role) => fake(t.page).route(['GET /api/auth/state'], r => json(r, role
  ? {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}
  : {required: false, env_forced: false, has_users: true, principal: null, route_hints: null}));
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(300); };
const openCaps = async t => {
  const disclosure = t.page.locator('[data-caps-disclosure="prv-gem-1"]');
  if (await disclosure.count() && await disclosure.getAttribute('open') === null) await disclosure.locator('summary').click();
};
const reasons = async loc => ((await loc.textContent()) ?? '').match(/Needs the \w+ role/g)?.length ?? 0;
const banner = t => t.page.locator('.fail-banner');
const noOverflow = async t => assert.ok((await t.page.evaluate(() => document.documentElement.scrollWidth)) <= t.vp.width, 'the page scrolls sideways');
const describedBy = async (input, text) => {
  const ids = (await input.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
  const texts = await Promise.all(ids.map(id => input.page().locator(`[id="${id}"]`).textContent().catch(() => '')));
  assert.ok(texts.some(x => x?.includes(text)), `the field is not described by "${text}": ${JSON.stringify(texts)}`);
};

function fakeProviders(t, {putFail = ''} = {}) {
  const st = {list: [JSON.parse(JSON.stringify(GEM)), JSON.parse(JSON.stringify(MAIN))], puts: [], putFail};
  fake(t.page).route(['GET /api/providers', 'GET /api/providers/presets', 'GET /api/providers/presets/oauth', 'PUT /api/providers/{id}', 'GET /api/providers/{id}/auth', 'GET /api/concurrency', 'GET /api/providers/oauth/settings'], async r => {
    const req = r.request(), u = new URL(req.url()), parts = u.pathname.split('/').filter(Boolean).slice(2);
    if (u.pathname === '/api/concurrency') return json(r, []);
    if (!parts.length) return json(r, st.list);
    if (parts[0] === 'presets') return json(r, []);
    if (parts[0] === 'oauth') return json(r, {allow_claude: false, apps: {}});
    if (parts[1] === 'auth') return json(r, {status: 'present'});
    if (req.method() === 'PUT') { const body = req.postDataJSON(); st.puts.push(body); if (st.putFail) return json(r, {error: st.putFail}, 400); st.list = st.list.map(p => p.id === parts[0] ? body : p); return json(r, body); }
    return r.continue();
  });
  return st;
}
function fakeRoutes(t, {failPost = ''} = {}) {
  const st = {list: [JSON.parse(JSON.stringify(ROUTE))], posts: []};
  fake(t.page).route(['GET /api/model-routes', 'POST /api/model-routes', 'DELETE /api/model-routes/{key}'], async r => {
    const req = r.request();
    if (req.method() === 'GET') return json(r, st.list);
    if (req.method() === 'POST') { const body = req.postDataJSON(); st.posts.push(body); if (failPost) return json(r, {error: failPost}, 400); return json(r, body, 201); }
    return json(r, {error: 'route is in use'}, 400);
  });
  fake(t.page).route(['GET /api/agents', 'GET /api/agents/definitions/global', 'GET /api/agents/global'], r => {
    const path = new URL(r.request().url()).pathname;
    const orch = {name: 'orchestrator', soul_md: '# Orchestrator', system_prompt: 'You coordinate.', model: '', tool_allow: [], scope: 'global'};
    if (path === '/api/agents') return json(r, {agents: [{name: 'worker', soul_md: '# worker', system_prompt: 'You work.', model: '', tool_allow: [], scope: 'global'}], global: orch});
    if (path === '/api/agents/global') return json(r, {...orch, is_default: true});
    return json(r, [{name: 'worker', soul_md: '# worker', system_prompt: 'You work.', model: '', tool_allow: [], scope: 'global'}]);
  });
  return st;
}
function fakeNaming(t, {putFail = ''} = {}) {
  const st = {puts: []};
  fake(t.page).route(['GET /api/settings/session-naming', 'PUT /api/settings/session-naming'], r => {
    if (r.request().method() === 'PUT') { st.puts.push(r.request().postDataJSON()); if (putFail) return json(r, {error: putFail}, 400); }
    return json(r, {model: null});
  });
  fake(t.page).route(['GET /api/projects/{project}/settings'], r => json(r, {auto_triage: true, auto_review_profile: null, session_naming_enabled: true}));
  return st;
}
function fakeSecret(t, {state = 'active', putFail = ''} = {}) {
  const st = {calls: []};
  const status = () => state === 'none'
    ? {present: false, state: null, header: null, endpoint: null, scope: null, stale: false, created_at: null, updated_at: null}
    : {present: true, state: 'active', header: 'Authorization', endpoint: ENDPOINT, scope: 'user', stale: false, created_at: at, updated_at: at};
  fake(t.page).route(['GET /api/mcp'], r => json(r, [HTTP]), {url: /\/api\/mcp$/});
  fake(t.page).route(['GET /api/mcp/{id}/secret', 'PUT /api/mcp/{id}/secret'], r => {
    const req = r.request(); st.calls.push({m: req.method(), body: req.postData() ? req.postDataJSON() : null});
    if (req.method() === 'PUT' && putFail) return json(r, {error: putFail}, 400);
    return json(r, status());
  });
  return st;
}
function fakeUpkeep(t, {putFail = '', sourceFail = ''} = {}) {
  const st = {puts: [], sources: []};
  fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: PROFILES, schedules: []}), {url: '**/api/projects/*/profiles'});
  fake(t.page).route(['GET /api/sessions'], r => json(r, []), {url: /\/api\/sessions\?project=/});
  fake(t.page).route(['GET /api/projects/{project}/profiles/{id}/user-model', 'PUT /api/projects/{project}/profiles/{id}/user-model'], r => {
    if (r.request().method() === 'PUT') { st.puts.push(r.request().postDataJSON()); if (putFail) return json(r, {error: putFail}, 400); st.auto = r.request().postDataJSON().auto_accept; }
    return json(r, {facts: [], jobs: [], auto_accept: !!st.auto});
  }, {url: '**/profiles/general/user-model'});
  fake(t.page).route(['GET /api/projects/{project}/skills-hub'], r => json(r, {sources: [], catalogue: [], installed: [], proposals: [], jobs: []}), {url: '**/api/projects/*/skills-hub'});
  fake(t.page).route(['POST /api/projects/{project}/skills-hub/sources'], r => { st.sources.push(r.request().postDataJSON()); return json(r, {error: sourceFail || 'Select an absolute local directory.'}, 400); }, {url: '**/skills-hub/sources'});
  return st;
}

module.exports = suite('config-access', [
  {name: '5.03 matrix: Providers capabilities and Model routes follow the role for anonymous, viewer, operator and admin, with one reason per section', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    for (const role of ROLES) {
      await signedIn(t, role); fakeProviders(t); fakeRoutes(t);
      const blocked = role === 'viewer' || role === 'operator';
      await cc(t, 'Providers');
      await openCaps(t); const caps = t.page.locator('[data-caps="prv-gem-1"]'); await caps.waitFor();
      for (const box of await caps.locator('[data-cap] input').all()) assert.equal(await box.isDisabled(), blocked, `${label(role)}: a capability box enabled=${!blocked} expected`);
      assert.equal(await caps.locator('[data-caps-save]').isDisabled(), true, 'save is enabled with no change');
      assert.equal(await reasons(caps), blocked ? 1 : 0, `${label(role)}: capability reasons`);
      await cc(t, 'Agents');
      const mr = t.page.locator('section[aria-labelledby=mr-h]'); await mr.locator('[data-route=worker]').waitFor();
      assert.equal(await mr.getByRole('button', {name: 'Edit the route for worker'}).isDisabled(), blocked, `${label(role)}: Edit`);
      assert.equal(await mr.getByRole('button', {name: 'Delete'}).isDisabled(), blocked, `${label(role)}: Delete`);
      assert.equal(await mr.getByRole('button', {name: 'Add model route'}).isDisabled(), blocked, `${label(role)}: Add`);
      assert.equal(await reasons(mr), blocked ? 1 : 0, `${label(role)}: route reasons`);
      if (role === 'operator') await t.shot('config-access-routes-operator.png');
    }
  }},
  {name: '5.03 matrix: Session naming, MCP credential binding, Operator facts and Skills Hub follow the role, with one reason per section', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    for (const role of ROLES) {
      await signedIn(t, role); fakeNaming(t); fakeSecret(t); fakeUpkeep(t); fakeProviders(t);
      const adminOnly = role === 'viewer' || role === 'operator';
      await cc(t, 'Session naming');
      const naming = t.page.locator('section[aria-labelledby=naming-heading]'); await naming.getByLabel('Name new chats and sessions automatically').waitFor();
      assert.equal(await naming.getByLabel('Name new chats and sessions automatically').isDisabled(), adminOnly, `${label(role)}: naming toggle`);
      assert.equal(await reasons(naming), adminOnly ? 1 : 0, `${label(role)}: naming reasons`);
      assert.equal(await naming.getByText(/Only admins/).count(), 0, 'a fixed role text repeats the controller reason');
      const project = t.page.locator('section[aria-labelledby=naming-project]');
      assert.equal(await project.getByLabel('Use automatic names in this project').isDisabled(), adminOnly, `${label(role)}: project toggle`);
      assert.equal(await reasons(project), adminOnly ? 1 : 0, `${label(role)}: project reasons`);

      await t.go('mcp');
      const d = t.page.locator('[data-rec="ext-mh"] [data-cred]'); await d.locator('summary').click(); await d.locator('[data-cred-state="active"]').waitFor();
      assert.equal(await d.getByRole('button', {name: 'Rotate value'}).isDisabled(), adminOnly, `${label(role)}: Rotate`);
      assert.equal(await d.getByRole('button', {name: 'Remove binding'}).isDisabled(), adminOnly, `${label(role)}: Remove`);
      assert.equal(await reasons(d), adminOnly ? 1 : 0, `${label(role)}: binding reasons`);

      const viewer = role === 'viewer';
      await t.go('memory');
      const facts = t.page.locator('[data-user-model]'); await facts.waitFor();
      if (viewer) await facts.locator('[data-role-reason]').waitFor(); else await facts.getByLabel('Automatically accept new facts for this profile').waitFor();
      assert.equal(await reasons(facts), viewer ? 1 : 0, `${label(role)}: facts reasons`);
      await t.go('skills'); await t.page.getByRole('tab', {name: 'Skills Hub', exact: true}).click();
      const hub = t.page.locator('[data-skills-hub]'); await hub.waitFor();
      if (viewer) await hub.locator('[data-role-reason]').waitFor(); else await hub.getByText(/Catalogue sources/).waitFor();
      assert.equal(await reasons(hub), viewer ? 1 : 0, `${label(role)}: hub reasons`);
    }
  }},
  {name: '5.03 refusal: capabilities, naming and model route refusals show the controller reason once beside the control and keep the choices', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'admin'); fakeProviders(t, {putFail: 'models must be a list'}); const rt = fakeRoutes(t, {failPost: 'invalid route: provider is not configured'});
    await cc(t, 'Providers');
    await openCaps(t); const caps = t.page.locator('[data-caps="prv-gem-1"]'); await caps.locator('[data-cap="image_generate"] input').check(); await caps.locator('[data-caps-save]').click();
    await caps.locator('[data-caps-error]').waitFor();
    assert.equal(await banner(t).count(), 0, 'the capability refusal is also in the global banner');
    assert.ok(await caps.locator('[data-cap="image_generate"] input').isChecked(), 'the choice was lost');
    await describedBy(caps.locator('[data-caps-save]'), 'models must be a list');

    await cc(t, 'Agents');
    await t.page.getByRole('button', {name: 'Edit the route for worker'}).click();
    const form = t.page.locator('#mr-form'); await form.getByRole('button', {name: 'Save changes'}).click();
    await form.locator('[data-route-error]').waitFor();
    assert.match(await form.locator('[data-route-error]').innerText(), /provider is not configured/);
    assert.equal(await banner(t).count(), 0, 'the route refusal is also in the global banner');
    assert.equal(rt.posts.length, 1); assert.equal(await form.count(), 1, 'the form closed on a refusal');
    await noOverflow(t); await t.shot(`config-access-route-refused-${t.vpName}.png`);
  }},
  {name: '5.03 refusal: a refused naming save is said once inline', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'admin'); fakeProviders(t); const st = fakeNaming(t, {putFail: 'naming provider is disabled'});
    await cc(t, 'Session naming');
    const naming = t.page.locator('section[aria-labelledby=naming-heading]');
    await naming.getByLabel('Name new chats and sessions automatically').check();
    const provider = t.combo('Naming provider'); await provider.fill('Main'); await t.page.getByRole('option', {name: /Main OpenAI/}).waitFor(); await provider.press('Enter');
    const model = t.combo('Naming model'); await model.fill('big'); await t.page.getByRole('option', {name: /big-1/}).waitFor(); await model.press('Enter');
    await naming.getByRole('button', {name: 'Save naming model'}).click();
    await naming.getByText('naming provider is disabled').waitFor();
    assert.equal(st.puts.length, 1); assert.equal(await banner(t).count(), 0, 'the naming refusal is also in the global banner');
    assert.ok(await naming.getByLabel('Name new chats and sessions automatically').isChecked(), 'the choice was lost');
  }},
  {name: '5.03 refusal: a refused MCP binding keeps the header, wipes the value and never shows it', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'admin'); const st = fakeSecret(t, {state: 'none', putFail: 'this MCP server already has a credential binding; rotate it instead'});
    await t.open({view: 'mcp'});
    const d = t.page.locator('[data-rec="ext-mh"] [data-cred]'); await d.locator('summary').click();
    await d.getByRole('button', {name: 'Set credential binding'}).click();
    const form = d.getByRole('form', {name: /Set credential binding for/});
    await form.getByLabel('Header name').fill('Host');
    await form.locator('input[type=password]').pressSequentially('s3cret-token');
    await form.locator('input[type=password]').press('Enter');
    await d.locator('[data-cred-error]').waitFor();
    assert.deepEqual(st.calls.filter(c => c.m === 'PUT').map(c => c.body), [{header: 'Host', value: 's3cret-token'}]);
    assert.equal(await form.getByLabel('Header name').inputValue(), 'Host', 'the refused header was dropped');
    assert.equal(await form.locator('input[type=password]').inputValue(), '', 'the refused value stays in the box');
    assert.ok(!(await t.page.locator('body').innerText()).includes('s3cret-token'), 'the value is shown');
    await describedBy(form.getByLabel('Header name'), 'this MCP server already has a credential binding; rotate it instead');
    await noOverflow(t); await t.shot(`config-access-mcp-refused-${t.vpName}.png`);
    await d.getByRole('button', {name: 'Refresh binding status'}).click();
    await form.getByLabel('Header name').waitFor();
    assert.equal(await form.getByLabel('Header name').inputValue(), 'Host');
    await fake(t.page).route(['PUT /api/mcp/{id}/secret'], r => json(r, {error: 'Refused ' + r.request().postDataJSON().value}, 400));
    await form.locator('input[type=password]').fill('plain-fixture-value');
    await form.locator('input[type=password]').press('Enter');
    await d.locator('[data-cred-error]').waitFor();
    assert.ok(!(await t.page.locator('body').innerText()).includes('plain-fixture-value'), 'a reflected secret is shown');
    assert.equal(await form.locator('input[type=password]').inputValue(), '');
  }},
  {name: '5.03 Operator facts: automatic acceptance is explained and confirmed before it is saved', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'operator'); const st = fakeUpkeep(t);
    await t.open({view: 'memory'});
    const facts = t.page.locator('[data-user-model]');
    const box = facts.getByLabel('Automatically accept new facts for this profile'); await box.waitFor();
    await box.check();
    await facts.locator('[data-auto-accept-confirm]').waitFor();
    assert.match(await facts.locator('[data-auto-accept-confirm]').innerText(), /accepted immediately[\s\S]*without review/);
    assert.equal(st.puts.length, 0, 'auto-accept was saved before confirmation');
    await noOverflow(t); await t.shot(`config-access-auto-accept-${t.vpName}.png`);
    await facts.getByRole('button', {name: 'Turn on automatic acceptance'}).click();
    await t.page.waitForFunction(() => !document.querySelector('[data-auto-accept-confirm]'));
    assert.deepEqual(st.puts, [{auto_accept: true}]);
    assert.ok(await box.isChecked());
  }},
  {name: '5.03 Skills Hub: a refused source keeps the location beside its error; a Git URL with a credential is refused in the browser and never sent or shown', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'operator'); const st = fakeUpkeep(t);
    await t.open({view: 'skills'}); await t.page.getByRole('tab', {name: 'Skills Hub', exact: true}).click();
    const hub = t.page.locator('[data-skills-hub]'); await hub.getByText(/Catalogue sources/).click();
    const where = hub.getByLabel('Absolute path on the controller');
    await where.fill('/srv/skills-missing'); await hub.getByRole('button', {name: 'Add source'}).click();
    await hub.locator('[data-source-error]').waitFor();
    assert.equal(await where.inputValue(), '/srv/skills-missing', 'the refused location was cleared');
    assert.equal(await banner(t).count(), 0, 'the source refusal is also in the global banner');
    await describedBy(where, 'Select an absolute local directory.');
    await hub.getByLabel('Source type').selectOption('git');
    const url = hub.getByLabel('Git repository URL');
    await url.fill('https://user:ghp_tok3nvalue12345@git.example/team/skills.git');
    await hub.getByRole('button', {name: 'Add source'}).click();
    await hub.locator('[data-source-error]').filter({hasText: /user name or password/}).waitFor();
    assert.equal(st.sources.length, 1, 'a URL with a credential was sent');
    assert.ok(!(await hub.innerText()).includes('ghp_tok3nvalue12345'), 'the credential is echoed');
    assert.equal(await url.getAttribute('aria-invalid'), 'true');
  }}
]);
