import test from 'node:test';
import assert from 'node:assert/strict';
import {splitChildren} from '../src/lib/delegation.js';
import {autoRunView} from '../src/lib/autorun.js';
import {applyEvent} from '../src/lib/chatstream.js';

const row = {title: '  Update parser ', goal: ' Keep comments ', deliverable: ' Parser notes ', owner: 'reader'};

test('split only sends complete rows with an owner selected from the project profiles', () => {
  const options = [{value: 'reader', label: 'reader'}];
  assert.deepEqual(splitChildren([row], options), [{
    title: 'Update parser', goal: 'Keep comments', deliverable: 'Parser notes', owner: 'reader'
  }]);
  assert.equal(splitChildren([{...row, owner: 'typed-name'}], options), null);
  assert.equal(splitChildren([{...row, goal: ' '}], options), null);
  assert.equal(splitChildren([row, {...row, deliverable: ''}], options), null);
  assert.equal(splitChildren([], options), null);
  assert.equal(splitChildren([row], []), null);
});

test('child cards stay distinct in a streamed turn without duplicate entries', () => {
  const turn = {parts: []};
  const entry = {card_id: 'card-1', title: 'Edit parser', assignee: 'builder', status: 'draft'};
  applyEvent(turn, 'child_card', entry, 0);
  applyEvent(turn, 'child_card', entry, 1);
  assert.deepEqual(turn.parts.map(part => [part.kind, part.cardId]), [['child_card', 'card-1']]);
});

test('a parent waiting for children and a child handoff do not report a pass', () => {
  const waiting = autoRunView({status: 'waiting_on_children'});
  assert.equal(waiting.tone, 'warn');
  assert.equal(waiting.checks[0].state, 'not_run');
  const handoff = autoRunView({status: 'review', checks: {regression: 'not_run'}});
  assert.doesNotMatch(handoff.text, /passed verification\./);
});
