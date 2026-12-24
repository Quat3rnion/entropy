// Control Center review fixes (t_07d4e1b4): role gating, read-only agents, explicit saves, form hints and narrow tables.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'cc-fixes');
const {json} = require('./_shared.cjs');
const {roles} = require('../../../../target/entropy-contracts/controller-route-hints.json');

const nav = t => t.page.getByRole('navigation', {name: 'Control Center sections'});
const cc = async (t, name) => { await t.open({view: 'settings'}); await nav(t).getByRole('button', {name, exact: true}).click(); await t.page.waitForTimeout(250); };
const panel = t => t.page.locator('#cc-panel');
const signedIn = (t, role, required = true) => fake(t.page).route(['GET /api/auth/state'], r => json(r, {
  required, env_forced: false, has_users: true, principal: {id: role, name: role, role}, route_hints: roles[role].hints}));
const noOverflow = async t => assert.ok((await t.page.evaluate(() => document.documentElement.scrollWidth)) <= t.vp.width, 'the page scrolls sideways');

const PROVIDERS = [
  {id: 'prv-1111-aaaa', name: 'Hosted main', kind: 'hosted', model: 'big-1', endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, enabled: true, models: ['big-1']},
  {id: 'prv-2222-bbbb', name: 'Mystery sign-in', kind: 'hosted', model: '', endpoint: 'https://vendor.example/v1', auth: {type: 'oauth'}, enabled: true, models: []}
];
function fakeProviders(t) {
  fake(t.page).route(['GET /api/providers'], r => json(r, PROVIDERS));
  fake(t.page).route(['GET /api/providers/{id}/auth'], r => json(r, {status: 'present'}));
  fake(t.page).route(['GET /api/concurrency'], r => json(r, []));
  fake(t.page).route(['GET /api/providers/presets/oauth'], r => json(r, [{id: 'gemini-cli', name: 'Gemini CLI', kind: 'gemini', base_url: 'https://g.example', auth: {type: 'oauth'}, verified: true, sign_in: {method: 'browser'}}]), {url: /\/api\/providers\/presets\/oauth$/});
  fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {allow_claude: false, apps: {}}));
}

