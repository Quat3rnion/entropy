// Pure helpers for the Memory view (M7.13). No network, no DOM.
// Contract: GET /api/memory/graph, /stats, /recall, /explain/:id, /chain/:id, /links and POST/PUT/DELETE of entries and links.
// The controller does not percent-decode query values, so every value put in a query here is either an id it issued, a fixed word, or text
// reduced to characters that need no encoding (see recallTokens, tagSafe).

export const KINDS = ['fact', 'preference', 'reference', 'decision', 'experience', 'opinion', 'commitment'];
export const KIND_HELP = {
  fact: 'something that is true', preference: 'how the operator likes things done', reference: 'where something lives', decision: 'a choice that was made',
  experience: 'something that happened', opinion: 'a judgement, held with some confidence', commitment: 'something promised'
};
export const SCOPE_TYPES = ['global', 'project', 'agent', 'session'];
export const STATUS_FILTERS = [['active', 'Active'], ['all', 'All'], ['superseded', 'Superseded'], ['retracted', 'Retracted']];

// Link kinds. `chain` kinds are followed by chain traversal (in either direction). `dash` and `css` tell kinds apart without relying on colour.
export const LINK_KINDS = ['relates_to', 'supports', 'contradicts', 'derives_from', 'depends_on', 'precedes', 'supersedes', 'duplicates'];
export const LINK_INFO = {
  relates_to: {label: 'relates to', chain: true, dash: '', help: 'a loose connection'},
  supports: {label: 'supports', chain: true, dash: '', help: 'the source gives evidence for the target'},
  contradicts: {label: 'contradicts', chain: false, dash: '6 4', help: 'the two cannot both hold'},
  derives_from: {label: 'derives from', chain: true, dash: '', help: 'the source was concluded from the target'},
  depends_on: {label: 'depends on', chain: false, dash: '2 3', help: 'the source needs the target to hold'},
  precedes: {label: 'precedes', chain: true, dash: '', help: 'the source came before the target'},
  supersedes: {label: 'supersedes', chain: false, dash: '9 3 2 3', help: 'the source replaces the target'},
  duplicates: {label: 'duplicates', chain: false, dash: '1 3', help: 'the two say the same thing'}
};
export const CHAIN_KINDS = LINK_KINDS.filter(k => LINK_INFO[k].chain);
export const linkLabel = k => LINK_INFO[k]?.label ?? String(k ?? 'unknown');

// ---- scope ----
export const scopeKey = s => (!s || s.type === 'global' ? 'global' : `${s.type}:${s.id ?? ''}`);
export function scopeFromKey(k) {
  const text = String(k ?? ''); if (!text || text === 'global') return {type: 'global'};
  const at = text.indexOf(':'); if (at < 1) return null;
  const type = text.slice(0, at), id = text.slice(at + 1);
  return SCOPE_TYPES.includes(type) && type !== 'global' && id ? {type, id} : null;
}
// ctx: {projects: [{id, name}], agents: [{name}], sessions: [{id, goal, agent}]}. An id that no loaded list knows is shown as such, never guessed.
export function scopeLabel(scope, ctx = {}, shortId = x => String(x).slice(0, 8)) {
  if (!scope || scope.type === 'global') return 'global';
  if (scope.type === 'project') { const p = (ctx.projects ?? []).find(x => x.id === scope.id); return `project ${p?.name || shortId(scope.id)}`; }
  if (scope.type === 'agent') return `agent ${scope.id}`;
  const s = (ctx.sessions ?? []).find(x => x.id === scope.id); return `session ${s?.title || s?.goal || s?.agent || shortId(scope.id)}`;
}

