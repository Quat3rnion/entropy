import test from 'node:test';
import assert from 'node:assert/strict';
import {detailPolls, detailChanged, unreadCount, newEntriesText, sameEntries} from '../src/lib/sessionFollow.js';

const s = (status, updated_at = '2026-12-01T10:00:00Z', id = 'ses-a') => ({id, status, updated_at});

test('only a live session on screen polls its detail', () => {
  assert.deepEqual(detailPolls({session: s('running'), view: 'sessions', tab: 'transcript'}), {transcript: true, injections: true});
  assert.deepEqual(detailPolls({session: s('waiting'), view: 'sessions', tab: 'conversations'}), {transcript: false, injections: true});
  for (const status of ['completed', 'failed', 'stopped', 'unknown']) {
    assert.deepEqual(detailPolls({session: s(status), view: 'sessions', tab: 'transcript'}), {transcript: false, injections: false}, status);
  }
  assert.deepEqual(detailPolls({session: s('running'), view: 'runs', tab: 'transcript'}), {transcript: false, injections: false});
  assert.deepEqual(detailPolls({session: s('running'), view: 'sessions', tab: 'transcript', hidden: true}), {transcript: false, injections: false});
  assert.deepEqual(detailPolls({session: undefined, view: 'sessions', tab: 'transcript'}), {transcript: false, injections: false});
});

test('the list summary reconciles an ended, resumed or rewritten session once', () => {
  assert.equal(detailChanged(s('running'), s('completed', '2026-12-01T10:00:05Z')), true, 'terminal');
  assert.equal(detailChanged(s('completed'), s('running', '2026-12-01T10:00:05Z')), true, 'resumed');
  assert.equal(detailChanged(s('unknown'), s('failed')), true, 'reconciled');
  assert.equal(detailChanged(s('completed'), s('completed', '2026-12-01T10:00:05Z')), true, 'a finished session was written to');
  assert.equal(detailChanged(s('running'), s('running', '2026-12-01T10:00:05Z')), false, 'a live session is polled already');
  assert.equal(detailChanged(s('completed'), s('completed')), false, 'idle');
  assert.equal(detailChanged(s('completed'), s('running', undefined, 'ses-b')), false, 'another selection is a new read, not a change');
  assert.equal(detailChanged(null, s('running')), false);
});

test('unread entries count from the last entry the reader saw', () => {
  assert.equal(unreadCount(42, 40), 2);
  assert.equal(unreadCount(3, 5), 0, 'a shorter transcript has nothing unread');
  assert.equal(unreadCount(undefined, 0), 0);
  assert.equal(newEntriesText(1), '1 new entry');
  assert.equal(newEntriesText(3), '3 new entries');
});

test('an unchanged transcript read keeps the rendered entries', () => {
  const a = [{role: 'user', text: 'hi', at: 'x'}];
  assert.equal(sameEntries(a, [{role: 'user', text: 'hi', at: 'x'}]), true);
  assert.equal(sameEntries(a, [{role: 'user', text: 'hi', at: 'x', reverted: true}]), false);
  assert.equal(sameEntries(a, [...a, {role: 'assistant', text: 'yo', at: 'y'}]), false);
  assert.equal(sameEntries(null, a), false);
});
