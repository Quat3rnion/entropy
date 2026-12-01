import {test} from 'node:test';
import assert from 'node:assert/strict';
import {capOf, capProblem, capPayload, capText, capSummary, counterText, isBusy, CAP_LIMIT} from '../src/lib/concurrency.js';

const LIST = [{provider_id: 'p1', max: 4, in_flight: 2, waiting: 1}, {provider_id: 'p2', max: 0, in_flight: 0, waiting: 0}, {provider_id: 'p3', max: null, in_flight: 0, waiting: 0}];

test('the cap is matched by provider_id; absent or null max means no limit', () => {
  assert.equal(capOf(LIST, 'p1').max, 4); assert.equal(capOf(LIST, 'p2').max, 0, '0 is a cap, not no limit');
  assert.equal(capOf(LIST, 'p3'), null); assert.equal(capOf(LIST, 'zz'), null); assert.equal(capOf(null, 'p1'), null); assert.equal(capOf([], 'p1'), null);
});

test('the field accepts empty (no limit) or a whole number 0..10000 and nothing else', () => {
  for (const ok of ['', '  ', '0', '1', '16', String(CAP_LIMIT), ' 7 ']) assert.equal(capProblem(ok), '', ok);
  for (const bad of ['-1', '1.5', 'abc', '1e3', '10001', '4 5']) assert.notEqual(capProblem(bad), '', bad);
  assert.equal(CAP_LIMIT, 10000);
});

test('the PUT body is {max: number} or {max: null}; 0 stays 0', () => {
  assert.deepEqual(capPayload(''), {max: null}); assert.deepEqual(capPayload(' 8 '), {max: 8}); assert.deepEqual(capPayload('0'), {max: 0});
  assert.equal(capText(capOf(LIST, 'p2')), '0'); assert.equal(capText(null), '');
});

test('the summary states the semantics: no limit, pause at 0, a bound otherwise', () => {
  assert.match(capSummary(null), /No limit/); assert.match(capSummary(capOf(LIST, 'p2')), /Paused[\s\S]*refuses every/);
  assert.match(capSummary(capOf(LIST, 'p1')), /At most 4 concurrent inference requests/); assert.match(capSummary({max: 1}), /1 concurrent inference request\./);
});

test('the counters come from the controller row, with no invented values', () => {
  assert.equal(counterText(capOf(LIST, 'p1')), '2 of 4 in flight, 1 waiting.'); assert.equal(counterText(null), '');
  assert.equal(counterText({max: 3}), '0 of 3 in flight, 0 waiting.');
});

test('the chat fast-fail answer is recognised as busy; other model errors are not', () => {
  assert.ok(isBusy('Model busy: provider Halogen (p1) is at its concurrency limit (2); waited 0ns'));
  assert.ok(isBusy('provider Halogen (p1) is at its concurrency limit (2); waited 0ns'));
  assert.equal(isBusy('provider returned HTTP 401'), false); assert.equal(isBusy(null), false);
});
