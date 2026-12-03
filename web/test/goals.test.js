import test from 'node:test';
import assert from 'node:assert/strict';
import {goalDraft, goalInput, goalProgress, goalSpend, nextHeartbeat} from '../src/lib/goals.js';

test('goal input accepts only selected owners and a valid schedule', () => {
  const draft = {...goalDraft(), title: ' Release ', objective: ' Ship ', owner: 'keeper',
    criteria: 'Build passes\n\nReview done', seconds: 60, limit: 0, cardIds: ['card-one']};
  assert.deepEqual(goalInput(draft, [{value: 'keeper'}]).data, {
    title: 'Release', objective: 'Ship', owner: 'keeper', criteria: ['Build passes', 'Review done'],
    kind: {type: 'interval', seconds: 60}, limit_usd: 0, card_ids: ['card-one'],
  });
  assert.match(goalInput(draft, []).problem, /select an agent/i);
  assert.match(goalInput({...draft, seconds: 0}, [{value: 'keeper'}]).problem, /positive/i);
  assert.match(goalInput({...draft, type: 'daily', time: '24:00'}, [{value: 'keeper'}]).problem, /UTC/i);
});

test('closed, paused and budget-blocked goals do not show a scheduled time', () => {
  const g = {status: 'active', schedule: {enabled: true, next_at: '2026-12-03T00:00:00Z'}};
  assert.equal(nextHeartbeat(g), g.schedule.next_at);
  assert.equal(nextHeartbeat({...g, status: 'completed'}), null);
  assert.equal(nextHeartbeat({...g, budget_pause: 'Goal limit reached'}), null);
  assert.equal(nextHeartbeat({...g, schedule: {...g.schedule, enabled: false}}), null);
});

test('goal progress and spend do not infer missing values', () => {
  assert.equal(goalProgress({}), 'unknown');
  assert.equal(goalProgress({criteria: [{checked: true}, {checked: false}]}), '1 / 2');
  assert.equal(goalSpend({}), 'unknown');
  assert.match(goalSpend({spend: {known_usd: 0.12, unpriced_calls: 2}}), /at least \$0\.12.*2 calls unpriced/);
});
