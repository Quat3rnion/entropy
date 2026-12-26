import {test} from 'node:test';
import assert from 'node:assert/strict';
import {rootPath, visibleParts, heldTime, textSize, textWarnings, isShort} from '../src/lib/root.js';
import {normalizeRow, titleOf, KIND_LABEL} from '../src/lib/interactions.js';

const shown = text => visibleParts(text).map(p => (p.hidden ? `[${p.text}]` : p.text)).join('');

test('a root row keeps its kind and title', () => {
  // The title comes from the signed target, not from a stored label.
  const row = normalizeRow({id: 'intr-1', kind: 'root', payload: {title: 'root on test box', machine: 'test box', spec: {target: {host: 'host'}}}});
  assert.equal(row.kind, 'root');
  assert.equal(titleOf(row), 'root on host');
  assert.equal(KIND_LABEL.root, 'root');
});

test('invisible and direction characters show escaped; the plain text stays', () => {
  assert.equal(shown('echo ok\n\tdone ü 漢 **x**'), 'echo ok\n\tdone ü 漢 **x**');
  assert.equal(shown('a\u202Eb\u200Bc\u00A0d\r\n\u001Be\u0000'), 'a[\\u{202E}]b[\\u{200B}]c[\\u{00A0}]d[\\r]\n[\\u{001B}]e[\\u{0000}]');
  for (const c of ['\u2066', '\u2069', '\uFEFF', '\u00AD', '\u3164', '\u2800', '\u{E0041}', '\uFE0F', '\u034F', '\u2028', '\u061C']) {
    assert.ok(visibleParts(`x${c}y`).some(p => p.hidden), `U+${c.codePointAt(0).toString(16)} stays invisible`);
  }
});

test('paths and the held time', () => {
  assert.equal(rootPath('intr 1'), '/root-requests/intr%201');
  assert.equal(rootPath('a', 'view'), '/root-requests/a/view');
  assert.match(heldTime('2026-01-01T14:32:00Z'), /^\d\d:32$/);
  assert.equal(heldTime('nothing'), '');
});

test('the size of a text and what can hide a part of it', () => {
  assert.equal(textSize('a\nü\n'), '2 lines, 5 bytes');
  assert.equal(textSize(''), '0 lines, 0 bytes');
  assert.deepEqual(textWarnings('a\n\n\n\nb\n'), []);
  assert.deepEqual(textWarnings(`a\n\n \n\n\nb\n${'x'.repeat(501)}\n`).map(w => w.text), ['Lines 2 to 5 are empty.', 'Line 7 has 501 characters.']);
  assert.deepEqual(textWarnings('a\n\n\n\n\n\n').map(w => [w.line, w.to]), [[2, 6]]);
  assert.ok(isShort('a\n'));
  assert.ok(!isShort('a\n'.repeat(41)));
  assert.ok(!isShort(null));
});
