import test from 'node:test';
import assert from 'node:assert/strict';
import {track, rebase, isDirty, conflictOf, accept} from '../src/lib/settingsDraft.js';

test('choosing the latest saved value by hand resets the base, also without a new read', () => {
  let f = {...track('required', 'a'), value: 'off'};
  f = rebase(f, 'best_effort', 'a'); // a conflict: someone else saved best_effort
  f = accept({...f, value: 'best_effort'}, 'best_effort', 'a'); // the operator picks it; no poll follows
  assert.deepEqual(f, {base: 'best_effort', value: 'best_effort', project: 'a'});
  f = {...f, value: 'off'}; // a later edit is a plain edit, not a conflict with the old base
  assert.equal(isDirty(f, 'best_effort'), true);
  assert.equal(conflictOf(f, 'best_effort'), undefined);
});

test('choosing another value by hand keeps the base and the conflict', () => {
  let f = rebase({...track('required', 'a'), value: 'off'}, 'best_effort', 'a');
  f = accept({...f, value: 'required'}, 'best_effort', 'a');
  assert.deepEqual(f, {base: 'required', value: 'required', project: 'a'});
  assert.deepEqual(conflictOf(f, 'best_effort'), {saved: 'best_effort'});
  assert.deepEqual(accept({...f, value: 'off'}, 'off', 'b'), track('off', 'b'), 'another project never keeps the field');
});

test('an untouched field follows every saved value', () => {
  let f = track('required', 'a');
  f = rebase(f, 'best_effort', 'a');
  assert.deepEqual(f, {base: 'best_effort', value: 'best_effort', project: 'a'});
  assert.equal(isDirty(f, 'best_effort'), false);
});

test('an unchanged poll keeps an edit and does not mark a conflict', () => {
  let f = {...track(false, 'a'), value: true};
  f = rebase(f, false, 'a');
  assert.equal(f.value, true);
  assert.equal(isDirty(f, false), true);
  assert.equal(conflictOf(f, false), undefined);
});

test('a different saved value keeps the edit and reports the conflict', () => {
  let f = {...track('required', 'a'), value: 'off'};
  f = rebase(f, 'best_effort', 'a');
  assert.equal(f.value, 'off');
  assert.equal(isDirty(f, 'best_effort'), true);
  assert.deepEqual(conflictOf(f, 'best_effort'), {saved: 'best_effort'});
  // A later read that restores the original value clears the conflict, the edit stays.
  assert.equal(conflictOf(rebase(f, 'required', 'a'), 'required'), undefined);
});

test('a saved value equal to the edit makes the field clean', () => {
  let f = {...track(false, 'a'), value: true};
  f = rebase(f, true, 'a');
  assert.deepEqual(f, {base: true, value: true, project: 'a'});
  assert.equal(isDirty(f, true), false);
});

test('another project never inherits an edit', () => {
  const f = {...track('required', 'a'), value: 'off'};
  assert.deepEqual(rebase(f, 'best_effort', 'b'), {base: 'best_effort', value: 'best_effort', project: 'b'});
  assert.deepEqual(rebase(f, 'required', 'b'), {base: 'required', value: 'required', project: 'b'});
});

test('a value written before any saved value arrived is not an edit', () => {
  // bind:checked writes false into an undefined value when the checkbox mounts.
  const f = {...track(undefined, 'b'), value: false};
  assert.deepEqual(rebase(f, true, 'b'), {base: true, value: true, project: 'b'});
});

test('null is a value, not a missing setting', () => {
  let f = {...track(null, 'a'), value: 'audit'};
  f = rebase(f, null, 'a');
  assert.equal(f.value, 'audit');
  assert.equal(conflictOf(rebase(f, 'other', 'a'), 'other')?.saved, 'other');
});
