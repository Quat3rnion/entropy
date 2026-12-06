// Usage statistics (M7.33). Pure helpers for the Stats view: number formatting, range presets, the URL query, the request query, the
// heatmap layout, stacked series math, table sorting and the price override form. No fetch, no DOM.
// Contract: GET /api/stats (crates/harness, M7.33). Unknown values arrive as null and are shown as "unknown", never as 0. Buckets and
// heatmap dates are UTC (hour, day, Monday weeks); there is no time zone parameter.

export const UNKNOWN = 'unknown';
const isNum = v => typeof v === 'number' && Number.isFinite(v);
const strip = s => s.replace(/\.0$/, '');

// ---- formatting ----
/** Tokens: 950, 1.2k, 34k, 3.4M, 1.1B. null -> unknown. */
export function fmtTokens(v) {
  if (!isNum(v)) return UNKNOWN;
  const a = Math.abs(v), sign = v < 0 ? '-' : '';
  const unit = (d, u) => { const x = a / d; return sign + (x >= 100 ? String(Math.round(x)) : strip(x.toFixed(1))) + u; };
  if (a >= 1e9) return unit(1e9, 'B');
  if (a >= 1e6) return unit(1e6, 'M');
  if (a >= 1e3) return unit(1e3, 'k');
  return sign + String(Math.round(a));
}
/** A count with thousands separators. */
export const fmtInt = v => (isNum(v) ? Math.round(v).toLocaleString('en-US') : UNKNOWN);
/** USD with adaptive precision: $0.0042, $0.42, $1.23, $1,234. Zero is $0.00. */
export function fmtUSD(v) {
  if (!isNum(v)) return UNKNOWN;
  const a = Math.abs(v), sign = v < 0 ? '-' : '';
  if (a === 0) return '$0.00';
  if (a < 0.01) return `${sign}$${+a.toPrecision(2)}`;
  if (a < 1000) return `${sign}$${a.toFixed(2)}`;
  return `${sign}$${Math.round(a).toLocaleString('en-US')}`;
}
/** A ratio 0..1 as a percent: 0.4213 -> 42.1%. */
export const fmtPct = v => (isNum(v) ? `${strip((v * 100).toFixed(1))}%` : UNKNOWN);
/** Milliseconds: 420 ms, 1.2 s, 2m 05s. */
export function fmtMs(v) {
  if (!isNum(v)) return UNKNOWN;
  if (v < 1000) return `${Math.round(v)} ms`;
  if (v < 60000) return `${strip((v / 1000).toFixed(1))} s`;
  const s = Math.round(v / 1000);
  return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
}
export const fmtTps = v => (isNum(v) ? `${strip(v.toFixed(1))} tok/s` : UNKNOWN);
/** Price per 1M tokens: $3, $0.3, $15. */
export const fmtPrice = v => (isNum(v) ? `$${+v.toPrecision(4)}` : UNKNOWN);

/** A cost that may be partial. null with unpriced requests: unknown; a known subtotal with unpriced requests: "$1.23 + 4 unpriced". */
export function costText(cost, unpriced = 0) {
  const n = isNum(unpriced) ? unpriced : 0;
  if (!isNum(cost)) return n ? `${UNKNOWN} (${n} unpriced)` : UNKNOWN;
  return n ? `${fmtUSD(cost)} + ${n} unpriced` : fmtUSD(cost);
}
export const plural = (n, one, many = one + 's') => `${fmtInt(n)} ${n === 1 ? one : many}`;

