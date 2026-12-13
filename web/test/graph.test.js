import assert from 'node:assert/strict';
import test from 'node:test';
import {graphLayout, NODE} from '../src/lib/format.js';
import {startView, revealView, relations, GRAPH_READABLE_K} from '../src/lib/graph.js';

const card = (id, extra = {}) => ({id, title: id.toUpperCase(), status: 'ready', priority: 0, created_at: '2026-01-01T00:00:00Z', dependencies: [], ...extra});

test('the readable floor keeps the smallest graph text at 10 CSS px or more', () => {
  assert.ok(GRAPH_READABLE_K * 11 >= 10 - 1e-9, `sub text at ${GRAPH_READABLE_K * 11}px`);
  assert.ok(GRAPH_READABLE_K < 1);
});

test('start view fits a graph that is readable when fitted, centred, and reports a full view', () => {
  const v = startView({width: 400, height: 200}, {width: 800, height: 400});
  assert.deepEqual(v, {k: 1, x: 200, y: 100, partial: false});
  const s = startView({width: 1000, height: 200}, {width: 950, height: 400});
  assert.ok(s.k < 1 && s.k >= GRAPH_READABLE_K && !s.partial);
});

test('start view never opens below the readable floor on a phone: it shows the first layers and says the view is partial', () => {
  const g = graphLayout([card('a'), card('b', {dependencies: ['a']}), card('c', {dependencies: ['b']})]);
  const phone = {width: 334, height: 440};
  const v = startView(g, phone);
  assert.equal(v.k, GRAPH_READABLE_K); assert.equal(v.partial, true);
  assert.equal(v.x, 0, 'the first layer starts at the left edge');
  assert.ok(v.y >= 0 && v.y + g.height * v.k <= phone.height + 0.5, 'a short graph is centred vertically');
  const tall = startView({width: 900, height: 2000}, phone); assert.equal(tall.y, 0, 'a tall graph starts at the top');
});

test('reveal pans the least distance that brings a node inside the box, and keeps a visible node still', () => {
  const n = {x: 324, y: 24, w: NODE.w, h: NODE.h}, size = {width: 334, height: 440}, view = {x: 0, y: 0, k: 1};
  const r = revealView(view, n, size);
  assert.equal(r.k, 1); assert.ok(r.x + n.x >= 0 && r.x + n.x + n.w <= size.width, JSON.stringify(r));
  assert.equal(r.x + n.x + n.w, size.width - 12, 'right edge lands one margin inside the box');
  assert.equal(r.y, 0);
  const back = revealView(r, {x: 24, y: 24, w: NODE.w, h: NODE.h}, size); assert.equal(back.x + 24, 12, 'left edge lands one margin inside the box');
  assert.equal(revealView(view, {x: 24, y: 24, w: NODE.w, h: NODE.h}, size), view, 'a visible node does not move the view');
  const below = revealView(view, {x: 24, y: 600, w: NODE.w, h: NODE.h}, size); assert.equal(below.y + 600 + NODE.h, size.height - 12);
  const wide = revealView({x: 0, y: 0, k: 2}, {x: 100, y: 0, w: NODE.w, h: NODE.h}, {width: 300, height: 300}); assert.equal(wide.x + 200, 12, 'a node wider than the box aligns its start');
});

test('relations list what each card waits for and blocks, in edge order, including placeholders and cycles', () => {
  const g = graphLayout([card('a', {dependencies: ['ghost']}), card('b', {dependencies: ['a']}), card('c', {dependencies: ['a', 'b']})]);
  const r = relations(g);
  assert.deepEqual(r.get('c'), {waits: ['a', 'b'], blocks: []});
  assert.deepEqual(r.get('a'), {waits: ['ghost'], blocks: ['b', 'c']});
  assert.deepEqual(r.get('ghost'), {waits: [], blocks: ['a']});
  assert.deepEqual(relations(graphLayout([])).size, 0);
});
