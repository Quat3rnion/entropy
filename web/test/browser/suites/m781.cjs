const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm781');
const {json} = require('./_shared.cjs');
const {chatOpen, composer, conv, fakeChat, noOverflow} = require('./orchestrator.cjs').helpers;

function installStreams() {
  const fetchReal = window.fetch.bind(window);
  window.liveStreams = {};
  window.fetch = (request, options = {}) => {
    const path = String(request);
    const type = path.endsWith('/chat/stream') ? 'chat' : path.endsWith('/run-stream') ? 'card' : '';
    if (!type) return fetchReal(request, options);
    return Promise.resolve(new Response(new ReadableStream({start(controller) {
      const encoder = new TextEncoder();
      window.liveStreams[type] = (name, data) => controller.enqueue(encoder.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
    }}), {headers: {'Content-Type': 'text/event-stream'}}));
  };
}
const send = (t, type, name, data) => t.page.evaluate(([type, name, data]) => window.liveStreams[type](name, data), [type, name, data]);
async function streamReady(t, type) { await t.page.waitForFunction(type => !!window.liveStreams?.[type], type); }

async function mockQueue(t) {
  let next = 0, rows = [];
  const calls = [];
  const at = '2026-12-02T12:00:00Z';
  await fake(t.page).route(['POST /api/sessions/{session}/inject', 'GET /api/sessions/{session}/injections', 'DELETE /api/sessions/{session}/injections/{id}', 'PATCH /api/sessions/{session}/injections/{id}'], route => {
    const req = route.request(), [, session, action, id] = /\/sessions\/([^/]+)\/([^/]+)(?:\/([^/]+))?$/.exec(new URL(req.url()).pathname);
    const method = req.method(), payload = req.postDataJSON();
    if (method === 'GET') return json(route, rows.filter(row => row.session_id === session));
    calls.push({session, action, method, id, payload});
    if (method === 'POST') {
      const row = {...payload, id: `i-${++next}`, session_id: session, state: 'pending', created_at: at};
      rows.push(row);
      return json(route, row, 201);
    }
    if (method === 'DELETE') rows = rows.filter(row => row.id !== id);
    else {
      const row = rows.find(row => row.id === id);
      if (payload.text) row.text = payload.text;
      if ('before_id' in payload) {
        rows = rows.filter(row => row.id !== id);
        rows.splice(payload.before_id === null ? rows.length : rows.findIndex(row => row.id === payload.before_id), 0, row);
      }
    }
    return json(route, {id});
  }, {url: /\/api\/sessions\/[^/]+\/(inject|injections)(\/[^/]+)?$/});
  return {calls, deliver(text) {
    const row = rows.find(row => row.text === text);
    row.state = 'delivered'; row.delivered_at = at;
    return row;
  }};
}

module.exports = suite('m781', [
  {name: 'm781 chat keys, pending edit and order, cancel and delivered transcript', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await t.page.addInitScript(installStreams);
    fakeChat(t);
    const queue = await mockQueue(t);
    await chatOpen(t);
    const text = composer(t);
    await text.fill('initial question');
    await text.press('Enter');
    await streamReady(t, 'chat');
    await send(t, 'chat', 'session_started', {session_id: 'ses-chat'});
    await send(t, 'chat', 'delta', 'Partial answer');
    await conv(t).getByText('Partial answer').waitFor();
    // CH-1: a lazily recorded root session is not explained by a subagent.
    const note = conv(t).locator('[data-recording-started]'); await note.waitFor();
    assert.match(await note.innerText(), /Recording started with this message in session ses-chat/); assert.doesNotMatch(await note.innerText(), /subagent/);
    await text.fill('first note'); await text.press('Enter');
    const pending = t.page.getByRole('list', {name: 'Pending queued messages'});
    await pending.getByText('first note', {exact: true}).waitFor();
    await text.fill('second note'); await text.press('Enter');
    const second = pending.locator('[data-queued-id=i-2]');
    await second.getByRole('button', {name: 'Edit', exact: true}).click();
    await second.getByRole('textbox').fill('changed note');
    await second.getByRole('button', {name: 'Save', exact: true}).click();
    await second.getByText('changed note', {exact: true}).waitFor();
    await second.getByRole('button', {name: 'Move queued message 2 up'}).click();
    await second.getByText('Pending 1').waitFor();
    const first = pending.locator('[data-queued-id=i-1]');
    await first.getByRole('button', {name: 'Cancel message'}).click();
    await first.getByRole('button', {name: 'Confirm cancel'}).click();
    await first.waitFor({state: 'detached'});
    await text.fill('change direction'); await text.press('Control+Enter');
    await t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]')?.value === '');
    assert.deepEqual(queue.calls.map(c => [c.session, c.method, c.payload?.kind]), [
      ['ses-chat', 'POST', 'queue'], ['ses-chat', 'POST', 'queue'],
      ['ses-chat', 'PATCH', undefined], ['ses-chat', 'PATCH', undefined], ['ses-chat', 'DELETE', undefined], ['ses-chat', 'POST', 'steer']
    ]);
    await send(t, 'chat', 'injection_delivered', {injection: queue.deliver('change direction'), interrupted: true});
    await conv(t).locator('[data-role=steer] [data-delivered]').waitFor();
    assert.equal(await conv(t).locator('[data-interrupted]').count(), 1);
    await send(t, 'chat', 'delta', 'Steered answer');
    await send(t, 'chat', 'injection_delivered', {injection: queue.deliver('changed note'), interrupted: false});
    await conv(t).locator('[data-role=queued] [data-delivered]').waitFor();
    await pending.waitFor({state: 'detached'});
    await send(t, 'chat', 'done', {text: 'Final answer', model: 'fixture'});
    await conv(t).getByText('Final answer').waitFor();
    assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isVisible());
    await noOverflow(t); await t.shot(`m781-chat-${t.vpName}.png`);
  }},
  {name: 'm781 card inspector renders live events and targets the card and child sessions', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const seed = t.data.cards.find(c => c.status === 'running') ?? t.data.cards[0];
    const card = {...seed, status: 'running'};
    await t.page.addInitScript(installStreams);
    const queue = await mockQueue(t);
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await t.open();
    await t.openDrawer(card.title);
    await t.inspect('Execution'); await streamReady(t, 'card');
    const live = t.page.getByRole('region', {name: 'Live card run'});
    await send(t, 'card', 'session_started', {session_id: 'ses-card'});
    await send(t, 'card', 'thinking', 'Planning');
    await send(t, 'card', 'context', {tokens: 550, window: 1000, estimated: false, compactions: 0});
    await send(t, 'card', 'tool_call', {id: 'read', name: 'read', arguments: {path: 'README.md'}});
    await send(t, 'card', 'tool_result', {id: 'read', name: 'read', output: 'docs'});
    await send(t, 'card', 'subagent_started', {id: 'child', session_id: 'ses-child', parent_session: 'ses-card', agent: 'reader'});
    await send(t, 'card', 'subagent_event', {id: 'child', event: {type: 'delta', data: 'Reading'}});
    await live.locator('[data-tool-call=read]').waitFor();
    assert.equal(await live.locator('[data-thinking]').count(), 1);
    assert.equal(await live.getByRole('meter').count(), 1);
    await live.getByRole('button', {name: 'Zen', exact: true}).click();
    await live.locator('[data-zen-work]').waitFor();
    await live.locator('.zen-t').click();
    const child = live.locator('[data-subagent=child]');
    await child.getByText('Reading', {exact: true}).waitFor();
    const childGuide = child.locator('[data-guidance-session=ses-child]');
    await childGuide.getByRole('textbox').fill('child note');
    await childGuide.getByRole('button', {name: 'Steer', exact: true}).click();
    const parentGuide = live.locator('[data-guidance-session=ses-card]');
    await parentGuide.getByRole('textbox').fill('parent note');
    await parentGuide.getByRole('button', {name: 'Queue', exact: true}).click();
    await parentGuide.getByText('parent note', {exact: true}).waitFor();
    await parentGuide.getByRole('button', {name: 'Stop', exact: true}).click();
    await parentGuide.getByRole('button', {name: 'Stopping...', exact: true}).waitFor();
    assert.deepEqual(queue.calls.map(c => [c.session, c.payload.kind]), [['ses-child', 'steer'], ['ses-card', 'queue'], ['ses-card', 'stop']]);
    await noOverflow(t); await t.shot(`m781-card-${t.vpName}.png`);
  }},
]);
module.exports.streamHelpers = {installStreams, streamReady, send};