// ---- price source ----
/** The badge of by_model[].price_source: 'models.dev:<provider>/<model>' | 'override' | 'reported' | 'unknown' | null. */
export function sourceBadge(src) {
  const s = typeof src === 'string' ? src : '';
  if (s.startsWith('models.dev')) return {label: 'models.dev', tone: 'info', title: s};
  if (s === 'override') return {label: 'override', tone: 'accent', title: 'Price from an override on this controller'};
  if (s === 'reported') return {label: 'reported', tone: 'ok', title: 'Cost reported by the provider'};
  return {label: UNKNOWN, tone: 'warn', title: 'No price is known for this model'};
}
/** The lookup line: "models.dev:anthropic/claude-sonnet-4-5 · $3 / $15 per 1M". */
export function lookupText(r) {
  if (!r) return '';
  const p = r.price;
  if (!p) return `No price known (${r.source || UNKNOWN}).`;
  if (p.free) return `${r.source || UNKNOWN} · free`;
  if (isNum(p.per_call)) return `${r.source || UNKNOWN} · ${fmtPrice(p.per_call)} per call`;
  const extra = [isNum(p.cache_read) ? `cache read ${fmtPrice(p.cache_read)}` : '', isNum(p.cache_write) ? `cache write ${fmtPrice(p.cache_write)}` : '', isNum(p.reasoning) ? `reasoning ${fmtPrice(p.reasoning)}` : ''].filter(Boolean);
  const big = p.context_over_200k ? ` · above 200k context ${fmtPrice(p.context_over_200k.input)} / ${fmtPrice(p.context_over_200k.output)}` : '';
  return `${r.source || UNKNOWN} · ${fmtPrice(p.input)} / ${fmtPrice(p.output)} per 1M${extra.length ? ` · ${extra.join(', ')}` : ''}${big}`;
}

// ---- ranges and filters ----
export const PRESETS = [['1h', '1h', 3600e3], ['24h', '24h', 86400e3], ['7d', '7d', 7 * 86400e3], ['30d', '30d', 30 * 86400e3], ['90d', '90d', 90 * 86400e3], ['all', 'All', null]];
export const KINDS = ['all', 'chat', 'card', 'schedule'];
export const PHASES = ['all', 'planner', 'editor'];
export const BUCKETS = ['auto', 'hour', 'day', 'week'];
export const DEFAULT_FILTERS = Object.freeze({range: '7d', from: '', to: '', project: 'all', kind: 'all', provider: '', model: '', bucket: 'auto'});
const DAY = /^\d{4}-\d{2}-\d{2}$/;
// The controller refuses a range longer than 400 days unless it is range=all.
export const MAX_DAYS = 400;
const validDay = s => DAY.test(s) && !Number.isNaN(Date.parse(s + 'T00:00:00Z')) && new Date(s + 'T00:00:00Z').toISOString().slice(0, 10) === s;

/** {from, to} ISO strings for a preset (null for All), at `now`. */
export function presetRange(preset, now = Date.now()) {
  const p = PRESETS.find(x => x[0] === preset);
  if (!p) return null;
  if (p[2] === null) return {all: true};
  return {from: new Date(now - p[2]).toISOString(), to: new Date(now).toISOString()};
}
/** A custom range is two UTC days, both included. The problem text, or ''. */
export function customProblem(from, to) {
  if (!from || !to) return 'Choose both dates.';
  if (!validDay(from) || !validDay(to)) return 'Enter dates as YYYY-MM-DD.';
  if (from > to) return 'The start date is after the end date.';
  if ((Date.parse(to) - Date.parse(from)) / 86400e3 + 1 > MAX_DAYS) return `Choose ${MAX_DAYS} days or less, or use All.`;
  return '';
}
// The controller's bounds are inclusive, so the end is the last millisecond of the end day.
export function customRange(from, to) {
  if (customProblem(from, to)) return null;
  return {from: `${from}T00:00:00.000Z`, to: `${to}T23:59:59.999Z`};
}
/** The bucket the controller picks when none is sent: two days or less hour, 90 days or less day, else week. */
export function defaultBucket(range) {
  if (!range || range.all) return 'week';
  const span = Date.parse(range.to) - Date.parse(range.from);
  if (span <= 2 * 86400e3) return 'hour';
  if (span <= 90 * 86400e3) return 'day';
  return 'week';
}
export const rangeOf = (f, now = Date.now()) => (f.range === 'custom' ? customRange(f.from, f.to) : presetRange(f.range, now));

