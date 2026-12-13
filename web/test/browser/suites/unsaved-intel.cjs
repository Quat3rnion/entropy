// 1.07: unsaved records in Memory, Knowledge and the card Workflow tab. A local row, panel or Cancel change asks about that
// record only; Cancel keeps the text and the original selection, Discard clears only that record. View and card tab changes ask
// through the shared registry. Typed text never goes to browser storage. The controller is MOCKED where the page needs data, so the
// read-only pass writes nothing.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'unsaved-intel');
const {json} = require('./_shared.cjs');

const at = '2026-12-01T10:00:00Z';
const SENTINEL = 'unsaved-sentinel-7f3a';

// Answer every confirm with the current mode and record its text.
function dialogs(t) {
  const st = {mode: 'dismiss', seen: []};
  t.page.on('dialog', d => { st.seen.push(d.message()); return st.mode === 'accept' ? d.accept() : d.dismiss(); });
  return st;
}
async function noStoredDraft(t) {
  const stored = await t.page.evaluate(() => JSON.stringify([Object.entries(localStorage), Object.entries(sessionStorage)]));
  assert.ok(!stored.includes(SENTINEL), 'typed text reached browser storage');
}

// ---------- Memory ----------
const MID = n => `mem-0000000${n}-aaaa-4bbb-8ccc-00000000000${n}`;
const mem = n => ({id: MID(n), title: 'Memory entry ' + n, body: 'Body ' + n, kind: 'fact', scope: {type: 'global'}, tags: [], source: '', evidence: [], salience: 0.5, confidence: 0.6,
  status: 'active', superseded_by: null, pinned: false, access_count: 0, created_at: at, updated_at: at, last_accessed: null});
async function openMemory(t) {
  const nodes = [mem(1), mem(2)];
  await fake(t.page).route(['GET /api/memory/graph', 'GET /api/memory/stats', 'GET /api/memory/explain/{id}'], r => {
    const p = new URL(r.request().url()).pathname;
    if (p.endsWith('/graph')) return json(r, {nodes, edges: []});
    if (p.endsWith('/stats')) return json(r, {total: 2, active: 2, retracted: 0, superseded: 0, links: 0, by_kind: {fact: 2}, by_scope: {global: 2}});
    const e = nodes.find(n => n.id === decodeURIComponent(p.split('/').pop()));
    return json(r, {entry: e, incoming: [], outgoing: [], supersession: []});
  });
  await t.open({view: 'memory'});
  await t.page.locator('[data-node]').first().waitFor();
}
const memForm = t => t.page.getByRole('form', {name: /memory entry$/});
const memTitle = t => memForm(t).getByRole('textbox', {name: /^Title/});
const node = (t, n) => t.page.locator(`[data-node="${MID(n)}"]`);

// ---------- Knowledge ----------
const note = (n, P) => ({id: 'note-u' + n, project_id: P, title: 'Note ' + n, body: 'Body of note ' + n, source: 'human', chat_ref: null, revision: 'rev-' + n, created_at: at, updated_at: at});
const plan = (n, P) => ({id: 'plan-u' + n, project_id: P, title: 'Plan number ' + n, markdown: '## Steps\n- [ ] Step of plan ' + n + '\n', status: 'proposed', revision: 'r' + n, created_at: at, updated_at: at});
async function openKnowledge(t) {
  const P = t.data.projectId;
  await fake(t.page).route(['GET /api/knowledge/notes', 'GET /api/knowledge/plans', 'GET /api/knowledge/todos', 'GET /api/knowledge/artifacts'], r => {
    const p = new URL(r.request().url()).pathname;
    return json(r, p.endsWith('/notes') ? [note(1, P), note(2, P)] : p.endsWith('/plans') ? [plan(1, P), plan(2, P)] : []);
  });
  await t.open({view: 'knowledge'});
  await t.page.getByRole('heading', {name: 'Project knowledge'}).waitFor();
}
const planRow = (t, n) => t.page.getByRole('button', {name: new RegExp('^Plan number ' + n)});
const rationale = t => t.page.getByRole('textbox', {name: /^Rationale/});

