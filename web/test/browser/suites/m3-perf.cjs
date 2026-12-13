// M3 (audit 10caff9, t_1ad3b6e4): the reproducible baseline for "Reduce measured main-thread stalls and
// request volume". Opt-in measurement suite: every test reports SKIP unless M3_MEASURE=1, so the default
// battery stays untouched. Run it against a seeded scratch controller (scratch.sh with SKIP_BUILD=1 uses the
// tracked web/dist, which is what the baseline must measure):
//   TMPDIR=/arboretum SUITES=m3-perf M3_MEASURE=1 M3_REPORT=<file.jsonl> test/browser/scratch.sh
// Each measurement is one JSON line on stdout ("# m3 {...}") and appended to M3_REPORT when it is set.
// The numbers are a baseline, not assertions: the assertions only catch a broken measurement (no rows, wrong
// node count, no requests seen). Re-run the same command after an M3 fix and compare the lines.
//
// Measured: cold Board load, cold Chat load, a 15 s idle Board window (polling only), and the memory map
// with 200 and 2000 synthetic entries. Requests and bytes come from resource timing (encoded sizes), CPU
// from the CDP Performance domain (TaskDuration), frames from a requestAnimationFrame sampler, long tasks
// from the longtask observer. Frame and task stats are windowed by performance.now() marks where a window
// is named; the headless compositor decides the frame rate, so treat frame counts as host-specific.
const fs = require('node:fs');
const {suite, assert, BASE, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const GATED = () => { if (process.env.M3_MEASURE !== '1') throw new Skip('opt-in measurement suite: set M3_MEASURE=1 and run against a seeded scratch controller'); };
const REPORT = process.env.M3_REPORT || '';
function emit(label, obj) {
  const line = JSON.stringify({label, ...obj});
  console.log('# m3 ' + line);
  if (REPORT) fs.appendFileSync(REPORT, line + '\n');
}

// ---- instrumentation (injected before the first navigation) ----
const INIT = () => {
  window.__m3 = {frames: [], tasks: [], stop: false};
  try { performance.setResourceTimingBufferSize(50000); } catch { /* older engine */ }
  new PerformanceObserver(list => { for (const e of list.getEntries()) window.__m3.tasks.push({start: e.startTime, dur: e.duration}); }).observe({entryTypes: ['longtask']});
  const loop = t => { if (window.__m3.stop) return; window.__m3.frames.push(t); requestAnimationFrame(loop); };
  requestAnimationFrame(loop);
};
const instrument = t => t.ctx.addInitScript(INIT);

// Stops the samplers and reads everything the page recorded. Call once, near the end of the measurement window.
async function collect(t) {
  return t.page.evaluate(() => {
    window.__m3.stop = true;
    const nav = performance.getEntriesByType('navigation')[0];
    const resources = performance.getEntriesByType('resource').map(e => ({url: e.name, kind: e.initiatorType, transfer: e.transferSize, encoded: e.encodedBodySize, decoded: e.decodedBodySize, start: e.startTime}));
    return {frames: window.__m3.frames, tasks: window.__m3.tasks, resources,
      nav: nav ? {ttfbMs: nav.responseStart, domContentLoadedMs: nav.domContentLoadedEventEnd, loadEventMs: nav.loadEventEnd} : null};
  });
}

// Frame intervals within [from, to] (performance.now() domain). A gap is the time between two painted frames.
function frameStats(frames, from = -Infinity, to = Infinity) {
  const ts = frames.filter(x => x >= from && x <= to);
  const gaps = []; for (let i = 1; i < ts.length; i++) gaps.push(ts[i] - ts[i - 1]);
  const sorted = [...gaps].sort((a, b) => a - b);
  const at = q => sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))] : null;
  return {frames: ts.length, gaps: gaps.length, p50ms: at(0.5), p95ms: at(0.95), maxMs: sorted.length ? sorted[sorted.length - 1] : null, over50ms: gaps.filter(g => g > 50).length};
}
// Long tasks starting within [from, to]. The 3.02 target is "no layout task above 50 ms on the main thread".
function taskStats(tasks, from = -Infinity, to = Infinity) {
  const sel = tasks.filter(x => x.start >= from && x.start <= to);
  return {count: sel.length, totalMs: sel.reduce((a, x) => a + x.dur, 0), maxMs: sel.length ? Math.max(...sel.map(x => x.dur)) : 0, over50ms: sel.filter(x => x.dur > 50).length};
}
function resourceStats(resources) {
  const path = r => { try { return new URL(r.url).pathname; } catch { return ''; } };
  const api = resources.filter(r => path(r).startsWith('/api/'));
  const script = resources.filter(r => r.kind === 'script' || path(r).endsWith('.js'));
  const style = resources.filter(r => r.kind === 'css' || path(r).endsWith('.css'));
  const sum = a => a.reduce((s, r) => s + (r.encoded || 0), 0);
  return {requests: resources.length, apiRequests: api.length, apiBytes: sum(api),
    scriptRequests: script.length, scriptBytes: sum(script), styleRequests: style.length, styleBytes: sum(style), totalBytes: sum(resources)};
}
// CDP TaskDuration: cumulative main-thread CPU seconds. Returns a reader and the session for cleanup.
async function cpuMeter(t) {
  const cdp = await t.ctx.newCDPSession(t.page);
  await cdp.send('Performance.enable');
  return {read: async () => { const {metrics} = await cdp.send('Performance.getMetrics'); const m = metrics.find(x => x.name === 'TaskDuration'); return m ? m.value * 1000 : null; }};
}