/** Filters from a URL query (?range=30d&sproject=all...). Unknown or broken values fall back to the defaults. */
export function filtersFromSearch(search) {
  const q = new URLSearchParams(search || ''), f = {...DEFAULT_FILTERS};
  const range = q.get('range');
  if (range === 'custom' && !customProblem(q.get('from') ?? '', q.get('to') ?? '')) Object.assign(f, {range, from: q.get('from'), to: q.get('to')});
  else if (PRESETS.some(p => p[0] === range)) f.range = range;
  const sp = q.get('sproject'); if (sp) f.project = sp;
  const k = q.get('kind'); if (KINDS.includes(k)) f.kind = k;
  const b = q.get('bucket'); if (BUCKETS.includes(b)) f.bucket = b;
  const phase = q.get('phase'); if (phase !== 'all' && PHASES.includes(phase)) f.phase = phase;
  f.provider = q.get('provider') ?? ''; f.model = q.get('model') ?? '';
  return f;
}
const STATS_KEYS = ['range', 'from', 'to', 'sproject', 'kind', 'provider', 'model', 'bucket', 'phase'];
/** Write the filters into a URLSearchParams, leaving other keys (view, project) alone. Defaults are left out. */
export function filtersToSearch(f, params = new URLSearchParams()) {
  const q = new URLSearchParams(params);
  STATS_KEYS.forEach(k => q.delete(k));
  if (f.range !== DEFAULT_FILTERS.range) q.set('range', f.range);
  if (f.range === 'custom') { q.set('from', f.from); q.set('to', f.to); }
  if (f.project && f.project !== 'all') q.set('sproject', f.project);
  if (f.kind !== 'all') q.set('kind', f.kind);
  if (f.provider) q.set('provider', f.provider);
  if (f.model) q.set('model', f.model);
  if (f.phase && f.phase !== 'all' && PHASES.includes(f.phase)) q.set('phase', f.phase);
  if (f.bucket !== 'auto') q.set('bucket', f.bucket);
  return q;
}
export const clearStatsSearch = params => { const q = new URLSearchParams(params); STATS_KEYS.forEach(k => q.delete(k)); return q; };

/** The /api/stats query for the filters, or null when the range is invalid. All time is range=all (no from and to). */
export function statsQuery(f, now = Date.now()) {
  const r = rangeOf(f, now);
  if (!r) return null;
  const e = encodeURIComponent, parts = [];
  if (r.all) parts.push('range=all'); else parts.push(`from=${e(r.from)}`, `to=${e(r.to)}`);
  parts.push(`project=${e(f.project || 'all')}`);
  if (f.provider) parts.push(`provider=${e(f.provider)}`);
  if (f.model) parts.push(`model=${e(f.model)}`);
  if (f.phase && f.phase !== 'all' && PHASES.includes(f.phase)) parts.push(`phase=${f.phase}`);
  if (f.kind && f.kind !== 'all') parts.push(`kind=${e(f.kind)}`);
  if (f.bucket && f.bucket !== 'auto') parts.push(`bucket=${e(f.bucket)}`);
  return '?' + parts.join('&');
}

