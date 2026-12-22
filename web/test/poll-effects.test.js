// The board poll replaces the card, review and source objects every 5 s. In Svelte an effect that reads `card.id` depends on the object, so it
// runs again at each poll. An effect that also resets a form or closes a dialog then loses the operator's input. Effects must read a $derived
// value instead: `const cardId = $derived(card.id)`.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync, readdirSync} from 'node:fs';
import {parse} from 'svelte/compiler';
import {candidateChange, provisionChoice, sameCandidate} from '../src/lib/cardDetail.js';

const POLLED = new Set(['card', 'review', 'source', 'detail', 'd']);
// Effects that run at each poll on purpose. Each one compares a value before it changes local state, or changes none.
const ALLOWED = {
  'CardForgeActivity.svelte': 'reads the feed again at each poll; it has no form',
  'CardInteractions.svelte': 'compares a key before it resets',
  'EnvironmentSelection.svelte': 'copies the card id only when it changed',
  'Inspector.svelte': 'writes the same card id again',
  'WorkflowTab.svelte': 'compares contractFor, and runs only for a move target'
};

function reads(source) {
  const found = [];
  const isEffect = n => n.type === 'CallExpression' && (n.callee.name === '$effect' || (n.callee.object?.name === '$effect' && n.callee.property?.name === 'pre'));
  // Nested functions (promises, untrack, timers) are not dependencies.
  function body(n) {
    if (!n || typeof n !== 'object') return;
    if (Array.isArray(n)) { n.forEach(body); return; }
    if (/Function/.test(n.type ?? '')) return;
    if (n.type === 'MemberExpression' && n.object.type === 'Identifier' && POLLED.has(n.object.name)) found.push(source.slice(n.start, n.end));
    for (const [k, v] of Object.entries(n)) if (k !== 'loc') body(v);
  }
  function walk(n) {
    if (!n || typeof n !== 'object') return;
    if (Array.isArray(n)) { n.forEach(walk); return; }
    if (isEffect(n)) body(n.arguments[0]?.body);
    for (const [k, v] of Object.entries(n)) if (k !== 'loc') walk(v);
  }
  walk(parse(source, {modern: true}).instance?.content);
  return found;
}

test('no effect depends on a polled object', () => {
  const dir = new URL('../src/components/', import.meta.url), bad = {};
  for (const file of readdirSync(dir).filter(f => f.endsWith('.svelte'))) {
    const found = reads(readFileSync(new URL(file, dir), 'utf8'));
    if (found.length && !ALLOWED[file]) bad[file] = found;
  }
  assert.deepEqual(bad, {});
});

test('the inspector gives its children values, not reads of the card object', () => {
  const text = readFileSync(new URL('../src/components/Inspector.svelte', import.meta.url), 'utf8');
  assert.deepEqual(text.match(/<[A-Z]\w+[^>]*\b(?:id|card|cardId|project)=\{card\.\w+\}/g) ?? [], []);
});

test('a candidate is an attempt and its revision; an unknown revision is not another candidate', () => {
  const a = {attempt: 'a1', revision: 'r1'};
  assert.equal(sameCandidate(null, a), true);
  assert.equal(sameCandidate(a, {...a}), true);
  assert.equal(sameCandidate({attempt: 'a1', revision: ''}, a), true);
  assert.equal(sameCandidate(a, {attempt: 'a1', revision: 'r2'}), false);
  assert.equal(sameCandidate(a, {attempt: 'a2', revision: 'r1'}), false);
});

test('the note over kept review text names the two candidates', () => {
  const attempts = [{id: 'a1', number: 1}, {id: 'a2', number: 2}];
  assert.deepEqual(candidateChange({attempt: 'a1', revision: 'x'}, {attempt: 'a2', revision: 'y'}, attempts), {title: 'A new attempt is ready for review.', from: 'attempt 1', to: 'attempt 2'});
  assert.deepEqual(candidateChange({attempt: 'gone', revision: ''}, {attempt: 'new', revision: ''}, []), {title: 'A new attempt is ready for review.', from: 'an earlier attempt', to: 'the new attempt'});
  assert.deepEqual(candidateChange({attempt: 'a1', revision: 'a'.repeat(40)}, {attempt: 'a1', revision: 'b'.repeat(40)}, attempts), {title: 'The candidate changed.', from: 'revision aaaaaaaa', to: 'revision bbbbbbbb'});
});

test('Provision names the existing branch, and speaks of the base branch only when it creates one', () => {
  const b = 'entropy/card-1', yes = provisionChoice(true, b), no = provisionChoice(false, b), unknown = provisionChoice(null, b);
  assert.equal(yes.label, 'Provision from the existing branch');
  assert.match(yes.text, /checks out the existing branch entropy\/card-1/); assert.doesNotMatch(yes.text, /creates|created/);
  assert.equal(no.label, 'Provision worktree'); assert.match(no.text, /creates the branch from the base branch/);
  assert.equal(unknown.label, 'Provision worktree'); assert.match(unknown.text, /If the branch does not exist/);
});
