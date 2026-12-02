import test from 'node:test';
import assert from 'node:assert/strict';
import {streamTurn, applyEvent, stopTurn, findSub} from '../src/lib/chatstream.js';
import {allParts, asksIn, usageText, tokensText, costText, parseSubagentEntry, agentCompletions} from '../src/lib/subagents.js';
import {tokenAt, suggest, applySuggestion} from '../src/lib/orchestrator.js';
import {chatHistory, transcriptItems} from '../src/lib/toolfmt.js';
import {workStats, workText, zenParts} from '../src/lib/zen.js';

const turn = () => streamTurn('go', '2026-12-02T10:00:00Z', 't1');
const ev = (t, name, data, now = 0) => applyEvent(t, name, data, now);
const sub = (t, id, extra = {}) => ev(t, 'subagent_started', {id, parent_session: 'ses-p', session_id: 'ses-' + id, agent: 'reader', description: 'Read ' + id, depth: 1, ...extra});
const inner = (t, id, type, data) => ev(t, 'subagent_event', {id, event: {type, data}});

test('the task tool call becomes the subagent block (id = tool call id), not a tool row; its result stays on the block', () => {
  const t = turn();
  ev(t, 'delta', 'I will delegate.');
  ev(t, 'tool_call', {id: 'c1', name: 'task', arguments: {agent: 'reader', prompt: 'Read the README', description: 'Read docs'}});
  assert.deepEqual(t.parts.map(p => p.kind), ['text', 'subagent']);
  const p = t.parts[1]; assert.equal(p.id, 'c1'); assert.equal(p.agent, 'reader'); assert.equal(p.description, 'Read docs'); assert.equal(p.prompt, 'Read the README'); assert.equal(p.status, 'running');
  sub(t, 'c1');
  assert.equal(t.parts.length, 2, 'started added a second block'); assert.equal(p.sessionId, 'ses-c1');
  inner(t, 'c1', 'thinking', 'Looking'); inner(t, 'c1', 'tool_call', {id: 'r1', name: 'read', arguments: {path: 'README.md'}});
  inner(t, 'c1', 'tool_result', {id: 'r1', name: 'read', output: '# Title'}); inner(t, 'c1', 'delta', 'It is a title.');
  assert.deepEqual(p.child.parts.map(x => x.kind), ['thinking', 'tool', 'text']); assert.equal(p.child.parts[1].state, 'done'); assert.equal(p.child.parts[0].endedAt, 0);
  ev(t, 'subagent_finished', {id: 'c1', status: 'done', result_excerpt: 'A title.', usage: {tokens: 4200, cost: 0.031}});
  ev(t, 'tool_result', {id: 'c1', name: 'task', output: 'A title.'});
  assert.equal(p.status, 'done'); assert.equal(p.resultExcerpt, 'A title.'); assert.deepEqual(p.usage, {tokens: 4200, cost: 0.031}); assert.equal(p.child.streaming, false);
  assert.equal(p.output, 'A title.'); assert.equal(t.parts.filter(x => x.kind === 'tool').length, 0, 'the task result became a tool row');
});

test('two parallel subagents and one nested (recursion by parent_session); events route to the right child', () => {
  const t = turn();
  sub(t, 'a'); sub(t, 'b', {agent: 'writer'});
  ev(t, 'subagent_started', {id: 'n', parent_session: 'ses-a', session_id: 'ses-n', agent: 'grep', description: 'Find', depth: 2});
  inner(t, 'b', 'delta', 'B text'); inner(t, 'n', 'delta', 'N text'); inner(t, 'a', 'delta', 'A text');
  assert.deepEqual(t.parts.map(p => p.id), ['a', 'b']);
  const a = findSub(t.parts, 'a'), n = findSub(t.parts, 'n');
  assert.deepEqual(a.child.parts.map(p => p.kind), ['subagent', 'text']); assert.equal(a.child.parts[0], n); assert.equal(n.depth, 2);
  assert.equal(n.child.parts[0].text, 'N text'); assert.equal(findSub(t.parts, 'b').child.parts[0].text, 'B text');
  // A nested approval is found for hoisting, with its owner and index.
  inner(t, 'n', 'approval', {id: 'x', name: 'shell', request_id: 'req-1', arguments: {command: 'ls'}});
  const asks = asksIn(t.parts); assert.equal(asks.length, 1); assert.equal(asks[0].part.requestId, 'req-1'); assert.equal(asks[0].owner, n.child); assert.equal(asks[0].agent, 'grep');
  assert.equal(allParts(t.parts).filter(p => p.kind === 'approval').length, 1);
});

