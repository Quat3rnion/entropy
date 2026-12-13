// 3.04: the card inspector reads evidence by need. An idle Overview does not download the patch, a changed attempt
// never shows the evidence of the old one, a failed read keeps the last good value only for the same attempt, and a
// late answer for another card or account is dropped.
import test from 'node:test';
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';
import {mergeDetail, needsOf, stale, missing, FRESH_MS} from '../src/lib/cardDetail.js';

const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    return next(url, context);
  }
});
globalThis.$state = value => value;
globalThis.location = new URL('https://fixture.invalid/');
globalThis.history = {replaceState() {}, pushState() {}};
const store = await import('../src/lib/store.svelte.js');
hooks.deregister();
const {ui, selectCard, refreshDetail, refreshDetailFor, loadAuth} = store;

const settle = async () => { for (let i = 0; i < 8; i++) await new Promise(r => setImmediate(r)); };
const CARD = 'card-1';

// A fake controller for one card. `state` is what it answers now; every request path is recorded.
function controller(state) {
  const log = [], held = [];
  globalThis.fetch = async url => {
    const path = String(url).replace(/^\/api/, '');
    log.push(path);
    if (state.hold?.(path)) return new Promise(resolve => held.push({path, resolve}));
    if (state.fail?.(path)) return Response.json({error: 'store busy'}, {status: 503});
    if (path === `/cards/${CARD}`) return Response.json({id: CARD, title: 'Card', status: state.status, project_id: 'P', dependencies: []});
    if (path.endsWith('/attempts')) return Response.json(state.attempts);
    if (path.endsWith('/patch')) return Response.json([{path: 'a.rs', after: state.patchText}]);
    if (path.startsWith('/checks/')) return Response.json(state.checks);
    if (path.endsWith('/events')) return Response.json(state.events);
    if (path.endsWith('/children')) return Response.json([]);
    if (path === '/auth/state') return Response.json(state.auth ?? {required: false, principal: null});
    return Response.json({});
  };
  return {log, held, reads: suffix => log.filter(p => p.endsWith(suffix)).length};
}
const fresh = () => ({status: 'review', attempts: [{id: 'att-1', finished_at: '2026-12-01T00:00:00Z'}], patchText: 'one',
  checks: [{name: 'unit', passed: true, revision: 'r1'}], events: [{seq: 1, kind: 'card.created', card_id: CARD}]});
function open(tab) { selectCard(''); ui.tab = 'overview'; selectCard(CARD, tab); }

test('an idle Overview reads the card, attempts, events and checks, but never the patch', async () => {
  const fake = controller(fresh());
  open('overview'); await settle();
  for (let i = 0; i < 3; i++) { await refreshDetail(); await settle(); } // three polls
  assert.equal(fake.reads('/patch'), 0, 'no patch download while Overview is open');
  assert.equal(fake.reads('/workspace'), 0); assert.equal(fake.reads('/budget'), 0);
  assert.equal(fake.reads(`/cards/${CARD}`), 4); assert.equal(fake.reads('/attempts'), 4);
  assert.ok(ui.detail.events?.length && ui.detail.checks?.length);
  assert.equal(ui.detail.patch, undefined, 'the patch is not loaded, not unavailable');
  assert.equal(missing(ui.detail, 'overview'), false);
});

test('opening the Patch tab reads the patch once; a fresh copy is not read again on return', async () => {
  const fake = controller(fresh());
  open('overview'); await settle();
  assert.equal(missing(ui.detail, 'patch'), true, 'the Patch tab would show Loading, not unavailable');
  ui.tab = 'patch'; await refreshDetailFor('patch'); await settle();
  assert.equal(fake.reads('/patch'), 1);
  assert.equal(ui.detail.patch[0].after, 'one');
  ui.tab = 'overview'; await refreshDetailFor('overview'); ui.tab = 'patch'; await refreshDetailFor('patch'); await settle();
  assert.equal(fake.reads('/patch'), 1, 'a patch read within one poll is not read again');
});

