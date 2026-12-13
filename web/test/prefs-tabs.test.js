// 2.14: two tabs share one stored copy of the preferences. A save merges by key against the copy the tab last saw,
// so a tab that changes one preference does not silently put back another tab's older value of a different one.
import assert from 'node:assert/strict';
import test from 'node:test';
import {load, save, sync, createTab, createRecordTab, syncRecords, DEFAULTS, KEY} from '../src/lib/prefs.js';
import {pageTitle} from '../src/lib/nav.js';

const memory = (seed = {}) => { const m = {...seed}; return {getItem: k => m[k] ?? null, setItem: (k, v) => { m[k] = v; }, m}; };

// One tab: what it shows (local) and its sync state, as store.svelte.js keeps them. All tabs share one increasing clock;
// the tie-breaker keeps the stamps of two tabs apart.
let ticks = 0, ties = 0;
function tab(storage, place = {}) {
  const tie = ++ties, state = createTab(storage, {now: () => ++ticks * 10 + tie});
  const t = {state, local: {...load(storage), ...place}};
  t.save = () => { const r = sync(storage, t.state, t.local); Object.assign(t.local, r.patch); return r; };
  return t;
}

test('two tabs changing different preferences keep both changes', () => {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s), b = tab(s);
  a.local.theme = 'light'; a.save();
  b.local.density = 'comfortable'; b.save();
  const stored = load(s);
  assert.equal(stored.theme, 'light', 'tab B did not put back the old theme');
  assert.equal(stored.density, 'comfortable');
  // Tab B took over the theme from tab A at its save (and at A's storage event in the browser).
  assert.equal(b.local.theme, 'light');
  a.save();
  assert.equal(a.local.density, 'comfortable');
});

test('the same preference changed in two tabs: the later change wins, and nothing else moves', () => {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s), b = tab(s);
  a.local.fireworkVolume = 0.3; a.local.chatDensity = 'compact'; a.save();
  b.local.fireworkVolume = 0.6; b.save();
  const stored = load(s);
  assert.equal(stored.fireworkVolume, 0.6);
  assert.equal(stored.chatDensity, 'compact', 'B did not change chat density, so A\'s change stays');
});

test('pins and archives merge by member, and a removal in one tab stays removed', () => {
  const s = memory();
  save(s, {...DEFAULTS, pinned: ['c1', 'c2']});
  const a = tab(s), b = tab(s);
  a.local.pinned = ['c1', 'c2', 'a3']; a.save();
  b.local.pinned = ['c2', 'b4']; b.save();
  assert.deepEqual(load(s).pinned.sort(), ['a3', 'b4', 'c2']);
});

test('each tab keeps its own project, view and filters', () => {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s, {project: 'A', view: 'board'}), b = tab(s, {project: 'B', view: 'chat'});
  a.local.filters = {...a.local.filters, search: 'alpha'};
  a.save();
  const r = b.save();
  assert.equal(r.patch.project, undefined); assert.equal(r.patch.view, undefined); assert.equal(r.patch.filters, undefined);
  assert.equal(b.local.project, 'B'); assert.equal(b.local.view, 'chat');
  // The last tab to write still decides where a new tab opens.
  assert.equal(load(s).project, 'B');
  // A's next save does not move A either.
  a.local.zen = true; a.save();
  assert.equal(a.local.project, 'A'); assert.equal(a.local.filters.search, 'alpha');
});

test('recent projects of both tabs are kept, the newer list first, at most 12', () => {
  const s = memory();
  save(s, {...DEFAULTS, recents: [{id: 'p0', name: 'zero'}]});
  const a = tab(s), b = tab(s);
  b.local.recents = [{id: 'b', name: 'B'}, {id: 'p0', name: 'zero'}]; b.save();
  a.local.recents = [{id: 'a', name: 'A'}, {id: 'p0', name: 'zero'}]; a.save();
  assert.deepEqual(load(s).recents.map(r => r.id), ['a', 'p0', 'b']);
});

test('a save that changes nothing does not write', () => {
  const s = memory();
  save(s, DEFAULTS);
  let writes = 0; const set = s.setItem; s.setItem = (k, v) => { writes++; set(k, v); };
  const a = tab(s);
  a.save(); a.save();
  assert.equal(writes, 0);
  assert.ok(s.m[KEY]);
});

