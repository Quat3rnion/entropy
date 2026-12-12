import {test} from 'node:test';
import assert from 'node:assert/strict';
import {messageOf, parseMessageEntry, messageSystemText, isMessagingLine, resultIds, readByOf, readState, readText, readerText, routeText, deliveredPath, messagingAction, pairMessages, liveCallFor,
  threadsPath, messagesPath, threadOf, mapThreads, groupThreads, unreadBy, filterThreads, channelOptions, participantOptions, threadTree, rootOf, subjectOf,
  parseChildCard, replyRoute} from '../src/lib/messages.js';
import {transcriptItems, chatHistory} from '../src/lib/toolfmt.js';
import {applyEvent, streamTurn} from '../src/lib/chatstream.js';
import {callStats, workLabel, zenParts} from '../src/lib/zen.js';

const FILE = {name: 'note.txt', size: 5, sha256: 'ab', transfer_id: 'tr-1'};
const SENT = {id: 7, direction: 'sent', sender: 'orchestrator', recipients: ['reader'], channel: null, reply_to: null, body_excerpt: 'Hi **there**', files: [FILE]};

test('message entry parse: fields, defaults and rejects', () => {
  const m = parseMessageEntry(JSON.stringify(SENT));
  assert.deepEqual(m, {kind: 'message', id: 7, direction: 'sent', sender: 'orchestrator', recipients: ['reader'], channel: null, replyTo: null, body: 'Hi **there**',
    files: [{name: 'note.txt', size: 5, sha256: 'ab', transferId: 'tr-1'}], deliveredPaths: [], at: null, readBy: null});
  assert.equal(parseMessageEntry('not json'), null);
  assert.equal(parseMessageEntry('{"direction":"sent"}'), null, 'no id');
  assert.equal(parseMessageEntry('[1]'), null);
  const r = messageOf({...SENT, direction: 'received', delivered_paths: ['~/inbox/7/note.txt'], files: [{...FILE, size: -1}, {size: 3}], reply_to: 3, channel: 'release'});
  assert.equal(r.direction, 'received'); assert.equal(r.replyTo, 3); assert.equal(r.channel, 'release');
  assert.equal(r.files.length, 1, 'a file without a name is dropped'); assert.equal(r.files[0].size, null, 'a bad size is unknown, not 0');
  assert.equal(deliveredPath(r, r.files[0], 0), '~/inbox/7/note.txt');
  assert.equal(messageOf({...SENT, direction: 'weird'}).direction, 'sent');
  // A GET /api/messages row: body and created_at, read_by.
  const row = messageOf({id: 9, sender: 'a', recipients: ['b'], body: 'x', files: [], created_at: '2026-12-01T10:00:00Z', read_by: [{address: 'b', read_at: null}]});
  assert.equal(row.body, 'x'); assert.equal(row.at, '2026-12-01T10:00:00Z'); assert.deepEqual(row.readBy, [{address: 'b', readAt: null}]);
});

test('thread reply destinations distinguish scoped DMs, typed rooms and legacy rows', () => {
  const reply = fields => replyRoute(messageOf({id: 42, channel: 'release', ...fields}));
  assert.deepEqual(reply({room_key: null, card: 'release'}), {reply_to: 42});
  assert.deepEqual(reply({room_key: 'card:release'}), {reply_to: 42, channel: 'release', room_key: 'card:release'});
  assert.deepEqual(reply({room_key: 'named:ops', channel: null}), {reply_to: 42, channel: 'ops', room_key: 'named:ops'});
  assert.deepEqual(reply({room_key: ''}), {reply_to: 42, channel: 'project', room_key: ''});
  assert.deepEqual(reply({}), {reply_to: 42, channel: 'release'});
});

test('route text', () => {
  assert.equal(routeText(messageOf(SENT)), 'orchestrator \u2192 reader');
  assert.equal(routeText(messageOf({...SENT, channel: 'release'})), 'orchestrator \u2192 #release');
  assert.equal(routeText(messageOf({...SENT, recipients: []})), 'orchestrator \u2192 no recipient');
});

