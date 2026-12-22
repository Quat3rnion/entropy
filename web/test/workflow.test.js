import assert from 'node:assert/strict';
import test from 'node:test';
import {readFileSync} from 'node:fs';
const cards = JSON.parse(readFileSync(new URL('../../target/entropy-contracts/controller-card-moves.json', import.meta.url)));
import {STATUSES, STATUS_HELP, filterCards, statusActions, blockHistory, activeBlock, nextBlock, unblockTarget, contractFrom, contractRows,
  parentsOf, childrenOf, openParentsOf, descendantsOf, ancestorsOf, parentChoices, childChoices, completionMetadata, missingChecks, closesDependency} from '../src/lib/format.js';
import {checkState} from '../src/lib/checks.js';
import {sanitize} from '../src/lib/prefs.js';

const ev = (seq, kind, detail) => ({seq, at: `2026-01-01T00:00:${String(seq).padStart(2, '0')}Z`, card_id: 'c', kind, detail});
const blockJson = (kind, reason, count, source) => JSON.stringify({card_id: 'c', kind, reason, count, source_phase: source, created_at: 'x'});

test('every status has help text and the lane order starts with triage and todo and ends with archived', () => {
  for (const s of STATUSES) assert.ok(STATUS_HELP[s], s);
  assert.deepEqual(STATUSES.slice(0, 2), ['triage', 'todo']); assert.equal(STATUSES.at(-1), 'archived');
  for (const s of Object.keys(cards).filter(k => k !== 'blocked_todo')) assert.ok(STATUSES.includes(s), s);
  assert.equal(STATUSES.length, new Set(STATUSES).size);
});

test('archived cards are hidden by default and reachable by toggle or explicit status', () => {
  const cards = [{id: 'a', title: 'A', status: 'ready', priority: 0}, {id: 'b', title: 'B', status: 'archived', priority: 0}];
  const f = {status: [], owner: 'all', priority: 'all', search: ''};
  assert.deepEqual(filterCards(cards, f).map(c => c.id), ['a']);
  assert.deepEqual(filterCards(cards, {...f, showArchived: true}).map(c => c.id), ['a', 'b']);
  assert.deepEqual(filterCards(cards, {...f, status: ['archived']}).map(c => c.id), ['b']);
  assert.equal(sanitize({filters: {showArchived: true}}).filters.showArchived, true); assert.equal(sanitize({filters: {showArchived: 'yes'}}).filters.showArchived, false);
});

test('actions per status follow the controller transitions', () => {
  for (const card of Object.values(cards)) assert.deepEqual(statusActions(card), card.allowed_actions);
  assert.deepEqual(statusActions(cards.triage), ['specify', 'cancel', 'archive']);
  assert.deepEqual(statusActions(cards.todo), ['block', 'cancel', 'promote', 'archive']);
  assert.deepEqual(statusActions(cards.blocked_todo), ['cancel', 'unblock', 'promote', 'archive']);
  assert.ok(statusActions(cards.review).includes('changes') && statusActions(cards.review).includes('reopen') && statusActions(cards.review).includes('complete'));
  assert.ok(statusActions(cards.running).includes('complete') && !statusActions(cards.running).includes('archive'));
  assert.deepEqual(statusActions(cards.blocked), ['unblock', 'archive']);
  assert.deepEqual(statusActions(cards.done), ['archive']); assert.deepEqual(statusActions(cards.archived), []);
  assert.deepEqual(statusActions(cards.draft), ['cancel', 'ready', 'archive']);
  assert.deepEqual(statusActions({status: 'nope'}), []);
});

test('block details are read from the block events and ignore link waits', () => {
  const events = [ev(1, 'card.created', 'x'), ev(2, 'dependency_wait', 'card-parent'), ev(3, 'card.blocked', blockJson('needs_input', 'need key', 1, 'ready'))];
  const h = blockHistory(events); assert.equal(h.length, 1); assert.deepEqual([h[0].kind, h[0].reason, h[0].count, h[0].sourcePhase], ['needs_input', 'need key', 1, 'ready']);
  const a = activeBlock(events, 'blocked'); assert.equal(a.kind, 'needs_input'); assert.equal(a.count, 1); assert.equal(a.sourcePhase, 'ready');
  assert.equal(activeBlock(events, 'ready'), null);
  assert.equal(activeBlock([...events, ev(4, 'card.unblocked', 'ready')], 'blocked'), null);
  const dep = [ev(1, 'dependency_wait', blockJson('dependency', 'parent open', 1, 'ready'))]; assert.equal(activeBlock(dep, 'todo').kind, 'dependency');
  assert.equal(activeBlock([ev(1, 'dependency_wait', 'card-parent')], 'todo'), null);
  assert.equal(activeBlock([ev(1, 'card.blocked', 'not json')], 'blocked'), null);
});

