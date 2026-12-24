// Safe Markdown rendering of agent output: transcripts, steer and queue text, notes, plans, artifact summaries and trace details.
// Only tests named WRITE save notes or plans on a SCRATCH controller (ALLOW_WRITES=1).
const {suite, assert, Skip, BASE, getJson, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'markdown');
const {json} = require('./_shared.cjs');

const API = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let j; try { j = JSON.parse(text); } catch { j = text; }
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return j;
};
const at = new Date().toISOString();

const RICH = [
  '# Release notes', '', 'Some **bold**, *italic*, ~~gone~~ and `inline_code()` text.', '',
  '## Steps', '- first item', '- second item', '  - nested item', '', '1. one', '2. two', '',
  '> A quoted warning', '',
  '| Check | State |', '|-------|:-----:|', '| unit | passed |', '| lint | not_run |', '',
  '```rust', 'fn main() { println!("<b>not bold</b>"); }', '```', '',
  '```', 'plain block without a language', '```', '',
  'See [the docs](https://example.com/docs) and [health](/api/health) and [anchor](#top).', '',
  '- [x] finished step', '- [ ] open step'
].join('\n');

const EVIL = [
  '# Evil', '', '',
  '<script>window.__pwned = 1</script>', '',
  '<img src=x onerror="window.__pwned = 2">', '',
  '<a href="javascript:window.__pwned = 3">raw js link</a>', '',
  '[md js link](javascript:window.__pwned=4)', '',
  '[data link](data:text/html;base64,PHNjcmlwdD53aW5kb3cuX19wd25lZD01PC9zY3JpcHQ+)', '',
  '<iframe srcdoc="<script>parent.__pwned = 6</script>"></iframe>', '',
  '<svg onload="window.__pwned = 7"></svg>', '',
  '<div style="position:fixed;inset:0;background:red" onclick="window.__pwned = 8">overlay</div>', '',
  '![tracking pixel](https://tracker.example/p.png)', '',
  '<details open ontoggle="window.__pwned = 9"><summary>x</summary></details>', '',
  '<math><mi xlink:href="javascript:window.__pwned = 10">x</mi></math>', '',
  '<form action="https://evil.example"><input name=q><button>go</button></form>', '',
  '[good](https://example.com/ok)'
].join('\n');

async function openTranscript(t, entries, extra = {}) {
  if (!t.data.sessions.length) throw new Skip('no session to open');
  await fake(t.page).route(['GET /api/sessions/{session}/transcript'], r => json(r, entries), {url: '**/api/sessions/*/transcript'});
  await fake(t.page).route(['GET /api/sessions/{session}/injections'], r => json(r, extra.injections ?? []), {url: '**/api/sessions/*/injections'});
  await t.open({view: 'sessions'}); await t.page.locator('ul[aria-label=Sessions] .rowbtn').first().click();
  await t.page.getByRole('list', {name: 'Transcript'}).waitFor();
}
const msg = (role, text) => ({role, text, at});
const tr = t => t.page.getByRole('list', {name: 'Transcript'});
const noOverflow = async t => assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= t.vp.width, 'page overflows horizontally');

async function openKnowledge(t, tab, mocks = {}) {
  if (mocks.notes) await fake(t.page).route(['GET /api/knowledge/notes'], r => r.request().method() === 'GET' ? json(r, mocks.notes) : r.continue(), {url: /\/api\/knowledge\/notes\?/});
  if (mocks.artifacts) await fake(t.page).route(['GET /api/knowledge/artifacts'], r => json(r, mocks.artifacts), {url: /\/api\/knowledge\/artifacts\?/});
  await t.open({view: 'knowledge'}); await t.page.locator('#kn-' + tab).click(); await t.page.waitForTimeout(250);
}

