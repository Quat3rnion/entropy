import {test} from 'node:test';
import assert from 'node:assert/strict';
import {presetProtocol, protocolOf, providerOptions, modelOptions, keyOptions, routeApplies, splitRoutes, routesFor, routeToForm, routePayload, routeProblem, moveItem, chatModelOptions, chatModelFields, modelInfo, blankRoute} from '../src/lib/routing.js';
import {makeTurn} from '../src/lib/orchestrator.js';
import {providerPayload} from '../src/lib/management.js';

const P = [{id: 'prv-1', name: 'Main', model: 'big-1', enabled: true, protocol: 'openai'}, {id: 'prv-2', name: 'Claude', model: 'claude-x', enabled: true, protocol: 'anthropic'}, {id: 'prv-3', name: 'Off', model: 'm', enabled: false}];

test('the protocol follows the preset kind; other kinds are openai-compatible unless the address names anthropic', () => {
  assert.equal(presetProtocol({kind: 'openai', base_url: 'https://api.openai.com'}), 'openai'); assert.equal(presetProtocol({kind: 'anthropic', base_url: ''}), 'anthropic');
  assert.equal(presetProtocol({kind: 'gemini', base_url: 'https://g.example'}), 'gemini'); assert.equal(presetProtocol({kind: 'cohere', base_url: 'https://proxy.example/anthropic'}), 'anthropic'); assert.equal(presetProtocol(null), 'openai');
  assert.equal(protocolOf({}), 'openai'); assert.equal(protocolOf({protocol: 'anthropic'}), 'anthropic'); assert.equal(protocolOf({protocol: 'weird'}), 'openai');
});
test('a provider payload carries the protocol when the form has one and never a key field', () => {
  const b = {name: 'a', kind: 'hosted', model: 'm', endpoint: 'https://x.example', auth: 'env', envVar: 'V', filePath: '', apiKey: ''};
  assert.equal(providerPayload({...b, protocol: 'anthropic'}).protocol, 'anthropic'); assert.equal('protocol' in providerPayload(b), false);
});
test('provider and model options come from the loaded list; a saved model that is not on the record is kept and marked', () => {
  assert.deepEqual(providerOptions(P).map(o => o.value), ['prv-1', 'prv-2', 'prv-3']); assert.match(providerOptions(P)[2].sub, /disabled/); assert.match(providerOptions(P)[1].sub, /Anthropic Messages/); assert.deepEqual(providerOptions(null), []);
  assert.deepEqual(modelOptions(P, 'prv-1').map(o => o.value), ['big-1']); assert.deepEqual(modelOptions(P, 'prv-1', 'old').map(o => o.value), ['big-1', 'old']); assert.match(modelOptions(P, 'prv-1', 'old')[1].sub, /not on the provider record/); assert.deepEqual(modelOptions(P, 'none'), []); assert.deepEqual(modelOptions(P, 'prv-1', 'big-1').length, 1);
});
test('agent keys are the orchestrator, loaded agents and keys with a route, without repeats', () => {
  const o = keyOptions({globals: [{name: 'worker'}], projectAgents: [{name: 'worker'}, {name: 'reviewer'}], routes: [{key: 'reviewer'}, {key: 'old'}]}); assert.deepEqual(o.map(x => x.value), ['orchestrator', 'worker', 'reviewer', 'old']); assert.equal(o[1].label, 'Card worker (default)'); assert.match(o[1].sub, /name no agent/);
  const p = keyOptions({project: {id: 'prj-1', name: 'Alpha'}, routes: [{key: 'prj-1'}]}); assert.deepEqual(p.map(x => [x.value, x.label]), [['orchestrator', 'orchestrator'], ['worker', 'Card worker (default)'], ['prj-1', 'Project Alpha']]);
});
test('a route says which agent it applies to and says when no loaded agent has that name', () => {
  const ctx = {globals: [{name: 'worker'}], projectAgents: [{name: 'reviewer'}]};
  assert.equal(routeApplies({key: 'orchestrator', project_id: null}, ctx).kind, 'orchestrator'); assert.match(routeApplies({key: 'orchestrator', project_id: 'p'}, ctx).text, /this project/);
  assert.equal(routeApplies({key: 'auditor', project_id: null}, {globals: [{name: 'auditor'}]}).text, 'global agent auditor'); assert.equal(routeApplies({key: 'reviewer', project_id: 'p'}, ctx).text, 'agent reviewer in this project'); assert.equal(routeApplies({key: 'ghost', project_id: null}, ctx).kind, 'unknown');
  assert.equal(routeApplies({key: 'reviewer', project_id: null}, ctx).kind, 'unknown', 'a project agent name is not a global agent');
});
test('the default card worker and a project key say when a card run reads them', () => {
  assert.equal(routeApplies({key: 'worker', project_id: null}).text, 'card runs that name no agent'); assert.equal(routeApplies({key: 'worker', project_id: 'p'}).text, 'card runs that name no agent in this project');
  assert.match(routeApplies({key: 'prj-1', project_id: null}, {projects: [{id: 'prj-1', name: 'Alpha'}]}).text, /chat and card runs of project Alpha/);
});
test('routes split into global and project and filter for one project', () => {
  const l = [{key: 'a', project_id: null}, {key: 'b', project_id: 'p'}, {key: 'c', project_id: 'q'}]; assert.deepEqual(splitRoutes(l).global.map(r => r.key), ['a']); assert.deepEqual(splitRoutes(l).project.map(r => r.key), ['b', 'c']); assert.deepEqual(routesFor(l, 'p').map(r => r.key), ['a', 'b']); assert.deepEqual(splitRoutes(null), {global: [], project: []});
});
test('route form round trip and payload: global is project_id null, ids untouched, model trimmed', () => {
  const r = {key: 'worker', project_id: 'prj-1', primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: [{provider_id: 'prv-2', model: 'claude-x'}]};
  assert.deepEqual(routePayload(routeToForm(r)), r); const g = routeToForm({...r, project_id: null}); assert.equal(g.scope, 'global'); assert.equal(routePayload(g).project_id, null);
  assert.deepEqual(routePayload({key: ' k ', scope: 'global', project_id: 'ignored', primary: {provider_id: 'prv-1', model: ' m '}, fallbacks: []}), {key: 'k', project_id: null, primary: {provider_id: 'prv-1', model: 'm'}, fallbacks: []});
});
test('route problems block save: no key, no project, unknown provider, no model, repeated target', () => {
  const ok = {key: 'worker', scope: 'global', project_id: '', primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: [{provider_id: 'prv-2', model: 'claude-x'}]};
  assert.equal(routeProblem(ok, P), ''); assert.match(routeProblem({...ok, key: ' '}, P), /agent/); assert.match(routeProblem({...ok, scope: 'project'}, P), /project/);
  assert.match(routeProblem({...ok, primary: {provider_id: '', model: ''}}, P), /primary target needs a provider/i); assert.match(routeProblem({...ok, primary: {provider_id: 'zzz', model: 'x'}}, P), /does not list/);
  assert.match(routeProblem({...ok, fallbacks: [{provider_id: 'prv-2', model: ''}]}, P), /Fallback 1 needs a model/); assert.match(routeProblem({...ok, fallbacks: [{...ok.primary}]}, P), /repeats an earlier target/);
  assert.match(routeProblem(blankRoute(), P), /agent/);
});
test('fallbacks reorder; out-of-range moves change nothing', () => {
  assert.deepEqual(moveItem(['a', 'b', 'c'], 0, 1), ['b', 'a', 'c']); assert.deepEqual(moveItem(['a', 'b', 'c'], 2, 1), ['a', 'c', 'b']); const l = ['a', 'b']; assert.equal(moveItem(l, 0, -1), l); assert.equal(moveItem(l, 1, 2), l);
});
test('chat choices list routes and enabled providers only; the request fields come only from a listed choice', () => {
  const routes = [{key: 'orchestrator', project_id: null, primary: {provider_id: 'prv-1', model: 'big-1'}, fallbacks: [{provider_id: 'prv-2', model: 'c'}]}]; const o = chatModelOptions(routes, P);
  assert.deepEqual(o.map(x => x.value), ['route:orchestrator', 'provider:prv-1', 'provider:prv-2']); assert.match(o[0].sub, /global route \| big-1 \+1 fallback/); assert.ok(!o.some(x => x.value === 'provider:prv-3'), 'a disabled provider is offered');
  assert.deepEqual(chatModelFields('route:orchestrator', o), {route_key: 'orchestrator'}); assert.deepEqual(chatModelFields('provider:prv-2', o), {provider_id: 'prv-2'}); assert.deepEqual(chatModelFields('provider:prv-3', o), {}); assert.deepEqual(chatModelFields('', o), {}); assert.deepEqual(chatModelFields('route:ghost', o), {});
});
test('a turn keeps model and error; an answer with a model is never an echo; an error has no reply; null model is unknown, not invented', () => {
  const real = makeTurn('hi', {text: 'hi', model: 'prv-1/big-1', error: null, commands: [], actions: []}); assert.equal(real.model, 'prv-1/big-1'); assert.equal(real.echo, false); assert.equal(modelInfo(real).state, 'model');
  const err = makeTurn('hi', {text: '', model: null, error: 'no usable model: all targets unavailable', commands: [], actions: []}); assert.equal(err.modelError, 'no usable model: all targets unavailable'); assert.equal(err.echo, false); assert.equal(modelInfo(err).state, 'error');
  const echo = makeTurn('hi', {text: 'hi', commands: [], actions: []}); assert.equal(echo.model, null); assert.equal(modelInfo(echo).state, 'echo');
  const other = makeTurn('hi', {text: 'hello', model: null, error: null, commands: [], actions: []}); assert.equal(modelInfo(other).state, 'unknown'); assert.equal(modelInfo(makeTurn('/help', {text: 'x', commands: ['/help'], actions: []})).state, 'control');
  assert.equal(makeTurn('x', {text: 'y', model: '  ', error: ''}).model, null);
});

