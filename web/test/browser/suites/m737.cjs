// M7.37: chat density. Comfy is the M7.26 block layout and must not change: a markup snapshot (test/fixtures/m737-comfy-*.html, recorded from
// the build before this change) proves it. Compact draws each message as one IRC style line `HH:MM nick> text` with a fixed nick column, no
// message cards, a hairline between turns and the inline blocks in compact forms under the text column. The setting (chatDensity) is stored,
// toggled in the chat header beside Zen, in the palette and in Control Center → Display, and shared by chat, card and Sessions transcripts.
// The stream is fed through window.__sse (as in m726/m729); transcripts and images are mocked with page.route. Writes stay blocked.
// Set M737_RECORD=1 to write the comfy snapshots again (only against a build whose Comfy layout is the reference).
const fs = require('fs');
const path = require('path');
const zlib = require('zlib');
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm737');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const FIX = path.join(__dirname, '..', '..', 'fixtures');
const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; opts.signal?.addEventListener('abort', () => { try { c.error(new DOMException('aborted', 'AbortError')); } catch { /* closed */ } }); }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function open(t, {compact = false, zen = false, chat = {}} = {}) {
  await t.page.addInitScript(STREAM);
  if (compact || zen) await t.page.addInitScript(([c, z]) => { try { const key = 'entropy.operator.v2'; if (sessionStorage.getItem('m737')) return; sessionStorage.setItem('m737', '1'); const o = JSON.parse(localStorage.getItem(key) || '{}'); localStorage.setItem(key, JSON.stringify({...o, ...(c ? {chatDensity: 'compact'} : {}), ...(z ? {zen: true} : {})})); } catch {} }, [compact, zen]);
  const st = H.fakeChat(t, chat); await chatOpen(t); return st;
}
async function ask(t, text) {
  await t.page.evaluate(() => { if (window.__sse) window.__sse.ctl = null; });
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const DONE = (text, extra = {}) => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], ...extra});
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const toggle = t => t.page.locator('.c-head [data-chat-density-toggle]');
const stored = t => t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2') || '{}').chatDensity);
const density = t => conv(t).getAttribute('data-chat-density');
const view = t => t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'}));

// The m729 turn: thinking, two tools (the second fails), an answer, another tool, the final answer.
async function feed(t) {
  await ev(t, 'thinking', 'Plan the read.');
  await ev(t, 'tool_call', {id: 'r', name: 'read', arguments: {path: 'src/lib.rs'}}); await ev(t, 'tool_result', {id: 'r', name: 'read', output: '     1\tfn main() {}\n', truncated: false});
  await ev(t, 'tool_call', {id: 'g', name: 'grep', arguments: {pattern: 'todo'}}); await ev(t, 'tool_result', {id: 'g', name: 'grep', output: 'error: bad pattern', truncated: false});
  await ev(t, 'delta', 'First I looked at **lib.rs**.');
  await ev(t, 'tool_call', {id: 's', name: 'managed_shell', arguments: {command: 'cargo test -q'}}); await ev(t, 'tool_result', {id: 's', name: 'managed_shell', output: 'exit 0 applied [] denied []\nok\n', truncated: false});
  await ev(t, 'delta', 'All tests pass.');
  await ev(t, 'done', DONE('All tests pass.')); await done(t);
}
async function shortTurns(t, n) {
  for (let i = 1; i <= n; i++) { await ask(t, `question ${i}`); await ev(t, 'delta', `Answer ${i}.`); await ev(t, 'done', DONE(`Answer ${i}.`)); await done(t); }
}
const REC_AT = '2026-12-01T10:00:00Z';
const RECORDED = [{at: REC_AT, role: 'user', text: 'board?'}, {at: REC_AT, role: 'tool', text: JSON.stringify({name: 'board_inspect', arguments: {}, output: '0 cards'})},
  {at: REC_AT, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'x'}, output: 'error: no such file'})}, {at: REC_AT, role: 'assistant', text: 'The board is **empty**.'},
  {at: REC_AT, role: 'system', text: 'Goal set.'}];

