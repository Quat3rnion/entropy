import {test} from 'node:test';
import assert from 'node:assert/strict';
import {parseToolEntry, parseArgs, toolStatus, toolSummary, summaryText, formatOutput, terminalView, argsDiff, argsContent, collapse, rawOf, rawCopyText, langOf, prettyJson, runChoices,
  transcriptItems, chatHistory, summaryChips} from '../src/lib/toolfmt.js';

const S = (name, args, opts) => summaryText(toolSummary(name, args, opts));

test('parseToolEntry reads {name, arguments, output}, legacy plain text and malformed JSON', () => {
  const e = parseToolEntry('{"name":"read","arguments":{"path":"src/lib.rs"},"output":"     1\\tfn main() {}\\n"}');
  assert.equal(e.name, 'read'); assert.deepEqual(e.args, {path: 'src/lib.rs'}); assert.equal(e.output, '     1\tfn main() {}\n'); assert.equal(e.legacy, false);
  const legacy = parseToolEntry('exit 0 applied [] denied []\nok'); assert.equal(legacy.name, ''); assert.equal(legacy.args, null); assert.equal(legacy.output, 'exit 0 applied [] denied []\nok'); assert.equal(legacy.legacy, true);
  const bad = parseToolEntry('{"name":"read","arguments":{'); assert.equal(bad.legacy, true); assert.equal(bad.output, '{"name":"read","arguments":{');
  const other = parseToolEntry('{"cards": 3}'); assert.equal(other.legacy, true, 'JSON output of an older entry is not mistaken for a structured entry'); assert.equal(other.output, '{"cards": 3}');
  assert.deepEqual(parseToolEntry('{"name":"git_status","arguments":"{\\"x\\":1}","output":""}').args, {x: 1}, 'string arguments are parsed');
  assert.equal(parseToolEntry('{"name":"x","arguments":null,"output":{"a":1}}').output, '{"a":1}', 'a non-string output becomes text');
  assert.equal(parseToolEntry(null).output, ''); assert.equal(parseArgs('not json'), 'not json'); assert.equal(parseArgs('{bad'), '{bad');
});

test('status: running, done, error, denied, awaiting approval, stopped and no result', () => {
  assert.equal(toolStatus('pending', ''), 'running'); assert.equal(toolStatus('done', 'ok'), 'done'); assert.equal(toolStatus('done', 'error: no such file'), 'error');
  assert.equal(toolStatus('', 'tool managed_shell awaits operator approval'), 'awaiting'); assert.equal(toolStatus('error', 'error: tool bash was denied by the operator'), 'denied');
  assert.equal(toolStatus('done', 'tool bash is denied for agent coder'), 'denied'); assert.equal(toolStatus('stopped', ''), 'stopped'); assert.equal(toolStatus('no_result', ''), 'no_result');
});

