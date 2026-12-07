import test from 'node:test';
import assert from 'node:assert/strict';
import {snapshotOf, duration, capacityProblem, nameProblem, parseCommands, settingsProblems, settingsPayload, settingsDraft, settingsChanged, decreaseText, queueText,
  usage, waitsOfCard, waitOf, waitLine, toolView, sourceText} from '../src/lib/resources.js';
import {formatOutput, toolSummary, summaryText, summaryChips, familyOf, parseToolEntry} from '../src/lib/toolfmt.js';
import {applyEvent as foldEvent, streamTurn} from '../src/lib/chatstream.js';

const T = (o = {}) => ({id: 'tk-1', resource: 'build', run_id: 'run-1', exclusive: false, state: 'held', created_at: '2026-12-06T10:00:00Z', ...o});
const SNAP = {
  resources: [
    {name: 'build', capacity: 4, capacity_source: 'default', builtin: true, holders: [T({granted_at: '2026-12-06T10:02:10Z', card_id: 'card-a'})],
      queue: [T({id: 'tk-3', state: 'waiting', position: 2, wait_seconds: 130, card_id: 'card-b'}), T({id: 'tk-2', state: 'waiting', position: 1, wait_seconds: 0, card_id: 'card-a'})], history: []},
    {name: 'gpu', capacity: 1, capacity_source: 'saved', builtin: true, holders: [], queue: [], history: []}
  ],
  settings: {quiet_enabled: true, build_commands: ['cargo build', 'npm run build'], default_hold_seconds: 900, max_hold_seconds: 7200, max_wait_seconds: 600, backfill_seconds: 120},
  settings_source: {build_commands: 'env'}, settings_env: {build_commands: 'ENTROPY_BUILD_COMMANDS'}
};

test('snapshotOf normalises tickets, sorts the queue by position and rejects other bodies', () => {
  const s = snapshotOf(SNAP);
  assert.equal(s.resources.length, 2);
  assert.deepEqual(s.resources[0].queue.map(t => t.id), ['tk-2', 'tk-3']);
  assert.equal(s.resources[0].holders[0].cardId, 'card-a');
  assert.equal(s.resources[1].capacitySource, 'saved');
  assert.equal(s.settingsEnv.build_commands, 'ENTROPY_BUILD_COMMANDS');
  assert.equal(snapshotOf({}), null); assert.equal(snapshotOf(null), null); assert.equal(snapshotOf([]), null);
  assert.equal(snapshotOf({resources: []}).settings, null);
});

test('duration and sourceText', () => {
  assert.equal(duration(0), '0s'); assert.equal(duration(45), '45s'); assert.equal(duration(130), '2m 10s'); assert.equal(duration(120), '2m');
  assert.equal(duration(3900), '1h 5m'); assert.equal(duration(7200), '2h'); assert.equal(duration(null), ''); assert.equal(duration(-1), '');
  assert.equal(sourceText('env'), 'environment seed'); assert.equal(sourceText('saved'), 'saved setting'); assert.equal(sourceText(undefined), 'source not reported');
});

test('capacity and name checks match the controller rules', () => {
  assert.equal(capacityProblem('4'), ''); assert.equal(capacityProblem('256'), '');
  assert.match(capacityProblem('0'), /1 to 256/); assert.match(capacityProblem('257'), /1 to 256/); assert.match(capacityProblem('1.5'), /whole/); assert.match(capacityProblem(''), /whole/);
  assert.equal(nameProblem('license-server', ['build']), '');
  assert.match(nameProblem('', []), /Enter a name/); assert.match(nameProblem('9lives', []), /lowercase letter first/); assert.match(nameProblem('Big', []), /lowercase/);
  assert.match(nameProblem('a'.repeat(41), []), /1 to 40/); assert.equal(nameProblem('a'.repeat(40), []), '');
  assert.match(nameProblem('settings', []), /reserved/); assert.match(nameProblem('tickets', []), /reserved/); assert.match(nameProblem('build', ['build']), /exists/);
});

test('build command list and settings validation', () => {
  assert.deepEqual(parseCommands(' cargo  build \nnpm run build, cargo build\n\n'), ['cargo build', 'npm run build']);
  const d = settingsDraft(snapshotOf(SNAP).settings);
  assert.deepEqual(settingsProblems(d), {}); assert.equal(settingsChanged(d, snapshotOf(SNAP).settings), false);
  assert.deepEqual(settingsPayload(d), SNAP.settings);
  assert.match(settingsProblems({...d, default_hold_seconds: '8000', max_hold_seconds: '7200'}).default_hold_seconds, /cannot be more than the maximum/);
  assert.match(settingsProblems({...d, max_wait_seconds: '0'}).max_wait_seconds, /1 to 86400/);
  assert.match(settingsProblems({...d, max_hold_seconds: '86401'}).max_hold_seconds, /1 to 86400/);
  assert.equal(settingsProblems({...d, backfill_seconds: '0'}).backfill_seconds, undefined);
  assert.match(settingsProblems({...d, backfill_seconds: '121'}).backfill_seconds, /0 to 120/);
  assert.match(settingsProblems({...d, backfill_seconds: 'x'}).backfill_seconds, /whole number/);
  assert.match(settingsProblems({...d, build_commands: 'cargo build; rm'}).build_commands, /letters, digits/);
  assert.match(settingsProblems({...d, build_commands: 'x'.repeat(129)}).build_commands, /128/);
  assert.equal(settingsProblems({...d, build_commands: 'python3 -m pytest\n./gradlew build\ng++'}).build_commands, undefined);
  assert.equal(settingsChanged({...d, quiet_enabled: false}, snapshotOf(SNAP).settings), true);
});

