// Theme engine (M7.35). A theme is a full set of the semantic colour tokens that style.css uses. The store applies the active theme as
// CSS custom properties on :root, and public/theme-init.js applies the cached tokens before the first paint, so a reload never flashes.
// Pure module: no DOM, no storage globals (storage is passed in), so node tests cover it.

// ---------- tokens ----------
/** Every semantic colour token, grouped for the editor. A theme defines every one of them. */
export const TOKEN_GROUPS = [
  {id: 'surfaces', label: 'Surfaces', tokens: ['bg', 'surface', 'surface-2', 'header-bg', 'scrim']},
  {id: 'lines', label: 'Lines', tokens: ['line', 'line-soft', 'line-strong']},
  {id: 'text', label: 'Text', tokens: ['text', 'text-2', 'muted']},
  {id: 'accent', label: 'Accent, focus and selection', tokens: ['accent', 'accent-text', 'accent-soft', 'focus', 'selection']},
  {id: 'status', label: 'Status tones', tokens: ['ok', 'ok-bg', 'ok-line', 'warn', 'warn-bg', 'warn-line', 'bad', 'crit-bg', 'crit-line', 'on-bad', 'info', 'info-bg', 'info-line', 'review', 'review-bg']},
  {id: 'charts', label: 'Charts and tool families', tokens: ['chart-1', 'chart-2', 'chart-3', 'chart-4', 'chart-5', 'chart-6']},
  {id: 'code', label: 'Code, diff and scrollbars', tokens: ['code-bg', 'code-text', 'mark-bg', 'diff-add-bg', 'diff-del-bg', 'scrollbar-thumb', 'scrollbar-track']}
];
export const TOKENS = TOKEN_GROUPS.flatMap(g => g.tokens);

/** What each token paints, for the editor. */
export const TOKEN_HELP = {
  bg: 'Page background', surface: 'Panels and cards', 'surface-2': 'Toolbars, notes and code', 'header-bg': 'Header and footer (may be translucent)', scrim: 'Behind dialogs and the rail sheet',
  line: 'Borders', 'line-soft': 'Quiet dividers', 'line-strong': 'Field and button borders',
  text: 'Body text', 'text-2': 'Secondary text', muted: 'Faint labels',
  accent: 'Links, primary buttons, current item', 'accent-text': 'Text on the accent', 'accent-soft': 'Accent tint', focus: 'Focus ring', selection: 'Selected text',
  ok: 'Success', 'ok-bg': 'Success tint', 'ok-line': 'Success border', warn: 'Warning', 'warn-bg': 'Warning tint', 'warn-line': 'Warning border',
  bad: 'Error', 'crit-bg': 'Error tint', 'crit-line': 'Error border', 'on-bad': 'Text on the error colour', info: 'Information', 'info-bg': 'Information tint', 'info-line': 'Information border',
  review: 'Review state', 'review-bg': 'Review tint',
  'chart-1': 'Series 1; Web and Browser tools', 'chart-2': 'Series 2; Files and Board tools', 'chart-3': 'Series 3; Changes and Images tools',
  'chart-4': 'Series 4; Execution and Interaction tools', 'chart-5': 'Series 5; Git and Knowledge tools', 'chart-6': 'Series 6; MCP tools',
  'code-bg': 'Inline code', 'code-text': 'Inline code text', 'mark-bg': 'Search hit highlight', 'diff-add-bg': 'Added diff line', 'diff-del-bg': 'Removed diff line',
  'scrollbar-thumb': 'Scrollbar thumb', 'scrollbar-track': 'Scrollbar track'
};

// ---------- colour maths ----------
const HEX = /^#([0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const RGB = /^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*(?:,\s*(0|1|0?\.\d+|1\.0+)\s*)?\)$/i;

/** Parse a token value: #rgb, #rrggbb, #rrggbbaa, rgb(), rgba() or transparent. Anything else is null, so a value can never carry CSS. */
export function parseColor(s) {
  if (typeof s !== 'string') return null;
  const v = s.trim();
  if (v.toLowerCase() === 'transparent') return {r: 0, g: 0, b: 0, a: 0};
  let m = HEX.exec(v);
  if (m) {
    let h = m[1];
    if (h.length === 3) h = h.split('').map(c => c + c).join('');
    return {r: parseInt(h.slice(0, 2), 16), g: parseInt(h.slice(2, 4), 16), b: parseInt(h.slice(4, 6), 16), a: h.length === 8 ? Math.round(parseInt(h.slice(6, 8), 16) / 2.55) / 100 : 1};
  }
  m = RGB.exec(v);
  if (m) {
    const [r, g, b] = [m[1], m[2], m[3]].map(Number);
    if (r > 255 || g > 255 || b > 255) return null;
    return {r, g, b, a: m[4] === undefined ? 1 : Number(m[4])};
  }
  return null;
}
export const isColor = s => parseColor(s) !== null;
const h2 = n => Math.round(Math.max(0, Math.min(255, n))).toString(16).padStart(2, '0');
export const toHex = c => `#${h2(c.r)}${h2(c.g)}${h2(c.b)}`;
/** The colour as rgba() with alpha a. */
export function rgba(hex, a) { const c = parseColor(hex); return `rgba(${c.r}, ${c.g}, ${c.b}, ${a})`; }
/** Mix two opaque colours: t = 0 gives a, 1 gives b. */
export function mix(a, b, t) {
  const x = parseColor(a), y = parseColor(b);
  return toHex({r: x.r + (y.r - x.r) * t, g: x.g + (y.g - x.g) * t, b: x.b + (y.b - x.b) * t});
}
/** A translucent colour painted over an opaque one. */
export function over(top, under) {
  const t = typeof top === 'string' ? parseColor(top) : top, u = typeof under === 'string' ? parseColor(under) : under;
  return {r: t.r * t.a + u.r * (1 - t.a), g: t.g * t.a + u.g * (1 - t.a), b: t.b * t.a + u.b * (1 - t.a), a: 1};
}
const lin = c => { c /= 255; return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; };
export const luminance = c => 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
/**
 * WCAG contrast ratio of fg on bg. A translucent bg is first painted over `under` (opaque), and a translucent fg over the result, which is
 * what the page shows.
 */
export function contrast(fg, bg, under = '#000000') {
  const B = over(parseColor(bg), parseColor(under)), F = over(parseColor(fg), B);
  const x = luminance(F), y = luminance(B);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}
/**
 * The colour moved toward white (on a dark background) or black (on a light one) in 1% steps until it reaches `min` against bg. Used in the
 * built-in palettes where an official colour is too faint for text; each use is written out in the palette, so the change is visible.
 */
