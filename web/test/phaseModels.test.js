import test from 'node:test';
import assert from 'node:assert/strict';
import {phaseModelOptions, phaseKey, phaseLabel} from '../src/lib/phaseModels.js';
import {applyEvent, streamTurn} from '../src/lib/chatstream.js';
import {filtersFromSearch, filtersToSearch, statsQuery} from '../src/lib/stats.js';

test('phase targets come from the selected project routes and loaded provider models', () => {
  const options = phaseModelOptions(
    [{key: 'global', primary: {model: 'a'}}, {key: 'plan', project_id: 'p', primary: {model: 'b'}}, {key: 'hidden', project_id: 'q'}],
    [{id: 'local', name: 'Local', enabled: true, model: 'ed', models: ['other']}, {id: 'off', enabled: false, model: 'no'}],
    'p'
  );
  assert.deepEqual(options.map(x => x.target), [
    {route: 'global'}, {route: 'plan'}, {provider_id: 'local', model: 'ed'}, {provider_id: 'local', model: 'other'}
  ]);
  assert.equal(options[2].value, phaseKey({model: 'ed', provider_id: 'local'}));
  assert.equal(phaseLabel('editor', 'ed'), 'Editor · ed');
  assert.equal(phaseLabel('unknown', 'ed'), '');
});

test('changing phase starts a separate live part and resets the former context window', () => {
  const turn = streamTurn('', null, 'card');
  applyEvent(turn, 'run_model', {phase: 'planner', model: 'plan', window: 80000});
  applyEvent(turn, 'context', {tokens: 2400, window: 80000});
  applyEvent(turn, 'delta', 'Plan ready');
  assert.equal(turn.context.model, 'plan');
  applyEvent(turn, 'run_model', {phase: 'editor', model: 'edit', window: 16000, estimated_input: 1100});
  assert.equal(turn.context.window, 16000);
  assert.equal(turn.context.tokens, 1100);
  assert.equal(turn.context.estimated, true);
  applyEvent(turn, 'delta', 'Edited');
  applyEvent(turn, 'context', {tokens: 3200, window: 16000, estimated: false});
  assert.deepEqual(turn.parts.map(p => p.model ?? p.text), ['plan', 'Plan ready', 'edit', 'Edited']);
  assert.deepEqual(turn.context, {tokens: 3200, window: 16000, model: 'edit', estimated: false, live: true});
});

test('Stats restores and sends a planner or editor filter', () => {
  const f = filtersFromSearch('?range=all&phase=planner');
  assert.equal(filtersToSearch(f).get('phase'), 'planner');
  assert.match(statsQuery(f), /[?&]phase=planner/);
  assert.doesNotMatch(statsQuery(filtersFromSearch('?phase=invalid')), /phase=/);
});
