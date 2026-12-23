// Board, Inspector, Queue and Activity regressions (t_404cf5b5, findings BD-1..BD-13). Read-only: the refused move is answered by the
// shared fake controller, so no write reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'board-ui');
const {json} = require('./_shared.cjs');
const RAW_ID = /card-[0-9a-f]{8}-[0-9a-f]{4}-/;
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});

// A busy inbox, several active lanes and completed work past the right edge.
async function largeBoard(t, size) {
  const start = performance.now();
  const lanes = ['triage', 'triage', 'triage', 'triage', 'todo', 'ready', 'running', 'blocked', 'review', 'done'];
  const counts = {}, meta = {};
  const cards = Array.from({length: size}, (_, i) => {
    const status = lanes[i % lanes.length], index = counts[status] ?? 0;
    counts[status] = index + 1;
    const id = `card-${status}-${index}`;
    meta[id] = {owner: index % 3 ? 'release-engineering' : null, attempts: index % 4};
    const topic = ['Update changelog', 'Check the deployment manifest for stale image references before the next release', 'Retry failed integration tests'][index % 3];
    return {...t.data.cards[0], id, status, title: `${topic} #${i}`, priority: status === 'blocked' ? 2 : 0,
      created_at: new Date(Date.UTC(2026, 0, 1, 0, i)).toISOString(), labels: index % 5 ? [] : ['proposal'],
      dependencies: i && i % 7 === 0 ? ['card-triage-0'] : [], auto_dispatch_hold: status === 'ready' && index % 2 === 0};
  });
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}));
  await fake(t.page).route(['GET /api/board/meta'], r => json(r, {project: t.data.projectId, total: size, cards: meta}));
  await t.open();
  // Owner badges change row heights. Exclude the first metadata render from the idle interval.
  await t.page.waitForFunction(() =>
    document.querySelector('.k-card[data-card="card-triage-1"]')?.textContent.includes('release-engineering') ||
    document.querySelector('.board-panel td[data-label="Owner"]:not(.faint)')?.textContent.includes('release-engineering'));
  await settle(t.page);
  return {counts, readyMs: Math.round(performance.now() - start)};
}

const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));

// Report timings, not timing gates. Compare the same scroll workload in List and Kanban.
async function measureBoard(t, scroller) {
  const cdp = await t.ctx.newCDPSession(t.page);
  await cdp.send('Performance.enable');
  const metrics = async () => Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(m => [m.name, m.value]));
  const start = await metrics();
  await t.page.waitForTimeout(2200); // Include at least one 2s UI clock tick.
  const end = await metrics();
  await cdp.detach();
  const {frames, distance} = await scroller.evaluate(async el => {
    const frame = () => new Promise(requestAnimationFrame);
    const frames = [], top = el.scrollTop;
    let prev = await frame();
    for (let i = 0; i < 30; i++) {
      el.scrollTop += 64;
      const now = await frame();
      frames.push(now - prev);
      prev = now;
    }
    return {frames, distance: el.scrollTop - top};
  });
  assert.ok(distance > 0, 'the benchmark did not scroll');
  frames.sort((a, b) => a - b);
  const ms = n => Number(n.toFixed(2));
  return {distance, p50Ms: ms(frames[14]), p95Ms: ms(frames[28]), maxMs: ms(frames[29]),
    idleTaskMsPerSec: ms(1000 * (end.TaskDuration - start.TaskDuration) / (end.Timestamp - start.Timestamp))};
}

async function lanesOnScreen(board) {
  return board.evaluate(el => {
    const bounds = el.getBoundingClientRect();
    return [...el.querySelectorAll('.k-col')].map(col => {
      const {left, right} = col.getBoundingClientRect();
      return {status: col.dataset.status, visible: left < bounds.right && right > bounds.left,
        total: Number(col.querySelector('.count').textContent), mounted: col.querySelectorAll('.k-card').length};
    });
  });
}

