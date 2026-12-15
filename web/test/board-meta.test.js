// 3.01: the Board and Queue read owner and attempt counts for every card from one project-scoped summary,
// GET /api/board/meta?project=P, instead of two reads per card for the first 60 cards. Owner means the assigned
// owner of a delegated card. A failed read is an explicit unavailable state, an owner filter never hides cards
// silently, and a late answer for another project or account never lands in the current scope.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {registerHooks} from 'node:module';
import {compile, compileModule} from 'svelte/compiler';
import {filterCards, ownerUnknown} from '../src/lib/format.js';
import {metaCards, metaCell, ownerOptions} from '../src/lib/boardMeta.js';

const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    if (url.startsWith('file:') && (url.endsWith('.svelte') || url.endsWith('.svelte.js'))) {
      const filename = fileURLToPath(url), text = readFileSync(filename, 'utf8');
      const out = url.endsWith('.svelte') ? compile(text, {generate: 'server', filename}) : compileModule(text, {generate: 'server', filename});
      return {format: 'module', shortCircuit: true, source: out.js.code};
    }
    return next(url, context);
  }
});
globalThis.location = new URL('https://fixture.invalid/');
globalThis.history = {replaceState() {}};
const {render} = await import('svelte/server');
const store = await import('../src/lib/store.svelte.js');
const FilterBar = (await import('../src/components/FilterBar.svelte')).default;
const BoardMetaNote = (await import('../src/components/BoardMetaNote.svelte')).default;
hooks.deregister();
const {ui, openProject, refreshBoard, closeProject} = store;

const id = n => `card-${String(n).padStart(3, '0')}`;
const hundred = Array.from({length: 100}, (_, i) => ({id: id(i + 1), title: `Card ${i + 1}`, body: '', status: 'todo', priority: 0,
  dependencies: [], created_at: '2026-12-01T00:00:00Z'}));
const summary = project => ({project, total: 100, cards: Object.fromEntries(hundred.map((c, i) => [c.id, {owner: i === 80 ? 'X' : '', attempts: i === 80 ? 2 : 0}]))});
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(r => setImmediate(r)); };

// A fake controller: every path answers from a table, and each request is recorded.
function controller(routes) {
  const seen = [];
  globalThis.fetch = async path => {
    seen.push(path);
    for (const [prefix, answer] of routes) if (path.startsWith(prefix)) return typeof answer === 'function' ? answer(path) : Response.json(answer);
    return Response.json(path.includes('/settings') ? {} : []);
  };
  return seen;
}
const base = {status: [], owner: 'all', priority: 'all', search: '', showArchived: false};

test('hidden tabs suspend polling and clock updates, and resume only once', async t => {
  const doc = new EventTarget();
  const visibility = hidden => { doc.hidden = hidden; doc.dispatchEvent(new Event('visibilitychange')); };
  globalThis.document = doc;
  t.after(() => { store.stopPolling(); delete globalThis.document; });
  t.mock.timers.enable({apis: ['Date', 'setTimeout', 'setInterval'], now: 10000});
  const seen = controller([]);
  const health = () => seen.filter(path => path === '/api/health').length;
  visibility(true);
  store.startPolling();
  const old = ui.now;
  t.mock.timers.tick(12000);
  assert.equal(ui.now, old);
  assert.equal(health(), 0);
  visibility(false);
  await settle();
  assert.equal(ui.now, Date.now());
  assert.equal(health(), 1);
  t.mock.timers.tick(5000);
  visibility(true); // hide while refresh promises are still outstanding
  await settle();
  const paused = ui.now;
  t.mock.timers.tick(10000);
  assert.equal(ui.now, paused);
  assert.equal(health(), 2);
  visibility(false);
  await settle();
  t.mock.timers.tick(5000);
  await settle();
  assert.equal(health(), 4);
  store.stopPolling();
  visibility(true);
  visibility(false);
  t.mock.timers.tick(5000);
  assert.equal(health(), 4);
});

test('100 cards, only card 81 owned by X: one summary read, X is offered and the filter returns card 81', async () => {
  const seen = controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?project=P1', summary('P1')]]);
  openProject('P1');
  await refreshBoard(); await settle();
  assert.equal(seen.filter(p => p.startsWith('/api/board/meta?')).length > 0, true, 'the summary endpoint was read');
  assert.deepEqual(seen.filter(p => /\/cards\/[^/]+\/(workspace|attempts)$/.test(p)), [], 'no per-card metadata reads');
  assert.equal(ui.metaState.state, 'ready');
  assert.equal(Object.keys(ui.meta).length, 100);
  assert.deepEqual(filterCards(hundred, {...base, owner: 'X'}, ui.meta).map(c => c.id), [id(81)]);
  assert.deepEqual(ownerOptions(ui.meta, 'all', ui.metaState).map(o => o.value), ['X', 'unclaimed']);
  ui.board = {cards: hundred, decisions: []};
  const html = render(FilterBar, {props: {}}).body;
  assert.match(html, /<option[^>]*value="X"/, 'the owner select offers X although X owns only card 81');
  assert.equal(metaCell(ui.metaState, ui.meta, id(81), 'owner'), 'X');
  assert.equal(metaCell(ui.metaState, ui.meta, id(81), 'attempts'), '2');
  assert.equal(metaCell(ui.metaState, ui.meta, id(1), 'owner'), 'unassigned');
});

