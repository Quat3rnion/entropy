const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm797');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const PRESETS = [
  {id: 'hugging_face', name: 'Hugging Face', kind: 'openai', base_url: 'https://router.huggingface.co/v1', auth: {oauth_device: {}}, sign_in: {registered_app: true}},
  {id: 'openrouter', name: 'OpenRouter', kind: 'openai', base_url: 'https://openrouter.ai/api/v1', auth: {oauth_pkce: {}}, sign_in: {}},
  {id: 'claude', name: 'Claude subscription', kind: 'anthropic', base_url: 'https://api.anthropic.com', auth: {oauth_pkce: {}}, sign_in: {unofficial: true, paste_code: true}},
];
const VIEWS = ['desktop', 'mobile'];

async function mount(t, role = 'admin', source = 'provider') {
  let settings = {apps: {}, allow_claude: false};
  let state = 'sign_in_expired';
  const calls = [];
  let start;
  const list = [{id: 'prv-router', name: 'Existing OpenRouter', kind: 'hosted', enabled: true,
    endpoint: 'https://openrouter.ai/api/v1', model: 'router-model', models: [],
    auth: {type: 'oauth', preset: 'openrouter'}}];
  await t.page.route('https://openrouter.ai/**', route => route.abort());
  await t.page.route('https://huggingface.co/**', route => route.abort());
  await fake(t.page).route(['GET /api/auth/state'], route => json(route, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await fake(t.page).route(['GET /api/providers'], route => json(route, list));
  await fake(t.page).route(['PUT /api/providers/{id}'], route => {
    const provider = list.find(p => p.id === route.params.id);
    const body = route.request().postDataJSON();
    calls.push(['edit', body]);
    provider.name = body.name; provider.model = body.model;
    return json(route, provider);
  });
  await fake(t.page).route(['GET /api/providers/{id}/auth'], route => json(route, {status: route.params.id === 'prv-router' ? state : 'present'}));
  await fake(t.page).route(['GET /api/providers/presets'], route => json(route, PRESETS));
  await fake(t.page).route(['GET /api/providers/presets/oauth'], route => json(route, PRESETS));
  await fake(t.page).route(['GET /api/providers/oauth/settings'], route => json(route, settings));
  await fake(t.page).route(['PUT /api/providers/oauth/settings/claude'], route => {
    const body = route.request().postDataJSON();
    calls.push(['claude', body]); settings = {...settings, allow_claude: body.enabled};
    return json(route, body);
  });
  await fake(t.page).route(['PUT /api/providers/oauth/apps/{preset}'], route => {
    const body = route.request().postDataJSON();
    calls.push(['app', body]); settings = {...settings, apps: {hugging_face: true}};
    return json(route, {configured: true});
  }, {url: '**/api/providers/oauth/apps/hugging_face'});
  await fake(t.page).route(['POST /api/providers/oauth/start'], route => {
    const body = route.request().postDataJSON();
    calls.push(['start', body]); start = body;
    return json(route, body.preset === 'hugging_face'
      ? {id: 'device', status: 'pending', method: 'device', user_code: 'ABCD-1234', verification_url: 'https://huggingface.co/device', interval: 5}
      : {id: 'pkce', status: 'pending', method: 'pkce', authorize_url: 'https://openrouter.ai/auth?mock=1'});
  });
  await fake(t.page).route(['GET /api/providers/oauth/attempts/{id}'], route => json(route, {id: route.params.id, status: 'pending'}));
  await fake(t.page).route(['POST /api/providers/oauth/attempts/{id}/paste'], route => {
    calls.push(['paste', route.request().postDataJSON()]);
    if (!start.provider_id) {
      if (!source) return json(route, {id: 'pkce', status: 'failed', message: 'Sign-in succeeded, but no chat model catalogue is available. No provider was added.'});
      const models = ['example-small', 'example-large'];
      list.push({...list[0], id: 'prv-new', name: start.name, model: '', models, model_source: source});
      return json(route, {id: 'pkce', status: 'complete', provider_id: 'prv-new', models, model_source: source});
    }
    state = 'present';
    return json(route, {id: 'pkce', status: 'complete', provider_id: 'prv-router'});
  }, {url: '**/api/providers/oauth/attempts/pkce/paste'});
  await fake(t.page).route(['DELETE /api/providers/{id}/oauth'], route => {
    assert.equal(route.request().method(), 'DELETE');
    calls.push(['out']); state = 'signed_out';
    return json(route, {signed_out: true, vendor_revocation: 'not_supported'});
  }, {url: '**/api/providers/prv-router/oauth'});
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Providers', exact: true}).click();
  return {calls, panel: t.page.locator('#provider-sign-in')};
}

module.exports = suite('m797', [
  {name: 'm797 registered app, API-key fallback, device code, link and local QR', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t);
    // M7.40: Add provider opens the catalog picker; a sign-in preset opens this panel with the preset chosen.
    await H.addProvider(t, 'hugging_face');
    await t.page.waitForFunction(() => document.querySelector('#provider-sign-in [role=combobox]')?.value === 'Hugging Face', null, {timeout: 5000});
    await panel.getByText('Register an OAuth app first.').waitFor();
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isDisabled());
    assert(await panel.getByRole('button', {name: 'Use API key instead'}).isEnabled());
    await panel.getByLabel('OAuth app client ID').fill('fixture-client');
    await panel.getByLabel('OAuth app client secret').fill('fake-registration-secret');
    await panel.getByRole('button', {name: 'Save OAuth app'}).click();
    await panel.getByText('Register an OAuth app first.').waitFor({state: 'hidden'});
    assert.equal(calls[0][1].client_secret, 'fake-registration-secret');
    assert.equal(await panel.getByLabel(/^Model/).count(), 0, 'OAuth does not ask for a model');
    await panel.getByRole('button', {name: 'Start sign-in', exact: true}).click();
    await panel.getByText('ABCD-1234', {exact: true}).waitFor();
    assert(!('model' in calls.find(([op]) => op === 'start')[1]));
    assert.equal(await panel.getByRole('link', {name: 'Open verification page'}).getAttribute('href'), 'https://huggingface.co/device');
    assert.match(await panel.getByRole('img', {name: /QR code/}).getAttribute('src'), /^data:image\/gif/);
    assert(await panel.getByRole('button', {name: 'Copy code'}).isVisible());
    assert(await panel.getByRole('button', {name: 'Copy verification link'}).isVisible());
    assert(!await panel.getByText('fake-registration-secret', {exact: true}).count());
    await t.shot(`m797-device-${t.vpName}.png`);
  }},
  {name: 'm797 expired sign-in, PKCE paste, and local sign-out', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t, 'operator');
    // M7.40: the sign-in state and Sign in again / Sign out are on the provider card.
    const card = t.page.locator('[data-provider="prv-router"]');
    await card.locator('[data-auth]', {hasText: 'sign-in expired'}).waitFor();
    await card.getByRole('button', {name: 'Sign in to Existing OpenRouter again'}).click();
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
    await card.locator('[data-auth]', {hasText: 'signed in'}).waitFor();
    await card.getByRole('button', {name: 'Sign out', exact: true}).click();
    await card.getByRole('button', {name: 'Confirm sign out'}).click();
    await card.locator('[data-auth]', {hasText: 'signed out'}).waitFor();
    assert.equal(await card.getByRole('button', {name: 'Sign out', exact: true}).count(), 0);
  }},
  {name: 'm797 Claude is off until the operator confirms the warning', viewports: VIEWS, fn: async t => {
    const {panel, calls} = await mount(t, 'operator');
    await H.addProvider(t, 'claude');
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isDisabled());
    assert.match(await panel.getByRole('link', {name: "Read Anthropic's terms"}).getAttribute('href'), /legal-and-compliance/);
    await panel.getByRole('button', {name: 'Enable unofficial Claude sign-in'}).click();
    await panel.getByRole('button', {name: 'Confirm enable'}).click();
    await panel.getByRole('button', {name: 'Disable unofficial Claude sign-in'}).waitFor();
    assert(await panel.getByRole('button', {name: 'Start sign-in', exact: true}).isEnabled());
    assert.deepEqual(calls, [['claude', {enabled: true}]]);
  }},
  ...['provider', 'models.dev', null].map(source => ({
    name: `m797 new OAuth connection with ${source ?? 'no model list'}`, viewports: VIEWS, fn: async t => {
      const {panel, calls} = await mount(t, 'admin', source);
      await H.addProvider(t, 'openrouter');
      const start = panel.getByRole('button', {name: 'Start sign-in', exact: true});
      await start.waitFor();
      assert(await start.isEnabled(), 'A model is not required to start sign-in');
      await panel.getByLabel('Provider name').focus();
      await t.page.keyboard.press('Tab');
      assert(await start.evaluate(el => el === document.activeElement));
      await t.page.keyboard.press('Enter');
      const redirect = panel.getByLabel('Redirect address');
      await redirect.fill('https://panel.example/api/providers/oauth/callback?state=mock&code=sample');
      await redirect.press('Tab');
      await t.page.keyboard.press('Enter');
      assert(!('model' in calls[0][1]));
      const card = t.page.locator('[data-provider="prv-new"]');
      if (!source) {
        await panel.getByRole('alert').filter({hasText: 'No provider was added'}).waitFor();
        assert(await start.isEnabled(), 'A failed attempt can be retried');
        assert.equal(await card.count(), 0);
        return;
      }
      const result = panel.getByRole('status').filter({hasText: '2 models'});
      await result.waitFor();
      assert.match(await result.innerText(), source === 'provider' ? /from the provider/i : /models\.dev.*not verified for this account/i);
      assert.match(await result.innerText(), /inference was not tested/i);
      assert.equal(await panel.getByRole('combobox').count(), 0, 'No second setup step');
      await card.getByText('No default model').waitFor();
      await card.locator('[data-models-line] summary').click();
      const discovered = card.getByRole('list', {name: 'Discovered models of OpenRouter', exact: true});
      for (const model of ['example-small', 'example-large']) await discovered.getByText(model, {exact: true}).waitFor();
      if (source === 'models.dev') await card.getByText(/not verified for this account/i).waitFor();
      await result.scrollIntoViewIfNeeded();
      await t.shot(`m797-${source}-${t.vpName}.png`);
      if (source === 'models.dev') {
        await card.getByRole('button', {name: 'Edit provider OpenRouter'}).click();
        const form = t.page.locator('#pv-form');
        await form.getByLabel('Name (required)', {exact: true}).fill('Renamed OpenRouter');
        const save = form.getByRole('button', {name: 'Save changes'});
        assert(await save.isEnabled(), 'Renaming an OAuth provider must not require a default');
        assert.equal(await form.getByRole('combobox', {name: /model/i}).inputValue(), '');
        await save.click();
        await card.getByText('Renamed OpenRouter', {exact: true}).waitFor();
        assert.equal(calls.at(-1)[1].model, '');
        assert.deepEqual(calls.at(-1)[1].models, ['example-small', 'example-large']);
      }
    },
  })),
]);
