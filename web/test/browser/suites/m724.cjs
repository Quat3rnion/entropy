// M7.24: Sessions view. Transcript search through the controller, the unknown state and reconciliation of an unknown session.
// Reads and the reconcile POST are MOCKED with page.route, so the read-only pass sends nothing to the controller. The "live read-only" test reads
// the real endpoints only.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm724');
const {json} = require('./_shared.cjs');

const MIN = 12; // --s-3, the M7.23 inset rule for empty states inside a panel
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const at = '2026-12-01T10:00:00Z';
const S = (id, goal, status, project) => ({id, agent: 'coder', project, profile_id: 'general', goal, status, created_at: at, updated_at: at});

// Fake sessions controller. `search(q)` decides the search answer; `reconcile(id, body)` the reconcile answer.
function fakeSessions(t, {search = null, reconcile = null} = {}) {
  const p = t.data.projectId;
  const st = {list: [S('ses-m724-run', 'Deploy the web build', 'running', p), S('ses-m724-unk', 'Rotate the backup keys', 'unknown', p), S('ses-m724-done', 'Write the release notes', 'completed', p)], searches: [], posts: []};
  fake(t.page).route(['GET /api/sessions'], r => json(r, st.list));
  fake(t.page).route(['GET /api/sessions/search'], r => {
    const q = new URL(r.request().url()).searchParams.get('q'); st.searches.push(r.request().url());
    if (search) return search(r, q, st);
    return json(r, st.list.filter(s => s.goal.toLowerCase().includes(q.toLowerCase()) || (q === 'tokenrotation' && s.id === 'ses-m724-unk')));
  }, {url: /\/api\/sessions\/search\?/});
  fake(t.page).route(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], r => json(r, []), {url: /\/api\/sessions\/[^/]+\/(transcript|injections)$/});
  fake(t.page).route(['POST /api/sessions/{session}/reconcile'], r => {
    const id = decodeURIComponent(new URL(r.request().url()).pathname.split('/')[3]); const body = JSON.parse(r.request().postData() || '{}'); st.posts.push({id, body});
    if (reconcile) return reconcile(r, id, body, st);
    const Name = body.status[0].toUpperCase() + body.status.slice(1);
    st.list = st.list.map(s => (s.id === id ? {...s, status: body.status} : s));
    return json(r, {session_id: id, status: Name});
  });
  return st;
}

const list = t => t.page.getByRole('list', {name: 'Sessions'});
const titles = async t => (await list(t).locator('.rowbtn .title').allInnerTexts()).map(x => x.trim());
const search = t => t.page.locator('#sess-q');
const inset = (t, sel) => t.page.evaluate(s => {
  const el = document.querySelector(s); if (!el) return null; const panel = el.closest('.panel'); const r = document.createRange(); r.selectNodeContents(el);
  const rs = [...r.getClientRects()].filter(x => x.width && x.height); const p = panel.getBoundingClientRect(), cs = getComputedStyle(panel);
  return {left: Math.round(Math.min(...rs.map(x => x.left)) - p.left - parseFloat(cs.borderLeftWidth)), right: Math.round(p.right - parseFloat(cs.borderRightWidth) - Math.max(...rs.map(x => x.right)))};
}, sel);
const openRow = async (t, goal) => { await list(t).locator('.rowbtn', {hasText: goal}).click(); await t.page.locator('#sd-h', {hasText: goal}).waitFor(); };
const tone = (t, sel) => t.page.evaluate(s => getComputedStyle(document.querySelector(s)).getPropertyValue('--tone').trim(), sel);
const rootVar = (t, v) => t.page.evaluate(n => getComputedStyle(document.documentElement).getPropertyValue(n).trim(), v);

