const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm794');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const baseProfile = {
  archived: false, description: '', avatar: '', agent: null,
  permissions: {default: 'deny', rules: [], order: 'last_match'},
  skill_ids: [], secret_refs: []
};

async function mock(t, role = 'operator') {
  const project = t.data.projectId;
  const path = `/api/projects/${project}/profiles`;
  const card = {...t.data.cards[0], status: 'draft', title: 'Profile test card', owner_profile: 'general'};
  const rows = [
    {...baseProfile, id: 'general', name: 'general'},
    {...baseProfile, id: 'prof-build', name: 'Build', description: 'Works on build requests', skill_ids: ['skill-build'], secret_refs: ['registry']},
    {...baseProfile, id: 'prof-old', name: 'Retired', archived: true}
  ];
  const calls = [];
  const record = (route, path) => {
    const body = route.request().postDataJSON();
    calls.push([path, body]);
    return body;
  };
  await fake(t.page).route(['GET /api/auth/state'], route => json(route, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await fake(t.page).route(['GET /api/projects/{project}/profiles', 'POST /api/projects/{project}/profiles'], route => {
    if (route.request().method() === 'GET') return json(route, {profiles: rows, schedules: []});
    const row = {...baseProfile, ...record(route, 'create'), id: 'prof-new'};
    rows.push(row);
    return json(route, row, 201);
  }, {url: `**${path}`});
  await fake(t.page).route(['GET /api/projects/{project}/profiles/choices'], route => json(route, {agents: [{name: 'support-agent'}], orchestrator: 'orchestrator', skills: [{id: 'skill-build', name: 'Build checklist'}], secret_refs: ['registry']}), {url: `**${path}/choices`});
  await fake(t.page).route(['PUT /api/projects/{project}/profiles/{id}'], route => {
    Object.assign(rows.find(row => row.id === 'prof-new'), record(route, 'edit'));
    return json(route, rows.find(row => row.id === 'prof-new'));
  }, {url: `**${path}/prof-new`});
  await fake(t.page).route(['POST /api/projects/{project}/profiles/{id}/clone'], route => {
    const clone = {...rows.find(row => row.id === 'prof-new'), id: 'prof-copy', ...record(route, 'clone')};
    rows.push(clone);
    return json(route, clone, 201);
  }, {url: `**${path}/prof-new/clone`});
  await fake(t.page).route(['POST /api/projects/{project}/profiles/{id}/archive'], route => {
    record(route, 'archive');
    const copy = rows.find(row => row.id === 'prof-copy');
    copy.archived = true;
    return json(route, copy);
  }, {url: `**${path}/prof-copy/archive`});
  await fake(t.page).route(['GET /api/board'], route => json(route, {cards: [card], decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], route => json(route, [card]), {url: `**/api/projects/${project}/cards`});
  await fake(t.page).route(['GET /api/cards/{card}'], route => json(route, card), {url: `**/api/cards/${card.id}`});
  await fake(t.page).route(['PUT /api/cards/{card}/profile'], route => {
    card.owner_profile = record(route, 'card').profile_id;
    return json(route, card);
  }, {url: `**/api/cards/${card.id}/profile`});
  return {card, calls};
}

async function settings(t) {
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Profiles', exact: true}).click();
  await t.page.locator('[data-profile=prof-build]').waitFor();
}

module.exports = suite('m794', [
  {name: 'm794 specialist settings: grants, create, edit, clone and archive', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    const {calls} = await mock(t);
    await settings(t);
    const build = t.page.locator('[data-profile=prof-build]');
    assert.match(await build.innerText(), /Build checklist/);
    assert.match(await build.innerText(), /registry/);
    await H.noOverflow(t);
    await t.shot(`m794-profiles-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Create profile'}).click();
    await t.page.getByLabel('Profile name').fill('Support');
    await t.page.getByRole('checkbox', {name: 'registry'}).check();
    await t.page.getByRole('button', {name: 'Save profile'}).click();
    const row = t.page.locator('[data-profile=prof-new]');
    await row.getByText('Support', {exact: true}).waitFor();
    await row.getByRole('button', {name: 'Edit'}).click();
    await t.page.getByLabel('Description', {exact: true}).fill('Answers support requests');
    const automatic = t.page.getByRole('checkbox', {name: 'Assign cards automatically'});
    const required = t.page.getByRole('checkbox', {name: 'Require a specialist for matching cards'});
    const rules = t.page.getByLabel('Assignment rules', {exact: true});
    await automatic.press('Space');
    assert(await t.page.getByRole('button', {name: 'Save profile'}).isDisabled());
    const agent = t.page.getByRole('combobox', {name: 'Default agent'});
    await agent.fill('support-agent');
    await agent.press('Enter');
    await rules.fill('label:support\nproject:Loom');
    await rules.press('Tab');
    await t.page.keyboard.press('Space');
    assert(await required.isChecked());
    await H.noOverflow(t);
    await t.shot(`m794-assignment-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Save profile'}).click();
    await row.getByText('Answers support requests').waitFor();
    assert.equal(calls[0][1].auto_assign, false);
    assert.equal(calls[0][1].assignment_required, false);
    assert.deepEqual(calls[0][1].assignment_rules, []);
    assert.equal(calls[1][1].agent, 'support-agent');
    assert.equal(calls[1][1].auto_assign, true);
    assert.equal(calls[1][1].assignment_required, true);
    assert.deepEqual(calls[1][1].assignment_rules, ['label:support', 'project:Loom']);
    assert.deepEqual(calls[1][1].secret_refs, ['registry']);
    await row.getByRole('button', {name: 'Edit'}).click();
    assert(await automatic.isChecked());
    assert(await required.isChecked());
    assert.equal(await rules.inputValue(), 'label:support\nproject:Loom');
    await t.page.locator('#profile-editor').getByRole('button', {name: 'Cancel', exact: true}).click();
    await row.getByRole('button', {name: 'Clone'}).click();
    await t.page.getByLabel('Profile name').fill('Support-Copy');
    await t.page.getByRole('button', {name: 'Save profile'}).click();
    const copy = t.page.locator('[data-profile=prof-copy]');
    await copy.getByRole('button', {name: 'Archive', exact: true}).click();
    await copy.getByRole('button', {name: 'Confirm archive'}).click();
    await copy.getByText('Archived', {exact: true}).waitFor();
    assert.deepEqual(calls.map(([op]) => op), ['create', 'edit', 'clone', 'archive']);
    assert.deepEqual(calls[0][1].secret_refs, ['registry']);
  }},
  {name: 'm794 a viewer can see grants but cannot edit', needs: ['project', 'cards'], fn: async t => {
    const {calls} = await mock(t, 'viewer');
    await settings(t);
    assert(await t.page.getByRole('button', {name: 'Create profile'}).isDisabled());
    await t.page.locator('[data-profiles] [data-role-need=operator]').waitFor();
    assert.deepEqual(calls, []);
  }},
  {name: 'm794 chat switch requires mention confirmation and retains transcript', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    await mock(t);
    const id = 'ses-profile-fixture';
    const session = {...H.SESS(id, 'Profile chat'), project: t.data.projectId};
    const calls = [];
    H.fakeChat(t, {
      sessions: [session],
      transcript: {[id]: [{role: 'assistant', at: new Date().toISOString(), text: 'Earlier reply stays.'}]}
    });
    await fake(t.page).route(['PUT /api/sessions/{id}/profile'], route => {
      const body = route.request().postDataJSON();
      calls.push(['switch', body]);
      session.profile_id = body.profile_id;
      return json(route, session);
    }, {url: `**/api/sessions/${id}/profile`});
    await fake(t.page).route(['POST /api/chat/stream'], route => {
      calls.push(['chat', route.request().postDataJSON()]);
      return route.fulfill({contentType: 'text/event-stream', body: 'event: done\ndata: {"text":"New specialist reply.","tool_calls":[],"actions":[]}\n\n'});
    });
    await H.chatOpen(t);
    await H.pick(t, 'Record in session', /Profile chat/);
    await H.conv(t).getByText('Earlier reply stays.').waitFor();
    const draft = H.composer(t);
    await draft.fill('@Build Check the compiler');
    await t.page.getByRole('button', {name: 'Send', exact: true}).click();
    const dialog = t.page.getByRole('dialog', {name: 'Switch to Build?'});
    await dialog.waitFor();
    assert.deepEqual(calls, []);
    await dialog.getByRole('button', {name: 'Switch profile'}).click();
    await t.page.locator('[data-active-profile]').filter({hasText: /^Build$/}).waitFor();
    await H.conv(t).getByText('New specialist reply.').waitFor();
    assert(await H.conv(t).getByText('Earlier reply stays.').isVisible());
    assert.deepEqual(calls[0], ['switch', {profile_id: 'prof-build'}]);
    assert.equal(calls[1][1].profile_id, 'prof-build');
    assert.equal(calls[1][1].input, 'Check the compiler');
    await H.noOverflow(t);
    await t.shot(`m794-chat-${t.vpName}.png`);
  }},
  {name: 'm794 card owner is chosen from the active profiles', needs: ['project', 'cards'], fn: async t => {
    const {card, calls} = await mock(t);
    await t.open();
    await t.openDrawer(card.title); await t.advancedOptions();
    const select = t.page.getByRole('combobox', {name: 'Owner profile'});
    await select.click();
    await select.fill('Retired');
    assert.equal(await t.page.getByRole('option', {name: 'Retired', exact: true}).count(), 0);
    await select.fill('Bui');
    await t.page.getByRole('option', {name: /Build/}).click();
    await t.page.getByRole('button', {name: 'Save owner profile'}).click();
    await t.page.getByText('Owner profile saved.', {exact: true}).first().waitFor();
    assert.deepEqual(calls, [['card', {profile_id: 'prof-build'}]]);
  }}
]);
