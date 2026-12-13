// 5.04 (audit 10caff9, t_de5576ab): provider sign-in guidance. Availability is shown before Start,
// the paste field accepts Enter, cancellation is explicit and stops the controller polling, terminal
// states are distinct, and a vendor slow-down is stated instead of hiding behind a growing interval.
// Catalogue, sign-in panel and every OAuth request are faked; no live provider is contacted.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'provider-sign-in');
const H = require('./orchestrator.cjs').helpers;

const PRESETS = [
  {id: 'openrouter', name: 'OpenRouter', kind: 'openai', base_url: 'https://openrouter.ai/api/v1',
    auth: {oauth_pkce: {authorize: 'https://openrouter.ai/auth', token: 'https://openrouter.ai/api/v1/auth/keys', scope: ''}},
    verified: true, sign_in: {unofficial: false, registered_app: false, paste_code: false, models_available: true}},
  {id: 'gemini-cli', name: 'Gemini CLI (Code Assist)', kind: 'gemini', base_url: 'https://cloudcode-pa.googleapis.com',
    auth: {oauth_pkce: {authorize: 'https://accounts.google.com/o/oauth2/v2/auth', token: 'https://oauth2.googleapis.com/token', scope: ''}},
    verified: true, sign_in: {unofficial: true, registered_app: false, paste_code: true, models_available: false}},
  {id: 'codex', name: 'Codex (ChatGPT subscription)', kind: 'openai', base_url: 'https://chatgpt.com/backend-api/codex',
    auth: {oauth_device: {authorize: 'https://auth.openai.com/codex/device', device: 'https://auth.openai.com/api/accounts/deviceauth/usercode', token: 'https://auth.openai.com/oauth/token', scope: ''}},
    verified: true, sign_in: {unofficial: true, registered_app: false, paste_code: false, models_available: true}}
];
const PKCE_PENDING = {id: 'att-1', status: 'pending', method: 'pkce', authorize_url: 'https://openrouter.ai/auth?state=fixture', paste_code: false};
const device = (interval, slow) => ({id: 'att-1', status: 'pending', method: 'device', user_code: 'ABCD-EFGH',
  verification_url: 'https://auth.openai.com/codex/device', interval, ...(slow ? {slow_down: true} : {})});
const COMPLETE = {id: 'att-1', status: 'complete', provider_id: 'prv-1', model_source: 'provider', models: ['vendor/mock']};

// One fake OAuth conversation. startResponse is what POST start answers; the status fixture is a
// queue of later answers (the default repeats startResponse); paste and cancel answer their fixed views.
function flow(t, startResponse, {paste = COMPLETE, cancel = {id: 'att-1', status: 'cancelled', message: 'Sign-in was cancelled.'}} = {}) {
  const st = {starts: [], pastes: [], cancels: [], statusGets: 0, startResponse, statusQueue: [], paste, cancel};
  fake(t.page).route(['POST /api/providers/oauth/start'], r => {
    st.starts.push(r.request().postDataJSON());
    return json(r, st.startResponse);
  });
  fake(t.page).route(['GET /api/providers/oauth/attempts/{id}'], r => {
    st.statusGets++;
    return json(r, st.statusQueue.shift() ?? st.startResponse);
  });
  fake(t.page).route(['POST /api/providers/oauth/attempts/{id}/paste'], r => {
    st.pastes.push(r.request().postDataJSON());
    return json(r, st.paste);
  });
  fake(t.page).route(['POST /api/providers/oauth/attempts/{id}/cancel'], async r => {
    st.cancels.push(r.request().postDataJSON());
    if (st.holdCancel) await st.holdCancel;
    return json(r, st.cancel);
  });
  return st;
}
async function signInPanel(t, preset) {
  await H.cc(t, 'Providers');
  await H.addProvider(t, preset);
  return t.page.locator('#provider-sign-in');
}
const startButton = panel => panel.getByRole('button', {name: /^Start sign-in$/});
const closePanel = async panel => { await panel.getByRole('button', {name: 'Close'}).click(); await panel.waitFor({state: 'detached'}); };