test('every builtin has a human summary from its arguments', () => {
  assert.equal(S('read', {path: 'src/lib.rs', offset: 0, limit: 200}), 'Read src/lib.rs (lines 1\u2013200)');
  assert.equal(S('read', {path: 'a.rs', offset: 99}), 'Read a.rs (from line 100)'); assert.equal(S('read', {path: 'a.rs'}), 'Read a.rs');
  assert.equal(S('grep', {pattern: 'fn main', glob: '*.rs'}), "Search 'fn main' in *.rs"); assert.equal(S('grep', {pattern: 'x', mode: 'files_with_matches'}), "Search 'x' (files with matches)");
  assert.equal(S('glob', {pattern: 'src/*.rs'}), 'Find files src/*.rs'); assert.equal(S('symbol_navigation', {pattern: 'Board'}), "Find definitions 'Board'");
  assert.equal(S('diagnostics', {path: 'src/a.rs'}), 'Diagnostics for src/a.rs'); assert.equal(S('diagnostics', {}), 'Workspace diagnostics');
  assert.equal(S('attributed_edit', {path: 'src/lib.rs', old_string: 'a\nb', new_string: 'c'}), 'Edit src/lib.rs (\u22122 +1 lines)');
  assert.equal(S('attributed_edit', {path: 'x.md', after: 'one\ntwo\n'}), 'Edit x.md (whole file, 2 lines)'); assert.equal(S('attributed_edit', {path: 'x', old_string: 'a', new_string: 'b', replace_all: true}), 'Edit x (every occurrence)');
  assert.equal(S('edit', {path: 'y.rs', old_string: 'a', new_string: 'b'}), 'Edit y.rs (\u22121 +1 lines)');
  assert.equal(S('write', {path: 'notes.txt', content: 'a\nb\nc'}), 'Write notes.txt (3 lines)');
  assert.equal(S('managed_shell', {command: 'cargo test   -q'}), 'Run cargo test -q'); assert.equal(toolSummary('managed_shell', {command: 'ls'}).mono, true);
  assert.equal(S('tests', {}), 'Run tests default command'); assert.equal(S('tests', {command: 'npm test'}), 'Run tests npm test'); assert.equal(S('run_tests', {}), 'Run tests default command');
  assert.equal(S('git_status', {}), 'Git status'); assert.equal(S('git_diff', {}), 'Git diff');
  assert.equal(S('board_inspect', {}), 'List cards'); assert.equal(S('board_inspect', {card_id: 'card-1234567890ab'}), 'Inspect card 12345678');
  assert.equal(S('board_inspect', {card_id: 'card-1'}, {cardTitle: () => 'Fix login'}), 'Inspect card Fix login');
  assert.equal(S('memory', {target: 'memory', operations: [{op: 'add'}, {op: 'add'}, {op: 'remove'}]}), 'Update memory memory (3 operations (add, remove))');
  assert.equal(S('web_search', {query: 'svelte 5 runes'}), 'Search the web: svelte 5 runes'); assert.equal(S('provider_web_search', {query: 'q'}), 'Search the web: q (grounded by a provider)');
  assert.equal(S('web_lookup', {query: 'rust lifetimes'}), "Look up 'rust lifetimes'"); assert.equal(S('web_fetch', {url: 'https://example.com'}), 'Fetch https://example.com');
  assert.equal(S('schedule', {action: 'list'}), 'List schedules'); assert.equal(S('schedule', {action: 'create'}), 'Create schedule'); assert.equal(S('schedule', {action: 'delete', id: 'sch-abcdef1234'}), 'Delete schedule sch-abcd');
  assert.equal(S('skill_view', {name: 'deploy'}), 'Read skill deploy'); assert.equal(S('skills_list', {}), 'List skills'); assert.equal(S('skill_manage', {action: 'create', name: 'x'}), 'Create skill x');
  assert.equal(S('ask_operator', {prompt: 'Ship it?'}), 'Ask the operator: Ship it?'); assert.equal(S('session_recover', {}), 'Check recovery');
  assert.equal(S('dream', {}), 'Preview memory consolidation'); assert.equal(S('dream', {apply: true}), 'Consolidate memory');
  assert.equal(S('mcp', {action: 'list', server: 'docs'}), 'List MCP tools docs'); assert.equal(S('mcp', {action: 'call', server: 'docs', tool: 'search'}), 'Call MCP tool docs / search');
  assert.equal(S('provider_image_generate', {prompt: 'a cat'}), 'Generate an image: a cat'); assert.equal(S('provider_image_edit', {image_path: 'a.png', prompt: 'crop'}), 'Edit image a.png (crop)');
  assert.equal(S('ast', {action: 'search', pattern: '$F($$$A)', lang: 'rs'}), 'Structural search $F($$$A) (rs)'); assert.equal(S('ast', {action: 'rewrite', pattern: 'x', apply: true}), 'Apply rewrite x');
  assert.equal(S('agent_message', {tool: {action: 'send'}}), 'Message workers send');
});

test('unknown tools show the name and short key: value pairs; a legacy entry has no name', () => {
  assert.equal(S('my_plugin', {a: 1, b: 'two', c: true, d: 4}), 'my_plugin a: 1, b: two, c: true, +1 more');
  assert.equal(S('x', {long: 'y'.repeat(100)}).length < 60, true);
  assert.equal(S('', null), 'Tool call');
});

test('read output becomes numbered code with a guessed language; continuation becomes a note', () => {
  const v = formatOutput('read', {path: 'src/lib.rs'}, '     1\tuse std::fs;\n     2\t\n[0-2 of 2 lines] (end of file)\n');
  assert.equal(v.kind, 'code'); assert.equal(v.lang, 'rust'); assert.deepEqual(v.lines, [{n: 1, t: 'use std::fs;'}, {n: 2, t: ''}]); assert.deepEqual(v.notes, ['Lines 1\u20132 of 2, to the end of the file.']); assert.deepEqual(formatOutput('read', {path: 'a'}, '     4\tx\n[3-4 of 120 lines] continue with offset 4\n').notes, ['Lines 4\u20134 of 120; the file continues (next offset 4).']);
  assert.equal(langOf('a/b/App.svelte'), 'svelte'); assert.equal(langOf('Dockerfile'), 'dockerfile'); assert.equal(langOf('x.unknown'), ''); assert.equal(langOf(''), '');
});

