import assert from 'node:assert/strict';
import test from 'node:test';
import {redactText, redactDeep, level, worst, connection, THRESHOLDS, sessionRows, toggleIn, splitInjections, activeJobs, feedRows, makeReceipt, pushReceipt} from '../src/lib/format.js';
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

test('injections split into a pending queue (oldest first) and settled history', () => {
  const r = splitInjections([
    {id: '3', state: 'delivered', created_at: '2026-01-01T00:00:01Z'}, {id: '2', state: 'pending', created_at: '2026-01-01T00:00:05Z'},
    {id: '1', state: 'pending', created_at: '2026-01-01T00:00:02Z'}, {id: '4', state: 'rejected', created_at: '2026-01-01T00:00:09Z'}]);
  assert.deepEqual(r.pending.map(x => x.id), ['1', '2']); assert.deepEqual(r.settled.map(x => x.id), ['4', '3']);
  assert.deepEqual(splitInjections(null), {pending: [], settled: []});
});

test('active jobs come only from running cards, open runs and live sessions', () => {
  const cards = [{id: 'c1', title: 'A', status: 'running'}, {id: 'c2', title: 'B', status: 'ready'}, {id: 'c3', title: 'C', status: 'running'}];
  const runs = [{id: 'r1', card_id: 'c1', worker: 'w1', state: 'active', terminal: null, last_heartbeat: 't'}, {id: 'r2', card_id: 'c2', worker: 'w2', state: 'terminated', terminal: 'completed'},
    {id: 'r3', card_id: 'c2', worker: 'w3', state: 'active', terminal: null}];
  const sessions = [{id: 's1', goal: 'G', agent: 'a', status: 'waiting'}, {id: 's2', goal: 'H', agent: 'a', status: 'completed'}];
  const jobs = activeJobs({cards, runs, sessions});
  assert.deepEqual(jobs.map(j => j.key), ['card-c1', 'card-c3', 'ses-s1']); // r3 belongs to a card that is only ready: a stale run
  assert.deepEqual(activeJobs({cards: [], runs: [{id: 'r9', card_id: 'unknown-card', worker: 'w', state: 'active', terminal: null}]}).map(j => j.key), ['run-r9']);
  assert.equal(jobs[0].sub, 'worker w1'); assert.equal(jobs[1].sub, 'no run record');
  assert.deepEqual(activeJobs(), []);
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
