import test from 'node:test';
import assert from 'node:assert/strict';
import {
  PLAN_STATES, stateLabel, actionLabel, outcomeLabel,
  canDraft, canEdit, canDecide, lockReason,
  createProblem, decisionProblem, ceilingPayload, spendText, ceilingText, isConflict,
  canGenerate, cardGraphCards
} from '../src/lib/planReview.js';
import {graphLayout} from '../src/lib/format.js';

test('every plan state has an honest label and an unknown state renders as itself', () => {
  assert.deepEqual(Object.keys(PLAN_STATES), ['drafting', 'ready_for_review', 'approved', 'rejected', 'revision_requested']);
  assert.equal(stateLabel('drafting'), 'Drafting');
  assert.equal(stateLabel('ready_for_review'), 'Ready for review');
  assert.equal(stateLabel('revision_requested'), 'Revision requested');
  assert.equal(stateLabel('some_future_state'), 'some_future_state');
  assert.equal(actionLabel('request_revision'), 'Request revision');
  assert.equal(actionLabel('unknown_action'), 'unknown_action');
  assert.equal(outcomeLabel('stopped_at_cost_ceiling'), 'Stopped at cost ceiling');
});

test('the state gates mirror the controller: draft from drafting or after a decision, decide only when ready', () => {
  for (const state of ['drafting', 'revision_requested', 'rejected']) assert.equal(canDraft(state), true, state);
  for (const state of ['ready_for_review', 'approved']) assert.equal(canDraft(state), false, state);
  assert.equal(canEdit('ready_for_review'), true);
  assert.equal(canEdit('drafting'), false);
  assert.equal(canEdit('approved'), false);
  assert.equal(canDecide('ready_for_review'), true);
  assert.equal(canDecide('revision_requested'), false);
  for (const state of ['drafting', 'approved', 'rejected', 'revision_requested']) {
    assert.match(lockReason(state), /[a-z]/i, `${state} must say why content is locked`);
  }
  assert.equal(lockReason('ready_for_review'), '');
});

test('the create form enforces the controller bounds in bytes', () => {
  assert.equal(createProblem('Ship the widget', 'Build a widget pipeline.', ''), '');
  assert.equal(createProblem('Ship the widget', 'Build a widget pipeline.', '0.5'), '');
  assert.match(createProblem('', 'prompt', ''), /title/i);
  assert.match(createProblem('  ', 'prompt', ''), /title/i);
  assert.match(createProblem('x'.repeat(513), 'prompt', ''), /title/i);
  assert.equal(createProblem('x'.repeat(512), 'prompt', ''), '');
  assert.match(createProblem('title', '', ''), /source prompt/i);
  assert.match(createProblem('title', 'p'.repeat(65_537), ''), /source prompt/i);
  assert.equal(createProblem('title', 'p'.repeat(65_536), ''), '');
  assert.match(createProblem('title', 'prompt', 'abc'), /cost ceiling/i);
  assert.match(createProblem('title', 'prompt', '-1'), /cost ceiling/i);
  assert.equal(createProblem('title', 'prompt', null), ''); // blank means "no ceiling"
});

test('reject and request revision need a reason of at most 2048 bytes; approve may stay blank', () => {
  assert.match(decisionProblem('reject', '  '), /reason/i);
  assert.match(decisionProblem('request_revision', ''), /reason/i);
  assert.equal(decisionProblem('reject', 'The scope is wrong.'), '');
  assert.equal(decisionProblem('approve', ''), '');
  assert.equal(decisionProblem('approve', 'Ship it.'), '');
  assert.match(decisionProblem('approve', 'a'.repeat(2049)), /2048 bytes/);
  assert.equal(decisionProblem('reject', 'é'.repeat(1024)), ''); // 2048 bytes exactly
});

test('the ceiling payload keeps blank and number distinct', () => {
  assert.equal(ceilingPayload(''), null);
  assert.equal(ceilingPayload(null), null);
  assert.equal(ceilingPayload('0.5'), 0.5);
});

