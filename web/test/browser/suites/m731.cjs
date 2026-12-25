// M7.31: operator interactions and openui-lang. Answer text with ```openui-lang blocks is drawn in place (every component), and a Button sends a
// chat message; per-card decisions are collected. Interaction cards (question, render ui and html, secret) arrive live through the stream
// (window.__sse, as in m726/m729) and from transcripts; the interactions API is a stateful mock (page.route), so nothing reaches the controller.
// The html page runs in a frame with sandbox="allow-scripts" only and a strict CSP; it cannot reach parent.document. The inspector shows the
// questions a blocked card waits on; the header inbox counts pending interactions and links to them. Browser screenshots show in the tool row.
// The live test only reads GET /api/interactions and checks the inbox against it.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm731');
const {json, emptyCardRead, light} = require('./_shared.cjs');
const http = require('node:http');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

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
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = text => ({text, model: 'Halogen:halogen-v2-abliterated', thinking: null, tool_calls: [], actions: [], commands: [], skills: []});
const done = t => t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
const lastCall = t => t.page.evaluate(() => window.__sse.calls.at(-1)?.input);
const fence = src => '```openui-lang\n' + src + '\n```';
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64');
const AT = new Date(Date.now() - 120000).toISOString();

const Q = {questions: [
  {question: 'Which colour should the button use?', header: 'Colour', options: [{label: 'Blue (Recommended)', description: 'Matches the accent'}, {label: 'Red', description: 'Stands out'}]},
  {question: 'Which extras?', header: 'Extras', multiple: true, options: [{label: 'Tests', description: 'Add a test'}, {label: 'Docs', description: 'Update the docs'}]}
]};
const ALL = String.raw`root = Stack([intro, row, tabs, more, chart, line, steps, form, actions, odd])
intro = Text("## Release plan\nThe \"quoted\" word stays.")
row = Row([Badge("ready", "success"), Stat("Tests", 42, "+3", "success"), Progress("Build", 3, 4)])
tabs = Tabs([Tab("Facts", [KeyValue([{label: "Owner", value: "ops"}, {label: "Size", value: 3}])]), Tab("Rows", [Table(["Name", "Count"], [["alpha", 1], ["beta", 2]])])])
more = Details("More", [Callout("Careful **now**", "warning", "Note"), Card("Inner", ["plain child"])])
chart = BarChart(["Mon", "Tue", "Wed"], [Series("Runs", [3, 5, 4]), Series("Fails", [1, 0, 2])], "runs")
line = LineChart(["a", "b", "c"], [Series("Latency", [10, 12.5, 9])], "ms")
steps = Steps([{title: "Read", status: "done"}, {title: "Edit", markdown: "now", status: "current"}, "Ship"])
form = Stack([Choice("size", ["S", {label: "Large", value: "L", description: "big"}], "Size"), Choice("tags", ["x", "y"], "Tags", true), Input("notes", "Notes", "type here"), DateInput("when", "When"), Slider("pct", 0, 100, "Percent", 5, 20, "%")])
actions = Row([Button("Accept", "primary", "yes"), Button("Reject", "destructive")])
odd = Fancy(1)`;

// A stateful fake of the M58 interactions API. Writes are answered here, so nothing reaches the controller.
function fakeIx(t, rows = []) {
  const st = {rows: new Map(rows.map(r => [r.id, {state: 'pending', answer: null, summary: null, answered_at: null, card_id: null, session_id: null, project_id: t.data.projectId, agent: 'orchestrator', created_at: AT, ...r}])), posts: [], gets: []};
  st.add = r => st.rows.set(r.id, {state: 'pending', answer: null, summary: null, card_id: null, session_id: null, project_id: t.data.projectId, agent: 'orchestrator', created_at: AT, ...r});
  fake(t.page).route(['GET /api/interactions', 'GET /api/interactions/{id}', 'POST /api/interactions/{id}/answer', 'POST /api/interactions/{id}/decline', 'POST /api/interactions/{id}/secret'], r => {
    const req = r.request(), u = new URL(req.url()), parts = u.pathname.split('/').slice(2); // ['interactions', id?, verb?]
    if (req.method() === 'GET' && parts.length === 1) {
      st.gets.push(u.search); const q = u.searchParams;
      return json(r, [...st.rows.values()].filter(x => (!q.get('project') || x.project_id === q.get('project')) && (!q.get('card') || x.card_id === q.get('card')) && (!q.get('session') || x.session_id === q.get('session')) && (q.get('state') === 'all' || x.state === 'pending')));
    }
    const id = decodeURIComponent(parts[1] ?? ''), row = st.rows.get(id);
    if (!row) return json(r, {error: `interaction ${id} not found`}, 404);
    if (req.method() === 'GET') { st.gets.push('row ' + id); return json(r, row); }
    const body = JSON.parse(req.postData() || '{}'); st.posts.push({id, verb: parts[2], body});
    if (row.state !== 'pending') return json(r, {error: 'interaction is no longer pending'}, 409);
    if (parts[2] === 'decline') Object.assign(row, {state: 'declined', answered_at: new Date().toISOString()});
    else if (parts[2] === 'secret') Object.assign(row, {state: 'answered', answer: {name: row.payload.save_as ?? id}, answered_at: new Date().toISOString()});
    else Object.assign(row, {state: 'answered', answer: body.answer, summary: body.summary ?? null, answered_at: new Date().toISOString()});
    return json(r, row);
  }, {url: /\/api\/interactions(\/[^?]*)?(\?.*)?$/});
  return st;
}
async function open(t, {chat = {}, ix = [], zen = false} = {}) {
  await t.page.addInitScript(STREAM); if (zen) await t.page.addInitScript(ZEN_ON);
  const st = fakeIx(t, ix); H.fakeChat(t, chat); await chatOpen(t); return st;
}
const card = (t, id) => conv(t).locator(`[data-interaction="${id}"]`);

