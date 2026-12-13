// Plan item 3.09 (audit 10caff9, t_9fe44708): provider and auth reads in Settings, and settings polls while the tab is hidden.
//
// Two parts:
// 1. Trace (opt-in, P309_MEASURE=1): one 60 s request trace per Settings section against a scratch controller that has
//    20 providers. Each trace is one JSON line on stdout ("# p309 {...}") and is appended to P309_REPORT when it is set.
//    The lines are the before/after evidence; the assertions only catch a broken measurement.
//      TMPDIR=/arboretum SUITES=provider-reads P309_MEASURE=1 P309_REPORT=<file.jsonl> BASE_URL=... npm run test:browser
// 2. Regression (always runs, fake controller, read-only): the Agents section reads GET /api/providers once for both of
//    its panels, a credential change reads the list again, a new account does not reuse a read of the old account, and
//    the Messaging poll stops while the tab is hidden and reads again when it is visible.
const fs = require('node:fs');
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'provider-reads');

const REPORT = process.env.P309_REPORT || '';
const GATED = () => { if (process.env.P309_MEASURE !== '1') throw new Skip('opt-in trace: set P309_MEASURE=1 and use a scratch controller with 20 providers'); };
function emit(label, obj) {
  const line = JSON.stringify({label, ...obj});
  console.log('# p309 ' + line);
  if (REPORT) fs.appendFileSync(REPORT, line + '\n');
}

// The page cannot be hidden in headless Chromium, so the test owns document.hidden and visibilityState.
const VISIBILITY = () => {
  let hidden = false;
  Object.defineProperty(Document.prototype, 'hidden', {configurable: true, get: () => hidden});
  Object.defineProperty(Document.prototype, 'visibilityState', {configurable: true, get: () => (hidden ? 'hidden' : 'visible')});
  window.__setHidden = value => { hidden = value; document.dispatchEvent(new Event('visibilitychange')); };
};
const setHidden = (t, value) => t.page.evaluate(v => window.__setHidden(v), value);

// Path with IDs folded, so 20 auth reads count under one key.
const shape = pathname => pathname.replace(/^\/api\/providers\/(?!presets|oauth)[^/]+/, '/api/providers/{id}')
  .replace(/^\/api\/projects\/[^/]+/, '/api/projects/{id}').replace(/^\/api\/cards\/[^/]+/, '/api/cards/{id}');
function recorder(t) {
  const log = [];
  t.page.on('request', r => {
    const u = new URL(r.url());
    if (u.pathname.startsWith('/api/')) log.push({at: Date.now(), method: r.method(), path: u.pathname, query: u.search, hidden: null});
  });
  return log;
}
function summary(log, from, to = Infinity) {
  const sel = log.filter(x => x.at >= from && x.at <= to);
  const by = {}; for (const x of sel) { const k = `${x.method} ${shape(x.path)}`; by[k] = (by[k] ?? 0) + 1; }
  // Identical reads: the same method, path and query more than once in the window.
  const same = {}; for (const x of sel) { const k = `${x.method} ${x.path}${x.query}`; same[k] = (same[k] ?? 0) + 1; }
  const duplicates = Object.values(same).reduce((n, c) => n + (c > 1 ? c - 1 : 0), 0);
  return {requests: sel.length, duplicates, byPath: Object.fromEntries(Object.entries(by).sort((a, b) => b[1] - a[1]))};
}
const section = async (t, name) => {
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name, exact: true}).click();
};
const count = (log, from, method, re) => log.filter(x => x.at >= from && x.method === method && re.test(x.path)).length;

// ---- fake controller fixtures for the regression part ----
const provider = n => ({id: `prov-${n}`, name: `Provider ${n}`, kind: 'local', protocol: 'openai', model: `model-${n}`, endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'none'}, enabled: true, models: []});
const PROVIDERS = Array.from({length: 20}, (_, i) => provider(i + 1));
const STATE = principal => ({required: true, env_forced: false, has_users: true, principal, route_hints: null});
async function fakeProviders(t, opts = {}) {
  const f = fake(t.page);
  await f.route(['GET /api/providers'], r => json(r, opts.list ? opts.list() : PROVIDERS));
  await f.route(['GET /api/providers/{id}/auth'], r => json(r, {status: 'not_required'}));
}

