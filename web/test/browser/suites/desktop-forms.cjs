// 4.04 (desktop part): the local forms of the desktop shell (crates/desktop/empty) in dark and light, at their native
// window sizes and with 200% text. The search field of the mute form has a visible label, error text has at least
// 4.5:1 contrast, every control shows a solid focus indicator with at least 3:1 contrast, the keyboard reaches every
// control, and with 200% text no control or text is clipped or hidden.
//
// The pages are opened from disk (file://) with a stub of the Tauri IPC (window.__TAURI_INTERNALS__.invoke). Nothing
// talks to a controller, so the suite needs no scratch controller. Run it alone from web/:
//   node -e "require('./test/browser/lib.cjs').runAll([require('./test/browser/suites/desktop-forms.cjs')]).then(c => process.exit(c))"
// Set SHOT_DIR to keep the screenshots.
const path = require('node:path');
const {pathToFileURL} = require('node:url');
const {suite, assert} = require('../lib.cjs');

// DESKTOP_EMPTY_DIR points the suite at another copy of the pages, for example the committed ones for a RED run.
const EMPTY = process.env.DESKTOP_EMPTY_DIR || path.join(__dirname, '../../../../crates/desktop/empty');
const page = name => pathToFileURL(path.join(EMPTY, name)).href;
// Window sizes from crates/desktop/src/win.rs (open_setup_window, start_local_async, the startup failure and the mute window).
const WINDOWS = {
  setup: {file: 'setup.html', width: 480, height: 340},
  mutes: {file: 'mutes.html', width: 480, height: 420},
  'startup-error': {file: 'startup-error.html', width: 480, height: 320},
  'startup-progress': {file: 'startup-progress.html', width: 420, height: 220}
};
const LONG = 'Could not reach https://entropy.example.internal/very/long/path/segment/that/does/not/wrap/naturally/at/all: connection refused';
const PROJECTS = Array.from({length: 12}, (_, i) => ({id: `p${i + 1}`, name: i === 3 ? 'A project with a very long name that must wrap inside the narrow mute window' : `Project ${i + 1}`}));

// The Tauri IPC stub. `spec` maps a command to {ok: value} or {err: text}; calls are recorded on window.__calls.
async function stub(p, spec) {
  await p.addInitScript(s => {
    window.__calls = [];
    window.__TAURI_INTERNALS__ = {invoke: (command, args) => {
      window.__calls.push({command, args});
      const r = s[command];
      if (!r) return Promise.resolve(null);
      return r.err !== undefined ? Promise.reject(r.err) : Promise.resolve(r.ok);
    }};
  }, spec);
}

async function openForm(t, name, scheme, spec = {}) {
  const w = WINDOWS[name];
  await t.page.setViewportSize({width: w.width, height: w.height});
  await t.page.emulateMedia({colorScheme: scheme});
  await stub(t.page, spec);
  await t.page.goto(page(w.file));
  await t.page.waitForLoadState('load');
}

// In-page: WCAG contrast of an element's text (or outline) against the colour that is painted behind it.
const contrastOf = ([sel, which]) => {
  const parse = c => { const m = c.match(/rgba?\(([^)]+)\)/); if (!m) return null; const v = m[1].split(/[ ,/]+/).filter(Boolean).map(Number); return {r: v[0], g: v[1], b: v[2], a: v[3] ?? 1}; };
  const lum = ({r, g, b}) => { const f = x => { x /= 255; return x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4; }; return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b); };
  const dark = matchMedia('(prefers-color-scheme: dark)').matches;
  // Chromium paints a transparent root with the canvas colour of the used color-scheme.
  const canvas = dark ? {r: 18, g: 18, b: 18, a: 1} : {r: 255, g: 255, b: 255, a: 1};
  const el = typeof sel === 'string' ? document.querySelector(sel) : sel;
  let bg = null;
  for (let a = which === 'outline' ? el.parentElement : el; a; a = a.parentElement) { const c = parse(getComputedStyle(a).backgroundColor); if (c && c.a > 0.99) { bg = c; break; } }
  bg = bg ?? canvas;
  const cs = getComputedStyle(el);
  const fg = parse(which === 'outline' ? cs.outlineColor : cs.color);
  const l1 = lum(fg), l2 = lum(bg);
  return {ratio: (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05), fg: which === 'outline' ? cs.outlineColor : cs.color, style: cs.outlineStyle, width: parseFloat(cs.outlineWidth)};
};