// ---- the memory map fixture: N synthetic active entries and a short chain, served through the fake controller ----
const AT = '2026-12-01T00:00:00Z';
const KINDS = ['fact', 'preference', 'reference', 'decision', 'experience', 'opinion', 'commitment'];
const memEntry = n => ({id: `mem-${String(n).padStart(6, '0')}-aaaa-4bbb-8ccc-000000000000`, title: `Memory entry ${n}`, body: `Body of memory entry ${n}.`,
  kind: KINDS[n % KINDS.length], scope: {type: 'global'}, tags: [], source: '', evidence: [], salience: 0.5, confidence: 0.6, status: 'active',
  superseded_by: null, pinned: false, access_count: 0, created_at: AT, updated_at: AT, last_accessed: null});
function mockMemory(t, n) {
  const all = Array.from({length: n}, (_, i) => memEntry(i + 1));
  const edges = []; for (let i = 0; i + 1 < Math.min(n, 60); i++) edges.push({from: all[i].id, to: all[i + 1].id, kind: 'relates_to', weight: 0.5, note: '', created_at: AT});
  const byKind = {}; for (const e of all) byKind[e.kind] = (byKind[e.kind] ?? 0) + 1;
  const fake = controller(t.page, 'm3-perf');
  fake.route('GET /api/memory/graph', r => {
    const lim = Number(new URL(r.request().url()).searchParams.get('limit') || 0);
    const out = lim > 0 ? all.slice(0, lim) : all; const ids = new Set(out.map(x => x.id));
    return json(r, {nodes: out, edges: edges.filter(e => ids.has(e.from) && ids.has(e.to))});
  });
  fake.route('GET /api/memory/stats', r => json(r, {total: n, active: n, superseded: 0, retracted: 0, links: edges.length, by_kind: byKind, by_scope: {global: n}}));
}
const nodeCount = t => t.page.locator('[data-node]').count();

