import {test} from 'node:test';
import assert from 'node:assert/strict';
import {MAX_BYTES, fileProblem, officeKind, imageFileName, isImage, tokenFor, chipsInText, removeToken, insertToken, serializeInput, isSendKey, isCtrlSend, pickerStep, pickerAccept, pushHistory, historyKey, recall, joinAbs, isAbs, cardRef} from '../src/lib/attachments.js';

test('upload checks mirror the controller: empty, over 10 MB, path separators, dots, hidden names', () => {
  assert.equal(fileProblem({name: 'a.txt', size: 10}), ''); assert.equal(fileProblem({name: 'a.txt', size: MAX_BYTES}), '');
  assert.match(fileProblem({name: 'big.bin', size: MAX_BYTES + 1}), /The limit is 10 MB/); assert.match(fileProblem({name: 'e.txt', size: 0}), /empty/);
  for (const bad of ['a/b.txt', 'a\\b.txt', '..x', 'a..b']) assert.match(fileProblem({name: bad, size: 1}), /path separator|\.\./, bad);
  assert.match(fileProblem({name: '.env', size: 1}), /starts with a dot/); assert.match(fileProblem(null), /not a file/);
});
test('office documents get a choice; plain text and images do not; pdf counts', () => {
  assert.equal(officeKind('report.docx')?.label, 'Word document'); assert.equal(officeKind('Sheet.XLSX')?.label, 'Excel workbook'); assert.equal(officeKind('x.pdf')?.label, 'PDF document');
  assert.equal(officeKind('notes.txt'), null); assert.equal(officeKind('pic.png', 'image/png'), null); assert.equal(officeKind('docx'), null, 'a file named docx has no extension');
  assert.ok(officeKind('blob', 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'));
});
test('pasted images get a generated safe name; image types are recognised', () => {
  const n = imageFileName('image/png', new Date(2026, 10, 30, 9, 5, 7)); assert.equal(n, 'pasted-image-20261130-090507.png'); assert.equal(fileProblem({name: n, size: 5}), ''); assert.match(imageFileName('image/x-unknown'), /\.img$/);
  assert.ok(isImage('image/jpeg') && isImage('image/webp') && !isImage('image/svg+xml') && !isImage('text/plain') && !isImage(undefined));
});
test('chip tokens are unique plain text; only tokens still in the text count', () => {
  assert.equal(tokenFor('a.txt'), '[file: a.txt]'); assert.equal(tokenFor('a.txt', ['[file: a.txt]']), '[file: a.txt (2)]'); assert.equal(tokenFor('a.txt', ['[file: a.txt]', '[file: a.txt (2)]']), '[file: a.txt (3)]'); assert.equal(tokenFor('we[ir]d\nname'), '[file: we ir d name]');
  const chips = [{id: '1', token: '[file: a.txt]'}, {id: '2', token: '[file: b.txt]'}]; assert.deepEqual(chipsInText('see [file: a.txt] now', chips).map(c => c.id), ['1']); assert.deepEqual(chipsInText('', chips), []);
});
test('removing a chip is reversible: the token goes back to where it was', () => {
  const t = '[file: a.txt] explain this'; const r = removeToken(t, '[file: a.txt]'); assert.deepEqual(r, {text: 'explain this', at: 0}); const back = insertToken(r.text, '[file: a.txt]', r.at); assert.equal(back.text, t); assert.equal(back.caret, '[file: a.txt] '.length);
  const m = 'look at [file: a.txt] please'; const r2 = removeToken(m, '[file: a.txt]'); assert.equal(r2.text, 'look at please'); assert.equal(insertToken(r2.text, '[file: a.txt]', r2.at).text, m);
  assert.deepEqual(removeToken('none', '[file: x]'), {text: 'none', at: -1}); assert.equal(insertToken('abc', '[file: x]', 99).text, 'abc [file: x] ');
});
test('send (M7.32) removes chips from the text and returns the attachment IDs; no path goes into the message; unknown records are reported', () => {
  const recs = [{id: 'att-1', name: 'a.txt', path: '/state/attachments/ses/att-1'}, {id: 'att-2', name: 'b.png', path: '/state/attachments/ses/att-2'}, {id: '../x', name: 'c.txt', path: '/x'}];
  const chips = [{id: 'att-1', token: '[file: a.txt]'}, {id: 'att-2', token: '[file: b.png]'}, {id: '../x', token: '[file: c.txt]'}, {id: 'att-9', token: '[file: gone.txt]'}];
  const r = serializeInput('[file: a.txt] summarise [file: b.png] please', chips, recs);
  assert.equal(r.input, 'summarise please'); assert.deepEqual(r.ids, ['att-1', 'att-2']); assert.deepEqual(r.sent.map(x => x.id), ['att-1', 'att-2']); assert.deepEqual(r.missing, []);
  assert.ok(!/attachment "|\/state\//.test(r.input), 'no attachment line and no path in the text');
  assert.equal(serializeInput('line one [file: a.txt]\n    indented code', chips, recs).input, 'line one\n    indented code', 'lines and indentation are kept');
  assert.deepEqual(serializeInput('[file: a.txt]', chips, recs), {input: '', ids: ['att-1'], missing: [], sent: [recs[0]]}, 'a message of only a chip sends the ID with empty text');
  assert.deepEqual(serializeInput('[file: a.txt] and [file: a.txt]', chips, recs).ids, ['att-1'], 'an ID is sent once');
  const m = serializeInput('x [file: c.txt] [file: gone.txt]', chips, recs); assert.deepEqual(m.missing.map(c => c.id), ['../x', 'att-9'], 'an unsafe ID and an unknown record are reported'); assert.deepEqual(m.ids, []);
  const plain = serializeInput('only text', chips, recs); assert.equal(plain.input, 'only text'); assert.deepEqual(plain.ids, []);
  assert.equal(serializeInput('keep  [b] spacing', [], recs).input, 'keep  [b] spacing', 'text without chips is sent as typed');
});
test('send keys: Enter, Ctrl+Enter and Cmd+Enter send; Shift+Enter does not; composing does not', () => {
  const k = o => ({key: 'Enter', shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, ...o});
  assert.ok(isSendKey(k({}))); assert.ok(isSendKey(k({ctrlKey: true}))); assert.ok(isSendKey(k({metaKey: true}))); assert.ok(isSendKey(k({shiftKey: true, ctrlKey: true})));
  assert.ok(!isSendKey(k({shiftKey: true}))); assert.ok(!isSendKey(k({isComposing: true}))); assert.ok(!isSendKey(k({key: 'a'}))); assert.ok(!isSendKey(k({altKey: true}))); assert.ok(isCtrlSend(k({ctrlKey: true}))); assert.ok(!isCtrlSend(k({})));
});
test('picker keys: arrows and Ctrl+N / Ctrl+P move, Enter and Tab accept, Ctrl+Enter does not accept', () => {
  const k = o => ({key: '', ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, ...o});
  assert.equal(pickerStep(k({key: 'ArrowDown'})), 1); assert.equal(pickerStep(k({key: 'ArrowUp'})), -1); assert.equal(pickerStep(k({key: 'n', ctrlKey: true})), 1); assert.equal(pickerStep(k({key: 'P', ctrlKey: true})), -1); assert.equal(pickerStep(k({key: 'n'})), 0); assert.equal(pickerStep(k({key: 'n', ctrlKey: true, shiftKey: true})), 0);
  assert.ok(pickerAccept(k({key: 'Enter'}))); assert.ok(pickerAccept(k({key: 'Tab'}))); assert.ok(!pickerAccept(k({key: 'Enter', ctrlKey: true}))); assert.ok(!pickerAccept(k({key: 'Tab', shiftKey: true})));
});
test('history: bounded, no consecutive duplicates; Up only at the start, Down only at the end and only while recalling', () => {
  let h = []; for (const m of ['a', 'a', ' ', 'b']) h = pushHistory(h, m); assert.deepEqual(h, ['a', 'b']); assert.equal(pushHistory(Array.from({length: 50}, (_, i) => 'm' + i), 'new').length, 50);
  const ta = (start, end, value) => ({selectionStart: start, selectionEnd: end, value}), key = (k, o = {}) => ({key: k, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, ...o});
  assert.equal(historyKey(key('ArrowUp'), ta(0, 0, 'abc'), {index: null}), -1); assert.equal(historyKey(key('ArrowUp'), ta(2, 2, 'abc'), {index: null}), 0, 'Up inside a draft moves the caret'); assert.equal(historyKey(key('ArrowUp'), ta(0, 3, 'abc'), {index: null}), 0);
  assert.equal(historyKey(key('ArrowDown'), ta(3, 3, 'abc'), {index: null}), 0, 'Down without recalling does nothing'); assert.equal(historyKey(key('ArrowDown'), ta(3, 3, 'abc'), {index: 0}), 1); assert.equal(historyKey(key('ArrowUp', {shiftKey: true}), ta(0, 0, ''), {index: null}), 0);
  assert.equal(historyKey(key('ArrowUp'), ta(5, 5, 'abcde'), {index: 1}), -1, 'a recalled single line keeps stepping up'); assert.equal(historyKey(key('ArrowUp'), ta(7, 7, 'ab\ncdef'), {index: 1}), 0, 'a recalled multi-line text moves the caret first'); assert.equal(historyKey(key('ArrowDown'), ta(2, 2, 'ab\ncd'), {index: 1}), 0);
  let st = {index: null, draft: ''}, r = recall(h, st, -1, 'my draft'); assert.deepEqual([r.text, r.state.index, r.state.draft], ['b', 1, 'my draft']); r = recall(h, r.state, -1, r.text); assert.equal(r.text, 'a'); r = recall(h, r.state, -1, r.text); assert.equal(r.text, 'a', 'stops at the oldest');
  r = recall(h, r.state, 1, r.text); assert.equal(r.text, 'b'); r = recall(h, r.state, 1, r.text); assert.deepEqual([r.text, r.state.index], ['my draft', null]); assert.equal(recall([], st, -1, 'x').text, 'x');
});
test('references are built only from loaded data', () => {
  assert.equal(joinAbs('/srv/code/', '/src/main.rs'), '/srv/code/src/main.rs'); assert.ok(isAbs('/a/b')); assert.ok(!isAbs('a/b') && !isAbs('') && !isAbs(null)); assert.equal(cardRef({id: 'card-abcdef12-3456', title: 'Fix [it]\nnow'}), '[card: Fix it now (abcdef12)]');
});