// Markup of the conversation with the parts that change per run removed: random ids, times, durations and Svelte's empty comment anchors.
const markup = t => conv(t).evaluate(e => e.innerHTML
  .replace(/<!--[^]*?-->/g, '')
  .replace(/ (id|aria-controls|aria-labelledby|aria-describedby|for)="[^"]*"/g, '')
  .replace(/\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?Z/g, 'TIME')
  .replace(/(<time\b[^>]*>)[^<]*(<\/time>)/g, '$1$2')
  .replace(/(Thought|Thinking)( for)? [^<]*/g, '$1')
  .replace(/\b\d+(\.\d+)?\s?(ms|s)\b/g, 'DUR')
  .replace(/\s+/g, ' '));
async function snapshot(t, name, html) {
  const file = path.join(FIX, `m737-comfy-${name}.html`);
  if (process.env.M737_RECORD === '1') { fs.mkdirSync(FIX, {recursive: true}); fs.writeFileSync(file, html.trim() + '\n'); return; }
  assert.ok(fs.existsSync(file), `no comfy snapshot ${file}; record it with M737_RECORD=1 against the reference build`);
  // Attribute order carries no meaning (Svelte may emit spread and static attributes in another order), so each tag's attributes are sorted on both sides.
  const sortAttrs = h => h.replace(/<([a-z][a-z0-9-]*)((?:\s+[^\s=>]+(?:="[^"]*")?)+)\s*(\/?)>/gi, (m, tag, attrs, slash) => `<${tag} ${attrs.trim().match(/[^\s=>]+(?:="[^"]*")?/g).sort().join(' ')}${slash}>`);
  const want = sortAttrs(fs.readFileSync(file, 'utf8').trim()); html = sortAttrs(html.trim());
  if (html !== want) {
    let i = 0; while (i < html.length && html[i] === want[i]) i++;
    assert.fail(`Comfy markup changed (${name}) at ${i}:\n want …${want.slice(Math.max(0, i - 120), i + 160)}\n got  …${html.slice(Math.max(0, i - 120), i + 160)}`);
  }
}
// Contrast of an element's text colour on the chat background.
const nickContrast = t => conv(t).evaluate(list => {
  const rgb = s => s.match(/[\d.]+/g).slice(0, 3).map(Number);
  const lum = c => { const [r, g, b] = c.map(v => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; }); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
  const bg = rgb(getComputedStyle(list).backgroundColor);
  return [...list.querySelectorAll('.cl-nick')].map(n => { const a = lum(rgb(getComputedStyle(n).color)), b = lum(bg); return {tone: n.dataset.nickTone, ratio: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)}; });
});
async function paletteRun(t, label) {
  await t.page.keyboard.press('Control+k'); const input = t.page.getByRole('combobox', {name: 'Command'}); await input.waitFor(); await input.fill(label);
  assert.equal(await t.page.locator('#pal-list [role=option]').first().innerText(), label); await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor({state: 'detached'});
}
// A real PNG (as in m732), so the browser reports its natural size.
function png(w, h) {
  const crcBuf = (type, data) => { const b = Buffer.alloc(4); b.writeUInt32BE(zlib.crc32(Buffer.concat([Buffer.from(type), data])) >>> 0); return b; };
  const chunk = (type, data) => { const len = Buffer.alloc(4); len.writeUInt32BE(data.length); return Buffer.concat([len, Buffer.from(type), data, crcBuf(type, data)]); };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  const raw = Buffer.alloc((w * 3 + 1) * h); for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) { const o = y * (w * 3 + 1) + 1 + x * 3; raw[o] = x & 255; raw[o + 1] = y & 255; raw[o + 2] = 128; }
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}
const IMG = png(480, 240);
function fakeImage(t) {
  const rec = {id: 'att-m737', session_id: 'ses-x', name: 'chart.png', mime: 'image/png', size: IMG.length, sha256: 'a'.repeat(64), path: '/state/attachments/ses-x/att-m737', created_at: REC_AT, kind: 'generated'};
  fake(t.page).route(['GET /api/attachments/{id}', 'GET /api/attachments/{id}/content'], r => (r.request().url().endsWith('/content') ? r.fulfill({status: 200, contentType: 'image/png', body: IMG}) : json(r, rec)), {url: /\/api\/attachments\/att-m737(\/content)?$/});
}
const LONG = 'This answer is long on purpose, so that it wraps over several lines in the text column. Every wrapped line must start at the left edge of the text column, under the first word, and never under the nick or the time. '.repeat(2);
const SENT = {id: 41, direction: 'sent', sender: 'orchestrator', recipients: ['reader'], channel: null, reply_to: null, body_excerpt: 'Please read **the report**.', files: []};
// One turn with every inline block: thinking, a tool row, a subagent, a message row, an approval, an image and long text.
async function feedBlocks(t) {
  await ev(t, 'thinking', 'Plan.');
  await ev(t, 'tool_call', {id: 'r', name: 'read', arguments: {path: 'src/lib.rs'}}); await ev(t, 'tool_result', {id: 'r', name: 'read', output: '     1\tfn main() {}\n', truncated: false});
  await ev(t, 'tool_call', {id: 'm1', name: 'agent_message', arguments: {tool: {tool: 'send', recipients: ['reader'], body: 'Please read the report.'}}});
  await ev(t, 'message', SENT); await ev(t, 'tool_result', {id: 'm1', name: 'agent_message', output: '41'});
  await ev(t, 'subagent_started', {id: 'c-read', parent_session: 'ses-m737p', session_id: 'ses-c-read', agent: 'reader', description: 'Read the docs', depth: 1});
  await ev(t, 'subagent_finished', {id: 'c-read', status: 'done', result_excerpt: 'The docs say hello.', usage: {tokens: 420, cost: 0.01}});
  await ev(t, 'approval', {id: 'c1', name: 'managed_shell', request_id: 'apr-m737', arguments: {command: 'rm -rf build'}});
  await ev(t, 'delta', LONG + '\n\n![Weekly chart](attachment:att-m737)');
}

module.exports = suite('m737', [
  {name: 'm737 toggle: Comfy by default, Compact persists across a reload, keyboard, palette and Control Center Display', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); const d = toggle(t);
    assert.equal(await d.getAttribute('aria-pressed'), 'false'); assert.equal(await d.innerText(), 'Compact'); assert.equal(await density(t), null, 'Comfy marks the list');
    assert.equal(await stored(t), 'comfy');
    await d.focus(); await t.page.keyboard.press('Space'); assert.equal(await d.getAttribute('aria-pressed'), 'true'); assert.equal(await stored(t), 'compact'); assert.equal(await density(t), 'compact');
    const board = await t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2')).density); assert.equal(board, 'compact', 'the board row density changed');
    await t.page.reload(); await composer(t).waitFor(); assert.equal(await toggle(t).getAttribute('aria-pressed'), 'true', 'Compact did not survive a reload'); assert.equal(await density(t), 'compact');
    const head = await t.page.locator('.c-head').boundingBox(), b = await toggle(t).boundingBox(), z = await t.page.locator('.c-head [data-zen-toggle]').boundingBox();
    assert.ok(b.x + b.width <= t.vp.width, 'the toggle leaves the viewport'); assert.ok(b.y >= head.y && b.y + b.height <= head.y + head.height + 1, 'the toggle is not in the header row');
    assert.ok(Math.abs(b.y - z.y) < 2 && z.x > b.x, 'the toggle does not sit beside Zen');
    await noOverflow(t); await t.shot(`m737-header-${t.vpName}.png`);
    await toggle(t).focus(); await t.page.keyboard.press('Enter'); assert.equal(await stored(t), 'comfy'); assert.equal(await density(t), null);
    if (t.vpName === 'desktop') {
      await paletteRun(t, 'Chat density: Compact'); assert.equal(await stored(t), 'compact'); assert.equal(await toggle(t).getAttribute('aria-pressed'), 'true');
      await paletteRun(t, 'Chat density: Comfy'); assert.equal(await stored(t), 'comfy');
      await H.cc(t, 'Display'); const f = t.page.locator('[data-chat-density-setting]'); await f.waitFor();
      assert.equal(await f.locator('legend').innerText(), 'Chat density'); assert.ok(await f.getByLabel('Comfy').isChecked());
      await f.getByLabel('Compact').check(); assert.equal(await stored(t), 'compact');
      await f.scrollIntoViewIfNeeded(); await t.shot('m737-display.png');
    }
  }},
  {name: 'm737 comfy is unchanged: the conversation markup equals the snapshot of the reference build (live turn and recorded chat)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {chat: {sessions: [H.SESS('ses-m737', 'Recorded comfy')], transcript: {'ses-m737': RECORDED}}});
    await ask(t, 'check'); await asst(t).waitFor(); await feed(t);
    await snapshot(t, 'live', await markup(t));
    await H.pick(t, 'Record in session', /Recorded comfy/); await conv(t).locator('.msg[data-source=transcript][data-role=assistant]').waitFor();
    await snapshot(t, 'recorded', await markup(t));
  }},
  {name: 'm737 compact layout: one line per message, about twice the rows per viewport, tight line height, no card box, nick colours and markers', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await shortTurns(t, 12);
    const measure = () => conv(t).evaluate(list => {
      const ms = [...list.querySelectorAll('.msg')], h = ms.map(m => m.getBoundingClientRect().height);
      return {n: ms.length, avg: h.reduce((a, b) => a + b, 0) / h.length, view: list.clientHeight};
    });
    const comfy = await measure(); await view(t); await t.shot('m737-metrics-comfy.png');
    await toggle(t).click(); await t.page.waitForTimeout(100);
    const compact = await measure(); await view(t); await t.shot('m737-metrics-compact.png');
    const rows = m => m.view / m.avg, ratio = rows(compact) / rows(comfy);
    console.log(`# rows per viewport: comfy ${rows(comfy).toFixed(1)}, compact ${rows(compact).toFixed(1)}, ratio ${ratio.toFixed(2)}`);
    assert.equal(comfy.n, 24); assert.equal(compact.n, 24); assert.ok(ratio >= 1.8, `compact shows ${ratio.toFixed(2)}x the rows of comfy (want about 2x)`);
    const facts = await conv(t).evaluate(list => [...list.querySelectorAll('.msg')].map(m => {
      const cs = getComputedStyle(m), h = m.querySelector('.cl-h'), p = m.querySelector('.m-body p'), pcs = p && getComputedStyle(p);
      const hr = h.getBoundingClientRect(), pr = p.getBoundingClientRect();
      return {role: m.dataset.role, height: m.getBoundingClientRect().height, lh: parseFloat(pcs.lineHeight), fs: parseFloat(pcs.fontSize), border: [cs.borderTopWidth, cs.borderLeftWidth, cs.borderBottomWidth].join(' '), bg: cs.backgroundColor, pad: cs.paddingTop + ' ' + cs.paddingBottom, radius: cs.borderTopLeftRadius,
        headRight: hr.right, textLeft: pr.left, dy: Math.abs(hr.top - pr.top), mHead: !!m.querySelector('.m-head'), time: m.querySelector('time.cl-time')?.textContent, datetime: m.querySelector('time.cl-time')?.getAttribute('datetime'),
        nick: m.querySelector('.cl-name').textContent, mark: m.querySelector('.cl-mark').textContent, tone: m.querySelector('.cl-nick').dataset.nickTone, color: getComputedStyle(m.querySelector('.cl-nick')).color};
    }));
    for (const f of facts) {
      assert.ok(f.lh / f.fs <= 1.45, `line height ${f.lh}/${f.fs} is not tight`); assert.ok(f.height < 2 * f.lh, `a one-line ${f.role} message is ${f.height}px high (line ${f.lh}px)`);
      assert.equal(f.border, '0px 0px 0px', 'a message has a card border'); assert.equal(f.bg, 'rgba(0, 0, 0, 0)', 'a message has a card background'); assert.equal(f.pad, '0px 0px'); assert.equal(f.radius, '0px');
      assert.ok(f.textLeft > f.headRight, 'the text does not start after the nick column'); assert.ok(f.dy < 6, 'the text is not on the nick line'); assert.equal(f.mHead, false, 'the comfy header is still drawn');
      assert.match(f.time, /^\d\d:\d\d$/); assert.ok(f.datetime, 'no datetime on <time>');
    }
    const u = facts.find(f => f.role === 'user'), a = facts.find(f => f.role === 'assistant');
    assert.deepEqual([u.nick, u.mark, u.tone, a.nick, a.mark, a.tone], ['user', '>', 'accent', 'assistant', '*', 'info']); assert.notEqual(u.color, a.color, 'user and assistant share a nick colour');
    const cols = new Set(facts.map(f => Math.round(f.textLeft))); assert.equal(cols.size, 1, 'the text column is not aligned: ' + [...cols]);
    const turn = await conv(t).locator('.turn').first().evaluate(e => getComputedStyle(e).borderBottomWidth); assert.equal(turn, '1px', 'no hairline between turns');
    assert.equal(await conv(t).locator('.msg .m-head, .msg .m-role').count(), 0);
  }},
  {name: 'm737 compact inline blocks: thinking, tool rows, subagent, message row, approval and image thumbnail sit under the text column; long text hangs; Zen stacks on top', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeImage(t); await open(t, {compact: true}); await ask(t, 'do everything'); const a = asst(t); await a.waitFor(); await feedBlocks(t);
    await a.locator('.cimg[data-state=ready], .cimg img').first().waitFor({timeout: 8000}).catch(() => {});
    await ev(t, 'done', DONE(LONG + '\n\n![Weekly chart](attachment:att-m737)')); await done(t);
    const g = await a.evaluate(m => {
      const col = m.querySelector('.m-body').getBoundingClientRect().left, head = m.querySelector('.cl-h').getBoundingClientRect();
      const box = s => { const e = m.querySelector(s); if (!e) return null; const r = e.getBoundingClientRect(); return {left: r.left, w: r.width, h: r.height}; };
      const p = [...m.querySelectorAll('.m-body .md p')].find(x => x.textContent.startsWith('This answer')); const rng = document.createRange(); rng.selectNodeContents(p);
      const lines = [...rng.getClientRects()].map(r => Math.round(r.left)), lineTops = new Set([...rng.getClientRects()].map(r => Math.round(r.top)));
      return {col, headRight: head.right, think: box('[data-thinking]'), tool: box('details.tcall'), summary: box('details.tcall > summary'), sub: box('section.sub'), msg: box('.msgl'), appr: box('[data-chat-approval]'), img: box('.cimg'),
        lines: Math.min(...lines), lineCount: lineTops.size, pLeft: Math.round(p.getBoundingClientRect().left), summaryLh: parseFloat(getComputedStyle(m.querySelector('details.tcall > summary')).lineHeight), kids: [...m.querySelector('details.tcall > summary').children].map(c => c.className + ':' + Math.round(c.getBoundingClientRect().height) + ':' + getComputedStyle(c).minHeight).join(' ')};
    });
    assert.ok(g.col > g.headRight, 'the text column overlaps the head');
    for (const k of ['think', 'tool', 'sub', 'msg', 'appr', 'img']) { assert.ok(g[k], `no ${k} block`); assert.ok(g[k].left >= g.col - 1, `${k} sits left of the text column (${g[k].left} < ${g.col})`); }
    if (t.vp.width > 760) assert.ok(g.summary.h <= Math.max(26, g.summaryLh * 1.5), `the tool row is not one line: ${g.summary.h}px ${g.kids}`);
    else assert.ok(await a.locator('.tc-s').first().evaluate(el => el.scrollWidth <= el.clientWidth + 1 && el.scrollHeight <= el.clientHeight + 1), 'tool name and target must be legible');
    assert.ok(g.img.w <= 121, `the image is not a thumbnail: ${g.img.w}px`);
    assert.ok(g.lineCount >= 2, 'the long text did not wrap'); assert.equal(g.lines, g.pLeft, 'a wrapped line does not hang under the text column');
    await noOverflow(t); await a.scrollIntoViewIfNeeded(); await t.shot(`m737-blocks-${t.vpName}.png`);
    // Zen on top: one work line under the text column, the time visually hidden but still a <time>.
    await t.page.locator('.c-head [data-zen-toggle]').click();
    const z = await a.evaluate(m => { const w = m.querySelector('[data-zen-work]'), col = m.querySelector('.m-body').getBoundingClientRect().left, tm = m.querySelector('time.cl-time');
      return {work: !!w, left: w?.getBoundingClientRect().left, col, timeW: tm?.getBoundingClientRect().width, zenClass: tm?.classList.contains('cl-zen'), datetime: tm?.getAttribute('datetime'), title: m.querySelector('.cl-h').title}; });
    assert.ok(z.work && z.left >= z.col - 1, 'Zen work line is not under the text column'); assert.ok(z.zenClass && z.timeW <= 1, 'the time shows in Zen'); assert.ok(z.datetime, 'Zen removed the <time>'); assert.match(z.title, /Halogen/);
    assert.ok(await a.locator('[data-chat-approval=apr-m737]').isVisible(), 'the approval is hidden in Zen + Compact');
    await noOverflow(t); await view(t); await t.shot(`m737-zen-compact-${t.vpName}.png`);
  }},
  {name: 'm737 360px and keyboard: time hidden visually but kept as <time> and in the title, narrow nick column, no overflow, tool rows open by keyboard', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t, {compact: true}); await ask(t, 'check'); await asst(t).waitFor(); await feed(t);
    const m = await conv(t).evaluate(list => [...list.querySelectorAll('.msg')].map(x => { const h = x.querySelector('.cl-h'), tm = x.querySelector('time.cl-time'), nk = x.querySelector('.cl-nick');
      return {headW: h.getBoundingClientRect().width, nickW: nk.getBoundingClientRect().width, timeW: tm.getBoundingClientRect().width, time: tm.textContent, title: h.title, sr: x.querySelector('.cl-h').textContent.replace(/\s+/g, ' ').trim()}; }));
    for (const x of m) {
      assert.ok(x.timeW <= 1, 'the time shows below 420px'); assert.match(x.time, /^\d\d:\d\d$/); assert.match(x.title, /\d\d:\d\d:\d\dZ/);
      assert.ok(x.headW <= 90, `the nick column is ${x.headW}px at 360px`); assert.match(x.sr, /^\d\d:\d\d (user|assistant)/, 'screen readers lose the time or the role: ' + x.sr);
    }
    await noOverflow(t); const w = await conv(t).evaluate(c => c.scrollWidth - c.clientWidth); assert.ok(w <= 1, 'the conversation scrolls sideways: ' + w);
    assert.deepEqual(await conv(t).locator('.tc-s').evaluateAll(es => es.filter(e => e.scrollWidth > e.clientWidth + 1).map(e => e.textContent)), [], 'tool names and arguments are clipped');
    await view(t); await t.shot('m737-compact-360.png');
    // Keyboard: the toggle, then into the conversation and open a tool row.
    await toggle(t).focus(); await t.page.keyboard.press('Space'); assert.equal(await density(t), null); await t.page.keyboard.press('Space'); assert.equal(await density(t), 'compact');
    await conv(t).focus(); let ok = false;
    for (let i = 0; i < 15 && !ok; i++) { await t.page.keyboard.press('Tab'); ok = await t.page.evaluate(() => !!document.activeElement?.matches('details.tcall > summary')); }
    assert.ok(ok, 'Tab does not reach a tool row'); await t.page.keyboard.press('Enter');
    assert.ok(await t.page.evaluate(() => document.activeElement.parentElement.open), 'Enter does not open the tool row');
    await noOverflow(t);
  }},
  {name: 'm737 themes: Entropy Night and Catppuccin Latte keep the nicks readable in both densities; screenshots', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'check'); await asst(t).waitFor(); await feed(t); await ask(t, 'and the docs?'); await ev(t, 'delta', LONG); await ev(t, 'done', DONE(LONG)); await done(t);
    for (const [name, id] of [['Entropy Night', 'entropy-night'], ['Catppuccin Latte', 'catppuccin-latte']]) {
      await paletteRun(t, `Theme: ${name}`);
      assert.equal(await t.page.evaluate(() => document.documentElement.dataset.themeId), id);
      for (const dens of ['comfy', 'compact']) {
        if ((await stored(t)) !== dens) await toggle(t).click();
        if (dens === 'compact') { const c = await nickContrast(t); assert.ok(c.length >= 2); for (const x of c) assert.ok(x.ratio >= 4.4, `${id} nick ${x.tone} contrast ${x.ratio.toFixed(2)}`); }
        await noOverflow(t); await view(t); await t.shot(`m737-${id}-${dens}-${t.vpName}.png`);
      }
    }
  }},
  {name: 'm737 card transcript and Sessions follow the same setting; compact lines there too; each place can change it', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await t.page.addInitScript(() => { try { const k = 'entropy.operator.v2'; if (sessionStorage.getItem('m737c')) return; sessionStorage.setItem('m737c', '1'); const o = JSON.parse(localStorage.getItem(k) || '{}'); localStorage.setItem(k, JSON.stringify({...o, chatDensity: 'compact'})); } catch {} });
    const p = t.data.projectId, at = '2026-12-01T10:00:00Z';
    const cards = [{id: 'card-m737-ran', project_id: p, title: 'Card in compact', body: '', status: 'review', priority: 1, dependencies: [], created_at: at}];
    const S = {id: 'ses-m737-run', agent: 'coder', project: p, profile_id: 'general', goal: 'card run', status: 'completed', created_at: at, updated_at: at};
    const entries = [{at, role: 'user', text: 'Fix the login form.'}, {at, role: 'assistant', text: 'I will read the **form** first.'},
      {at, role: 'tool', text: JSON.stringify({name: 'read', arguments: {path: 'web/login.svelte'}, output: '     1\t<form>\n'})}, {at, role: 'assistant', text: 'Done.'}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty; const u = r.request().url(); return json(r, /\/(events|patch|attempts)$/.test(u) ? [] : u.endsWith('card-m737-ran') ? cards[0] : u.endsWith('/best-of') ? null : {}); }, {url: /\/api\/cards\/card-m737-ran(\/[a-z-]+)?$/}); // a card with no best-of batch reads null, as the controller answers
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m737-ran$/});
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {session: S, runs: [S.id], entries}), {url: /\/api\/cards\/card-m737-ran\/transcript(\?.*)?$/});
    await t.open({view: 'board'}); await t.openDrawer('Card in compact');
    await t.inspect('Execution'); const tr = t.page.locator('[data-card-transcript]'); await tr.locator('[data-transcript-count]').waitFor();
    if ((await tr.getAttribute('open')) === null) await tr.locator('summary').click();
    const list = tr.locator('ol.ctr-list'); assert.equal(await list.getAttribute('data-chat-density'), 'compact');
    assert.equal(await tr.locator('.ctr-msg [data-line-head]').count(), 3); assert.equal(await tr.locator('.ctr-msg > .between').count(), 0);
    const c = await tr.locator('.ctr-msg').first().evaluate(e => { const cs = getComputedStyle(e); return cs.borderTopWidth + ' ' + cs.backgroundColor; }); assert.equal(c, '0px rgba(0, 0, 0, 0)', 'a card transcript entry is still a card');
    const tl = await tr.evaluate(e => ({row: e.querySelector('details.tcall').getBoundingClientRect().left, text: e.querySelector('.ctr-msg > :not(.cl-h)').getBoundingClientRect().left}));
    assert.ok(Math.abs(tl.row - tl.text) <= 1, `the tool row is not under the text column (${tl.row} vs ${tl.text})`);
    await tr.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m737-card-compact-${t.vpName}.png`);
    const dt = tr.locator('[data-chat-density-toggle]'); assert.equal(await dt.getAttribute('aria-pressed'), 'true'); await dt.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await stored(t), 'comfy'); assert.equal(await list.getAttribute('data-chat-density'), null); assert.equal(await tr.locator('.ctr-msg > .between').count(), 3); await dt.click();
    // Sessions view, same setting.
    H.fakeChat(t, {sessions: [H.SESS('ses-m737s', 'Session in compact', 'completed')], transcript: {'ses-m737s': [{at, role: 'user', text: 'status?'},
      {at, role: 'tool', text: JSON.stringify({name: 'git_status', arguments: {}, output: ' M src/lib.rs\n'})}, {at, role: 'assistant', text: 'One file changed.'}]}});
    fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, []), {url: /\/api\/sessions\/ses-m737s\/injections$/});
    if (t.vp.width <= 760) await t.page.getByRole('button', {name: 'Close inspector'}).click().catch(() => {});
    await t.go('sessions'); await t.page.getByRole('button', {name: /Session in compact/}).first().click();
    const sl = t.page.locator('ol.transcript'); await sl.locator('[data-line-head]').first().waitFor();
    assert.equal(await sl.getAttribute('data-chat-density'), 'compact'); assert.equal(await sl.locator('[data-line-head]').count(), 3);
    const s = await sl.evaluate(l => [...l.children].map(li => { const h = li.querySelector('.cl-h').getBoundingClientRect(), b = li.children[1].getBoundingClientRect(); return {dy: Math.abs(h.top - b.top), ok: b.left > h.right}; }));
    for (const x of s) assert.ok(x.ok && x.dy < 12, 'a Sessions entry is not one line: ' + JSON.stringify(x));
    const st = t.page.locator('section[aria-labelledby=tr-h] [data-chat-density-toggle]'); assert.equal(await st.getAttribute('aria-pressed'), 'true');
    await sl.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m737-sessions-compact-${t.vpName}.png`);
    await st.click(); assert.equal(await sl.getAttribute('data-chat-density'), null); assert.equal(await stored(t), 'comfy');
  }}
]);