test('decreaseText explains that holders finish and new tickets wait; queueText and usage', () => {
  const b = snapshotOf(SNAP).resources[0];
  assert.equal(decreaseText(b, 4), ''); assert.equal(decreaseText(b, 6), '');
  assert.match(decreaseText(b, 1), /Lower build from 4 to 1\? 1 holder has a build slot now\. It finishes normally; no work is stopped\. New tickets wait until fewer than 1 slot is in use\./);
  assert.match(decreaseText(snapshotOf(SNAP).resources[1], 0), /No work holds a slot now/);
  assert.equal(queueText({position: 3, waitSeconds: 130}), 'position 3, about 2m 10s'); assert.equal(queueText({position: 1, waitSeconds: 0}), 'position 1, next'); assert.equal(queueText({}), '');
  assert.deepEqual(usage(b), {held: 1, waiting: 2, exclusive: false, free: 3});
  assert.deepEqual(waitsOfCard(snapshotOf(SNAP), 'card-a').map(t => t.id), ['tk-2']); assert.deepEqual(waitsOfCard(null, 'card-a'), []);
});

test('waitLine: waiting while running, waited after, nothing for a short or missing wait', () => {
  assert.equal(waitOf(null), null); assert.equal(waitOf({resource: ''}), null);
  assert.deepEqual(waitLine({resource: 'build', state: 'waiting', position: 3, wait_seconds: 130}, true), {text: 'Waiting for a build slot, position 3, about 2m 10s', tone: 'warn', waiting: true});
  assert.equal(waitLine({resource: 'build', exclusive: true, state: 'queued'}, true).text, 'Waiting for the quiet host');
  assert.equal(waitLine({resource: 'build', state: 'granted', waited_seconds: 130}, true).text, 'Waited 2m 10s for a build slot');
  assert.equal(waitLine({resource: 'gpu', waited_seconds: 45}).text, 'Waited 45s for a GPU lease');
  assert.equal(waitLine({resource: 'build', waited_seconds: 0}), null); assert.equal(waitLine(undefined), null);
});

test('resource_* tools: summary, family, ticket and status views, chips', () => {
  assert.equal(summaryText(toolSummary('resource_acquire', {resource: 'gpu'})), 'Ask for a slot on gpu');
  assert.equal(summaryText(toolSummary('resource_acquire', {exclusive: true})), 'Ask for a slot on build (exclusive (quiet host))');
  assert.equal(summaryText(toolSummary('resource_run', {resource: 'build', command: 'cargo build'})), 'Run with a slot on build: cargo build');
  assert.equal(familyOf('resource_status').key, 'exec');
  const granted = JSON.stringify(T({created_at: '2026-12-06T10:00:00Z', granted_at: '2026-12-06T10:02:10Z', deadline: '2026-12-06T10:17:10Z'}));
  const v = formatOutput('resource_acquire', {}, granted, {status: 'done'});
  assert.equal(v.kind, 'kv'); assert.deepEqual(v.pairs.find(p => p[0] === 'Waited'), ['Waited', '2m 10s']);
  assert.deepEqual(summaryChips('resource_acquire', {}, granted, 'done'), [{key: 'resource', text: 'held', tone: 'ok', title: 'held'}]);
  const q = formatOutput('resource_wait', {}, JSON.stringify(T({state: 'waiting', position: 3, wait_seconds: 130})), {status: 'done'});
  assert.deepEqual(q.pairs.find(p => p[0] === 'Queue'), ['Queue', 'position 3, about 2m 10s']);
  const st = formatOutput('resource_status', {}, JSON.stringify(SNAP), {status: 'done'});
  assert.deepEqual(st.pairs, [['build', '1 of 4 in use, 2 waiting'], ['gpu', '0 of 1 in use, 0 waiting']]);
  assert.equal(toolView('resource_status', 'not json'), null);
  assert.equal(formatOutput('resource_release', {}, 'released', {status: 'done'}).kind, 'text');
  assert.equal(formatOutput('resource_run', {command: 'cargo build'}, 'ok\n', {status: 'done'}).kind, 'terminal');
});

test('the wait record reaches the tool part from the stream and from a recorded entry', () => {
  const turn = streamTurn('go', 0, 't1');
  foldEvent(turn, 'tool_call', {id: 'c1', name: 'managed_shell', arguments: {command: 'cargo build'}}, 0);
  foldEvent(turn, 'resource_wait', {id: 'c1', resource: 'build', state: 'waiting', position: 3, wait_seconds: 130}, 1);
  assert.equal(turn.parts[0].resourceWait.position, 3);
  foldEvent(turn, 'resource_wait', {id: 'other', resource: 'build', state: 'queued'}, 2);
  foldEvent(turn, 'tool_result', {id: 'c1', name: 'managed_shell', output: 'ok', resource_wait: {resource: 'build', waited_seconds: 130}}, 3);
  assert.equal(turn.parts[0].resourceWait.waited_seconds, 130); assert.equal(turn.parts[0].state, 'done');
  const e = parseToolEntry(JSON.stringify({name: 'managed_shell', arguments: {command: 'cargo test'}, output: 'ok', resource_wait: {resource: 'build', waited_seconds: 61}}));
  assert.equal(waitLine(e.resourceWait).text, 'Waited 1m 1s for a build slot');
  assert.equal(parseToolEntry(JSON.stringify({name: 'read', output: 'x'})).resourceWait, undefined);
});