test('corrupt stored preferences merge as defaults', () => {
  const s = memory({[KEY]: '{not json'});
  const a = tab(s);
  a.local.theme = 'light'; a.save();
  assert.equal(load(s).theme, 'light');
});

// Custom themes in a memory storage, as store.svelte.js reads and writes them.
function themeTab(s) {
  const read = () => JSON.parse(s.getItem('themes') ?? '[]');
  const state = createRecordTab(read(), {now: () => ++ticks * 10 + ++ties % 7});
  const t = {local: read()};
  t.save = () => { const r = syncRecords(s, state, t.local, {stampsKey: 'stamps', read, write: list => { s.setItem('themes', JSON.stringify(list)); return true; }}); t.local = r.value; return r; };
  return t;
}
const th = (id, name) => ({id, name, mode: 'dark', tokens: {}});

test('custom themes merge by id: additions in both tabs stay, a rename stays, a deletion stays deleted', () => {
  const s = memory({themes: JSON.stringify([th('custom-1', 'one'), th('custom-2', 'two')])});
  const a = themeTab(s), b = themeTab(s);
  b.local = [...b.local, th('custom-b', 'b')]; b.save();
  a.local = [th('custom-1', 'one renamed'), th('custom-a', 'a')]; a.save();   // renamed 1, deleted 2, added a
  b.save();                                                                    // B's storage event
  const names = list => list.map(x => `${x.id}:${x.name}`).sort();
  assert.deepEqual(names(JSON.parse(s.getItem('themes'))), ['custom-1:one renamed', 'custom-a:a', 'custom-b:b']);
  assert.deepEqual(names(b.local), names(JSON.parse(s.getItem('themes'))));
});

test('the page title names the view and project, and nothing before sign-in', () => {
  assert.equal(pageTitle({gate: 'loading', view: 'board', project: 'Secret'}), 'Entropy');
  assert.equal(pageTitle({gate: 'signin', view: 'board', project: 'Secret'}), 'Sign in · Entropy');
  assert.equal(pageTitle({gate: 'app', view: 'board', project: 'Payments'}), 'Board · Payments · Entropy');
  assert.equal(pageTitle({gate: 'app', view: 'settings', project: ''}), 'Control Center · Entropy');
  const long = pageTitle({gate: 'app', view: 'chat', project: 'x'.repeat(80)});
  assert.ok(long.length < 70 && long.includes('…'));
  assert.equal(pageTitle({gate: 'app', view: 'board', project: ' two\n lines '}), 'Board · two lines · Entropy');
});

// ---- t_8d7f728e: review findings ----

// Storage whose writes fail while `broken` is true, as a full or blocked localStorage does.
const flaky = (seed = {}) => { const s = memory(seed); s.broken = false; const set = s.setItem; s.setItem = (k, v) => { if (s.broken) throw new Error('QuotaExceededError'); set(k, v); }; return s; };

test('finding 1: a failed write keeps the change, a later sync writes it, and another tab cannot revert it', () => {
  const s = flaky();
  save(s, DEFAULTS);
  const a = tab(s), b = tab(s);
  s.broken = true;
  a.local.theme = 'light';
  assert.equal(a.save().saved, false);
  s.broken = false;
  b.local.density = 'comfortable'; b.save();
  a.save(); // the storage event of B's write
  assert.equal(a.local.theme, 'light', 'the unsaved change is still shown');
  assert.equal(a.local.density, 'comfortable', 'the other tab\'s change is taken over');
  assert.equal(load(s).theme, 'light', 'the retry wrote the change');
  b.save();
  assert.equal(b.local.theme, 'light');
});

test('finding 1: a failed custom theme write keeps the theme for the next write', () => {
  const s = flaky({themes: JSON.stringify([th('custom-1', 'one')])});
  const a = themeTab(s), b = themeTab(s);
  s.broken = true;
  a.local = [...a.local, th('custom-a', 'mine')];
  assert.equal(a.save().saved, false);
  s.broken = false;
  b.local = [...b.local, th('custom-b', 'theirs')]; b.save();
  a.save(); // B's storage event
  assert.deepEqual(JSON.parse(s.getItem('themes')).map(x => x.id).sort(), ['custom-1', 'custom-a', 'custom-b']);
  assert.deepEqual(a.local.map(x => x.id).sort(), ['custom-1', 'custom-a', 'custom-b']);
});

