// M7.35 theme engine: token coverage, the contrast suite for every built-in theme, validation, import and export, the active theme and
// the first-paint cache that public/theme-init.js reads.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import {TOKENS, TOKEN_GROUPS, TOKEN_HELP, BUILTINS, parseColor, contrast, fit, contrastChecks, failures, validateTheme, importTheme, exportTheme, duplicate,
  findTheme, pairOf, activeTheme, cacheOf, chooseFixed, loadCustom, saveCustom, CUSTOM_KEY, CACHE_KEY, AAA_TEXT, swatches} from '../src/lib/themes.js';

const css = readFileSync(new URL('../src/style.css', import.meta.url), 'utf8');
const block = sel => { const i = css.indexOf(sel); const j = css.indexOf('}', i); return css.slice(i + sel.length, j); };
const declared = body => Object.fromEntries([...body.matchAll(/--([a-z0-9-]+):\s*([^;]+);/g)].map(m => [m[1], m[2].trim()]));

const memory = () => { const m = new Map(); return {getItem: k => (m.has(k) ? m.get(k) : null), setItem: (k, v) => m.set(k, String(v)), map: m}; };

test('the token list covers every colour token style.css declares for the dark and light palettes, and nothing else', () => {
  const dark = declared(block(":root, :root[data-theme='dark'] {")), light = declared(block(":root[data-theme='light'] {"));
  const colourNames = Object.keys(dark).filter(k => parseColor(dark[k]));
  assert.deepEqual([...colourNames].sort(), [...TOKENS].filter(k => !k.startsWith('chart-')).sort(), 'style.css dark block vs TOKENS');
  assert.deepEqual(Object.keys(light).filter(k => parseColor(light[k])).sort(), colourNames.sort(), 'the light block defines the same tokens');
  // The chart tokens are mapped to the palette in style.css and are explicit colours in every theme.
  assert.match(css, /--chart-1: var\(--accent\)/);
  assert.equal(new Set(TOKENS).size, TOKENS.length, 'no duplicate token');
  for (const k of TOKENS) assert.ok(TOKEN_HELP[k], `help text for ${k}`);
  assert.equal(TOKEN_GROUPS.flatMap(g => g.tokens).length, TOKENS.length);
});