test('edit output is a diff with the recorded revision as a note; the arguments give the old/new diff', () => {
  const v = formatOutput('attributed_edit', {path: 'a'}, 'recorded a at revision r1\n- old\n+ new\n');
  assert.equal(v.kind, 'diff'); assert.deepEqual(v.lines.map(l => l.k), ['del', 'add']); assert.deepEqual(v.notes, ['recorded a at revision r1']);
  assert.deepEqual(argsDiff('attributed_edit', {old_string: 'a\nb', new_string: 'c'}), [{k: 'del', t: '- a'}, {k: 'del', t: '- b'}, {k: 'add', t: '+ c'}]);
  assert.equal(argsDiff('read', {old_string: 'a'}), null); assert.equal(argsDiff('attributed_edit', {after: 'x'}), null);
  assert.equal(argsContent('write', {path: 'x.py', content: 'a\nb\n'}).lang, 'python'); assert.equal(argsContent('write', {path: 'x.py', content: 'a\nb\n'}).lines.length, 2); assert.equal(argsContent('read', {}), null);
});

test('shell and tests output become a terminal block with the exit status', () => {
  const v = formatOutput('managed_shell', {command: 'ls'}, 'exit 2 applied ["a.txt"] denied []\n[sandbox network: none (offline); host loopback is not reachable]\nhello\n\nstderr:\nboom\n[non-zero exit; inspect stderr and fix before retrying]');
  assert.equal(v.kind, 'terminal'); assert.equal(v.exit, 2); assert.equal(v.stdout, 'hello'); assert.equal(v.stderr, 'boom'); assert.deepEqual(v.notes, ['Sandbox network: none (offline); host loopback is not reachable', 'Applied: a.txt']);
  const t = terminalView('exit 0\nok 3 tests\n\n'); assert.equal(t.exit, 0); assert.equal(t.stdout, 'ok 3 tests');
  const testOutput = terminalView('exit 0\n[sandbox network: fake status]\nactual test output\n');
  assert.equal(testOutput.stdout, '[sandbox network: fake status]\nactual test output');
  assert.deepEqual(testOutput.notes, []);
  assert.equal(terminalView('plain').exit, null, 'a missing exit status is not invented');
  assert.equal(formatOutput('tests', {}, 'exit 1\nFAILED\n').exit, 1);
});

test('board_inspect lists become a table; one card becomes facts', () => {
  const v = formatOutput('board_inspect', {}, '2 cards in project prj-1:\ncard-a Ready priority 2 Fix login\ncard-b InProgress priority 0 Ship it\n');
  assert.equal(v.kind, 'table'); assert.deepEqual(v.rows.map(r => [r.id, r.status, r.priority, r.title]), [['card-a', 'ready', '2', 'Fix login'], ['card-b', 'in_progress', '0', 'Ship it']]);
  const one = formatOutput('board_inspect', {card_id: 'card-a'}, 'card-a Running priority 1'); assert.equal(one.kind, 'kv'); assert.deepEqual(one.pairs[1], ['Status', 'running']);
  assert.equal(formatOutput('board_inspect', {}, 'something else').kind, 'text');
});

test('git_diff is a diff; JSON is pretty-printed unless big integers would change; errors are text', () => {
  const d = formatOutput('git_diff', {}, 'diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n'); assert.equal(d.kind, 'diffs'); assert.ok(d.files[0].lines.some(l => l.k === 'hunk')); assert.deepEqual([d.files[0].add, d.files[0].del], [1, 1]);
  const j = formatOutput('mcp', {}, '{"a":[1,2]}'); assert.equal(j.kind, 'code'); assert.equal(j.lang, 'json'); assert.equal(j.lines.map(l => l.t).join('\n'), '{\n  "a": [\n    1,\n    2\n  ]\n}');
  assert.equal(prettyJson('{"id": 12345678901234567890}'), null); assert.equal(prettyJson('nope'), null);
  const e = formatOutput('read', {path: 'a'}, 'error: read a: No such file'); assert.equal(e.kind, 'text'); assert.equal(e.tone, 'bad');
  assert.equal(formatOutput('read', {}, '').kind, 'empty'); assert.equal(formatOutput('read', {}, 'x', {status: 'running'}).kind, 'empty');
  assert.equal(formatOutput('', null, 'legacy output').kind, 'text');
});

