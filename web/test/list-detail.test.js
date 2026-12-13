import assert from 'node:assert/strict';
import test from 'node:test';
import {listDetail, stacked, headingOf, scrollers} from '../src/lib/listDetail.js';

// Minimal DOM stand-ins: a box with a rectangle, focus and scroll records.
function el({left = 0, width = 300, tag = 'DIV', parent = null, scroll = null} = {}) {
  const e = {tagName: tag, isConnected: true, parentElement: parent, attrs: {}, focused: 0, scrolled: 0, children: [],
    scrollTop: scroll?.top ?? 0, scrollHeight: scroll?.height ?? 0, clientHeight: scroll?.client ?? 0, overflowY: scroll ? 'auto' : 'visible',
    getBoundingClientRect: () => ({left, right: left + width, width, top: 0, bottom: 10, height: 10}),
    hasAttribute: k => k in e.attrs, setAttribute: (k, v) => { e.attrs[k] = v; },
    focus: () => { e.focused++; doc.active = e; }, scrollIntoView: () => { e.scrolled++; },
    querySelector: () => e.children.find(c => /^H[2-4]$/.test(c.tagName)) ?? null};
  return e;
}
const doc = {active: null, querySelector: () => null};
function win(y = 0) {
  const w = {scrollX: 0, scrollY: y, moves: [], scrollTo: (x, top) => { w.moves.push(top); w.scrollY = top; }, getComputedStyle: e => ({overflowY: e.overflowY})};
  return w;
}

test('stacked: boxes in one column stack; side-by-side boxes do not; missing boxes never count', () => {
  assert.equal(stacked(el({left: 0, width: 340}), el({left: 0, width: 340})), true);
  assert.equal(stacked(el({left: 0, width: 500}), el({left: 520, width: 700})), false);
  assert.equal(stacked(null, el()), false);
  assert.equal(stacked(el(), el({width: 0})), false);
});

test('headingOf: the detail itself when it is a heading, else its first heading', () => {
  const h = el({tag: 'H2'}), box = el(); box.children.push(h);
  assert.equal(headingOf(h), h); assert.equal(headingOf(box), h); assert.equal(headingOf(null), null);
});

test('scrollers: only scrolling ancestors with their offsets, nearest first', () => {
  const outer = el({scroll: {top: 40, height: 900, client: 300}}), plain = el({parent: outer}), inner = el({parent: plain, scroll: {top: 120, height: 600, client: 200}});
  const row = el({parent: inner});
  assert.deepEqual(scrollers(row, win()).map(([b, t]) => [b === inner ? 'inner' : 'outer', t]), [['inner', 120], ['outer', 40]]);
});

test('reveal on a stacked layout focuses the detail heading; back restores the page, the list scroll and the opener focus', async () => {
  const w = win(1800), list = el({width: 340, scroll: {top: 0, height: 0, client: 0}});
  const box = el({width: 340, scroll: {top: 260, height: 900, client: 300}}), row = el({parent: box}), detail = el({width: 340}), h = el({tag: 'H2'});
  detail.children.push(h);
  const nav = listDetail({win: w, doc});
  let shown = false;
  const ok = await nav.reveal({list, detail: () => (shown ? detail : null), opener: row, show: async () => { shown = true; }});
  assert.equal(ok, true); assert.equal(nav.revealed, true);
  assert.equal(doc.active, h, 'focus is on the detail heading'); assert.equal(h.attrs.tabindex, '-1'); assert.equal(detail.scrolled, 1);
  box.scrollTop = 0; w.scrollY = 5000;
  assert.equal(nav.back(), true);
  assert.equal(doc.active, row, 'focus is back on the row'); assert.deepEqual(w.moves, [1800]); assert.equal(box.scrollTop, 260);
  assert.equal(nav.revealed, false);
});

test('reveal on a side-by-side layout moves nothing; back still returns focus to the opener', async () => {
  const w = win(0), list = el({left: 0, width: 500}), detail = el({left: 520, width: 700}), h = el({tag: 'H2'}), row = el();
  detail.children.push(h);
  const nav = listDetail({win: w, doc});
  assert.equal(await nav.reveal({list, detail, opener: row}), false);
  assert.equal(h.focused, 0); assert.equal(detail.scrolled, 0);
  doc.active = h; assert.equal(nav.back(), true); assert.equal(doc.active, row); assert.deepEqual(w.moves, [], 'no scroll restore without a reveal');
});

test('back finds a re-rendered row by selector; a newer reveal wins over a slower one', async () => {
  const fresh = el(), stale = el(); stale.isConnected = false;
  const d = {querySelector: sel => (sel === '[data-row="30"] button' ? fresh : null)};
  const nav = listDetail({win: win(), doc: d});
  const list = el({width: 340}), detail = el({width: 340}); detail.children.push(el({tag: 'H2'}));
  let release; const slow = nav.reveal({list, detail, opener: stale, selector: '[data-row="29"] button', show: () => new Promise(r => { release = r; })});
  assert.equal(await nav.reveal({list, detail, opener: stale, selector: '[data-row="30"] button'}), true);
  release(); assert.equal(await slow, false, 'the older reveal does not move focus');
  assert.equal(nav.back(), true); assert.equal(fresh.focused, 1);
  nav.reset(); assert.equal(nav.back(), false);
});
