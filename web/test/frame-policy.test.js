import {test} from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import {frameWatch, blockFrameNavigation, bridgeScript} from '../src/lib/interactions.js';

test('a second load in the same window is a navigation; a load in a new window is not', () => {
  const watch = frameWatch('c'), first = {}, moved = {};
  assert.equal(watch.reloaded(first), false);
  assert.equal(watch.reloaded(moved), false, 'a frame that moved in the document loads its page in a new window');
  assert.equal(watch.reloaded(moved), true);
  assert.equal(watch.reloaded(null), false);
});

test('a page that started but did not finish its own load was replaced', () => {
  const watch = frameWatch('c'), win = {}, say = (type, source = win, channel = 'c') => watch.message({source, data: {type, channel}}, win);
  assert.equal(watch.replaced(win), false, 'no report: scripts can be blocked, so the page stays');
  say('frame-start'); assert.equal(watch.replaced(win), true);
  say('frame-loaded', {}); say('frame-loaded', win, 'other'); assert.equal(watch.replaced(win), true, 'a report of another window or channel counts');
  say('frame-loaded'); assert.equal(watch.replaced(win), false);
});

test('the frame policy is added to the document once', () => {
  const added = [], doc = {querySelector: () => added[0] ?? null, createElement: () => ({dataset: {}}), head: {append: e => added.push(e)}};
  blockFrameNavigation(doc); blockFrameNavigation(doc);
  assert.deepEqual(added, [{httpEquiv: 'Content-Security-Policy', content: "frame-src 'none'", dataset: {framePolicy: ''}}]);
});

test('a link in a rendered page does not navigate; an in-page link scrolls', () => {
  const handlers = {}, scrolled = [];
  const document = {documentElement: {scrollHeight: 1}, getElementById: id => ({scrollIntoView: () => scrolled.push(id)})};
  const ctx = {parent: {postMessage() {}}, document, addEventListener: (n, f) => { handlers[n] = f; }, setTimeout() {}, JSON, Object, Math, decodeURIComponent};
  ctx.window = ctx; vm.runInNewContext(bridgeScript('c', true), ctx);
  const click = href => {
    let stopped = false;
    handlers.click({target: {closest: () => (href === null ? null : {getAttribute: () => href})}, preventDefault: () => { stopped = true; }});
    return stopped;
  };
  assert.equal(click('https://example.test/'), true); assert.deepEqual(scrolled, []);
  assert.equal(click('#part%20two'), true); assert.deepEqual(scrolled, ['part two']);
  assert.equal(click('#100%'), true); assert.deepEqual(scrolled, ['part two', '100%']);
  assert.equal(click('javascript:next()'), false);
  assert.equal(click(null), false);
});

test('a page that reports nothing runs in an app that blocks its scripts', () => {
  const watch = frameWatch('c'), win = {};
  assert.equal(watch.silent(win), true); assert.equal(watch.silent(null), false);
  watch.message({source: win, data: {type: 'frame-start', channel: 'c'}}, win); assert.equal(watch.silent(win), false);
});