// ---- query strings ----
export const tagSafe = t => /^[A-Za-z0-9._:-]+$/.test(String(t ?? ''));
// Status "all", "superseded" and "retracted" need inactive entries, so they ask for inactive=1 and the page filters the rest.
export function graphQuery({scope = '', kind = '', tag = '', status = 'active', limit = 0} = {}) {
  const q = [];
  if (scope && scopeFromKey(scope)) q.push(`scope=${scope}`);
  if (kind && KINDS.includes(kind)) q.push(`kind=${kind}`);
  if (tag && tagSafe(tag)) q.push(`tag=${tag}`);
  if (status !== 'active') q.push('inactive=1');
  if (limit > 0) q.push(`limit=${Math.floor(limit)}`);
  return q.length ? '?' + q.join('&') : '';
}
// "Load at most": a whole number the map can draw. Anything else is not sent; the last good limit stays.
export const LIMIT_MAX = 2000, LIMIT_DEBOUNCE_MS = 400;
export const validLimit = v => Number.isInteger(v) && v >= 1 && v <= LIMIT_MAX;
// The controller ranks by ASCII letter and digit tokens of two or more characters. Sending those joined by "+" gives it exactly that.
export const recallTokens = text => (String(text ?? '').toLowerCase().match(/[a-z0-9]{2,}/g) ?? []);
export const recallQuery = (text, {scope = '', limit = 8} = {}) => {
  const t = recallTokens(text); if (!t.length) return '';
  const q = [`q=${t.join('+')}`]; if (scope && scopeFromKey(scope)) q.push(`scope=${scope}`); if (limit > 0) q.push(`limit=${Math.floor(limit)}`); return '?' + q.join('&');
};
export function chainQuery({to = '', depth = 4, nodes = 16} = {}) {
  const q = []; if (to) q.push(`to=${to}`); q.push(`depth=${Math.max(1, Math.min(8, Math.floor(depth) || 4))}`); q.push(`nodes=${Math.max(2, Math.min(64, Math.floor(nodes) || 16))}`); return '?' + q.join('&');
}

// ---- filtering the loaded graph ----
export function applyFilters(graph, {status = 'active', tag = ''} = {}) {
  const nodes = (graph?.nodes ?? []).filter(n => (status === 'superseded' || status === 'retracted' ? n.status === status : true) && (!tag || (n.tags ?? []).includes(tag)));
  const ids = new Set(nodes.map(n => n.id));
  return {nodes, edges: (graph?.edges ?? []).filter(e => ids.has(e.from) && ids.has(e.to))};
}
export const tagPool = nodes => [...new Set((nodes ?? []).flatMap(n => n.tags ?? []))].sort((a, b) => a.localeCompare(b));
export function linkCounts(edges) {
  const m = new Map(); for (const e of edges ?? []) { m.set(e.from, (m.get(e.from) ?? 0) + 1); m.set(e.to, (m.get(e.to) ?? 0) + 1); } return m;
}

// ---- options built from loaded data ----
export const entryOptions = (nodes, {skip = ''} = {}) => (nodes ?? []).filter(n => n.id !== skip).map(n => ({value: n.id, label: n.title, sub: `${n.kind} | ${n.status} | ${n.id.replace(/^mem-/, '').slice(0, 8)}`, keywords: `${n.kind} ${n.status} ${(n.tags ?? []).join(' ')} ${n.body.slice(0, 80)}`}));
export const kindOptions = () => KINDS.map(k => ({value: k, label: k, sub: KIND_HELP[k]}));
export const linkKindOptions = () => LINK_KINDS.map(k => ({value: k, label: LINK_INFO[k].label, sub: `${LINK_INFO[k].help}${LINK_INFO[k].chain ? ' | followed by chains' : ' | not followed by chains'}`}));
export function scopeOptions({projects = [], agents = [], sessions = []} = {}, shortId = x => String(x).slice(0, 8)) {
  const out = [{value: 'global', label: 'global', sub: 'every project and agent'}];
  for (const p of projects) out.push({value: `project:${p.id}`, label: `project ${p.name || shortId(p.id)}`, sub: shortId(p.id)});
  const seen = new Set(); for (const a of agents) { if (seen.has(a.name)) continue; seen.add(a.name); out.push({value: `agent:${a.name}`, label: `agent ${a.name}`, sub: 'agent name'}); }
  for (const s of sessions) out.push({value: `session:${s.id}`, label: `session ${s.title || s.goal || s.agent || shortId(s.id)}`, sub: `${s.agent ?? ''} | ${shortId(s.id)}`, ...(s.title ? {keywords: s.goal} : {})});
  return out;
}
// Where an entry was learned from: loaded sessions and cards of the open project. A source an entry already has is kept as it is.
export function sourceOptions({sessions = [], cards = []} = {}, shortId = x => String(x).slice(0, 8)) {
  return [...sessions.map(s => ({value: `session:${s.id}`, label: `session ${s.title || s.goal || s.agent || shortId(s.id)}`, sub: shortId(s.id), ...(s.title ? {keywords: s.goal} : {})})),
    ...cards.map(c => ({value: `card:${c.id}`, label: `card ${c.title}`, sub: shortId(c.id)}))];
}

