// Board, Inspector, Queue and Activity regressions (t_404cf5b5, findings BD-1..BD-13). Read-only: the refused move is answered by the
// shared fake controller, so no write reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'board-ui');
const {json} = require('./_shared.cjs');
const RAW_ID = /card-[0-9a-f]{8}-[0-9a-f]{4}-/;
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});

module.exports = suite('board-ui', [
  {name: 'BD-1/6/7: Check run finds the run of the attempt; a running card offers "Request review" and no automatic run form', needs: ['running', 'runs'], fn: async t => {
    await t.open(); const card = t.data.cards.find(c => c.status === 'running'); await t.openDrawer(card.title);
    const d = drawer(t);
    assert.equal(await d.getByRole('button', {name: 'Request review', exact: true}).count(), 1, 'quick action label');
    assert.equal(await d.getByRole('button', {name: 'Review', exact: true}).count(), 0, 'ambiguous "Review" label');
    assert.equal(await d.locator('[data-autorun]').count(), 0, 'automatic run form on a running card');
    assert.equal(await d.locator('[data-autorun-hidden]').count(), 1);
    await d.getByRole('button', {name: 'Check run'}).first().click();
    const line = d.locator('li.item-card .sub').first(); await line.waitFor();
    const text = await line.innerText();
    assert.match(text, /^(Run \S+ worker|No run is recorded for this attempt\.)/, text);
    assert.doesNotMatch(text, /\(404\)/);
  }},
  {name: 'BD-8: a list row has no empty context line', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open();
    const empty = await t.page.locator('table.data .row-ctx').evaluateAll(es => es.filter(e => getComputedStyle(e).display !== 'none' && !e.children.length).length);
    assert.equal(empty, 0);
  }},
  {name: 'BD-5/13: a keyboard grab shows the refusal hint on the target column; the selected card uses aria-current', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    await t.open(); const card = t.page.locator('.k-card[data-status=ready]').first();
    if (!(await card.count())) { const e = new Error('no ready card'); e.skip = true; throw e; }
    await card.focus(); await t.page.keyboard.press('Space');
    let hint = 0; for (let i = 0; i < 10 && !hint; i++) { await t.page.keyboard.press('ArrowRight'); hint = await t.page.locator('.k-col.over [data-refuse-hint]').count(); }
    assert.equal(hint, 1, 'no visible refusal hint on a refused target column');
    assert.ok(await t.page.locator('.k-col.hint-no').count() > 0);
    await t.page.keyboard.press('Escape'); assert.equal(await t.page.locator('[data-refuse-hint]').count(), 0);
    await card.click(); await drawer(t).waitFor();
    assert.equal(await card.getAttribute('aria-current'), 'true'); assert.equal(await card.getAttribute('aria-selected'), null);
  }},
  {name: 'BD-4: a refused move reads in status names, without the API path or HTTP code', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    fake(t.page).route(['POST /api/cards/{card}/move'], r => json(r, {error: 'invalid transition Ready -> Done'}, 400));
    await t.open(); const card = t.page.locator('.k-card[data-status=ready]').first();
    if (!(await card.count()) || !(await t.page.locator('.k-col[data-status=done]').count())) { const e = new Error('no ready card or done column'); e.skip = true; throw e; }
    const title = (await card.locator('.k-title').innerText()).trim();
    await card.focus(); await t.page.keyboard.press('Space');
    for (let i = 0; i < 12; i++) { if (await t.page.locator('.k-col.over[data-status=done]').count()) break; await t.page.keyboard.press('ArrowRight'); }
    await t.page.keyboard.press('Space');
    const msg = t.page.getByText(/The controller refused to move/).first(); await msg.waitFor();
    const text = await msg.innerText();
    assert.match(text, /from ready to done: invalid transition Ready -> Done/); assert.ok(text.includes(title.split('\n')[0].slice(0, 20)));
    assert.doesNotMatch(text, /\/cards\/|\(400\)/);
  }, allowErrors: true},
  {name: 'BD-11/13: the queue marks cards that cannot be reserved as not eligible, not waiting', needs: ['cards'], fn: async t => {
    await t.open({view: 'queue'}); await t.page.locator('[data-decision]').first().waitFor();
    const rows = await t.page.locator('table.data tbody tr:not(.grp)').evaluateAll(rs => rs.map(r => ({d: r.querySelector('[data-decision]')?.dataset.decision ?? (r.textContent.includes('next') ? 'next' : ''), text: r.textContent})));
    for (const r of rows.filter(r => /Not ready: card is (done|draft|triage|archived|review|running|blocked)/.test(r.text))) assert.equal(r.d, 'not eligible', r.text);
    assert.equal(await t.page.locator('table.data tr[aria-selected]').count(), 0);
  }},
  {name: 'BD-9/10: activity phases have labels and summaries show titles, not raw IDs or JSON', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'}); await t.page.locator('.feed li').first().waitFor({timeout: 15000});
    const phases = await t.page.locator('[aria-label="Event phase"] button').allInnerTexts();
    for (const p of phases) assert.doesNotMatch(p, /_/, `raw phase name ${p}`);
    assert.equal(phases.length, new Set(phases).size, 'duplicate phase labels');
    const sums = await t.page.locator('.feed summary .muted').allInnerTexts();
    for (const s of sums) { assert.doesNotMatch(s, RAW_ID, s); assert.doesNotMatch(s.trim(), /^[{[]/, s); }
  }}
]);
