// M7.36: the Projects page and Sessions grouped by project. GET /api/projects/summary, GET /api/stats and GET /api/sessions are MOCKED with
// page.route, so the read-only pass sends nothing to the controller. The archived mark and the grouped/flat choice live in localStorage.
// The "live read-only" test reads the real summary only.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm736');
const {json, projectStats} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const at = '2026-12-01T10:00:00Z';
const ROW = (id, name, extra = {}) => ({id, name, directory: `/srv/${name.toLowerCase()}`, git_url: null, repo: {branch: 'main', dirty: false, changed_files: 0},
  cards: {by_status: {ready: 1}}, running: 0, stalled: 0, sessions_active: 0, interactions_pending: 0, last_activity_at: at,
  sandbox: {mode: 'required', network: 'none', offline: false, local_only: false}, errors: {}, ...extra});
// The first row is the real open project, so opening it loads a real board.
const SUMMARY = P => [
  ROW(P, 'Real board', {repo: {branch: 'feature/a-very-long-branch-name-that-must-wrap-on-a-phone/and-more', dirty: true, changed_files: 4},
    cards: {by_status: {ready: 2, running: 1, review: 1, done: 5}}, running: 1, stalled: 1, sessions_active: 2, interactions_pending: 3, last_activity_at: '2026-12-01T09:00:00Z'}),
  ROW('prj-m736-b', 'Beta', {last_activity_at: '2026-12-02T08:00:00Z', sandbox: {mode: 'best_effort', network: 'host', offline: false, local_only: false}}),
  ROW('prj-m736-c', 'Archive me', {repo: null, directory: '/srv/gone', errors: {repo: 'not a git repository', sessions: 'database is locked'}, cards: {by_status: null}, running: null,
    stalled: null, sessions_active: null, interactions_pending: null, last_activity_at: null, sandbox: null})
];
// Row 0 gets the controller's nested totals.cost.total; row 1 keeps the scalar of older controllers, so both shapes stay covered.
const COST = {[0]: {cost: 1.5, requests: 10, unpriced_requests: 2}, [1]: {cost: 9.25, requests: 4, unpriced_requests: 0, legacy: true}};

async function fakeProjects(t, {summary, stats, status = 200} = {}) {
  const P = t.data.projectId, st = {stats: [], summaryGets: 0};
  const rows = summary ?? SUMMARY(P);
  await fake(t.page).route(['GET /api/projects/summary'], r => { st.summaryGets++; return status === 200 ? json(r, rows) : json(r, {error: status === 404 ? 'not found' : 'database is locked'}, status); });
  await fake(t.page).route(['GET /api/stats'], r => {
    const u = new URL(r.request().url()); st.stats.push(u.search);
    const id = u.searchParams.get('project'), i = rows.findIndex(x => x.id === id);
    if (stats) return stats(r, id, i);
    if (i === 2) return json(r, {error: 'stats store unavailable'}, 500);
    return json(r, projectStats(COST[i] ?? {cost: null}));
  }, {url: /\/api\/stats\?/});
  return st;
}
const row = (t, id) => t.page.locator(`[data-project-row="${id}"]`);
const ids = t => t.page.locator('[data-project-row]').evaluateAll(es => es.map(e => e.dataset.projectRow));
async function openView(t) { await t.open({view: 'projects'}); await t.page.locator('[data-projects]').waitFor(); await t.page.locator('[data-project-row]').first().waitFor(); }