// ---- entry form ----
export const TITLE_MAX = 60, BODY_MAX = 2000, TAG_MAX = 16, TAG_LEN = 32, EVIDENCE_MAX = 32, QUOTE_MAX = 1000, SOURCE_MAX = 200, NOTE_MAX = 500;
export const tagsOf = text => [...new Set(String(text ?? '').split(/[\s,]+/).map(x => x.trim()).filter(Boolean))];
export const blankEntry = () => ({title: '', body: '', kind: 'fact', scopeType: 'global', scopeId: '', tags: '', source: '', evidence: [], salience: 0.5, confidence: 0.7, pinned: false});
export function entryToForm(e) {
  return {title: e.title, body: e.body, kind: e.kind, scopeType: e.scope?.type ?? 'global', scopeId: e.scope?.id ?? '', tags: (e.tags ?? []).join(', '), source: e.source ?? '',
    evidence: (e.evidence ?? []).map(x => ({quote: x.quote, source: x.source})), salience: e.salience, confidence: e.confidence, pinned: !!e.pinned};
}
export function entryProblem(f) {
  const title = f.title.trim();
  if (!title) return 'Write a title.'; if ([...title].length > TITLE_MAX) return `The title is ${[...title].length} characters. The limit is ${TITLE_MAX}.`; if (/[\u0000-\u001f\u007f]/.test(title)) return 'The title has a control character or line break.';
  if (!f.body.trim()) return 'Write the memory itself in the body.'; if ([...f.body].length > BODY_MAX) return `The body is ${[...f.body].length} characters. The limit is ${BODY_MAX}.`;
  if (!KINDS.includes(f.kind)) return 'Choose a kind.';
  if (f.scopeType !== 'global' && !f.scopeId) return `Choose the ${f.scopeType} this memory belongs to.`;
  const tags = tagsOf(f.tags); if (tags.length > TAG_MAX) return `At most ${TAG_MAX} tags.`;
  const bad = tags.find(t => [...t].length > TAG_LEN); if (bad) return `The tag "${bad}" is longer than ${TAG_LEN} characters.`;
  if ([...String(f.source)].length > SOURCE_MAX) return `The source is longer than ${SOURCE_MAX} characters.`;
  if (f.evidence.length > EVIDENCE_MAX) return `At most ${EVIDENCE_MAX} evidence items.`;
  for (const [i, x] of f.evidence.entries()) { if (!x.quote.trim()) return `Evidence ${i + 1} needs a quote, or remove it.`; if ([...x.quote].length > QUOTE_MAX) return `Evidence ${i + 1} is longer than ${QUOTE_MAX} characters.`; if ([...x.source].length > SOURCE_MAX) return `Evidence ${i + 1} has a source longer than ${SOURCE_MAX} characters.`; }
  for (const k of ['salience', 'confidence']) if (!(f[k] >= 0 && f[k] <= 1)) return `${k} is between 0 and 1.`;
  return '';
}
// The tag rule that lets the controller filter by a tag: it does not decode URLs. A tag written by an agent may break it; the page then filters in the browser.
export const tagWarning = f => { const odd = tagsOf(f.tags).filter(t => !tagSafe(t)); return odd.length ? `${odd.join(', ')} cannot be used as a server-side filter (use letters, digits, . _ : -). The page still filters by it.` : ''; };
// base is the stored entry when editing: status, superseded_by and the counters are kept as they are.
export function formToEntry(f, base = null) {
  const scope = f.scopeType === 'global' ? {type: 'global'} : {type: f.scopeType, id: f.scopeId};
  const now = new Date().toISOString();
  return {id: base?.id ?? '', title: f.title.trim(), body: f.body, kind: f.kind, scope, tags: tagsOf(f.tags), source: f.source ?? '', evidence: f.evidence.map(x => ({quote: x.quote.trim(), source: x.source ?? ''})),
    salience: Number(f.salience), confidence: Number(f.confidence), status: base?.status ?? 'active', superseded_by: base?.superseded_by ?? null, pinned: !!f.pinned,
    access_count: base?.access_count ?? 0, created_at: base?.created_at ?? now, updated_at: now, last_accessed: base?.last_accessed ?? null};
}

