// Plan item 1.10: a transient messaging read failure keeps the editable form and marks it stale; a refused or expired session
// removes the pairing command and unsaved drafts; a refused knowledge todo change shows the saved value at once.
// All controller answers are fakes, so no write reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'messaging-recovery');
const {json} = require('./_shared.cjs');

const views = ['desktop', 'mobile'];
const peer = {id: 'peer-1', platform: 'discord', user: 'Sample account', allowed: false, role: 'operator', preferences: {}};
const rows = projectId => [
  {platform: 'telegram', credentials: [{name: 'token', stored: false}], state: 'disconnected', paired_users: [], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: null},
  {platform: 'discord', credentials: [{name: 'token', stored: true}], state: 'connected', paired_users: [peer], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: {project_id: projectId}},
];
const admin = {id: 'admin-1', name: 'admin', role: 'admin'};

async function signedIn(t, state) {
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, has_users: true, env_forced: false, principal: state.principal, route_hints: null}));
}
async function messaging(t, state) {
  await fake(t.page).route(['GET /api/messaging'], r => {
    state.reads++;
    if (state.status === 200) return json(r, {platforms: rows(t.data.projectId)});
    if (state.status === 401) state.principal = null;
    return json(r, {error: state.status === 403 ? 'the operator role is required' : state.status === 401 ? 'sign in required' : 'messaging store is busy'}, state.status);
  });
}
async function open(t) {
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Messaging', exact: true}).click();
  const panel = t.page.locator('[data-messaging]');
  await panel.getByRole('tab', {name: 'Telegram'}).waitFor({timeout: 6000});
  return panel;
}
async function refresh(panel, state, status) {
  state.status = status;
  const before = state.reads;
  await panel.getByRole('button', {name: 'Refresh', exact: true}).click();
  for (let i = 0; i < 40 && state.reads === before; i++) await panel.page().waitForTimeout(50);
  assert(state.reads > before, 'Refresh did not read messaging settings');
}
async function pairingCode(t, panel) {
  await fake(t.page).route(['POST /api/messaging/{platform}/pair'], r => json(r, {code: 'one-time-fixture', expires_at: 1920000000}));
  await panel.getByRole('tab', {name: 'Discord'}).click();
  await panel.getByRole('button', {name: 'Create pairing code'}).click();
  await panel.getByText('pair one-time-fixture', {exact: true}).waitFor();
}

