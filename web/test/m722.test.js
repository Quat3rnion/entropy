import {test} from 'node:test';
import assert from 'node:assert/strict';
import {agentModelOptions, targetValue, parseTarget, chatTargetOptions, chatRouteInEffect, orchestratorPayload, sameTarget} from '../src/lib/routing.js';
import {queueRows, drainText} from '../src/lib/queue.js';
import {attemptsProblem, attemptsPayload, autoRunView, DEFAULT_ATTEMPTS} from '../src/lib/autorun.js';

const P = [
  {id: 'prv-1', name: 'Main', model: 'big-1', models: ['big-1', 'small-2', 'capability:vision'], enabled: true},
  {id: 'prv-2', name: 'Other', model: 'small-2', models: [], enabled: true},
  {id: 'prv-3', name: 'Off', model: 'off-1', models: ['off-1'], enabled: false}
];

// ---- agent model select ----
test('agent model options name the provider and the model of each enabled provider, never a capability marker', () => {
  const o = agentModelOptions(P, []);
  assert.deepEqual(o.map(x => x.value), ['prv-1/big-1', 'prv-1/small-2', 'prv-2/small-2']);
  assert.deepEqual(o.map(x => x.label), ['big-1 \u00b7 Main', 'small-2 \u00b7 Main', 'small-2 \u00b7 Other']);
});
test('a saved agent model that is not an option stays choosable and is marked; empty input gives an empty list', () => {
  const o = agentModelOptions(P, [], 'gone-9');
  assert.equal(o.at(-1).value, 'gone-9'); assert.equal(o.at(-1).sub, 'Not used by card runs. Choose again.');
  assert.match(agentModelOptions(P, [], 'prv-3/off-1').at(-1).sub, /disabled/);
  assert.deepEqual(agentModelOptions(null, null), []); assert.deepEqual(agentModelOptions([], [], ''), []);
  assert.equal(agentModelOptions([], [], 'x').length, 1);
});

// ---- chat route switcher ----
test('a target value round-trips provider_id and model, and an invalid value parses to null', () => {
  const v = targetValue({provider_id: 'prv-1', model: 'a/b:c'});
  assert.deepEqual(parseTarget(v), {provider_id: 'prv-1', model: 'a/b:c'});
  assert.equal(parseTarget(''), null); assert.equal(parseTarget('nope'), null);
  assert.ok(sameTarget({provider_id: 'a', model: 'm'}, {provider_id: 'a', model: 'm'})); assert.ok(!sameTarget({provider_id: 'a', model: 'm'}, {provider_id: 'a', model: 'n'})); assert.ok(!sameTarget(null, {provider_id: 'a', model: 'm'}));
});
test('chat target options list the models of enabled providers only, plus the saved primary when it is not listed', () => {
  const o = chatTargetOptions(P);
  assert.deepEqual(o.map(x => parseTarget(x.value)), [{provider_id: 'prv-1', model: 'big-1'}, {provider_id: 'prv-1', model: 'small-2'}, {provider_id: 'prv-2', model: 'small-2'}]);
  assert.equal(o[0].label, 'big-1 \u00b7 Main');
  const s = chatTargetOptions(P, {provider_id: 'prv-3', model: 'off-1'});
  assert.equal(s.length, 4); assert.match(s.at(-1).sub, /saved in the route/);
  assert.deepEqual(chatTargetOptions(null), []);
});
test('the route in effect for chat is the orchestrator route first, then the route keyed by the project id; otherwise none', () => {
  const orch = {key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: []};
  const proj = {key: 'prj-1', project_id: 'prj-1', primary: {provider_id: 'prv-2', model: 'small-2'}, fallbacks: []};
  assert.equal(chatRouteInEffect([proj, orch], 'prj-1').route, orch); assert.equal(chatRouteInEffect([proj, orch], 'prj-1').shadowed, proj);
  assert.equal(chatRouteInEffect([proj], 'prj-1').route, proj); assert.equal(chatRouteInEffect([proj], 'prj-1').key, 'prj-1');
  assert.equal(chatRouteInEffect([], 'prj-1').route, null); assert.equal(chatRouteInEffect(null, 'prj-1').key, 'orchestrator');
});
test('the switcher payload keeps the key, project_id and fallbacks of the route it edits; a new route is the global orchestrator route', () => {
  const fb = [{provider_id: 'prv-2', model: 'small-2'}];
  assert.deepEqual(orchestratorPayload({key: 'orchestrator', project_id: 'prj-1', primary: {provider_id: 'x', model: 'y'}, fallbacks: fb}, {provider_id: 'prv-1', model: 'big-1'}),
    {key: 'orchestrator', project_id: 'prj-1', primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: fb});
  assert.deepEqual(orchestratorPayload(null, {provider_id: 'prv-1', model: 'big-1'}), {key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: []});
});

