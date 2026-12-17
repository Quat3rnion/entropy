import test from 'node:test';
import assert from 'node:assert/strict';
import {profileAssignment, profileMention, profileOptions, profileNameProblem} from '../src/lib/profiles.js';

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

test('automatic assignment needs a named agent and keeps the original rule text', () => {
  assert.equal(profileAssignment({}, '').problem, '');
  assert.match(profileAssignment({auto_assign: true}, '').problem, /agent/);
  const specialist = {auto_assign: true, agent: 'builder'};
  assert.equal(profileAssignment(specialist, '').problem, '');
  assert.match(profileAssignment({...specialist, assignment_required: true}, '').problem, /at least one/);
  assert.match(profileAssignment(specialist, 'path:').problem, /value/);
  assert.deepEqual(profileAssignment(specialist, '  Build app  \r\n\nlabel:foo\npath:web/src/\nproject:Loom'), {
    rules: ['Build app', 'label:foo', 'path:web/src/', 'project:Loom'], problem: ''
  });
});

test('assignment limits count nonblank rules and UTF-8 bytes', () => {
  const text = Array.from({length: 32}, (_, i) => `label:${i}`).join('\n');
  assert.equal(profileAssignment({}, `${text}\n  `).problem, '');
  assert.match(profileAssignment({}, `${text}\nextra`).problem, /32/);
  assert.equal(profileAssignment({}, 'é'.repeat(60)).problem, '');
  assert.match(profileAssignment({}, 'é'.repeat(60) + 'x').problem, /120 bytes/);
});
