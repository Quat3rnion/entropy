import assert from 'node:assert/strict';
import test from 'node:test';
import {parseWait, queueRows, filterCards, planChecklist, todoState, reviewState, groupEvents, usageStats, redact, relTime, activeFilterCount} from '../src/lib/format.js';

test('wait reasons from controller debug text become readable text', () => {
  assert.equal(parseWait('NotReady(Draft)').text, 'Not ready: card is draft');
  const deps = parseWait('UnfinishedDependencies(["a1", "b2"])');
  assert.deepEqual(deps.ids, ['a1', 'b2']);
  assert.match(deps.text, /2 unfinished dependencies/);
  assert.equal(parseWait('AlreadyRunning').kind, 'running');
  assert.match(parseWait('CapacityFull { active: 2, capacity: 2 }').text, /2 of 2/);
  assert.equal(parseWait('Strange').text, 'Strange');
  assert.equal(parseWait(undefined).text, 'No reason reported');
});

test('queue rows keep the controller order and mark the reserved row as next', () => {
  const board = {cards: [{id: 'a', title: 'A'}, {id: 'b', title: 'B'}], decisions: [
    {card_id: 'b', decision: 'reserved'}, {card_id: 'a', decision: 'waiting', reason: 'AlreadyRunning'}, {card_id: 'gone', decision: 'waiting', reason: 'x'}]};
  const rows = queueRows(board);
  assert.deepEqual(rows.map(r => [r.position, r.cardId, r.next]), [[1, 'b', true], [2, 'a', false], [3, 'gone', false]]);
  assert.equal(rows[2].card, null);
  assert.deepEqual(queueRows(null), []);
});

test('card filters combine status, priority, owner and text', () => {
  const cards = [{id: '1', title: 'Fix parser', body: '', status: 'ready', priority: 2}, {id: '2', title: 'Docs', body: 'parser notes', status: 'done', priority: 0}, {id: '3', title: 'Cleanup', body: '', status: 'ready', priority: -1}];
  const base = {status: [], owner: 'all', priority: 'all', search: ''};
  assert.equal(filterCards(cards, base).length, 3);
  assert.deepEqual(filterCards(cards, {...base, status: ['ready']}).map(c => c.id), ['1', '3']);
  assert.deepEqual(filterCards(cards, {...base, priority: 'high'}).map(c => c.id), ['1']);
  assert.deepEqual(filterCards(cards, {...base, priority: 'low'}).map(c => c.id), ['3']);
  assert.deepEqual(filterCards(cards, {...base, search: 'PARSER'}).map(c => c.id), ['1', '2']);
  const meta = {1: {owner: 'ann'}, 2: {owner: ''}};
  assert.deepEqual(filterCards(cards, {...base, owner: 'ann'}, meta).map(c => c.id), ['1']);
  assert.deepEqual(filterCards(cards, {...base, owner: 'unclaimed'}, meta).map(c => c.id), ['2']);
  assert.equal(activeFilterCount({...base, status: ['x'], search: 'q'}), 2);
});

test('plan progress counts only the Steps section', () => {
  const md = '# Plan\n- [x] not counted\n## Steps\n- [x] one\n- [ ] two\n* [X] three\n### Notes\n- [ ] nested heading ends nothing\n## Other\n- [ ] not counted';
  const c = planChecklist(md);
  assert.equal(c.total, 3); assert.equal(c.done, 2);
  assert.deepEqual(planChecklist('no steps here'), {items: [], done: 0, total: 0});
});

test('a todo is ready only when every dependency is a known done todo', () => {
  const all = [{id: 'a', text: 'A', done: true}, {id: 'b', text: 'B', done: false}];
  assert.equal(todoState({id: 'c', done: false, dependencies: ['a']}, all).state, 'ready');
  const blocked = todoState({id: 'c', done: false, dependencies: ['a', 'b', 'ghost']}, all);
  assert.equal(blocked.state, 'blocked');
  assert.deepEqual(blocked.waiting.map(w => w.why), ['not done', 'unknown todo']);
  assert.equal(todoState({id: 'c', done: true, dependencies: ['b']}, all).state, 'done');
});

test('a review applies only to the revision that was reviewed', () => {
  assert.deepEqual(reviewState({revision: 'r1', reviewed_revision: null}), {reviewed: false, stale: false});
  assert.deepEqual(reviewState({revision: 'r2', reviewed_revision: 'r1'}), {reviewed: true, stale: true});
  assert.deepEqual(reviewState({revision: 'r1', reviewed_revision: 'r1'}), {reviewed: true, stale: false});
});

