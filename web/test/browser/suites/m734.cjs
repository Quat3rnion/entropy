// M7.34: a renderer per tool family. Every row is fed through window.__sse (as in m726) with outputs captured from a real controller
// (test/fixtures/tool-outputs/*.json, see its capture/README.md), so the views are tested against what the tools print. Writes stay blocked;
// the attachment and screenshot images are served by page.route. Checks: one row anatomy (family icon and accent, status, summary chips), the
// per-family body, keyboard expand, Raw exactness, side by side diffs at desktop, Zen folding, empty and error states, and 360px.
const fs = require('node:fs');
const path = require('node:path');
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm734');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const DIR = path.resolve(__dirname, '../../fixtures/tool-outputs');
const FX = name => JSON.parse(fs.readFileSync(path.join(DIR, `${name}.json`), 'utf8'));
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC', 'base64');
const EDITED_PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC', 'base64');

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
const ZEN_ON = () => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); localStorage.setItem(k, JSON.stringify({...v, zen: true})); } catch { /* ignore */ } };
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
async function open(t, {zen = false} = {}) {
  await t.page.addInitScript(STREAM); if (zen) await t.page.addInitScript(ZEN_ON);
  const editId = /^attachment_id: (\S+)$/m.exec(FX('provider_image_edit-ok').output)[1];
  await fake(t.page).route(['GET /api/attachments/{id}/content'], r =>
    r.fulfill({status: 200, contentType: 'image/png', body: r.request().url().endsWith(`/attachments/${editId}/content`) ? EDITED_PNG : PNG}), {url: /\/api\/(attachments\/[^/]+\/content|screenshots\/shot-[^/]+)$/});
  await fake(t.page).route(['GET /api/attachments/{id}'], r => r.fulfill({status: 200, contentType: 'application/json', body: JSON.stringify({id: 'att', name: 'x.png', mime: 'image/png', size: PNG.length, kind: 'generated'})}));
  H.fakeChat(t, {}); await chatOpen(t);
}
async function ask(t, text) {
  await composer(t).fill(text); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
}
const asst = t => conv(t).locator('.msg[data-role=assistant]').last();
const DONE = text => ({text, model: 'capture-1', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], actions_raw: []});
/** Feed fixtures as one turn: a tool_call and its tool_result each, then the answer. Returns the assistant message. */
async function feed(t, names, {zen = false} = {}) {
  await open(t, {zen}); await ask(t, 'show the tools'); const a = asst(t); await a.waitFor();
  for (const [i, n] of names.entries()) {
    const f = FX(n); await ev(t, 'tool_call', {id: `c${i}`, name: f.name, arguments: f.arguments});
    await ev(t, 'tool_result', {id: `c${i}`, name: f.name, output: f.output, truncated: !!f.truncated});
  }
  await ev(t, 'done', DONE('Done.')); await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
  // Failed calls split successful runs; expose each run without opening individual rows.
  if (!zen) {
    for (const group of await a.getByRole('button', {name: /^\d+ tool calls completed$/}).all()) {
      assert.equal(await group.getAttribute('aria-expanded'), 'false');
      await group.press('Enter');
    }
  }
  return a;
}
const rows = a => a.locator('details.tcall');
const nth = (a, i) => rows(a).nth(i);
const chipsOf = row => row.locator('summary [data-tool-chips] .badge').allInnerTexts();
/** Open a row by keyboard: focus its summary and press Enter. */
async function openKey(t, row) { await row.locator(':scope > summary').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(el => el.open, await row.elementHandle()); }

// One fixture per family view (the family key and the body kind it must render).
const FAMILY_SET = [
  ['read', 'files', 'code'], ['glob', 'files', 'files'], ['grep', 'files', 'matches'], ['symbol_navigation', 'files', 'symbols'], ['ast-rewrite', 'files', 'diffs'],
  ['diagnostics-lsp-error', 'files', 'diagnostics'], ['attributed_edit-format', 'changes', 'diff'], ['managed_shell', 'exec', 'terminal'], ['tests-cargo', 'exec', 'terminal'],
  ['git_status', 'git', 'gitstatus'], ['git_diff', 'git', 'diffs'], ['web_search-ok', 'web', 'results'], ['browser-screenshot', 'browser', 'browser'],
  ['board_inspect', 'work', 'table'], ['schedule-create', 'work', 'schedules'], ['session_recover', 'work', 'next'], ['memory-patch', 'knowledge', 'changes'],
  ['dream-candidates', 'knowledge', 'dream'], ['skill_view', 'knowledge', 'skill'], ['skills_list', 'knowledge', 'skills'], ['skill_manage-create', 'knowledge', 'proposal'],
  ['question', 'ask', 'answer'], ['mcp-call-image', 'mcp', 'mcpresult'], ['mcp-list-ok', 'mcp', 'mcplist'], ['provider_image_generate-ok', 'image', 'text'],
  ['provider_image_edit-ok', 'image', 'text'], ['web_fetch-ok', 'web', 'page'],
];