test('the number of metadata reads does not grow with the number of cards', async () => {
  const seen = controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?', summary('P2')]]);
  openProject('P2');
  await refreshBoard(); await settle();
  await refreshBoard(); await settle();
  const metaReads = seen.filter(p => p.startsWith('/api/board/meta?'));
  assert.ok(metaReads.length <= 3, `${metaReads.length} summary reads for 2 board refreshes`);
  assert.ok(metaReads.every(p => p === '/api/board/meta?project=P2'));
});

test('a failed summary read is explicit: unavailable cells, a visible note and no silently empty owner filter', async () => {
  controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?', () => Response.json({error: 'Board metadata is unavailable.'}, {status: 500})]]);
  openProject('P3');
  await refreshBoard(); await settle();
  assert.equal(ui.metaState.state, 'unavailable');
  assert.match(ui.metaState.error, /unavailable/i);
  assert.equal(metaCell(ui.metaState, ui.meta, id(5), 'owner'), 'unavailable');
  assert.equal(metaCell(ui.metaState, ui.meta, id(5), 'attempts'), 'unavailable');
  const f = {...base, owner: 'X'};
  assert.deepEqual(filterCards(hundred, f, ui.meta), []);
  assert.equal(ownerUnknown(hundred, f, ui.meta), 100, 'the hidden cards are counted for the view');
  ui.filters = f;
  const note = render(BoardMetaNote, {props: {cards: hundred}}).body;
  assert.match(note, /Owner and attempt counts are unavailable/);
  assert.match(note, /100 cards/);
  assert.match(note, /Retry/);
  ui.filters = {...base};
  // A retry keeps the unavailable state until it answers (no flash to "loading"), then recovers.
  let answer;
  controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?', () => new Promise(r => answer = r)]]);
  const retry = refreshBoard(); await settle();
  assert.equal(ui.metaState.state, 'unavailable');
  answer(Response.json(summary('P3'))); await retry; await settle();
  assert.equal(ui.metaState.state, 'ready');
  assert.deepEqual(filterCards(hundred, f, ui.meta).map(c => c.id), [id(81)]);
});

test('a late summary for an earlier project or a superseded read never replaces the current scope', async () => {
  const pending = [];
  controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?', path => new Promise(r => pending.push({path, r}))]]);
  openProject('A'); await settle();
  openProject('B'); await settle();
  const a = pending.find(p => p.path.endsWith('=A')), b = pending.find(p => p.path.endsWith('=B'));
  b.r(Response.json(summary('B'))); await settle();
  assert.equal(ui.metaState.project, 'B'); assert.equal(ui.metaState.state, 'ready');
  const late = {...summary('A'), cards: {[id(1)]: {owner: 'from-A', attempts: 9}}};
  a.r(Response.json(late)); await settle();
  assert.equal(ui.meta[id(1)].owner, '', 'project A data did not land in project B');
  closeProject();
  assert.deepEqual(ui.meta, {});
  assert.equal(ui.metaState.state, 'idle');
});

test('a summary that names another project is rejected as unavailable', async () => {
  controller([['/api/board?', {cards: hundred, decisions: []}], ['/api/board/meta?', summary('somewhere-else')]]);
  openProject('P4');
  await refreshBoard(); await settle();
  assert.equal(ui.metaState.state, 'unavailable');
  assert.deepEqual(ui.meta, {});
});

test('metaCards keeps the owner and attempt contract and marks malformed rows unknown', () => {
  assert.equal(metaCards({project: 'P', cards: {}}, 'Q'), null);
  assert.equal(metaCards({project: 'P', cards: []}, 'P'), null);
  const m = metaCards({project: 'P', total: 3, cards: {a: {owner: 'X', attempts: 1}, b: {owner: null, attempts: 0}, c: {owner: 7, attempts: -1}}}, 'P');
  assert.deepEqual(m, {a: {owner: 'X', attempts: 1}, b: {owner: '', attempts: 0}, c: {owner: undefined, attempts: undefined}});
  assert.equal(metaCell({state: 'ready'}, m, 'c', 'owner'), 'unknown');
  assert.equal(metaCell({state: 'ready'}, m, 'new', 'owner'), 'not read yet');
  assert.equal(metaCell({state: 'loading'}, {}, 'a', 'owner'), 'loading');
});

test('a saved owner filter that matches nothing in this project stays visible and clearable', () => {
  const opts = ownerOptions({a: {owner: 'X'}}, 'Y', {state: 'ready'});
  assert.deepEqual(opts.map(o => o.value), ['X', 'Y']);
  assert.match(opts.at(-1).label, /no cards/);
  assert.match(ownerOptions({}, 'Y', {state: 'unavailable'}).at(-1).label, /not read/);
  assert.equal(ownerUnknown([{id: 'a', title: '', status: 'todo', priority: 0}], {...base, owner: 'all'}, {}), 0);
});
