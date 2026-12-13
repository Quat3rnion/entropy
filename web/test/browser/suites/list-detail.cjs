// 2.02: list and detail views on a narrow screen. Selecting the 30th row of a long list at 360x800 moves focus to the detail heading
// and shows it; Back (or Close) returns focus and the scroll position to row 30. At desktop width the split view stays and focus
// stays on the row. Sessions, Files, Git, Forge issues, Conversations and event-log memory. The controller is MOCKED where the page
// needs a long list, so the read-only pass writes nothing.
const {suite, assert, blockWrites, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'list-detail');
const {json} = require('./_shared.cjs');

const N = 40, PICK = 29; // 0-based: the 30th row
const at = m => new Date(Date.UTC(2026, 11, 1, 12, 0, 0) - m * 60e3).toISOString();
const pad = n => String(n).padStart(2, '0');
const BACK = '[data-detail-back]';

// Position, focus and visibility of the first match. `hit` is true when the element is the topmost one at its centre (not under the
// sticky header or footer).
const probe = (page, sel) => page.evaluate(s => {
  const e = document.querySelector(s); if (!e) return null;
  const r = e.getBoundingClientRect(), x = Math.min(innerWidth - 2, r.left + Math.min(r.width / 2, 60)), y = r.top + Math.min(r.height / 2, 12);
  const top = y >= 0 && y < innerHeight ? document.elementFromPoint(x, y) : null;
  return {focused: document.activeElement === e, top: r.top, bottom: r.bottom, vh: innerHeight, hit: !!top && (top === e || e.contains(top)), y: scrollY};
}, sel);
const focusOn = (page, sel) => page.waitForFunction(s => document.activeElement === document.querySelector(s), sel, {timeout: 5000});

async function assertRevealed(t, heading, label) {
  await focusOn(t.page, heading).catch(async () => { throw new Error(`${label}: focus is not on the detail heading ${heading}; active: ${await t.page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))}`); });
  await t.page.waitForTimeout(150);
  const s = await probe(t.page, heading);
  assert.ok(s.hit && s.top >= 0 && s.bottom <= s.vh, `${label}: the detail heading is not visible: ${JSON.stringify(s)}`);
}
async function assertReturned(t, row, before, label) {
  await focusOn(t.page, row).catch(async () => { throw new Error(`${label}: Back did not return focus to row 30; active: ${await t.page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))}`); });
  await t.page.waitForTimeout(150);
  const s = await probe(t.page, row);
  assert.ok(s.hit, `${label}: row 30 is not visible after Back: ${JSON.stringify(s)}`);
  assert.ok(Math.abs(s.y - before.y) <= 2, `${label}: page position ${s.y} is not the position before the reveal (${before.y})`);
}

// The mobile journey: row 30 by keyboard or pointer, detail heading focused and visible, the page moved on, then Back with the keyboard.
async function journey(t, {row, heading, label, key = false, back = BACK}) {
  const el = t.page.locator(row); await el.waitFor(); await el.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(150);
  const before = await probe(t.page, row);
  if (key) { await el.focus(); await t.page.keyboard.press('Enter'); } else await el.click();
  await assertRevealed(t, heading, label);
  await t.shot(`ld-${label}-detail-${t.vpName}.png`);
  await t.page.evaluate(() => scrollBy(0, 300)); // read the detail
  const b = t.page.locator(back).first(); await b.waitFor(); await b.focus(); await t.page.keyboard.press('Enter');
  await assertReturned(t, row, before, label);
  await t.shot(`ld-${label}-back-${t.vpName}.png`);
}
// The desktop split view: the detail is beside the list, focus stays on the row and no Back control appears.
async function split(t, {row, heading, list, detail, label}) {
  const el = t.page.locator(row); await el.waitFor(); await el.scrollIntoViewIfNeeded(); await el.click();
  await t.page.locator(heading).waitFor(); await t.page.waitForTimeout(250);
  assert.ok(await t.page.evaluate(s => document.activeElement === document.querySelector(s), row), `${label}: focus left the row in the split view`);
  assert.equal(await t.page.locator(BACK).count(), 0, `${label}: a Back control appears in the split view`);
  const [a, b] = await Promise.all([t.page.locator(list).first().boundingBox(), t.page.locator(detail).first().boundingBox()]);
  assert.ok(b.x >= a.x + a.width - 1, `${label}: the detail is not beside the list: ${JSON.stringify([a, b])}`);
  await t.shot(`ld-${label}-split-${t.vpName}.png`);
}