const MEASURE_MS = 60000;
module.exports = suite('provider-reads', [
  // ---- 1. trace ----
  {name: 'p309 trace: Settings > Agents, 60 s with 20 providers', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    GATED();
    const log = recorder(t);
    await t.open({view: 'settings'});
    const start = Date.now();
    await section(t, 'Agents');
    await t.page.waitForTimeout(MEASURE_MS);
    const s = summary(log, start);
    const providers = s.byPath['GET /api/providers'] ?? 0;
    assert.ok(providers > 0, 'the trace saw no provider read');
    emit('agents-60s', {providers: (await t.page.evaluate(() => fetch('/api/providers').then(r => r.json()))).length, ...s});
  }},
  {name: 'p309 trace: Settings > Providers, 60 s with 20 providers', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    GATED();
    const log = recorder(t);
    await t.open({view: 'settings'});
    const start = Date.now();
    await section(t, 'Providers');
    await t.page.waitForTimeout(MEASURE_MS);
    const s = summary(log, start);
    assert.ok((s.byPath['GET /api/providers'] ?? 0) > 0, 'the trace saw no provider read');
    emit('providers-60s', s);
  }},
  {name: 'p309 trace: Agents then Providers then Agents, 60 s', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    GATED();
    const log = recorder(t);
    await t.open({view: 'settings'});
    const start = Date.now();
    for (const name of ['Agents', 'Providers', 'Agents']) { await section(t, name); await t.page.waitForTimeout(MEASURE_MS / 3); }
    emit('switch-60s', summary(log, start));
  }},
  {name: 'p309 trace: Settings > Messaging, 30 s visible then 30 s hidden', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    GATED();
    await t.ctx.addInitScript(VISIBILITY);
    const log = recorder(t);
    await t.open({view: 'settings'});
    await section(t, 'Messaging');
    const start = Date.now();
    await t.page.waitForTimeout(MEASURE_MS / 2);
    const mid = Date.now();
    await setHidden(t, true);
    await t.page.waitForTimeout(MEASURE_MS / 2);
    emit('messaging-visible-30s', summary(log, start, mid));
    emit('messaging-hidden-30s', summary(log, mid + 200));
  }},
  {name: 'p309 trace: Hosts, 30 s visible then 30 s hidden', needs: ['project'], viewports: ['desktop'], noWaitRows: true, fn: async t => {
    GATED();
    await t.ctx.addInitScript(VISIBILITY);
    const log = recorder(t);
    await t.open({view: 'hosts'});
    const start = Date.now();
    await t.page.waitForTimeout(MEASURE_MS / 2);
    const mid = Date.now();
    await setHidden(t, true);
    await t.page.waitForTimeout(MEASURE_MS / 2);
    emit('hosts-visible-30s', summary(log, start, mid));
    emit('hosts-hidden-30s', summary(log, mid + 200));
  }},

  // ---- 2. regression ----
  {name: 'Agents section reads the provider list once for its panels; Refresh in Model routes reads it again', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    await fakeProviders(t);
    const log = recorder(t);
    await t.open({view: 'settings'});
    const start = Date.now();
    await section(t, 'Agents');
    await t.page.locator('#mr-h').waitFor();
    await t.page.waitForTimeout(1500);
    assert.equal(count(log, start, 'GET', /^\/api\/providers$/), 1, 'the Agents section must read GET /api/providers once for both panels');
    assert.equal(count(log, start, 'GET', /^\/api\/providers\/[^/]+\/auth$/), PROVIDERS.length, 'each provider credential is read once');
    const refresh = Date.now();
    await t.page.locator('section[aria-labelledby="mr-h"]').getByRole('button', {name: 'Refresh', exact: true}).click();
    await t.page.waitForTimeout(1200);
    assert.equal(count(log, refresh, 'GET', /^\/api\/providers$/), 1, 'Refresh must read the provider list again, not reuse the old answer');
    assert.equal(count(log, refresh, 'GET', /^\/api\/providers\/[^/]+\/auth$/), PROVIDERS.length, 'Refresh must read each credential again');
  }},
  {name: 'a new account does not reuse a provider read that started for the previous account', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    let principal = {id: 'p1', name: 'ana', role: 'admin'};
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, STATE(principal)));
    let release, reads = 0;
    const gate = new Promise(resolve => { release = resolve; });
    // The first read of the list stays in flight until the account changed; the next read answers at once.
    await fake(t.page).route(['GET /api/providers'], async r => { if (++reads === 1) await gate; return json(r, reads === 1 ? [provider(1)] : PROVIDERS); });
    await fake(t.page).route(['GET /api/providers/{id}/auth'], r => json(r, {status: 'not_required'}));
    await fake(t.page).route(['POST /api/auth/logout'], r => { principal = null; return json(r, {signed_out: true}); });
    await fake(t.page).route(['POST /api/auth/login'], r => { principal = {id: 'p2', name: 'bo', role: 'admin'}; return json(r, {token: 'tok', principal, created_at: '2026-12-01T10:00:00Z'}); });
    const log = recorder(t);
    await t.open({view: 'settings'});
    await section(t, 'Agents');
    await t.page.waitForTimeout(500);
    await t.page.locator('[data-user-btn]').click();
    await t.page.locator('[data-sign-out]').click();
    const gateForm = t.page.locator('[data-signin]');
    await gateForm.waitFor({timeout: 15000});
    await gateForm.getByLabel('User name').fill('bo');
    await gateForm.getByLabel('Password', {exact: true}).fill('pw');
    const signed = Date.now();
    await gateForm.getByRole('button', {name: 'Sign in', exact: true}).click();
    await t.page.locator('.topbar').waitFor({timeout: 15000});
    if (!(await t.page.locator('#mr-h').count())) { await t.go('settings'); await section(t, 'Agents'); }
    await t.page.locator('#mr-h').waitFor();
    await t.page.waitForTimeout(800);
    release();
    await t.page.waitForTimeout(800);
    assert.ok(count(log, signed, 'GET', /^\/api\/providers$/) >= 1, 'the new account must read the provider list itself');
    const routes = t.page.locator('section[aria-labelledby="mr-h"]');
    assert.equal(await routes.getByText('The controller lists no providers.').count(), 0, 'the new account saw the old account\'s answer');
  }, writes: false, allowResourceErrors: true},
  {name: 'Schedules and Notifications read their list once when the section opens', needs: ['project'], viewports: ['desktop'], noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/schedules'], r => json(r, []));
    await fake(t.page).route(['GET /api/notifications'], r => json(r, []));
    const log = recorder(t);
    await t.open({view: 'settings'});
    let start = Date.now();
    await section(t, 'Schedules');
    await t.page.waitForTimeout(1500);
    assert.equal(count(log, start, 'GET', /^\/api\/schedules$/), 1, 'opening Schedules must read GET /api/schedules once');
    start = Date.now();
    await section(t, 'Notifications');
    await t.page.waitForTimeout(1500);
    const all = log.filter(x => x.at >= start && x.path === '/api/notifications');
    assert.equal(all.filter(x => x.query === '?limit=100').length, 1, 'opening Notifications must read one bounded page once');
    assert.equal(all.filter(x => x.query === '?unread=1&count=1').length, 1, 'opening Notifications must count unread once');
    const unreadReads = () => log.filter(x => x.path === '/api/notifications' && (x.query === '?unread=1&limit=100' || x.query === '?unread=1&count=1')).length;
    const before = unreadReads();
    await t.page.getByLabel('Unread only', {exact: true}).check();
    await t.page.getByRole('heading', {name: 'Nothing unread'}).waitFor();
    await t.page.waitForLoadState('networkidle');
    assert.equal(unreadReads() - before, 2, 'the unread page and its exact count are each read once');
  }},
  {name: 'Messaging pauses its poll while the tab is hidden and reads again when it is visible', viewports: ['desktop'], noWaitRows: true, fn: async t => {
    await t.ctx.addInitScript(VISIBILITY);
    const state = {reads: 0};
    await fake(t.page).route(['GET /api/messaging'], r => { state.reads++; return json(r, {platforms: [{platform: 'telegram', credentials: [{name: 'token', stored: false}], state: 'disconnected', paired_users: [], failed_deliveries: 0, unknown_deliveries: 0, retry_at: null, config: null}]}); });
    await t.open({view: 'settings'});
    await section(t, 'Messaging');
    await t.page.locator('[data-messaging]').getByRole('tab', {name: 'Telegram'}).waitFor({timeout: 6000});
    await setHidden(t, true);
    const hiddenAt = state.reads;
    await t.page.waitForTimeout(11000); // two poll periods
    assert.equal(state.reads, hiddenAt, `a hidden tab polled GET /api/messaging ${state.reads - hiddenAt} time(s)`);
    await setHidden(t, false);
    for (let i = 0; i < 40 && state.reads === hiddenAt; i++) await t.page.waitForTimeout(50);
    assert.equal(state.reads, hiddenAt + 1, 'showing the tab again must read GET /api/messaging once at once');
  }},
]);