test('read state: read_by lists only readers; recipients are the denominator; null read_at is a read with time unknown', () => {
  const to = ['a', 'b', 'c'];
  assert.equal(readState(undefined, to).state, 'unknown', 'not loaded');
  assert.deepEqual(readState(undefined, to).unread, to);
  const none = readState([], to);
  assert.equal(none.state, 'delivered'); assert.deepEqual(none.unread, to); assert.equal(readText(none), '\u2713 delivered');
  const two = readState(readByOf([{address: 'a', read_at: '2026-12-01T10:00:00Z'}, {address: 'c', read_at: null}]), to);
  assert.equal(two.state, 'partial'); assert.deepEqual(two.readers.map(x => x.address), ['a', 'c']); assert.deepEqual(two.unread, ['b']);
  assert.equal(readText(two), '\u2713\u2713 2/3 read');
  assert.equal(readerText(two.readers[1]), 'c read it (time unknown)', 'a legacy read has no time but counts as read');
  assert.equal(readerText(two.readers[0], () => '10:00'), 'a read it 10:00');
  const all = readState(readByOf([{address: 'a', read_at: 'x'}, {address: 'b', read_at: null}, {address: 'c', read_at: 'y'}]), to);
  assert.equal(all.state, 'read'); assert.equal(readText(all), '\u2713\u2713 read');
  assert.equal(readState(readByOf([{address: 'stranger', read_at: 'x'}]), ['a']).state, 'delivered', 'a non-recipient in read_by does not count');
  assert.equal(readState(readByOf([{address: 'a', read_at: 'x'}]), ['a', 'a']).state, 'read', 'duplicate recipients count once');
  assert.equal(readState([], []).state, 'delivered', 'a channel message with no recipients');
});

test('unread for an address: a recipient missing from read_by', () => {
  const m = messageOf({id: 1, sender: 'x', recipients: ['operator', 'b'], body: '', read_by: [{address: 'b', read_at: 't'}]});
  assert.equal(unreadBy(m, 'operator'), true);
  assert.equal(unreadBy(m, 'b'), false);
  assert.equal(unreadBy(m, 'x'), false, 'the sender is not a recipient');
  assert.equal(unreadBy(messageOf({...m, read_by: [{address: 'operator', read_at: null}]}), 'operator'), false, 'a legacy read is read');
  assert.equal(unreadBy(messageOf({id: 2, sender: 'x', recipients: ['operator']}), 'operator'), false, 'read_by not loaded: not counted as unread');
});

test('pairing: a sent message joins its send call, received ones join the read call; unpaired messages stand alone', () => {
  const send = {name: 'agent_message', args: {tool: {tool: 'send', recipient: 'reader'}}};
  const read = {name: 'agent_message', args: {tool: {tool: 'read'}}};
  assert.equal(messagingAction(send), 'send'); assert.equal(messagingAction({name: 'agent_message', args: {tool: 'read'}}), 'read');
  const m1 = messageOf(SENT), m2 = messageOf({...SENT, id: 8, direction: 'received'}), m3 = messageOf({...SENT, id: 9, direction: 'received'}), m4 = messageOf({...SENT, id: 10});
  const items = [{c: send}, {m: m1}, {t: 'text'}, {m: m2}, {c: read}, {m: m3}, {m: m4}];
  const {byCall, paired} = pairMessages(items, x => x.c ?? null, x => x.m ?? null);
  assert.deepEqual(byCall.get(0).map(m => m.id), [7]);
  assert.deepEqual(byCall.get(4).map(m => m.id), [8, 9], 'a message before its call (backwards order) still pairs');
  assert.deepEqual([...paired].sort(), [1, 3, 5]);
  assert.ok(!paired.has(6), 'a second sent message does not join a send call that already has one');
});

test('transcriptItems: message entries join their agent_message call; child_card entries parse', () => {
  const call = JSON.stringify({name: 'agent_message', arguments: JSON.stringify({tool: {tool: 'send', recipient: 'reader'}}), output: '7'});
  const items = transcriptItems([{role: 'user', text: 'go'}, {role: 'tool', text: call}, {role: 'message', text: JSON.stringify(SENT)},
    {role: 'message', text: JSON.stringify({...SENT, id: 11, direction: 'received'})},
    {role: 'child_card', text: JSON.stringify({card_id: 'c-1', title: 'Child', status: 'done', assignee: 'tester', result_excerpt: 'ok', usage: {tokens: 10, cost: null, estimated: true}})}]);
  assert.deepEqual(items.map(x => x.role), ['user', 'tool', 'message', 'child_card']);
  assert.deepEqual(items[1].call.messages.map(m => m.id), [7]);
  assert.equal(items[2].msg.id, 11, 'a received message with no read call stands alone');
  assert.equal(items[3].child.cardId, 'c-1');
  const h = chatHistory([{role: 'user', text: 'go'}, {role: 'tool', text: call}, {role: 'message', text: JSON.stringify(SENT)}, {role: 'assistant', text: 'Sent.'}]);
  assert.equal(h[1].tools.length, 1); assert.deepEqual(h[1].tools[0].messages.map(m => m.id), [7]);
});

