import {test} from 'node:test';
import assert from 'node:assert/strict';
import * as stream from '../src/lib/chatstream.js';
import {askedReplies} from '../src/lib/openui.js';

const row = (role, text) => ({role, text});
const user = row('user', 'show it'), first = row('assistant', 'first reply'), second = row('assistant', 'second reply');
const note = row('system', 'Interface block check: block 1.');
const failed = row('system', 'Interface block correction failed: provider refused.');
const done = row('system', 'controller handled 0 chat actions');

test('a correction request keeps the turn open', () => {
  assert.equal(stream.unansweredRows?.([user]), true);
  assert.equal(stream.unansweredRows([user, first]), false);
  assert.equal(stream.unansweredRows([user, first, note]), true);
  assert.equal(stream.unansweredRows([user, first, note, second, done]), false);
  assert.equal(stream.unansweredRows([user, first, note, failed, done]), false);
});

test('leaving the chat during a correction does not draw the turn twice', () => {
  assert.deepEqual(stream.withoutLiveTurn([user, first, note], 'show it'), []);
  const closed = [user, first, note, second, done];
  assert.deepEqual(stream.withoutLiveTurn(closed, 'show it'), closed);
  const gaveUp = [user, first, note, failed, done];
  assert.deepEqual(stream.withoutLiveTurn(gaveUp, 'show it'), gaveUp);
});

test('the partial reply of a lost reader leaves out the recorded first reply', () => {
  assert.equal(stream.unrecordedReply('first reply\n\nsecond re', [user, first, note]), 'second re');
});

test('after a failed correction the reply keeps its warning, and the live turn draws it one time', () => {
  assert.deepEqual([...askedReplies([user, first, note, failed])], []);
  assert.deepEqual([...askedReplies([user, first, note, second, note, failed])], [1]);
  const turn = stream.streamTurn('show it', 0, 1);
  stream.applyEvent(turn, 'delta', 'first reply');
  stream.applyEvent(turn, 'delta', '\n\n');
  stream.applyEvent(turn, 'correction', {text: note.text});
  stream.applyEvent(turn, 'correction', {text: failed.text});
  stream.finishTurn(turn, {text: 'first reply'});
  assert.equal(turn.parts.filter(p => p.kind === 'text' && p.text.includes('first reply')).length, 1);
});
