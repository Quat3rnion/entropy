const {suite, assert} = require('../lib.cjs');
const {json} = require('./_shared.cjs');
const noOverflow = async t => assert((await t.page.evaluate(() => document.documentElement.scrollWidth)) <= t.vp.width);

const views = ['desktop', 'mobile'];
const platform = {platform: 'telegram', credentials: [{name: 'token', stored: true}],
  state: 'disconnected', paired_users: [], failed_deliveries: 0, config: null};

async function open(t) {
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Messaging', exact: true}).click();
  return t.page.locator('[data-messaging]');
}

module.exports = suite('m798', [
  {name: 'm798 operator connects, pairs, selects an allowed user and sends a test', viewports: views, fn: async t => {
    const calls = [];
    let current = {...platform};
    let reads = 0;
    await t.page.route('**/api/messaging', r => {
      reads++;
      return json(r, {platforms: [current, {...platform, platform: 'matrix', credentials: [{name: 'token', stored: false}]}]});
    });
    await t.page.route('**/api/messaging/telegram', r => {
      const data = r.request().postDataJSON();
      calls.push(data); current = {...current, state: 'connected', config: data};
      return json(r, {connected: true});
    });
    await t.page.route('**/api/messaging/telegram/pair', r => {
      calls.push(r.request().postDataJSON());
      current.paired_users = [{id: 'paired', user: 'Sample account', allowed: false, role: 'operator', preferences: {}}];
      return json(r, {code: 'one-time-fixture', expires_at: 1920000000});
    });
    await t.page.route('**/api/messaging/telegram/users/paired', r => {
      const data = r.request().postDataJSON();
      calls.push(data); current.paired_users = [{...current.paired_users[0], ...data}];
      return json(r, current.paired_users[0]);
    });
    await t.page.route('**/api/messaging/telegram/test', r => {
      calls.push(r.request().postDataJSON()); return json(r, {queued: true});
    });
    const panel = await open(t);
    const project = panel.getByRole('combobox', {name: 'Messaging project'});
    try { await project.click({timeout: 6000}); }
    catch (error) { throw Error(`Messaging reads ${reads}; browser errors ${t.errors.join(' | ')}; panel ${JSON.stringify(await panel.innerText())}: ${error.message}`); }
    await t.page.getByRole('option').first().waitFor();
    await project.press('Enter');
    await panel.getByRole('button', {name: 'Connect', exact: true}).click();
    await panel.getByText('Connected', {exact: true}).waitFor();
    await panel.getByLabel('Role for new account').selectOption('operator');
    await panel.getByRole('button', {name: 'Create pairing code'}).click();
    await panel.getByText('pair one-time-fixture', {exact: true}).waitFor();
    await panel.getByRole('button', {name: 'Refresh', exact: true}).click();
    await panel.getByLabel('Allow this account').check();
    await panel.getByLabel('Questions and approvals').check();
    await panel.getByRole('button', {name: 'Save user settings'}).click();
    await panel.getByText('Allowed', {exact: true}).waitFor();
    const person = panel.getByRole('combobox', {name: 'Test message recipient'});
    await person.click();
    await person.press('Enter');
    await panel.getByRole('button', {name: 'Send test message'}).click();
    assert.ok(calls[0]?.project_id);
    assert.deepEqual(calls, [{project_id: calls[0].project_id}, {role: 'operator'},
      {role: 'operator', allowed: true, preferences: {requests: true}}, {user: 'paired'}]);
    await t.shot(`m798-messaging-${t.vpName}.png`);
    await panel.getByRole('tab', {name: 'Matrix'}).click();
    await panel.getByText('entropy-server messaging-secret matrix token').waitFor();
    assert(await panel.getByRole('button', {name: 'Connect', exact: true}).isDisabled());
    await noOverflow(t);
  }},
  {name: 'm798 viewer sees the role requirement and does not request paired users', viewports: views, fn: async t => {
    let requests = 0;
    await t.page.route('**/api/auth/state', r => json(r, {required: true, principal: {id: 'view', name: 'view', role: 'viewer'}}));
    await t.page.route('**/api/messaging', r => { requests++; return json(r, {error: 'the operator role is required'}, 403); });
    const panel = await open(t);
    await panel.getByText(/Messaging needs the operator role/).waitFor();
    assert.equal(requests, 0);
    await noOverflow(t);
  }},
]);