test('recursive wire form: a grandchild arrives wrapped in subagent_event under its immediate parent', () => {
  const t = turn(); sub(t, 'a');
  inner(t, 'a', 'subagent_started', {id: 'n', parent_session: 'ses-a', session_id: 'ses-n', agent: 'grep', description: 'Find', depth: 2});
  inner(t, 'a', 'subagent_event', {id: 'n', event: {type: 'tool_call', data: {id: 'g', name: 'grep', arguments: {}}}});
  inner(t, 'a', 'subagent_event', {id: 'n', event: {type: 'subagent_started', data: {id: 'm', parent_session: 'ses-n', session_id: 'ses-m', agent: 'deep', depth: 3}}});
  inner(t, 'a', 'subagent_event', {id: 'n', event: {type: 'subagent_event', data: {id: 'm', event: {type: 'delta', data: 'deepest'}}}});
  inner(t, 'a', 'subagent_finished', {id: 'n', status: 'done', result_excerpt: 'r', usage: {tokens: 5, cost: null, estimated: true}});
  const a = t.parts[0], n = a.child.parts[0], m = n.child.parts[1];
  assert.equal(t.parts.length, 1); assert.equal(n.id, 'n'); assert.equal(n.status, 'done'); assert.equal(n.child.parts[0].kind, 'tool');
  assert.equal(m.id, 'm'); assert.equal(m.depth, 3); assert.equal(m.child.parts[0].text, 'deepest'); assert.equal(t.parentSession, 'ses-p', 'a nested parent session was adopted');
  assert.equal(usageText(n.usage), '~5 tokens · cost unknown');
});

test('out of order: finished before started, and a nested event before started, keep the status and create the block once', () => {
  const t = turn();
  ev(t, 'subagent_finished', {id: 'z', status: 'error', result_excerpt: 'failed', usage: {tokens: 10, cost: null}});
  sub(t, 'z');
  assert.equal(t.parts.length, 1); assert.equal(t.parts[0].status, 'error'); assert.equal(t.parts[0].agent, 'reader'); assert.deepEqual(t.parts[0].usage, {tokens: 10, cost: null});
  inner(t, 'y', 'delta', 'early'); sub(t, 'y');
  assert.equal(t.parts.length, 2); assert.equal(t.parts[1].child.parts[0].text, 'early'); assert.equal(t.parts[1].status, 'running');
  // Unknown status values fall back to done; events without an id are ignored.
  ev(t, 'subagent_finished', {id: 'y', status: 'weird'}); assert.equal(t.parts[1].status, 'done');
  ev(t, 'subagent_event', {event: {type: 'delta', data: 'x'}}); assert.equal(t.parts.length, 2);
});

test('the parent session of a sessionless chat is adopted from the first top-level started event', () => {
  const t = turn(); sub(t, 'a', {parent_session: 'ses-new'}); assert.equal(t.parentSession, 'ses-new');
  const u = turn(); assert.equal(u.parentSession, undefined);
});

test('stream end: running subagents become stopped after Stop, or "no result" when the stream ended; done subagents keep their status', () => {
  const t = turn(); sub(t, 'a'); sub(t, 'b'); ev(t, 'subagent_finished', {id: 'b', status: 'done'}); inner(t, 'a', 'tool_call', {id: 'q', name: 'read', arguments: {}});
  stopTurn(t); assert.equal(t.parts[0].status, 'stopped'); assert.equal(t.parts[1].status, 'done'); assert.equal(t.parts[0].child.parts[0].state, 'stopped');
  const u = turn(); sub(u, 'a'); ev(u, 'done', {text: 'end', tool_calls: [], actions: []}); assert.equal(u.parts[0].status, 'lost');
  // Stopped by the controller: the finished events arrive with status stopped before the end.
  const v = turn(); sub(v, 'a'); ev(v, 'subagent_finished', {id: 'a', status: 'stopped'}); stopTurn(v); assert.equal(v.parts[0].status, 'stopped'); assert.equal(v.parts[0].child.stopped, true);
});

test('Zen counts subagents on the work line, running is live and an error counts', () => {
  const t = turn(); ev(t, 'thinking', 'plan', 0); sub(t, 'a'); sub(t, 'b'); ev(t, 'subagent_finished', {id: 'b', status: 'error'});
  const g = zenParts(t.parts, true); assert.equal(g.length, 1); assert.equal(g[0].stats.subagents, 2); assert.equal(g[0].stats.errors, 1);
  assert.match(workText(g[0].stats), /^Working… · 2 subagents · thought/);
  assert.equal(workStats([{kind: 'subagent', status: 'done'}]).streaming, false);
});

