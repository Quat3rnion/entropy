// M7.13: the Memory view (map, list, filters, recall, chains, entry and link management), provider live tests and discovered models, and the removed chat note.
// The controller is MOCKED with a small stateful fake (page.route) so the read-only pass writes nothing and the suite also runs on a controller without linked
// memory. WRITE tests use the real endpoints of a SCRATCH controller built from 10dbef5 or later (skipped when GET /api/memory/stats answers 404).
const {suite, assert, BASE, getJson, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'memory');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {fakeAgents, fakeProviders, fakeChat, PV, composer, conv, chatOpen, send, cc, pick, openCombo} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const at = '2026-11-20T10:00:00Z', later = '2026-11-28T09:30:00Z';
const ID = n => `mem-0000000${n}-aaaa-4bbb-8ccc-00000000000${n}`;
const P = t => t.data.projectId;
const PN = t => t.data.projects.find(p => p.id === t.data.projectId).name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

function entry(n, o = {}) {
  return {id: ID(n), title: 'Entry ' + n, body: 'Body of entry ' + n, kind: 'fact', scope: {type: 'global'}, tags: [], source: '', evidence: [], salience: 0.5, confidence: 0.6, status: 'active', superseded_by: null, pinned: false,
    access_count: 0, created_at: at, updated_at: at, last_accessed: null, ...o};
}
const L = (a, b, kind, weight = 0.5, note = '') => ({from: ID(a), to: ID(b), kind, weight, note, created_at: at});
const EVIL = '## Heading\n\n**bold** text\n\n<script>window.__memPwned = 1</script><img src=x onerror="window.__memPwned = 2">\n\n[bad](javascript:window.__memPwned=3)';
function fixture(t) {
  const p = P(t);
  return {
    nodes: [
      entry(1, {title: 'Deploys happen on Tuesdays', kind: 'fact', scope: {type: 'project', id: p}, tags: ['deploy', 'ops'], salience: 0.8, confidence: 0.9, pinned: true, access_count: 4, last_accessed: later, source: 'session:ses-1111',
        evidence: [{quote: 'Release calendar says Tuesday 10:00 UTC.', source: 'card:card-2222'}, {quote: 'The operator confirmed it in chat. Token API_TOKEN=hunter2hunter2 was pasted.', source: 'session:ses-1111'}]}),
      entry(2, {title: 'Freeze window starts Friday', kind: 'decision', tags: ['deploy'], salience: 0.6, confidence: 0.8}),
      entry(3, {title: 'Rollback needs the previous image', kind: 'fact', scope: {type: 'project', id: p}, tags: ['ops'], salience: 0.7}),
      entry(4, {title: 'Operator prefers short summaries', kind: 'preference', scope: {type: 'agent', id: 'orchestrator'}, tags: ['style'], salience: 0.4, confidence: 0.95}),
      entry(5, {title: 'Old rule: deploy on Mondays', kind: 'fact', scope: {type: 'project', id: p}, status: 'superseded', superseded_by: ID(1), tags: ['deploy']}),
      entry(6, {title: 'Wrong: deploys are daily', kind: 'opinion', status: 'retracted', confidence: 0.2}),
      entry(7, {title: 'Ship notes template lives in docs', kind: 'reference', tags: ['docs']}),
      entry(8, {title: 'Promised the audit by Friday', kind: 'commitment', scope: {type: 'project', id: p}, tags: ['ops', 'audit'], body: EVIL})
    ],
    edges: [L(2, 1, 'precedes', 0.9, 'freeze comes first'), L(1, 3, 'supports', 0.8), L(3, 1, 'depends_on', 0.5), L(8, 3, 'derives_from', 0.7), L(1, 6, 'contradicts', 0.6), L(1, 5, 'supersedes', 0.9), L(1, 7, 'depends_on', 0.4), L(7, 4, 'relates_to', 0.3)]
  };
}

// A small faithful stand-in for the controller: filters like graph(), chain traversal over chain kinds in either direction, and the writes.
function fakeMemory(t, seed, {status = 200, failWrite = '', failRecall = '', failChain = '', statsStatus = 200} = {}) {
  const st = {nodes: JSON.parse(JSON.stringify(seed.nodes)), edges: JSON.parse(JSON.stringify(seed.edges)), gets: [], writes: [], failWrite, n: 100};
  const CHAIN = new Set(['relates_to', 'supports', 'derives_from', 'precedes']);
  const byId = id => st.nodes.find(n => n.id === id);
  const scopeMatch = (s, q) => { if (!q) return true; const [k, ...r] = q.split(':'), id = r.join(':'); return k === 'global' ? s.type === 'global' : s.type === k && s.id === id; };
  fake(t.page).route(['GET /api/memory/chain/{id}', 'POST /api/memory/entries', 'DELETE /api/memory/entries/{id}', 'PUT /api/memory/entries/{id}', 'POST /api/memory/entries/{id}/retract', 'GET /api/memory/explain/{id}', 'GET /api/memory/graph', 'POST /api/memory/links', 'POST /api/memory/links/remove', 'GET /api/memory/recall', 'GET /api/memory/stats'], async r => {
    const req = r.request(), m = req.method(), u = new URL(req.url()), path = u.pathname.replace('/api/memory', ''), qs = u.searchParams, body = req.postData() ? JSON.parse(req.postData()) : null;
    if (status !== 200) return json(r, {error: 'not found'}, status);
    if (m === 'GET') st.gets.push(path + u.search); else st.writes.push({m, path, body});
    if (m !== 'GET' && st.failWrite) return json(r, {error: st.failWrite}, 400);
    if (path === '/graph' && m === 'GET') {
      let nodes = st.nodes.filter(n => (qs.get('inactive') === '1' || n.status === 'active') && scopeMatch(n.scope, qs.get('scope')) && (!qs.get('kind') || n.kind === qs.get('kind')) && (!qs.get('tag') || n.tags.includes(qs.get('tag'))));
      const lim = Number(qs.get('limit') || 0); if (lim > 0) nodes = nodes.slice(0, lim); const ids = new Set(nodes.map(n => n.id));
      return json(r, {nodes, edges: st.edges.filter(e => ids.has(e.from) && ids.has(e.to))});
    }
    if (path === '/stats') { if (statsStatus !== 200) return json(r, {error: 'stats are locked'}, statsStatus); const by = f => st.nodes.reduce((a, n) => { const k = f(n); a[k] = (a[k] ?? 0) + 1; return a; }, {});
      return json(r, {total: st.nodes.length, active: st.nodes.filter(n => n.status === 'active').length, retracted: st.nodes.filter(n => n.status === 'retracted').length, superseded: st.nodes.filter(n => n.status === 'superseded').length, links: st.edges.length, by_kind: by(n => n.kind), by_scope: by(n => n.scope.type)}); }
    if (path === '/recall') {
      if (failRecall) return json(r, {error: failRecall}, 400); const tokens = (qs.get('q') || '').toLowerCase().split(/[^a-z0-9]+/).filter(x => x.length >= 2);
      const hits = st.nodes.filter(n => n.status === 'active' && scopeMatch(n.scope, qs.get('scope'))).map(n => ({entry: n, score: tokens.filter(k => (n.title + ' ' + n.body).toLowerCase().includes(k)).length / Math.max(1, tokens.length) * n.salience})).filter(h => h.score > 0).sort((a, b) => b.score - a.score).slice(0, Number(qs.get('limit') || 8));
      hits.forEach(h => { byId(h.entry.id).access_count++; }); return json(r, hits);
    }
    let x;
    if ((x = /^\/explain\/(.+)$/.exec(path))) { const e = byId(x[1]); if (!e) return json(r, {error: 'not found'}, 404); const sup = []; let cur = e.superseded_by; while (cur && byId(cur) && !sup.some(s => s.id === cur)) { sup.push(byId(cur)); cur = byId(cur).superseded_by; }
      return json(r, {entry: e, incoming: st.edges.filter(l => l.to === e.id), outgoing: st.edges.filter(l => l.from === e.id), supersession: sup}); }
    if ((x = /^\/chain\/(.+)$/.exec(path))) {
      if (failChain) return json(r, {error: failChain}, 400); const from = x[1], to = qs.get('to'), depth = Number(qs.get('depth') || 4), cap = Number(qs.get('nodes') || 16);
      const adj = id => st.edges.filter(l => CHAIN.has(l.kind) && (l.from === id || l.to === id)).sort((a, b) => b.weight - a.weight);
      const seen = new Set([from]), q = [[from, [from], []]], order = []; let best = null;
      while (q.length) { const [cur, path2, links] = q.shift(); if (to && cur === to) { best = [path2, links]; break; } if (order.length >= cap) break; if (cur !== from && !order.includes(cur)) order.push(cur); if (path2.length - 1 >= depth) continue;
        for (const l of adj(cur)) { const nb = l.from === cur ? l.to : l.from; if (seen.has(nb)) continue; seen.add(nb); q.push([nb, [...path2, nb], [...links, l]]); } }
      if (best) return json(r, {entries: best[0].map(byId), links: best[1]}); const ids = [from, ...order];
      return json(r, {entries: ids.map(byId), links: st.edges.filter(l => (l.from === from || l.to === from) && ids.includes(l.from) && ids.includes(l.to))});
    }
    if (path === '/entries' && m === 'POST') { const e = {...body, id: 'mem-new-' + (++st.n), created_at: new Date().toISOString(), updated_at: new Date().toISOString()}; st.nodes.unshift(e); return json(r, e, 201); }
    if ((x = /^\/entries\/([^/]+)\/retract$/.exec(path))) { byId(x[1]).status = 'retracted'; return json(r, {id: x[1], retracted: true}); }
    if ((x = /^\/entries\/([^/]+)$/.exec(path))) {
      if (m === 'PUT') { const i = st.nodes.findIndex(n => n.id === x[1]); const {expected_updated_at: _, ...sent} = body; st.nodes[i] = {...sent, id: x[1], created_at: st.nodes[i].created_at, access_count: st.nodes[i].access_count}; return json(r, st.nodes[i]); }
      if (m === 'DELETE') { st.nodes = st.nodes.filter(n => n.id !== x[1]); st.edges = st.edges.filter(l => l.from !== x[1] && l.to !== x[1]); return json(r, {id: x[1], deleted: true}); }
    }
    if (path === '/links' && m === 'POST') { const i = st.edges.findIndex(l => l.from === body.from && l.to === body.to && l.kind === body.kind); if (i >= 0) st.edges[i] = {...st.edges[i], weight: body.weight, note: body.note}; else st.edges.push(body); return json(r, body, 201); }
    if (path === '/links/remove') { st.edges = st.edges.filter(l => !(l.from === body.from && l.to === body.to && l.kind === body.kind)); return json(r, {removed: true}); }
    return r.continue();
  });
  return st;
}

