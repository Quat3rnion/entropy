import test from 'node:test';
import assert from 'node:assert/strict';
import {VirtualRows} from '../src/lib/virtualRows.js';

test('a deep window includes four neighbors on either side and preserves total height', () => {
  const rows = new VirtualRows();
  rows.reset(Array.from({length: 10000}, (_, i) => `card-${i}`), 80);
  const {items, after} = rows.window(400000, 320);
  assert.deepEqual(items.map(i => i.index), [4996, 4997, 4998, 4999, 5000, 5001, 5002, 5003, 5004, 5005, 5006, 5007]);
  assert.equal(items[0].before, 399680);
  assert.equal(after, 399360);
});

test('remeasurement and insertions keep the same visible key and fractional inset', () => {
  const rows = new VirtualRows();
  rows.reset(['a', 'b', 'c', 'd'], 60);
  const anchor = rows.anchor(135.5);
  rows.measure('a', 98);
  rows.measure('b', 40);
  rows.measure('d', 140);
  assert.equal(rows.restore(anchor), 153.5);
  rows.reset(['new', 'b', 'a', 'c', 'd'], 60);
  assert.equal(rows.restore(anchor), 213.5);
  assert.equal(rows.restore(rows.anchor(0)), 0);
  assert.equal(rows.countBefore(198), 3);
  assert.equal(rows.countBefore(197.9), 2);
  rows.reset([], 60);
  assert.equal(rows.restore(anchor), 0);
  assert.deepEqual(rows.window(0, 400), {items: [], after: 0});
});

test('pinned focus and drag rows keep their original positions even while suspended', () => {
  const rows = new VirtualRows();
  rows.reset(['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'], 60);
  const pins = ['g', 'a', 'a', 'missing'];
  assert.deepEqual(rows.window(180, 60, 1, pins).items.map(i => [i.key, i.before]),
    [['a', 0], ['c', 60], ['d', 0], ['e', 0], ['g', 60]]);
  const hidden = rows.window(180, 0, 4, pins);
  assert.deepEqual(hidden.items.map(i => [i.key, i.before]), [['a', 0], ['g', 300]]);
  assert.equal(hidden.after, 60);
  assert.deepEqual(rows.window(180, 0), {items: [], after: 480});
});