export function fit(color, bg, min) {
  const target = luminance(parseColor(bg)) < 0.18 ? '#ffffff' : '#000000';
  for (let i = 0; i <= 100; i++) {
    const c = i ? mix(color, target, i / 100) : toHex(parseColor(color));
    if (contrast(c, bg) >= min) return c;
  }
  return target;
}

// ---------- building a theme ----------
/**
 * Fill the derived tokens of a palette: tints, header, scrim, selection, charts, code and scrollbars. `p` holds the core colours; any token it
 * names explicitly wins over the derived value.
 */
export function derive(p, mode) {
  const dark = mode === 'dark';
  const soft = dark ? 0.12 : 0.08, edge = dark ? 0.5 : 0.45;
  const t = {
    bg: p.bg, surface: p.surface, 'surface-2': p['surface-2'], 'header-bg': rgba(p.bg, dark ? 0.88 : 0.9), scrim: dark ? 'rgba(0, 0, 0, 0.6)' : rgba(p.text, 0.45),
    line: p.line, 'line-soft': p['line-soft'], 'line-strong': p['line-strong'],
    text: p.text, 'text-2': p['text-2'], muted: p.muted,
    accent: p.accent, 'accent-text': p['accent-text'], 'accent-soft': rgba(p.accent, dark ? 0.14 : 0.09), focus: p.focus, selection: rgba(p.accent, dark ? 0.32 : 0.22),
    ok: p.ok, 'ok-bg': rgba(p.ok, soft), 'ok-line': rgba(p.ok, edge),
    warn: p.warn, 'warn-bg': rgba(p.warn, soft), 'warn-line': rgba(p.warn, edge + 0.05),
    bad: p.bad, 'crit-bg': rgba(p.bad, soft), 'crit-line': rgba(p.bad, edge + 0.05),
    'on-bad': contrast(p.bg, p.bad) >= contrast(p.text, p.bad) ? p.bg : p.text,
    info: p.info, 'info-bg': rgba(p.info, soft), 'info-line': rgba(p.info, edge),
    review: p.review, 'review-bg': rgba(p.review, soft),
    'code-bg': p['surface-2'], 'code-text': p.text, 'mark-bg': rgba(p.warn, dark ? 0.22 : 0.3),
    'scrollbar-thumb': p['line-strong'], 'scrollbar-track': 'transparent'
  };
  const charts = p.charts ?? [p.accent, p.info, p.ok, p.warn, p.review, p.bad];
  charts.forEach((c, i) => { t[`chart-${i + 1}`] = c; });
  for (const k of TOKENS) if (p[k] !== undefined) t[k] = p[k];
  t['diff-add-bg'] = p['diff-add-bg'] ?? t['ok-bg']; t['diff-del-bg'] = p['diff-del-bg'] ?? t['crit-bg'];
  if (p['code-bg'] === undefined) t['code-bg'] = t['surface-2'];
  return t;
}
const builtin = (id, name, mode, source, palette, extra = {}) => ({id, name, mode, source, builtin: true, contrast: extra.contrast ?? 'aa', family: extra.family ?? '', tokens: derive(palette, mode)});

// ---------- built-in themes ----------
// Entropy Night and Day are exactly the palette in style.css (the values before M7.35), so the first paint and the theme agree.
const ENTROPY_NIGHT = {
  bg: '#0d0a14', surface: '#15111f', 'surface-2': '#1e182b', line: '#2e2643', 'line-soft': '#231c33', 'line-strong': '#706390',
  text: '#ece8f5', 'text-2': '#a79dbd', muted: '#8b81a2', accent: '#b69cff', 'accent-text': '#160d2c', 'accent-soft': 'rgba(182, 156, 255, 0.14)', focus: '#d4c4ff',
  ok: '#3ddc97', warn: '#f5b544', bad: '#ff6b7a', info: '#6cb8f5', review: '#e8a6f2',
  'ok-bg': 'rgba(61, 220, 151, 0.09)', 'ok-line': 'rgba(61, 220, 151, 0.45)', 'warn-bg': 'rgba(245, 181, 68, 0.1)', 'warn-line': 'rgba(245, 181, 68, 0.55)',
  'crit-bg': 'rgba(255, 107, 122, 0.12)', 'crit-line': 'rgba(255, 107, 122, 0.6)', 'info-bg': 'rgba(108, 184, 245, 0.08)', 'info-line': 'rgba(108, 184, 245, 0.45)',
  'review-bg': 'rgba(232, 166, 242, 0.1)', 'header-bg': 'rgba(13, 10, 20, 0.88)', scrim: 'rgba(8, 5, 14, 0.6)', 'on-bad': '#1a0509',
  selection: 'rgba(182, 156, 255, 0.32)', 'mark-bg': 'rgba(245, 181, 68, 0.3)'
};
const ENTROPY_DAY = {
  bg: '#f6f4fb', surface: '#ffffff', 'surface-2': '#f0ecf8', line: '#ddd5ec', 'line-soft': '#ebe6f4', 'line-strong': '#8e83a7',
  text: '#1b1430', 'text-2': '#5b5070', muted: '#6c6283', accent: '#5b2bb5', 'accent-text': '#ffffff', 'accent-soft': 'rgba(91, 43, 181, 0.09)', focus: '#5b2bb5',
  ok: '#0f7a4f', warn: '#a35f00', bad: '#c2283b', info: '#1f74bd', review: '#8a2f9a',
  'ok-bg': 'rgba(15, 122, 79, 0.07)', 'ok-line': 'rgba(15, 122, 79, 0.45)', 'warn-bg': 'rgba(181, 115, 10, 0.08)', 'warn-line': 'rgba(163, 95, 0, 0.55)',
  'crit-bg': 'rgba(194, 40, 59, 0.07)', 'crit-line': 'rgba(194, 40, 59, 0.55)', 'info-bg': 'rgba(31, 116, 189, 0.06)', 'info-line': 'rgba(31, 116, 189, 0.4)',
  'review-bg': 'rgba(138, 47, 154, 0.07)', 'header-bg': 'rgba(246, 244, 251, 0.9)', scrim: 'rgba(8, 5, 14, 0.6)',
  // The armed button used #1a0509 on --bad in both modes (3.3:1 here); white reaches 5.7:1.
  'on-bad': '#ffffff', selection: 'rgba(91, 43, 181, 0.2)', 'mark-bg': 'rgba(163, 95, 0, 0.3)'
};