async function open(t, opts = {}) {
  const seed = opts.seed ?? fixture(t); const st = fakeMemory(t, seed, opts.fake); await t.open({view: 'memory'}); await t.page.getByRole('heading', {name: 'Agent memory'}).waitFor();
  if (opts.wait !== false) { await t.page.locator('[data-node], [data-empty], [data-graph-error]').first().waitFor({timeout: 8000}); await t.page.waitForTimeout(300); } return st;
}
const node = (t, title) => t.page.locator(`[data-node][data-title="${title}"]`);
const detail = t => t.page.locator('[data-detail]');
const panelTab = (t, name) => t.page.getByRole('tab', {name, exact: true});
const countNodes = t => t.page.locator('[data-node]').count();
const lastGet = (st, re) => [...st.gets].reverse().find(g => re.test(g));
const titles = t => t.page.locator('[data-node]').evaluateAll(es => es.map(e => e.dataset.title).sort());
// 2.04: on a phone the memory filters are behind a disclosure. Open it when it is there and closed.
const moreFilters = t => t.page.locator('[data-memory-more]');
const showFilters = async t => { const b = moreFilters(t); if (await b.count() && await b.getAttribute('aria-expanded') === 'false') await b.click(); };
const inView = (t, sel) => t.page.locator(sel).evaluateAll(nodes => {
  const top = document.querySelector('.chrome').getBoundingClientRect().bottom;
  const bottom = document.querySelector('.foot').getBoundingClientRect().top;
  return nodes.some(node => {
    const el = node.querySelector('.shape') ?? node, r = el.getBoundingClientRect();
    return r.height > 0 && r.top >= top && r.bottom <= bottom && r.left >= 0 && r.right <= innerWidth &&
      node.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
  });
});
async function openEntry(t, title) { await node(t, title).click(); await detail(t).waitFor(); await t.page.locator('[data-detail-title]').waitFor(); }