module.exports = suite('m734', [
  {name: 'm734 renderer gaps: edited image and its source, fetched page excerpt, and MCP image lightbox', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const names = ['provider_image_edit-ok', 'web_fetch-ok', 'mcp-call-image'];
    const a = await feed(t, names);
    const [edit, page, mcp] = names.map((_, i) => nth(a, i));
    for (const row of [edit, page, mcp]) await openKey(t, row);
    assert.equal(await edit.locator('[data-image-source]').textContent(), FX(names[0]).arguments.image_path);
    const edited = edit.locator('[data-generated-image] img');
    const editedId = /^attachment_id: (\S+)$/m.exec(FX(names[0]).output)[1];
    assert.equal(await edited.getAttribute('src'), `/api/attachments/${editedId}/content`);
    await edited.scrollIntoViewIfNeeded();
    assert.deepEqual(await edited.evaluate(async img => {
      await img.decode();
      const canvas = document.createElement('canvas');
      const ctx = canvas.getContext('2d'); ctx.drawImage(img, 0, 0);
      return [...ctx.getImageData(0, 0, 1, 1).data];
    }), [0, 0, 255, 255]);
    assert.equal(await page.locator('[data-page-title]').textContent(), 'Fetch fixture page');
    assert.equal(await page.locator('[data-page-host]').textContent(), '127.0.0.1');
    assert.equal(await page.locator('[data-page-status]').innerText(), 'HTTP 200');
    assert.equal(await page.locator('[data-rendered] .md-h1').innerText(), 'Fixture guide');
    assert.equal(await page.getByRole('link', {name: 'setup guide'}).getAttribute('href'), new URL('/guide', FX(names[1]).arguments.url).href);
    assert.match(await page.locator('[data-fetch-continue]').textContent(), /offset=125/);
    const mcpId = JSON.parse(FX(names[2]).output.split('): ')[1]).content[0].attachment_id;
    const image = mcp.locator('[data-mcp-part=image] img');
    assert.equal(await image.getAttribute('src'), `/api/attachments/${mcpId}/content`);
    await image.scrollIntoViewIfNeeded();
    await image.evaluate(img => img.decode());
    await mcp.getByRole('button', {name: /View Image from get_logo/}).click();
    const lightbox = t.page.locator('dialog[open][data-variant=lightbox]');
    await lightbox.waitFor();
    assert.equal(await lightbox.locator('[data-lightbox-open]').getAttribute('href'), `/api/attachments/${mcpId}/content`);
    assert.equal(await lightbox.locator('[data-lightbox-kind]').innerText(), 'MCP image');
    await t.page.keyboard.press('Escape');
    await noOverflow(t);
  }},
  {name: 'm734 families: every family draws one anatomy (icon in its accent, status, summary, chips) and opens by keyboard to its own view; Raw is exact', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const a = await feed(t, FAMILY_SET.map(x => x[0]));
    assert.equal(await rows(a).count(), FAMILY_SET.length);
    // Distinct accents: the icon colour comes from --chart-N per family; two families with different accents differ in colour.
    const colours = new Map();
    for (const [i, [fx, family, kind]] of FAMILY_SET.entries()) {
      const row = nth(a, i), f = FX(fx);
      assert.equal(await row.getAttribute('data-family'), family, fx); assert.equal(await row.getAttribute('data-tool-call'), f.name, fx);
      assert.equal(await row.locator('summary .tc-fam svg[data-icon]').count(), 1, `${fx}: icon`);
      assert.equal(await row.locator('summary [data-tool-status-badge]').innerText(), 'done', fx);
      colours.set(family, await row.locator('summary .tc-fam').evaluate(e => getComputedStyle(e).color));
      assert.ok(!(await row.getAttribute('open')), `${fx} is open before the operator opens it`);
      await openKey(t, row);
      assert.equal(await row.locator('[data-tool-result]').getAttribute('data-kind'), kind, fx);
      // Raw: hidden until pressed, then the exact output (the stream sends at most 4000 characters, and these are shorter).
      assert.ok(await row.locator('[data-raw]').isHidden(), `${fx}: raw visible before Raw`);
      await row.locator('[data-raw-toggle]').focus(); await t.page.keyboard.press('Enter');
      assert.equal(await row.locator('[data-raw-output]').textContent(), f.output, `${fx}: Raw is not exact`);
      await t.page.keyboard.press('Enter'); assert.ok(await row.locator('[data-raw]').isHidden());
    }
    assert.notEqual(colours.get('files'), colours.get('exec')); assert.notEqual(colours.get('mcp'), colours.get('files')); assert.notEqual(colours.get('git'), colours.get('web'));
    await noOverflow(t);
    // Every row's content stays inside the row at this width.
    const wide = await rows(a).evaluateAll(es => es.filter(e => e.scrollWidth > e.clientWidth + 1).map(e => { const r = e.getBoundingClientRect(); const out = [...e.querySelectorAll('*')].filter(x => x.getBoundingClientRect().right > r.right + 1).slice(0, 3).map(x => `${x.tagName}.${x.className}`); return `${e.dataset.toolCall}: ${out.join(' ')}`; }));
    assert.deepEqual(wide, [], 'rows scroll sideways');
    for (const [i, [fx]] of FAMILY_SET.entries()) { const row = nth(a, i); await row.scrollIntoViewIfNeeded(); if (t.vpName === 'desktop' || i % 3 === 0) await row.screenshot({path: shotPath(`m734-${fx}-${t.vpName}.png`)}).catch(() => {}); }
  }},
  {name: 'm734 collapsed chips: counts, test totals, diagnostics, git groups, web results, memory ops and skill approval state on the summary line', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const names = ['grep', 'tests-cargo', 'tests-node', 'tests-vitest', 'tests-pytest', 'diagnostics-lsp-error', 'git_status', 'git_diff', 'web_search-ok', 'memory-patch', 'skill_manage-create', 'attributed_edit-format', 'question-declined'];
    const a = await feed(t, names); const c = i => chipsOf(nth(a, i));
    assert.deepEqual(await c(0), ['5 matches in 1 file']);
    for (const i of [1, 2, 3, 4]) assert.ok((await c(i)).includes('1 failed'), names[i]);
    assert.deepEqual(await c(1), ['2 passed', '1 failed', '1 skipped']);
    assert.deepEqual(await c(5), ['1 error', '1 hint']); assert.equal(await nth(a, 5).locator('[data-chip=error]').getAttribute('data-tone'), 'bad');
    assert.deepEqual(await c(6), ['1 staged', '1 not staged', '3 untracked']); assert.deepEqual(await c(7), ['1 file', '+4', '\u22122']);
    assert.deepEqual(await c(8), ['3 results', 'via searxng']); assert.deepEqual(await c(9), ['1 patched', '1 removed']);
    assert.deepEqual(await c(10), ['awaiting operator trust']); assert.deepEqual(await c(11), ['+1', '\u22121', 'formatted: rustfmt']); assert.deepEqual(await c(12), ['declined']);
    // The summary text itself stays the argument summary (chips are separate), and the label reads both.
    assert.equal((await nth(a, 0).locator('[data-tool-summary]').innerText()).replace(/\s+/g, ' ').trim(), "Search 'add' in *.rs");
    assert.match(await nth(a, 1).locator('summary').getAttribute('aria-label'), /^Tool tests \(Execution\), done: Run tests cargo test --quiet; 2 passed; 1 failed; 1 skipped$/);
    await t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'})); await t.shot(`m734-chips-${t.vpName}.png`);
  }},
  {name: 'm734 bodies: tests list failing names first; diagnostics by severity with file:line; grep by file with highlights; git groups; web cards; memory changes; MCP by type', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const names = ['tests-pytest', 'tests-vitest', 'diagnostics-cargo-error', 'grep-context', 'git_status', 'web_search-ok', 'memory-patch', 'mcp-call-text', 'mcp-call-image', 'skill_view', 'dream-candidates', 'schedule-create'];
    const a = await feed(t, names); for (let i = 0; i < names.length; i++) await nth(a, i).locator(':scope > summary').click();
    const r = i => nth(a, i);
    // Tests: the failing names come before the terminal output.
    const py = r(0).locator('[data-tests=pytest]'); assert.deepEqual(await py.locator('[data-failing] li').allInnerTexts(), ['py/test_math.py::test_fails']);
    assert.ok(await r(0).evaluate(e => { const f = e.querySelector('[data-failing]'), o = e.querySelector('.tc-term'); return !!(f.compareDocumentPosition(o) & Node.DOCUMENT_POSITION_FOLLOWING); }), 'failing names are not first');
    assert.deepEqual(await r(1).locator('[data-failing] li').allInnerTexts(), ['tests/vmath.test.js > fails on purpose']);
    assert.ok(!/\u001b|\[3\dm/.test(await r(1).locator('.tc-term').first().innerText()), 'ANSI codes are visible');
    // Diagnostics: one error group with file:line, the summary line as a note.
    assert.deepEqual(await r(2).locator('[data-severity]').evaluateAll(es => es.map(e => e.dataset.severity)), ['error']);
    assert.equal(await r(2).locator('.tc-loc').first().innerText(), 'src/broken.rs:2:5'); assert.match(await r(2).locator('[data-tool-note]').innerText(), /could not compile/);
    const dd = r(2).locator('[data-diag-detail]'); assert.equal(await dd.getAttribute('aria-expanded'), 'false'); await dd.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await dd.getAttribute('aria-expanded'), 'true'); assert.match(await r(2).locator('.tc-diag pre').innerText(), /expected `u32`, found `&str`/);
    // grep: grouped by file, the pattern marked, context lines muted.
    assert.equal(await r(3).locator('[data-match-file]').count(), 1); assert.equal(await r(3).locator('mark').count(), 5, 'the first 20 lines');
    await r(3).locator('[data-show-all=m0]').click(); assert.equal(await r(3).locator('mark').count(), 7);
    assert.ok(await r(3).locator('[data-match=false]').count() > 0); assert.deepEqual([...new Set(await r(3).locator('mark').allInnerTexts())], ['fn ']);
    // git_status groups.
    assert.deepEqual(await r(4).locator('[data-git-group]').evaluateAll(es => es.map(e => e.dataset.gitGroup)), ['staged', 'unstaged', 'untracked']);
    // web: cards with a safe link out.
    const res = r(5).locator('[data-result]'); assert.equal(await res.count(), 3);
    const link = res.first().locator('a'); assert.equal(await link.getAttribute('href'), 'https://svelte.dev/docs/svelte/what-are-runes'); assert.equal(await link.getAttribute('rel'), 'noopener noreferrer'); assert.equal(await link.getAttribute('target'), '_blank');
    // memory: one change per operation with its op.
    assert.deepEqual(await r(6).locator('[data-op]').evaluateAll(es => es.map(e => e.dataset.op)), ['patch', 'remove']);
    // MCP: Markdown rendered, an image loaded from the controller, JSON pretty.
    assert.equal(await r(7).locator('[data-mcp-part=markdown] h1, [data-mcp-part=markdown] h2, [data-mcp-part=markdown] h3, [data-mcp-part=markdown] h4').count() >= 1, true);
    assert.equal(await r(7).locator('[data-mcp-part=markdown] strong').count(), 2);
    assert.deepEqual(await r(8).locator('[data-mcp-part]').evaluateAll(es => es.map(e => e.dataset.mcpPart)), ['image', 'json']); assert.equal(await r(8).locator('[data-mcp-part=image] img').count(), 1);
    // skill_view: rendered markdown and the approval state.
    assert.equal(await r(9).locator('[data-skill-state]').getAttribute('data-tone'), 'warn'); assert.equal(await r(9).locator('.tc-md ol li').count(), 2);
    // dream: the proposed entry as added lines.
    assert.ok(await r(10).locator('[data-proposal=consolidate] .dl[data-k=add]').count() >= 3);
    // schedule: a next-run card.
    assert.match(await r(11).locator('[data-schedule]').innerText(), /Next run\s+2026-\d\d-\d\d \d\d:\d\d UTC/i);
    await noOverflow(t);
    for (const [i, n] of names.entries()) { await r(i).scrollIntoViewIfNeeded(); await r(i).screenshot({path: shotPath(`m734-body-${n}-${t.vpName}.png`)}).catch(() => {}); }
  }},
  {name: 'm734 side by side: a diff offers Unified and Side by side at desktop width by keyboard; at 360px only the unified diff shows', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const a = await feed(t, ['git_diff']); const row = nth(a, 0); await openKey(t, row);
    const fig = row.locator('.tc-dfig').first(), tog = fig.locator('[data-split-toggle]');
    if (t.vpName === 'mobile') { assert.ok(await tog.isHidden(), 'the side by side control shows at 360px'); assert.ok(await fig.locator('pre.tc-uni').isVisible()); await noOverflow(t); return; }
    const w = await row.evaluate(e => e.clientWidth); if (w < 720) { assert.ok(await tog.isHidden()); return; }
    await tog.focus(); await t.page.keyboard.press('Enter'); assert.equal(await tog.getAttribute('aria-pressed'), 'true'); assert.equal(await fig.getAttribute('data-mode'), 'split');
    assert.ok(await fig.locator('pre.tc-uni').isHidden()); const split = fig.locator('.tc-split'); assert.ok(await split.isVisible());
    assert.ok(await split.locator('.tc-srow .dl[data-k=del] + .dl[data-k=add]').count() >= 2, 'removed and added lines are not side by side');
    await row.screenshot({path: shotPath(`m734-split-${t.vpName}.png`)}).catch(() => {});
    await fig.getByRole('button', {name: 'Unified'}).click(); assert.ok(await fig.locator('pre.tc-uni').isVisible());
  }},
  {name: 'm734 honest states: an empty result says what is empty, errors keep the error tone, a truncated output says so, the shell shows sandbox state', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const names = ['glob-empty', 'grep-none', 'agent_message-unread', 'diagnostics-lsp-empty', 'mcp-list', 'web_search', 'attributed_edit-error', 'managed_shell-long', 'managed_shell-fail'];
    const a = await feed(t, names); for (let i = 0; i < names.length; i++) await nth(a, i).locator(':scope > summary').click();
    const r = i => nth(a, i);
    assert.equal(await r(0).locator('[data-tool-empty]').innerText(), "No files match '*.zig'."); assert.equal(await r(1).locator('[data-tool-empty]').innerText(), "No matches for 'zzzz_nothing'.");
    assert.equal(await r(2).locator('[data-tool-empty]').innerText(), 'No messages.'); assert.match(await r(3).innerText(), /no problems/);
    assert.match(await r(4).innerText(), /No trusted, enabled MCP server/);
    for (const i of [5, 6]) { assert.equal(await r(i).getAttribute('data-status'), 'error', names[i]); assert.equal(await r(i).locator('pre.tc-err').count(), 1); assert.equal(await chipsOf(r(i)).then(c => c.length), 0); }
    assert.equal(await r(7).locator('[data-truncated]').count(), 1); assert.equal(await r(7).locator('[data-show-all=stdout]').count(), 1);
    assert.equal(await r(8).locator('[data-exit]').innerText(), 'exit 3'); assert.equal(await r(8).locator('[data-sandboxed]').count(), 1);
    assert.equal(await r(8).locator('[data-shell-footer] [data-foot]').count() > 0, true);
    await t.shot(`m734-states-${t.vpName}.png`);
  }},
  {name: 'm734 zen: the family rows fold into one work line and expand to the same rows', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const a = await feed(t, ['grep', 'tests-cargo', 'git_status'], {zen: true});
    const z = a.locator('[data-zen-work]'); await z.waitFor(); assert.equal(await z.count(), 1); assert.ok(await rows(a).first().isHidden(), 'rows show in Zen before the line opens');
    await z.locator('button, summary').first().click(); await rows(a).first().waitFor();
    assert.deepEqual(await rows(a).evaluateAll(es => es.map(e => e.dataset.family)), ['files', 'exec', 'git']); await noOverflow(t);
    await t.shot(`m734-zen-${t.vpName}.png`);
  }},
]);

function shotPath(file) { const dir = process.env.SHOT_DIR || '/arboretum/entropy-m734/scratch-shots'; fs.mkdirSync(dir, {recursive: true}); return path.join(dir, file); }
