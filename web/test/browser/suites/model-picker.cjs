// The closed controls that show a chosen model: the model name is first and in full, the provider gives way first, and the complete text is in
// the accessible name and the tooltip. 528px is the web view of an Android phone with a small display size.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const MAX = 'gpt-5.6-codex-max', LOCAL = 'huggingface-co/unsloth/Qwen3-Coder-Next-80B-A3B-Instruct-GGUF-Q4_K_M';
const row = (id, name, model, models) => ({id, name, kind: 'hosted', enabled: true, protocol: 'openai', endpoint: 'https://c.example/v1', auth: {type: 'none'}, model, models, context_windows: {[model]: 272000}});
const PROVIDERS = [row('prv-sub', 'Codex (ChatGPT subscription)', MAX, [MAX]), row('prv-api', 'Codex (API key)', MAX, [MAX]), row('prv-local', 'Workstation llama.cpp', LOCAL, [LOCAL])];
const NAMES = Object.fromEntries(PROVIDERS.map(p => [p.id, p.name]));
const SIZES = [[1440, 900], [1024, 768], [528, 950], [390, 844], [360, 800]];
const spec = {viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};

async function open(t, [width, height], id, running = true) {
  await t.page.setViewportSize({width, height});
  const s = H.SESS('ses-model', 'Model review'); H.fakeChat(t, {sessions: [s], transcript: {[s.id]: [{at: s.created_at, role: 'user', text: 'Check the host.'}]}});
  const F = controller(t.page, 'model-picker');
  await F.route(['GET /api/providers'], r => json(r, PROVIDERS)); await F.route(['GET /api/model-routes'], r => json(r, []));
  await F.route(['GET /api/context'], r => json(r, {scope: 'chat', scope_id: 'x', model: MAX, tokens: 11000, window: 272000, estimated: false, compactions: 0, recorded_at: s.created_at}), {url: /\/api\/context\?/});
  await F.route(['GET /api/projects/{id}/spending/chat', 'GET /api/sessions/{id}/spending'], r => json(r, {spend: {known_usd: 0, priced_calls: 0, unpriced_calls: 3}}));
  await F.route(['GET /api/sessions/{session}/injections'], r => json(r, []));
  await H.chatOpen(t); if (running) { await H.pick(t, 'Record in session', /Model review/); await t.page.locator('[data-stop]').waitFor(); }
  await H.openCombo(t, 'Model for this chat'); await t.page.locator('ul[role=listbox] [role=option]').nth(PROVIDERS.findIndex(p => p.id === id)).click(); await t.page.keyboard.press('Escape');
  await t.page.locator('[data-model-pop]').waitFor({state: 'hidden'}); await t.page.waitForTimeout(150);
}
// What a reader sees of a text inside the label: its glyph boxes, cut by the boxes that clip them.
const seen = (t, text) => t.page.locator('[data-picker-label]').evaluate((label, text) => {
  const w = document.createTreeWalker(label, NodeFilter.SHOW_TEXT);
  for (let n; (n = w.nextNode());) {
    const i = n.data.indexOf(text); if (i < 0) continue;
    const range = document.createRange(); range.setStart(n, i); range.setEnd(n, i + text.length); const r = range.getBoundingClientRect();
    let left = r.left, right = r.right, top = r.top, bottom = r.bottom, cut = false;
    for (let e = n.parentElement; e; e = e.parentElement) { const b = e.getBoundingClientRect(); if (getComputedStyle(e).overflowX !== 'visible') { left = Math.max(left, b.left); right = Math.min(right, b.right); top = Math.max(top, b.top); bottom = Math.min(bottom, b.bottom); cut ||= e.scrollWidth > e.clientWidth && getComputedStyle(e).textOverflow === 'ellipsis' && e.contains(n) && r.right > b.right + 0.6; } if (e === label) break; }
    return {left: r.left, share: r.width ? Math.max(0, right - left) / r.width : 0, visible: bottom - top > r.height / 2 && right > left, cut};
  }
  return null;
}, text);