// ---------- fixtures ----------
const withDir = t => fake(t.page).route(['GET /api/projects'], async r => { const list = await (await r.fetch()).json(); return json(r, list.map(p => ({...p, directory: p.directory || '/srv/mock-checkout'}))); });

const sessions = P => Array.from({length: N}, (_, i) => ({id: `ses-ld-${pad(i + 1)}`, agent: 'coder', project: P, profile_id: 'general', goal: `Long list session ${i + 1}`, status: 'completed', created_at: at(i), updated_at: at(i)}));
async function fakeSessions(page, P) {
  const list = sessions(P);
  await fake(page).route(['GET /api/sessions'], r => json(r, list));
  await fake(page).route(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], r => json(r, []), {url: /\/api\/sessions\/[^/]+\/(transcript|injections)$/});
  return list;
}
const sessionRow = id => `[data-session-row="${id}"] > .rowbtn`;

const files = Array.from({length: N}, (_, i) => ({name: `file-${pad(i + 1)}.txt`, path: `file-${pad(i + 1)}.txt`, kind: 'file', size: 12}));
async function fakeFiles(t) {
  await withDir(t);
  await fake(t.page).route(['GET /api/fs/project'], r => json(r, files));
  await fake(t.page).route(['GET /api/fs/read'], r => json(r, {path: new URL(r.request().url()).searchParams.get('path'), text: 'line one\nline two\n', truncated: false}));
}

const sha = i => `c${String(i).padStart(6, '0')}`.padEnd(40, '0');
const commits = Array.from({length: N}, (_, i) => ({sha: sha(N - i), short_sha: sha(N - i).slice(0, 7), parents: i === N - 1 ? [] : [sha(N - i - 1)], subject: `Commit number ${N - i}`, author: 'Ana', email: 'ana@example.invalid', at: at(i), refs: [], files_changed: 1, insertions: 2, deletions: 1}));
async function fakeGit(t) {
  await withDir(t);
  const tl = {commits, graph: commits.map(c => ({sha: c.sha, parents: c.parents, refs: c.refs})), has_more: false, branch: 'main'};
  await fake(t.page).route(['GET /api/git/overview'], r => json(r, {status: {branch: 'main', upstream: null, ahead: 0, behind: 0, dirty_files: 0, head: commits[0].short_sha}, timeline: tl, branches: [], stashes: []}));
  await fake(t.page).route(['GET /api/git/timeline'], r => json(r, tl));
  await fake(t.page).route(['GET /api/git/branches', 'POST /api/git/branches'], r => json(r, []));
  await fake(t.page).route(['GET /api/git/commit'], r => { const s = new URL(r.request().url()).searchParams.get('sha'); return json(r, {summary: {sha: s, files: [{path: 'src/a.rs', insertions: 2, deletions: 1, binary: false}], truncated: false}, patch: 'diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n-a\n+b\n+c\n'}); });
}
const commitRow = c => `[data-git-timeline] [data-commit="${c.short_sha}"] .git-open`;

const ISSUE = iid => ({iid, title: `Issue ${iid}`, description: `Body of issue ${iid}`, state: 'opened', labels: [], author: 'ana', assignees: [], web_url: `https://git.example/grp/app/-/issues/${iid}`, created_at: at(iid), updated_at: at(N - iid), milestone: null});
async function fakeForge(t) {
  const P = t.data.projectId;
  await fake(t.page).json('GET /api/projects/{project}/forge/source', {github: null, connected: null});
  await fake(t.page).json('GET /api/projects/{project}/forge', {project_id: P, gitlab_project: '42', token_var: 'GITLAB_TOKEN', account: 'ana', default_branch: 'main', updated_at: at(0)});
  await fake(t.page).json('GET /api/projects/{project}/forge/links', []);
  await fake(t.page).json('GET /api/forge/whoami', {username: 'ana', name: 'Ana Admin'});
  await fake(t.page).json('GET /api/forge/projects', {items: [{id: 42, name: 'app', path_with_namespace: 'grp/app', name_with_namespace: 'Grp / App', default_branch: 'main'}], next: null});
  await fake(t.page).json('GET /api/forge/branches', {items: [], next: null});
  await fake(t.page).json('GET /api/forge/issues', {items: Array.from({length: N}, (_, i) => ISSUE(N - i)), next: null});
  await fake(t.page).json('GET /api/forge/comments', {items: [], next: null});
}
const issueRow = iid => `[data-forge-items=issue] [data-item="${iid}"] .fr-open`;