module.exports = suite('markdown', [
  {name: 'WRITE scope guard: a Knowledge poll cannot rebase an open edit', writes: true, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const title = `Concurrent edit ${Date.now()}`, page = t.page;
    const {id} = await API('POST', '/knowledge/plans', {project_id: t.data.projectId, title, markdown: 'Original'});
    const read = async () => (await API('GET', `/knowledge/plans?project=${t.data.projectId}`)).find(p => p.id === id);
    const original = await read();
    await t.open({view: 'knowledge'});
    await page.getByRole('button', {name: new RegExp(title)}).click();
    await page.getByRole('button', {name: 'Edit markdown'}).click();
    const field = page.getByRole('textbox', {name: 'Markdown'});
    await field.fill('Local draft');
    const path = `/knowledge/plans/${id}/edit`;
    await API('POST', path, {revision: original.revision, markdown: 'Other writer'});
    await page.getByText((await read()).revision, {exact: true}).waitFor({timeout: 12000});
    assert.equal(await field.inputValue(), 'Local draft');
    const response = page.waitForResponse(r => r.url().endsWith(path));
    await page.getByRole('button', {name: 'Save plan'}).click();
    const conflict = await response;
    assert.equal(conflict.request().postDataJSON().revision, original.revision);
    assert.match(await conflict.text(), /plan revision conflict/);
    // The form shows the newer text instead of the error and keeps the draft. Only the next press replaces the newer version.
    const note = page.locator('[data-edit-conflict]'); await note.waitFor(); assert.match(await note.innerText(), /Other writer/);
    assert.equal((await read()).markdown, 'Other writer');
    assert.equal(await field.inputValue(), 'Local draft');
    await page.getByRole('button', {name: 'Save plan'}).click(); await field.waitFor({state: 'detached'});
    assert.equal((await read()).markdown, 'Local draft');
  }},
  {name: 'scope guard: Viewer can read notes but cannot edit', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'u-viewer', name: 'viewer', role: 'viewer'}}));
    const note = {id: 'note-1', project_id: t.data.projectId, title: 'Read only', body: 'Visible content', source: 'agent', chat_ref: null, revision: 'rev-1', created_at: at, updated_at: at};
    await openKnowledge(t, 'notes', {notes: [note]});
    await t.page.getByText('Visible content').waitFor();
    await t.page.keyboard.press('Tab');
    await t.shot(`viewer-${t.vpName}.png`);
    const panel = t.page.locator('#kn-panel');
    assert.equal(await panel.locator('form, button[aria-label^="Edit note"]:enabled').count(), 0);
    assert.equal(await panel.locator('[data-role-need=operator]').count(), 1);
    await noOverflow(t);
  }},
  {name: 'scope guard: late Knowledge search cannot restore a previous project note or editor', needs: ['multiproject'], fn: async t => {
    const page = t.page, next = t.data.projects.find(p => p.id !== t.data.projectId).id;
    const note = {id: 'note-1', project_id: t.data.projectId, title: 'Previous note', body: 'Private', source: 'agent', chat_ref: null, revision: 'rev-1', created_at: at, updated_at: at};
    const gate = Promise.withResolvers();
    await fake(page).route(['GET /api/knowledge/search'], async r => { await gate.promise; return json(r, {notes: [note], plans: [], todos: []}); });
    await fake(page).route(['GET /api/knowledge/notes'], r => json(r, r.request().url().includes(next) ? [] : [note]));
    await t.open({view: 'knowledge'});
    await page.locator('#kn-notes').click();
    await page.getByRole('button', {name: 'Edit note Previous note'}).click();
    const search = page.getByLabel('Search project knowledge');
    const pending = page.waitForRequest(/knowledge\/search/);
    await search.fill('Previous'); await pending;
    await t.rail().locator(`[data-project="${next}"]`).click();
    await page.getByText('No notes', {exact: true}).waitFor();
    const done = page.waitForResponse(/knowledge\/search/);
    gate.resolve(); await (await done).finished();
    await page.keyboard.press('Tab');
    assert.equal(await page.getByText('Previous note', {exact: true}).count(), 0);
    assert.equal(await search.inputValue(), '');
    assert.equal(await page.getByRole('textbox', {name: 'Body'}).inputValue(), '');
  }},
  {name: 'transcript: assistant messages render rich Markdown and tool entries show their recorded output', viewports: ['desktop', 'mobile'], needs: ['sessions'], fn: async t => {
    await openTranscript(t, [msg('user', 'Please **summarise** the run.'), msg('assistant', RICH), msg('tool', '## Tool output\n\n```text\nline 1\nline 2\n```')]);
    const md = tr(t).locator('li[data-role=assistant] .md');
    assert.equal(await md.locator('h3.md-h1').innerText(), 'Release notes'); assert.ok(await md.locator('h4.md-h2').count() >= 1, 'second level heading');
    assert.equal(await md.locator('ul > li').count() >= 3, true); assert.equal(await md.locator('ol > li').count(), 2);
    assert.deepEqual(await md.locator('th').allInnerTexts(), ['Check', 'State']); assert.equal(await md.locator('td').count(), 4);
    assert.match(await md.locator('blockquote').innerText(), /A quoted warning/);
    assert.equal(await md.locator('figure.md-code figcaption').first().innerText(), 'rust'); assert.equal(await md.locator('figure.md-code').count(), 2, 'a block without a language still renders, with no label');
    assert.equal(await md.locator('figure.md-code').nth(1).locator('figcaption').count(), 0);
    assert.match(await md.locator('figure.md-code code').first().innerText(), /<b>not bold<\/b>/); assert.equal(await md.locator('figure.md-code b').count(), 0, 'code content became markup');
    assert.equal(await md.locator('p code').innerText(), 'inline_code()'); assert.equal(await md.locator('strong').first().innerText(), 'bold'); assert.equal(await md.locator('em').first().innerText(), 'italic'); assert.equal(await md.locator('del').first().innerText(), 'gone');
    const ext = md.locator('a[href^="https://example.com"]'); assert.equal(await ext.getAttribute('target'), '_blank'); assert.match(await ext.getAttribute('rel'), /noopener/);
    const internal = md.locator('a[href="/api/health"]'); assert.equal(await internal.getAttribute('target'), null); assert.equal(await md.locator('a[href="#anchor"], a[href="#top"]').count(), 1);
    assert.match(await tr(t).locator('li[data-role=user] strong').innerText(), /summarise/);
    const tool = tr(t).locator('li[data-role=tool] [data-tool-call]'); await tool.locator('summary').click();
    assert.match(await tool.locator('[data-tool-result]').innerText(), /Tool output[\s\S]*line 1[\s\S]*line 2/);
    const tasks = await md.locator('li .sr').allInnerTexts(); assert.deepEqual(tasks.slice(-2).map(x => x.trim()), ['done:', 'open:'], 'task list states');
    await noOverflow(t); await t.shot(`md-transcript-${t.vpName}.png`);
  }},
  {name: 'raw HTML in model output never executes or becomes markup: scripts, handlers, javascript: and data: links, iframes, svg, forms, images', viewports: ['desktop', 'mobile'], needs: ['sessions'], fn: async t => {
    await openTranscript(t, [msg('assistant', EVIL)]); const md = tr(t).locator('li[data-role=assistant] .md');
    await t.page.waitForTimeout(400);
    assert.equal(await t.page.evaluate(() => window.__pwned), undefined, 'a payload ran: __pwned = ' + await t.page.evaluate(() => window.__pwned));
    const live = await md.evaluate(e => ({bad: e.querySelectorAll('script, img, iframe, svg, form, input, button, math, details, style, object, embed, link, meta, base').length,
      handlers: [...e.querySelectorAll('*')].filter(x => [...x.attributes].some(a => /^on/i.test(a.name) || a.name === 'style' || a.name === 'srcdoc')).length,
      hrefs: [...e.querySelectorAll('[href], [src], [action], [xlink\\:href]')].map(x => x.getAttribute('href') ?? x.getAttribute('src') ?? x.getAttribute('action')),
      tags: [...new Set([...e.querySelectorAll('*')].map(x => x.tagName.toLowerCase()))]}));
    assert.equal(live.bad, 0, 'forbidden elements in the output: ' + live.tags); assert.equal(live.handlers, 0, 'event handler, style or srcdoc attributes survived');
    assert.deepEqual(live.hrefs, ['https://tracker.example/p.png', 'https://example.com/ok'], 'only ordinary links may survive');
    const text = await md.innerText(); assert.match(text, /<script>window\.__pwned = 1<\/script>/, 'the payload should be visible as text'); assert.match(text, /External image not loaded: tracking pixel/); assert.match(text, /md js link/);
    assert.equal(await md.locator('.md-badlink').count(), 2, 'blocked links stay as text with a marker (md js link, data link)');
    assert.equal(await t.page.locator('img').evaluateAll(es => es.filter(e => /tracker\.example/.test(e.src)).length), 0, 'a remote image was requested');
    await t.page.locator('.transcript').evaluate(e => e.scrollIntoView({block: 'start'})); await t.page.waitForTimeout(100); const cov = await t.page.evaluate(coveredShare, '.transcript'); assert.ok(cov.ok >= cov.total - 1, 'transcript covered by ' + cov.bad.join(', '));
    await t.shot(`md-evil-${t.vpName}.png`);
  }},
  {name: 'transcript source toggle shows the original Markdown text; switching back renders it again', needs: ['sessions'], fn: async t => {
    await openTranscript(t, [msg('assistant', EVIL), msg('tool', RICH)]);
    const grp = t.page.getByRole('group', {name: 'Transcript view'}); assert.equal(await grp.getByRole('button', {name: 'Rendered'}).getAttribute('aria-pressed'), 'true');
    await grp.getByRole('button', {name: 'Source'}).click(); assert.equal(await tr(t).locator('.md').count(), 0); const src = tr(t).locator('pre.md-plain');
    assert.equal(await src.count(), 2); assert.equal((await src.nth(0).innerText()).trim(), EVIL.trim(), 'the source differs from the original text'); assert.equal((await src.nth(1).innerText()).trim(), RICH.trim());
    assert.equal(await t.page.evaluate(() => window.__pwned), undefined); await grp.getByRole('button', {name: 'Rendered'}).click();
    assert.equal(await tr(t).locator('li[data-role=assistant] .md').count(), 1);
    assert.equal(await tr(t).locator('li[data-role=tool] [data-tool-call]').count(), 1);
  }},
  {name: 'when rendering fails the original text is shown as plain text with a reason (oversized message)', needs: ['sessions'], fn: async t => {
    const big = '# start\n' + 'word '.repeat(45_000) + '\nTHE END'; await openTranscript(t, [msg('assistant', big)]);
    const li = tr(t).locator('li[data-role=assistant]'); assert.match(await li.locator('.note').innerText(), /Could not render this as Markdown \(the text is \d+ characters, over the 200000 limit\)\. The original text is shown as plain text\./);
    assert.equal(await li.locator('.md').count(), 0); const plain = await li.locator('pre.md-plain').innerText(); assert.ok(plain.startsWith('# start'), 'start of the text is missing'); assert.ok(plain.trimEnd().endsWith('THE END'), 'end of the text is missing'); assert.equal(plain.trim().length, big.trim().length);
  }},
  {name: 'secrets are redacted before rendering; the redaction still applies in the source view', needs: ['sessions'], fn: async t => {
    await openTranscript(t, [msg('assistant', 'Use `Authorization: Bearer abcdef0123456789` and token=hunter2hunter2 then ghp_abcdefghijklmnop1234 **now**')]);
    const text = await tr(t).innerText(); assert.doesNotMatch(text, /abcdef0123456789|hunter2hunter2|ghp_abcdefghijklmnop1234/); assert.match(text, /\[redacted\]/);
    await t.page.getByRole('group', {name: 'Transcript view'}).getByRole('button', {name: 'Source'}).click(); assert.doesNotMatch(await tr(t).innerText(), /hunter2hunter2|ghp_abcdefghijklmnop1234/);
  }},
  {name: 'structured JSON payloads keep their disclosure and are not parsed as Markdown', needs: ['sessions'], fn: async t => {
    await openTranscript(t, [msg('tool', '{"a": "# not a heading", "b": [1, 2]}')]); const li = tr(t).locator('li[data-role=tool]');
    assert.equal(await li.locator('[data-tool-call][data-legacy]').count(), 1, 'M7.28: a tool entry is a tool row'); assert.equal(await li.locator('.md').count(), 0);
  }},
  {name: 'steer and queue text in pending injections and in the delivery history render Markdown', needs: ['sessions'], fn: async t => {
    const inj = [{id: 'inj-1', kind: 'steer', text: 'Prefer a **fenced reserve**; run `cargo test`.\n\n- check the lease\n- <script>window.__pwned = 11</script>', state: 'pending', created_at: at, delivered_at: null, session_id: 's'},
      {id: 'inj-2', kind: 'queue', text: '## Next turn\n\n```sh\nmake check\n```', state: 'delivered', created_at: at, delivered_at: at, session_id: 's'}];
    await openTranscript(t, [msg('assistant', 'ok')], {injections: inj});
    const pend = t.page.getByRole('list', {name: /Pending injections/}); assert.equal(await pend.locator('strong').innerText(), 'fenced reserve'); assert.equal(await pend.locator('p code').innerText(), 'cargo test'); assert.equal(await pend.locator('script').count(), 0);
    await t.page.locator('details.disclosure', {hasText: 'Delivery history'}).locator('summary').click(); const hist = t.page.locator('details.disclosure', {hasText: 'Delivery history'});
    assert.equal(await hist.locator('figcaption').innerText(), 'sh'); assert.equal(await hist.locator('h4').count() + await hist.locator('h3').count(), 1); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
    await t.shot('md-injections.png');
  }},
  {name: 'trace event details render Markdown in the Traces tab and the raw detail is not lost', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const trace = {id: 'trace-md-1', session_id: 'x', agent: 'worker', goal: 'Markdown trace', status: 'Succeeded', started_at: at, finished_at: at,
      events: [{kind: 'tool_call', detail: 'Ran **`cargo test`** and got:\n\n```text\n12 passed\n```', at, session_id: 'x'}, {kind: 'note', detail: '<img src=x onerror="window.__pwned = 12"> plain', at, session_id: 'x'}]};
    // 6.05: the list is a bounded summary page; the events load from the detail endpoint when the disclosure opens.
    await fake(t.page).route(['GET /api/traces/summaries'], r => json(r, {sessions: [{id: 'trace-md-1', agent: 'worker', goal: 'Markdown trace', status: 'Succeeded', started_at: at, finished_at: at, event_count: 2}], total: 1, limit: 50, offset: 0}));
    let reads = 0;
    await fake(t.page).route(['GET /api/traces/trace-md-1'], r => ++reads === 1 ? json(r, {error: 'Trace read failed'}, 500) : json(r, trace));
    await t.open({view: 'sessions'}); await t.page.locator('#st-traces').click();
    const row = t.page.locator('details.disclosure').filter({hasText: 'Markdown trace'});
    await row.waitFor(); assert.equal(reads, 0);
    await row.locator('summary').click();
    await row.getByRole('button', {name: 'Retry'}).click();
    const ev = t.page.getByRole('list', {name: 'Trace events'}); await ev.waitFor(); assert.equal(await ev.locator('li').nth(0).locator('strong code').innerText(), 'cargo test'); assert.equal(await ev.locator('figcaption').innerText(), 'text');
    assert.equal(await ev.locator('img').count(), 0); assert.match(await ev.locator('li').nth(1).innerText(), /<img src=x onerror="window\.__pwned = 12">/); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
    assert.equal(reads, 2);
    await noOverflow(t); await t.shot(`md-trace-${t.vpName}.png`);
  }},
  {name: 'activity feed: an expanded event shows its detail as Markdown above the redacted raw event', needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'}); await t.page.locator('.feed > li').first().waitFor({timeout: 10000}); await t.page.locator('.feed > li summary').first().click();
    const body = t.page.locator('.feed details[open] .fbody').first(); assert.ok(await body.locator('.md-wrap').count() >= 1, 'no rendered detail'); await body.locator('details.raw summary').click(); assert.match(await body.locator('details.raw pre').innerText(), /"kind"/);
  }},
  {name: 'notes: the body renders as Markdown, Source shows the raw text, and Edit still loads the raw text into the form (mocked)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const note = {id: 'note-md-1', project_id: t.data.projectId, title: 'Markdown note', body: RICH + '\n\n<script>window.__pwned = 13</script>', source: 'agent', chat_ref: null, revision: 'rev-md-1', created_at: at, updated_at: at};
    await openKnowledge(t, 'notes', {notes: [note]}); const art = t.page.locator('article.item-card').first();
    assert.equal(await art.locator('.md h3').first().innerText(), 'Release notes'); assert.equal(await art.locator('script').count(), 0); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
    const grp = art.getByRole('group', {name: /Note Markdown note view/}); await grp.getByRole('button', {name: 'Source'}).click(); assert.equal((await art.locator('pre.md-plain').innerText()).trim(), note.body.trim());
    await art.getByRole('button', {name: 'Edit'}).click(); assert.equal(await t.page.getByRole('textbox', {name: 'Body'}).inputValue(), note.body, 'the editor did not get the raw Markdown'); assert.equal(await t.page.getByRole('textbox', {name: 'Title'}).inputValue(), 'Markdown note');
    await noOverflow(t); await grp.getByRole('button', {name: 'Rendered'}).click(); await t.shot(`md-note-${t.vpName}.png`);
  }},
  {name: 'plans: rendered Markdown with Source toggle; checklist items keep their open and done state; Edit markdown loads the raw text', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const plans = await getJson(`${BASE}api/knowledge/plans?project=${encodeURIComponent(t.data.projectId)}`); const p = plans.find(x => !['approved', 'in_progress', 'verified'].includes(x.status)); if (!p) throw new Skip('no editable plan');
    await t.open({view: 'knowledge'}); await t.page.locator('#kn-plans').click(); await t.page.getByRole('button', {name: new RegExp(p.title)}).first().click();
    const pane = t.page.locator('section[aria-labelledby=plan-title]'); await pane.locator('.md').waitFor(); const open = (p.markdown.match(/- \[ \]/g) ?? []).length, done = (p.markdown.match(/- \[x\]/gi) ?? []).length;
    assert.equal(await pane.locator('.md .sr', {hasText: 'open:'}).count(), open); assert.equal(await pane.locator('.md .sr', {hasText: 'done:'}).count(), done);
    await pane.getByRole('group', {name: 'Plan markdown view'}).getByRole('button', {name: 'Source'}).click(); assert.equal((await pane.locator('pre.md-plain').innerText()).trim(), p.markdown.trim());
    await pane.getByRole('button', {name: 'Edit markdown'}).click(); assert.equal(await pane.getByRole('textbox', {name: 'Markdown'}).inputValue(), p.markdown); await pane.getByRole('button', {name: 'Cancel'}).click();
    await noOverflow(t); await t.shot(`md-plan-${t.vpName}.png`);
  }},
  {name: 'artifact summaries render Markdown in Knowledge and in the card inspector (mocked)', needs: ['cards', 'project'], fn: async t => {
    const art = [{id: 'art-1', project_id: t.data.projectId, kind: 'summary', reference: 'ref-1', owner_kind: 'plan', owner_id: 'x', summary: 'Handoff: **12 tests** ran, see `report.md`\n\n- done\n<script>window.__pwned = 14</script>', created_at: at}];
    const plans = await getJson(`${BASE}api/knowledge/plans?project=${encodeURIComponent(t.data.projectId)}`); if (!plans.length) throw new Skip('no plan to own artifacts');
    await openKnowledge(t, 'artifacts', {artifacts: art}); await t.page.getByRole('combobox', {name: 'Plan', exact: true}).click(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.locator('.art .md-wrap').first().waitFor(); assert.equal(await t.page.locator('.art strong').first().innerText(), '12 tests'); assert.equal(await t.page.locator('.art script').count(), 0);
    await t.go('board'); await t.page.locator('table.data tbody tr, .k-card').first().waitFor(); await t.openDrawer(); await t.inspect('Knowledge');
    await t.page.getByRole('complementary', {name: 'Card inspector'}).locator('.art strong').first().waitFor(); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
  }},
  {name: 'rendered text cannot change evidence: a summary that says "all checks passed" leaves a card with no check at not_run', needs: ['cards'], fn: async t => {
    const none = []; for (const c of t.data.cards.filter(c => c.status !== 'archived')) { const rows = await getJson(`${BASE}api/checks/${encodeURIComponent(c.id)}`).catch(() => null); if (rows && !rows.length) { none.push(c); break; } }
    if (!none.length) throw new Skip('every card has recorded checks');
    await fake(t.page).route(['GET /api/knowledge/artifacts'], r => json(r, [{id: 'a', project_id: t.data.projectId, kind: 'summary', reference: 'r', summary: '**All checks passed.** [x] verified', created_at: at}]), {url: /\/api\/knowledge\/artifacts\?/});
    await t.open(); await t.openDrawer(none[0].title); const panel = t.page.getByRole('complementary', {name: 'Card inspector'});
    await t.inspect('Knowledge'); await panel.locator('.art strong').first().waitFor(); assert.match(await panel.locator('.art').first().innerText(), /All checks passed/);
    await t.inspect('Publish'); await panel.locator('code.state.not_run').first().waitFor(); assert.equal(await panel.locator('.state.passed').count(), 0); await t.inspect(/^Checks/); await panel.locator('code.state.not_run').first().waitFor();
    assert.equal(await panel.locator('.state.passed').count(), 0); await t.shot('md-not-run.png');
  }},
  {name: 'WRITE a note with Markdown and hostile HTML: it renders safely, Edit shows the raw text and saving unchanged keeps the body byte for byte', writes: true, needs: ['project'], fn: async t => {
    const P = t.data.projectId, body = RICH + '\n\n<script>window.__pwned = 15</script>\n<img src=x onerror="window.__pwned = 16">', title = 'Markdown write ' + Date.now().toString(36);
    await API('POST', '/knowledge/notes', {id: '', project_id: P, title, body, source: 'human', chat_ref: null, revision: '', created_at: at, updated_at: at});
    await t.open({view: 'knowledge'}); await t.page.locator('#kn-notes').click(); const art = t.page.locator('article.item-card', {hasText: title}); await art.locator('.md').waitFor();
    assert.equal(await art.locator('script, img').count(), 0); assert.equal(await t.page.evaluate(() => window.__pwned), undefined);
    await art.getByRole('button', {name: 'Edit'}).click(); assert.equal(await t.page.getByRole('textbox', {name: 'Body'}).inputValue(), body);
    await t.page.getByRole('button', {name: 'Save note'}).click(); await t.page.locator('.note.ok', {hasText: 'Note saved.'}).waitFor();
    const saved = (await API('GET', `/knowledge/notes?project=${encodeURIComponent(P)}`)).find(n => n.title === title); assert.equal(saved.body, body, 'saving changed the body'); await t.shot('md-note-saved.png');
  }}
]);
