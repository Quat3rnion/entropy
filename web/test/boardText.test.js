import test from 'node:test';
import assert from 'node:assert/strict';
import {runForAttempt, moveRefusalText, eventLabel, eventSummary, queueDecision, quickLabel, autoRunOffered} from '../src/lib/boardText.js';
import {phaseOf, PHASE_LABEL, feedRows, groupEvents} from '../src/lib/format.js';

test('runForAttempt: finds the run by attempt_id, not by run id', () => {
  const runs = [{id: 'run-1', attempt_id: 'attempt-a'}, {id: 'run-2', attempt_id: 'attempt-b'}];
  assert.equal(runForAttempt(runs, 'attempt-b').id, 'run-2');
  assert.equal(runForAttempt(runs, 'run-1'), null);
  assert.equal(runForAttempt(null, 'attempt-a'), null);
  assert.equal(runForAttempt(runs, ''), null);
});

test('moveRefusalText: uses status names and the controller reason, without the API path or the HTTP code', () => {
  const err = Object.assign(new Error('/cards/card-a023101c-003d-4ba9-be68-7a65244d1a55/move: invalid transition Ready -> Done (400)'), {status: 400, detail: {error: 'invalid transition Ready -> Done'}});
  const text = moveRefusalText('Probe', 'ready', 'done', err);
  assert.equal(text, 'The controller refused to move "Probe" from ready to done: invalid transition Ready -> Done.');
  assert.doesNotMatch(text, /\/cards\/|\(400\)|card-a023/);
  // Without a structured detail, strip the leading path and the trailing code from the message.
  const bare = moveRefusalText('Probe', 'ready', 'review', new Error('/cards/card-1/move: nope (409)'));
  assert.equal(bare, 'The controller refused to move "Probe" from ready to review: nope.');
  assert.equal(moveRefusalText('P', 'ready', 'done', new Error('')), 'The controller refused to move "P" from ready to done.');
});

test('eventSummary: resolves card ids to titles and formats known JSON details', () => {
  const titleOf = id => ({'card-0e5b8522-90a1-4c77-9c72-b145d80301b1': 'Fix lease expiry race'})[id];
  assert.equal(eventSummary({kind: 'dependency.added', detail: 'card-0e5b8522-90a1-4c77-9c72-b145d80301b1'}, titleOf), 'Depends on "Fix lease expiry race"');
  assert.equal(eventSummary({kind: 'dependency_wait', detail: 'card-0e5b8522-90a1-4c77-9c72-b145d80301b1'}, titleOf), 'Waits for "Fix lease expiry race"');
  assert.equal(eventSummary({kind: 'dependency.added', detail: 'card-ffffffff-0000-0000-0000-000000000000'}, titleOf), 'Depends on card ffffffff');
  const blocked = JSON.stringify({card_id: 'card-x', kind: 'needs_input', reason: 'Need the signing key', count: 1, source_phase: 'ready'});
  assert.equal(eventSummary({kind: 'card.blocked', detail: blocked}, titleOf), 'Needs input: Need the signing key');
  assert.equal(eventSummary({kind: 'completion.contract_set', detail: '["unit-tests","lint"]'}, titleOf), 'unit-tests, lint');
  assert.equal(eventSummary({kind: 'completion.contract_set', detail: '[]'}, titleOf), 'none');
  assert.equal(eventSummary({kind: 'card.created', detail: 'Plain text'}, titleOf), 'Plain text');
  assert.equal(eventSummary({kind: 'attempt.reserved', detail: 'attempt-4b094416-0bba-4857-8c43-8e71f25b51fb'}, titleOf), 'Attempt 4b094416');
  assert.equal(eventSummary({kind: 'x', detail: 'see card-0e5b8522-90a1-4c77-9c72-b145d80301b1 now'}, titleOf), 'see "Fix lease expiry race" now');
  assert.equal(eventSummary({kind: 'x', detail: null}, titleOf), '');
  // Secrets are still redacted.
  assert.match(eventSummary({kind: 'x', detail: 'token=sk-abcdefghijklmnop'}, titleOf), /\[redacted\]/);
});