// Tab through the page and check every stop: a solid outline of at least 2px with 3:1 contrast, inside the window and not covered.
async function tabAll(t, label) {
  const p = t.page;
  const expected = await p.evaluate(() => [...document.querySelectorAll('button, input, select, textarea, a[href]')]
    .filter(e => !e.disabled && !e.hidden && e.getClientRects().length).map(e => e.id || e.value || e.textContent.trim()));
  const seen = new Set(), bad = [];
  await p.evaluate(() => { document.activeElement?.blur(); window.scrollTo(0, 0); });
  for (let i = 0; i < expected.length + 4; i++) {
    await p.keyboard.press('Tab');
    const f = await p.evaluate(contrast => {
      const e = document.activeElement; if (!e || e === document.body) return null;
      const r = e.getBoundingClientRect(), top = document.elementFromPoint(Math.min(Math.max(r.left + r.width / 2, 1), innerWidth - 1), Math.min(Math.max(r.top + r.height / 2, 1), innerHeight - 1));
      return {id: e.id || e.value || e.textContent.trim(), c: new Function('return ' + contrast)()([e, 'outline']),
        inside: r.top >= 0 && r.left >= 0 && r.bottom <= innerHeight + 0.5 && r.right <= innerWidth + 0.5, covered: !(top && (top === e || e.contains(top) || top.contains(e) || top === e.closest('label')))};
    }, contrastOf.toString());
    if (!f) continue;
    seen.add(f.id);
    if (f.c.style !== 'solid' || f.c.width < 2) bad.push(`${f.id}: focus outline is ${f.c.style} ${f.c.width}px`);
    else if (f.c.ratio < 3) bad.push(`${f.id}: focus outline ${f.c.fg} has ${f.c.ratio.toFixed(2)}:1`);
    if (!f.inside) bad.push(`${f.id}: focused control is outside the window`);
    if (f.covered) bad.push(`${f.id}: focused control is covered`);
  }
  assert.deepEqual(expected.filter(id => !seen.has(id)), [], `${label}: Tab does not reach every control`);
  assert.deepEqual([...new Set(bad)], [], `${label}: focus indicator`);
}

// 200% text: no horizontal overflow, no clipped text box, and every control can be scrolled fully into the window and is on top.
async function assertZoomed(t, label) {
  const r = await t.page.evaluate(() => {
    document.documentElement.style.fontSize = '200%';
    const out = [];
    const se = document.scrollingElement;
    if (se.scrollWidth > innerWidth + 1) out.push(`page is ${se.scrollWidth}px wide in a ${innerWidth}px window`);
    for (const e of document.querySelectorAll('main *')) {
      if (!e.getClientRects().length) continue;
      const cs = getComputedStyle(e);
      if (e.scrollWidth > e.clientWidth + 1 && e.clientWidth > 0 && !/(auto|scroll)/.test(cs.overflowX) && !['INPUT', 'TEXTAREA'].includes(e.tagName)) out.push(`${e.tagName}#${e.id} text is clipped (${e.scrollWidth} > ${e.clientWidth})`);
      const b = e.getBoundingClientRect(); if (b.right > innerWidth + 1) out.push(`${e.tagName}#${e.id} ends at ${Math.round(b.right)} in a ${innerWidth}px window`);
    }
    for (const e of document.querySelectorAll('button, input')) {
      if (e.hidden || !e.getClientRects().length) continue;
      e.scrollIntoView({block: 'nearest'});
      const b = e.getBoundingClientRect(), top = document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2);
      if (b.top < -0.5 || b.bottom > innerHeight + 0.5) out.push(`${e.id || e.type} cannot be scrolled into the window`);
      else if (!(top && (top === e || e.contains(top) || top === e.closest('label')))) out.push(`${e.id || e.type} is covered by ${top?.tagName}`);
    }
    return out;
  });
  assert.deepEqual(r, [], `${label}: 200% text`);
}

