// The save of a record that other forms also write (lib/editConflict.js), and the words for a save that got no answer.
import test from 'node:test';
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';
import * as conflicts from '../src/lib/editConflict.js';
import {pushClient} from '../src/lib/push.js';

const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    return next(url, context);
  }
});
globalThis.$state = value => value;
globalThis.location = new URL('https://fixture.invalid/'); globalThis.history = {replaceState() {}};
const {ui, submit, createAndLocate} = await import('../src/lib/store.svelte.js');
hooks.deregister();

// A stored record with a version. write() refuses an old version, as the controller does.
function record(row) {
  const st = {row, writes: 0, reads: 0, lost: ''};
  st.save = (form, original, version, more = {}) => conflicts.saveOver({what: 'thing', form, original, version, ...more,
    read: async () => { st.reads++; if (st.unread) throw new Error('busy'); return st.row && {form: st.row.form, version: st.row.version}; },
    write: async () => {
      st.writes++;
      if (st.lost === 'before') throw Object.assign(new Error('no answer'), {unknown: true});
      if (version !== undefined && version !== st.row.version) throw Object.assign(new Error('stale'), {status: st.status ?? 409});
      st.row = {form, version: st.row.version + 1};
      if (st.lost) throw Object.assign(new Error('no answer'), {unknown: true});
      return 'written';
    }});
  return st;
}

for (const status of [400, 409]) test(`a refused old version (${status}) takes the newer record, keeps the typed fields and writes on the next press`, async () => {
  const st = record({form: {a: 'new', b: 2, c: 3}, version: 5}); st.status = status;
  const error = await st.save({a: 'mine', b: 1, c: 3}, {a: 'old', b: 1, c: 3}, 4).catch(e => e);
  assert.equal(st.writes, 1); assert.equal(error.conflict, true); assert.deepEqual(error.newer.form, {a: 'mine', b: 2, c: 3});
  assert.deepEqual(error.newer.changes.map(c => [c.field, c.value, c.kept]), [['a', 'new', true], ['b', 2, false]]);
  assert.deepEqual(await st.save(error.newer.form, error.newer.original, error.newer.version), {result: 'written'}); assert.deepEqual(st.row.form, {a: 'mine', b: 2, c: 3});
});
test('a refusal for another reason keeps its own error', async () => {
  const st = record({form: {a: 1}, version: 4});
  const refused = Object.assign(new Error('invalid'), {status: 400});
  await assert.rejects(conflicts.saveOver({what: 'thing', form: {a: 2}, original: {a: 1}, version: 4, read: async () => st.row, write: async () => { throw refused; }}), refused);
});
test('a record without a version is read before the write', async () => {
  const st = record({form: {a: 1, b: 1}, version: 1});
  assert.deepEqual(await st.save({a: 2, b: 1}, {a: 1, b: 1}), {result: 'written'});
  st.row = {form: {a: 2, b: 9}, version: 2}; const error = await st.save({a: 3, b: 1}, {a: 2, b: 1}).catch(e => e);
  assert.equal(st.writes, 1, 'the old copy was written'); assert.deepEqual(error.newer.form, {a: 3, b: 9});
  st.unread = true; await assert.rejects(st.save({a: 3, b: 1}, {a: 2, b: 1}), /could not be read, so nothing was sent/); assert.equal(st.writes, 1);
  st.unread = false; st.row = null; const gone = await st.save({a: 3, b: 1}, {a: 2, b: 1}).catch(e => e); assert.ok(gone.gone); assert.equal(st.writes, 1);
});
test('a save without an answer is complete when the record has its values, and unknown when nothing changed', async () => {
  for (const version of [1, undefined]) {
    const st = record({form: {a: 1}, version: 1}); st.lost = 'before'; const error = await st.save({a: 2}, {a: 1}, version).catch(e => e); assert.equal(error.unknown, true); assert.ok(!error.conflict);
    st.lost = 'after'; assert.ok((await st.save({a: 2}, {a: 1}, version)).stored); assert.equal(st.writes, 2);
  }
});
test('submit shows no second message for a conflict that the form explains', async () => {
  ui.failure = ''; assert.equal(await submit(async () => { throw conflicts.conflictError('It changed.'); }), false); assert.equal(ui.failure, '');
  await submit(async () => { throw new Error('refused'); }); assert.equal(ui.failure, 'refused');
});
test('an import without an answer after the project was created does not say that it failed', async () => {
  globalThis.fetch = async (url, o = {}) => {
    if (String(url).endsWith('/location')) throw new TypeError('network error');
    return Response.json(o.method === 'POST' ? {id: 'prj-1', name: 'One'} : [{id: 'prj-1', name: 'One', directory: null}]);
  };
  await createAndLocate('One', '/srv/one'); assert.doesNotMatch(ui.failure, /failed/); assert.match(ui.failure, /was created, but the result of the directory import is not known/);
});
test('a push setting without an answer is marked as unknown, a refusal is not', async () => {
  const pin = 'https://relay.invalid', row = {base: 'https://c.invalid/api', sender: '1', relay_origin: pin, controller_id: 'c', registration_id: 'reg', active: true, expires_at: 4102444800};
  for (const [answer, unknown] of [[() => { throw new TypeError('network error'); }, true], [() => new Response(null, {status: 504}), true], [() => new Response(null, {status: 403}), undefined]]) {
    const client = pushClient({base: row.base, pin, sender: '1', read: async () => row, readPending: async () => [], request: async () => answer()});
    assert.equal((await client.mute(['a']).catch(e => e)).unknown, unknown);
  }
});
