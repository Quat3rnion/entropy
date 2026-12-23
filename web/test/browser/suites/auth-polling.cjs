// Audit fix (t_d9013ee5): a poll iteration still in flight when the gate closes must not schedule
// a new timer. Sign-out, session expiry and re-sign-in leave at most one active loop. The suite
// delays GET /api/health so a loop iteration stays in flight while the gate closes underneath it.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'auth-polling');
const {json} = require('./_shared.cjs');

const STATE = principal => ({required: true, env_forced: false, has_users: true, principal, route_hints: null});
const DELAY = 3000;
// One loop period is the iteration length (>= DELAY) plus a wait of three times that length; the windows
// below must contain the startup burst plus exactly one tick and no second one.
const PERIOD = 4 * DELAY;

module.exports = suite('auth-polling', [
  {name: 'polling stops for good at sign-out and expiry; re-sign-in resumes exactly one loop', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {page} = t;
    let principal = {id: 'p1', name: 'ana', role: 'admin'};
    let expired = false;
    const health = [];
    let loginAt = 0;
    page.on('request', r => {
      const u = new URL(r.url());
      if (u.pathname === '/api/health') health.push(Date.now());
      if (u.pathname === '/api/auth/login') loginAt = Date.now();
    });
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, STATE(expired ? null : principal)));
    await fake(t.page).route(['POST /api/auth/logout'], r => { principal = null; return json(r, {signed_out: true}); });
    await fake(t.page).route(['POST /api/auth/login'], r => { principal = {id: 'p1', name: 'ana', role: 'admin'}; return json(r, {token: 'tok', principal, created_at: '2026-12-01T10:00:00Z'}); });
    await fake(t.page).route(['GET /api/health'], async r => {
      const response = await r.fetch();
      await new Promise(resolve => setTimeout(resolve, DELAY));
      return expired ? json(r, {error: 'sign in required'}, 401) : r.fulfill({response});
    });
    const tick = page.waitForRequest(r => new URL(r.url()).pathname === '/api/health' && health.length >= 2, {timeout: 30000});
    await t.open();
    // Phase A: sign out while a loop iteration is in flight (its /api/health answer is delayed).
    // The first call is the startup burst; the second is a loop tick.
    await tick;
    await page.locator('[data-user-btn]').click();
    await page.locator('[data-sign-out]').click();
    await page.locator('[data-signin]').waitFor({timeout: 15000});
    const outAt = Date.now();
    await page.waitForTimeout(PERIOD + 1000); // longer than one loop period: a rescheduled iteration shows up here
    assert.deepEqual(health.filter(ts => ts > outAt), [], 'polling restarted after sign-out');
    // Phase B: sign in again; exactly one loop resumes (the startup burst plus one tick in the window).
    const gate = page.locator('[data-signin]');
    await gate.getByLabel('User name').fill('ana');
    await gate.getByLabel('Password', {exact: true}).fill('pw');
    await gate.getByRole('button', {name: 'Sign in', exact: true}).click();
    await page.locator('.topbar').waitFor({timeout: 15000});
    await page.waitForTimeout(PERIOD + 5000);
    assert.equal(health.filter(ts => ts >= loginAt - 500).length, 2, 're-sign-in must resume exactly one polling loop');
    // Phase C: an expired session closes the gate inside an in-flight iteration, as sign-out does.
    expired = true;
    await page.locator('[data-signin]').waitFor({timeout: 30000});
    const goneAt = Date.now();
    await page.waitForTimeout(PERIOD + 1000);
    assert.deepEqual(health.filter(ts => ts > goneAt), [], 'polling restarted after the session expired');
  }}
]);