async function benchmarkKanban(t, size) {
  const {counts, readyMs} = await largeBoard(t, size);
  const board = t.page.locator('.kanban'), list = board.locator('.k-cards').first();
  const metrics = await measureBoard(t, list);
  const lanes = await lanesOnScreen(board);
  console.log(`# board-window kanban ${size} ${t.vpName}`, JSON.stringify({lanes, readyMs, ...metrics}));
  await t.shot(`board-window-${size}-${t.vpName}.png`);
  assert.equal(lanes.reduce((n, l) => n + l.total, 0), size);
  for (const lane of lanes) {
    assert.equal(lane.total, counts[lane.status] ?? 0, lane.status);
    if (lane.visible && lane.total) assert.ok(lane.mounted > 0, `${lane.status} is blank`);
    assert.ok(lane.mounted <= 32, `${lane.status} mounted ${lane.mounted} cards`);
  }
  assert.equal(lanes.find(l => l.status === 'done').mounted, 0, 'far offscreen column is not suspended');
}

async function walk(page, status, steps) {
  const lane = page.locator(`.k-col[data-status="${status}"]`);
  await lane.scrollIntoViewIfNeeded();
  await lane.locator(`[data-card="card-${status}-0"]`).focus();
  for (let i = 1; i <= steps; i++) {
    await page.keyboard.press('ArrowDown');
    await page.waitForFunction(id => document.activeElement.dataset.card === id, `card-${status}-${i}`, {timeout: 3000});
  }
}

async function checkWindow(t) {
  const {page} = t;
  await largeBoard(t, 1000);
  const board = page.locator('.kanban'), list = board.locator('.k-cards').first();
  assert.ok(await list.locator('.k-card').evaluateAll(rows => new Set(rows.map(r => r.offsetHeight)).size > 1));
  await walk(page, 'triage', 37);
  await page.keyboard.press('ArrowUp');
  const focused = page.locator('[data-card="card-triage-36"]:focus');
  await focused.waitFor();
  const item = list.getByRole('listitem').filter({has: focused});
  assert.equal(await item.getAttribute('aria-posinset'), '37');
  assert.equal(await item.getAttribute('aria-setsize'), '400');
  await page.keyboard.press('Space');
  await page.keyboard.press('ArrowRight');
  await board.locator('.k-col.over[data-status="todo"]').waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('.k-card.grabbed').count(), 0);
  // Release focus before scrolling: a focused row may legitimately stay mounted.
  await page.locator('#filter-toggle').focus();
  await board.evaluate(el => el.scrollLeft = 0);
  await list.evaluate(el => el.scrollTop = Math.floor(el.scrollHeight / 2));
  await settle(page);
  const anchor = await list.evaluate(el => {
    const bounds = el.getBoundingClientRect();
    return [...el.querySelectorAll('.k-card')].find(row => {
      const rect = row.getBoundingClientRect();
      return rect.top >= bounds.top && rect.bottom <= bounds.bottom;
    })?.dataset.card;
  });
  assert.ok(anchor, 'no complete row in the middle of the list');
  const row = list.locator(`[data-card="${anchor}"]`);
  const offset = () => row.evaluate(el => el.getBoundingClientRect().top - el.closest('.k-cards').getBoundingClientRect().top);
  const before = await offset();
  await board.evaluate(el => el.scrollLeft = el.scrollWidth);
  await board.locator('.k-col[data-status="done"] .k-card').first().waitFor();
  await page.waitForFunction(() => !document.querySelector('.k-col[data-status="triage"] .k-card'), null, {timeout: 3000});
  await board.evaluate(el => el.scrollLeft = 0);
  await row.waitFor();
  await settle(page);
  assert.ok(Math.abs(await offset() - before) <= 2, `scroll position changed for ${anchor}`);
  await page.setViewportSize({width: t.vpName === 'mobile' ? 390 : 1181, height: t.vp.height - 70});
  await settle(page);
  assert.ok(await row.evaluate(el => {
    const bounds = el.closest('.k-cards').getBoundingClientRect(), rect = el.getBoundingClientRect();
    return rect.bottom > bounds.top && rect.top < bounds.bottom;
  }), `resize lost ${anchor}`);
  assert.ok(await list.locator('.k-card').count() <= 32);
  await t.shot(`board-window-resized-${t.vpName}.png`);
}

