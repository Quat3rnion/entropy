// 3.04: the card inspector reads evidence by need. An idle Overview does not download the patch or the recipe progress
// again on every poll, a changed attempt never shows the evidence of the old one, tabs stay keyboard operable while a
// section loads, and drawer focus survives the polls. Real seeded cards are used; only the reads under test are
// fixtures, so the read-only pass sends nothing to the controller. Each idle window is reported as "# 3.04 {...}".
const fs = require('node:fs');
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'inspector-evidence');

const STABLE = ['triage', 'draft', 'todo', 'ready', 'blocked', 'review', 'done'];
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});
const panel = t => t.page.locator('#insp-panel');
const at = '2026-12-01T10:00:00Z';
const REPORT = process.env.M304_REPORT || '';
function emit(label, obj) {
  const line = JSON.stringify({label, ...obj});
  console.log('# 3.04 ' + line);
  if (REPORT) fs.appendFileSync(REPORT, line + '\n');
}
function stableCard(t) {
  const card = t.data.cards.find(c => STABLE.includes(c.status));
  if (!card) throw new Error('no stable card in the seeded project');
  return card;
}
// Requests by path suffix from the moment it is installed.
function counter(page) {
  const seen = [];
  page.on('request', r => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/')) seen.push(u.pathname); });
  return {seen, count: re => seen.filter(p => re.test(p)).length, reset: () => { seen.length = 0; }};
}
// A recorded patch of about 200 kB: the read the audit names as the largest.
const bigPatch = text => [{path: 'src/large.rs', owner: 'worker', claim_generation: 1, base_revision: 'b'.repeat(40), result_revision: 'r'.repeat(40),
  after: `// ${text}\n` + 'let value = 1;\n'.repeat(13000)}];
async function routeEvidence(t, card, state) {
  const base = `**/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/cards/{card}/attempts'], r => state.failAttempts ? json(r, {error: 'store busy'}, 503) : json(r, state.attempts), {url: `${base}/attempts`});
  await fake(t.page).route(['GET /api/cards/{card}/patch'], r => state.failPatch ? json(r, {error: 'journal busy'}, 503) : json(r, bigPatch(state.patch)), {url: `${base}/patch`});
  await fake(t.page).route(['GET /api/checks/{card}'], r => json(r, state.checks), {url: `**/api/checks/${card.id}`});
}
// Resource timing bytes of /api reads that started inside the window.
const apiBytes = (page, from) => page.evaluate(start => performance.getEntriesByType('resource')
  .filter(e => e.startTime >= start && new URL(e.name).pathname.startsWith('/api/'))
  .reduce((n, e) => n + (e.encodedBodySize || 0), 0), from);

module.exports = suite('inspector-evidence', [
  {name: 'Checks reads build logs on demand and collapses full output', needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
    const card = stableCard(t), reads = [];
    const preview = 'Compiling workspace\n', output = preview + 'error: missing <widget>';
    await fake(t.page).route({op: 'GET /api/cards/{card}/build-logs', params: {card: card.id}}, r => {
      const query = new URL(r.request().url()).searchParams;
      reads.push(Object.fromEntries(query));
      if (query.has('attempt')) return json(r, {output});
      return json(r, [
        {attempt_id: 'attempt-two', phase: 'candidate', status: 'failed', preview, truncated: true, bytes: output.length},
        {attempt_id: 'attempt-one', phase: 'base', status: 'passed', preview: 'Build complete', truncated: false, bytes: 14}
      ]);
    });
    await t.open(); await t.openDrawer(card.title);
    assert.deepEqual(reads, []);
    await t.inspect(/^Checks/);
    const logs = panel(t).getByRole('region', {name: 'Build logs'});
    const toggle = logs.getByRole('button', {name: 'Show full output'});
    await toggle.waitFor();
    assert.equal(await logs.locator('pre').textContent(), preview);
    assert.deepEqual(reads, [{}]);
    await toggle.press('Enter');
    await logs.getByText('missing <widget>', {exact: false}).waitFor();
    assert.deepEqual(reads, [{}, {attempt: 'attempt-two', phase: 'candidate'}]);
    await logs.scrollIntoViewIfNeeded();
    await t.shot(`build-log-expanded-${t.vpName}.png`);
    await logs.getByRole('button', {name: 'Collapse output'}).press('Space');
    await toggle.waitFor();
    assert.equal(await logs.locator('pre').textContent(), preview);
    const picker = logs.getByRole('combobox');
    await picker.fill('attempt-one');
    await picker.press('Enter');
    await logs.getByText('Build complete').waitFor();
    assert.equal(await toggle.count(), 0);
    assert.equal(reads.length, 2);
  }},
  {name: '3.04 an idle Overview reads no patch, workspace or budget, and counts its requests', needs: ['cards'], viewports: ['desktop'], fn: async t => {
    const card = stableCard(t), state = {attempts: [], patch: 'one', checks: []};
    await routeEvidence(t, card, state);
    await t.open(); await t.openDrawer(card.title);
    await drawer(t).getByRole('heading', {name: card.title}).waitFor();
    await t.page.waitForTimeout(1500);
    const c = counter(t.page), start = await t.page.evaluate(() => performance.now());
    await t.page.waitForTimeout(15000); // three board polls
    const bytes = await apiBytes(t.page, start);
    const detail = c.seen.filter(p => p.startsWith(`/api/cards/${card.id}`) || p === `/api/checks/${card.id}`);
    emit('idle-overview', {windowMs: 15000, apiRequests: c.seen.length, apiBytes: bytes, detailRequests: detail.length,
      patch: c.count(/\/patch$/), workspace: c.count(/\/workspace$/), budget: c.count(/\/budget$/), card: c.count(new RegExp(`/api/cards/${card.id}$`))});
    assert.ok(c.count(new RegExp(`/api/cards/${card.id}$`)) >= 2, 'the card itself is still polled');
    assert.equal(c.count(/\/cards\/[^/]+\/patch$/), 0, 'the idle Overview downloaded the patch');
    assert.equal(c.count(/\/cards\/[^/]+\/workspace$/), 0, 'the idle Overview read the workspace');
    assert.equal(c.count(/\/cards\/[^/]+\/budget$/), 0, 'the idle Overview read the budget');
  }},
  {name: '3.04 an idle recipe card reads its progress once, not on every poll', needs: ['cards'], viewports: ['desktop'], fn: async t => {
    const seed = stableCard(t), hash = 'a1'.repeat(32);
    const card = {...seed, recipe: {name: 'inspect', version: 2, hash, parameters: {item: 'report'}}};
    let reads = 0;
    await fake(t.page).route(['GET /api/cards/{card}'], r => r.fetch().then(res => res.json()).then(body => json(r, {...body, recipe: card.recipe})), {url: `**/api/cards/${card.id}`});
    await fake(t.page).route(['GET /api/cards/{card}/recipe'], r => { reads++; return json(r, {pin: card.recipe, progress: [{id: 'prompt', kind: 'step', evidence: {state: 'passed', output: 'done'}}]}); }, {url: `**/api/cards/${card.id}/recipe`});
    await t.open(); await t.openDrawer(card.title);
    const region = drawer(t).locator('[data-recipe-run]');
    await region.locator('[data-recipe-step="prompt"]').waitFor();
    const first = reads;
    await t.page.waitForTimeout(12000);
    emit('idle-recipe', {windowMs: 12000, recipeReads: reads - first});
    assert.equal(reads - first, 0, `the recipe progress was read ${reads - first} more time(s) while nothing changed`);
    await region.getByRole('button', {name: 'Refresh'}).click();
    await t.page.waitForTimeout(300);
    assert.equal(reads, first + 1, 'Refresh reads the progress once');
  }},
  {name: '3.04 a changed attempt never shows the evidence of the old attempt', needs: ['cards'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const card = stableCard(t);
    const state = {attempts: [{id: 'attempt-one', reserved_at: at, finished_at: at}], patch: 'attempt one', checks: [{name: 'unit', passed: true, revision: 'r1', recorded_at: at}]};
    await routeEvidence(t, card, state);
    await t.open(); await t.openDrawer(card.title); await t.inspect(/^Patch/);
    await panel(t).getByText('// attempt one').waitFor();
    await t.inspect('Details');
    // A second attempt finishes. Its patch cannot be read, and its checks are not recorded yet.
    state.attempts = [...state.attempts, {id: 'attempt-two', reserved_at: at, finished_at: at}];
    state.failPatch = true; state.checks = [];
    await t.page.waitForTimeout(5600); // one poll under the new attempt
    await t.inspect(/^Patch/);
    await panel(t).getByText('Patch unavailable.').waitFor();
    assert.equal(await panel(t).getByText('// attempt one').count(), 0, 'the patch of the old attempt is shown as current');
    assert.match(await drawer(t).locator('[data-detail-errors]').innerText(), /patch: journal busy/);
    await t.inspect(/^Checks/);
    await panel(t).locator('code.state.not_run').first().waitFor();
    assert.equal(await panel(t).locator('.state.passed').count(), 0, 'a passed check of the old attempt is shown');
    await t.shot(`304-attempt-changed-${t.vpName}.png`);
    // The read recovers: the new attempt's patch appears.
    state.failPatch = false; state.patch = 'attempt two';
    await t.inspect(/^Patch/);
    await panel(t).getByText('// attempt two').waitFor({timeout: 8000});
  }},
  {name: '3.04 a failed read keeps the last good patch while the attempt is the same', needs: ['cards'], viewports: ['desktop'], allowResourceErrors: true, fn: async t => {
    const card = stableCard(t), state = {attempts: [{id: 'attempt-one', reserved_at: at, finished_at: at}], patch: 'kept', checks: []};
    await routeEvidence(t, card, state);
    await t.open(); await t.openDrawer(card.title); await t.inspect(/^Patch/);
    await panel(t).getByText('// kept').waitFor();
    state.failPatch = true;
    await drawer(t).locator('[data-detail-errors]').waitFor({timeout: 8000});
    assert.equal(await panel(t).getByText('// kept').count(), 1, 'the same attempt keeps its last good patch beside the error');
    assert.equal(await panel(t).getByText('Patch unavailable.').count(), 0);
  }},
  {name: '3.04 tabs activate by keyboard, a loading section says so, and focus survives the polls', needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
    const card = stableCard(t);
    let release; const gate = new Promise(r => { release = r; });
    let held = 0;
    await fake(t.page).route(['GET /api/cards/{card}/workspace'], async r => { if (!held++) await gate; return r.fallback(); }, {url: `**/api/cards/${card.id}/workspace`});
    await t.open(); await t.openDrawer(card.title);
    const groups = drawer(t).getByRole('tablist', {name: 'Card detail'});
    await groups.getByRole('tab', {name: 'Overview', exact: true}).focus();
    await t.page.keyboard.press('ArrowRight'); await t.page.keyboard.press('ArrowRight');
    const changes = groups.getByRole('tab', {name: 'Changes', exact: true});
    assert.equal(await changes.getAttribute('aria-selected'), 'true');
    assert.ok(await changes.evaluate(el => el === document.activeElement), 'focus follows the selected group tab');
    // Workspace is the first Changes section: its read is held, so the panel says it is loading, not unavailable.
    await panel(t).locator('[data-tab-loading]').waitFor();
    assert.equal(await panel(t).getByText(/Unavailable/).count(), 0, 'a section that is still loading is shown as unavailable');
    assert.ok(await changes.evaluate(el => el === document.activeElement), 'focus stays on the tab while the section loads');
    release();
    await panel(t).locator('[data-tab-loading]').waitFor({state: 'detached', timeout: 8000});
    await panel(t).getByText('File owner').waitFor();
    // Into the section tabs: ArrowRight twice reaches Patch, which reads by need.
    const sections = drawer(t).getByRole('tablist', {name: 'Changes sections'});
    await sections.getByRole('tab', {name: /^Workspace/}).focus();
    await t.page.keyboard.press('End');
    const patchTab = sections.getByRole('tab', {name: /^Patch/});
    assert.equal(await patchTab.getAttribute('aria-selected'), 'true');
    await panel(t).locator('[data-tab-loading]').waitFor({state: 'detached', timeout: 8000});
    assert.ok(await patchTab.evaluate(el => el === document.activeElement), 'focus stays on Patch after its read');
    // Two polls must not move focus away from the tab.
    await t.page.waitForTimeout(10500);
    assert.ok(await patchTab.evaluate(el => el === document.activeElement), 'a poll moved focus out of the inspector tabs');
    assert.equal(await panel(t).locator('[data-tab-loading]').count(), 0, 'a poll showed the loading state again');
    await t.shot(`304-tabs-${t.vpName}.png`);
  }}
]);
