import {test} from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import {listPath, answerPath, declinePath, secretPath, normalizeRow, rowFromFrame, titleOf, parseEntry, optionLabel, questionsOf, emptyForm, pick, questionProblems, questionAnswer,
  answeredView, SANDBOX, CSP, themeCss, buildSrcdoc, bridgeScript, bridgeMessage, themeMessage, THEME_STYLE_ID, MAX_FRAME, MIN_FRAME, awaitOf, renderAnswer, inboxRows, pendingCount} from '../src/lib/interactions.js';
import {chatHistory, transcriptItems, browserView, shotId, toolSummary, summaryText, formatOutput} from '../src/lib/toolfmt.js';
import {applyEvent, streamTurn, finishTurn} from '../src/lib/chatstream.js';
import {zenParts} from '../src/lib/zen.js';
import {roleNeed} from './fixtures/controller-role-lookup.js';

const Q = {questions: [
  {question: 'Which colour?', header: 'Colour', options: [{label: 'Blue (Recommended)', description: 'Calm'}, {label: 'Red', description: 'Loud'}]},
  {question: 'Which extras?', header: 'Extras', multiple: true, options: [{label: 'Tests', description: ''}, {label: 'Docs', description: ''}]},
  {question: 'Anything else?', header: 'Question', options: []}
]};

test('paths: IDs are encoded; the list filters intersect and state defaults to pending', () => {
  assert.equal(answerPath('intr-1/x'), '/interactions/intr-1%2Fx/answer'); assert.equal(declinePath('a'), '/interactions/a/decline'); assert.equal(secretPath('a'), '/interactions/a/secret');
  assert.equal(listPath({project: 'p 1'}), '/interactions?project=p%201&state=pending');
  assert.equal(listPath({card: 'c', session: 's', state: 'all'}), '/interactions?card=c&session=s&state=all');
});

test('rows: normalised without invented values; titles per kind; frames are pending rows', () => {
  const r = normalizeRow({id: 'i1', kind: 'question', payload: Q, state: 'answered', card_id: null, answer: {answers: [['Red'], ['Docs'], 'no']}});
  assert.equal(r.card_id, ''); assert.equal(r.state, 'answered'); assert.equal(titleOf(r), 'Colour');
  assert.equal(normalizeRow({kind: 'question'}), null); assert.equal(normalizeRow(null), null);
  assert.equal(normalizeRow({id: 'x', kind: 'weird', state: 'odd'}).kind, 'unknown');
  assert.equal(titleOf({kind: 'render', payload: {title: 'Layout'}}), 'Layout'); assert.equal(titleOf({kind: 'secret', payload: {label: 'API token'}}), 'API token');
  assert.equal(rowFromFrame({id: 'f', kind: 'render', payload: {title: 'T', await: 'now'}}).state, 'pending');
});

test('transcript entries: role interaction is JSON {id, kind, title}; chat history and card items carry the ref', () => {
  assert.deepEqual(parseEntry('{"id":"intr-1","kind":"question","title":"Color"}'), {id: 'intr-1', kind: 'question', title: 'Color'});
  assert.equal(parseEntry('not json'), null); assert.equal(parseEntry('{"kind":"question"}'), null);
  const entries = [{at: 't', role: 'user', text: 'go'}, {at: 't', role: 'tool', text: '{"name":"question","arguments":{},"output":"x"}'}, {at: 't', role: 'interaction', text: '{"id":"intr-1","kind":"question","title":"Color"}'}, {at: 't', role: 'assistant', text: 'ok'}];
  const h = chatHistory(entries); assert.deepEqual(h.map(x => x.role), ['user', 'tool', 'interaction', 'assistant']); assert.deepEqual(h[2].ref, {id: 'intr-1', kind: 'question', title: 'Color'});
  const it = transcriptItems(entries); assert.equal(it[2].role, 'interaction'); assert.equal(it[2].ref.id, 'intr-1');
  assert.equal(transcriptItems([{role: 'interaction', text: 'garbled'}])[0].ref, undefined);
});

