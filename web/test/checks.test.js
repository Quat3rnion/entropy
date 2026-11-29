import assert from 'node:assert/strict';
import test from 'node:test';
import { checkState } from '../src/lib/checks.js';

test('only a persisted boolean true is a pass', () => {
  for (const row of [undefined, {}, {passed: 'false'}]) assert.equal(checkState(row), 'not_run');
  assert.equal(checkState({passed: false}), 'failed');
  assert.equal(checkState({passed: true}), 'passed');
});
