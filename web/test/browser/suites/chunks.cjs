// 3.08 (audit 10caff9): the panel loads each page on demand. Cold Board and Cold Chat must not download every other page; a deep link
// still opens the right page after sign-in; the bundle needs nothing from another origin, so a desktop or phone-local panel works
// without internet; and a page whose code fails to download shows a recoverable error. A retry fetches code only: it never sends an
// earlier action again (the harness fails a test on any non-GET /api request, and the tests count them too).
//
// The cold-load numbers are printed as "# chunks {...}" lines. They are decoded bytes from resource timing (what the browser parses),
// not deployed transfer sizes: compression depends on the server in front of the controller.
const {suite, assert, BASE, VIEWS} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'chunks');

// d097ab7 shipped one 2,116,973-byte entry script for every page. The trial target is a 25% reduction for a cold Board or Chat load.
const BASELINE_JS = 2116973;
const BUDGET_JS = Math.floor(BASELINE_JS * 0.75);
// Chunks that only other destinations need. A cold Board or Chat load must not fetch them.
const OTHER_PAGES = /\/assets\/(SettingsView|MemoryView|StatsView|ForgeView|GitView|PluginsView|SessionsView|KnowledgeView|PlansView|FilesView)-[^/]*\.js$/;

// Every script the page fetched, the entry and the on-demand chunks (resource timing lists both).
const scripts = t => t.page.evaluate(() => performance.getEntriesByType('resource')
  .filter(e => /\.js$/.test(new URL(e.name).pathname))
  .map(e => ({url: e.name, decoded: e.decodedBodySize, encoded: e.encodedBodySize})));
function sum(list) { return list.reduce((s, x) => s + (x.decoded || 0), 0); }
function report(label, list) {
  const line = {label, scripts: list.length, decodedJs: sum(list), encodedJs: list.reduce((s, x) => s + (x.encoded || 0), 0), budget: BUDGET_JS, baseline: BASELINE_JS};
  console.log('# chunks ' + JSON.stringify(line));
  return line;
}
const nonGet = t => { const seen = []; t.page.on('request', r => { if (new URL(r.url()).pathname.startsWith('/api/') && r.method() !== 'GET') seen.push(`${r.method()} ${r.url()}`); }); return seen; };
const SIGNED_IN = {required: true, env_forced: false, has_users: true, principal: {id: 'p1', name: 'ana', role: 'admin'}, route_hints: null};