module.exports = suite('board-ui', [
  {name: 'board-window bounds active jobs and rail animations', needs: ['cards'], fn: async t => {
    await largeBoard(t, 1000);
    const rail = t.page.locator('.rail-item[data-status]');
    const jobs = t.page.locator('.jobs button.chip');
    const counts = [await rail.count(), await jobs.count()];
    assert.ok(counts.every(n => n > 0 && n <= 30), `mounted rail and jobs: ${counts}`);
    for (const [key, entries] of [['work', rail], ['jobs', jobs]]) {
      const first = await entries.first().textContent();
      await t.page.locator(`[data-${key}-next]`).click();
      assert.notEqual(await entries.first().textContent(), first);
      assert.equal(await entries.count(), 30);
      await t.page.locator(`[data-${key}-prev]`).click();
      assert.equal(await entries.first().textContent(), first);
    }
  }},
  {name: 'board-window keyboard, column suspension, scroll anchor and resize', boardMode: 'kanban',
    viewports: ['desktop', 'mobile'], needs: ['cards'], fn: checkWindow},
  ...[100, 1000, 10000].flatMap(size => [
    {name: `board-window Kanban ${size} cards`, boardMode: 'kanban', viewports: size === 1000 ? ['desktop', 'mobile'] : ['desktop'],
      needs: ['cards'], fn: t => benchmarkKanban(t, size)},
    {name: `board-window List ${size} cards`, needs: ['cards'], fn: async t => {
      const {readyMs} = await largeBoard(t, size);
      const list = t.page.locator('.board-panel .table-wrap');
      const metrics = await measureBoard(t, list);
      const mounted = await list.locator('[data-row]').count();
      console.log(`# board-window list ${size} desktop`, JSON.stringify({mounted, readyMs, ...metrics}));
      assert.equal(await t.page.locator('#board-h .count').textContent(), String(size));
      assert.ok(mounted > 0 && mounted <= 40, `List mounted ${mounted} rows`);
    }}
  ]),
  {name: 'Kanban lists scroll independently under fixed headers', boardMode: 'kanban', needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
    const cards = ['triage', 'todo'].flatMap(status => Array.from({length: 20}, (_, i) => ({
      ...t.data.cards[0], id: `card-${status}-${i}`, title: `Review ${status} item ${i + 1}`, status, dependencies: []
    })));
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}));
    await t.open();
    const board = t.page.getByRole('group', {name: 'Kanban board'});
    const lists = board.locator('.k-cards');
    const first = lists.first().locator('.k-card');
    await first.first().focus();
    await t.shot(`kanban-scroll-${t.vpName}.png`);
    assert.ok((await board.boundingBox()).height <= t.page.viewportSize().height);
    const header = board.locator('.k-head').first();
    const top = (await header.boundingBox()).y;
    await walk(t.page, 'triage', 19);
    assert.ok(await lists.first().evaluate(el => el.scrollTop > 0));
    assert.equal(await lists.nth(1).evaluate(el => el.scrollTop), 0);
    assert.equal((await header.boundingBox()).y, top);
    await walk(t.page, 'todo', 19);
    assert.ok(await lists.nth(1).evaluate(el => el.scrollTop > 0));
    assert.ok(await lists.first().evaluate(el => el.scrollTop > 0));
    await board.locator('.k-col').last().scrollIntoViewIfNeeded();
    assert.ok(await board.evaluate(el => el.scrollLeft > 0));
  }},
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
  // 2.06: zero matches in Kanban is not an empty board, and one activation clears every filter without losing focus.
  {name: '2.06: explicit Archived status includes archived cards in the total', needs: ['cards'], fn: async t => {
    const base = t.data.cards[0];
    const cards = ['todo', 'archived', 'archived'].map((status, i) => ({...base, id: `card-count-${i}`, title: `Item ${i}`, status, dependencies: []}));
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}));
    await t.open();
    await t.page.locator('#filter-toggle').click();
    const total = t.page.locator('[data-filter-total]');
    assert.equal(await total.innerText(), '1 of 1 cards');
    await t.page.locator('#board-filters button[data-status=archived]').click();
    assert.equal(await total.innerText(), '2 of 3 cards');
    assert.doesNotMatch(await t.page.locator('#board-filters').innerText(), /2 hidden/);
  }},
  {name: '2.06: Kanban with zero matches says so and one Clear restores the cards', boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open();
    const total = Number(await t.page.locator('#board-h .count').textContent());
    await t.page.keyboard.press('/');
    await t.combo('Open a card').fill('zz-no-card-matches-this');
    const empty = t.page.locator('[data-filter-empty]');
    await empty.waitFor();
    assert.equal(await t.page.locator('.k-card').count(), 0);
    assert.equal(await t.page.getByRole('heading', {name: 'No cards yet'}).count(), 0, 'a filter miss reads as an empty board');
    assert.match(await empty.innerText(), /No cards match the filters/);
    assert.match(await empty.innerText(), new RegExp(`${total} cards? hidden`));
    await t.shot(`2.06-kanban-filtered-empty-${t.vpName}.png`);
    const clear = empty.getByRole('button', {name: 'Clear 1 filter'});
    await clear.focus(); await t.page.keyboard.press('Enter');
    await t.page.locator('.k-card').first().waitFor();
    assert.equal(Number(await t.page.locator('#board-h .count').textContent()), total);
    assert.equal(await empty.count(), 0);
    const focus = await t.page.evaluate(() => document.activeElement?.id || document.activeElement?.tagName);
    // The Filters toggle stays after Clear; the search box would open its card list on focus.
    assert.equal(focus, 'filter-toggle', `focus went to ${focus}, not the Filters toggle`);
  }},
  {name: '2.06: a held card names its hold, owner and open blockers without color', boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const base = {...t.data.cards[0], labels: [], plan: null, allowed_moves: [], allowed_actions: []};
    const blocker = {...base, id: 'card-blocker', title: 'Signing key rotation', status: 'todo', dependencies: [], priority: 0};
    const held = {...base, id: 'card-held', title: 'Release notes', status: 'ready', dependencies: [blocker.id], priority: 2, auto_dispatch_hold: true};
    const cards = [held, blocker];
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}));
    await fake(t.page).route(['GET /api/board/meta'], r => json(r, {project: t.data.projectId, total: 2, cards: {[held.id]: {owner: 'alice', attempts: 1}, [blocker.id]: {owner: null, attempts: 0}}}));
    await t.open();
    const card = t.page.locator(`.k-card[data-card="${held.id}"]`);
    await t.page.locator('.k-col[data-status="ready"]').scrollIntoViewIfNeeded();
    await t.page.waitForFunction(id => /owner alice/.test(document.querySelector(`.k-card[data-card="${id}"]`)?.getAttribute('aria-label') ?? ''), held.id);
    const label = await card.getAttribute('aria-label');
    assert.match(label, /^Release notes, status ready, priority 2, on hold: automatic dispatch skips it, owner alice, waits on 1 open dependency: Signing key rotation$/);
    assert.match(await card.innerText(), /On hold/);
    assert.match(await card.innerText(), /Waits on 1/);
    await t.shot(`2.06-held-card-${t.vpName}.png`);
    await t.page.locator('.k-col[data-status="todo"]').scrollIntoViewIfNeeded();
    assert.match(await t.page.locator(`.k-card[data-card="${blocker.id}"]`).getAttribute('aria-label'), /, no owner$/);
  }},
  {name: '2.06: Queue counts its own rows, and Clear keeps focus in the filter bar', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const base = {...t.data.cards[0], labels: [], plan: null, dependencies: [], allowed_moves: [], allowed_actions: []};
    const cards = [
      {...base, id: 'card-q1', title: 'Queued ready', status: 'ready', priority: 0},
      {...base, id: 'card-q2', title: 'Queued todo', status: 'todo', priority: 0},
      {...base, id: 'card-q3', title: 'Finished work', status: 'done', priority: 0},
      {...base, id: 'card-q4', title: 'Another finished', status: 'done', priority: 0},
      {...base, id: 'card-q5', title: 'Old idea', status: 'archived', priority: 0}
    ];
    const decisions = [{card_id: 'card-q1', decision: 'reserved', reason: null}, {card_id: 'card-q2', decision: 'waiting', reason: 'NotReady(Todo)'}];
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions}));
    await t.open({view: 'queue'});
    await t.page.locator('table.data tbody tr').first().waitFor();
    const bar = t.page.getByRole('search', {name: 'Filter cards'});
    assert.match(await bar.innerText(), /2 of 2 queue rows/);
    const status = bar.getByRole('group', {name: 'Status filter'});
    assert.match(await status.getByRole('button', {name: /^All/}).innerText(), /All\s*2$/);
    assert.match(await status.getByRole('button', {name: /^done/}).innerText(), /done\s*0$/);
    await bar.locator('select').nth(1).selectOption('high');
    const empty = t.page.locator('[data-filter-empty]');
    await empty.waitFor();
    assert.match(await empty.innerText(), /2 queue rows hidden/);
    await t.shot(`2.06-queue-filtered-empty-${t.vpName}.png`);
    await bar.getByRole('button', {name: 'Clear 1 filter'}).click();
    await t.page.locator('table.data tbody tr').first().waitFor();
    assert.equal(await t.page.evaluate(() => document.activeElement?.id), 'search');
  }},
  {name: '2.06: a phone list row leaves out empty Dependencies and Queue fields', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    const base = {...t.data.cards[0], labels: [], plan: null, dependencies: [], allowed_moves: [], allowed_actions: []};
    const cards = [{...base, id: 'card-m1', title: 'No links', status: 'todo'}];
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}));
    await t.open();
    const row = t.page.locator('table.data tbody tr:not(.grp)').first();
    for (const label of ['Dependencies', 'Queue position']) {
      const cell = row.locator(`td[data-label="${label}"]`);
      assert.equal(await cell.count(), 1, `${label} cell missing; desktop columns need it`);
      assert.equal(await cell.evaluate(el => getComputedStyle(el).display), 'none', `${label} shows an empty field on a phone`);
    }
    await t.shot(`2.06-list-mobile.png`);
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
  {name: 'Check run asks for the run of the attempt, so a run that the list no longer holds is found', needs: ['running'], fn: async t => {
    const at = new Date().toISOString(), asked = [];
    const run = id => ({id: 'run-old', card_id: 'card-old', attempt_id: id, worker: 'worker-old', state: 'terminated', terminal: 'completed', last_heartbeat: at, failures: 0});
    await fake(t.page).route(['GET /api/runs'], r => { const id = new URL(r.request().url()).searchParams.get('attempt'); if (id) asked.push(id); return json(r, id ? [run(id)] : []); });
    await fake(t.page).route({op: 'GET /api/runs/{run_id}', params: {run_id: 'run-old'}}, r => json(r, run(asked[0])));
    await t.open(); await t.openDrawer(t.data.cards.find(c => c.status === 'running').title); const d = drawer(t); await t.inspect('Execution');
    await d.getByRole('button', {name: 'Check run'}).first().click();
    const line = d.locator('li.item-card .sub').first(); await line.waitFor(); assert.match(await line.innerText(), /worker-old/); assert.equal(asked.length, 1);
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