module.exports = suite('m724', [
  {name: 'm724 search: typing asks the controller for goals and transcripts of this project, the matches replace the list, no match is an honest inset empty state, Clear restores the list', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeSessions(t); await t.open({view: 'sessions'}); await list(t).waitFor();
    assert.equal((await titles(t)).length, 3);
    await search(t).fill('tokenrotation'); await t.page.waitForFunction(() => document.querySelectorAll('[aria-label="Sessions"] .rowbtn').length === 1);
    assert.deepEqual(await titles(t), ['Rotate the backup keys'], 'a transcript-only match replaces the list');
    assert.ok(st.searches.some(u => u.includes(`project=${t.data.projectId}&q=tokenrotation`)), 'search is scoped to the project, sent raw: ' + st.searches.join(' '));
    assert.match(await t.page.locator('[data-search-hint]').innerText(), /controller's matches in goals and transcripts/);
    await search(t).fill('nothinglikethis'); const e = t.page.locator('[data-search-empty]'); await e.waitFor();
    assert.equal((await e.locator('h3').innerText()).trim(), 'No sessions match');
    const m = await inset(t, '[data-search-empty] p'); assert.ok(m.left >= MIN && m.right >= MIN - 1, `empty state touches the panel border: ${JSON.stringify(m)}`);
    await noOverflow(t); await e.scrollIntoViewIfNeeded(); await t.shot(`m724-search-empty-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Clear search'}).click(); await list(t).waitFor();
    assert.equal((await titles(t)).length, 3, 'clear restores the full list'); assert.equal(await search(t).evaluate(el => el === document.activeElement), true, 'focus stays on the search field');
    await search(t).fill('two words'); await t.page.waitForTimeout(600);
    assert.ok(st.searches.some(u => u.includes('q=two%20words')), 'the controller decodes the query, so text with a space is sent encoded: ' + st.searches.join(' '));
    assert.match(await t.page.locator('[data-search-hint]').innerText(), /_ matches one/, 'the hint states the wildcard semantics');
  }},
  {name: 'm724 search pages: a full first page offers Load more, which continues exclusively from the last loaded row and appends the next page', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const p = t.data.projectId;
    const at = '2026-12-01T10:00:00Z';
    const page1 = Array.from({length: 50}, (_, i) => ({id: `ses-m724-p${i}`, agent: 'coder', project: p, profile_id: 'general', goal: `paged match ${i}`, status: 'completed', created_at: at, updated_at: at}));
    const page2 = [{id: 'ses-m724-last', agent: 'coder', project: p, profile_id: 'general', goal: 'paged match last', status: 'completed', created_at: at, updated_at: at}];
    const st = fakeSessions(t, {search: (r, q, st) => {
      const cursor = new URL(r.request().url()).searchParams.get('cursor');
      if (cursor) { assert.equal(cursor, `${at}|ses-m724-p49`, 'the continuation names the last loaded row'); return json(r, page2); }
      assert.ok(new URL(r.request().url()).searchParams.has('limit'), 'the page asks for an explicit limit');
      return json(r, page1);
    }});
    await t.open({view: 'sessions'}); await list(t).waitFor(); await search(t).fill('paged');
    await t.page.waitForFunction(() => document.querySelectorAll('[aria-label="Sessions"] .rowbtn').length === 50);
    const more = t.page.locator('[data-search-more] button'); await more.waitFor();
    await more.click();
    await t.page.waitForFunction(() => document.querySelectorAll('[aria-label="Sessions"] .rowbtn').length === 51);
    assert.ok((await titles(t)).includes('paged match last'), 'the second page appends after the first');
    try {
      await t.page.waitForFunction(() => !document.querySelector('[data-search-more]'), null, {timeout: 3000});
    } catch {
      assert.fail('the button stays after a short page; requests: ' + st.searches.join(' '));
    }
  }},
  {name: 'm724 search error: a failed controller search shows the error inline with Retry, and Retry shows the matches', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let fail = true; fakeSessions(t, {search: (r, q, st) => (fail ? json(r, {error: 'session store is locked'}, 400) : json(r, st.list.slice(0, 1)))});
    await t.open({view: 'sessions'}); await list(t).waitFor(); await search(t).fill('deploy');
    const err = t.page.locator('[data-search-error] [role=alert]'); await err.waitFor(); assert.match(await err.innerText(), /session store is locked/);
    await noOverflow(t); await err.scrollIntoViewIfNeeded(); await t.shot(`m724-search-error-${t.vpName}.png`);
    fail = false; await err.getByRole('button', {name: 'Retry search'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[aria-label="Sessions"] .rowbtn').length === 1);
    assert.deepEqual(await titles(t), ['Deploy the web build']);
  }},
  {name: 'm724 unknown: the badge is warning-toned and unlike running or completed, explains itself, and reconcile POSTs one of three outcomes and follows the response', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeSessions(t); await t.open({view: 'sessions'}); await list(t).waitFor();
    const unk = '[aria-label="Sessions"] [data-session=unknown]';
    assert.equal(await tone(t, unk), await rootVar(t, '--warn'), 'unknown is warning-toned');
    assert.notEqual(await tone(t, unk), await tone(t, '[aria-label="Sessions"] [data-session=running]'));
    assert.notEqual(await tone(t, unk), await tone(t, '[aria-label="Sessions"] [data-session=completed]'));
    assert.match(await t.page.locator(unk).getAttribute('title'), /without a trustworthy outcome; reconcile to resolve/);
    assert.equal(await t.page.locator('[data-unknown-sub]').count(), 1, 'only the unknown row carries the subtitle');
    await openRow(t, 'Deploy the web build');
    const grp = t.page.getByRole('group', {name: 'Reconcile as'});
    for (const o of ['completed', 'failed', 'stopped']) assert.equal(await grp.getByRole('button', {name: o, exact: true}).isDisabled(), true, `${o} must be disabled for a running session`);
    await openRow(t, 'Rotate the backup keys');
    assert.match(await t.page.locator('[data-unknown-note]').innerText(), /reconcile to resolve/);
    assert.equal(await t.page.locator('[data-detail-status]').getAttribute('data-session'), 'unknown');
    await noOverflow(t); await grp.scrollIntoViewIfNeeded(); await t.shot(`m724-unknown-${t.vpName}.png`);
    const b = grp.getByRole('button', {name: 'failed', exact: true}); await b.focus(); await t.page.keyboard.press('Enter');
    await grp.getByRole('button', {name: 'Confirm failed'}).waitFor(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => document.querySelector('[data-detail-status]')?.dataset.session === 'failed');
    assert.deepEqual(st.posts, [{id: 'ses-m724-unk', body: {status: 'failed'}}]);
    assert.equal(await t.page.locator('[data-unknown-note]').count(), 0);
    assert.equal(await grp.getByRole('button', {name: 'stopped', exact: true}).isDisabled(), true, 'a reconciled session cannot be reconciled again');
    await t.shot(`m724-reconciled-${t.vpName}.png`);
  }},
  {name: 'm724 reconcile error: a refused reconcile shows the controller text beside the actions and the badge stays unknown', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeSessions(t, {reconcile: (r, id) => json(r, {error: `session ${id} is Completed, not unknown`}, 400)});
    await t.open({view: 'sessions'}); await list(t).waitFor(); await openRow(t, 'Rotate the backup keys');
    const grp = t.page.getByRole('group', {name: 'Reconcile as'}); await grp.getByRole('button', {name: 'stopped', exact: true}).click(); await grp.getByRole('button', {name: 'Confirm stopped'}).click();
    const err = t.page.locator('[data-row-error]'); await err.waitFor(); assert.match(await err.innerText(), /is Completed, not unknown/);
    assert.equal(await t.page.locator('[data-detail-status]').getAttribute('data-session'), 'unknown');
    await noOverflow(t); await err.scrollIntoViewIfNeeded(); await t.shot(`m724-reconcile-error-${t.vpName}.png`);
  }},
  {name: 'm724 live read-only: the Sessions view reads the real list, offers transcript search for the project and has no sideways overflow', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'sessions'}); await t.page.locator('#sl-h').waitFor();
    assert.match(await t.page.locator('[data-search-hint]').innerText(), /searches goals and transcripts of this project/);
    await search(t).fill('m724probe'); await t.page.waitForTimeout(600); await t.page.locator('[data-search-empty], ul[aria-label="Sessions"], [data-search-error]').first().waitFor();
    if (await t.page.locator('[data-search-error]').count()) throw new Error('live search failed: ' + await t.page.locator('[data-search-error]').innerText());
    await noOverflow(t); await t.shot(`m724-live-${t.vpName}.png`);
    if (!(await t.page.locator('[data-search-empty]').count())) throw new Skip('the live controller has a session matching the probe text');
  }}
]);
