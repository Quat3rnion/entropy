// Operator interactions (M7.31): question forms, rendered pages and secret requests that an agent raises and the operator answers, and requests for root. The
// controller (backend M58) stores each one as a row {id, kind: question|render|secret|root, project_id, card_id, session_id, agent, payload,
// state: pending|answered|declined|expired, answer, summary, created_at, answered_at}. These helpers build the answer bodies, the sandboxed
// page document and its message bridge, and the inbox rows. Pure: no DOM, no fetch.

export const KINDS = ['question', 'render', 'secret', 'root'];
export const STATES = ['pending', 'answered', 'declined', 'expired'];
const str = v => (typeof v === 'string' ? v : v === null || v === undefined ? '' : String(v));
const enc = encodeURIComponent;

// ---------- paths ----------
export const interactionPath = id => `/interactions/${enc(id)}`;
export const answerPath = id => `/interactions/${enc(id)}/answer`;
export const declinePath = id => `/interactions/${enc(id)}/decline`;
export const secretPath = id => `/interactions/${enc(id)}/secret`;
/** The list path. Only IDs the page read from the controller go in; state is pending or all. */
export function listPath({project = '', card = '', session = '', state = 'pending'} = {}) {
  const q = [];
  if (project) q.push(`project=${enc(project)}`);
  if (card) q.push(`card=${enc(card)}`);
  if (session) q.push(`session=${enc(session)}`);
  q.push(`state=${state === 'all' ? 'all' : 'pending'}`);
  return `/interactions?${q.join('&')}`;
}

// ---------- rows ----------
/** A row as the page uses it. Missing or unknown fields stay empty; nothing is invented. */
export function normalizeRow(r) {
  if (!r || typeof r !== 'object') return null;
  const id = str(r.id); if (!id) return null;
  return {id, kind: KINDS.includes(r.kind) ? r.kind : 'unknown', project_id: str(r.project_id), card_id: str(r.card_id), session_id: str(r.session_id), agent: str(r.agent),
    payload: r.payload && typeof r.payload === 'object' ? r.payload : {}, state: STATES.includes(r.state) ? r.state : 'pending', answer: r.answer ?? null,
    summary: str(r.summary), created_at: str(r.created_at), answered_at: str(r.answered_at)};
}
/** A live SSE frame `event: interaction` {id, kind, payload}: a pending row without the fields the frame does not carry. */
export const rowFromFrame = d => normalizeRow({...d, state: 'pending'});

/** The title of an interaction: the first question header, the render title, or the secret label. */
export function titleOf(row) {
  const p = row?.payload ?? {};
  if (row?.kind === 'question') { const q = Array.isArray(p.questions) ? p.questions[0] : null; return str(q?.header) || str(q?.question) || 'Question'; }
  if (row?.kind === 'render') return str(p.title) || 'Page';
  if (row?.kind === 'secret') return str(p.label) || 'Secret';
  if (row?.kind === 'root') return p.spec?.target?.host ? `root on ${str(p.spec.target.host)}` : 'root';
  return 'Interaction';
}
export const KIND_LABEL = {question: 'question', render: 'page', secret: 'secret', root: 'root', unknown: 'interaction'};

/** A recorded transcript entry (role "interaction"): text JSON {id, kind, title}. null when it is not one. */
export function parseEntry(text) {
  try {
    const j = JSON.parse(str(text));
    if (j && typeof j === 'object' && typeof j.id === 'string' && j.id) return {id: j.id, kind: KINDS.includes(j.kind) ? j.kind : 'unknown', title: str(j.title)};
  } catch { /* not an interaction entry */ }
  return null;
}

// ---------- questions ----------
const REC = /\s*\(Recommended\)\s*$/i;
/** {text, recommended}: the label without a trailing "(Recommended)", and whether it had one. The answer still sends the full label. */
export function optionLabel(label) { const s = str(label); return {text: s.replace(REC, '') || s, recommended: REC.test(s)}; }

/** The questions of a payload, each {question, header, options: [{label, description}], multiple}. */
export function questionsOf(payload) {
  return (Array.isArray(payload?.questions) ? payload.questions : []).map(q => ({
    question: str(q?.question), header: str(q?.header), multiple: q?.multiple === true,
    options: (Array.isArray(q?.options) ? q.options : []).map(o => ({label: str(o?.label), description: str(o?.description)})).filter(o => o.label)
  }));
}
/** The empty form for a payload: one entry per question {picked: [labels], other: false, text: ''}, and a note. */
export const emptyForm = payload => ({items: questionsOf(payload).map(q => ({picked: [], other: q.options.length === 0, text: ''})), note: ''});