// Firehouse: an original palette for Entropy. Fire-engine red, brass, chrome, the charcoal station floor, hose yellow, siren blue and the
// lime-yellow of reflective safety tape (used for the focus ring, where it must be seen).
const FIRE_NIGHT = {
  bg: '#141416', surface: '#1c1c1f', 'surface-2': '#26262a', line: '#3a3a40', 'line-soft': '#2b2b30', 'line-strong': '#7a7a84',
  text: '#f0f0f2', 'text-2': '#bfc1c7', muted: '#9a9ca4', accent: '#ff5a47', 'accent-text': '#1a0604', focus: '#d4ff3a',
  ok: '#52d58c', warn: '#ffcf33', bad: '#ff7aa2', info: '#5eaaff', review: '#e2b45c',
  charts: ['#ff5a47', '#5eaaff', '#52d58c', '#ffcf33', '#e2b45c', '#c9f23a']
};
const FIRE_DAY = {
  bg: '#f3f1ee', surface: '#ffffff', 'surface-2': '#ebe7e2', line: '#d5d0c9', 'line-soft': '#e4e0da', 'line-strong': '#86817a',
  text: '#1c1b1d', 'text-2': '#48464b', muted: '#5f5c62', accent: '#c4122c', 'accent-text': '#ffffff', focus: '#0b4fc4',
  ok: '#17703a', warn: '#855400', bad: '#a8124f', info: '#0b55c8', review: '#785512',
  charts: ['#c4122c', '#0b55c8', '#17703a', '#9a6a00', '#785512', '#5f7d00']
};

// Catppuccin, https://catppuccin.com/palette (github.com/catppuccin/palette, palette.json v1).
const CTP = {
  latte: {rosewater: '#dc8a78', flamingo: '#dd7878', pink: '#ea76cb', mauve: '#8839ef', red: '#d20f39', maroon: '#e64553', peach: '#fe640b', yellow: '#df8e1d', green: '#40a02b', teal: '#179299', sky: '#04a5e5', sapphire: '#209fb5', blue: '#1e66f5', lavender: '#7287fd', text: '#4c4f69', subtext1: '#5c5f77', subtext0: '#6c6f85', overlay2: '#7c7f93', overlay1: '#8c8fa1', overlay0: '#9ca0b0', surface2: '#acb0be', surface1: '#bcc0cc', surface0: '#ccd0da', base: '#eff1f5', mantle: '#e6e9ef', crust: '#dce0e8'},
  frappe: {rosewater: '#f2d5cf', flamingo: '#eebebe', pink: '#f4b8e4', mauve: '#ca9ee6', red: '#e78284', maroon: '#ea999c', peach: '#ef9f76', yellow: '#e5c890', green: '#a6d189', teal: '#81c8be', sky: '#99d1db', sapphire: '#85c1dc', blue: '#8caaee', lavender: '#babbf1', text: '#c6d0f5', subtext1: '#b5bfe2', subtext0: '#a5adce', overlay2: '#949cbb', overlay1: '#838ba7', overlay0: '#737994', surface2: '#626880', surface1: '#51576d', surface0: '#414559', base: '#303446', mantle: '#292c3c', crust: '#232634'},
  macchiato: {rosewater: '#f4dbd6', flamingo: '#f0c6c6', pink: '#f5bde6', mauve: '#c6a0f6', red: '#ed8796', maroon: '#ee99a0', peach: '#f5a97f', yellow: '#eed49f', green: '#a6da95', teal: '#8bd5ca', sky: '#91d7e3', sapphire: '#7dc4e4', blue: '#8aadf4', lavender: '#b7bdf8', text: '#cad3f5', subtext1: '#b8c0e0', subtext0: '#a5adcb', overlay2: '#939ab7', overlay1: '#8087a2', overlay0: '#6e738d', surface2: '#5b6078', surface1: '#494d64', surface0: '#363a4f', base: '#24273a', mantle: '#1e2030', crust: '#181926'},
  mocha: {rosewater: '#f5e0dc', flamingo: '#f2cdcd', pink: '#f5c2e7', mauve: '#cba6f7', red: '#f38ba8', maroon: '#eba0ac', peach: '#fab387', yellow: '#f9e2af', green: '#a6e3a1', teal: '#94e2d5', sky: '#89dceb', sapphire: '#74c7ec', blue: '#89b4fa', lavender: '#b4befe', text: '#cdd6f4', subtext1: '#bac2de', subtext0: '#a6adc8', overlay2: '#9399b2', overlay1: '#7f849c', overlay0: '#6c7086', surface2: '#585b70', surface1: '#45475a', surface0: '#313244', base: '#1e1e2e', mantle: '#181825', crust: '#11111b'}
};
function catppuccinDark(c) {
  return {bg: c.mantle, surface: c.base, 'surface-2': c.surface0, line: c.surface1, 'line-soft': c.surface0, 'line-strong': fit(c.overlay0, c.mantle, 3.1),
    text: c.text, 'text-2': c.subtext1, muted: fit(c.overlay2, c.surface0, 4.6), accent: c.mauve, 'accent-text': c.crust, focus: c.lavender,
    ok: fit(c.green, c.surface0, 5), warn: fit(c.yellow, c.surface0, 5), bad: fit(c.red, c.surface0, 5), info: fit(c.sapphire, c.surface0, 5), review: fit(c.pink, c.surface0, 5),
    charts: [c.mauve, c.sapphire, c.green, c.peach, c.pink, c.red]};
}
function catppuccinLatte(c) {
  // Latte's green, yellow, peach, teal and sapphire are below 4.5:1 on its base; they are darkened only as far as text needs.
  return {bg: c.mantle, surface: c.base, 'surface-2': c.crust, line: c.surface0, 'line-soft': c.crust, 'line-strong': fit(c.overlay1, c.mantle, 3.1),
    text: c.text, 'text-2': c.subtext1, muted: fit(c.subtext0, c.crust, 4.6), accent: fit(c.mauve, c.mantle, 4.7), 'accent-text': c.base, focus: c.blue,
    ok: fit(c.green, c.base, 5.1), warn: fit(c.yellow, c.base, 5.1), bad: fit(c.red, c.base, 5.3), info: fit(c.sapphire, c.base, 5.1), review: fit(c.pink, c.base, 5.1),
    charts: [c.mauve, fit(c.blue, c.crust, 3.1), fit(c.green, c.crust, 3.1), fit(c.peach, c.crust, 3.1), fit(c.pink, c.crust, 3.1), c.red]};
}

// Solarized, https://ethanschoonover.com/solarized/ (Ethan Schoonover).
const SOL = {base03: '#002b36', base02: '#073642', base01: '#586e75', base00: '#657b83', base0: '#839496', base1: '#93a1a1', base2: '#eee8d5', base3: '#fdf6e3',
  yellow: '#b58900', orange: '#cb4b16', red: '#dc322f', magenta: '#d33682', violet: '#6c71c4', blue: '#268bd2', cyan: '#2aa198', green: '#859900'};