const THREAD = i => ({root_id: 100 + i, channel: null, participants: ['reader'], last_at: at(i), count: 1, unread_count: 0, subject: `Thread subject ${i + 1}`});
async function fakeThreads(t) {
  const P = t.data.projectId;
  await fake(t.page).route(['GET /api/messages/hub'], r => json(r, {error: 'not found'}, 404));
  await fake(t.page).route(['GET /api/messages', 'GET /api/messages/threads'], r => {
    const u = new URL(r.request().url());
    if (u.pathname.endsWith('/threads')) return json(r, Array.from({length: N}, (_, i) => THREAD(i)));
    const id = Number(u.searchParams.get('thread'));
    return json(r, id ? [{id, project: P, sender: 'reader', recipients: ['operator'], channel: null, reply_to: null, body: `Body of thread ${id}`, files: [], created_at: at(1), read_by: []}] : []);
  }, {url: /\/api\/messages(\/threads)?(\?.*)?$/});
  await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: [{name: 'reader', model: 'm', tool_allow: [], scope: 'global'}], global: {name: 'orchestrator', model: 'm', tool_allow: []}}), {url: /\/api\/agents\?project=/});
}

async function fakeEventMemory(t) {
  await fake(t.page).json('GET /api/memory/graph', {nodes: [], edges: []});
  await fake(t.page).json('GET /api/memory/stats', {total: 0, active: 0, retracted: 0, superseded: 0, links: 0, by_kind: {}, by_scope: {}});
  await fake(t.page).json('GET /api/projects/{project}/profiles', {profiles: [{id: 'general', name: 'general', description: '', archived: false}], schedules: []});
  await fake(t.page).json('GET /api/projects/{project}/profiles/{profile}/event-memory', {memory_mode: 'event_log', recording: {state: 'on'}, has_history: true});
  await fake(t.page).json('GET /api/projects/{project}/profiles/{profile}/event-memory/facts', []);
  await fake(t.page).json('GET /api/projects/{project}/profiles/{profile}/event-memory/episodes', []);
  await fake(t.page).route(['GET /api/projects/{project}/profiles/{profile}/event-memory/events'], r => {
    const q = new URL(r.request().url()).searchParams, from = Number(q.get('from'));
    if (from) return json(r, {hits: [{seq: from, kind: 'tool_call', at: at(1), body: {tool: 'read', seq: from}}], truncated: false});
    return json(r, {hits: Array.from({length: 30}, (_, i) => ({seq: N - i, kind: 'tool_call', at: at(i), snippet: `Event snippet ${N - i}`})), truncated: false});
  });
}