module.exports = suite('model-picker', [
  ...SIZES.flatMap(size => ['prv-sub', 'prv-local'].map(id => ({...spec, viewports: [size[0] > 760 ? 'desktop' : 'mobile'], name: `model-picker ${size[0]}px ${id}: the closed picker shows the model first and in full; the provider gives way`, fn: async t => {
    await open(t, size, id); const p = PROVIDERS.find(x => x.id === id), btn = t.page.getByRole('button', {name: /^Model: /});
    await t.shot(`model-${size[0]}-${id}.png`);
    const m = await seen(t, p.model); assert.ok(m, 'the model name is not one text of the label');
    const text = await t.page.locator('[data-picker-label]').textContent(); assert.ok(text.trim().startsWith(p.model), `the label starts with ${text}`);
    // Only the long local ID on the smallest widths may be cut, and only when the provider is gone.
    if (id === 'prv-sub' || size[0] > 760) assert.ok(m.visible && !m.cut && m.share > 0.99, `the model name is cut: ${JSON.stringify(m)}`);
    else if (m.cut) { const q = await seen(t, p.name); assert.ok(!q?.visible, 'the provider takes room while the model name is cut'); }
    for (const v of [await btn.getAttribute('aria-label'), await btn.getAttribute('title')]) { assert.ok(v.includes(p.model) && v.includes(p.name), 'the complete name is missing: ' + v); }
    assert.ok((await btn.getAttribute('aria-label')).includes(`${p.name} \u00b7 ${p.model}`));
    assert.equal(await t.page.locator('[data-composer-line] .cpop-btn').first().evaluate(b => b.getAttribute('aria-label').startsWith('Model: ')), true, 'the model is not at the start of the line');
    const g = await t.page.evaluate(() => { const bar = document.querySelector('[data-composer-line]').getBoundingClientRect(); return {over: document.documentElement.scrollWidth - innerWidth, out: [...document.querySelectorAll('[data-composer-toolbar] button')].filter(b => b.offsetParent && (b.getBoundingClientRect().right > bar.right + 0.5 || b.getBoundingClientRect().left < bar.left - 0.5)).map(b => b.textContent)}; });
    assert.ok(g.over <= 0, 'the page overflows'); assert.deepEqual(g.out, []);
  }}))),
  {...spec, name: 'model-picker 1440px: two providers with the same model stay apart in the closed picker and in the open list at every width', fn: async t => {
    for (const id of ['prv-sub', 'prv-api']) { await open(t, SIZES[0], id, false); const q = await seen(t, NAMES[id]); assert.ok(q?.visible && q.share > 0.99 && !q.cut, `${NAMES[id]} is cut with free space in the row`); await t.shot(`model-1440-same-${id}.png`); }
    for (const size of SIZES) {
      await t.page.setViewportSize({width: size[0], height: size[1]}); await t.page.waitForTimeout(200); await H.openCombo(t, 'Model for this chat');
      const bad = await t.page.locator('ul[role=listbox] [role=option]').evaluateAll((es, names) => es.map((e, i) => ({t: e.textContent, i, cut: [...e.querySelectorAll('*')].some(x => x.textContent.includes(names[i]) && getComputedStyle(x).textOverflow === 'ellipsis' && x.scrollWidth > x.clientWidth)})).filter(x => !x.t.includes(names[x.i]) || x.cut), PROVIDERS.map(p => p.name));
      assert.deepEqual(bad, [], `the open list at ${size[0]}px hides a provider`); await t.shot(`model-${size[0]}-list.png`);
      const field = t.combo('Model for this chat'); assert.ok((await field.getAttribute('title') ?? '').includes(NAMES['prv-api'])); await t.page.keyboard.press('Escape'); await t.page.keyboard.press('Escape');
    }
  }},
  {...spec, viewports: ['mobile'], name: 'model-picker 360px: the agent model field starts with the model and has the complete name in its tooltip', fn: async t => {
    await t.page.setViewportSize({width: 360, height: 800}); await H.agentAuth(t, 'admin'); H.fakeAgents(t, {globals: [{name: 'auditor', soul_md: '', system_prompt: 'x', model: `prv-sub/${MAX}`, tool_allow: [], scope: 'global'}]});
    const F = controller(t.page, 'model-picker'); await F.route(['GET /api/providers'], r => json(r, PROVIDERS)); await F.route(['GET /api/model-routes'], r => json(r, []));
    await H.cc(t, 'Agents'); await t.page.getByRole('button', {name: 'Edit global agent auditor'}).click();
    const field = t.combo('Agent model'); await field.waitFor(); await field.scrollIntoViewIfNeeded(); await t.shot('model-360-agent.png');
    assert.equal(await field.inputValue(), `${MAX} \u00b7 ${NAMES['prv-sub']}`); assert.equal(await field.getAttribute('title'), `${MAX} \u00b7 ${NAMES['prv-sub']}`);
  }}
]);
