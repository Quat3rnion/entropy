// M7.25: popup notes (InfoNote) and the misleading-UI audit. The popup is checked by mouse hover, click, touch tap and keyboard, Escape,
// outside press and blur, and it must stay inside the viewport at 360px. A sample of converted views must carry notes with an
// "About ..." name and a role=tooltip popup. The job strip test mocks a running card without a run; everything else only reads.
const {suite, assert, BASE, VIEWS, blockWrites} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm725');
const {json, emptyCardRead} = require('./_shared.cjs');

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const trig = (t, topic) => t.page.getByRole('button', {name: `About ${topic}`, exact: true}).first();
const popOf = async (t, btn) => t.page.locator('#' + await btn.getAttribute('aria-controls'));
const isOpen = async btn => (await btn.getAttribute('aria-expanded')) === 'true';
const inside = async (page, loc, vp) => {
  const r = await loc.boundingBox(); assert.ok(r, 'popup has no box');
  assert.ok(r.x >= 0 && r.y >= 0 && r.x + r.width <= vp.width + 0.5 && r.y + r.height <= vp.height + 0.5, `popup leaves the viewport: ${JSON.stringify(r)} in ${vp.width}x${vp.height}`);
  return r;
};
async function chat(t) {
  await t.open({view: 'chat'});
  await t.page.getByRole('button', {name: /^Model: /}).click();
  await trig(t, 'the chat model').waitFor();
}

// Views with notes after the conversion. Each must show at least one trigger with a tooltip that has text.
const SAMPLE = ['chat', 'board', 'queue', 'git', 'skills', 'mcp', 'plugins', 'memory', 'sessions', 'settings'];

