// Context occupancy (M7.27). The controller records the prompt size of the latest model request per chat, chat session and card
// (GET /api/context, GET /api/projects/:id/context, `event: context` on POST /api/chat/stream, `context` on the done answer). These
// helpers turn a snapshot into the meter's label, percent and tone. They are pure, so node tests cover the formatting and thresholds.
// Unknown stays unknown: a missing snapshot is "not measured", a missing window is "limit unknown", never 0.

import {parseTarget} from './routing.js';

export const WARN_AT = 0.75;
export const BAD_AT = 0.9;
export const COMPACT_AT = 0.75;

const num = v => (typeof v === 'number' && Number.isFinite(v) ? v : null);

/** A snapshot the meter can show, or null. tokens must be a number; window is a positive number or null. */
export function normalize(snap) {
  if (!snap || typeof snap !== 'object') return null;
  const tokens = num(snap.tokens);
  if (tokens === null || tokens < 0) return null;
  const w = num(snap.window);
  return {
    scope: typeof snap.scope === 'string' ? snap.scope : '', scope_id: typeof snap.scope_id === 'string' ? snap.scope_id : '',
    model: typeof snap.model === 'string' && snap.model ? snap.model : '', tokens, window: w !== null && w > 0 ? w : null,
    estimated: snap.estimated === true, compactions: num(snap.compactions) ?? 0,
    recorded_at: typeof snap.recorded_at === 'string' && snap.recorded_at ? snap.recorded_at : null, live: snap.live === true
  };
}

/** 4248 -> "4.2k", 262144 -> "262k", 999 -> "999", 1500000 -> "1.5M". */
export function fmtTokens(n) {
  const v = num(n);
  if (v === null) return '';
  const a = Math.abs(v);
  const short = (x, unit) => { const s = x < 10 ? x.toFixed(1) : String(Math.round(x)); return s.replace(/\.0$/, '') + unit; };
  if (a < 1000) return String(Math.round(v));
  if (a < 999500) return short(v / 1000, 'k');
  return short(v / 1e6, 'M');
}

/** Share of the window, 0..n (can pass 1 when the model was over its window). null when the window is unknown. */
export function ratio(tokens, window) {
  const t = num(tokens), w = num(window);
  return t === null || w === null || w <= 0 ? null : t / w;
}

/** "2%", "<1%" for a small non-zero share, "0%" only for zero tokens; '' when unknown. */
export function percentText(r) {
  if (r === null || r === undefined) return '';
  if (r > 0 && r < 0.005) return '<1%';
  return `${Math.round(r * 100)}%`;
}

/** neutral below 75%, warn at 75% or more, bad at 90% or more; unknown when the window is unknown. */
export function toneOf(r) {
  if (r === null || r === undefined) return 'unknown';
  return r >= BAD_AT ? 'bad' : r >= WARN_AT ? 'warn' : 'neutral';
}

/** The whole view model of a meter. state: none (no snapshot), unknown (no window), known. */
export function contextView(raw) {
  const s = normalize(raw);
  if (!s) return {state: 'none', label: 'not measured', short: '', tone: 'unknown', ratio: null, snap: null};
  const pre = s.estimated ? '~' : '', r = ratio(s.tokens, s.window);
  if (r === null) {
    const label = `${pre}${fmtTokens(s.tokens)} tokens`;
    return {state: 'unknown', label, short: `${pre}${fmtTokens(s.tokens)}`, tone: 'unknown', ratio: null, pct: null, snap: s,
      aria: `${pre ? 'about ' : ''}${s.tokens} tokens; the model's context limit is unknown`};
  }
  const pct = percentText(r);
  return {state: 'known', label: `${pre}${fmtTokens(s.tokens)} / ${fmtTokens(s.window)} \u00b7 ${pct}`, short: `${pre}${pct}`, tone: toneOf(r), ratio: r,
    pct: Math.round(r * 100), snap: s, aria: `${pre ? 'about ' : ''}${fmtTokens(s.tokens)} of ${fmtTokens(s.window)} tokens, ${pct}`};
}

