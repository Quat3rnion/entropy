import {test} from 'node:test';
import assert from 'node:assert/strict';
import {searchSafe, sessionSearchPath, searchProblem, RECONCILE_OUTCOMES, canReconcile, reconciledStatus, withStatus} from '../src/lib/sessions.js';

test('m724 search path: raw-safe text and project go out unchanged, others are not sent', () => {
  assert.equal(sessionSearchPath('prj-1', ' deploy '), '/sessions/search?project=prj-1&q=deploy');
  assert.equal(sessionSearchPath('prj-1', 'web/src@main:v1.2_x+y~z'), '/sessions/search?project=prj-1&q=web/src@main:v1.2_x+y~z');
  assert.equal(sessionSearchPath('prj-1', 'two words'), null);
  for (const bad of ['a%20', 'a&b', 'a#b', 'a?b', 'a=b', 'é']) assert.equal(sessionSearchPath('prj-1', bad), null, bad);
  assert.equal(sessionSearchPath('', 'x'), null);
  assert.equal(sessionSearchPath('p&x', 'x'), null);
  assert.equal(sessionSearchPath('prj-1', '   '), null);
  assert.ok(searchSafe('abc') && !searchSafe(''));
});

test('m724 search problem explains why the controller search is not used', () => {
  assert.equal(searchProblem('prj-1', ''), '');
  assert.equal(searchProblem('prj-1', 'ok'), '');
  assert.match(searchProblem('', 'ok'), /needs a project/);
  assert.match(searchProblem('prj-1', 'two words'), /does not decode/);
});

test('m724 reconcile: only unknown sessions, only three outcomes, status read from the response', () => {
  assert.deepEqual(RECONCILE_OUTCOMES, ['completed', 'failed', 'stopped']);
  assert.equal(canReconcile({status: 'unknown'}), true);
  for (const s of ['running', 'waiting', 'stopped', 'completed', 'failed', undefined]) assert.equal(canReconcile({status: s}), false, String(s));
  assert.equal(canReconcile(null), false);
  assert.equal(reconciledStatus({session_id: 's', status: 'Completed'}), 'completed');
  assert.equal(reconciledStatus({status: 'Failed'}), 'failed');
  assert.equal(reconciledStatus({status: 'stopped'}), 'stopped');
  assert.equal(reconciledStatus({status: 'Unknown'}), null);
  assert.equal(reconciledStatus({}), null);
  assert.equal(reconciledStatus(null), null);
});

test('m724 withStatus replaces one row and keeps null lists', () => {
  const list = [{id: 'a', status: 'unknown'}, {id: 'b', status: 'running'}];
  assert.deepEqual(withStatus(list, 'a', 'failed'), [{id: 'a', status: 'failed'}, {id: 'b', status: 'running'}]);
  assert.equal(list[0].status, 'unknown');
  assert.equal(withStatus(null, 'a', 'failed'), null);
});

test('OP-5 reclaim text names reclaimed and blocked cards; an older controller sends no blocked list', async () => {
  const {reclaimText} = await import('../src/lib/sessions.js');
  assert.equal(reclaimText({reclaimed: []}), 'Reclaimed 0 cards.');
  assert.equal(reclaimText({reclaimed: ['a']}), 'Reclaimed 1 card.');
  assert.equal(reclaimText({reclaimed: ['a'], blocked: ['b', 'c']}), 'Reclaimed 1 card. Blocked 2 cards at the failure limit.');
  assert.equal(reclaimText({reclaimed: [], blocked: ['b']}), 'Reclaimed 0 cards. Blocked 1 card at the failure limit.');
  assert.equal(reclaimText({failed_runs: 2, reclaimed: ['a'], blocked: ['b']}), 'Marked 2 stale runs as failed. Reclaimed 1 card. Blocked 1 card at the failure limit.');
  assert.equal(reclaimText({failed_runs: 1, reclaimed: []}), 'Marked 1 stale run as failed. Reclaimed 0 cards.');
  assert.equal(reclaimText(null), '');
});
