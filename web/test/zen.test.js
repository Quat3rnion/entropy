import {test} from 'node:test';
import assert from 'node:assert/strict';
import {runs, toolRuns, isWorkPart, workStats, zenParts, callStats, thoughtText, workLabel, workText} from '../src/lib/zen.js';
import {sanitize} from '../src/lib/prefs.js';

const think = (a, b) => ({kind: 'thinking', text: 't', startedAt: a, endedAt: b});
const tool = (state, output = '') => ({kind: 'tool', name: 'read', args: {}, state, output});
const text = s => ({kind: 'text', text: s});
const appr = () => ({kind: 'approval', requestId: 'r1', name: 'shell'});

test('normal tool groups never hide active calls, requests, errors, denied results, or replies', () => {
  const good = tool('done', 'ok');
  for (const boundary of [appr(), tool('pending'), tool('stopped'), tool('no_result'), tool('error'), tool('done', 'error: failed'),
    tool('done', 'shell awaits operator approval'), tool('done', 'shell was denied by the operator'), tool('done', 'exit 1\nfailure'), text('answer'), {kind:'interaction'}]) {
    const groups = toolRuns([good, good, boundary, good], p => p.kind === 'tool' && p);
    assert.deepEqual(groups.map(g => g.work ? g.items.map(x => x.index) : g.index), [[0, 1], 2, 3]);
    assert.equal(groups[1].item, boundary);
  }
});

test('runs: consecutive work parts become one group; text and approvals split them; keys are first indexes', () => {
  const parts = [think(0, 6000), tool('done', 'ok'), tool('done', 'ok'), text('a'), tool('done'), appr(), tool('pending'), text('b')];
  const g = runs(parts, isWorkPart);
  assert.deepEqual(g.map(x => (x.work ? `W${x.key}:${x.items.map(i => i.index).join(',')}` : `${x.item.kind}${x.index}`)), ['W0:0,1,2', 'text3', 'W4:4', 'approval5', 'W6:6', 'text7']);
  assert.deepEqual(runs(null, isWorkPart), []);
  assert.deepEqual(runs([text('x')], isWorkPart).map(x => x.work), [false]);
});

test('workStats: counts tools and thoughts, sums known thinking time, flags errors and live parts', () => {
  assert.deepEqual(workStats([think(1000, 4000), tool('done', 'fn main'), tool('error', 'error: no such file'), think(5000, 8200)]),
    {tools: 2, thoughts: 2, errors: 1, thoughtMs: 6200, streaming: false});
  assert.equal(workStats([tool('pending')]).streaming, true);
  assert.equal(workStats([think(1000, null)]).streaming, true);
  // A recorded call has no state: an "error:" output counts as an error. A thought with no timing has no duration.
  assert.deepEqual(workStats([{kind: 'tool', state: '', output: 'error: denied path'}, think(null, null)]), {tools: 1, thoughts: 1, errors: 1, thoughtMs: null, streaming: false});
  assert.equal(workStats([tool('stopped'), tool('no_result')]).errors, 0);
  assert.deepEqual(workStats(undefined), {tools: 0, thoughts: 0, errors: 0, thoughtMs: null, streaming: false});
});

test('zenParts: stats per group; the last group is live while the turn streams', () => {
  const parts = [think(0, 2000), tool('done', 'x'), text('Here.')];
  const g = zenParts(parts, false);
  assert.equal(g.length, 2); assert.equal(g[0].stats.tools, 1); assert.equal(g[0].stats.streaming, false);
  const live = zenParts([text('Look.'), tool('done', 'x')], true);
  assert.equal(live[1].stats.streaming, true, 'between two model steps nothing is pending, but the turn still works');
  assert.equal(zenParts([tool('done', 'x'), text('a')], true)[0].stats.streaming, false, 'only the last group follows the stream');
});

test('callStats: recorded calls', () => {
  assert.deepEqual(callStats([{name: 'read', output: 'a'}, {name: 'shell', output: 'error: exit 1'}]), {tools: 2, thoughts: 0, errors: 1, thoughtMs: null, streaming: false});
  assert.equal(callStats(null).tools, 0);
});

test('labels: Worked, Working…, tool and error plurals, thought time', () => {
  assert.equal(workText({tools: 3, thoughts: 1, errors: 0, thoughtMs: 6200, streaming: false}), 'Worked \u00b7 3 tools \u00b7 thought 6s');
  assert.equal(workText({tools: 1, thoughts: 0, errors: 1, thoughtMs: null, streaming: false}), 'Worked \u00b7 1 tool \u00b7 1 error');
  assert.equal(workText({tools: 2, thoughts: 0, errors: 2, thoughtMs: null, streaming: false}), 'Worked \u00b7 2 tools \u00b7 2 errors');
  assert.equal(workLabel({tools: 0, thoughts: 1, errors: 0, thoughtMs: null, streaming: true}).head, 'Working\u2026');
  assert.equal(thoughtText({thoughts: 1, thoughtMs: 400}), 'thought <1s');
  assert.equal(thoughtText({thoughts: 1, thoughtMs: null}), 'thought');
  assert.equal(thoughtText({thoughts: 0, thoughtMs: null}), '');
});

test('prefs: zen is a stored boolean, off by default', () => {
  assert.equal(sanitize(null).zen, false);
  assert.equal(sanitize({zen: true}).zen, true);
  assert.equal(sanitize({zen: 'yes'}).zen, false);
});