// The text of an entry, for a copy when the entry itself is gone.
export const entryText = f => [f.title.trim(), f.body, Array.isArray(f.tags) ? f.tags.join(', ') : f.tags, f.source, ...f.evidence.map(x => `Evidence: ${x.quote}${x.source ? ` (${x.source})` : ''}`)].filter(x => String(x ?? '').trim()).join('\n\n');
// What the newer version of an entry changed, as rows for EditConflict. The status is not a form field: a save keeps the newer one.
const FIELD_LABELS = {title: 'Title', body: 'Memory', kind: 'Kind', scope: 'Belongs to', tags: 'Tags', source: 'Source', evidence: 'Evidence', salience: 'Salience', confidence: 'Confidence', pinned: 'Pinned'};
export function newerRows(changes, before, newer, scopeName = scopeLabel) {
  const rows = [], value = {scope: () => scopeName(newer.scope), evidence: () => (newer.evidence ?? []).map(x => x.quote + (x.source ? ` (${x.source})` : '')).join('\n'),
    salience: () => percent(newer.salience), confidence: () => percent(newer.confidence), pinned: () => (newer.pinned ? 'yes' : 'no')};
  if (before.status !== newer.status) rows.push({label: 'Status', value: newer.status, kept: false, note: 'a save keeps it'});
  for (const c of changes) {
    const field = c.field.startsWith('scope') ? 'scope' : c.field, label = FIELD_LABELS[field];
    const row = rows.find(r => r.label === label);
    if (row) row.kept ||= c.kept; else rows.push({label, value: value[field]?.() ?? String(c.value ?? ''), kept: c.kept});
  }
  return rows;
}

// ---- link form ----
export const blankLink = () => ({other: '', kind: 'relates_to', direction: 'out', weight: 0.5, note: ''});
export function linkProblem(f, selfId) {
  if (!f.other) return 'Choose the other entry.'; if (f.other === selfId) return 'An entry cannot link to itself.'; if (!LINK_KINDS.includes(f.kind)) return 'Choose a link kind.';
  if (!(f.weight >= 0 && f.weight <= 1)) return 'The weight is between 0 and 1.'; if ([...f.note].length > NOTE_MAX) return `The note is longer than ${NOTE_MAX} characters.`; return '';
}
export function linkPayload(f, selfId, at = new Date().toISOString()) {
  const [from, to] = f.direction === 'in' ? [f.other, selfId] : [selfId, f.other];
  return {from, to, kind: f.kind, weight: Number(f.weight), note: f.note, created_at: at};
}
// A link is one per (from, to, kind): adding it again changes the weight and note. Say so before it happens.
export const existingLink = (edges, p) => (edges ?? []).find(e => e.from === p.from && e.to === p.to && e.kind === p.kind) ?? null;
export const linkKey = l => `${l.from}\u0000${l.to}\u0000${l.kind}`;

