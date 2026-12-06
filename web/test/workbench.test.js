import assert from 'node:assert/strict';
import test from 'node:test';
import {stallOf, applyCard, runPresence, redactText, redactDeep, level, worst, connection, THRESHOLDS, sessionRows, toggleIn, splitInjections, activeJobs, feedRows, makeReceipt, pushReceipt} from '../src/lib/format.js';
import {sanitize, DEFAULTS} from '../src/lib/prefs.js';

test('log text redaction masks token shapes, bearer values and secret assignments', () => {
  assert.equal(redactText('Authorization: Bearer abcd1234efgh5678'), 'Authorization: [redacted]');
  assert.equal(redactText('call with sk-abcdefghijkl now'), 'call with [redacted] now');
  assert.equal(redactText('api_key=hunter2 region=eu'), 'api_key=[redacted] region=eu');
  assert.equal(redactText('password: "p w" ok'), 'password: [redacted] ok');
  assert.equal(redactText('plain text with no secret'), 'plain text with no secret');
  assert.equal(redactText(null), '');
  const deep = redactDeep({kind: 'tool', detail: 'token=abc123 done', env: {API_TOKEN: 'x'}, list: ['Bearer abcdefghijkl']});
  assert.deepEqual(deep, {kind: 'tool', detail: 'token=[redacted] done', env: {API_TOKEN: '[redacted]'}, list: ['Bearer [redacted]']});
});

test('health levels use amber and red thresholds and unknown stays unknown', () => {
  const [a, r] = THRESHOLDS.latencyMs;
  assert.equal(level(a - 1, [a, r]), 'ok'); assert.equal(level(a, [a, r]), 'warn'); assert.equal(level(r, [a, r]), 'bad');
  assert.equal(level(null, [a, r]), 'unknown'); assert.equal(level(undefined, [a, r]), 'unknown');
  assert.equal(worst(['ok', 'warn', 'ok']), 'warn'); assert.equal(worst(['ok', 'bad', 'warn']), 'bad'); assert.equal(worst([]), 'ok');
});

test('connection text never claims a connection without a recent successful check', () => {
  const now = 1_000_000;
  assert.equal(connection(null, now).tone, 'unknown');
  assert.equal(connection({at: now, ms: 20, status: 'ok', error: ''}, now).text, 'Controller connected');
  assert.equal(connection({at: now, ms: 2000, status: 'ok', error: ''}, now).tone, 'bad');
  assert.equal(connection({at: now, ms: null, status: 'unreachable', error: 'boom'}, now).tone, 'bad');
  assert.equal(connection({at: now - 60_000, ms: 20, status: 'ok', error: ''}, now).tone, 'warn');
  assert.match(connection({at: now, ms: 20, status: 'degraded', error: ''}, now).text, /degraded/);
});

test('session rows search, filter, pin first and hide archived by default', () => {
  const list = [
    {id: 's1', goal: 'Fix race', agent: 'worker', status: 'running', project: 'p', updated_at: '2026-01-01T00:00:03Z'},
    {id: 's2', goal: 'Review evidence', agent: 'reviewer', status: 'completed', project: 'p', updated_at: '2026-01-01T00:00:09Z'},
    {id: 's3', goal: 'Old run', agent: 'worker', status: 'stopped', project: 'p', updated_at: '2026-01-01T00:00:01Z'}];
  const base = {pinned: ['s1'], archived: ['s3']};
  assert.deepEqual(sessionRows(list, base).map(r => r.s.id), ['s1', 's2']);
  assert.deepEqual(sessionRows(list, {...base, filter: 'archived'}).map(r => r.s.id), ['s3']);
  assert.deepEqual(sessionRows(list, {...base, filter: 'live'}).map(r => r.s.id), ['s1']);
  assert.deepEqual(sessionRows(list, {...base, filter: 'pinned'}).map(r => r.s.id), ['s1']);
  assert.deepEqual(sessionRows(list, {...base, q: 'REVIEW'}).map(r => r.s.id), ['s2']);
  assert.deepEqual(sessionRows(null), []);
  assert.deepEqual(toggleIn(['a'], 'b'), ['a', 'b']); assert.deepEqual(toggleIn(['a', 'b'], 'a'), ['b']);
});

test('injections keep controller delivery order in the pending queue and sort settled history by time', () => {
  const r = splitInjections([
    {id: '3', state: 'delivered', created_at: '2026-01-01T00:00:01Z'}, {id: '2', state: 'pending', created_at: '2026-01-01T00:00:05Z'},
    {id: '1', state: 'pending', created_at: '2026-01-01T00:00:02Z'}, {id: '4', state: 'rejected', created_at: '2026-01-01T00:00:09Z'}]);
  assert.deepEqual(r.pending.map(x => x.id), ['2', '1']); assert.deepEqual(r.settled.map(x => x.id), ['4', '3']);
  assert.deepEqual(splitInjections(null), {pending: [], settled: []});
});