test('stream: interaction frames add a part that Zen keeps visible; interaction_resolved updates its state; done keeps it', () => {
  const t = streamTurn('q', 'now', 'id');
  applyEvent(t, 'tool_call', {id: 'c', name: 'question', arguments: {}});
  applyEvent(t, 'interaction', {id: 'intr-9', kind: 'question', payload: Q});
  applyEvent(t, 'interaction', {id: 'intr-9', kind: 'question', payload: Q});
  assert.equal(t.parts.filter(p => p.kind === 'interaction').length, 1, 'a repeated frame adds no second card');
  applyEvent(t, 'interaction_resolved', {id: 'intr-9', state: 'answered'});
  const p = t.parts.find(x => x.kind === 'interaction'); assert.equal(p.state, 'answered'); assert.equal(p.rev, 1);
  const g = zenParts(t.parts); assert.deepEqual(g.map(x => (x.work ? 'work' : x.item.kind)), ['work', 'interaction']);
  finishTurn(t, {text: 'Thanks', tool_calls: [], actions: [], commands: [], skills: []});
  assert.deepEqual(t.parts.map(x => x.kind), ['tool', 'interaction', 'text']);
});

test('question form: Recommended labels, exclusive Other, problems per question, the answer body', () => {
  assert.deepEqual(optionLabel('Blue (Recommended)'), {text: 'Blue', recommended: true}); assert.deepEqual(optionLabel('Red'), {text: 'Red', recommended: false});
  const qs = questionsOf(Q); assert.equal(qs[1].multiple, true); assert.equal(qs[0].multiple, false);
  const f = emptyForm(Q); assert.deepEqual(f.items.map(i => i.other), [false, false, true], 'a question without options is free text');
  assert.equal(questionAnswer(Q, f), null);
  assert.deepEqual(questionProblems(Q, f), ['Choose an option, or answer in your own words.', 'Choose at least one option, or answer in your own words.', 'Type your answer.']);
  pick(f, 0, qs[0], 'Red'); pick(f, 0, qs[0], 'Blue (Recommended)'); assert.deepEqual(f.items[0].picked, ['Blue (Recommended)'], 'single choice replaces');
  pick(f, 1, qs[1], 'Tests'); pick(f, 1, qs[1], 'Docs'); pick(f, 1, qs[1], 'Tests', false); assert.deepEqual(f.items[1].picked, ['Docs']);
  f.items[2].text = '  later  '; f.note = ' thanks ';
  assert.deepEqual(questionAnswer(Q, f), {answer: {answers: [['Blue (Recommended)'], ['Docs'], 'later'], note: 'thanks'}});
  pick(f, 1, qs[1], null, true); assert.deepEqual(f.items[1].picked, [], 'Other clears the labels'); assert.equal(questionProblems(Q, f)[1], 'Type your answer, or choose an option.');
  f.items[1].text = 'Both, later'; pick(f, 0, qs[0], 'Red'); assert.equal(f.items[0].other, false);
  f.note = ''; assert.deepEqual(questionAnswer(Q, f), {answer: {answers: [['Red'], 'Both, later', 'later']}});
  pick(f, 1, qs[1], 'Docs'); assert.equal(f.items[1].other, false, 'a label clears Other');
  const bad = emptyForm(Q); bad.items[0].picked = ['Red', 'Blue (Recommended)']; assert.equal(questionProblems(Q, bad)[0], 'Choose one option.');
  bad.items[0].picked = ['Green']; assert.equal(questionProblems(Q, bad)[0], 'An option is not in this question.');
  assert.deepEqual(answeredView(Q, {answers: [['Blue (Recommended)'], ['Tests', 'Docs'], 'no'], note: 'n'}).map(a => a.text), ['Blue', 'Tests, Docs', 'no']);
});

