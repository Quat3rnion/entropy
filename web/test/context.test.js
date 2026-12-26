import {test} from 'node:test';
import assert from 'node:assert/strict';
import {chatModelOptions} from '../src/lib/routing.js';
import {fmtTokens, ratio, percentText, toneOf, contextView, contextFacts, normalize, chatContextPath, fromEvent, cardContexts, sessionCompactions, withLiveCompactions, cardCompactions, compactionText, windowOf, windowText, pickerTarget, pickerText, activeSkills, dropSkill} from '../src/lib/context.js';
import {harnessNotice} from '../src/lib/harnessNotice.js';

const SNAP = {scope: 'chat', scope_id: 'prj-1', model: 'halogen-v2-abliterated', tokens: 4248, window: 262144, estimated: false, compactions: 0, recorded_at: '2026-12-01T23:49:47Z'};

test('fmtTokens shortens counts', () => {
  assert.equal(fmtTokens(4248), '4.2k');
  assert.equal(fmtTokens(262144), '262k');
  assert.equal(fmtTokens(999), '999');
  assert.equal(fmtTokens(1000), '1k');
  assert.equal(fmtTokens(9960), '10k');
  assert.equal(fmtTokens(0), '0');
  assert.equal(fmtTokens(1500000), '1.5M');
  assert.equal(fmtTokens(null), '');
  assert.equal(fmtTokens('12'), '');
});

test('percent rounds, and a small non-zero share is <1%', () => {
  assert.equal(percentText(ratio(4248, 262144)), '2%');
  assert.equal(percentText(ratio(1, 262144)), '<1%');
  assert.equal(percentText(ratio(0, 262144)), '0%');
  assert.equal(percentText(ratio(131072, 262144)), '50%');
  assert.equal(percentText(ratio(10, null)), '');
  assert.equal(ratio(10, 0), null);
});

test('tone thresholds: neutral below 75%, warn at 75%, bad at 90%', () => {
  assert.equal(toneOf(0.749), 'neutral');
  assert.equal(toneOf(0.75), 'warn');
  assert.equal(toneOf(0.899), 'warn');
  assert.equal(toneOf(0.9), 'bad');
  assert.equal(toneOf(1.2), 'bad');
  assert.equal(toneOf(null), 'unknown');
});

test('contextView: known window', () => {
  const v = contextView(SNAP);
  assert.equal(v.state, 'known'); assert.equal(v.label, '4.2k / 262k \u00b7 2%'); assert.equal(v.short, '2%'); assert.equal(v.tone, 'neutral'); assert.equal(v.pct, 2);
  assert.equal(contextView({...SNAP, tokens: 200000}).tone, 'warn');
  assert.equal(contextView({...SNAP, tokens: 240000}).tone, 'bad');
});

test('contextView: estimated adds ~', () => {
  const v = contextView({...SNAP, estimated: true});
  assert.equal(v.label, '~4.2k / 262k \u00b7 2%'); assert.equal(v.short, '~2%');
});

test('contextView: unknown window shows tokens, never a percent or 0', () => {
  const v = contextView({...SNAP, window: null});
  assert.equal(v.state, 'unknown'); assert.equal(v.label, '4.2k tokens'); assert.equal(v.short, '4.2k'); assert.equal(v.ratio, null);
  assert.equal(contextView({...SNAP, window: 0}).state, 'unknown');
});

test('contextView: no snapshot is not measured', () => {
  for (const s of [null, undefined, {}, {tokens: null}, {tokens: 'x'}, 'null']) { const v = contextView(s); assert.equal(v.state, 'none'); assert.equal(v.label, 'not measured'); }
});

test('contextFacts lists model, tokens, window, percent, compactions and time', () => {
  const f = Object.fromEntries(contextFacts({...SNAP, compactions: 2}, () => '3m ago'));
  assert.equal(f.Model, 'halogen-v2-abliterated'); assert.equal(f.Tokens, '4,248 (reported by the provider)'); assert.equal(f.Window, '262,144 tokens');
  assert.equal(f.Used, '2%'); assert.equal(f.Compaction, 'compacted 2 times in the latest run'); assert.equal(f.Measured, '3m ago');
  const u = Object.fromEntries(contextFacts({...SNAP, window: null, estimated: true, compactions: 1, recorded_at: null}));
  assert.match(u.Window, /limit is unknown: refresh the models/); assert.equal(u.Used, 'unknown'); assert.equal(u.Tokens, '~4,248 (estimated)'); assert.equal(u.Compaction, 'compacted 1 time in the latest run'); assert.equal(u.Measured, 'time not reported');
  assert.deepEqual(contextFacts(null), []);
});

test('chatContextPath mirrors the controller scope', () => {
  assert.equal(chatContextPath('prj-1', ''), '/context?project=prj-1');
  assert.equal(chatContextPath('prj-1', 'ses-2'), '/context?session=ses-2');
  assert.equal(chatContextPath('', ''), '');
});

test('fromEvent folds a stream event and keeps the model', () => {
  const s = fromEvent(SNAP, {tokens: 9000, window: 262144, estimated: true, compactions: 1});
  assert.equal(s.tokens, 9000); assert.equal(s.estimated, true); assert.equal(s.compactions, 1); assert.equal(s.model, 'halogen-v2-abliterated'); assert.equal(s.live, true); assert.equal(s.recorded_at, null);
  assert.equal(fromEvent(null, {tokens: 5, window: null}, 'm').window, null);
  assert.equal(fromEvent(SNAP, {window: 1}), SNAP, 'an event without tokens changes nothing');
  assert.equal(normalize(fromEvent(null, {tokens: 5, window: null}, 'm')).live, true);
});