module.exports = suite('provider-sign-in', [
  {name: 'provider sign-in: an unavailable preset says so before Start and does not offer it as working; an available preset offers Start', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'Admin', role: 'admin'}}));
    fake(t.page).route(['GET /api/providers'], r => json(r, []));
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false}));
    const st = flow(t, PKCE_PENDING);
    const panel = await signInPanel(t, 'gemini-cli');
    await panel.getByRole('heading', {name: 'Sign in to Gemini CLI (Code Assist)'}).waitFor();
    const note = panel.locator('[data-signin-unavailable]');
    await note.waitFor();
    assert.match(await note.innerText(), /Sign-in is unavailable/);
    assert.ok(await startButton(panel).isDisabled(), 'unavailable sign-in offered as working');
    await H.addProvider(t, 'openrouter');
    const open = startButton(panel);
    await open.waitFor();
    assert.ok(!(await open.isDisabled()), 'available sign-in not offered');
    assert.equal(st.starts.length, 0, 'Start pressed without a click');
    await H.noOverflow(t);
  }},
  {name: 'provider sign-in: keyboard-only start and Enter submit the paste field; completion states the catalogue and stops polling', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'Admin', role: 'admin'}}));
    fake(t.page).route(['GET /api/providers'], r => json(r, []));
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false}));
    const st = flow(t, PKCE_PENDING);
    const panel = await signInPanel(t, 'openrouter');
    const start = startButton(panel);
    await start.focus();
    await t.page.keyboard.press('Enter');
    await panel.locator('[data-provider-pkce]').waitFor();
    const input = panel.locator('[data-provider-pkce] input');
    await input.fill('https://openrouter.ai/auth?state=fixture&code=abc');
    await input.press('Enter');
    const done = panel.locator('p.note[role="status"]');
    await done.waitFor();
    assert.equal(st.pastes.length, 1, 'Enter in the paste field did not submit');
    assert.equal(st.pastes[0].redirect, 'https://openrouter.ai/auth?state=fixture&code=abc');
    assert.match(await done.innerText(), /Provider added with 1 model from the provider/);
    assert.ok(await panel.getByRole('button', {name: 'Close'}).evaluate(e => e === document.activeElement), 'focus did not move to Close after completion');
    await t.page.waitForTimeout(1500); // let any in-flight poll finish
    const before = st.statusGets;
    await t.page.waitForTimeout(2500);
    assert.equal(st.statusGets, before, 'the panel kept polling after completion');
    await H.noOverflow(t);
  }},
  {name: 'provider sign-in: Cancel stops a pending device sign-in, restores the form and stops polling', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'Admin', role: 'admin'}}));
    fake(t.page).route(['GET /api/providers'], r => json(r, []));
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false}));
    const st = flow(t, device(5, false));
    const panel = await signInPanel(t, 'codex');
    await startButton(panel).click();
    await panel.locator('[data-provider-device]').waitFor();
    await panel.getByRole('button', {name: 'Cancel sign-in'}).click();
    const done = panel.locator('p.note[role="status"]');
    await done.waitFor();
    assert.match(await done.innerText(), /Sign-in cancelled\./);
    assert.equal(st.cancels.length, 1, 'Cancel sent no request');
    await startButton(panel).waitFor();
    await t.page.waitForTimeout(300); // let any in-flight poll finish
    const before = st.statusGets;
    await t.page.waitForTimeout(2500);
    assert.equal(st.statusGets, before, 'the panel kept polling after cancellation');
    await H.noOverflow(t);
  }},
  {name: 'provider sign-in: a vendor slow-down is stated, and expired, denied, cancelled and failed are distinct alerts with a retry path', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'Admin', role: 'admin'}}));
    fake(t.page).route(['GET /api/providers'], r => json(r, []));
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false}));
    const st = flow(t, device(10, true));
    let panel = await signInPanel(t, 'codex');
    await startButton(panel).click();
    const slow = panel.locator('[data-slow-down]');
    await slow.waitFor();
    assert.match(await slow.innerText(), /slow/i);
    assert.match(await panel.locator('[data-provider-device]').innerText(), /every 10 seconds/);
    await closePanel(panel);
    const terminals = [
      ['expired', 'Sign-in expired. Sign in again.'],
      ['denied', 'The provider did not approve sign-in.'],
      ['cancelled', 'Sign-in was cancelled.'],
      ['failed', 'The sign-in service rejected the request.']
    ];
    for (const [status, message] of terminals) {
      st.startResponse = PKCE_PENDING;
      st.statusQueue = [{id: 'att-1', status, message}];
      panel = await signInPanel(t, 'openrouter');
      await startButton(panel).click();
      const alert = panel.locator(`[data-signin-status="${status}"]`);
      await alert.waitFor();
      assert.match(await alert.innerText(), new RegExp(message.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
      assert.match(await alert.innerText(), /start sign-in again/i);
      await closePanel(panel);
    }
    await H.noOverflow(t);
  }},
  {name: 'provider sign-in: a cancel that loses to completion shows the saved provider and one refresh with no duplicate retry; a cancel that loses to expiry shows the expired reason', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'Admin', role: 'admin'}}));
    let providerGets = 0;
    fake(t.page).route(['GET /api/providers'], r => { providerGets++; return json(r, []); });
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS), {url: /\/api\/providers\/presets(\/oauth)?$/});
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false}));
    const st = flow(t, device(5, false));
    let panel = await signInPanel(t, 'codex');
    await startButton(panel).click();
    await panel.locator('[data-provider-device]').waitFor();
    // The completion won the race: the cancel must honour it, refresh once and offer no retry.
    st.cancel = COMPLETE;
    let release;
    st.holdCancel = new Promise(resolve => { release = resolve; });
    st.statusQueue.push(COMPLETE);
    const baseline = providerGets;
    await panel.getByRole('button', {name: 'Cancel sign-in'}).click();
    const done = panel.locator('p.note[role="status"]');
    try { await done.waitFor({timeout: 5000}); } finally { release(); }
    await t.page.waitForLoadState('networkidle');
    assert.match(await done.innerText(), /Provider added with 1 model from the provider/);
    assert.ok(!(await panel.innerText()).includes('Sign-in cancelled.'), 'a saved sign-in was reported as cancelled');
    assert.equal(providerGets, baseline + 1, 'completion must refresh the provider list exactly once');
    assert.ok(await panel.getByRole('button', {name: 'Close'}).evaluate(e => e === document.activeElement), 'focus did not move to Close after completion');
    assert.equal(await startButton(panel).count(), 0, 'a completed sign-in still offers Start');
    await closePanel(panel);
    // Cancel can also be the first response to report completion.
    st.holdCancel = null;
    panel = await signInPanel(t, 'codex');
    await startButton(panel).click();
    await panel.locator('[data-provider-device]').waitFor();
    const beforeCancel = providerGets;
    await panel.getByRole('button', {name: 'Cancel sign-in'}).click();
    await panel.getByText(/Provider added with 1 model from the provider/).waitFor();
    await t.page.waitForLoadState('networkidle');
    assert.equal(providerGets, beforeCancel + 1);
    await closePanel(panel);
    // The expiry won the race: the cancel must not rewrite it.
    st.cancel = {id: 'att-1', status: 'expired', message: 'Sign-in expired. Sign in again.'};
    panel = await signInPanel(t, 'codex');
    await startButton(panel).click();
    await panel.locator('[data-provider-device]').waitFor();
    await panel.getByRole('button', {name: 'Cancel sign-in'}).click();
    const alert = panel.locator('[data-signin-status="expired"]');
    await alert.waitFor();
    assert.match(await alert.innerText(), /Sign-in expired\. Sign in again\./);
    assert.ok(!(await panel.innerText()).includes('Sign-in cancelled.'), 'an expired sign-in was reported as cancelled');
    await H.noOverflow(t);
  }}
]);