test('every token style.css uses as a colour is a theme token (no colour variable outside the theme)', () => {
  const used = new Set([...css.matchAll(/var\(--([a-z0-9-]+)/g)].map(m => m[1]));
  const layout = /^(s-\d|r-|fs-|z-|ctl|gap-|pad-|chip-h|head-h|rail-w|drawer-w|chrome-h|foot-h|row-py|font-|ease|tone|fam|iw|dx|dy|depth|ar|weeks|v|float-clear|chart-|cl-|caption-|edge$|sb-)/;
  const stray = [...used].filter(k => !TOKENS.includes(k) && !layout.test(k));
  assert.deepEqual(stray, [], 'colour variables that no theme defines');
});

test('Entropy Night and Entropy Day are exactly the palette in style.css', () => {
  const night = findTheme('entropy-night'), day = findTheme('entropy-day');
  for (const [theme, sel] of [[night, ":root, :root[data-theme='dark'] {"], [day, ":root[data-theme='light'] {"]]) {
    const d = declared(block(sel));
    for (const [k, v] of Object.entries(d)) if (TOKENS.includes(k)) assert.equal(theme.tokens[k], v, `${theme.id} --${k}`);
  }
  assert.equal(night.mode, 'dark'); assert.equal(day.mode, 'light');
});

test('the built-in set: 25 themes with unique ids, a mode, a cited source and every token a valid colour', () => {
  const want = ['entropy-night', 'entropy-day', 'firehouse-night', 'firehouse-day', 'catppuccin-latte', 'catppuccin-frappe', 'catppuccin-macchiato', 'catppuccin-mocha',
    'solarized-dark', 'solarized-light', 'monokai', 'monokai-pro', 'dracula', 'nord', 'gruvbox-dark', 'gruvbox-light', 'tokyo-night', 'tokyo-night-storm', 'tokyo-night-day',
    'one-dark', 'rose-pine', 'rose-pine-moon', 'rose-pine-dawn', 'high-contrast-dark', 'high-contrast-light'];
  assert.deepEqual(BUILTINS.map(t => t.id), want);
  for (const t of BUILTINS) {
    assert.ok(t.mode === 'dark' || t.mode === 'light', t.id); assert.ok(t.source, `${t.id} source`); assert.ok(t.builtin);
    for (const k of TOKENS) assert.ok(parseColor(t.tokens[k]), `${t.id} --${k} = ${t.tokens[k]}`);
    assert.equal(Object.keys(t.tokens).length, TOKENS.length, `${t.id} has only known tokens`);
    assert.equal(swatches(t).length, 7);
  }
  assert.ok(BUILTINS.filter(t => t.contrast === 'aaa').map(t => t.id).every(id => id.startsWith('high-contrast')));
});

test('contrast maths: WCAG reference values and translucent backgrounds', () => {
  assert.equal(contrast('#000000', '#ffffff').toFixed(2), '21.00');
  assert.equal(contrast('#777777', '#ffffff').toFixed(2), '4.48');
  // A 50% black tint over white is mid grey.
  assert.ok(Math.abs(contrast('#000000', 'rgba(0, 0, 0, 0.5)', '#ffffff') - contrast('#000000', '#808080')) < 0.05);
  assert.ok(contrast(fit('#ffff00', '#ffffff', 4.5), '#ffffff') >= 4.5);
  assert.ok(contrast(fit('#202020', '#000000', 7), '#000000') >= 7);
});

// The contrast suite: one test per built-in theme. It fails when any pair misses its bar, and names every pair that does.
for (const t of BUILTINS) {
  test(`contrast: ${t.name} meets its bar on every pair (text ${t.contrast === 'aaa' ? '7' : '4.5'}:1, UI 3:1)`, () => {
    const checks = contrastChecks(t);
    assert.ok(checks.length >= 40, 'all pairs are checked');
    const ids = checks.map(c => c.id);
    for (const need of ['text/bg', 'muted/bg', 'text/surface', 'text/surface-2', 'ok/ok-bg', 'warn/warn-bg', 'bad/crit-bg', 'info/info-bg', 'review/review-bg', 'focus/bg',
      'chart-1/bg', 'chart-6/bg', 'accent-text/accent', 'on-bad/bad']) assert.ok(ids.includes(need), need);
    const bad = failures(t).map(c => `${c.fg} on ${c.bg}: ${c.ratio.toFixed(2)} < ${c.min}`);
    assert.deepEqual(bad, [], `${t.name} pairs below the bar`);
    if (t.contrast === 'aaa') for (const c of checks.filter(c => c.kind === 'text')) assert.ok(c.min === AAA_TEXT, `${c.id} uses the AAA bar`);
  });
}

test('the contrast check catches a weak theme (so the suite can fail)', () => {
  const weak = {...findTheme('entropy-night'), tokens: {...findTheme('entropy-night').tokens, muted: '#3a3446', 'chart-3': '#1a1a22'}};
  const ids = failures(weak).map(c => c.id);
  assert.ok(ids.includes('muted/bg')); assert.ok(ids.includes('chart-3/bg'));
  // The same theme marked high contrast has more failures: text needs 7:1.
  assert.ok(failures({...findTheme('entropy-night'), contrast: 'aaa'}).length > 0);
});

test('import: clear errors for bad input; missing tokens fall back to the base theme of the same mode with a warning', () => {
  assert.match(importTheme('{nope').errors[0], /not valid JSON/);
  assert.match(importTheme('[1]').errors[0], /expected a JSON object/);
  const r = importTheme(JSON.stringify({name: '', mode: 'dim', tokens: {bg: 'url(x)', text: 'red'}}));
  assert.equal(r.theme, null);
  assert.ok(r.errors.some(e => /"name" is missing/.test(e)));
  assert.ok(r.errors.some(e => /"mode" must be/.test(e)));
  assert.ok(r.errors.some(e => /Token "bg"/.test(e)));
  assert.ok(r.errors.some(e => /Token "text"/.test(e)), 'named colours are refused: only hex, rgb() and transparent');
  const ok = importTheme(JSON.stringify({name: 'Mine', mode: 'light', tokens: {'--bg': '#fafafa', accent: '#123456', glow: '#fff'}}));
  assert.deepEqual(ok.errors, []);
  assert.equal(ok.theme.tokens.bg, '#fafafa'); assert.equal(ok.theme.tokens.accent, '#123456');
  assert.equal(ok.theme.tokens.text, findTheme('entropy-day').tokens.text, 'missing token from Entropy Day');
  assert.ok(ok.warnings.some(w => /Unknown token "glow"/.test(w)));
  assert.ok(ok.warnings.some(w => /missing tokens take the value from Entropy Day/.test(w)));
  assert.match(ok.theme.id, /^custom-mine-/);
  assert.equal(importTheme(JSON.stringify({format: 'other', name: 'x', mode: 'dark', tokens: {}})).theme, null);
});

test('export and import round trip keeps every token, the name, the mode and the contrast level', () => {
  for (const t of [findTheme('dracula'), findTheme('high-contrast-light')]) {
    const json = exportTheme(t), back = importTheme(json);
    assert.deepEqual(back.errors, []); assert.deepEqual(back.warnings, []);
    assert.equal(back.theme.name, t.name); assert.equal(back.theme.mode, t.mode); assert.equal(back.theme.contrast, t.contrast);
    assert.deepEqual(back.theme.tokens, t.tokens);
    assert.equal(JSON.parse(json).format, 'entropy-theme');
  }
});

test('duplicate makes an independent custom copy', () => {
  const src = findTheme('nord'), d = duplicate(src);
  assert.notEqual(d.id, src.id); assert.match(d.id, /^custom-/); assert.equal(d.builtin, false); assert.equal(d.name, 'Nord copy');
  d.tokens.bg = '#000000'; assert.notEqual(src.tokens.bg, '#000000');
});

test('custom storage: save and load, invalid entries dropped', () => {
  const s = memory(), d = duplicate(findTheme('gruvbox-light'));
  saveCustom(s, [d]);
  assert.deepEqual(loadCustom(s).map(t => t.id), [d.id]);
  s.setItem(CUSTOM_KEY, JSON.stringify([{id: 'x', name: 'n', mode: 'dark', tokens: {}}, {id: 'custom-a', name: 'A', mode: 'dark', tokens: {bg: 'javascript:1'}}, d, d]));
  assert.deepEqual(loadCustom(s).map(t => t.id), [d.id], 'no non-custom id, no invalid colour, no duplicate');
  s.setItem(CUSTOM_KEY, '{broken'); assert.deepEqual(loadCustom(s), []);
});

test('active theme: fixed mode, follow system, unknown or wrong-mode ids fall back to Entropy', () => {
  const p = {theme: 'dark', themeFollow: false, themeDark: 'dracula', themeLight: 'solarized-light'};
  assert.equal(activeTheme(p, [], false).id, 'dracula');
  assert.equal(activeTheme({...p, theme: 'light'}, [], true).id, 'solarized-light');
  assert.equal(activeTheme({...p, themeFollow: true}, [], false).id, 'solarized-light');
  assert.equal(activeTheme({...p, themeFollow: true}, [], true).id, 'dracula');
  assert.deepEqual(Object.values(pairOf({themeDark: 'solarized-light', themeLight: 'gone'})).map(t => t.id), ['entropy-night', 'entropy-day']);
  const mine = {...duplicate(findTheme('nord')), name: 'Mine'};
  assert.equal(activeTheme({...p, themeDark: mine.id}, [mine], true).id, mine.id);
  assert.deepEqual(chooseFixed(p, findTheme('catppuccin-latte')), {themeFollow: false, theme: 'light', themeLight: 'catppuccin-latte'});
});

// public/theme-init.js runs before the app; run it in a VM with a fake document, storage and matchMedia.
function runInit({cache, legacy, sysDark = true}) {
  const s = memory();
  if (cache) s.setItem(CACHE_KEY, JSON.stringify(cache));
  if (legacy) s.setItem('entropy.operator.v2', JSON.stringify(legacy));
  const props = {}, root = {dataset: {}, style: {setProperty: (k, v) => { props[k] = v; }, colorScheme: ''}};
  const ctx = {document: {documentElement: root}, localStorage: s, window: {matchMedia: q => ({matches: /dark/.test(q) ? sysDark : !sysDark})}};
  vm.runInNewContext(readFileSync(new URL('../public/theme-init.js', import.meta.url), 'utf8'), ctx);
  return {root, props};
}

test('first paint: theme-init.js applies the cached theme (fixed or following the system) before the app loads', () => {
  const prefs = {theme: 'dark', themeFollow: false, themeDark: 'tokyo-night', themeLight: 'rose-pine-dawn'};
  let r = runInit({cache: cacheOf(prefs, [])});
  assert.equal(r.root.dataset.theme, 'dark'); assert.equal(r.root.dataset.themeId, 'tokyo-night');
  assert.equal(r.props['--bg'], findTheme('tokyo-night').tokens.bg); assert.equal(Object.keys(r.props).length, TOKENS.length);
  r = runInit({cache: cacheOf({...prefs, themeFollow: true}, []), sysDark: false});
  assert.equal(r.root.dataset.theme, 'light'); assert.equal(r.root.dataset.themeId, 'rose-pine-dawn'); assert.equal(r.root.style.colorScheme, 'light');
  // No cache yet: the older field decides the mode and style.css paints it.
  r = runInit({legacy: {theme: 'light'}});
  assert.equal(r.root.dataset.theme, 'light'); assert.deepEqual(r.props, {});
  // A tampered cache cannot inject CSS.
  r = runInit({cache: {v: 1, follow: false, mode: 'dark', dark: {id: 'x', tokens: {bg: 'red;}body{display:none', 'a b': '#fff', text: '#ffffff'}}, light: {id: 'y', tokens: {}}}});
  assert.deepEqual(r.props, {'--text': '#ffffff'});
});
