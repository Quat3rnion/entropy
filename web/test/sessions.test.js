import {test} from 'node:test';
import assert from 'node:assert/strict';
import {searchSafe, sessionSearchPath, searchProblem, searchCursor, SESSION_SEARCH_PAGE, RECONCILE_OUTCOMES, canReconcile, reconciledStatus, withStatus, reclaimFormError, RECLAIM_MAX_SECS, RECLAIM_MAX_LIMIT} from '../src/lib/sessions.js';

test('reclaim form validation mirrors the controller bounds before sending', () => {
  assert.equal(reclaimFormError(60, 2), '');
  assert.equal(reclaimFormError(1, 1), '');
  assert.equal(reclaimFormError(RECLAIM_MAX_SECS, RECLAIM_MAX_LIMIT), '');
  for (const bad of [0, -5, 1.5, RECLAIM_MAX_SECS + 1, 1e21, '', ' ', undefined, null, NaN, 'abc'])
    assert.match(reclaimFormError(bad, 2), /Stale after/, String(bad));
  for (const bad of [0, -1, 2.5, RECLAIM_MAX_LIMIT + 1, 4294967296, '', undefined, NaN])
    assert.match(reclaimFormError(60, bad), /Failure limit/, String(bad));
});

test('6.03 search path: any text and project go out percent-encoded, with an explicit page limit', () => {
  assert.equal(sessionSearchPath('prj-1', ' deploy '), `/sessions/search?project=prj-1&q=deploy&limit=${SESSION_SEARCH_PAGE}`);
  assert.equal(sessionSearchPath('prj-1', 'two words'), `/sessions/search?project=prj-1&q=two%20words&limit=${SESSION_SEARCH_PAGE}`);
  assert.equal(sessionSearchPath('prj-1', 'café ünicøde'), `/sessions/search?project=prj-1&q=caf%C3%A9%20%C3%BCnic%C3%B8de&limit=${SESSION_SEARCH_PAGE}`);
  // Wildcards stay intact for the controller's documented match.
  assert.equal(sessionSearchPath('prj-1', '100%'), `/sessions/search?project=prj-1&q=100%25&limit=${SESSION_SEARCH_PAGE}`);
  assert.equal(sessionSearchPath('prj-1', 'a+b'), `/sessions/search?project=prj-1&q=a%2Bb&limit=${SESSION_SEARCH_PAGE}`);
  assert.equal(sessionSearchPath('', 'x'), null);
  assert.equal(sessionSearchPath('prj-1', '   '), null);
  assert.ok(searchSafe('abc') && !searchSafe(''));
});

test('6.03 search problem only withholds the controller search without a project', () => {
  assert.equal(searchProblem('prj-1', ''), '');
  assert.equal(searchProblem('prj-1', 'ok'), '');
  assert.equal(searchProblem('prj-1', 'two words'), '');
  assert.match(searchProblem('', 'ok'), /needs a project/);
});

test('6.03 search cursor continues exclusively from the last loaded row', () => {
  assert.equal(searchCursor([]), null);
  assert.equal(searchCursor(null), null);
  assert.equal(searchCursor([{updated_at: '2026-12-13T00:00:00Z', id: 'ses-1'}]), '2026-12-13T00:00:00Z|ses-1');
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

test('OP-5 reclaim text says that a card keeps its status and names blocked cards; an older controller sends no blocked list', async () => {
  const {reclaimText} = await import('../src/lib/sessions.js');
  assert.equal(reclaimText({reclaimed: []}), 'No run was marked as failed.');
  assert.equal(reclaimText({reclaimed: ['a']}), '1 card keeps its status until you release it.');
  assert.equal(reclaimText({reclaimed: ['a'], blocked: ['b', 'c']}), '1 card keeps its status until you release it. Blocked 2 cards at the failure limit.');
  assert.equal(reclaimText({reclaimed: [], blocked: ['b']}), 'Blocked 1 card at the failure limit.');
  assert.equal(reclaimText({failed_runs: 2, reclaimed: ['a'], blocked: ['b']}), 'Marked 2 stale runs as failed. 1 card keeps its status until you release it. Blocked 1 card at the failure limit.');
  assert.equal(reclaimText({failed_runs: 1, reclaimed: []}), 'Marked 1 stale run as failed.');
  assert.equal(reclaimText(null), '');
});

test('reclaim targets are open runs that were silent for the whole limit; the default agrees with the stalled rule', async () => {
  const {reclaimTargets, RECLAIM_DEFAULT_SECS} = await import('../src/lib/sessions.js');
  assert.equal(RECLAIM_DEFAULT_SECS, 600);
  const now = Date.parse('2026-12-22T12:00:00Z'), run = (id, at, over = {}) => ({id, state: 'active', terminal: null, last_heartbeat: at, ...over});
  const runs = [run('build', '2026-12-22T11:55:00Z'), run('silent', '2026-12-22T11:40:00Z'), run('ended', '2026-12-22T11:00:00Z', {state: 'terminated', terminal: 'review'}), run('unreadable', '')];
  assert.deepEqual(reclaimTargets(runs, RECLAIM_DEFAULT_SECS, now).map(r => r.id), ['silent']);
  assert.deepEqual(reclaimTargets(runs, '60', now).map(r => r.id), ['build', 'silent']);
  assert.deepEqual(reclaimTargets(null, 600, now), []);
});

test('the run list is short only when it holds as many closed runs as it asked for', async () => {
  const {runsCut} = await import('../src/lib/sessions.js');
  const run = (state, terminal = null) => ({state, terminal});
  const closed = n => Array.from({length: n}, () => run('terminated', 'completed'));
  assert.equal(runsCut(null, 3), false);
  assert.equal(runsCut([run('active'), run('stale'), ...closed(2)], 3), false, 'open runs do not count');
  assert.equal(runsCut([run('active'), ...closed(3)], 3), true);
  assert.equal(runsCut(closed(5), 3), false, 'an older controller sends every run');
});
