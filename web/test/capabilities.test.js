import {test} from 'node:test';
import assert from 'node:assert/strict';
import {CAPABILITIES, marker, discoveredModels, markedKeys, capProtocol, supportedCaps, hasCapabilities, capabilityPayload, sameKeys, capabilityEffect, markersLost} from '../src/lib/capabilities.js';
import {keepAuth, authRef, authInfo} from '../src/lib/management.js';
import {protocolOf, protocolLabel} from '../src/lib/routing.js';

const SECRET = {algorithm: 'AES-256-GCM', nonce: 'n', ciphertext: 'c'};
test('markers are the literal strings the controller matches, and are never offered as models', () => {
  assert.deepEqual(CAPABILITIES.map(c => marker(c.key)), ['capability:web_search', 'capability:image_generate', 'capability:image_edit']);
  const models = ['gemini-2.5-flash', 'capability:web_search', 'gemini-pro', 'capability:image_edit'];
  assert.deepEqual(discoveredModels(models), ['gemini-2.5-flash', 'gemini-pro']); assert.deepEqual(markedKeys(models), ['web_search', 'image_edit']); assert.deepEqual(markedKeys(undefined), []);
});
test('protocol support: Gemini has all three, OpenAI-compatible has images only, Anthropic has none', () => {
  assert.deepEqual(supportedCaps({protocol: 'gemini'}).map(c => c.key), ['web_search', 'image_generate', 'image_edit']);
  assert.deepEqual(supportedCaps({protocol: 'openai'}).map(c => c.key), ['image_generate', 'image_edit']); assert.deepEqual(supportedCaps({}).map(c => c.key), ['image_generate', 'image_edit']);
  assert.ok(!hasCapabilities({protocol: 'anthropic'})); assert.equal(capProtocol({protocol: 'gemini'}), 'gemini');
  assert.equal(protocolOf({protocol: 'gemini'}), 'gemini'); assert.equal(protocolLabel('gemini'), 'Gemini (generateContent)');
});
test('the PUT body keeps the record and the discovered IDs, hands the encrypted auth back, and appends only supported markers', () => {
  const p = {id: 'pv-1', name: 'G', kind: 'hosted', model: 'gemini-pro', endpoint: 'https://g', protocol: 'openai', enabled: true, auth: {type: 'inline', secret: SECRET}, models: ['m1', 'capability:image_edit', 'm2']};
  const b = capabilityPayload(p, ['web_search', 'image_generate']);
  assert.deepEqual(b.models, ['m1', 'm2', 'capability:image_generate'], 'web search is not supported by an OpenAI-compatible provider'); assert.deepEqual(b.auth, {type: 'inline', secret: SECRET});
  assert.equal(b.id, 'pv-1'); assert.equal(b.enabled, true); assert.deepEqual(capabilityPayload(p, []).models, ['m1', 'm2']); assert.ok(sameKeys(['a', 'b'], ['b', 'a']));
});
test('OAuth auth survives a PUT without sending the controller a credential or routing context', () => {
  assert.deepEqual(keepAuth({type: 'antigravity', refresh_pair: SECRET}), {type: 'antigravity'});
  assert.deepEqual(keepAuth({type: 'oauth', preset: 'gemini-cli', context: 'p', secret: SECRET}), {type: 'oauth'});
  assert.match(authRef({type: 'antigravity'}), /Google sign-in/);
  assert.equal(authInfo({status: 'sign_in_expired'}).label, 'sign-in expired');
  assert.equal(authInfo({status: 'signed_out'}).label, 'signed out');
});
test('effect: tools are live only for an enabled provider with an endpoint and a usable credential', () => {
  const p = {enabled: true, endpoint: 'https://g'};
  assert.deepEqual(capabilityEffect(p, ['web_search'], {status: 'present'}), {tools: ['provider_web_search'], live: true, blockers: []});
  assert.deepEqual(capabilityEffect({...p, enabled: false}, ['image_edit'], {status: 'missing'}).blockers, ['the provider is disabled', 'its credential is not usable']); assert.equal(capabilityEffect(p, [], {status: 'present'}).live, false);
});
test('a model refresh that drops markers is detected', () => {
  assert.deepEqual(markersLost({models: ['a', 'capability:web_search']}, {models: ['a', 'b']}), ['web_search']); assert.deepEqual(markersLost({models: ['a']}, {models: ['b']}), []);
});