// ---- deterministic layout ----
// Same nodes and edges give the same positions: nodes are sorted by id, start on a fixed spiral and a fixed number of force steps run.
export const BOX_X = 132, BOX_Y = 54, PAD_X = 84, PAD_Y = 56;
export const nodeRadius = n => Math.round(11 + Math.max(0, Math.min(1, n.salience ?? 0.5)) * 9);
export function layoutGraph(nodes, edges) {
  const it = layoutSteps(nodes, edges); let r = it.next();
  while (!r.done) r = it.next();
  return r.value;
}
// The same layout as a generator: it pauses after each force step and each separation pass (a few ms at 2000 nodes), so a caller can
// spread the work over several tasks (lib/memoryLayout.js). The generator's return value is the layout; the pauses do not change it.
export function* layoutSteps(nodes, edges) {
  const list = [...(nodes ?? [])].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)), n = list.length;
  const PAD = 56;
  if (!n) return {pos: {}, width: 640, height: 320};
  const cols = Math.max(2, Math.ceil(Math.sqrt(n * 1.7)));
  let width = Math.max(640, cols * 170 + PAD), height = Math.max(380, Math.ceil(n / cols) * 150 + PAD * 2);
  const idx = new Map(list.map((x, i) => [x.id, i])), cx = width / 2, cy = height / 2;
  const px = new Float64Array(n), py = new Float64Array(n), k = Math.sqrt((width * height) / (n + 1)) * 0.6;
  const golden = 2.399963229728653, spread = Math.min(width, height) / 2 - PAD;
  for (let i = 0; i < n; i++) { const r = Math.sqrt((i + 0.5) / n) * spread, a = i * golden; px[i] = cx + Math.cos(a) * r * (width / height > 1.4 ? 1.6 : 1); py[i] = cy + Math.sin(a) * r; }
  const es = (edges ?? []).filter(e => idx.has(e.from) && idx.has(e.to) && e.from !== e.to).map(e => [idx.get(e.from), idx.get(e.to), 0.4 + (e.weight ?? 0.5), e.kind]).sort((x, y) => x[0] - y[0] || x[1] - y[1] || (x[3] < y[3] ? -1 : x[3] > y[3] ? 1 : 0));
  const steps = n <= 60 ? 260 : n <= 150 ? 140 : 70, dx = new Float64Array(n), dy = new Float64Array(n);
  for (let s = 0; s < steps; s++) {
    const t = (1 - s / steps) * k * 0.12 + 1; dx.fill(0); dy.fill(0);
    for (let i = 0; i < n; i++) for (let j = i + 1; j < n; j++) {
      let ex = px[i] - px[j], ey = py[i] - py[j], d2 = ex * ex + ey * ey;
      if (d2 < 0.01) { ex = ((i * 7 + j) % 5) - 2 || 1; ey = ((i + j * 3) % 5) - 2 || 1; d2 = ex * ex + ey * ey; }
      const d = Math.sqrt(d2), f = (k * k) / d / d; dx[i] += ex * f; dy[i] += ey * f; dx[j] -= ex * f; dy[j] -= ey * f;
    }
    for (const [a, b, w] of es) {
      const ex = px[a] - px[b], ey = py[a] - py[b], d = Math.sqrt(ex * ex + ey * ey) || 1, f = (d / k) * w * 0.9;
      dx[a] -= ex * f; dy[a] -= ey * f; dx[b] += ex * f; dy[b] += ey * f;
    }
    for (let i = 0; i < n; i++) {
      dx[i] += (cx - px[i]) * 0.04; dy[i] += (cy - py[i]) * 0.04;
      const len = Math.sqrt(dx[i] * dx[i] + dy[i] * dy[i]) || 1, m = Math.min(len, t);
      px[i] = Math.max(PAD, Math.min(width - PAD, px[i] + (dx[i] / len) * m)); py[i] = Math.max(PAD, Math.min(height - PAD, py[i] + (dy[i] / len) * m));
    }
    yield;
  }
  // Keep labels apart: two nodes may not sit closer than BOX_X sideways and BOX_Y vertically at once (a node plus its label is about that big).
  for (let pass = 0; pass < 80; pass++) {
    let moved = false;
    for (let i = 0; i < n; i++) for (let j = i + 1; j < n; j++) {
      const ex = px[j] - px[i], ey = py[j] - py[i], ox = BOX_X - Math.abs(ex), oy = BOX_Y - Math.abs(ey);
      if (ox <= 0 || oy <= 0) continue; moved = true;
      if (ox < oy) { const d = (ex === 0 ? (j % 2 ? 1 : -1) : Math.sign(ex)) * (ox / 2 + 0.5); px[i] -= d; px[j] += d; }
      else { const d = (ey === 0 ? (i % 2 ? 1 : -1) : Math.sign(ey)) * (oy / 2 + 0.5); py[i] -= d; py[j] += d; }
    }
    if (!moved) break;
    yield;
  }
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (let i = 0; i < n; i++) { x0 = Math.min(x0, px[i]); y0 = Math.min(y0, py[i]); x1 = Math.max(x1, px[i]); y1 = Math.max(y1, py[i]); }
  const w2 = Math.max(480, Math.ceil(x1 - x0 + PAD_X * 2)), h2 = Math.max(320, Math.ceil(y1 - y0 + PAD_Y * 2)), ox = (w2 - (x1 - x0)) / 2 - x0, oy = (h2 - (y1 - y0)) / 2 - y0;
  const pos = {}; list.forEach((x, i) => { pos[x.id] = {x: Math.round((px[i] + ox) * 10) / 10, y: Math.round((py[i] + oy) * 10) / 10}; });
  width = w2; height = h2;
  return {pos, width, height};
}

