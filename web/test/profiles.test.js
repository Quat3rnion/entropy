import test from 'node:test';
import assert from 'node:assert/strict';
import {profileMention, profileOptions, profileNameProblem} from '../src/lib/profiles.js';

const rows = [{id: 'p1', name: 'Build-bot', description: 'Builds things'}, {id: 'p2', name: 'Old', archived: true}];

test('specialist mentions resolve only from active choices and keep the rest of the message', () => {
  assert.deepEqual(profileMention('  @BUILD-BOT Show status', rows), {value: 'p1', label: 'Build-bot', sub: 'Builds things', input: 'Show status'});
  for (const text of ['@Old hi', '@Build-bot-extra hi', '@Build-bot, hi', 'ask @Build-bot hi']) assert.equal(profileMention(text, rows), null);
  assert.equal(profileOptions(rows).length, 1);
  assert.deepEqual(profileOptions(null), []);
});

test('profile names are mention-safe and cannot replace General', () => {
  assert.equal(profileNameProblem(' QA_bot '), '');
  for (const name of ['GENERAL', 'A B', '', 'x'.repeat(49)]) assert.ok(profileNameProblem(name));
});
