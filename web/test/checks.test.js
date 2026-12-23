import assert from 'node:assert/strict';
import test from 'node:test';
import {candidateChecks, checkState, sharedTreeHint} from '../src/lib/checks.js';

test('only a persisted boolean true is a pass', () => {
  for (const row of [undefined, {}, {passed: 'false'}]) assert.equal(checkState(row), 'not_run');
  assert.equal(checkState({passed: false}), 'failed');
  assert.equal(checkState({passed: true}), 'passed');
});

test('candidate checks list the shared tree, and an absent or unknown result is not_run', () => {
  const states = checks => candidateChecks(checks).map(c => [c.name, c.state]);
  assert.deepEqual(states({regression: 'passed', base: 'failed', shared_tree: 'failed'}), [['regression', 'passed'], ['base', 'failed'], ['shared_tree', 'failed']]);
  assert.deepEqual(states({regression: 'passed', base: 'passed'})[2], ['shared_tree', 'not_run']);
  for (const checks of [undefined, null, {}, {regression: true, base: '', shared_tree: 'green'}])
    assert.deepEqual(states(checks).map(c => c[1]), ['not_run', 'not_run', 'not_run']);
});

test('the shared tree hint shows only when the candidate passed and the worker directory failed', () => {
  assert.match(sharedTreeHint({regression: 'passed', shared_tree: 'failed'}), /not in the candidate.*build log.*before approval/);
  for (const checks of [undefined, null, {}, {regression: 'passed'}, {regression: 'passed', shared_tree: 'passed'}, {regression: 'passed', shared_tree: 'not_run'},
    {regression: 'failed', shared_tree: 'failed'}, {shared_tree: 'failed'}]) assert.equal(sharedTreeHint(checks), '');
});

test('the contract knows the recorded checks and the names that it does not', async () => {
  const {RECORDED_CHECKS, uncountedChecks} = await import('../src/lib/checks.js');
  assert.deepEqual(RECORDED_CHECKS, ['regression', 'base']);
  assert.deepEqual(uncountedChecks(['regression', 'unit-tests', 'base', 'shared_tree']), ['unit-tests', 'shared_tree']); assert.deepEqual(uncountedChecks(undefined), []);
});

test('the contract editor always offers the checks that Entropy records', async () => {
  const {contractOptions} = await import('../src/lib/checks.js');
  const rows = (...args) => contractOptions(...args).map(o => [o.value, o.sub]);
  assert.deepEqual(rows([], [], []), [['regression', 'Entropy records it'], ['base', 'Entropy records it']]);
  assert.deepEqual(rows(['new', 'base'], ['base', 'lint'], ['regression', 'unit']), [
    ['regression', 'Entropy records it, recorded on this card'], ['base', 'Entropy records it, in the contract'], ['new', 'new name'], ['lint', 'in the contract'], ['unit', 'recorded on this card']]);
});

test('a required check with a recorded pass is not uncounted', async () => {
  const {uncountedChecks} = await import('../src/lib/checks.js');
  const recorded = [{name: 'unit-tests', passed: true}, {name: 'lint', passed: false}];
  assert.deepEqual(uncountedChecks(['regression', 'unit-tests', 'lint', 'docs'], recorded), ['lint', 'docs']);
});
