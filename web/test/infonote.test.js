import test from 'node:test';
import assert from 'node:assert/strict';
import {placeNote, noteLabel, NOTE_MARGIN} from '../src/lib/infonote.js';

const rect = (left, top, w = 24, h = 24) => ({left, top, right: left + w, bottom: top + h});

test('placeNote puts the popup below the trigger when it fits', () => {
  const p = placeNote(rect(100, 100), {width: 200, height: 80}, {width: 1440, height: 900});
  assert.equal(p.side, 'below');
  assert.equal(p.top, 100 + 24 + 6);
  assert.equal(p.left, 12);
});

test('placeNote flips above near the bottom edge and keeps clear of the footer', () => {
  const p = placeNote(rect(100, 760), {width: 200, height: 120}, {width: 1440, height: 900, floor: 860});
  assert.equal(p.side, 'above');
  assert.equal(p.top, 760 - 6 - 120);
});

test('placeNote clamps inside a 360px viewport on both edges', () => {
  const right = placeNote(rect(340, 100, 16, 16), {width: 320, height: 80}, {width: 360, height: 800});
  assert.ok(right.left >= NOTE_MARGIN && right.left + 320 <= 360 - NOTE_MARGIN + 0.5, JSON.stringify(right));
  const left = placeNote(rect(2, 100, 16, 16), {width: 320, height: 80}, {width: 360, height: 800});
  assert.equal(left.left, NOTE_MARGIN);
  const wide = placeNote(rect(100, 100), {width: 600, height: 80}, {width: 360, height: 800});
  assert.equal(wide.left, NOTE_MARGIN);
});

test('placeNote never returns a top above the margin and gives a usable max height', () => {
  const p = placeNote(rect(10, 20), {width: 100, height: 900}, {width: 360, height: 400});
  assert.ok(p.top >= NOTE_MARGIN);
  assert.ok(p.maxHeight >= 64);
});

test('noteLabel names the topic and refuses an empty one', () => {
  assert.equal(noteLabel('chat route'), 'About chat route');
  assert.equal(noteLabel('About the queue'), 'About the queue');
  assert.throws(() => noteLabel(''));
});
