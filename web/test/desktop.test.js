import test from 'node:test';
import assert from 'node:assert/strict';
import {bridgeOf, isDragTarget, maximizedOf, titleBarOf, titlebarPointer, resizePress, EDGES} from '../src/lib/desktop.js';

const fakeBridge = () => {
  const sent = [];
  const b = {desktop: true, version: '0.3.0', maximized: false};
  for (const k of ['drag', 'minimize', 'toggleMaximize', 'close']) b[k] = () => sent.push(k);
  b.resize = edge => sent.push('resize:' + edge);
  return {b, sent};
};
// A minimal element: closest() matches when this node or an ancestor is a control.
const el = control => ({closest: () => (control ? {} : null)});
const press = (target, extra = {}) => ({button: 0, detail: 1, clientX: 10, clientY: 10, target, preventDefault() { this.prevented = true; }, ...extra});

test('the bridge is used only when it has the desktop shape', () => {
  const {b} = fakeBridge();
  assert.equal(bridgeOf({entropyDesktop: b}), b);
  assert.equal(bridgeOf({}), null);
  assert.equal(bridgeOf(undefined), null);
  assert.equal(bridgeOf({entropyDesktop: {...b, desktop: 'yes'}}), null);
  assert.equal(bridgeOf({entropyDesktop: {...b, close: undefined}}), null);
});

test('only empty header space is a drag region', () => {
  assert.equal(isDragTarget(el(false)), true);
  assert.equal(isDragTarget(el(true)), false);
  assert.equal(isDragTarget(null), false);
  assert.equal(isDragTarget({}), false);
});

test('a press arms the drag, movement starts it, a double press toggles maximize', () => {
  const {b, sent} = fakeBridge(), p = titlebarPointer(b);
  assert.equal(p.down(press(el(false))), 'armed');
  assert.equal(p.move({buttons: 1, clientX: 11, clientY: 10}), 'armed');
  assert.equal(p.move({buttons: 1, clientX: 20, clientY: 10}), 'drag');
  assert.equal(p.move({buttons: 1, clientX: 40, clientY: 10}), 'none');
  assert.deepEqual(sent, ['drag']);

  assert.equal(p.down(press(el(false))), 'armed');
  p.up();
  assert.equal(p.move({buttons: 1, clientX: 40, clientY: 40}), 'none');
  assert.equal(p.down(press(el(false), {detail: 2})), 'toggle');
  assert.deepEqual(sent, ['drag', 'toggleMaximize']);
});

test('controls, other buttons and a released button never move the window', () => {
  const {b, sent} = fakeBridge(), p = titlebarPointer(b);
  const e = press(el(true));
  assert.equal(p.down(e), 'none');
  assert.equal(e.prevented, undefined, 'a control keeps its default behaviour');
  assert.equal(p.down(press(el(true), {detail: 2})), 'none');
  assert.equal(p.down(press(el(false), {button: 2})), 'none');
  p.down(press(el(false)));
  assert.equal(p.move({buttons: 0, clientX: 90, clientY: 90}), 'none');
  assert.deepEqual(sent, []);
});

test('resize bands send the edge, not while maximized', () => {
  const {b, sent} = fakeBridge();
  for (const edge of EDGES) assert.equal(resizePress(b, edge, press(null), false), true);
  assert.equal(resizePress(b, 'se', press(null), true), false);
  assert.equal(resizePress(b, 'up', press(null), false), false);
  assert.equal(resizePress(b, 'n', press(null, {button: 1}), false), false);
  assert.deepEqual(sent, EDGES.map(e => 'resize:' + e));
});

test('state events need a boolean', () => {
  assert.equal(maximizedOf({detail: {maximized: true}}), true);
  assert.equal(maximizedOf({detail: {maximized: 'yes'}}), null);
  assert.equal(maximizedOf({}), null);
});

test('the panel draws the title bar only after the app confirms it with a boolean', () => {
  assert.equal(titleBarOf({detail: {titleBar: true}}), true);
  assert.equal(titleBarOf({detail: {titleBar: false, maximized: true}}), false);
  assert.equal(titleBarOf({detail: {titleBar: 1}}), null);
  assert.equal(titleBarOf({detail: {maximized: true}}), null);
});
