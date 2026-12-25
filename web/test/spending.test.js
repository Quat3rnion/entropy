import test from 'node:test';
import assert from 'node:assert/strict';
import {limitProblem, limitPayload, spendLabel, spendDetail, meterSpendingPath, childEditWarning} from '../src/lib/spending.js';
import {requiredRole} from './fixtures/controller-role-lookup.js';
import {autoRunView} from '../src/lib/autorun.js';

test('spend distinguishes absent data, free use, and an unpriced lower bound', () => {
  assert.equal(spendLabel(null), '');
  assert.equal(spendLabel({known_usd: 0, priced_calls: 0, unpriced_calls: 0}), '');
  assert.equal(spendLabel({known_usd: 0, priced_calls: 1, unpriced_calls: 0}), '$0.00');
  assert.equal(spendLabel({known_usd: 0, priced_calls: 0, unpriced_calls: 1}), '1 call unpriced', 'a zero that only says that no price is known is not shown');
  assert.equal(spendLabel({known_usd: 0, priced_calls: 2, unpriced_calls: 3}), '3 calls unpriced');
  assert.equal(spendLabel({known_usd: 4.75, priced_calls: 2, unpriced_calls: 3}), 'at least $4.75, 3 calls unpriced');
  assert.equal(spendLabel({known_usd: 0.000001, priced_calls: 1, unpriced_calls: 0}), '$0.000001');
  assert.equal(spendLabel({known_usd: 1.000000006, priced_calls: 1, unpriced_calls: 1}), 'at least $1.00, 1 call unpriced');
});

test('the cost detail says what the short label leaves out', () => {
  assert.equal(spendDetail(null), '');
  assert.equal(spendDetail({known_usd: 0, priced_calls: 0, unpriced_calls: 3}), 'The cost is unknown: 3 calls have no price.');
  assert.equal(spendDetail({known_usd: 8, priced_calls: 1, unpriced_calls: 1}), 'The recorded cost is at least $8.00: 1 call has no price.');
  assert.equal(spendDetail({known_usd: 0.25, priced_calls: 2, unpriced_calls: 0}), 'The recorded cost is $0.25.');
});

test('USD form accepts blank, zero and decimals and rejects amounts above the parent balance', () => {
  assert.deepEqual(limitPayload('', '', true), {limit_usd: null, daily_limit_usd: null, block_unpriced: true});
  assert.deepEqual(limitPayload('0'), {limit_usd: 0});
  assert.deepEqual(limitPayload('12.50', '0.01', false), {limit_usd: 12.5, daily_limit_usd: 0.01, block_unpriced: false});
  for (const value of ['-0.01', '1e309', '0xff', '1,000', 'nan']) assert.ok(limitProblem(value));
  assert.ok(limitProblem('2.1', 2));
  assert.equal(limitProblem('2.00', 2), '');
  assert.equal(limitProblem('', 0), '');
});

test('project and card spending writes need the operator role', () => {
  assert.equal(requiredRole('PUT', '/api/projects/project-1/spending'), 'operator');
  assert.equal(requiredRole('PUT', '/api/cards/card-1/spending'), 'operator');
  assert.equal(requiredRole('POST', '/api/cards/card-1/spending/resume'), 'operator');
  assert.equal(requiredRole('GET', '/api/projects/project-1/spending/cards'), 'viewer');
});

test('recorded chat and session meters use the session scope; unrecorded chat uses the project chat scope', () => {
  assert.equal(meterSpendingPath('p', 's'), '/sessions/s/spending');
  assert.equal(meterSpendingPath('p', ''), '/projects/p/spending/chat');
  assert.equal(meterSpendingPath('', ''), '');
});

test('automatic card runs report a spending pause as a warning, not a failure', () => {
  const row = autoRunView({status: 'spending_paused', card_state: 'blocked'});
  assert.equal(row.tone, 'warn');
  assert.equal(row.title, 'Spending paused');
  assert.match(row.text, /Resume once/);
});

test('resume and limit changes warn before discarding unsaved delegated child edits', () => {
  assert.equal(childEditWarning({}, true), '');
  assert.equal(childEditWarning({unsaved_child_edits: true}, true), "This child's unsaved edits will be discarded.");
  assert.match(childEditWarning({unsaved_child_edits: true}, false), /This child's unsaved edits will be discarded/);
  assert.match(childEditWarning({paused_children_with_edits: 2}, false), /2 paused children/);
  assert.equal(childEditWarning({paused_children_with_edits: 2}, true), '');
});
