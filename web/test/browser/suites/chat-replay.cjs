// Audit fix (t_360062d7, item 1.01): a stream response that disappears after acceptance must never replay the
// message as JSON, and a stream left running by a destroyed ChatView must survive a round trip: the reopened
// view keeps the in-flight turn live, Stop keeps working, and no second POST is sent. The stream is fed by a
// ReadableStream the test controls (window.__sse), as in m726; nothing reaches the controller's chat.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen} = H;

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], drop: false, ctl: null, aborted: 0, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.__sse.hold = false; window.__sse.pending = [];
  window.__sse.release = () => { for (const res of window.__sse.pending.splice(0)) res(); };
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    if (window.__sse.drop) return Promise.reject(new TypeError('Failed to fetch'));
    const body = () => new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { window.__sse.aborted++; try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    const answer = () => new Response(body(), {status: 200, headers: {'Content-Type': 'text/event-stream'}});
    // hold keeps the response headers pending: the request is in flight, nothing has been reserved or shown.
    if (window.__sse.hold) return new Promise(resolve => window.__sse.pending.push(() => resolve(answer())));
    return Promise.resolve(answer());
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const ask = async (t, text) => { await composer(t).fill(text); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000}); };
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], ...extra});
const spec = {needs: ['project'], allowResourceErrors: true, noWaitRows: true};

