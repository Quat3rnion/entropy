// M7.32: images in the chat. Uploads are sent as attachment_ids (no path text in the message) and show as thumbnails under the user message;
// a reloaded session rebuilds them from its "attachments" transcript entries (GET /api/attachments/:id); an answer's ![alt](attachment:ID)
// draws the image, and any other image address is never requested; generated images and screenshots show in their tool rows (and as a strip
// on the Zen line); one lightbox (Dialog) with arrows, Escape and focus return; skeleton and "Image unavailable" states. Everything the
// controller would answer is mocked with page.route (a real PNG made here), and the stream is fed through window.__sse as in m726/m731.
const zlib = require('zlib');
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm732');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow, SESS} = H;

// A real PNG of w x h (RGB, a diagonal gradient), so the browser decodes it and reports its natural size.
function png(w, h, seed = 0) {
  const crcBuf = (type, data) => { const b = Buffer.alloc(4); b.writeUInt32BE(zlib.crc32(Buffer.concat([Buffer.from(type), data])) >>> 0); return b; };
  const chunk = (type, data) => { const len = Buffer.alloc(4); len.writeUInt32BE(data.length); return Buffer.concat([len, Buffer.from(type), data, crcBuf(type, data)]); };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2; ihdr[10] = 0; ihdr[11] = 0; ihdr[12] = 0;
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) { const o = y * (w * 3 + 1); raw[o] = 0; for (let x = 0; x < w; x++) { raw[o + 1 + x * 3] = (x * 255 / w + seed) & 255; raw[o + 2 + x * 3] = (y * 255 / h) & 255; raw[o + 3 + x * 3] = (128 + seed * 3) & 255; } }
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}
const PNG_A = png(320, 200, 0), PNG_B = png(200, 300, 60), PNG_C = png(480, 240, 120);
const AT = new Date(Date.now() - 120000).toISOString();
const SID = 'ses-m732';
const SHOT = 'shot-0f0e0d0c-1111-4222-8333-444455556666';

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {calls: [], ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    window.__sse.calls.push(JSON.parse(opts.body));
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};
const ZEN_ON = () => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); localStorage.setItem(k, JSON.stringify({...v, zen: true})); } catch {} };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function ask(t, text) {
  await t.page.evaluate(() => { window.__sse.ctl = null; });
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const DONE = text => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: []});
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const lb = t => t.page.locator('dialog[open][data-variant=lightbox]');

const rec = (id, name, mime, size, kind = 'upload') => ({id, session_id: SID, name, mime, size, sha256: 'a'.repeat(64), path: `/state/attachments/${SID}/${id}`, created_at: AT, kind});
// A stateful fake of the attachment routes: upload list and POST, GET /api/attachments/:id and its /content. bytes: id -> Buffer | {status} | {delay, body}.
function fakeAtt(t, {records = [], bytes = {}} = {}) {
  const st = {list: records.map(r => ({...r})), posts: [], recGets: [], contentGets: [], n: 0, bytes: {...bytes}};
  fake(t.page).route(['GET /api/chat/attachments', 'POST /api/chat/attachments'], async r => {
    const req = r.request(), u = new URL(req.url());
    if (req.method() === 'GET') return json(r, st.list.filter(x => x.session_id === u.searchParams.get('session')));
    if (req.method() === 'POST') {
      const body = JSON.parse(req.postData()); st.posts.push(body); const data = Buffer.from(body.data, 'base64');
      const x = rec(`att-up${++st.n}`, body.name, body.mime, data.length); x.session_id = body.session_id; st.list.push(x); st.bytes[x.id] = data; return json(r, x, 201);
    }
    return r.continue();
  });
  fake(t.page).route(['GET /api/attachments/{id}', 'GET /api/attachments/{id}/content'], async r => {
    const u = new URL(r.request().url()), parts = u.pathname.split('/'), id = parts[3], content = parts[4] === 'content';
    if (!content) { st.recGets.push(id); const x = st.list.find(a => a.id === id); return x ? json(r, x) : json(r, {error: `attachment ${id} not found`}, 404); }
    st.contentGets.push(id); const b = st.bytes[id];
    if (!b) return json(r, {error: 'not found'}, 404);
    if (b.status) return json(r, {error: b.error || 'failed'}, b.status);
    if (b.delay) await new Promise(res => setTimeout(res, b.delay));
    const x = st.list.find(a => a.id === id);
    return r.fulfill({status: 200, contentType: x?.mime || 'image/png', body: b.body ?? b});
  }, {url: /\/api\/attachments\/([^/?]+)(\/content)?$/});
  return st;
}
const RECS = [rec('att-a', 'diagram.png', 'image/png', PNG_A.length), rec('att-b', 'portrait.png', 'image/png', PNG_B.length), rec('att-txt', 'notes.txt', 'text/plain', 1234),
  rec('att-c', 'chart.png', 'image/png', PNG_C.length, 'generated')];
