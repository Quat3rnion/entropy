// M7.35: the theme engine. Every built-in theme is switched through the command palette (by keyboard) and its tokens are checked on :root,
// with a board and a chat screenshot each; Follow system uses emulated prefers-color-scheme; the choice persists, and a reload paints the
// theme before the app bundle runs (the bundle is held back by page.route, so only public/theme-init.js can have set it); export and import
// round trip; the editor's contrast warning, the confirm below AA and the AAA block; 360px and keyboard. Writes stay blocked: themes live
// in localStorage only.
const fs = require('node:fs');
const path = require('node:path');
const {pathToFileURL} = require('node:url');
const {suite, assert} = require('../lib.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const themesLib = () => import(pathToFileURL(path.resolve(__dirname, '../../../src/lib/themes.js')).href);
const FX = name => JSON.parse(fs.readFileSync(path.resolve(__dirname, '../../fixtures/tool-outputs', `${name}.json`), 'utf8'));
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
const ev = (t, name, data) => t.page.evaluate(([n, d]) => window.__sse.send(n, d), [name, data]);
/** A chat turn with tool rows of several families (one opened) and an answer. */
async function chatTurn(t) {
  await t.page.addInitScript(STREAM); H.fakeChat(t, {}); await chatOpen(t);
  await composer(t).fill('check the build'); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl && document.querySelector('textarea[role=combobox]')?.value === '', null, {timeout: 8000});
  for (const [i, n] of ['read', 'git_status', 'tests-cargo', 'attributed_edit-format', 'web_search-ok'].entries()) {
    const f = FX(n); await ev(t, 'tool_call', {id: `c${i}`, name: f.name, arguments: f.arguments});
    await ev(t, 'tool_result', {id: `c${i}`, name: f.name, output: f.output, truncated: !!f.truncated});
  }
  await ev(t, 'done', {text: 'The build is **green**. See `src/lib.rs` and [the log](https://example.invalid/log).', model: 'capture-1', thinking: null, tool_calls: [], actions: [], commands: [], skills: [], actions_raw: []});
  await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
  // The failed test run stays visible between two pairs of completed calls.
  const groups = conv(t).getByRole('button', {name: '2 tool calls completed'});
  assert.equal(await groups.count(), 2);
  await groups.first().press('Enter');
  await groups.last().press('Enter');
  const row = conv(t).locator('details.tcall').nth(3); await row.locator(':scope > summary').click();
}
/** Choose a theme with the palette, by keyboard only. */
async function paletteTheme(t, name) {
  await t.page.keyboard.press('Control+k'); const input = t.page.getByRole('combobox', {name: 'Command'}); await input.waitFor();
  await input.fill(`Theme: ${name}`);
  const first = t.page.locator('#pal-list [role=option]').first();
  assert.equal(await first.innerText(), `Theme: ${name}`);
  await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor({state: 'detached'});
}
const rootState = t => t.page.evaluate(() => {
  const cs = getComputedStyle(document.documentElement);
  return {id: document.documentElement.dataset.themeId, mode: document.documentElement.dataset.theme, bg: cs.getPropertyValue('--bg').trim(), text: cs.getPropertyValue('--text').trim(),
    chart6: cs.getPropertyValue('--chart-6').trim(), htmlBg: cs.backgroundColor};
});
const rgbOf = hex => { const h = hex.replace('#', ''); return `rgb(${parseInt(h.slice(0, 2), 16)}, ${parseInt(h.slice(2, 4), 16)}, ${parseInt(h.slice(4, 6), 16)})`; };
async function display(t) {
  await t.go('settings'); await t.page.locator('.cc-nav').getByRole('button', {name: 'Display', exact: true}).click();
  await t.page.locator('[data-theme-settings]').waitFor();
}
async function pickCombo(t, label, text) {
  const c = t.page.getByRole('combobox', {name: label, exact: true}); await c.scrollIntoViewIfNeeded(); await c.click(); await c.fill(text);
  await t.page.locator('.combo-list [role=option]').filter({hasText: text}).first().click();
}
/** Hold back the app bundle so the page shows only what theme-init.js painted; returns a release function. */
async function holdBundle(t) {
  let release; const gate = new Promise(r => { release = r; });
  // Exercise the gap between parsing #app and applying the render-blocking CSS.
  await t.page.route(/\/assets\/[^/]+\.css$/, async r => {
    await new Promise(resolve => setTimeout(resolve, 250));
    await r.continue();
  });
  await t.page.route(/\/(assets\/index-[^/]+\.js|src\/main\.js)(\?.*)?$/, async r => { await gate; await r.continue(); });
  return () => release();
}

