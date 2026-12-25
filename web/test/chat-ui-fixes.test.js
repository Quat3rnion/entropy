// Regressions for the chat UI review (t_175500c9): CH-1, CH-6, CH-11, CH-12.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {recordingNote, controlText} from '../src/lib/chatstream.js';
import {restoreRows} from '../src/lib/checkpoints.js';
import {parseOpenUI, answeredBy} from '../src/lib/openui.js';

test('CH-1: the recording note names a subagent only when a subagent made the session', () => {
  const sub = recordingNote({recordingStarted: 'ses-a', parentSession: 'ses-a'});
  assert.match(sub, /subagent needs a recorded session/);
  const plain = recordingNote({recordingStarted: 'ses-b', parentSession: ''});
  assert.doesNotMatch(plain, /subagent/);
  assert.match(plain, /Recording started with this message/);
  const long = recordingNote({recordingStarted: 'ses-57e8669b-4f28-44cf-85d7-0440988c821c', parentSession: ''});
  assert.match(long, /in session 57e8669b\./, 'the note uses the short ID, as other places do');
  assert.equal(recordingNote({}), '');
});

test('CH-6: a control response keeps its line breaks, but not inside a code fence', () => {
  assert.equal(controlText('/goal: Set a goal\n/plan: Plan'), '/goal: Set a goal  \n/plan: Plan');
  assert.equal(controlText('a\n\nb'), 'a\n\nb');
  assert.equal(controlText('```\nx\ny\n```\nz'), '```\nx\ny\n```\nz');
  assert.equal(controlText(''), '');
});

test('CH-11: one restore button per turn, on the last assistant or tool row', () => {
  const rows = [
    {role: 'user', turn: 0}, {role: 'assistant', turn: 0}, {role: 'tool', turn: 0}, {role: 'assistant', turn: 0},
    {role: 'user', turn: 4}, {role: 'assistant', turn: 4, reverted: true},
    {role: 'user', turn: 6}, {role: 'tool', turn: 6},
  ];
  assert.deepEqual([...restoreRows(rows)], [3, 7]);
  assert.deepEqual([...restoreRows(null)], []);
});

test('CH-12: a recorded block is answered when the next operator message is one of its button messages', () => {
  const p = parseOpenUI('root = Row([Button("Accept", "primary", "yes"), Button("Reject", "destructive")])');
  assert.equal(p.ok, true);
  assert.equal(answeredBy(p, '[Accept] yes'), true);
  assert.equal(answeredBy(p, '[Reject]\nSize: L'), true);
  assert.equal(answeredBy(p, 'Plan: [Reject]'), true);
  assert.equal(answeredBy(p, 'please do something else'), false);
  assert.equal(answeredBy(p, ''), false);
  assert.equal(answeredBy({ok: false}, '[Accept] yes'), false);
});
