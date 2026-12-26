// Tool calls as people read them (M7.28). One formatter for the chat stream, recorded chat sessions, card run transcripts and the Sessions view.
// A recorded tool entry is JSON {name, arguments, output}; older controllers stored the bare output text. A row shows a one-line summary built from
// the arguments, a formatted view of the output when expanded, and the exact data only when the operator asks for it (Raw). Pure: no DOM.
import {splitPatch, diffKind} from './git.js';
import {parseEntry as parseInteraction} from './interactions.js';
import {shotId, attachmentId, attachmentSrc, screenshotSrc, foldAttachments} from './images.js';
import {parseSubagentEntry} from './subagents.js';
import {parseMessageEntry, parseChildCard, pairMessages} from './messages.js';
import {repoMapOf} from './repo-map.js';
import {toolJsonFragment, toolRecord} from './tool-text.js';
import {redactText} from './format.js';
import {toolView as resourceToolView, toolSummaryOf as resourceSummary} from './resources.js';

const str = v => (typeof v === 'string' ? v : v === null || v === undefined ? '' : JSON.stringify(v));
const oneLine = (s, max = 120) => { const t = String(s ?? '').replace(/\s+/g, ' ').trim(); return t.length > max ? t.slice(0, max - 1) + '\u2026' : t; };
const shortCard = id => String(id ?? '').replace(/^card-/, '').slice(0, 8);
const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;
const lineCount = s => (s ? String(s).replace(/\n$/, '').split('\n').length : 0);
// JSON.parse rounds integers above 2^53; such text is never reformatted.
const bigInts = s => /(?<![\w.])-?\d{16,}(?![\w.])/.test(s);