async function beforeAppPaint(t) {
  await t.page.reload({waitUntil: 'commit'});
  // The parser can reach #app before the first possible styled frame. Wait
  // for CSS, not the expected color. The app bundle is still blocked.
  await t.page.waitForFunction(() => document.getElementById('app') &&
    [...document.querySelectorAll('link[rel=stylesheet]')].every(link => link.sheet));
  return rootState(t);
}

module.exports = suite('m735', [
  {name: 'm735 switching: every built-in theme applies all its tokens on :root through the palette command; board and chat screenshots', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {BUILTINS, TOKENS} = await themesLib();
    await t.open(); await chatTurn(t);
    for (const th of BUILTINS) {
      await paletteTheme(t, th.name);
      const s = await rootState(t);
      assert.equal(s.id, th.id); assert.equal(s.mode, th.mode); assert.equal(s.bg, th.tokens.bg, `${th.id} --bg`); assert.equal(s.chart6, th.tokens['chart-6']);
      assert.equal(s.htmlBg, rgbOf(th.tokens.bg), `${th.id} page background`);
      const missing = await t.page.evaluate(ks => ks.filter(k => !getComputedStyle(document.documentElement).getPropertyValue(`--${k}`).trim()), TOKENS);
      assert.deepEqual(missing, [], `${th.id}: tokens not set`);
      // The tool family icon takes the theme's chart colour.
      const fam = await conv(t).locator('details.tcall[data-family=files] .tc-fam').first().evaluate(e => getComputedStyle(e).color);
      assert.equal(fam, rgbOf(th.tokens['chart-2']), `${th.id}: Files family accent`);
      await t.page.waitForTimeout(60); await t.shot(`m735-${th.id}-chat.png`);
    }
    await t.go('board'); await t.page.locator('table.data tbody tr, .k-card').first().waitFor({timeout: 15000}).catch(() => {});
    for (const th of BUILTINS) { await paletteTheme(t, th.name); assert.equal((await rootState(t)).id, th.id); await t.page.waitForTimeout(60); await t.shot(`m735-${th.id}-board.png`); }
  }},
  {name: 'm735 follow system: the dark and light theme follow emulated prefers-color-scheme, live and after a reload with no flash', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {findTheme} = await themesLib();
    await t.page.emulateMedia({colorScheme: 'dark'});
    await t.open(); await display(t);
    await t.page.getByRole('button', {name: 'Follow system'}).click();
    assert.equal(await t.page.getByRole('button', {name: 'Follow system'}).getAttribute('aria-pressed'), 'true');
    await pickCombo(t, 'Dark theme', 'Dracula'); await pickCombo(t, 'Light theme', 'Solarized Light');
    assert.equal((await rootState(t)).id, 'dracula');
    assert.match(await t.page.locator('[data-theme-now]').innerText(), /prefers dark: Dracula is in use/);
    await t.page.emulateMedia({colorScheme: 'light'}); await t.page.waitForTimeout(150);
    assert.equal((await rootState(t)).id, 'solarized-light', 'the system switch did not apply the light theme');
    await t.shot('m735-follow-light.png');
    // Reload while the system prefers dark: theme-init.js paints Dracula before the bundle runs.
    await t.page.emulateMedia({colorScheme: 'dark'});
    const release = await holdBundle(t);
    const early = await beforeAppPaint(t);
    assert.equal(early.id, 'dracula'); assert.equal(early.htmlBg, rgbOf(findTheme('dracula').tokens.bg), 'first paint is not the chosen theme');
    assert.equal(await t.page.locator('.topbar').count(), 0, 'the app ran before the check');
    release(); await t.page.locator('.topbar').waitFor();
    assert.equal((await rootState(t)).id, 'dracula');
  }},
  {name: 'm735 fixed choice persists; the header switch toggles the pair; a reload paints it before the app runs', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {findTheme} = await themesLib();
    await t.page.emulateMedia({colorScheme: 'light'});
    await t.open(); await paletteTheme(t, 'Gruvbox Dark'); await paletteTheme(t, 'Rosé Pine Dawn');
    assert.equal((await rootState(t)).id, 'rose-pine-dawn');
    const sw = t.page.locator('[data-theme-switch]');
    assert.equal(await sw.getByRole('button', {name: 'Dark', exact: true}).getAttribute('title'), 'Use Gruvbox Dark');
    await sw.getByRole('button', {name: 'Dark', exact: true}).focus(); await t.page.keyboard.press('Enter');
    assert.equal((await rootState(t)).id, 'gruvbox-dark'); assert.equal(await sw.getByRole('button', {name: 'Dark', exact: true}).getAttribute('aria-pressed'), 'true');
    const release = await holdBundle(t);
    const early = await beforeAppPaint(t);
    assert.equal(early.id, 'gruvbox-dark'); assert.equal(early.htmlBg, rgbOf(findTheme('gruvbox-dark').tokens.bg));
    assert.equal(await t.page.locator('.topbar').count(), 0);
    release(); await t.page.locator('.topbar').waitFor(); await t.page.waitForTimeout(200);
    assert.equal((await rootState(t)).id, 'gruvbox-dark');
    const saved = await t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2')));
    assert.equal(saved.themeDark, 'gruvbox-dark'); assert.equal(saved.themeLight, 'rose-pine-dawn'); assert.equal(saved.themeFollow, false);
  }},
  {name: 'm735 export and import round trip; a bad file shows clear errors; the imported theme can be used and deleted', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {findTheme, TOKENS} = await themesLib();
    await t.open(); await paletteTheme(t, 'Tokyo Night Storm'); await display(t);
    const [dl] = await Promise.all([t.page.waitForEvent('download'), t.page.locator('[data-export-current]').click()]);
    assert.match(dl.suggestedFilename(), /tokyo-night-storm\.entropy-theme\.json$/);
    const text = fs.readFileSync(await dl.path(), 'utf8'), obj = JSON.parse(text);
    assert.equal(obj.name, 'Tokyo Night Storm'); assert.deepEqual(Object.keys(obj.tokens), TOKENS); assert.deepEqual(obj.tokens, findTheme('tokyo-night-storm').tokens);
    const imp = t.page.locator('[data-theme-import]'); await imp.locator('summary').click();
    await imp.locator('[data-theme-import-text]').fill('{"name": "", "mode": "dim", "tokens": {"bg": "url(x)"}}'); await imp.locator('[data-theme-import-go]').click();
    const errs = await t.page.locator('[data-theme-import-errors]').innerText();
    assert.match(errs, /not imported/); assert.match(errs, /"name" is missing/); assert.match(errs, /"mode" must be/); assert.match(errs, /Token "bg"/);
    assert.equal(await t.page.locator('[data-theme-import-errors]').getAttribute('role'), 'alert');
    await imp.locator('[data-theme-import-text]').fill(text); await imp.locator('[data-theme-import-go]').click();
    const item = t.page.locator('[data-custom-theme]').filter({hasText: 'Tokyo Night Storm (imported)'}); await item.waitFor();
    assert.match(await t.page.locator('[data-theme-notice]').innerText(), /Imported "Tokyo Night Storm \(imported\)"/);
    await item.getByRole('button', {name: 'Use'}).click();
    const s = await rootState(t); assert.match(s.id, /^custom-/); assert.equal(s.bg, findTheme('tokyo-night-storm').tokens.bg);
    // A second export of the custom theme is byte-identical in its tokens.
    const [dl2] = await Promise.all([t.page.waitForEvent('download'), item.getByRole('button', {name: 'Export file'}).click()]);
    assert.deepEqual(JSON.parse(fs.readFileSync(await dl2.path(), 'utf8')).tokens, obj.tokens);
    await t.shot('m735-custom-list.png');
    // The palette lists the custom theme too.
    await paletteTheme(t, 'Entropy Night'); await paletteTheme(t, 'Tokyo Night Storm (imported) (custom)'); assert.match((await rootState(t)).id, /^custom-/);
    const del = item.getByRole('button', {name: 'Delete'}); await del.click(); await item.getByRole('button', {name: 'Confirm delete'}).click();
    await item.waitFor({state: 'detached'});
    assert.equal((await rootState(t)).id, 'entropy-night', 'a deleted theme falls back to Entropy Night');
  }},
  {name: 'm735 editor: grouped tokens, live preview, inline contrast warnings, confirm below AA, AAA block for high contrast', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open(); await display(t);
    await pickCombo(t, 'Duplicate from', 'Entropy Night'); await t.page.locator('[data-theme-duplicate]').click();
    const ed = t.page.locator('[data-theme-editor]'); await ed.waitFor();
    assert.equal(await ed.locator('[data-token-group]').count(), 7);
    assert.match(await ed.locator('[data-theme-check-summary]').innerText(), /^(\d+) of \1 contrast pairs pass$/);
    await ed.locator('[data-theme-name]').fill('Dim test');
    const muted = ed.locator('[data-token=muted] input.mono'); await muted.fill('#2a2533');
    const warn = ed.locator('[data-contrast-warning=muted]'); await warn.waitFor();
    assert.match(await warn.innerText(), /muted on bg \d\.\d\d:1, needs 4\.5:1/);
    assert.equal(await muted.getAttribute('aria-describedby'), await warn.getAttribute('id'));
    assert.equal(await ed.locator('[data-theme-preview]').evaluate(e => getComputedStyle(e).getPropertyValue('--muted').trim()), '#2a2533', 'the preview uses the draft');
    assert.notEqual(await t.page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--muted').trim()), '#2a2533', 'the page must keep its theme');
    assert.ok(await ed.locator('[data-theme-preview] details.tcall').count() >= 3, 'the preview shows tool rows');
    // An invalid value blocks the save and says why.
    await ed.locator('[data-token-group=accent] > summary').click();
    const acc = ed.locator('[data-token=accent] input.mono'); await acc.fill('purple');
    assert.equal(await ed.locator('[data-theme-save]').isDisabled(), true); await ed.locator('[data-token=accent] [data-problem]').waitFor();
    await acc.fill('#b69cff');
    await t.shot('m735-editor-warning.png');
    await ed.locator('[data-theme-save]').click(); await ed.locator('[data-theme-confirm]').waitFor();
    assert.match(await ed.locator('[data-theme-confirm]').innerText(), /below WCAG AA/);
    assert.equal(await ed.locator('[data-theme-save]').innerText(), 'Save anyway');
    await ed.locator('[data-theme-save]').click();
    const item = t.page.locator('[data-custom-theme]').filter({hasText: 'Dim test'}); await item.waitFor();
    assert.match(await item.innerText(), /below bar/);
    // High contrast: below AAA cannot be saved.
    await pickCombo(t, 'Duplicate from', 'High Contrast Dark'); await t.page.locator('[data-theme-duplicate]').click(); await ed.waitFor();
    assert.equal(await ed.locator('[data-theme-aaa]').isChecked(), true);
    await ed.locator('[data-token=text-2] input.mono').fill('#8a8a8a');
    await ed.locator('[data-theme-aaa-block]').waitFor(); assert.equal(await ed.locator('[data-theme-save]').isDisabled(), true);
    await ed.locator('[data-theme-aaa]').uncheck(); assert.equal(await ed.locator('[data-theme-save]').isDisabled(), false);
    await ed.locator('[data-theme-cancel]').click(); await ed.waitFor({state: 'detached'});
  }},
  {name: 'm735 360px and keyboard: theme settings, the editor and three themes fit; choices work by keyboard only', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open();
    for (const [id, name] of [['firehouse-night', 'Firehouse Night'], ['catppuccin-latte', 'Catppuccin Latte'], ['high-contrast-dark', 'High Contrast Dark']]) {
      await paletteTheme(t, name); assert.equal((await rootState(t)).id, id); await noOverflow(t); await t.shot(`m735-${id}-360.png`);
    }
    await display(t);
    await t.page.getByRole('button', {name: 'Follow system'}).focus(); await t.page.keyboard.press('Enter');
    assert.equal(await t.page.getByRole('button', {name: 'Follow system'}).getAttribute('aria-pressed'), 'true');
    await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab');
    assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('aria-label') ?? document.activeElement.labels?.[0]?.innerText), 'Dark theme');
    await t.page.keyboard.press('Control+a'); await t.page.keyboard.type('Nord'); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.emulateMedia({colorScheme: 'dark'}); await t.page.waitForTimeout(150);
    assert.equal((await rootState(t)).id, 'nord');
    await noOverflow(t); await t.shot('m735-settings-360.png');
    await pickCombo(t, 'Duplicate from', 'Nord'); await t.page.locator('[data-theme-duplicate]').click(); await t.page.locator('[data-theme-editor]').waitFor();
    await noOverflow(t); await t.page.locator('[data-theme-preview]').scrollIntoViewIfNeeded(); await t.shot('m735-editor-360.png');
    // The colour picker, the value field and the Save button are reachable by Tab.
    await t.page.locator('[data-theme-name]').focus(); let seen = new Set();
    for (let i = 0; i < 12; i++) { await t.page.keyboard.press('Tab'); seen.add(await t.page.evaluate(() => document.activeElement.type || document.activeElement.tagName)); }
    assert.ok(seen.has('color') && seen.has('text'), `tab order: ${[...seen].join(',')}`);
  }}
]);