test('long output collapses to 20 lines; raw data is exact', () => {
  const c = collapse(Array.from({length: 45}, (_, i) => i)); assert.equal(c.shown.length, 20); assert.equal(c.total, 45); assert.equal(c.cut, 25);
  assert.equal(collapse([1, 2]).cut, 0);
  const call = parseToolEntry('{"name":"read","arguments":{"path":"a"},"output":"x"}');
  assert.deepEqual(rawOf(call), {args: '{\n  "path": "a"\n}', output: 'x', entry: '{"name":"read","arguments":{"path":"a"},"output":"x"}'});
  assert.equal(rawCopyText(call), '{"name":"read","arguments":{"path":"a"},"output":"x"}', 'Copy gives the stored entry unchanged');
  assert.equal(rawCopyText({name: 'grep', args: {pattern: 'x'}, output: 'y'}), '{\n  "name": "grep",\n  "arguments": {\n    "pattern": "x"\n  },\n  "output": "y"\n}');
  assert.equal(rawOf({name: 'x', args: null, output: ''}).args, '');
});

test('card run choices are labelled newest first with time and status; transcript items parse tool rows', () => {
  const o = runChoices(['ses-b', 'ses-a'], [{id: 'ses-a', created_at: '2026-12-01T10:00:00Z', status: 'completed'}], {id: 'ses-b', created_at: '2026-12-01T11:30:00Z', status: 'failed'});
  assert.deepEqual(o.map(x => x.label), ['Latest run, 2026-12-01 11:30 UTC', 'Run 1, 2026-12-01 10:00 UTC']); assert.match(o[0].sub, /^failed/); assert.match(o[1].sub, /^completed/);
  assert.match(runChoices(['ses-x'], null, null)[0].sub, /status not loaded/); assert.deepEqual(runChoices(null), []);
  const items = transcriptItems([{at: 'a', role: 'user', text: 'go'}, {at: 'b', role: 'tool', text: '{"name":"git_status","arguments":{},"output":""}'}, {at: 'c', role: 'tool', text: 'plain old'}]);
  assert.equal(items[1].call.name, 'git_status'); assert.equal(items[2].call.legacy, true); assert.equal(items[0].text, 'go');
});

test('a recorded chat shows tool rows inside the answer that follows them, as the live stream does', () => {
  const h = chatHistory([{at: '1', role: 'user', text: 'list'}, {at: '2', role: 'tool', text: '{"name":"board_inspect","arguments":{},"output":"0 cards in project p:\\n"}'}, {at: '3', role: 'assistant', text: 'None.'},
    {at: '4', role: 'user', text: 'hi'}, {at: '5', role: 'assistant', text: 'hi'}, {at: '6', role: 'user', text: 'x'}, {at: '7', role: 'tool', text: 'old output'}]);
  assert.deepEqual(h.map(m => [m.role, m.tools.length, m.echo]), [['user', 0, false], ['assistant', 1, false], ['user', 0, false], ['assistant', 0, true], ['user', 0, false], ['tool', 1, false]]);
  assert.equal(h[1].tools[0].name, 'board_inspect'); assert.equal(h[5].at, '7'); assert.deepEqual(chatHistory(null), []);
});
test('glob misses show the pattern, not one file', () => {
  const args = {pattern: 'src/**/no*.rs'};
  const output = 'No files match "src/**/no*.rs". Use ** across directories, * and ? within a segment.';
  assert.deepEqual(formatOutput('glob', args, output).lines, [output]);
  const chips = summaryChips('glob', args, output, 'done');
  assert.deepEqual(chips.map(chip => chip.text), ['No files match']);
  assert.equal(chips[0].title, output);
});

test('text next to tool calls is assistant text in its place before the calls', () => {
  const tool = n => ({role: 'tool', text: JSON.stringify({name: n, arguments: {}, output: 'ok'})});
  const rows = [{role: 'user', text: 'go'}, {role: 'assistant_progress', text: 'First I read.'}, tool('read'), tool('grep'), {role: 'assistant_progress', text: 'Now I edit.'}, tool('write'), {role: 'assistant', text: 'Done.'}];
  const h = chatHistory(rows);
  assert.deepEqual(h.map(m => m.role), ['user', 'assistant']); assert.equal(h[1].text, 'Done.');
  assert.deepEqual(h[1].tools.map(c => c.kind === 'progress' ? c.text : c.name), ['First I read.', 'read', 'grep', 'Now I edit.', 'write']);
  // A run with no answer yet is still an assistant message, not a message of role "tool".
  assert.deepEqual(chatHistory(rows.slice(0, 3)).map(m => [m.role, m.text, m.tools.length]), [['user', '', 0], ['assistant', '', 2]].map((r, i) => (i ? r : ['user', 'go', 0])));
  assert.deepEqual(transcriptItems(rows).map(x => x.role), ['user', 'assistant', 'tool', 'tool', 'assistant', 'tool', 'assistant']);
});