const base = {needs: ['project'], allowResourceErrors: true, noWaitRows: true};
module.exports = suite('list-detail', [
  {...base, name: 'list detail: Sessions row 30 at 360px focuses the session heading; Tab reaches Back; Back returns focus and position to row 30', viewports: ['mobile'], fn: async t => {
    const list = await fakeSessions(t.page, t.data.projectId);
    await t.open({view: 'sessions'}); await t.page.locator(sessionRow(list[0].id)).waitFor();
    const row = sessionRow(list[PICK].id), el = t.page.locator(row);
    await el.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(150); const before = await probe(t.page, row);
    await el.focus(); await t.page.keyboard.press('Enter');
    await assertRevealed(t, '#sd-h', 'sessions');
    assert.match(await t.page.locator('#sd-h').innerText(), /Long list session 30/);
    await t.shot('ld-sessions-detail-mobile.png');
    await t.page.keyboard.press('Tab');
    assert.ok(await t.page.evaluate(() => document.activeElement?.matches('[data-detail-back]')), 'Tab from the heading does not reach Back');
    await t.page.evaluate(() => scrollBy(0, 400)); await t.page.keyboard.press('Enter');
    await assertReturned(t, row, before, 'sessions');
    await t.shot('ld-sessions-back-mobile.png');
  }},
  {...base, name: 'list detail: Sessions keeps the desktop split view and focus on the row', viewports: ['desktop'], fn: async t => {
    const list = await fakeSessions(t.page, t.data.projectId);
    await t.open({view: 'sessions'});
    await split(t, {row: sessionRow(list[PICK].id), heading: '#sd-h', list: 'section[aria-labelledby=sl-h]', detail: 'section[aria-labelledby=sd-h]', label: 'sessions'});
  }},
  {...base, name: 'list detail: a touch tap on session row 30 reveals the detail and a tap on Back returns to the row', viewports: ['mobile'], fn: async t => {
    const ctx = await t.browser.newContext({viewport: t.vp, hasTouch: true, isMobile: true});
    await blockWrites(ctx, t.writes);
    const page = await ctx.newPage(); page.on('pageerror', e => t.errors.push('pageerror: ' + e.message));
    try {
      const list = await fakeSessions(page, t.data.projectId);
      await page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}&view=sessions`); await page.locator('.topbar').waitFor();
      const row = sessionRow(list[PICK].id), el = page.locator(row); await el.waitFor(); await el.scrollIntoViewIfNeeded(); await page.waitForTimeout(150);
      const before = await probe(page, row);
      await el.tap();
      await focusOn(page, '#sd-h'); await page.waitForTimeout(150);
      const s = await probe(page, '#sd-h'); assert.ok(s.hit, 'tap: the heading is not visible ' + JSON.stringify(s));
      if (process.env.SHOT_DIR) await page.screenshot({path: require('node:path').join(process.env.SHOT_DIR, 'ld-sessions-tap-mobile.png')});
      await page.locator(BACK).tap();
      await focusOn(page, row); await page.waitForTimeout(150);
      const after = await probe(page, row); assert.ok(after.hit && Math.abs(after.y - before.y) <= 2, `tap: row 30 not restored ${JSON.stringify([before, after])}`);
    } finally { await ctx.close(); }
  }},
  {...base, name: 'list detail: Files item 30 by keyboard focuses the preview heading; Back returns to the tree item', viewports: ['mobile'], fn: async t => {
    await fakeFiles(t); await t.open({view: 'files'}); await t.page.getByRole('tree', {name: 'Project files'}).waitFor();
    await journey(t, {row: `[data-path="${files[PICK].path}"]`, heading: '#pv-h', label: 'files', key: true});
    assert.equal(await t.page.locator(`[data-path="${files[PICK].path}"]`).getAttribute('tabindex'), '0', 'the roving tab stop is not on item 30');
  }},
  {...base, name: 'list detail: Files keeps the desktop split view', viewports: ['desktop'], fn: async t => {
    await fakeFiles(t); await t.open({view: 'files'}); await t.page.getByRole('tree', {name: 'Project files'}).waitFor();
    await split(t, {row: `[data-path="${files[PICK].path}"]`, heading: '#pv-h', list: 'section[aria-labelledby=ft-h]', detail: 'section[aria-labelledby=pv-h]', label: 'files'});
  }},
  {...base, name: 'list detail: Git commit 30 focuses the commit heading; Back and Close return to the commit row', viewports: ['mobile'], fn: async t => {
    await fakeGit(t); await t.open({view: 'git'}); await t.page.locator('[data-git-timeline] .git-list > li').first().waitFor();
    const c = commits[PICK];
    await journey(t, {row: commitRow(c), heading: '[data-git-commit] h2', label: 'git'});
    await t.page.locator(commitRow(c)).click(); await assertRevealed(t, '[data-git-commit] h2', 'git close');
    await t.page.getByRole('button', {name: 'Close the commit'}).click();
    await focusOn(t.page, commitRow(c)); assert.equal(await t.page.locator('[data-git-commit]').count(), 0);
  }},
  {...base, name: 'list detail: Git keeps the desktop split view', viewports: ['desktop'], fn: async t => {
    await fakeGit(t); await t.open({view: 'git'});
    await split(t, {row: commitRow(commits[PICK]), heading: '[data-git-commit] h2', list: '.git-grid > section.panel', detail: '[data-git-commit]', label: 'git'});
  }},
  {...base, name: 'list detail: Forge issue 30 focuses the issue heading; Back returns to the issue row', viewports: ['mobile'], fn: async t => {
    await fakeForge(t); await t.open({view: 'gitlab'}); await t.page.locator('[data-forge-items=issue] [data-item]').first().waitFor();
    await journey(t, {row: issueRow(N - PICK), heading: '[data-forge-detail] h2', label: 'forge'});
  }},
  {...base, name: 'list detail: Forge keeps the desktop split view', viewports: ['desktop'], fn: async t => {
    await fakeForge(t); await t.open({view: 'gitlab'});
    await split(t, {row: issueRow(N - PICK), heading: '[data-forge-detail] h2', list: '.forge-grid > section.panel', detail: '[data-forge-detail]', label: 'forge'});
  }},
  {...base, name: 'list detail: Conversations thread 30 focuses the thread heading; Back restores the thread list scroll; an unsaved message blocks the move on Cancel', viewports: ['mobile'], fn: async t => {
    await fakeThreads(t); await t.open({view: 'conversations'});
    const cv = t.page.locator('[data-conversations=cv]'); await cv.locator('[data-thread]').first().waitFor();
    const id = await cv.locator('[data-thread]').nth(PICK).getAttribute('data-thread'), row = `[data-conversations=cv] [data-thread="${id}"]`;
    // Draft guard first: Cancel keeps the text, the selection and the focus.
    const asks = []; let mode = 'dismiss'; t.page.on('dialog', d => { asks.push(d.message()); return mode === 'accept' ? d.accept() : d.dismiss(); });
    await cv.locator('[data-new-message]').click(); await cv.locator('[data-compose-body]').fill('Unsaved operator note');
    await t.page.locator(row).scrollIntoViewIfNeeded(); await t.page.locator(row).click(); await t.page.waitForTimeout(300);
    assert.equal(asks.length, 1, 'the unsaved message was not guarded');
    assert.equal(await cv.locator('[data-compose-body]').inputValue(), 'Unsaved operator note');
    assert.equal(await t.page.locator(BACK).count(), 0, 'a cancelled pick revealed the thread');
    assert.ok(!(await t.page.evaluate(() => document.activeElement?.id === 'cv-dh')), 'a cancelled pick moved focus');
    mode = 'accept';
    const scroller = '[data-conversations=cv] .cv-threads';
    const listTop = await t.page.locator(scroller).evaluate(e => e.scrollTop);
    assert.ok(listTop > 0, 'thread 30 is not inside the scrolled thread list');
    await journey(t, {row, heading: '#cv-dh', label: 'conversations'});
    assert.equal(await t.page.locator(scroller).evaluate(e => e.scrollTop), listTop, 'the thread list scroll position changed');
    assert.equal(await cv.locator('[data-composer]').count(), 0, 'Discard kept the composer open');
  }},
  {...base, name: 'list detail: Conversations keeps the desktop split view', viewports: ['desktop'], fn: async t => {
    await fakeThreads(t); await t.open({view: 'conversations'});
    const cv = t.page.locator('[data-conversations=cv]'); await cv.locator('[data-thread]').first().waitFor();
    const id = await cv.locator('[data-thread]').nth(PICK).getAttribute('data-thread');
    await split(t, {row: `[data-conversations=cv] [data-thread="${id}"]`, heading: '#cv-dh', list: '.cv-list', detail: '.cv-detail', label: 'conversations'});
  }},
  {...base, name: 'list detail: event-log memory event 30 shows its details with focus on the heading; Close returns to Read event #11', viewports: ['mobile', 'desktop'], fn: async t => {
    await fakeEventMemory(t); await t.open({view: 'memory'});
    const row = '[data-read-event="11"]'; await t.page.locator(row).waitFor({timeout: 10000});
    assert.equal(await t.page.locator('[data-read-event]').count(), 30);
    await journey(t, {row, heading: '#em-detail-h', label: 'event-memory'});
    assert.equal(await t.page.locator('[data-event-detail]').count(), 0, 'Close kept the details open');
  }},
]);
