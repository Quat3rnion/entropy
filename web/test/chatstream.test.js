import {test} from 'node:test';
import assert from 'node:assert/strict';
import {sseParser, streamTurn, applyEvent, finishTurn, stopTurn, thinkLabel, argSummary, argsJson, atBottom, answerText, isErrorOutput, approvalPath} from '../src/lib/chatstream.js';

const collect = () => { const out = []; return {out, p: sseParser((n, d) => out.push([n, d]))}; };

test('sseParser: events split across chunks, CRLF, comments and multi-line data', () => {
  const {out, p} = collect();
  p.push('event: thin'); p.push('king\ndata: "Th"\n\n'); p.push('event: delta\r\ndata: "4"\r'); p.push('\n\r\n: keep-alive\n\n');
  p.push('event: done\ndata: {"text":"4",\ndata: "model":"m"}\n\n');
  assert.deepEqual(out, [['thinking', 'Th'], ['delta', '4'], ['done', {text: '4', model: 'm'}]]);
});

test('sseParser: raw text that is not JSON stays text; end() flushes the last event', () => {
  const {out, p} = collect(); p.push('event: error\ndata: plain words'); p.end();
  assert.deepEqual(out, [['error', 'plain words']]);
});

test('applyEvent: thinking then delta closes the thinking block and records its duration', () => {
  const t = streamTurn('q', 'now', 'a');
  applyEvent(t, 'thinking', 'The', 1000); applyEvent(t, 'thinking', ' user', 1500); applyEvent(t, 'delta', 'Hel', 5200); applyEvent(t, 'delta', 'lo', 5300);
  assert.equal(t.parts.length, 2); assert.equal(t.parts[0].text, 'The user'); assert.equal(t.parts[0].endedAt, 5200); assert.equal(thinkLabel(t.parts[0]), 'Thought for 4s');
  assert.equal(answerText(t), 'Hello'); assert.equal(t.streaming, true);
});

test('applyEvent: tool call and result pair by id, in order with the text; error output is marked', () => {
  const t = streamTurn('q', 'now', 'a');
  applyEvent(t, 'delta', 'Let me look.'); applyEvent(t, 'tool_call', {id: 'c1', name: 'read', arguments: {path: 'a.rs'}}); applyEvent(t, 'tool_call', {id: 'c2', name: 'grep', arguments: {q: 'x'}});
  assert.deepEqual(t.parts.map(p => p.state ?? p.kind), ['text', 'pending', 'pending']);
  applyEvent(t, 'tool_result', {id: 'c2', name: 'grep', output: 'error: bad pattern', truncated: false}); applyEvent(t, 'tool_result', {id: 'c1', name: 'read', output: 'fn main', truncated: true});
  assert.equal(t.parts[1].state, 'done'); assert.equal(t.parts[1].truncated, true); assert.equal(t.parts[2].state, 'error');
});

test('finishTurn: done text replaces the text after the last tool round and keeps earlier text; thinking from done is added when none streamed', () => {
  const t = streamTurn('q', 'now', 'a');
  applyEvent(t, 'delta', 'Looking.'); applyEvent(t, 'tool_call', {id: 'c1', name: 'board_inspect', arguments: {}}); applyEvent(t, 'tool_result', {id: 'c1', name: 'board_inspect', output: '5 cards'});
  applyEvent(t, 'delta', 'There are 5'); applyEvent(t, 'done', {text: 'There are 5 cards.', model: 'H:m', thinking: 'counted', tool_calls: ['board_inspect'], actions: [], commands: [], skills: []});
  assert.deepEqual(t.parts.map(p => p.kind), ['thinking', 'text', 'tool', 'text']); assert.equal(t.parts[3].text, 'There are 5 cards.'); assert.equal(t.parts[0].text, 'counted'); assert.equal(thinkLabel(t.parts[0]), 'Thought');
  assert.equal(t.model, 'H:m'); assert.equal(t.streaming, false); assert.equal(t.done, true);
});

test('finishTurn: a model error adds no answer text; a slash command done-only answer gets its text', () => {
  const t = streamTurn('hi', 'now', 'a'); finishTurn(t, {text: 'Model busy: x', error: 'x', actions: []});
  assert.equal(t.parts.length, 0); assert.equal(t.modelError, 'x');
  const s = streamTurn('/goal x', 'now', 'b'); finishTurn(s, {text: 'Goal update requested: x', commands: ['/goal'], actions: [{type: 'set_goal', data: 'x'}]});
  assert.equal(answerText(s), 'Goal update requested: x'); assert.deepEqual(s.commands, ['/goal']);
});

test('stopTurn and an early end: pending calls are stopped, undecided approvals are marked as passed over', () => {
  const t = streamTurn('q', 'now', 'a'); applyEvent(t, 'thinking', 'hm', 10); applyEvent(t, 'tool_call', {id: 'c', name: 'bash', arguments: {}}, 20);
  applyEvent(t, 'approval', {id: 'c2', name: 'bash', request_id: 'ap-1', arguments: {cmd: 'ls'}}, 30); stopTurn(t, 40);
  assert.equal(t.stopped, true); assert.equal(t.streaming, false); assert.equal(t.parts[1].state, 'stopped'); assert.equal(t.parts[2].orphan, true); assert.equal(t.parts[2].requestId, 'ap-1');
  const e = streamTurn('q', 'now', 'b'); applyEvent(e, 'tool_call', {id: 'c', name: 'x'}); applyEvent(e, 'error', 'provider failed');
  assert.equal(e.streamError, 'provider failed'); assert.equal(e.parts[0].state, 'no_result');
});

