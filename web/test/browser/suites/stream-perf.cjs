// 3.07 (audit 10caff9): a long, tool-heavy streamed turn in Chat and in a card's live run. The chat stream and the card run-stream are
// replaced in the page by streams that this suite feeds (window.__sse, as in m726), so nothing reaches a model. Writes are mocked.
// Each test checks what must survive the stream (every tool row, the final text, one approval decision, no second chat request) and
// counts the work that a long stream repeats: image remounts in a streamed answer, spend reads from the context meter, DOM churn in
// finished tool rows, main-thread CPU, frames and long tasks. Set STREAM_REPORT=<file.jsonl> to append the measurements.
const fs = require('node:fs');
const zlib = require('node:zlib');
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'stream-perf');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const ROUNDS = 40, TAIL = 80, GAP = 4, SID = 'ses-streamperf', IMG_ID = 'att-streamperf';
const REPORT = process.env.STREAM_REPORT || '';
function emit(label, obj) {
  const line = JSON.stringify({label, ...obj});
  console.log('# stream-perf ' + line);
  if (REPORT) fs.appendFileSync(REPORT, line + '\n');
}

function png(w, h) {
  const crc = (type, data) => { const b = Buffer.alloc(4); b.writeUInt32BE(zlib.crc32(Buffer.concat([Buffer.from(type), data])) >>> 0); return b; };
  const chunk = (type, data) => { const len = Buffer.alloc(4); len.writeUInt32BE(data.length); return Buffer.concat([len, Buffer.from(type), data, crc(type, data)]); };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  const raw = Buffer.alloc((w * 3 + 1) * h); for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) { const o = y * (w * 3 + 1) + 1 + x * 3; raw[o] = x & 255; raw[o + 1] = y & 255; raw[o + 2] = 160; }
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}
const IMG = png(400, 220);