const viewports = ['desktop', 'mobile'];
module.exports = suite('unsaved-intel', [
  {name: '1.07 memory: a typed entry survives a cancelled entry, panel or view change; Discard clears only the form', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    const d = dialogs(t); await openMemory(t);
    await node(t, 1).click(); await t.page.locator('[data-detail-title]').waitFor();
    await t.page.getByRole('button', {name: 'New entry', exact: true}).click();
    await memTitle(t).fill(SENTINEL);
    // Another entry: Cancel keeps the text, the panel and the original selection.
    await node(t, 2).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 1, 'opening another entry did not ask'); assert.match(d.seen[0], /memory entry/);
    assert.equal(await memTitle(t).inputValue(), SENTINEL);
    assert.equal(await node(t, 1).getAttribute('aria-pressed'), 'true'); assert.equal(await node(t, 2).getAttribute('aria-pressed'), 'false');
    // Another panel tab.
    await t.page.getByRole('tab', {name: 'Chain', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 2, 'the Chain tab did not ask'); assert.equal(await memTitle(t).inputValue(), SENTINEL);
    // The form's own Cancel.
    await memForm(t).getByRole('button', {name: 'Cancel', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 3, 'Cancel did not ask'); assert.equal(await memTitle(t).inputValue(), SENTINEL);
    // Another view goes through the registry.
    await t.openRail(); await t.page.locator('#view-knowledge').click(); await t.page.waitForTimeout(250);
    assert.equal(d.seen.length, 4, 'leaving the view did not ask'); assert.match(t.page.url(), /view=memory/);
    if (t.vp.width <= 760 && await t.page.locator('.rail.open').count()) { await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(260); }
    assert.equal(await memTitle(t).inputValue(), SENTINEL); await noStoredDraft(t);
    // Discard: the entry opens and the form is empty next time.
    d.mode = 'accept'; await node(t, 2).click(); await t.page.locator('[data-detail-title]', {hasText: 'Memory entry 2'}).waitFor();
    assert.equal(await node(t, 2).getAttribute('aria-pressed'), 'true');
    await t.page.getByRole('button', {name: 'New entry', exact: true}).click(); assert.equal(await memTitle(t).inputValue(), '');
    // A clean form does not ask.
    const asked = d.seen.length; await node(t, 1).click(); await t.page.locator('[data-detail-title]', {hasText: 'Memory entry 1'}).waitFor(); assert.equal(d.seen.length, asked);
  }},
  {name: '1.07 knowledge: a changed note survives a cancelled note change and Cancel edit; Discard loads the next note', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    const d = dialogs(t); await openKnowledge(t);
    await t.page.locator('#kn-notes').click();
    await t.page.getByRole('button', {name: 'Edit note Note 1'}).click();
    const body = t.page.getByRole('textbox', {name: 'Body', exact: true}), pickNote = t.combo('Edit an existing note');
    await body.fill(SENTINEL);
    await t.page.getByRole('button', {name: 'Edit note Note 2'}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 1, 'editing another note did not ask'); assert.match(d.seen[0], /note/);
    assert.equal(await body.inputValue(), SENTINEL); assert.equal(await pickNote.inputValue(), 'Note 1');
    await t.page.getByRole('button', {name: 'Cancel edit'}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 2, 'Cancel edit did not ask'); assert.equal(await body.inputValue(), SENTINEL);
    await t.page.locator('#kn-plans').click(); await t.page.locator('#kn-notes').click();
    assert.equal(await body.inputValue(), SENTINEL, 'a section change lost the note'); await noStoredDraft(t);
    d.mode = 'accept'; await t.page.getByRole('button', {name: 'Edit note Note 2'}).click(); await t.page.waitForTimeout(150);
    assert.equal(await body.inputValue(), 'Body of note 2'); assert.equal(await pickNote.inputValue(), 'Note 2');
  }},
  {name: '1.07 knowledge: a review rationale and a plan edit survive a cancelled plan, Cancel or view change', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    const d = dialogs(t); await openKnowledge(t);
    await planRow(t, 1).click(); await t.page.getByRole('heading', {name: 'Plan number 1'}).waitFor();
    await rationale(t).fill(SENTINEL);
    await planRow(t, 2).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 1, 'choosing another plan did not ask'); assert.match(d.seen[0], /plan/);
    assert.equal(await t.page.locator('#plan-title').innerText(), 'Plan number 1'); assert.equal(await rationale(t).inputValue(), SENTINEL);
    assert.equal(await planRow(t, 1).getAttribute('aria-pressed'), 'true');
    await t.openRail(); await t.page.locator('#view-memory').click(); await t.page.waitForTimeout(250);
    assert.equal(d.seen.length, 2, 'leaving the view did not ask'); assert.match(t.page.url(), /view=knowledge/);
    if (t.vp.width <= 760 && await t.page.locator('.rail.open').count()) { await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(260); }
    assert.equal(await rationale(t).inputValue(), SENTINEL); await noStoredDraft(t);
    // Edit markdown, change it, and Cancel: dismiss keeps the editor.
    await rationale(t).fill('');
    await t.page.getByRole('button', {name: 'Edit markdown'}).click();
    const md = t.page.getByRole('textbox', {name: 'Markdown', exact: true}); await md.fill(SENTINEL);
    await t.page.getByRole('button', {name: 'Cancel', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 3, 'Cancel did not ask'); assert.equal(await md.inputValue(), SENTINEL);
    d.mode = 'accept'; await planRow(t, 2).click(); await t.page.getByRole('heading', {name: 'Plan number 2'}).waitFor();
    assert.equal(await md.count(), 0, 'the editor stayed open after Discard'); assert.equal(await rationale(t).inputValue(), '');
    // An unchanged editor does not ask.
    const asked = d.seen.length; await t.page.getByRole('button', {name: 'Edit markdown'}).click(); await planRow(t, 1).click();
    await t.page.getByRole('heading', {name: 'Plan number 1'}).waitFor(); assert.equal(d.seen.length, asked);
  }},
  {name: '1.07 workflow: typed workflow text survives a cancelled inspector tab or card change; Discard clears it', viewports: ['desktop'], needs: ['project', 'cards'], fn: async t => {
    const open = t.data.cards.filter(c => c.status !== 'archived'); if (open.length < 2) throw new Skip('needs two open cards');
    const d = dialogs(t); await t.open(); await t.openDrawer(open[0].title); await t.inspect('Workflow');
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'}), heading = drawer.locator('#insp-title');
    const check = drawer.getByRole('textbox', {name: 'New check name'}); await check.fill(SENTINEL);
    await drawer.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: 'Overview', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, 1, 'changing the inspector tab did not ask'); assert.match(d.seen[0], /workflow form/);
    assert.equal(await check.inputValue(), SENTINEL);
    await t.page.locator('table.data').getByRole('button', {name: open[1].title, exact: true}).first().click(); await t.page.waitForTimeout(200);
    assert.equal(d.seen.length, 2, 'opening another card did not ask'); assert.equal(await heading.innerText(), open[0].title);
    assert.equal(await check.inputValue(), SENTINEL); await noStoredDraft(t);
    d.mode = 'accept'; await drawer.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: 'Overview', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(await check.count(), 0, 'the tab did not change after Discard');
    await t.inspect('Workflow'); assert.equal(await drawer.getByRole('textbox', {name: 'New check name'}).inputValue(), '');
    // A clean form does not ask.
    const asked = d.seen.length; await drawer.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: 'Overview', exact: true}).click(); await t.page.waitForTimeout(150);
    assert.equal(d.seen.length, asked);
  }}
]);
