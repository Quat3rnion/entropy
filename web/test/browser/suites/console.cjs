// M7.10: the Chat console (surfaces, context header, tool and action cards, activity rail, sticky composer), @tool completion from GET /api/tools,
// and token generation speed (output tok/s) in Chat, Usage and the footer. Controller answers are MOCKED with page.route so the read-only pass writes
// nothing; tests that need real data say so (needs tools) and one WRITE test uses the scratch controller built from 5938ccc or later.
const {suite, assert, Skip, BASE, getJson, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'console');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {fakeChat, SESS, SK, TOOLS, composer, conv, chatOpen, send, sugg, call} = H;
const at = new Date().toISOString();
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const U = (o = {}) => ({input_tokens: 1200, output_tokens: 5400, cache_read_tokens: 800, cache_write_tokens: 100, cost: 0.1234, api_equivalent_cost: null, latency_ms: 90000, records: 4, output_tokens_per_second: 60, ...o});
const tile = (t, k) => t.page.locator(`[data-tile="${k}"]`);
const style = (loc, prop) => loc.evaluate((e, p) => getComputedStyle(e)[p], prop);
const ok = (name, out) => ({text: `${name}\nread succeeded: ${out}`, commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {path: '/a'}}}]});
const fail = name => ({text: `${name}\nread failed: tool error: read /nope: No such file or directory (os error 2)`, commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {path: '/nope'}}}]});
const RESP = {
  'read a': ok('read a', 'alpha\nbeta\ngamma'), 'read nope': fail('read nope'),
  'read cut': ok('read cut', 'x'.repeat(40) + '\n[output truncated]'),
  'read old': {text: 'read old\nread: 12 bytes of output', commands: [], skills: [], tool_calls: ['read'], actions: [{type: 'run_tool', data: {name: 'read', arguments: {}}}]},
  'goal': {text: 'Goal update requested: ship', commands: ['/goal'], skills: [], tool_calls: [], actions: [{type: 'set_goal', data: 'ship'}]},
  'bad': {text: 'Unknown\nCommand /nope was not executed', commands: [], skills: [], tool_calls: [], actions: [{type: 'unknown_command', data: '/nope'}]}
};