const SOL_DARK = {bg: SOL.base03, surface: mix(SOL.base03, SOL.base02, 0.6), 'surface-2': SOL.base02, line: mix(SOL.base02, SOL.base01, 0.4), 'line-soft': SOL.base02, 'line-strong': fit(SOL.base01, SOL.base03, 3.1),
  text: fit(SOL.base1, SOL.base02, 6.2), 'text-2': fit(SOL.base0, SOL.base02, 4.6), muted: fit(SOL.base01, SOL.base02, 4.6), accent: fit(SOL.blue, SOL.base02, 4.6), 'accent-text': SOL.base03, focus: SOL.cyan,
  ok: fit(SOL.green, SOL.base02, 5.3), warn: fit(SOL.yellow, SOL.base02, 5.1), bad: fit(SOL.red, SOL.base02, 5.1), info: fit(SOL.cyan, SOL.base02, 5.3), review: fit(SOL.magenta, SOL.base02, 5.1),
  charts: [fit(SOL.blue, SOL.base02, 3.1), SOL.cyan, SOL.green, SOL.yellow, fit(SOL.magenta, SOL.base02, 3.1), fit(SOL.orange, SOL.base02, 3.2)]};
// Light: body text is base01 and emphasis base02, one step darker than the official base00/base01, which are below 4.5:1 on base2.
const SOL_LIGHT = {bg: SOL.base2, surface: SOL.base3, 'surface-2': mix(SOL.base2, SOL.base1, 0.12), line: mix(SOL.base2, SOL.base1, 0.35), 'line-soft': mix(SOL.base2, SOL.base1, 0.18), 'line-strong': fit(SOL.base1, SOL.base2, 3.1),
  text: SOL.base02, 'text-2': fit(SOL.base01, mix(SOL.base2, SOL.base1, 0.12), 4.6), muted: fit(SOL.base00, SOL.base2, 4.6), accent: fit(SOL.blue, SOL.base2, 4.6), 'accent-text': SOL.base3, focus: fit(SOL.blue, SOL.base2, 3.1),
  ok: fit(SOL.green, SOL.base3, 5.1), warn: fit(SOL.yellow, SOL.base3, 5.1), bad: fit(SOL.red, SOL.base3, 5.4), info: fit(SOL.cyan, SOL.base3, 5.1), review: fit(SOL.magenta, SOL.base3, 5.1),
  charts: [fit(SOL.blue, SOL.base2, 3.1), fit(SOL.cyan, SOL.base2, 3.1), fit(SOL.green, SOL.base2, 3.1), fit(SOL.yellow, SOL.base2, 3.1), fit(SOL.magenta, SOL.base2, 3.1), fit(SOL.orange, SOL.base2, 3.1)]};

// Monokai (classic), Wimer Hazenberg, as published in Sublime Text's Monokai.sublime-color-scheme:
// https://github.com/sublimehq/Packages/blob/master/Color%20Scheme%20-%20Legacy/Monokai.tmTheme
const MK = {bg: '#272822', fg: '#f8f8f2', comment: '#75715e', line: '#3e3d32', selection: '#49483e', pink: '#f92672', orange: '#fd971f', yellow: '#e6db74', green: '#a6e22e', blue: '#66d9ef', purple: '#ae81ff'};
const MONOKAI = {bg: mix(MK.bg, '#000000', 0.25), surface: MK.bg, 'surface-2': MK.line, line: MK.selection, 'line-soft': MK.line, 'line-strong': fit(MK.comment, MK.bg, 3.1),
  text: MK.fg, 'text-2': mix(MK.fg, MK.comment, 0.35), muted: fit(MK.comment, MK.line, 4.6), accent: MK.yellow, 'accent-text': MK.bg, focus: MK.blue,
  ok: MK.green, warn: MK.orange, bad: fit(MK.pink, MK.line, 4.7), info: MK.blue, review: fit(MK.purple, MK.line, 4.9), charts: [MK.yellow, MK.blue, MK.green, MK.orange, MK.purple, MK.pink]};
// Monokai Pro (the default "Pro" filter), palette as published at https://monokai.pro and in its documented colour list; only these public
// hex values are used, no filter files.
const MP = {dark2: '#19181a', dark1: '#221f22', bg: '#2d2a2e', text: '#fcfcfa', dim1: '#c1c0c0', dim2: '#939293', dim3: '#727072', dim4: '#5b595c', dim5: '#403e41',
  red: '#ff6188', orange: '#fc9867', yellow: '#ffd866', green: '#a9dc76', blue: '#78dce8', purple: '#ab9df2'};
const MONOKAI_PRO = {bg: MP.dark1, surface: MP.bg, 'surface-2': mix(MP.bg, MP.dim5, 0.6), line: MP.dim5, 'line-soft': mix(MP.bg, MP.dim5, 0.5), 'line-strong': fit(MP.dim3, MP.dark1, 3.1),
  text: MP.text, 'text-2': MP.dim1, muted: fit(MP.dim2, MP.dim5, 4.6), accent: MP.yellow, 'accent-text': MP.dark2, focus: MP.blue,
  ok: MP.green, warn: MP.orange, bad: fit(MP.red, MP.dim5, 5), info: MP.blue, review: MP.purple, charts: [MP.yellow, MP.blue, MP.green, MP.orange, MP.purple, MP.red]};

// Dracula, https://draculatheme.com/contribute (the colour specification). #21222c is the darker background of the official editor ports.
const DR = {darker: '#21222c', bg: '#282a36', line: '#44475a', fg: '#f8f8f2', comment: '#6272a4', cyan: '#8be9fd', green: '#50fa7b', orange: '#ffb86c', pink: '#ff79c6', purple: '#bd93f9', red: '#ff5555', yellow: '#f1fa8c'};
const DRACULA = {bg: DR.darker, surface: DR.bg, 'surface-2': mix(DR.bg, DR.line, 0.5), line: DR.line, 'line-soft': mix(DR.bg, DR.line, 0.5), 'line-strong': fit(DR.comment, DR.darker, 3.1),
  text: DR.fg, 'text-2': mix(DR.fg, DR.comment, 0.3), muted: fit(DR.comment, mix(DR.bg, DR.line, 0.5), 4.6), accent: DR.purple, 'accent-text': DR.darker, focus: DR.pink,
  ok: DR.green, warn: DR.orange, bad: fit(DR.red, DR.line, 5), info: DR.cyan, review: DR.pink, charts: [DR.purple, DR.cyan, DR.green, DR.orange, DR.pink, DR.yellow]};