test('stream: event message joins the pending agent_message call; a nested subagent message lands in the child; repeats are ignored', () => {
  const t = streamTurn('go', 0, 'x');
  applyEvent(t, 'tool_call', {id: 'c1', name: 'agent_message', arguments: {tool: {tool: 'send'}}});
  applyEvent(t, 'message', SENT); applyEvent(t, 'message', SENT);
  assert.equal(t.parts.length, 1); assert.deepEqual(t.parts[0].messages.map(m => m.id), [7]);
  applyEvent(t, 'message', {...SENT, id: 12, direction: 'received'});
  assert.equal(t.parts.at(-1).kind, 'message', 'no read call: a line of its own');
  applyEvent(t, 'subagent_started', {id: 's1', agent: 'reader', session_id: 'ses-s1'});
  applyEvent(t, 'subagent_event', {id: 's1', event: {type: 'message', data: {...SENT, id: 13, direction: 'received'}}});
  assert.equal(t.parts.at(-1).child.parts[0].id, 13);
  assert.equal(liveCallFor(t.parts, messageOf({...SENT, id: 14})), null, 'the send call already has its message');
});

test('Zen: messages fold into the work line as "· N messages"', () => {
  const calls = [{name: 'agent_message', output: '7', messages: [messageOf(SENT)]}, messageOf({...SENT, id: 8}), messageOf({...SENT, id: 9}), {name: 'read', output: 'x'}];
  const s = callStats(calls);
  assert.equal(s.messages, 3); assert.equal(s.tools, 1);
  assert.deepEqual(workLabel(s).facts, ['1 tool', '3 messages']);
  const g = zenParts([{kind: 'text', text: 'a'}, messageOf(SENT), {kind: 'text', text: 'b'}]);
  assert.equal(g[1].work, true); assert.equal(g[1].stats.messages, 1);
});

test('threads: paths, rows, grouping with unread, filters and options', () => {
  assert.equal(threadsPath({project: 'p 1', card: 'c'}), '/messages/threads?project=p%201&card=c');
  assert.equal(messagesPath({project: 'p', thread: 3, unreadFor: 'operator'}), '/messages?project=p&thread=3&unread_for=operator');
  assert.equal(threadOf({channel: 'x'}), null);
  assert.deepEqual(mapThreads([{root_id: 3, channel: null, participants: ['a', 'b'], last_at: 't', count: 2, unread_count: 1, subject: 'Hi'}, {}]),
    [{rootId: 3, channel: null, participants: ['a', 'b'], lastAt: 't', count: 2, unread: 1, subject: 'Hi'}]);
  const rows = [
    {id: 1, sender: 'a', recipients: ['operator'], body: '# Plan\nmore', created_at: '2026-12-01T10:00:00Z', read_by: []},
    {id: 2, sender: 'operator', recipients: ['a'], reply_to: 1, body: 'ok', created_at: '2026-12-01T10:01:00Z', read_by: [{address: 'a', read_at: null}]},
    {id: 3, sender: 'a', recipients: ['operator'], reply_to: 2, body: 'done', created_at: '2026-12-01T10:02:00Z', read_by: [{address: 'operator', read_at: 't'}]},
    {id: 4, sender: 'b', recipients: [], channel: 'release', body: 'tag', created_at: '2026-12-01T11:00:00Z', read_by: []},
    {id: 5, sender: 'b', recipients: ['operator'], reply_to: 99, body: 'orphan reply', created_at: '2026-12-01T09:00:00Z'}
  ].map(messageOf);
  assert.equal(rootOf(3, new Map(rows.map(m => [m.id, m]))), 1);
  const th = groupThreads(rows, 'operator');
  assert.deepEqual(th.map(t => t.rootId), [4, 1, 5], 'newest first; a reply to an unknown message is its own root');
  assert.deepEqual(th[1], {rootId: 1, channel: null, participants: ['a', 'operator'], lastAt: '2026-12-01T10:02:00Z', count: 3, unread: 1, subject: 'Plan'});
  assert.equal(th[2].unread, 0, 'read_by not loaded is not unread');
  assert.deepEqual(filterThreads(th, {channel: 'release'}).map(t => t.rootId), [4]);
  assert.deepEqual(filterThreads(th, {participant: 'a'}).map(t => t.rootId), [1]);
  assert.deepEqual(filterThreads(th, {unread: true}).map(t => t.rootId), [1]);
  assert.deepEqual(channelOptions(th), [{value: 'release', label: '#release'}]);
  assert.deepEqual(participantOptions(['b', 'z'], th).map(o => [o.value, o.sub]), [['a', 'in a thread'], ['b', 'agent'], ['operator', 'in a thread'], ['z', 'agent']]);
  assert.equal(subjectOf('x'.repeat(100)).length, 80);
});