/** "3 times", "1 time". */
export const timesText = n => `${n} ${n === 1 ? 'time' : 'times'}`;

/** "393k to 7k tokens" for one recorded compaction. */
export const compactionText = c => `${fmtTokens(c.before_tokens)} to ${fmtTokens(c.after_tokens)} tokens`;

const compactionOf = c => c && typeof c.id === 'string' && num(c.before_tokens) !== null && num(c.after_tokens) !== null;

/** The recorded compactions of a session (GET /api/sessions/:id): {total, entries}, or null when the controller did not report them. */
export function sessionCompactions(session) {
  const c = session?.compactions;
  return num(c?.total) === null || !Array.isArray(c.entries) ? null : {total: c.total, entries: c.entries.filter(compactionOf)};
}

/**
 * The recorded compactions and those that the open page received since then. A notice keeps its ID in the record, so none counts two times.
 * Unknown stays null, also when a live notice came: the page does not know how many came before it.
 */
export function withLiveCompactions(known, notices) {
  if (!known) return null;
  const ids = new Set(known.entries.map(e => e.id)), live = [];
  for (const n of notices ?? []) if (n?.kind === 'compaction' && compactionOf(n) && !ids.has(n.id)) { ids.add(n.id); live.push({id: n.id, at: null, before_tokens: n.before_tokens, after_tokens: n.after_tokens}); }
  return live.length ? {total: known.total + live.length, entries: [...known.entries, ...live]} : known;
}

/** Compactions by card ID (GET /api/projects/:id/context), or null from a controller that does not report them. A card without an entry has none. */
export function cardCompactions(body) {
  const map = body?.compactions;
  if (!map || typeof map !== 'object' || Array.isArray(map)) return null;
  return Object.fromEntries(Object.entries(map).filter(([, c]) => num(c?.total) > 0).map(([id, c]) => [id, {total: c.total, runs: Array.isArray(c.runs) ? c.runs : []}]));
}

/** Detail lines for the popover: [label, value] pairs, text only. total: the compactions of the whole session (null: unknown); without it the count of the measured run. */
export function contextFacts(raw, rel = t => t, total) {
  const s = normalize(raw);
  if (!s) return [];
  const r = ratio(s.tokens, s.window);
  return [
    ['Model', s.model || 'not reported'],
    ['Tokens', `${s.estimated ? '~' : ''}${s.tokens.toLocaleString('en-US')} (${s.estimated ? 'estimated' : 'reported by the provider'})`],
    ['Window', s.window ? `${s.window.toLocaleString('en-US')} tokens` : "the model's limit is unknown: refresh the models in Control Center, Providers"],
    ['Used', r === null ? 'unknown' : percentText(r)],
    ['Compaction', total === undefined ? (s.compactions ? `compacted ${timesText(s.compactions)} in the latest run` : 'not compacted in the latest run')
      : total === null ? 'unknown' : total ? `compacted ${timesText(total)}` : 'not compacted'],
    ['Measured', s.live ? 'live, during this answer' : s.recorded_at ? rel(s.recorded_at) : 'time not reported']
  ];
}

/** The read path for the chat meter. Mirrors the controller: a chat with a session records under "session", otherwise under "chat" with the project. */
export function chatContextPath(project, session) {
  if (session) return `/context?session=${encodeURIComponent(session)}`;
  if (project) return `/context?project=${encodeURIComponent(project)}`;
  return '';
}

/** Fold an `event: context` into the current snapshot. The event carries tokens, window, estimated and compactions; the rest is kept. */
export function fromEvent(prev, data, model = '') {
  const d = data && typeof data === 'object' ? data : {};
  if (num(d.tokens) === null) return prev ?? null;
  return {...(prev ?? {}), model: model || prev?.model || '', tokens: d.tokens, window: num(d.window), estimated: d.estimated === true,
    compactions: num(d.compactions) ?? prev?.compactions ?? 0, recorded_at: null, live: true};
}