module.exports = suite('memory', [
  // ================= Navigation and map =================
  {name: 'memory: Memory is in the main navigation after Knowledge, before MCP servers and Plugins (Skills is in Automation, DESIGN.md) and opens from the URL', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const tabs = await t.page.locator('nav[aria-label=Views] [data-view]').evaluateAll(es => es.map(e => e.textContent.trim())); const i = tabs.indexOf('Memory'); assert.ok(i > 0, tabs.join()); assert.equal(tabs[i - 1], 'Knowledge'); assert.deepEqual(tabs.slice(i + 1, i + 3), ['MCP servers', 'Plugins']); assert.ok(tabs.includes('Skills') && tabs.indexOf('Skills') < tabs.indexOf('Knowledge'), 'Skills is listed in Automation, above the Intelligence group: ' + tabs.join()); assert.equal(await t.page.locator('#view-memory').getAttribute('aria-current'), 'page');
    assert.match(t.page.url(), /view=memory/); await t.page.reload(); await t.page.getByRole('heading', {name: 'Agent memory'}).waitFor(); assert.equal(await t.page.locator('#view-memory').getAttribute('aria-current'), 'page'); await noOverflow(t);
  }},
  {name: 'memory map: active entries are nodes, links are arrowed edges coloured and dashed by kind, with a legend; hidden-by-status entries and their links are not drawn', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); assert.deepEqual(await titles(t), ['Deploys happen on Tuesdays', 'Freeze window starts Friday', 'Operator prefers short summaries', 'Promised the audit by Friday', 'Rollback needs the previous image', 'Ship notes template lives in docs']);
    assert.equal(await t.page.locator('[data-edge]').count(), 6); assert.deepEqual(await t.page.locator('[data-edge]').evaluateAll(es => es.map(e => e.dataset.edge).sort()), ['depends_on', 'depends_on', 'derives_from', 'precedes', 'relates_to', 'supports']);
    const style = await t.page.locator('[data-edge=precedes] path').first().evaluate(e => ({marker: e.getAttribute('marker-end'), stroke: getComputedStyle(e).stroke, dash: e.getAttribute('stroke-dasharray')})); assert.match(style.marker, /^url\(#mk-/); assert.notEqual(style.stroke, 'none');
    assert.equal(await t.page.locator('[data-edge=depends_on] path').first().getAttribute('stroke-dasharray'), '2 3'); assert.equal(await t.page.locator('[data-edge=supports] path').first().getAttribute('stroke-dasharray'), null);
    const colors = await t.page.locator('[data-edge] path').evaluateAll(es => Object.fromEntries(es.map(e => [e.parentElement.dataset.edge, getComputedStyle(e).stroke]))); assert.ok(new Set(Object.values(colors)).size >= 4, JSON.stringify(colors));
    assert.equal(await t.page.locator('marker').count(), 8); assert.equal(await t.page.locator('[data-legend]').count(), 8); assert.match(await t.page.locator('.mem-legend').innerText(), /contradicts[\s\S]*supersedes[\s\S]*Letter in a node/);
    assert.equal(await t.page.locator('[data-node][data-status=retracted], [data-node][data-status=superseded]').count(), 0); assert.equal(st.gets.find(g => g.startsWith('/graph')), '/graph?limit=200', 'the map did not read the graph');
    assert.equal(await t.page.getByRole('main').locator('[data-count]').innerText(), '6'); assert.match(await t.page.locator('.mem-main').innerText(), /6 entries and 6 links shown/); await t.shot(`mem-map-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'memory map: nodes carry an accessible name with kind, status, pinned and link count; a glyph names the kind', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const n = node(t, 'Deploys happen on Tuesdays'); assert.equal(await n.getAttribute('aria-label'), 'Deploys happen on Tuesdays. fact, active, pinned. 4 links.'); assert.equal(await n.locator('.glyph').innerHTML(), 'F'); assert.equal(await node(t, 'Freeze window starts Friday').locator('.glyph').innerHTML(), 'D'); assert.equal(await n.locator('.pin').count(), 1);
    assert.equal(await t.page.getByRole('group', {name: /Memory map: 6 entries, 6 links/}).count(), 1);
  }},
  {name: 'memory map: the layout is deterministic: the same data gives the same positions after a reload, whatever order the controller lists it in', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const seed = fixture(t); await open(t, {seed}); const pos = () => t.page.locator('[data-node]').evaluateAll(es => Object.fromEntries(es.map(e => [e.dataset.title, e.getAttribute('transform')]))); const a = await pos(); assert.equal(Object.keys(a).length, 6);
    await t.page.reload(); await t.page.locator('[data-node]').first().waitFor(); await t.page.waitForTimeout(250); assert.deepEqual(await pos(), a, 'positions changed after a reload');
    await fake(t.page).unroute(['GET /api/memory/chain/{id}', 'POST /api/memory/entries', 'DELETE /api/memory/entries/{id}', 'PUT /api/memory/entries/{id}', 'POST /api/memory/entries/{id}/retract', 'GET /api/memory/explain/{id}', 'GET /api/memory/graph', 'POST /api/memory/links', 'POST /api/memory/links/remove', 'GET /api/memory/recall', 'GET /api/memory/stats']); fakeMemory(t, {nodes: [...seed.nodes].reverse(), edges: [...seed.edges].reverse()}); await t.page.reload(); await t.page.locator('[data-node]').first().waitFor(); await t.page.waitForTimeout(250); assert.deepEqual(await pos(), a, 'positions depend on the response order');
    const ps = Object.values(a).map(s => s.match(/translate\(([\d.]+) ([\d.]+)\)/).slice(1).map(Number)); for (let i = 0; i < ps.length; i++) for (let j = i + 1; j < ps.length; j++) assert.ok(Math.abs(ps[i][0] - ps[j][0]) >= 131 || Math.abs(ps[i][1] - ps[j][1]) >= 53, 'two nodes overlap');
  }},
  {name: 'memory map: a node is a single tab stop; arrows move between nodes, Enter opens the detail panel, Escape closes it and returns focus to the node', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); assert.equal(await t.page.locator('[data-node][tabindex="0"]').count(), 1, 'more than one tab stop'); assert.equal(await t.page.locator('[data-node][tabindex="-1"]').count(), 5);
    await t.page.locator('[data-node][tabindex="0"]').focus(); const first = await t.page.evaluate(() => document.activeElement.dataset.node); await t.page.keyboard.press('Home'); const home = await t.page.evaluate(() => document.activeElement.dataset.node); await t.page.keyboard.press('End'); const end = await t.page.evaluate(() => document.activeElement.dataset.node); assert.notEqual(home, end);
    await t.page.keyboard.press('Home'); let moved = false; for (const k of ['ArrowRight', 'ArrowDown', 'ArrowLeft', 'ArrowUp']) { const before = await t.page.evaluate(() => document.activeElement.dataset.node); await t.page.keyboard.press(k); if (await t.page.evaluate(() => document.activeElement.dataset.node) !== before) { moved = true; break; } } assert.ok(moved, 'no arrow key moved the focus'); assert.equal(await t.page.locator('[data-node][tabindex="0"]').count(), 1, 'the tab stop did not follow the focus'); void first;
    const cur = await t.page.evaluate(() => document.activeElement.dataset.node); await t.page.keyboard.press('Enter'); await detail(t).waitFor(); assert.equal(await t.page.locator(`[data-node="${cur}"]`).getAttribute('aria-pressed'), 'true'); assert.equal(await detail(t).getAttribute('data-detail'), cur);
    await t.page.keyboard.press('Escape'); await detail(t).waitFor({state: 'detached'}); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.node), cur, 'focus did not return to the node'); assert.equal(await t.page.locator(`[data-node="${cur}"]`).getAttribute('aria-pressed'), 'false');
    await t.page.keyboard.press('Space'); await detail(t).waitFor();
  }},
  {name: 'memory map: at 360px the map scrolls inside its own container, the page does not overflow, and the details stack below the map', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await noOverflow(t); const m = await t.page.evaluate(() => { const s = document.querySelector('[data-map-scroll]'), r = s.getBoundingClientRect(), svg = s.querySelector('svg'), side = document.querySelector('.mem-side').getBoundingClientRect(), main = document.querySelector('.mem-main').getBoundingClientRect();
      return {right: r.right, scrolls: s.scrollWidth > s.clientWidth + 1, ox: getComputedStyle(s).overflowX, svgW: svg.getBoundingClientRect().width, sideTop: side.top, mainBottom: main.bottom, sideLeft: side.left, mainLeft: main.left}; });
    assert.ok(m.right <= 361, JSON.stringify(m)); assert.ok(['auto', 'scroll'].includes(m.ox)); assert.ok(m.sideTop >= m.mainBottom - 1, 'the panel is not below the map: ' + JSON.stringify(m)); assert.ok(Math.abs(m.sideLeft - m.mainLeft) < 2);
    await openEntry(t, 'Deploys happen on Tuesdays'); await noOverflow(t); await t.page.locator('[data-detail]').scrollIntoViewIfNeeded(); await t.shot('mem-mobile-detail.png'); await t.page.locator('[data-map-scroll]').scrollIntoViewIfNeeded(); await t.shot('mem-mobile-map.png');
  }},
  {name: 'memory list: the same entries as an accessible list with kind, scope, salience and status; a row opens the detail', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await t.page.getByRole('group', {name: 'Display'}).getByRole('button', {name: 'List'}).click(); const rows = t.page.getByRole('list', {name: 'Memory entries'}).locator('[data-entry]'); assert.equal(await rows.count(), 6);
    assert.match(await rows.filter({hasText: 'Deploys happen'}).innerText(), /fact \| project .* \| salience 80% \| deploy, ops[\s\S]*active/); assert.match(await rows.filter({hasText: 'Operator prefers'}).innerText(), /preference \| agent orchestrator/); await rows.filter({hasText: 'Freeze window'}).click(); await detail(t).waitFor(); assert.equal(await t.page.locator('[data-detail-title]').innerText(), 'Freeze window starts Friday');
    assert.equal(await t.page.locator('[data-node]').count(), 0); await t.shot(`mem-list-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'memory stats: totals, kinds and scopes come from /api/memory/stats; a failed read says so', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const s = t.page.locator('[data-stats]'); assert.deepEqual(await Promise.all(['total', 'active', 'superseded', 'retracted', 'links'].map(k => s.locator(`[data-stat=${k}]`).innerText())), ['8', '6', '1', '1', '8']); await t.page.locator('[data-breakdown] summary').click(); const txt = (await t.page.locator('[data-breakdown]').innerText()).replace(/\n/g, ' ').toLowerCase(); for (const w of ['fact 3', 'decision 1', 'in global scope 3', 'in project scope 4', 'in agent scope 1']) assert.ok(txt.includes(w), w + ' | ' + txt);
  }},
  {name: 'memory stats: a failing stats read is an alert and the map still loads', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {fake: {statsStatus: 500}}); assert.match(await t.page.getByRole('alert').filter({hasText: 'Memory totals could not be read'}).innerText(), /stats are locked/); assert.equal(await countNodes(t), 6);
  }},

  // ================= Detail =================
  {name: 'memory detail: provenance evidence, salience and confidence, access count, links in both directions and supersession are shown; the body is sanitised Markdown and secrets are redacted', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await openEntry(t, 'Deploys happen on Tuesdays'); const d = detail(t);
    assert.equal(await d.locator('[data-meter=salience] [role=meter]').getAttribute('aria-valuenow'), '0.8'); assert.match(await d.locator('[data-meter=salience]').innerText(), /Salience\s*80%/); assert.match(await d.locator('[data-meter=confidence]').innerText(), /Confidence\s*90%/);
    assert.match(await d.locator('[data-access]').innerText(), /4 times, last/); assert.equal(await d.locator('[data-pinned]').count(), 1); assert.match(await d.locator('[data-scope]').innerText(), /project/); assert.equal(await d.locator('[data-status]').innerText(), 'active');
    assert.equal(await d.locator('[data-evidence]').count(), 2); assert.match(await d.locator('[data-evidence="0"]').innerText(), /Release calendar says Tuesday 10:00 UTC\.[\s\S]*source[\s\S]*card:card-2222/); assert.ok(!(await d.innerText()).includes('hunter2hunter2'), 'a secret is shown in the evidence'); assert.match(await d.locator('[data-source]').innerText(), /session:ses-1111/);
    const out = d.getByRole('list', {name: 'Outgoing links'}), inc = d.getByRole('list', {name: 'Incoming links'}); assert.equal(await out.locator('[data-link]').count(), 4); assert.equal(await inc.locator('[data-link]').count(), 2);
    assert.deepEqual(await out.locator('[data-link]').evaluateAll(es => es.map(e => e.dataset.link).sort()), ['contradicts', 'depends_on', 'supersedes', 'supports']); assert.match(await inc.innerText(), /Freeze window starts Friday[\s\S]*freeze comes first[\s\S]*Rollback needs the previous image/);
    assert.equal(await out.locator('[data-open-other]').filter({hasText: 'Wrong: deploys are daily'}).count(), 0, 'a retracted entry that is not on the map got a title from nowhere'); assert.match(await out.innerText(), /entry not in the loaded map/);
    assert.equal(await d.locator('[data-no-supersession]').count(), 1); await t.shot(`mem-detail-${t.vpName}.png`);
    await node(t, 'Promised the audit by Friday').click(); await t.page.locator('[data-detail-title]', {hasText: 'Promised'}).waitFor(); assert.equal(await d.locator('[data-body] h4').first().innerText(), 'Heading'); assert.equal(await d.locator('[data-body] script').count(), 0); assert.equal(await t.page.evaluate(() => window.__memPwned ?? 0), 0, 'hostile HTML ran'); assert.equal(await d.locator('[data-body] a[href^="javascript"]').count(), 0);
  }},
  {name: 'memory detail: supersession is shown for a superseded entry and for its replacement; a status filter reveals them', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'All', exact: true}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 8); assert.equal(await t.page.locator('[data-edge]').count(), 8);
    await openEntry(t, 'Old rule: deploy on Mondays'); const s = detail(t).locator('[data-supersession]'); assert.match(await s.innerText(), /Superseded by: Deploys happen on Tuesdays/); assert.equal(await detail(t).locator('[data-status]').innerText(), 'superseded'); assert.equal(await detail(t).getByRole('list', {name: /Superseded by, in order/}).locator('li').count(), 1);
    await s.getByRole('button', {name: 'Deploys happen on Tuesdays'}).click(); await t.page.locator('[data-detail-title]', {hasText: 'Deploys happen'}).waitFor(); assert.equal(await t.page.locator('[data-node][data-title="Deploys happen on Tuesdays"]').getAttribute('aria-pressed'), 'true');
    assert.equal(await t.page.locator('[data-node][data-status=superseded]').count(), 1); assert.equal(await t.page.locator('[data-node][data-status=retracted]').count(), 1); const dash = await t.page.locator('[data-node][data-status=retracted] .shape').evaluate(e => getComputedStyle(e).strokeDasharray); assert.notEqual(dash, 'none'); await t.shot('mem-all-statuses.png');
  }},
  {name: 'memory detail: a link to an entry the map does not hold is named as such and can still be opened', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await openEntry(t, 'Deploys happen on Tuesdays'); await detail(t).getByRole('list', {name: 'Outgoing links'}).locator('[data-open-other]').filter({hasText: 'entry not in the loaded map'}).first().click(); await t.page.waitForFunction(() => /^(Wrong|Old rule)/.test(document.querySelector('[data-detail-title]')?.textContent ?? '')); assert.equal(await detail(t).count(), 1);
  }},
  {name: 'memory detail: a failed explain read is shown in the panel', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await fake(t.page).route(['GET /api/memory/explain/{id}'], r => json(r, {error: 'entry is locked'}, 500), {url: /\/api\/memory\/explain\/.*/}); void st; await node(t, 'Freeze window starts Friday').click(); assert.match(await t.page.locator('.mem-panel .note.bad[role=alert]').innerText(), /could not be read: .*entry is locked/);
  }},

  // ================= Filters =================
  {name: 'memory filters: scope and kind go to the controller as query values, never an empty scope; tag filters; status "all" asks for inactive entries; clear resets', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); assert.ok(!st.gets.some(g => /scope=(&|$)/.test(g)), 'an empty scope was sent'); await showFilters(t); await pick(t, 'Scope', new RegExp('^project ' + PN(t))); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 3); assert.equal(lastGet(st, /^\/graph/), `/graph?scope=project:${P(t)}&limit=200`); assert.deepEqual(await titles(t), ['Deploys happen on Tuesdays', 'Promised the audit by Friday', 'Rollback needs the previous image']);
    await pick(t, 'Kind', /^fact/); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 2); assert.match(lastGet(st, /^\/graph/), /kind=fact/); await pick(t, 'Tag', /^ops/); assert.match(lastGet(st, /^\/graph/), /tag=ops/); assert.equal(await countNodes(t), 2);
    await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'All', exact: true}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 2); assert.match(lastGet(st, /^\/graph/), /inactive=1/);
    await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'Superseded'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 0).catch(() => {}); await t.page.getByRole('button', {name: 'Clear filters'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 6); assert.ok(!/scope=|kind=|tag=|inactive=/.test(lastGet(st, /^\/graph/)), lastGet(st, /^\/graph/)); await t.shot(`mem-filters-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'memory filters: Retracted and Superseded show only those entries; the scope list holds only loaded projects, agents and sessions; an empty result says so', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'Retracted'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 1); assert.deepEqual(await titles(t), ['Wrong: deploys are daily']); assert.equal(await t.page.locator('[data-edge]').count(), 0);
    await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'Superseded'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-node]')?.dataset.status === 'superseded'); await pick(t, 'Kind', /^commitment/); await t.page.locator('[data-empty]').waitFor(); assert.match(await t.page.locator('[data-empty]').innerText(), /No entry matches the filters/);
    await t.page.getByRole('button', {name: 'Clear filters'}).click(); await openCombo(t, 'Scope'); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.equal(o[0], 'global'); assert.ok(o.includes('project ' + t.data.projects.find(p => p.id === P(t)).name), o.join('|')); assert.ok(o.every(x => /^(global|project |agent |session )/.test(x)), o.join('|'));
  }},
  {name: 'memory filters: reaching the load limit is said, with the limit sent to the controller', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await t.page.getByLabel('Load at most').fill('4'); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 4); assert.match(lastGet(st, /^\/graph/), /limit=4/); assert.match(await t.page.locator('[data-limit-hit]').innerText(), /Showing the first 4 entries/);
  }},
  {name: 'memory filters (3.02): returning to a cached map ignores a late layout', needs: ['project'], noWaitRows: true, fn: async t => {
    await t.page.addInitScript(() => {
      window.layouts = [];
      window.Worker = class extends Worker {
        postMessage(data, ...args) {
          if (data.nodes) {
            window.layouts.push(data.nodes.length);
            if (data.nodes.length === 150) {
              window.releaseLayout = () => super.postMessage(data, ...args);
              return;
            }
          }
          super.postMessage(data, ...args);
        }
      };
    });
    await open(t, {seed: {nodes: Array.from({length: 200}, (_, i) => entry(i)), edges: []}});
    const box = t.page.getByLabel('Load at most');
    await box.fill('150');
    await t.page.waitForFunction(() => !!window.releaseLayout);
    await box.fill('200');
    await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 200 && !document.querySelector('[data-layout-busy]'));
    await t.page.evaluate(() => window.releaseLayout());
    await t.page.waitForTimeout(400);
    assert.deepEqual(await t.page.evaluate(() => window.layouts), [200, 150], 'late layout evicted the current map');
    assert.equal(await countNodes(t), 200);
  }},
  {name: 'memory filters (3.02): the load limit is read once typing stops; a value out of range is said and not sent', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); const reads = () => st.gets.filter(g => g.startsWith('/graph')); const before = reads().length; const box = t.page.getByLabel('Load at most');
    assert.equal(await box.evaluate(el => el.validity.valid), true, 'the default 200 must be valid');
    await box.fill(''); await box.pressSequentially('2000', {delay: 60}); await t.page.waitForTimeout(900);
    assert.equal(await box.evaluate(el => el.validity.valid), true, 'the maximum 2000 must be valid');
    assert.deepEqual(reads().slice(before), ['/graph?limit=2000'], 'each keystroke read the graph: ' + reads().slice(before).join(' '));
    await box.fill('0'); await t.page.locator('[data-limit-problem]').waitFor(); assert.match(await t.page.locator('[data-limit-problem]').innerText(), /whole number from 1 to 2000\. The map keeps 2000/); assert.equal(await box.getAttribute('aria-invalid'), 'true'); await t.shot('mem-limit-invalid-desktop.png');
    await box.fill('2500'); await t.page.waitForTimeout(700); assert.equal(reads().length, before + 1, 'an out-of-range limit was sent');
  }},
  {name: '2.04 memory at 360x800: the map comes before the advanced filters; the closed filters say status, scope, limit and count; Clear stays reachable; choices survive reopening', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await t.page.evaluate(() => scrollTo(0, 0));
    assert.ok(await inView(t, '[data-node]'), 'no memory node is on the first phone screen');
    const more = moreFilters(t); assert.equal(await more.count(), 1, 'no filter disclosure at 360px'); assert.equal(await more.getAttribute('aria-expanded'), 'false');
    assert.ok(await t.page.getByRole('group', {name: 'Status'}).isHidden(), 'the advanced filters are open on a phone');
    assert.match(await t.page.locator('[data-memory-scope]').innerText(), /Active · any scope · up to 200/); assert.equal(await more.locator('[data-filter-count]').count(), 0);
    await t.shot('m204-memory-closed-mobile.png');
    await more.focus(); await t.page.keyboard.press('Enter'); assert.equal(await more.getAttribute('aria-expanded'), 'true');
    await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'All', exact: true}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 8);
    await pick(t, 'Kind', /^fact/); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 3); await t.shot('m204-memory-open-mobile.png');
    await more.click(); assert.equal(await more.getAttribute('aria-expanded'), 'false'); assert.equal(await more.locator('[data-filter-count]').innerText(), '2');
    assert.match(await t.page.locator('[data-memory-scope]').innerText(), /All statuses · fact · any scope · up to 200/);
    await more.click(); assert.equal(await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'All', exact: true}).getAttribute('aria-pressed'), 'true', 'the status was lost on reopening');
    assert.equal(await t.combo('Kind').inputValue(), 'fact', 'the kind was lost on reopening'); await more.click();
    const clear = t.page.locator('[data-memory-clear]'); assert.ok(await clear.isVisible(), 'Clear is not reachable while the filters are closed'); await clear.click();
    await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 6); assert.equal(await more.locator('[data-filter-count]').count(), 0); assert.ok(!/kind=|inactive=/.test(lastGet(st, /^\/graph/)));
    await noOverflow(t);
  }},
  {name: '2.04 memory at 360x800: no memory yet is said on the first screen', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {seed: {nodes: [], edges: []}}); await t.page.evaluate(() => scrollTo(0, 0)); assert.ok(await inView(t, '[data-empty] h3'), 'the empty state is below the first screen'); await t.shot('m204-memory-empty-mobile.png');
  }},
  {name: '2.04 memory on a desktop: the filters stay open with no disclosure', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); assert.equal(await moreFilters(t).count(), 0); assert.ok(await t.page.getByRole('group', {name: 'Status'}).isVisible());
  }},
  {name: 'memory: no memory yet, a controller without linked memory (404) and a failed graph read are each said plainly', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {seed: {nodes: [], edges: []}}); assert.match(await t.page.locator('[data-empty]').innerText(), /No memory yet[\s\S]*New entry/); assert.equal(await t.page.locator('[data-stat=total]').innerText(), '0'); assert.equal(await countNodes(t), 0); await noOverflow(t);
  }},
  {name: 'memory: HTTP 404 says this controller has no memory endpoint (a status note, not a crash)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {fake: {status: 404}}); assert.match(await t.page.locator('[data-graph-error]').innerText(), /no memory endpoint \(HTTP 404\)/); assert.equal(await t.page.locator('[data-graph-error]').getAttribute('role'), 'status'); assert.equal(await countNodes(t), 0);
  }},

  // ================= Recall =================
  {name: 'memory recall: opening the view never recalls (recall counts as an access); Recall sends ASCII tokens joined by +, shows ranked results with scores and highlights them on the map', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); assert.ok(!st.gets.some(g => g.startsWith('/recall')), 'the view recalled on load'); await panelTab(t, 'Recall').click(); assert.match(await t.page.locator('.mem-panel').innerText(), /Each recall counts as an access/);
    assert.ok(await t.page.getByRole('button', {name: 'Recall', exact: true}).isDisabled()); await t.page.getByLabel('Recall search').fill('Deploys, Tuesdays!'); await t.page.getByRole('button', {name: 'Recall', exact: true}).click(); await t.page.locator('[data-recall-summary]').waitFor();
    assert.equal(lastGet(st, /^\/recall/), '/recall?q=deploys+tuesdays&limit=8'); assert.match(await t.page.locator('[data-recall-summary]').innerText(), /1 result for deploys tuesdays/); assert.match(await t.page.locator('[data-recall]').first().innerText(), /Deploys happen on Tuesdays[\s\S]*score \d\.\d\d/);
    assert.equal(await t.page.locator('[data-node].hl').count(), 1); assert.equal(await t.page.locator('[data-node].dim').count(), 5); await t.shot(`mem-recall-${t.vpName}.png`); await t.page.locator('[data-recall]').first().click(); await t.page.getByRole('tab', {name: 'Entry', exact: true}).waitFor(); await detail(t).waitFor(); assert.equal(await t.page.locator('[data-detail-title]').innerText(), 'Deploys happen on Tuesdays');
  }},
  {name: 'memory recall: text with no ASCII word cannot be sent; a scope is sent only when chosen; a controller error is shown', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t, {fake: {failRecall: 'recall index is busy'}}); await panelTab(t, 'Recall').click(); await t.page.getByLabel('Recall search').fill('é ? !'); assert.ok(await t.page.getByRole('button', {name: 'Recall', exact: true}).isDisabled()); assert.match(await t.page.locator('.mem-panel').innerText(), /at least two letters or digits/);
    await t.page.getByLabel('Recall search').fill('freeze'); await pick(t, 'Scope (optional)', /^global/); await t.page.getByRole('button', {name: 'Recall', exact: true}).click(); await t.page.locator('[data-recall-error]').waitFor(); assert.match(await t.page.locator('[data-recall-error]').innerText(), /recall index is busy/); assert.equal(lastGet(st, /^\/recall/), '/recall?q=freeze&scope=global&limit=8');
  }},

  // ================= Chains =================
  {name: 'memory chain: start and target come from loaded selects; the ordered path is listed with each link kind, a link followed against its arrow is marked, and the path is highlighted', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await panelTab(t, 'Chain').click(); assert.ok(await t.page.getByRole('button', {name: /Find the chain|List what is in reach/}).isDisabled()); await pick(t, 'Start entry', /Freeze window starts Friday/); await pick(t, 'Target entry (optional)', /Promised the audit by Friday/); await t.page.getByRole('button', {name: 'Find the chain'}).click(); await t.page.locator('[data-chain-path]').waitFor();
    assert.equal(lastGet(st, /^\/chain/), `/chain/${ID(2)}?to=${ID(8)}&depth=4&nodes=16`); assert.deepEqual(await t.page.locator('[data-step]').evaluateAll(es => es.map(e => e.querySelector('.n').textContent + ' ' + e.querySelector('button').textContent)), ['1 Freeze window starts Friday', '2 Deploys happen on Tuesdays', '3 Rollback needs the previous image', '4 Promised the audit by Friday']);
    assert.deepEqual(await t.page.locator('[data-via]').evaluateAll(es => es.map(e => e.dataset.via)), ['precedes', 'supports', 'derives_from']); assert.match(await t.page.locator('[data-via=derives_from]').innerText(), /followed against its arrow/); assert.doesNotMatch(await t.page.locator('[data-via=supports]').innerText(), /against/);
    assert.equal(await t.page.locator('[data-node].hl').count(), 4); assert.equal(await t.page.locator('[data-edge].on').count(), 3); assert.match(await t.page.locator('[data-chain-path]').innerText(), /Path of 4 entries, 3 links/); await t.shot(`mem-chain-${t.vpName}.png`); await noOverflow(t);
    await t.page.locator('[data-step="1"] button').click(); await detail(t).waitFor(); assert.equal(await t.page.locator('[data-detail-title]').innerText(), 'Deploys happen on Tuesdays');
  }},
  {name: 'memory chain: without a target it lists what is in reach (not a path); a target that no chain link reaches says so instead of drawing a path; depth is sent', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await panelTab(t, 'Chain').click(); await pick(t, 'Start entry', /Deploys happen on Tuesdays/); await t.page.getByRole('button', {name: 'List what is in reach'}).click(); await t.page.locator('[data-chain-reach]').waitFor(); assert.match(await t.page.locator('[data-chain-reach]').innerText(), /3 entries are in reach[\s\S]*not one path/); assert.equal(await t.page.locator('[data-via]').count(), 0); assert.equal(lastGet(st, /^\/chain/), `/chain/${ID(1)}?depth=4&nodes=16`);
    assert.ok(await t.page.locator('[data-reach-link]').count() >= 2); await pick(t, 'Target entry (optional)', /Operator prefers short summaries/); await t.page.getByLabel('Depth').fill('1'); await t.page.getByRole('button', {name: 'Find the chain'}).click(); await t.page.locator('[data-chain-nopath]').waitFor(); assert.match(await t.page.locator('[data-chain-nopath]').innerText(), /No chain-forming path from Deploys happen on Tuesdays reaches Operator prefers short summaries within depth 1/); assert.equal(await t.page.locator('[data-chain-path]').count(), 0); assert.match(lastGet(st, /^\/chain/), /depth=1/);
  }},
  {name: 'memory chain: "Chain from here" and "Chain to here" in the detail fill the selects; a controller error is shown', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {fake: {failChain: 'chain walk exceeded its budget'}}); await openEntry(t, 'Freeze window starts Friday'); await detail(t).getByRole('button', {name: 'Chain from here'}).click(); assert.equal(await t.combo('Start entry').inputValue(), 'Freeze window starts Friday'); await node(t, 'Promised the audit by Friday').click(); await detail(t).waitFor(); await detail(t).getByRole('button', {name: 'Chain to here'}).click(); assert.equal(await t.combo('Target entry (optional)').inputValue(), 'Promised the audit by Friday');
    await t.page.getByRole('button', {name: 'Find the chain'}).click(); await t.page.locator('[data-chain-error]').waitFor(); assert.match(await t.page.locator('[data-chain-error]').innerText(), /chain walk exceeded its budget/);
  }},

  // ================= Entry management =================
  {name: 'memory entry: create posts a complete entry with the project chosen from the loaded list; the map and totals are read again; limits block Save', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await t.page.getByRole('button', {name: 'New entry', exact: true}).first().click(); const f = t.page.getByRole('form', {name: 'New memory entry'}); await f.waitFor(); assert.ok(await f.getByRole('button', {name: 'Create entry'}).isDisabled()); assert.match(await f.locator('[data-problem]').innerText(), /Write a title/);
    await f.getByLabel(/^Title/).fill('x'.repeat(61)); await f.getByLabel(/^Memory/).fill('body'); assert.match(await f.locator('[data-problem]').innerText(), /61 characters\. The limit is 60/); assert.match(await f.locator('[data-count=title]').innerText(), /61 of 60/);
    await f.getByLabel(/^Title/).fill('Backups run nightly'); await f.getByLabel(/^Memory/).fill('Backups run at 02:00 and are kept for 14 days.'); await pick(t, 'Kind of memory', /^decision/); await f.getByRole('button', {name: 'project', exact: true}).click(); assert.match(await f.locator('[data-problem]').innerText(), /Choose the project/); await pick(t, 'Project this memory belongs to', new RegExp('^project ' + PN(t)));
    await f.getByLabel(/^Tags/).fill('ops, backups'); await f.getByRole('button', {name: 'Add evidence'}).click(); await f.getByLabel('Quote 1').fill('Seen in the runbook.'); await t.page.evaluate(() => document.querySelector('[aria-label="New memory entry"]').scrollIntoView()); await t.shot(`mem-form-${t.vpName}.png`);
    assert.equal(await f.locator('[data-problem]').count(), 0); const before = st.gets.length; await f.getByRole('button', {name: 'Create entry'}).click(); await t.page.locator('[data-node][data-title="Backups run nightly"]').waitFor(); const w = st.writes.find(x => x.m === 'POST' && x.path === '/entries').body;
    assert.deepEqual({title: w.title, body: w.body, kind: w.kind, scope: w.scope, tags: w.tags, source: w.source, evidence: w.evidence, status: w.status, pinned: w.pinned, id: w.id, superseded_by: w.superseded_by}, {title: 'Backups run nightly', body: 'Backups run at 02:00 and are kept for 14 days.', kind: 'decision', scope: {type: 'project', id: P(t)}, tags: ['ops', 'backups'], source: '', evidence: [{quote: 'Seen in the runbook.', source: ''}], status: 'active', pinned: false, id: '', superseded_by: null});
    assert.equal(w.salience, 0.5); assert.equal(w.confidence, 0.7); assert.ok(st.gets.length > before, 'the map was not read again'); assert.equal(await t.page.locator('[data-stat=total]').innerText(), '9'); assert.match(await t.page.locator('.note.ok').first().innerText(), /Memory Backups run nightly saved/);
  }},
  {name: 'memory entry: the form has no id field; scope owners and sources are selects; a tag the controller cannot filter by gets a warning', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await t.page.getByRole('button', {name: 'New entry', exact: true}).first().click(); const f = t.page.getByRole('form', {name: 'New memory entry'}); await f.waitFor(); await f.getByRole('button', {name: 'agent', exact: true}).click(); await openCombo(t, 'Agent this memory belongs to'); const a = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.ok(a.some(x => /^agent /.test(x)), a.join()); await t.page.keyboard.press('Escape');
    const fields = await f.evaluate(el => [...el.querySelectorAll('input:not([type=checkbox]):not([type=range]):not([type=number]):not([role=combobox]), textarea')].map(e => (e.closest('label')?.textContent ?? e.getAttribute('aria-label') ?? '').replace(/\s+/g, ' ').trim())); assert.ok(fields.length >= 3); assert.ok(fields.every(x => !/\bIDs?\b|identifier|\bkey\b/i.test(x)), fields.join('|'));
    await f.getByLabel(/^Tags/).fill('ok, café'); assert.match(await f.locator('[data-tag-warning]').innerText(), /café cannot be used as a server-side filter/);
  }},
  {name: 'memory entry: edit keeps the status, counters and supersession and sends the changes in a PUT; a controller refusal is shown inside the form', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Deploys happen on Tuesdays'); await detail(t).getByRole('button', {name: 'Edit', exact: true}).click(); const f = t.page.getByRole('form', {name: 'Edit memory entry'}); await f.waitFor(); assert.equal(await f.getByLabel(/^Title/).inputValue(), 'Deploys happen on Tuesdays'); assert.equal(await f.getByLabel(/^Tags/).inputValue(), 'deploy, ops'); assert.equal(await f.locator('[data-evidence-form]').count(), 2); assert.equal(await f.getByLabel('Pinned: recall ranks it higher').isChecked(), true);
    st.failWrite = 'invalid memory: title must be 1 to 60 characters'; await f.getByLabel(/^Title/).fill('Deploys happen on Tuesdays at ten'); await f.getByRole('button', {name: 'Save changes'}).click(); await f.locator('[data-form-error]').waitFor(); assert.match(await f.locator('[data-form-error]').innerText(), /title must be 1 to 60 characters/); assert.equal(await f.count(), 1);
    st.failWrite = ''; await f.getByRole('button', {name: 'Save changes'}).click(); await t.page.waitForFunction(() => !document.querySelector('[aria-label="Edit memory entry"]')); const put = st.writes.filter(x => x.m === 'PUT').at(-1); assert.equal(put.path, '/entries/' + ID(1)); assert.equal(put.body.title, 'Deploys happen on Tuesdays at ten'); assert.equal(put.body.id, ID(1)); assert.equal(put.body.access_count, 4); assert.equal(put.body.status, 'active'); assert.equal(put.body.pinned, true); assert.equal(put.body.evidence.length, 2); assert.equal(put.body.created_at, at);
    await t.page.locator('[data-detail-title]', {hasText: 'at ten'}).waitFor();
  }},
  {name: 'memory entry: retract and delete are two-step; retract keeps the entry, delete removes it and its links; Make active again restores a retracted entry', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Ship notes template lives in docs'); const d = detail(t); await d.getByRole('button', {name: 'Retract', exact: true}).click(); assert.equal(st.writes.length, 0, 'retracted on the first click'); await d.getByRole('button', {name: 'Confirm retract'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-detail] [data-status]')?.textContent.trim() === 'retracted');
    assert.deepEqual(st.writes.map(w => [w.m, w.path, w.body.status, w.body.expected_updated_at]), [['PUT', '/entries/' + ID(7), 'retracted', at]]); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 5); assert.equal(await d.getByRole('button', {name: 'Retract', exact: true}).count(), 0);
    await d.getByRole('button', {name: 'Make active again'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-detail] [data-status]')?.textContent.trim() === 'active'); assert.equal(st.writes.at(-1).m, 'PUT'); assert.equal(st.writes.at(-1).body.status, 'active');
    await d.getByRole('button', {name: 'Delete', exact: true}).click(); assert.equal(st.writes.filter(w => w.m === 'DELETE').length, 0); await d.getByRole('button', {name: 'Confirm delete'}).click(); await d.waitFor({state: 'detached'}); assert.equal(st.writes.at(-1).m, 'DELETE'); assert.equal(st.nodes.some(n => n.id === ID(7)), false); assert.equal(st.edges.some(l => l.from === ID(7) || l.to === ID(7)), false); await t.page.waitForFunction(() => document.querySelectorAll('[data-node]').length === 5); assert.equal(await t.page.locator('[data-stat=total]').innerText(), '7');
  }},
  {name: 'memory entry: a refused retract and a refused delete show the controller error and keep the entry (mocked 400)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {fake: {failWrite: 'memory store is read only'}}); await openEntry(t, 'Freeze window starts Friday'); const d = detail(t); await d.getByRole('button', {name: 'Retract', exact: true}).click(); await d.getByRole('button', {name: 'Confirm retract'}).click(); await d.locator('[data-action-error]').waitFor(); assert.match(await d.locator('[data-action-error]').innerText(), /memory store is read only/); assert.equal(await node(t, 'Freeze window starts Friday').count(), 1);
    await d.getByRole('button', {name: 'Delete', exact: true}).click(); await d.getByRole('button', {name: 'Confirm delete'}).click(); await t.page.waitForTimeout(300); assert.equal(await node(t, 'Freeze window starts Friday').count(), 1); assert.match(await t.page.locator('main .note.bad[role=alert]').first().innerText(), /memory store is read only/);
  }},
  {name: 'memory entry: marking an entry superseded sets its status and the replaced-by field from a loaded select', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Rollback needs the previous image'); await detail(t).locator('summary', {hasText: 'Mark superseded'}).click(); assert.ok(await detail(t).getByRole('button', {name: 'Mark superseded', exact: true}).isDisabled()); await pick(t, 'Replaced by', /Deploys happen on Tuesdays/); await detail(t).getByRole('button', {name: 'Mark superseded', exact: true}).click();
    await t.page.waitForFunction(() => document.querySelector('[data-detail] [data-status]')?.textContent.trim() === 'superseded'); const w = st.writes.at(-1); assert.equal(w.m, 'PUT'); assert.equal(w.body.status, 'superseded'); assert.equal(w.body.superseded_by, ID(1)); assert.match(await detail(t).locator('[data-supersession]').innerText(), /Superseded by: Deploys happen on Tuesdays/);
  }},

  // ================= Link management =================
  {name: 'memory links: add a typed link from the detail with the other entry chosen from the map; direction decides from and to; weight and note are sent; the map shows the new edge', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Operator prefers short summaries'); await detail(t).getByRole('button', {name: 'Add link', exact: true}).click(); const f = detail(t).getByRole('form', {name: 'Add a link'}); await f.waitFor(); assert.ok(await f.getByRole('button', {name: 'Add link'}).isDisabled()); assert.match(await f.locator('[data-problem]').innerText(), /Choose the other entry/);
    await openCombo(t, 'Other entry'); const o = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.split('\n')[0]); assert.equal(o.length, 5); assert.ok(!o.includes('Operator prefers short summaries'), 'the entry can link to itself'); await t.page.keyboard.press('Escape');
    await pick(t, 'Other entry', /Freeze window starts Friday/); await pick(t, 'Link kind', /^contradicts/); await f.getByRole('button', {name: 'The other to this entry'}).click(); await f.getByLabel('Link weight from 0 to 1').fill('0.8'); await f.getByLabel(/^Note/).fill('Opposite habit');
    await t.page.evaluate(() => document.querySelector('[data-link-form]').scrollIntoView()); await t.shot(`mem-link-form-${t.vpName}.png`); await f.getByRole('button', {name: 'Add link'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-edge]').length === 7); const w = st.writes.find(x => x.path === '/links').body;
    assert.deepEqual({from: w.from, to: w.to, kind: w.kind, weight: w.weight, note: w.note}, {from: ID(2), to: ID(4), kind: 'contradicts', weight: 0.8, note: 'Opposite habit'}); assert.match(w.created_at, /^\d{4}-\d\d-\d\dT/); assert.equal(await t.page.locator('[data-edge=contradicts]').count(), 1); await t.page.locator('[data-detail] [data-link=contradicts]').waitFor(); assert.match(await detail(t).locator('[data-link=contradicts]').innerText(), /contradicts[\s\S]*Freeze window starts Friday[\s\S]*weight 0\.8 \| Opposite habit/);
  }},
  {name: 'memory links: adding a link that exists says it will change the weight and note; self links are not offered; a refused link shows the controller error', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Deploys happen on Tuesdays'); await detail(t).getByRole('button', {name: 'Add link', exact: true}).click(); const f = detail(t).getByRole('form', {name: 'Add a link'}); await pick(t, 'Other entry', /Rollback needs the previous image/); await pick(t, 'Link kind', /^supports/); await t.page.waitForTimeout(100);
    assert.match(await f.locator('[data-link-exists]').innerText(), /This link exists \(weight 0\.8\)\. Saving changes its weight and note/); assert.equal(await f.getByRole('button', {name: 'Update link'}).count(), 1); await f.getByLabel('Link weight from 0 to 1').fill('0.3'); st.failWrite = 'invalid memory: both link endpoints must exist'; await f.getByRole('button', {name: 'Update link'}).click(); await detail(t).locator('[data-action-error]').waitFor(); assert.match(await detail(t).locator('[data-action-error]').innerText(), /both link endpoints must exist/);
    st.failWrite = ''; await f.getByRole('button', {name: 'Update link'}).click(); await t.page.waitForFunction(() => document.querySelectorAll('[data-detail-title]').length === 1 && !document.querySelector('[data-link-form]')); assert.equal(st.edges.find(l => l.from === ID(1) && l.to === ID(3) && l.kind === 'supports').weight, 0.3); assert.equal(await t.page.locator('[data-edge]').count(), 6);
  }},
  {name: 'memory links: Remove is two-step, posts {from, to, kind} to links/remove and the edge leaves the map', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t); await openEntry(t, 'Deploys happen on Tuesdays'); const row = detail(t).getByRole('list', {name: 'Outgoing links'}).locator('[data-link=supports]'); await row.getByRole('button', {name: 'Remove'}).click(); assert.equal(st.writes.filter(w => w.path === '/links/remove').length, 0, 'removed on the first click'); await row.getByRole('button', {name: 'Confirm remove'}).click();
    await t.page.waitForFunction(() => document.querySelectorAll('[data-edge]').length === 5); assert.deepEqual(st.writes.at(-1), {m: 'POST', path: '/links/remove', body: {from: ID(1), to: ID(3), kind: 'supports'}}); assert.equal(await t.page.locator('[data-edge=supports]').count(), 0); assert.equal(await detail(t).getByRole('list', {name: 'Outgoing links'}).locator('[data-link=supports]').count(), 0);
  }},

  // ================= Providers: live test and models =================
  {name: 'providers: Test shows the real request outcome: HTTP status, ok or failed, the controller error and the discovered models; a missing credential says no request was sent; an old controller still says configuration check', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const seed = [{...PV[0], models: ['big-1', 'big-2', 'big-3']}, {...PV[1], enabled: true, models: []}, {id: 'prv-3333-cccc', name: 'Old controller provider', kind: 'hosted', model: 'o', endpoint: 'https://o.example/v1', auth: {type: 'env', var: 'O_KEY'}, enabled: true}];
    fakeProviders(t, seed); const answers = {'prv-1111-aaaa': {id: 'prv-1111-aaaa', ok: true, status: 200, auth: {status: 'present'}, models: ['big-1', 'big-2', 'big-3'], error: null}, 'prv-2222-bbbb': {id: 'prv-2222-bbbb', ok: false, status: 401, auth: {status: 'present'}, models: [], error: 'upstream said: invalid api key sk-live-0123456789abcdefghij'}};
    await fake(t.page).route(['POST /api/providers/{id}/test'], r => { const id = r.request().url().split('/').slice(-2)[0]; const a = answers[id]; return a ? json(r, a) : json(r, {id, ok: true, auth: {status: 'present'}}); }); await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(2).waitFor();
    await t.page.getByRole('button', {name: 'Test provider Stored key provider'}).click(); const ok = t.page.locator('[data-test="prv-1111-aaaa"]'); await ok.waitFor(); assert.equal(await ok.getAttribute('data-live'), 'yes'); assert.equal(await ok.locator('[data-test-status]').textContent(), 'HTTP 200'); assert.equal(await ok.locator('[data-test-ok]').textContent(), 'ok'); assert.match(await ok.locator('[data-test-models]').innerText(), /3 models discovered/); await ok.locator('summary', {hasText: 'Show the models'}).click(); assert.deepEqual(await ok.locator('.mem-models li').allInnerTexts(), ['big-1', 'big-2', 'big-3']); assert.ok(await ok.evaluate(e => e.classList.contains('ok')));
    await t.page.getByRole('button', {name: 'Test provider Env provider'}).click(); const bad = t.page.locator('[data-test="prv-2222-bbbb"]'); await bad.waitFor(); assert.equal(await bad.locator('[data-test-status]').textContent(), 'HTTP 401'); assert.equal(await bad.locator('[data-test-ok]').textContent(), 'failed'); assert.match(await bad.locator('[data-test-error]').innerText(), /Reason: upstream said: invalid api key/); assert.ok(!(await bad.innerText()).includes('sk-live-0123456789abcdefghij'), 'a key is shown'); assert.ok(await bad.evaluate(e => e.classList.contains('bad'))); assert.match(await bad.locator('[data-test-models]').innerText(), /No models were listed/);
    await t.page.getByRole('button', {name: 'Test provider Old controller provider'}).click(); const old = t.page.locator('[data-test="prv-3333-cccc"]'); await old.waitFor(); assert.equal(await old.getAttribute('data-live'), 'no'); assert.match(await old.innerText(), /Configuration check:[\s\S]*no request was sent to the model/); await t.shot(`mem-provider-test-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'providers: a test that sent no request (status 0) shows the controller reason and no HTTP status; a refused test call is an alert', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeProviders(t, [{...PV[0], models: []}, {...PV[1], models: []}]); await fake(t.page).route(['POST /api/providers/{id}/test'], r => json(r, {id: 'prv-1111-aaaa', ok: false, status: 0, auth: {status: 'missing', source: 'env:MAIN_KEY'}, models: [], error: 'no credential available from Stored key provider'}), {url: /\/api\/providers\/prv-1111-aaaa\/test$/}); await fake(t.page).route(['POST /api/providers/{id}/test'], r => json(r, {error: 'provider test is busy'}, 503), {url: /\/api\/providers\/prv-2222-bbbb\/test$/});
    await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); await t.page.getByRole('button', {name: 'Test provider Stored key provider'}).click(); const n = t.page.locator('[data-test="prv-1111-aaaa"]'); await n.waitFor(); assert.equal(await n.locator('[data-test-status]').textContent(), 'no HTTP response'); assert.match(await n.innerText(), /No request was sent[\s\S]*no credential available from Stored key provider/);
    await t.page.getByRole('button', {name: 'Test provider Env provider'}).click(); await t.page.locator('.note.bad[role=alert]').filter({hasText: 'Test failed'}).waitFor(); const tf = t.page.locator('.note.bad[role=alert]').filter({hasText: 'Test failed'}); assert.match(await tf.innerText(), /Test failed\. provider test is busy/); assert.match(await tf.locator('details').textContent(), /answered HTTP 503/);
  }},
  {name: 'providers: Refresh models asks the endpoint, shows HTTP status and the count, reads the list again and the card lists the models; a failed refresh shows the error', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, [{...PV[0], models: []}, {...PV[1], models: []}]); const calls = []; let found = ['m-a', 'm-b'];
    await fake(t.page).route(['POST /api/providers/{id}/models/refresh'], r => { const id = r.request().url().split('/').slice(-3)[0]; calls.push(id); if (id === 'prv-2222-bbbb') return json(r, {id, ok: false, status: 404, models: [], error: 'endpoint has no /v1/models'}); const p = st.list.find(x => x.id === id); p.models = found; return json(r, {id, ok: true, status: 200, models: found, error: null}); });
    await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); assert.match(await t.page.locator('[data-provider="prv-1111-aaaa"] [data-models-line]').innerText(), /none discovered yet/);
    await t.page.getByRole('button', {name: 'Refresh the models of Stored key provider'}).click(); const n = t.page.locator('[data-refresh="prv-1111-aaaa"]'); await n.waitFor(); assert.match(await n.innerText(), /Model refresh worked\. 2 models found/); assert.match(await n.locator('details').textContent(), /HTTP 200/); assert.deepEqual(calls, ['prv-1111-aaaa']); await t.page.locator('[data-provider="prv-1111-aaaa"] [data-models-line] summary').waitFor(); assert.match(await t.page.locator('[data-provider="prv-1111-aaaa"] [data-models-line]').innerText(), /2 discovered/);
    await t.page.getByRole('button', {name: 'Refresh the models of Env provider'}).click(); const bad = t.page.locator('[data-refresh="prv-2222-bbbb"]'); await bad.waitFor(); assert.match(await bad.innerText(), /Model refresh failed\.[\s\S]*endpoint has no \/v1\/models/); assert.match(await bad.locator('details').textContent(), /HTTP 404/); assert.ok(await bad.evaluate(e => e.classList.contains('bad'))); await t.shot(`mem-provider-refresh-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'providers: editing a provider with discovered models offers them as a select (with the saved model kept), a Refresh button and a way to type another name; a new provider reports how many models were discovered', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, [{...PV[0], models: ['big-1', 'big-2']}, {...PV[1], models: []}]); await fake(t.page).route(['GET /api/providers', 'POST /api/providers'], async (r, req) => { if (r.request().method() !== 'POST') return r.fallback(); const b = JSON.parse(r.request().postData()); const rec = {id: 'prv-4444-dddd', enabled: true, ...b, auth: b.auth.type === 'inline' ? {type: 'inline', secret: {algorithm: 'AES-256-GCM', nonce: 'n', ciphertext: 'c'}} : b.auth, models: ['disc-1', 'disc-2', 'disc-3']}; st.list.push(rec); st.calls.push({m: 'POST', path: '/providers', body: b}); void req; return json(r, rec, 201); });
    await cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(1).waitFor(); await t.page.getByRole('button', {name: 'Edit provider Stored key provider'}).click(); const f = t.page.locator('#pv-form'); await f.waitFor(); assert.equal(await t.combo('Model (discovered from the endpoint)').inputValue(), 'big-1'); await openCombo(t, 'Model (discovered from the endpoint)'); assert.deepEqual((await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.trim()), ['big-1', 'big-2']); await t.page.locator('ul[role=listbox]').getByRole('option', {name: 'big-2'}).click();
    assert.equal(await f.getByRole('button', {name: 'Refresh models'}).count(), 1); await f.getByRole('button', {name: 'Type a model name instead'}).click(); assert.equal(await f.getByLabel('Model (required)', {exact: true}).inputValue(), 'big-2'); await f.getByRole('button', {name: 'Choose from the discovered models'}).click(); await t.shot('mem-provider-edit.png'); await f.getByRole('button', {name: 'Cancel'}).click();
    await H.addProvider(t, 'custom'); await f.waitFor(); await f.getByLabel('Name (required)', {exact: true}).fill('Fresh'); await f.getByLabel(/^Endpoint/).fill('https://fresh.example/v1'); await f.getByLabel('Model (required)', {exact: true}).fill('typed-model'); await f.getByRole('button', {name: 'Environment variable'}).click(); await f.getByLabel(/Environment variable NAME/).fill('FRESH_KEY'); await f.getByRole('button', {name: 'Create provider'}).click();
    await t.page.locator('.note.ok', {hasText: 'Provider created.'}).waitFor(); assert.match(await t.page.locator('.note.ok', {hasText: 'Provider created.'}).innerText(), /3 models were discovered/);
  }},
  {name: 'providers: a new provider whose endpoint lists no models says so and keeps the typed model', viewports: ['desktop'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeProviders(t, [{...PV[0], models: []}]); await fake(t.page).route(['GET /api/providers', 'POST /api/providers'], async r => { if (r.request().method() !== 'POST') return r.fallback(); const b = JSON.parse(r.request().postData()); const rec = {id: 'prv-5555-eeee', enabled: true, ...b, models: []}; st.list.push(rec); return json(r, rec, 201); });
    await cc(t, 'Providers'); await t.page.locator('[data-provider]').first().waitFor(); await H.addProvider(t, 'custom'); const f = t.page.locator('#pv-form'); await f.getByLabel('Name (required)', {exact: true}).fill('Quiet'); await f.getByLabel(/^Endpoint/).fill('https://quiet.example/v1'); await f.getByLabel('Model (required)', {exact: true}).fill('typed'); await f.getByRole('button', {name: 'None'}).click(); await f.getByRole('button', {name: 'Create provider'}).click();
    assert.match(await t.page.locator('.note.ok', {hasText: 'Provider created.'}).innerText(), /No models were discovered; the endpoint may not list them, so the model you chose is used/);
  }},
  {name: 'model routes: the model select lists the discovered models of the chosen provider; Refresh models posts for that provider, shows the result and reloads the list', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const prov = [{id: 'prv-1111-aaaa', name: 'Main OpenAI', kind: 'hosted', protocol: 'openai', model: 'big-1', models: ['big-1', 'big-9'], endpoint: 'https://api.example/v1', auth: {type: 'env', var: 'MAIN_KEY'}, enabled: true}]; let list = prov;
    await fake(t.page).route(['GET /api/model-routes'], r => json(r, [])); await fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], r => { const u = new URL(r.request().url()); return /\/auth$/.test(u.pathname) ? json(r, {status: 'present'}) : json(r, list); });
    const calls = []; await fake(t.page).route(['POST /api/providers/{id}/models/refresh'], r => { calls.push(r.request().url().split('/').slice(-3)[0]); list = [{...prov[0], models: ['big-1', 'big-9', 'big-10']}]; return json(r, {id: 'prv-1111-aaaa', ok: true, status: 200, models: ['big-1', 'big-9', 'big-10'], error: null}); });
    fakeAgents(t, {globals: [], projects: {}}); await cc(t, 'Agents'); await t.page.locator('section[aria-labelledby=mr-h]').waitFor(); await t.page.waitForTimeout(300); await t.page.getByRole('button', {name: 'Add model route'}).click(); const f = t.page.locator('#mr-form'); await pick(t, 'Agent this route is for', /orchestrator/); await pick(t, 'Primary provider', /Main OpenAI/);
    await openCombo(t, 'Primary model'); const m = (await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts()).map(x => x.replace(/\s+/g, ' ').trim()); assert.deepEqual(m, ['big-1 the model of this provider record', 'big-9 discovered from the provider endpoint']); await t.page.keyboard.press('Escape'); assert.match(await f.locator('[data-model-count]').first().innerText(), /2 discovered/);
    await f.getByRole('button', {name: 'Refresh the models of Main OpenAI'}).first().click(); await f.locator('[data-refresh-note]').first().waitFor(); assert.match(await f.locator('[data-refresh-note]').first().innerText(), /HTTP 200: 3 models found/); assert.deepEqual(calls, ['prv-1111-aaaa']); await openCombo(t, 'Primary model'); assert.equal(await t.page.locator('ul[role=listbox] > li[role=option]').count(), 3); await t.page.keyboard.press('Escape'); await t.shot('mem-route-models.png');
  }},

  // ================= Chat note =================
  {name: 'chat: the "The controller handles every message" note is gone, on an empty chat and after a message', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {skills: []}); await chatOpen(t); assert.equal(await t.page.getByText(/controller handles every message/i).count(), 0); assert.doesNotMatch(await t.page.locator('main').innerText(), /handles every message|applies the actions itself/); assert.equal(await t.page.locator('.note.info.slim').count(), 0);
    await send(t, 'hello'); await conv(t).locator('.msg').first().waitFor(); assert.equal(await t.page.getByText(/controller handles every message/i).count(), 0); await t.shot(`mem-chat-${t.vpName}.png`); await noOverflow(t);
  }},

  // ================= Real controller =================
  {name: 'WRITE memory on the real controller: create linked entries through the UI, see them on the map, walk a chain, recall counts an access, retract, remove a link and delete', writes: true, needs: ['project', 'memory'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const call = async (m, p, b) => { const r = await fetch(BASE + 'api' + p, {method: m, headers: {'Content-Type': 'application/json'}, body: b ? JSON.stringify(b) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
    const tag = 'm713' + Date.now().toString(36); const names = [`${tag} alpha`, `${tag} beta`, `${tag} gamma`];
    await t.open({view: 'memory'}); await t.page.getByRole('heading', {name: 'Agent memory'}).waitFor(); await t.page.waitForTimeout(400);
    for (const [i, name] of names.entries()) { await t.page.getByRole('button', {name: 'New entry', exact: true}).first().click(); const f = t.page.getByRole('form', {name: 'New memory entry'}); await f.getByLabel(/^Title/).fill(name); await f.getByLabel(/^Memory/).fill(`Real entry ${i} with the words zebra${tag} for recall.`); await f.getByLabel(/^Tags/).fill(tag); await f.getByRole('button', {name: 'Create entry'}).click(); await t.page.locator(`[data-node][data-title="${name}"]`).waitFor(); }
    const graph = (await call('GET', `/memory/graph?tag=${tag}`)).body; assert.equal(graph.nodes.length, 3); const by = Object.fromEntries(graph.nodes.map(n => [n.title, n])); const [a, b, c] = names.map(n => by[n]); assert.ok(a.id.startsWith('mem-')); assert.deepEqual(a.scope, {type: 'global'}); assert.equal(a.status, 'active');
    const link = async (x, y, kind) => { await t.page.locator(`[data-node][data-title="${x.title}"]`).click(); await t.page.locator('[data-detail-title]', {hasText: x.title}).waitFor(); await t.page.locator('[data-detail]').getByRole('button', {name: 'Add link', exact: true}).click(); const f = t.page.getByRole('form', {name: 'Add a link'}); await pick(t, 'Other entry', new RegExp(y.title)); await pick(t, 'Link kind', new RegExp('^' + kind.replace('_', ' '))); await f.getByRole('button', {name: 'Add link'}).click(); await t.page.waitForFunction(() => !document.querySelector('[data-link-form]')); };
    await link(a, b, 'precedes'); await link(b, c, 'supports'); const g2 = (await call('GET', `/memory/graph?tag=${tag}`)).body; assert.equal(g2.edges.length, 2); assert.ok(g2.edges.some(e => e.from === a.id && e.to === b.id && e.kind === 'precedes'));
    for (const [from, to, kind] of [[a.id, b.id, 'precedes'], [b.id, c.id, 'supports']]) {
      await t.page.locator(`[data-edge="${kind}"][data-from="${from}"][data-to="${to}"]`).waitFor({state: 'attached'});
    }
    await panelTab(t, 'Chain').click(); await pick(t, 'Start entry', new RegExp(a.title)); await pick(t, 'Target entry (optional)', new RegExp(c.title)); await t.page.getByRole('button', {name: 'Find the chain'}).click(); await t.page.locator('[data-chain-path]').waitFor(); assert.deepEqual(await t.page.locator('[data-step] button').allInnerTexts(), names); assert.deepEqual(await t.page.locator('[data-via]').evaluateAll(es => es.map(e => e.dataset.via)), ['precedes', 'supports']); await t.shot('mem-real-chain.png');
    const before = (await call('GET', '/memory/explain/' + b.id)).body.entry.access_count; await panelTab(t, 'Recall').click(); await t.page.getByLabel('Recall search').fill('zebra' + tag); await t.page.getByRole('button', {name: 'Recall', exact: true}).click(); await t.page.locator('[data-recall-summary]').waitFor(); assert.ok(await t.page.locator('[data-recall]').count() >= 1); const after = (await call('GET', '/memory/explain/' + b.id)).body.entry.access_count; assert.ok(after > before, `recall did not count an access: ${before} -> ${after}`);
    await t.page.locator(`[data-node][data-title="${c.title}"]`).click(); await t.page.locator('[data-detail-title]', {hasText: c.title}).waitFor(); await t.page.locator('[data-detail]').getByRole('button', {name: 'Retract', exact: true}).click(); await t.page.locator('[data-detail]').getByRole('button', {name: 'Confirm retract'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-detail] [data-status]')?.textContent.trim() === 'retracted'); assert.equal((await call('GET', '/memory/explain/' + c.id)).body.entry.status, 'retracted'); await t.page.locator(`[data-node][data-title="${c.title}"]`).waitFor({state: 'detached'});
    await t.page.locator(`[data-node][data-title="${a.title}"]`).click(); await t.page.locator('[data-detail-title]', {hasText: a.title}).waitFor(); const row = t.page.locator('[data-detail]').getByRole('list', {name: 'Outgoing links'}).locator('[data-link=precedes]'); await row.getByRole('button', {name: 'Remove'}).click(); await row.getByRole('button', {name: 'Confirm remove'}).click(); await t.page.waitForFunction(() => !document.querySelector('[data-detail] [data-link=precedes]')); assert.equal((await call('GET', `/memory/links?from=${a.id}`)).body.length, 0);
    for (const x of [a, b]) { await t.page.locator(`[data-node][data-title="${x.title}"]`).click(); await t.page.locator('[data-detail-title]', {hasText: x.title}).waitFor(); await t.page.locator('[data-detail]').getByRole('button', {name: 'Delete', exact: true}).click(); await t.page.locator('[data-detail]').getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('[data-detail]').waitFor({state: 'detached'}); }
    await call('DELETE', '/memory/entries/' + c.id); assert.equal((await call('GET', `/memory/graph?tag=${tag}&inactive=1`)).body.nodes.length, 0); assert.equal((await call('GET', '/memory/links?from=' + b.id)).body.length, 0);
  }},
  {name: 'WRITE providers on the real controller: Test sends a real request and reports its outcome; Refresh models reports HTTP status and count (an unreachable endpoint is a visible failure, not a crash)', writes: true, allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const call = async (m, p, b) => { const r = await fetch(BASE + 'api' + p, {method: m, headers: {'Content-Type': 'application/json'}, body: b ? JSON.stringify(b) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
    const name = 'M713 probe ' + Date.now().toString(36); const made = (await call('POST', '/providers', {name, kind: 'hosted', model: 'probe-1', endpoint: 'http://127.0.0.1:9/v1', auth: {type: 'env', var: 'M713_NO_SUCH_KEY'}, protocol: 'openai'})).body; assert.ok(made.id, JSON.stringify(made));
    try {
      await cc(t, 'Providers'); await t.page.locator(`[data-provider="${made.id}"]`).waitFor(); await t.page.getByRole('button', {name: `Test provider ${name}`}).click(); const n = t.page.locator(`[data-test="${made.id}"]`); await n.waitFor(); assert.equal(await n.getAttribute('data-live'), 'yes'); assert.equal(await n.locator('[data-test-status]').textContent(), 'no HTTP response'); assert.match(await n.locator('[data-test-error]').innerText(), /credential|error sending request|connect|refused/i, 'the test showed no controller reason'); assert.match(await n.locator('[data-test-models]').innerText(), /No models were listed/);
      await t.page.getByRole('button', {name: `Refresh the models of ${name}`}).click(); await t.page.locator(`[data-refresh="${made.id}"], [data-refresh-error]`).first().waitFor({timeout: 30000}); assert.match(await t.page.locator(`[data-refresh="${made.id}"], [data-refresh-error]`).first().innerText(), /Model refresh (worked|failed)\.|Could not refresh the models/); await t.shot('mem-real-provider.png');
    } finally { await call('DELETE', '/providers/' + made.id); }
  }}
]);