async function errorContrast(t, sel, label) {
  const c = await t.page.evaluate(contrastOf, [sel, 'text']);
  assert.ok(c.ratio >= 4.5, `${label}: error text ${c.fg} has ${c.ratio.toFixed(2)}:1, below 4.5:1`);
}

const SCHEMES = ['dark', 'light'];
const tests = [];
for (const scheme of SCHEMES) {
  tests.push(
    {name: `4.04 desktop mute form (${scheme}): the search field has a visible label; save errors are readable; every control is keyboard reachable with a visible focus; 200% text hides nothing`, fn: async t => {
      await openForm(t, 'mutes', scheme, {mutes_load: {ok: {projects: PROJECTS, muted: ['p2']}}, mutes_save: {err: LONG}});
      const s = await t.page.evaluate(() => { const e = document.getElementById('search'); const l = e.labels ? [...e.labels] : []; return {count: l.length, text: l.map(x => x.textContent.trim()).join(' '), visible: l.some(x => x.getClientRects().length && getComputedStyle(x).visibility !== 'hidden' && x.getBoundingClientRect().width > 1)}; });
      assert.equal(s.count, 1, 'the search field has no <label>; the placeholder is its only name');
      assert.ok(s.visible, 'the search label is not visible');
      assert.match(s.text, /project/i);
      await t.page.getByLabel(s.text).fill('very long');
      assert.equal(await t.page.locator('#list input[type=checkbox]').count(), 1, 'search does not filter');
      await t.page.getByLabel(s.text).fill('');
      await t.page.locator('#save').click();
      await t.page.locator('#error').filter({hasText: 'connection refused'}).waitFor();
      await errorContrast(t, '#error', 'mute form');
      await t.shot(`desktop-mutes-${scheme}.png`);
      await tabAll(t, 'mute form');
      await assertZoomed(t, 'mute form');
      await t.page.evaluate(() => window.scrollTo(0, 0));
      await t.shot(`desktop-mutes-${scheme}-200.png`);
    }},
    {name: `4.04 desktop setup form (${scheme}): a connect error is readable; Cancel, Use this computer and Connect are keyboard reachable with a visible focus; 200% text hides nothing`, fn: async t => {
      await openForm(t, 'setup', scheme, {setup_state: {ok: true}, setup_connect: {err: LONG}});
      await t.page.locator('#local:not([hidden])').waitFor();
      await t.page.getByLabel('Connect to a controller URL').fill('https://entropy.example');
      await t.page.keyboard.press('Enter');
      await t.page.locator('#error').filter({hasText: 'connection refused'}).waitFor();
      await errorContrast(t, '#error', 'setup form');
      await t.shot(`desktop-setup-${scheme}.png`);
      await tabAll(t, 'setup form');
      await assertZoomed(t, 'setup form');
      await t.page.evaluate(() => window.scrollTo(0, 0));
      await t.shot(`desktop-setup-${scheme}-200.png`);
    }},
    {name: `4.04 desktop startup windows (${scheme}): the failure reason and both actions stay readable and reachable; progress Cancel is reachable; 200% text hides nothing`, fn: async t => {
      await openForm(t, 'startup-error', scheme, {startup_error: {ok: LONG}});
      await t.page.locator('#reason').filter({hasText: 'connection refused'}).waitFor();
      await errorContrast(t, '#reason', 'startup failure');
      await tabAll(t, 'startup failure');
      await assertZoomed(t, 'startup failure');
      await t.page.evaluate(() => window.scrollTo(0, 0));
      await t.shot(`desktop-startup-error-${scheme}-200.png`);
      await openForm(t, 'startup-progress', scheme);
      await tabAll(t, 'startup progress');
      await assertZoomed(t, 'startup progress');
      await t.shot(`desktop-startup-progress-${scheme}-200.png`);
    }}
  );
}

module.exports = suite('desktop-forms', tests);
