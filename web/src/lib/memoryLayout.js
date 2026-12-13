// Runs the memory map layout (memory.js layoutGraph) without a long task on the main thread (audit 3.02).
// A small map is laid out at once: it takes a few milliseconds and the map shows without a frame of waiting.
// A larger map goes to a Web Worker. Where no worker can start (no Worker, or a policy such as worker-src 'none' in the desktop shell),
// the same steps run on the main thread in slices of a few milliseconds, so input and painting continue between them.
// Only the newest request gives a result: an older one resolves to null and its remaining work is dropped.
import {layoutGraph, layoutSteps} from './memory.js';

export const SYNC_MAX = 120; // nodes; at this size the whole layout takes under about 10 ms on a desktop
export const SLICE_MS = 8;

// The worker needs only the ids and the link fields the layout reads, so the message stays small.
export const layoutInput = (nodes, edges) => ({nodes: (nodes ?? []).map(n => ({id: n.id})), edges: (edges ?? []).map(e => ({from: e.from, to: e.to, kind: e.kind, weight: e.weight}))});

// The layout reads only the sorted ids and each link's ends, kind and weight. Two inputs with the same key give the same layout,
// so a changed title or status does not lay the map out again.
export function layoutKey(nodes, edges) {
  const ids = (nodes ?? []).map(n => n.id).sort();
  const ls = (edges ?? []).map(e => `${e.from}\u0001${e.to}\u0001${e.kind}\u0001${e.weight ?? 0.5}`).sort();
  return ids.join('\u0000') + '\u0002' + ls.join('\u0000');
}

const nextTask = () => new Promise(resolve => {
  const s = globalThis.scheduler; if (typeof s?.yield === 'function') { s.yield().then(resolve, resolve); return; }
  setTimeout(resolve, 0);
});

// Steps the layout generator for at most `budget` ms per task. `live()` false stops it and gives null.
export async function slicedLayout(nodes, edges, {budget = SLICE_MS, now = () => performance.now(), yieldTask = nextTask, live = () => true} = {}) {
  const it = layoutSteps(nodes, edges);
  for (;;) {
    const end = now() + budget; let r;
    do { r = it.next(); } while (!r.done && now() < end);
    if (r.done) return live() ? r.value : null;
    await yieldTask();
    if (!live()) return null;
  }
}

function defaultWorker() {
  if (typeof Worker !== 'function') return null;
  return new Worker(new URL('./memoryLayout.worker.js', import.meta.url), {type: 'module'});
}

// One runner per map. run() resolves to the layout, or to null when a newer run() replaced it or the runner was disposed.
export function createLayoutRunner({makeWorker = defaultWorker, syncMax = SYNC_MAX, slice = slicedLayout} = {}) {
  let gen = 0, worker = null, broken = false, pending = null; // pending: {id, resolve, nodes, edges}
  const settle = (p, value) => { if (pending === p) pending = null; p.resolve(value); };
  const fallback = p => { const id = p.id; slice(p.nodes, p.edges, {live: () => gen === id}).then(v => settle(p, gen === id ? v : null), () => settle(p, null)); };
  function breakWorker() {
    broken = true; try { worker?.terminate(); } catch { /* already gone */ } worker = null;
    if (pending) fallback(pending); // the request in flight is not lost: it continues on the main thread in slices
  }
  function ensureWorker() {
    if (broken) return null; if (worker) return worker;
    try { worker = makeWorker(); } catch { worker = null; }
    if (!worker) { broken = true; return null; }
    worker.onmessage = e => { const {id, layout, error} = e.data ?? {}; const p = pending; if (!p || p.id !== id) return; if (error) { fallback(p); return; } settle(p, layout); };
    worker.onerror = ev => { ev?.preventDefault?.(); breakWorker(); };
    worker.onmessageerror = () => breakWorker();
    return worker;
  }
  return {
    run(nodes, edges) {
      const id = ++gen;
      if (pending) settle(pending, null);
      if ((nodes?.length ?? 0) <= syncMax) return Promise.resolve(layoutGraph(nodes, edges));
      return new Promise(resolve => {
        const input = layoutInput(nodes, edges), p = {id, resolve, ...input}; pending = p;
        const w = ensureWorker();
        if (!w) { fallback(p); return; }
        try { w.postMessage({id, ...input}); } catch { breakWorker(); }
      });
    },
    // Drops the run in flight (its promise gives null), for a caller that laid out a small map itself.
    cancel() { gen++; if (pending) settle(pending, null); },
    // Whether large layouts go to a worker (null until the first large run).
    get mode() { return broken ? 'slices' : worker ? 'worker' : null; },
    dispose() { gen++; if (pending) settle(pending, null); try { worker?.terminate(); } catch { /* already gone */ } worker = null; }
  };
}