// ---- time labels ----
// Hour buckets are instants and show in the browser's zone. Day and week buckets are UTC calendar days (the controller has no time
// zone parameter), so they show their UTC date: a local label would move an evening bucket to the next day.
export const localZone = () => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || 'local time'; } catch { return 'local time'; } };
export const zoneOf = (bucket, tz = localZone()) => (bucket === 'hour' ? tz : 'UTC');
export function bucketLabel(t, bucket, {tz = localZone(), short = false} = {}) {
  const d = new Date(t);
  if (Number.isNaN(d.getTime())) return String(t ?? '');
  const zone = bucket === 'hour' ? tz : 'UTC';
  const p = Object.fromEntries(new Intl.DateTimeFormat('en-GB', {timeZone: zone, weekday: 'short', day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23'})
    .formatToParts(d).map(x => [x.type, x.value]));
  const hm = `${p.hour}:${p.minute}`, dm = `${p.day} ${p.month}`;
  if (bucket === 'hour') return short ? hm : `${p.weekday} ${dm}, ${hm}`;
  if (bucket === 'week') return short ? dm : `Week of ${p.weekday} ${dm} ${p.year}`;
  return short ? dm : `${p.weekday} ${dm} ${p.year}`;
}
export const dayLabel = date => bucketLabel(date + 'T00:00:00Z', 'day');

// ---- stacked series ----
/** Stack the numeric keys of each row: [{total, parts: [{key, value, y0, y1}]}] and the max total. null and missing count as 0 and set `gaps`. */
export function stackSeries(rows, keys) {
  let max = 0;
  const out = (rows ?? []).map(r => {
    let y = 0; const gaps = [];
    const parts = keys.map(k => { const v = r?.[k]; if (!isNum(v)) gaps.push(k); const value = isNum(v) && v > 0 ? v : 0, y0 = y; y += value; return {key: k, value, y0, y1: y}; });
    max = Math.max(max, y);
    return {total: y, parts, gaps};
  });
  return {stacks: out, max};
}
/** series_by_model as rows by time: [{t, <model>: value}] and the model names in order ("other" last). */
export function pivotByModel(byModel, field = 'cost') {
  const models = (byModel ?? []).map(s => s.model);
  const order = [...models.filter(m => m !== 'other'), ...models.filter(m => m === 'other')];
  const rows = new Map();
  for (const s of byModel ?? []) for (const p of s.points ?? []) {
    if (!rows.has(p.t)) rows.set(p.t, {t: p.t});
    rows.get(p.t)[s.model] = p[field] ?? null;
  }
  return {models: order, rows: [...rows.values()].sort((a, b) => Date.parse(a.t) - Date.parse(b.t))};
}
/** A max that reads well on an axis: 1, 2, 5 times a power of ten. */
export function niceCeil(v) {
  if (!(v > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(v)), m = v / p;
  return (m <= 1 ? 1 : m <= 2 ? 2 : m <= 5 ? 5 : 10) * p;
}
/** Axis ticks from 0 to just above max in even 1, 2 or 5 steps (3 to 5 ticks), so no two labels read the same. No ticks for an empty range. */
export function niceTicks(max) {
  if (!(max > 0) || !Number.isFinite(max)) return [];
  const raw = max / 4, p = 10 ** Math.floor(Math.log10(raw)), m = raw / p;
  const step = (m <= 1 ? 1 : m <= 2 ? 2 : m <= 5 ? 5 : 10) * p;
  const n = Math.max(1, Math.ceil(max / step - 1e-9));
  return Array.from({length: n + 1}, (_, i) => Number((i * step).toPrecision(12)));
}

// ---- heatmap ----
const addDays = (s, n) => { const d = new Date(s + 'T00:00:00Z'); d.setUTCDate(d.getUTCDate() + n); return d.toISOString().slice(0, 10); };
const dow = s => (new Date(s + 'T00:00:00Z').getUTCDay() + 6) % 7; // Monday 0 .. Sunday 6
/**
 * A calendar of UTC days: one column per Monday week, one row per weekday (Monday first). Days in the range without a row are
 * empty days (value 0, level 0); cells before the first day or after the last are null. level: 0 for 0, else 1..4 by quarter of max.
 */
export function heatmapLayout(rows, {from = '', to = '', metric = 'requests'} = {}) {
  const by = new Map((rows ?? []).filter(r => r && validDay(String(r.date))).map(r => [r.date, r]));
  const dates = [...by.keys()].sort();
  const first = validDay(from) ? from : dates[0], last = validDay(to) ? to : dates[dates.length - 1];
  if (!first || !last || first > last) return {weeks: [], max: 0, days: 0};
  let max = 0;
  for (const r of by.values()) if (r.date >= first && r.date <= last && isNum(r[metric])) max = Math.max(max, r[metric]);
  const weeks = []; let day = addDays(first, -dow(first)), days = 0;
  while (day <= last) {
    const col = [];
    for (let i = 0; i < 7; i++, day = addDays(day, 1)) {
      if (day < first || day > last) { col.push(null); continue; }
      const r = by.get(day), v = r && isNum(r[metric]) ? r[metric] : 0;
      days++;
      col.push({date: day, row: r ?? null, value: v, level: v > 0 && max > 0 ? Math.min(4, Math.max(1, Math.ceil((v / max) * 4))) : 0});
    }
    weeks.push(col);
  }
  return {weeks, max, days};
}
export const WEEKDAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

// ---- tables ----
/** Sort rows by a key or a getter. Unknown (null, undefined, NaN) always goes last, whatever the direction. Ties keep their order. */
export function sortRows(rows, key, dir = 'desc') {
  const get = typeof key === 'function' ? key : r => r?.[key];
  const sign = dir === 'asc' ? 1 : -1;
  return (rows ?? []).map((r, i) => ({r, i, v: get(r)})).sort((a, b) => {
    const an = a.v === null || a.v === undefined || (typeof a.v === 'number' && Number.isNaN(a.v)), bn = b.v === null || b.v === undefined || (typeof b.v === 'number' && Number.isNaN(b.v));
    if (an || bn) return an === bn ? a.i - b.i : an ? 1 : -1;
    const c = typeof a.v === 'string' || typeof b.v === 'string' ? String(a.v).localeCompare(String(b.v)) : a.v - b.v;
    return c ? c * sign : a.i - b.i;
  }).map(x => x.r);
}
/** The next sort state after a press on a column header: a new column starts with its default direction, the same column flips. */
export const nextSort = (cur, key, first = 'desc') => (cur?.key === key ? {key, dir: cur.dir === 'desc' ? 'asc' : 'desc'} : {key, dir: first});
export const ratio = (a, b) => (isNum(a) && isNum(b) && b > 0 ? a / b : null);
export const rowTokens = r => ['input', 'output', 'cache_read', 'cache_write'].reduce((s, k) => s + (isNum(r?.[k]) ? r[k] : 0), 0);

// ---- price overrides ----
export const PRICE_FIELDS = [['input', 'Input'], ['output', 'Output'], ['cache_read', 'Cache read'], ['cache_write', 'Cache write'], ['reasoning', 'Reasoning']];
export const emptyOverride = () => ({provider_id: '', model_id: '', input: '', output: '', cache_read: '', cache_write: '', reasoning: '', per_call: '', free: false});
const priceOk = s => /^\d+(\.\d+)?$/.test(String(s).trim()) && Number.isFinite(Number(s));
export function overrideProblem(f) {
  if (!f?.provider_id) return 'Choose a provider.';
  if (!f.model_id) return 'Choose a model.';
  if (f.free) return '';
  if (f.model_id.startsWith('capability:')) return priceOk(f.per_call) ? '' : 'Enter a price of 0 or more in USD per call, or mark the operation free.';
  for (const [k, l] of PRICE_FIELDS) {
    const v = String(f[k] ?? '').trim();
    if ((k === 'input' || k === 'output') && !v) return `Enter the ${l.toLowerCase()} price, or mark the model free.`;
    if (v && !priceOk(v)) return `${l}: enter a price of 0 or more (USD per 1M tokens).`;
  }
  return '';
}
/** The PUT /api/pricing/overrides body. Blank optional prices are left out; free sends zero input and output. */
export function overrideBody(f) {
  const b = {provider_id: f.provider_id, model_id: f.model_id};
  if (f.free) return {...b, input: 0, output: 0, free: true};
  if (f.model_id.startsWith('capability:')) return {...b, input: 0, output: 0, per_call: Number(f.per_call)};
  for (const [k] of PRICE_FIELDS) { const v = String(f[k] ?? '').trim(); if (v) b[k] = Number(v); }
  return b;
}
/** The form for an existing override row (numbers as text). */
export const overrideForm = o => ({...emptyOverride(), ...Object.fromEntries([...PRICE_FIELDS.map(([k]) => k), 'per_call'].map(k => [k, isNum(o?.[k]) ? String(o[k]) : ''])), provider_id: o?.provider_id ?? '', model_id: o?.model_id ?? '', free: o?.free === true});
