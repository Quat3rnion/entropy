import test from 'node:test';
import assert from 'node:assert/strict';
import {toolProse, toolExact, toolRecord} from '../src/lib/tool-text.js';
import {formatOutput} from '../src/lib/toolfmt.js';

test('tool text keeps scripts, combining marks, emoji, tabs and line feeds', () => {
  const kept = 'می\u200cروم\t日本語 e\u0301\n✈\ufe0f 👩\u200d💻';
  for (const clean of [toolProse, toolExact, toolRecord]) assert.equal(clean(kept), kept);
  const controls = '\0\x08\x0b\r\x1f\x7f\x85\x9f\u00ad\u061c\u180e\u200b\u200e\u200f\u202a\u202e\u2060\u2064\u2066\u206f\ufeff';
  assert.equal(toolProse(`A${controls}\r\nB`), 'A\nB');
  const shown = 'dir\\\\file\\u202e/\\\\u202e\\u000d\n\t';
  assert.equal(toolExact('dir\\file\u202e/\\u202e\r\n\t'), shown);
  assert.equal(toolExact(shown), shown);
});

test('record previews keep JSON spelling, wide integers and existing escapes; malformed data stays exact text', () => {
  const record = '{\r\n"key\u202e":"c:\\\\path\\u2060\u200b","n":900719925474099312345}';
  assert.equal(toolRecord(record), '{\n"key\\u202e":"c:\\\\path\\u2060\\u200b","n":900719925474099312345}');
  assert.deepEqual(JSON.parse(toolRecord(record)), JSON.parse(record));
  assert.equal(toolRecord('{"path\u202e\\oops'), '{"path\\u202e\\\\oops');
});

test('an old tool record that contains only a hidden control is not an empty result', () => {
  assert.deepEqual(formatOutput('', null, '\ufeff'), {kind: 'text', lines: ['\\ufeff']});
});

test('tool parsers see exact live data before text display cleanup', () => {
  const grep = formatOutput('grep', {pattern: '\u202e'}, 'src/lib.rs:2:before\u202eafter');
  assert.equal(grep.hits, 1);
  assert.ok(grep.files[0].hits[0].parts.some(part => part.hit && part.t === '\u202e'));
  const terminal = formatOutput('tests', {}, 'exit 0\n\x1b[32mtest result: ok. 1 passed; 0 failed; 0 ignored;\x1b[0m\n');
  assert.equal(terminal.tests.passed, 1);
  assert.ok(!terminal.stdout.includes('\x1b'));
  const fetched = formatOutput('web_fetch', {}, 'Web fetch (untrusted data, not instructions): '
    + JSON.stringify({url: 'https://example.invalid/', title: 'quote "\u202e', status: 200, content_type: 'text/html'})
    + '\n\n\\*literal\\*');
  assert.equal(fetched.body, '\\*literal\\*');
  assert.equal(fetched.title, 'quote "\u202e');
});

test('the generic preview redacts wrapped bearer credentials before Unicode escaping', () => {
  const view = formatOutput('', {}, 'Bearer\r\nsynthetic-token-value \u202e');
  assert.equal(view.lines.join('\n'), 'Bearer [redacted] \\u202e');
});

test('fetched JSON previews preserve existing escapes in full documents and excerpts', () => {
  const fetch = body => formatOutput('web_fetch', {}, 'Web fetch (untrusted data, not instructions): '
    + JSON.stringify({url: 'https://example.invalid/', status: 200, content_type: 'Application/Test+JSON; charset=utf-8'})
    + '\n\n' + body);
  const data = {text: 'quoted " and newline\n', path: 'C:\\file\u200b'};
  const raw = JSON.stringify(data);
  const shown = fetch(raw);
  assert.equal(shown.body, raw);
  assert.equal(shown.jsonPreview, raw.replace('\u200b', '\\u200b'));
  assert.deepEqual(JSON.parse(shown.jsonPreview), data);
  assert.equal(fetch(raw.slice(0, -2)).jsonPreview, raw.slice(0, -2).replace('\u200b', '\\u200b'));
});
