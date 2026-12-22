// 2.10 and 3.06: the Sessions detail. A live session polls only the detail on screen; a finished one is read once and then only on Refresh or
// when the list summary (status, updated_at) changes: the end of a run, a resume, a reconcile. New transcript entries never move a reader who
// scrolled up; a Jump to latest control counts them. All session reads are mocked; nothing is written.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'sessions-follow');
const spec = {needs: ['project'], allowResourceErrors: true, noWaitRows: true};

const T0 = Date.parse('2026-12-01T10:00:00Z');
const iso = s => new Date(T0 + s * 1000).toISOString();
const entry = (i, role = i % 2 ? 'assistant' : 'user') => ({role, text: `Entry ${i}: ${'step '.repeat(6)}`, at: iso(i)});

// A fake sessions controller. Every detail read is counted by session.
function fakeSessions(t, sessions) {
  const p = t.data.projectId;
  const st = {list: sessions.map(s => ({agent: 'coder', profile_id: 'general', created_at: iso(0), updated_at: iso(1), ...s, project: p})),
    tr: {}, inj: {}, reads: {tr: {}, inj: {}}};
  for (const s of st.list) { st.tr[s.id] = s.entries ?? []; st.inj[s.id] = []; delete s.entries; }
  const count = (k, id) => { st.reads[k][id] = (st.reads[k][id] ?? 0) + 1; };
  fake(t.page).route(['GET /api/sessions'], r => json(r, st.list));
  fake(t.page).route(['GET /api/sessions/{session}/transcript'], r => { count('tr', r.params.session); return json(r, st.tr[r.params.session] ?? []); });
  fake(t.page).route(['GET /api/sessions/{session}/injections'], r => { count('inj', r.params.session); return json(r, st.inj[r.params.session] ?? []); });
  st.set = (id, patch) => { st.list = st.list.map(s => (s.id === id ? {...s, ...patch} : s)); };
  st.n = (k, id) => st.reads[k][id] ?? 0;
  return st;
}

const openRow = async (t, goal) => {
  await t.open({view: 'sessions'});
  await t.page.getByRole('list', {name: 'Sessions'}).locator('.rowbtn', {hasText: goal}).click();
  await t.page.locator('#sd-h', {hasText: goal}).waitFor();
};
const scroller = t => t.page.getByRole('list', {name: 'Transcript', exact: true});
const gap = t => scroller(t).evaluate(el => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight));
const jump = t => t.page.locator('[data-tr-jump]');
const refresh = t => t.page.getByRole('button', {name: 'Refresh transcript'});
const badge = t => t.page.locator('[data-detail-status]');
const quiet = ms => new Promise(r => setTimeout(r, ms));