test('srcdoc: the CSP meta comes first in head; the sandbox is scripts only; theme tokens are filtered', () => {
  assert.equal(SANDBOX, 'allow-scripts');
  assert.equal(CSP, "default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'none'; frame-src 'none'; form-action 'none'");
  const doc = buildSrcdoc('<p>Hi</p><script>evil()</script>', {channel: 'abc"</script>', canSubmit: true, tokens: {'--text': '#ece8f5', '--bad': 'red;}</style><script>x()</script>', 'not-a-var': '1', '--font-sans': "'IBM Plex Sans', sans-serif"}});
  const head = doc.slice(0, doc.indexOf('</head>'));
  assert.ok(head.indexOf('Content-Security-Policy') > 0 && head.indexOf('Content-Security-Policy') < head.indexOf('<style>') && head.indexOf('<style>') < head.indexOf('<script>'), 'CSP is not first');
  assert.ok(doc.includes(`content="${CSP}"`));
  assert.match(doc, /--text: #ece8f5;/); assert.match(doc, /--font-sans: 'IBM Plex Sans', sans-serif;/); assert.doesNotMatch(doc, /--bad/); assert.doesNotMatch(doc, /not-a-var/);
  assert.equal((head.match(/<\/script>/g) ?? []).length, 1, 'the channel closed the bridge script');
  assert.match(doc, /can = true/); assert.ok(doc.endsWith('<p>Hi</p><script>evil()</script></body></html>'));
  assert.match(buildSrcdoc('', {channel: 'c'}), /can = false/);
  assert.equal(themeCss({'--x': 'a<b'}), ':root {  }');
});

// 5.07: run the bridge as the page runs it, with a fake window, and send it theme messages.
function runBridge(channel) {
  const handlers = {}, parent = {postMessage() {}}, style = {id: THEME_STYLE_ID, textContent: ':root { --surface: #000; }'};
  const document = {documentElement: {scrollHeight: 100}, getElementById: id => (id === THEME_STYLE_ID ? style : null)};
  const ctx = {parent, document, addEventListener: (n, f) => { handlers[n] = f; }, setTimeout() {}, JSON, Object, Math};
  ctx.window = ctx; vm.runInNewContext(bridgeScript(channel, true), ctx);
  return {style, parent, send: (data, source = parent) => handlers.message?.({source, data})};
}
test('theme: a pending page takes new tokens by message, in place; only from the parent with its channel, and only filtered tokens', () => {
  assert.deepEqual(themeMessage('ch', {'--surface': '#ffffff', '--bad': 'red;}</style>'}), {type: 'theme', channel: 'ch', css: ':root { --surface: #ffffff; }'});
  assert.match(buildSrcdoc('', {channel: 'c', tokens: {'--surface': '#111'}}), new RegExp(`<style id="${THEME_STYLE_ID}">:root \\{ --surface: #111; \\}</style>`));
  const b = runBridge('ch'), before = b.style.textContent;
  b.send({type: 'theme', channel: 'other', css: ':root { --surface: #f00; }'}); assert.equal(b.style.textContent, before, 'another channel');
  b.send({type: 'theme', channel: 'ch', css: ':root { --surface: #f00; }'}, {}); assert.equal(b.style.textContent, before, 'another window');
  b.send({type: 'theme', channel: 'ch', css: 42}); assert.equal(b.style.textContent, before, 'not text');
  b.send({type: 'theme', channel: 'ch', css: 'x'.repeat(20001)}); assert.equal(b.style.textContent, before, 'too long');
  b.send({type: 'theme', channel: 'ch', css: ':root { --surface: #fff; }</style><script>x()</script>'}); assert.equal(b.style.textContent, before, 'markup');
  b.send('string'); b.send(null); assert.equal(b.style.textContent, before);
  b.send(themeMessage('ch', {'--surface': '#ffffff'})); assert.equal(b.style.textContent, ':root { --surface: #ffffff; }');
});

test('bridge: only this frame, this channel, numeric heights in bounds, and submits only while pending and answerable', () => {
  const win = {}, other = {}, opt = {source: win, channel: 'ch', pending: true, canSubmit: true};
  const ev = (data, source = win) => ({source, data});
  assert.deepEqual(bridgeMessage(ev({channel: 'ch', type: 'height', height: 333.2}), opt), {type: 'height', height: 334});
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'height', height: 5}), opt).height, MIN_FRAME);
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'height', height: 99999}), opt).height, MAX_FRAME);
  for (const h of ['400', NaN, Infinity, -1, 2e6, null]) assert.equal(bridgeMessage(ev({channel: 'ch', type: 'height', height: h}), opt), null, String(h));
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'height', height: 300}, other), opt), null, 'another window');
  assert.equal(bridgeMessage(ev({channel: 'no', type: 'height', height: 300}), opt), null, 'another channel');
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'height', height: 300}), {...opt, source: null}), null, 'no frame yet');
  assert.equal(bridgeMessage(ev('string'), opt), null);
  assert.deepEqual(bridgeMessage(ev({channel: 'ch', type: 'submit', data: {button: 'OK'}, summary: 'ok'}), opt), {type: 'submit', data: {button: 'OK'}, summary: 'ok'});
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'submit', data: 1}), {...opt, pending: false}), null, 'not pending');
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'submit', data: 1}), {...opt, canSubmit: false}), null, 'display only');
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'submit', data: 'x'.repeat(200001)}), opt), null, 'too large');
  assert.equal(bridgeMessage(ev({channel: 'ch', type: 'navigate'}), opt), null);
  assert.equal(awaitOf({await: 'later'}), 'later'); assert.equal(awaitOf({}), 'none');
  assert.deepEqual(renderAnswer('Accept', null, {size: 'L'}), {answer: {button: 'Accept', values: {size: 'L'}}, summary: 'Accept'});
  assert.deepEqual(renderAnswer('Pick', 2, {}), {answer: {button: 'Pick', value: 2, values: {}}, summary: 'Pick'});
});

