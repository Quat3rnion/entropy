import assert from 'node:assert/strict';
import test from 'node:test';
import {readFileSync} from 'node:fs';
const moveCards = JSON.parse(readFileSync(new URL('./fixtures/controller-card-moves.json', import.meta.url)));
import {DEFAULT_SECTIONS, buildColumns, likelyMove, nextSectionPosition, sectionOptions, graphLayout, fitScale, encPath, unsafePath, joinPath, parentPath,
  humanSize, treeRows, crumbsOf, pickerCrumbs, looksBinary, maskedCount, STATUSES} from '../src/lib/format.js';
import {sanitize, DEFAULTS} from '../src/lib/prefs.js';

const card = (id, status, extra = {}) => ({id, title: id.toUpperCase(), status, priority: 0, created_at: '2026-01-01T00:00:0' + (id.charCodeAt(0) % 10) + 'Z', dependencies: [], ...extra});

test('default sections have one lane per status and archived appears only when shown or present', () => {
  assert.deepEqual(DEFAULT_SECTIONS.map(s => s.status), STATUSES);
  const hidden = buildColumns([], [card('a', 'ready')]); assert.ok(hidden.usingDefaults); assert.ok(!hidden.columns.some(c => c.section.status === 'archived'));
  assert.ok(buildColumns([], [card('a', 'ready')], {showArchived: true}).columns.some(c => c.section.status === 'archived'));
  assert.ok(buildColumns([], [card('z', 'archived')]).columns.some(c => c.section.status === 'archived'));
});

test('custom sections become columns in position order and every card lands somewhere', () => {
  const sections = [{id: 's2', name: 'Doing', status: 'running', position: 2}, {id: 's1', name: 'Backlog', status: 'ready', position: 1}, {id: 's3', name: 'Also ready', status: 'ready', position: 3}];
  const b = buildColumns(sections, [card('a', 'ready', {priority: 1}), card('b', 'ready', {priority: 5}), card('c', 'running'), card('d', 'done')]);
  assert.ok(!b.usingDefaults); assert.deepEqual(b.columns.map(c => c.section.name), ['Backlog', 'Doing', 'Also ready']);
  assert.deepEqual(b.columns[0].cards.map(c => c.id), ['b', 'a']); // priority first
  assert.deepEqual(b.columns[2].cards, []); assert.equal(b.columns[2].shares.name, 'Backlog'); assert.equal(b.columns[0].shares, null);
  assert.deepEqual(b.unmapped.map(c => c.id), ['d']);
  const total = b.columns.reduce((n, c) => n + c.cards.length, 0) + b.unmapped.length; assert.equal(total, 4);
});

test('move hints mirror the controller and options describe the status', () => {
  for (const card of Object.values(moveCards)) for (const to of STATUSES) {
    assert.equal(likelyMove(card, to), card.status !== to && card.allowed_moves.includes(to), `${card.status} -> ${to}`);
  }
  assert.equal(likelyMove({status: 'draft'}, 'ready'), false);
  assert.ok(likelyMove(moveCards.ready, 'paused') && likelyMove(moveCards.blocked, 'ready') && likelyMove(moveCards.done, 'archived'));
  // board.rs `transition` lets a plan_ready card be canceled and nothing else; the kanban hint must agree.
  assert.ok(likelyMove(moveCards.plan_ready, 'canceled')); assert.ok(!likelyMove(moveCards.plan_ready, 'ready') && !likelyMove(moveCards.plan_ready, 'running'));
  assert.ok(!likelyMove(moveCards.triage, 'todo') && !likelyMove(moveCards.ready, 'ready') && !likelyMove(moveCards.ready, 'done') && !likelyMove(moveCards.archived, 'ready'));
  assert.equal(nextSectionPosition([]), 0); assert.equal(nextSectionPosition([{position: 4}, {position: 1}]), 5);
  const cols = buildColumns([{id: 's', name: 'N', status: 'review', position: 0}], []).columns; assert.deepEqual(sectionOptions(cols), [{value: 's', label: 'N', sub: 'status review'}]);
});

test('graph layout ranks parents before children and draws one connector per dependency', () => {
  const cards = [card('a', 'done'), card('b', 'ready', {dependencies: ['a']}), card('c', 'todo', {dependencies: ['a', 'b']}), card('d', 'ready')];
  const g = graphLayout(cards);
  const x = id => g.nodes.find(n => n.id === id).x;
  assert.ok(x('a') < x('b') && x('b') < x('c')); assert.equal(x('d'), x('a'));
  assert.equal(g.edges.length, 3); assert.ok(g.edges.every(e => /^M[\d.-]+,[\d.-]+ C/.test(e.d))); assert.deepEqual([g.cycleIds, g.missing, g.hiddenEdges], [[], [], 0]);
  const nodes = new Set(g.nodes.map(n => n.id)); assert.ok(g.edges.every(e => nodes.has(e.from) && nodes.has(e.to)));
  const a = g.nodes.find(n => n.id === 'a'), b = g.nodes.find(n => n.id === 'b'), e = g.edges.find(e => e.from === 'a' && e.to === 'b');
  assert.ok(e.d.startsWith(`M${a.x + a.w},${a.y + a.h / 2} `) && e.d.endsWith(` ${b.x},${b.y + b.h / 2}`));
});

