const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const spec = {needs: ['project'], viewports: ['desktop', 'mobile'], noWaitRows: true};

async function settings(t, providers, role) {
  const fake = controller(t.page, 'session-naming'), writes = [];
  if (role) await fake.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
    principal: {id: role, name: role, role}, route_hints: [
      {method: 'PUT', path: '/api/settings/session-naming', required: 'admin', allowed: false},
      {method: 'PATCH', path: '/api/projects/{project}/settings', required: 'admin', allowed: false}
    ]});
  let naming = {model: null}, enabled = true;
  await fake.json('GET /api/providers', providers);
  await fake.route(['GET /api/settings/session-naming', 'PUT /api/settings/session-naming'], r => {
    if (r.request().method() === 'PUT') writes.push(naming = r.request().postDataJSON());
    return json(r, naming);
  });
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
    if (r.request().method() === 'PATCH') {
      const body = r.request().postDataJSON();
      writes.push(body); enabled = body.session_naming_enabled;
    }
    return json(r, {auto_triage: true, auto_review_profile: null, session_naming_enabled: enabled});
  });
  await t.open({view: 'settings'});
  const nav = t.page.getByRole('button', {name: 'Session naming', exact: true});
  await nav.click({timeout: 2500});
  return writes;
}

module.exports = suite('session-naming', [
  {...spec, name: 'Choose a naming model by keyboard, opt one project out and disable globally', fn: async t => {
    const writes = await settings(t, [
      {id: 'local', name: 'Local models', model: 'large', models: ['small', 'capability:vision'], enabled: true},
      {id: 'unused', name: 'Disabled', model: 'unused', enabled: false}
    ]);
    const toggle = t.page.getByLabel('Name new chats and sessions automatically');
    await toggle.waitFor(); assert.ok(!await toggle.isChecked());
    await toggle.press('Space');
    const provider = t.combo('Naming provider'), model = t.combo('Naming model');
    // Combo closes on window scroll. Settle the mobile viewport before opening either list.
    await provider.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await provider.press('ArrowDown');
    assert.equal(await t.page.getByRole('option').count(), 1);
    await provider.fill('local'); await provider.press('Enter');
    await model.fill('small');
    await t.page.getByRole('option', {name: /small/}).waitFor();
    await model.press('Enter');
    const save = t.page.getByRole('button', {name: 'Save naming model'});
    await save.press('Enter');
    await t.page.getByText('Local models / small', {exact: true}).waitFor();
    const project = t.page.getByLabel('Use automatic names in this project');
    await project.press('Space');
    await t.page.getByRole('button', {name: 'Save project preference'}).press('Enter');
    await t.page.getByText('Off for this project', {exact: true}).waitFor();
    await t.page.getByRole('button', {name: 'Dismiss', exact: true}).click();
    await t.page.locator('#cc-panel').evaluate(el => el.scrollIntoView({block: 'start', behavior: 'instant'}));
    await H.noOverflow(t); await t.shot(`naming-${t.vpName}.png`);
    await toggle.press('Space'); await save.press('Enter');
    await t.page.getByText('Off by default', {exact: true}).waitFor();
    assert.deepEqual(writes, [{model: {provider_id: 'local', model: 'small'}}, {session_naming_enabled: false}, {model: null}]);
  }},
  {...spec, viewports: ['desktop'], name: 'A viewer cannot change naming or project preferences', fn: async t => {
    const writes = await settings(t, [], 'viewer');
    await t.page.locator('section[aria-labelledby=naming-heading] [data-role-need=admin]').waitFor();
    assert.ok(await t.page.getByLabel('Name new chats and sessions automatically').isDisabled());
    assert.ok(await t.page.getByLabel('Use automatic names in this project').isDisabled());
    assert.deepEqual(writes, []);
  }},
  {...spec, viewports: ['mobile'], name: 'No providers is an empty state, not a manual model field', fn: async t => {
    await settings(t, []);
    await t.page.getByLabel('Name new chats and sessions automatically').check();
    await t.page.getByText(/No enabled providers/).waitFor();
    assert.ok(await t.combo('Naming provider').isDisabled());
    assert.ok(await t.page.getByRole('button', {name: 'Save naming model'}).isDisabled());
  }},
  {...spec, viewports: ['desktop'], allowResourceErrors: true, name: 'An old controller does not look like an explicit off preference', fn: async t => {
    const fake = controller(t.page, 'session-naming');
    await fake.route('GET /api/settings/session-naming', r => json(r, {error: 'not found'}, 404));
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Session naming', exact: true}).click();
    await t.page.getByText('This controller does not support automatic session names.').waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Save naming model'}).count(), 0);
  }},
  {...spec, allowResourceErrors: true, name: 'A session result shows its title and retains the original goal in detail', fn: async t => {
    const fake = controller(t.page, 'session-naming');
    const session = {...H.SESS('ses-titled', 'Operator chat'), project: t.data.projectId, title: 'Review indexing'};
    await fake.json('GET /api/sessions', [session]);
    await fake.json('GET /api/sessions/search', [session]);
    await fake.json('GET /api/sessions/{session}/transcript', []);
    await fake.json('GET /api/sessions/{session}/injections', []);
    await t.open({view: 'sessions'});
    await t.page.getByLabel('Search sessions').fill('indexing');
    await t.page.locator('[data-session-row] .rowbtn', {hasText: session.title}).click();
    await t.page.locator('#sd-h', {hasText: session.title}).waitFor();
    await t.page.getByText('Goal: Operator chat').waitFor();
    await H.noOverflow(t);
  }},
  {...spec, name: 'A title arriving during chat leaves the draft intact', fn: async t => {
    const session = H.SESS('ses-naming', 'Operator chat');
    H.fakeChat(t, {sessions: [session]});
    await controller(t.page, 'session-naming').json('GET /api/providers', [
      {id: 'main', name: 'Primary', model: 'large', models: ['small'], enabled: true}
    ]);
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Operator chat/);
    await H.pick(t, 'Model for this chat', /large \u00b7 Primary/);
    await H.composer(t).fill('Keep this draft');
    session.title = 'Review indexing';
    await t.page.locator('[data-session-label]', {hasText: session.title}).waitFor({timeout: 10000});
    assert.equal(await H.composer(t).inputValue(), 'Keep this draft');
    await t.page.getByRole('button', {name: /^Model: .*large/}).waitFor();
    await H.noOverflow(t);
  }}
]);