const BYTES = {'att-a': PNG_A, 'att-b': PNG_B, 'att-c': PNG_C, 'att-txt': Buffer.from('plain notes')};
const recorded = {sessions: [SESS(SID, 'Image chat')], transcript: {[SID]: [
  {at: AT, role: 'user', text: 'Compare these two.'}, {at: AT, role: 'attachments', text: JSON.stringify({ids: ['att-a', 'att-b', 'att-txt', 'att-gone']})},
  {at: AT, role: 'assistant', text: 'Here is a chart:\n\n![Weekly chart](attachment:att-c)'}]}};
async function pickSession(t) { await H.pick(t, 'Record in session', /Image chat/); await t.page.waitForTimeout(250); }
const loaded = (t, sel) => t.page.waitForFunction(s => { const l = [...document.querySelectorAll(s)]; return l.length && l.every(e => e.dataset.state !== 'loading'); }, sel, {timeout: 8000});

module.exports = suite('m732', [
  {name: 'm732 upload: the request carries attachment_ids and no path text; the sent message shows the image as a thumbnail', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const chat = H.fakeChat(t, {sessions: [SESS(SID, 'Image chat')]}); const att = fakeAtt(t); await chatOpen(t); await pickSession(t);
    await composer(t).fill('What is in '); await t.page.locator('[data-file-input]').setInputFiles({name: 'screen one.png', mimeType: 'image/png', buffer: PNG_A});
    await t.page.locator('[data-chip="screen one.png"]').waitFor(); assert.equal(att.posts.length, 1); await composer(t).press('End'); await composer(t).type('this?');
    await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
    const call = chat.calls.find(c => c.input !== '/help'); assert.ok(call, 'no chat request');
    assert.deepEqual(call.attachment_ids, ['att-up1']); assert.equal(call.input, 'What is in this?');
    assert.doesNotMatch(JSON.stringify(call), /attachment "|\/state\/attachments|\[file:/, 'the body carries a path or a chip token');
    const user = conv(t).locator('.msg[data-role=user]').last(), thumb = user.locator('.att-thumbs [data-chat-img]');
    await thumb.waitFor(); await loaded(t, '.msg[data-role=user] [data-chat-img]');
    assert.equal(await thumb.getAttribute('data-src'), '/api/attachments/att-up1/content'); assert.equal(await thumb.locator('img').getAttribute('alt'), 'screen one.png'); assert.equal(await thumb.locator('img').getAttribute('loading'), 'lazy');
    const box = await thumb.boundingBox(); assert.ok(Math.abs(box.height - 160) <= 1 && Math.abs(box.width - 256) <= 1, `thumbnail box ${box.width}x${box.height}, expected 256x160`);
    assert.match(await user.innerText(), /What is in this\?/); assert.doesNotMatch(await user.innerText(), /state\/attachments/);
    assert.deepEqual(att.recGets, [], 'the record the upload returned is reused, not read again');
    await noOverflow(t); await t.shot(`m732-upload-${t.vpName}.png`);
  }},
  {name: 'm732 reloaded session: thumbnails come back from the attachments entry; a text file is a chip with Download; a removed file says so', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakeChat(t, recorded); const att = fakeAtt(t, {records: RECS, bytes: BYTES}); await chatOpen(t); await pickSession(t);
    const user = conv(t).locator('.msg[data-role=user][data-source=transcript]'); await user.locator('.att-thumbs').waitFor(); await loaded(t, '.msg[data-role=user] [data-chat-img]');
    assert.equal(await user.locator('.att-thumbs [data-chat-img]').count(), 2); assert.deepEqual(await user.locator('.att-thumbs img').evaluateAll(l => l.map(i => i.alt)), ['diagram.png', 'portrait.png']);
    assert.deepEqual([...new Set(att.recGets)].sort(), ['att-a', 'att-b', 'att-c', 'att-gone', 'att-txt'].sort(), 'each record is read by id');
    assert.ok(att.recGets.filter(x => x === 'att-a').length === 1, 'a record is read once');
    const file = user.locator('[data-attachment-file=att-txt]'); assert.match(await file.innerText(), /notes\.txt[\s\S]*1\.2 KiB[\s\S]*Download/); assert.equal(await file.locator('a').getAttribute('href'), '/api/attachments/att-txt/content');
    assert.match(await user.locator('[data-attachment-missing=att-gone]').innerText(), /attachment no longer available/);
    const portrait = await user.locator('[data-chat-img][data-id=att-b]').boundingBox(); assert.ok(Math.abs(portrait.height - 160) <= 1, 'portrait keeps 160px height: ' + portrait.height);
    assert.equal(await conv(t).getByText('{"ids"').count(), 0, 'the attachments entry is not shown as text');
    // The answer's attachment: image draws with its record's name and kind.
    const a = conv(t).locator('.msg[data-role=assistant][data-source=transcript] [data-chat-img]'); await a.waitFor(); assert.equal(await a.getAttribute('data-src'), '/api/attachments/att-c/content');
    await t.page.waitForFunction(() => document.querySelector('.msg[data-role=assistant] [data-chat-img]')?.dataset.kind === 'generated');
    await noOverflow(t); await user.scrollIntoViewIfNeeded(); await t.shot(`m732-reloaded-${t.vpName}.png`);
  }},
  {name: 'm732 lightbox: opens from a thumbnail, arrows move within the message, Escape and outside press close, focus returns; keyboard only', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakeChat(t, recorded); fakeAtt(t, {records: RECS, bytes: BYTES}); await chatOpen(t); await pickSession(t);
    const user = conv(t).locator('.msg[data-role=user][data-source=transcript]'); await loaded(t, '.msg[data-role=user] [data-chat-img]');
    const first = user.getByRole('button', {name: /View diagram\.png, uploaded, full size/}); await first.focus(); await t.page.keyboard.press('Enter');
    const d = lb(t); await d.waitFor(); assert.match(await d.locator('h2').innerText(), /diagram\.png/); assert.equal(await d.locator('[data-lightbox-kind]').innerText(), 'uploaded');
    assert.equal(await d.locator('[data-lightbox-pos]').innerText(), '1 of 2', 'only the images of this message, not the answer image');
    assert.equal(await d.locator('[data-lightbox-open]').getAttribute('href'), '/api/attachments/att-a/content'); assert.equal(await d.locator('[data-lightbox-open]').getAttribute('target'), '_blank');
    assert.equal(await d.locator('[data-lightbox-download]').getAttribute('download'), 'diagram.png');
    await t.page.waitForFunction(() => document.querySelector('dialog[open] [data-lightbox-image] img')?.naturalWidth === 320);
    await t.shot(`m732-lightbox-${t.vpName}.png`);
    await t.page.keyboard.press('ArrowRight'); assert.equal(await d.locator('[data-lightbox-pos]').innerText(), '2 of 2'); assert.equal(await d.locator('[data-lightbox-image]').getAttribute('data-src'), '/api/attachments/att-b/content');
    await t.page.keyboard.press('ArrowRight'); assert.equal(await d.locator('[data-lightbox-pos]').innerText(), '1 of 2', 'wraps');
    await t.page.keyboard.press('ArrowLeft'); assert.equal(await d.locator('[data-lightbox-pos]').innerText(), '2 of 2');
    // Tab stays in the dialog.
    for (let i = 0; i < 8; i++) { await t.page.keyboard.press('Tab'); assert.ok(await t.page.evaluate(() => !!document.activeElement?.closest('dialog[open]')), 'focus left the lightbox'); }
    await t.page.keyboard.press('Escape'); await d.waitFor({state: 'detached'});
    assert.ok(await first.evaluate(e => e === document.activeElement), 'focus did not return to the thumbnail');
    // A press outside (on the backdrop) closes it too.
    await first.click(); await d.waitFor(); await t.page.mouse.click(4, 4); await d.waitFor({state: 'detached'});
    await noOverflow(t);
  }},
  {name: 'm732 answer images: attachment: and screenshot addresses draw; external images are never requested and show a muted line with the link', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const hits = []; t.page.on('request', r => { if (/tracker\.example|cdn\.example/.test(r.url())) hits.push(r.url()); });
    await t.page.addInitScript(STREAM); H.fakeChat(t, {}); fakeAtt(t, {records: RECS, bytes: BYTES});
    fake(t.page).route(['GET /api/screenshots/{id}'], r => r.fulfill({status: 200, contentType: 'image/png', body: PNG_B}), {url: new RegExp(`/api/screenshots/${SHOT}$`)});
    await chatOpen(t); await ask(t, 'draw');
    const text = `Result:\n\n![Weekly chart](attachment:att-c)\n\n![page](/api/screenshots/${SHOT})\n\n![pixel](https://tracker.example/p.png?u=1)\n\n![inline](data:image/png;base64,iVBORw0KGgo=)\n\n![bad](attachment:../../etc/passwd)\n\nDone.`;
    await ev(t, 'delta', text); await ev(t, 'done', DONE(text)); await done(t);
    const a = asst(t); await loaded(t, '.msg[data-role=assistant] [data-chat-img]');
    assert.deepEqual(await a.locator('[data-chat-img]').evaluateAll(l => l.map(e => e.dataset.src)), ['/api/attachments/att-c/content', `/api/screenshots/${SHOT}`]);
    assert.equal(await a.locator('[data-chat-img] img').first().getAttribute('alt'), 'Weekly chart');
    const ext = a.locator('.md-img-ext'); assert.equal(await ext.count(), 3);
    assert.match(await ext.nth(0).innerText(), /External image not loaded: pixel https:\/\/tracker\.example\/p\.png\?u=1/); assert.equal(await ext.nth(0).locator('a').getAttribute('rel'), 'noopener noreferrer');
    assert.match(await ext.nth(1).innerText(), /External image not loaded: inline data:image\/png/); assert.equal(await ext.nth(1).locator('a').count(), 0, 'a data: address is not a link');
    assert.match(await ext.nth(2).innerText(), /External image not loaded: bad attachment:\.\.\/\.\.\/etc\/passwd/);
    assert.equal(await t.page.locator('img[src^="https:"], img[src^="data:"], img[src*="tracker"]').count(), 0);
    await t.page.waitForTimeout(300); assert.deepEqual(hits, [], 'an external image was requested');
    const w = await a.locator('[data-chat-img]').first().evaluate(e => [e.getBoundingClientRect().width, e.closest('.m-body').getBoundingClientRect().width]); assert.ok(w[0] <= w[1] + 0.5, 'image wider than the message');
    await noOverflow(t); await a.scrollIntoViewIfNeeded(); await t.shot(`m732-answer-${t.vpName}.png`);
  }},
  {name: 'm732 tool rows: a generated image shows in the summary and the expanded row; a screenshot uses its attachment_id; both open the lightbox', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.addInitScript(STREAM); H.fakeChat(t, {});
    const st = fakeAtt(t, {records: [rec('att-gen1', 'fox.png', 'image/png', PNG_C.length, 'generated'), rec('att-shot1', 'screenshot.png', 'image/png', PNG_A.length, 'screenshot')], bytes: {'att-gen1': PNG_C, 'att-shot1': PNG_A}});
    let legacyShot = 0; fake(t.page).route(['GET /api/screenshots/{id}'], r => { legacyShot++; return r.fulfill({status: 200, contentType: 'image/png', body: PNG_B}); });
    await chatOpen(t); await ask(t, 'make a fox');
    await ev(t, 'tool_call', {id: 'g1', name: 'provider_image_generate', arguments: {prompt: 'a red fox in snow'}});
    await ev(t, 'tool_result', {id: 'g1', name: 'provider_image_generate', output: 'image generated via gemini (image/png, ~9000 bytes).\nattachment_id: att-gen1\nembed: ![A red fox in snow](attachment:att-gen1)'});
    await ev(t, 'tool_call', {id: 'b1', name: 'browser', arguments: {action: 'screenshot'}});
    await ev(t, 'tool_result', {id: 'b1', name: 'browser', output: JSON.stringify({id: SHOT, attachment_id: 'att-shot1', path: '/x/' + SHOT + '.png', title: 'Example Domain'})});
    await ev(t, 'done', DONE('Made it.')); await done(t);
    await asst(t).getByRole('button', {name: '2 tool calls completed'}).press('Enter');
    const gen = asst(t).locator('[data-tool-call=provider_image_generate]'), shot = asst(t).locator('[data-tool-call=browser]');
    const prev = gen.locator('summary img[data-tool-preview]'); await prev.waitFor(); assert.equal(await prev.getAttribute('src'), '/api/attachments/att-gen1/content'); assert.equal(await prev.getAttribute('alt'), '', 'the preview is decorative; the row label names it');
    await t.page.waitForFunction(() => document.querySelector('img[data-tool-preview]')?.naturalWidth > 0);
    await gen.locator('summary').focus(); await t.page.keyboard.press('Enter');
    const gi = gen.locator('[data-generated-image] [data-chat-img]'); await gi.waitFor(); await loaded(t, '[data-generated-image] [data-chat-img]');
    assert.equal(await gi.locator('img').getAttribute('alt'), 'A red fox in snow'); assert.equal(await gi.getAttribute('data-kind'), 'generated');
    await shot.locator('summary').click(); const si = shot.locator('.tc-shot [data-chat-img]'); await si.waitFor(); await loaded(t, '.tc-shot [data-chat-img]');
    assert.equal(await si.getAttribute('data-src'), '/api/attachments/att-shot1/content'); assert.equal(await si.locator('img').getAttribute('data-screenshot'), SHOT); assert.equal(legacyShot, 0, 'the screenshot address was used although attachment_id was sent');
    assert.ok(st.contentGets.includes('att-shot1'));
    await gen.scrollIntoViewIfNeeded(); await t.shot(`m732-toolrows-${t.vpName}.png`);
    await gi.locator('button').click(); const d = lb(t); await d.waitFor(); assert.equal(await d.locator('[data-lightbox-kind]').innerText(), 'generated'); assert.match(await d.locator('h2').innerText(), /fox\.png|A red fox/);
    await t.page.keyboard.press('Escape'); await d.waitFor({state: 'detached'});
    await noOverflow(t);
  }},
  {name: 'm732 zen: the collapsed work line shows a strip of the images its steps made; answer images stay visible; a strip image opens the lightbox', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.addInitScript(STREAM); await t.page.addInitScript(ZEN_ON); H.fakeChat(t, {});
    fakeAtt(t, {records: [rec('att-gen1', 'fox.png', 'image/png', PNG_C.length, 'generated'), rec('att-c', 'chart.png', 'image/png', PNG_A.length, 'generated')], bytes: {'att-gen1': PNG_C, 'att-c': PNG_A}});
    fake(t.page).route(['GET /api/screenshots/{id}'], r => r.fulfill({status: 200, contentType: 'image/png', body: PNG_B}), {url: new RegExp(`/api/screenshots/${SHOT}$`)});
    await chatOpen(t); await ask(t, 'images');
    await ev(t, 'tool_call', {id: 'g1', name: 'provider_image_generate', arguments: {prompt: 'fox'}}); await ev(t, 'tool_result', {id: 'g1', name: 'provider_image_generate', output: 'attachment_id: att-gen1\nembed: ![Fox](attachment:att-gen1)'});
    await ev(t, 'tool_call', {id: 'b1', name: 'browser', arguments: {action: 'screenshot'}}); await ev(t, 'tool_result', {id: 'b1', name: 'browser', output: JSON.stringify({id: SHOT, title: 'Example Domain'})});
    await ev(t, 'tool_call', {id: 'r1', name: 'read', arguments: {path: 'a.rs'}}); await ev(t, 'tool_result', {id: 'r1', name: 'read', output: '     1\tfn main() {}'});
    const text = 'See ![Chart](attachment:att-c)'; await ev(t, 'delta', text); await ev(t, 'done', DONE(text)); await done(t);
    const zw = asst(t).locator('[data-zen-work]'); assert.equal(await zw.count(), 1); assert.equal(await zw.getAttribute('data-open'), 'false');
    const strip = zw.locator('[data-zen-images]'); await strip.waitFor(); assert.equal(await strip.getAttribute('data-zen-images'), '2'); await loaded(t, '[data-zen-images] [data-chat-img]');
    assert.deepEqual(await strip.locator('[data-chat-img]').evaluateAll(l => l.map(e => e.dataset.src)), ['/api/attachments/att-gen1/content', `/api/screenshots/${SHOT}`]);
    const h = await strip.locator('[data-chat-img]').first().boundingBox(); assert.ok(h.height <= 41, 'strip image too tall: ' + h.height);
    assert.equal(await zw.locator('.tcall').count(), 0, 'the rows stay collapsed');
    const ans = asst(t).locator('[data-answer] [data-chat-img]'); await ans.waitFor(); assert.ok(await ans.isVisible(), 'the answer image is hidden in Zen');
    await t.shot(`m732-zen-${t.vpName}.png`);
    await strip.locator('button').first().click(); const d = lb(t); await d.waitFor(); assert.equal(await d.locator('[data-lightbox-pos]').innerText(), '1 of 2'); await t.page.keyboard.press('ArrowRight');
    assert.equal(await d.locator('[data-lightbox-kind]').innerText(), 'screenshot'); await t.page.keyboard.press('Escape'); await d.waitFor({state: 'detached'});
    await noOverflow(t);
  }},
  {name: 'm732 loading and errors: a skeleton holds the space while loading, the box keeps the natural size, a 404 or 500 shows "Image unavailable" with the reason', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.addInitScript(STREAM); H.fakeChat(t, {});
    fakeAtt(t, {records: [rec('att-slow', 'slow.png', 'image/png', PNG_A.length)], bytes: {'att-slow': {delay: 1500, body: PNG_A}, 'att-500': {status: 500, error: 'disk read failed'}}});
    await chatOpen(t); await ask(t, 'show');
    const text = 'Slow: ![slow one](attachment:att-slow)\n\nGone: ![gone one](attachment:att-404)\n\nBroken: ![broken one](attachment:att-500)\n\nAfter the images.';
    await ev(t, 'delta', text); await ev(t, 'done', DONE(text)); await done(t);
    const slow = asst(t).locator('[data-chat-img][data-src="/api/attachments/att-slow/content"]'); await slow.waitFor();
    assert.equal(await slow.getAttribute('data-state'), 'loading'); const sk = await slow.boundingBox(); assert.ok(sk.height > 100, 'no space reserved while loading: ' + sk.height);
    const bad = asst(t).locator('[data-image-unavailable]'); await t.page.waitForFunction(() => document.querySelectorAll('[data-image-unavailable]').length === 2, null, {timeout: 8000});
    assert.match(await bad.nth(0).innerText(), /Image unavailable[\s\S]*gone one\. The controller has no such file \(HTTP 404\)/);
    assert.match(await bad.nth(1).innerText(), /Image unavailable[\s\S]*broken one\. The controller failed to serve it \(HTTP 500\)/);
    await t.shot(`m732-states-${t.vpName}.png`);
    await t.page.waitForFunction(() => document.querySelector('[data-src="/api/attachments/att-slow/content"]')?.dataset.state === 'ok', null, {timeout: 8000});
    const fin = await slow.boundingBox(), mb = await asst(t).locator('.m-body').boundingBox(), want = Math.min(320, mb.width);
    assert.ok(Math.abs(fin.width - want) <= 1.5 && Math.abs(fin.height - want * 200 / 320) <= 1.5, `box ${fin.width}x${fin.height}, expected ${want}x${want * 200 / 320}`);
    await noOverflow(t);
  }}
]);
