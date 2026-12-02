import {test} from 'node:test';
import assert from 'node:assert/strict';
import {doneWatcher, burstsFor, toastText, toastLinks, celebrationMode, MAX_BURSTS, MAX_GAP_MS} from '../src/lib/celebrate.js';

const c = (id, status, title = `Card ${id}`) => ({id, status, title});

test('the first read only sets the baseline, also for cards already done', () => {
  const w = doneWatcher();
  assert.deepEqual(w.observe('p', [c('a', 'done'), c('b', 'running')], 0), []);
});

test('a card that moves from a known non-done status to done is reported once', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'running'), c('b', 'review')], 0);
  assert.deepEqual(w.observe('p', [c('a', 'done'), c('b', 'review')], 5000), [{id: 'a', title: 'Card a'}]);
  assert.deepEqual(w.observe('p', [c('a', 'done'), c('b', 'review')], 10000), [], 'still done is not a new transition');
});

test('several cards done in one read are reported together, in board order', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'review'), c('b', 'running'), c('x', 'done')], 0);
  assert.deepEqual(w.observe('p', [c('a', 'done'), c('b', 'done'), c('x', 'done')], 5000).map(x => x.id), ['a', 'b']);
});

test('a project switch rebaselines', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'running')], 0);
  assert.deepEqual(w.observe('q', [c('a', 'done')], 5000), []);
  assert.deepEqual(w.observe('q', [c('a', 'done')], 10000), []);
});

test('a gap longer than the limit, or a failed read, rebaselines', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'running')], 0);
  assert.deepEqual(w.observe('p', [c('a', 'done')], MAX_GAP_MS + 1), [], 'gap');
  const v = doneWatcher();
  v.observe('p', [c('a', 'running')], 0);
  assert.deepEqual(v.observe('p', undefined, 5000), [], 'failed read');
  assert.deepEqual(v.observe('p', [c('a', 'done')], 10000), [], 'the read after a failed read is a new baseline');
  assert.deepEqual(v.observe('p', [c('b', 'done'), c('a', 'done')], 15000), []);
});

test('a card the previous read did not have is unknown and never celebrated; a clock going back rebaselines', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'running')], 0);
  assert.deepEqual(w.observe('p', [c('a', 'running'), c('n', 'done')], 5000), []);
  assert.deepEqual(w.observe('p', [c('a', 'done')], 1000), [], 'time went backwards');
});

test('reset forgets the baseline; a missing title falls back to the id; done to archived to done is not done from a known non-done state twice', () => {
  const w = doneWatcher();
  w.observe('p', [c('a', 'running')], 0);
  w.reset();
  assert.deepEqual(w.observe('p', [c('a', 'done')], 5000), []);
  const v = doneWatcher();
  v.observe('p', [{id: 'z', status: 'review', title: '  '}], 0);
  assert.deepEqual(v.observe('p', [{id: 'z', status: 'done'}], 5000), [{id: 'z', title: 'z'}]);
  assert.deepEqual(v.observe('p', [{id: 'z', status: 'archived'}], 10000), []);
});

test('bursts scale with the number of cards and are capped', () => {
  assert.equal(burstsFor(0), 0);
  assert.equal(burstsFor(1), 3);
  assert.equal(burstsFor(2), 4);
  assert.equal(burstsFor(50), MAX_BURSTS);
});

test('toast text and links', () => {
  assert.equal(toastText([]), '');
  assert.equal(toastText([{id: 'a', title: 'Ship it'}]), 'Card done: Ship it');
  assert.equal(toastText([{id: 'a', title: 'x'}, {id: 'b', title: 'y'}, {id: 'c', title: 'z'}]), '3 cards done');
  const five = ['a', 'b', 'c', 'd', 'e'].map(id => ({id, title: id}));
  assert.deepEqual(toastLinks(five).links.map(x => x.id), ['a', 'b', 'c']);
  assert.equal(toastLinks(five).more, 2);
});

test('mode: off shows nothing, reduced motion or a hidden tab shows only the toast', () => {
  assert.equal(celebrationMode({enabled: false, reducedMotion: false, hidden: false}), 'none');
  assert.equal(celebrationMode({enabled: true, reducedMotion: true, hidden: false}), 'toast');
  assert.equal(celebrationMode({enabled: true, reducedMotion: false, hidden: true}), 'toast');
  assert.equal(celebrationMode({enabled: true, reducedMotion: false, hidden: false}), 'full');
});

test('the setting is on by default and kept when off', async () => {
  const {sanitize} = await import('../src/lib/prefs.js');
  assert.equal(sanitize(null).celebrate, true);
  assert.equal(sanitize({celebrate: false}).celebrate, false);
  assert.equal(sanitize({celebrate: 'no'}).celebrate, true);
});