test('chat choices preserve provider defaults and send only distinct usable discovered targets', () => {
  const p = {...P[0], models: ['big-1', 'owner/small:1', 'owner/small:1']};
  const codex = {id: 'oauth', name: 'Codex', enabled: true, model: 'codex-auto-review', auth: {type: 'oauth', preset: 'codex'},
    models: ['codex-auto-review', 'capability:tools', ' \t', 'bad\nid', 'small']};
  const opts = chatModelOptions([], [p, codex, {...codex, id: 'empty', model: ' ', models: []}, {...p, id: 'off', enabled: false}]);
  assert.deepEqual(opts.map(o => o.label), ['big-1 \u00b7 Main', 'owner/small:1 \u00b7 Main', 'small \u00b7 Codex']);
  assert.deepEqual(opts.map(o => chatModelFields(o.value, opts)), [
    {provider_id: 'prv-1'}, {provider_id: 'prv-1', model: 'owner/small:1'}, {provider_id: 'oauth', model: 'small'}]);
  assert.deepEqual(chatModelFields(opts[1].value, chatModelOptions([], [{...p, models: []}])), {});
});

test('route model choices include the models the controller discovered, once, and mark them', () => {
  const ps = [{id: 'p', name: 'P', model: 'm1', models: ['m1', 'm2', 'm3'], enabled: true}]; const o = modelOptions(ps, 'p'); assert.deepEqual(o.map(x => x.value), ['m1', 'm2', 'm3']); assert.match(o[1].sub, /discovered from the provider endpoint/); assert.deepEqual(modelOptions(ps, 'p', 'old').map(x => x.value), ['m1', 'm2', 'm3', 'old']); assert.deepEqual(modelOptions([{id: 'q', model: 'x'}], 'q').map(x => x.value), ['x']);
});

test('capability markers are never offered as route models', () => { assert.deepEqual(modelOptions([{id: 'p', model: 'g', models: ['g', 'capability:web_search', 'h']}], 'p').map(o => o.value), ['g', 'h']); });
