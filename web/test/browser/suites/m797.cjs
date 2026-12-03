const {suite, assert} = require('../lib.cjs');
const {json} = require('./_shared.cjs');

const PRESETS = [
  {id: 'hugging_face', name: 'Hugging Face', kind: 'openai', base_url: 'https://router.huggingface.co/v1', auth: {oauth_device: {}}, sign_in: {registered_app: true}},
  {id: 'openrouter', name: 'OpenRouter', kind: 'openai', base_url: 'https://openrouter.ai/api/v1', auth: {oauth_pkce: {}}, sign_in: {}},
  {id: 'claude', name: 'Claude subscription', kind: 'anthropic', base_url: 'https://api.anthropic.com', auth: {oauth_pkce: {}}, sign_in: {unofficial: true, paste_code: true}},
];
const VIEWS = ['desktop', 'mobile'];

async function mount(t, role = 'admin') {
  let settings = {apps: {}, allow_claude: false};
  let state = 'sign_in_expired';
  const calls = [];
  const list = [{id: 'prv-router', name: 'Existing OpenRouter', kind: 'hosted', enabled: true,
    endpoint: 'https://openrouter.ai/api/v1', model: 'router-model', models: [],
    auth: {type: 'oauth', preset: 'openrouter'}}];
  await t.page.route('https://openrouter.ai/**', route => route.abort());
  await t.page.route('https://huggingface.co/**', route => route.abort());
  await t.page.route('**/api/auth/state', route => json(route, {required: true, principal: {id: role, name: role, role}}));
  await t.page.route('**/api/providers', route => json(route, list));
  await t.page.route('**/api/providers/prv-router/auth', route => json(route, {status: state}));
  await t.page.route('**/api/providers/presets', route => json(route, PRESETS));
  await t.page.route('**/api/providers/presets/oauth', route => json(route, PRESETS));
  await t.page.route('**/api/providers/oauth/settings', route => json(route, settings));
  await t.page.route('**/api/providers/oauth/settings/claude', route => {
    const body = route.request().postDataJSON();
    calls.push(['claude', body]); settings = {...settings, allow_claude: body.enabled};
    return json(route, body);
  });
  await t.page.route('**/api/providers/oauth/apps/hugging_face', route => {
    const body = route.request().postDataJSON();
    calls.push(['app', body]); settings = {...settings, apps: {hugging_face: true}};
    return json(route, {configured: true});
  });
  await t.page.route('**/api/providers/oauth/start', route => {
    const body = route.request().postDataJSON();
    calls.push(['start', body]);
    return json(route, body.preset === 'hugging_face'
      ? {id: 'device', status: 'pending', method: 'device', user_code: 'ABCD-1234', verification_url: 'https://huggingface.co/device', interval: 5}
      : {id: 'pkce', status: 'pending', method: 'pkce', authorize_url: 'https://openrouter.ai/auth?mock=1'});
  });
  await t.page.route('**/api/providers/oauth/attempts/*', route => json(route, {status: 'pending'}));
  await t.page.route('**/api/providers/oauth/attempts/pkce/paste', route => {
    calls.push(['paste', route.request().postDataJSON()]); state = 'present';
    return json(route, {id: 'pkce', status: 'complete', provider_id: 'prv-router'});
  });
  await t.page.route('**/api/providers/prv-router/oauth', route => {
    assert.equal(route.request().method(), 'DELETE');
    calls.push(['out']); state = 'signed_out';
    return json(route, {signed_out: true, vendor_revocation: 'not_supported'});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Providers', exact: true}).click();
  return {calls, panel: t.page.locator('#provider-sign-in')};
}

async function pick(t, panel, name) {
  const input = panel.getByRole('combobox', {name: 'Sign-in preset'});
  await input.scrollIntoViewIfNeeded();
  await input.click();
  await input.fill(name);
  await t.page.getByRole('option', {name: new RegExp(name)}).waitFor({timeout: 5000});
  await input.press('Enter');
}

module.exports = suite('m797', [
  {name: 'm797 registered app, API-key fallback, device code, link and local QR', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t);
    await panel.getByRole('button', {name: 'Add a sign-in'}).click();
    await pick(t, panel, 'Hugging Face');
    await panel.getByText('Register an OAuth app first.').waitFor();
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isDisabled());
    assert(await panel.getByRole('button', {name: 'Use API key instead'}).isEnabled());
    await panel.getByLabel('OAuth app client ID').fill('fixture-client');
    await panel.getByLabel('OAuth app client secret').fill('fake-registration-secret');
    await panel.getByRole('button', {name: 'Save OAuth app'}).click();
    await panel.getByText('Register an OAuth app first.').waitFor({state: 'hidden'});
    assert.equal(calls[0][1].client_secret, 'fake-registration-secret');
    await panel.getByLabel('Model', {exact: true}).fill('mock-model');
    await panel.getByRole('button', {name: 'Start sign-in', exact: true}).click();
    await panel.getByText('ABCD-1234', {exact: true}).waitFor();
    assert.equal(await panel.getByRole('link', {name: 'Open verification page'}).getAttribute('href'), 'https://huggingface.co/device');
    assert.match(await panel.getByRole('img', {name: /QR code/}).getAttribute('src'), /^data:image\/gif/);
    assert(await panel.getByRole('button', {name: 'Copy code'}).isVisible());
    assert(await panel.getByRole('button', {name: 'Copy verification link'}).isVisible());
    assert(!await panel.getByText('fake-registration-secret', {exact: true}).count());
    await t.shot(`m797-device-${t.vpName}.png`);
  }},
  {name: 'm797 expired sign-in, PKCE paste, and local sign-out', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t, 'operator');
    await panel.getByText('Sign-in expired', {exact: true}).waitFor();
    await panel.getByRole('button', {name: 'Sign in again', exact: true}).click();
    await panel.getByRole('button', {name: 'Start sign-in again'}).click();
    const link = panel.getByRole('link', {name: 'Open provider sign-in'});
    await link.waitFor();
    assert.match(await link.getAttribute('href'), /openrouter\.ai\/auth/);
    assert.equal(calls[0][1].provider_id, 'prv-router');
    const redirect = 'https://panel.example/api/providers/oauth/callback?state=mock&code=one-use';
    await panel.getByLabel('Redirect address').fill(redirect);
    await panel.getByRole('button', {name: 'Finish sign-in'}).click();
    await panel.getByText('Provider connected.').waitFor();
    assert.deepEqual(calls[1], ['paste', {redirect}]);
    assert(!await panel.getByText('one-use', {exact: false}).count());
    await panel.getByRole('button', {name: 'Sign out', exact: true}).click();
    await panel.getByRole('button', {name: 'Confirm sign out'}).click();
    await panel.getByText('Signed out', {exact: true}).waitFor();
  }},
  {name: 'm797 Claude is off until the operator confirms the warning', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t, 'operator');
    await panel.getByRole('button', {name: 'Add a sign-in'}).click();
    await pick(t, panel, 'Claude subscription');
    await panel.getByLabel('Model', {exact: true}).fill('mock-model');
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isDisabled());
    assert.match(await panel.getByRole('link', {name: "Read Anthropic's terms"}).getAttribute('href'), /legal-and-compliance/);
    await panel.getByRole('button', {name: 'Enable unofficial Claude sign-in'}).click();
    await panel.getByRole('button', {name: 'Confirm enable'}).click();
    await panel.getByRole('button', {name: 'Disable unofficial Claude sign-in'}).waitFor();
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isEnabled());
    assert.deepEqual(calls, [['claude', {enabled: true}]]);
  }},
]);