test('cardContexts keeps only measured cards', () => {
  assert.deepEqual(Object.keys(cardContexts({chat: null, cards: {a: SNAP, b: null, c: {tokens: 'x'}}})), ['a']);
  assert.deepEqual(cardContexts(null), {});
});

test('windows from providers', () => {
  const P = [{id: 'p1', name: 'Halogen', model: 'h', enabled: true, context_windows: {h: 262144}}];
  assert.equal(windowOf(P, 'p1', 'h'), 262144); assert.equal(windowOf(P, 'p1', 'x'), null); assert.equal(windowOf(null, 'p1', 'h'), null);
  assert.equal(windowText(262144), '262k context'); assert.equal(windowText(null), 'context unknown');
});

test('pickerTarget: provider, route, chat route, default', () => {
  const P = [{id: 'p1', name: 'Halogen', model: 'halogen-v2-abliterated', enabled: true, context_windows: {'halogen-v2-abliterated': 262144, small: 8192}}];
  const R = [{key: 'fast', primary: {provider_id: 'p1', model: 'small'}, fallbacks: []}];
  const a = pickerTarget('provider:p1', R, P, null); assert.equal(pickerText(a), 'Halogen \u00b7 halogen-v2-abliterated'); assert.equal(a.window, 262144);
  const b = pickerTarget('route:fast', R, P, null); assert.equal(pickerText(b), 'Halogen \u00b7 small'); assert.equal(b.via, 'route'); assert.equal(b.window, 8192);
  const c = pickerTarget('', R, P, {key: 'orchestrator', primary: {provider_id: 'p1', model: 'small'}}); assert.equal(c.via, 'chat-route');
  const d = pickerTarget('', R, P, null, 'halogen-v2-abliterated'); assert.equal(d.via, 'default'); assert.equal(pickerText(d), 'Auto \u00b7 halogen-v2-abliterated'); assert.equal(d.window, null);
  assert.equal(pickerText(pickerTarget('', [], [], null)), 'Auto');
  assert.equal(pickerTarget('provider:gone', R, P, null).via, 'default');
});

test('active skills come from $name tokens the catalog knows; dropSkill removes them', () => {
  const S = [{name: 'release'}, {name: 'code-review'}];
  assert.deepEqual(activeSkills('use $release and $code-review then $release, $nope, price$5', S), ['release', 'code-review']);
  assert.deepEqual(activeSkills('', S), []);
  assert.equal(dropSkill('use $release now', 'release'), 'use now');
  assert.equal(dropSkill('$release go', 'release'), 'go');
  assert.equal(dropSkill('a $release-x b', 'release'), 'a $release-x b');
  assert.equal(dropSkill('x $code-review', 'code-review'), 'x ');
});

test('the quick picker shows the selected provider, discovered model and its own window', () => {
  const providers = [{id: 'p', name: 'Local', enabled: true, model: 'large', models: ['owner/small:1'], context_windows: {large: 32000, 'owner/small:1': 8000}}];
  const value = chatModelOptions([], providers).find(o => o.label === 'owner/small:1 \u00b7 Local')?.value;
  const choice = pickerTarget(value, [], providers, null);
  assert.equal(pickerText(choice), 'Local · owner/small:1');
  assert.equal(choice.window, 8000);
});

test('contextFacts takes the count of the whole session when the page knows it, and says unknown when it does not', () => {
  const fact = total => Object.fromEntries(contextFacts({...SNAP, compactions: 2}, t => t, total)).Compaction;
  assert.equal(fact(5), 'compacted 5 times'); assert.equal(fact(1), 'compacted 1 time'); assert.equal(fact(0), 'not compacted'); assert.equal(fact(null), 'unknown');
});

test('compactions: the record and the live notices make one total, and a notice in both counts one time', () => {
  const at = '2026-12-25T10:00:00Z', row = (id, before) => ({id, at, before_tokens: before, after_tokens: 7000});
  const known = sessionCompactions({id: 'ses-1', compactions: {total: 2, entries: [row('a', 393000), row('b', 120000)]}});
  assert.equal(known.total, 2); assert.equal(compactionText(known.entries[0]), '393k to 7k tokens');
  const live = harnessNotice({id: 'c', kind: 'compaction', before_tokens: 80000, after_tokens: 6500}), seen = harnessNotice({id: 'b', kind: 'compaction', before_tokens: 120000, after_tokens: 7000});
  const plugin = harnessNotice({id: 'p', kind: 'plugin', event: 'tool_call', outcome: 'blocked'});
  const sum = withLiveCompactions(known, [seen, live, live, plugin, null]);
  assert.equal(sum.total, 3); assert.deepEqual(sum.entries.map(e => e.id), ['a', 'b', 'c']); assert.equal(sum.entries[2].at, null);
  assert.equal(withLiveCompactions(sessionCompactions({compactions: {total: 3, entries: [...known.entries, row('c', 80000)]}}), [live]).total, 3, 'the reload counts it again');
});

test('compactions: a controller that does not report them gives unknown, never 0', () => {
  for (const s of [null, {}, {compactions: null}, {compactions: {total: '2', entries: []}}, {compactions: {total: 2}}]) assert.equal(sessionCompactions(s), null);
  assert.equal(withLiveCompactions(null, [harnessNotice({id: 'c', kind: 'compaction', before_tokens: 2, after_tokens: 1})]), null);
  assert.equal(cardCompactions({chat: null, cards: {}}), null);
  const runs = [{session_id: 'ses-1', started_at: '2026-12-25T10:00:00Z', count: 2}];
  assert.deepEqual(cardCompactions({cards: {}, compactions: {a: {total: 2, runs}, b: {total: 0, runs: []}}}), {a: {total: 2, runs}});
});