test('thread tree: replies nest under their parent in time order; depth is capped', () => {
  const m = (id, replyTo, at) => messageOf({id, sender: 'a', recipients: ['b'], reply_to: replyTo, body: '', created_at: at});
  const tree = threadTree([m(3, 1, 't3'), m(1, null, 't1'), m(2, 1, 't2'), m(4, 2, 't4'), m(5, 4, 't5'), m(6, 5, 't6'), m(7, 6, 't7')], 4);
  assert.deepEqual(tree.map(n => [n.msg.id, n.depth]), [[1, 0], [2, 1], [4, 2], [5, 3], [6, 4], [7, 4], [3, 1]]);
  const cyc = threadTree([m(1, 2, 'a'), m(2, 1, 'b')]);
  assert.equal(cyc.length, 2, 'a reply cycle still shows every message once');
});

test('child card block model', () => {
  assert.equal(parseChildCard('{}'), null); assert.equal(parseChildCard('x'), null);
  assert.deepEqual(parseChildCard(JSON.stringify({card_id: 'c', title: 'T', status: 'running', assignee: 'a', result_excerpt: null, usage: null})),
    {kind: 'child_card', cardId: 'c', title: 'T', status: 'running', assignee: 'a', resultExcerpt: '', usage: null});
  assert.deepEqual(parseChildCard(JSON.stringify({card_id: 'c', usage: {tokens: 5, cost: 'x', estimated: true}})).usage, {tokens: 5, cost: null, estimated: true});
  assert.equal(parseChildCard(JSON.stringify({card_id: 'c'})).status, 'unknown');
});

test('live batch: all tool_calls first, then messages in call order pair with the EARLIEST pending call; tool_result confirms or corrects', () => {
  const t = streamTurn('go', 0, 'x');
  const call = (id, tool) => applyEvent(t, 'tool_call', {id, name: 'agent_message', arguments: {tool}});
  call('a', {tool: 'send', recipient: 'reader', body: 'one'}); call('j', {tool: 'join', channel: 'release'}); call('b', {tool: 'ask', recipient: 'tester', body: 'two'}); call('r', {tool: 'read'});
  const ids = () => t.parts.map(p => (p.kind === 'tool' ? `${p.id}:${(p.messages ?? []).map(m => m.id).join(',')}` : `msg:${p.id}`));
  applyEvent(t, 'tool_result', {id: 'j', name: 'agent_message', output: '{"joined":"release"}'});
  applyEvent(t, 'message', {...SENT, id: 50}); // a's message
  assert.deepEqual(ids(), ['a:50', 'j:', 'b:', 'r:'], 'not the latest call');
  applyEvent(t, 'tool_result', {id: 'a', name: 'agent_message', output: '50'});
  applyEvent(t, 'message', {...SENT, id: 51});
  assert.deepEqual(ids(), ['a:50', 'j:', 'b:51', 'r:'], 'the second message goes to the next pending call that can send');
  applyEvent(t, 'tool_result', {id: 'b', name: 'agent_message', output: '51'});
  applyEvent(t, 'message', {...SENT, id: 60, direction: 'received'}); applyEvent(t, 'message', {...SENT, id: 61, direction: 'received'});
  applyEvent(t, 'tool_result', {id: 'r', name: 'agent_message', output: JSON.stringify([{id: 60}, {id: 61}])});
  assert.deepEqual(ids(), ['a:50', 'j:', 'b:51', 'r:60,61']);
});