/** The operator picked an option. Other is exclusive: picking it clears the labels, and picking a label clears Other. */
export function pick(form, qi, q, label, on = true) {
  const it = form.items[qi];
  if (label === null) { it.other = on; if (on) it.picked = []; return form; }
  it.other = false;
  it.picked = q.multiple ? (on ? [...new Set([...it.picked, label])] : it.picked.filter(x => x !== label)) : (on ? [label] : []);
  return form;
}

/** What is still missing, per question: '' when the question has an answer. */
export function questionProblems(payload, form) {
  return questionsOf(payload).map((q, i) => {
    const it = form?.items?.[i];
    if (!it) return 'Answer this question.';
    if (it.other) return str(it.text).trim() ? '' : (q.options.length ? 'Type your answer, or choose an option.' : 'Type your answer.');
    if (!it.picked.length) return q.multiple ? 'Choose at least one option, or answer in your own words.' : 'Choose an option, or answer in your own words.';
    if (it.picked.length > 1 && !q.multiple) return 'Choose one option.';
    if (it.picked.some(l => !q.options.some(o => o.label === l))) return 'An option is not in this question.';
    return '';
  });
}
/** The body of POST .../answer for a question: {answer: {answers: [labels | text], note?}}. null while a question has no answer. */
export function questionAnswer(payload, form) {
  if (questionProblems(payload, form).some(Boolean)) return null;
  const answers = form.items.map(it => (it.other ? str(it.text).trim() : [...it.picked]));
  const note = str(form.note).trim();
  return {answer: note ? {answers, note} : {answers}};
}
/** Answers as the operator reads them: [{header, question, text}]. text is labels joined, or the free text. */
export function answeredView(payload, answer) {
  const qs = questionsOf(payload), list = Array.isArray(answer?.answers) ? answer.answers : [];
  return qs.map((q, i) => {
    const a = list[i];
    return {header: q.header, question: q.question, text: Array.isArray(a) ? a.map(x => optionLabel(x).text).join(', ') : str(a), free: typeof a === 'string'};
  });
}

// ---------- rendered pages ----------
/** The iframe sandbox: scripts only. No same origin, top navigation, forms or popups. */
export const SANDBOX = 'allow-scripts';
export const CSP = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'none'; frame-src 'none'; form-action 'none'";
/**
 * A sandbox and a CSP inside the page do not stop a frame from opening another address: only the policy of the panel document does. The
 * controller sends it as a header. This adds it for each other server of the panel too, before the first frame loads. srcdoc still loads.
 */
export const FRAME_POLICY = "frame-src 'none'";
export function blockFrameNavigation(doc = document) {
  if (doc.querySelector('meta[data-frame-policy]')) return;
  const meta = doc.createElement('meta');
  meta.httpEquiv = 'Content-Security-Policy'; meta.content = FRAME_POLICY; meta.dataset.framePolicy = '';
  doc.head.append(meta);
}
/** A script for a framed page: it reports to the panel that the page started, and that this same page finished its load. */
export const loadProbe = channel => `(function () {
  function say(type) { try { parent.postMessage({type: type, channel: ${JSON.stringify(str(channel))}}, '*'); } catch (e) { /* the panel is gone */ } }
  addEventListener('load', function () { say('frame-loaded'); });
  say('frame-start');
})();`;
/** How long the report of a finished load can come after the load event of the frame. */
export const LOAD_GRACE = 1000;
/**
 * Finds a frame that navigated away from the page the panel gave it. `win` is the frame's window; a frame that moved in the document has a new
 * window and loads its own page again.
 * - reloaded(win), on each load event: this window already loaded a page.
 * - replaced(win), LOAD_GRACE after a load event: the page started, but another document finished the load. Where the probe cannot run (a
 *   shell that blocks inline scripts) nothing is known, and the page stays.
 * - silent(win), at the same time: the page reported nothing, so this app does not run the scripts of a page (the Linux desktop app).
 */
