import test from 'node:test';
import assert from 'node:assert/strict';
import {applyEvent, answerText, streamTurn} from '../src/lib/chatstream.js';
import {harnessNotice} from '../src/lib/harnessNotice.js';
import {chatHistory} from '../src/lib/toolfmt.js';

test('a repeated harness notice stays between deltas without changing the final answer', () => {
  const turn = streamTurn('Question', '', 't');
  const notice = {id: 'n1', kind: 'plugin', event: 'tool_call', outcome: 'blocked', reason: 'private'};
  for (const [name, data] of [['delta', 'First. '], ['harness_notice', notice], ['harness_notice', notice],
    ['delta', 'Last.'], ['done', {text: 'First. Last.', model: 'test'}]]) applyEvent(turn, name, data);
  assert.deepEqual(turn.parts.map(p => p.kind), ['text', 'harness_notice', 'text']);
  assert.equal(answerText(turn), 'First. Last.');
  assert.ok(!JSON.stringify(turn).includes('private'));
});

test('recorded and live notices accept the same bounded facts, not arbitrary plugin content', () => {
  const value = {id: 'n2', kind: 'plugin', event: 'model_request', outcome: 'failed', output: 'private output'};
  assert.deepEqual(harnessNotice(value), {id: 'n2', tone: 'warn', summary: 'Plugin hook failed during the model request.'});
  assert.deepEqual(harnessNotice(JSON.stringify(value)), harnessNotice(value));
  for (const bad of [null, 'not JSON', {...value, id: 'x'.repeat(129)}, {...value, id: ''}, {...value, outcome: 'open'},
    {...value, event: '__proto__'}, {...value, kind: 'custom'}, ...[-1, 0.1, '42', Infinity, 2 ** 54].map(n =>
      ({id: 'n3', kind: 'compaction', before_tokens: n, after_tokens: 0}))]) assert.equal(harnessNotice(bad), null);
});

test('recorded notices keep their place without changing the echo or old system rows', () => {
  const row = (role, text) => ({role, text});
  const [sys, user, notice, assistant] = chatHistory([
    row('system', 'old system text'), row('user', 'hello'), row('harness_notice', '{}'), row('assistant', 'hello')
  ]);
  assert.deepEqual([sys.text, user.role, notice.role, assistant.echo], ['old system text', 'user', 'harness_notice', true]);
});

test('a notice after the last delta stays after the final corrected answer', () => {
  const turn = streamTurn('q', '', 't');
  applyEvent(turn, 'delta', 'v1');
  applyEvent(turn, 'harness_notice', {id: 'n1', kind: 'plugin', event: 'turn_end', outcome: 'failed'});
  applyEvent(turn, 'done', {text: 'v2'});
  assert.deepEqual(turn.parts.map(p => p.text ?? p.kind), ['v2', 'harness_notice']);
});