test('active jobs come only from running cards, open runs and live sessions', () => {
  const cards = [{id: 'c1', title: 'A', status: 'running'}, {id: 'c2', title: 'B', status: 'ready'}, {id: 'c3', title: 'C', status: 'running'}];
  const runs = [{id: 'r1', card_id: 'c1', worker: 'w1', state: 'active', terminal: null, last_heartbeat: 't'}, {id: 'r2', card_id: 'c2', worker: 'w2', state: 'terminated', terminal: 'completed'},
    {id: 'r3', card_id: 'c2', worker: 'w3', state: 'active', terminal: null}];
  const sessions = [{id: 's1', goal: 'G', agent: 'a', status: 'waiting'}, {id: 's2', goal: 'H', agent: 'a', status: 'completed'}];
  const jobs = activeJobs({cards, runs, sessions});
  assert.deepEqual(jobs.map(j => j.key), ['card-c1', 'card-c3', 'ses-s1']); // r3 belongs to a card that is only ready: a stale run
  // SH-1: with no project open (no cards loaded) an open run is not an active job, and it never shows as "run <id>".
  const loose = [{id: 'r9', card_id: 'unknown-card', worker: 'w', state: 'active', terminal: null}, {id: 'r8', card_id: 'gone', worker: 'w', state: 'terminated', terminal: 'completed'}];
  assert.deepEqual(activeJobs({cards: [], runs: loose}), []);
  assert.equal(jobs[0].sub, 'worker w1'); assert.equal(jobs[1].sub, 'no run record: no worker reports');
  assert.deepEqual(activeJobs(), []);
});

test('a running card without an open run is marked as orphaned, and unknown when runs are not loaded', () => {
  const cards = [{id: 'c1', title: 'A', status: 'running'}, {id: 'c2', title: 'B', status: 'running'}];
  const runs = [{id: 'r1', card_id: 'c1', worker: 'w1', state: 'active', terminal: null, last_heartbeat: 't'}];
  const jobs = activeJobs({cards, runs});
  assert.equal(jobs[0].orphan, false); assert.equal(jobs[0].live, true);
  assert.equal(jobs[1].orphan, true); assert.equal(jobs[1].live, false);
  assert.match(jobs[1].sub, /no run record/);
  const unknown = activeJobs({cards, runs: null});
  assert.equal(unknown[0].orphan, null); assert.equal(unknown[0].live, false); assert.equal(unknown[0].sub, 'run record not loaded');
  assert.equal(activeJobs({sessions: [{id: 's1', goal: 'G', agent: 'a', status: 'running'}]})[0].live, true);
});

test('feed rows merge events newest first and filter by phase', () => {
  const rows = [
    {card: {id: 'a', title: 'A'}, events: [{seq: 1, kind: 'card.ready', at: '2026-01-01T00:00:01Z'}, {seq: 2, kind: 'tool.edit', at: '2026-01-01T00:00:04Z'}]},
    {card: {id: 'b', title: 'B'}, events: [{seq: 1, kind: 'attempt.reserved', at: '2026-01-01T00:00:03Z'}]}, {card: {id: 'c', title: 'C'}, events: null}];
  assert.deepEqual(feedRows(rows).map(r => r.key), ['a:2', 'b:1', 'a:1']);
  assert.deepEqual(feedRows(rows, 'tool').map(r => r.key), ['a:2']);
  assert.deepEqual(feedRows(null), []);
});

test('receipts record the outcome and are bounded, newest first', () => {
  let list = [];
  for (let i = 0; i < 60; i++) list = pushReceipt(list, makeReceipt(i % 2 === 0, 'n' + i, 't', '2026-01-01T00:00:00Z'));
  assert.equal(list.length, 50); assert.equal(list[0].text, 'n59'); assert.equal(list[0].ok, false);
  assert.deepEqual(makeReceipt(1, 'x', undefined, 'at'), {at: 'at', ok: true, text: 'x', target: ''});
});

test('pins and archive marks are sanitized lists of unique ids', () => {
  const s = sanitize({pinned: ['a', 'a', 5, '', 'b'], archived: 'nope'});
  assert.deepEqual(s.pinned, ['a', 'b']); assert.deepEqual(s.archived, []);
  assert.deepEqual(DEFAULTS.pinned, []);
});

test('runPresence: a running card is live with an open run, orphaned with an open attempt and no run, unknown when runs are not loaded', () => {
  const card = {id: 'c1', status: 'running'}, att = [{id: 'a1', reserved_at: 't0', finished_at: null}];
  assert.equal(runPresence(card, [{id: 'r1', card_id: 'c1', state: 'active', terminal: null}], att).state, 'live');
  const o = runPresence(card, [], att); assert.equal(o.state, 'orphan'); assert.equal(o.attempt.id, 'a1');
  assert.equal(runPresence(card, [{id: 'r2', card_id: 'c1', state: 'terminated', terminal: 'completed'}], att).state, 'orphan');
  assert.equal(runPresence(card, null, att).state, 'unknown');
  assert.equal(runPresence({id: 'c1', status: 'ready'}, [], att).state, null);
});

test('stallOf finds the stalled row of a running card; null when the list is not loaded', () => {
  const rows = [{card_id: 'c1', attempt_id: 'a1', last_seen: '2026-11-28T23:25:47Z', reason: 'no worker picked up the reserved attempt'}];
  assert.equal(stallOf('c1', rows).reason, 'no worker picked up the reserved attempt');
  assert.equal(stallOf('c2', rows), null);
  assert.equal(stallOf('c1', null), null);
});

test('applyCard replaces one card in a board payload by id with the controller answer', () => {
  const board = {cards: [{id: 'c1', status: 'running'}, {id: 'c2', status: 'ready'}], decisions: []};
  const next = applyCard(board, {id: 'c1', status: 'ready', title: 'x'});
  assert.equal(next.cards[0].status, 'ready'); assert.equal(next.cards[1].status, 'ready'); assert.equal(board.cards[0].status, 'running');
  assert.equal(applyCard(null, {id: 'c1'}), null);
  assert.equal(applyCard(board, null), board);
});
