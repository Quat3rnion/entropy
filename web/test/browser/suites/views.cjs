const {suite, assert, VIEWS} = require('../lib.cjs');
const {controller: fakeController} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const SETTINGS = ['Health', 'Security', 'Project location', 'Project workflow', 'Agents', 'Tool permissions', 'Providers', 'Display', "This tab's action log", 'Access', 'Schedules', 'Notifications', 'Runtime'];
const heading = {board: 'Cards', chat: 'Chat', queue: 'Dispatch plan', activity: 'Event feed', projects: 'All projects', recipes: 'Recipes', hosts: 'Hosts', files: 'Files', terminal: 'Terminal', git: 'Git', gitlab: 'GitLab', knowledge: 'Project knowledge', plans: 'Plans', memory: 'Agent memory', skills: 'Skills', mcp: 'MCP servers', plugins: 'Plugins', sessions: 'Sessions', conversations: 'Conversations', workstations: 'Workstations', stats: 'Statistics', settings: 'Control Center'};

module.exports = suite('views', [
  {name: 'Panel polish: activity rows are keyboard disclosures with flat separators', viewports: ['desktop', 'laptop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'});
    const first = t.page.locator('.feed > li > details').first();
    const summary = first.locator(':scope > summary');
    await summary.press('Enter');
    await first.getByRole('button', {name: 'Open card'}).waitFor();
    await t.shot(`activity-${t.vpName}.png`);
    await summary.press('Space');
    await t.page.getByRole('group', {name: 'Activity view'}).getByRole('button', {name: 'By card'}).click();
    const job = t.page.locator('[aria-labelledby=jobs-h] details.disclosure').first();
    await job.locator(':scope > summary').focus();
    await job.evaluate(e => e.scrollIntoView({block: 'center'}));
    await t.shot(`jobs-${t.vpName}.png`);
    assert.equal(await job.evaluate(e => getComputedStyle(e).borderRightWidth), '0px');
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }},
  {name: 'every view loads, has its heading and raises no console or page errors', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], fn: async t => {
    await t.open();
    for (const v of VIEWS) {
      await t.go(v); await t.page.waitForLoadState('networkidle').catch(() => {}); await t.page.waitForTimeout(300);
      assert.equal(await t.page.locator('#view-' + v).getAttribute('aria-current'), 'page', v + ' tab not selected');
      assert.ok(await t.page.getByRole('heading', {name: heading[v]}).first().isVisible(), `${v}: heading "${heading[v]}" not visible`);
      assert.equal(await t.page.locator('main .note.bad[role=alert]').count(), 0, `${v}: unexpected error banner: ${await t.page.locator('main .note.bad[role=alert]').allInnerTexts()}`);
      await t.shot(`after-view-${v}-${t.vpName}.png`);
    }
  }},
  {name: 'sub-tabs of sessions, knowledge and Control Center load without errors', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'sessions'}); for (const id of ['traces', 'runs', 'broadcast', 'sessions']) { await t.page.locator('#st-' + id).click(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#st-' + id).getAttribute('aria-selected'), 'true'); }
    await t.go('knowledge'); for (const id of ['notes', 'todos', 'plans', 'artifacts']) { await t.page.locator('#kn-' + id).click(); await t.page.waitForTimeout(200); assert.equal(await t.page.locator('#kn-' + id).getAttribute('aria-selected') ?? await t.page.locator('#kn-' + id).getAttribute('aria-current'), 'true'); }
    await t.go('settings'); for (const s of SETTINGS) { await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + s)}).click(); await t.page.waitForTimeout(150); assert.ok((await t.page.locator('#cc-panel').innerText()).length > 20, s + ' panel is empty'); }
  }},
  {name: 'Control Center security panel states trust, no login and redaction; redaction tester masks secrets', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Security'}).click();
    const txt = await t.page.locator('#cc-panel').innerText(); assert.match(txt, /Sign-in(On|Off)?[\s\S]*HttpOnly cookie that this page cannot read/); assert.match(txt, /Enforced by the controller/); assert.match(txt, /Log redaction policy/);
    assert.equal((await t.page.locator('pre[aria-label="Redacted result"]').innerText()).trim(), 'Authorization: [redacted] and token=[redacted] plus [redacted]');
  }},
  {name: 'board table: sticky header, local scroll wrapper, label-per-row reflow at 640px', needs: ['cards'], fn: async t => {
    await t.open(); const m = await t.page.evaluate(() => ({th: getComputedStyle(document.querySelector('table.data thead th')).position, wrap: getComputedStyle(document.querySelector('.table-wrap')).overflowX, labels: [...document.querySelector('table.data tbody tr:not(.grp)').querySelectorAll('td')].map(d => d.dataset.label)}));
    assert.equal(m.th, 'sticky'); assert.equal(m.wrap, 'auto'); assert.ok(m.labels.every(Boolean), 'a cell has no data-label');
    await t.page.setViewportSize({width: 600, height: 800}); await t.page.waitForTimeout(250);
    const r = await t.page.evaluate(() => ({td: getComputedStyle(document.querySelector('table.data tbody tr:not(.grp) td')).display, head: getComputedStyle(document.querySelector('table.data thead')).position}));
    assert.equal(r.td, 'block'); assert.equal(r.head, 'absolute');
  }},
  {name: 'status segment filter narrows the board and Clear restores it', needs: ['cards'], fn: async t => {
    await t.open(); const shown = t.data.cards.filter(c => c.status !== 'archived'), status = shown[0].status, n = shown.filter(c => c.status === status).length;
    await t.expandFilters(); await t.page.getByRole('group', {name: 'Status filter'}).getByRole('button', {name: new RegExp('^' + status)}).click(); assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), n);
    await t.page.getByRole('button', {name: /Clear 1 filter/}).click(); assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), shown.length, 'archived cards are hidden by default');
  }},
  {name: 'queue shows the controller decisions with readable wait reasons', needs: ['cards'], fn: async t => {
    await t.open({view: 'queue'}); await t.page.locator('table.data tbody tr').first().waitFor();
    const txt = await t.page.locator('table.data').innerText(); assert.match(txt, /next|waiting/); assert.doesNotMatch(txt, /NotReady\(|CapacityFull \{|UnfinishedDependencies\(/, 'raw Rust debug text leaked');
  }},
  {name: 'activity feed merges events newest first and rows expand', needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'}); await t.page.locator('.feed > li').first().waitFor({timeout: 10000});
    const times = await t.page.locator('.feed > li time').evaluateAll(es => es.map(e => Date.parse(e.getAttribute('datetime')))); assert.ok(times.length > 0); for (let i = 1; i < times.length; i++) assert.ok(times[i - 1] >= times[i], 'feed is not newest first');
    await t.page.locator('.feed > li summary').first().click(); await t.page.locator('.feed details[open] .fbody .md-wrap, .feed details[open] .fbody details.raw').first().waitFor(); await t.page.locator('.feed details[open] details.raw summary').first().click(); await t.page.locator('.feed details[open] details.raw pre').first().waitFor();
  }},
  {name: '3.03: activity reads one bounded project cursor, never per-card histories, and idles on the forward cursor', needs: ['cards'], fn: async t => {
    const reads = [];
    t.page.on('request', r => { const u = r.url(); if (/\/api\/(projects\/[^/]+|cards\/[^/]+)\/events/.test(u)) reads.push(u); });
    await t.open({view: 'activity'}); await t.page.locator('.feed > li').first().waitFor({timeout: 15000});
    const cards = reads.filter(u => /\/api\/cards\/[^/]+\/events/.test(u));
    assert.equal(cards.length, 0, `activity fanned out to ${cards.length} per-card history reads`);
    const pages = reads.filter(u => /\/api\/projects\/[^/]+\/events/.test(u));
    assert.ok(pages.length >= 1, 'no project activity page was read');
    for (const u of pages) assert.ok(new URL(u).searchParams.has('limit'), `unbounded activity read: ${u}`);
    assert.ok(new URL(pages[0]).searchParams.has('limit'), 'the first read must be bounded');
    // One board poll later (5 s cadence): every later read is a forward cursor page, never a history re-read.
    const seen = pages.length;
    await t.page.waitForTimeout(6000);
    for (const u of pages.slice(seen)) assert.ok(new URL(u).searchParams.has('after'), `idle read re-reads history: ${u}`);
    assert.equal(await t.page.locator('[data-activity-coverage]').count(), 1, 'coverage must be stated once');
  }},
  // 3.03 review fixes: an exclusive before cursor must not skip the adjacent event,
  // a forward poll must not resurrect a finished backfill, and one consecutive new
  // event must appear exactly once. Scripted pages answer the cursor endpoint; the
  // board still polls the real scratch controller every 5 s.
  {name: '3.03: backfill is adjacent, consecutive events appear once, idle polls keep honest coverage', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status === 'ready') ?? t.data.cards.find(c => c.status !== 'draft' && c.status !== 'archived');
    assert.ok(card, 'no non-archived card to anchor the fixture');
    const iso = ms => new Date(ms).toISOString();
    const now = Date.now();
    const all = [1, 2, 3, 4, 5].map(i => ({seq: i, at: iso(now - (6 - i) * 60000), card_id: card.id, kind: 'card.ready', detail: `fixture event ${i}`}));
    const reads = [];
    let forwardCalls = 0;
    const fake = fakeController(t.page, 'views-303-cursor');
    await fake.route('GET /api/projects/{project}/events', r => {
      const u = new URL(r.request().url());
      const after = u.searchParams.get('after'), before = u.searchParams.get('before');
      assert.ok(u.searchParams.has('limit'), `unbounded activity read: ${u.href}`);
      if (after !== null) {
        const c = Number(after);
        if (c === 5 && forwardCalls++ === 0) all.push({seq: 6, at: iso(now), card_id: card.id, kind: 'card.ready', detail: 'consecutive event 6'});
        return json(r, {events: all.filter(e => e.seq > c), total: all.length, has_older: all.some(e => e.seq <= c), has_newer: false});
      }
      if (before !== null) {
        const c = Number(before);
        const w = all.filter(e => e.seq < c).slice(-100);
        return json(r, {events: w, total: all.length, has_older: all.some(e => e.seq < (w.length ? w[0].seq : c)), has_newer: true});
      }
      const w = all.slice(-2); // the newest page of the scripted log
      return json(r, {events: w, total: all.length, has_older: all.length > w.length, has_newer: false});
    });
    t.page.on('request', r => { const u = r.url(); if (/\/api\/(projects\/[^/]+|cards\/[^/]+)\/events/.test(u)) reads.push(u); });
    await t.open({view: 'activity'});
    await t.page.locator('.feed > li').first().waitFor({timeout: 15000});
    const older = t.page.getByRole('button', {name: 'Load older events'});
    await older.waitFor({timeout: 5000});
    await older.click(); // before = smallest held seq: the adjacent event must come back, not be skipped
    await t.page.waitForFunction(() => document.querySelectorAll('.feed > li').length >= 5, null, {timeout: 10000});
    // One consecutive new event arrives through a forward poll, then polls stay idle.
    await t.page.waitForFunction(() => document.querySelectorAll('.feed > li').length >= 6, null, {timeout: 20000});
    await t.page.waitForTimeout(7000); // idle forward polls: has_older=true from the server must not resurrect the button
    assert.equal(await older.count(), 0, 'a finished backfill was resurrected by an idle forward poll');
    for (const li of await t.page.locator('.feed > li details > summary').all()) await li.click();
    const seqs = await t.page.evaluate(() => [...document.querySelectorAll('.feed > li[open], .feed > li')]
      .flatMap(li => [...li.querySelectorAll('.fbody .faint.xs')].map(s => s.textContent)).map(t => (t.match(/seq (\d+)/) ?? [])[1]).filter(Boolean));
    assert.deepEqual(seqs.sort((a, b) => a - b).map(Number), [1, 2, 3, 4, 5, 6], `each event exactly once, oldest card newest event included: ${seqs}`);
    assert.match(await t.page.locator('[data-activity-coverage]').innerText(), /6 of 6 project events loaded/);
    assert.equal(reads.filter(u => /\/api\/cards\/[^/]+\/events/.test(u)).length, 0, 'no per-card fan-out');
    assert.ok(reads.every(u => new URL(u).searchParams.has('limit')), 'every activity read is bounded');
    await t.shot('activity-cursor-desktop.png');
  }},
  // 3.03 review fixes: filtering regroups the held rows without any reread, and a
  // no-match page still states coverage and offers the older-event backfill.
  {name: '3.03: filter changes regroup held rows without rereads; a no-match page keeps coverage and Load older', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status === 'ready') ?? t.data.cards.find(c => c.status !== 'draft' && c.status !== 'archived');
    assert.ok(card, 'no non-archived card to anchor the fixture');
    const iso = ms => new Date(ms).toISOString();
    const now = Date.now();
    const all = [4, 5].map(i => ({seq: i, at: iso(now - (6 - i) * 60000), card_id: card.id, kind: 'card.ready', detail: `fixture event ${i}`}));
    const reads = [];
    const fake = fakeController(t.page, 'views-303-filter');
    await fake.route('GET /api/projects/{project}/events', r => {
      const u = new URL(r.request().url());
      assert.ok(u.searchParams.has('limit'), `unbounded activity read: ${u.href}`);
      const after = u.searchParams.get('after');
      if (after !== null) return json(r, {events: all.filter(e => e.seq > Number(after)), total: all.length, has_older: true, has_newer: false});
      return json(r, {events: all.slice(-2), total: all.length, has_older: true, has_newer: false});
    });
    t.page.on('request', r => { const u = r.url(); if (/\/api\/(projects\/[^/]+|cards\/[^/]+)\/events/.test(u)) reads.push(u); });
    await t.open({view: 'activity'});
    await t.page.locator('.feed > li').first().waitFor({timeout: 15000});
    const readsBefore = reads.length;
    // Activity's FilterBar has no collapse toggle: the status group is directly visible.
    await t.page.getByRole('group', {name: 'Status filter'}).getByRole('button', {name: /^archived/i}).click();
    await t.page.waitForTimeout(300);
    assert.equal(await t.page.locator('.feed > li').count(), 0, 'a filtered-out event must not stay on screen');
    assert.ok(await t.page.locator('[data-activity-coverage]').isVisible(), 'a no-match page must still state coverage');
    assert.ok(await t.page.getByRole('button', {name: 'Load older events'}).isVisible(), 'a no-match page must still offer the older-event backfill');
    await t.page.getByRole('button', {name: /Clear \d+ filter/}).click();
    await t.page.locator('.feed > li').first().waitFor({timeout: 5000});
    assert.equal(await t.page.locator('.feed > li').count(), 2, 'clearing the filter restores the held rows');
    const during = reads.slice(readsBefore);
    assert.ok(during.every(u => /\/api\/projects\/[^/]+\/events\?after=/.test(u)), `filtering reread history: ${during.join(', ')}`);
    assert.equal(reads.filter(u => /\/api\/cards\/[^/]+\/events/.test(u)).length, 0, 'no per-card fan-out');
  }},
  {name: 'job strip lists the running cards and opens the inspector', needs: ['running'], fn: async t => {
    await t.open(); const chips = await t.page.locator('.jobs .chip').count(); assert.ok(chips >= t.data.running, `${chips} chips for ${t.data.running} running cards`);
    await t.page.locator('.jobs .chip').first().click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: 'project location: switcher shows "no directory" or the enrolled directory, never an invented one', needs: ['project'], fn: async t => {
    await t.open(); await t.page.locator('.proj-now').click(); const p = t.data.projects.find(p => p.id === t.data.projectId); const txt = await t.page.getByRole('dialog', {name: 'Switch project'}).locator(`.proj-item[data-project="${p.id}"]`).innerText();
    if (p.directory) assert.ok(txt.includes(p.directory.split('/').at(-1))); else assert.match(txt, /no directory/i);
  }}
]);
