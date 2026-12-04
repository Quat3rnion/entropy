import {test} from 'node:test';
import assert from 'node:assert/strict';
import {requiredRole} from './fixtures/controller-role-lookup.js';
import {catalogueMatches, evidenceSessions, hasBlocked, modelPath, profileOptions, rating} from '../src/lib/upkeep.js';

test('upkeep uses only loaded profile and top-level chat identities', () => {
  assert.deepEqual(profileOptions([{id: 'general'}, {id: 'archived', archived: true}]), [{value: 'general', label: 'General'}]);
  const rows = [
    {id: 'row', goal: 'Operator chat', profile_id: 'general', status: 'completed'},
    {id: 'other', profile_id: 'specialist'}, {id: 'child', profile_id: 'general', parent_id: 'row'},
    {id: 'run', profile_id: 'general', card_id: 'card'}, {id: 'unknown'}
  ];
  assert.deepEqual(evidenceSessions(rows, 'general'), [{value: 'row', label: 'Operator chat', sub: 'completed'}]);
  assert.equal(modelPath('p', 'general'), '/projects/p/profiles/general/user-model');
});

test('catalogue search matches terms across name and description and does not mutate input', () => {
  const rows = [{name: 'Review', description: 'Markdown changes'}, {name: 'lint-MARKDOWN', description: 'Review formatting'}];
  assert.deepEqual(catalogueMatches(rows, ' Markdown review ').map(row => row.name), ['lint-MARKDOWN', 'Review']);
  assert.equal(rows[0].name, 'Review');
  assert.deepEqual(catalogueMatches(rows, 'nonexistent'), []);
  assert.equal(hasBlocked({findings: [{blocked: false}]}), false);
  assert.equal(hasBlocked({findings: [{blocked: true}]}), true);
  assert.equal(rating(null), 'unknown');
  assert.equal(rating(0.921), '92%');
});

test('upkeep reads and writes need the operator role', () => {
  assert.equal(requiredRole('GET', modelPath('p', 'general')), 'operator');
  assert.equal(requiredRole('DELETE', `${modelPath('p', 'general')}/facts/f`), 'operator');
  assert.equal(requiredRole('GET', '/projects/p/skills-hub'), 'operator');
  assert.equal(requiredRole('GET', '/projects/p/profiles'), 'viewer');
});