test('an approval retried with the same request ID collapses when decided elsewhere', () => {
  const turn = streamTurn('check the files', 'now', 't');
  const ask = {name: 'bash', request_id: 'same-approval', arguments: {command: 'ls'}};
  applyEvent(turn, 'approval', {...ask, id: 'first'});
  applyEvent(turn, 'approval', {...ask, id: 'retry'});
  applyEvent(turn, 'approval_resolved', {request_id: ask.request_id, state: 'approved', remembered: true});
  const rows = turn.parts.filter(part => part.kind === 'approval');
  assert.equal(rows.length, 1);
  assert.equal(rows[0].decision, 'approved');
  assert.equal(rows[0].remembered, true);
});

test('thinkLabel while thinking, and under a second', () => {
  assert.equal(thinkLabel({startedAt: 1, endedAt: null}), 'Thinking'); assert.equal(thinkLabel({startedAt: 1, endedAt: 400}), 'Thought for less than a second');
});

test('argSummary, argsJson, isErrorOutput, atBottom, approvalPath', () => {
  assert.equal(argSummary({path: 'src/a.rs', limit: 20}), 'path: src/a.rs, limit: 20'); assert.equal(argSummary({}), ''); assert.equal(argSummary(null), '');
  assert.equal(argSummary({q: 'x'.repeat(200)}, 20), 'q: xxxxxxxxxxxxxx...'); assert.equal(argSummary({q: 'a\n  b'}), 'q: a b');
  assert.equal(argsJson({a: 1}), '{\n  "a": 1\n}');
  assert.equal(isErrorOutput('  Error: nope'), true); assert.equal(isErrorOutput('ok'), false);
  assert.equal(atBottom({scrollHeight: 1000, scrollTop: 690, clientHeight: 300}), true); assert.equal(atBottom({scrollHeight: 1000, scrollTop: 500, clientHeight: 300}), false);
  assert.equal(approvalPath('ap 1', 'approve'), '/permissions/approvals/ap%201/approve'); assert.equal(approvalPath('ap', 'other'), '/permissions/approvals/ap/deny');
});

test('context events: the latest is kept on the turn; the done answer replaces it; nothing is added to the parts', () => {
  const t = streamTurn('hi', 'now', 'id');
  applyEvent(t, 'context', {tokens: 100, window: 1000, estimated: true, compactions: 0});
  applyEvent(t, 'context', {tokens: 300, window: 1000, estimated: false, compactions: 1});
  assert.deepEqual(t.context, {tokens: 300, window: 1000, estimated: false, compactions: 1, live: true}); assert.equal(t.parts.length, 0);
  applyEvent(t, 'done', {text: 'ok', context: {scope: 'chat', scope_id: 'p', model: 'm', tokens: 320, window: 1000, estimated: false, compactions: 1, recorded_at: 'x'}});
  assert.equal(t.context.tokens, 320); assert.equal(t.context.live, undefined);
  const u = streamTurn('hi', 'now', 'id2'); applyEvent(u, 'context', {tokens: 5}); applyEvent(u, 'done', {text: 'ok'}); assert.equal(u.context.tokens, 5, 'a done answer without context keeps the last event');
});

test('a cut-off reply shows only what the record does not have; a live turn is not drawn twice', async () => {
  const {unrecordedReply, withoutLiveTurn} = await import('../src/lib/chatstream.js');
  const u = {role: 'user', text: 'go'}, p = text => ({role: 'assistant_progress', text}), tool = {role: 'tool', text: '{}'};
  assert.equal(unrecordedReply('First.\n\nSecond so', [u]), 'First.\n\nSecond so');
  assert.equal(unrecordedReply('First.\n\nSecond so', [u, p('First.'), tool]), 'Second so');
  assert.equal(unrecordedReply('First. Second so', [u, p('First.'), tool, p('Second so far.'), tool]), '');
  assert.equal(unrecordedReply('First.', [u, p('First.'), tool, p('Later.')]), '');
  assert.equal(unrecordedReply('Other', [u, p('First.')]), 'Other', 'text that the record does not have is not dropped');
  const old = [u, {role: 'assistant', text: 'a'}];
  assert.deepEqual(withoutLiveTurn([...old, u, p('First.'), tool], 'go'), old); assert.deepEqual(withoutLiveTurn(old, 'go'), old); assert.deepEqual(withoutLiveTurn([...old, u], 'go'), old);
});

test('a newer recorded input closes the lost turn, so its partial reply is not drawn again', async () => {
  const {hasNewerInput} = await import('../src/lib/chatstream.js');
  const row = (index, role, text = 'go') => ({index, role, text}), lost = [row(1, 'user'), row(4, 'user'), row(5, 'assistant_progress', 'First.')];
  assert.equal(hasNewerInput(lost, 4), false); assert.equal(hasNewerInput(null, 4), false);
  for (const role of ['user', 'queued', 'steer', 'forge_event']) assert.equal(hasNewerInput([...lost, row(7, role)], 4), true, role);
  assert.equal(hasNewerInput([...lost, {...row(7, 'queued'), reverted: true}], 4), false);
  assert.equal(hasNewerInput([...lost, row(7, 'assistant')], 4), false); assert.equal(hasNewerInput([...lost, row(7, 'queued')], undefined), false, 'without an index the partial reply stays');
});
