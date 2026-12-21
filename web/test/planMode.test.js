import test from 'node:test';
import assert from 'node:assert/strict';
import {planFields, planDraft, planProblem, decisionProblem, modeValue} from '../src/lib/planMode.js';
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
