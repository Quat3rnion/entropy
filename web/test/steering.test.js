import test from 'node:test';
import assert from 'node:assert/strict';
import {composerAction, pendingQueue, moveQueue} from '../src/lib/steering.js';

test('Enter sends while idle, queues while active, and Ctrl/Cmd+Enter steers', () => {
  const enter = {key: 'Enter'};
  assert.equal(composerAction(enter, false), 'send');
  assert.equal(composerAction(enter, true), 'queue');
  assert.equal(composerAction({...enter, ctrlKey: true}, true), 'steer');
  assert.equal(composerAction({...enter, metaKey: true}, true), 'steer');
  for (const modifier of ['shiftKey', 'altKey', 'isComposing']) {
    assert.equal(composerAction({...enter, [modifier]: true}, true), null);
  }
});

test('pending entries preserve server order and move without stale delivered IDs', () => {
  const row = (id, kind = 'queue', state = 'pending') => ({id, kind, state, text: id});
  const queue = pendingQueue([row('z'), row('steer', 'steer'), row('used', 'queue', 'delivered'), row('a'), row('b')]);
  assert.deepEqual(queue.map(x => x.id), ['z', 'a', 'b']);
  assert.deepEqual(moveQueue(queue, 'a', -1), {before_id: 'z'});
  assert.deepEqual(moveQueue(queue, 'z', 1), {before_id: 'b'});
  assert.deepEqual(moveQueue(queue, 'a', 1), {before_id: null});
  assert.equal(moveQueue(queue, 'b', 1), null);
  assert.equal(moveQueue(queue, 'used', -1), null);
});