test('live: a result that names another id corrects the pairing; the wrong message moves on or stands alone', () => {
  const t = streamTurn('go', 0, 'x');
  applyEvent(t, 'tool_call', {id: 'a', name: 'agent_message', arguments: {tool: {tool: 'send'}}});
  applyEvent(t, 'tool_call', {id: 'b', name: 'agent_message', arguments: {tool: {tool: 'post', channel: 'x'}}});
  applyEvent(t, 'message', {...SENT, id: 71});
  assert.deepEqual(t.parts[0].messages.map(m => m.id), [71]);
  // The controller says call a made #70, not #71: #71 moves to the next pending call (b).
  applyEvent(t, 'tool_result', {id: 'a', name: 'agent_message', output: '70'});
  assert.equal(t.parts[0].messages, undefined); assert.deepEqual(t.parts[1].messages.map(m => m.id), [71]);
  // Then b's result names #71: confirmed. A late #70 frame with no pending call stands alone.
  applyEvent(t, 'tool_result', {id: 'b', name: 'agent_message', output: '{"id":71}'});
  applyEvent(t, 'message', {...SENT, id: 70});
  assert.equal(t.parts.at(-1).kind, 'message');
});

test('ambiguous pairing: the earliest pending call does not name its action and another could take the message: the row stands alone', () => {
  const t = streamTurn('go', 0, 'x');
  applyEvent(t, 'tool_call', {id: 'a', name: 'agent_message', arguments: {}});
  applyEvent(t, 'tool_call', {id: 'b', name: 'agent_message', arguments: {tool: {tool: 'send'}}});
  applyEvent(t, 'message', {...SENT, id: 80});
  assert.equal(t.parts.at(-1).kind, 'message'); assert.equal(t.parts[0].messages, undefined); assert.equal(t.parts[1].messages, undefined);
});

test('recorded: a message row precedes its tool row; ids in the outputs decide; process pairs with a sent message', () => {
  const entry = (args, output) => ({role: 'tool', text: JSON.stringify({name: 'agent_message', arguments: JSON.stringify({tool: args}), output})});
  const msg = (id, direction = 'sent') => ({role: 'message', text: JSON.stringify({...SENT, id, direction})});
  const items = transcriptItems([msg(90), entry({tool: 'send'}, '90'), msg(91), entry({tool: 'process', id: 5}, '91'), msg(92), entry({tool: 'ask'}, 'error: no such agent')]);
  assert.deepEqual(items.map(x => (x.role === 'tool' ? `call:${(x.call.messages ?? []).map(m => m.id)}` : `msg:${x.msg?.id}`)), ['call:90', 'call:91', 'call:92'], 'an error result names no id, so #92 pairs by position');
});

test('system lines: join, take_wake and ack emit no message and draw as a muted line; resultIds', () => {
  const c = tool => ({name: 'agent_message', args: {tool}});
  assert.equal(messageSystemText(c({tool: 'join', channel: 'release'})), 'joined #release');
  assert.equal(messageSystemText(c({tool: 'ack', id: 42})), 'acknowledged #42');
  assert.equal(messageSystemText(c({tool: 'take_wake'})), 'took the wake signal');
  assert.equal(messageSystemText(c({tool: 'send'})), ''); assert.equal(messageSystemText({name: 'grep', args: {}}), '');
  assert.equal(isMessagingLine(c({tool: 'join', channel: 'x'})), true); assert.equal(isMessagingLine(c({tool: 'send'})), false);
  assert.equal(liveCallFor([{kind: 'tool', name: 'agent_message', state: 'pending', args: {tool: {tool: 'join'}}}], messageOf(SENT)), null, 'a join never takes a message');
  assert.deepEqual(resultIds('41'), [41]); assert.deepEqual(resultIds('{"message_id":3}'), [3]); assert.deepEqual(resultIds('[{"id":1},{"id":2}]'), [1, 2]);
  assert.deepEqual(resultIds('[]'), []); assert.equal(resultIds('error: x'), null); assert.equal(resultIds('{"ok":true}'), null);
});