test('phases: dependency_wait folds into Dependencies and every seen prefix has a label', () => {
  assert.equal(phaseOf('dependency_wait'), 'dependency');
  assert.equal(phaseOf('dependency.added'), 'dependency');
  for (const k of ['auto_triage', 'completion', 'auto_review', 'card', 'attempt', 'dependency']) assert.ok(PHASE_LABEL[k], k);
  const rows = [{card: {id: 'c'}, events: [{seq: 1, at: 'a', kind: 'dependency_wait'}, {seq: 2, at: 'b', kind: 'dependency.added'}, {seq: 3, at: 'c', kind: 'card.ready'}]}];
  assert.equal(feedRows(rows, 'dependency').length, 2);
  assert.equal(groupEvents(rows[0].events).length, 2);
});

test('queueDecision: only cards that can become eligible are waiting', () => {
  assert.deepEqual(queueDecision({next: true}), {label: 'next', tone: 'ok'});
  assert.deepEqual(queueDecision({next: false, wait: {kind: 'not_ready'}}), {label: 'not eligible', tone: ''});
  assert.deepEqual(queueDecision({next: false, wait: {kind: 'dependencies'}}), {label: 'waiting', tone: 'warn'});
  assert.deepEqual(queueDecision({next: false, wait: {kind: 'capacity'}}), {label: 'waiting', tone: 'warn'});
  assert.deepEqual(queueDecision({next: false, wait: {kind: 'running'}}), {label: 'not eligible', tone: ''});
});

test('quickLabel and autoRunOffered', () => {
  assert.equal(quickLabel('review'), 'Request review');
  assert.equal(quickLabel('ready'), 'Mark ready');
  assert.equal(quickLabel('pause'), 'Pause');
  assert.equal(autoRunOffered('running'), false);
  assert.equal(autoRunOffered('done'), false);
  assert.equal(autoRunOffered('ready'), true);
  assert.equal(autoRunOffered('review'), false);
});

// 2.06: a card's hold, owner and blockers are in its accessible name, so they do not depend on color.
test('cardStateText: hold, owner and blockers are spoken; unknown owners are not guessed', async () => {
  const {cardStateText, blockerText} = await import('../src/lib/boardText.js');
  const held = {title: 'Release notes', status: 'ready', priority: 2, auto_dispatch_hold: true};
  assert.equal(cardStateText(held, {owner: 'alice', blockers: ['Signing key rotation']}),
    'Release notes, status ready, priority 2, on hold: automatic dispatch skips it, owner alice, waits on 1 open dependency: Signing key rotation');
  // A hold matters only while the card is ready.
  assert.doesNotMatch(cardStateText({...held, status: 'blocked'}), /on hold/);
  assert.match(cardStateText(held, {owner: 'unassigned'}), /, no owner$/);
  assert.match(cardStateText(held, {owner: 'unavailable'}), /, owner unknown$/);
  assert.match(cardStateText(held, {owner: 'unknown'}), /, owner unknown$/);
  assert.doesNotMatch(cardStateText(held, {owner: 'loading'}), /owner/);
  assert.match(cardStateText(held, {stalled: true, unread: 3, moving: true}), /, stalled, .*3 unread forge events, moving$/);
  assert.match(cardStateText({...held, status: 'paused'}, {stalled: true, stopped: true}), /status paused, release needed,/);
  assert.equal(blockerText([]), '');
  assert.equal(blockerText(['A', 'B']), 'waits on 2 open dependencies: A, B');
  assert.equal(blockerText(['A', 'B', 'C', 'D', 'E']), 'waits on 5 open dependencies: A, B, C and 2 more');
});

test('statusCounts: counts only the rows of the view, and All leaves archived out unless shown', async () => {
  const {statusCounts} = await import('../src/lib/boardText.js');
  const pool = [{status: 'ready'}, {status: 'ready'}, {status: 'todo'}, {status: 'archived'}];
  const c = statusCounts(pool, false);
  assert.equal(c.all, 3); assert.equal(c.by.ready, 2); assert.equal(c.by.todo, 1); assert.equal(c.by.done, 0); assert.equal(c.by.archived, 1);
  assert.equal(statusCounts(pool, true).all, 4);
  assert.equal(statusCounts([], false).all, 0);
});

test('clearedFilters: resets every filter; the board also hides archived cards again, the queue keeps its archived choice', async () => {
  const {clearedFilters} = await import('../src/lib/boardText.js');
  const f = {status: ['ready'], owner: 'x', priority: 'high', search: 'q', showArchived: true};
  assert.deepEqual(clearedFilters(f, true), {status: [], owner: 'all', priority: 'all', search: '', showArchived: false});
  assert.deepEqual(clearedFilters(f, false), {status: [], owner: 'all', priority: 'all', search: '', showArchived: true});
});