// In the page: fetch of the chat stream or a card run-stream returns a stream this suite feeds. play() sends a list of events with a
// small gap, so several events land in one animation frame as in a fast real stream. Frames, long tasks and DOM insertions are recorded.
const INIT = () => {
  const real = window.fetch.bind(window);
  const s = window.__sse = {calls: [], runs: 0, ctl: null, enc: new TextEncoder()};
  s.send = (name, data) => s.ctl.enqueue(s.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  s.play = async (events, gap) => { for (const [n, d] of events) { s.send(n, d); if (gap) await new Promise(r => setTimeout(r, gap)); } };
  window.fetch = (url, opts = {}) => {
    const u = String(url);
    if (u.endsWith('/api/chat/stream')) s.calls.push(JSON.parse(opts.body));
    else if (u.endsWith('/run-stream')) s.runs++;
    else return real(url, opts);
    const body = new ReadableStream({start(c) { s.ctl = c; }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
  const m = window.__perf = {frames: [], tasks: [], imgMounts: 0, stop: false, seen: new WeakSet()};
  // A remount makes a new [data-chat-img] element; count each distinct element, sampled after every DOM change and every frame.
  const scan = () => { for (const e of document.querySelectorAll('[data-chat-img]')) if (!m.seen.has(e)) { m.seen.add(e); m.imgMounts++; } };
  new PerformanceObserver(l => { for (const e of l.getEntries()) m.tasks.push({start: e.startTime, dur: e.duration}); }).observe({entryTypes: ['longtask']});
  const loop = t => { if (m.stop) return; m.frames.push(t); scan(); requestAnimationFrame(loop); };
  requestAnimationFrame(loop);
  new MutationObserver(scan).observe(document, {childList: true, subtree: true});
};

const lines = i => Array.from({length: 40}, (_, k) => `${String(k + 1).padStart(6)}\tlet value_${i}_${k} = compute(${k}); // line ${k + 1} of file ${i}`).join('\n') + '\n';
function rounds(from, to) {
  const ev = [];
  for (let i = from; i < to; i++) {
    ev.push(['delta', `Step ${i}: `], ['delta', `reading src/f${i}.rs `], ['delta', 'for the change.\n\n']);
    ev.push(['tool_call', {id: `c${i}`, name: 'read', arguments: {path: `src/f${i}.rs`}}]);
    ev.push(['tool_result', {id: `c${i}`, name: 'read', output: lines(i), truncated: false}]);
    ev.push(['context', {tokens: 2000 + i * 600, window: 200000, estimated: false, compactions: 0}]);
  }
  return ev;
}
const TAIL_HEAD = `Here is the chart:\n\n![Weekly chart](attachment:${IMG_ID})\n\n`;
const tailWords = Array.from({length: TAIL}, (_, j) => `word${j} `);
const FINAL = TAIL_HEAD + tailWords.join('');
const tail = () => [['delta', TAIL_HEAD], ...tailWords.map(w => ['delta', w])];

const AT = '2026-12-01T00:00:00Z';
const REC = {id: IMG_ID, session_id: SID, name: 'chart.png', mime: 'image/png', size: IMG.length, sha256: 'a'.repeat(64), path: `/state/attachments/${SID}/${IMG_ID}`, created_at: AT, kind: 'generated'};
function fakeImage(t, st) {
  fake(t.page).route(['GET /api/attachments/{id}', 'GET /api/attachments/{id}/content'], r => {
    if (r.request().url().endsWith('/content')) { st.content++; return r.fulfill({status: 200, contentType: 'image/png', body: IMG}); }
    st.record++; return json(r, REC);
  }, {url: new RegExp(`/api/attachments/${IMG_ID}(/content)?$`)});
}

async function cpuMeter(t) {
  const cdp = await t.ctx.newCDPSession(t.page); await cdp.send('Performance.enable');
  return async () => { const {metrics} = await cdp.send('Performance.getMetrics'); return metrics.find(x => x.name === 'TaskDuration').value * 1000; };
}
function frameStats(frames, from, to) {
  const ts = frames.filter(x => x >= from && x <= to), gaps = [];
  for (let i = 1; i < ts.length; i++) gaps.push(ts[i] - ts[i - 1]);
  const s = [...gaps].sort((a, b) => a - b), q = p => (s.length ? Math.round(s[Math.min(s.length - 1, Math.floor(p * s.length))] * 10) / 10 : null);
  return {frames: ts.length, p50ms: q(0.5), p95ms: q(0.95), maxMs: s.length ? Math.round(s.at(-1)) : null, over50ms: gaps.filter(g => g > 50).length};
}
const taskStats = (tasks, from, to) => { const x = tasks.filter(k => k.start >= from && k.start <= to); return {count: x.length, totalMs: Math.round(x.reduce((a, k) => a + k.dur, 0)), maxMs: Math.round(Math.max(0, ...x.map(k => k.dur)))}; };
const mark = t => t.page.evaluate(() => performance.now());
// Finished rows carry data-settled; a row element that is rebuilt loses it, so the count of marked rows drops.
const counters = t => t.page.evaluate(() => ({imgMounts: window.__perf.imgMounts, settled: document.querySelectorAll('[data-settled]').length}));
const settle = (t, sel) => t.page.evaluate(s => { for (const e of document.querySelectorAll(s)) e.setAttribute('data-settled', ''); }, sel);
const play = (t, events) => t.page.evaluate(([e, g]) => window.__sse.play(e, g), [events, GAP]);

module.exports = suite('stream-perf', [
  {name: 'Card output follows thinking, live answers and saved transcripts without interrupting scrollback', viewports: ['desktop', 'mobile'], needs: ['cards'], noWaitRows: true, fn: async t => {
    const card = {...t.data.cards[0], title: 'Review the test results', status: 'running', plan: undefined};
    const path = `/api/cards/${card.id}`;
    await t.page.addInitScript(INIT);
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
    const entries = Array.from({length: 35}, (_, i) => ({at: '2026-12-02T12:00:00Z', role: 'assistant', text: `Checked test group ${i + 1}.`}));
    await fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {
      session: {id: SID, status: 'running'}, runs: [SID], entries,
    }), {url: `**${path}/transcript`});
    await t.open(); await t.openDrawer(card.title); await t.inspect('Execution');
    await t.page.waitForFunction(() => window.__sse.ctl);
    const send = (name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
    const settleScroll = el => el.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))));
    async function atEnd(el) {
      await settleScroll(el);
      const [top, max] = await el.evaluate(n => [n.scrollTop, n.scrollHeight - n.clientHeight]);
      assert.ok(max > 50 && max - top <= 2, `${el} should follow output: ${top} of ${max}`);
    }
    await send('session_started', {session_id: SID});
    for (const [event, selector] of [['thinking', '[data-card-live] .think-b'], ['delta', '[data-card-live-parts]']]) {
      const el = t.page.locator(selector);
      const append = async start => {
        const text = Array.from({length: 50}, (_, i) => `Checking test group ${start + i}.\n\n`).join('');
        await send(event, text);
        await t.page.waitForFunction(([sel, last]) => document.querySelector(sel)?.textContent.includes(last), [selector, `group ${start + 49}.`]);
      };
      await append(1); await atEnd(el);
      await el.evaluate(n => n.scrollTop = 32); await settleScroll(el);
      await append(51); await settleScroll(el);
      assert.ok(Math.abs(await el.evaluate(n => n.scrollTop) - 32) <= 2, 'reading position changed');
      await el.evaluate(n => n.scrollTop = n.scrollHeight); await settleScroll(el);
      await append(101); await atEnd(el);
      await el.evaluate(n => n.scrollIntoView({block: 'center', behavior: 'instant'}));
      await t.shot(`card-follow-${event}-${t.vpName}.png`);
    }
    const transcript = t.page.locator('[data-card-transcript]');
    await transcript.locator('summary').first().click();
    const list = transcript.getByRole('list', {name: 'Run transcript'});
    await list.waitFor(); await atEnd(list);
    await list.evaluate(n => n.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`card-follow-transcript-${t.vpName}.png`);
    await noOverflow(t);
  }},
  {name: 'stream-perf chat: a long tool-heavy turn keeps every row, the final text and one approval; the image mounts once and spend reads are coalesced', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = {spend: [], content: 0, record: 0, approve: []};
    await t.page.addInitScript(INIT);
    H.fakeChat(t, {sessions: []});
    fakeImage(t, st);
    const P = t.data.projectId;
    fake(t.page).route(['GET /api/projects/{id}/spending/chat', 'GET /api/sessions/{id}/spending'], r => { st.spend.push(new URL(r.request().url()).pathname); return json(r, {spend: {known_usd: 0.25 + st.spend.length / 100, priced_calls: st.spend.length, unpriced_calls: 0}}); },
      {url: new RegExp(`/api/(projects/${P}/spending/chat|sessions/${SID}/spending)$`)});
    fake(t.page).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => { st.approve.push(new URL(r.request().url()).pathname); return json(r, {id: r.params.id, state: 'approved'}); },
      {url: /\/api\/permissions\/approvals\/apr-streamperf\/(approve|deny)$/});
    await chatOpen(t);
    await composer(t).fill('work through the files'); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
    const a = conv(t).locator('.msg[data-role=assistant]').last(); await a.waitFor();
    await t.page.evaluate(id => window.__sse.send('session_started', {session_id: id, message_index: 0}), SID);
    await t.page.waitForTimeout(300);
    const read = await cpuMeter(t), cpu0 = await read(), spend0 = st.spend.length, m0 = await mark(t), c0 = await counters(t);

    // Phase 1: twenty rounds of text, a read call and a context measurement; then an approval the operator decides mid-stream.
    await play(t, rounds(0, ROUNDS / 2));
    await play(t, [['approval', {id: 'ap', name: 'bash', request_id: 'apr-streamperf', arguments: {command: 'cargo test'}}]]);
    const card = a.locator('[data-chat-approval=apr-streamperf]'); await card.locator('[data-approve]').waitFor();
    await card.locator('[data-approve]').click(); await card.locator('[data-decision]').waitFor();
    // Phase 2: the run continues with twenty more rounds while the decided approval stays on the page.
    await play(t, [['approval_resolved', {request_id: 'apr-streamperf', state: 'approved'}], ['tool_call', {id: 'ap', name: 'bash', arguments: {command: 'cargo test'}}], ['tool_result', {id: 'ap', name: 'bash', output: 'test result: ok', truncated: false}]]);
    await play(t, rounds(ROUNDS / 2, ROUNDS));
    await t.page.waitForFunction(n => document.querySelectorAll('.msg[data-role=assistant] details.tcall').length >= n, ROUNDS + 1);
    await settle(t, '.msg[data-role=assistant] details.tcall');
    const m1 = await mark(t), c1 = await counters(t);
    // Phase 3: the final answer streams word by word under an embedded controller image.
    await play(t, tail());
    await a.locator('[data-chat-img][data-state=ok]').waitFor({timeout: 8000});
    await play(t, [['done', {text: FINAL, model: 'Fixture:perf', thinking: null, tool_calls: [], actions: [], commands: [], skills: [],
      context: {scope: 'session', scope_id: SID, model: 'Fixture:perf', tokens: 26000, window: 200000, estimated: false, compactions: 0, recorded_at: AT}}]]);
    await t.page.waitForFunction(() => !document.querySelector('.msg[data-role=assistant][data-streaming]'));
    await t.page.waitForTimeout(2600); // a trailing spend read may follow the last measurement
    const m2 = await mark(t), cpu1 = await read(), c2 = await counters(t);
    const perf = await t.page.evaluate(() => { window.__perf.stop = true; return {frames: window.__perf.frames, tasks: window.__perf.tasks}; });

    // What must survive: one request, every row in order, the decision recorded once, the whole final text.
    assert.equal((await t.page.evaluate(() => window.__sse.calls)).length, 1, 'the message was sent again');
    assert.equal(await a.locator('details.tcall[data-tool-call=read]').count(), ROUNDS, 'a read row is missing');
    assert.deepEqual(st.approve, ['/api/permissions/approvals/apr-streamperf/approve'], 'the approval was not posted exactly once');
    assert.match(await card.locator('[data-decision]').innerText(), /approved/);
    const answer = await a.locator('[data-answer]').last().innerText();
    assert.match(answer, /^Here is the chart:/); assert.match(answer, new RegExp(`word${TAIL - 1}\\s*$`));
    assert.equal(await a.locator('[data-chat-img]').count(), 1);
    assert.match(await t.page.locator('[data-composer-toolbar] [data-spend]').innerText(), /\$/, 'the recorded spend is not shown');
    const lastSpend = st.spend.at(-1); assert.equal(lastSpend, `/api/sessions/${SID}/spending`, 'the meter did not read the recorded session spend last');

    const streamMs = Math.round(m2 - m0 - 2600);
    const result = {viewport: t.vpName, rounds: ROUNDS, tailDeltas: TAIL, streamMs, cpuMs: Math.round(cpu1 - cpu0),
      spendReads: st.spend.length - spend0, contextEvents: ROUNDS + 1, imageContentReads: st.content, imageRecordReads: st.record,
      imageMountsInTail: c2.imgMounts - c1.imgMounts, settledRowsRebuiltInTail: c1.settled - c2.settled,
      tools: {frames: frameStats(perf.frames, m0, m1), longTasks: taskStats(perf.tasks, m0, m1)}, tail: {frames: frameStats(perf.frames, m1, m2), longTasks: taskStats(perf.tasks, m1, m2)}};
    emit('chat-long-turn', result);
    void c0;
    // 3.07 regressions: the streamed image mounts once, finished rows are not rebuilt, and live measurements do not each read spend.
    assert.ok(result.imageMountsInTail <= 1, `the answer image was mounted ${result.imageMountsInTail} times while its text streamed`);
    assert.equal(result.settledRowsRebuiltInTail, 0, 'finished tool rows were rebuilt while the answer streamed');
    assert.ok(result.spendReads <= Math.ceil(streamMs / 2000) + 3, `${result.spendReads} spend reads for ${result.contextEvents} measurements in ${streamMs} ms`);
    await noOverflow(t); await t.page.locator('[data-chat-img]').scrollIntoViewIfNeeded(); await t.shot(`stream-perf-chat-${t.vpName}.png`);
  }},
  {name: 'stream-perf card: the live run keeps every row and a pending approval through a long stream; the image mounts once', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = {content: 0, record: 0};
    const card = {...t.data.cards[0], title: 'Live stream fixture', status: 'running', plan: undefined};
    const path = `/api/cards/${card.id}`;
    await t.page.addInitScript(INIT);
    fakeImage(t, st);
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
    await fake(t.page).route(['GET /api/cards/{card}/transcript', 'GET /api/cards/{id}/spending'], r => emptyCardRead(r) ?? json(r, null), {url: new RegExp(`${path}/(transcript|spending)(\\?.*)?$`)});
    await t.open({}); await t.openDrawer(card.title); await t.inspect('Execution');
    const live = t.page.locator('[data-card-live]'); await live.waitFor();
    await t.page.waitForFunction(() => window.__sse.runs === 1 && window.__sse.ctl);
    await t.page.evaluate(() => window.__sse.send('session_started', {session_id: 'ses-cardperf'}));
    const read = await cpuMeter(t), cpu0 = await read(), m0 = await mark(t);
    await play(t, rounds(0, ROUNDS / 2));
    await play(t, [['approval', {id: 'ap', name: 'bash', request_id: 'apr-cardperf', arguments: {command: 'cargo test'}}]]);
    await play(t, rounds(ROUNDS / 2, ROUNDS));
    await t.page.waitForFunction(n => document.querySelectorAll('[data-card-live] details.tcall').length >= n, ROUNDS);
    await settle(t, '[data-card-live] details.tcall');
    const m1 = await mark(t), c1 = await counters(t);
    await play(t, tail());
    await live.locator('[data-chat-img][data-state=ok]').waitFor({timeout: 8000});
    await t.page.waitForFunction(w => (document.querySelector('[data-card-live]')?.innerText ?? '').includes(w), `word${TAIL - 1}`);
    await t.page.waitForTimeout(300);
    const m2 = await mark(t), cpu1 = await read(), c2 = await counters(t);
    const perf = await t.page.evaluate(() => { window.__perf.stop = true; return {frames: window.__perf.frames, tasks: window.__perf.tasks}; });

    assert.equal(await t.page.evaluate(() => window.__sse.runs), 1, 'the live stream was opened again');
    assert.equal(await live.locator('details.tcall[data-tool-call=read]').count(), ROUNDS);
    assert.equal(await live.locator('[data-card-approval=apr-cardperf] [data-approve]').count(), 1, 'the pending approval is not actionable');
    const result = {rounds: ROUNDS, tailDeltas: TAIL, streamMs: Math.round(m2 - m0), cpuMs: Math.round(cpu1 - cpu0), imageContentReads: st.content, imageRecordReads: st.record,
      imageMountsInTail: c2.imgMounts - c1.imgMounts, settledRowsRebuiltInTail: c1.settled - c2.settled,
      tools: {frames: frameStats(perf.frames, m0, m1), longTasks: taskStats(perf.tasks, m0, m1)}, tail: {frames: frameStats(perf.frames, m1, m2), longTasks: taskStats(perf.tasks, m1, m2)}};
    emit('card-long-run', result);
    assert.ok(result.imageMountsInTail <= 1, `the live-run image was mounted ${result.imageMountsInTail} times while its text streamed`);
    assert.equal(result.settledRowsRebuiltInTail, 0, 'finished tool rows were rebuilt while the answer streamed');
    await live.locator('[data-chat-img]').scrollIntoViewIfNeeded(); await t.shot('stream-perf-card-desktop.png');
  }}
]);