test('finding 2: the stored place is one tab\'s whole place, never a mix of two tabs', () => {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s, {project: 'A', view: 'board'}), b = tab(s, {project: 'B', view: 'chat'});
  a.save(); b.save();
  a.local.filters = {...a.local.filters, search: 'alpha'}; a.save();
  const stored = load(s);
  assert.deepEqual([stored.project, stored.view, stored.filters.search], ['A', 'board', 'alpha']);
  b.local.zen = true; b.save(); // a change outside the place does not move the stored place
  assert.equal(load(s).project, 'A');
  assert.deepEqual([b.local.project, b.local.view], ['B', 'chat']);
});

test('finding 4: the board mode is the tab\'s own and another tab never switches it', () => {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s), b = tab(s);
  b.local.boardMode = 'graph'; b.save();
  const r = a.save();
  assert.equal(r.patch.boardMode, undefined);
  assert.equal(a.local.boardMode, 'kanban');
  assert.equal(load(s).boardMode, 'graph', 'a new tab still opens in the last mode');
});

// Tab B runs its whole sync between tab A's read and A's write, as two browser processes can.
function overlap() {
  const s = memory();
  save(s, DEFAULTS);
  const a = tab(s), b = tab(s), seen = {a: [], b: []};
  const get = s.getItem;
  let once = false;
  s.getItem = k => { const v = get(k); if (!once && k === KEY) { once = true; b.local.density = 'comfortable'; b.save(); } return v; };
  a.local.theme = 'light';
  a.save();
  s.getItem = get;
  const lost = load(s).density !== 'comfortable';
  // Storage events: B sees A's write, then A sees B's.
  b.save(); seen.b.push(b.local.density, b.local.theme);
  a.save(); seen.a.push(a.local.density, a.local.theme);
  return {s, a, b, lost, seen};
}

test('finding 3: overlapping read, merge and write of two tabs keep both changes and roll nothing back', () => {
  const {s, a, b, lost, seen} = overlap();
  assert.ok(lost, 'the fixture overlaps: A\'s write first dropped B\'s change');
  assert.equal(load(s).theme, 'light'); assert.equal(load(s).density, 'comfortable');
  assert.deepEqual(seen.b, ['comfortable', 'light'], 'B never showed its old density again');
  assert.deepEqual([a.local.theme, a.local.density], ['light', 'comfortable']);
  assert.deepEqual([b.local.theme, b.local.density], ['light', 'comfortable']);
});

test('finding 3: pins removed and added in overlapping syncs converge', () => {
  const s = memory();
  save(s, {...DEFAULTS, pinned: ['c1']});
  const a = tab(s), b = tab(s);
  const get = s.getItem; let once = false;
  s.getItem = k => { const v = get(k); if (!once && k === KEY) { once = true; b.local.pinned = ['c1', 'b2']; b.save(); } return v; };
  a.local.pinned = []; a.save();          // A unpins c1 while B pins b2
  s.getItem = get;
  b.save(); a.save();
  assert.deepEqual(load(s).pinned, ['b2']);
  assert.deepEqual(a.local.pinned, ['b2']); assert.deepEqual(b.local.pinned, ['b2']);
});

test('finding 5: the title names no project while the sign-in state is unknown', () => {
  const auth = (over = {}) => ({status: 'ready', required: false, principal: null, error: '', absent: false, ...over});
  assert.equal(pageTitle({gate: 'app', auth: auth({error: 'network down'}), view: 'board', project: 'Secret'}), 'Board · Entropy');
  assert.equal(pageTitle({gate: 'app', auth: auth({status: 'loading'}), view: 'board', project: 'Secret'}), 'Entropy');
  assert.equal(pageTitle({gate: 'app', auth: auth(), view: 'board', project: 'Payments'}), 'Board · Payments · Entropy');
  assert.equal(pageTitle({gate: 'app', auth: auth({error: 'not found', absent: true}), view: 'board', project: 'Payments'}), 'Board · Payments · Entropy');
});