test('events group by consecutive phase in sequence order', () => {
  const g = groupEvents([{seq: 3, kind: 'attempt.reserved'}, {seq: 1, kind: 'card.created'}, {seq: 2, kind: 'card.ready'}]);
  assert.deepEqual(g.map(x => [x.phase, x.events.length]), [['card', 2], ['attempt', 1]]);
  assert.deepEqual(groupEvents(null), []);
});

test('usage keeps missing cost as null and computes cache share', () => {
  const s = usageStats({input_tokens: 60, output_tokens: 10, cache_read_tokens: 30, cache_write_tokens: 10, cost: null});
  assert.equal(s.cost, null); assert.equal(s.total, 70); assert.equal(s.cacheShare, 0.3);
  assert.equal(usageStats({input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost: 0}).cacheShare, null);
  assert.equal(usageStats(null), null);
});

test('secret-looking names and token-shaped values are redacted', () => {
  const out = redact({name: 'srv', env: {API_TOKEN: 'abc', REGION: 'eu', other: 'sk-abcdefghijklmnop'}, headers: [{Authorization: 'Bearer x'}]});
  assert.equal(out.name, 'srv'); assert.equal(out.env.API_TOKEN, '[redacted]'); assert.equal(out.env.REGION, 'eu');
  assert.equal(out.env.other, '[redacted]'); assert.equal(out.headers[0].Authorization, '[redacted]');
});

test('relative time handles bad input', () => {
  const now = Date.parse('2026-01-01T00:10:00Z');
  assert.equal(relTime('2026-01-01T00:07:00Z', now), '3m ago');
  assert.equal(relTime('nope', now), 'unknown');
});

import {shortId} from '../src/lib/format.js';
test('short ids drop the kind prefix', () => {
  assert.equal(shortId('card-8aaa3333-e482-4502'), '8aaa3333');
  assert.equal(shortId('deadbeef-0000-0000'), 'deadbeef');
  assert.equal(shortId(''), '');
});

import {outputSpeed, speedText, usageTiles} from '../src/lib/format.js';
test('output speed: the controller value wins; null is unknown; a missing field is derived and marked; nothing else is invented', () => {
  const u = {input_tokens: 100, output_tokens: 500, cache_read_tokens: 10, cache_write_tokens: 0, cost: null, latency_ms: 10000, records: 2};
  assert.deepEqual([outputSpeed({...u, output_tokens_per_second: 42.5}).state, outputSpeed({...u, output_tokens_per_second: 42.5}).source, outputSpeed({...u, output_tokens_per_second: 42.5}).text], ['known', 'controller', '42.5']);
  const n = outputSpeed({...u, output_tokens_per_second: null}); assert.deepEqual([n.state, n.text, n.value], ['unknown', 'unknown', null]); assert.match(n.why, /no timing/);
  assert.match(outputSpeed({...u, records: 0, output_tokens_per_second: null}).why, /No usage has been recorded/);
  const d = outputSpeed(u); assert.deepEqual([d.state, d.source, d.text], ['known', 'derived', '50.0']); assert.match(d.why, /Derived in this page/);
  assert.equal(outputSpeed({...u, latency_ms: 0}).state, 'unknown'); assert.equal(outputSpeed({...u, records: 0}).state, 'unknown'); assert.equal(outputSpeed(null).state, 'loading'); assert.equal(outputSpeed({...u, output_tokens_per_second: 'fast'}).state, 'unknown', 'a non-number is unknown, not derived');
  assert.equal(speedText(7.234), '7.2'); assert.equal(speedText(123.4), '123'); assert.equal(speedText(12345.6), '12,346');
});
test('usage tiles lead with speed and keep unknown values unknown', () => {
  const tiles = usageTiles({input_tokens: 1, output_tokens: 2, cache_read_tokens: 3, cache_write_tokens: 4, cost: null, latency_ms: 5, records: 1, output_tokens_per_second: null});
  assert.deepEqual(tiles.map(x => x.key), ['speed', 'output', 'input', 'cache', 'cost', 'latency']); assert.deepEqual([tiles[0].value, tiles[0].unit, tiles[0].tone], ['unknown', '', 'unknown']); assert.equal(tiles[4].value, 'not reported'); assert.equal(tiles[3].value, '3 / 4');
  const k = usageTiles({input_tokens: 1, output_tokens: 2, cache_read_tokens: 0, cache_write_tokens: 0, cost: 0.5, latency_ms: 2000, records: 1, output_tokens_per_second: 1}); assert.deepEqual([k[0].value, k[0].unit, k[4].value], ['1.0', 'tok/s', '0.5000']); assert.deepEqual(usageTiles(null), []);
});