test('usage text: tokens and cost; null cost is "cost unknown", never $0', () => {
  assert.equal(usageText({tokens: 4200, cost: 0.031}), '4.2k tokens · $0.03');
  assert.equal(usageText({tokens: 12, cost: null}), '12 tokens · cost unknown');
  assert.equal(usageText({tokens: null, cost: null}), ''); assert.equal(usageText(null), '');
  assert.equal(tokensText(1), '1 token'); assert.equal(tokensText(25000), '25k tokens'); assert.equal(tokensText(2.5e6), '2.5M tokens');
  assert.equal(costText(0.0042), '$0.0042'); assert.equal(costText(null), ''); assert.equal(costText(0), '$0');
});

test('a refused task (no child started) stays a generic task tool row', () => {
  const t = turn(); sub(t, 'ok1'); ev(t, 'tool_call', {id: 'bad', name: 'task', arguments: {agent: 'ghost', description: 'x'}});
  ev(t, 'tool_result', {id: 'bad', name: 'task', output: 'error: unknown agent ghost'});
  assert.deepEqual(t.parts.map(p => p.kind), ['subagent', 'tool']); assert.equal(t.parts[1].state, 'error'); assert.deepEqual(t.parts[1].args, {agent: 'ghost', description: 'x'});
});

test('recorded entries: parse a subagent entry with usage; a recorded task row (a refused task) stays beside the blocks', () => {
  const entry = {id: 'c1', session_id: 'ses-c', agent: 'reader', description: 'Read', status: 'done', result_excerpt: 'ok', usage: {tokens: 100, cost: 0.5}};
  assert.deepEqual(parseSubagentEntry(JSON.stringify(entry)), {kind: 'subagent', recorded: true, id: 'c1', sessionId: 'ses-c', agent: 'reader', description: 'Read', status: 'done', resultExcerpt: 'ok', usage: {tokens: 100, cost: 0.5}});
  assert.equal(parseSubagentEntry('not json'), null); assert.equal(parseSubagentEntry('{"agent":"x"}'), null);
  assert.equal(parseSubagentEntry(JSON.stringify({id: 'a', status: 'odd'})).status, 'lost');
  // A recorded entry that still says running (no live events) is "status unknown", never a spinner.
  assert.equal(parseSubagentEntry(JSON.stringify({id: 'a', status: 'running'})).status, 'unknown');
  assert.deepEqual(parseSubagentEntry(JSON.stringify({id: 'a', status: 'stopped', usage: {tokens: 9, cost: null, estimated: true}})).usage, {tokens: 9, cost: null, estimated: true});
  const rows = [{role: 'user', text: 'go'}, {role: 'tool', text: JSON.stringify({name: 'task', arguments: {agent: 'reader'}, output: 'ok'})}, {role: 'subagent', text: JSON.stringify(entry)},
    {role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'a'}, output: 'x'})}, {role: 'assistant', text: 'done'}];
  const h = chatHistory(rows); const a = h.find(m => m.role === 'assistant');
  assert.deepEqual(a.tools.map(c => c.kind === 'subagent' ? 'sub:' + c.id : c.name), ['task', 'sub:c1', 'read']);
  assert.deepEqual(transcriptItems(rows).map(x => x.role), ['user', 'tool', 'subagent', 'tool', 'assistant']);
});

test('@ completion: agents of this project and global ones, without the orchestrator, before the tools; keyboard insert has no braces', () => {
  const agents = [{name: 'orchestrator', scope: 'global'}, {name: 'reader', scope: 'global', system_prompt: '\nYou read files.\nMore.'}, {name: 'reader', scope: {project: 'p1'}, model: 'm1', system_prompt: ''},
    {name: 'other', scope: {project: 'p2'}}, {name: 'writer', scope: 'global', description: 'Writes docs'}];
  const list = agentCompletions(agents, {name: 'orchestrator'}, 'p1');
  assert.deepEqual(list, [{name: 'reader', description: 'model m1', scope: 'project'}, {name: 'writer', description: 'Writes docs', scope: 'global'}]);
  assert.deepEqual(agentCompletions(agents, null, 'p2').map(a => a.description), ['agent', 'You read files.', 'Writes docs']);
  const tok = tokenAt('ask @re'); const items = suggest(tok, [], [], 8, ['read', 'write'], list);
  assert.deepEqual(items.map(i => i.kind + ':' + i.name), ['agent:reader', 'tool:read']);
  const r = applySuggestion('ask @re', tok, items[0]); assert.equal(r.text, 'ask @reader '); assert.equal(r.caret, 12);
  assert.equal(applySuggestion('@re', tokenAt('@re'), items[1]).text, '@read {}');
});