test('eventSummary: an automatic retry names its count and cause', () => {
  const retry = over => eventSummary({kind: 'auto_retry.unblocked', detail: JSON.stringify({attempt_id: 'attempt-1', retry_class: 'checks_failed', retry: 1, limit: 3, block_seq: 123, ...over})});
  assert.equal(retry(), 'Automatic retry 1 (attempt limit 3): checks failed');
  assert.equal(retry({retry_class: 'turn_limit', retry: 2}), 'Automatic retry 2 (attempt limit 3): turn limit');
  assert.equal(PHASE_LABEL.auto_retry, 'Automatic retry');
  // Unknown or malformed details keep the generic summary: the recorded text.
  for (const over of [{retry_class: 'verification_unfinished'}, {retry_class: 'toString'}, {retry_class: null}, {retry: '1'}, {retry: 0}, {limit: undefined}]) {
    const detail = JSON.stringify({attempt_id: 'attempt-1', retry_class: 'checks_failed', retry: 1, limit: 3, block_seq: 123, ...over});
    assert.equal(retry(over), detail);
  }
  assert.equal(eventSummary({kind: 'auto_retry.unblocked', detail: '{"retry":'}), '{"retry":');
  assert.equal(eventSummary({kind: 'auto_retry.unblocked', detail: null}), '');
  for (const detail of [null, undefined, '', 'null', '{', '[]']) assert.equal(eventLabel({kind: 'auto_retry.unblocked', detail}), undefined);
  assert.equal(eventLabel({kind: 'card.blocked', detail: '{"kind":"needs_input","reason":"x"}'}), undefined);
});

test('eventSummary: the local branch after a merge, with a redacted and bounded reason', () => {
  const base = (kind, over) => eventSummary({kind: `publish.${kind}`, detail: JSON.stringify({branch: 'main', ref: 'refs/entropy/merged/main', merge_commit: 'a'.repeat(40), ...over})});
  assert.equal(base('base_updated', {local_branch: 'fast_forwarded'}), 'Local branch moved to the merged commit');
  assert.equal(base('base_updated', {local_branch: 'already_current'}), 'Local branch was already at the merged commit');
  assert.match(base('base_updated', {local_branch: 'other'}), /^\{"branch":"main"/);
  assert.equal(base('base_kept', {reason: 'A card run is using the enrolled checkout.', new_cards_start_from: 'main'}), 'Local branch left as it was: A card run is using the enrolled checkout.');
  assert.equal(base('base_fetch_failed', {reason: 'fatal:\n  token=sk-abcdefghijklmnop refused'}), 'Merged branch could not be fetched: fatal: token=[redacted] refused');
  assert.equal(eventSummary({kind: 'publish.base_fetch_failed', detail: '{"reason":"The project has no enrolled directory."}'}), 'Merged branch could not be fetched: The project has no enrolled directory.');
  const long = base('base_kept', {reason: 'x'.repeat(236) + ' ghp_abcdefghijklmnop'});
  assert.ok(long.length <= 'Local branch left as it was: '.length + 240 && long.endsWith('…'));
  assert.doesNotMatch(long, /ghp_/);
  assert.match(base('base_kept', {}), /^\{"branch":"main"/, 'a missing reason is not invented');
});

test('eventSummary: an automatic review request that was not sent, with a reason only when one is recorded', () => {
  const unsent = extra => eventSummary({kind: 'auto_review.unsent', detail: JSON.stringify({attempt_id: 'attempt-1', reviewer_session: 'ses-1', ...extra})});
  assert.equal(unsent(), 'Automatic review request not sent');
  assert.equal(unsent({reason: 'No connection. token=sk-abcdefghijklmnop'}), 'Automatic review request not sent: No connection. token=[redacted]');
  assert.equal(eventLabel({kind: 'auto_review.unsent', detail: '{}'}), undefined);
});

test('moveRefusalText: a move without an answer is not a refusal', async () => {
  const {outcomeUnknown} = await import('../src/lib/api.js');
  const message = 'The connection to the controller ended without an answer. The controller can still be working on it. Check the current state before you do it again.';
  const text = moveRefusalText('Probe', 'ready', 'todo', Object.assign(new Error(message), {unknown: true}));
  assert.doesNotMatch(text, /refused/);
  assert.match(text, /"Probe" from ready to todo/);
  assert.ok(outcomeUnknown(text), 'the banner recognizes the outcome');
});