export function frameWatch(channel) {
  let seen = null;
  const reports = new WeakMap();
  return {
    message(ev, win) {
      if (win && ev.source === win && ev.data?.channel === channel && ['frame-start', 'frame-loaded'].includes(ev.data.type)) reports.set(win, ev.data.type);
    },
    reloaded(win) { if (win && win === seen) return true; seen = win; return false; },
    replaced: win => !!win && reports.get(win) === 'frame-start',
    silent: win => !!win && !reports.has(win)
  };
}
/** The theme tokens a page may use, as CSS variables of the same name. */
export const THEME_TOKENS = ['--bg', '--surface', '--surface-2', '--line', '--line-soft', '--line-strong', '--text', '--text-2', '--muted', '--accent', '--accent-text', '--accent-soft', '--focus',
  '--ok', '--warn', '--bad', '--info', '--ok-bg', '--warn-bg', '--crit-bg', '--info-bg', '--chart-1', '--chart-2', '--chart-3', '--chart-4', '--chart-5', '--chart-6',
  '--font-sans', '--font-mono', '--r-sm', '--r-md', '--r-tile', '--fs-sm', '--fs-md'];
const SAFE_VALUE = /^[#(),.%\w\s'"+-]*$/;
/** A CSS block of the theme tokens. Names and values that are not plain tokens are dropped, so nothing can close the style element. */
export function themeCss(tokens) {
  const lines = [];
  for (const [k, v] of Object.entries(tokens ?? {})) {
    const val = str(v).trim();
    if (/^--[a-z0-9-]{1,40}$/.test(k) && val && val.length <= 200 && SAFE_VALUE.test(val) && !/[<>{};]/.test(val)) lines.push(`${k}: ${val};`);
  }
  return `:root { ${lines.join(' ')} }`;
}
/** The id of the style element with the theme tokens, which a theme message replaces in place. */
export const THEME_STYLE_ID = 'entropy-theme';
const MAX_THEME_CSS = 20000;
/** The message that restyles a loaded page with new theme tokens: {type: 'theme', channel, css}. css is themeCss, so it is filtered. */
export const themeMessage = (channel, tokens) => ({type: 'theme', channel: str(channel), css: themeCss(tokens)});
/** The bridge script. channel is a random string the parent checks on every message; canSubmit is false for a display-only page. */
export function bridgeScript(channel, canSubmit) {
  return `(function () {
  var C = ${JSON.stringify(str(channel))}, can = ${canSubmit ? 'true' : 'false'}, last = -1;
  function post(m) { m.channel = C; try { parent.postMessage(m, '*'); } catch (e) { /* data that cannot be cloned is not sent */ } }
  function size() { var h = Math.ceil(document.documentElement.scrollHeight || 0); if (h !== last) { last = h; post({type: 'height', height: h}); } }
  window.entropy = Object.freeze({
    canSubmit: can,
    submit: function (data, summary) {
      if (!can) return false;
      var d; try { d = JSON.parse(JSON.stringify(data === undefined ? null : data)); } catch (e) { return false; }
      post({type: 'submit', data: d, summary: typeof summary === 'string' ? summary.slice(0, 500) : ''}); return true;
    }
  });
  window.openchamber = window.entropy;
  // 5.07: the parent sends new theme tokens in place, so a theme change never reloads the page or loses what the operator typed. Only from
  // the parent window, with this channel, and only a plain :root block of tokens (the parent filters them with themeCss).
  addEventListener('message', function (e) {
    var d = e && e.data;
    if (!e || e.source !== parent || !d || typeof d !== 'object' || d.channel !== C || d.type !== 'theme') return;
    if (typeof d.css !== 'string' || d.css.length > ${MAX_THEME_CSS} || !/^:root \\{ [^<>{}]*\\}$/.test(d.css)) return;
    var s = document.getElementById(${JSON.stringify(THEME_STYLE_ID)}); if (s) s.textContent = d.css;
  });
  // The panel stops every navigation of this frame and then removes the page. So a link does not navigate: an in-page link scrolls, and
  // another link does nothing. The answers that the operator typed stay.
  addEventListener('click', function (e) {
    var a = e.target && e.target.closest && e.target.closest('a[href]'), h = a ? a.getAttribute('href').trim() : '';
    if (!a || /^javascript:/i.test(h)) return;
    e.preventDefault();
    if (h.charAt(0) !== '#') return;
    var id = h.slice(1); try { id = decodeURIComponent(id); } catch (x) { /* use it as written */ }
    var t = document.getElementById(id); if (t) t.scrollIntoView();
  });
  addEventListener('load', size);
  addEventListener('DOMContentLoaded', size);
  if (typeof ResizeObserver === 'function') new ResizeObserver(size).observe(document.documentElement);
  setTimeout(size, 50);
})();
${loadProbe(channel)}`;
}
/**
 * The srcdoc of a sandboxed page: the CSP meta first, then the theme tokens and a base style, the bridge, and the agent's HTML. A CSP meta
 * the page adds can only narrow this policy. A script end tag in the bridge cannot occur (the channel is JSON, quotes escaped).
 */
export function buildSrcdoc(html, {channel = '', canSubmit = false, tokens = {}, mode = ''} = {}) {
  const scheme = mode === 'dark' || mode === 'light' ? mode : 'light dark';
  const head = [
    '<!doctype html><html><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="${CSP}">`,
    '<meta name="viewport" content="width=device-width, initial-scale=1">',
    `<style id="${THEME_STYLE_ID}">${themeCss(tokens)}</style><style>html { color-scheme: ${scheme}; } body { margin: 0; padding: 12px; background: var(--surface, transparent); color: var(--text, inherit); font: 14px/1.5 var(--font-sans, system-ui, sans-serif); overflow-wrap: anywhere; } img, svg, video, canvas { max-width: 100%; height: auto; }</style>`,
    `<script>${bridgeScript(channel, canSubmit).replace(/<\//g, '<\\/')}</script>`,
    '</head><body>'
  ].join('');
  return `${head}${str(html)}</body></html>`;
}
export const MAX_FRAME = 1600, MIN_FRAME = 80;
/**
 * Validate one message from a page. Accepted only from the frame's own window and with its channel. Returns {type: 'height', height} with
 * the height clamped to [MIN_FRAME, MAX_FRAME], {type: 'submit', data, summary} only while the row is pending and answerable, or null.
 */
export function bridgeMessage(ev, {source, channel, pending = false, canSubmit = false} = {}) {
  if (!ev || !source || ev.source !== source) return null;
  const d = ev.data;
  if (!d || typeof d !== 'object' || d.channel !== channel || !channel) return null;
  if (d.type === 'height') {
    const h = d.height;
    if (typeof h !== 'number' || !Number.isFinite(h) || h < 0 || h > 1e6) return null;
    return {type: 'height', height: Math.max(MIN_FRAME, Math.min(MAX_FRAME, Math.ceil(h)))};
  }
  if (d.type === 'submit') {
    if (!pending || !canSubmit) return null;
    let size = 0; try { size = JSON.stringify(d.data ?? null).length; } catch { return null; }
    if (size > 200000) return null;
    return {type: 'submit', data: d.data ?? null, summary: typeof d.summary === 'string' ? d.summary.slice(0, 500) : ''};
  }
  return null;
}
/** await of a render payload: now | later | none. */
export const awaitOf = payload => (['now', 'later', 'none'].includes(payload?.await) ? payload.await : 'none');
/** The answer body of a Button in a render ui program: {answer: {button, value?, values}, summary}. */
export function renderAnswer(label, value, values) {
  const answer = {button: str(label)};
  if (value !== null && value !== undefined) answer.value = value;
  answer.values = values ?? {};
  return {answer, summary: str(label)};
}

// ---------- inbox ----------
/**
 * Pending interactions as inbox rows, newest first: {id, kind, title, agent, at, card: {id, title} | null, session: {id, label} | null,
 * target: 'card' | 'session' | 'chat'}. Names come from the loaded cards and sessions; an ID with no loaded name keeps the ID only.
 */
export function inboxRows(rows, {cards = [], sessions = []} = {}) {
  return (Array.isArray(rows) ? rows : []).map(normalizeRow).filter(r => r && r.state === 'pending')
    .sort((a, b) => b.created_at.localeCompare(a.created_at))
    .map(r => {
      const c = r.card_id ? (cards.find(x => x.id === r.card_id) ?? null) : null, s = r.session_id ? (sessions.find(x => x.id === r.session_id) ?? null) : null;
      return {id: r.id, kind: r.kind, title: titleOf(r), agent: r.agent, at: r.created_at,
        card: r.card_id ? {id: r.card_id, title: str(c?.title)} : null, session: r.session_id ? {id: r.session_id, label: str(s?.title || s?.goal || s?.agent)} : null,
        target: r.card_id ? 'card' : r.session_id ? 'session' : 'chat'};
    });
}
/** The count shown on the badge: pending rows only. */
export const pendingCount = rows => (Array.isArray(rows) ? rows.filter(r => (r?.state ?? 'pending') === 'pending').length : 0);