// Nord, https://www.nordtheme.com/docs/colors-and-palettes (Arctic Ice Studio).
const NORD = ['#2e3440', '#3b4252', '#434c5e', '#4c566a', '#d8dee9', '#e5e9f0', '#eceff4', '#8fbcbb', '#88c0d0', '#81a1c1', '#5e81ac', '#bf616a', '#d08770', '#ebcb8b', '#a3be8c', '#b48ead'];
const NORD_DARK = {bg: NORD[0], surface: NORD[1], 'surface-2': NORD[2], line: NORD[3], 'line-soft': NORD[2], 'line-strong': fit(NORD[3], NORD[0], 3.1),
  text: NORD[6], 'text-2': NORD[4], muted: fit(mix(NORD[4], NORD[3], 0.45), NORD[2], 4.6), accent: NORD[8], 'accent-text': NORD[0], focus: NORD[7],
  ok: fit(NORD[14], NORD[2], 5), warn: NORD[13], bad: fit(NORD[11], NORD[2], 5), info: fit(NORD[9], NORD[2], 5), review: fit(NORD[15], NORD[2], 5),
  charts: [NORD[8], NORD[9], NORD[14], NORD[13], NORD[15], fit(NORD[12], NORD[1], 3.1)]};

// Gruvbox, https://github.com/morhetz/gruvbox (Pavel Pertsev), dark and light palettes from its README.
const GB = {bg0h: '#1d2021', bg0: '#282828', bg1: '#3c3836', bg2: '#504945', bg3: '#665c54', bg4: '#7c6f64', fg: '#ebdbb2', fg2: '#d5c4a1', fg3: '#bdae93', fg4: '#a89984', gray: '#928374',
  red: '#fb4934', green: '#b8bb26', yellow: '#fabd2f', blue: '#83a598', purple: '#d3869b', aqua: '#8ec07c', orange: '#fe8019',
  lbg0h: '#f9f5d7', lbg0s: '#f2e5bc', lbg0: '#fbf1c7', lbg1: '#ebdbb2', lbg2: '#d5c4a1', lbg3: '#bdae93', lfg: '#3c3836', lfg2: '#504945', lfg3: '#665c54', lfg4: '#7c6f64',
  lred: '#9d0006', lgreen: '#79740e', lyellow: '#b57614', lblue: '#076678', lpurple: '#8f3f71', laqua: '#427b58', lorange: '#af3a03'};
const GRUV_DARK = {bg: GB.bg0h, surface: GB.bg0, 'surface-2': GB.bg1, line: GB.bg2, 'line-soft': GB.bg1, 'line-strong': fit(GB.bg4, GB.bg0h, 3.1),
  text: GB.fg, 'text-2': GB.fg3, muted: fit(GB.fg4, GB.bg1, 4.6), accent: GB.orange, 'accent-text': GB.bg0h, focus: GB.yellow,
  ok: GB.green, warn: GB.yellow, bad: fit(GB.red, GB.bg1, 5), info: fit(GB.blue, GB.bg1, 5), review: fit(GB.purple, GB.bg1, 5), charts: [GB.orange, GB.blue, GB.green, GB.yellow, GB.purple, GB.aqua]};
const GRUV_LIGHT = {bg: GB.lbg0s, surface: GB.lbg0, 'surface-2': GB.lbg1, line: GB.lbg2, 'line-soft': GB.lbg1, 'line-strong': fit(GB.gray, GB.lbg0s, 3.1),
  text: GB.lfg, 'text-2': GB.lfg2, muted: fit(GB.lfg3, GB.lbg1, 4.6), accent: GB.lorange, 'accent-text': GB.lbg0h, focus: GB.lblue,
  ok: fit(GB.lgreen, GB.lbg0, 5.1), warn: fit(GB.lyellow, GB.lbg0, 5.1), bad: GB.lred, info: GB.lblue, review: GB.lpurple, charts: [GB.lorange, GB.lblue, GB.lgreen, fit(GB.lyellow, GB.lbg1, 3.1), GB.lpurple, GB.laqua]};

// Tokyo Night, https://github.com/folke/tokyonight.nvim (extras/lua/tokyonight_night.lua, _storm.lua, _day.lua), after enkia's VS Code theme.
const TN = {fg: '#c0caf5', fgDark: '#a9b1d6', comment: '#565f89', dark3: '#545c7e', dark5: '#737aa2', blue: '#7aa2f7', cyan: '#7dcfff', magenta: '#bb9af7', orange: '#ff9e64', yellow: '#e0af68', green: '#9ece6a', teal: '#1abc9c', red: '#f7768e', hl: '#292e42', termBlack: '#414868'};
function tokyoDark(bg, bgDark) {
  const s2 = mix(bg, TN.hl, 0.7);
  return {bg: bgDark, surface: bg, 'surface-2': s2, line: mix(TN.hl, TN.termBlack, 0.5), 'line-soft': TN.hl, 'line-strong': fit(TN.dark3, bgDark, 3.1),
    text: TN.fg, 'text-2': TN.fgDark, muted: fit(TN.dark5, s2, 4.6), accent: TN.blue, 'accent-text': bgDark, focus: TN.cyan,
    ok: TN.green, warn: TN.yellow, bad: TN.red, info: TN.cyan, review: TN.magenta, charts: [TN.blue, TN.cyan, TN.green, TN.orange, TN.magenta, TN.red]};
}
const TD = {bg: '#e1e2e7', bgDark: '#d0d5e3', hl: '#c4c8da', fg: '#3760bf', fgDark: '#6172b0', gutter: '#a8aecb', comment: '#848cb5', blue: '#2e7de9', cyan: '#007197', magenta: '#9854f1', orange: '#b15c00', yellow: '#8c6c3e', green: '#587539', teal: '#118c74', red: '#f52a65'};
const TOKYO_DAY = {bg: TD.bgDark, surface: TD.bg, 'surface-2': mix(TD.bg, TD.hl, 0.45), line: mix(TD.hl, TD.gutter, 0.4), 'line-soft': TD.hl, 'line-strong': fit(TD.comment, TD.bgDark, 3.1),
  text: fit(TD.fg, TD.hl, 5.8), 'text-2': fit(TD.fgDark, TD.hl, 4.6), muted: fit(TD.comment, TD.hl, 4.6), accent: fit(TD.blue, TD.bgDark, 4.6), 'accent-text': '#ffffff', focus: fit(TD.magenta, TD.bgDark, 3.1),
  ok: fit(TD.green, TD.bg, 5.1), warn: fit(TD.yellow, TD.bg, 5.1), bad: fit(TD.red, TD.bg, 5.4), info: fit(TD.cyan, TD.bg, 5.1), review: fit(TD.magenta, TD.bg, 5.1),
  charts: [fit(TD.blue, TD.bgDark, 3.1), TD.cyan, TD.green, TD.orange, fit(TD.magenta, TD.bgDark, 3.1), fit(TD.red, TD.bgDark, 3.1)]};