// ---- queue ----
test('queue rows resolve provider names from the provider list and keep unknown ids as ids; zero-depth rows are dropped', () => {
  const r = queueRows([{provider_id: 'prv-1', depth: 3}, {provider_id: 'prv-x', depth: 1}, {provider_id: 'prv-2', depth: 0}], P);
  // M7.29: items is null when the controller sends depths only (older than 82cfdfa).
  assert.deepEqual(r, [{provider_id: 'prv-1', name: 'Main', known: true, depth: 3, items: null}, {provider_id: 'prv-x', name: 'prv-x', known: false, depth: 1, items: null}]);
  assert.deepEqual(queueRows(null, P), []); assert.deepEqual(queueRows([{provider_id: 'prv-1', depth: 2}], null)[0].known, false);
});
test('the drain result says what ran and failed, with no invented numbers', () => {
  assert.equal(drainText({ran: 2, failed: 1}), '2 items processed, 1 failed and went back to the end of its queue. A processed scheduled prompt can be queued again if its provider is still busy.');
  assert.equal(drainText({ran: 1, failed: 0}), '1 item processed, 0 failed. A processed scheduled prompt can be queued again if its provider is still busy.');
  assert.equal(drainText({ran: 0, failed: 0}), 'Nothing was processed: no queued item had a free slot, or the queues were empty.');
  assert.equal(drainText({}), 'The controller did not report what it processed.');
});

// ---- auto-run ----
test('max_attempts is a whole number from 1 to 10, default 3', () => {
  assert.equal(DEFAULT_ATTEMPTS, 3);
  for (const ok of ['1', '3', '10', ' 7 ']) assert.equal(attemptsProblem(ok), '', ok);
  for (const bad of ['', '0', '11', '2.5', 'x', '-1']) assert.ok(attemptsProblem(bad), bad);
  assert.deepEqual(attemptsPayload(' 4 '), {max_attempts: 4});
});
test('a run that landed on review is success-toned and lists the checks; a missing check is not_run, never passed', () => {
  const v = autoRunView({status: 'review', card_state: 'review', steps: 4, checks: {regression: 'passed', base: 'failed', candidate_revision: 'abc'}, error: null, steps_summary: [{tool: 'edit', output_bytes: 10}]});
  assert.equal(v.tone, 'ok'); assert.equal(v.role, 'status'); assert.match(v.title, /review/);
  assert.deepEqual(v.checks.map(c => [c.name, c.state]), [['regression', 'passed'], ['base', 'failed'], ['shared_tree', 'not_run']]); assert.equal(v.checksHint, ''); assert.equal(v.revision, 'abc');
  const m = autoRunView({status: 'review', card_state: 'review', steps: 0, checks: {}, error: null});
  assert.deepEqual(m.checks.map(c => [c.name, c.state]), [['regression', 'not_run'], ['base', 'not_run'], ['shared_tree', 'not_run']]); assert.equal(m.revision, '');
  assert.equal(autoRunView({status: 'ran', card_state: 'review', checks: {}}).tone, 'ok');
  const s = autoRunView({status: 'review', card_state: 'review', checks: {regression: 'passed', base: 'failed', shared_tree: 'failed'}});
  assert.equal(s.tone, 'ok'); assert.equal(s.checks[2].state, 'failed'); assert.match(s.checksHint, /build log/);
});
test('blocked and failed are warning and error with the controller text; circuit_broken is an error that explains the breaker; already_running is info', () => {
  const b = autoRunView({status: 'blocked', card_state: 'blocked', checks: {regression: 'failed'}, error: null});
  assert.equal(b.tone, 'warn'); assert.equal(b.role, 'alert');
  const f = autoRunView({status: 'failed', card_state: 'blocked', checks: {}, error: 'the loop stopped'});
  assert.equal(f.tone, 'bad'); assert.equal(f.error, 'the loop stopped');
  const c = autoRunView({status: 'circuit_broken', card_state: 'blocked', checks: {}, error: 'circuit breaker: 3 consecutive failed runs'});
  assert.equal(c.tone, 'bad'); assert.match(c.text, /stopped retrying/); assert.match(c.error, /3 consecutive/);
  const a = autoRunView({status: 'already_running', card_state: 'running', checks: {}, error: 'in progress'});
  assert.equal(a.tone, 'info'); assert.equal(a.role, 'status');
  const u = autoRunView({status: 'mystery', card_state: 'ready'});
  assert.equal(u.tone, 'unknown'); assert.match(u.title, /mystery/);
  assert.equal(autoRunView(null), null);
});
