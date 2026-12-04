import {test} from 'node:test';
import assert from 'node:assert/strict';
import {requiredRole} from './fixtures/controller-role-lookup.js';
import {pairCommand, userSettings, userOptions} from '../src/lib/messagingGateway.js';

test('the panel uses the controller messaging role', () => {
  for (const [method, path] of [['GET', '/messaging'], ['PUT', '/messaging/discord'],
    ['POST', '/messaging/email/pair'], ['PUT', '/messaging/telegram/users/pair-1']]) {
    assert.equal(requiredRole(method, path), 'operator');
  }
});

test('pairing commands contain the code, and the email command also needs a key', () => {
  assert.equal(pairCommand({code: 'once'}), 'pair once');
  assert.equal(pairCommand({code: 'once', mail_proof: 'proof'}), 'pair once proof');
});

test('test recipients come from the platform allowlist; updates omit platform identity', () => {
  const user = {id: 'id-1', user: 'Alice', role: 'viewer', allowed: true, preferences: {cards: true}};
  assert.deepEqual(userOptions([user, {...user, id: 'id-2', allowed: false}]), [{value: 'id-1', label: 'Alice'}]);
  assert.deepEqual(userSettings(user), {role: 'viewer', allowed: true, preferences: {cards: true}});
});
