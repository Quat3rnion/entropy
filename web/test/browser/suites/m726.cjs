// M7.26: the streamed chat. POST /api/chat/stream is replaced in the page by a stream this test feeds one event at a time (window.__sse), so
// incremental rendering, thinking, tool rows, approvals, Stop and auto-scroll are checked step by step; approve and deny are mocked with
// page.route. Nothing reaches the controller's chat. The live test only opens Chat and reads.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm726');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

// Replace fetch('/api/chat/stream') with a ReadableStream the test controls. Every other request goes to the network (and page.route).
const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, aborted: 0, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.__sse.close = () => window.__sse.ctl.close();
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    if (window.__sse.refuse) return Promise.resolve(new Response(JSON.stringify({error: window.__sse.refuse}), {status: 400, headers: {'Content-Type': 'application/json'}}));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { window.__sse.aborted++; try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
const close = t => t.page.evaluate(() => window.__sse.close());
async function open(t) { await t.page.addInitScript(STREAM); H.fakeChat(t); await chatOpen(t); }
async function ask(t, text) {
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
// Before a screenshot: bring the conversation to the top of the page (at 360px the header and composer otherwise fill the frame).
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], ...extra});

module.exports = suite('m726', [
  {name: 'm726 stream: deltas render as they arrive with a caret, Markdown included; the model chip sits in the header row and never overlaps the text', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'hello');
    const calls = await t.page.evaluate(() => window.__sse.calls); assert.deepEqual(calls, [H.chatBody(t, {input: 'hello'})]);
    const a = asst(t); await a.waitFor(); assert.equal(await a.getAttribute('data-streaming'), 'true'); await a.locator('[data-waiting]').waitFor();
    assert.ok(await t.page.locator('[data-stop]').isVisible(), 'Stop is not shown while streaming'); assert.equal(await t.page.getByRole('button', {name: 'Send', exact: true}).count(), 0, 'Send is shown while streaming');
    await ev(t, 'delta', 'Hello **wor'); await a.locator('[data-answer]').waitFor(); assert.match(await a.locator('[data-answer]').innerText(), /Hello \*\*wor/);
    await a.locator('[data-caret]').waitFor();
    await ev(t, 'delta', 'ld**, here is a list:\n\n- one\n- two'); await a.locator('strong').waitFor(); assert.equal(await a.locator('strong').innerText(), 'world'); assert.equal(await a.locator('li').count(), 2);
    assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox', 'focus left the composer');
    await view(t); await t.shot(`m726-streaming-${t.vpName}.png`);
    await ev(t, 'done', DONE('Hello **world**, here is a list:\n\n- one\n- two')); await t.page.waitForFunction(() => !document.querySelector('.msg[data-role=assistant][data-streaming]'));
    assert.equal(await a.locator('[data-caret]').count(), 0); const chip = a.locator('[data-model]'); assert.equal(await chip.innerText(), 'model Halogen:halogen-v2-abliterated');
    const box = await chip.boundingBox(), body = await a.locator('.m-body').boundingBox(); assert.ok(box.y + box.height <= body.y + 1, `chip ${JSON.stringify(box)} overlaps body ${JSON.stringify(body)}`);
    assert.ok(box.x + box.width <= t.vp.width, 'chip leaves the viewport'); assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isVisible()); await noOverflow(t); await view(t); await t.shot(`m726-done-${t.vpName}.png`);
  }},
  {name: 'm726 thinking: the block is open and live while reasoning streams, collapses when the answer starts with its duration, and opens again by keyboard', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'think'); const a = asst(t); await a.waitFor();
    await ev(t, 'thinking', 'The user asks'); const th = a.locator('[data-thinking]'); await th.waitFor(); const btn = th.getByRole('button');
    assert.equal(await th.getAttribute('data-live'), 'true'); assert.equal(await btn.getAttribute('aria-expanded'), 'true'); assert.equal(await th.locator('[data-think-label]').innerText(), 'Thinking');
    await ev(t, 'thinking', ' a simple question.'); await t.page.waitForFunction(() => /simple question/.test(document.querySelector('.think-b')?.innerText ?? '')); await view(t); await t.shot('m726-thinking.png');
    await t.page.waitForTimeout(1100); await ev(t, 'delta', 'Four.');
    await t.page.waitForFunction(() => document.querySelector('[data-thinking] button')?.getAttribute('aria-expanded') === 'false');
    assert.ok(await th.locator('.think-b').isHidden(), 'the reasoning stays visible after the answer started'); assert.match(await th.locator('[data-think-label]').innerText(), /^Thought for (1|2)s$/);
    await btn.focus(); await t.page.keyboard.press('Enter'); assert.equal(await btn.getAttribute('aria-expanded'), 'true'); assert.ok(await th.locator('.think-b').isVisible());
    await t.page.keyboard.press('Space'); assert.equal(await btn.getAttribute('aria-expanded'), 'false');
    await ev(t, 'done', DONE('Four.', {thinking: 'The user asks a simple question.'})); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    assert.equal(await a.locator('[data-thinking]').count(), 1, 'done added a second thinking block'); await view(t); await t.shot('m726-thought.png');
  }},
  {name: 'm726 tools: each call is a row in order with the text, with a spinner until its result; it expands to arguments and result; error output and truncation are marked', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'inspect'); const a = asst(t); await a.waitFor();
    await ev(t, 'delta', 'Let me look.'); await ev(t, 'tool_call', {id: 'c1', name: 'board_inspect', arguments: {project: 'this', limit: 20}}); await ev(t, 'tool_call', {id: 'c2', name: 'read', arguments: {path: 'missing.rs'}});
    const r1 = a.locator('[data-tool-call=board_inspect]'), r2 = a.locator('[data-tool-call=read]'); await r2.waitFor();
    assert.equal(await r1.locator('.spin').count(), 1, 'no spinner while pending'); assert.match(await r1.locator('summary').innerText(), /List cards/); // M7.28: a summary, not the raw arguments
    await ev(t, 'tool_result', {id: 'c1', name: 'board_inspect', output: '5 cards in project:\n' + 'card '.repeat(50), truncated: true}); await ev(t, 'tool_result', {id: 'c2', name: 'read', output: 'error: No such file', truncated: false});
    await t.page.waitForFunction(() => !document.querySelector('[data-tool-call] .spin'));
    assert.equal(await r1.getAttribute('data-state'), 'done'); assert.equal(await r2.getAttribute('data-state'), 'error'); assert.equal(await r2.locator('.badge').getAttribute('data-tone'), 'bad');
    await ev(t, 'delta', 'There are 5 cards.'); await ev(t, 'done', DONE('There are 5 cards.', {tool_calls: ['board_inspect', 'read']})); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    const order = await a.locator('.m-body > *').evaluateAll(es => es.map(e => e.dataset.toolCall ? 'tool:' + e.dataset.toolCall : 'answer' in e.dataset ? 'text' : e.tagName.toLowerCase()).filter(x => x !== 'p'));
    assert.deepEqual(order, ['text', 'tool:board_inspect', 'tool:read', 'text']); assert.match(await a.locator('[data-answer]').first().innerText(), /Let me look\./); assert.match(await a.locator('[data-answer]').last().innerText(), /There are 5 cards\./);
    await r1.locator('summary').focus(); await t.page.keyboard.press('Enter'); await r1.locator('[data-tool-result]').waitFor(); await r1.locator('[data-raw-toggle]').click(); assert.match(await r1.locator('[data-raw-args]').innerText(), /"limit": 20/); assert.match(await r1.locator('[data-truncated]').innerText(), /4000 characters/);
    await r2.locator('summary').click(); assert.ok(await r2.locator('pre.tc-err').isVisible(), 'error output is not error-toned'); await noOverflow(t); await view(t); await t.shot(`m726-tools-${t.vpName}.png`);
  }},
  {name: 'm726 approval: decided calls collapse and keep details; an unanswered card says the run continued', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const posted = []; await fake(t.page).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => { posted.push([r.request().method() + ' ' + new URL(r.request().url()).pathname, r.request().postDataJSON()]); return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'}); }, {url: /\/api\/permissions\/approvals\/[^/]+\/(approve|deny)$/});
    await open(t); await ask(t, 'run it'); const a = asst(t); await a.waitFor();
    await ev(t, 'approval', {id: 'c1', name: 'bash', request_id: 'apr-1111', arguments: {command: 'ls -la'}, resources: [{command: 'ls -la'}], remember_options: ['once', 'session', 'project']}); await ev(t, 'approval', {id: 'c2', name: 'write_file', request_id: 'apr-2222', arguments: {path: 'a.txt'}});
    const c1 = a.locator('[data-chat-approval=apr-1111]'), c2 = a.locator('[data-chat-approval=apr-2222]'); await c2.waitFor();
    assert.match(await c1.innerText(), /Allow bash\?[\s\S]*Run ls -la/); await view(t); await t.shot(`m726-approval-${t.vpName}.png`);
    assert.match(await c1.getByRole('list', {name: 'Permission resources'}).innerText(), /command: ls -la/);
    const scope = c1.getByLabel('Approve for');
    await fake(t.page).json('GET /api/permissions/pending', [{id: 'apr-1111', agent: 'reviewer', tool: 'bash', state: 'pending',
      project: t.data.projectId, created_at: '2026-12-01T00:00:00Z', arguments_hash: 'sha256:aaaa1111', remember_options: ['once', 'session', 'project'], resources: [{command: 'ls -la'}]}]);
    assert.deepEqual(await scope.locator('option').allTextContents(), ['Once', 'This session', 'Always for this project']);
    await scope.selectOption('project');
    await c1.locator('[data-approve]').click();
    await c1.locator('[data-grant-text]').waitFor({timeout: 2500});
    assert.deepEqual(posted, [], 'opening the project grant must not approve');
    await c1.getByRole('button', {name: 'Cancel', exact: true}).click();
    assert.deepEqual(posted, []);
    await c1.locator('[data-approve]').click();
    await c1.locator('[data-grant-confirm-btn]').click();
    await c1.locator('[data-decision]').waitFor();
    assert.match(await c1.locator('[data-decision]').innerText(), /approved.*remembered/);
    assert.equal(await c1.getByLabel('Command', {exact: true}).isVisible(), false);
    await c1.locator('summary').press('Enter');
    await c1.getByLabel('Command', {exact: true}).waitFor();
    assert.equal(await c1.locator('[data-approve], [data-deny]').count(), 0);
    await c2.locator('[data-deny]').click(); await c2.locator('[data-decision]').waitFor(); assert.match(await c2.locator('[data-decision]').innerText(), /denied/);
    assert.deepEqual(posted, [['POST /api/permissions/approvals/apr-1111/approve', {remember: 'project'}], ['POST /api/permissions/approvals/apr-2222/deny', {}]]);
    await ev(t, 'approval', {id: 'c3', name: 'bash', request_id: 'apr-3333', arguments: {command: 'rm x'}}); await ev(t, 'done', DONE('The tool awaits approval.'));
    const c3 = a.locator('[data-chat-approval=apr-3333]'); await c3.locator('[data-orphan]').waitFor(); assert.match(await c3.locator('[data-orphan]').innerText(), /run continued without it/); assert.equal(await c1.locator('[data-orphan]').count(), 0);
    await noOverflow(t); await view(t); await t.shot(`m726-approval-done-${t.vpName}.png`);
  }},
  {name: 'm726 approval: a refused decision is an inline alert with the controller text and the buttons stay usable', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['POST /api/permissions/approvals/{id}/approve'], r => json(r, {error: 'approval apr-9 is already decided'}, 409));
    await open(t); await ask(t, 'x'); await ev(t, 'approval', {id: 'c', name: 'bash', request_id: 'apr-9', arguments: {}}); const c = asst(t).locator('[data-chat-approval=apr-9]'); await c.waitFor();
    await c.locator('[data-approve]').click(); const e = c.locator('[data-decision-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /already decided \(409\)/); assert.ok(!(await c.locator('[data-approve]').isDisabled()));
  }},
  {name: 'm726 stop: Stop aborts the fetch, keeps what arrived, marks the message stopped and the pending call stopped; Send comes back', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'long'); const a = asst(t); await a.waitFor();
    await ev(t, 'delta', 'Partial answer so far.'); await ev(t, 'tool_call', {id: 'c', name: 'grep', arguments: {q: 'x'}}); await a.locator('[data-tool-call=grep] .spin').waitFor();
    await t.page.locator('[data-stop]').click(); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    assert.equal(await t.page.evaluate(() => window.__sse.aborted), 1, 'the fetch was not aborted'); assert.equal(await a.getAttribute('data-stopped'), 'true');
    assert.equal(await a.locator('[data-stream-state=stopped]').innerText(), 'stopped'); assert.match(await a.locator('[data-answer]').innerText(), /Partial answer so far\./); assert.equal(await a.locator('[data-tool-call=grep]').getAttribute('data-state'), 'stopped');
    assert.match(await a.locator('[data-stopped-note]').innerText(), /Stopped by you/); assert.equal(await a.locator('[data-stream-error]').count(), 0, 'a stop is shown as an error');
    assert.ok(await t.page.getByRole('button', {name: 'Send', exact: true}).isVisible()); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox'); await view(t); await t.shot('m726-stopped.png');
  }},
  {name: 'm726 scroll: the list follows the stream at the bottom; scrolled up it stops following and shows Jump to latest, which returns and follows again', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'many lines'); await asst(t).waitFor();
    const gap = () => t.page.evaluate(() => { const c = document.querySelector('.chat'); return c.scrollHeight - c.scrollTop - c.clientHeight; });
    for (let i = 0; i < 40; i++) await ev(t, 'delta', `Line ${i} of a long answer.\n\n`); await t.page.waitForTimeout(250); assert.ok(await gap() <= 32, 'did not follow the stream: ' + await gap());
    await t.page.evaluate(() => { const c = document.querySelector('.chat'); c.scrollTop = 0; c.dispatchEvent(new Event('scroll')); }); const jump = t.page.locator('[data-jump-latest]'); await jump.waitFor();
    for (let i = 40; i < 60; i++) await ev(t, 'delta', `Line ${i} of a long answer.\n\n`); await t.page.waitForTimeout(250);
    assert.equal(await t.page.evaluate(() => document.querySelector('.chat').scrollTop), 0, 'the list moved while the operator read above'); await noOverflow(t); await view(t); await t.shot(`m726-jump-${t.vpName}.png`);
    await jump.focus(); await t.page.keyboard.press('Enter'); await jump.waitFor({state: 'detached'}); assert.ok(await gap() <= 32);
    await ev(t, 'delta', 'More.\n\n'.repeat(20)); await t.page.waitForTimeout(250); assert.ok(await gap() <= 32, 'did not follow again after Jump to latest'); await ev(t, 'done', DONE('done'));
  }},
  {name: 'm726 markdown: code blocks carry the language and a keyboard Copy button; a wide table scrolls inside its own box at 360px', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.context().grantPermissions(['clipboard-read', 'clipboard-write']).catch(() => {});
    await open(t); await ask(t, 'code'); const md = '```rust\nfn main() { println!("hi"); }\n```\n\n| ' + Array.from({length: 12}, (_, i) => 'column' + i).join(' | ') + ' |\n|' + '---|'.repeat(12) + '\n| ' + Array.from({length: 12}, () => 'value').join(' | ') + ' |';
    await ev(t, 'delta', md); await ev(t, 'done', DONE(md)); const a = asst(t); const bar = a.locator('.md-code-bar'); await bar.waitFor();
    assert.equal(await bar.locator('.md-code-lang').innerText(), 'rust'); const copy = bar.getByRole('button', {name: 'Copy rust code'}); await copy.focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => /Copied|Copy failed/.test(document.querySelector('.md-copy')?.textContent ?? ''));
    if ((await copy.innerText()) === 'Copied') assert.equal(await t.page.evaluate(() => navigator.clipboard.readText()), 'fn main() { println!("hi"); }');
    const tb = await a.locator('.md table').evaluate(e => ({sw: e.scrollWidth, cw: e.clientWidth, right: e.getBoundingClientRect().right})); assert.ok(tb.right <= t.vp.width + 0.5, JSON.stringify(tb));
    if (t.vpName === 'mobile') assert.ok(tb.sw > tb.cw, 'the table is not its own scroller'); await noOverflow(t); await view(t); await t.shot(`m726-markdown-${t.vpName}.png`);
  }},
  {name: 'm726 errors: Model busy keeps its warning-toned message in the turn, a stream error event is an alert inside the assistant message, and a refused stream keeps the text', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'busy'); const msg = 'provider Local (prv-1) is at its concurrency limit (2); the request was not started';
    await ev(t, 'done', {text: 'Model busy: ' + msg, error: msg, actions: [], commands: [], skills: [], tool_calls: []}); const b = t.page.locator('[data-model-busy]'); await b.waitFor();
    assert.ok(await b.locator('[data-chat-busy]').evaluate(e => e.classList.contains('warn')), 'busy is not warning-toned'); assert.match(await b.innerText(), /Model busy\./);
    await ask(t, 'broken'); await ev(t, 'delta', 'Half'); await ev(t, 'error', 'upstream closed the connection'); const e = asst(t).locator('[data-stream-error]'); await e.waitFor();
    assert.equal(await e.getAttribute('role'), 'alert'); assert.match(await e.innerText(), /upstream closed the connection/); assert.match(await asst(t).locator('[data-answer]').innerText(), /Half/);
    await t.page.evaluate(() => { window.__sse.refuse = 'project prj-x does not exist'; }); await composer(t).fill('refused'); await t.page.keyboard.press('Enter'); const r = conv(t).locator('[data-chat-error]'); await r.waitFor();
    assert.match(await r.innerText(), /refused this message: \/chat\/stream: project prj-x does not exist/); assert.equal(await composer(t).inputValue(), 'refused', 'a refused message was dropped from the composer');
    await noOverflow(t); await view(t); await t.shot(`m726-errors-${t.vpName}.png`);
  }},
  {name: 'm726 at 360px: a long model name, long arguments and a long answer fit with no sideways scroll; the chip wraps in the header', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'wide'); const W = 'W'.repeat(300);
    await ev(t, 'thinking', W); await ev(t, 'tool_call', {id: 'c', name: 'read', arguments: {path: W}}); await ev(t, 'tool_result', {id: 'c', name: 'read', output: W}); await ev(t, 'approval', {id: 'd', name: 'bash', request_id: 'apr-w', arguments: {command: W}});
    await ev(t, 'delta', W); await ev(t, 'done', DONE(W, {model: 'Halogen:' + 'very-long-model-name-'.repeat(6)})); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    const a = asst(t); await a.locator('[data-tool-call] summary').click(); await a.locator('[data-thinking] button').click(); await noOverflow(t);
    const m = await t.page.evaluate(() => { const c = document.querySelector('.chat'); return {w: c.scrollWidth - c.clientWidth, chip: document.querySelector('.msg[data-role=assistant] [data-model]').getBoundingClientRect().right}; });
    assert.ok(m.w <= 1 && m.chip <= 361, JSON.stringify(m)); await view(t); await t.shot('m726-360-wide.png');
  }},
  {name: 'm726 live read-only: Chat opens on the live controller with the composer, model select and conversation; nothing is sent', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const sent = []; t.page.on('request', r => { if (r.method() !== 'GET' && r.url().includes('/api/')) sent.push(r.method() + ' ' + r.url()); });
    await chatOpen(t); await conv(t).waitFor(); await t.page.getByRole('button', {name: /^Model: /}).waitFor(); await t.page.locator('[data-model-select]').waitFor({state: 'attached'}); assert.ok(await composer(t).isVisible());
    assert.equal(await t.page.locator('[data-stop]').count(), 0); assert.deepEqual(sent, [], 'the page wrote to the controller'); await noOverflow(t); await view(t); await t.shot(`m726-live-${t.vpName}.png`);
  }}
]);
