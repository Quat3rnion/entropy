// 3.05 (audit 10caff9, t_e04e276d): Knowledge reads review history only for the selected plan, and only again when that plan
// changes. A search keeps its last results while the next query waits for the debounce or the controller, and a project change
// never shows the previous project's matches. The controller is MOCKED (100 plans), so the read-only pass writes nothing.
// Each test prints one "# kn {...}" line with the request counts, to compare a baseline with a fix.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'knowledge-history');
const {json} = require('./_shared.cjs');

const at = '2026-12-01T10:00:00Z';
const pad = n => String(n).padStart(3, '0');
const plan = (P, n, over = {}) => ({id: `plan-k${pad(n)}`, project_id: P, title: `Plan ${pad(n)}`, markdown: `## Steps\n- [ ] Step ${n}\n`, status: 'proposed',
  reviewed_revision: null, reviewer: null, rationale: null, revision: `rev${pad(n)}a`, created_at: at, updated_at: at, ...over});
const receipt = (P, p, status) => ({id: `art-${p.id}-${p.revision}`, project_id: P, owner_kind: 'plan', owner_id: p.id, kind: 'plan_review',
  reference: p.revision, summary: `${status}\nReviewer: operator`, revision: p.revision, created_at: at});
const OTHER = 'prj-kh000000-2222-4222-8222-bbbbbbbbbbbb';
const report = (label, obj) => console.log('# kn ' + JSON.stringify({label, ...obj}));

// A stateful fake: plans per project, a request log, and search answers chosen by the test.
async function knowledge(t, {search} = {}) {
  const P = t.data.projectId;
  const st = {plans: {[P]: Array.from({length: 100}, (_, i) => plan(P, i + 1)), [OTHER]: [1, 2, 3].map(n => plan(OTHER, n, {id: `plan-o${n}`, title: `Other plan ${n}`}))},
    receipts: {}, log: []};
  const f = fake(t.page);
  await f.route(['GET /api/knowledge/notes', 'GET /api/knowledge/todos', 'GET /api/knowledge/plans', 'GET /api/knowledge/artifacts', 'GET /api/knowledge/search'], async r => {
    const u = new URL(r.request().url()), kind = u.pathname.split('/').pop(), project = u.searchParams.get('project');
    st.log.push({kind, project, owner: u.searchParams.get('owner'), q: u.searchParams.get('q')});
    if (kind === 'plans') return json(r, st.plans[project] ?? []);
    if (kind === 'artifacts') return json(r, st.receipts[u.searchParams.get('owner')] ?? []);
    if (kind === 'search') return search ? search(r, u, st) : json(r, {notes: [], todos: [], plans: []});
    return json(r, []);
  });
  st.count = (kind, from = 0) => st.log.slice(from).filter(x => x.kind === kind).length;
  // Wait for the next 5 s poll of the plan list after the log position `from`.
  st.nextPoll = async from => { const t0 = Date.now(); while (st.count('plans', from) < 1) { if (Date.now() - t0 > 8000) throw new Error('no plan list poll within 8 s'); await t.page.waitForTimeout(100); } await t.page.waitForTimeout(300); };
  return st;
}
const rows = t => t.page.locator('[data-kn-plans] .rows > li');
const row = (t, title) => t.page.locator('[data-kn-plans]').getByRole('button', {name: new RegExp('^' + title)});
async function openKnowledge(t) {
  await t.open({view: 'knowledge'});
  await t.page.locator('[data-kn-plans]').getByRole('heading', {name: /^Handwritten plans/}).waitFor();
}

