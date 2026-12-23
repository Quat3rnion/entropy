import test from 'node:test';
import assert from 'node:assert/strict';
import {reviewHistory} from '../src/lib/auto-review.js';

const P = 'attempt-1', reason = 'The predecessor workspace is unavailable.';
const event = (kind, detail) => ({card_id: 'card', kind, detail: typeof detail === 'string' ? detail : JSON.stringify(detail)});
const finished = (attempt_id = P) => event('auto_review.finished', {attempt_id, candidate_revision: 'a'.repeat(40), reviewer_profile: 'audit',
  reviewer_session: `ses-${attempt_id}`, result: 'rework_pending', reason: 'Recorded.', verdict: {decision: 'request_changes', rationale: 'Fix it.', findings: []}});
const stop = (why = reason, attempt_id = P) => [
  event('auto_review.rework_needs_operator', {attempt_id, reason: why}),
  event('card.blocked', {kind: 'capability', source_phase: 'ready', reason: `${why} Unblock this card to make the rework eligible again.`}),
];
const unblock = event('card.unblocked', 'ready');
const dispatch = (attempt_id, predecessor = P) => event('auto_review.rework_dispatched', {predecessor, attempt_id});
const read = (...events) => reviewHistory(events.flat(), 'card');
const followup = (...events) => read(...events).rows.find(r => r.attempt === P).followup;
const stopped = {label: 'Rework needs an operator', reason};
const reserved = successor => ({label: 'Replacement attempt reserved', successor});

test('a stopped rework that starts again shows the replacement attempt', () => {
  const history = read(finished(), stop(), unblock, dispatch('attempt-2'));
  assert.deepEqual(history.rows[0].followup, reserved('attempt-2'));
  assert.equal(history.unreadable, false, 'the plain text card.unblocked detail is not a reviewer record');
  assert.deepEqual(followup(finished(), stop('First stop.'), unblock, stop(), unblock, dispatch('attempt-2')), reserved('attempt-2'));
});

test('a stopped rework still needs an operator until the controller dispatches it', () => {
  assert.deepEqual(followup(finished(), stop()), stopped);
  assert.deepEqual(followup(finished(), stop(), unblock), stopped);
  assert.deepEqual(followup(finished(), stop('First stop.'), unblock, stop()), stopped);
});

test('a stop after a dispatch for the same attempt shows the later state', () => {
  assert.deepEqual(followup(finished(), dispatch('attempt-2'), stop()), stopped);
  assert.deepEqual(followup(finished(), stop(), unblock, dispatch('attempt-2'), stop('Second stop.')), {...stopped, reason: 'Second stop.'});
});

test('a follow-up is never borrowed from another attempt, and an incomplete one does not replace a complete one', () => {
  assert.deepEqual(followup(finished(), stop(), dispatch('attempt-9', 'attempt-8'), stop('Other.', 'attempt-8')), stopped);
  assert.deepEqual(followup(finished(), stop(), dispatch(P), dispatch('bad id')), stopped);
  assert.deepEqual(followup(finished(), dispatch('attempt-2'), stop(' ')), reserved('attempt-2'));
  assert.equal(followup(dispatch('too-early'), finished()), undefined);
  assert.deepEqual(followup(finished(), stop(), {...dispatch('attempt-2'), card_id: 'other'}), stopped);
  const both = read(finished(), stop(), unblock, dispatch('attempt-2'), finished('attempt-2'), stop('Second stop.', 'attempt-2')).rows;
  assert.deepEqual(both.map(r => [r.attempt, r.followup]), [['attempt-2', {...stopped, reason: 'Second stop.'}], [P, reserved('attempt-2')]]);
});

test('an unreadable follow-up is reported and keeps the last readable one', () => {
  const history = read(finished(), stop(), event('auto_review.rework_dispatched', 'not JSON'));
  assert.equal(history.unreadable, true);
  assert.deepEqual(history.rows[0].followup, stopped);
});

const claimed = (session, attempt_id = P) => event('auto_review.claimed', {attempt_id, candidate_revision: 'a'.repeat(40), reviewer_profile: 'audit', reviewer_session: session});
const unsent = (session, extra = {}, attempt_id = P) => event('auto_review.unsent', {attempt_id, reviewer_session: session, ...extra});
const current = (...events) => reviewHistory(events.flat(), 'card', P);

test('a claim whose request was not sent is one honest row', () => {
  const {rows, unreadable} = current(claimed('ses-1'), unsent('ses-1', {reason: 'No connection. API_TOKEN=test-fixture-token'}));
  assert.equal(unreadable, false);
  assert.deepEqual(rows.map(r => [r.label, r.session, r.reason]), [['Not sent. Automatic review tries again', 'ses-1', 'No connection. API_TOKEN=[redacted]']]);
  assert.doesNotMatch(rows[0].detail, /unknown/);
  assert.equal(current(claimed('ses-1'), unsent('ses-1')).rows[0].reason, '');
  // Automatic review cannot claim an attempt that is not in review.
  assert.deepEqual(read(claimed('ses-1'), unsent('ses-1')).rows.map(r => r.label), ['Not sent']);
});

test('repeated unsent requests of one attempt show the latest state only', () => {
  const twice = [claimed('ses-1'), unsent('ses-1'), claimed('ses-2'), unsent('ses-2')];
  assert.deepEqual(current(...twice).rows.map(r => r.session), ['ses-2']);
  const third = current(...twice, claimed('ses-3')).rows;
  assert.deepEqual(third.map(r => [r.label, r.session]), [['Claim recorded', 'ses-3']]);
  const manual = {...claimed('ses-3'), kind: 'manual_review.claimed'};
  assert.deepEqual(current(...twice, manual).rows.map(r => r.session), ['ses-3']);
  assert.deepEqual(current(...twice, claimed('ses-9', 'attempt-2')).rows.map(r => r.attempt), ['attempt-2', P]);
});

test('an unsent event changes only its own open claim', () => {
  assert.match(current(claimed('ses-1')).rows[0].detail, /activity is unknown/);
  assert.equal(current(claimed('ses-1'), unsent('ses-2')).rows[0].label, 'Claim recorded');
  assert.equal(current(finished(), unsent(`ses-${P}`)).rows[0].label, 'Rework pending');
  assert.deepEqual(current(unsent('ses-1')), {rows: [], unreadable: false});
  assert.equal(current(claimed('ses-1'), event('auto_review.unsent', '{}')).unreadable, true);
});
