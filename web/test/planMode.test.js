import test from 'node:test';
import assert from 'node:assert/strict';
import {planFields, planDraft, planProblem, decisionProblem, modeValue, adoptPlan} from '../src/lib/planMode.js';
import {autoRunView} from '../src/lib/autorun.js';

test('the editor represents each list as one entry per line', () => {
  const original = {steps: ['Inspect'], files: ['src/file.rs'], checks: []};
  assert.deepEqual(planDraft(planFields(original)), original);
  assert.deepEqual(planDraft({steps: ' Inspect \n\n Edit ', files: '', checks: 'check A\r\ncheck B'}), {
    steps: ['Inspect', 'Edit'], files: [], checks: ['check A', 'check B'],
  });
});

test('the editor enforces bounds in bytes and requires a rejection comment', () => {
  assert.match(planProblem(planDraft({})), /step/i);
  const draft = text => ({steps: [text], files: [], checks: []});
  assert.equal(planProblem(draft('é'.repeat(256))), '');
  assert.match(planProblem(draft('é'.repeat(257))), /512 bytes/);
  assert.match(decisionProblem(' ', true), /comment/i);
  assert.equal(decisionProblem('', false), '');
  assert.match(decisionProblem('a'.repeat(2049), false), /2048 bytes/);
});

test('inherit and explicit off stay distinct, and a planning run shows checks as not run', () => {
  assert.equal(modeValue('inherit'), null);
  assert.equal(modeValue('off'), false);
  assert.equal(modeValue('on'), true);
  const result = autoRunView({status: 'plan_ready', card_state: 'plan_ready'});
  assert.equal(result.title, 'Plan ready');
  assert.deepEqual(result.checks.map(check => check.state), ['not_run', 'not_run', 'not_run']);
});

test('an edit continues from a newer plan: the typed list stays, the others follow, and the changes are listed', () => {
  const original = planFields({steps: ['Old'], files: ['a.rs'], checks: ['Test']});
  const next = adoptPlan({...original, steps: 'Mine'}, original, {revision: 7, draft: {steps: ['Theirs'], files: ['a.rs', 'b.rs'], checks: ['Test']}});
  assert.equal(next.revision, 7);
  assert.deepEqual(next.fields, {steps: 'Mine', files: 'a.rs\nb.rs', checks: 'Test'});
  assert.deepEqual(next.original, {steps: 'Theirs', files: 'a.rs\nb.rs', checks: 'Test'});
  assert.deepEqual(next.rows, [{label: 'Steps', value: 'Theirs', kept: true}, {label: 'Files', value: 'a.rs\nb.rs', kept: false}]);
});