module.exports = suite('sessions-follow', [
  {name: 'a typed message and a guidance text stay when the session list polls', ...spec, fn: async t => {
    const st = fakeSessions(t, [{id: 'ses-typed', goal: 'Typed goal', status: 'running', entries: [entry(0)]}]);
    await openRow(t, 'Typed goal');
    await t.page.getByRole('tab', {name: /^Conversations/}).click(); await t.page.locator('[data-new-message]').click();
    const body = t.page.locator('[data-compose-body]'); await body.fill('Keep this text');
    st.set('ses-typed', {updated_at: iso(9)}); await t.page.waitForResponse(/\/api\/sessions(\?|$)/); await t.page.waitForResponse(/\/api\/sessions(\?|$)/); await t.page.waitForTimeout(300);
    assert.equal(await body.count(), 1, 'the poll closed the message form'); assert.equal(await body.inputValue(), 'Keep this text');
  }},
  {...spec, viewports: ['desktop', 'mobile'], name: 'sessions-follow: a finished session is read once and stays quiet; Refresh reads it again', fn: async t => {
    const st = fakeSessions(t, [{id: 'ses-sf-done', goal: 'Finished audit', status: 'completed', entries: [entry(1), entry(2), entry(3)]}]);
    await openRow(t, 'Finished audit');
    await scroller(t).getByText('Entry 3:').waitFor();
    await quiet(7000);
    assert.equal(st.n('tr', 'ses-sf-done'), 1, `transcript reads while idle: ${st.n('tr', 'ses-sf-done')}`);
    assert.equal(st.n('inj', 'ses-sf-done'), 1, `injection reads while idle: ${st.n('inj', 'ses-sf-done')}`);
    assert.match(await t.page.locator('[data-tr-hint]').innerText(), /Refresh/);
    st.tr['ses-sf-done'] = [...st.tr['ses-sf-done'], entry(4)];
    await refresh(t).focus(); await t.page.keyboard.press('Enter');
    await scroller(t).getByText('Entry 4:').waitFor({timeout: 3000});
    assert.equal(st.n('tr', 'ses-sf-done'), 2); assert.equal(st.n('inj', 'ses-sf-done'), 2);
    assert.equal(await refresh(t).isDisabled(), false);
    await t.shot(`sessions-follow-finished-${t.vpName}.png`);
  }},
  {...spec, viewports: ['desktop'], name: 'sessions-follow: a live session polls only while its detail is on screen, and a terminal status reconciles the transcript once', fn: async t => {
    const st = fakeSessions(t, [{id: 'ses-sf-live', goal: 'Live build', status: 'running', entries: [entry(1), entry(2)]}]);
    await openRow(t, 'Live build');
    await scroller(t).getByText('Entry 2:').waitFor();
    await quiet(6800);
    const polled = st.n('tr', 'ses-sf-live');
    assert.ok(polled >= 2 && polled <= 4, `transcript reads of a live session in 6.8 s: ${polled}`);
    // Another tool tab hides the detail: no detail reads.
    await t.page.getByRole('tab', {name: 'Runs', exact: true}).click();
    const away = [st.n('tr', 'ses-sf-live'), st.n('inj', 'ses-sf-live')];
    await quiet(4000);
    assert.deepEqual([st.n('tr', 'ses-sf-live'), st.n('inj', 'ses-sf-live')], away, 'detail reads while the Runs tab shows');
    await t.page.getByRole('tab', {name: 'Sessions', exact: true}).click();
    await scroller(t).getByText('Entry 2:').waitFor();
    // The run ends between two polls: the list summary changes and the detail is read once more, then stays quiet.
    st.tr['ses-sf-live'] = [...st.tr['ses-sf-live'], entry(3, 'assistant'), {role: 'assistant', text: 'Final answer of the run', at: iso(9)}];
    st.set('ses-sf-live', {status: 'completed', updated_at: iso(9)});
    await badge(t).filter({hasText: 'completed'}).waitFor({timeout: 5000});
    await scroller(t).getByText('Final answer of the run').waitFor({timeout: 5000});
    await quiet(500);
    const done = [st.n('tr', 'ses-sf-live'), st.n('inj', 'ses-sf-live')];
    await quiet(6500);
    assert.deepEqual([st.n('tr', 'ses-sf-live'), st.n('inj', 'ses-sf-live')], done, 'a finished session keeps polling');
  }},
  {...spec, viewports: ['desktop'], name: 'sessions-follow: a resumed session polls again and live injections stay visible', fn: async t => {
    const st = fakeSessions(t, [{id: 'ses-sf-resume', goal: 'Resumable review', status: 'completed', entries: [entry(1), entry(2)]}]);
    await openRow(t, 'Resumable review');
    await scroller(t).getByText('Entry 2:').waitFor();
    st.tr['ses-sf-resume'] = [...st.tr['ses-sf-resume'], {role: 'user', text: 'Resume and check the tests', at: iso(20)}];
    st.set('ses-sf-resume', {status: 'running', updated_at: iso(20)});
    await badge(t).filter({hasText: 'running'}).waitFor({timeout: 5000});
    await scroller(t).getByText('Resume and check the tests').waitFor({timeout: 5000});
    st.tr['ses-sf-resume'] = [...st.tr['ses-sf-resume'], {role: 'assistant', text: 'Tests pass after resume', at: iso(21)}];
    await scroller(t).getByText('Tests pass after resume').waitFor({timeout: 5000});
    const panel = t.page.locator('section[aria-labelledby=qi-h]');
    st.inj['ses-sf-resume'] = [{id: 'inj-sf-1', session_id: 'ses-sf-resume', kind: 'queue', text: 'Also update the changelog', state: 'pending', created_at: iso(22), delivered_at: null}];
    await panel.getByText('1 pending').waitFor({timeout: 5000});
    await panel.getByText('Also update the changelog').waitFor();
    st.inj['ses-sf-resume'] = [{...st.inj['ses-sf-resume'][0], state: 'delivered', delivered_at: iso(23)}];
    await panel.getByText('0 pending').waitFor({timeout: 5000});
    await panel.getByText(/1 earlier message was sent/).waitFor();
  }},
  {...spec, viewports: ['desktop', 'mobile'], name: 'sessions-follow: new output follows at the end, never moves a reader who scrolled up, and Jump to latest counts it', fn: async t => {
    if (t.vpName === 'mobile') await t.page.setViewportSize({width: 360, height: 570});
    const st = fakeSessions(t, [{id: 'ses-sf-long', goal: 'Long live run', status: 'running', entries: Array.from({length: 40}, (_, i) => entry(i + 1))}]);
    await openRow(t, 'Long live run');
    await scroller(t).getByText('Entry 40:').waitFor();
    await t.page.waitForFunction(() => { const el = document.querySelector('ol.transcript'); return el && el.scrollHeight - el.scrollTop - el.clientHeight <= 32; }, null, {timeout: 3000});
    assert.equal(await jump(t).count(), 0, 'no jump control at the end');
    st.tr['ses-sf-long'] = [...st.tr['ses-sf-long'], entry(41), entry(42)];
    await scroller(t).getByText('Entry 42:').waitFor({timeout: 5000});
    await t.page.waitForFunction(() => { const el = document.querySelector('ol.transcript'); return el.scrollHeight - el.scrollTop - el.clientHeight <= 32; }, null, {timeout: 2000});
    // The reader scrolls up to read.
    await scroller(t).evaluate(el => { el.scrollTop = 120; el.dispatchEvent(new Event('scroll')); });
    await jump(t).waitFor({timeout: 2000});
    assert.match(await jump(t).innerText(), /^Jump to latest$/);
    const before = {top: await scroller(t).evaluate(el => el.scrollTop), page: await t.page.evaluate(() => scrollY)};
    st.tr['ses-sf-long'] = [...st.tr['ses-sf-long'], entry(43), entry(44), entry(45)];
    await jump(t).filter({hasText: '3 new entries'}).waitFor({timeout: 5000});
    assert.equal(await scroller(t).evaluate(el => el.scrollTop), before.top, 'new output moved the transcript');
    assert.equal(await t.page.evaluate(() => scrollY), before.page, 'new output moved the page');
    assert.equal(await t.page.locator('[data-tr-unread]').innerText(), '3 new entries');
    const box = await jump(t).boundingBox(), list = await scroller(t).boundingBox();
    assert.ok(box && box.y >= list.y && box.y + box.height <= list.y + list.height + 1, `jump control outside the transcript: ${JSON.stringify({box, list})}`);
    await scroller(t).evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    assert.equal(await scroller(t).evaluate(el => el.scrollTop), before.top, 'showing the transcript moved it');
    await t.shot(`sessions-follow-unread-${t.vpName}.png`);
    await jump(t).focus(); await t.page.keyboard.press('Enter');
    await jump(t).waitFor({state: 'detached', timeout: 2000});
    assert.ok(await gap(t) <= 32, 'Jump to latest did not reach the end');
    st.tr['ses-sf-long'] = [...st.tr['ses-sf-long'], entry(46)];
    await scroller(t).getByText('Entry 46:').waitFor({timeout: 5000});
    await t.page.waitForFunction(() => { const el = document.querySelector('ol.transcript'); return el.scrollHeight - el.scrollTop - el.clientHeight <= 32; }, null, {timeout: 2000});
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= (t.vpName === 'mobile' ? 360 : t.vp.width), 'page overflows horizontally: ' + w);
  }}
]);