module.exports = suite('knowledge-history', [
  {name: '3.05 100 plans and no selection read no review history, also after a poll', viewports: ['desktop'], needs: ['project'], noWaitRows: true, fn: async t => {
    const st = await knowledge(t); await openKnowledge(t);
    await row(t, 'Plan 100').waitFor(); assert.equal(await rows(t).count(), 100);
    const mark = st.log.length; await st.nextPoll(mark);
    report('no-selection', {planReads: st.count('plans'), artifactReads: st.count('artifacts'), total: st.log.length});
    assert.equal(st.count('artifacts'), 0, `no plan is selected, yet ${st.count('artifacts')} review history reads were sent`);
  }},
  {name: '3.05 the selected plan reads its history once, and again only when its revision or review changes', viewports: ['desktop'], needs: ['project'], noWaitRows: true, fn: async t => {
    const st = await knowledge(t), P = t.data.projectId; await openKnowledge(t);
    await row(t, 'Plan 100').waitFor();
    const p7 = () => st.plans[P][6];
    st.receipts[p7().id] = [receipt(P, p7(), 'proposed')];
    const start = st.log.length;
    await row(t, 'Plan 007').click();
    await t.page.getByRole('heading', {name: 'Plan 007'}).waitFor();
    const history = t.page.locator('section[aria-labelledby=rv-h] ul.plain');
    await history.getByText('rev rev007a').waitFor();
    const afterSelect = st.log.slice(start).filter(x => x.kind === 'artifacts');
    assert.deepEqual(afterSelect.map(x => x.owner), ['plan-k007'], 'selecting a plan reads only its history');
    // A poll with an unchanged plan does not read the history again, and the receipt stays on screen.
    let mark = st.log.length; await st.nextPoll(mark);
    assert.equal(st.count('artifacts', start), 1, 'an unchanged plan read its history again on a poll');
    assert.equal(await history.locator('li').count(), 1);
    // A new revision (an edit elsewhere) reads it once more and shows the new receipt.
    st.plans[P][6] = {...p7(), revision: 'rev007b', updated_at: '2026-12-01T11:00:00Z'};
    st.receipts[p7().id] = [receipt(P, {...p7(), revision: 'rev007a'}, 'proposed'), receipt(P, p7(), 'proposed')];
    mark = st.log.length; await st.nextPoll(mark);
    await history.getByText('rev rev007b').waitFor();
    assert.equal(st.count('artifacts', start), 2, 'a changed revision must read the history exactly once more');
    assert.match(await t.page.locator('section[aria-labelledby=plan-title]').innerText(), /rev007b/);
    // A review on the same revision changes updated_at and the status; the history is read again.
    st.plans[P][6] = {...p7(), status: 'changes_requested', reviewed_revision: 'rev007b', reviewer: 'operator', rationale: 'Split it.', updated_at: '2026-12-01T12:00:00Z'};
    st.receipts[p7().id] = [...st.receipts[p7().id], {...receipt(P, p7(), 'changes_requested'), id: 'art-cr'}];
    mark = st.log.length; await st.nextPoll(mark);
    await history.getByText('changes_requested').waitFor();
    assert.equal(st.count('artifacts', start), 3);
    // Another plan reads only that plan's history; no selection after a project-scoped reset reads nothing.
    await row(t, 'Plan 042').click(); await t.page.getByRole('heading', {name: 'Plan 042'}).waitFor();
    await t.page.locator('section[aria-labelledby=rv-h]').getByText('No recorded review decisions.').waitFor();
    assert.deepEqual(st.log.slice(start).filter(x => x.kind === 'artifacts').map(x => x.owner), ['plan-k007', 'plan-k007', 'plan-k007', 'plan-k042']);
    report('selected', {planReads: st.count('plans', start), artifactReads: st.count('artifacts', start), total: st.log.length - start});
  }},
  {name: '3.05 a search keeps its last matches while the next query waits for the debounce and the controller', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const gate = Promise.withResolvers();
    const st = await knowledge(t, {search: async (r, u, s) => {
      const q = u.searchParams.get('q'), hit = s.plans[u.searchParams.get('project')].filter(p => p.title.includes(q));
      if (q !== 'Plan 042') await gate.promise;
      return json(r, {notes: [], todos: [], plans: hit});
    }});
    await openKnowledge(t); await row(t, 'Plan 100').waitFor();
    const search = t.page.getByLabel('Search project knowledge');
    await search.fill('Plan 042');
    await t.page.getByText('Matches: 0 notes, 0 todos, 1 plans').waitFor();
    assert.equal(await rows(t).count(), 1);
    await search.fill('Plan 042 x');
    for (const ms of [0, 150, 450]) {
      if (ms) await t.page.waitForTimeout(ms === 150 ? 150 : 300);
      assert.equal(await rows(t).count(), 1, `${ms} ms after the next keystroke the list fell back to every plan`);
      assert.ok(await row(t, 'Plan 042').isVisible());
    }
    assert.equal(st.log.filter(x => x.kind === 'search').map(x => x.q).join('|'), 'Plan 042|Plan 042 x');
    const done = t.page.waitForResponse(/knowledge\/search\?.*x/); gate.resolve(); await (await done).finished();
    await t.page.getByText('No plans match the search.').waitFor();
    assert.equal(await rows(t).count(), 0);
    // Clearing the field shows every plan at once, with no request.
    const before = st.count('search'); await search.fill('');
    await row(t, 'Plan 100').waitFor(); assert.equal(await rows(t).count(), 100);
    await t.page.waitForTimeout(400); assert.equal(st.count('search'), before);
  }},
  {name: '3.05 a project change never shows the previous project matches, also from a late answer or a pending debounce', viewports: ['desktop'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId, gate = Promise.withResolvers();
    await fake(t.page).json('GET /api/projects', [...t.data.projects, {...t.data.projects[0], id: OTHER, name: 'Other knowledge'}]);
    const st = await knowledge(t, {search: async (r, u, s) => {
      const q = u.searchParams.get('q'), project = u.searchParams.get('project');
      if (q === 'Plan 05') await gate.promise;
      return json(r, {notes: [], todos: [], plans: s.plans[project].filter(p => p.title.includes(q))});
    }});
    await openKnowledge(t); await row(t, 'Plan 100').waitFor();
    const search = t.page.getByLabel('Search project knowledge');
    await search.fill('Plan 042'); await t.page.getByText('Matches: 0 notes, 0 todos, 1 plans').waitFor();
    // A slow answer for project A is in flight when the project changes.
    const sent = t.page.waitForRequest(/knowledge\/search\?.*q=Plan%2005/); await search.fill('Plan 05'); await sent;
    await t.rail().locator(`[data-project="${OTHER}"]`).click();
    await row(t, 'Other plan 3').waitFor();
    assert.equal(await search.inputValue(), '');
    const late = t.page.waitForResponse(/knowledge\/search/); gate.resolve(); await (await late).finished();
    await t.page.waitForTimeout(300);
    assert.equal(await rows(t).count(), 3, 'the late answer for the previous project replaced the list');
    assert.equal(await t.page.getByText(/^Plan 0/).count(), 0);
    assert.equal(await t.page.getByText(/^Matches:/).count(), 0);
    // A query typed in B and a project change inside the debounce: no request carries B's text for A, and A shows no matches.
    await search.fill('Other plan 2'); await t.page.getByText('Matches: 0 notes, 0 todos, 1 plans').waitFor();
    await search.fill('Other plan');
    await t.rail().locator(`[data-project="${P}"]`).click();
    await row(t, 'Plan 100').waitFor(); await t.page.waitForTimeout(500);
    assert.equal(await rows(t).count(), 100);
    assert.equal(await t.page.getByText(/^Matches:/).count(), 0);
    assert.deepEqual(st.log.filter(x => x.kind === 'search' && x.project === P && /Other/.test(x.q)), [], 'a query typed in one project was sent for another');
  }}
]);