test('inbox: pending rows newest first with card and session names from loaded lists; counts', () => {
  const rows = [
    {id: 'a', kind: 'question', payload: Q, state: 'pending', card_id: 'card-1', agent: 'coder', created_at: '2026-12-01T10:00:00Z'},
    {id: 'b', kind: 'secret', payload: {label: 'Token'}, state: 'pending', session_id: 'ses-1', created_at: '2026-12-01T11:00:00Z'},
    {id: 'c', kind: 'render', payload: {title: 'Page'}, state: 'answered', created_at: '2026-12-01T12:00:00Z'},
    {id: 'd', kind: 'render', payload: {title: 'Loose'}, state: 'pending', created_at: '2026-12-01T09:00:00Z'},
    {id: 'e', kind: 'question', payload: Q, state: 'pending', card_id: 'card-gone', created_at: '2026-12-01T08:00:00Z'}
  ];
  const v = inboxRows(rows, {cards: [{id: 'card-1', title: 'Fix login'}], sessions: [{id: 'ses-1', goal: 'Operator chat', agent: 'orchestrator'}]});
  assert.deepEqual(v.map(r => r.id), ['b', 'a', 'd', 'e']);
  assert.deepEqual(v[0], {id: 'b', kind: 'secret', title: 'Token', agent: '', at: '2026-12-01T11:00:00Z', card: null, session: {id: 'ses-1', label: 'Operator chat'}, target: 'session'});
  assert.deepEqual(v[1].card, {id: 'card-1', title: 'Fix login'}); assert.equal(v[1].target, 'card');
  assert.equal(v[2].target, 'chat'); assert.deepEqual(v[3].card, {id: 'card-gone', title: ''}, 'an unknown card keeps its ID, with no invented title');
  assert.equal(pendingCount(rows), 4); assert.equal(pendingCount(null), 0); assert.deepEqual(inboxRows(null), []);
});

test('roles: answering an interaction needs the operator role', () => {
  assert.equal(roleNeed('viewer', 'POST', answerPath('x')), 'operator'); assert.equal(roleNeed('operator', 'POST', secretPath('x')), ''); assert.equal(roleNeed('viewer', 'GET', '/interactions?state=pending'), '');
});

test('browser tool: screenshot, read and open outputs; summaries for the interaction tools', () => {
  const id = 'shot-0f0e0d0c-1111-4222-8333-444455556666';
  const s = browserView(JSON.stringify({id, path: '/var/lib/x.png', title: 'Example'}));
  assert.deepEqual(s.shot, {id, att: "", src: `/api/screenshots/${id}`}, "no attachment_id: the screenshot address (M7.32)"); assert.equal(s.title, 'Example'); assert.equal(s.text, null);
  assert.equal(browserView(JSON.stringify({id: '../../etc/passwd', title: 'x'})).shot, null, 'only a shot-<uuid> id reaches the address');
  const r = formatOutput('browser', {action: 'read'}, JSON.stringify({title: 'Docs', text: 'Hello', offset: 0, next_offset: 6000}));
  assert.equal(r.kind, 'browser'); assert.equal(r.text, 'Hello'); assert.equal(r.next, 6000);
  assert.equal(formatOutput('browser', {action: 'open'}, 'error: browser allows only http and https pages').kind, 'text');
  assert.equal(formatOutput('browser', {action: 'close'}, 'closed').kind, 'text');
  assert.equal(shotId('shot-x'), '');
  assert.equal(summaryText(toolSummary('browser', {action: 'open', url: 'https://example.com'})), 'Open in the browser https://example.com');
  assert.equal(summaryText(toolSummary('browser', {action: 'screenshot'})), 'Take a screenshot of the page');
  assert.equal(summaryText(toolSummary('question', {questions: [{question: 'Which colour?'}, {question: 'b'}]})), 'Ask the operator: Which colour? (2 questions)');
  assert.equal(summaryText(toolSummary('render', {title: 'Layout', await: 'now', html: '<p>'})), 'Show a page and ask: Layout (HTML)');
  assert.equal(summaryText(toolSummary('secret_request', {label: 'API token', env: 'API_TOKEN'})), 'Ask for a secret: API token (as API_TOKEN)');
});