module.exports = suite('chunks', [
  {name: '3.08 cold Board downloads at most 75% of the d097ab7 entry script and no other page', needs: ['project', 'cards'], viewports: ['desktop'], fn: async t => {
    await t.open();
    await t.page.waitForLoadState('networkidle').catch(() => {});
    const list = await scripts(t), line = report('cold-board', list);
    const other = list.filter(s => OTHER_PAGES.test(new URL(s.url).pathname)).map(s => s.url);
    assert.deepEqual(other, [], 'cold Board fetched the code of other pages');
    assert.ok(line.decodedJs > 0, 'no script measured: the measurement is broken');
    assert.ok(line.decodedJs <= BUDGET_JS, `cold Board parses ${line.decodedJs} bytes of JavaScript; the budget is ${BUDGET_JS}`);
  }},
  {name: '3.08 cold Chat downloads at most 75% of the d097ab7 entry script and no other page', needs: ['project'], viewports: ['desktop'], noWaitRows: true, fn: async t => {
    await t.page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}&view=chat`);
    await t.page.locator('[data-chat-console]').waitFor({timeout: 15000});
    await t.page.waitForLoadState('networkidle').catch(() => {});
    const list = await scripts(t), line = report('cold-chat', list);
    const other = list.filter(s => OTHER_PAGES.test(new URL(s.url).pathname)).map(s => s.url);
    assert.deepEqual(other, [], 'cold Chat fetched the code of other pages');
    assert.ok(line.decodedJs <= BUDGET_JS, `cold Chat parses ${line.decodedJs} bytes of JavaScript; the budget is ${BUDGET_JS}`);
  }},
  {name: '3.08 signed-in deep links open Chat, Stats and a card inspector directly', needs: ['project', 'cards'], viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, SIGNED_IN));
    const P = encodeURIComponent(t.data.projectId);
    await t.page.goto(`${BASE}?project=${P}&view=chat`);
    await t.page.locator('[data-chat-console]').waitFor({timeout: 15000});
    assert.equal(await t.page.locator('.rn-item[aria-current=page]').getAttribute('data-view'), 'chat');
    await t.page.goto(`${BASE}?project=${P}&view=stats`);
    await t.page.getByRole('heading', {name: 'Statistics'}).first().waitFor({timeout: 15000});
    const card = t.data.cards.find(c => c.status !== 'archived') ?? t.data.cards[0];
    await t.page.goto(`${BASE}?project=${P}&view=board&card=${encodeURIComponent(card.id)}`);
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    await drawer.getByRole('tablist', {name: 'Card detail'}).waitFor({timeout: 15000});
    assert.equal(await t.page.locator('[data-chunk-error]').count(), 0);
    await t.shot(`chunks-deeplink-card-${t.vpName}.png`);
  }},
  {name: '3.08 a signed-out deep link signs in and lands on the linked page with its code loaded', needs: ['project'], viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let principal = null;
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {...SIGNED_IN, principal}));
    await fake(t.page).route(['POST /api/auth/login'], r => { principal = SIGNED_IN.principal; return json(r, {token: 'tok', principal, created_at: '2026-12-01T10:00:00Z'}); });
    await t.page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}&view=memory`);
    const gate = t.page.locator('[data-signin]');
    await gate.waitFor();
    const early = (await scripts(t)).filter(s => /\/assets\/MemoryView-/.test(s.url));
    assert.deepEqual(early, [], 'the page code loaded before sign-in');
    await gate.getByLabel('User name').fill('ana'); await gate.getByLabel('Password', {exact: true}).fill('pw');
    await gate.getByRole('button', {name: 'Sign in', exact: true}).click();
    await t.page.getByRole('heading', {name: 'Agent memory'}).first().waitFor({timeout: 15000});
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'memory');
  }},
  {name: '3.08 every page loads from the panel origin only, so an offline desktop or phone bundle has all its code', needs: ['project'], viewports: ['desktop'], fn: async t => {
    const origin = new URL(BASE).origin, foreign = [];
    // Anything that is not the panel origin stands for the internet: refuse it and record it.
    await t.ctx.route(url => new URL(url).origin !== origin && !/^(data|blob):/.test(String(url)), r => { foreign.push(r.request().url()); return r.abort('internetdisconnected'); });
    await t.open();
    for (const v of VIEWS) {
      await t.go(v);
      await t.page.waitForFunction(() => !document.querySelector('#view-panel [data-skeleton]') || document.querySelector('[data-chunk-error]'), null, {timeout: 15000}).catch(() => {});
      assert.equal(await t.page.locator('[data-chunk-error]').count(), 0, `${v}: the page code did not load`);
    }
    assert.deepEqual(foreign, [], 'the panel requested another origin');
  }},
  {name: '3.08 a page whose code fails to download shows Try again; the retry loads it and sends nothing else', needs: ['project'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const writes = nonGet(t);
    let fail = true, hits = 0;
    await t.page.route(/\/assets\/StatsView-[^/]*\.js$/, r => { hits++; return fail ? r.abort('connectionreset') : r.fallback(); });
    await t.open();
    await t.go('stats');
    const alert = t.page.locator('[data-chunk-error][role=alert]');
    await alert.waitFor({timeout: 15000});
    assert.ok(hits >= 1, 'the Stats code was not requested on demand');
    assert.match(await alert.innerText(), /Stats did not load\..*could not download the code for this page.*No action was sent again/s);
    await t.shot(`chunks-failed-${t.vpName}.png`);
    // Keyboard: the retry control is reachable and named.
    const retry = alert.getByRole('button', {name: 'Try again'});
    await retry.focus();
    assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.chunkRetry), '');
    // A second failure keeps the same error and the focus on the button.
    await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => document.querySelector('[data-chunk-retry]')?.getAttribute('aria-disabled') === 'false');
    assert.equal(await alert.count(), 1);
    assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.chunkRetry), '', 'a failed retry dropped the keyboard focus');
    fail = false;
    await t.page.keyboard.press('Enter');
    await t.page.getByRole('heading', {name: 'Statistics'}).first().waitFor({timeout: 15000});
    assert.equal(await alert.count(), 0);
    assert.equal(await t.page.evaluate(() => document.activeElement?.id), 'main', 'focus was lost when the page replaced the retry button');
    assert.deepEqual(writes, [], 'a non-GET request was sent during failure or recovery');
    await t.shot(`chunks-recovered-${t.vpName}.png`);
  }},
  {name: '3.08 offline after start: the next page explains it is offline and loads again once the network is back', needs: ['project'], viewports: ['desktop'], allowResourceErrors: true, allowErrors: true, fn: async t => {
    const writes = nonGet(t);
    await t.open();
    await t.ctx.setOffline(true);
    await t.go('memory');
    const alert = t.page.locator('[data-chunk-error][role=alert]');
    await alert.waitFor({timeout: 15000});
    assert.match(await alert.innerText(), /because this device is offline/);
    await t.ctx.setOffline(false);
    await alert.getByRole('button', {name: 'Try again'}).click();
    await t.page.getByRole('heading', {name: 'Agent memory'}).first().waitFor({timeout: 15000});
    assert.deepEqual(writes, []);
  }},
  {name: '3.08 Reload panel after a failed page keeps the address and asks nothing when no edit is unsaved', needs: ['project'], viewports: ['desktop'], allowResourceErrors: true, fn: async t => {
    let fail = true;
    await t.page.route(/\/assets\/GitView-[^/]*\.js$/, r => (fail ? r.abort('connectionreset') : r.fallback()));
    await t.open();
    await t.go('git');
    const alert = t.page.locator('[data-chunk-error]');
    await alert.waitFor({timeout: 15000});
    fail = false;
    let dialogs = 0; t.page.on('dialog', d => { dialogs++; d.dismiss(); });
    await Promise.all([t.page.waitForEvent('load'), alert.getByRole('button', {name: 'Reload panel'}).click()]);
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'git');
    assert.equal(new URL(t.page.url()).searchParams.get('project'), t.data.projectId);
    await t.page.locator('.rn-item[aria-current=page][data-view=git]').waitFor();
    await t.page.waitForFunction(() => !document.querySelector('#view-panel [data-skeleton]'), null, {timeout: 15000}).catch(() => {});
    assert.equal(await t.page.locator('[data-chunk-error]').count(), 0);
    assert.equal(dialogs, 0);
  }}
]);
