import {test} from 'node:test';
import assert from 'node:assert/strict';
import {KONAMI, konami, clickCounter, isTextEntry} from '../src/lib/egg.js';

const body = {tagName: 'BODY'};
const keys = ['ArrowUp', 'ArrowUp', 'ArrowDown', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'ArrowLeft', 'ArrowRight', 'b', 'a'];
const feed = (m, list, {target = body, start = 0, step = 100} = {}) => list.map((key, i) => m.key({key, target}, start + i * step));

test('konami: the full sequence fires once, on the last key', () => {
  assert.equal(KONAMI.length, 10);
  const m = konami();
  const out = feed(m, keys);
  assert.deepEqual(out, [false, false, false, false, false, false, false, false, false, true]);
  assert.equal(m.key({key: 'a', target: body}, 1100), false);
});

test('konami: capital B and A and lone Shift presses still match', () => {
  const m = konami();
  assert.equal(feed(m, [...keys.slice(0, 8), 'Shift', 'B', 'Shift', 'A']).at(-1), true);
});

test('konami: a wrong key breaks it, but a fresh full sequence after it still fires', () => {
  const m = konami();
  assert.equal(feed(m, ['ArrowUp', 'ArrowUp', 'ArrowDown', 'x', ...keys.slice(4)]).includes(true), false);
  assert.equal(feed(m, ['ArrowUp', ...keys], {start: 2000}).at(-1), true);
});

test('konami: keys typed in an input or textarea never count and reset progress', () => {
  for (const tagName of ['INPUT', 'TEXTAREA', 'input']) {
    const m = konami();
    assert.equal(feed(m, keys, {target: {tagName}}).includes(true), false);
    assert.equal(feed(m, [...keys.slice(0, 5)]).includes(true), false);
    assert.equal(m.key({key: 'ArrowRight', target: {tagName}}, 600), false);
    assert.equal(feed(m, keys.slice(5), {start: 700}).includes(true), false);
  }
  assert.equal(isTextEntry({tagName: 'DIV', isContentEditable: true}), true);
  assert.equal(isTextEntry({tagName: 'BUTTON'}), false);
  assert.equal(isTextEntry(null), false);
});

test('konami: Ctrl, Meta or Alt chords do not count', () => {
  const m = konami();
  const out = keys.map((key, i) => m.key({key, target: body, ctrlKey: i === 9}, i * 100));
  assert.equal(out.includes(true), false);
});

test('konami: a pause longer than the timeout resets progress', () => {
  const m = konami({timeoutMs: 2000});
  feed(m, keys.slice(0, 6));
  assert.equal(feed(m, keys.slice(6), {start: 500 + 2500}).includes(true), false);
  const n = konami({timeoutMs: 2000});
  feed(n, keys.slice(0, 6));
  assert.equal(feed(n, keys.slice(6), {start: 500 + 1500}).at(-1), true);
});

test('clickCounter: seven clicks inside three seconds fire once', () => {
  const c = clickCounter();
  const out = [0, 300, 600, 900, 1200, 1500, 1800].map(t => c.click(t));
  assert.deepEqual(out, [false, false, false, false, false, false, true]);
  assert.equal(c.click(1900), false);
});

test('clickCounter: slow clicks never fire; old clicks drop out of the window', () => {
  const c = clickCounter({count: 7, windowMs: 3000});
  assert.equal([0, 600, 1200, 1800, 2400, 3000, 3600, 4200, 4800].map(t => c.click(t)).includes(true), false);
  const d = clickCounter();
  [0, 100].forEach(t => d.click(t));
  assert.deepEqual([3200, 3300, 3400, 3500, 3600, 3700].map(t => d.click(t)), [false, false, false, false, false, false]);
  assert.equal(d.click(3800), true);
});
