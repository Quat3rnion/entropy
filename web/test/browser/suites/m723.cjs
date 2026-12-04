// M7.23: padding of empty states and of the M7.22 control rows. The operator flagged the Memory map empty state: its text touched the panel's left
// border and bottom border because `.empty.left` has no side padding and `.mem-canvas` has none either. These tests measure the rendered text against
// the panel that holds it, so any empty state or control row that sits flush against a panel edge fails. Reads are mocked or live GETs only.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm723');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const MIN = 12; // --s-3: the smallest inset a panel's content may have from the panel border (DESIGN.md, Layout rhythm)

// Distance from the visible text of `sel` (the first match inside `within`, if given) to the borders of its nearest `.panel`.
const inset = (t, sel, within = null) => t.page.evaluate(([s, w]) => {
  const root = w ? document.querySelector(w) : document; const el = root?.querySelector(s); if (!el) return null;
  const panel = el.closest('.panel, .drawer, aside'); if (!panel) return {err: 'no panel ancestor'};
  const r = document.createRange(); r.selectNodeContents(el); const rs = [...r.getClientRects()].filter(x => x.width && x.height);
  if (!rs.length) return {err: 'no visible text'};
  const box = {left: Math.min(...rs.map(x => x.left)), right: Math.max(...rs.map(x => x.right)), bottom: Math.max(...rs.map(x => x.bottom))};
  const p = panel.getBoundingClientRect(), cs = getComputedStyle(panel), bl = parseFloat(cs.borderLeftWidth), br = parseFloat(cs.borderRightWidth), bb = parseFloat(cs.borderBottomWidth);
  return {left: Math.round(box.left - p.left - bl), right: Math.round(p.right - br - box.right), bottom: Math.round(p.bottom - bb - box.bottom)};
}, [sel, within]);
const assertInset = (m, label, {bottom = false} = {}) => {
  assert.ok(m && !m.err, `${label}: ${m?.err ?? 'not rendered'}`);
  assert.ok(m.left >= MIN, `${label}: text is ${m.left}px from the panel's left border (need ${MIN})`);
  assert.ok(m.right >= MIN - 1, `${label}: text is ${m.right}px from the panel's right border (need ${MIN})`);
  if (bottom) assert.ok(m.bottom >= MIN, `${label}: text is ${m.bottom}px from the panel's bottom border (need ${MIN})`);
};
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const memEmpty = t => fake(t.page).route(['GET /api/memory/graph', 'GET /api/memory/stats'], r => {
  const p = new URL(r.request().url()).pathname;
  if (p.endsWith('/graph')) return json(r, {nodes: [], edges: []});
  if (p.endsWith('/stats')) return json(r, {total: 0, active: 0, superseded: 0, retracted: 0, links: 0, by_kind: {}, by_scope: {}});
  if (p.includes('/dream')) return json(r, []);
  return json(r, []);
});

module.exports = suite('m723', [
  {name: 'm723 memory: the empty Memory map ("No memory yet") is inset from the panel borders on every side', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    memEmpty(t); await t.open({view: 'memory'}); const e = t.page.locator('.mem-main [data-empty]'); await e.waitFor();
    assert.equal((await e.locator('h3').innerText()).trim(), 'No memory yet');
    assertInset(await inset(t, '[data-empty] h3', '.mem-main'), 'heading');
    assertInset(await inset(t, '[data-empty] p', '.mem-main'), 'text', {bottom: true});
    await noOverflow(t); await e.scrollIntoViewIfNeeded(); await t.shot(`m723-memory-empty-${t.vpName}.png`);
  }},
  {name: 'm723 knowledge and sessions: a placeholder panel with no header ("Select a plan", "Select a session") is inset like a panel body', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'knowledge'}); const k = t.page.locator('.panel > .empty.left', {hasText: 'Select a plan'}); await k.waitFor();
    assertInset(await inset(t, '.panel > .empty.left p'), 'Select a plan', {bottom: true}); await k.scrollIntoViewIfNeeded(); await t.shot(`m723-knowledge-${t.vpName}.png`);
    await t.go('sessions'); const s = t.page.locator('.panel > .empty.left').first();
    if (!(await s.count())) throw new Skip('the sessions view shows a selected session, so there is no placeholder');
    assertInset(await inset(t, '.panel > .empty.left p'), 'Select a session', {bottom: true}); await noOverflow(t);
  }},
  {name: 'm723 providers: the empty Queued work state and the Concurrency fieldset are inset from the panel borders', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fake(t.page).route(['GET /api/queue'], r => json(r, [])); await H.cc(t, 'Providers');
    const q = t.page.locator('[data-queue-empty]'); await q.waitFor(); assertInset(await inset(t, '[data-queue-empty] p'), 'No queued work', {bottom: true});
    await q.scrollIntoViewIfNeeded(); await t.shot(`m723-queue-empty-${t.vpName}.png`);
    if (await t.page.locator('[data-conc-warn]').count()) assertInset(await inset(t, '[data-conc-warn]'), 'Concurrency warning'); // the explanation is an InfoNote popup since M7.25
    await noOverflow(t);
  }},
  {name: 'm723 chat: the Model and Route rows in the model popover (M7.27) keep the panel inset at 1440px and at 360px', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'chat'}); await H.modelPop(t); const row = t.page.locator('[data-chat-route]'); await row.waitFor();
    assertInset(await inset(t, '[data-model-pop] .c-lab .eyebrow'), 'Model label'); assertInset(await inset(t, '[data-chat-route] .eyebrow'), 'Route label');
    const note = t.page.locator('[data-chat-route] > p').first(); if (await note.count()) assertInset(await inset(t, '[data-chat-route] > p'), 'Route note');
    await row.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m723-chat-route-${t.vpName}.png`);
  }}
]);
