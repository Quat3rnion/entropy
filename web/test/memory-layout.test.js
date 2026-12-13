// Audit 3.02: the memory map layout runs without a long main-thread task. These check that the sliced and worker paths give exactly the
// synchronous layout, that an outdated run is dropped, that a worker failure falls back to slices, and the "Load at most" rule.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {layoutGraph, layoutSteps, validLimit, graphQuery, LIMIT_MAX} from '../src/lib/memory.js';
import {slicedLayout, createLayoutRunner, layoutKey, layoutInput, SYNC_MAX} from '../src/lib/memoryLayout.js';

const E = (i, o = {}) => ({id: 'mem-' + String((i * 7919) % 100003).padStart(6, '0'), title: 'T' + i, salience: 0.5, kind: 'fact', status: 'active', ...o});
const graph = n => {
  const nodes = Array.from({length: n}, (_, i) => E(i));
  const edges = nodes.slice(1).map((x, i) => ({from: nodes[Math.floor(i / 2)].id, to: x.id, kind: ['supports', 'precedes', 'relates_to'][i % 3], weight: (i % 4) / 4, note: 'n', created_at: 'x'}));
  return {nodes, edges};
};
const flush = () => new Promise(r => setTimeout(r, 0));

test('the layout generator pauses between steps and returns the same layout as layoutGraph', () => {
  const {nodes, edges} = graph(150); const it = layoutSteps(nodes, edges); let pauses = 0, r = it.next();
  while (!r.done) { pauses++; r = it.next(); }
  assert.ok(pauses >= 70, `only ${pauses} pauses`); assert.deepEqual(r.value, layoutGraph(nodes, edges));
  assert.deepEqual(layoutSteps([], []).next(), {done: true, value: {pos: {}, width: 640, height: 320}});
});

test('a sliced layout yields to other tasks within its budget and gives the synchronous layout', async () => {
  const {nodes, edges} = graph(200); let clock = 0, yields = 0;
  // Each step costs 1 ms on the fake clock: a 5 ms budget must stop after at most 5 steps.
  const now = () => (clock += 1);
  const out = await slicedLayout(nodes, edges, {budget: 5, now, yieldTask: async () => { yields++; }});
  assert.deepEqual(out, layoutGraph(nodes, edges)); assert.ok(yields >= 70 / 5, `yielded ${yields} times`);
  assert.equal(await slicedLayout(nodes, edges, {budget: 5, now, yieldTask: async () => {}, live: () => false}), null, 'a dropped run still gave a layout');
});

test('the layout key ignores order and fields the layout does not read', () => {
  const {nodes, edges} = graph(10);
  assert.equal(layoutKey(nodes, edges), layoutKey([...nodes].reverse(), [...edges].reverse()));
  assert.equal(layoutKey(nodes, edges), layoutKey(nodes.map(n => ({...n, title: 'changed', status: 'retracted'})), edges.map(e => ({...e, note: 'other'}))));
  assert.notEqual(layoutKey(nodes, edges), layoutKey(nodes, edges.map((e, i) => (i ? e : {...e, weight: 0.9}))));
  assert.notEqual(layoutKey(nodes, edges), layoutKey(nodes.slice(1), edges));
  assert.deepEqual(layoutInput([E(1)], [{from: 'a', to: 'b', kind: 'supports', weight: 0.3, note: 'secret note'}]), {nodes: [{id: E(1).id}], edges: [{from: 'a', to: 'b', kind: 'supports', weight: 0.3}]});
});

// A fake worker that runs layoutGraph when the test says so.
function fakeWorker() {
  const w = {sent: [], terminated: false, onmessage: null, onerror: null,
    postMessage(m) { this.sent.push(m); }, terminate() { this.terminated = true; },
    answer(i = this.sent.length - 1) { const m = this.sent[i]; this.onmessage({data: {id: m.id, layout: layoutGraph(m.nodes, m.edges)}}); }};
  return w;
}

test('a small map is laid out at once; a large one goes to the worker with only the fields the layout reads', async () => {
  let w; const r = createLayoutRunner({makeWorker: () => (w = fakeWorker())});
  const s = graph(SYNC_MAX); assert.deepEqual(await r.run(s.nodes, s.edges), layoutGraph(s.nodes, s.edges)); assert.equal(w, undefined, 'a small map started a worker');
  const g = graph(SYNC_MAX + 1), p = r.run(g.nodes, g.edges);
  assert.equal(w.sent.length, 1); assert.ok(!('title' in w.sent[0].nodes[0]) && !('note' in w.sent[0].edges[0])); assert.equal(r.mode, 'worker');
  w.answer(); assert.deepEqual(await p, layoutGraph(g.nodes, g.edges));
  r.dispose(); assert.ok(w.terminated);
});

test('only the newest run gives a layout: an older answer from the worker is dropped', async () => {
  let w; const r = createLayoutRunner({makeWorker: () => (w = fakeWorker())});
  const a = graph(200), b = graph(300);
  const pa = r.run(a.nodes, a.edges), pb = r.run(b.nodes, b.edges);
  assert.equal(await pa, null, 'the replaced run resolved to a layout');
  w.answer(0); await flush(); // a late answer for the first run must not settle the second
  let done = false; pb.then(() => (done = true)); await flush(); assert.equal(done, false);
  w.answer(1); assert.deepEqual(await pb, layoutGraph(b.nodes, b.edges));
  const pc = r.run(b.nodes, b.edges); r.cancel(); assert.equal(await pc, null);
  const pd = r.run(b.nodes, b.edges); r.dispose(); assert.equal(await pd, null);
});

test('without a worker, or when it fails, the layout runs in slices and still matches', async () => {
  const g = graph(200), want = layoutGraph(g.nodes, g.edges);
  const none = createLayoutRunner({makeWorker: () => null}); assert.deepEqual(await none.run(g.nodes, g.edges), want); assert.equal(none.mode, 'slices');
  const thrown = createLayoutRunner({makeWorker: () => { throw new Error('worker-src none'); }}); assert.deepEqual(await thrown.run(g.nodes, g.edges), want);
  let w; const broken = createLayoutRunner({makeWorker: () => (w = fakeWorker())});
  const p = broken.run(g.nodes, g.edges); let prevented = false; w.onerror({preventDefault: () => (prevented = true)});
  assert.deepEqual(await p, want, 'the run in flight was lost when the worker failed'); assert.ok(prevented && w.terminated); assert.equal(broken.mode, 'slices');
  let w2; const bad = createLayoutRunner({makeWorker: () => (w2 = fakeWorker())}); const q = bad.run(g.nodes, g.edges);
  w2.onmessage({data: {id: w2.sent[0].id, error: 'boom'}}); assert.deepEqual(await q, want);
});

test('"Load at most" accepts only whole numbers from 1 to 2000', () => {
  for (const v of [1, 10, 200, LIMIT_MAX]) assert.ok(validLimit(v), String(v));
  for (const v of [0, -5, 2001, 2.5, NaN, null, undefined, '', '200']) assert.ok(!validLimit(v), String(v));
  assert.equal(graphQuery({limit: 2000}), '?limit=2000');
});