module.exports = suite('messaging-recovery', [
  {name: '1.10 messaging: a transient 503 keeps the open credential editor and user drafts, marks the rows stale and retries', viewports: views, allowResourceErrors: true, fn: async t => {
    const state = {principal: admin, status: 200, reads: 0};
    await signedIn(t, state); await messaging(t, state);
    const panel = await open(t);
    await panel.getByRole('button', {name: 'Add bot token'}).click();
    const input = panel.getByLabel('New bot token');
    await input.fill('unsaved-fixture');
    const editor = await input.elementHandle();
    await refresh(panel, state, 503);
    const stale = panel.locator('[data-messaging-stale]');
    await stale.waitFor({timeout: 3000});
    assert.match(await stale.innerText(), /Could not refresh messaging settings/);
    assert(await editor.evaluate(el => el.isConnected && el.value === 'unsaved-fixture'), 'a transient read error removed the open credential editor');
    assert.equal(await panel.getByRole('tab', {name: 'Telegram'}).getAttribute('aria-selected'), 'true');
    assert.equal(await panel.locator('[data-messaging-body][data-stale]').count(), 1, 'the shown rows are not marked stale');
    await t.shot(`messaging-stale-${t.vpName}.png`);
    // The draft of a paired user also survives a failed refresh.
    await panel.getByRole('button', {name: 'Cancel'}).click();
    await panel.getByRole('tab', {name: 'Discord'}).click();
    await panel.getByLabel('Allow this account').check();
    await refresh(panel, state, 503);
    await stale.waitFor();
    assert(await panel.getByLabel('Allow this account').isChecked(), 'a transient read error dropped the user draft');
    assert(await panel.getByRole('button', {name: 'Save user settings'}).isEnabled());
    state.status = 200;
    await stale.getByRole('button', {name: 'Retry'}).click();
    await stale.waitFor({state: 'detached', timeout: 3000});
    assert.equal(await panel.locator('[data-messaging-body][data-stale]').count(), 0);
    assert(await panel.getByLabel('Allow this account').isChecked(), 'a successful retry dropped the user draft');
  }},
  {name: '1.10 messaging: a 403 removes the pairing command and drafts, and they do not come back after access returns', allowResourceErrors: true, fn: async t => {
    const state = {principal: admin, status: 200, reads: 0};
    await signedIn(t, state); await messaging(t, state);
    const panel = await open(t);
    await pairingCode(t, panel);
    await panel.getByLabel('Allow this account').check();
    await refresh(panel, state, 403);
    await panel.getByRole('alert').filter({hasText: /Could not read messaging settings/}).waitFor({timeout: 3000});
    assert.equal(await panel.getByText('pair one-time-fixture').count(), 0);
    state.status = 200;
    await panel.getByRole('button', {name: 'Retry'}).click();
    // No tab click: selecting a tab clears the command itself, so the panel must drop it when the read is refused.
    await panel.getByLabel('Allow this account').waitFor();
    assert.equal(await panel.getByRole('tab', {name: 'Discord'}).getAttribute('aria-selected'), 'true');
    assert.equal(await panel.getByText('pair one-time-fixture').count(), 0, 'the pairing command came back after a refused read');
    assert(!(await panel.getByLabel('Allow this account').isChecked()), 'an unsaved draft came back after a refused read');
  }},
  {name: '1.10 messaging: a 401 closes the panel and leaves no pairing command or secret value', allowResourceErrors: true, fn: async t => {
    const state = {principal: admin, status: 200, reads: 0};
    await signedIn(t, state); await messaging(t, state);
    await fake(t.page).route(['POST /api/auth/login'], r => { state.principal = admin; return json(r, {token: 'tok', principal: admin, created_at: '2026-12-01T10:00:00Z'}); });
    const panel = await open(t);
    await pairingCode(t, panel);
    await panel.getByRole('tab', {name: 'Telegram'}).click();
    await panel.getByRole('button', {name: 'Add bot token'}).click();
    await panel.getByLabel('New bot token').fill('expired-fixture');
    const editor = await panel.getByLabel('New bot token').elementHandle();
    await refresh(panel, state, 401);
    await t.page.locator('[data-signin]').waitFor({timeout: 6000});
    assert(await editor.evaluate(el => !el.isConnected && el.value === ''), 'the secret editor kept its value after the session expired');
    assert(!(await t.page.locator('body').innerText()).includes('one-time-fixture'));
    state.status = 200;
    const gate = t.page.locator('[data-signin]');
    await gate.getByLabel('User name').fill('admin');
    await gate.getByLabel('Password', {exact: true}).fill('pw');
    await gate.getByRole('button', {name: 'Sign in', exact: true}).click();
    await t.page.locator('.topbar').waitFor({timeout: 6000});
    assert(!(await t.page.locator('body').innerText()).includes('one-time-fixture'));
  }},
  {name: '1.10 knowledge: a refused todo change shows the saved value at once, in both directions', viewports: views, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const stamp = '2026-12-01T10:00:00Z';
    const todo = (id, text, done) => ({id, project_id: t.data.projectId, text, done, plan_id: null, dependencies: [], created_at: stamp, updated_at: stamp});
    let posts = 0;
    await fake(t.page).json('GET /api/knowledge/todos', [todo('todo-open', 'Write the runbook', false), todo('todo-done', 'Rotate the keys', true)]);
    await fake(t.page).json('GET /api/knowledge/notes', []);
    await fake(t.page).json('GET /api/knowledge/plans', []);
    await fake(t.page).route(['POST /api/knowledge/todos'], r => { posts++; return json(r, {error: 'the todo changed; reload it'}, 409); });
    await t.open({view: 'knowledge'});
    await t.page.locator('#kn-todos').click();
    for (const [name, saved] of [['Write the runbook', false], ['Rotate the keys', true]]) {
      const box = t.page.getByRole('checkbox', {name});
      await box.waitFor();
      const before = posts;
      await box.click();
      await t.page.locator('.fail-banner').waitFor({timeout: 3000});
      for (let i = 0; i < 20 && posts === before; i++) await t.page.waitForTimeout(25);
      assert.equal(posts, before + 1);
      await t.page.waitForTimeout(100);
      assert.equal(await box.isChecked(), saved, `${name}: the checkbox does not show the saved value after a refusal`);
      await t.page.locator('.fail-banner').getByRole('button', {name: 'Dismiss'}).click();
    }
    await t.shot(`knowledge-todo-refused-${t.vpName}.png`);
  }},
  {name: '6.16 messaging: unknown delivery is reported separately from rejection, with reconciliation guidance and no resend control', viewports: views, fn: async t => {
    const state = {principal: admin};
    await signedIn(t, state);
    await fake(t.page).route(['GET /api/messaging'], r => json(r, {platforms: [
      {platform: 'telegram', credentials: [{name: 'token', stored: false}], state: 'disconnected', paired_users: [], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: null},
      {platform: 'discord', credentials: [{name: 'token', stored: true}], state: 'connected', paired_users: [], failed_deliveries: 1, unknown_deliveries: 2, retry_at: null, config: {project_id: t.data.projectId}},
    ]}));
    const panel = await open(t);
    await panel.getByRole('tab', {name: 'Discord'}).click();
    const unknown = panel.locator('[data-unknown-deliveries]');
    await unknown.waitFor({timeout: 3000});
    assert.match(await unknown.innerText(), /Delivery of 2 message\(s\) is unknown/);
    assert.match(await unknown.innerText(), /Check the conversation on the platform/);
    assert.match(await unknown.innerText(), /never resends them automatically/);
    const failed = panel.locator('[data-failed-deliveries]');
    assert.equal(await failed.count(), 1);
    assert.match(await failed.innerText(), /Rejected deliveries: 1/);
    assert.equal(await panel.getByRole('button', {name: /resend/i}).count(), 0, 'a resend control appeared for an unknown delivery');
    await t.shot(`messaging-unknown-delivery-${t.vpName}.png`);
  }},
]);