const at2 = m => `2026-12-01T10:${String(m).padStart(2, '0')}:00Z`;
const SS = (id, goal, status, project, m = 0, parent_id = null) => ({id, agent: 'coder', project, profile_id: 'general', goal, status, created_at: at2(m), updated_at: at2(m), parent_id});
function fakeSessions(t) {
  const P = t.data.projectId;
  const list = [
    SS('ses-m736-a1', 'Old finished job', 'completed', 'prj-m736-b', 30),
    SS('ses-m736-a2', 'Unknown outcome job', 'unknown', 'prj-m736-b', 20),
    SS('ses-m736-p1', 'Parent chat', 'running', P, 5),
    SS('ses-m736-c1', 'Child reader', 'completed', P, 6, 'ses-m736-p1'),
    SS('ses-m736-c2', 'Grandchild check', 'completed', P, 7, 'ses-m736-c1'),
    SS('ses-m736-p2', 'Another chat', 'completed', P, 1)
  ];
  fake(t.page).route(['GET /api/sessions'], r => json(r, list));
  fake(t.page).route(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], r => json(r, []), {url: /\/api\/sessions\/[^/]+\/(transcript|injections)$/});
  fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, [{id: P, name: 'Real board', created_at: at}, {id: 'prj-m736-b', name: 'Beta', created_at: at}]) : r.fallback());
  return list;
}
async function openSessionsAll(t) {
  await t.open({view: 'sessions'}); await t.page.locator('#sl-h').waitFor();
  await t.page.getByRole('combobox', {name: 'Scope'}).selectOption('all'); await t.page.waitForTimeout(300);
}

