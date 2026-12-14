import {test} from 'node:test';
import assert from 'node:assert/strict';
import {editableText, inputChunks, outputBytes} from '../src/lib/checkout.js';
import {editorState} from '../src/lib/codeEditor.js';

test('redacted or truncated regular text can request a fresh edit, not binary files or links', () => {
  const file = {kind: 'file'};
  for (const text of ['', 'line\r\n', 'const label = "é";']) assert.equal(editableText(file, {text, truncated: false}), true);
  for (const text of [null, 'abc\0']) {
    assert.equal(editableText(file, {text, truncated: false}), false);
  }
  assert.equal(editableText(file, {text: 'start', truncated: true}), true);
  assert.equal(editableText(file, {text: '[REDACTED]', truncated: false}), true);
  assert.equal(editableText(file, {text: 'password=fixture', truncated: false}), true);
  assert.equal(editableText({kind: 'symlink'}, {text: 'link', truncated: false}), false);
});

test('the editor reads and saves CRLF without changing untouched lines', () => {
  let state = editorState('src/test.rs', 'first\r\nlast\r\n', () => {}, () => {});
  assert.equal(state.doc.lines, 3);
  assert.equal(state.sliceDoc(), 'first\r\nlast\r\n');
  state = state.update({changes: {from: 0, insert: 'new '}}).state;
  assert.equal(state.sliceDoc(), 'new first\r\nlast\r\n');
});

test('terminal input keeps UTF-8 and control keys across bounded paste requests', () => {
  const text = '⌘😀\r\u0003'.repeat(5000);
  const parts = inputChunks(text);
  assert.ok(parts.length > 1 && parts.every(chunk => chunk.length <= 8192));
  assert.equal(Buffer.concat(parts.map(outputBytes)).toString(), text);
  assert.deepEqual([...outputBytes('/wA=')], [255, 0]);
});
