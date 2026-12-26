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
  {...spec, name: 'Chat ACP: reopen while the agent is starting without provider fallback', viewports: ['desktop', 'mobile'], fn: async t => {
    const id = 'ses-starting', session = {...H.SESS(id, 'Starting agent', 'running'), agent: 'external'};
    const chat = H.fakeChat(t, {sessions: [session], transcript: {
      [id]: [{at: session.created_at, role: 'acp_starting', text: '{"agent":"external","resume":false}'}]
    }});
    await chatOpen(t);
    await H.pick(t, 'Record in session', /Starting agent/);
    await t.page.getByText(/Following the ACP session/).waitFor();
    assert.doesNotMatch(await conv(t).innerText(), /"resume":false/);
    assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isDisabled());
    assert.deepEqual(chat.calls, []);
  }},
  {...spec, name: 'Chat ACP: sign-in is mandatory, even when ordinary Chat is open', viewports: ['desktop'], fn: async t => {
    const F = controller(t.page, 'chat-replay');
    await F.json('GET /api/board/meta', {project: t.data.projectId, total: 0, cards: {}});
    H.fakeChat(t);
    await chatOpen(t);
    await H.modelPop(t); await t.page.locator('[data-model-pop]').getByText('ACP agent', {exact: true}).first().click();
    await t.page.getByText(/Sign in as an Operator or higher for ACP prompts/).waitFor();
    assert.ok(await t.combo('ACP agent').isDisabled());
  }},
  {...spec, name: 'Chat ACP: explicit model, no fallback, follow the accepted session and respect resume support', viewports: ['desktop', 'mobile'], fn: async t => {
    const {page} = t, F = controller(page, 'chat-replay'), id = 'ses-acp', at = '2026-12-01T10:00:00Z';
    const sessions = [], transcript = [], prompts = [], agent = 'external';
    const chat = H.fakeChat(t, {sessions, transcript: {[id]: transcript}});
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.operator.hints;
    const models = '/api/projects/{project}/acp/models';
    await F.json('GET /api/board/meta', {project: t.data.projectId, total: 0, cards: {}});
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'op', name: 'Operator', role: 'operator'}, route_hints: hints});
    await F.json('GET /api/acp/agents', [{name: agent, command: 'example', args: [], env_names: []}]);
    await F.json('GET /api/projects/{project}/profiles', {profiles: [
      {id: 'general', name: 'General', skill_ids: []}, {id: 'audit', name: 'Auditor', skill_ids: []}
    ], schedules: []});
    await F.route(`POST ${models}`, r => {
      assert.deepEqual(r.request().postDataJSON(), {agent, profile_id: 'audit'});
      return json(r, {models: [{id: 'deep', name: 'Detailed'}], current_model_id: null});
    });
    await F.route('POST /api/projects/{project}/acp/prompt', r => {
      assert.equal(r.params.project, t.data.projectId);
      prompts.push(r.request().postDataJSON());
      if (prompts.length === 1) return json(r, {error: 'Agent unavailable'}, 400);
      if (prompts.length === 3) return json(r, {error: 'Connection lost'}, 502);
      sessions[0] = {...H.SESS(id, 'Check changes', 'running'), agent, profile_id: 'audit'};
      transcript.push({role: 'acp_session', at, text: JSON.stringify({load_session: prompts.length === 2})});
      return json(r, {session_id: id}, 202);
    });
    await chatOpen(t);
    await t.shot(`chat-acp-${t.vpName}.png`);
    const btn = name => page.getByRole('button', {name, exact: true});
    await H.pick(t, 'Chat profile', /Auditor/);
    await page.getByRole('button', {name: /^Model: /}).press('Enter', {timeout: 2000});
    await page.locator('.c-acp > summary').press('Enter');
    await H.pick(t, 'ACP agent', /external/);
    assert.match(await page.locator('[data-composer-line]').innerText(), /^ACP: external/, 'the line does not name the agent');
    await btn('Load models').press('Enter');
    const model = page.getByRole('combobox', {name: 'ACP model'});
    await model.fill('Detailed');
    await model.press('Enter');
    await t.shot(`chat-picker-${t.vpName}.png`);
    await page.keyboard.press('Escape');
    const box = page.locator('form.composer textarea');
    await box.evaluate(el => {
      const d = new DataTransfer();
      d.items.add(new File(['text'], 'notes.txt', {type: 'text/plain'}));
      el.dispatchEvent(new ClipboardEvent('paste', {clipboardData: d, bubbles: true, cancelable: true}));
    });
    await page.getByText(/No file was uploaded/).waitFor();
    assert.equal(await btn('Attach or reference').count(), 0);
    await box.fill('/undo');
    await box.press('Enter');
    await page.getByText(/Agent unavailable/).first().waitFor();
    assert.equal(await box.inputValue(), '/undo');
    assert.deepEqual(prompts, [{agent, prompt: '/undo', model_id: 'deep', profile_id: 'audit'}]);
    await box.press('Enter');
    await page.getByText('session running').waitFor();
    transcript.push({role: 'assistant', at, text: 'Checks finished.'});
    sessions[0].status = 'completed';
    await conv(t).getByText('Checks finished.').waitFor({timeout: 7000});
    assert.doesNotMatch(await conv(t).innerText(), /load_session/);
    await box.fill('Continue');
    await box.press('Enter');
    await page.getByText(/Outcome unknown/).first().waitFor();
    assert.equal(await box.inputValue(), 'Continue');
    assert.deepEqual(prompts[2], {agent, prompt: 'Continue', session_id: id});
    await t.shot(`chat-unknown-${t.vpName}.png`);
    await box.press('Enter');
    await page.getByText('session running').waitFor();
    sessions[0].status = 'completed';
    await page.getByText(/does not support continuation/).waitFor({timeout: 7000});
    assert.ok(await btn('Send').isDisabled());
    assert.equal(prompts.length, 4);
    assert.deepEqual(chat.calls, []);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`chat-follow-${t.vpName}.png`);
    await H.sessionPop(t);
    await btn('New chat').click();
    await H.send(t, 'Regular Chat');
    assert.equal(chat.calls.length, 1);
    assert.equal(chat.calls[0].input, 'Regular Chat');
    assert.equal(prompts.length, 4);
  }},
  {...spec, name: 'Chat ACP: a late acceptance cannot replace another session or its draft', viewports: ['desktop'], fn: async t => {
    const {page} = t, F = controller(page, 'chat-replay'), id = 'ses-before', agent = 'external';
    const session = {...H.SESS(id, 'ACP discussion', 'completed'), agent};
    const chat = H.fakeChat(t, {sessions: [session, H.SESS('ses-other', 'Other chat')], transcript: {
      [id]: [{at: session.created_at, role: 'acp_session', text: '{"load_session":true}'}]
    }});
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.operator.hints;
    await F.json('GET /api/board/meta', {project: t.data.projectId, total: 0, cards: {}});
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'op', name: 'Operator', role: 'operator'}, route_hints: hints});
    let release;
    const delayed = new Promise(resolve => release = resolve), prompts = [];
    await F.route('POST /api/projects/{project}/acp/prompt', async r => {
      prompts.push(r.request().postDataJSON());
      await delayed;
      return json(r, {session_id: id}, 202);
    });
    await chatOpen(t);
    await H.pick(t, 'Record in session', /ACP discussion/);
    const box = page.locator('form.composer textarea');
    await box.fill('Continue');
    const sent = page.waitForRequest(r => r.url().endsWith('/acp/prompt'));
    await box.press('Enter');
    await sent;
    await box.press('Enter');
    await H.pick(t, 'Record in session', /Other chat/);
    await box.fill('New draft');
    release();
    await page.getByRole('button', {name: 'Send', exact: true}).waitFor();
    assert.equal(await composer(t).inputValue(), 'New draft');
    assert.equal(await page.locator('[data-session-label]').innerText(), 'Other chat');
    assert.deepEqual(prompts, [{agent, prompt: 'Continue', session_id: id}]);
    assert.deepEqual(chat.calls, []);
  }},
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
,
  // ---- 2.10 and 2.11 (t_c6c0edb9): reading position, approval clearance, interrupted text and file intent ----
  ...[570, 800].map(height => ({...spec, viewports: ['mobile'], name: `chat-intent: at 360x${height} a late approval stays readable and actionable while reading; new output never moves the list and Jump to latest covers nothing`, fn: async t => {
    await t.page.setViewportSize({width: 360, height});
    const denied = [];
    await controller(t.page, 'chat-replay').route(['POST /api/permissions/approvals/{id}/deny'], r => { denied.push(r.params.id); return json(r, {id: r.params.id, state: 'denied'}); });
    const session = H.SESS('ses-read', 'Reading review', 'running');
    const st = H.fakeChat(t, {sessions: [session], transcript: {[session.id]: []}});
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await H.pick(t, 'Record in session', /Reading review/);
    await conv(t).getByText('The transcript is empty.').waitFor();
    await ask(t, 'long run');
    for (let i = 0; i < 30; i++) await ev(t, 'delta', `Line ${i} of a long answer.\n\n`);
    await t.page.waitForTimeout(250);
    // The operator reads from the top. A late approval and more output arrive below.
    await conv(t).evaluate(e => { e.scrollTop = 0; e.dispatchEvent(new Event('scroll')); });
    const jump = t.page.locator('[data-jump-latest]'); await jump.waitFor();
    await ev(t, 'approval', {id: 'c-late', name: 'bash', request_id: 'apr-late', arguments: {command: 'make deploy'}, resources: [{command: 'make deploy'}]});
    for (let i = 0; i < 4; i++) await ev(t, 'delta', `After the approval ${i}.\n\n`);
    await t.page.waitForTimeout(300);
    assert.equal(await conv(t).evaluate(e => e.scrollTop), 0, 'new output moved the list while the operator read above');
    assert.match(await t.page.locator('[data-jump-unseen]').innerText(), /New output below/);
    // Jump to latest has its own space: it never lies over the transcript.
    const overlap = await t.page.evaluate(() => { const a = document.querySelector('.chat').getBoundingClientRect(), b = document.querySelector('[data-jump-latest]').getBoundingClientRect();
      return Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)) * Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top)); });
    assert.equal(overlap, 0, 'Jump to latest covers the transcript');
    // Sweep reading positions with the approval near the bottom edge: every visible point of it must be hit-testable.
    const bad = [];
    for (const k of [0, 16, 32, 48, 64, 96]) {
      bad.push(...await conv(t).evaluate((list, k) => {
        const card = list.querySelector('[data-chat-approval=apr-late]');
        list.scrollTop += card.getBoundingClientRect().bottom - (list.getBoundingClientRect().bottom - k);
        list.dispatchEvent(new Event('scroll'));
        const lr = list.getBoundingClientRect(), out = [];
        for (const el of card.querySelectorAll('button, p, b, code, li')) {
          const r = el.getBoundingClientRect();
          for (const [fx, fy] of [[0.1, 0.5], [0.5, 0.5], [0.9, 0.5]]) {
            const x = r.left + r.width * fx, y = r.top + r.height * fy;
            if (!r.width || y < lr.top + 1 || y > lr.bottom - 1 || y > innerHeight - 1) continue;
            const hit = document.elementFromPoint(x, y);
            if (hit && !card.contains(hit)) out.push(`${k}: ${el.tagName} covered by ${hit.className || hit.tagName}`);
          }
        }
        return out;
      }, k));
    }
    assert.deepEqual(bad, [], 'the approval is covered while reading');
    const card = conv(t).locator('[data-chat-approval=apr-late]');
    await card.scrollIntoViewIfNeeded();
    await t.shot(`chat-approval-reading-360x${height}.png`);
    // The draft controls stay visible beside the run, and the decision is one tap.
    await composer(t).fill('draft while reading');
    await H.draftSaved(t, 3000);
    // A short phone scrolls the page to the composer (the console keeps a readable transcript); then the box with its line,
    // Stop and the Jump control are visible together, clear of the sticky header and the footer.
    await t.page.locator('form.composer').evaluate(f => f.scrollIntoView({block: 'end'}));
    const fit = await t.page.evaluate(() => { const foot = document.querySelector('.foot')?.getBoundingClientRect().top ?? innerHeight, top = document.querySelector('.topbar')?.getBoundingClientRect().bottom ?? 0;
      return ['[data-composer-toolbar]', '[data-stop]', '[data-jump-latest]'].map(s => { const r = document.querySelector(s)?.getBoundingClientRect(); return r ? r.bottom <= foot + 1 && r.top >= top - 1 : false; }); });
    await t.shot(`chat-draft-reading-360x${height}.png`);
    assert.deepEqual(fit, [true, true, true], 'the composer, Stop or Jump to latest is outside the visible page');
    assert.ok(await conv(t).evaluate(e => e.clientHeight) >= 80, 'the transcript lost its readable minimum');
    await card.locator('[data-deny]').click();
    await card.locator('[data-decision]').waitFor();
    assert.deepEqual(denied, ['apr-late']);
    // Back to reading: the control returns, and the keyboard reaches it.
    await conv(t).evaluate(e => { e.scrollTop = 0; e.dispatchEvent(new Event('scroll')); }); await jump.waitFor();
    assert.equal(await t.page.getByRole('button', {name: /^Jump to latest/}).count(), 1, 'the short phone label changed the accessible name');
    await jump.focus(); await t.page.keyboard.press('Enter'); await jump.waitFor({state: 'detached'});
    assert.ok(await conv(t).evaluate(e => e.scrollHeight - e.scrollTop - e.clientHeight <= 32));
    await ev(t, 'done', DONE('Finished.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1);
    assert.deepEqual(st.calls, []);
    await H.noOverflow(t);
  }})),
  {...spec, name: 'chat-intent: an interrupted reply offers the sent text back without sending it, never over a newer draft', viewports: ['desktop', 'mobile'], fn: async t => {
    const st = H.fakeChat(t);
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await ask(t, 'the interrupted question');
    await ev(t, 'delta', 'Partial.');
    await t.page.evaluate(() => window.__sse.ctl.error(new TypeError('network changed')));
    const first = conv(t).locator('.turn').last();
    await first.locator('[data-stream-error]').waitFor();
    const restore = first.getByRole('button', {name: 'Put the message back'});
    await restore.waitFor({timeout: 3000});
    assert.equal(await composer(t).inputValue(), '');
    await composer(t).fill('a newer draft');
    await restore.click();
    const note = first.locator('[data-restore-note]'); await note.waitFor();
    assert.match(await note.innerText(), /newer text/);
    assert.equal(await composer(t).inputValue(), 'a newer draft', 'the restore overwrote a newer draft');
    await composer(t).fill('');
    await restore.focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]')?.value === 'the interrupted question', null, {timeout: 2000});
    assert.match(await note.innerText(), /not sent/);
    assert.equal(await t.page.evaluate(() => document.activeElement?.getAttribute('role')), 'combobox');
    await t.page.waitForTimeout(300);
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1, 'the restore sent the message');
    assert.equal(await t.page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes('interrupted question')), false, 'the prompt went to browser storage');
    await H.noOverflow(t); await t.shot(`chat-restore-text-${t.vpName}.png`);
    // A Stop also ends the turn without an answer. Only an explicit Send leaves again.
    await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => window.__sse.calls.length === 2 && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 4000});
    await t.page.locator('[data-stop]').click();
    const second = conv(t).locator('.turn').last();
    await second.locator('[data-stopped-note]').waitFor();
    await second.getByRole('button', {name: 'Put the message back'}).waitFor();
    // A completed turn offers nothing.
    await ask(t, 'answered');
    await ev(t, 'done', DONE('Answered.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 4000});
    assert.equal(await conv(t).locator('.turn').last().getByRole('button', {name: 'Put the message back'}).count(), 0);
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 3);
    assert.deepEqual(st.calls, []);
  }},
  {...spec, name: 'chat-intent: a file pasted or dropped before recording waits in memory for explicit confirmation; Cancel and a failed start send nothing', viewports: ['desktop', 'mobile'], fn: async t => {
    const rows = [], st = H.fakeChat(t, {sessions: rows}), fx = {posts: [], made: 0, fail: true, list: []};
    const fc = controller(t.page, 'chat-replay');
    await fc.route(['POST /api/sessions'], r => {
      fx.made++;
      if (fx.fail) return json(r, {error: 'session store is busy'}, 503);
      const row = {...H.SESS('ses-held', 'Operator chat'), project: t.data.projectId}; rows.push(row); return json(r, row, 201);
    });
    await fc.route(['GET /api/chat/attachments', 'POST /api/chat/attachments'], r => {
      if (r.request().method() === 'GET') return json(r, fx.list.filter(x => x.session_id === new URL(r.request().url()).searchParams.get('session')));
      const body = r.request().postDataJSON(); fx.posts.push(body);
      const rec = {id: 'att-held-' + fx.posts.length, session_id: body.session_id, name: body.name, mime: body.mime, size: Buffer.from(body.data, 'base64').length, sha256: 'c'.repeat(64), path: `/state/attachments/${body.session_id}/att-held`, created_at: new Date().toISOString()};
      fx.list.push(rec); return json(r, rec, 201);
    });
    await chatOpen(t);
    await composer(t).fill('look at this');
    await composer(t).evaluate(el => { const d = new DataTransfer(); d.items.add(new File(['held bytes'], 'notes.txt', {type: 'text/plain'})); el.dispatchEvent(new ClipboardEvent('paste', {clipboardData: d, bubbles: true, cancelable: true})); });
    const held = t.page.locator('[data-held-files]'); await held.waitFor({timeout: 3000});
    assert.match(await held.innerText(), /notes\.txt/);
    assert.equal(fx.made + fx.posts.length, 0, 'a held file started a session or an upload');
    await held.getByRole('button', {name: 'Cancel', exact: true}).focus(); await t.page.keyboard.press('Enter');
    await held.waitFor({state: 'detached'});
    assert.equal(await composer(t).inputValue(), 'look at this');
    await t.page.waitForTimeout(250);
    assert.equal(fx.made + fx.posts.length, 0, 'Cancel sent something');
    await t.page.locator('form.composer').evaluate(f => { const d = new DataTransfer(); d.items.add(new File(['held bytes'], 'drop.txt', {type: 'text/plain'})); f.dispatchEvent(new DragEvent('drop', {dataTransfer: d, bubbles: true, cancelable: true})); });
    await held.waitFor();
    await H.noOverflow(t); await t.shot(`chat-held-file-${t.vpName}.png`);
    const confirm = held.getByRole('button', {name: 'Start a session and attach'});
    await confirm.focus(); await t.page.keyboard.press('Enter');
    await held.locator('[role=alert]').waitFor();
    await t.page.waitForTimeout(300);
    assert.equal(fx.made, 1); assert.equal(fx.posts.length, 0, 'a failed start uploaded the file');
    fx.fail = false;
    await confirm.click();
    await t.page.locator('[data-chip="drop.txt"]').waitFor({timeout: 4000});
    await held.waitFor({state: 'detached'});
    assert.equal(fx.made, 2);
    assert.deepEqual(fx.posts.map(p => [p.session_id, p.name, p.data]), [['ses-held', 'drop.txt', Buffer.from('held bytes').toString('base64')]]);
    assert.match(await composer(t).inputValue(), /^look at this/);
    assert.equal(await t.page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes('held bytes')), false);
    assert.deepEqual(st.calls, [], 'a held file sent a message');
  }},
  // t_1972ca29: a recorded turn whose stream breaks must not take the approval it missed with it: the transcript is
  // read again so the pending approval stays actionable, the run guidance survives, the follow-up queues by injection
  // and the next message continues the same session.
  {...spec, name: 'Chat disconnected approval', viewports: ['mobile'], fn: async t => {
    const id = 'ses-disc', at = '2026-12-01T10:00:00Z';
    const session = H.SESS(id, 'Disconnected run', 'running');
    const transcript = [{role: 'user', text: 'run the deploy', at}];
    const st = H.fakeChat(t, {sessions: [session], transcript: {[id]: transcript}});
    const injects = [];
    await controller(t.page, 'chat-replay').route(['POST /api/sessions/{session}/inject'], r => {
      const body = r.request().postDataJSON();
      injects.push([r.params.session, body]);
      return json(r, {id: 'inj-disc-' + injects.length, session_id: r.params.session, kind: body.kind, text: body.text, state: 'delivered', created_at: at}, 201);
    });
    await t.page.addInitScript(STREAM);
    await chatOpen(t);
    await ask(t, 'run the deploy');
    await ev(t, 'session_started', {session_id: id});
    await ev(t, 'delta', 'Checking the deployment.');
    await t.page.locator('[data-session-label][data-bound]').waitFor({timeout: 8000});
    // The controller recorded the approval before the stream broke; the page never saw the frame.
    transcript.push({at, role: 'tool_approval', text: JSON.stringify({request_id: 'apr-disc', name: 'bash', arguments: {command: 'make deploy'}, resources: [{command: 'make deploy'}], state: 'pending'})});
    await t.page.evaluate(() => window.__sse.ctl.error(new TypeError('Error in input stream')));
    const card = conv(t).locator('[data-chat-approval=apr-disc]');
    await card.waitFor({timeout: 8000});
    assert.ok(await card.locator('[data-approve]').isVisible(), 'the missed approval is not actionable');
    assert.ok(await card.locator('[data-deny]').isVisible(), 'the missed approval cannot be denied');
    await conv(t).getByText('Checking the deployment.', {exact: true}).waitFor({timeout: 2000});
    await t.page.waitForFunction(() => {
      const list = document.querySelector('.chat'), button = list.querySelector('[data-approve]');
      return button && button.getBoundingClientRect().bottom <= list.getBoundingClientRect().bottom;
    }, null, {timeout: 2000});
    await t.shot(`chat-disconnect-approval-${t.vpName}.png`);
    // The run guidance survives the disconnect: Queue and Stop stay reachable, and the follow-up leaves once by injection.
    const queue = t.page.locator('[data-queue]'), stop = t.page.locator('[data-stop]');
    await stop.waitFor({timeout: 8000}); assert.equal(await queue.count(), 0, 'Queue shows without a text');
    await composer(t).fill('check the logs after it finishes'); await queue.waitFor();
    assert.ok(await queue.isEnabled(), 'Queue is disabled while the run is live');
    assert.ok(await stop.isEnabled(), 'Stop is disabled while the run is live');
    await queue.click();
    await t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]')?.value === '');
    assert.deepEqual(injects, [[id, {kind: 'queue', text: 'check the logs after it finishes'}]], 'the follow-up was not queued exactly once');
    assert.equal(await t.page.evaluate(() => window.__sse.calls.length), 1, 'the queue resent the chat');
    assert.deepEqual(st.calls, [], 'the queue posted /api/chat');
    // The run ends: the session is completed and its transcript resolved, and the next message still continues it.
    session.status = 'completed';
    transcript.find(e => e.role === 'tool_approval').text = JSON.stringify({request_id: 'apr-disc', name: 'bash', arguments: {command: 'make deploy'}, state: 'approved'});
    transcript.push({at, role: 'assistant', text: 'Deploy finished.'});
    await conv(t).getByText('Deploy finished.', {exact: true}).waitFor({timeout: 8000});
    await H.send(t, 'Continue with the report');
    await ev(t, 'done', DONE('Report ready.'));
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'), null, {timeout: 8000});
    await conv(t).getByText('Report ready.').waitFor({timeout: 8000});
    const calls = await t.page.evaluate(() => window.__sse.calls);
    assert.equal(calls.length, 2, 'the follow-up forked a new chat turn');
    assert.equal(calls[1].session_id, id, 'the next message forked a new session');
    assert.equal(calls[1].record_session, undefined, 'the next message asked for a new recording');
    assert.deepEqual(st.calls, [], 'the chat posted /api/chat');
    await H.noOverflow(t);
  }}
]);
