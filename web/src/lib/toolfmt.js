// Tool calls as people read them (M7.28). One formatter for the chat stream, recorded chat sessions, card run transcripts and the Sessions view.
// A recorded tool entry is JSON {name, arguments, output}; older controllers stored the bare output text. A row shows a one-line summary built from
// the arguments, a formatted view of the output when expanded, and the exact data only when the operator asks for it (Raw). Pure: no DOM.
import {splitPatch, diffKind} from './git.js';
import {parseEntry as parseInteraction} from './interactions.js';
import {shotId, attachmentId, attachmentSrc, foldAttachments} from './images.js';
import {parseSubagentEntry} from './subagents.js';
import {parseMessageEntry, parseChildCard, pairMessages} from './messages.js';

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
        return {name: j.name || '', args: parseArgs(j.arguments), output: str(j.output), legacy: false, raw};
      }
    } catch { /* not a structured entry */ }
  }
  return {name: '', args: null, output: raw, legacy: true, raw};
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

/**
 * The expanded view of a call's output. kinds: empty, text, code {lang, lines:[{n, t}]}, diff {lines:[{k, t}]}, terminal {exit, stdout, stderr},
 * table {cols, rows}, kv {pairs}. notes are short lines shown under the block (continuation, recorded revision).
 */
export function formatOutput(name, args, output, {status = ''} = {}) {
  const out = String(output ?? '');
  const a = args && typeof args === 'object' && !Array.isArray(args) ? args : {};
  if (status === 'running') return {kind: 'empty', text: 'Waiting for the result...'};
  if (!out.trim()) return {kind: 'empty', text: 'The tool returned no output.'};
  if (status === 'error' || status === 'denied' || status === 'awaiting' || isErrorOutput(out)) return textView(out, {tone: status === 'error' || isErrorOutput(out) ? 'bad' : 'warn'});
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
      return {kind: 'diff', lines: ls.filter(l => l !== '').map(t => ({k: t.startsWith('+') ? 'add' : t.startsWith('-') ? 'del' : 'ctx', t})), notes: head ? [head] : [], empty: 'The controller recorded no changed lines.'};
    }
    case 'git_diff': {
      const files = splitPatch(out);
      if (!files.length) return textView(out);
      return {kind: 'diff', lines: files.flatMap(f => f.lines), notes: [`${plural(files.length, 'file')} changed`]};
    }
    case 'managed_shell': case 'shell': case 'bash': case 'tests': case 'run_tests': return terminalView(out);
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
  if (pj !== null) return {kind: 'code', lang: 'json', lines: pj.split('\n').map((t, i) => ({n: i + 1, t})), notes: [], numbered: false};
  return textView(out);
}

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
    shot: att ? {id: shot, att, src: attachmentSrc(att)} : shot ? {id: shot, att: '', src: `/api/screenshots/${encodeURIComponent(shot)}`} : null, notes: []};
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
  let out = String(output ?? ''), exit = null, applied = '', denied = '';
  const m = /^exit (-?\d+)(?: applied (\[.*?\]) denied (\[.*?\]))?\n?/.exec(out);
  if (m) { exit = Number(m[1]); applied = m[2] ?? ''; denied = m[3] ?? ''; out = out.slice(m[0].length); }
  const notes = [];
  out = out.replace(/\n?\[non-zero exit; inspect stderr and fix before retrying\]\s*$/, '');
  const trunc = /\n?\[output truncated at [^\]]*\]\n?/.exec(out); if (trunc) { notes.push(trunc[0].trim().replace(/^\[|\]$/g, '')); out = out.replace(trunc[0], '\n'); }
  let stderr = '';
  const i = out.indexOf('\nstderr:\n');
  if (i >= 0) { stderr = out.slice(i + 9); out = out.slice(0, i); }
  const list = v => (v && v !== '[]' ? v.replace(/^\[|\]$/g, '').replace(/"/g, '') : '');
  if (list(applied)) notes.push(`Applied: ${list(applied)}`);
  if (list(denied)) notes.push(`Denied: ${list(denied)}`);
  return {kind: 'terminal', exit, stdout: out.replace(/^\n+|\n+$/g, ''), stderr: stderr.replace(/^\n+|\n+$/g, ''), notes};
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

/**
 * A recorded chat transcript as the chat shows it live: the tool rows recorded between a user message and the assistant answer sit inside that
 * answer, before its text. Tool rows with no answer after them stay a message of their own (role "tool"). An assistant entry that repeats the user
 * message before it, with no tool call between, is marked echo.
 */
export function chatHistory(entries) {
  const out = []; let pending = [], pendingAt = null, pendingFlags = {}, lastUser = null, turn;
  // M7.32: an "attachments" entry ({"ids": [...]}) right after a user entry becomes that message's attachments.
  for (const e of foldAttachments(entries)) {
    const role = String(e?.role ?? ''), text = String(e?.text ?? '');
    if (role === 'user') turn = e?.index;
    const flags = {...(turn !== undefined ? {turn} : {}), ...(e?.reverted ? {reverted: true, redoable: !!e.redoable} : {})};
    // M773: a "subagent" entry is a block among the tool calls. The controller records no task row for a task that started a child, so a
    // recorded task row is a refused task and stays as it is.
    // M775: message and child_card entries sit among the tool calls too; messages join their agent_message call (pairCalls).
    const sub = role === 'subagent' ? parseSubagentEntry(text) : role === 'message' ? parseMessageEntry(text) : role === 'child_card' ? parseChildCard(text) : null;
    if (role === 'tool' || sub) {
      if (!pending.length) { pendingAt = e?.at ?? null; pendingFlags = flags; }
      pending.push(sub ?? parseToolEntry(text)); continue;
    }
    if (role === 'assistant') {
      const echo = !pending.length && lastUser !== null && lastUser.trim() === text.trim() && !text.startsWith('/');
      out.push({role, at: e?.at, text, tools: pairCalls(pending), echo, ...flags}); pending = []; lastUser = null; continue;
    }
    if (pending.length) { out.push({role: 'tool', at: pendingAt, text: '', tools: pairCalls(pending), echo: false, ...pendingFlags}); pending = []; }
    // M7.31: an interaction entry is JSON {id, kind, title}; the page reads the row by id for its payload and outcome.
    const ref = role === 'interaction' ? parseInteraction(text) : null;
    out.push({role, at: e?.at, text, tools: [], echo: false, ...flags, ...(ref ? {ref} : {}), ...(role === 'user' && e?.attachments?.length ? {attachments: e.attachments} : {})}); lastUser = role === 'user' ? text : null;
  }
  if (pending.length) out.push({role: 'tool', at: pendingAt, text: '', tools: pairCalls(pending), echo: false, ...pendingFlags});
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
    : e?.role === 'message' && parseMessageEntry(e.text) ? {i, at: e.at, role: 'message', msg: parseMessageEntry(e.text)}
    : e?.role === 'child_card' && parseChildCard(e.text) ? {i, at: e.at, role: 'child_card', child: parseChildCard(e.text)}
    : e?.role === 'subagent' && parseSubagentEntry(e.text) ? {i, at: e.at, role: 'subagent', sub: parseSubagentEntry(e.text)}
    : e?.role === 'interaction' && parseInteraction(e.text) ? {i, at: e.at, role: 'interaction', text: String(e.text ?? ''), ref: parseInteraction(e.text)}
    : {i, at: e?.at, role: String(e?.role ?? ''), text: String(e?.text ?? ''), ...(e?.role === 'user' && e?.attachments?.length ? {attachments: e.attachments} : {})}));
  const {byCall, paired} = pairMessages(items, x => (x.role === 'tool' ? x.call : null), x => (x.role === 'message' ? x.msg : null));
  return items.flatMap((x, k) => (paired.has(k) ? [] : byCall.has(k) ? [{...x, call: {...x.call, messages: byCall.get(k)}}] : [x]));
}

/** M775: pair the messages in a list of recorded calls (chat history) with their agent_message calls; unpaired messages stay in place. */
export function pairCalls(list) {
  const {byCall, paired} = pairMessages(list, c => (c?.kind === 'message' || c?.kind === 'subagent' || c?.kind === 'child_card' ? null : c), c => (c?.kind === 'message' ? c : null));
  return (list ?? []).flatMap((c, k) => (paired.has(k) ? [] : byCall.has(k) ? [{...c, messages: byCall.get(k)}] : [c]));
}