test('recurrence counts per kind and reason, survives unblock, resets on completion, limit 2 goes to triage', () => {
  const events = [ev(1, 'card.blocked', blockJson('needs_input', 'r', 1, 'ready')), ev(2, 'card.unblocked', 'ready')];
  assert.deepEqual(nextBlock('needs_input', 'r', blockHistory(events)), {count: 2, toTriage: true});
  assert.deepEqual(nextBlock('needs_input', 'other', blockHistory(events)), {count: 1, toTriage: false});
  assert.deepEqual(nextBlock('capability', 'r', blockHistory(events)), {count: 1, toTriage: false});
  assert.deepEqual(nextBlock('needs_input', 'r', blockHistory([...events, ev(3, 'card.done', 'done')])), {count: 1, toTriage: false});
  const t = blockHistory([ev(1, 'block.recurrence_triage', blockJson('needs_input', 'r', 2, 'ready'))]); assert.equal(t[0].toTriage, true);
  assert.equal(activeBlock([ev(1, 'block.recurrence_triage', blockJson('needs_input', 'r', 2, 'ready'))], 'triage'), null);
});

test('unblock restores review, todo while a parent is open, otherwise ready', () => {
  assert.equal(unblockTarget('review', 3), 'review'); assert.equal(unblockTarget('running', 1), 'todo'); assert.equal(unblockTarget('running', 0), 'ready'); assert.equal(unblockTarget(null, 0), 'ready');
});

test('contract comes from the latest event and a missing check is not_run', () => {
  const events = [ev(1, 'completion.contract_set', '["unit"]'), ev(2, 'completion.contract_set', '["unit","lint"]'), ev(3, 'completion.contract_set', 'garbage')];
  assert.deepEqual(contractFrom(events).checks, ['unit', 'lint']); assert.equal(contractFrom([ev(1, 'card.created', 'x')]), null); assert.deepEqual(contractFrom([ev(1, 'completion.contract_set', '[]')]).checks, []);
  const rows = contractRows(['unit', 'lint', 'fmt'], [{name: 'unit', passed: true}, {name: 'lint', passed: false}, {name: 'extra', passed: true}, {name: 'odd', passed: null}], checkState);
  assert.deepEqual(rows.required.map(r => [r.name, r.state]), [['unit', 'passed'], ['lint', 'failed'], ['fmt', 'not_run']]);
  assert.deepEqual(rows.extra.map(r => [r.name, r.state]), [['extra', 'passed'], ['odd', 'not_run']]);
  assert.deepEqual(contractRows(['a'], null, checkState).required[0].state, 'not_run');
});

test('edges: parents, children, open parents, cycles and running cards are handled from the loaded list', () => {
  const cards = [{id: 'a', status: 'done', dependencies: [], title: 'A'}, {id: 'b', status: 'ready', dependencies: ['a'], title: 'B'}, {id: 'c', status: 'todo', dependencies: ['b'], title: 'C'},
    {id: 'd', status: 'running', dependencies: [], title: 'D'}, {id: 'e', status: 'archived', dependencies: ['x'], title: 'E'}];
  assert.deepEqual(parentsOf(cards[2], cards).map(p => p.id), ['b']); assert.deepEqual(childrenOf(cards[0], cards).map(c => c.id), ['b']);
  assert.deepEqual(openParentsOf(cards[2], cards).map(p => p.id), ['b']); assert.deepEqual(openParentsOf(cards[1], cards), []);
  assert.equal(parentsOf(cards[4], cards)[0].missing, true); assert.equal(openParentsOf(cards[4], cards).length, 1);
  assert.deepEqual([...descendantsOf('a', cards)].sort(), ['b', 'c']); assert.deepEqual([...ancestorsOf('c', cards)].sort(), ['a', 'b']);
  assert.deepEqual(parentChoices(cards[0], cards).map(c => c.id).sort(), ['d', 'e']); // not b or c: they descend from a
  assert.deepEqual(parentChoices(cards[3], cards), []); // a running child takes no new edge
  assert.deepEqual(childChoices(cards[1], cards).map(c => c.id).sort(), ['e']); // not a (ancestor), c (child), d (running)
  assert.ok(closesDependency('done') && closesDependency('archived') && !closesDependency('canceled') && !closesDependency('review'));
});

test('completion metadata always carries checks_passed and drops empty fields', () => {
  assert.deepEqual(completionMetadata(), {checks_passed: []});
  assert.deepEqual(completionMetadata({changedFiles: 'a.rs\n\n b.rs ', verification: ' ok ', residualRisk: '', checksPassed: ['unit']}), {changed_files: ['a.rs', 'b.rs'], verification: 'ok', checks_passed: ['unit']});
  assert.deepEqual(missingChecks(['unit', 'lint'], ['unit']), ['lint']); assert.deepEqual(missingChecks(null, null), []);
});