// One Dark, Atom's one-dark-syntax and one-dark-ui: https://github.com/atom/atom/tree/master/packages/one-dark-syntax/styles/colors.less
const OD = {bg: '#282c34', darker: '#21252b', hl: '#2c313a', gutter: '#3e4451', comment: '#5c6370', fg: '#abb2bf', fgLight: '#d7dae0', ui: '#9da5b4',
  red: '#e06c75', green: '#98c379', yellow: '#e5c07b', blue: '#61afef', purple: '#c678dd', cyan: '#56b6c2', orange: '#d19a66', cursor: '#528bff'};
const ONE_DARK = {bg: OD.darker, surface: OD.bg, 'surface-2': OD.hl, line: OD.gutter, 'line-soft': OD.hl, 'line-strong': fit(OD.comment, OD.darker, 3.1),
  text: OD.fgLight, 'text-2': OD.fg, muted: fit(OD.comment, OD.hl, 4.6), accent: OD.blue, 'accent-text': OD.darker, focus: fit(OD.cursor, OD.darker, 3.1),
  ok: OD.green, warn: OD.yellow, bad: fit(OD.red, OD.hl, 5.2), info: OD.cyan, review: fit(OD.purple, OD.hl, 5.2), charts: [OD.blue, OD.cyan, OD.green, OD.yellow, OD.purple, OD.orange]};

// Rosé Pine, https://rosepinetheme.com/palette/ingredients (main, moon, dawn).
const RP = {
  main: {base: '#191724', surface: '#1f1d2e', overlay: '#26233a', muted: '#6e6a86', subtle: '#908caa', text: '#e0def4', love: '#eb6f92', gold: '#f6c177', rose: '#ebbcba', pine: '#31748f', foam: '#9ccfd8', iris: '#c4a7e7', low: '#21202e', med: '#403d52', high: '#524f67'},
  moon: {base: '#232136', surface: '#2a273f', overlay: '#393552', muted: '#6e6a86', subtle: '#908caa', text: '#e0def4', love: '#eb6f92', gold: '#f6c177', rose: '#ea9a97', pine: '#3e8fb0', foam: '#9ccfd8', iris: '#c4a7e7', low: '#2a283e', med: '#44415a', high: '#56526e'},
  dawn: {base: '#faf4ed', surface: '#fffaf3', overlay: '#f2e9e1', muted: '#9893a5', subtle: '#797593', text: '#575279', love: '#b4637a', gold: '#ea9d34', rose: '#d7827e', pine: '#286983', foam: '#56949f', iris: '#907aa9', low: '#f4ede8', med: '#dfdad9', high: '#cecacd'}
};
function rosePineDark(c) {
  return {bg: c.base, surface: c.surface, 'surface-2': c.overlay, line: c.med, 'line-soft': c.low, 'line-strong': fit(c.high, c.base, 3.1),
    text: c.text, 'text-2': fit(c.subtle, c.overlay, 4.6), muted: fit(c.muted, c.overlay, 4.6), accent: c.iris, 'accent-text': c.base, focus: c.rose,
    ok: c.foam, warn: c.gold, bad: fit(c.love, c.overlay, 4.9), info: fit(c.pine, c.overlay, 5), review: c.rose, charts: [c.iris, c.foam, fit(c.pine, c.surface, 3.1), c.gold, c.rose, c.love]};
}
function rosePineDawn(c) {
  return {bg: c.base, surface: c.surface, 'surface-2': c.overlay, line: c.med, 'line-soft': c.low, 'line-strong': fit(c.high, c.base, 3.1),
    text: c.text, 'text-2': fit(c.subtle, c.overlay, 4.6), muted: fit(c.muted, c.overlay, 4.6), accent: fit(c.iris, c.overlay, 4.6), 'accent-text': c.surface, focus: c.pine,
    ok: fit(c.foam, c.surface, 5.1), warn: fit(c.gold, c.surface, 5.1), bad: fit(c.love, c.surface, 5.1), info: c.pine, review: fit(c.rose, c.surface, 4.9),
    charts: [fit(c.iris, c.base, 3.1), fit(c.foam, c.base, 3.1), c.pine, fit(c.gold, c.base, 3.1), fit(c.rose, c.base, 3.1), fit(c.love, c.base, 3.1)]};
}

// High contrast: original palettes built for WCAG 2.2 SC 1.4.6 Contrast (Enhanced), 7:1 for all text:
// https://www.w3.org/WAI/WCAG22/Understanding/contrast-enhanced.html
const HC_DARK = {bg: '#000000', surface: '#0a0a0a', 'surface-2': '#161616', line: '#6b6b6b', 'line-soft': '#3d3d3d', 'line-strong': '#bdbdbd',
  text: '#ffffff', 'text-2': '#ebebeb', muted: '#d0d0d0', accent: '#ffe94d', 'accent-text': '#000000', focus: '#00e5ff',
  ok: '#5cff9a', warn: '#ffb347', bad: '#ff8a8a', info: '#7fd4ff', review: '#ffa3f5', 'header-bg': '#000000', charts: ['#ffe94d', '#7fd4ff', '#5cff9a', '#ffb347', '#ffa3f5', '#ff8a8a']};
const HC_LIGHT = {bg: '#ffffff', surface: '#ffffff', 'surface-2': '#f0f0f0', line: '#6b6b6b', 'line-soft': '#a3a3a3', 'line-strong': '#2e2e2e',
  text: '#000000', 'text-2': '#1a1a1a', muted: '#333333', accent: '#0034a3', 'accent-text': '#ffffff', focus: '#b0005f',
  ok: '#00561f', warn: '#5c3400', bad: '#9e0018', info: '#003b85', review: '#650080', 'header-bg': '#ffffff', charts: ['#0034a3', '#00607a', '#00561f', '#7a4500', '#650080', '#9e0018']};

