// Run guard UI checks (audit findings t_0ebfac91 and t_ade65f01): the reclaim form refuses invalid
// thresholds before the request goes out, and a run hidden by the project scope takes no heartbeat or
// terminal action. Controller reads and the reclaim write are mocked, so the pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'runs-guards');
const {json} = require('./_shared.cjs');

const RUN = (id, card) => ({id, card_id: card, attempt_id: `attempt-${id}`, worker: 'w1', state: 'active', terminal: null, failures: 0, last_heartbeat: new Date().toISOString()});

module.exports = suite('runs-guards', [
  {name: 'runs guards: the reclaim form refuses invalid thresholds and sends nothing until they are valid', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const posts = [];
    const silent = {...RUN('run-guards-silent', t.data.cards[0]?.id ?? 'card-guards-project'), last_heartbeat: new Date(Date.now() - 20 * 60000).toISOString()};
    await fake(t.page).route(['GET /api/runs'], r => json(r, [silent]));
    await fake(t.page).route(['POST /api/runs/reclaim'], r => { posts.push(JSON.parse(r.request().postData() || 'null')); return json(r, {reclaimed: [], blocked: [], failed_runs: 0}); });
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click();
    const rc = t.page.locator('section[aria-labelledby=rc-h]'); await rc.waitFor();
    const secs = rc.locator('input').first(), lim = rc.locator('input').nth(1);
    const reclaim = rc.getByRole('button', {name: 'Reclaim', exact: true});
    // Zero, empty, negative, fractional and out-of-bound values are all refused before the request.
    for (const [s, l] of [['0', '2'], ['', '2'], ['-5', '2'], ['1.5', '2'], ['999999', '2'], ['60', '0'], ['60', '101'], ['60', '1.5']]) {
      await secs.fill(s); await lim.fill(l);
      await rc.locator('[data-reclaim-error]').waitFor();
      assert.ok(await reclaim.isDisabled(), `Reclaim must stay disabled for secs=${s} limit=${l}`);
    }
    assert.equal(posts.length, 0, 'no reclaim request may leave the form');
    await rc.scrollIntoViewIfNeeded();
    await t.shot('reclaim-validation.png');
    await secs.fill('60'); await lim.fill('2');
    await rc.locator('[data-reclaim-error]').waitFor({state: 'hidden'});
    assert.ok(!(await reclaim.isDisabled()), 'a valid threshold pair with a matching run enables the two-step confirm');
    await reclaim.click();
    await rc.getByRole('button', {name: 'Confirm reclaim', exact: true}).click();
    await rc.locator('[data-reclaimed]').waitFor();
    assert.equal(posts.length, 1, `the confirmed reclaim sends once, got ${posts.length}`);
    assert.deepEqual(posts[0], {timeout_secs: 60, failure_limit: 2, project_id: t.data.projectId});
  }},
  {name: 'runs guards: a run hidden by the project scope takes no heartbeat or terminal action', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const inCard = t.data.cards[0]?.id ?? 'card-guards-project';
    await fake(t.page).route(['GET /api/runs'], r => json(r, [RUN('run-guards-in', inCard), RUN('run-guards-out', 'card-guards-outside')]));
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click();
    const list = t.page.locator('section[aria-labelledby=rn-h]'), panel = t.page.locator('section[aria-labelledby=rl-h]');
    await list.waitFor();
    const scope = list.locator('select');
    await scope.selectOption('all');
    // The foreign run is selectable under All runs and its actions appear.
    await list.locator('ul.rows .rowbtn').nth(1).click();
    await panel.getByRole('button', {name: 'Record heartbeat'}).waitFor();
    const terminal = panel.getByRole('button', {name: /^(completed|review|blocked)$/});
    assert.equal(await terminal.count(), 3);
    // Switching to the project scope hides the foreign run: it keeps no action surface.
    await scope.selectOption('project');
    await panel.getByRole('button', {name: 'Record heartbeat'}).waitFor({state: 'hidden'});
    assert.equal(await panel.getByRole('button', {name: 'Record heartbeat'}).count(), 0, 'a hidden run must not keep the heartbeat form');
    assert.equal(await terminal.count(), 0, 'a hidden run must not keep the terminal buttons');
    await t.shot('hidden-run.png');
    assert.ok((await panel.innerText()).includes('Select a run') || (await panel.locator('dd').count()) === 0, 'the panel says the selection is not in this scope');
    // Back under All runs the same run is actionable again.
    await scope.selectOption('all');
    await panel.getByRole('button', {name: 'Record heartbeat'}).waitFor();
  }},
  {name: 'runs guards: the list says that older closed runs are missing, and Show more reads them', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], noWaitRows: true, fn: async t => {
    const asked = [], ended = i => ({...RUN(`run-closed-${i}`, i ? 'card-guards-outside' : t.data.cards[0].id), state: 'terminated', terminal: 'completed', last_heartbeat: new Date(Date.now() - i * 60000).toISOString()});
    await fake(t.page).route(['GET /api/runs'], r => {
      const n = Number(new URL(r.request().url()).searchParams.get('finished') ?? 200); asked.push(n);
      return json(r, [RUN('run-guards-open', t.data.cards[0].id), ...Array.from({length: Math.min(n, 230)}, (_, i) => ended(i))]);
    });
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click();
    const list = t.page.locator('section[aria-labelledby=rn-h]'), count = list.locator('[data-runs-count]'), more = list.locator('[data-more-runs]');
    await list.locator('[data-runs-limit]').waitFor();
    assert.match(await list.locator('[data-runs-limit]').innerText(), /all open runs and the 200 newest closed runs/);
    assert.equal(await count.innerText(), '2 of 201 loaded');
    await list.scrollIntoViewIfNeeded(); assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the page overflows'); await t.shot(`runs-limit-${t.vpName}.png`);
    await more.focus(); await t.page.keyboard.press('Enter'); await more.waitFor({state: 'detached'});
    assert.ok(asked.includes(400), asked.join()); assert.equal(await count.innerText(), '2 of 231'); assert.equal(await list.locator('[data-runs-limit]').count(), 0);
    assert.equal(await t.page.evaluate(() => document.activeElement?.id), 'rn-h', 'the focus was lost with the button');
    // The next poll keeps the longer list.
    asked.length = 0; await t.page.waitForTimeout(3500); const now = asked.filter(n => n !== 200); assert.ok(now.length && now.every(n => n === 400), asked.join());
    assert.equal(await count.innerText(), '2 of 231');
  }},
]);