module.exports = suite('m725', [
  {name: 'm725 hover: a mouse hover opens the note after a short delay, the popup is a tooltip described by the trigger, leaving closes it', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await chat(t); const b = trig(t, 'the chat model'); const pop = await popOf(t, b);
    assert.equal(await pop.getAttribute('role'), 'tooltip'); assert.equal(await isOpen(b), false);
    await b.hover(); await t.page.waitForTimeout(80); assert.equal(await isOpen(b), false, 'opened without a delay');
    await pop.waitFor({state: 'visible'}); assert.equal(await isOpen(b), true);
    assert.equal(await b.getAttribute('aria-describedby'), await b.getAttribute('aria-controls'));
    assert.match(await pop.innerText(), /controller picks (one|the model) itself|route_key|provider_id/);
    await pop.hover(); await t.page.waitForTimeout(300); assert.equal(await isOpen(b), true, 'moving onto the popup closed it');
    await t.shot(`m725-hover-${t.vpName}.png`);
    await t.page.mouse.move(5, 5); await pop.waitFor({state: 'hidden'}); assert.equal(await isOpen(b), false);
  }},
  {name: 'm725 click: a click pins the note open, a second click closes it, a press outside closes it', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await chat(t); const b = trig(t, 'the chat model'); const pop = await popOf(t, b);
    await b.click(); await pop.waitFor({state: 'visible'}); assert.equal(await isOpen(b), true);
    assert.match(await pop.innerText(), /controller picks (one|the model) itself|route_key|provider_id/);
    await inside(t.page, pop, t.vp); await noOverflow(t); await t.shot(`m725-click-${t.vpName}.png`);
    await b.click(); await pop.waitFor({state: 'hidden'});
    await b.click(); await pop.waitFor({state: 'visible'});
    await t.page.locator('[data-chat-route] .eyebrow').click(); await pop.waitFor({state: 'hidden'}); assert.equal(await isOpen(b), false);
  }},
  {name: 'm725 keyboard: Enter and Space open the focused note, Escape closes it and keeps focus on the trigger, Tab away closes it', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await chat(t); const b = trig(t, 'the chat model'); const pop = await popOf(t, b);
    await b.focus(); await t.page.keyboard.press('Enter'); await pop.waitFor({state: 'visible'});
    await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'});
    assert.equal(await b.evaluate(el => el === document.activeElement), true, 'focus left the trigger on Escape');
    await t.page.keyboard.press('Space'); await pop.waitFor({state: 'visible'});
    const vis = await b.evaluate(el => el.matches(':focus-visible')); assert.equal(vis, true, 'no visible focus ring');
    await t.page.keyboard.press('Tab'); await pop.waitFor({state: 'hidden'}); assert.equal(await isOpen(b), false);
  }},
  {name: 'm725 tap: on a touch screen at 360px a tap opens the note inside the viewport, a tap outside closes it', viewports: ['mobile'], needs: ['project'], fn: async t => {
    const ctx = await t.browser.newContext({viewport: t.vp, hasTouch: true, isMobile: true});
    await blockWrites(ctx, t.writes);
    const page = await ctx.newPage();
    try {
      await page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}`); await page.locator('.topbar').waitFor(); await page.waitForLoadState('networkidle').catch(() => {});
      await page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).tap(); await page.waitForTimeout(260); await page.locator('#view-chat').tap(); await page.waitForTimeout(300);
      await page.getByRole('button', {name: /^Model: /}).tap();
      const b = page.getByRole('button', {name: 'About the chat model', exact: true});
      await b.waitFor(); await b.scrollIntoViewIfNeeded();
      const pop = page.locator('#' + await b.getAttribute('aria-controls'));
      await b.tap(); await pop.waitFor({state: 'visible'}); await page.waitForTimeout(100);
      await inside(page, pop, t.vp);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth) <= t.vp.width, 'overflow with the popup open');
      if (process.env.SHOT_DIR) await page.screenshot({path: require('path').join(process.env.SHOT_DIR, 'm725-tap-mobile.png')});
      await page.touchscreen.tap(4, 300); await pop.waitFor({state: 'hidden'});
    } finally { await ctx.close(); }
  }},
  {name: 'm725 containment: every note of the Chat view opens inside a 360px viewport and near its trigger', viewports: ['mobile', 'desktop'], needs: ['project'], fn: async t => {
    await chat(t); const all = t.page.locator('[data-info-trigger]'); const n = await all.count(); assert.ok(n >= 2, 'expected notes in Chat, found ' + n);
    for (let i = 0; i < n; i++) {
      const b = all.nth(i); if (!(await b.isVisible())) continue;
      await b.scrollIntoViewIfNeeded(); await b.click(); const pop = await popOf(t, b); await pop.waitFor({state: 'visible'});
      const r = await inside(t.page, pop, t.vp); const tb = await b.boundingBox();
      assert.ok(Math.abs((r.y > tb.y ? r.y - (tb.y + tb.height) : tb.y - (r.y + r.height))) <= 12, 'popup is not next to its trigger');
      await noOverflow(t);
      await t.page.keyboard.press('Escape'); await pop.waitFor({state: 'hidden'});
    }
  }},
  {name: 'm725 converted views: sampled views carry notes named "About ..." with tooltip text, and none overflows at 360px', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'board'}); const miss = [];
    for (const v of SAMPLE.filter(v => VIEWS.includes(v))) {
      await t.go(v); await t.page.waitForTimeout(200);
      const btns = t.page.locator('main [data-info-trigger]'); const n = await btns.count();
      if (!n) { miss.push(v); continue; }
      const b = btns.first(); assert.match(await b.getAttribute('aria-label'), /^About \S/);
      const pop = await popOf(t, b); assert.equal(await pop.getAttribute('role'), 'tooltip');
      assert.ok((await pop.textContent()).trim().length > 10, `${v}: empty note`);
      if (await b.isVisible()) { await b.scrollIntoViewIfNeeded(); await b.click(); await pop.waitFor({state: 'visible'}); await inside(t.page, pop, t.vp); await t.page.keyboard.press('Escape'); }
      await noOverflow(t);
      if (v === 'settings' || v === 'git') await t.shot(`m725-view-${v}-${t.vpName}.png`);
    }
    assert.deepEqual(miss, [], 'views without a note: ' + miss.join(', '));
  }},
  {name: 'm725 job strip: a running card without a run is warning-toned, does not pulse, and explains itself; a card with a run still pulses', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = t.data.projectId, at = '2026-11-28T23:25:47Z';
    const cards = [{id: 'card-m725-orphan', project_id: p, title: 'Orphaned running card', body: '', status: 'running', priority: 1, dependencies: [], created_at: at},
      {id: 'card-m725-live', project_id: p, title: 'Card with a worker', body: '', status: 'running', priority: 0, dependencies: [], created_at: at}];
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/stalled'], r => json(r, [{card_id: 'card-m725-orphan', title: 'Orphaned running card', attempt_id: 'attempt-o', last_seen: at, reason: 'no worker picked up the reserved attempt'}]));
    fake(t.page).route(['GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/workspace'], r => json(r, /\/(attempts|events)$/.test(r.request().url()) ? [] : {}), {url: /\/api\/cards\/card-m725-[a-z]+(\/.*)?$/});
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/workspace'], r => json(r, r.request().url().includes('/attempts') ? [] : r.request().url().match(/\/events$/) ? [] : {}), {url: /\/api\/cards\/card-m725-[a-z]+(\/.*)?$/});
    fake(t.page).route(['GET /api/runs'], r => json(r, [{id: 'run-m725', card_id: 'card-m725-live', attempt_id: 'attempt-x', worker: 'w1', state: 'active', terminal: null, failures: 0, last_heartbeat: new Date().toISOString()}]));
    await t.open({view: 'board'}); await t.page.waitForTimeout(300);
    const orphan = t.page.locator('.jobs .chip', {hasText: 'Orphaned running card'}); await orphan.waitFor();
    assert.equal(await orphan.getAttribute('data-tone'), 'warn'); assert.match(await orphan.innerText(), /stalled: no worker picked up the reserved attempt/);
    assert.equal(await orphan.locator('.shape').evaluate(el => getComputedStyle(el).animationName), 'none', 'an orphaned card pulses like live work');
    const live = t.page.locator('.jobs .chip', {hasText: 'Card with a worker'});
    assert.notEqual(await live.locator('.shape').evaluate(el => getComputedStyle(el).animationName), 'none');
    const note = trig(t, 'running cards without a run'); assert.equal(await note.count(), 1);
    assert.match(await (await popOf(t, note)).textContent(), /does not reclaim it[\s\S]*release it to ready/);
    if (t.vpName === 'desktop') { // list view: the status cell carries the stalled badge and its popup note with reason and last seen
      const row = t.page.locator('tr', {hasText: 'Orphaned running card'}); await row.locator('[data-stalled]').waitFor();
      const b = row.getByRole('button', {name: 'About why this card is stalled'}); await b.click(); const pop = await popOf(t, b); await pop.waitFor({state: 'visible'});
      assert.match(await pop.innerText(), /no worker picked up the reserved attempt\. Last seen/); await t.page.keyboard.press('Escape');
      assert.equal(await t.page.locator('tr', {hasText: 'Card with a worker'}).locator('[data-stalled]').count(), 0);
    }
    await noOverflow(t); await t.shot(`m725-jobs-${t.vpName}.png`);
  }},
  {name: 'm725 release: the inspector shows a stalled card with its reason and a two-step Release that posts once and shows the card the controller returns', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = t.data.projectId, at = '2026-11-28T23:25:47Z'; let card = {id: 'card-m725-st', project_id: p, title: 'Stalled seed card', body: '', status: 'running', priority: 1, dependencies: [], created_at: at};
    const posts = []; let stalled = [{card_id: card.id, title: card.title, attempt_id: 'attempt-st', last_seen: at, reason: 'no worker picked up the reserved attempt'}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/projects/{project}/stalled'], r => json(r, stalled));
    fake(t.page).route(['GET /api/runs'], r => json(r, []));
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'POST /api/cards/{card}/release', 'GET /api/cards/{card}/run-stream', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty;
      const u = r.request().url();
      if (r.request().method() === 'POST' && u.endsWith('/release')) { posts.push(u); card = {...card, status: 'ready'}; stalled = []; return json(r, card); }
      if (u.endsWith('/attempts')) return json(r, [{id: 'attempt-st', card_id: card.id, reserved_at: at, finished_at: card.status === 'running' ? null : at}]);
      if (/\/(events|patch)$/.test(u)) return json(r, []);
      return json(r, u.endsWith('card-m725-st') ? card : u.endsWith('/best-of') ? null : {}); // a card with no best-of batch reads null, as the controller answers
    }, {url: /\/api\/cards\/card-m725-st(\/[a-z-]+)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m725-st$/});
    await t.open({view: 'board'}); await t.page.locator('tr', {hasText: 'Stalled seed card'}).locator('.cell-title').click();
    const note = t.page.locator('[data-stalled-card]'); await note.waitFor();
    assert.match(await note.innerText(), /Stalled\.[\s\S]*no worker picked up the reserved attempt; last seen/); assert.ok(await note.evaluate(e => e.classList.contains('warn')));
    const rel = note.getByRole('button', {name: 'Release to ready'}); await rel.click();
    assert.equal(posts.length, 0, 'the first click released the card'); await t.page.waitForTimeout(400); await t.page.waitForTimeout(250); await t.shot(`m725-release-armed-${t.vpName}.png`);
    await note.getByRole('button', {name: 'Confirm release'}).click();
    await t.page.locator('[data-stalled-card]').waitFor({state: 'detached'}); assert.equal(posts.length, 1);
    assert.match(await t.page.locator('.drawer, aside').filter({hasText: 'Stalled seed card'}).first().innerText(), /ready/);
    await noOverflow(t); await t.shot(`m725-release-done-${t.vpName}.png`);
  }},
  ...['blocked', 'paused', 'canceled'].map(status => ({name: `m725 release: a ${status} card with an unproven worker end explains the stop, releases once and keeps its status`, viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = t.data.projectId, at = '2026-11-28T23:25:47Z', reason = 'the worker did not confirm that it ended';
    const card = {id: 'card-m725-st', project_id: p, title: 'Stopped seed card', body: '', status, priority: 1, dependencies: [], created_at: at};
    const posts = []; let stalled = [{card_id: card.id, title: card.title, attempt_id: 'attempt-st', last_seen: at, reason, stopped: true}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/projects/{project}/stalled'], r => json(r, stalled));
    fake(t.page).route(['GET /api/runs'], r => json(r, []));
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'POST /api/cards/{card}/release', 'GET /api/cards/{card}/run-stream', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty;
      const u = r.request().url();
      if (r.request().method() === 'POST' && u.endsWith('/release')) { posts.push(u); stalled = []; return json(r, card); }
      if (u.endsWith('/attempts')) return json(r, [{id: 'attempt-st', card_id: card.id, reserved_at: at, finished_at: posts.length ? at : null}]);
      if (/\/(events|patch)$/.test(u)) return json(r, []);
      return json(r, u.endsWith('card-m725-st') ? card : u.endsWith('/best-of') ? null : {});
    }, {url: /\/api\/cards\/card-m725-st(\/[a-z-]+)?$/});
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m725-st$/});
    await t.open({view: 'board'});
    const row = t.page.locator('tr', {hasText: card.title}), mark = row.locator('[data-stalled]');
    await mark.getByText('release needed', {exact: true}).waitFor();
    const about = row.getByRole('button', {name: 'About why this card needs a release'}), text = await (await popOf(t, about)).textContent();
    assert.ok(text.includes(reason)); assert.doesNotMatch(text, /running card|capacity slot|back to ready/);
    await row.locator('.cell-title').click();
    const note = t.page.locator('[data-stopped-card]'); await note.waitFor();
    const said = (await note.innerText()).replace(/\s+/g, ' ');
    assert.ok(said.includes('This card stopped, but the controller cannot prove that its worker ended. Make sure that the worker ended, then release the card. The card keeps its status.'), said);
    assert.ok(said.includes(reason)); assert.doesNotMatch(said, /capacity slot|to ready/);
    assert.equal(await t.page.locator('[data-stalled-card], [data-orphan-card]').count(), 0);
    const release = note.getByRole('button', {name: 'Release attempt', exact: true});
    await release.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await noOverflow(t); await t.shot(`m725-stopped-${status}-${t.vpName}.png`);
    await release.press('Enter'); assert.equal(posts.length, 0, 'the first press released the card');
    await note.getByRole('button', {name: 'Confirm release'}).press('Enter');
    await note.waitFor({state: 'detached'}); assert.equal(posts.length, 1);
    await t.page.getByText(`Released "${card.title}". Its status is ${status}.`).first().waitFor();
    assert.equal(await mark.count(), 0);
  }})),
  {name: 'm725 stopped card: the Kanban card says that a release is needed', viewports: ['desktop', 'mobile'], boardMode: 'kanban', needs: ['cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status !== 'running');
    fake(t.page).route(['GET /api/projects/{project}/stalled'], r => json(r, [{card_id: card.id, title: card.title, attempt_id: 'attempt-st', last_seen: card.created_at, reason: 'the worker did not confirm that it ended', stopped: true}]));
    fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: /\/api\/board\?/});
    await t.open({view: 'board'});
    const k = t.page.locator(`.k-card[data-card="${card.id}"]`); await k.locator('[data-stalled]').getByText('release needed', {exact: true}).waitFor();
    assert.match(await k.getAttribute('aria-label'), /, release needed,/); assert.doesNotMatch(await k.getAttribute('aria-label'), /stalled/);
  }},
  {name: 'm725 live read-only: the live Chat route note agrees with the controller (routes and providers as read), and the strip marks orphans', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const get = async p => (await t.page.request.get(BASE + 'api/' + p)).json();
    await chat(t); const routes = await get('model-routes'); const note = await t.page.locator('[data-chat-route-note]').textContent();
    if (!routes.length) assert.match(note, /first enabled provider that has credentials and a default model/);
    assert.doesNotMatch(note, /picks a provider itself/);
    const cards = t.data.cards.filter(c => c.status === 'running'); const runs = await get('runs'); const stalled = await get(`projects/${t.data.projectId}/stalled`);
    assert.ok(Array.isArray(stalled), 'GET /api/projects/:id/stalled is not a list');
    await t.go('board');
    for (const st of stalled) { const row = t.page.locator('tr', {hasText: st.title}).first(); if (await row.count()) assert.equal(await row.locator('[data-stalled]').count(), 1, `${st.title}: no stalled mark`); }
    for (const c of cards) {
      const chip = t.page.locator('.jobs .chip', {hasText: c.title}).first(); if (!(await chip.count())) continue;
      const hasRun = runs.some(r => r.card_id === c.id && r.state !== 'terminated' && !r.terminal); const isStalled = stalled.some(r => r.card_id === c.id);
      assert.equal(await chip.getAttribute('data-tone'), hasRun && !isStalled ? 'accent' : 'warn', `${c.title}: tone does not match the run and stalled lists`);
    }
  }}
]);
