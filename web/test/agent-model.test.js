import {test} from 'node:test';
import assert from 'node:assert/strict';
import {agentModelOptions, agentModelLabel, agentModelUnused} from '../src/lib/routing.js';

const P = [
  {id: 'openrouter', name: 'OpenRouter', model: 'anthropic/claude-x', models: ['openai/gpt-y', 'capability:vision'], enabled: true},
  {id: 'local', name: 'Local', model: 'tiny', models: [], enabled: true}
];
const R = [
  {key: 'reviewer', project_id: null, primary: {provider_id: 'local', model: 'tiny'}, fallbacks: [{provider_id: 'openrouter', model: 'openai/gpt-y'}]},
  {key: 'fast', project_id: 'project-1', primary: {provider_id: 'local', model: 'tiny'}, fallbacks: []},
  {key: 'local/tiny', project_id: null, primary: {provider_id: 'local', model: 'tiny'}, fallbacks: []}
];

test('a model name with a slash is saved with its provider ID', () => {
  const o = agentModelOptions(P, []);
  assert.deepEqual(o.map(x => [x.value, x.label]), [
    ['openrouter/anthropic/claude-x', 'anthropic/claude-x \u00b7 OpenRouter'],
    ['openrouter/openai/gpt-y', 'openai/gpt-y \u00b7 OpenRouter'],
    ['local/tiny', 'tiny \u00b7 Local']
  ]);
});

test('routes are choices: global routes for a global agent, and the routes of its project for a project agent', () => {
  const values = project => agentModelOptions(P, R, '', project).map(o => o.value);
  assert.deepEqual(values(''), ['route:reviewer', 'route:local/tiny', 'openrouter/anthropic/claude-x', 'openrouter/openai/gpt-y'],
    'a provider value that is also a route key is refused by the controller');
  assert.ok(values('project-1').includes('route:fast'));
  assert.ok(!values('project-2').includes('route:fast'));
  assert.equal(agentModelOptions(P, R)[0].sub, 'global route | Local / tiny +1 fallback');
});

test('an old bare value is marked, also when the model name has a slash', () => {
  assert.equal(agentModelUnused(P, 'tiny'), true);
  assert.equal(agentModelUnused(P, 'anthropic/claude-x'), true);
  assert.equal(agentModelOptions(P, R, 'anthropic/claude-x').at(-1).sub, 'Not used by card runs. Choose again.');
  for (const used of ['', 'route:reviewer', 'route:gone', 'local/tiny', 'openrouter/openai/gpt-y', 'openrouter/not-listed']) assert.equal(agentModelUnused(P, used), false, used);
  // While the providers are not loaded, a value with a slash can be correct.
  assert.equal(agentModelUnused(null, 'openrouter/openai/gpt-y'), false);
});

test('a saved value is shown with the provider and model name', () => {
  assert.equal(agentModelLabel(P, 'openrouter/anthropic/claude-x'), 'anthropic/claude-x \u00b7 OpenRouter');
  assert.equal(agentModelLabel(P, 'route:reviewer'), 'Route reviewer');
  assert.equal(agentModelLabel(P, 'anthropic/claude-x'), 'anthropic/claude-x');
  assert.equal(agentModelLabel(null, ''), '');
});
