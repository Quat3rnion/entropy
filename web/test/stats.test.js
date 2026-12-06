import test from 'node:test';
import assert from 'node:assert/strict';
import {fmtTokens, fmtUSD, fmtPct, fmtMs, fmtTps, fmtInt, fmtPrice, costText, sourceBadge, lookupText, presetRange, customProblem, customRange, defaultBucket, rangeOf,
  filtersFromSearch, filtersToSearch, clearStatsSearch, statsQuery, DEFAULT_FILTERS, bucketLabel, zoneOf, stackSeries, pivotByModel, niceCeil, heatmapLayout, sortRows, nextSort,
  overrideProblem, overrideBody, overrideForm, emptyOverride, rowTokens} from '../src/lib/stats.js';

test('tokens: 1.2k, 3.4M, 1.1B; unknown for null', () => {
  assert.equal(fmtTokens(0), '0'); assert.equal(fmtTokens(950), '950'); assert.equal(fmtTokens(1000), '1k'); assert.equal(fmtTokens(1234), '1.2k');
  assert.equal(fmtTokens(123456), '123k'); assert.equal(fmtTokens(3.4e6), '3.4M'); assert.equal(fmtTokens(1.1e9), '1.1B');
  assert.equal(fmtTokens(null), 'unknown'); assert.equal(fmtTokens(undefined), 'unknown'); assert.equal(fmtTokens(NaN), 'unknown');
});
test('USD: adaptive precision; zero is $0.00; null is unknown', () => {
  assert.equal(fmtUSD(0.0042), '$0.0042'); assert.equal(fmtUSD(0.00004219), '$0.000042'); assert.equal(fmtUSD(0.42), '$0.42'); assert.equal(fmtUSD(1.234), '$1.23');
  assert.equal(fmtUSD(1234.4), '$1,234'); assert.equal(fmtUSD(0), '$0.00'); assert.equal(fmtUSD(null), 'unknown');
});
test('percent, ms, tok/s, ints, prices', () => {
  assert.equal(fmtPct(0.4213), '42.1%'); assert.equal(fmtPct(1), '100%'); assert.equal(fmtPct(null), 'unknown');
  assert.equal(fmtMs(420.4), '420 ms'); assert.equal(fmtMs(1234), '1.2 s'); assert.equal(fmtMs(125000), '2m 05s'); assert.equal(fmtMs(null), 'unknown');
  assert.equal(fmtTps(38.24), '38.2 tok/s'); assert.equal(fmtTps(null), 'unknown');
  assert.equal(fmtInt(12345), '12,345'); assert.equal(fmtPrice(3), '$3'); assert.equal(fmtPrice(0.3), '$0.3');
});
test('cost text: unknown, partial with the unpriced count, complete', () => {
  assert.equal(costText(null, 0), 'unknown'); assert.equal(costText(null, 4), 'unknown (4 unpriced)');
  assert.equal(costText(1.234, 4), '$1.23 + 4 unpriced'); assert.equal(costText(1.234, 0), '$1.23'); assert.equal(costText(0, 0), '$0.00');
});
test('price source badges and the lookup line', () => {
  assert.deepEqual(sourceBadge('models.dev:anthropic/claude-sonnet-4-5'), {label: 'models.dev', tone: 'info', title: 'models.dev:anthropic/claude-sonnet-4-5'});
  assert.equal(sourceBadge('override').label, 'override'); assert.equal(sourceBadge('reported').label, 'reported');
  assert.equal(sourceBadge('unknown').label, 'unknown'); assert.equal(sourceBadge(null).tone, 'warn');
  assert.equal(lookupText({price: {input: 3, output: 15}, source: 'models.dev:anthropic/claude-sonnet-4-5', priced: true}), 'models.dev:anthropic/claude-sonnet-4-5 · $3 / $15 per 1M');
  assert.equal(lookupText({price: {input: 3, output: 15, cache_read: 0.3}, source: 'override'}), 'override · $3 / $15 per 1M · cache read $0.3');
  assert.equal(lookupText({price: null, source: 'unknown', priced: false}), 'No price known (unknown).');
  assert.equal(lookupText({price: {input: 3, output: 15, context_over_200k: {input: 6, output: 22.5}}, source: 'override'}), 'override · $3 / $15 per 1M · above 200k context $6 / $22.5');
  assert.equal(lookupText({price: {free: true, input: 0, output: 0}, source: 'override'}), 'override · free');
  assert.equal(lookupText({price: {input: 0, output: 0, per_call: 0.15}, source: 'override'}), 'override · $0.15 per call');
});
test('presets map to from/to at now; All is range=all', () => {
  const now = Date.parse('2026-12-02T12:00:00Z');
  assert.deepEqual(presetRange('1h', now), {from: '2026-12-02T11:00:00.000Z', to: '2026-12-02T12:00:00.000Z'});
  assert.deepEqual(presetRange('7d', now), {from: '2026-11-25T12:00:00.000Z', to: '2026-12-02T12:00:00.000Z'});
  assert.deepEqual(presetRange('90d', now).from, '2026-09-03T12:00:00.000Z');
  assert.deepEqual(presetRange('all', now), {all: true}); assert.equal(presetRange('5y', now), null);
  assert.equal(defaultBucket(presetRange('24h', now)), 'hour'); assert.equal(defaultBucket(presetRange('30d', now)), 'day');
  assert.equal(defaultBucket(presetRange('90d', now)), 'day'); assert.equal(defaultBucket({all: true}), 'week');
  assert.equal(defaultBucket(customRange('2026-01-01', '2026-12-01')), 'week');
});
test('custom range: validation and UTC days with the end day included', () => {
  assert.equal(customProblem('', '2026-11-02'), 'Choose both dates.');
  assert.equal(customProblem('2026-11-05', '2026-11-02'), 'The start date is after the end date.');
  assert.equal(customProblem('2026-02-30', '2026-03-02'), 'Enter dates as YYYY-MM-DD.');
  assert.equal(customProblem('2026-11-02', '2026-11-02'), '');
  assert.deepEqual(customRange('2026-11-01', '2026-11-30'), {from: '2026-11-01T00:00:00.000Z', to: '2026-11-30T23:59:59.999Z'}, 'inclusive bounds');
  assert.match(customProblem('2025-01-01', '2026-02-05'), /400 days or less/); assert.equal(customProblem('2025-01-01', '2026-02-04'), '');
  assert.equal(customRange('2026-11-05', '2026-11-01'), null);
});
test('URL query round trip keeps other keys and leaves defaults out', () => {
  const f = {range: 'custom', from: '2026-11-01', to: '2026-11-30', project: 'p-1', kind: 'card', provider: 'anthropic', model: 'claude-sonnet-4-5', bucket: 'week'};
  const q = filtersToSearch(f, new URLSearchParams('view=stats&project=p-9'));
  assert.equal(q.get('view'), 'stats'); assert.equal(q.get('project'), 'p-9', 'the open project is not the stats filter'); assert.equal(q.get('sproject'), 'p-1');
  assert.deepEqual(filtersFromSearch('?' + q.toString()), f);
  assert.equal(filtersToSearch(DEFAULT_FILTERS, new URLSearchParams('view=stats')).toString(), 'view=stats');
  assert.deepEqual(filtersFromSearch(''), {...DEFAULT_FILTERS});
  assert.deepEqual(filtersFromSearch('?range=custom&from=2026-11-05&to=2026-11-01'), {...DEFAULT_FILTERS}, 'an invalid custom range falls back');
  assert.deepEqual(filtersFromSearch('?range=bogus&kind=evil&bucket=year'), {...DEFAULT_FILTERS});
  assert.equal(clearStatsSearch('view=stats&range=30d&kind=chat').toString(), 'view=stats');
});
test('request query: from/to or range=all, encoded ids, optional params only when set', () => {
  const now = Date.parse('2026-12-02T12:00:00Z');
  assert.equal(statsQuery(DEFAULT_FILTERS, now), '?from=2026-11-25T12%3A00%3A00.000Z&to=2026-12-02T12%3A00%3A00.000Z&project=all');
  assert.equal(statsQuery({...DEFAULT_FILTERS, range: 'all', project: 'p-1', kind: 'chat', provider: 'or', model: 'anthropic/claude-x', bucket: 'day'}, now), '?range=all&project=p-1&provider=or&model=anthropic%2Fclaude-x&kind=chat&bucket=day');
  assert.equal(statsQuery({...DEFAULT_FILTERS, range: 'custom', from: '2026-11-05', to: '2026-11-01'}, now), null);
  assert.deepEqual(rangeOf({...DEFAULT_FILTERS, range: 'all'}), {all: true});
});
test('bucket labels: hours in the given zone, days and weeks as UTC dates', () => {
  assert.equal(bucketLabel('2026-11-03T14:00:00Z', 'hour', {tz: 'UTC'}), 'Tue 3 Nov, 14:00');
  assert.equal(bucketLabel('2026-11-03T14:00:00Z', 'hour', {tz: 'Europe/Berlin', short: true}), '15:00');
  assert.equal(bucketLabel('2026-11-03T00:00:00Z', 'day', {tz: 'America/New_York'}), 'Tue 3 Nov 2026', 'a UTC day stays on its date in any zone');
  assert.equal(bucketLabel('2026-11-02T00:00:00Z', 'week'), 'Week of Mon 2 Nov 2026');
  assert.equal(bucketLabel('2026-11-02T00:00:00Z', 'day', {short: true}), '2 Nov');
  assert.equal(zoneOf('hour', 'Europe/Berlin'), 'Europe/Berlin'); assert.equal(zoneOf('day', 'Europe/Berlin'), 'UTC');
});
test('stacked series: cumulative parts, max, null counted as a gap', () => {
  const {stacks, max} = stackSeries([{input: 10, output: 5, cache_read: 0, cache_write: 1}, {input: 2, output: null, cache_read: 20, cache_write: 0}], ['input', 'output', 'cache_read', 'cache_write']);
  assert.equal(max, 22); assert.equal(stacks[0].total, 16);
  assert.deepEqual(stacks[0].parts.map(p => [p.y0, p.y1]), [[0, 10], [10, 15], [15, 15], [15, 16]]);
  assert.deepEqual(stacks[1].gaps, ['output']); assert.deepEqual(stacks[1].parts[2], {key: 'cache_read', value: 20, y0: 2, y1: 22});
  const pv = pivotByModel([{model: 'other', points: [{t: '2026-11-02T00:00:00Z', cost: 1, tokens: 9}]}, {model: 'a', points: [{t: '2026-11-02T00:00:00Z', cost: null, tokens: 3}, {t: '2026-11-01T00:00:00Z', cost: 2, tokens: 4}]}]);
  assert.deepEqual(pv.models, ['a', 'other']); assert.deepEqual(pv.rows.map(r => r.t), ['2026-11-01T00:00:00Z', '2026-11-02T00:00:00Z']); assert.equal(pv.rows[1].a, null);
  assert.equal(niceCeil(0), 1); assert.equal(niceCeil(13), 20); assert.equal(niceCeil(0.0042), 0.005); assert.equal(niceCeil(5), 5);
  assert.equal(rowTokens({input: 1, output: 2, cache_read: 3, cache_write: null, reasoning: 99}), 6);
});
test('heatmap: Monday week columns, weekday rows, empty days and padding', () => {
  // 2026-11-04 is a Wednesday; 2026-11-17 a Tuesday.
  const rows = [{date: '2026-11-04', requests: 4, tokens: 100}, {date: '2026-11-10', requests: 8, tokens: 50}, {date: '2026-11-17', requests: 1, tokens: 0}, {date: '2026-10-01', requests: 99}];
  const h = heatmapLayout(rows, {from: '2026-11-04', to: '2026-11-17'});
  assert.equal(h.weeks.length, 3); assert.ok(h.weeks.every(w => w.length === 7));
  assert.deepEqual(h.weeks[0].slice(0, 2), [null, null], 'Mon and Tue before the first day are padding');
  assert.deepEqual([h.weeks[0][2].date, h.weeks[0][2].value, h.weeks[0][2].level], ['2026-11-04', 4, 2]);
  assert.deepEqual([h.weeks[0][3].date, h.weeks[0][3].value, h.weeks[0][3].level, h.weeks[0][3].row], ['2026-11-05', 0, 0, null], 'an empty day is 0, not padding');
  assert.equal(h.weeks[1][1].level, 4); assert.equal(h.weeks[2][1].date, '2026-11-17'); assert.deepEqual(h.weeks[2].slice(2), [null, null, null, null, null]);
  assert.equal(h.max, 8, 'a day outside the range does not set the max'); assert.equal(h.days, 14);
  assert.equal(heatmapLayout(rows, {from: '2026-11-04', to: '2026-11-17', metric: 'tokens'}).weeks[0][2].level, 4);
  assert.deepEqual(heatmapLayout([], {}), {weeks: [], max: 0, days: 0});
  assert.equal(heatmapLayout(rows.slice(0, 3)).days, 14, 'without a range the rows set it');
});
test('sorting: numbers and text, unknown always last, stable ties; header presses flip', () => {
  const rows = [{n: 'b', v: 2}, {n: 'a', v: null}, {n: 'c', v: 10}, {n: 'd', v: 2}];
  assert.deepEqual(sortRows(rows, 'v', 'desc').map(r => r.n), ['c', 'b', 'd', 'a']);
  assert.deepEqual(sortRows(rows, 'v', 'asc').map(r => r.n), ['b', 'd', 'c', 'a']);
  assert.deepEqual(sortRows(rows, 'n', 'asc').map(r => r.n), ['a', 'b', 'c', 'd']);
  assert.deepEqual(sortRows(rows, r => r.v === null ? null : -r.v, 'asc').map(r => r.n), ['c', 'b', 'd', 'a']);
  assert.deepEqual(nextSort(null, 'cost'), {key: 'cost', dir: 'desc'}); assert.deepEqual(nextSort({key: 'cost', dir: 'desc'}, 'cost'), {key: 'cost', dir: 'asc'});
  assert.deepEqual(nextSort({key: 'cost', dir: 'asc'}, 'name', 'asc'), {key: 'name', dir: 'asc'});
});
test('price override form: validation and the PUT body', () => {
  const f = {...emptyOverride(), provider_id: 'or', model_id: 'm/x'};
  assert.equal(overrideProblem(emptyOverride()), 'Choose a provider.'); assert.equal(overrideProblem({...f, model_id: ''}), 'Choose a model.');
  assert.match(overrideProblem(f), /input price/); assert.equal(overrideProblem({...f, free: true}), '');
  assert.match(overrideProblem({...f, input: '3', output: '-1'}), /Output/); assert.match(overrideProblem({...f, input: '3', output: '15', cache_read: 'abc'}), /Cache read/);
  assert.equal(overrideProblem({...f, input: '3', output: '15'}), '');
  assert.deepEqual(overrideBody({...f, input: '3', output: '15', cache_read: '0.3', cache_write: ' '}), {provider_id: 'or', model_id: 'm/x', input: 3, output: 15, cache_read: 0.3});
  assert.deepEqual(overrideBody({...f, input: '3', free: true}), {provider_id: 'or', model_id: 'm/x', input: 0, output: 0, free: true});
  assert.deepEqual(overrideForm({provider_id: 'or', model_id: 'x', input: 1, output: 2, cache_read: null}), {...emptyOverride(), provider_id: 'or', model_id: 'x', input: '1', output: '2'});
  const image = {...f, model_id: 'capability:image_generate'};
  assert.match(overrideProblem(image), /USD per call/);
  assert.equal(overrideProblem({...image, per_call: '0.25'}), '');
  assert.deepEqual(overrideBody({...image, per_call: '0.25'}), {provider_id:'or', model_id:'capability:image_generate', input:0, output:0, per_call:0.25});
});

test('OP-8 niceTicks: even 1-2-5 steps from zero; an empty range has no axis', async () => {
  const {niceTicks} = await import('../src/lib/stats.js');
  assert.deepEqual(niceTicks(0), []); assert.deepEqual(niceTicks(null), []);
  assert.deepEqual(niceTicks(0.5), [0, 0.2, 0.4, 0.6]);
  assert.deepEqual(niceTicks(1234), [0, 500, 1000, 1500]);
  assert.deepEqual(niceTicks(1), [0, 0.5, 1]);
  assert.deepEqual(niceTicks(0.38), [0, 0.1, 0.2, 0.3, 0.4]);
  for (const v of [0.0042, 3, 77, 9999]) { const t = niceTicks(v); assert.ok(t.at(-1) >= v, `${v}`); assert.ok(t.length >= 3 && t.length <= 6, `${v}: ${t}`); assert.equal(new Set(t.map(x => fmtUSD(x))).size, t.length, `${v} repeats a label`); }
});