/** Parse arguments that may arrive as a JSON string. Anything that is not JSON stays as it came. */
export function parseArgs(a) {
  if (typeof a !== 'string') return a ?? null;
  const s = a.trim(); if (!/^[{[]/.test(s)) return a;
  try { return JSON.parse(s); } catch { return a; }
}

/** A transcript entry with role "tool": {name, args, output, legacy, raw}. Legacy plain text and malformed JSON become output of an unknown tool. */
export function parseToolEntry(text) {
  const raw = String(text ?? ''), s = raw.trim();
  if (s.startsWith('{')) {
    try {
      const j = JSON.parse(s);
      if (j && typeof j === 'object' && !Array.isArray(j) && typeof j.name === 'string' && ('output' in j || 'arguments' in j)) {
        const wait = j.resource_wait && typeof j.resource_wait === 'object' && !Array.isArray(j.resource_wait) ? {resourceWait: j.resource_wait} : {};
        return {name: j.name || '', args: parseArgs(j.arguments), output: str(j.output), legacy: false, raw, ...wait};
      }
    } catch { /* not a structured entry */ }
  }
  return {name: '', args: null, output: raw, legacy: true, raw};
}

export function parseApproval(text) {
  const a = jsonOf(text);
  if (typeof a?.request_id !== 'string' || typeof a.name !== 'string') return null;
  return {kind: 'approval', id: a.request_id, requestId: a.request_id, name: a.name,
    args: parseArgs(a.arguments), decision: a.state, remembered: a.remembered === true, transcriptSession: a.transcript_session,
    resources: Array.isArray(a.resources) ? a.resources : [], options: Array.isArray(a.remember_options) ? a.remember_options : []};
}

/** True when a tool's output reports an error (the controller starts those with "error:"). */
export const isErrorOutput = s => /^\s*error:/i.test(String(s ?? ''));

/** running | done | error | denied | awaiting | stopped | no_result, from a stream state (pending, done, error, stopped, no_result) and the output. */
export function toolStatus(state, output) {
  const o = String(output ?? '');
  if (state === 'pending' || state === 'running') return 'running';
  if (state === 'stopped' || state === 'no_result') return state;
  if (/\bawaits operator approval\b/.test(o)) return 'awaiting';
  if (/\b(was|is) denied (by the operator|for agent)\b/.test(o)) return 'denied';
  if (state === 'error' || isErrorOutput(o)) return 'error';
  return 'done';
}
export const STATUS_LABEL = {running: 'running', done: 'done', error: 'error', denied: 'denied', awaiting: 'awaiting approval', stopped: 'stopped', no_result: 'no result'};
export const STATUS_TONE = {running: 'info', done: 'ok', error: 'bad', denied: 'warn', awaiting: 'warn', stopped: 'unknown', no_result: 'unknown'};

const ACTION = v => { const s = String(v ?? ''); return s ? s[0].toUpperCase() + s.slice(1) : ''; };
const lines = (offset, limit) => {
  const o = Number.isFinite(+offset) && offset !== null && offset !== undefined ? Math.max(0, Math.trunc(+offset)) : null;
  const l = Number.isFinite(+limit) && limit !== null && limit !== undefined ? Math.max(1, Math.trunc(+limit)) : null;
  if (o === null && l === null) return '';
  if (l === null) return `from line ${o + 1}`;
  return `lines ${(o ?? 0) + 1}\u2013${(o ?? 0) + l}`;
};

/**
 * A one-line summary: {verb, target, mono, quote, extra}. verb is plain text, target is the object (a path, a pattern, a command), extra is a
 * short qualifier. opts.cardTitle(id) names a card for board_inspect.
 */
export function toolSummary(name, args, opts = {}) {
  const a = args && typeof args === 'object' && !Array.isArray(args) ? args : {};
  const s = k => (typeof a[k] === 'string' ? a[k] : a[k] === undefined || a[k] === null ? '' : str(a[k]));
  const S = (verb, target = '', extra = '', more = {}) => ({verb, target: oneLine(target, more.max ?? 120), mono: !!target && more.mono !== false, quote: !!more.quote, extra});
  switch (name) {
    case 'read': return S('Read', s('path'), lines(a.offset, a.limit));
    case 'glob': return S('Find files', s('pattern'));
    case 'grep': return S('Search', s('pattern'), [a.glob ? `in ${s('glob')}` : '', a.mode && a.mode !== 'content' ? s('mode').replace(/_/g, ' ') : ''].filter(Boolean).join(', '), {quote: true});
    case 'symbol_navigation': return S('Find definitions', s('pattern'), '', {quote: true});
    case 'repo_map': return S('Read repository map', [...(Array.isArray(a.focus_paths) ? a.focus_paths : []),
      ...(Array.isArray(a.focus_symbols) ? a.focus_symbols : [])].filter(v => typeof v === 'string').join(', '),
      a.budget != null ? `budget ${s('budget')} tokens` : '');
    case 'diagnostics': return a.path ? S('Diagnostics for', s('path')) : S('Workspace diagnostics', s('command'));
    case 'attributed_edit': case 'edit': case 'multiedit': {
      const extra = typeof a.after === 'string' ? `whole file, ${plural(lineCount(a.after), 'line')}` : a.replace_all ? 'every occurrence' : (typeof a.old_string === 'string' || typeof a.new_string === 'string') ? `\u2212${lineCount(a.old_string)} +${lineCount(a.new_string)} lines` : '';
      return S('Edit', s('path') || s('file_path'), extra);
    }
    case 'write': return S('Write', s('path') || s('file_path'), typeof a.content === 'string' ? plural(lineCount(a.content), 'line') : '');
    case 'managed_shell': case 'shell': case 'bash': return S('Run', s('command'), a.timeout ? `timeout ${s('timeout')}s` : '');
    case 'tests': case 'run_tests': return a.command ? S('Run tests', s('command')) : S('Run tests', '', 'default command');
    case 'git_status': return S('Git status');
    case 'git_diff': return S('Git diff');
    case 'forge_status': return S('Read status of', /^\d+$/.test(s('pr')) ? `PR #${s('pr')}` : s('pr'));
    case 'forge_wait': return S('Wait on', /^\d+$/.test(s('pr')) ? `PR #${s('pr')}` : s('pr'), s('for') === 'either' ? 'checks or merge' : s('for'));
    case 'web_lookup': return S('Look up', s('query'), '', {mono: false, quote: true});
    case 'web_search': return S('Search the web:', s('query'), '', {mono: false});
    case 'provider_web_search': return S('Search the web:', s('query'), 'grounded by a provider', {mono: false});
    case 'web_fetch': case 'fetch': return S('Fetch', s('url'));
    case 'ask_operator': return S('Ask the operator:', s('prompt'), '', {mono: false, max: 100});
    // M7.31: operator interactions and the controller's browser.
    case 'question': {
      const qs = Array.isArray(a.questions) ? a.questions : [];
      return S('Ask the operator:', String(qs[0]?.question ?? qs[0]?.header ?? ''), qs.length > 1 ? `${plural(qs.length, 'question')}` : '', {mono: false, max: 100});
    }
    case 'render': return S(a.await === 'none' ? 'Show a page:' : 'Show a page and ask:', s('title'), a.ui ? 'openui-lang' : a.html ? 'HTML' : '', {mono: false});
    case 'secret_request': return S('Ask for a secret:', s('label'), a.env ? `as ${s('env')}` : '', {mono: false});
    case 'root_request': return S('Ask for root:', s('target'), '', {mono: false});
    case 'notify': return S('Notify the operator:', s('title'), a.level && a.level !== 'info' ? s('level') : '', {mono: false});
    case 'browser': {
      const act = s('action');
      if (act === 'open') return S('Open in the browser', s('url'));
      if (act === 'screenshot') return S('Take a screenshot of the page');
      if (act === 'read') return S('Read the page', '', a.offset ? `from character ${s('offset')}` : '');
      if (act === 'click') return S('Click', s('selector'));
      if (act === 'type') return S('Type into', s('selector'));
      if (act === 'close') return S('Close the browser');
      return S('Browser', act);
    }
    case 'board_inspect': {
      const id = s('card_id').trim();
      if (!id) return S('List cards');
      const title = opts.cardTitle?.(id);
      return S('Inspect card', title || shortCard(id), '', {mono: !title});
    }
    case 'session_recover': return S('Check recovery');
    case 'resource_acquire': case 'resource_wait': case 'resource_release': case 'resource_status': case 'resource_run': {
      const [verb, target, extra] = resourceSummary(name, a); return S(verb, target, extra);
    }
    case 'agent_create': {
      if (a.scope === 'global') return S('Create global agent', s('name'), 'available to every project');
      if (a.scope === 'project') return S('Create project agent', s('name'), 'this project only');
      return S('Create agent', s('name'), 'scope not reported');
    }
    case 'agent_edit': return S('Edit agent', s('name'), s('scope'));
    case 'agent_delete': return S('Delete agent', s('name'), s('scope'));
    case 'board_move_card': return S('Move card', opts.cardTitle?.(s('card_id')) || s('card_id'), s('status'));
    case 'board_ready_card': return S('Ready card', opts.cardTitle?.(s('card_id')) || s('card_id'));
    case 'board_archive_card': return S('Archive card', opts.cardTitle?.(s('card_id')) || s('card_id'));
    case 'agent_message': return S('Message workers', '', a.tool && typeof a.tool === 'object' ? String(a.tool.action ?? a.tool.kind ?? '') : '');
    case 'memory': {
      const ops = Array.isArray(a.operations) ? a.operations : [];
      const kinds = [...new Set(ops.map(o => String(o?.op ?? o?.action ?? o?.kind ?? '')).filter(Boolean))];
      return S('Update memory', s('target'), ops.length ? `${plural(ops.length, 'operation')}${kinds.length ? ` (${kinds.join(', ')})` : ''}` : '', {mono: false});
    }
    case 'dream': return S(a.apply === true ? 'Consolidate memory' : 'Preview memory consolidation', s('scope'), a.limit ? `limit ${s('limit')}` : '', {mono: false});
    case 'skill_manage': return S(`${ACTION(a.action) || 'Change'} skill`, s('name'));
    case 'skills_list': return S('List skills');
    case 'skill_view': return S('Read skill', s('name'), a.scope ? `scope ${s('scope')}` : '');
    case 'schedule': {
      const act = s('action');
      if (act === 'list') return S('List schedules');
      return S(`${ACTION(act) || 'Change'} schedule`, a.id ? shortCard(s('id')) : '');
    }
    case 'mcp': return s('action') === 'call' ? S('Call MCP tool', [s('server'), s('tool')].filter(Boolean).join(' / ')) : S('List MCP tools', s('server'));
    case 'provider_image_generate': return S('Generate an image:', s('prompt'), '', {mono: false, max: 100});
    case 'provider_image_edit': return S('Edit image', s('image_path'), oneLine(s('prompt'), 60));
    case 'ast': {
      const act = s('action'), extra = [a.lang ? s('lang') : '', a.glob ? `in ${s('glob')}` : ''].filter(Boolean).join(', ');
      return S(act === 'rewrite' ? (a.apply === true ? 'Apply rewrite' : 'Preview rewrite') : 'Structural search', s('pattern'), extra);
    }
    default: {
      const pairs = Object.entries(a).slice(0, 3).map(([k, v]) => `${k}: ${oneLine(typeof v === 'string' ? v : str(v), 40)}`);
      const more = Object.keys(a).length > 3 ? `, +${Object.keys(a).length - 3} more` : '';
      return {verb: name || 'Tool call', target: '', mono: false, quote: false, extra: pairs.join(', ') + more, unknown: true};
    }
  }
}

/** The summary as one line of text (labels, tests). */
export function summaryText(sum) {
  if (!sum) return '';
  const t = sum.target ? (sum.quote ? `'${sum.target}'` : sum.target) : '';
  return [sum.verb, t, sum.extra && (sum.unknown || !t || /^in /.test(sum.extra) ? sum.extra : `(${sum.extra})`)].filter(Boolean).join(' ');
}

const EXT = {rs: 'rust', js: 'javascript', mjs: 'javascript', cjs: 'javascript', ts: 'typescript', tsx: 'tsx', jsx: 'jsx', svelte: 'svelte', py: 'python', go: 'go', rb: 'ruby', java: 'java',
  c: 'c', h: 'c', cpp: 'cpp', hpp: 'cpp', cs: 'csharp', sh: 'shell', bash: 'shell', zsh: 'shell', json: 'json', toml: 'toml', yaml: 'yaml', yml: 'yaml', md: 'markdown', html: 'html',
  css: 'css', scss: 'scss', sql: 'sql', lua: 'lua', xml: 'xml', txt: 'text', lock: 'text', dockerfile: 'dockerfile', kt: 'kotlin', swift: 'swift', php: 'php', vue: 'vue'};
/** A language name guessed from a file name, or '' when unknown. */
export function langOf(path) {
  const base = String(path ?? '').split('/').pop().toLowerCase();
  if (base === 'dockerfile' || base === 'makefile') return base;
  const m = /\.([a-z0-9]+)$/.exec(base); return m ? EXT[m[1]] ?? '' : '';
}

/** Pretty JSON when the text is JSON and reformatting changes no number; otherwise null. */
export function prettyJson(text) {
  const s = String(text ?? '').trim(); if (!/^[{[]/.test(s) || bigInts(s)) return null;
  try { return JSON.stringify(JSON.parse(s), null, 2); } catch { return null; }
}

const textView = (output, extra = {}) => ({kind: 'text', lines: String(output ?? '').replace(/\n$/, '').split('\n'), ...extra});

// ---- Families (M7.34) ----
// Every builtin belongs to one family. A family gives the row its icon and its accent colour (a --chart-N token, so it follows the theme);
// the status keeps the left bar and the status badge. DESIGN.md "Tool call families" lists the same table.
export const FAMILIES = {
  files: {label: 'Files', accent: 'chart-2', icon: 'file'},
  changes: {label: 'Changes', accent: 'chart-3', icon: 'edit'},
  exec: {label: 'Execution', accent: 'chart-4', icon: 'term'},
  git: {label: 'Git', accent: 'chart-5', icon: 'branch'},
  forge: {label: 'Forge', accent: 'chart-5', icon: 'forge'},
  web: {label: 'Web', accent: 'chart-1', icon: 'globe'},
  browser: {label: 'Browser', accent: 'chart-1', icon: 'window'},
  work: {label: 'Board and work', accent: 'chart-2', icon: 'board'},
  knowledge: {label: 'Knowledge', accent: 'chart-5', icon: 'book'},
  ask: {label: 'Interaction', accent: 'chart-4', icon: 'ask'},
  mcp: {label: 'MCP', accent: 'chart-6', icon: 'plug'},
  image: {label: 'Images', accent: 'chart-3', icon: 'image'},
  other: {label: 'Tool', accent: '', icon: 'tool'},
};
const FAMILY_OF = {
  read: 'files', glob: 'files', grep: 'files', symbol_navigation: 'files', repo_map: 'files', ast: 'files', diagnostics: 'files',
  attributed_edit: 'changes', edit: 'changes', multiedit: 'changes', write: 'changes',
  managed_shell: 'exec', shell: 'exec', bash: 'exec', tests: 'exec', run_tests: 'exec', terminal: 'exec',
  resource_acquire: 'exec', resource_wait: 'exec', resource_release: 'exec', resource_status: 'exec', resource_run: 'exec',
  git_status: 'git', git_diff: 'git',
  forge_status: 'forge', forge_wait: 'forge',
  web_search: 'web', provider_web_search: 'web', web_lookup: 'web', web_fetch: 'web', fetch: 'web',
  browser: 'browser',
  board_inspect: 'work', schedule: 'work', session_recover: 'work', agent_message: 'work', task: 'work',
  memory: 'knowledge', dream: 'knowledge', skill_view: 'knowledge', skills_list: 'knowledge', skill_manage: 'knowledge',
  question: 'ask', ask_operator: 'ask', render: 'ask', secret_request: 'ask', root_request: 'ask', notify: 'ask',
  mcp: 'mcp', provider_image_generate: 'image', provider_image_edit: 'image',
};
/** The family of a tool: {key, label, accent, icon}. Unknown tools are "other" (no accent). */
export const familyOf = name => { const key = FAMILY_OF[name] ?? 'other'; return {key, ...FAMILIES[key]}; };

/** Terminal colour codes (vitest and others print them) removed for display. Raw keeps them. */
// eslint-disable-next-line no-control-regex
export const stripAnsi = s => String(s ?? '').replace(/\u001b\[[0-9;?]*[ -/]*[@-~]/g, '').replace(/\u001b\][^\u0007]*\u0007/g, '');
const jsonOf = s => { const t = String(s ?? '').trim(); if (!/^[{[]/.test(t)) return undefined; try { return JSON.parse(t); } catch { return undefined; } };
const hostOf = u => { try { const x = new URL(u); return /^https?:$/.test(x.protocol) ? x.host : ''; } catch { return ''; } };
/** An http(s) address that may be linked, or ''. */
export const safeHref = u => (hostOf(u) ? String(u) : '');
// "unconfined: <reason>" is the controller's notice that a command ran without the sandbox (Sandbox::notice, tools.rs).
const unconfinedOf = s => { const m = /^unconfined: (.*)\n/.exec(String(s ?? '')); return m ? {reason: m[1], rest: String(s).slice(m[0].length)} : {reason: '', rest: String(s ?? '')}; };

/** grep and ast search output "path:line:text" (and "--" between context groups) grouped by file; hits that match the pattern carry parts. */
export function matchView(output, {pattern = '', caseSensitive = true, mode = 'content'} = {}) {
  const ls = String(output ?? '').replace(/\n$/, '').split('\n'), notes = [];
  if (mode === 'files_with_matches' || mode === 'count') {
    const counts = new Map();
    for (const l of ls) {
      if (!l.trim()) continue;
      const stop = /^\[stopped at .*\]$/.exec(l); if (stop) { notes.push(l.slice(1, -1)); continue; }
      const m = mode === 'count' ? /^(.+):(\d+)$/.exec(l) : null;
      if (m) counts.set(m[1], (counts.get(m[1]) ?? 0) + Number(m[2])); else counts.set(l, (counts.get(l) ?? 0) + 1);
    }
    const files = [...counts].map(([path, n]) => ({path, n}));
    return {kind: 'files', groups: groupByDir(files), total: files.length, unit: mode === 'count' ? 'occurrence' : 'match', notes};
  }
  let re = null;
  try { if (pattern) re = new RegExp(pattern, caseSensitive ? 'g' : 'gi'); } catch { re = null; }
  const files = [], byPath = new Map(); let hits = 0, other = [], rowMatch;
  for (const l of ls) {
    if (l === '[grep row: match]' || l === '[grep row: context]') { rowMatch = l === '[grep row: match]'; continue; }
    if (l === '--') { const last = files.at(-1); if (last) last.hits.push({gap: true}); continue; }
    const stop = /^\[stopped at .*\]$/.exec(l); if (stop) { notes.push(l.slice(1, -1)); continue; }
    const m = /^(.+?):(\d+):(.*)$/.exec(l);
    if (!m) { if (l.trim()) other.push(l); continue; }
    let f = byPath.get(m[1]); if (!f) { f = {path: m[1], hits: [], n: 0}; byPath.set(m[1], f); files.push(f); }
    const parts = highlight(m[3], rowMatch === false ? null : re), match = rowMatch ?? (!re || parts.some(p => p.hit));
    rowMatch = undefined;
    if (match) { f.n++; hits++; }
    f.hits.push({n: Number(m[2]), t: m[3], match, parts});
  }
  for (const f of files) while (f.hits.at(-1)?.gap) f.hits.pop();
  if (!files.length) return null;
  return {kind: 'matches', files, hits, notes: [...other, ...notes]};
}
function highlight(text, re) {
  if (!re) return [{t: text, hit: false}];
  const out = []; let at = 0; re.lastIndex = 0; let m, guard = 0;
  while ((m = re.exec(text)) && guard++ < 200) {
    if (m[0] === '') { re.lastIndex++; continue; }
    if (m.index > at) out.push({t: text.slice(at, m.index), hit: false});
    out.push({t: m[0], hit: true}); at = m.index + m[0].length;
  }
  if (at < text.length) out.push({t: text.slice(at), hit: false});
  return out.length ? out : [{t: text, hit: false}];
}
/** Paths grouped by folder, folders sorted, for glob and file lists. */
export function groupByDir(files) {
  const map = new Map();
  for (const f of files) { const p = String(f.path), i = p.lastIndexOf('/'); const dir = i >= 0 ? p.slice(0, i) : ''; (map.get(dir) ?? map.set(dir, []).get(dir)).push({...f, name: i >= 0 ? p.slice(i + 1) : p}); }
  return [...map].sort(([a], [b]) => a.localeCompare(b)).map(([dir, list]) => ({dir, files: list}));
}

/** symbol_navigation "path:line:signature" as definitions with their kind (fn, struct, class...). */
export function symbolView(output) {
  const items = [], notes = [];
  for (const l of String(output ?? '').replace(/\n$/, '').split('\n')) {
    const m = /^(.+?):(\d+):(.*)$/.exec(l);
    if (!m) { if (l.trim()) notes.push(l.replace(/^\[|\]$/g, '')); continue; }
    const k = /^(?:pub(?:\([^)]*\))?\s+)?(fn|struct|enum|trait|impl|type|const|def|class)\b/.exec(m[3].trim());
    items.push({path: m[1], n: Number(m[2]), sig: m[3].trim(), what: k ? k[1] : ''});
  }
  return items.length ? {kind: 'symbols', items, notes} : null;
}

const SEV = ['error', 'warning', 'info', 'hint'];
const sevOf = s => (/^err/i.test(s) ? 'error' : /^warn/i.test(s) ? 'warning' : /^hint|^help/i.test(s) ? 'hint' : 'info');
/**
 * diagnostics: the LSP report ("diagnostics for P via S: status: X" then "L:C:severity [source] message", 0-based positions, continuation
 * lines are detail) or cargo check text ("warning: msg" / "error[E0308]: msg" then "--> path:line:col"). Grouped by severity, errors first.
 */
export function diagnosticsView(output, args = {}) {
  const {reason, rest} = unconfinedOf(output);
  const ls = stripAnsi(rest).replace(/\n+$/, '').split('\n'), items = [], notes = reason ? [`Ran without the sandbox: ${reason}`] : [];
  let head = '';
  const lsp = /^diagnostics for (.+) via (.+): status: (.+)$/.exec(ls[0] ?? '');
  if (lsp) {
    head = `${lsp[2]} on ${lsp[1]}, status ${lsp[3]}`; let cur = null;
    for (const l of ls.slice(1)) {
      const m = /^(\d+):(\d+):(\w+) \[([^\]]*)\] (.*)$/.exec(l);
      if (m) { cur = {path: lsp[1], n: Number(m[1]) + 1, col: Number(m[2]) + 1, severity: sevOf(m[3]), source: m[4], message: m[5], detail: ''}; items.push(cur); continue; }
      if (/^no diagnostics reported$/.test(l)) { cur = null; continue; }
      if (cur) cur.detail += (cur.detail ? '\n' : '') + l; else if (l.trim()) notes.push(l.replace(/^\[|\]$/g, ''));
    }
  } else {
    let cur = null, block = [];
    const flush = () => { if (cur) { cur.detail = block.join('\n').replace(/\s+$/, ''); items.push(cur); } else if (block.length) notes.push(...block.filter(x => x.trim())); cur = null; block = []; };
    for (const l of ls) {
      const h = /^(error|warning|note|help)(\[[A-Z]?\d+\])?: (.*)$/.exec(l);
      if (h) { flush(); cur = {path: '', n: null, col: null, severity: sevOf(h[1]), source: h[2] ? h[2].slice(1, -1) : '', message: h[3], detail: '', loose: true, head: l}; continue; }
      const at = /^\s*--> (.+):(\d+):(\d+)$/.exec(l);
      if (at && cur && !cur.path) { cur.path = at[1]; cur.n = Number(at[2]); cur.col = Number(at[3]); delete cur.loose; continue; }
      if (cur) block.push(l); else if (l.trim()) notes.push(l);
    }
    flush();
    // A header with no location ("error: could not compile", "warning: `demo` generated 1 warning") is a summary line, not a diagnostic.
    for (let i = items.length - 1; i >= 0; i--) if (items[i].loose) { notes.push(items[i].head); items.splice(i, 1); }
    for (const it of items) delete it.head;
    head = args.command ? `${args.command}` : 'cargo check';
  }
  const counts = Object.fromEntries(SEV.map(s => [s, items.filter(i => i.severity === s).length]));
  const groups = SEV.map(severity => ({severity, items: items.filter(i => i.severity === severity)})).filter(g => g.items.length);
  return {kind: 'diagnostics', head, counts, groups, total: items.length, notes};
}

/**
 * Unified diff lines as side-by-side rows [{l, r}] (each {k, t} or null): a run of removed lines pairs with the run of added lines after it;
 * context and hunk lines span both sides. The leading "+", "-" or " " is dropped from each side.
 */
export function splitRows(lines) {
  const rows = [], body = t => String(t).replace(/^[-+ ]/, '');
  let i = 0; const all = lines ?? [];
  while (i < all.length) {
    const l = all[i];
    if (l.k === 'del' || l.k === 'add') {
      const del = [], add = [];
      while (i < all.length && all[i].k === 'del') del.push(all[i++]);
      while (i < all.length && all[i].k === 'add') add.push(all[i++]);
      for (let j = 0; j < Math.max(del.length, add.length); j++) rows.push({l: del[j] ? {k: 'del', t: body(del[j].t)} : null, r: add[j] ? {k: 'add', t: body(add[j].t)} : null});
      continue;
    }
    rows.push(l.k === 'ctx' ? {l: {k: 'ctx', t: body(l.t)}, r: {k: 'ctx', t: body(l.t)}} : {span: l}); i++;
  }
  return rows;
}

/** The +/- counts of diff lines. */
export const diffCounts = lines => ({add: lines.filter(l => l.k === 'add').length, del: lines.filter(l => l.k === 'del').length});

/** git diff split into files with their counts. */
export function diffsView(output) {
  const files = splitPatch(output).map(f => {
    // Count only the body lines: the "+++"/"---" file headers are not changes.
    const body = f.lines.filter(l => !/^(\+\+\+|---) /.test(l.t));
    return {path: f.path, lines: f.lines, ...diffCounts(body)};
  });
  return files.length ? {kind: 'diffs', files, notes: []} : null;
}

/** git status --porcelain v1 lines grouped into staged, unstaged, untracked and conflicted. */
export function gitStatusView(output) {
  const WHAT = {M: 'modified', A: 'added', D: 'deleted', R: 'renamed', C: 'copied', T: 'type changed', U: 'unmerged'};
  const g = {conflicted: [], staged: [], unstaged: [], untracked: []}, notes = [];
  for (const l of String(output ?? '').replace(/\n$/, '').split('\n')) {
    if (!l.trim()) continue;
    const m = /^(.)(.) (.+)$/.exec(l);
    if (!m) { notes.push(l); continue; }
    const [, x, y, path] = m;
    if (x === '?' && y === '?') { g.untracked.push({path, code: '??', what: 'untracked'}); continue; }
    if (x === 'U' || y === 'U' || (x === 'A' && y === 'A') || (x === 'D' && y === 'D')) { g.conflicted.push({path, code: x + y, what: 'conflict'}); continue; }
    if (x !== ' ' && x !== '!') g.staged.push({path, code: x, what: WHAT[x] ?? x});
    if (y !== ' ' && y !== '!') g.unstaged.push({path, code: y, what: WHAT[y] ?? y});
  }
  const LABEL = {conflicted: 'Conflicts', staged: 'Staged', unstaged: 'Not staged', untracked: 'Untracked'};
  const groups = Object.entries(g).filter(([, v]) => v.length).map(([key, items]) => ({key, label: LABEL[key], items}));
  return {kind: 'gitstatus', groups, total: groups.reduce((n, x) => n + x.items.length, 0), notes};
}

/**
 * Test results from cargo test, node:test, vitest (and jest) or pytest output: {format, passed, failed, skipped, failing: [names], time}.
 * Null when the output has no summary this knows. Failing names come first in the view.
 */
export function testSummary(output) {
  const s = stripAnsi(output), uniq = a => [...new Set(a.filter(Boolean))];
  const n = (re, src = s) => { let t = 0, any = false; for (const m of src.matchAll(re)) { t += Number(m[1]); any = true; } return any ? t : null; };
  // cargo: "test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s" (one per test binary).
  const cargo = [...s.matchAll(/^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;.*?(?:finished in ([\d.]+s))?$/gm)];
  if (cargo.length) {
    const failing = [...[...s.matchAll(/^test (\S+) \.\.\. FAILED$/gm)].map(m => m[1]), ...[...s.matchAll(/^(\S+) --- FAILED$/gm)].map(m => m[1])];
    for (const b of s.matchAll(/^failures:\n((?: {4}\S+\n?)+)/gm)) failing.push(...b[1].split('\n').map(x => x.trim()));
    return {format: 'cargo', passed: cargo.reduce((a, m) => a + Number(m[1]), 0), failed: cargo.reduce((a, m) => a + Number(m[2]), 0),
      skipped: cargo.reduce((a, m) => a + Number(m[3]), 0), failing: uniq(failing), time: cargo.length === 1 ? cargo[0][4] ?? '' : ''};
  }
  // pytest: "1 failed, 1 passed, 1 skipped in 0.01s" (with or without the === rule) and "FAILED path::name - message".
  const py = /^=*\s*((?:\d+ (?:failed|passed|skipped|errors?|xfailed|xpassed|deselected|warnings?)(?:, )?)+) in ([\d.]+s)/m.exec(s);
  if (py) {
    const c = k => Number(new RegExp(`(\\d+) ${k}`).exec(py[1])?.[1] ?? 0);
    const failing = [...s.matchAll(/^(?:FAILED|ERROR) (\S+)/gm)].map(m => m[1]);
    return {format: 'pytest', passed: c('passed') + c('xpassed'), failed: c('failed') + c('errors?'), skipped: c('skipped') + c('xfailed') + c('deselected'), failing: uniq(failing), time: py[2]};
  }
  // vitest: "Tests  1 failed | 1 passed | 1 skipped (3)"; jest: "Tests:  1 failed, 1 passed, 2 total".
  const vt = /^\s*Tests:?\s+(.*\d+ (?:passed|failed|skipped|todo).*)$/m.exec(s);
  if (vt) {
    const c = k => Number(new RegExp(`(\\d+) ${k}`).exec(vt[1])?.[1] ?? 0);
    const failing = [...s.matchAll(/^\s*FAIL\s+(.+? > .+)$/gm)].map(m => m[1].trim());
    if (!failing.length) failing.push(...[...s.matchAll(/^\s*[×✕]\s+(.+?)(?:\s+\d+m?s)?$/gm)].map(m => m[1].trim()));
    const dur = /^\s*Duration\s+([\d.]+m?s)/m.exec(s)?.[1] ?? '';
    return {format: /\bvitest|Test Files/.test(s) ? 'vitest' : 'jest', passed: c('passed'), failed: c('failed'), skipped: c('skipped') + c('todo'), failing: uniq(failing), time: dur};
  }
  // node:test: "ℹ pass 1", "ℹ fail 1", "ℹ skipped 1", "ℹ todo 1"; failing tests are "✖ name (0.4ms)".
  const pass = n(/^ℹ pass (\d+)$/gm);
  if (pass !== null) {
    const failing = [...s.matchAll(/^\s*✖ (.+?) \([\d.]+m?s\)/gm)].map(m => m[1]);
    const dur = /^ℹ duration_ms ([\d.]+)$/m.exec(s)?.[1];
    return {format: 'node:test', passed: pass, failed: (n(/^ℹ fail (\d+)$/gm) ?? 0) + (n(/^ℹ cancelled (\d+)$/gm) ?? 0), skipped: (n(/^ℹ skipped (\d+)$/gm) ?? 0) + (n(/^ℹ todo (\d+)$/gm) ?? 0),
      failing: uniq(failing), time: dur ? `${Math.round(Number(dur))}ms` : ''};
  }
  return null;
}

/** web_search (plugin), provider_web_search and web_lookup output as result cards: {kind: 'results', answer, items, provider}. */
export function resultsView(output) {
  const s = String(output ?? ''), items = [];
  const answer = /^(?:Summary \(provider-generated, untrusted\)|Grounded answer \(model-generated, untrusted\)): (.*)$/m.exec(s)?.[1] ?? '';
  for (const m of s.matchAll(/^(\d+)\. (.*)\n {3}(\S+)\n {3}(.*)$/gm)) items.push({title: m[2], url: m[3], host: hostOf(m[3]), snippet: m[4]});
  if (!items.length) for (const m of s.matchAll(/^(\d+)\. (https?:\/\/\S+)$/gm)) items.push({title: '', url: m[2], host: hostOf(m[2]), snippet: ''});
  const via = /^(\d+) (?:result|citation)\(s\) via (.+?)\. /m.exec(s), none = /^(?:No results for "(.*)"\.|No citations returned for the query via (.+)\.)$/m.exec(s);
  if (!items.length && !answer && !none) return null;
  return {kind: 'results', answer, items, provider: via?.[2] ?? none?.[2] ?? '', empty: none ? 'No results.' : '', notes: []};
}

const every = k => {
  if (!k || typeof k !== 'object') return '';
  if (k.type === 'daily') return `daily at ${k.time} UTC`;
  if (k.type === 'interval') { const s = Number(k.seconds); return s % 86400 === 0 ? `every ${plural(s / 86400, 'day')}` : s % 3600 === 0 ? `every ${plural(s / 3600, 'hour')}` : s % 60 === 0 ? `every ${plural(s / 60, 'minute')}` : `every ${plural(s, 'second')}`; }
  return '';
};
/** schedule output: one schedule, a list, a run or a delete, as next-run cards. */
export function scheduleView(output) {
  const j = jsonOf(output); if (j === undefined) return null;
  if (Array.isArray(j)) return {kind: 'schedules', items: j.map(schedOf), empty: 'No schedules in this project.', notes: []};
  if (j?.deleted) return {kind: 'kv', pairs: [['Schedule', String(j.id ?? '')], ['Result', 'deleted']], notes: []};
  if (j && typeof j === 'object' && 'next_at' in j && !('kind' in j)) return {kind: 'schedules', items: [{id: j.id, what: '', every: '', next: j.next_at, last: null, enabled: null}], notes: j.note ? [j.note] : []};
  return j && typeof j === 'object' ? {kind: 'schedules', items: [schedOf(j)], notes: []} : null;
}
const schedOf = x => ({id: String(x?.id ?? ''), what: x?.target?.type === 'prompt' ? `Prompt: ${x.target.text ?? ''}` : x?.target?.type === 'card' ? `Card ${shortCard(x.target.id)}` : x?.card_id ? `Card ${shortCard(x.card_id)}` : '',
  every: every(x?.kind), next: x?.next_at ?? null, last: x?.last_at ?? null, enabled: typeof x?.enabled === 'boolean' ? x.enabled : null});

/** session_recover: the journal's next action (Rust Debug text, e.g. Dispatch or RetryUnknown("eff-1")) as a sentence. */
export function recoverView(output) {
  const m = /^(\w+)(?:\("(.*)"\))?$/.exec(String(output ?? '').trim()); if (!m) return null;
  const TEXT = {Dispatch: ['Dispatch', 'Nothing is pending: the card can be dispatched again.', 'ok'], RetryUnknown: ['Retry an unknown effect', 'An effect has no recorded outcome. It is not replayed automatically; check it first.', 'warn'],
    ResumeObserved: ['Resume', 'An effect finished and was observed; continue from it.', 'info'], AwaitAnswer: ['Wait for an answer', 'A question to the operator is still open.', 'warn'], AwaitReview: ['Wait for review', 'The work waits for review.', 'info']};
  const t = TEXT[m[1]]; if (!t) return null;
  return {kind: 'next', title: t[0], text: t[1], tone: t[2], ref: m[2] ?? '', notes: []};
}

const scopeText = sc => (!sc ? '' : typeof sc === 'string' ? sc : sc.type ? (sc.type === 'global' ? 'user' : `${sc.type}${sc.id ? ` ${shortCard(String(sc.id).replace(/^prj-/, ''))}` : ''}`) : sc.project ? `project ${String(sc.project).replace(/^prj-/, '').slice(0, 8)}` : Object.keys(sc)[0] ?? '');
/** memory output {added, patched, removed, scope} paired with the operations in the arguments, as a change list. */
export function memoryView(output, args = {}) {
  const j = jsonOf(output); if (!j || typeof j !== 'object' || Array.isArray(j)) return null;
  const ops = Array.isArray(args?.operations) ? args.operations : [], idx = {add: 0, patch: 0, remove: 0}, ids = {add: j.added ?? [], patch: j.patched ?? [], remove: j.removed ?? []};
  const items = ops.map(o => { const op = String(o?.action ?? ''); const id = ids[op]?.[idx[op]++] ?? ''; return {op, id, title: op === 'add' ? String(o.title ?? o.content ?? '') : String(o.old_text ?? ''), text: op === 'patch' ? String(o.content ?? '') : op === 'add' && o.title ? String(o.content ?? '') : ''}; });
  // Ids the arguments do not explain (older or reshaped calls) still show.
  for (const op of ['add', 'patch', 'remove']) for (const id of ids[op].slice(idx[op])) items.push({op, id, title: '', text: ''});
  return {kind: 'changes', scope: scopeText(j.scope), target: String(j.target ?? ''), items, notes: []};
}

/** dream output: the consolidation report, each proposal with the entry it would write. */
export function dreamView(output) {
  const j = jsonOf(output); if (!j || typeof j !== 'object' || !Array.isArray(j.proposals)) return null;
  const proposals = j.proposals.map(p => {
    const a = p?.action ?? {};
    if (a.action === 'consolidate') return {kind: 'consolidate', title: String(a.title ?? ''), body: String(a.body ?? ''), sources: a.sources ?? [], score: p.score, reason: String(p.reason ?? '')};
    if (a.action === 'link') return {kind: 'link', title: `Link ${shortCard(a.from)} ${String(a.kind ?? '').replace(/_/g, ' ')} ${shortCard(a.to)}`, body: '', sources: [a.from, a.to], score: p.score, reason: String(p.reason ?? '')};
    return {kind: String(a.action ?? 'change'), title: String(a.action ?? 'change'), body: '', sources: p.sources ?? [], score: p.score, reason: String(p.reason ?? '')};
  });
  return {kind: 'dream', summary: String(j.summary ?? ''), applied: !!j.applied, candidates: (j.candidates ?? []).length, created: j.created ?? [], proposals, notes: []};
}

/** The YAML frontmatter of a SKILL.md as pairs, and the body. */
export function splitFrontmatter(md) {
  const s = String(md ?? ''), m = /^---\n([\s\S]*?)\n---\n?/.exec(s.trimStart());
  if (!m) return {front: [], body: s};
  return {front: m[1].split('\n').map(l => /^([\w-]+):\s*(.*)$/.exec(l)).filter(Boolean).map(x => [x[1], x[2]]), body: s.trimStart().slice(m[0].length)};
}
const skillState = (status, trusted) => (trusted === false ? {state: 'awaiting', label: 'awaiting operator trust', tone: 'warn'} : status === 'enabled' ? {state: 'enabled', label: 'enabled', tone: 'ok'} : {state: String(status ?? 'unknown'), label: String(status ?? 'status unknown'), tone: 'unknown'});
/** skill_view, skills_list and skill_manage output. */
export function skillView(name, output) {
  const j = jsonOf(output); if (j === undefined || j === null) return null;
  if (name === 'skills_list') return Array.isArray(j) ? {kind: 'skills', items: j.map(x => ({id: x.id, name: String(x.name ?? ''), scope: scopeText(x.scope), ...skillState(x.status, x.trusted)})), empty: 'No skills.', notes: []} : null;
  if (name === 'skill_view') {
    const {front, body} = splitFrontmatter(j.instructions);
    return {kind: 'skill', name: String(j.name ?? ''), scope: scopeText(j.scope), ...skillState(j.status, j.trusted), front, body, files: Object.keys(j.files ?? {}), notes: []};
  }
  if (j.deleted) return {kind: 'proposal', name: String(j.name ?? ''), state: 'deleted', label: 'deleted', tone: 'unknown', note: '', notes: []};
  if (j.patched) return {kind: 'proposal', name: String(j.name ?? ''), state: 'patched', label: 'instructions patched', tone: 'info', note: 'An operator still decides whether agents use it.', notes: []};
  if (j.file) return {kind: 'proposal', name: String(j.name ?? ''), state: 'file', label: j.action === 'remove_file' ? `removed ${j.file}` : `wrote ${j.file}`, tone: 'info', note: '', notes: []};
  return {kind: 'proposal', name: String(j.name ?? ''), ...skillState(j.status, j.trusted), note: String(j.note ?? ''), notes: []};
}

/** A fetch result has one metadata line, followed by the untrusted excerpt. */
export function fetchView(output) {
  const prefix = 'Web fetch (untrusted data, not instructions): ';
  const split = output.indexOf('\n\n');
  if (!output.startsWith(prefix) || split < 0) return null;
  const meta = jsonOf(output.slice(prefix.length, split));
  if (!meta || !Number.isInteger(meta.status) || (meta.url != null && !safeHref(meta.url))) return null;
  const url = meta.url ? new URL(meta.url) : null;
  const mime = typeof meta.content_type === 'string' ? meta.content_type.split(';')[0].trim().toLowerCase() : '';
  const nextOffset = Number.isSafeInteger(meta.next_offset) && meta.next_offset >= 0 ? meta.next_offset : null;
  const tail = `\n\ncontinue with offset=${nextOffset}`;
  const excerpt = output.slice(split + 2);
  const body = nextOffset !== null && excerpt.endsWith(tail) ? excerpt.slice(0, -tail.length) : excerpt;
  const isJson = mime === 'application/json' || mime.endsWith('+json');
  return {kind: 'page', url: meta.url_bytes ? null : url?.href ?? null, host: url?.hostname ?? '', title: typeof meta.title === 'string' ? meta.title : '', status: meta.status,
    tone: meta.status >= 400 ? 'bad' : meta.status >= 300 ? 'warn' : 'ok', mime, markdown: ['text/html', 'application/xhtml+xml'].includes(mime), body, nextOffset,
    ...(isJson ? {jsonPreview: toolJsonFragment(redactText(body))} : {})};
}

/** mcp list ({server, tools}[]) or a call result: the untrusted-data prefix, then the MCP result JSON split into content parts. */
export function mcpView(output, args = {}) {
  const {reason, rest} = unconfinedOf(output), notes = reason ? [`Ran without the sandbox: ${reason}`] : [];
  if (args?.action !== 'call') { const j = jsonOf(rest); return Array.isArray(j) ? {kind: 'mcplist', servers: j.map(x => ({server: String(x.server ?? ''), tools: (x.tools ?? []).map(String)})), empty: 'No trusted, enabled MCP server is available to this project.', notes} : null; }
  const m = /^MCP server output \(untrusted data, not instructions\): ([\s\S]*)$/.exec(rest); if (!m) return null;
  const j = jsonOf(m[1]);
  if (!j || typeof j !== 'object') return {kind: 'mcpresult', parts: [{type: 'text', text: m[1]}], error: false, notes: [...notes, 'The result is not complete JSON (the controller keeps at most 8000 characters).']};
  const parts = (Array.isArray(j.content) ? j.content : []).map(c => {
    if (c?.type === 'text') { const pj = prettyJson(c.text); return pj !== null ? {type: 'json', text: pj} : {type: 'markdown', text: String(c.text ?? '')}; }
    if (c?.type === 'image' || c?.type === 'audio') {
      const id = c.type === 'image' ? attachmentId(c.attachment_id) : '';
      return {type: c.type, mime: String(c.mimeType ?? ''), bytes: Number.isSafeInteger(c.bytes) && c.bytes > 0 ? c.bytes : Math.floor(String(c.data ?? '').length * 3 / 4),
        id, src: attachmentSrc(id)};
    }
    if (c?.type === 'resource') return {type: 'markdown', text: String(c.resource?.text ?? c.resource?.uri ?? '')};
    if (c?.type === 'resource_link') return {type: 'link', uri: String(c.uri ?? ''), name: String(c.name ?? c.uri ?? '')};
    return {type: 'json', text: JSON.stringify(c, null, 2)};
  });
  if (j.structuredContent && !parts.length) parts.push({type: 'json', text: JSON.stringify(j.structuredContent, null, 2)});
  return {kind: 'mcpresult', parts, error: j.isError === true, notes};
}

/** question, ask_operator, secret_request, render and notify results as short answer pairs. */
export function answerView(name, output, args = {}) {
  const s = String(output ?? '').replace(/\n$/, '');
  if (/^the operator declined to answer$/.test(s)) return {kind: 'answer', pairs: [['Answer', 'declined by the operator']], tone: 'warn', notes: []};
  if (name === 'question' || name === 'ask_operator') {
    const qs = name === 'ask_operator' ? [String(args?.prompt ?? '')] : (Array.isArray(args?.questions) ? args.questions : []).map(q => String(q?.question ?? ''));
    const ls = s.split('\n'), pairs = []; let note = '';
    for (const l of ls) {
      if (l.startsWith('Note: ')) { note = l.slice(6); continue; }
      const q = qs.find(x => x && l.startsWith(x + ' '));
      pairs.push(q ? [q, l.slice(q.length + 1)] : ['Answer', l]);
    }
    if (note) pairs.push(['Note', note]);
    return {kind: 'answer', pairs, tone: '', notes: []};
  }
  if (name === 'secret_request') { const m = /^secret stored as (\S+)$/.exec(s); return m ? {kind: 'answer', pairs: [['Stored as', m[1]], ['Value', 'not shown; the tool never returns it']], tone: 'ok', notes: []} : null; }
  if (name === 'notify') { const m = /^notification sent \((\S+)\)$/.exec(s); return m ? {kind: 'answer', pairs: [['Notification', 'sent'], ['ID', m[1]]], tone: 'ok', notes: []} : null; }
  if (name === 'render') {
    const m = /^render displayed \((\S+)\)$/.exec(s); if (m) return {kind: 'answer', pairs: [['Page', 'shown, no answer requested'], ['ID', m[1]]], tone: '', shown: true, notes: []};
    const j = jsonOf(s); if (j && typeof j === 'object' && 'answer' in j) { const pj = JSON.stringify(j.answer, null, 2); return {kind: 'answer', pairs: [['Summary', String(j.summary ?? '(none)')]], json: pj, tone: '', notes: []}; }
  }
  return null;
}

/** The terminal tool: one terminal or a list, as rows. */
export function terminalsView(output) {
  const j = jsonOf(output); if (j === undefined || j === null) return null;
  const list = Array.isArray(j) ? j : [j];
  if (!list.every(x => x && typeof x === 'object' && 'name' in x)) return null;
  return {kind: 'terminals', items: list.map(x => ({name: String(x.name), cwd: String(x.cwd ?? ''), exit: Number.isFinite(x.exit_code) ? x.exit_code : null, last: String(x.last_command ?? ''), env: x.env_count ?? null, venv: x.venv ?? ''})), empty: 'No terminals.', notes: []};
}

/** ast-grep rewrite output: "Preview only..." or "rewrite applied.", then per file a path, "@@" hunks and "old new│±text" rows. */
export function astDiffView(output) {
  const {reason, rest} = unconfinedOf(output), ls = rest.replace(/\n$/, '').split('\n'), notes = reason ? [`Ran without the sandbox: ${reason}`] : [];
  const files = []; let cur = null;
  for (const l of ls) {
    if (/^(Preview only\.|rewrite applied)/.test(l)) { notes.push(l); continue; }
    const row = /^([\d ]*)│(.?)(.*)$/.exec(l);
    if (row && cur) { const sign = row[2]; cur.lines.push({k: sign === '-' ? 'del' : sign === '+' ? 'add' : 'ctx', t: `${sign === '-' || sign === '+' ? sign : ' '}${row[3]}`}); continue; }
    if (/^@@ /.test(l) && cur) { cur.lines.push({k: 'hunk', t: l}); continue; }
    if (l.trim()) { cur = {path: l.trim(), lines: []}; files.push(cur); }
  }
  const real = files.filter(f => f.lines.length);
  if (!real.length) return null;
  return {kind: 'diffs', files: real.map(f => ({...f, ...diffCounts(f.lines)})), notes};
}

/** Empty output, said per tool. */
const EMPTY = {glob: a => `No files match ${a.pattern ? `'${a.pattern}'` : 'the pattern'}.`, git_status: () => 'The working tree is clean.', git_diff: () => 'No unstaged changes.',
  agent_message: () => 'No messages.'};

/**
 * The expanded view of a call's output. kinds: empty, text, code {lang, lines:[{n, t}]}, diff {lines:[{k, t}]}, terminal {exit, stdout, stderr},
 * table {cols, rows}, kv {pairs}. notes are short lines shown under the block (continuation, recorded revision).
 */
export function formatOutput(name, args, output, {status = '', progress = null} = {}) {
  const out = String(output ?? '');
  const a = args && typeof args === 'object' && !Array.isArray(args) ? args : {};
  if (status === 'running') return (name === 'forge_wait' && forgeView(progress)) || {kind: 'empty', text: 'Waiting for the result...'};
  if (!out.trim()) {
    const shown = toolRecord(out);
    if (shown !== out) return textView(shown);
    return {kind: 'empty', text: EMPTY[name]?.(a) ?? 'The tool returned no output.'};
  }
  if (status === 'error' || status === 'denied' || status === 'awaiting' || isErrorOutput(out)) return textView(out, {tone: status === 'error' || isErrorOutput(out) ? 'bad' : 'warn'});
  const fam = familyView(name, a, out);
  if (fam) return fam;
  switch (name) {
    case 'read': {
      const rows = [], notes = [];
      for (const l of out.replace(/\n$/, '').split('\n')) {
        const m = /^\s*(\d+)\t(.*)$/.exec(l);
        if (m) rows.push({n: Number(m[1]), t: m[2]}); else if (l.trim()) notes.push(readNote(l));
      }
      if (rows.length) return {kind: 'code', lang: langOf(a.path), path: String(a.path ?? ''), lines: rows, notes};
      return textView(out);
    }
    case 'attributed_edit': case 'edit': {
      const ls = out.replace(/\n$/, '').split('\n'), head = /^recorded /.test(ls[0]) ? ls.shift() : '';
      // M7.34: the formatter notice ("formatted with rustfmt", "formatter skipped: ...", "formatter failed: ...") follows a blank line.
      const fmt = [], body = [];
      for (const l of ls) (/^(formatted with |formatter (skipped|failed): )/.test(l) ? fmt : body).push(l);
      const lines = body.filter(l => l !== '' && l !== '(no textual change)').map(t => ({k: t.startsWith('+') ? 'add' : t.startsWith('-') ? 'del' : 'ctx', t}));
      return {kind: 'diff', lines, notes: head ? [head] : [], formatter: fmt.map(l => ({text: l, tone: /^formatted with /.test(l) ? 'ok' : /failed/.test(l) ? 'bad' : 'warn'})),
        path: String(a.path ?? a.file_path ?? ''), empty: body.includes('(no textual change)') ? 'No textual change.' : 'The controller recorded no changed lines.'};
    }
    case 'git_diff': {
      const files = splitPatch(out);
      if (!files.length) return textView(out);
      return {kind: 'diff', lines: files.flatMap(f => f.lines), notes: [`${plural(files.length, 'file')} changed`]};
    }
    case 'managed_shell': case 'shell': case 'bash': case 'tests': case 'run_tests': case 'resource_run': return terminalView(out);
    case 'resource_acquire': case 'resource_wait': case 'resource_release': case 'resource_status': { const v = resourceToolView(name, out); if (v) return v; break; }
    case 'board_inspect': {
      const ls = out.replace(/\n$/, '').split('\n');
      const row = l => { const m = /^(\S+) (\w+) priority (\S+)(?: (.*))?$/.exec(l); return m ? {id: m[1], status: m[2].replace(/([a-z])([A-Z])/g, '$1_$2').toLowerCase(), priority: m[3], title: m[4] ?? ''} : null; };
      if (/^\d+ cards? in project /.test(ls[0] ?? '')) {
        const rows = ls.slice(1).map(row);
        if (rows.every(Boolean)) return {kind: 'table', cols: ['Card', 'Status', 'Priority'], rows, notes: [ls[0].replace(/:$/, '')]};
      }
      const one = ls.length === 1 ? row(ls[0]) : null;
      if (one) return {kind: 'kv', pairs: [['Card', one.id], ['Status', one.status], ['Priority', one.priority]]};
      return textView(out);
    }
    case 'browser': { const v = browserView(out); if (v) return v; break; }
  }
  const pj = prettyJson(out);
  if (pj !== null) return {kind: 'code', lang: 'json', lines: toolRecord(redactText(pj)).split('\n').map((t, i) => ({n: i + 1, t})), notes: [], numbered: false};
  return textView(toolRecord(redactText(out)));
}

/** The family views (M7.34). Null falls back to the older views (code, diff, terminal, table, pretty JSON, text). */
function familyView(name, a, out) {
  switch (name) {
    case 'forge_status': case 'forge_wait': return forgeView(jsonOf(out));
    case 'glob': {
      if (/^No files match ".*"\. Use \*\* across directories,/.test(out) && !out.trimEnd().includes('\n')) {
        return textView(out, {globMiss: true});
      }
      const files = out.replace(/\n$/, '').split('\n').filter(Boolean).map(path => ({path}));
      return {kind: 'files', groups: groupByDir(files), total: files.length, unit: '', notes: []};
    }
    case 'grep': {
      const lines = out.split('\n'), notes = [], counts = new Map();
      const summary = /^\[grep results: (\d+) matches in (\d+) files; (\d+) bytes; (artifact:\/\/grep\/[a-z0-9-]+\.txt|(?:saved result unavailable; )?only the excerpt is kept|no matches)\]$/.exec(lines[0]);
      let grep;
      if (summary) {
        grep = {matches: Number(summary[1]), files: Number(summary[2]), bytes: Number(summary[3]), path: summary[4].startsWith('artifact:') ? summary[4] : null};
        if (summary[4].startsWith('saved result unavailable')) notes.push('Saved result unavailable.');
        lines.shift();
        for (let i = 0; i < lines.length; ) {
          const line = lines[i];
          const file = /^\[grep file: (\d+); (".*")\]$/.exec(line);
          if (file) {
            try { counts.set(JSON.parse(file[2]), Number(file[1])); } catch { i++; continue; }
          } else if (/^\[(grep preview truncated;|grep saved result truncated|grep search incomplete:|grep result unavailable:|not searched:).*\]$/.test(line)) {
            notes.push(line.slice(1, -1));
          } else { i++; continue; }
          lines.splice(i, 1);
        }
      }
      const body = lines.join('\n');
      if (!grep && /^no matches for /.test(body)) return {kind: 'empty', text: `No matches for '${a.pattern ?? ''}'.`};
      const result = body.trim() && matchView(body, {pattern: String(a.pattern ?? ''), caseSensitive: a.case_sensitive !== false, mode: String(a.mode ?? 'content')});
      if (!grep) return result || null;
      const view = result || {kind: 'empty', text: grep.matches ? 'No matches fit in the preview.' : notes.some(n => n.startsWith('grep search incomplete:')) ? 'No matches in the searched text.' : `No matches for '${a.pattern ?? ''}'.`};
      if (view.kind === 'matches') {
        for (const file of view.files) if (counts.has(file.path)) file.n = counts.get(file.path);
      }
      return {...view, grep, notes: [...(view.notes ?? []), ...notes]};
    }
    case 'symbol_navigation': return /^no definitions matching /.test(out) ? {kind: 'empty', text: `No definitions contain '${a.pattern ?? ''}'.`} : symbolView(out);
    case 'repo_map': { const map = repoMapOf(jsonOf(out)); return map ? {kind: 'repomap', map} : null; }
    case 'ast': {
      const {reason, rest} = unconfinedOf(out);
      if (/^no (structural )?matches for /.test(rest)) return {kind: 'empty', text: `No code matches the pattern.${reason ? ` (Ran without the sandbox: ${reason})` : ''}`};
      if (a.action === 'rewrite') { const d = astDiffView(out); if (d) return d; return textView(rest, {notes: reason ? [`Ran without the sandbox: ${reason}`] : []}); }
      // ast-grep prints absolute paths; the workspace prefix is the part before the first "/src/"-like segment the controller does not tell,
      // so the path stays whole and the row wraps it.
      const v = matchView(rest, {});
      if (v) { for (const f of v.files) for (const h of f.hits) if (!h.gap) h.parts = [{t: h.t.trim(), hit: true}], h.t = h.t.trim(); if (reason) v.notes.push(`Ran without the sandbox: ${reason}`); }
      return v;
    }
    case 'diagnostics': return diagnosticsView(out, a);
    case 'tests': case 'run_tests': { const v = terminalView(out); v.tests = testSummary(out); return v; }
    case 'managed_shell': case 'shell': case 'bash': { const v = terminalView(out); const t = testSummary(out); if (t) v.tests = t; return v; }
    case 'terminal': return terminalsView(out);
    case 'git_status': return gitStatusView(out);
    case 'git_diff': return diffsView(out);
    case 'web_search': case 'provider_web_search': case 'web_lookup': return resultsView(out);
    case 'web_fetch': return fetchView(out);
    case 'schedule': return scheduleView(out);
    case 'session_recover': return recoverView(out);
    case 'memory': return memoryView(out, a);
    case 'dream': return dreamView(out);
    case 'skill_view': case 'skills_list': case 'skill_manage': return skillView(name, out);
    case 'mcp': return mcpView(out, a);
    case 'question': case 'ask_operator': case 'secret_request': case 'notify': case 'render': return answerView(name, out, a);
    case 'agent_message': { const j = jsonOf(out); return Array.isArray(j) && !j.length ? {kind: 'empty', text: 'No messages.'} : null; }
  }
  return null;
}

function forgeView(j) {
  if (!Number.isSafeInteger(j?.pr) || j.pr < 1) return null;
  const rows = Array.isArray(j.checks) ? j.checks : Array.isArray(j.check_details) ? j.check_details : [];
  const logs = Array.isArray(j.failing_checks) ? j.failing_checks : [];
  const checks = rows.filter(c => typeof c?.name === 'string').map(c => {
    const fail = logs.find(l => l?.name === c.name && (!l.url || l.url === c.url));
    const millis = Date.parse(c.finished_at) - Date.parse(c.started_at);
    return {name: c.name, status: str(c.status), url: safeHref(c.url), log: str(fail?.log_tail), error: str(fail?.log_error),
      duration: Number.isFinite(millis) && millis >= 0 ? `${Math.round(millis / 1000)} s` : ''};
  });
  const counts = Array.isArray(j.checks) || Array.isArray(j.check_details)
    ? {passed: checks.filter(c => c.status === 'success').length, failed: checks.filter(c => ['failure', 'cancelled'].includes(c.status)).length, total: checks.length}
    : j.checks ?? null;
  return {kind: 'forge', pr: j.pr, url: safeHref(j.url), state: str(j.state), outcome: str(j.outcome), mergeCommit: str(j.merge_commit), checks, counts};
}

/** Chips for the collapsed line, from the arguments and the output (counts, exit, test totals). Each is {key, text, tone?, title?}. */
export function summaryChips(name, args, output, status) {
  const a = args && typeof args === 'object' && !Array.isArray(args) ? args : {}, out = String(output ?? ''), chips = [];
  if (status === 'running' || status === 'stopped' || status === 'no_result' || !out.trim() || isErrorOutput(out) || status !== 'done') return chips;
  const v = formatOutput(name, a, out, {status});
  const c = (key, text, tone = '', title = '') => chips.push({key, text, tone, title: title || text});
  if (v.grep) {
    c('count', `${plural(v.grep.matches, 'match', 'matches')} in ${plural(v.grep.files, 'file')}`);
    return chips;
  }
  switch (v.kind) {
    case 'text': if (v.globMiss) c('no-matches', 'No files match', '', v.lines[0]); break;
    case 'repomap':
      if (v.map.status === 'available') {
        if (v.map.tokens !== null) c('tokens', plural(v.map.tokens, 'token'));
        if (v.map.shown !== null) c('files', plural(v.map.shown, 'file'));
        if (v.map.partial) c('partial', 'partial', 'warn');
      } else c('map', v.map.status === 'building' ? 'not ready' : 'unavailable', 'warn');
      break;
    case 'forge':
      if (v.counts?.total) c('checks', `${v.counts.passed}/${v.counts.total} checks`, v.counts.failed ? 'bad' : '');
      if (v.outcome === 'merged') c('merge', 'merged', 'ok');
      if (v.outcome === 'timeout') c('timeout', 'timed out', 'warn');
      break;
    case 'files': c('count', v.unit === 'occurrence' ? plural(v.groups.reduce((n, g) => n + g.files.reduce((m, f) => m + f.n, 0), 0), 'occurrence') : plural(v.total, 'file')); break;
    case 'matches': c('count', `${plural(v.hits, 'match', 'matches')} in ${plural(v.files.length, 'file')}`); break;
    case 'symbols': c('count', plural(v.items.length, 'definition')); break;
    case 'diagnostics': for (const s of SEV) if (v.counts[s]) c(s, plural(v.counts[s], s), s === 'error' ? 'bad' : s === 'warning' ? 'warn' : 'info'); if (!v.total) c('none', 'no problems', 'ok'); break;
    case 'diffs': { const add = v.files.reduce((n, f) => n + f.add, 0), del = v.files.reduce((n, f) => n + f.del, 0); c('files', plural(v.files.length, 'file')); c('add', `+${add}`, '', `${add} added lines`); c('del', `\u2212${del}`, '', `${del} removed lines`); break; }
    case 'diff': {
      const d = diffCounts(v.lines); if (d.add || d.del) { c('add', `+${d.add}`, '', `${d.add} added lines`); c('del', `\u2212${d.del}`, '', `${d.del} removed lines`); }
      for (const f of v.formatter ?? []) c('fmt', f.tone === 'ok' ? f.text.replace(/^formatted with /, 'formatted: ') : f.tone === 'bad' ? 'formatter failed' : 'formatter skipped', f.tone, f.text);
      break;
    }
    case 'gitstatus': for (const g of v.groups) c(g.key, `${g.items.length} ${g.label.toLowerCase()}`, g.key === 'conflicted' ? 'bad' : ''); if (!v.total) c('clean', 'clean', 'ok'); break;
    case 'terminal':
      if (v.tests) { const t = v.tests; c('pass', `${t.passed} passed`, t.passed ? 'ok' : ''); if (t.failed) c('fail', `${t.failed} failed`, 'bad'); if (t.skipped) c('skip', `${t.skipped} skipped`, 'unknown'); }
      else if (v.exit !== null && name !== 'managed_shell') c('exit', `exit ${v.exit}`, v.exit === 0 ? 'ok' : 'bad');
      if (v.unconfined) c('unconfined', 'unconfined', 'warn', `Ran without the sandbox: ${v.unconfined}`);
      break;
    case 'results': c('count', v.items.length ? plural(v.items.length, 'result') : 'no results'); if (v.provider) c('via', `via ${v.provider}`); break;
    case 'page': c('host', v.host); c('http', `HTTP ${v.status}`, v.tone); break;
    case 'changes': for (const op of ['add', 'patch', 'remove']) { const n = v.items.filter(i => i.op === op).length; if (n) c(op, `${n} ${op === 'add' ? 'added' : op === 'patch' ? 'patched' : 'removed'}`); } break;
    case 'dream': c('proposals', plural(v.proposals.length, 'proposal')); c('mode', v.applied ? 'applied' : 'preview', v.applied ? 'warn' : ''); break;
    case 'proposal': case 'skill': c('state', v.label, v.tone); break;
    case 'skills': c('count', plural(v.items.length, 'skill')); break;
    case 'schedules': if (v.items.length === 1 && v.items[0].next) c('next', `next ${shortTime(v.items[0].next)}`, '', `Next run ${v.items[0].next}`); else if (v.items.length !== 1) c('count', plural(v.items.length, 'schedule')); break;
    case 'next': c('next', v.title, v.tone); break;
    case 'mcplist': c('count', plural(v.servers.length, 'server')); break;
    case 'mcpresult': c('types', [...new Set(v.parts.map(p => p.type))].join(', ') || 'empty', v.error ? 'bad' : ''); break;
    case 'answer': if (v.tone === 'warn') c('answer', 'declined', 'warn'); else if (v.shown) c('answer', 'shown'); else if (name === 'secret_request') c('answer', 'stored', 'ok'); else if (name !== 'notify') c('answer', 'answered', 'ok'); break;
    case 'code': if (name === 'read' && v.lines.length) c('range', `${v.lines[0].n}\u2013${v.lines.at(-1).n}`, '', `Lines ${v.lines[0].n} to ${v.lines.at(-1).n}`); break;
    case 'terminals': c('count', plural(v.items.length, 'terminal')); break;
    case 'kv': if (v.chip) c('resource', v.chip.text, v.chip.tone); break;
  }
  return chips;
}
const shortTime = iso => { const d = new Date(iso); return isNaN(d) ? String(iso) : d.toISOString().slice(0, 16).replace('T', ' ') + ' UTC'; };

/** A browser screenshot ID the controller makes: shot-<uuid>. Only such an ID goes into the image address. (Defined in images.js.) */
export {shotId};
/**
 * The browser tool's JSON output (M58): open {title}; read {title, text, offset, next_offset}; screenshot {id, path, title}. Returns
 * {kind: 'browser', title, text, offset, next, shot} or null when the output is not that JSON (an error stays text).
 */
export function browserView(output) {
  let j; try { j = JSON.parse(String(output ?? '').trim()); } catch { return null; }
  if (!j || typeof j !== 'object' || Array.isArray(j)) return null;
  const title = typeof j.title === 'string' ? j.title : '';
  // M7.32: a screenshot stored as an attachment carries attachment_id; that address is preferred, the screenshot ID is the fallback.
  const shot = shotId(j.id), att = attachmentId(j.attachment_id);
  return {kind: 'browser', title, text: typeof j.text === 'string' ? j.text : null, offset: Number.isFinite(j.offset) ? j.offset : null,
    next: Number.isFinite(j.next_offset) ? j.next_offset : null,
    shot: att ? {id: shot, att, src: attachmentSrc(att)} : shot ? {id: shot, att: '', src: screenshotSrc(shot)} : null, notes: []};
}

// "[0-3 of 120 lines] continue with offset 3" -> "Lines 1-3 of 120; the file continues (offset 3)."
function readNote(l) {
  const m = /^\[(\d+)-(\d+) of (\d+) lines\]\s*(.*)$/.exec(l.trim());
  if (!m) return l.trim();
  const range = Number(m[2]) > Number(m[1]) ? `Lines ${Number(m[1]) + 1}\u2013${m[2]} of ${m[3]}` : `No lines of ${m[3]}`;
  const more = /end of file/.test(m[4]) ? ', to the end of the file.' : /offset (\d+)/.test(m[4]) ? `; the file continues (next offset ${/offset (\d+)/.exec(m[4])[1]}).` : '.';
  return range + more;
}

/** managed_shell: "exit N applied [..] denied [..]\n<stdout>\nstderr:\n<stderr>"; tests: "exit N\n<stdout>\n<stderr>". */
export function terminalView(output) {
  const {reason, rest} = unconfinedOf(output);
  let out = stripAnsi(rest), exit = null, applied = '', denied = '';
  const m = /^exit (-?\d+)(?: applied (\[.*?\]) denied (\[.*?\]))?\n?/.exec(out);
  if (m) { exit = Number(m[1]); applied = m[2] ?? ''; denied = m[3] ?? ''; out = out.slice(m[0].length); }
  const notes = [];
  const network = m?.[2] !== undefined ? /^\[sandbox network: ([^\]\r\n]+)\]\r?\n?/.exec(out) : null;
  if (network) { notes.push(`Sandbox network: ${network[1]}`); out = out.slice(network[0].length); }
  out = out.replace(/\n?\[non-zero exit; inspect stderr and fix before retrying\]\s*$/, '');
  const trunc = /\n?\[output truncated at [^\]]*\]\n?/.exec(out); if (trunc) { notes.push(trunc[0].trim().replace(/^\[|\]$/g, '')); out = out.replace(trunc[0], '\n'); }
  let stderr = '';
  const i = out.indexOf('\nstderr:\n');
  if (i >= 0) { stderr = out.slice(i + 9); out = out.slice(0, i); }
  const list = v => (v && v !== '[]' ? v.replace(/^\[|\]$/g, '').replace(/"/g, '') : '');
  if (list(applied)) notes.push(`Applied: ${list(applied)}`);
  if (list(denied)) notes.push(`Denied: ${list(denied)}`);
  if (reason) notes.unshift(`Ran without the sandbox: ${reason}`);
  return {kind: 'terminal', exit, stdout: out.replace(/^\n+|\n+$/g, ''), stderr: stderr.replace(/^\n+|\n+$/g, ''), notes, unconfined: reason};
}

/** The edit the agent asked for, from the arguments: removed lines, then added lines. Null when the arguments hold no old/new text. */
export function argsDiff(name, args) {
  if (!['attributed_edit', 'edit'].includes(name) || !args || typeof args !== 'object') return null;
  if (typeof args.old_string !== 'string' && typeof args.new_string !== 'string') return null;
  const del = typeof args.old_string === 'string' && args.old_string !== '' ? args.old_string.split('\n').map(t => ({k: 'del', t: '- ' + t})) : [];
  const add = typeof args.new_string === 'string' && args.new_string !== '' ? args.new_string.split('\n').map(t => ({k: 'add', t: '+ ' + t})) : [];
  return [...del, ...add];
}

/** Content a write or a whole-file edit sends, as code lines. */
export function argsContent(name, args) {
  if (!args || typeof args !== 'object') return null;
  const c = name === 'write' ? args.content : ['attributed_edit', 'edit'].includes(name) ? args.after : undefined;
  if (typeof c !== 'string') return null;
  return {lang: langOf(args.path ?? args.file_path), lines: c.replace(/\n$/, '').split('\n').map((t, i) => ({n: i + 1, t}))};
}

/** The first n lines of a block when it is longer, and how many there are. */
export function collapse(lines, limit = 20) {
  const all = Array.isArray(lines) ? lines : [];
  return {shown: all.length > limit ? all.slice(0, limit) : all, total: all.length, cut: Math.max(0, all.length - limit)};
}

/** The exact data: arguments as JSON text and the output text, unchanged. */
export function rawOf(call) {
  const c = call ?? {};
  let args = '';
  if (c.args !== null && c.args !== undefined) { try { args = typeof c.args === 'string' ? c.args : JSON.stringify(c.args, null, 2); } catch { args = String(c.args); } }
  return {args, output: String(c.output ?? ''), entry: typeof c.raw === 'string' ? c.raw : ''};
}

/** Text the Copy button puts on the clipboard: the stored entry when there is one, else {name, arguments, output} as JSON. */
export function rawCopyText(call) {
  const c = call ?? {};
  if (typeof c.raw === 'string' && c.raw) return c.raw;
  return JSON.stringify({name: c.name ?? '', arguments: c.args ?? null, output: c.output ?? ''}, null, 2);
}

/** The diff kind of a unified diff line, re-exported for components. */
export {diffKind};

/** Card transcript runs (GET /api/cards/:id/transcript `runs`, newest first) as select options, labelled with session time and status. */
export function runChoices(runs, sessions, current) {
  const byId = new Map((sessions ?? []).map(s => [s.id, s]));
  if (current?.id) byId.set(current.id, {...byId.get(current.id), ...current});
  return (Array.isArray(runs) ? runs : []).map((id, i) => {
    const s = byId.get(id);
    const when = s?.created_at ? new Date(s.created_at) : null;
    const time = when && !isNaN(when) ? when.toISOString().slice(0, 16).replace('T', ' ') : '';
    return {value: id, label: `${i === 0 ? 'Latest run' : `Run ${runs.length - i}`}${time ? `, ${time} UTC` : ''}`, sub: `${s?.status ?? 'status not loaded'} | ${id.replace(/^ses-/, '').slice(0, 8)}`};
  });
}

// The controller records the text next to tool calls as "assistant_progress", before the rows of those calls. To a reader it is assistant text.
export const shownRole = role => (role === 'assistant_progress' ? 'assistant' : String(role ?? ''));

/**
 * A recorded chat transcript as the chat shows it live: the tool rows recorded between a user message and the assistant answer sit inside that
 * answer, before its text. Text that came next to the calls is a {kind: 'progress', text} part in its place among them. Rows with no answer
 * after them stay a message of their own (role "tool", or "assistant" when they have such text). An assistant entry that repeats the user
 * message before it, with no tool call between, is marked echo.
 */
export function chatHistory(entries) {
  const out = []; let pending = [], pendingAt = null, pendingFlags = {}, lastUser = null, turn;
  const unanswered = () => ({role: pending.some(c => c.kind === 'progress') ? 'assistant' : 'tool', at: pendingAt, text: '', tools: pairCalls(pending), echo: false, ...pendingFlags});
  // M7.32: an "attachments" entry ({"ids": [...]}) right after a user entry becomes that message's attachments.
  for (const e of foldAttachments(entries)) {
    const role = String(e?.role ?? ''), text = String(e?.text ?? '');
    if (['user', 'steer', 'queued', 'forge_event'].includes(role)) turn = e?.index;
    const flags = {...(turn !== undefined ? {turn} : {}), ...(e?.reverted ? {reverted: true, redoable: !!e.redoable} : {})};
    // M773: a "subagent" entry is a block among the tool calls. The controller records no task row for a task that started a child, so a
    // recorded task row is a refused task and stays as it is.
    // M775: message and child_card entries sit among the tool calls too; messages join their agent_message call (pairCalls).
    const sub = role === 'subagent' ? parseSubagentEntry(text) : role === 'message' ? parseMessageEntry(text) : role === 'child_card' ? parseChildCard(text) : role === 'tool_approval' ? parseApproval(text) : role === 'assistant_progress' ? {kind: 'progress', text} : null;
    if (role === 'tool' || sub) {
      if (!pending.length) { pendingAt = e?.at ?? null; pendingFlags = flags; }
      pending.push(sub ?? parseToolEntry(text)); continue;
    }
    if (role === 'assistant' || role === 'assistant_interrupted') {
      const interrupted = role === 'assistant_interrupted';
      const echo = !interrupted && !pending.length && lastUser !== null && lastUser.trim() === text.trim() && !text.startsWith('/');
      out.push({role: 'assistant', at: e?.at, text, tools: pairCalls(pending), echo, ...(interrupted ? {interrupted} : {}), ...flags}); pending = []; lastUser = null; continue;
    }
    if (pending.length) { out.push(unanswered()); pending = []; lastUser = null; }
    // M7.31: an interaction entry is JSON {id, kind, title}; the page reads the row by id for its payload and outcome.
    const ref = role === 'interaction' ? parseInteraction(text) : null;
    out.push({role, at: e?.at, text, tools: [], echo: false, ...flags, ...(ref ? {ref} : {}), ...(['steer', 'queued', 'forge_event'].includes(role) ? {delivered: true} : {}), ...(role === 'user' && e?.attachments?.length ? {attachments: e.attachments} : {})});
    if (role !== 'harness_notice') lastUser = role === 'user' ? text : null;
  }
  if (pending.length) out.push(unanswered());
  return out;
}

/** Group transcript entries into rendered items: messages, and tool calls parsed with parseToolEntry. */
export function transcriptItems(entries) {
  // M7.32: "attachments" entries fold into the user entry before them (attachments: [ids]); i is the index in the folded list.
  let step = 0;
  // M773: a "subagent" entry is {role: 'subagent', sub}.
  // M775: a "message" entry is {role: 'message', msg}; one next to the agent_message call that made it joins that call (call.messages) and
  // the call draws as the conversation line. A "child_card" entry is {role: 'child_card', child}.
  const items = foldAttachments(entries).map((e, i) => (e?.role === 'tool' ? {i, at: e.at, role: 'tool', call: parseToolEntry(e.text), step: step++}
    : e?.role === 'tool_approval' && parseApproval(e.text) ? {i, at: e.at, role: 'tool_approval', approval: parseApproval(e.text), reverted: e.reverted}
    : e?.role === 'message' && parseMessageEntry(e.text) ? {i, at: e.at, role: 'message', msg: parseMessageEntry(e.text)}
    : e?.role === 'child_card' && parseChildCard(e.text) ? {i, at: e.at, role: 'child_card', child: parseChildCard(e.text)}
    : e?.role === 'subagent' && parseSubagentEntry(e.text) ? {i, at: e.at, role: 'subagent', sub: parseSubagentEntry(e.text)}
    : e?.role === 'interaction' && parseInteraction(e.text) ? {i, at: e.at, role: 'interaction', text: String(e.text ?? ''), ref: parseInteraction(e.text)}
    : e?.role === 'run_model' ? {i, at: e.at, role: 'run_model', runModel: jsonOf(e.text)}
    : {i, at: e?.at, role: shownRole(e?.role), text: String(e?.text ?? ''), ...(e?.role === 'user' && e?.attachments?.length ? {attachments: e.attachments} : {})}));
  const {byCall, paired} = pairMessages(items, x => (x.role === 'tool' ? x.call : null), x => (x.role === 'message' ? x.msg : null));
  return items.flatMap((x, k) => (paired.has(k) ? [] : byCall.has(k) ? [{...x, call: {...x.call, messages: byCall.get(k)}}] : [x]));
}

/** M775: pair the messages in a list of recorded calls (chat history) with their agent_message calls; unpaired messages stay in place. */
export function pairCalls(list) {
  const {byCall, paired} = pairMessages(list, c => (c?.kind === 'message' || c?.kind === 'subagent' || c?.kind === 'child_card' || c?.kind === 'progress' ? null : c), c => (c?.kind === 'message' ? c : null));
  return (list ?? []).flatMap((c, k) => (paired.has(k) ? [] : byCall.has(k) ? [{...c, messages: byCall.get(k)}] : [c]));
}
