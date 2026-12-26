// 2.14: closing or changing the project clears that project's errors, inbox and job data, and a read that was still pending for
// the old project cannot write into the next one, even when the same project opens again.
import test from 'node:test';
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';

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
const {ui, openProject, closeProject, refreshBoard, refreshInteractions, submit} = store;

const settle = () => new Promise(resolve => setImmediate(resolve));
const failure = status => Response.json({error: `failed with ${status}`}, {status});
const PROJECT_FIELDS = ['board', 'settings', 'cardList', 'forgeLinks', 'sections', 'stalled', 'cardCtx', 'cardCompactions', 'cardSpending', 'interactions'];
const ERROR_FIELDS = ['cardsError', 'forgeLinksError', 'sectionsError', 'stalledError', 'cardCtxError', 'interactionsError'];

// Every read for project A waits until the test answers it; reads for other projects answer at once with empty data.
function controller() {
  const held = [];
  globalThis.fetch = async path => {
    if (String(path).includes('A')) return new Promise(resolve => held.push({path: String(path), resolve}));
    if (String(path).includes('/board?')) return Response.json({cards: []});
    if (String(path).includes('/board/meta')) return Response.json({project_id: 'B', cards: {}});
    if (String(path).includes('/settings')) return Response.json({});
    if (String(path).includes('/context')) return Response.json({});
    if (String(path).includes('/spending/cards')) return Response.json({});
    return Response.json([]);
  };
  return held;
}

test('closing a project clears its errors, inbox, jobs and banners', async () => {
  const held = controller();
  openProject('A');
  await settle();
  // Fill A's context as a finished set of reads would.
  for (const h of held.splice(0)) h.resolve(h.path.includes('/board?') ? Response.json({cards: [{id: 'c1', title: 'secret A card', status: 'ready'}]}) : failure(503));
  await settle(); await settle();
  ui.interactions = [{id: 'i1', card_id: 'c1'}];
  ui.lastTick = {project: 'A', at: '', reserved: ['c1'], waiting: {}};
  ui.failure = 'A failed'; ui.notice = 'A accepted';
  assert.ok(ui.boardErrors.length, 'the fixture produced board errors for A');
  closeProject();
  assert.equal(ui.project, '');
  for (const key of PROJECT_FIELDS) assert.equal(ui[key], null, `${key} is cleared`);
  for (const key of ERROR_FIELDS) assert.equal(ui[key], '', `${key} is cleared`);
  assert.deepEqual(ui.boardErrors, []);
  assert.equal(ui.stalledAbsent, false); assert.equal(ui.interactionsAbsent, false);
  assert.equal(ui.lastTick, null);
  assert.equal(ui.failure, ''); assert.equal(ui.notice, '');
});

test('a read for A that fails after A closed and B opened leaves no A banner or counts', async () => {
  const held = controller();
  openProject('A');
  refreshInteractions();
  await settle();
  const pending = held.splice(0);
  assert.ok(pending.length >= 2, 'reads for A are pending');
  closeProject();
  openProject('B');
  await settle(); await settle();
  for (const h of pending) h.resolve(h.path.includes('/interactions') ? Response.json([{id: 'old', card_id: 'c1'}]) : failure(503));
  await settle(); await settle();
  assert.equal(ui.project, 'B');
  assert.deepEqual(ui.boardErrors, []);
  for (const key of ERROR_FIELDS) assert.equal(ui[key], '', `${key} has no error from A`);
  assert.deepEqual(ui.interactions, []);
  assert.equal(ui.failure, '');
});

test('a read for A that answers after A closed and opened again is dropped', async () => {
  const held = controller();
  openProject('A');
  await settle();
  const old = held.splice(0);
  closeProject();
  openProject('A');
  await settle();
  const current = held.splice(0);
  for (const h of old) h.resolve(h.path.includes('/board?') ? Response.json({cards: [{id: 'old', title: 'old', status: 'ready'}]}) : failure(503));
  await settle(); await settle();
  assert.equal(ui.board, null, 'the old board read does not fill the new context');
  assert.deepEqual(ui.boardErrors, []);
  for (const key of ERROR_FIELDS) assert.equal(ui[key], '', `${key} has no error from the closed context`);
  for (const h of current) h.resolve(h.path.includes('/board?') ? Response.json({cards: []}) : Response.json(h.path.includes('/settings') || h.path.includes('/context') || h.path.includes('/spending') ? {} : []));
  await settle(); await settle();
  assert.deepEqual(ui.board, {cards: []});
  closeProject();
});

test('closing a project is refused while a draft is kept, and the context stays', async () => {
  const {registerDraft} = await import('../src/lib/unsaved.js');
  controller();
  openProject('B');
  await settle(); await settle();
  ui.failure = 'B failed';
  const release = registerDraft({scope: 'view', label: 'note', dirty: () => true, discard: () => {}});
  globalThis.confirm = () => false;
  assert.equal(closeProject(), false);
  assert.equal(ui.project, 'B');
  assert.equal(ui.failure, 'B failed');
  release();
  closeProject();
  assert.equal(ui.failure, '');
});

test('a scoped action for A that fails after the project changed does not show a banner in B', async () => {
  controller();
  openProject('B');
  await settle();
  const late = Promise.withResolvers();
  ui.project; // B
  openProject('A');
  const action = submit(() => late.promise, 'Done.', 'card', {key: 'card:A1', label: 'Updating card'});
  closeProject();
  openProject('B');
  late.reject(new Error('A card refused'));
  assert.equal(await action, false);
  assert.equal(ui.failure, '');
  assert.equal(ui.receipts[0].ok, false, 'the action log still records the failure');
  closeProject();
});

test('a late unkeyed failure cannot replace the new project banner', async () => {
  controller();
  openProject('A');
  const late = Promise.withResolvers();
  const result = submit(() => late.promise, 'Dispatched.', 'A');
  closeProject();
  openProject('B');
  ui.failure = 'B needs attention';
  late.reject(new Error('A is unavailable'));
  assert.equal(await result, false);
  assert.equal(ui.failure, 'B needs attention');
  closeProject();
});

test('refreshBoard after close does nothing', async () => {
  controller();
  closeProject();
  await refreshBoard();
  assert.equal(ui.board, null);
});
