const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const {version: panelVersion} = require('../../../package.json');
const version = '999.0.0-rc.12', tag = 'v' + version;
const release = {version, tag, prerelease: true, url: 'https://github.com/Quat3rnion/entropy/releases/tag/' + tag};
const result = (status, release) => ({status, release, checked_at: new Date().toISOString()});

module.exports = suite('updates', [
  {name: 'panel updates: startup stays responsive; manual check and cached failure are visible in Control Center', viewports: ['desktop', 'mobile'], fn: async t => {
    const fake = controller(t.page, 'updates'), calls = [];
    let finish;
    const delayed = new Promise(r => { finish = r; });
    await fake.route(['GET /api/updates', 'POST /api/updates/check'], async (r, request) => {
      calls.push([request.method(), request.postData()]);
      if (request.method() === 'GET') { await delayed; return json(r, result('ok', release)); }
      return json(r, result('unavailable', release));
    });
    await t.page.goto(t.BASE);
    // No request for updates may hold the rest of the shell or its navigation.
    await t.page.locator('.topbar').waitFor();
    await t.openRail();
    await t.page.locator('#view-settings').click();
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Updates', exact: true}).click();
    const section = t.page.getByRole('region', {name: 'Panel updates'});
    const check = section.getByRole('button', {name: 'Check now'});
    await section.getByText('Checking…').waitFor();
    assert.ok(await check.isDisabled());
    finish();
    await section.getByText('Update available', {exact: true}).waitFor();
    assert.ok(await section.getByText(panelVersion, {exact: true}).isVisible());
    assert.ok(await section.getByText(version, {exact: true}).isVisible());
    assert.ok(await section.getByText('Pre-release', {exact: true}).isVisible());
    const notes = section.getByRole('link', {name: 'Release notes on GitHub'});
    assert.equal(await notes.getAttribute('href'), release.url);
    await notes.focus(); await t.page.keyboard.press('Tab');
    assert.ok(await check.evaluate(e => document.activeElement === e));
    await section.scrollIntoViewIfNeeded();
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`after-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await section.getByText('Check unavailable', {exact: true}).waitFor();
    assert.ok(await section.getByText('Last known release').isVisible());
    assert.equal(await section.getByText('Update available', {exact: true}).count(), 0);
    assert.deepEqual(calls, [['GET', null], ['POST', null]]);
  }},
  {name: 'panel updates: notification opens details, an older cached result is not shown as current', fn: async t => {
    const fake = controller(t.page, 'updates');
    await fake.json('GET /api/updates', result('ok', release));
    await fake.json('POST /api/updates/check', {...result('ok', release), checked_at: '2025-01-01T00:00:00Z'});
    await t.page.goto(t.BASE);
    const details = t.page.getByRole('button', {name: 'View update'});
    await details.focus(); await t.page.keyboard.press('Enter');
    const section = t.page.getByRole('region', {name: 'Panel updates'});
    await section.waitFor();
    assert.ok(await section.getByRole('heading').evaluate(el => el === document.activeElement));
    await section.getByRole('button', {name: 'Check now'}).click();
    await section.getByText('Last known result').waitFor();
    await t.go('board'); assert.equal(await details.count(), 0);
  }},
  {name: 'panel updates: unsupported controller reports the missing check without a startup alert', allowResourceErrors: true, fn: async t => {
    const fake = controller(t.page, 'updates');
    await fake.json('GET /api/updates', {error: 'Not found'}, 404);
    await t.page.goto(t.BASE + '?view=settings');
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Updates', exact: true}).click();
    await t.page.getByText('This controller does not support update checks.').waitFor();
    assert.equal(await t.page.locator('p[role=alert]').count(), 0);
    assert.equal(await t.page.getByRole('link', {name: 'Release notes on GitHub'}).count(), 0);
  }},
  {name: 'panel updates: the installed version is not an update; a long version with an untrusted link never becomes a notification', viewports: ['mobile'], fn: async t => {
    const fake = controller(t.page, 'updates'), tag = 'v' + panelVersion;
    await fake.json('GET /api/updates', result('ok', {tag, version: panelVersion, prerelease: false, url: 'https://github.com/Quat3rnion/entropy/releases/tag/' + tag}));
    const long = '999.0.0-' + 'candidate'.repeat(30);
    await fake.json('POST /api/updates/check', result('ok', {tag: 'v' + long, version: long, prerelease: true, url: 'https://example.invalid/release'}));
    await t.page.goto(t.BASE + '?view=settings');
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Updates', exact: true}).click();
    const section = t.page.getByRole('region', {name: 'Panel updates'});
    await section.getByText('No newer release at last check').waitFor();
    await section.getByRole('button', {name: 'Check now'}).click();
    await section.getByText('Release not verified').waitFor();
    assert.equal(await section.getByRole('link').count(), 0);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }},
  {name: 'panel updates: no check before sign-in or without permission', fn: async t => {
    const fake = controller(t.page, 'updates'), calls = [];
    const auth = {required: true, has_users: true, env_forced: false, route_hints: [], principal: null};
    await fake.json('GET /api/auth/state', () => auth);
    await fake.route(['GET /api/updates', 'POST /api/updates/check'], (r, req) => { calls.push(req.method()); return json(r, result('ok', release)); });
    await t.page.goto(t.BASE + '?view=settings');
    await t.page.locator('[data-signin]').waitFor();
    auth.principal = {id: 'viewer', name: 'Viewer', role: 'viewer'};
    await t.page.reload();
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Updates', exact: true}).click();
    await t.page.getByText('The controller did not report access for this action.').waitFor();
    assert.ok(await t.page.getByRole('button', {name: 'Check now'}).isDisabled());
    assert.deepEqual(calls, []);
  }},
  {name: 'panel updates: wait for the first healthy controller, then perform just one startup check', allowResourceErrors: true, fn: async t => {
    const fake = controller(t.page, 'updates'), calls = [];
    let offline = true;
    const healthy = {status: 'ok', version: panelVersion, sandbox_warmup: 'not_required', storage: {backend: 'sqlite', durability: 'local'}, event_log: {state: 'off'}};
    await fake.route(['GET /api/health'], r => offline ? r.abort('connectionrefused') : json(r, healthy));
    await fake.route(['GET /api/updates'], r => { calls.push('GET'); return json(r, result('ok', null)); });
    await t.page.goto(t.BASE + '?view=settings');
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Updates', exact: true}).click();
    const section = t.page.getByRole('region', {name: 'Panel updates'});
    await section.getByText('The controller is offline.').waitFor();
    assert.ok(await section.getByRole('button', {name: 'Check now'}).isDisabled());
    assert.deepEqual(calls, []);
    offline = false;
    await section.getByText('No release reported').waitFor();
    await t.go('board'); await t.go('settings');
    assert.deepEqual(calls, ['GET']);
  }},
  {name: 'panel updates: a 401 at startup is checked again after sign-in (t_c5c14e97 review)', allowResourceErrors: true, fn: async t => {
    const fake = controller(t.page, 'updates'), calls = [];
    let signedIn = true, rejectNext = true;
    const state = () => ({required: true, has_users: true, env_forced: false, route_hints: [{method: 'GET', path: '/updates', allowed: true, required: 'viewer'}],
      principal: signedIn ? {id: 'p1', name: 'ana', role: 'admin'} : null});
    await fake.json('GET /api/auth/state', state);
    await fake.route(['POST /api/auth/login'], r => { signedIn = true; return json(r, {token: 'x', principal: {id: 'p1', name: 'ana', role: 'admin'}, created_at: '2026-12-01T10:00:00Z'}); });
    await fake.route(['GET /api/updates'], r => {
      calls.push('GET');
      if (rejectNext) { rejectNext = false; signedIn = false; return json(r, {error: 'sign in required'}, 401); }
      return json(r, result('ok', release));
    });
    await t.page.goto(t.BASE);
    const gate = t.page.locator('[data-signin]');
    await gate.waitFor();
    assert.deepEqual(calls, ['GET']);
    await gate.getByLabel('User name').fill('ana'); await gate.getByLabel('Password', {exact: true}).fill('pw');
    await gate.getByRole('button', {name: 'Sign in', exact: true}).click();
    await t.page.getByRole('button', {name: 'View update'}).waitFor({timeout: 10000});
    assert.deepEqual(calls, ['GET', 'GET']);
  }}
]);