module.exports = suite('m731', [
  {name: 'm731 openui: an answer block draws every component; a parse error shows its source; a Button sends the chat message and the block stops', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'plan');
    const text = `Here is the plan.\n\n${fence(ALL)}\n\nAnd a broken one:\n\n${fence('root = Stack([Text("open')}\n\nDone.`;
    await ev(t, 'delta', text); await ev(t, 'done', DONE(text)); await done(t);
    const a = asst(t), blocks = conv(t).locator('.msg[data-role=assistant] .oui'); assert.equal(await blocks.count(), 2);
    const b = blocks.first(); assert.equal(await b.getAttribute('data-openui'), 'ok');
    const kinds = await b.locator('[data-oui]').evaluateAll(es => [...new Set(es.map(e => e.dataset.oui))].sort());
    for (const k of ['Badge', 'Button', 'Callout', 'Card', 'Choice', 'DateInput', 'Details', 'Input', 'KeyValue', 'Progress', 'Slider', 'Stat', 'Steps', 'Tabs', 'Text', 'Unknown']) assert.ok(kinds.includes(k), `missing ${k}: ${kinds}`);
    assert.match(await b.locator('[data-oui=Unknown]').innerText(), /Unsupported component Fancy/);
    assert.match(await b.locator('[data-oui=Text] .md-h2').first().innerText(), /Release plan/); assert.match(await b.innerText(), /The "quoted" word stays\./);
    // Tabs by keyboard: the Table is in the second tab.
    const tab1 = b.getByRole('tab', {name: 'Facts'}); await tab1.focus(); await t.page.keyboard.press('ArrowRight');
    assert.equal(await b.getByRole('tab', {name: 'Rows'}).getAttribute('aria-selected'), 'true'); assert.equal(await b.locator('[data-oui=Table] td[data-label=Name]').first().innerText(), 'alpha');
    // Charts: inline SVG with a title, the chart tokens, and a data table.
    const bar = b.locator('[data-oui-chart=bar]'), line = b.locator('[data-oui-chart=line]');
    assert.equal(await bar.locator('svg[role=img] > title').count(), 1); assert.equal(await bar.locator('rect').count(), 6); assert.equal(await line.locator('circle').count(), 3);
    assert.equal(await bar.locator('rect').first().getAttribute('fill'), 'var(--chart-1)'); assert.match(await bar.locator('desc').textContent(), /Bar chart of Runs, Fails over 3 points, in runs/);
    assert.equal(await bar.locator('.oui-data table td').count(), 9);
    assert.match(await b.locator('[data-oui=Steps] li[data-status=current]').innerText(), /Edit/);
    // The broken block: the error and its source, never a blank space.
    const bad = blocks.nth(1); assert.equal(await bad.getAttribute('data-openui'), 'error'); assert.match(await bad.locator('[data-openui-error]').innerText(), /line 1: the string is not closed/); assert.match(await bad.locator('pre').innerText(), /root = Stack/);
    await noOverflow(t); await b.scrollIntoViewIfNeeded(); await t.shot(`m731-openui-${t.vpName}.png`);
    // Fill the fields (keyboard for the radio) and press Accept: one chat message with the values.
    const large = b.getByRole('radio', {name: /Large/}); await large.focus(); await t.page.keyboard.press('Space'); assert.ok(await large.isChecked());
    await b.getByRole('checkbox', {name: 'y'}).check(); await b.getByLabel('Notes').fill('ship it');
    await t.page.evaluate(() => { window.__sse.ctl = null; });
    const acc = b.getByRole('button', {name: 'Accept'}); await acc.focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => window.__sse.ctl);
    assert.equal(await lastCall(t), '[Accept] yes\nSize: L; Tags: y; Notes: ship it; Percent: 20 %');
    await b.locator('[data-openui-sent]').waitFor(); assert.ok(await acc.isDisabled(), 'the block still takes actions'); assert.ok(await b.getByRole('button', {name: 'Reject'}).isDisabled());
    assert.equal(await conv(t).locator('.msg[data-role=user] .m-body').last().innerText().then(s => s.split('\n')[0]), '[Accept] yes');
  }},
  {name: 'm731 openui decisions: buttons in several cards are collected and sent together; Send choices sends early', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await open(t); await ask(t, 'decide');
    const prog = 'root = Stack([Card("Colour", [Row([Button("Blue", "primary", "b"), Button("Red")])]), Card("Speed", [Button("Fast"), Button("Slow")]), Card("Scope", [Button("All"), Button("Some")])])';
    const text = fence(prog); await ev(t, 'done', DONE(text)); await done(t);
    const b = conv(t).locator('.msg[data-role=assistant] .oui').nth(0); assert.match(await b.locator('[data-openui-choices]').innerText(), /0 of 3 decisions/);
    const calls = async () => t.page.evaluate(() => window.__sse.calls.length), n0 = await calls();
    await b.getByRole('button', {name: 'Blue'}).click(); assert.equal(await b.getByRole('button', {name: 'Blue'}).getAttribute('aria-pressed'), 'true'); assert.equal(await calls(), n0, 'one decision sent the message');
    await b.getByRole('button', {name: 'Slow'}).click(); assert.match(await b.locator('[data-openui-choices]').innerText(), /2 of 3/);
    await b.locator('.oui-card[data-decided=true]').first().waitFor(); await t.shot('m731-decisions.png');
    await t.page.evaluate(() => { window.__sse.ctl = null; }); await b.locator('[data-send-choices]').click(); await t.page.waitForFunction(() => window.__sse.ctl);
    assert.equal(await lastCall(t), 'Colour: [Blue] b\nSpeed: [Slow]'); assert.ok(await b.getByRole('button', {name: 'All'}).isDisabled());
    // All decisions made: sent at once.
    await ev(t, 'done', DONE('ok')); await done(t); await ask(t, 'again'); await ev(t, 'done', DONE(text)); await done(t);
    const c = conv(t).locator('.msg[data-role=assistant] .oui').nth(1); await t.page.evaluate(() => { window.__sse.ctl = null; });
    await c.getByRole('button', {name: 'Red'}).click(); await c.getByRole('button', {name: 'Fast'}).click(); await c.getByRole('button', {name: 'Some'}).click(); await t.page.waitForFunction(() => window.__sse.ctl);
    assert.equal(await lastCall(t), 'Colour: [Red]\nSpeed: [Fast]\nScope: [Some]');
  }},
  {name: 'm731 question: a live card answers by keyboard (Recommended marked, Other in own words) and another declines; answered cards are read-only', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t, {ix: [{id: 'intr-q1', kind: 'question', payload: Q}, {id: 'intr-q2', kind: 'question', payload: {questions: [{question: 'Deploy now?', header: 'Deploy', options: []}]}}]});
    await ask(t, 'ask me'); await ev(t, 'tool_call', {id: 'c1', name: 'question', arguments: Q}); await ev(t, 'interaction', {id: 'intr-q1', kind: 'question', payload: Q});
    const c = card(t, 'intr-q1'); await c.waitFor(); assert.equal(await c.getAttribute('data-state'), 'pending');
    assert.deepEqual(await c.locator('[data-ia-header]').allInnerTexts(), ['Colour', 'Extras']);
    const rec = c.locator('.ia-opt[data-recommended=true]'); assert.equal(await rec.count(), 1); assert.match(await rec.innerText(), /^Blue\s+Recommended/); assert.match(await rec.innerText(), /Matches the accent/);
    assert.equal(await c.locator('input[type=radio]').count(), 3); assert.equal(await c.locator('input[type=checkbox]').count(), 3);
    await noOverflow(t); await c.scrollIntoViewIfNeeded(); await t.shot(`m731-question-${t.vpName}.png`);
    // Send without answers: the problems show and nothing is posted.
    await c.locator('[data-ia-send]').click(); assert.equal(await c.locator('[data-problem]').count(), 2); assert.equal(st.posts.length, 0);
    const blue = c.getByRole('radio', {name: /Blue/}); await blue.focus(); await t.page.keyboard.press('Space');
    const other = c.locator('[data-ia-other]').nth(1); await other.focus(); await t.page.keyboard.press('Space'); await c.locator('[data-ia-text]').fill('Only the changelog');
    await c.locator('[data-ia-note]').fill('thanks'); const send = c.locator('[data-ia-send]'); await send.focus(); await t.page.keyboard.press('Enter');
    await c.locator('[data-ia-answers]').waitFor();
    assert.deepEqual(st.posts.at(-1), {id: 'intr-q1', verb: 'answer', body: {answer: {answers: [['Blue (Recommended)'], 'Only the changelog'], note: 'thanks'}}});
    assert.equal(await c.getAttribute('data-state'), 'answered'); assert.deepEqual(await c.locator('[data-ia-answer]').allInnerTexts(), ['Blue', 'Only the changelog']); assert.equal(await c.locator('[data-ia-answer-note]').innerText(), 'thanks');
    assert.equal(await c.locator('input').count(), 0, 'an answered card still has inputs');
    // The stream reports it resolved: the card reads the row again and stays answered.
    await ev(t, 'interaction_resolved', {id: 'intr-q1', state: 'answered'}); await t.page.waitForTimeout(200); assert.ok(st.gets.includes('row intr-q1'));
    await ev(t, 'interaction', {id: 'intr-q2', kind: 'question', payload: st.rows.get('intr-q2').payload});
    const d = card(t, 'intr-q2'); await d.waitFor(); assert.equal(await d.locator('[data-ia-text]').count(), 1, 'a question without options is free text');
    await d.locator('[data-ia-decline]').click(); await d.locator('[data-ia-declined]').waitFor();
    assert.deepEqual(st.posts.at(-1), {id: 'intr-q2', verb: 'decline', body: {}}); assert.equal(await d.getAttribute('data-state'), 'declined');
    await ev(t, 'done', DONE('Thanks.')); await done(t); assert.equal(await c.count(), 1, 'the card left the turn after done');
    await noOverflow(t); await c.scrollIntoViewIfNeeded(); await t.shot(`m731-question-answered-${t.vpName}.png`);
  }},
  {name: 'm731 render: a ui page answers with its button; an html page runs in a strict sandbox, cannot reach the parent, sizes itself and submits through the bridge', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const ui = 'root = Stack([Text("Pick a **layout**"), Choice("layout", ["Grid", "List"], "Layout"), Row([Button("Accept", "primary"), Button("Redo")])])';
    const html = `<h1 style="color:var(--accent)">Layout preview</h1><p id="p">Pick one.</p><div style="height:420px;border:1px solid var(--line)">tall</div>
      <button id="ok" onclick="window.entropy.submit({button: 'Accept', values: {cols: 3}}, 'Three columns')">Accept</button>`;
    const st = await open(t, {ix: [{id: 'intr-r1', kind: 'render', payload: {title: 'Layout', ui, await: 'now'}}, {id: 'intr-r2', kind: 'render', payload: {title: 'Preview', html, await: 'later'}}, {id: 'intr-r3', kind: 'render', payload: {title: 'Display only', html: '<p>Just look</p>', await: 'none'}, state: 'answered'}]});
    await ask(t, 'show'); await ev(t, 'interaction', {id: 'intr-r1', kind: 'render', payload: st.rows.get('intr-r1').payload});
    const r1 = card(t, 'intr-r1'); await r1.locator('.oui').waitFor(); assert.match(await r1.innerText(), /Pick a layout/);
    await r1.getByRole('radio', {name: 'List'}).check(); await r1.getByRole('button', {name: 'Accept'}).click(); await r1.locator('[data-ia-render-answer]').waitFor();
    assert.deepEqual(st.posts.at(-1), {id: 'intr-r1', verb: 'answer', body: {answer: {button: 'Accept', values: {layout: 'List'}}, summary: '[Accept]\nLayout: List'}});
    assert.match(await r1.locator('[data-ia-render-answer]').innerText(), /Answered: \[Accept\]/);
    // html in the sandbox
    await ev(t, 'interaction', {id: 'intr-r2', kind: 'render', payload: st.rows.get('intr-r2').payload});
    const r2 = card(t, 'intr-r2'), fr = r2.locator('iframe[data-render-frame]'); await fr.waitFor();
    assert.equal(await fr.getAttribute('sandbox'), 'allow-scripts');
    const doc = await fr.getAttribute('srcdoc'); assert.ok(doc.indexOf("Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'none'; frame-src 'none'; form-action 'none'\"") > 0);
    assert.ok(doc.indexOf('Content-Security-Policy') < doc.indexOf('<h1'), 'the CSP is not before the page');
    const frame = await (await fr.elementHandle()).contentFrame(); await frame.waitForSelector('#ok');
    assert.equal(await frame.evaluate(() => { try { return parent.document ? 'reached' : 'none'; } catch (e) { return 'threw'; } }), 'threw', 'the page reached the parent document');
    assert.equal(await frame.evaluate(() => { try { return localStorage.length; } catch (e) { return 'threw'; } }), 'threw', 'the page reached storage');
    assert.equal(await frame.evaluate(() => typeof window.entropy.submit + ' ' + window.entropy.canSubmit), 'function true');
    assert.ok(await frame.evaluate(() => getComputedStyle(document.querySelector('h1')).color !== ''), 'no theme');
    await t.page.waitForFunction(() => parseFloat(document.querySelector('[data-interaction="intr-r2"] iframe').style.height) > 400, null, {timeout: 5000});
    // A message from the parent window itself, with any channel, is ignored.
    await t.page.evaluate(() => window.postMessage({type: 'submit', channel: 'x', data: 1}, '*')); await t.page.waitForTimeout(150); assert.equal(st.posts.filter(p => p.id === 'intr-r2').length, 0);
    await noOverflow(t); await r2.scrollIntoViewIfNeeded(); await t.shot(`m731-render-html-${t.vpName}.png`);
    await frame.click('#ok'); await r2.locator('[data-ia-render-answer]').waitFor();
    assert.deepEqual(st.posts.at(-1), {id: 'intr-r2', verb: 'answer', body: {answer: {button: 'Accept', values: {cols: 3}}, summary: 'Three columns'}});
    // A second submit after the answer is not sent.
    const n = st.posts.length; await frame.evaluate(() => window.entropy.submit({again: true})).catch(() => {}); await t.page.waitForTimeout(200); assert.equal(st.posts.length, n);
    // Display only: the page shows, with no answer controls.
    await ev(t, 'interaction', {id: 'intr-r3', kind: 'render', payload: st.rows.get('intr-r3').payload});
    const r3 = card(t, 'intr-r3'); await r3.locator('[data-ia-display]').waitFor(); assert.equal(await r3.locator('[data-ia-decline]').count(), 0);
    const f3 = await (await r3.locator('iframe').elementHandle()).contentFrame(); await f3.waitForSelector('p'); assert.equal(await f3.evaluate(() => window.entropy.canSubmit), false);
  }},
  {name: 'm731 frame policy: an html page cannot reach another address by script, refresh, link, form or window; a page that navigates is removed', viewports: ['desktop', 'mobile'], needs: ['project'], allowErrors: true, noWaitRows: true, fn: async t => {
    // Another origin. It must get no request at all.
    const hits = [], server = http.createServer((req, res) => { hits.push(req.url); res.setHeader('Content-Type', 'text/html'); res.end('<h1>Other site</h1>'); });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const away = `http://127.0.0.1:${server.address().port}`, own = [];
    t.page.on('request', r => { if (r.url().includes('/api/health?from-frame')) own.push(r.url()); });
    // This page takes the click before the bridge does, so the browser follows the link.
    const raw = "<script>addEventListener('click', e => e.stopImmediatePropagation(), true)</script>";
    const leaves = {
      script: `<script>location = '${away}/script'</script>`,
      refresh: `<meta http-equiv="refresh" content="0;url=${away}/refresh">`,
      own: `<script>location = '${BASE}api/health?from-frame'</script>`,
      link: `${raw}<a id="go" href="${away}/link">Continue</a>`
    };
    const stays = {
      plain: `<a id="go" href="${away}/plain">Continue</a>`,
      form: `<form action="${away}/form" method="post"><input name="a" value="b"><button id="go">Send</button></form>`,
      get: `<form action="${away}/get"><input name="a" value="b"><button id="go">Send</button></form>`,
      popup: `<button id="go" onclick="window.open('${away}/popup')">Open</button>`,
      top: `${raw}<a id="go" target="_top" href="${away}/top">Continue</a>`,
      blank: `${raw}<a id="go" target="_blank" href="${away}/blank">Continue</a>`,
      anchor: '<a id="go" href="#end">End</a><div style="height:300px"></div><p id="end">End</p>'
    };
    try {
      const st = await open(t, {}); await ask(t, 'pages');
      for (const [name, html] of Object.entries({...leaves, ...stays})) {
        const id = `intr-${name}`; st.add({id, kind: 'render', payload: {title: `Page ${name}`, html, await: 'later'}});
        await ev(t, 'interaction', {id, kind: 'render', payload: st.rows.get(id).payload});
        const c = card(t, id); await c.waitFor();
        const go = c.frameLocator('iframe').locator('#go');
        if (html.includes('id="go"')) { await go.waitFor(); await go.click(); }
        if (leaves[name]) {
          const note = c.locator('[data-frame-left]'); await note.waitFor({timeout: 8000}).catch(() => assert.fail(`${name}: the page was not removed; requests to the other origin: ${hits.join(' ') || 'none'}`)); assert.equal(await c.locator('iframe').count(), 0, `${name}: the frame stays`);
          assert.equal(await c.locator('[data-ia-decline]').isEnabled(), true, `${name}: the request cannot be declined`);
          if (name === 'link') {
            await note.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`frame-removed-${t.vpName}.png`);
            await note.getByRole('button', {name: 'Show the page again'}).press('Enter'); await go.waitFor(); assert.equal(await note.count(), 0);
          }
        } else {
          await t.page.waitForTimeout(400); assert.equal(await c.locator('[data-frame-left]').count(), 0, `${name}: the page was removed`); assert.ok(await go.isVisible(), `${name}: the page is gone`);
        }
      }
      await t.page.waitForTimeout(1500);
      for (const name of Object.keys(stays)) assert.ok(await card(t, `intr-${name}`).locator('iframe').isVisible(), `${name}: the page was removed later`);
      assert.deepEqual(hits, [], 'another origin got a request'); assert.deepEqual(own, [], 'a page opened an address of the controller');
      assert.equal(t.ctx.pages().length, 1); assert.ok(t.page.url().startsWith(BASE)); assert.deepEqual(st.posts, []);
      await light(t); await card(t, 'intr-script').locator('[data-frame-left]').scrollIntoViewIfNeeded(); await t.shot(`frame-removed-light-${t.vpName}.png`);
    } finally { server.close(); }
  }},
  {name: 'm731 render 5.07: a theme change restyles a pending html page in place; typed answers survive and are sent; theme messages from another window or channel are ignored', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const TYPED = 'unsent-answer-5o7';
    const html = `<label>Name <input id="name"></label><label>Notes <textarea id="notes"></textarea></label>
      <button id="ok" onclick="window.entropy.submit({name: document.getElementById('name').value, notes: document.getElementById('notes').value}, 'Named')">Send</button>`;
    const st = await open(t, {ix: [{id: 'intr-t1', kind: 'render', payload: {title: 'Form', html, await: 'now'}}]});
    await ask(t, 'form'); await ev(t, 'interaction', {id: 'intr-t1', kind: 'render', payload: st.rows.get('intr-t1').payload});
    const r = card(t, 'intr-t1'), fr = r.locator('iframe[data-render-frame]'); await fr.waitFor();
    const frame = await (await fr.elementHandle()).contentFrame(); await frame.waitForSelector('#name');
    const surface = () => frame.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--surface').trim());
    const parentSurface = () => t.page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--surface').trim());
    const doc0 = await fr.getAttribute('srcdoc'), dark = await surface();
    assert.equal(dark, await parentSurface(), 'the page does not start with the panel theme');
    await frame.fill('#name', TYPED); await frame.fill('#notes', 'line two'); await frame.evaluate(() => { window.__kept = 'same document'; });
    // Switch the theme by keyboard through the palette.
    await t.page.evaluate(() => document.activeElement?.blur?.());
    await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor(); await t.page.keyboard.type('Use light theme'); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => document.documentElement.dataset.theme === 'light');
    const light = await parentSurface(); assert.notEqual(light, dark, 'the theme did not change');
    for (let i = 0; i < 50 && (await surface()) !== light; i++) await t.page.waitForTimeout(100);
    assert.equal(await surface(), light, 'the page did not take the new theme');
    assert.equal(await fr.getAttribute('srcdoc'), doc0, 'the page document was replaced');
    assert.equal(await frame.evaluate(() => window.__kept), 'same document', 'the page reloaded');
    assert.equal(await frame.inputValue('#name'), TYPED, 'the typed answer was lost'); assert.equal(await frame.inputValue('#notes'), 'line two');
    assert.equal(await t.page.evaluate(v => JSON.stringify(localStorage).includes(v) || JSON.stringify(sessionStorage).includes(v), TYPED), false, 'the form data is in browser storage');
    // A theme message with another channel, or from a window other than the parent, does not change the page.
    const C = /var C = "([0-9a-f]+)"/.exec(doc0)?.[1]; assert.ok(C, 'no channel in the page');
    await t.page.evaluate(() => document.querySelector('[data-interaction="intr-t1"] iframe').contentWindow.postMessage({type: 'theme', channel: 'wrong', css: ':root { --surface: #ff0000; }'}, '*'));
    await frame.evaluate(c => window.postMessage({type: 'theme', channel: c, css: ':root { --surface: #00ff00; }'}, '*'), C);
    await t.page.waitForTimeout(250); assert.equal(await surface(), light, 'a forged theme message was applied');
    // A message from the parent window with any channel is still not a submit.
    await t.page.evaluate(() => window.postMessage({type: 'submit', channel: 'x', data: 1}, '*')); await t.page.waitForTimeout(150); assert.equal(st.posts.length, 0);
    await noOverflow(t); await r.scrollIntoViewIfNeeded(); await t.shot(`m731-render-theme-${t.vpName}.png`);
    await frame.click('#ok'); await r.locator('[data-ia-render-answer]').waitFor();
    assert.deepEqual(st.posts.at(-1), {id: 'intr-t1', verb: 'answer', body: {answer: {name: TYPED, notes: 'line two'}, summary: 'Named'}});
  }},
  {name: 'm731 secret: saved privately; the value is in no field or DOM text afterwards; Stored as shows the name', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const VALUE = 'sk-m731-SECRET-value-9271';
    const st = await open(t, {ix: [{id: 'intr-s1', kind: 'secret', payload: {label: 'API token', reason: 'The deploy step needs **read** access.', env: 'API_TOKEN', placeholder: 'token-...', save_as: 'api-token'}}]});
    await ask(t, 'deploy'); await ev(t, 'interaction', {id: 'intr-s1', kind: 'secret', payload: st.rows.get('intr-s1').payload});
    const c = card(t, 'intr-s1'), input = c.locator('[data-ia-secret-input]'); await input.waitFor();
    assert.equal(await input.getAttribute('type'), 'password'); assert.equal(await input.getAttribute('autocomplete'), 'off'); assert.equal(await input.getAttribute('placeholder'), 'token-...');
    assert.match(await c.innerText(), /needs read access/); assert.ok(await c.locator('[data-ia-save]').isDisabled(), 'Save is enabled while empty');
    await noOverflow(t); await c.scrollIntoViewIfNeeded(); await t.shot(`m731-secret-${t.vpName}.png`);
    await input.focus(); await t.page.keyboard.type(VALUE); await t.page.keyboard.press('Enter');
    await c.locator('[data-ia-stored]').waitFor(); assert.equal(await c.locator('[data-ia-stored]').innerText(), 'Stored as api-token.');
    assert.deepEqual(st.posts.at(-1), {id: 'intr-s1', verb: 'secret', body: {value: VALUE}});
    const leaked = await t.page.evaluate(v => document.documentElement.outerHTML.includes(v) || [...document.querySelectorAll('input, textarea')].some(i => i.value.includes(v)) || JSON.stringify(localStorage).includes(v), VALUE);
    assert.equal(leaked, false, 'the secret value is still in the page');
    assert.equal(await c.locator('input[type=password]').count(), 0);
    await t.shot(`m731-secret-stored-${t.vpName}.png`);
  }},
  {name: 'm731 zen: interaction cards stay visible while thinking and tool calls fold', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = await open(t, {zen: true, ix: [{id: 'intr-z1', kind: 'question', payload: Q}]});
    await ask(t, 'zen'); await ev(t, 'thinking', 'Plan.'); await ev(t, 'tool_call', {id: 'c', name: 'question', arguments: Q}); await ev(t, 'interaction', {id: 'intr-z1', kind: 'question', payload: Q});
    const a = asst(t), c = card(t, 'intr-z1'); await c.waitFor(); assert.ok(await c.isVisible(), 'hidden in Zen');
    assert.equal(await a.locator('[data-zen-work]').count(), 1); assert.equal(await a.locator('[data-tool-call]').count(), 0);
    assert.deepEqual(await a.locator('.m-body > *').evaluateAll(es => es.slice(0, 2).map(e => ('zenWork' in e.dataset ? 'work' : 'interaction' in e.dataset ? 'interaction' : e.tagName))), ['work', 'interaction']);
    await c.scrollIntoViewIfNeeded(); await t.shot('m731-zen.png'); assert.ok(st.rows.size === 1);
  }},
  {name: 'm731 openui blocks: secret-like statement names draw; each attempt that was asked again is a short line; the last wrong attempt keeps its error', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const owner = require('../../../../crates/harness/tests/fixtures/openui_programs.json').programs[0].program;
    const wrong = fence('root = Stack([missing])'), ask = {at: AT, role: 'system', text: 'Interface block check: the panel cannot draw openui-lang block 1 (line 1: unknown name missing) of your last reply.'};
    const say = (role, text) => ({at: AT, role, text});
    const entries = [say('user', 'Show the secrets plan'), say('assistant', fence(owner)),
      say('user', 'Show the hosts'), say('assistant', 'The hosts:\n\n' + wrong), ask, say('assistant', fence('root = Stack([Card("Hosts", [Text("pve1")])])')),
      say('user', 'Show the disks'), say('assistant', wrong), ask, say('assistant', wrong), ask, say('assistant', wrong)];
    await open(t, {chat: {sessions: [H.SESS('ses-blocks', 'Blocks')], transcript: {'ses-blocks': entries}}});
    await H.pick(t, 'Record in session', /Blocks/);
    const replies = conv(t).locator('.msg[data-role=assistant]'); await replies.nth(5).waitFor();
    const notes = conv(t).locator('[data-correction-note]'); assert.equal(await notes.count(), 3); assert.equal(await conv(t).locator('.msg[data-role=system]').count(), 0);
    assert.equal(await notes.first().locator('p').isVisible(), false); await notes.first().locator('summary').click(); assert.match(await notes.first().locator('p').innerText(), /Interface block check: .*unknown name missing/); await notes.first().locator('summary').click();
    const first = replies.nth(0).locator('.oui'); assert.equal(await first.getAttribute('data-openui'), 'ok');
    assert.match(await first.innerText(), /Planned secret references[\s\S]*PVE1_API_TOKEN/);
    await first.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`openui-owner-${t.vpName}.png`);
    const fixed = replies.nth(1);
    assert.equal(await fixed.locator('[data-openui-asked]').innerText(), 'The agent was asked to correct this block.');
    assert.equal(await fixed.locator('[data-openui-error]').count(), 0); assert.equal(await fixed.locator('pre.oui-src').isVisible(), false);
    await fixed.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`openui-corrected-${t.vpName}.png`);
    for (const i of [3, 4]) { assert.equal(await replies.nth(i).locator('[data-openui-asked]').count(), 1, `reply ${i}`); assert.equal(await replies.nth(i).locator('[data-openui-error]').count(), 0, `reply ${i}`); }
    assert.equal(await replies.nth(5).locator('[data-openui-error]').count(), 1);
    assert.match(await replies.nth(5).locator('[data-openui-error]').innerText(), /line 1: unknown name missing/);
    await replies.nth(5).scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`openui-wrong-${t.vpName}.png`);
  }},
  {name: 'm731 recorded chat: an interaction entry is read by id and shows its outcome; a missing row says so', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const entries = [{at: AT, role: 'user', text: 'pick'}, {at: AT, role: 'interaction', text: JSON.stringify({id: 'intr-h1', kind: 'question', title: 'Colour'})},
      {at: AT, role: 'interaction', text: JSON.stringify({id: 'intr-gone', kind: 'render', title: 'Old'})}, {at: AT, role: 'assistant', text: 'Blue it is.'}];
    const st = await open(t, {chat: {sessions: [H.SESS('ses-m731', 'Recorded ask')], transcript: {'ses-m731': entries}}, ix: [{id: 'intr-h1', kind: 'question', payload: Q, state: 'answered', answer: {answers: [['Red'], ['Tests', 'Docs']]}}]});
    await H.pick(t, 'Record in session', /Recorded ask/);
    const c = card(t, 'intr-h1'); await c.locator('[data-ia-answers]').waitFor(); assert.deepEqual(await c.locator('[data-ia-answer]').allInnerTexts(), ['Red', 'Tests, Docs']);
    assert.ok(st.gets.includes('row intr-h1')); await card(t, 'intr-gone').locator('[data-ia-absent]').waitFor();
    await c.scrollIntoViewIfNeeded(); await t.shot('m731-recorded.png');
  }},
  {name: 'm731 inspector and inbox: a blocked card shows its pending question; answering says it is eligible again; the header inbox counts and links', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = t.data.projectId;
    const cards = [{id: 'card-m731', project_id: p, title: 'Waiting card', body: '', status: 'blocked', priority: 1, dependencies: [], created_at: AT}];
    fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
    fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, cards), {url: new RegExp(`/api/projects/${p}/cards(\\?.*)?$`)});
    fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty; const u = r.request().url(); return json(r, /\/(events|patch|attempts)$/.test(u) ? [] : u.endsWith('card-m731') ? cards[0] : u.endsWith('/best-of') ? null : {}); }, {url: /\/api\/cards\/card-m731(\/[a-z-]+)?$/}); // a card with no best-of batch reads null, as the controller answers
    fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: /\/api\/checks\/card-m731$/});
    const S = {id: 'ses-m731c', agent: 'coder', project: p, profile_id: 'general', goal: 'card run', status: 'completed', created_at: AT, updated_at: AT};
    fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {session: S, runs: [S.id], entries: [{at: AT, role: 'user', text: 'Fix it'}, {at: AT, role: 'interaction', text: JSON.stringify({id: 'intr-c1', kind: 'question', title: 'Colour'})}]}), {url: /\/api\/cards\/card-m731\/transcript(\?.*)?$/});
    const st = fakeIx(t, [{id: 'intr-c1', kind: 'question', payload: Q, card_id: 'card-m731', session_id: S.id, agent: 'coder'}, {id: 'intr-chat', kind: 'secret', payload: {label: 'Deploy key', reason: 'r', env: 'K'}, session_id: 'ses-m731chat', created_at: new Date().toISOString()}]);
    H.fakeChat(t, {sessions: [H.SESS('ses-m731chat', 'Release chat')]});
    await t.open({view: 'board'});
    const btn = t.page.locator('[data-inbox-btn]'); await t.page.locator('[data-inbox-count]').waitFor();
    assert.equal(await t.page.locator('[data-inbox-count]').innerText(), '2'); assert.equal(await btn.getAttribute('aria-label'), 'Inbox: 2 requests wait for you');
    const hb = await btn.boundingBox(); assert.ok(hb.x + hb.width <= t.vp.width, 'the inbox button leaves the header');
    await noOverflow(t); await t.shot(`m731-header-${t.vpName}.png`);
    // Keyboard: open, read, close with Escape (focus returns), open again and go to the card.
    await btn.focus(); await t.page.keyboard.press('Enter'); const dlg = t.page.locator('dialog[open] [data-inbox]'); await dlg.waitFor();
    assert.deepEqual(await dlg.locator('[data-inbox-row]').evaluateAll(es => es.map(e => e.dataset.inboxRow)), ['intr-chat', 'intr-c1']);
    assert.match(await dlg.locator('[data-inbox-row=intr-c1]').innerText(), /From coder on card Waiting card\./); assert.match(await dlg.locator('[data-inbox-row=intr-chat]').innerText(), /in chat session Release chat\./);
    await noOverflow(t); await t.shot(`m731-inbox-${t.vpName}.png`);
    await t.page.keyboard.press('Escape'); await dlg.waitFor({state: 'detached'}); assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.inboxBtn), '');
    await btn.click(); await dlg.locator('[data-inbox-row=intr-c1] [data-inbox-open=card]').click();
    const insp = t.page.getByRole('complementary', {name: 'Card inspector'}); const ci = insp.locator('[data-card-interactions=card-m731]'); await ci.waitFor();
    assert.ok(st.gets.some(g => g === '?card=card-m731&state=pending'), JSON.stringify(st.gets));
    assert.match(await ci.locator('[data-ci-waiting]').innerText(), /Waiting for you\. The run asked a question/);
    const order = await insp.evaluate(e => { const a = e.querySelector('[data-card-interactions]'), b = e.querySelector('[data-autorun]'); return !b || !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING); }); assert.ok(order, 'the questions are not above automatic runs');
    await ci.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`m731-inspector-${t.vpName}.png`);
    const c = ci.locator('[data-interaction=intr-c1]'); await c.getByRole('radio', {name: /Red/}).check(); await c.getByRole('checkbox', {name: /Tests/}).check(); await c.locator('[data-ia-send]').click();
    await ci.locator('[data-ci-answered]').waitFor(); assert.equal(await ci.locator('[data-ci-answered]').innerText(), 'Answered. The card is eligible again; start it or wait for auto-run.');
    assert.deepEqual(st.posts.at(-1).body, {answer: {answers: [['Red'], ['Tests']]}});
    await t.page.waitForFunction(() => document.querySelector('[data-inbox-count]')?.textContent === '1'); await t.shot(`m731-inspector-answered-${t.vpName}.png`);
    // The card transcript shows the interaction entry like chat.
    await t.inspect('Execution'); const tr = insp.locator('[data-card-transcript]'); await tr.locator('[data-transcript-count]').waitFor(); if ((await tr.getAttribute('open')) === null) await tr.locator('summary').click();
    await tr.locator('[data-interaction=intr-c1][data-state=answered]').waitFor();
    // The chat link opens the session in Chat.
    if (t.vp.width <= 760) await t.page.getByRole('button', {name: 'Close inspector'}).click().catch(() => {});
    await btn.click(); await dlg.locator('[data-inbox-row=intr-chat] [data-inbox-open=chat]').click();
    await composer(t).waitFor(); await t.page.locator('[data-session-label]').filter({hasText: 'Release chat'}).waitFor();
  }},
  {name: 'm731 browser tool: the screenshot shows in the expanded row with the page title; read text is readable; Raw stays opt-in', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const id = 'shot-0f0e0d0c-1111-4222-8333-444455556666'; let fetched = 0;
    fake(t.page).route(['GET /api/screenshots/{id}'], r => { fetched++; return r.fulfill({status: 200, contentType: 'image/png', body: PNG}); }, {url: new RegExp(`/api/screenshots/${id}$`)});
    await open(t); await ask(t, 'look');
    await ev(t, 'tool_call', {id: 'b1', name: 'browser', arguments: {action: 'screenshot'}}); await ev(t, 'tool_result', {id: 'b1', name: 'browser', output: JSON.stringify({id, path: '/var/lib/entropy/screenshots/' + id + '.png', title: 'Example Domain'})});
    await ev(t, 'tool_call', {id: 'b2', name: 'browser', arguments: {action: 'read'}}); await ev(t, 'tool_result', {id: 'b2', name: 'browser', output: JSON.stringify({title: 'Example Domain', text: 'This domain is for use in examples.', offset: 0, next_offset: 6000})});
    await ev(t, 'done', DONE('Looked.')); await done(t);
    const rows = asst(t).locator('[data-tool-call=browser]'); assert.equal(await rows.count(), 2);
    const group = asst(t).getByRole('button', {name: '2 tool calls completed'});
    assert.equal(await group.getAttribute('aria-expanded'), 'false');
    await group.press('Enter');
    await rows.first().waitFor();
    assert.match(await rows.first().locator('[data-tool-summary]').innerText(), /Take a screenshot of the page/); assert.equal(fetched, 0, 'the image loads before the row opens');
    await rows.first().locator('summary').focus(); await t.page.keyboard.press('Enter');
    const img = rows.first().locator('img[data-screenshot]'); await img.waitFor(); assert.equal(await img.getAttribute('alt'), 'Example Domain'); assert.equal(await img.getAttribute('loading'), 'lazy');
    await t.page.waitForFunction(() => document.querySelector('img[data-screenshot]')?.naturalWidth > 0); assert.equal(await img.getAttribute('src'), `/api/screenshots/${id}`);
    assert.ok(await rows.first().locator('[data-raw]').isHidden(), 'Raw shows by default'); assert.ok(!(await rows.first().innerText()).includes('"path"'));
    await rows.nth(1).locator('summary').click(); assert.match(await rows.nth(1).locator('[data-tool-result]').innerText(), /This domain is for use in examples\.[\s\S]*next read starts at character 6000/);
    await noOverflow(t); await rows.first().scrollIntoViewIfNeeded(); await t.shot(`m731-screenshot-${t.vpName}.png`);
  }},
  {name: 'm731 live read-only: the inbox matches GET /api/interactions of the project (empty state when nothing waits)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const res = await fetch(`${BASE}api/interactions?project=${encodeURIComponent(t.data.projectId)}&state=pending`);
    await t.open({view: 'board'}); const btn = t.page.locator('[data-inbox-btn]'); await btn.waitFor();
    if (res.status === 404) { await btn.click(); await t.page.locator('[data-inbox-absent]').waitFor(); return; }
    assert.equal(res.status, 200); const rows = await res.json();
    await t.page.waitForFunction(() => document.querySelector('[data-inbox-btn]')?.dataset.count !== undefined, null, {timeout: 10000});
    assert.equal(Number(await btn.getAttribute('data-count')), rows.length);
    await btn.click(); const dlg = t.page.locator('dialog[open] [data-inbox]'); await dlg.waitFor();
    if (!rows.length) { await dlg.locator('[data-inbox-empty]').waitFor(); assert.match(await dlg.innerText(), /Nothing waits for you/); assert.equal(await t.page.locator('[data-inbox-count]').count(), 0); }
    else assert.equal(await dlg.locator('[data-inbox-row]').count(), rows.length);
    await noOverflow(t); await t.shot(`m731-live-inbox-${t.vpName}.png`);
  }}
]);
