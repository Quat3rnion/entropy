// 1.03: the pending-approval agent filter stays reachable and never hides requests behind a stale choice.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {approvalScope} from '../src/lib/approvalScope.js';

const A1 = {id: 'a1', agent: 'reviewer', tool: 'bash'};
const A2 = {id: 'a2', agent: 'reviewer', tool: 'bash'};
const B1 = {id: 'b1', agent: 'worker', tool: 'write_file'};

test('all agents: every request is shown and the count is the total', () => {
  const s = approvalScope([A1, B1, A2], 'all');
  assert.deepEqual(s.agents, ['reviewer', 'worker']);
  assert.equal(s.filter, 'all');
  assert.deepEqual(s.shown.map(r => r.id), ['a1', 'b1', 'a2']);
  assert.equal(s.total, 3);
  assert.equal(s.cleared, '');
  assert.equal(s.selectable, true);
});

test('a filter narrows the list and the shown count matches the scope', () => {
  const s = approvalScope([A1, B1, A2], 'reviewer');
  assert.equal(s.filter, 'reviewer');
  assert.deepEqual(s.shown.map(r => r.id), ['a1', 'a2']);
  assert.equal(s.total, 3);
  assert.equal(s.selectable, true);
});

test('filter A, resolve every A with B remaining: B is shown and the old filter is reported as cleared', () => {
  const s = approvalScope([B1], 'reviewer');
  assert.equal(s.filter, 'all');
  assert.deepEqual(s.shown.map(r => r.id), ['b1']);
  assert.equal(s.total, 1);
  assert.equal(s.cleared, 'reviewer');
});

test('a filter that is still applied keeps its selector even with only one agent left', () => {
  // Nothing may be hidden by a control the operator cannot reach.
  const s = approvalScope([A1], 'reviewer');
  assert.equal(s.filter, 'reviewer');
  assert.equal(s.selectable, true);
  assert.equal(approvalScope([A1], 'all').selectable, false);
});

test('empty and unread lists clear an old filter without inventing rows', () => {
  assert.deepEqual(approvalScope([], 'worker'), {agents: [], filter: 'all', shown: [], total: 0, cleared: 'worker', selectable: false});
  // Before the first read the choice is kept and stays one of the options, so the selector never shows a value it cannot name.
  assert.deepEqual(approvalScope(null, 'worker'), {agents: ['worker'], filter: 'worker', shown: [], total: 0, cleared: '', selectable: true});
});

test('rows keep their identity, so a reviewed request is not rebuilt by filtering', () => {
  const rows = [A1, B1];
  assert.equal(approvalScope(rows, 'worker').shown[0], B1);
  assert.equal(approvalScope(rows, 'all').shown[1], B1);
});