module.exports = suite('m736', [
  {name: 'Panel polish: project rows, actions and touch targets', viewports: ['desktop', 'laptop', 'mobile'], needs: ['project'], fn: async t => {
    const P = t.data.projectId;
    await fakeProjects(t, {summary: SUMMARY(P).slice(0, 2)});
    await openView(t);
    await t.page.locator('[data-project-row]').first().locator('[data-pj-cost]:not([data-state=loading])').waitFor();
    await t.shot(`projects-${t.vpName}.png`);
    await noOverflow(t);
    const target = row(t, P).locator('.pj-chip').first();
    const minimum = t.vp.width <= 760 ? 40 : 28;
    assert.ok((await target.boundingBox()).height >= minimum, 'status filters need a full action target');
    assert.equal(await row(t, P).evaluate(e => getComputedStyle(e).borderRightWidth), '0px');
    assert.ok(await row(t, P).evaluate(e => parseFloat(getComputedStyle(e).borderLeftWidth) > 0), 'current project has a leading marker');
    await row(t, P).getByRole('button', {name: 'Open board', exact: true}).focus();
    await t.page.keyboard.press('Tab');
    assert.ok(await row(t, P).getByRole('button', {name: 'Repository map'}).evaluate(e => e.matches(':focus-visible')));
    await row(t, P).locator('[data-pj-cost]:not([data-state=loading])').waitFor();
    await t.shot(`actions-${t.vpName}.png`);
  }},
  {name: 'Panel polish: a failed initial session read replaces the placeholder with an error', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await t.open();
    await fake(t.page).route(['GET /api/sessions'], r => json(r, {error: 'Session store unavailable'}, 500));
    await t.go('sessions');
    const list = t.page.locator('[aria-labelledby="sl-h"]');
    assert.match(await list.getByRole('alert').innerText(), /Session store unavailable/);
    assert.equal(await list.locator('[data-skeleton]').count(), 0);
    assert.doesNotMatch(await list.innerText(), /Loading sessions|No sessions/);
  }},
  {name: 'Panel polish: initial session skeleton never replaces content on a poll', viewports: ['desktop', 'laptop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open();
    if (t.vpName === 'laptop') {
      await t.page.getByRole('group', {name: 'Theme', exact: true}).getByRole('button', {name: 'Light'}).click();
      await t.page.emulateMedia({reducedMotion: 'reduce'});
    }
    let release, polls = 0;
    const pending = new Promise(resolve => { release = resolve; });
    await fake(t.page).route(['GET /api/sessions'], async r => {
      polls++;
      if (polls === 1) await pending;
      return json(r, [SS('ses-first', `Session read ${polls}`, 'completed', t.data.projectId)]);
    });
    await t.openRail();
    await t.page.locator('#view-sessions').click();
    const list = t.page.locator('[aria-labelledby="sl-h"]');
    await list.getByText('Loading sessions...').waitFor();
    if (t.vp.width <= 760) await t.page.locator('.rail').waitFor({state: 'hidden'});
    const skeleton = list.locator('[data-skeleton][role=status]');
    if (t.vpName === 'laptop') assert.equal(await skeleton.evaluate(e => e.getAnimations({subtree: true}).length), 0);
    await skeleton.evaluate(e => Promise.all(e.getAnimations({subtree: true}).map(a => a.finished)));
    await t.shot(`loading-${t.vpName}.png`);
    release();
    await list.getByText('Session read 1').waitFor({timeout: 3000});
    await t.shot(`sessions-${t.vpName}.png`);
    assert.equal(await skeleton.count(), 0);
    await list.evaluate(e => {
      e.dataset.flashes = '0';
      new MutationObserver(records => {
        for (const r of records) for (const n of r.addedNodes)
          if (n.matches?.('[data-skeleton]') || n.querySelector?.('[data-skeleton]')) e.dataset.flashes = '1';
      }).observe(e, {childList: true, subtree: true});
    });
    await list.getByText('Session read 2').waitFor({timeout: 5500});
    assert.equal(await list.getAttribute('data-flashes'), '0');
    await noOverflow(t);
  }},
  {name: 'm736 trusted local: configured mode does not promise isolation', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const P = t.data.projectId;
    await fakeProjects(t, {summary: [ROW(P, 'Local checkout', {sandbox: {mode: 'off', network: 'none', offline: false, local_only: false}})]});
    await openView(t);
    const fact = row(t, P).locator('[data-pj-sandbox]');
    await fact.scrollIntoViewIfNeeded();
    await t.shot(`m736-trusted-local-${t.vpName}.png`);
    const text = await fact.innerText();
    assert.match(text, /Trusted local · network setting: none/);
    assert.match(text, /If the controller allows an unconfined run, it has no filesystem isolation/);
    await noOverflow(t);
  }},
  {name: 'm736 list: one row per project with folder, branch and dirty, status chips, running and stalled, sessions, interactions, activity, lazy 7-day cost and sandbox; unknown stays unknown', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const st = await fakeProjects(t); const P = t.data.projectId;
    await openView(t);
    assert.equal(await t.page.locator('#pj-h .count').innerText(), '3');
    // The filters: labels above, and the search field and both segmented controls share one bottom line where they sit in one row.
    const box = await t.page.evaluate(() => ['#pj-q', '[data-pj-sort]', '[data-pj-show]', '#pj-sort-l', '#pj-show-l'].map(s => { const r = document.querySelector(s).getBoundingClientRect(); return {t: Math.round(r.top), b: Math.round(r.bottom), h: Math.round(r.height)}; }));
    const [qb, sortb, showb, sortl, showl] = box;
    if (t.vp.width > 760) { assert.equal(sortb.b, showb.b, 'Sort and Show share a bottom line'); assert.equal(sortl.t, showl.t, 'Sort and Show labels share a top line'); }
    else assert.ok(qb.b <= sortl.t && sortb.b <= showl.t, 'at 360px the fields stack in order');
    assert.equal(qb.h, sortb.h, 'the search field and the segmented controls have the same height');
    if (t.vp.width > 1180) assert.equal(qb.b, sortb.b, 'search and Sort share a bottom line');
    if (process.env.SHOT_DIR) await t.page.locator('.pj-filters').screenshot({path: require('path').join(process.env.SHOT_DIR, `m736-filters-${t.vpName}.png`)});
    assert.deepEqual(await ids(t), ['prj-m736-b', P, 'prj-m736-c'], 'activity order, unknown last');
    const a = row(t, P);
    assert.match(await a.locator('[data-pj-branch]').innerText(), /^feature\/a-very-long/);
    assert.match(await a.locator('[data-pj-dirty]').innerText(), /dirty · 4/);
    assert.deepEqual(await a.locator('.pj-chip').evaluateAll(es => es.map(e => e.dataset.status + ':' + e.textContent.trim().split(/\s+/).pop())), ['ready:2', 'running:1', 'review:1', 'done:5']);
    assert.deepEqual([await a.locator('[data-pj-running]').innerText(), await a.locator('[data-pj-stalled]').innerText(), await a.locator('[data-pj-sessions]').innerText(), await a.locator('[data-pj-interactions]').innerText()], ['1', '1', '2', '3']);
    assert.equal(await row(t, 'prj-m736-b').locator('[data-pj-clean]').count(), 1);
    assert.match(await row(t, 'prj-m736-b').locator('[data-pj-sandbox]').innerText(), /Best effort · network setting: host\s+If the sandbox is unavailable, the controller may allow an unconfined run/);
    assert.match(await a.locator('[data-pj-sandbox]').innerText(), /Required · network setting: none\s+No unconfined fallback/);
    // Unknown is never 0.
    const c = row(t, 'prj-m736-c');
    for (const k of ['running', 'stalled', 'sessions', 'interactions']) assert.equal(await c.locator(`[data-pj-${k}]`).innerText(), 'unknown', k);
    assert.match(await c.locator('[data-pj-counts]').innerText(), /Cards: unknown/);
    assert.equal(await c.locator('[data-pj-repo-unknown]').getAttribute('title'), 'not a git repository');
    assert.match(await c.locator('[data-pj-part-errors]').innerText(), /sessions \(database is locked\)/);
    assert.equal(await c.locator('[data-pj-sandbox]').innerText(), 'unknown');
    // Costs: one stats request per project once its row is on screen (lazy), with a 7-day window; partial and failed costs are honest.
    if (t.vp.width <= 760) { assert.ok(st.stats.length < 3, 'rows below the fold must not load their cost yet: ' + st.stats.length); for (const id of await ids(t)) await row(t, id).scrollIntoViewIfNeeded(); }
    await t.page.waitForFunction(() => [...document.querySelectorAll('[data-pj-cost]')].every(e => e.dataset.state !== 'loading'), null, {timeout: 8000});
    assert.equal(st.stats.length, 3, st.stats.join(' '));
    for (const q of st.stats) assert.match(q, /^\?project=[^&]+&from=\d{4}-\d{2}-\d{2}$/);
    assert.match(await a.locator('[data-pj-cost]').innerText(), /^\$1\.50 \+ 2 unpriced · 10 requests$/);
    assert.match(await row(t, 'prj-m736-b').locator('[data-pj-cost]').innerText(), /^\$9\.25/);
    assert.equal(await c.locator('[data-pj-cost]').innerText(), 'unavailable');
    assert.equal(st.summaryGets >= 1, true);
    await noOverflow(t); await t.shot(`m736-list-${t.vpName}.png`);
  }},
  {name: 'm736 search, sort (activity, name, cost) and the browser-only archived filter', viewports: ['desktop'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await fakeProjects(t); const P = t.data.projectId;
    await openView(t);
    await t.page.waitForFunction(() => [...document.querySelectorAll('[data-pj-cost]')].every(e => e.dataset.state !== 'loading'), null, {timeout: 8000});
    const sort = t.page.locator('[data-pj-sort]');
    await sort.getByRole('button', {name: 'Name'}).click(); assert.deepEqual(await ids(t), ['prj-m736-c', 'prj-m736-b', P]);
    await sort.getByRole('button', {name: '7-day cost'}).click(); assert.deepEqual(await ids(t), ['prj-m736-b', P, 'prj-m736-c'], 'cost: highest first, unknown last');
    await t.page.locator('#pj-q').fill('long-branch'); assert.deepEqual(await ids(t), [P]); assert.equal(await t.page.locator('#pj-h .count').innerText(), '1 of 3');
    await t.page.locator('#pj-q').fill('nothing-matches'); await t.page.locator('[data-pj-nomatch]').waitFor();
    await t.page.locator('[data-pj-nomatch]').getByRole('button', {name: 'Clear the search'}).click(); assert.equal((await ids(t)).length, 3);
    await row(t, 'prj-m736-c').getByRole('button', {name: 'Archive project Archive me in this browser'}).click();
    assert.equal((await ids(t)).includes('prj-m736-c'), false);
    const show = t.page.locator('[data-pj-show]');
    assert.match(await show.getByRole('button', {name: /Archived/}).innerText(), /1/);
    await show.getByRole('button', {name: /Archived/}).click(); assert.deepEqual(await ids(t), ['prj-m736-c']);
    assert.match(await t.page.evaluate(() => localStorage.getItem('entropy.operator.v2')), /"archivedProjects":\["prj-m736-c"\]/);
    await row(t, 'prj-m736-c').getByRole('button', {name: /^Restore project/}).click(); await t.page.locator('[data-pj-nomatch]').waitFor();
    await show.getByRole('button', {name: 'All'}).click(); assert.equal((await ids(t)).length, 3);
    await t.shot(`m736-sorted-${t.vpName}.png`);
  }},
  {name: 't_38e39d45 Refresh reads the 7-day cost of every row on screen again and keeps the last value until it arrives', viewports: ['desktop'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId; let round = 0;
    const beta = Promise.withResolvers();
    const st = await fakeProjects(t, {stats: async (r, id, i) => {
      if (i === 2) return json(r, {error: 'stats store unavailable'}, 500);
      if (round && i === 1) await beta.promise;
      return json(r, projectStats(round ? {cost: 12.34, requests: 7, unpriced_requests: 0} : COST[i]));
    }});
    await openView(t);
    const settled = () => t.page.waitForFunction(() => [...document.querySelectorAll('[data-pj-cost]')].every(e => e.dataset.state !== 'loading'), null, {timeout: 8000});
    await settled();
    assert.match(await row(t, P).locator('[data-pj-cost]').innerText(), /^\$1\.50 \+ 2 unpriced/);
    const before = st.stats.length; round = 1;
    await t.page.locator('section[aria-labelledby="pj-h"]').getByRole('button', {name: 'Refresh', exact: true}).click();
    const betaChip = row(t, 'prj-m736-b').locator('[data-pj-cost]');
    try {
      await row(t, P).locator('[data-pj-cost]').filter({hasText: '$12.34 · 7 requests'}).waitFor();
      assert.match(await betaChip.innerText(), /^\$9\.25/, 'the last value stays until the new answer');
    } finally { beta.resolve(); }
    await betaChip.filter({hasText: '$12.34 · 7 requests'}).waitFor();
    assert.equal(st.stats.length - before, 3, 'every row on screen is read again: ' + st.stats.slice(before).join(' '));
    assert.match(await row(t, 'prj-m736-b').locator('[data-pj-cost]').innerText(), /^\$12\.34/);
    assert.equal(await row(t, 'prj-m736-c').locator('[data-pj-cost]').innerText(), 'unavailable');
    await t.page.locator('[data-pj-sort]').getByRole('button', {name: '7-day cost'}).click();
    assert.deepEqual((await ids(t)).at(-1), 'prj-m736-c', 'unavailable sorts last after Refresh');
  }},
  {name: 'm736 a row and a status chip open the project on the board; the chip filters by its status', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await fakeProjects(t); const P = t.data.projectId;
    await openView(t);
    await row(t, P).locator('.pj-chip[data-status=ready]').click();
    await t.page.waitForFunction(() => new URLSearchParams(location.search).get('view') === 'board');
    assert.equal(new URL(t.page.url()).searchParams.get('project'), P);
    const prefs = JSON.parse(await t.page.evaluate(() => localStorage.getItem('entropy.operator.v2')));
    assert.deepEqual(prefs.filters.status, ['ready']);
    await t.go('projects'); await row(t, P).waitFor();
    // A click on the row body (not a control) opens the board too.
    await row(t, P).locator('[data-pj-facts], .pj-facts').first().click();
    await t.page.waitForFunction(() => new URLSearchParams(location.search).get('view') === 'board');
    await t.shot(`m736-board-${t.vpName}.png`);
  }},
  {name: 'm736 keyboard: the rail "All projects" link, Tab to a project name and Enter opens the board; the palette has Go to Projects', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await fakeProjects(t); const P = t.data.projectId;
    await t.open(); await t.openRail();
    const all = t.page.locator('#rail-all-projects'); await all.focus(); await t.page.keyboard.press('Enter');
    await t.page.locator('[data-project-row]').first().waitFor();
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'projects');
    const name = row(t, P).locator('[data-open-project]'); await name.focus();
    assert.equal(await t.page.evaluate(() => document.activeElement.dataset.openProject !== undefined), true);
    // Tab moves on inside the row (chips are buttons).
    await t.page.keyboard.press('Tab'); assert.equal(await t.page.evaluate(() => document.activeElement.classList.contains('pj-chip') || document.activeElement.closest('[data-project-row]') !== null), true);
    await name.focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => new URLSearchParams(location.search).get('view') === 'board');
    await t.page.keyboard.press('Control+k'); await t.page.getByRole('combobox', {name: 'Command'}).fill('Go to Projects');
    await t.page.keyboard.press('Enter'); await t.page.locator('[data-projects]').waitFor();
    await noOverflow(t);
  }},
  {name: 'm736 states: summary 404 falls back to names with unknown counts; an error shows Retry; no project shows the open create form', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await fakeProjects(t, {status: 404});
    await t.open({view: 'projects'}); await t.page.locator('[data-pj-absent]').waitFor();
    assert.equal(await t.page.locator('[data-pj-absent]').getAttribute('role'), 'status');
    await t.page.locator('[data-project-row]').first().waitFor();
    assert.equal(await t.page.locator('[data-project-row] [data-pj-running]').first().innerText(), 'unknown');
    await t.page.unrouteAll({behavior: 'ignoreErrors'});
    let fail = true;
    await fake(t.page).route(['GET /api/projects/summary'], r => (fail ? json(r, {error: 'database is locked'}, 500) : json(r, [])));
    await fake(t.page).route(['GET /api/stats'], r => json(r, projectStats()), {url: /\/api\/stats\?/});
    await t.page.reload(); await t.page.locator('[data-pj-error]').waitFor();
    assert.match(await t.page.locator('[data-pj-error]').innerText(), /database is locked/);
    fail = false; await t.page.locator('[data-pj-error]').getByRole('button', {name: 'Retry'}).click();
    await t.page.locator('[data-pj-empty]').waitFor();
    assert.equal(await t.page.locator('[data-pj-create] details').getAttribute('open') !== null, true, 'the create form opens when there is no project');
    await t.page.locator('[data-pj-create]').getByRole('button', {name: 'Enroll existing checkout'}).waitFor();
    await noOverflow(t); await t.shot(`m736-empty-${t.vpName}.png`);
  }},
  {name: 'm736 sessions grouped by project: running groups first, counts, nested subagent children with a badge, collapse by keyboard, project filter', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    fakeSessions(t); const P = t.data.projectId;
    await t.page.addInitScript(() => { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); delete v.sessionsGrouped; localStorage.setItem(k, JSON.stringify(v)); });
    await openSessionsAll(t);
    const groups = t.page.locator('[data-sess-group]');
    await groups.first().waitFor();
    assert.deepEqual(await groups.evaluateAll(es => es.map(e => e.dataset.sessGroup)), [P, 'prj-m736-b'], 'the group with a running session first');
    assert.match(await groups.nth(0).locator('[data-sg-counts]').innerText(), /1 running[\s\S]*4 total/);
    assert.match(await groups.nth(1).locator('[data-sg-counts]').innerText(), /1 unknown[\s\S]*2 total/);
    assert.equal(await groups.nth(1).locator('[data-sg-counts]').innerText().then(s => /running/.test(s)), false);
    const rowsOf = g => g.locator('[data-session-row]').evaluateAll(es => es.map(e => `${e.dataset.sessionRow}@${e.dataset.depth}`));
    const order = await rowsOf(groups.nth(0));
    assert.deepEqual(order, ['ses-m736-p1@0', 'ses-m736-c1@1', 'ses-m736-c2@2', 'ses-m736-p2@0']);
    assert.equal(await groups.nth(0).locator('[data-session-row="ses-m736-c1"] [data-subagent-badge]').innerText(), 'subagent');
    assert.equal(await groups.nth(0).locator('[data-session-row="ses-m736-p1"] [data-subagent-badge]').count(), 0);
    const pad = id => t.page.locator(`[data-session-row="${id}"] .rowbtn`).evaluate(e => parseFloat(getComputedStyle(e).paddingLeft));
    assert.ok(await pad('ses-m736-c2') > await pad('ses-m736-c1') && await pad('ses-m736-c1') > await pad('ses-m736-p1'), 'children are indented');
    // Collapse by keyboard.
    const head = groups.nth(1).locator('.sg-head'); await head.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await head.getAttribute('aria-expanded'), 'false'); assert.equal(await groups.nth(1).locator('[data-session-row]').count(), 0);
    await t.page.keyboard.press('Space'); assert.equal(await groups.nth(1).locator('[data-session-row]').count(), 2);
    // Selecting a nested child still opens its detail (actions keep working).
    await t.page.locator('[data-session-row="ses-m736-c1"] .rowbtn').click(); await t.page.locator('#sd-h', {hasText: 'Child reader'}).waitFor();
    await t.page.locator('[data-child-session]').waitFor();
    // Project filter (a searchable select).
    await H.pick(t, 'Project filter', /Beta/);
    assert.deepEqual(await groups.evaluateAll(es => es.map(e => e.dataset.sessGroup)), ['prj-m736-b']);
    await t.page.getByRole('button', {name: 'Clear Project filter'}).click(); await t.page.waitForTimeout(150);
    assert.equal(await groups.count(), 2);
    await noOverflow(t); await t.shot(`m736-sessions-grouped-${t.vpName}.png`);
  }},
  {name: 'm736 sessions flat toggle: nesting stays, and the choice survives a reload', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    fakeSessions(t);
    await openSessionsAll(t);
    const layout = t.page.locator('[data-sess-layout]');
    await layout.getByRole('button', {name: 'Flat'}).click();
    assert.equal(await t.page.locator('[data-sess-group]').count(), 0);
    const flat = t.page.getByRole('list', {name: 'Sessions', exact: true});
    const order = await flat.locator('[data-session-row]').evaluateAll(es => es.map(e => `${e.dataset.sessionRow}@${e.dataset.depth}`));
    assert.deepEqual(order.slice(0, 2), ['ses-m736-a1@0', 'ses-m736-a2@0'], 'flat keeps the newest-first order');
    assert.ok(order.indexOf('ses-m736-c1@1') === order.indexOf('ses-m736-p1@0') + 1, order.join(' '));
    assert.match(await t.page.evaluate(() => localStorage.getItem('entropy.operator.v2')), /"sessionsGrouped":false/);
    await t.page.reload(); await t.page.locator('#sl-h').waitFor();
    await t.page.getByRole('combobox', {name: 'Scope'}).selectOption('all'); await t.page.waitForTimeout(300);
    assert.equal(await t.page.locator('[data-sess-layout] button[aria-pressed=true]').innerText(), 'Flat');
    assert.equal(await t.page.locator('[data-sess-group]').count(), 0);
    await t.page.locator('[data-sess-layout]').getByRole('button', {name: 'By project'}).click();
    assert.equal(await t.page.locator('[data-sess-group]').count(), 2);
    await noOverflow(t); await t.shot(`m736-sessions-flat-${t.vpName}.png`);
  }},
  {name: 'm736 live read-only: the Projects page shows one row per project of the real summary', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const r = await t.page.request.get(new URL('api/projects/summary', t.BASE).toString());
    if (r.status() === 404) throw new Skip('controller has no GET /api/projects/summary');
    const real = await r.json();
    await t.open({view: 'projects'}); await t.page.locator('[data-projects]').waitFor();
    if (!real.length) { await t.page.locator('[data-pj-empty]').waitFor(); return; }
    await t.page.locator('[data-project-row]').first().waitFor();
    await t.page.locator('[data-pj-show]').getByRole('button', {name: 'All'}).click();
    assert.equal(await t.page.locator('[data-project-row]').count(), real.length);
    const one = real.find(p => p.id === t.data.projectId) ?? real[0];
    if (process.env.ENTROPY_COST_FIXTURE === '1') {
      const stats = await t.page.request.get(new URL(`api/stats?project=${encodeURIComponent(one.id)}`, t.BASE).href);
      const {totals} = await stats.json();
      assert.deepEqual([totals.requests, totals.unpriced_requests, totals.cost.total], [7, 0, 12.34]);
      const chip = row(t, one.id).locator('[data-pj-cost]');
      await chip.scrollIntoViewIfNeeded();
      await chip.filter({hasText: '$12.34 · 7 requests'}).waitFor();
    }
    const n = v => (v === null || v === undefined ? 'unknown' : String(v));
    assert.equal(await row(t, one.id).locator('[data-pj-running]').innerText(), n(one.running));
    assert.equal(await row(t, one.id).locator('[data-pj-sessions]').innerText(), n(one.sessions_active));
    await noOverflow(t); await t.shot(`m736-live-${t.vpName}.png`);
  }}
]);