test('graph cycles are cut at one edge, missing parents get placeholders, hidden cards are counted', () => {
  const loop = [card('a', 'ready', {dependencies: ['b']}), card('b', 'ready', {dependencies: ['a']})];
  const g = graphLayout(loop); assert.equal(g.edges.filter(e => e.cycle).length, 1); assert.deepEqual([...g.cycleIds].sort(), ['a', 'b']); assert.equal(g.nodes.length, 2);
  const m = graphLayout([card('a', 'ready', {dependencies: ['ghost']})]); assert.deepEqual(m.missing, ['ghost']); assert.ok(m.nodes.find(n => n.id === 'ghost').missing); assert.equal(m.edges[0].missing, true);
  const all = [card('a', 'ready'), card('b', 'ready', {dependencies: ['a']})]; const h = graphLayout([all[1]], all); assert.equal(h.hiddenEdges, 1); assert.equal(h.edges.length, 0);
  const empty = graphLayout([]); assert.equal(empty.nodes.length, 0); assert.ok(empty.width > 0);
  const self = graphLayout([card('s', 'ready', {dependencies: ['s']})]); assert.equal(self.edges[0].cycle, true);
  const long = graphLayout([card('a', 'ready', {title: 'x'.repeat(80)})]); assert.ok(long.nodes[0].title.length <= 26);
  assert.ok(fitScale({width: 2000, height: 500}, {width: 400, height: 400}) <= 0.2 && fitScale({width: 100, height: 100}, {width: 400, height: 400}) === 1);
});

test('path helpers keep slashes, escape query breakers and walk up', () => {
  assert.equal(encPath('src/lib/a.rs'), 'src/lib/a.rs'); assert.equal(encPath('a b&c'), 'a%20b%26c'); assert.ok(unsafePath('a b') && !unsafePath('src/a.rs'));
  assert.equal(joinPath('', 'a'), 'a'); assert.equal(joinPath('/x/', 'a'), '/x/a'); assert.equal(parentPath('a/b/c'), 'a/b'); assert.equal(parentPath('a'), '');
  assert.equal(humanSize(0), '0 B'); assert.equal(humanSize(1536), '1.5 KiB'); assert.equal(humanSize(3145728), '3.0 MiB'); assert.equal(humanSize(undefined), 'unknown');
  assert.deepEqual(crumbsOf('src/lib'), [{name: 'src', path: 'src'}, {name: 'lib', path: 'src/lib'}]); assert.deepEqual(crumbsOf(''), []);
  const roots = ['/home/u/Projects', '/arboretum'];
  assert.deepEqual(pickerCrumbs(roots, '/home/u/Projects/app/src').map(c => c.name), ['Projects', 'app', 'src']); assert.equal(pickerCrumbs(roots, '/home/u/Projects/app/src')[2].path, '/home/u/Projects/app/src');
  assert.deepEqual(pickerCrumbs(roots, '/etc'), []); assert.deepEqual(pickerCrumbs(roots, '/arboretum').map(c => c.root), [true]);
  assert.ok(looksBinary('a\u0000b') && looksBinary('a\uFFFDb') && !looksBinary('plain')); assert.equal(maskedCount('a [redacted] b [redacted]'), 2); assert.equal(maskedCount('none'), 0);
});

test('tree rows flatten loaded directories, with placeholders for loading, errors and empty folders', () => {
  const f = (path, kind = 'file') => ({name: path.split('/').pop(), path, kind, size: 1});
  const dirs = {'': {entries: [f('src', 'directory'), f('docs', 'directory'), f('empty', 'directory'), f('README.md')]}, src: {entries: [f('src/main.rs')]}, docs: {loading: true, entries: []}, empty: {entries: []}};
  const rows = treeRows(dirs, new Set(['src', 'docs', 'empty']));
  assert.deepEqual(rows.map(r => r.entry ? `${'  '.repeat(r.depth)}${r.entry.name}` : `${'  '.repeat(r.depth)}<${r.placeholder}>`), ['src', '  main.rs', 'docs', '  <loading>', 'empty', '  <empty>', 'README.md']);
  assert.deepEqual(treeRows(dirs, new Set()).map(r => r.entry.name), ['src', 'docs', 'empty', 'README.md']);
  const err = treeRows({'': dirs[''], src: {error: 'boom', entries: []}}, new Set(['src'])); assert.equal(err[1].placeholder, 'error'); assert.equal(err[1].message, 'boom');
  assert.deepEqual(treeRows({}, new Set()), []);
});

test('board mode is a saved preference with a safe default', () => {
  assert.equal(DEFAULTS.boardMode, 'kanban'); assert.equal(sanitize({boardMode: 'graph'}).boardMode, 'graph'); assert.equal(sanitize({boardMode: 'cube'}).boardMode, 'kanban'); assert.equal(sanitize({view: 'files'}).view, 'files');
});