test('spend and ceiling text never invent a number', () => {
  assert.equal(spendText(null), 'No spend recorded yet.');
  assert.equal(spendText({known_usd: 0, priced_calls: 0, unpriced_calls: 0}), 'No priced calls recorded.');
  assert.match(spendText({known_usd: 0, priced_calls: 0, unpriced_calls: 1}), /At least \$0\.00; 1 call unpriced/);
  assert.match(spendText({known_usd: 0.001, priced_calls: 0, unpriced_calls: 3}), /3 calls unpriced/);
  assert.match(spendText({known_usd: 1.5, priced_calls: 2, unpriced_calls: 0}), /\$1\.50 across 2 calls/);
  assert.equal(ceilingText(null), 'No cost ceiling set.');
  assert.match(ceilingText(0.5), /\$0\.50 per draft run\./);
});

test('only a 409 is a revision conflict', () => {
  assert.equal(isConflict({status: 409}), true);
  assert.equal(isConflict({status: 400}), false);
  assert.equal(isConflict(new Error('no status')), false);
});

// ---- Card-graph preview (final slice of t_91ba88ec) ----

test('card generation is enabled only for an approved plan', () => {
  assert.equal(canGenerate('approved'), true);
  for (const state of ['drafting', 'ready_for_review', 'rejected', 'revision_requested', 'some_future_state']) {
    assert.equal(canGenerate(state), false, state);
  }
});

test('the card-graph adapter turns the preview payload into ghost cards graphLayout can draw', () => {
  const graph = {
    plan_id: 'plan-1', revision: 'r'.repeat(64), state: 'approved',
    nodes: [
      {id: 'card-a', step_id: 's1', title: 'First', body: 'b', priority: 0, status: 'draft'},
      {id: 'card-b', step_id: 's2', title: 'Second', body: 'b', priority: 0, status: 'draft'},
      {id: 'card-c', step_id: 's3', title: 'Third', body: 'b', priority: 0, status: 'draft'}
    ],
    edges: [{card: 'card-b', depends_on: 'card-a'}, {card: 'card-c', depends_on: 'card-a'}, {card: 'card-c', depends_on: 'card-b'}]
  };
  const cards = cardGraphCards(graph);
  assert.equal(cards.length, 3);
  assert.deepEqual(cards.map(c => c.id), ['card-a', 'card-b', 'card-c'], 'the step order is kept');
  assert.deepEqual(cards[0].dependencies, []);
  assert.deepEqual(cards[1].dependencies, ['card-a'], 'an edge {card, depends_on} is a dependency OF card');
  assert.deepEqual(cards[2].dependencies, ['card-a', 'card-b']);
  for (const c of cards) {
    assert.equal(c.status, 'draft');
    assert.equal(c.priority, 0);
    assert.equal(typeof c.created_at, 'string');
  }
  // The board layout consumes the result: dependencies sit before dependents, nothing is missing or cyclic.
  const g = graphLayout(cards, cards);
  assert.deepEqual(g.missing, []);
  assert.deepEqual(g.cycleIds, []);
  assert.equal(g.edges.length, 3);
  const x = new Map(g.nodes.map(n => [n.id, n.x]));
  assert.ok(x.get('card-a') < x.get('card-b') && x.get('card-b') < x.get('card-c'), 'the layout must place dependencies first');
});

test('the card-graph adapter is defensive and keeps unknown dependency targets visible', () => {
  assert.deepEqual(cardGraphCards(null), []);
  assert.deepEqual(cardGraphCards(undefined), []);
  assert.deepEqual(cardGraphCards({nodes: 'nope', edges: 5}), []);
  const cards = cardGraphCards({
    nodes: [{id: 'card-a', title: 'A', status: 'draft', priority: 0}],
    edges: [{card: 'card-a', depends_on: 'card-x'}, {card: 'ghost', depends_on: 'card-a'}, null, {card: 'card-a'}]
  });
  assert.equal(cards.length, 1);
  assert.deepEqual(cards[0].dependencies, ['card-x'], 'an unknown target stays for graphLayout missing-node handling');
});