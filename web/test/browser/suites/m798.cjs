const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm798');
const {json} = require('./_shared.cjs');
const noOverflow = async t => assert((await t.page.evaluate(() => document.documentElement.scrollWidth)) <= t.vp.width);

const views = ['desktop', 'mobile'];
const platform = {platform: 'telegram', credentials: [{name: 'token', stored: true}],
  state: 'disconnected', paired_users: [], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: null};
const credentialRoute = '/api/messaging/{platform}/credentials/{field}';
const fields = {discord: ['token'], telegram: ['token'], matrix: ['token', 'homeserver'], slack: ['token', 'app_token'],
  email: ['imap_password', 'smtp_password', 'address', 'imap_host', 'smtp_host']};
function platforms() {
  return Object.entries(fields).map(([name, names]) => ({...platform, platform: name, credentials: names.map(name => ({name, stored: false}))}));
}
async function signIn(t, role, supported = true) {
  const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles[role].hints.filter(h => supported || h.path !== credentialRoute);
  await fake(t.page).json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
    principal: {id: role, name: role, role}, route_hints: hints});
}

async function open(t) {
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Messaging', exact: true}).click();
  return t.page.locator('[data-messaging]');
}

module.exports = suite('m798', [
  {name: 'messaging credentials: Admin saves, replaces and confirms removal; no connection or test is requested', viewports: views, fn: async t => {
    await signIn(t, 'admin');
    const rows = platforms(), calls = [];
    await fake(t.page).route(['GET /api/messaging'], r => json(r, {platforms: rows}));
    const samples = ['new', 'replace'].map(s => s + '-' + require('node:crypto').randomUUID());
    await fake(t.page).route([`PUT ${credentialRoute}`, `DELETE ${credentialRoute}`], r => {
      const req = r.request();
      assert.deepEqual(r.params, {platform: 'slack', field: 'app_token'});
      assert(!new URL(req.url()).search);
      if (req.method() === 'PUT') {
        const body = req.postDataJSON();
        assert.deepEqual(Object.keys(body), ['value']);
        assert(body.value === samples[calls.length], 'Unexpected fixture value');
      } else assert.equal(req.postData(), null);
      calls.push(req.method());
      const field = rows.find(row => row.platform === 'slack').credentials[1];
      field.stored = req.method() === 'PUT';
      return json(r, field);
    });
    const panel = await open(t);
    for (const [tab, labels] of Object.entries({Discord: ['bot token'], Telegram: ['bot token'], Matrix: ['access token'],
      Email: ['IMAP password', 'SMTP password'], Slack: ['bot token', 'app token']})) {
      await panel.getByRole('tab', {name: tab}).click();
      const adds = panel.getByRole('button', {name: /^Add /});
      assert.deepEqual(await adds.allTextContents(), labels.map(label => `Add ${label}`));
      assert.equal(await panel.locator('input[type=password]').count(), 0);
      if (tab === 'Email' || tab === 'Matrix') await panel.getByRole('heading', {name: 'Host settings'}).waitFor();
    }
    const input = panel.getByLabel('New app token'), save = panel.getByRole('button', {name: 'Save app token'});
    await panel.getByRole('button', {name: 'Add app token'}).press('Enter');
    assert(await input.evaluate(el => el === document.activeElement));
    assert(await save.isDisabled());
    await input.fill(samples[0]);
    await input.press('Tab'); await t.page.keyboard.press('Enter');
    const replace = panel.getByRole('button', {name: 'Replace app token'});
    await replace.click();
    assert.equal(await input.inputValue(), '');
    await input.fill(samples[1]); await save.click();
    await replace.waitFor();
    assert.deepEqual(calls, ['PUT', 'PUT']);
    await replace.evaluate(el => el.scrollIntoView({block: 'center'}));
    await noOverflow(t); await t.shot(`messaging-credentials-${t.vpName}.png`);
    await panel.getByRole('button', {name: 'Remove app token'}).click();
    assert.deepEqual(calls, ['PUT', 'PUT']);
    await panel.getByRole('button', {name: 'Confirm removal of app token'}).click();
    await panel.getByRole('button', {name: 'Add app token'}).waitFor();
    assert.deepEqual(calls, ['PUT', 'PUT', 'DELETE']);
    assert(await t.page.evaluate(values => values.every(v => !document.body.innerText.includes(v) && !location.href.includes(v) &&
      [sessionStorage, localStorage].every(s => !Object.values(s).some(x => x.includes(v)))), samples));
  }},
  {name: 'messaging credentials: Owner sees only generic failures and refresh never replays a value', allowResourceErrors: true, fn: async t => {
    await signIn(t, 'owner');
    const rows = platforms(), sample = 'fixture-' + require('node:crypto').randomUUID();
    let writes = 0;
    await fake(t.page).json('GET /api/messaging', {platforms: rows});
    await fake(t.page).route(`PUT ${credentialRoute}`, r => { writes++; return json(r, {error: sample}, 400); });
    const panel = await open(t);
    const add = panel.getByRole('button', {name: 'Add bot token'}), input = panel.getByLabel('New bot token');
    await add.click(); const old = await input.elementHandle();
    await input.fill(sample); await panel.getByRole('button', {name: 'Save bot token'}).click();
    await panel.getByRole('alert').filter({hasText: /did not confirm/}).waitFor();
    assert(await old.evaluate(el => !el.isConnected && el.value === ''));
    assert(!(await t.page.locator('body').innerText()).includes(sample));
    await panel.getByRole('button', {name: 'Refresh credential status'}).click();
    await add.click(); assert.equal(await input.inputValue(), ''); assert.equal(writes, 1);
    await panel.getByRole('button', {name: 'Cancel'}).click();
    assert.equal(await input.count(), 0);
    assert(await add.evaluate(el => el === document.activeElement), 'Cancel restores focus to Add');
  }},
  ...['operator', 'anonymous', 'unsupported', 'connected', 'reconnect_required'].map(mode => ({
    name: `messaging credentials: ${mode} has no secret editor`, fn: async t => {
      if (mode !== 'anonymous') await signIn(t, mode === 'operator' ? 'operator' : 'admin', mode !== 'unsupported');
      const row = {...platform, ...(mode === 'connected' || mode === 'reconnect_required' ? {state: mode, config: {project_id: t.data.projectId}} : {})};
      await fake(t.page).json('GET /api/messaging', {platforms: [row]});
      const panel = await open(t);
      await panel.getByText(mode === 'unsupported' ? /does not grant credential management/ :
        row.config ? /Disconnect the platform before changing credentials/ : mode === 'anonymous' ? /Sign in as an Admin or higher for changing credentials here/ : /Only an Admin or Owner can change credentials/).waitFor();
      assert.equal(await panel.locator('input[type=password], input[type=hidden]').count(), 0);
      assert.equal(await panel.getByRole('button', {name: /(?:Add|Replace|Remove) bot token/}).count(), 0);
      if (row.config) await panel.getByRole('button', {name: 'Disconnect', exact: true}).waitFor({timeout: 2500});
    },
  })),
  {name: 'messaging credentials: CC-2 an Owner signed in while sign-in is off can add a token, as the controller allows', fn: async t => {
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.owner.hints;
    await fake(t.page).json('GET /api/auth/state', {required: false, has_users: true, env_forced: false, principal: {id: 'owner', name: 'owner', role: 'owner'}, route_hints: hints});
    await fake(t.page).json('GET /api/messaging', {platforms: [platform]});
    const panel = await open(t);
    await panel.getByRole('button', {name: /^(?:Add|Replace) bot token$/}).waitFor({timeout: 3000});
    assert.equal(await panel.getByText(/Only a/).count(), 0);
  }},
  {name: 'messaging credentials: an older controller without messaging access hints offers no actions', fn: async t => {
    await fake(t.page).json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'admin', name: 'Admin', role: 'admin'}, route_hints: []});
    const panel = await open(t);
    await panel.getByText(/controller did not report access to messaging/).waitFor({timeout: 2500});
    assert.equal(await panel.locator('input').count(), 0);
  }},
  {name: 'messaging credentials: switching tabs and leaving Settings clears even detached password fields', viewports: views, fn: async t => {
    await signIn(t, 'admin');
    await fake(t.page).json('GET /api/messaging', {platforms: platforms()});
    const panel = await open(t);
    await panel.getByRole('button', {name: 'Add bot token'}).click({timeout: 3000});
    const input = panel.getByLabel('New bot token');
    assert.equal(await input.getAttribute('type'), 'password');
    assert.equal(await input.getAttribute('autocomplete'), 'off');
    await input.fill('cancelled-fixture');
    await panel.getByRole('button', {name: 'Cancel'}).click();
    const add = panel.getByRole('button', {name: 'Add bot token'});
    assert(await add.evaluate(el => el === document.activeElement), 'Cancel restores focus to Add');
    await add.press('Enter');
    assert.equal(await input.inputValue(), '');
    const old = await input.elementHandle();
    await input.fill('unsaved-fixture');
    await panel.getByRole('tab', {name: 'Email'}).click();
    assert(await old.evaluate(el => !el.isConnected && el.value === ''));
    await panel.getByRole('button', {name: 'Add IMAP password'}).click();
    const password = panel.getByLabel('New IMAP password');
    await password.fill('unsaved-mail-fixture');
    const detached = await password.elementHandle();
    await t.go('projects');
    assert(await detached.evaluate(el => !el.isConnected && el.value === ''));
  }},
  {name: 'm798 operator connects, pairs, selects an allowed user and sends a test', viewports: views, fn: async t => {
    const calls = [];
    let current = {...platform};
    let reads = 0;
    await fake(t.page).route(['GET /api/messaging'], r => {
      reads++;
      return json(r, {platforms: [current, {...platform, platform: 'matrix', credentials: [{name: 'token', stored: false}]}]});
    });
    await fake(t.page).route(['PUT /api/messaging/{platform}'], r => {
      const data = r.request().postDataJSON();
      calls.push(data); current = {...current, state: 'connected', config: data};
      return json(r, {connected: true});
    }, {url: '**/api/messaging/telegram'});
    await fake(t.page).route(['POST /api/messaging/{platform}/pair'], r => {
      calls.push(r.request().postDataJSON());
      current.paired_users = [{id: 'paired', platform: current.platform, user: 'Sample account', allowed: false, role: 'operator', preferences: {}}];
      return json(r, {code: 'one-time-fixture', expires_at: 1920000000});
    }, {url: '**/api/messaging/telegram/pair'});
    await fake(t.page).route(['PUT /api/messaging/{platform}/users/{user}'], r => {
      const data = r.request().postDataJSON();
      calls.push(data); current.paired_users = [{...current.paired_users[0], ...data}];
      return json(r, current.paired_users[0]);
    }, {url: '**/api/messaging/telegram/users/paired'});
    await fake(t.page).route(['POST /api/messaging/{platform}/test'], r => {
      calls.push(r.request().postDataJSON()); return json(r, {queued: true});
    }, {url: '**/api/messaging/telegram/test'});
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
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'view', name: 'view', role: 'viewer'}}));
    await fake(t.page).route(['GET /api/messaging'], r => { requests++; return json(r, {error: 'the operator role is required'}, 403); });
    const panel = await open(t);
    await panel.getByText(/Messaging needs the operator role/).waitFor();
    assert.equal(requests, 0);
    await noOverflow(t);
  }},
]);