module.exports = suite('chat-replay', [
  {...spec, name: 'chat-replay: reloading the selected transcript preserves the quiet live turn exactly once', fn: async t => {
    const session = H.SESS('ses-existing', 'Existing discussion', 'running');
    const transcript = [];
    const st = H.fakeChat(t, {sessions: [session], transcript: {[session.id]: transcript}});
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await H.pick(t, 'Record in session', /Existing discussion/);
    await conv(t).getByText('The transcript is empty.').waitFor();
    await ask(t, 'quiet turn');
    transcript.push({role: 'user', text: 'quiet turn', at: session.created_at});
    await t.go('board'); await t.go('chat');
    await t.page.locator('[data-stop]').waitFor({timeout: 4000});
    assert.ok(st.gets.filter(s => s === 'transcript ses-existing').length >= 2);
    assert.equal(await conv(t).getByText('quiet turn', {exact: true}).count(), 1);
    await ev(t, 'done', DONE('Final response.'));
    await conv(t).getByText('Final response.', {exact: true}).waitFor({timeout: 4000});
    assert.equal(await conv(t).getByText('quiet turn', {exact: true}).count(), 1);
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1);
  }},
  {...spec, name: 'chat-replay: the JSON fallback survives leaving Chat and returning before it settles', fn: async t => {
    H.fakeChat(t);
    const fake = controller(t.page, 'chat-replay');
    let release, calls = 0;
    const held = new Promise(resolve => { release = resolve; });
    await fake.route('POST /api/chat/stream', r => json(r, {error: 'no stream endpoint'}, 404));
    await fake.route('POST /api/chat', async r => { calls++; await held; return json(r, DONE('Legacy answer.', {thinking: ''})); });
    await chatOpen(t);
    await composer(t).fill('legacy message');
    await Promise.all([t.page.waitForRequest(r => r.url().endsWith('/api/chat')), composer(t).press('Enter')]);
    try {
      await t.go('board'); await t.go('chat');
      assert.equal(await t.page.getByRole('button', {name: 'Send', exact: true}).count(), 0);
    } finally { release(); }
    await conv(t).getByText('Legacy answer.', {exact: true}).waitFor({timeout: 4000});
    assert.equal(calls, 1);
  }},
  {...spec, name: 'chat-replay: a stream fetch that throws after acceptance keeps the draft, shows the outcome as unknown and never posts /api/chat again', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t);
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await t.page.evaluate(() => { window.__sse.drop = true; });
    await composer(t).fill('the message that may have landed');
    await t.page.getByRole('form', {name: 'Message composer'}).getByRole('button', {name: 'Send', exact: true}).click();
    const unknown = conv(t).locator('[data-chat-unknown]'); await unknown.waitFor();
    assert.match(await unknown.innerText(), /Outcome unknown/);
    assert.equal(await composer(t).inputValue(), 'the message that may have landed', 'the draft was dropped');
    assert.deepEqual(st.calls, [], 'the unknown outcome replayed the message');
    // The session check reads the controller again and never sends.
    await unknown.getByRole('button', {name: 'Check the session'}).click();
    await t.page.waitForTimeout(300);
    assert.deepEqual(st.calls, [], 'the session check sent the message');
  }},
  {...spec, name: 'chat-replay: a 405 from the stream route is a definitive unsupported route and still falls back to the JSON answer once', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t);
    await controller(t.page, 'chat-replay').route(['POST /api/chat/stream'], r => json(r, {error: 'no stream endpoint'}, 405));
    await chatOpen(t);
    await H.send(t, 'hello');
    await conv(t).getByText('hello', {exact: true}).first().waitFor();
    assert.equal(st.calls.length, 1, 'the 405 fallback must post the JSON answer exactly once');
    assert.equal(st.calls[0].input, 'hello');
  }},
  {...spec, name: 'chat-replay: a recorded turn keeps streaming across a round trip, Stop keeps working and no second POST is sent', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t);
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await ask(t, 'hello');
    await ev(t, 'session_started', {session_id: 'ses-live'});
    await ev(t, 'delta', 'Partial answer.');
    await t.go('board'); await t.go('chat');
    const a = conv(t).locator('.msg[data-role=assistant]').last();
    await a.waitFor();
    assert.equal(await a.getAttribute('data-streaming'), 'true', 'the round trip dropped the in-flight turn');
    await ev(t, 'delta', ' more.');
    await t.page.waitForFunction(() => (document.querySelector('[data-answer]')?.textContent ?? '').includes('Partial answer. more.'), null, {timeout: 4000});
    const stop = t.page.locator('[data-stop]');
    assert.ok(await stop.isVisible(), 'Stop is not available after re-entry');
    const stops = [];
    await controller(t.page, 'chat-replay').route(['POST /api/sessions/{session}/inject'], r => {
      stops.push([r.params.session, r.request().postDataJSON()]);
      return json(r, {id: 'inj-stop', session_id: r.params.session, kind: 'stop', text: '', state: 'delivered', created_at: '2026-12-01T10:00:00Z'}, 201);
    });
    await stop.click();
    await ev(t, 'done', DONE('Partial answer. more.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    await conv(t).locator('[data-stopped-note]').waitFor();
    assert.deepEqual(stops, [['ses-live', {kind: 'stop'}]]);
    assert.equal(await t.page.evaluate(() => window.__sse.aborted), 0, 'a controller stop must not abort the reader');
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1, 'the round trip replayed the message');
    assert.deepEqual(st.calls, [], 'the round trip posted /api/chat');
    await t.page.getByRole('button', {name: 'Send', exact: true}).waitFor();
  }},
  {...spec, name: 'chat-replay: a send whose response is still open reserves the chat key: re-entry adopts the pending turn and no second send leaves the page', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t);
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await t.page.evaluate(() => { window.__sse.hold = true; });
    await composer(t).fill('the reserved message');
    await t.page.getByRole('form', {name: 'Message composer'}).getByRole('button', {name: 'Send', exact: true}).click();
    await t.page.waitForTimeout(200); // the fetch is in flight; the response headers have not arrived
    await t.go('board'); await t.go('chat');
    await t.page.waitForTimeout(300);
    // Re-entry: the pending turn is adopted (Stop is shown, Send is gone), so a second send cannot leave.
    await t.page.locator('[data-stop]').waitFor({timeout: 4000});
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1, 're-entry let a second send through');
    await t.page.evaluate(() => window.__sse.release());
    await ev(t, 'session_started', {session_id: 'ses-hold'});
    await ev(t, 'delta', 'Held answer.');
    await ev(t, 'done', DONE('Held answer.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1, 'the completed held send replayed the message');
    assert.deepEqual(st.calls, [], 'a chat POST ran beside the held stream');
  }},
  {...spec, name: 'chat-replay: a session the controller records after re-entry binds the adopted stream: Stop injects into it and the next message continues it', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t);
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await ask(t, 'hello');
    await t.go('board'); await t.go('chat');
    await t.page.locator('[data-stop]').waitFor({timeout: 4000});
    // The session arrives only now, after the round trip: the adopted view must bind it, not snapshot emptiness.
    await ev(t, 'session_started', {session_id: 'ses-live'});
    await t.page.locator('[data-session-label][data-bound]').waitFor({timeout: 4000});
    const stops = [];
    await controller(t.page, 'chat-replay').route(['POST /api/sessions/{session}/inject'], r => {
      stops.push([r.params.session, r.request().postDataJSON()]);
      return json(r, {id: 'inj-stop', session_id: r.params.session, kind: 'stop', text: '', state: 'delivered', created_at: '2026-12-01T10:00:00Z'}, 201);
    });
    await t.page.locator('[data-stop]').click();
    await ev(t, 'done', DONE('Partial.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    assert.deepEqual(stops, [['ses-live', {kind: 'stop'}]], 'Stop did not inject into the session recorded after re-entry');
    // The next message continues the recorded session instead of forking a new one.
    await ask(t, 'again');
    await ev(t, 'done', DONE('Second answer.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    const calls = await t.page.evaluate(() => window.__sse.calls);
    assert.equal(calls.length, 2);
    assert.equal(calls[1].session_id, 'ses-live', 'the next message forked a new session');
    assert.equal(calls[1].record_session, undefined, 'the next message asked for a new recording');
    assert.deepEqual(st.calls, []);
  }},
  {...spec, name: 'chat-replay: Check the session reads the transcript of the session an auto-recorded turn made', viewports: ['desktop'], fn: async t => {
    const st = H.fakeChat(t, {transcript: {'ses-x': [
      {role: 'user', text: 'hello', at: '2026-12-01T10:00:00Z'},
      {role: 'assistant', text: 'The first answer.', at: '2026-12-01T10:00:01Z'}]}});
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await ask(t, 'hello');
    await ev(t, 'session_started', {session_id: 'ses-x'});
    await ev(t, 'done', DONE('The first answer.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    await t.page.evaluate(() => { window.__sse.drop = true; });
    await composer(t).fill('the second message');
    await t.page.getByRole('form', {name: 'Message composer'}).getByRole('button', {name: 'Send', exact: true}).click();
    const unknown = conv(t).locator('[data-chat-unknown]'); await unknown.waitFor();
    await unknown.getByRole('button', {name: 'Check the session'}).click();
    await t.page.waitForTimeout(500);
    assert.ok(st.gets.includes('transcript ses-x'), 'the session check never read the recorded session transcript');
    await conv(t).getByText('The first answer.').first().waitFor({timeout: 4000});
    assert.deepEqual(st.calls, [], 'the session check sent the message');
  }}
]);
