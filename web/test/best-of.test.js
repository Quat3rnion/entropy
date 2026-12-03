import test from 'node:test';
import assert from 'node:assert/strict';
import {attemptChoices, attemptCost, newBatchId, sharedBudget} from '../src/lib/best-of.js';
import {spendingEditWarning} from '../src/lib/spending.js';

test('best-of choices send only loaded model and route values', () => {
  const model = {provider_id:'provider', model:'model'};
  const options = [{value:'loaded', target:model}, {value:'route:work', route:'work'}];
  assert.deepEqual(attemptChoices([{agent:'reviewer', binding:'loaded'}, {agent:'unknown', binding:'route:work'}], [{value:'reviewer'}], options),
    [{agent:'reviewer', model}, {route:'work'}]);
  assert.deepEqual(attemptChoices([{agent:'typed value', binding:'typed value'}], [], options), [{}]);
});

test('best-of costs and remaining budget do not treat unpriced calls as free', () => {
  const spend = {known_usd:8, priced_calls:1, unpriced_calls:2};
  assert.equal(attemptCost(null), 'Not recorded');
  assert.equal(attemptCost({known_usd:0, unpriced_calls:2, priced_calls:0}), '2 calls unpriced');
  assert.equal(attemptCost(spend), 'at least $8.00, 2 calls unpriced');
  assert.match(sharedBudget({limits:{limit_usd:10}, spend}), /at most \$2\.00.*share/);
  assert.match(sharedBudget({limits:{limit_usd:1}, spend:{known_usd:3, priced_calls:1}}), /\$0\.00/);
  assert.equal(sharedBudget({limits:{limit_usd:null}}), '');
});

test('the start form can generate a stable UUID without a secure origin', () => {
  assert.match(newBatchId(), /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/);
});

test('resuming or changing a limit warns before releasing paused sibling edits', () => {
  const paused = {paused_attempts_with_edits:1};
  assert.equal(spendingEditWarning(paused, true), "This attempt's unsaved edits will be discarded.");
  assert.equal(spendingEditWarning(paused, false), "This attempt's unsaved edits will be discarded.");
  assert.match(spendingEditWarning({paused_attempts_with_edits:2, paused_children_with_edits:2}, false), /2 paused children.*2 paused attempts/);
  assert.equal(spendingEditWarning({paused_attempts_with_edits:0}, true), '');
});