module.exports = suite('console', [
  {name: 'composer divider resizes the draft without losing the conversation or toolbar', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const s = SESS('ses-divider', 'Divider review');
    // The last input has an answer: the panel follows a running session whose last input has none, and then shows the run controls.
    const rows = [...Array.from({length: 36}, (_, i) => ({at: s.created_at, role: 'user', text: `Review note ${i}`})), {at: s.created_at, role: 'assistant', text: 'Notes received.'}];
    const st = fakeChat(t, {sessions: [s], transcript: {[s.id]: rows}});
    await chatOpen(t); await H.pick(t, 'Record in session', /Divider review/);
    const chat = conv(t), box = composer(t), handle = t.page.getByRole('separator', {name: 'Message input height'});
    await chat.getByText('Review note 35').waitFor(); await box.fill('Keep this draft\nand its second line.');
    const height = async el => Math.round((await el.boundingBox()).height);
    const contained = () => t.page.waitForFunction(() => {
      const list = document.querySelector('.chat'), toolbar = document.querySelector('[data-composer-toolbar]').getBoundingClientRect();
      const foot = document.querySelector('.foot').getBoundingClientRect();
      return list.scrollHeight > list.clientHeight && toolbar.top >= list.getBoundingClientRect().bottom &&
        document.querySelector('.composer').getBoundingClientRect().bottom <= foot.top + 1 && foot.bottom <= innerHeight + 1;
    }, null, {timeout: 3000});
    await contained();
    const natural = await height(box), transcript = await height(chat);
    await t.shot(`divider-default-${t.vpName}.png`);
    assert.equal(await handle.count(), 1, 'the composer needs a named resize handle');
    assert.equal(await handle.getAttribute('aria-controls'), await box.getAttribute('id'));
    await box.press('Shift+Tab'); await t.page.keyboard.press('Shift+Tab');
    assert.ok(await handle.evaluate(e => e === document.activeElement && e.matches(':focus-visible')), 'Tab order must include the divider');
    const drag = async dy => {
      const r = await handle.boundingBox(), x = r.x + r.width / 2, y = r.y + r.height / 2;
      if (t.vpName === 'mobile') {
        const cdp = await t.ctx.newCDPSession(t.page);
        try { for (const [type, touchPoints] of [['touchStart', [{x, y}]], ['touchMove', [{x, y: y + dy}]], ['touchEnd', []]]) await cdp.send('Input.dispatchTouchEvent', {type, touchPoints}); }
        finally { await cdp.detach(); }
      } else {
        await t.page.mouse.move(x, y); await t.page.mouse.down(); await t.page.mouse.move(x, y + dy, {steps: 4}); await t.page.mouse.up();
      }
    };
    await drag(-64);
    assert.equal(await height(box), natural + 64);
    assert.equal(await height(chat), transcript - 64);
    assert.ok(await chat.evaluate(e => e.scrollHeight - e.clientHeight - e.scrollTop < 2), 'latest output stays visible');
    await chat.evaluate(e => { e.scrollTop = 120; });
    await t.page.locator('[data-jump-latest]').waitFor();
    await drag(32); assert.equal(await height(box), natural + 32);
    await handle.focus(); await handle.press('ArrowUp'); const grown = await height(box);
    assert.ok(grown > natural + 32); await handle.press('ArrowDown'); assert.equal(await height(box), natural + 32);
    await handle.press('End'); await handle.press('ArrowUp');
    assert.equal(Number(await handle.getAttribute('aria-valuenow')), await height(box));
    assert.equal(Number(await handle.getAttribute('aria-valuemax')), await height(box));
    assert.equal(await chat.evaluate(e => Math.round(e.scrollTop)), 120);
    await contained();
    await t.shot(`divider-expanded-${t.vpName}.png`);
    await t.page.setViewportSize({width: t.vp.width, height: 570});
    await contained();
    assert.ok(await height(chat) >= 80, 'a short viewport must keep readable output');
    await handle.press('Home'); await handle.press('ArrowDown'); assert.equal(Number(await handle.getAttribute('aria-valuemin')), await height(box));
    await handle.press('Enter'); assert.equal(await height(box), natural);
    assert.equal(await box.inputValue(), 'Keep this draft\nand its second line.');
    await t.page.getByRole('button', {name: 'Attach or reference'}).click(); await t.page.getByRole('menu', {name: 'Attach or reference'}).waitFor();
    await t.page.keyboard.press('Escape');
    // When zoom leaves too little vertical space for both panes, the page
    // must scroll to the toolbar rather than clip it beneath the footer.
    await t.page.setViewportSize({width: 360, height: 360});
    const attach = t.page.getByRole('button', {name: 'Attach or reference'});
    await attach.click(); await t.page.getByRole('menu', {name: 'Attach or reference'}).waitFor();
    assert.ok(await height(chat) >= 80); assert.equal(st.calls.length, 0);
    await H.noOverflow(t);
  }},
  // ================= Console layout =================
  {name: 'console: a slim header shows project and session state; tool and skill counts sit in the strip under it; the header stays put while the conversation scrolls', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {sessions: [SESS('ses-c1', 'Operator chat')], skills: [SK('review')], respond: Object.fromEntries(Array.from({length: 25}, (_, i) => ['m' + i, {text: 'answer ' + i, commands: [], skills: [], tool_calls: [], actions: []}])), usage: U()});
    await chatOpen(t); const head = t.page.locator('.c-head'), p = t.data.projects.find(x => x.id === t.data.projectId);
    assert.ok((await head.locator('[data-context=project]').innerText()).includes(p.name));
    if (t.vp.width > 760) assert.ok((await head.locator('[data-context=project]').innerText()).includes(t.data.projectId.replace(/^prj-/, '').slice(0, 8)));
    assert.equal(await head.locator('[data-session-label]').innerText(), 'not recorded'); const cat = t.page.locator('[data-catalog]'); await cat.waitFor({state: 'attached'}); assert.match(await cat.textContent(), /2 skills and 7 tools/); assert.equal(await head.locator('[data-catalog]').count(), 0, 'counts are in the header');
    assert.ok((await head.boundingBox()).height <= (t.vp.width > 760 ? 64 : 170), 'the chat header is not slim: ' + (await head.boundingBox()).height);
    assert.equal(await t.page.getByRole('list', {name: 'Built-in tools'}).count(), 0, 'M7.27: tools are not listed as chips'); assert.equal(await t.page.locator('.c-strip').count(), 0, 'M7.27: the strip above the conversation is back');
    await H.pick(t, 'Record in session', /Operator chat/); assert.match(await head.locator('[data-context=session]').innerText(), /^session running/);
    for (let i = 0; i < 25; i++) await send(t, 'm' + i);
    await conv(t).locator('.turn').nth(24).waitFor(); const before = await head.boundingBox(); await conv(t).evaluate(e => { e.scrollTop = 0; }); const after = await head.boundingBox(); assert.equal(Math.round(before.y), Math.round(after.y), 'the header moved with the conversation');
    assert.ok(await conv(t).evaluate(e => e.scrollHeight > e.clientHeight), 'the conversation does not scroll on its own'); await t.shot(`co-header-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'console: user, assistant, tool and system messages are distinct flat surfaces with a role accent; no shadows and no bubble radius', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: RESP, usage: U()}); await chatOpen(t); for (const m of ['read a', 'goal']) await send(t, m); await conv(t).locator('.msg[data-role=tool]').waitFor(); await conv(t).locator('.msg.actions').last().waitFor();
    const get = async role => conv(t).locator(`.msg[data-role=${role}]`).first().evaluate(e => { const c = getComputedStyle(e); return {bg: c.backgroundColor, bl: c.borderLeftColor, bls: c.borderLeftStyle, sh: c.boxShadow, r: c.borderRadius}; });
    const u = await get('user'), a = await get('assistant'), tl = await get('tool'), s = await get('system');
    assert.equal(new Set([u.bg, a.bg, tl.bg, s.bg]).size >= 3, true, 'surfaces are not distinct: ' + JSON.stringify([u.bg, a.bg, tl.bg, s.bg])); assert.equal(new Set([u.bl, a.bl, tl.bl, s.bl]).size, 4, 'role accents are not distinct'); assert.equal(s.bls, 'dashed', 'system rows are dashed');
    for (const x of [u, a, tl, s]) { assert.equal(x.sh, 'none'); assert.equal(x.r, '0px', 'a message has a bubble radius: ' + x.r); }
    const shadows = await t.page.evaluate(() => [...document.querySelectorAll('.console, .console *')].filter(e => getComputedStyle(e).boxShadow !== 'none' && !e.matches('.suggest li.on')).map(e => e.className).slice(0, 5)); assert.deepEqual(shadows, [], 'a shadow is used in the console');
    assert.match(await conv(t).locator('.msg[data-role=user] .m-body p').first().evaluate(e => getComputedStyle(e, '::before').content), />/); assert.match(await style(conv(t).locator('.msg[data-role=user] .m-body p').first(), 'fontFamily'), /mono|Mono|Menlo|Consolas/i); await t.shot('co-surfaces.png');
  }},
  {name: 'console: the composer stays in view at the bottom of the console on a short window and above the footer', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {usage: U()}); await t.page.setViewportSize({width: 1440, height: 640}); await chatOpen(t); const rect = async () => t.page.evaluate(() => { const c = document.querySelector('.composer').getBoundingClientRect(), f = document.querySelector('.foot').getBoundingClientRect(); return {bottom: c.bottom, foot: f.top, vh: innerHeight}; });
    for (const y of [0, 120, 400]) { await t.page.evaluate(v => scrollTo(0, v), y); await t.page.waitForTimeout(100); const r = await rect(); assert.ok(r.bottom <= r.foot + 1 && r.bottom <= r.vh, `composer is under the footer or off screen at scroll ${y}: ${JSON.stringify(r)}`); }
    const cov = await t.page.evaluate(coveredShare, '.composer'); assert.ok(cov.ok >= cov.total - 1, 'composer covered by ' + cov.bad.join(', '));
  }},
  // ================= Tool and action cards =================
  {name: 'tool cards: success and failure are told apart by status, accent and output; the row shows a summary and the output when expanded (M7.28)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: RESP, usage: U()}); await chatOpen(t); await send(t, 'read a'); await send(t, 'read nope'); const tools = conv(t).locator('.msg[data-role=tool]'); await tools.nth(1).waitFor();
    const a = tools.nth(0), b = tools.nth(1); assert.equal(await a.getAttribute('data-ok'), 'true'); assert.equal(await b.getAttribute('data-ok'), 'false'); assert.equal(await a.locator('[data-tool-status]').innerText(), 'succeeded'); assert.equal(await b.locator('[data-tool-status]').innerText(), 'failed');
    assert.notEqual(await style(a, 'borderLeftColor'), await style(b, 'borderLeftColor')); assert.equal((await a.locator('[data-tool-summary]').innerText()).trim(), 'Read /a'); await a.locator('.tcall summary').click(); assert.equal(await a.locator('pre.tc-text').innerText(), 'alpha\nbeta\ngamma', 'the output is not the exact excerpt');
    await b.locator('.tcall summary').click(); assert.match(await b.locator('pre.tc-err').innerText(), /tool error: read \/nope: No such file or directory/);
    assert.doesNotMatch(await conv(t).locator('.msg[data-role=assistant]').allInnerTexts().then(x => x.join('\n')), /alpha|No such file/, 'the tool output leaked into an assistant message'); await t.shot(`co-tools-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'tool cards: an excerpt cut by the controller is marked; an older controller\'s byte count is explained, not presented as output', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: RESP}); await chatOpen(t); await send(t, 'read cut'); const c = conv(t).locator('.msg[data-role=tool]').first(); await c.waitFor(); assert.match(await c.locator('.m-head [data-truncated]').innerText(), /truncated by the controller/); await c.locator('.tcall summary').click(); assert.match(await c.innerText(), /Truncated by the controller at 1200 characters/); assert.doesNotMatch(await c.locator('pre.tc-text').innerText(), /\[output truncated\]/, 'the marker is shown as text instead of a badge');
    await send(t, 'read old'); const o = conv(t).locator('.msg[data-role=tool]').nth(1); await o.waitFor(); assert.equal(await o.locator('[data-tool-status]').innerText(), 'ran'); assert.match(await o.innerText(), /reports only a byte count/);
  }},
  {name: 'action cards: each shows what the controller reported: tool outcome, requested-only actions and refused commands; the JSON expands', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: RESP}); await chatOpen(t); for (const m of ['read a', 'read nope', 'goal', 'bad']) await send(t, m); await conv(t).locator('[data-action=unknown_command]').waitFor();
    const st = await conv(t).locator('.msg.actions [data-action]').evaluateAll(es => es.map(e => [e.dataset.action, e.querySelector('[data-status]').textContent.trim()])); assert.deepEqual(st, [['run_tool', 'succeeded'], ['run_tool', 'failed'], ['set_goal', 'requested, outcome not reported'], ['unknown_command', 'not executed']]);
    const tones = await conv(t).locator('.msg.actions [data-status]').evaluateAll(es => es.map(e => e.dataset.tone)); assert.deepEqual(tones, ['ok', 'bad', 'info', 'bad']); const g = conv(t).locator('[data-action=set_goal]'); await g.locator('summary').click(); await g.getByRole('button', {name: 'Raw', exact: true}).click(); assert.match(await g.locator('[data-raw-action]').innerText(), /"type": "set_goal"/); assert.match(await g.innerText(), /does not report whether it worked/);
    const run = conv(t).locator('[data-action=run_tool]').first(); await run.locator('summary').click(); assert.match(await run.innerText(), /The tool result is in the tool message above/);
  }},
  {name: 'activity rail (M7.27: removed): no Recent actions strip sits above the conversation; actions stay inline in their turn', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {respond: RESP}); await chatOpen(t); assert.equal(await t.page.getByRole('complementary', {name: 'Recent actions'}).count(), 0, 'the Recent actions strip is back');
    for (const m of ['read a', 'goal']) await send(t, m); await conv(t).locator('[data-action=set_goal]').waitFor(); assert.equal(await t.page.locator('[data-recent]').count(), 0); await t.shot(`co-rail-${t.vpName}.png`); await noOverflow(t);
  }},
  // ================= @tool autocomplete =================
  {name: '@tool: the catalog is read from GET /api/tools when the view opens (no POST); typing @ lists the tools; Enter inserts the name with an empty JSON object and the caret inside', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: []}), {url: /\/api\/agents(?:\?.*)?$/});
    const st = fakeChat(t, {respond: {'@read {"path":"/a"}': ok('x', 'hi')}}); await chatOpen(t); assert.ok(st.gets.includes('tools')); assert.equal(st.calls.length, 0); const box = composer(t); await box.fill('run @'); const list = sugg(t, 'Tools'); await list.waitFor();
    assert.deepEqual(await list.locator('[role=option][data-sug-kind=tool]').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), TOOLS.map(x => '@' + x)); assert.match(await list.locator('[role=option][data-sug-kind=tool]').first().innerText(), /built-in tool/); await t.shot(`co-tools-suggest-${t.vpName}.png`);
    const cov = await t.page.evaluate(coveredShare, '.suggest'); assert.equal(cov.ok, cov.total, 'covered by ' + cov.bad.join(', ')); await box.fill('run @re'); assert.deepEqual(await list.locator('[role=option][data-sug-kind=tool]').evaluateAll(es => es.map(e => e.querySelector('b').textContent)), ['@read', '@grep']);
    // M773: agents whose names match are listed before the tools; step down to the first tool.
    const skip = await list.getByRole('option').evaluateAll(es => es.findIndex(e => e.dataset.sugKind === 'tool')); for (let i = 0; i < skip; i++) await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    assert.equal(await box.inputValue(), 'run @read {}'); assert.equal(await box.evaluate(e => e.selectionStart), 11); assert.equal(st.calls.length, 0, 'accepting a suggestion sent the message'); await t.page.keyboard.type('"path":"/a"'); assert.equal(await box.inputValue(), 'run @read {"path":"/a"}');
    await box.fill('@read {"path":"/a"}'); await t.page.keyboard.press('Enter'); await conv(t).locator('.msg[data-role=tool]').waitFor(); assert.deepEqual(st.calls.at(-1), H.chatBody(t, {input: '@read {"path":"/a"}'}));
  }},
  {name: '@tool: an @ inside a word is not a tool; Escape closes the list; a failed or missing tool catalog is said so', needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {toolsStatus: 404}); await chatOpen(t); assert.match(await t.page.locator('.composer').innerText(), /Tools could not be loaded, so they are not suggested: .*not found \(404\)/); await composer(t).fill('@'); assert.equal(await t.page.locator('[role=option][data-sug-kind=tool]').count(), 0); // Agents may still be listed.
    assert.doesNotMatch(await t.page.locator('[data-catalog]').textContent().catch(() => ''), /tools/, 'a tool count was shown without a catalog');
    await fake(t.page).unroute(['GET /api/tools']); await fake(t.page).route(['GET /api/tools'], r => json(r, TOOLS)); await t.page.reload(); await t.page.locator('#view-chat').waitFor({state: 'attached'}); await t.go('chat'); await composer(t).waitFor(); await t.page.waitForTimeout(300);
    await composer(t).fill('mail@re'); assert.equal(await sugg(t, 'Tools').count(), 0); await composer(t).fill('@gl'); await sugg(t, 'Tools').waitFor(); await t.page.keyboard.press('Escape'); assert.equal(await t.page.getByRole('listbox').count(), 0); assert.equal(await composer(t).inputValue(), '@gl');
  }},
  {name: '@tool on the real controller: the header count and the suggestions equal GET /api/tools', needs: ['tools', 'project'], allowResourceErrors: true, fn: async t => {
    const real = (await getJson(BASE + 'api/tools')).map(x => (typeof x === 'string' ? x : x.name)); await chatOpen(t); await t.page.locator('[data-catalog]').waitFor({state: 'attached'}); assert.match(await t.page.locator('[data-catalog]').textContent(), new RegExp(` ${real.length} tools`)); await composer(t).fill('@'); const list = sugg(t, 'Tools'); await list.waitFor();
    assert.deepEqual(await list.locator('[role=option][data-sug-kind=tool]').evaluateAll(es => es.map(e => e.querySelector('b').textContent.slice(1))), [...real].sort().slice(0, 8)); await composer(t).fill('@re'); assert.ok((await list.getByRole('option').allInnerTexts()).some(x => x.startsWith('@read')));
  }},
  // ================= Token generation speed =================
  {name: 'speed: usage expands above the editor without covering it or losing a draft; the detailed tiles stay in Control Center', viewports: ['desktop', 'laptop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    fakeChat(t, {usage: U({output_tokens_per_second: 60})}); await chatOpen(t); const f = t.page.locator('[data-speed]'); await f.waitFor(); await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.state === 'known');
    assert.equal((await f.innerText()).replace(/\s+/g, ' ').toLowerCase(), 'usage 60.0 tok/s all sessions'); assert.equal(await f.getAttribute('data-source'), 'controller'); assert.equal(await t.page.locator('.topbar [data-speed], .topbar .u-tile, .c-head [data-speed], .c-head .u-tile').count(), 0, 'speed is in a header');
    const g = await t.page.evaluate(() => { const a = document.querySelector('[data-speed]').getBoundingClientRect(), c = document.querySelector('.composer-box').getBoundingClientRect(), comp = document.querySelector('.composer').getBoundingClientRect(); return {gap: c.top - a.bottom, inComposer: a.top >= comp.top - 20 && a.bottom <= c.top + 6, right: a.right, vw: innerWidth, pos: getComputedStyle(document.querySelector('[data-speed]')).position, z: getComputedStyle(document.querySelector('[data-speed]')).zIndex}; });
    assert.ok(g.inComposer && g.gap <= 24 && g.gap >= 4, 'the indicator is not immediately above the composer: ' + JSON.stringify(g)); assert.equal(g.pos, 'static'); assert.equal(g.z, 'auto'); assert.ok(g.right <= g.vw + 1);
    assert.equal(await t.page.locator('.u-tile').count(), 0, 'the large usage tiles are still in the chat'); assert.equal(await t.page.locator('.u-strip').count(), 0); const cov = await t.page.evaluate(coveredShare, '[data-speed]'); assert.ok(cov.ok >= cov.total - 2, 'indicator covered by ' + cov.bad.join(', '));
    await composer(t).fill('Keep this draft');
    await f.press('Enter');
    const info = t.page.locator('.usage-breakdown');
    assert.match(await info.innerText(), /Output tokens\s*5,400/);
    assert.match(await info.innerText(), /Input tokens\s*1,200/);
    const pos = await info.boundingBox();
    assert.ok(pos.y + pos.height < (await composer(t).boundingBox()).y);
    await noOverflow(t); await t.shot(`co-speed-${t.vpName}.png`);
    await f.press('Space'); assert.ok(await info.isHidden());
    assert.equal(await composer(t).inputValue(), 'Keep this draft');
    await f.click(); await info.getByRole('button', {name: /detailed usage/}).click(); await t.page.getByRole('heading', {name: 'Usage, all sessions'}).waitFor(); assert.match(await t.page.locator('[data-tile=speed]').first().innerText(), /60\.0\s*tok\/s/);
  }},
  {name: 'speed: a null speed shows "unknown"; unavailable usage says so; a controller without the field gets a derived value marked in the tooltip; nothing else is invented', needs: ['project'], allowResourceErrors: true, fn: async t => {
    let mode = 'null'; fakeChat(t, {usage: () => mode === 'null' ? U({output_tokens_per_second: null, records: 3}) : mode === 'none' ? U({input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, latency_ms: 0, records: 0, output_tokens_per_second: null}) : (({output_tokens_per_second, ...u}) => u)(U({output_tokens: 500, latency_ms: 10000}))});
    await chatOpen(t); const f = t.page.locator('[data-speed]'); await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.state === 'unknown'); assert.equal((await f.innerText()).replace(/\s+/g, ' ').toLowerCase(), 'usage unknown tok/s all sessions'); assert.match(await f.getAttribute('title'), /reports no timing for these records/); assert.equal(await f.locator('.sf-v').evaluate(e => e.classList.contains('unk')), true);
    mode = 'none'; await composer(t).fill('hi'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => /No usage has been recorded yet/.test(document.querySelector('[data-speed]')?.title ?? ''), null, {timeout: 5000}); assert.match(await f.innerText(), /unknown/);
    mode = 'derived'; await composer(t).fill('again'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.source === 'derived', null, {timeout: 5000}); assert.match(await f.innerText(), /50\.0\s*tok\/s/); assert.match(await f.getAttribute('title'), /Derived in this page/);
    await fake(t.page).unroute(['GET /api/usage']); await fake(t.page).route(['GET /api/usage'], r => json(r, {error: 'usage ledger is locked'}, 500)); await composer(t).fill('x'); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => /unavailable/.test(document.querySelector('[data-speed]')?.textContent ?? '')); assert.match(await f.getAttribute('title'), /usage ledger is locked/); await t.shot('co-speed-unknown.png');
  }},
  {name: 'speed: with a recorded session the indicator reads ?session= and says "this session"; without one it reads all sessions', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = fakeChat(t, {sessions: [SESS('ses-s1', 'Session one')], usage: q => (q ? U({output_tokens_per_second: 12.5, output_tokens: 100, records: 1}) : U({output_tokens_per_second: 80}))}); await chatOpen(t); await t.page.waitForFunction(() => /80\.0/.test(document.querySelector('[data-speed]')?.textContent ?? '')); assert.match(await t.page.locator('[data-speed]').innerText(), /all sessions/);
    await H.pick(t, 'Record in session', /Session one/); await t.page.waitForFunction(() => /12\.5/.test(document.querySelector('[data-speed]')?.textContent ?? '')); assert.ok(st.gets.includes('usage ses-s1')); assert.match(await t.page.locator('[data-speed]').innerText(), /this session/); assert.match(await t.page.locator('[data-speed]').getAttribute('title'), /Scope: this session/);
  }},
  {name: 'speed: Control Center Usage shows the speed tile for all sessions and for one session chosen from the loaded sessions; the footer says the speed or that it is unknown', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeChat(t, {sessions: [SESS('ses-u1', 'Session one')], usage: q => (q ? U({output_tokens_per_second: null, records: 2}) : U({output_tokens_per_second: 33.3}))}); await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Usage', exact: true}).click(); await tile(t, 'speed').first().waitFor();
    assert.match(await t.page.getByRole('group', {name: 'Usage of all sessions'}).locator('[data-tile=speed]').innerText(), /33\.3\s*tok\/s/); assert.match(await t.page.locator('.foot').innerText(), /output 33\.3 tok\/s/);
    await H.pick(t, 'Session', /Session one/); const g = t.page.getByRole('group', {name: 'Usage of the selected session'}); await g.waitFor(); assert.equal((await g.locator('[data-tile=speed]').innerText()).replace(/\s+/g, ' ').toLowerCase(), 'output speed unknown'); assert.match(await g.locator('[data-speed-note]').innerText(), /reports no timing/);
    await noOverflow(t); await t.shot(`co-usage-${t.vpName}.png`);
  }},
  {name: 'speed on the real controller: the tile equals what GET /api/usage reports (unknown when there is no usage or no field)', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const u = await getJson(BASE + 'api/usage'); await chatOpen(t); await t.page.locator('[data-speed]').waitFor(); await t.page.waitForFunction(() => document.querySelector('[data-speed]')?.dataset.state !== 'loading'); const has = 'output_tokens_per_second' in u && typeof u.output_tokens_per_second === 'number'; const derived = !('output_tokens_per_second' in u) && u.records > 0 && u.latency_ms > 0;
    const text = (await t.page.locator('[data-speed]').innerText()).replace(/\s+/g, ' ').toLowerCase(); if (has || derived) assert.match(text, /^usage [\d,.]+ tok\/s/); else assert.match(text, /^usage unknown tok\/s/);
    console.log(`#   real /api/usage: ${JSON.stringify(u)}`);
  }},
  // ================= 360px =================
  {name: 'chat console at 360px: the slim header, actions, tool output, usage summary and suggestions fit', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const wide = 'W'.repeat(300); fakeChat(t, {respond: {go: ok('go', wide + '\n' + wide), 'read nope': fail('read nope')}, usage: U(), skills: [SK('review')]}); await chatOpen(t); await send(t, 'go'); await send(t, 'read nope'); await conv(t).locator('.turn').nth(1).waitFor(); await noOverflow(t);
    const m = await t.page.evaluate(() => { const q = s => document.querySelector(s), strip = q('[data-composer-toolbar]'); return {stripScroll: strip.scrollWidth > strip.clientWidth, stripRight: strip.getBoundingClientRect().right, chat: q('.chat').scrollWidth - q('.chat').clientWidth, consoleRight: q('.console').getBoundingClientRect().right, speedRight: q('[data-speed]').getBoundingClientRect().right, topbar: q('.topbar').getBoundingClientRect().height}; });
    assert.ok(m.stripRight <= 361 && m.consoleRight <= 361 && m.speedRight <= 361, JSON.stringify(m)); assert.ok(m.chat <= 1, 'the conversation overflows sideways: ' + m.chat); assert.ok(m.topbar <= 130, 'the header is too tall at 360px: ' + m.topbar);
    await composer(t).fill('@'); await sugg(t, 'Tools').waitFor(); await noOverflow(t); const cov = await t.page.evaluate(coveredShare, '.suggest'); assert.equal(cov.ok, cov.total, 'suggestions covered by ' + cov.bad.join(', ')); await t.page.keyboard.press('Escape');
    await t.page.locator('.composer').scrollIntoViewIfNeeded(); const r = await t.page.evaluate(() => { const c = document.querySelector('.composer').getBoundingClientRect(), f = document.querySelector('.foot').getBoundingClientRect(); return c.bottom <= f.top + 1; }); assert.ok(r, 'the composer sits under the footer'); await t.shot('co-mobile.png');
  }},
  {name: 'permissions: a policy wrapped in {"Ok": ...} (the old controller shape) is reported as an unexpected shape, not unwrapped', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakePerm(t); await fake(t.page).route(['GET /api/permissions/{agent}'], r => json(r, {Ok: {default: 'allow', rules: []}}), {url: /\/api\/permissions\/reviewer$/}); await H.cc(t, 'Tool permissions'); await H.pick(t, 'Agent', /reviewer/); await t.page.waitForTimeout(300); assert.match(await H.panel(t).innerText(), /Could not read the policy for reviewer: The controller answered with an unexpected permission shape/);
  }},
  {name: 'WRITE console on the real controller: a real @read succeeds with its output previewed, a missing file fails, the rail and the speed strip follow, and the session records "controller handled N chat actions"', writes: true, needs: ['project', 'directory', 'tools'], allowResourceErrors: true, fn: async t => {
    await chatOpen(t); const sess = await H.startRecorded(t); await t.page.getByRole('button', {name: /^Session: Operator chat/}).waitFor(); assert.match(await t.page.locator('[data-context=session]').innerText(), /^session/);
    const file = 'README.md', want = (await getJson(`${BASE}api/fs/read?project=${encodeURIComponent(t.data.projectId)}&path=README.md`)).text.trim();
    await send(t, `@read {"path":"${file}"}`); const good = conv(t).locator('.msg[data-role=tool]').first(); await good.waitFor(); assert.equal(await good.getAttribute('data-ok'), 'true'); assert.equal(await good.locator('[data-tool-status]').innerText(), 'succeeded'); await good.locator('.tcall summary').click(); assert.ok((await good.locator('[data-tool-result]').innerText()).includes(want.split('\n')[0]), 'the output is not the file content');
    await send(t, '@read {"path":"missing-browser-fixture.md"}'); const bad = conv(t).locator('.msg[data-role=tool]').nth(1); await bad.waitFor(); assert.equal(await bad.getAttribute('data-ok'), 'false'); await bad.locator('.tcall summary').click(); assert.match(await bad.locator('[data-tool-result]').innerText(), /file not found: missing-browser-fixture\.md\. Use glob to locate the file\./);
    assert.deepEqual(await conv(t).locator('.msg[data-role=tool] [data-tool-status]').allInnerTexts().then(x => x.map(s => s.trim())), ['succeeded', 'failed']); await send(t, '@read {"path":"/etc/hostname"} then secret API_TOKEN=hunter2hunter2'); await conv(t).locator('.msg[data-role=tool]').nth(2).waitFor();
    const tr = (await call('GET', `/sessions/${sess.id}/transcript`)).body; assert.ok(tr.some(m => m.role === 'system' && /^controller handled \d+ chat actions$/.test(m.text)), 'no handled-actions entry in the transcript');
    assert.ok(!(await conv(t).innerText()).includes('hunter2hunter2'), 'a secret is shown'); await t.page.locator('[data-speed]').waitFor(); await t.shot('co-real.png');
  }}
]);