test('a changed attempt drops the old evidence and reads the open tab again under the new attempt', async () => {
  const state = fresh(), fake = controller(state);
  open('patch'); await settle();
  assert.equal(ui.detail.patch[0].after, 'one');
  ui.tab = 'overview'; await settle();
  await refreshDetail(); await settle();
  assert.ok(ui.detail.patch, 'the patch of the same attempt stays cached on Overview');
  // A new attempt starts and records other changes and checks.
  state.status = 'running'; state.attempts = [...state.attempts, {id: 'att-2', finished_at: null}];
  state.patchText = 'two'; state.checks = [];
  await refreshDetail(); await settle();
  assert.equal(ui.detail.patch, undefined, 'the patch of the old attempt is dropped, not shown');
  assert.deepEqual(ui.detail.checks, [], 'the checks are those of the new attempt');
  const before = fake.reads('/patch');
  ui.tab = 'patch'; await refreshDetailFor('patch'); await settle();
  assert.equal(fake.reads('/patch'), before + 1);
  assert.equal(ui.detail.patch[0].after, 'two');
});

test('a failed read keeps the last good evidence for the same attempt, but not after the attempt changed', async () => {
  const state = fresh(); controller(state);
  open('checks'); await settle();
  assert.equal(ui.detail.checks.length, 1);
  state.fail = path => path.startsWith('/checks/');
  await refreshDetail(); await settle();
  assert.equal(ui.detail.checks.length, 1, 'same attempt: the last good checks stay beside the error');
  assert.match(ui.detail.errors.join(' '), /checks: store busy/);
  state.attempts = [...state.attempts, {id: 'att-2', finished_at: '2026-12-02T00:00:00Z'}];
  await refreshDetail(); await settle();
  assert.equal(ui.detail.checks, null, 'changed attempt: the old checks are unavailable, never reused');
  assert.match(ui.detail.errors.join(' '), /checks: store busy/);
});

test('a failed attempts read cannot validate cached checks even at the same status', async () => {
  const state = fresh(); controller(state);
  open('checks'); await settle();
  assert.equal(ui.detail.checks[0].passed, true);
  state.fail = path => path.endsWith('/attempts') || path.startsWith('/checks/');
  await refreshDetail(); await settle();
  assert.equal(ui.detail.checks, null);
  assert.match(ui.detail.errors.join(' '), /attempts: store busy/);
});

test('a failed attempts read after a status change does not keep the old evidence', async () => {
  const state = fresh(); controller(state);
  open('checks'); await settle();
  state.status = 'done'; state.fail = path => path.endsWith('/attempts') || path.startsWith('/checks/');
  await refreshDetail(); await settle();
  assert.equal(ui.detail.checks, null);
  assert.equal(ui.detail.attempts, null);
});

test('a late answer for another card or after an account change is dropped', async () => {
  const state = fresh(); let hold = true;
  state.hold = path => hold && path.endsWith('/events');
  const fake = controller(state);
  open('activity'); await settle();
  const late = fake.held.splice(0);
  assert.equal(late.length, 1);
  hold = false;
  // Another account signs in while the read is pending.
  state.auth = {required: true, principal: {id: 'u2', name: 'other', role: 'viewer'}};
  await loadAuth(); await settle();
  assert.equal(ui.detail, null, 'evidence of the old account is cleared');
  late[0].resolve(Response.json([{seq: 9, kind: 'secret', card_id: CARD}]));
  await settle();
  assert.equal(ui.detail, null, 'the late answer of the old account is not shown');
  await refreshDetail(); await settle();
  assert.deepEqual(ui.detail.events.map(e => e.seq), [1]);
});

test('needs, staleness and merge rules', () => {
  assert.ok(!needsOf('overview').includes('patch'));
  assert.deepEqual(needsOf('patch'), ['patch']);
  assert.equal(stale(null, 'patch', 0), false, 'no read while the first read is in progress');
  const base = mergeDetail(null, {card: {id: 'c', status: 'review'}, attempts: [], errors: [], patch: [1]}, ['patch'], 0, 1000);
  assert.equal(stale(base, 'patch', 1000 + FRESH_MS - 1), false);
  assert.equal(stale(base, 'patch', 1000 + FRESH_MS), true);
  assert.equal(stale(base, 'workspace', 1001), true, 'a tab whose evidence is not loaded reads it');
  const other = mergeDetail(base, {card: {id: 'c', status: 'review'}, attempts: [], errors: []}, [], 1, 2000);
  assert.equal(other.patch, undefined, 'another account generation drops cached evidence');
});