export const BUILTINS = [
  builtin('entropy-night', 'Entropy Night', 'dark', 'Entropy (the original dark palette)', ENTROPY_NIGHT, {family: 'Entropy'}),
  builtin('entropy-day', 'Entropy Day', 'light', 'Entropy (the original light palette)', ENTROPY_DAY, {family: 'Entropy'}),
  builtin('firehouse-night', 'Firehouse Night', 'dark', 'Entropy (original)', FIRE_NIGHT, {family: 'Firehouse'}),
  builtin('firehouse-day', 'Firehouse Day', 'light', 'Entropy (original)', FIRE_DAY, {family: 'Firehouse'}),
  builtin('catppuccin-latte', 'Catppuccin Latte', 'light', 'https://catppuccin.com/palette', catppuccinLatte(CTP.latte), {family: 'Catppuccin'}),
  builtin('catppuccin-frappe', 'Catppuccin Frappé', 'dark', 'https://catppuccin.com/palette', catppuccinDark(CTP.frappe), {family: 'Catppuccin'}),
  builtin('catppuccin-macchiato', 'Catppuccin Macchiato', 'dark', 'https://catppuccin.com/palette', catppuccinDark(CTP.macchiato), {family: 'Catppuccin'}),
  builtin('catppuccin-mocha', 'Catppuccin Mocha', 'dark', 'https://catppuccin.com/palette', catppuccinDark(CTP.mocha), {family: 'Catppuccin'}),
  builtin('solarized-dark', 'Solarized Dark', 'dark', 'https://ethanschoonover.com/solarized/', SOL_DARK, {family: 'Solarized'}),
  builtin('solarized-light', 'Solarized Light', 'light', 'https://ethanschoonover.com/solarized/', SOL_LIGHT, {family: 'Solarized'}),
  builtin('monokai', 'Monokai Classic', 'dark', 'https://github.com/sublimehq/Packages (Monokai color scheme)', MONOKAI, {family: 'Monokai'}),
  builtin('monokai-pro', 'Monokai Pro', 'dark', 'https://monokai.pro', MONOKAI_PRO, {family: 'Monokai'}),
  builtin('dracula', 'Dracula', 'dark', 'https://draculatheme.com/contribute', DRACULA, {family: 'Dracula'}),
  builtin('nord', 'Nord', 'dark', 'https://www.nordtheme.com/docs/colors-and-palettes', NORD_DARK, {family: 'Nord'}),
  builtin('gruvbox-dark', 'Gruvbox Dark', 'dark', 'https://github.com/morhetz/gruvbox', GRUV_DARK, {family: 'Gruvbox'}),
  builtin('gruvbox-light', 'Gruvbox Light', 'light', 'https://github.com/morhetz/gruvbox', GRUV_LIGHT, {family: 'Gruvbox'}),
  builtin('tokyo-night', 'Tokyo Night', 'dark', 'https://github.com/folke/tokyonight.nvim', tokyoDark('#1a1b26', '#16161e'), {family: 'Tokyo Night'}),
  builtin('tokyo-night-storm', 'Tokyo Night Storm', 'dark', 'https://github.com/folke/tokyonight.nvim', tokyoDark('#24283b', '#1f2335'), {family: 'Tokyo Night'}),
  builtin('tokyo-night-day', 'Tokyo Night Day', 'light', 'https://github.com/folke/tokyonight.nvim', TOKYO_DAY, {family: 'Tokyo Night'}),
  builtin('one-dark', 'One Dark', 'dark', 'https://github.com/atom/atom/tree/master/packages/one-dark-syntax', ONE_DARK, {family: 'One'}),
  builtin('rose-pine', 'Rosé Pine', 'dark', 'https://rosepinetheme.com/palette/ingredients', rosePineDark(RP.main), {family: 'Rosé Pine'}),
  builtin('rose-pine-moon', 'Rosé Pine Moon', 'dark', 'https://rosepinetheme.com/palette/ingredients', rosePineDark(RP.moon), {family: 'Rosé Pine'}),
  builtin('rose-pine-dawn', 'Rosé Pine Dawn', 'light', 'https://rosepinetheme.com/palette/ingredients', rosePineDawn(RP.dawn), {family: 'Rosé Pine'}),
  builtin('high-contrast-dark', 'High Contrast Dark', 'dark', 'https://www.w3.org/WAI/WCAG22/Understanding/contrast-enhanced.html', HC_DARK, {family: 'High Contrast', contrast: 'aaa'}),
  builtin('high-contrast-light', 'High Contrast Light', 'light', 'https://www.w3.org/WAI/WCAG22/Understanding/contrast-enhanced.html', HC_LIGHT, {family: 'High Contrast', contrast: 'aaa'})
];
export const DEFAULT_DARK = 'entropy-night', DEFAULT_LIGHT = 'entropy-day';
const BY_ID = new Map(BUILTINS.map(t => [t.id, t]));
export const baseOf = mode => BY_ID.get(mode === 'light' ? DEFAULT_LIGHT : DEFAULT_DARK);

/** A theme by id among the built-ins and the custom themes, or null. */
export function findTheme(id, customs = []) { return BY_ID.get(id) ?? customs.find(t => t.id === id) ?? null; }
/** All themes, built-ins first. */
export const allThemes = (customs = []) => [...BUILTINS, ...customs];
/** Small preview colours for a select: background, surface, text, accent and three tones. */
export const swatches = t => ['bg', 'surface', 'text', 'accent', 'ok', 'warn', 'bad'].map(k => t.tokens[k]);

// ---------- contrast checks ----------
export const AA_TEXT = 4.5, AAA_TEXT = 7, UI_MIN = 3;
const TONES = [['ok', 'ok-bg'], ['warn', 'warn-bg'], ['bad', 'crit-bg'], ['info', 'info-bg'], ['review', 'review-bg']];
/**
 * Every text and UI pair the contrast rules cover, with the bar for this theme: text 4.5:1 (7:1 for a high contrast theme), UI parts 3:1.
 * A tint is measured as the page shows it: painted over --surface (notes, badges and diff lines sit on panels).
 */
export function contrastChecks(theme) {
  const t = theme.tokens, text = theme.contrast === 'aaa' ? AAA_TEXT : AA_TEXT, out = [];
  const add = (fg, bg, min, kind, under) => {
    const ratio = contrast(t[fg], t[bg], under ? t[under] : t.bg);
    out.push({id: `${fg}/${bg}`, fg, bg, ratio, min, kind, pass: ratio >= min});
  };
  for (const s of ['bg', 'surface', 'surface-2']) add('text', s, text, 'text');
  for (const s of ['bg', 'surface', 'surface-2']) add('text-2', s, text, 'text');
  for (const s of ['bg', 'surface']) add('muted', s, text, 'text');
  add('accent', 'bg', text, 'text'); add('accent', 'surface', text, 'text');
  add('accent-text', 'accent', text, 'text');
  add('code-text', 'code-bg', text, 'text', 'surface'); add('code-text', 'bg', text, 'text');
  for (const [tone, soft] of TONES) { add(tone, soft, text, 'text', 'surface'); add('text', soft, text, 'text', 'surface'); }
  add('on-bad', 'bad', text, 'text');
  add('text', 'diff-add-bg', text, 'text', 'surface'); add('text', 'diff-del-bg', text, 'text', 'surface');
  add('text', 'mark-bg', text, 'text', 'surface');
  add('focus', 'bg', UI_MIN, 'ui'); add('focus', 'surface', UI_MIN, 'ui');
  add('line-strong', 'bg', UI_MIN, 'ui');
  for (let i = 1; i <= 6; i++) { add(`chart-${i}`, 'bg', UI_MIN, 'ui'); add(`chart-${i}`, 'surface', UI_MIN, 'ui'); }
  return out;
}
export const failures = theme => contrastChecks(theme).filter(c => !c.pass);

