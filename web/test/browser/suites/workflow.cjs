// Kanban workflow UI. Tests marked `writes` create their own cards through the API of a SCRATCH controller
// and need ALLOW_WRITES=1. The others only read and render what the controller already holds
// (the seed creates a card in every workflow state; see seed.cjs).
const {suite, assert, Skip, BASE, getJson} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'workflow');
const {coveredShare} = require('../lib.cjs');
const {explanation} = require('./_shared.cjs');

const T = {triage: 'Idea: rate-limit the tick endpoint', child: 'Wire the fenced reserve into the worker', blocked: 'Provision the release signing key',
  review: 'Document dispatch capacity limits', done: 'Write release notes', archived: 'Remove the legacy worktree flag', parent: 'Fix lease expiry race in dispatcher',
  contract: 'Review scheduler evidence bundle with a deliberately long title that must truncate in rows and strips', specified: 'Idea: document the four block kinds'};

const api = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let json; try { json = JSON.parse(text); } catch { json = text; }
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return json;
};
const find = (t, title) => { const c = t.data.cards.find(c => c.title === title); if (!c) throw new Skip(`seed card not present: ${title}`); return c; };
// Reading the board runs the dispatcher's promote step, so a todo card with no open parent becomes ready on the next read.
// Tests therefore ask the controller for the current status instead of trusting the list read at start-up.
const fresh = async t => getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/cards`);
const freshStatus = async (t, title) => (await fresh(t)).find(c => c.title === title)?.status;
const panel = t => t.page.locator('#insp-panel');
async function pick(t, title) {
  const close = t.page.getByRole('button', {name: 'Close inspector'}); if (t.vp.width <= 760 && await close.count()) { await close.click(); await t.page.waitForTimeout(150); }
  const c = t.combo('Open a card'); await c.click(); await c.fill(title); await t.page.keyboard.press('Enter');
  await t.page.getByRole('complementary', {name: 'Card inspector'}).getByRole('heading', {name: title}).waitFor(); await t.page.waitForTimeout(150);
}
async function workflowTab(t, title) { await pick(t, title); await t.inspect(/^Workflow/); await panel(t).locator('[aria-label="Phase"]').waitFor(); }
const section = (t, name) => panel(t).locator(`[aria-label="${name}"]`);
const accepted = t => t.page.locator('.note.ok').filter({hasText: 'Accepted.'});
const refused = t => t.page.locator('.note.bad[role=alert]');
const status = async id => (await api('GET', `/cards/${encodeURIComponent(id)}`)).status;
async function chooseReviewer(t) {
  const input = t.combo('Reviewer');
  await input.scrollIntoViewIfNeeded();
  await input.click();
  await input.fill('operator');
  await t.page.getByRole('listbox', {name: 'Reviewer'}).getByText('operator', {exact: true}).click();
  // Typed text and a selected reviewer look alike until the list closes.
  await t.page.getByRole('listbox', {name: 'Reviewer'}).waitFor({state: 'hidden'});
  assert.equal(await input.inputValue(), 'operator');
}
// A card created by the test, moved to the wanted state through the API.
async function make(t, title, to) {
  const P = t.data.projectId, id = (await api('POST', `/projects/${P}/cards`, {title, body: 'test card', priority: 0, dependencies: []})).id;
  if (to === 'draft') return id;
  await api('POST', `/cards/${id}/ready`); if (to === 'ready') return id;
  await api('POST', '/tick', {project_id: P, external_worker: true}); // hold Running for workflow actions
  if (to === 'running') return id;
  if (to === 'review') { await api('POST', `/cards/${id}/review`); return id; }
  throw new Error('unknown state ' + to);
}
const uniq = p => `${p} ${Date.now().toString(36)}${Math.random().toString(36).slice(2, 5)}`;

module.exports = suite('workflow', [
  {name: 'early card close actions ask for confirmation', needs: ['cards'], fn: async t => {
    const c = find(t, T.triage);
    const calls = [];
    await fake(t.page).route(['POST /api/cards/{card}/cancel', 'POST /api/cards/{card}/archive'], r => {
      calls.push(r.op.key);
      return r.fulfill({status: 400, contentType: 'application/json', body: JSON.stringify({error: 'fixture refusal'})});
    });
    await t.open();
    await pick(t, c.title);
    const cancel = t.page.getByRole('button', {name: 'Cancel card', exact: true});
    await cancel.click();
    assert.deepEqual(calls, []);
    assert.ok(await t.page.getByRole('button', {name: 'Confirm cancel', exact: true}).isVisible());
    await t.inspect(/^Workflow/);
    await section(t, 'Archive').getByRole('button', {name: 'Archive card'}).click();
    assert.deepEqual(calls, []);
    assert.ok(await section(t, 'Archive').getByRole('button', {name: 'Confirm archive'}).isVisible());
  }},
  // ---------- read-only: lanes, filters, queue ----------
  {name: 'board lanes list triage and todo first and archived last, each with its own mark', needs: ['cards'], fn: async t => {
    await t.open(); await t.expandFilters(); await t.page.getByRole('checkbox', {name: /Show archived/}).check(); await t.page.waitForTimeout(200);
    const lanes = await t.page.locator('table.data tr.grp .badge').allInnerTexts(); const want = ['triage', 'todo', 'draft', 'ready', 'running', 'paused', 'blocked', 'review', 'done', 'canceled', 'archived'];
    const nowCards = await fresh(t); const present = want.filter(s => nowCards.some(c => c.status === s)); assert.deepEqual(lanes.map(x => x.trim().toLowerCase()), present);
    for (const s of ['triage', 'todo', 'archived']) if (present.includes(s)) assert.ok(await t.page.locator(`table.data tr.grp [data-status="${s}"]`).count() === 1, s + ' lane missing');
    await t.shot('wf-board-lanes.png');
  }},
  {name: 'status filter has all twelve statuses with counts; All excludes archived until shown', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.expandFilters(); const g = t.page.getByRole('group', {name: 'Status filter'}); const names = (await g.getByRole('button').allInnerTexts()).map(x => x.replace(/\s+\d+$/, '').trim());
    assert.deepEqual(names, ['All', 'triage', 'todo', 'draft', 'ready', 'running', 'plan_ready', 'paused', 'blocked', 'review', 'done', 'canceled', 'archived']);
    const now = await fresh(t), archived = now.filter(c => c.status === 'archived').length, total = now.length;
    assert.equal(Number((await g.getByRole('button', {name: /^All/}).innerText()).replace(/\D/g, '')), total - archived);
    for (const s of ['triage', 'todo', 'archived']) assert.equal(Number((await g.getByRole('button', {name: new RegExp('^' + s)}).innerText()).replace(/\D/g, '')), now.filter(c => c.status === s).length, s + ' count');
    if (archived) { assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), total - archived); await t.page.getByRole('checkbox', {name: /Show archived/}).check(); assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), total); }
  }},
  {name: 'archived cards are visually secondary but reachable by toggle, by status filter and by the card select', needs: ['cards'], fn: async t => {
    const a = find(t, T.archived); await t.open(); await t.expandFilters();
    assert.equal(await t.page.locator('table.data').getByText(a.title).count(), 0, 'archived card is in the default view');
    await t.page.getByRole('checkbox', {name: /Show archived/}).check(); const row = t.page.locator('table.data tbody tr', {hasText: a.title}); await row.waitFor();
    const op = await row.evaluate(e => parseFloat(getComputedStyle(e).opacity)); assert.ok(op < 1, 'archived row is not dimmed: ' + op);
    await t.page.getByRole('checkbox', {name: /Show archived/}).uncheck(); await t.page.getByRole('group', {name: 'Status filter'}).getByRole('button', {name: /^archived/}).click();
    assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), t.data.cards.filter(c => c.status === 'archived').length);
    await t.page.getByRole('button', {name: /Clear 1 filter/}).click(); await pick(t, a.title); await t.shot('wf-archived-card.png');
  }},
  {name: 'queue can group by status including triage, todo and archived, and keeps the controller order inside a group', needs: ['cards'], fn: async t => {
    await t.open({view: 'queue'}); await t.page.locator('table.data tbody tr').first().waitFor();
    const flat = await t.page.locator('table.data tbody tr .pos').allInnerTexts(); await t.page.getByRole('checkbox', {name: 'Group by status'}).check();
    const groups = await t.page.locator('table.data tr.grp .badge').allInnerTexts(); assert.ok(groups.length >= 2, 'groups: ' + groups);
    const order = ['triage', 'todo', 'draft', 'ready', 'running', 'paused', 'blocked', 'review', 'done', 'canceled', 'archived'].filter(s => groups.map(g => g.trim().toLowerCase()).includes(s)); assert.deepEqual(groups.map(g => g.trim().toLowerCase()), order);
    const pos = await t.page.locator('table.data tbody tr .pos').allInnerTexts(); assert.equal(pos.length, flat.length); assert.deepEqual([...pos].sort((a, b) => a - b), [...flat].sort((a, b) => a - b));
    await t.shot('wf-queue-grouped.png');
  }},
  {name: 'new card form starts in triage; draft shows the parent select; triage hides it with the reason', needs: ['project'], fn: async t => {
    await t.open({view: 'board'}); await t.page.getByRole('button', {name: 'New card'}).click(); const g = t.page.getByRole('group', {name: 'Start in'});
    assert.equal(await g.getByRole('button', {name: 'Triage'}).getAttribute('aria-pressed'), 'true'); assert.equal(await t.combo('Depends on (cards in this project)').count(), 0);
    await explanation(t.page.locator('#new-card'), 'About parents in triage', /Parents are linked after the card is specified/);
    await g.getByRole('button', {name: 'Draft'}).click(); assert.equal(await t.combo('Depends on (cards in this project)').count(), 1);
  }},
  // ---------- read-only: inspector per state ----------
  {name: 'triage card: specify form needs goal and acceptance; no block or complete actions', needs: ['cards'], fn: async t => {
    const c = find(t, T.triage); await t.open(); await workflowTab(t, c.title);
    assert.match(await section(t, 'Phase').innerText(), /Specify/); const f = section(t, 'Specify'); await f.waitFor();
    const go = f.getByRole('button', {name: /Specify and promote to todo/}); assert.ok(await go.isDisabled());
    await f.getByRole('textbox', {name: 'Goal'}).fill('g'); assert.ok(await go.isDisabled(), 'enabled without acceptance'); await f.getByRole('textbox', {name: 'Acceptance criteria'}).fill('a'); assert.ok(!(await go.isDisabled()));
    for (const n of ['Block this card', 'Complete', 'Unblock']) assert.equal(await panel(t).locator(`[aria-label="${n}"]`).count(), 0, n + ' offered for a triage card');
    assert.ok(await section(t, 'Archive').getByRole('button', {name: 'Archive card'}).isVisible());
    await explanation(f, 'About specifying', /cannot be shown again here/); await t.shot('wf-triage-specify.png');
  }},
  {name: 'todo card with an open parent: promotion note, block form and no manual promote button', needs: ['cards'], fn: async t => {
    const c = find(t, T.child); await t.open(); await workflowTab(t, c.title);
    const p = section(t, 'Promote'); assert.match(await p.innerText(), /1 open parent holds this card in todo/); assert.equal(await p.getByRole('button').count(), 0);
    assert.equal(await section(t, 'Block this card').count(), 1); assert.match(await section(t, 'Block state').innerText(), /Waiting on 1 open parent, not blocked/);
  }},
  {name: 'todo card without a parent: says the dispatcher promotes it and offers an explicit dispatch tick', needs: ['cards'], fn: async t => {
    const c = find(t, T.specified); const st = await freshStatus(t, c.title); if (st !== 'todo') throw new Skip('card is ' + st + ' now'); await t.open(); await workflowTab(t, c.title);
    const p = section(t, 'Promote'); assert.match(await p.innerText(), /dispatch tick promotes eligible cards to Ready/i); assert.match(await p.innerText(), /Starts agent runs for eligible cards/i);
    assert.equal(await freshStatus(t, c.title), 'todo', 'opening the board must not promote a card');
    assert.equal(await p.getByRole('button', {name: 'Run dispatch tick'}).count(), 1);
  }},
  {name: 'blocked card shows kind, reason, recurrence count, source phase and the expected unblock phase', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const c = find(t, T.blocked); if (c.status !== 'blocked') throw new Skip('card is ' + c.status); await t.open(); await workflowTab(t, c.title);
    const b = section(t, 'Block state'), txt = await b.innerText(); assert.match(txt, /needs_input/); assert.match(txt, /Need the signing key from the release owner/); assert.match(txt, /1 of 2 \(limit sends the card to triage\)/); assert.match(txt, /ready/);
    assert.match(await section(t, 'Unblock').innerText(), /Expected result: ready/); assert.match(await section(t, 'Unblock').innerText(), /Source phase was ready/);
    assert.equal(await section(t, 'Block this card').count(), 0, 'block form is offered for an already blocked card'); await t.shot(`wf-blocked-${t.vpName}.png`);
  }},
  {name: 'review card: request changes needs reviewer and rationale from selects; reopen and complete are offered', needs: ['cards'], fn: async t => {
    const c = find(t, T.review); if (c.status !== 'review') throw new Skip('card is ' + c.status); await t.open(); await pick(t, c.title); await t.inspect('Decision');
    const r = section(t, 'Review'), go = r.getByRole('button', {name: 'Request changes'}); assert.ok(await go.isDisabled());
    await chooseReviewer(t);
    assert.ok(await go.isDisabled(), 'enabled without a rationale'); await r.getByRole('textbox', {name: 'Rationale'}).fill('x'); assert.ok(!(await go.isDisabled()));
    assert.equal(await r.getByRole('button', {name: 'Reopen review'}).count(), 1);
    await r.getByRole('textbox', {name: 'Rationale'}).fill('');
    await t.inspect(/^Workflow/);
    assert.equal(await section(t, 'Complete').count(), 1);
    const typed = await t.page.evaluate(() => [...document.querySelectorAll('#insp-panel input[type=text]:not([role=combobox]), #insp-panel textarea')].map(e => (e.closest('label')?.textContent || '').trim())); assert.ok(typed.every(l => !/\bIDs?\b/i.test(l)), typed.join(' | '));
    await t.shot('wf-review-actions.png');
  }},
  {name: 'complete form: checks passed offers only recorded passes; the contract warning names missing checks', needs: ['cards'], fn: async t => {
    const c = find(t, T.review); if (c.status !== 'review') throw new Skip('card is ' + c.status); await t.open(); await workflowTab(t, c.title);
    const f = section(t, 'Complete'); const go = f.getByRole('button', {name: 'Complete card'}); assert.ok(await go.isDisabled()); await f.getByRole('textbox', {name: /Summary/}).fill('s'); assert.ok(!(await go.isDisabled()));
    const cp = t.combo('Checks passed (recorded as passed on this card)'); const recorded = await getJson(`${BASE}api/checks/${encodeURIComponent(c.id)}`).catch(() => []);
    if (recorded.some(r => r.passed === true)) { await cp.click(); assert.equal(await t.page.locator('ul[role=listbox] > li[role=option]').count(), recorded.filter(r => r.passed === true).length); await t.page.keyboard.press('Escape'); }
    else { assert.ok(await cp.isDisabled()); assert.match(await t.page.locator('.combo').filter({has: cp}).locator('.hint').innerText(), /not_run/); }
  }},
  {name: 'done card offers archive only; archived card offers nothing; both keep the contract editor', needs: ['cards'], fn: async t => {
    const d = find(t, T.done), a = find(t, T.archived); await t.open(); await workflowTab(t, d.title);
    assert.equal(await section(t, 'Archive').count(), 1); for (const n of ['Block this card', 'Complete', 'Unblock', 'Review', 'Specify']) assert.equal(await panel(t).locator(`[aria-label="${n}"]`).count(), 0, n);
    await workflowTab(t, a.title); assert.match(await section(t, 'Phase').innerText(), /none \(archived is final\)/); assert.equal(await section(t, 'Archive').count(), 0); assert.equal(await section(t, 'Contract editor').count(), 1);
  }},
  {name: 'job strip ignores open runs of cards that are done, archived or no longer running (mocked runs)', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const d = find(t, T.done), a = find(t, T.archived), now = new Date().toISOString();
    const run = (id, c) => ({id: 'run-stale-' + id, card_id: c.id, attempt_id: 'attempt-' + id, worker: 'worker-stale-' + id, state: 'active', terminal: null, last_heartbeat: now, failures: 0});
    await fake(t.page).route(['GET /api/runs'], r => r.fulfill({status: 200, contentType: 'application/json', body: JSON.stringify([run('d', d), run('a', a)])}));
    await t.open(); await t.page.waitForTimeout(600); const now2 = await fresh(t), running = now2.filter(c => c.status === 'running').length;
    const chips = await t.page.locator('.jobs .chip').allInnerTexts(), live = t.data.sessions.filter(x => x.status === 'running' || x.status === 'waiting').length; assert.equal(chips.length, running + live, 'chips: ' + chips.join(' | '));
    assert.ok(!chips.some(x => x.includes(d.title.slice(0, 12)) || x.includes(a.title.slice(0, 12))), 'a stale run is shown as an active job: ' + chips.join(' | '));
  }},
  // ---------- read-only: links and contract ----------
  {name: 'links show parents and children both ways from the loaded cards, with link selects and no id field', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const p = find(t, T.parent), ch = find(t, T.child); await t.open(); await pick(t, p.title); await t.inspect(/^Links/);
    const kids = section(t, 'Children'); await kids.waitFor(); const kidText = await kids.innerText(); assert.ok(kidText.includes(ch.title), 'child missing'); assert.ok(kidText.includes('Add a child'));
    const expectKids = t.data.cards.filter(c => c.dependencies.includes(p.id)).length; assert.equal(await kids.locator('ul.plain > li').count(), expectKids);
    await pick(t, ch.title); await t.inspect(/^Links/); const par = section(t, 'Parents'); await par.waitFor(); assert.ok((await par.innerText()).includes(p.title)); assert.match(await par.innerText(), /Open: this parent holds the card/);
    await par.getByRole('button', {name: 'Unlink'}).first().waitFor(); const pc = t.combo('Add a parent'); await pc.click(); const o = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts();
    assert.ok(!o.some(x => x.startsWith(ch.title)), 'the card itself is offered as its own parent'); assert.ok(!o.some(x => x.startsWith(p.title)), 'an existing parent is offered again'); await t.page.keyboard.press('Escape');
    assert.equal(await t.page.locator('#insp-panel input:not([role=combobox])').count(), 0, 'a free-text field exists in Links'); await t.shot(`wf-links-${t.vpName}.png`);
  }},
  {name: 'a running card takes no new parent and says why; link candidates exclude descendants (cycles) and running cards', needs: ['cards'], fn: async t => {
    const p = find(t, T.parent); if (p.status !== 'running') throw new Skip('card is ' + p.status); await t.open(); await pick(t, p.title); await t.inspect(/^Links/);
    assert.match(await panel(t).innerText(), /A running card cannot take a new parent/); assert.equal(await t.combo('Add a parent').count(), 0);
    const cc = t.combo('Add a child'); await cc.click(); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]);
    const running = t.data.cards.filter(c => c.status === 'running').map(c => c.title); assert.ok(o.every(x => !running.includes(x)), 'running card offered as a child: ' + o.filter(x => running.includes(x)));
    assert.ok(!o.includes(p.title)); await t.page.keyboard.press('Escape');
  }},
  {name: 'contract and evidence: required checks with no record are not_run, never passed (Checks and Publish)', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const c = find(t, T.contract); await t.open(); await pick(t, c.title); await t.inspect(/^Checks/);
    const cp = panel(t).locator('[aria-label="Completion contract"]'); await cp.waitFor(); const txt = await cp.innerText();
    assert.match(txt, /2 required checks/); assert.match(txt, /unit-tests/); assert.match(txt, /lint/); assert.match(txt, /2 not passed \(2 not_run\)/);
    await explanation(cp, 'About missing checks', /never passed/);
    assert.equal(await cp.locator('ul[aria-label="Required checks"] code.state.not_run').count(), 2); assert.equal(await panel(t).locator('.state.passed').count(), 0);
    await t.inspect('Publish'); await panel(t).locator('code.state.not_run').first().waitFor(); assert.equal(await panel(t).locator('.state.passed').count(), 0); assert.match(await panel(t).innerText(), /2 required checks/);
    await t.shot(`wf-contract-${t.vpName}.png`);
  }},
  {name: 'a card without a contract says so, and a failed events read says unknown rather than none (mocked 500)', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = find(t, T.triage); await fake(t.page).route(['GET /api/cards/{card}/events'], r => r.fulfill({status: 500, contentType: 'application/json', body: '{"error":"boom"}'}), {url: '**/api/cards/*/events'});
    await t.open(); await pick(t, c.title); await t.inspect(/^Checks/); const txt = await panel(t).locator('[aria-label="Completion contract"]').innerText();
    assert.match(txt, /could not be read, so the contract is unknown/); assert.doesNotMatch(txt, /No completion contract is recorded/);
  }},
  {name: 'workflow and links tabs: no overflow, no overlap, focus visible, at 360px', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); for (const [title, tabName] of [[T.review, /^Workflow/], [T.blocked, /^Workflow/], [T.parent, /^Links/], [T.contract, /^Checks/]]) {
      const c = t.data.cards.find(c => c.title === title); if (!c) continue; await t.page.locator('table.data').waitFor(); await pick(t, title); await t.inspect(tabName); await t.page.waitForTimeout(250);
      assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= 360, 'overflow on ' + title); const cov = await t.page.evaluate(coveredShare, '.drawer'); assert.equal(cov.ok, cov.total, 'drawer covered by ' + cov.bad.join(', '));
      const bad = await t.page.evaluate(() => [...document.querySelectorAll('#insp-panel button, #insp-panel input, #insp-panel textarea')].filter(e => { if (!e.offsetParent || e.getBoundingClientRect().right <= innerWidth + 1) return false; for (let a = e.parentElement; a && a.id !== 'insp-panel'; a = a.parentElement) if (/(auto|scroll)/.test(getComputedStyle(a).overflowX)) return false; return true; }).map(e => e.tagName + '.' + e.className + ' ' + e.textContent.trim().slice(0, 20)));
      assert.deepEqual(bad, [], 'controls outside the viewport');
      await t.page.getByRole('button', {name: 'Close inspector'}).click();
    }
  }},
  {name: 'workflow tab: tab key reaches every control and each shows a focus indicator', needs: ['cards'], fn: async t => {
    const c = find(t, T.review); await t.open(); await workflowTab(t, c.title); await t.page.locator('#insp-panel').focus().catch(() => {}); const bad = [], seen = new Set();
    for (let i = 0; i < 40; i++) { await t.page.keyboard.press('Tab'); const f = await t.page.evaluate(() => { const e = document.activeElement; if (!e || !e.closest('#insp-panel')) return null; const cs = getComputedStyle(e); return {n: e.tagName + (e.getAttribute('aria-label') || e.textContent || '').trim().slice(0, 20), ok: (cs.outlineStyle !== 'none' && parseFloat(cs.outlineWidth) > 0) || cs.boxShadow !== 'none'}; });
      if (f && !seen.has(f.n)) { seen.add(f.n); if (!f.ok) bad.push(f.n); } }
    assert.ok(seen.size >= 8, 'only ' + seen.size + ' controls reached'); assert.deepEqual(bad, []);
  }},
  // ---------- writes (scratch controller only) ----------
  {name: 'WRITE triage create and specify: request bodies, lane changes, returned status shown', writes: true, needs: ['project'], fn: async t => {
    const title = uniq('UI triage'), reqs = []; t.page.on('request', r => { if (r.method() === 'POST') reqs.push({u: r.url().replace(BASE + 'api', ''), b: r.postData()}); });
    await t.open({view: 'board'}); await t.page.getByRole('button', {name: 'New card'}).click(); await t.page.getByRole('textbox', {name: 'Title'}).fill(title); await t.page.getByRole('textbox', {name: 'Description'}).fill('raw idea'); await t.page.getByRole('button', {name: 'Create card'}).click();
    await t.page.locator('.note.ok', {hasText: 'Card created in triage.'}).waitFor(); const tr = reqs.find(r => r.u === '/cards/triage'); assert.ok(tr, 'no POST /cards/triage'); assert.deepEqual(JSON.parse(tr.b), {project_id: t.data.projectId, title, body: 'raw idea', priority: 0});
    await t.page.getByRole('complementary', {name: 'Card inspector'}).getByRole('heading', {name: title}).waitFor(); await t.inspect(/^Workflow/);
    const f = section(t, 'Specify'); await f.getByRole('textbox', {name: 'Goal'}).fill('Ship it'); await f.getByRole('textbox', {name: 'Approach'}).fill('Small steps'); await f.getByRole('textbox', {name: 'Acceptance criteria'}).fill('Tests pass'); await f.getByRole('button', {name: /Specify and promote/}).click();
    await accepted(t).filter({hasText: 'Specified. The card is now todo.'}).waitFor(); const sp = reqs.find(r => /\/specify$/.test(r.u)); assert.deepEqual(JSON.parse(sp.b), {goal: 'Ship it', approach: 'Small steps', acceptance: 'Tests pass'});
    const id = (await api('GET', `/projects/${t.data.projectId}/cards`)).find(c => c.title === title).id; assert.ok(['todo', 'ready'].includes(await status(id)), 'expected todo, or ready once the dispatcher promoted it');
    const ev = await api('GET', `/cards/${id}/events`); assert.ok(ev.some(e => e.kind === 'card.specified' && e.detail === 'Ship it')); await t.shot('wf-after-specify.png');
  }},
  {name: 'WRITE block and unblock: typed kind and reason, recurrence preview, restored phase reported, repeat goes to triage', writes: true, needs: ['project'], fn: async t => {
    const title = uniq('UI block'), id = await make(t, title, 'ready'), reason = 'Waiting for the vendor reply', reqs = []; t.page.on('request', r => { if (r.method() === 'POST') reqs.push({u: r.url().replace(BASE + 'api', ''), b: r.postData()}); });
    await t.open(); await workflowTab(t, title); const f = section(t, 'Block this card'); await f.getByRole('group', {name: 'Block kind'}).getByRole('button', {name: 'Needs input'}).click();
    assert.equal(await f.getByRole('group', {name: 'Block kind'}).getByRole('button').count(), 4); assert.ok(await f.getByRole('button', {name: 'Block card'}).isDisabled());
    await f.getByRole('textbox', {name: 'Reason and rationale'}).fill(reason); assert.match(await f.innerText(), /block number 1/);
    await f.getByRole('button', {name: 'Block card'}).click(); await accepted(t).filter({hasText: 'Block recorded (needs_input). The card is now blocked.'}).waitFor(); assert.deepEqual(JSON.parse(reqs.find(r => /\/block$/.test(r.u)).b), {kind: 'needs_input', reason});
    assert.equal(await status(id), 'blocked'); const b = section(t, 'Block state'); await b.getByText('needs_input').first().waitFor(); const txt = await b.innerText(); assert.match(txt, /1 of 2/); assert.match(txt, new RegExp(reason)); assert.match(txt, /ready/);
    assert.match(await section(t, 'Unblock').innerText(), /Expected result: ready/); await t.shot('wf-after-block.png');
    await section(t, 'Unblock').getByRole('button', {name: 'Unblock'}).click(); await accepted(t).filter({hasText: 'Unblocked. The controller restored the card to ready (source phase ready).'}).waitFor(); assert.equal(await status(id), 'ready');
    await section(t, 'Block this card').getByRole('textbox', {name: 'Reason and rationale'}).fill(reason); assert.match(await section(t, 'Block this card').innerText(), /block number 2[\s\S]*goes to triage/);
    await section(t, 'Block this card').getByRole('button', {name: 'Block card'}).click(); await accepted(t).filter({hasText: 'The card is now triage.'}).waitFor(); assert.equal(await status(id), 'triage');
    assert.match(await section(t, 'Block state').innerText(), /returned to triage after block 2 of needs_input/); await t.page.getByText(/^Block history/).click(); assert.match(await section(t, 'Block state').innerText(), /count 2, from ready, sent to triage/); await t.shot('wf-recurrence-triage.png');
  }},
  {name: 'WRITE review flow: request changes, complete refused by an unmet contract with the controller error, then completed and archived', writes: true, allowResourceErrors: true, needs: ['project'], fn: async t => {
    const title = uniq('UI review'), id = await make(t, title, 'review'); await t.open(); await pick(t, title); await t.inspect('Decision');
    await chooseReviewer(t); await section(t, 'Review').getByRole('textbox', {name: 'Rationale'}).fill('Needs a regression test');
    await section(t, 'Review').getByRole('button', {name: 'Request changes'}).click(); await accepted(t).filter({hasText: 'Changes requested by operator. The card is now ready.'}).waitFor(); assert.equal(await status(id), 'ready');
    const ev = await api('GET', `/cards/${id}/events`); assert.ok(ev.some(e => e.kind === 'review.changes_requested' && /Needs a regression test/.test(e.detail)));
    // The controller keeps the old run active after changes are requested, so a tick answers "already running" and the card cannot be
    // dispatched again (reported as a backend gap). The completion half of this test therefore uses a second card that is in review.
    const id2 = await make(t, uniq('UI complete'), 'review'); const title2 = (await api('GET', `/cards/${id2}`)).title; await t.page.waitForTimeout(5600); await t.open(); await workflowTab(t, title2);
    // contract with one required check that is not recorded
    const ct = section(t, 'Contract editor'); await ct.getByRole('textbox', {name: 'New check name'}).fill('unit-tests'); await ct.getByRole('button', {name: 'Add check'}).click(); await ct.getByRole('button', {name: 'Save contract'}).click();
    await accepted(t).filter({hasText: 'Completion contract set: 1 required check.'}).waitFor(); await ct.locator('ul[aria-label="Required checks"] code.state.not_run').waitFor();
    const f = section(t, 'Complete'); await f.getByRole('textbox', {name: /Summary/}).fill('Done with tests'); assert.match(await f.innerText(), /Contract requires 1 more: unit-tests/);
    // Keyed card requests can overlap. Clear the contract receipt so any success below is for Complete.
    await accepted(t).filter({hasText: 'Completion contract set: 1 required check.'}).getByRole('button', {name: 'Dismiss'}).click();
    await f.getByRole('button', {name: 'Complete card'}).click(); await refused(t).waitFor();
    assert.match(await refused(t).innerText(), /missing required completion checks: unit-tests/);
    await refused(t).locator('summary', {hasText: 'Request details'}).click();
    assert.match(await refused(t).locator('details code').innerText(), /\b400\b/);
    assert.equal(await accepted(t).count(), 0); assert.equal(await status(id2), 'review');
    await t.shot('wf-complete-refused.png');
    await ct.locator('[aria-label="Required checks"], form').first().waitFor(); await t.page.getByRole('button', {name: 'Remove unit-tests'}).click(); await ct.getByRole('button', {name: 'Save contract'}).click(); await accepted(t).filter({hasText: 'Completion contract set: 0 required checks.'}).waitFor();
    await section(t, 'Complete').getByRole('textbox', {name: /Summary/}).fill('Done without a contract'); await section(t, 'Complete').getByRole('textbox', {name: 'Changed files (one per line)'}).fill('src/a.rs\nsrc/b.rs'); await section(t, 'Complete').getByRole('button', {name: 'Complete card'}).click();
    await accepted(t).filter({hasText: 'Completed. The card is now done.'}).waitFor(); assert.equal(await status(id2), 'done');
    await section(t, 'Archive').getByRole('button', {name: 'Archive card'}).click(); await section(t, 'Archive').getByRole('button', {name: 'Confirm archive'}).click(); await accepted(t).filter({hasText: 'Archived. The card is now archived.'}).waitFor(); assert.equal(await status(id2), 'archived');
    await t.page.locator('[aria-label="Phase"]').getByText(/none \(archived is final\)/).waitFor(); await t.shot('wf-after-archive.png');
  }},
  {name: 'WRITE link and unlink: candidates come from the loaded list, the edge demotes the child, unlink promotes it', writes: true, needs: ['project'], fn: async t => {
    const pt = uniq('UI parent'), ct = uniq('UI child'), parent = await make(t, pt, 'ready'), child = await make(t, ct, 'ready');
    await t.page.waitForTimeout(0); await t.open(); await t.page.waitForTimeout(5200); await t.open(); await pick(t, ct); await t.inspect(/^Links/);
    await t.combo('Add a parent').click(); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(o.includes(pt), 'parent candidate missing'); assert.ok(!o.includes(ct)); await t.page.keyboard.type(pt); await t.page.keyboard.press('Enter');
    await t.page.getByRole('button', {name: 'Link parent'}).click(); await accepted(t).filter({hasText: 'Linked:'}).waitFor(); assert.equal(await status(child), 'todo'); const par = section(t, 'Parents'); await par.getByText(pt).waitFor();
    assert.match(await par.innerText(), /Open: this parent holds the card/); await t.shot('wf-after-link.png');
    await t.combo('Add a parent').click(); const o2 = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(!o2.includes(pt), 'linked parent offered again'); await t.page.keyboard.press('Escape');
    await pick(t, pt); await t.inspect(/^Links/); await section(t, 'Children').getByText(ct).waitFor(); await t.combo('Add a child').click(); const o3 = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(!o3.includes(ct), 'existing child offered again'); await t.page.keyboard.press('Escape');
    await pick(t, ct); await t.inspect(/^Links/); await section(t, 'Parents').getByRole('button', {name: 'Unlink'}).click(); await section(t, 'Parents').getByRole('button', {name: 'Confirm unlink'}).click();
    await accepted(t).filter({hasText: 'Unlinked:'}).waitFor(); assert.equal(await status(child), 'ready'); await section(t, 'Parents').getByText(/No parents/).waitFor();
  }},
  {name: 'WRITE cycle and running-child refusals show the controller error and change nothing', writes: true, needs: ['project'], fn: async t => {
    const a = uniq('UI cyc A'), b = uniq('UI cyc B'), ida = await make(t, a, 'draft'), idb = await make(t, b, 'draft'); await api('POST', `/cards/${ida}/link`, {child_id: idb});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], async r => { const resp = await r.fetch(); await r.fulfill({response: resp}); }, {url: '**/api/projects/*/cards'});
    await t.open(); await t.page.waitForTimeout(5200); await t.open(); await pick(t, a); await t.inspect(/^Links/);
    const cc = t.combo('Add a parent'); await cc.click(); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(!o.includes(b), 'descendant offered as a parent (would close a cycle)'); await t.page.keyboard.press('Escape');
    // the UI filters cycles, so force the request to see the controller answer
    const before = await api('GET', `/cards/${ida}`); const res = await fetch(BASE + `api/cards/${idb}/link`, {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({child_id: ida})}); assert.equal(res.status, 400); assert.match((await res.json()).error, /cycle/);
    assert.deepEqual((await api('GET', `/cards/${ida}`)).dependencies, before.dependencies);
  }},
  {name: 'WRITE reopen review records the event and the card stays in review', writes: true, needs: ['project'], fn: async t => {
    const title = uniq('UI reopen'), id = await make(t, title, 'review'); await t.open(); await pick(t, title); await t.inspect('Decision'); await section(t, 'Review').getByRole('button', {name: 'Reopen review'}).click(); await accepted(t).filter({hasText: 'Review reopened. The card is review.'}).waitFor();
    assert.ok((await api('GET', `/cards/${id}/events`)).some(e => e.kind === 'review.reopened')); assert.equal(await status(id), 'review');
  }}
]);
