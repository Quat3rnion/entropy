const {suite, assert, getJson, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'evidence');
const {json} = require('./_shared.cjs');
const panel = t => t.page.getByRole('complementary', {name: 'Card inspector'});
const tab = (t, name) => t.page.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name});

async function cardWithChecks(data, want) {
  for (const c of data.cards.filter(c => c.status !== 'archived')) { const rows = await getJson(`${BASE}api/checks/${encodeURIComponent(c.id)}`).catch(() => null); if (rows && (want ? rows.length : !rows.length)) return {card: c, rows}; }
  return null;
}

module.exports = suite('evidence', [
  {name: 'a card with no recorded check renders not_run in Checks and Publish, never passed', needs: ['cards'], fn: async t => {
    const hit = await cardWithChecks(t.data, false); assert.ok(hit, 'every card has checks; seed one without');
    await t.open(); await t.openDrawer(hit.card.title);
    await tab(t, /^Checks/).click(); await panel(t).locator('code.state.not_run').first().waitFor();
    assert.equal(await panel(t).locator('.state.passed').count(), 0); assert.match(await panel(t).innerText(), /A missing check is never treated as passed/);
    await tab(t, 'Publish').click(); await panel(t).locator('code.state.not_run').first().waitFor(); assert.equal(await panel(t).locator('.state.passed').count(), 0);
    await t.shot('after-not-run.png');
  }},
  {name: 'recorded checks render their own state: passed true is passed, false is failed', needs: ['cards'], fn: async t => {
    const hit = await cardWithChecks(t.data, true); if (!hit) { console.log('#   no card has recorded checks; covered with a mocked response'); }
    const rows = hit ? hit.rows : [{name: 'unit', passed: true, revision: 'r1', recorded_at: new Date().toISOString()}, {name: 'lint', passed: false, revision: 'r1', recorded_at: new Date().toISOString()}, {name: 'odd', passed: null, revision: 'r1', recorded_at: new Date().toISOString()}];
    if (!hit) await fake(t.page).route(['GET /api/checks/{card}'], r => json(r, rows), {url: '**/api/checks/*'});
    await t.open(); await t.openDrawer((hit ?? {card: t.data.cards[0]}).card.title); await tab(t, /^Checks/).click(); await t.page.waitForTimeout(300);
    const states = await panel(t).locator('li code.state').allInnerTexts();
    assert.deepEqual(states, rows.map(r => r.passed === true ? 'passed' : r.passed === false ? 'failed' : 'not_run'));
  }},
  {name: 'failed reads of checks, patch, attempts and events render "unavailable", never passed or not_run (mocked 500)', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    for (const p of ['checks/*', 'cards/*/patch', 'cards/*/attempts', 'cards/*/events']) await fake(t.page).route(['GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/checks/{card}'], r => json(r, {error: 'boom'}, 500), {url: '**/api/' + p});
    await t.open(); await t.openDrawer();
    await tab(t, /^Checks/).click(); assert.match(await panel(t).innerText(), /Checks unavailable\. This is not the same as not run/); assert.equal(await panel(t).locator('.state').count(), 0, 'a state badge was shown for a failed read');
    await tab(t, 'Publish').click(); const pub = await panel(t).innerText(); assert.match(pub, /unavailable/); assert.equal(await panel(t).locator('.state.passed, .state.not_run').count(), 0);
    await tab(t, /^Patch/).click(); assert.match(await panel(t).innerText(), /Patch unavailable/);
    await tab(t, /^Activity/).click(); assert.match(await panel(t).innerText(), /Events unavailable/);
    await tab(t, 'Overview').click(); assert.match(await panel(t).innerText(), /Attempts unavailable/);
    assert.match(await panel(t).locator('.note.bad[role=alert]').first().innerText(), /boom/); // the status is detail, not message (AI-10) await t.shot('after-unavailable.png');
  }},
  {name: 'failed board and card-list reads are visible errors, not an empty board (mocked 500)', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/board'], r => json(r, {error: 'board is locked'}, 500), {url: '**/api/board*'}); await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, {error: 'cards locked'}, 500), {url: '**/api/projects/*/cards'});
    await t.open(); await t.page.locator('.note.bad[role=alert]').first().waitFor(); const text = await t.page.locator('main').innerText();
    assert.match(text, /board: .*board is locked/s); assert.equal(await t.page.getByText('No cards yet').count(), 0, 'an empty-state claim was shown for a failed read');
    const c = t.combo('Open a card'); assert.ok(await c.isDisabled()); assert.match(await t.page.locator('.combo').filter({has: c}).locator('.hint').innerText(), /Could not load: .*cards locked/);
    assert.match(await t.page.locator('.foot').innerText(), /\d+ visible errors?/); await t.shot('after-board-error.png');
  }},
  {name: 'failed runs, sessions, traces and knowledge reads show their error text (mocked 500)', needs: ['project'], allowResourceErrors: true, fn: async t => {
    for (const p of ['runs', 'traces', 'knowledge/*']) await fake(t.page).route(['GET /api/knowledge/notes', 'GET /api/knowledge/plans', 'GET /api/knowledge/todos', 'GET /api/runs', 'GET /api/traces'], r => json(r, {error: 'store down'}, 500), {url: '**/api/' + p + '*'});
    await fake(t.page).route(['GET /api/sessions'], r => json(r, {error: 'sessions down'}, 500));
    await t.open({view: 'sessions'}); assert.match(await t.page.locator('#st-panel').innerText(), /sessions down/);
    await t.page.locator('#st-runs').click(); await t.page.locator('#st-panel .note.bad[role=alert]').first().waitFor(); assert.match(await t.page.locator('#st-panel').innerText(), /store down/);
    await t.page.locator('#st-traces').click(); await t.page.locator('#st-panel .note.bad[role=alert]').first().waitFor(); assert.match(await t.page.locator('#st-panel').innerText(), /store down/);
    await t.go('knowledge'); await t.page.locator('main .note.bad[role=alert]').first().waitFor(); assert.match(await t.page.locator('main').innerText(), /store down/);
  }},
  {name: 'a rejected action shows the controller error and no success; an accepted one shows Accepted (mocked POST /api/tick)', needs: ['project'], allowResourceErrors: true, fn: async t => {
    let ok = false; await fake(t.page).route(['POST /api/tick'], r => ok ? json(r, {reserved: []}) : json(r, {error: 'no capacity'}, 409));
    await t.open(); await t.page.getByRole('button', {name: 'Dispatch', exact: true}).click(); await t.page.locator('.note.bad[role=alert]').waitFor();
    const bad = await t.page.locator('.note.bad[role=alert]').innerText(); assert.match(bad, /Request failed/); assert.match(bad, /no capacity.*409/); assert.equal(await t.page.locator('.note.ok').count(), 0);
    ok = true; await t.page.getByRole('button', {name: 'Dispatch', exact: true}).click(); await t.page.locator('.note.ok').waitFor(); assert.match(await t.page.locator('.note.ok').innerText(), /Accepted\. Dispatch tick complete/);
    await t.go('settings'); await t.page.locator('.cc-nav').getByRole('button', {name: /action log/}).click();
    const rc = await t.page.locator('#cc-panel').innerText(); assert.match(rc, /rejected/); assert.match(rc, /accepted/);
  }},
  {name: 'health: a failing /api/health shows "Controller unreachable" in header and footer (mocked 500)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/health'], r => json(r, {error: 'down'}, 500)); await t.open();
    await t.page.locator('.conn').getByText('Controller unreachable').waitFor(); assert.match(await t.page.locator('.foot').innerText(), /Controller unreachable/);
  }}
]);