// ---------- custom themes: validate, import, export ----------
export const FORMAT = 'entropy-theme', FORMAT_VERSION = 1;
const NAME_MAX = 60;
/**
 * Check a theme object (parsed JSON). Returns {theme, errors, warnings}. A theme with errors is null. Missing tokens take the value of the
 * base theme of the same mode (Entropy Night or Day) and are listed in warnings; unknown tokens are ignored and listed too.
 */
export function validateTheme(obj, {id} = {}) {
  const errors = [], warnings = [];
  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return {theme: null, errors: ['The file is not a theme: expected a JSON object.'], warnings};
  if (obj.format !== undefined && obj.format !== FORMAT) errors.push(`"format" must be "${FORMAT}".`);
  const name = typeof obj.name === 'string' ? obj.name.trim() : '';
  if (!name) errors.push('"name" is missing: give the theme a name.');
  else if (name.length > NAME_MAX) errors.push(`"name" is longer than ${NAME_MAX} characters.`);
  if (obj.mode !== 'dark' && obj.mode !== 'light') errors.push('"mode" must be "dark" or "light".');
  if (obj.contrast !== undefined && obj.contrast !== 'aa' && obj.contrast !== 'aaa') errors.push('"contrast" must be "aa" or "aaa".');
  const raw = obj.tokens;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) errors.push('"tokens" must be an object of token names and colours.');
  const tokens = {};
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    for (const [k0, v] of Object.entries(raw)) {
      const k = k0.replace(/^--/, '');
      if (!TOKENS.includes(k)) { warnings.push(`Unknown token "${k0}" is ignored.`); continue; }
      if (!isColor(v)) { errors.push(`Token "${k}" has the value ${JSON.stringify(v).slice(0, 40)}: use #rrggbb, #rrggbbaa, rgb(), rgba() or transparent.`); continue; }
      tokens[k] = String(v).trim();
    }
  }
  if (errors.length) return {theme: null, errors, warnings};
  const base = baseOf(obj.mode), missing = TOKENS.filter(k => tokens[k] === undefined);
  if (missing.length) warnings.push(`${missing.length} missing token${missing.length === 1 ? '' : 's'} take${missing.length === 1 ? 's' : ''} the value from ${base.name}: ${missing.join(', ')}.`);
  for (const k of missing) tokens[k] = base.tokens[k];
  const theme = {id: id ?? newId(name), name, mode: obj.mode, contrast: obj.contrast ?? 'aa', builtin: false, source: typeof obj.source === 'string' ? obj.source.slice(0, 200) : 'Custom', tokens};
  return {theme, errors, warnings};
}
/** Parse and validate a JSON text. */
export function importTheme(text, opts) {
  let obj;
  try { obj = JSON.parse(text); }
  catch (e) { return {theme: null, errors: [`The text is not valid JSON: ${e.message}`], warnings: []}; }
  return validateTheme(obj, opts);
}
/** The JSON file of a theme. */
export function exportTheme(theme) {
  const tokens = {};
  for (const k of TOKENS) tokens[k] = theme.tokens[k];
  return JSON.stringify({format: FORMAT, version: FORMAT_VERSION, name: theme.name, mode: theme.mode, contrast: theme.contrast ?? 'aa', source: theme.source ?? '', tokens}, null, 2) + '\n';
}
let seq = 0;
export function newId(name) {
  const slug = String(name).toLowerCase().normalize('NFKD').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 30) || 'theme';
  seq = (seq + 1) % 1e6;
  return `custom-${slug}-${Date.now().toString(36)}${seq.toString(36)}`;
}
/** A copy of any theme as a new custom theme. */
export function duplicate(theme, name = `${theme.name} copy`) {
  return {id: newId(name), name: name.slice(0, NAME_MAX), mode: theme.mode, contrast: theme.contrast ?? 'aa', builtin: false, source: `Copy of ${theme.name}`, tokens: {...theme.tokens}};
}

// ---------- storage ----------
export const CUSTOM_KEY = 'entropy.themes.custom.v1', CACHE_KEY = 'entropy.theme.v1';
/** Custom themes in this browser; anything that does not validate is dropped. */
export function loadCustom(storage) {
  let arr;
  try { arr = JSON.parse(storage?.getItem(CUSTOM_KEY) ?? '[]'); } catch { return []; }
  if (!Array.isArray(arr)) return [];
  const out = [];
  for (const x of arr.slice(0, 100)) {
    if (!x || typeof x.id !== 'string' || !x.id.startsWith('custom-') || out.some(o => o.id === x.id)) continue;
    const {theme} = validateTheme(x, {id: x.id});
    if (theme) out.push(theme);
  }
  return out;
}
export function saveCustom(storage, customs) {
  try { storage?.setItem(CUSTOM_KEY, JSON.stringify(customs.map(t => ({id: t.id, name: t.name, mode: t.mode, contrast: t.contrast, source: t.source, tokens: t.tokens})))); return true; }
  catch { return false; }
}

// ---------- the active theme ----------
/** Pair ids that exist and have the right mode; otherwise the Entropy default of that mode. */
export function pairOf(prefs, customs = []) {
  const ok = (id, mode) => { const t = findTheme(id, customs); return t && t.mode === mode ? t : null; };
  return {dark: ok(prefs.themeDark, 'dark') ?? BY_ID.get(DEFAULT_DARK), light: ok(prefs.themeLight, 'light') ?? BY_ID.get(DEFAULT_LIGHT)};
}
/** The theme in use: follow the system (systemDark) or the fixed mode ('dark' or 'light') of the pair. */
export function activeTheme(prefs, customs, systemDark) {
  const pair = pairOf(prefs, customs);
  const mode = prefs.themeFollow ? (systemDark ? 'dark' : 'light') : (prefs.theme === 'light' ? 'light' : 'dark');
  return pair[mode];
}
/**
 * The cache public/theme-init.js reads before the first paint: both themes of the pair with their tokens, and the choice, so it can follow
 * the system without this module.
 */
export function cacheOf(prefs, customs) {
  const pair = pairOf(prefs, customs), pick = t => ({id: t.id, mode: t.mode, tokens: t.tokens});
  return {v: 1, follow: !!prefs.themeFollow, mode: prefs.theme === 'light' ? 'light' : 'dark', dark: pick(pair.dark), light: pick(pair.light)};
}
/** Choose one theme as the fixed theme: it takes its slot in the pair, and the fixed mode becomes its mode. */
export function chooseFixed(prefs, theme) {
  return {themeFollow: false, theme: theme.mode, [theme.mode === 'dark' ? 'themeDark' : 'themeLight']: theme.id};
}
