// Board, Inspector, Queue and Activity regressions (t_404cf5b5, findings BD-1..BD-13). Read-only: the refused move is answered by the
// shared fake controller, so no write reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'board-ui');
const {json} = require('./_shared.cjs');
const RAW_ID = /card-[0-9a-f]{8}-[0-9a-f]{4}-/;
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});

module.exports = suite('board-ui', [
  {name: 'Assigned owner finds card 81 with a single metadata read', needs: ['cards'], viewports:['desktop', 'mobile'], fn: async t => {
    const cards = Array.from({length:100}, (_, i) => ({...t.data.cards[0], id:`card-${i+1}`, title:`Scoped item ${i+1}`, status:'todo', dependencies:[]}));
    const meta = Object.fromEntries(cards.map((c, i) => [c.id, {owner:i === 80 ? 'X' : '', attempts:i === 80 ? 2 : 0}]));
    let reads = 0, boardReads = 0, details = 0;
    t.page.on('request', req => { if (/\/api\/cards\/[^/]+\/(workspace|attempts)$/.test(req.url())) details++; });
    await fake(t.page).route(['GET /api/board'], r => { boardReads++; return json(r, {cards, decisions:[]}); });
    await fake(t.page).route(['GET /api/board/meta'], r => {
      reads++;
      return json(r, {project:t.data.projectId, total:cards.length, cards:meta});
    });
    await t.open();
    await t.expandFilters();
    await t.page.locator('#owner-filter').selectOption('X');
    const rows = t.page.locator('.board-panel [data-row]');
    assert.deepEqual(await rows.allTextContents(), ['Scoped item 81']);
    assert.equal(reads, boardReads);
    assert.equal(details, 0);
    await t.shot(`assigned-owner-${t.vpName}.png`);
  }},
  {name: 'Unavailable board is not loading or empty and can be retried', needs: ['cards'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    let offline = true;
    await fake(t.page).route(['GET /api/board'], r => offline ? r.abort('failed') : r.fallback());
    await t.open();
    await t.page.getByRole('alert').filter({hasText: 'board:'}).first().waitFor();
    assert.equal(await t.page.getByText(/Loading board|No cards yet/).count(), 0);
    offline = false;
    await t.page.getByRole('button', {name: 'Retry board'}).click();
    await t.page.locator('.board-panel [data-card], .board-panel [data-row]').first().waitFor();
  }},
  {name: 'Compact board: search filters and opens a card, grouped inspector stays accessible', boardMode: 'kanban', viewports: ['desktop', 'laptop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open();
    const first = t.page.locator('.k-card').first();
    const id = await first.getAttribute('data-card');
    const {title, status} = t.data.cards.find(c => c.id === id);
    const y = (await first.boundingBox()).y;
    console.log(`# ${t.vpName}: first card starts at y=${y}`);
    await t.shot(`board-${t.vpName}.png`);
    await first.click();
    const d = drawer(t);
    await d.locator('.desc').waitFor();
    await t.shot(`inspector-${t.vpName}.png`);
    assert.ok(y < 320, `First card at ${y}`);
    const heading = d.locator('#insp-title');
    const top = (await heading.boundingBox()).y;
    await t.advancedOptions();
    await d.getByRole('form', {name: 'Card spending limit'}).waitFor();
    await d.evaluate(el => el.scrollTop = el.scrollHeight);
    assert.ok(await d.evaluate(el => el.scrollTop > 0));
    assert.equal((await heading.boundingBox()).y, top);
    if (['draft', 'triage', 'todo', 'blocked', 'review', 'done', 'canceled'].includes(status)) {
      await d.getByRole('button', {name: 'Workflow actions'}).click();
      assert.equal(await d.getByRole('tab', {name: 'Workflow'}).getAttribute('aria-selected'), 'true');
    }
    await t.inspect('Overview');
    const tabs = d.getByRole('tablist', {name: 'Card detail'});
    assert.deepEqual(await tabs.getByRole('tab').allTextContents(), ['Overview', 'Execution', 'Changes', 'Review', 'Activity']);
    await tabs.getByRole('tab', {name: 'Overview'}).focus();
    await t.page.keyboard.press('ArrowRight');
    await d.getByRole('heading', {name: /^Attempts/}).waitFor();
    if (t.vp.width > 1180) {
      const handle = d.getByRole('separator', {name: 'Inspector width'});
      const width = (await d.boundingBox()).width;
      await handle.press('ArrowLeft');
      assert.ok((await d.boundingBox()).width > width);
      await handle.press('ArrowRight');
      assert.equal((await d.boundingBox()).width, width);
      const box = await handle.boundingBox();
      await t.page.mouse.move(box.x + 3, box.y + 50);
      await t.page.mouse.down();
      await t.page.mouse.move(box.x - 50, box.y + 50);
      await t.page.mouse.up();
      assert.ok((await d.boundingBox()).width > width + 40);
    }
    await d.getByRole('button', {name: 'Close inspector'}).click();
    await t.page.keyboard.press('/');
    const input = t.combo('Open a card');
    assert.ok(await input.evaluate(el => el === document.activeElement));
    await input.fill(id);
    await input.press('Tab');
    assert.equal(await input.inputValue(), id);
    assert.equal(await t.page.locator('.k-card').count(), 1);
    assert.equal(await first.getAttribute('data-card'), id);
    await input.click(); await input.press('Enter');
    await d.getByRole('heading', {name: title, exact: true}).waitFor();
  }},
  {name: 'Card deep link opens Review at Publish, not a default section', needs: ['cards'], fn: async t => {
    const card = t.data.cards[0];
    await t.open({query: `&card=${encodeURIComponent(card.id)}`});
    const d = drawer(t);
    await d.getByRole('heading', {name: card.title, exact: true}).waitFor();
    for (const name of ['Review', 'Publish']) {
      assert.equal(await d.getByRole('tab', {name, exact: true}).getAttribute('aria-selected'), 'true');
    }
    await d.getByText('Evidence', {exact: true}).waitFor();
  }},
  {name: 'BD-1/6/7: Check run finds the run of the attempt; a running card offers "Request review" and no automatic run form', needs: ['running', 'runs'], fn: async t => {
    await t.open(); const card = t.data.cards.find(c => c.status === 'running'); await t.openDrawer(card.title);
    const d = drawer(t);
    assert.equal(await d.getByRole('button', {name: 'Request review', exact: true}).count(), 1, 'quick action label');
    assert.equal(await d.getByRole('button', {name: 'Review', exact: true}).count(), 0, 'ambiguous "Review" label');
    assert.equal(await d.locator('[data-autorun]').count(), 0, 'automatic run form on a running card');
    assert.equal(await d.locator('[data-autorun-hidden]').count(), 1);
    await t.inspect('Execution');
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
    await fake(t.page).route(['POST /api/cards/{card}/move'], r => json(r, {error: 'Checkout held'}, 400));
    await t.open(); const card = t.page.locator('.k-card[data-status=ready]').first();
    if (!(await card.count()) || !(await t.page.locator('.k-col[data-status=paused]').count())) { const e = new Error('no ready card or paused column'); e.skip = true; throw e; }
    const title = (await card.locator('.k-title').innerText()).trim();
    await card.focus(); await t.page.keyboard.press('Space');
    for (let i = 0; i < 12; i++) { if (await t.page.locator('.k-col.over[data-status=paused]').count()) break; await t.page.keyboard.press('ArrowRight'); }
    await t.page.keyboard.press('Space');
    const msg = t.page.getByText(/The controller refused to move/).first(); await msg.waitFor();
    const text = await msg.innerText();
    assert.match(text, /from ready to paused: Checkout held/); assert.ok(text.includes(title.split('\n')[0].slice(0, 20)));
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