module.exports = suite('cc-fixes', [
  {name: 'Control Center workspace: find settings by task, identify scope and return to search', viewports: ['desktop', 'laptop', 'mobile'], needs: ['project'], fn: async t => {
    await signedIn(t, 'operator');
    await t.open({view: 'settings'});
    await panel(t).getByRole('heading', {name: 'Controller health'}).waitFor();
    await t.shot(`center-${t.vpName}.png`);
    const thresholds = panel(t).getByText('Polling and warning thresholds');
    await thresholds.press('Enter');
    assert.ok(await panel(t).getByText('Thresholds', {exact: true}).isVisible());
    await thresholds.press('Space');
    assert.ok(await panel(t).getByText('Thresholds', {exact: true}).isHidden());
    await nav(t).getByRole('button', {name: 'Display', exact: true}).click();
    await panel(t).locator('[data-theme-now]').waitFor();
    await t.shot(`display-${t.vpName}.png`);
    const search = nav(t).getByRole('searchbox');
    await search.fill('theme density');
    await t.shot(`find-${t.vpName}.png`);
    assert.equal(await nav(t).locator('.group button').count(), 1);
    await search.press('Enter');
    assert.match(await panel(t).locator('[data-cc-context]').innerText(), /Browser only/);
    await panel(t).getByRole('button', {name: 'Find setting'}).press('Enter');
    assert.ok(await search.evaluate(e => e === document.activeElement));
    await search.press('Escape');
    assert.equal(await nav(t).locator('.group').count(), 4);
    await search.fill('password');
    await search.press('Enter');
    await panel(t).locator('[data-access]').waitFor();
    assert.match(await panel(t).locator('[data-cc-context]').innerText(), /Global[\s\S]*operator/i);
    await search.fill('run budget');
    await search.press('Enter');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'run-budget-settings');
    await t.page.keyboard.press('Tab');
    assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('aria-label')), 'About the run budget');
    await search.fill('repository map');
    await search.press('Enter');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'repo-map-settings');
    if (t.vp.width <= 760) await t.openRail();
    await t.page.getByRole('group', {name: 'Theme', exact: true}).last().getByRole('button', {name: 'Light'}).click();
    if (t.vp.width <= 760) {
      await t.page.keyboard.press('Escape');
      await t.page.locator('.rail').waitFor({state: 'hidden'});
    }
    await search.fill('display');
    await search.press('Enter');
    await panel(t).locator('[data-theme-now]').waitFor();
    assert.equal(await t.page.evaluate(() => document.documentElement.dataset.theme), 'light');
    await t.shot(`display-light-${t.vpName}.png`);
    await noOverflow(t);
  }},
  {name: 'CC-3: an Operator with sign-in on sees provider Edit, Enable, Test and Refresh models disabled with the reason; an Admin can use them', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    for (const role of ['operator', 'admin']) {
      await signedIn(t, role); fakeProviders(t); await cc(t, 'Providers');
      const card = t.page.locator('[data-provider="prv-1111-aaaa"]'); await card.waitFor();
      for (const name of ['Edit provider Hosted main', 'Disable provider Hosted main', 'Test provider Hosted main', 'Refresh the models of Hosted main'])
        assert.equal(await card.getByRole('button', {name}).isDisabled(), role === 'operator', `${role}: ${name}`);
      assert.equal(await card.locator('[data-role-need=admin]').count() > 0, role === 'operator');
    }
  }},
  {name: 'CC-8: Sign in again on a provider without a reported preset shows an error and never opens another vendor', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await signedIn(t, 'admin'); fakeProviders(t); await cc(t, 'Providers');
    await t.page.getByRole('button', {name: 'Sign in to Mystery sign-in again'}).click();
    const signIn = t.page.locator('#provider-sign-in'); await signIn.waitFor();
    assert.match(await signIn.getByRole('alert').innerText(), /did not report the sign-in preset of Mystery sign-in/);
    assert.equal(await signIn.getByRole('button', {name: /Start sign-in/}).count(), 0, 'a sign-in can start with a guessed preset');
    assert.ok(!(await signIn.innerText()).includes('Gemini'), 'the panel fell back to the Gemini preset');
  }},
  {name: 'CC-4: the schedule Enable/Disable button needs the Admin role like Run now and Delete', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const later = new Date(Date.now() + 3600e3).toISOString();
    await signedIn(t, 'operator');
    fake(t.page).route(['GET /api/schedules'], r => json(r, [{id: 'sch-00000001-aaaa', card_id: 'card-X', project_id: t.data.projectId, target: {type: 'card', id: 'card-X'}, kind: {type: 'interval', seconds: 3600}, enabled: true, next_at: later, last_at: null}]));
    await cc(t, 'Schedules');
    const btn = panel(t).getByRole('button', {name: /^Disable the schedule/}); await btn.waitFor();
    assert.ok(await btn.isDisabled(), 'an Operator can toggle a schedule');
  }},
  {name: 'CC-10: the General profile settings save only with Save, and a memory mode change asks for confirmation', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const project = t.data.projectId, path = `/api/projects/${project}/profiles`, puts = [];
    const base = {archived: false, description: '', avatar: '', agent: null, skill_ids: [], secret_refs: [], schedules: []};
    const general = {...base, id: 'general', name: 'general', memory_mode: 'classic', context_mode: 'compaction', turn_meter: false, permissions: {default: 'deny', rules: [], order: 'last_match'}};
    await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [general], schedules: []}), {url: `**${path}`});
    await fake(t.page).route(['GET /api/projects/{project}/profiles/choices'], r => json(r, {agents: [], orchestrator: 'orchestrator', skills: [], secret_refs: []}), {url: `**${path}/choices`});
    await fake(t.page).route(['PUT /api/projects/{project}/profiles/{profile}/event-memory/mode'], r => { const b = r.request().postDataJSON(); puts.push(['mode', b]); general.memory_mode = b.memory_mode; return json(r, {memory_mode: b.memory_mode, recording: {state: 'on'}, has_history: false}); }, {url: `**${path}/general/event-memory/mode`});
    await fake(t.page).route(['PUT /api/projects/{project}/profiles/general/harness'], r => { const b = r.request().postDataJSON(); puts.push(['harness', b]); Object.assign(general, b); return json(r, {context_mode: general.context_mode, turn_meter: general.turn_meter}); }, {url: `**${path}/general/harness`});
    await cc(t, 'Profiles');
    const form = t.page.getByRole('form', {name: 'General profile settings'}); await form.waitFor();
    await form.getByLabel('Context mode').selectOption('self_managed'); await t.page.waitForTimeout(300);
    assert.deepEqual(puts, [], 'a select change saved at once');
    await form.getByRole('button', {name: 'Save general settings'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-general-settings] .faint').length === 0);
    assert.deepEqual(puts, [['harness', {context_mode: 'self_managed', turn_meter: false}]]);
    await form.getByLabel('Memory mode').selectOption('event_log'); await form.locator('[data-memory-warn]').waitFor();
    const save = form.getByRole('button', {name: 'Save general settings'}); await save.click();
    assert.equal(puts.length, 1, 'the memory mode changed without confirmation');
    await form.getByRole('button', {name: 'Confirm: change the memory mode'}).click(); await t.page.waitForTimeout(400);
    assert.deepEqual(puts.at(-1), ['mode', {memory_mode: 'event_log'}]);
    await t.shot(`cc-profiles-general-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'General profile: a memory mode that was saved without an answer is not shown as the change of another user', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const path = `/api/projects/${t.data.projectId}/profiles`, puts = [];
    const general = {archived: false, description: '', avatar: '', agent: null, skill_ids: [], secret_refs: [], schedules: [], id: 'general', name: 'general', memory_mode: 'classic', context_mode: 'compaction', turn_meter: false, permissions: {default: 'deny', rules: [], order: 'last_match'}};
    await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [general], schedules: []}), {url: `**${path}`});
    await fake(t.page).route(['GET /api/projects/{project}/profiles/choices'], r => json(r, {agents: [], orchestrator: 'orchestrator', skills: [], secret_refs: []}), {url: `**${path}/choices`});
    await fake(t.page).route(['PUT /api/projects/{project}/profiles/{profile}/event-memory/mode'], r => { general.memory_mode = r.request().postDataJSON().memory_mode; return r.abort('connectionreset'); }, {url: `**${path}/general/event-memory/mode`});
    await fake(t.page).route(['PUT /api/projects/{project}/profiles/general/harness'], r => { const b = r.request().postDataJSON(); puts.push(b); Object.assign(general, b); return json(r, {context_mode: general.context_mode, turn_meter: general.turn_meter}); }, {url: `**${path}/general/harness`});
    await cc(t, 'Profiles');
    const form = t.page.getByRole('form', {name: 'General profile settings'}), confirm = form.getByRole('button', {name: 'Confirm: change the memory mode'}); await form.waitFor();
    await form.getByLabel('Memory mode').selectOption('event_log'); await form.getByLabel('Context mode').selectOption('self_managed');
    await form.getByRole('button', {name: 'Save general settings'}).click(); await confirm.click(); await t.page.getByText(/Result not known/).first().waitFor(); await t.page.waitForTimeout(500);
    await form.getByRole('button', {name: 'Save general settings'}).click(); if (await confirm.isVisible()) await confirm.click();
    for (let i = 0; i < 50 && !puts.length; i++) await t.page.waitForTimeout(100);
    assert.equal(await form.locator('[data-edit-conflict]').count(), 0, 'the own save is shown as the change of another user');
    assert.deepEqual(puts, [{context_mode: 'self_managed', turn_meter: false}]);
  }},
  {name: 'CC-13, CC-14, CC-15: the environment form has a heading, hides Create while open, starts with a neutral hint, and shows the image size in units', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const base = `**/api/projects/${t.data.projectId}/environment`;
    await signedIn(t, 'admin');
    await fake(t.page).route(['GET /api/projects/{project}/environments'], r => json(r, [{id: 'env-1', name: 'Rust toolchain', image: 'alpine:3.23', setup: 'true', build: {state: 'ready', revision: 'b'.repeat(64), log: '', size: 3456789012}, last_used: null}]), {url: `${base}s`});
    await fake(t.page).route(['GET /api/projects/{project}/environments/secret-refs'], r => json(r, []), {url: `${base}s/secret-refs`});
    await fake(t.page).route(['GET /api/projects/{project}/environment'], r => json(r, {environment_id: null}), {url: base});
    await cc(t, 'Environments');
    assert.match(await panel(t).locator('[data-image-size]').innerText(), /^3\.5\s?GB$/);
    await panel(t).getByRole('button', {name: 'Create environment'}).click();
    const form = panel(t).locator('[data-env-form]'); await form.waitFor();
    assert.equal(await form.getByRole('heading', {level: 3}).innerText(), 'Create environment');
    assert.equal(await panel(t).getByRole('button', {name: 'Create environment'}).count(), 0, 'Create stays visible while the form is open');
    const hint = form.locator('[data-problem]'); assert.ok(!(await hint.evaluate(e => e.classList.contains('bad-t'))), 'the form opens with an error');
    await form.getByLabel('Environment name').fill('x'); await form.getByLabel('Environment name').fill('');
    assert.ok(await hint.evaluate(e => e.classList.contains('bad-t')), 'a touched empty name is not marked');
    await t.shot(`cc-env-form-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'CC-16: Messaging Connect sits on the field baseline and says why it is disabled', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).json('GET /api/messaging', {platforms: [{platform: 'discord', credentials: [{name: 'token', stored: false}], state: 'disconnected', paired_users: [], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: null}]});
    await cc(t, 'Messaging');
    const why = t.page.locator('[data-connect-why]'); await why.waitFor();
    assert.match(await why.innerText(), /Not ready: Choose the messaging project\./);
    const pos = await t.page.evaluate(() => { const b = [...document.querySelectorAll('.connect-row button')].find(x => x.textContent.trim() === 'Connect').getBoundingClientRect(); const i = document.querySelector('.connect-project .combo-box').getBoundingClientRect(); return {bt: b.top, b: b.bottom, i: i.bottom}; });
    // Same row: Connect ends on the field's bottom edge. Wrapped (narrow screens): Connect is fully below the field, never between label and field.
    assert.ok(Math.abs(pos.b - pos.i) <= 2 || pos.bt >= pos.i, `Connect is not aligned with the field (${JSON.stringify(pos)})`);
    await t.shot(`cc-messaging-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'CC-9: at 1024 px the Runtime table shows every column without sideways scrolling', viewports: ['tablet'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await cc(t, 'Runtime');
    const wrap = t.page.locator('.rt-wrap'); await wrap.waitFor();
    assert.ok(await wrap.evaluate(e => e.scrollWidth <= e.clientWidth + 1), 'the Runtime table still scrolls sideways at 1024 px');
    await t.shot('cc-runtime-tablet.png');
  }},
  {name: 'CC-7: an Owner changes the role of an existing user without setting a password', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const posts = [], changes = [], owner = {id: 'pri-0', name: 'owner-ana', role: 'owner'}, bo = {id: 'pri-1', name: 'bo', role: 'viewer'};
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: false, env_forced: false, has_users: true, principal: owner, route_hints: roles.owner.hints}));
    await fake(t.page).route(['GET /api/auth/users'], r => json(r, [owner, bo]));
    await fake(t.page).route(['PATCH /api/auth/users/{name}/role'], r => {
      const body = r.request().postDataJSON();
      changes.push({name: r.params.name, body});
      if (r.params.name === owner.name) return json(r, {error: 'The last Owner cannot change to a lower role.'}, 409);
      bo.role = body.role;
      return json(r, bo);
    });
    fake(t.page).route(['POST /api/auth/password'], r => { const b = r.request().postDataJSON(); posts.push(b); return json(r, {id: 'pri-1', name: b.name, role: b.role}); });
    await cc(t, 'Access');
    await t.page.locator('[data-user="bo"]').getByRole('button', {name: 'Change the role or password of bo'}).click();
    const panelEl = t.page.locator('section[aria-labelledby="au-h"]');
    const f = t.page.getByRole('form', {name: 'Change the role of bo'}), pw = t.page.getByRole('form', {name: 'Set a new password for bo'});
    assert.equal(await panelEl.getByRole('group', {name: 'User'}).locator('[aria-pressed=true]').innerText(), 'Existing user');
    assert.match(await panelEl.locator('[data-auth-current]').innerText(), /Current role: viewer/);
    assert.equal(await panelEl.getByLabel(/^User name/).count(), 0, 'a typed name field is shown for an existing user');
    await f.getByRole('button', {name: 'operator'}).click();
    await f.getByRole('button', {name: 'Save role'}).click();
    await t.page.locator('[data-auth-done]').filter({hasText: 'Role changed for bo to operator.'}).waitFor();
    await t.page.locator('[data-user="bo"] [data-user-role]').filter({hasText: 'operator'}).waitFor();
    assert.deepEqual(changes, [{name: 'bo', body: {role: 'operator'}}]);
    assert.deepEqual(posts, [], 'saving a role also set a password');
    await f.getByRole('button', {name: 'viewer'}).click();
    await f.getByText(/Lowering the role ends/).waitFor();
    // The password form names the role it keeps, not the unsaved choice above it.
    assert.match(await pw.locator('[data-auth-effective]').innerText(), /role stays operator/);
    await pw.getByLabel(/^New password/).fill('new-password-1'); await pw.getByLabel('Repeat the password').fill('new-password-1');
    await pw.getByRole('button', {name: 'Set password'}).click(); await t.page.locator('[data-auth-done]').filter({hasText: 'Password set for bo'}).waitFor();
    // Setting a password alone does not apply an unsaved role choice.
    assert.deepEqual(posts, [{name: 'bo', role: 'operator', password: 'new-password-1', precondition: 'role-unchanged'}]);
    assert.deepEqual(changes, [{name: 'bo', body: {role: 'operator'}}]);
    // The last owner: a lower role is not offered as a save, and the reason is shown.
    await t.page.locator('[data-user="owner-ana"]').getByRole('button', {name: 'Change the role or password of owner-ana'}).click();
    const af = t.page.getByRole('form', {name: 'Change the role of owner-ana'});
    await af.getByRole('button', {name: 'admin'}).click();
    assert.ok(await af.getByRole('button', {name: 'Save role'}).isDisabled(), 'the last owner can save a lower role');
    assert.match(await af.locator('[data-last-owner]').innerText(), /last owner/i);
    assert.equal(changes.length, 1);
    // A new name that matches an existing user is refused, so a typo cannot silently change someone else.
    await panelEl.getByRole('button', {name: 'New user'}).click();
    const create = t.page.getByRole('form', {name: 'Set a password'});
    await create.getByLabel(/^User name/).fill('bo');
    assert.match(await create.locator('[data-problem]').innerText(), /A user with this name exists/);
  }},
  {name: '1.08: Enter submits only the password form; your own password, demotion and removal warn about the session; the last owner offers no removal', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const me = {id: 'pri-0', name: 'owner-ana', role: 'owner'}, cy = {id: 'pri-2', name: 'cy', role: 'owner'};
    let list = [me, cy], signedOut = false, states = 0;
    const posts = [], changes = [], deletes = [];
    await fake(t.page).route(['GET /api/auth/state'], r => { states++; return json(r, {required: true, env_forced: false, has_users: true, principal: signedOut ? null : me, route_hints: signedOut ? null : roles.owner.hints}); });
    await fake(t.page).route(['GET /api/auth/users'], r => json(r, list));
    await fake(t.page).route(['PATCH /api/auth/users/{name}/role'], r => { changes.push(r.params.name); return json(r, me); });
    await fake(t.page).route(['POST /api/auth/password'], r => { const b = r.request().postDataJSON(); posts.push(b); return json(r, {id: 'pri-0', name: b.name, role: b.role}); });
    await fake(t.page).route(['DELETE /api/auth/users/{name}'], r => { deletes.push(r.params.name); signedOut = true; return json(r, {removed: r.params.name}); });
    await cc(t, 'Access');
    const row = t.page.locator('[data-user="owner-ana"]');
    // Two owners: you can remove yourself, and the row says what that does.
    assert.match(await row.locator('[data-self-remove]').innerText(), /ends your session/);
    assert.equal(await row.getByRole('button', {name: 'Remove yourself'}).count(), 1);
    // Your own password: Enter in the repeat field sends the password only, with the saved role, after a warning.
    await row.getByRole('button', {name: 'Change the role or password of owner-ana'}).click();
    const rf = t.page.getByRole('form', {name: 'Change the role of owner-ana'}), pf = t.page.getByRole('form', {name: 'Set a new password for owner-ana'});
    await rf.getByRole('button', {name: 'admin'}).click();
    assert.match(await rf.locator('[data-role-effect]').innerText(), /your own role ends your session/);
    assert.ok(!(await rf.getByRole('button', {name: 'Save role'}).isDisabled()), 'two owners: a lower role is refused');
    assert.match(await pf.locator('[data-self-password]').innerText(), /ends your session/);
    assert.match(await pf.locator('[data-auth-effective]').innerText(), /role stays owner; the unsaved admin choice above is not sent/);
    await t.shot(`cc-108-self-${t.vpName}.png`);
    await pf.getByLabel(/^New password/).fill('new-password-2'); await pf.getByLabel('Repeat the password').fill('new-password-2'); await pf.getByLabel('Repeat the password').press('Enter');
    await t.page.locator('[data-auth-done]').filter({hasText: 'Your session ended'}).waitFor();
    assert.deepEqual(posts, [{name: 'owner-ana', role: 'owner', password: 'new-password-2', precondition: 'role-unchanged'}]); assert.deepEqual(changes, []);
    // One owner: removal is not offered, and the reason is visible.
    list = [me, {id: 'pri-1', name: 'bo', role: 'viewer'}];
    await t.page.getByRole('button', {name: 'Refresh'}).click(); await t.page.locator('[data-user="bo"]').waitFor();
    assert.ok(await row.getByRole('button', {name: 'Remove'}).isDisabled());
    assert.match(await row.locator('[data-last-owner]').innerText(), /last owner cannot be removed/);
    await t.shot(`cc-108-last-owner-${t.vpName}.png`); assert.deepEqual(deletes, []);
    // Self-removal with another owner: two steps, one DELETE, then the auth state is read again.
    list = [me, cy]; await t.page.getByRole('button', {name: 'Refresh'}).click(); await row.getByRole('button', {name: 'Remove yourself'}).waitFor();
    const before = states;
    await row.getByRole('button', {name: 'Remove yourself'}).click(); assert.deepEqual(deletes, []);
    await row.getByRole('button', {name: 'Confirm: remove yourself and sign out'}).click();
    await t.page.locator('[data-signin]').waitFor();
    assert.deepEqual(deletes, ['owner-ana']); assert.ok(states > before, 'the auth state was not read again after self-removal');
    await noOverflow(t);
  }},
  {name: '1.08: the existing-user password body carries the listed name exactly, never a trimmed variant', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const owner = {id: 'pri-0', name: 'owner-ana', role: 'owner'}, bo = {id: 'pri-1', name: ' bo ', role: 'viewer'};
    const posts = [];
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: false, env_forced: false, has_users: true, principal: owner, route_hints: roles.owner.hints}));
    await fake(t.page).route(['GET /api/auth/users'], r => json(r, [owner, bo]));
    fake(t.page).route(['POST /api/auth/password'], r => { const b = r.request().postDataJSON(); posts.push(b); return json(r, {id: bo.id, name: b.name, role: b.role}); });
    await cc(t, 'Access');
    await t.page.locator('[data-user=" bo "]').getByRole('button', {name: 'Change the role or password of bo'}).click();
    const pw = t.page.getByRole('form', {name: 'Set a new password for bo'});
    await pw.getByLabel(/^New password/).fill('new-password-1'); await pw.getByLabel('Repeat the password').fill('new-password-1');
    await pw.getByRole('button', {name: 'Set password'}).click();
    await t.page.locator('[data-auth-done]').filter({hasText: 'Password set for'}).waitFor();
    assert.equal(posts.length, 1);
    assert.equal(posts[0].name, ' bo ', 'the body trimmed the listed name');
    assert.notEqual(posts[0].name, 'bo', 'the body sent the trimmed lookalike');
    assert.equal(posts[0].precondition, 'role-unchanged');
  }},
]);