// Parallel edges between the same two entries are spread as arcs, so a pair linked both ways and by several kinds stays readable.
export function edgeCurves(edges) {
  const groups = new Map();
  for (const e of edges ?? []) { const key = e.from < e.to ? `${e.from}|${e.to}` : `${e.to}|${e.from}`; (groups.get(key) ?? groups.set(key, []).get(key)).push(e); }
  const out = new Map();
  for (const list of groups.values()) {
    list.sort((a, b) => (a.kind < b.kind ? -1 : a.kind > b.kind ? 1 : a.from < b.from ? -1 : 1));
    list.forEach((e, i) => { const c = list.length === 1 ? 0 : i - (list.length - 1) / 2; out.set(linkKey(e), e.from < e.to ? c : -c); });
  }
  return out;
}
export function edgeGeometry(a, b, ra, rb, curve = 0) {
  const dx = b.x - a.x, dy = b.y - a.y, d = Math.sqrt(dx * dx + dy * dy) || 1, ux = dx / d, uy = dy / d, nx = -uy, ny = ux, off = curve * 26, r1 = v => Math.round(v * 10) / 10;
  const cx = (a.x + b.x) / 2, cy = (a.y + b.y) / 2;
  // The arc peaks `off` to the side of the chord; its control point is twice that far. The arrow ends at the edge of the target node.
  const sx = a.x + ux * ra, sy = a.y + uy * ra, ex = b.x - ux * (rb + 5), ey = b.y - uy * (rb + 5);
  return {d: curve === 0 ? `M${r1(sx)} ${r1(sy)} L${r1(ex)} ${r1(ey)}` : `M${r1(sx)} ${r1(sy)} Q${r1(cx + nx * off * 2)} ${r1(cy + ny * off * 2)} ${r1(ex)} ${r1(ey)}`, mid: {x: r1(cx + nx * off), y: r1(cy + ny * off)}};
}
// Keyboard moves on the map: the nearest node roughly in the arrow's direction.
export function nearestInDirection(pos, fromId, dir) {
  const a = pos[fromId]; if (!a) return null; let best = null, score = Infinity;
  for (const [id, p] of Object.entries(pos)) {
    if (id === fromId) continue; const dx = p.x - a.x, dy = p.y - a.y;
    const along = dir === 'right' ? dx : dir === 'left' ? -dx : dir === 'down' ? dy : -dy, across = dir === 'left' || dir === 'right' ? dy : dx;
    if (along <= 1) continue; const s = along + 2 * Math.abs(across); if (s < score || (s === score && id < best)) { score = s; best = id; }
  }
  return best;
}
export const orderedIds = nodes => [...(nodes ?? [])].map(n => n.id).sort();

// ---- chain result ----
// GET /api/memory/chain/:id returns {entries, links}. With a target and a path, entries is the path in order and links[i] joins entries[i] and entries[i+1].
// Without a path (or with no target) entries is the start followed by what is in reach, and links are the links of the start among them.
export function chainView(chain, startId, targetId = '') {
  const entries = chain?.entries ?? [], links = chain?.links ?? [];
  const reached = !!targetId && entries.length > 1 && entries[0]?.id === startId && entries[entries.length - 1]?.id === targetId && links.length === entries.length - 1;
  if (reached) {
    const steps = entries.map((entry, i) => { if (i === 0) return {entry, via: null}; const l = links[i - 1]; return {entry, via: {link: l, backwards: l.from !== entries[i - 1].id}}; });
    return {mode: 'path', steps, links, ids: new Set(entries.map(e => e.id))};
  }
  return {mode: targetId ? 'no_path' : 'reach', steps: entries.map(entry => ({entry, via: null})), links, ids: new Set(entries.map(e => e.id))};
}
export const chainLinkKeys = view => new Set((view?.links ?? []).map(linkKey));

// ---- display ----
export const percent = x => `${Math.round(Math.max(0, Math.min(1, Number(x) || 0)) * 100)}%`;
export const entryLabel = (n, max = 22) => { const t = String(n?.title ?? ''); return [...t].length > max ? [...t].slice(0, max - 1).join('') + '\u2026' : t; };
export const statusTone = s => (s === 'active' ? 'ok' : s === 'superseded' ? 'warn' : s === 'retracted' ? 'bad' : 'unknown');