/** Card snapshots from GET /api/projects/:id/context, as a plain object by card id. Cards never measured are absent. */
export function cardContexts(body) {
  const out = {}, cards = body && typeof body === 'object' && body.cards && typeof body.cards === 'object' ? body.cards : {};
  for (const [id, s] of Object.entries(cards)) if (normalize(s)) out[id] = s;
  return out;
}

/** The window of a model on a provider (GET /api/providers context_windows), or null. */
export function windowOf(providers, providerId, model) {
  const p = (Array.isArray(providers) ? providers : []).find(x => x.id === providerId);
  return num(p?.context_windows?.[model]) || null;
}

/** "262k context" or "context unknown". */
export const windowText = w => (num(w) && w > 0 ? `${fmtTokens(w)} context` : 'context unknown');

/**
 * What the compact model button shows. A chosen route or provider wins; otherwise the chat route in effect; otherwise nothing is chosen and the
 * model of the latest measured request (if any) is shown as what answered last, never as a choice. Returns {provider, model, providerId, via, window}.
 * via: provider | route | chat-route | default.
 */
export function pickerTarget(sel, routes, providers, chatRoute, lastModel = '') {
  const ps = Array.isArray(providers) ? providers : [], rs = Array.isArray(routes) ? routes : [];
  const prov = id => ps.find(p => p.id === id);
  const fromTarget = (t, via, extra = {}) => { const p = prov(t?.provider_id); return {provider: p?.name || t?.provider_id || '', model: t?.model || '', providerId: t?.provider_id || '', via, window: windowOf(ps, t?.provider_id, t?.model), ...extra}; };
  if (sel?.startsWith('model:')) { const t = parseTarget(sel.slice(6)); if (t && prov(t.provider_id)) return fromTarget(t, 'provider'); }
  if (sel?.startsWith('provider:')) { const p = prov(sel.slice(9)); if (p) return {provider: p.name || p.id, model: p.model || '', providerId: p.id, via: 'provider', window: windowOf(ps, p.id, p.model)}; }
  if (sel?.startsWith('route:')) { const r = rs.find(x => x.key === sel.slice(6)); if (r) return fromTarget(r.primary, 'route', {route: r.key}); }
  if (chatRoute?.primary) return fromTarget(chatRoute.primary, 'chat-route', {route: chatRoute.key});
  return {provider: '', model: lastModel || '', providerId: '', via: 'default', window: null};
}

/** The button text: "Halogen · halogen-v2-abliterated", "Auto · <last model>" or "Auto". */
export function pickerText(t) {
  if (!t) return 'Auto';
  if (t.via === 'default') return t.model ? `Auto \u00b7 ${t.model}` : 'Auto';
  return [t.provider, t.model].filter(Boolean).join(' \u00b7 ') || 'Auto';
}

/** Skills named in the message with $name that the catalog knows, in order, once each. */
export function activeSkills(text, skills) {
  const known = new Set((Array.isArray(skills) ? skills : []).map(s => (typeof s === 'string' ? s : s?.name)).filter(Boolean)), out = [];
  for (const m of String(text ?? '').matchAll(/(^|[^A-Za-z0-9_-])\$([A-Za-z0-9_-]+)/g)) if (known.has(m[2]) && !out.includes(m[2])) out.push(m[2]);
  return out;
}

/** Remove every $name token of one skill from the message, with one adjoining space. */
export function dropSkill(text, name) {
  const esc = name.replace(/[-]/g, '\\-');
  return String(text ?? '').replace(new RegExp(`(^|[^A-Za-z0-9_-])\\$${esc}(?![A-Za-z0-9_-]) ?`, 'g'), '$1');
}