module.exports = suite('m3-perf', [
  {name: 'm3 baseline: cold Board load', needs: ['project', 'cards'], viewports: ['desktop'], fn: async t => {
    GATED(); await instrument(t);
    const t0 = Date.now();
    await t.open(); // the harness waits for the first card row; that wall time is the baseline "first row" number
    const wall = Date.now() - t0;
    const r = await collect(t);
    assert.ok(r.resources.some(x => x.url.includes('/api/')), 'no API request observed: the measurement is broken');
    emit('cold-board', {viewport: 'desktop', wallToFirstRowMs: wall, nav: r.nav, ...resourceStats(r.resources), frames: frameStats(r.frames), longTasks: taskStats(r.tasks)});
  }},
  {name: 'm3 baseline: cold Chat load', needs: ['project'], viewports: ['desktop'], fn: async t => {
    GATED(); await instrument(t);
    const t0 = Date.now();
    await t.page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}&view=chat`); // a direct cold load, not board-then-navigate
    await t.page.locator('.topbar').waitFor();
    await t.page.locator('h1#page-title').waitFor();
    await t.page.waitForLoadState('networkidle').catch(() => {});
    const wall = Date.now() - t0;
    const r = await collect(t);
    assert.ok(r.resources.some(x => x.url.includes('/api/')), 'no API request observed: the measurement is broken');
    emit('cold-chat', {viewport: 'desktop', wallToChatHeadingMs: wall, nav: r.nav, ...resourceStats(r.resources), frames: frameStats(r.frames), longTasks: taskStats(r.tasks)});
  }},
  {name: 'm3 baseline: idle Board window, 15 s of polling only', needs: ['project', 'cards'], viewports: ['desktop'], fn: async t => {
    GATED(); await instrument(t);
    await t.open();
    await t.page.waitForTimeout(2000); // let the load burst finish; the window covers polling and nothing else
    const cpu = await cpuMeter(t);
    const cpu0 = await cpu.read();
    const mark0 = await t.page.evaluate(() => { performance.clearResourceTimings(); return performance.now(); });
    await t.page.waitForTimeout(15000);
    const mark1 = await t.page.evaluate(() => performance.now());
    const cpu1 = await cpu.read();
    const r = await collect(t);
    emit('idle-board', {windowMs: 15000, cpuMs: cpu0 === null || cpu1 === null ? null : cpu1 - cpu0, requests: resourceStats(r.resources), frames: frameStats(r.frames, mark0, mark1), longTasks: taskStats(r.tasks, mark0, mark1)});
  }},
  {name: 'm3 baseline: memory map with 200 entries', needs: ['project'], viewports: ['desktop'], fn: async t => {
    GATED(); await instrument(t); mockMemory(t, 200);
    const t0 = Date.now();
    await t.open({view: 'memory'});
    await t.page.locator('[data-node]').first().waitFor({timeout: 30000});
    await t.page.waitForFunction(n => document.querySelectorAll('[data-node]').length >= n, 200, {timeout: 60000});
    const wall = Date.now() - t0;
    const assertCount = await nodeCount(t);
    const r = await collect(t);
    assert.equal(assertCount, 200, `rendered ${assertCount} of 200 nodes: the fixture or the view changed`);
    emit('memory-200', {nodes: 200, wallToAllNodesMs: wall, longTasks: taskStats(r.tasks), frames: frameStats(r.frames)});
  }},
  {name: 'm3 baseline: memory map with 2000 entries', needs: ['project'], viewports: ['desktop'], fn: async t => {
    GATED(); await instrument(t); mockMemory(t, 2000);
    await t.open({view: 'memory'}); // default limit 200: the first 200 nodes render
    await t.page.locator('[data-node]').first().waitFor({timeout: 30000});
    await t.page.waitForFunction(n => document.querySelectorAll('[data-node]').length >= n, 200, {timeout: 60000});
    // Attribution (3.02): when the map says it is arranging (a worker or sliced layout), and when the 2000th node is in the DOM.
    // A long task that starts after layoutDone is the SVG render of the nodes, not the layout.
    const mark0 = await t.page.evaluate(() => { const m = window.__m3; m.busy = null; m.done = null;
      new MutationObserver(() => { const now = performance.now(); if (m.busy === null && document.querySelector('[data-layout-busy]')) m.busy = now;
        if (m.done === null && document.querySelectorAll('[data-node]').length >= 2000) m.done = now; }).observe(document.body, {childList: true, subtree: true});
      return performance.now(); });
    const t0 = Date.now();
    await t.page.locator('.mem-filters input[type=number]').fill('2000'); // the limit filter is the honest way to ask for 2000 nodes
    await t.page.waitForFunction(n => document.querySelectorAll('[data-node]').length >= n, 2000, {timeout: 120000});
    const wall = Date.now() - t0;
    const mark1 = await t.page.evaluate(() => performance.now());
    const count = await nodeCount(t);
    const marks = await t.page.evaluate(() => ({busy: window.__m3.busy, done: window.__m3.done}));
    const r = await collect(t);
    assert.equal(count, 2000, `rendered ${count} of 2000 nodes: the fixture or the view changed`);
    const rel = x => (x === null ? null : Math.round(x - mark0));
    const before = marks.busy ?? mark1; // tasks before the map says "arranging" are the graph read and filter; between busy and the render, the layout
    emit('memory-2000', {nodes: 2000, layoutWallMs: wall, longTasks: taskStats(r.tasks, mark0, mark1), frames: frameStats(r.frames, mark0, mark1),
      attribution: {arrangingShownMs: rel(marks.busy), allNodesInDomMs: rel(marks.done), taskStartsMs: r.tasks.filter(x => x.start >= mark0 && x.start <= mark1).map(x => ({at: rel(x.start), dur: Math.round(x.dur)})),
        beforeArranging: taskStats(r.tasks, mark0, before), duringLayout: taskStats(r.tasks, before, marks.done === null ? mark1 : marks.done - 1)}});
  }}
]);