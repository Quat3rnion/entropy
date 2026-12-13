import {test} from 'node:test';
import assert from 'node:assert/strict';
import {coalesced} from '../src/lib/coalesce.js';

// A manual clock and timer queue, so the tests decide when time passes.
function clock() {
  let t = 0, timers = [];
  return {
    now: () => t,
    setTimer: (fn, ms) => { const h = {fn, at: t + ms}; timers.push(h); return h; },
    clearTimer: h => { timers = timers.filter(x => x !== h); },
    advance(ms) { t += ms; const due = timers.filter(x => x.at <= t); timers = timers.filter(x => x.at > t); due.forEach(x => x.fn()); },
    pending: () => timers.length
  };
}
const settle = () => new Promise(r => setImmediate(r));
function reader(c, opts = {}) {
  const runs = [], done = [];
  const r = coalesced(signal => new Promise(resolve => { runs.push(signal); done.push(resolve); }), {interval: 2000, ...c, ...opts});
  return {r, runs, finish: async i => { done[i](); await settle(); }};
}

test('coalesced: the first request reads at once', () => {
  const c = clock(), {r, runs} = reader(c);
  r.request();
  assert.equal(runs.length, 1);
});

test('coalesced: requests while a read is in flight end in one trailing read, never one per request', async () => {
  const c = clock(), {r, runs, finish} = reader(c);
  r.request(); r.request(); r.request(); r.request();
  assert.equal(runs.length, 1);
  await finish(0);
  assert.equal(runs.length, 1, 'the trailing read waits for the interval');
  c.advance(2000);
  assert.equal(runs.length, 2, 'one trailing read covers the last request');
  await finish(1);
  c.advance(10000);
  assert.equal(runs.length, 2, 'nothing more without a new request');
});

test('coalesced: a request after the interval reads at once again', async () => {
  const c = clock(), {r, runs, finish} = reader(c);
  r.request(); await finish(0);
  c.advance(2500);
  r.request();
  assert.equal(runs.length, 2);
});

test('coalesced: the last request is always followed by a read that starts after it', async () => {
  const c = clock(), {r, runs, finish} = reader(c);
  r.request(); await finish(0);
  c.advance(500); r.request();
  assert.equal(runs.length, 1);
  c.advance(1500);
  assert.equal(runs.length, 2);
  // A request while that trailing read is in flight gets another read after it.
  r.request(); await finish(1);
  c.advance(2000);
  assert.equal(runs.length, 3);
});

test('coalesced: a failed read does not stop the trailing read', async () => {
  const c = clock(); const runs = []; let fail;
  const r = coalesced(() => new Promise((_, reject) => { runs.push(1); fail = reject; }), {interval: 2000, ...c});
  r.request(); r.request(); fail(new Error('x')); await settle();
  c.advance(2000);
  assert.equal(runs.length, 2);
});

test('coalesced: cancel aborts the read in flight and drops a pending one', async () => {
  const c = clock(), {r, runs} = reader(c);
  r.request(); r.request();
  r.cancel();
  assert.equal(runs[0].aborted, true);
  c.advance(5000);
  assert.equal(runs.length, 1);
  assert.equal(c.pending(), 0);
  r.request();
  assert.equal(runs.length, 1, 'a cancelled reader stays closed');
});
