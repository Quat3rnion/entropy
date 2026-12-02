// Pure helpers for the Chat view, tool permissions and agent scopes (M7.9). No network, no DOM.
import {shortId} from './format.js';
import {toolSummary, summaryText, parseArgs} from './toolfmt.js';

// ================= Chat =================
export const MAX_TOOL_LINE = 1200;
export const bound = (text, max = MAX_TOOL_LINE) => { const s = String(text ?? ''); return s.length > max ? {text: s.slice(0, max), cut: s.length - max} : {text: s, cut: 0}; };

// POST /api/chat with input "/help" and no session answers one "/name: description" line per command. That is the only command catalog the controller offers.
export function parseHelp(text) {
  const out = [];
  for (const line of String(text ?? '').split('\n')) {
    const m = /^(\/[a-z][a-z0-9-]*):\s*(.*)$/.exec(line.trim());
    if (m && !out.some(x => x.name === m[1])) out.push({name: m[1], description: m[2]});
  }
  return out;
}

// The chat endpoint recognises a skill when its name is in the project scope of the extension catalog, plus the built-in "orchestrator".
// The skills chat recognises (controller chat(): every project-scope skill, plus user-scope skills that are trusted and enabled).
export function chatSkillRecords(project, user) {
  const ok = r => r?.trusted === true && r?.status === 'enabled';
  return [...(Array.isArray(project) ? project : []), ...(Array.isArray(user) ? user.filter(ok) : [])];
}

export function skillCatalog(records) {
  const seen = new Map();
  for (const r of Array.isArray(records) ? records : []) if (r?.kind === 'skill' && r.name && !seen.has(r.name)) seen.set(r.name, {name: r.name, description: r.source ?? '', status: r.status});
  if (!seen.has('orchestrator')) seen.set('orchestrator', {name: 'orchestrator', description: 'built in', status: 'enabled'});
  return [...seen.values()].sort((a, b) => a.name.localeCompare(b.name));
}

// The completion token at the caret. A command only counts at the very start of the message (the controller parses it there).
export function tokenAt(text, caret = String(text ?? '').length) {
  const s = String(text ?? ''), before = s.slice(0, caret);
  const cmd = /^(\s*)(\/[A-Za-z0-9-]*)$/.exec(before);
  if (cmd) return {kind: 'command', start: cmd[1].length, end: caret, query: cmd[2].slice(1)};
  const sk = /(^|[^A-Za-z0-9_-])\$([A-Za-z0-9_-]*)$/.exec(before);
  if (sk) return {kind: 'skill', start: caret - sk[2].length - 1, end: caret, query: sk[2]};
  const tl = /(^|[^A-Za-z0-9_-])@([A-Za-z0-9_-]*)$/.exec(before);
  if (tl) return {kind: 'tool', start: caret - tl[2].length - 1, end: caret, query: tl[2]};
  return null;
}

// GET /api/tools answers names (older controllers) or {name, description, input_schema} records (e9503d7 and later). Only the names are used here.
export const toolNames = r => (Array.isArray(r) ? [...new Set(r.map(x => (typeof x === 'string' ? x : x && typeof x.name === 'string' ? x.name : '')).filter(Boolean))].sort() : []);
export function suggest(token, commands, skills, limit = 8, tools = []) {
  if (!token) return [];
  const q = token.query.toLowerCase(), list = token.kind === 'command' ? commands : token.kind === 'tool' ? (tools ?? []).map(n => ({name: n, description: 'built-in tool'})) : skills;
  const name = x => (token.kind === 'command' ? x.name.slice(1) : x.name).toLowerCase();
  const starts = list.filter(x => name(x).startsWith(q)), has = list.filter(x => !name(x).startsWith(q) && name(x).includes(q));
  return [...starts, ...has].slice(0, limit).map(x => ({kind: token.kind, name: x.name, insert: token.kind === 'command' ? x.name : token.kind === 'tool' ? '@' + x.name : '$' + x.name, description: x.description}));
}

export function applySuggestion(text, token, item) {
  const s = String(text ?? ''), tail = s.slice(token.end);
  // A tool takes a JSON object right after its name, so the object is started and the caret put inside the braces.
  if (item.kind === 'tool' && !/^\s*\{/.test(tail)) { const head = s.slice(0, token.start) + item.insert + ' {'; return {text: head + '}' + tail, caret: head.length}; }
  const gap = /^\s/.test(tail) ? '' : ' ';
  const head = s.slice(0, token.start) + item.insert + gap;
  return {text: head + tail, caret: head.length};
}

// The controller appends one block per executed tool to the response text: "name succeeded: <redacted excerpt>" (the excerpt can span lines and ends with
// "[output truncated]" when cut) or "name failed: <error>". Older controllers wrote "name: N bytes of output". Blocks are matched to the run_tool actions in
// order. A block ends at the next block or at a controller notice line. Nothing is rewritten: the excerpt is shown as the controller sent it.
export function splitToolLines(text, actions) {
  const runs = (actions ?? []).filter(a => a?.type === 'run_tool' && a.data?.name);
  const lines = String(text ?? '').split('\n'), keep = [], tools = [];
  let cur = null;
  const header = (line, name) => new RegExp('^' + name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '(?: (succeeded|failed))?: ?(.*)$').exec(line);
  for (const line of lines) {
    const run = runs[tools.length], m = run ? header(line, run.data.name) : null;
    if (m) { cur = {name: run.data.name, ok: m[1] === 'succeeded' ? true : m[1] === 'failed' ? false : null, args: run.data.arguments ?? {}, lines: [m[2]]}; tools.push(cur); continue; }
    if (cur && /^(Approval request .* is pending operator decision|Command .* was not executed)$/.test(line)) { cur = null; keep.push(line); continue; }
    if (cur) cur.lines.push(line); else keep.push(line);
  }
  for (const t of tools) {
    let out = t.lines.join('\n'), truncated = false;
    if (/\n?\[output truncated\]\s*$/.test(out)) { truncated = true; out = out.replace(/\n?\[output truncated\]\s*$/, ''); }
    t.output = out.replace(/\s+$/, ''); t.truncated = truncated; t.line = t.output; delete t.lines;
  }
  return {text: keep.join('\n'), tools};
}

const TITLES = {set_goal: 'Set goal', dispatch: 'Dispatch tick', pause: 'Pause session', cancel: 'Stop session', ready_card: 'Mark card ready', create_card: 'Create card', run_tool: 'Run tool', ask_approval: 'Approval request', unknown_command: 'Unknown command', none: 'No action'};
// An orchestrator action as an inspectable card. The controller applies actions itself and does not report whether each one succeeded.
export function actionInfo(a) {
  const type = a?.type ?? 'unknown', d = a?.data;
  const base = {type, title: TITLES[type] ?? type, tone: 'info', detail: '', json: JSON.stringify(a ?? null, null, 2)};
  switch (type) {
    case 'set_goal': return {...base, detail: String(d ?? '')};
    case 'dispatch': return {...base, detail: 'The controller ran a dispatch tick for this project.'};
    case 'pause': return {...base, detail: 'The controller set the selected session to waiting.'};
    case 'cancel': return {...base, tone: 'warn', detail: 'The controller marked the selected session stopped.'};
    case 'ready_card': return {...base, detail: `Card ${shortId(d)}`};
    case 'create_card': return {...base, detail: `${d?.title ?? ''} (priority ${d?.priority ?? 0})`};
    // M7.28: a summary of the call, not its raw arguments; the exact action is behind Raw.
    case 'run_tool': return {...base, tone: 'warn', detail: `@${d?.name ?? '?'}: ${summaryText(toolSummary(d?.name ?? '', parseArgs(d?.arguments ?? {})))}`};
    case 'ask_approval': return {...base, tone: 'warn', detail: `Approval ${shortId(d?.id)} waits for an operator decision in Control Center, Tool permissions.`};
    case 'unknown_command': return {...base, tone: 'bad', detail: `${d ?? ''} was not executed.`};
    default: return base;
  }
}
// What the controller told us about an action. Only a tool run carries a result; the rest are requests the controller applies without reporting back.
export function actionStatus(a, tools = [], index = 0) {
  switch (a?.type) {
    case 'run_tool': { const t = tools[index]; return !t ? {label: 'no result returned', tone: 'unknown'} : t.ok === true ? {label: 'succeeded', tone: 'ok'} : t.ok === false ? {label: 'failed', tone: 'bad'} : {label: 'ran (no status)', tone: 'info'}; }
    case 'unknown_command': return {label: 'not executed', tone: 'bad'};
    case 'ask_approval': return {label: 'waiting for you', tone: 'warn'};
    case 'none': return {label: 'nothing to do', tone: 'unknown'};
    default: return {label: 'requested, outcome not reported', tone: 'info'};
  }
}
export const visibleActions = actions => (Array.isArray(actions) ? actions : []).filter(a => a && a.type !== 'none');

// One turn of this page, built only from what the controller returned.
export function makeTurn(input, response, at = new Date().toISOString()) {
  const r = response ?? {}, split = splitToolLines(r.text, r.actions);
  const model = typeof r.model === 'string' && r.model.trim() ? r.model : null, modelError = typeof r.error === 'string' && r.error.trim() ? r.error : null;
  // model is the provider/model that answered and error a controller error, both nullable. With either set the text is not an echo.
  return {at, input, text: split.text, tools: split.tools, actions: Array.isArray(r.actions) ? r.actions : [], commands: r.commands ?? [], skills: r.skills ?? [], toolCalls: r.tool_calls ?? [], model, modelError,
    echo: !model && !modelError && split.text.trim() === String(input).trim() && !(r.commands ?? []).length};
}

// ================= Tool permissions =================
export const PERMISSIONS = ['allow', 'ask', 'deny'];

// GET /api/permissions/:agent answers the policy directly: {default, rules}. A different shape is an error, not a guess.
export function permissionSet(set) {
  if (!set || typeof set !== 'object' || !PERMISSIONS.includes(set.default) || !Array.isArray(set.rules)) throw new Error('The controller answered with an unexpected permission shape.');
  return {default: set.default, rules: set.rules.map(x => ({pattern: String(x.pattern), permission: PERMISSIONS.includes(x.permission) ? x.permission : 'deny'}))};
}

// Only a trailing * is a wildcard. Anything else is an exact tool name.
export function patternProblem(p) {
  const s = String(p ?? '');
  if (!s.trim()) return 'Enter a tool name or a prefix ending in *.';
  if (s !== s.trim() || /\s/.test(s)) return 'A pattern has no spaces.';
  if (s.includes('*') && (s.indexOf('*') !== s.length - 1)) return 'Only one * is allowed, and only at the end (a prefix such as read*).';
  if (s === '*') return '';
  return '';
}

export function rulesProblem(rules) {
  const seen = new Map();
  for (const [i, r] of rules.entries()) {
    const p = patternProblem(r.pattern); if (p) return `Rule ${i + 1}: ${p}`;
    if (seen.has(r.pattern)) return `Rule ${i + 1} repeats the pattern of rule ${seen.get(r.pattern) + 1}. The first one wins, so the second does nothing.`;
    seen.set(r.pattern, i);
  }
  return '';
}

// Mirror of the controller's rule: an exact name wins; otherwise the longest matching prefix; among equal prefixes the first rule; otherwise the default.
export function evaluatePermission(set, tool) {
  let best = null;
  for (const [i, r] of set.rules.entries()) {
    if (r.pattern.endsWith('*')) {
      const prefix = r.pattern.slice(0, -1);
      if (tool.startsWith(prefix) && (!best || prefix.length > best.len)) best = {len: prefix.length, i, permission: r.permission};
    } else if (r.pattern === tool) return {permission: r.permission, rule: i, why: `exact rule ${i + 1} (${r.pattern})`};
  }
  return best ? {permission: best.permission, rule: best.i, why: `longest matching prefix, rule ${best.i + 1} (${set.rules[best.i].pattern})`} : {permission: set.default, rule: -1, why: 'no rule matches, so the default applies'};
}

export const permissionPayload = (def, rules) => ({default: def, rules: rules.map(r => ({pattern: r.pattern.trim(), permission: r.permission}))});
export const sameSet = (a, b) => !!a && !!b && a.default === b.default && JSON.stringify(a.rules) === JSON.stringify(b.rules);

// Agent names for the permission select: every defined agent plus the orchestrator. Permissions are keyed by agent name.
export function permissionAgents({orchestrator = 'orchestrator', agents = [], globals = [], project = []} = {}) {
  const m = new Map();
  const add = (name, why) => { if (name) m.set(name, [...(m.get(name) ?? []), why]); };
  add(orchestrator, 'orchestrator');
  for (const a of globals) add(a.name, 'global agent');
  for (const a of project) add(a.name, a.scope === 'global' ? 'global agent' : 'project agent');
  for (const a of agents) add(a.name, 'defined agent');
  return [...m.entries()].sort((a, b) => a[0].localeCompare(b[0])).map(([name, why]) => ({value: name, label: name, sub: [...new Set(why)].join(' | ')}));
}

// ================= Agent scopes =================
export const isGlobalScope = s => s === 'global';
export const isProjectScope = s => !!s && typeof s === 'object' && typeof s.project === 'string';

// GET /api/projects/:id/agents lists inheritable globals (scope "global") with project definitions in place of same-named ones, then project-only agents.
// A project definition is an override when a global agent with that name exists.
export function agentGroups(globals, projectList) {
  const g = Array.isArray(globals) ? globals : [], p = Array.isArray(projectList) ? projectList : [], names = new Set(g.map(x => x.name));
  const own = p.filter(x => isProjectScope(x.scope));
  return {
    inherited: p.filter(x => isGlobalScope(x.scope)),
    overrides: own.filter(x => names.has(x.name)),
    projectOnly: own.filter(x => !names.has(x.name)),
    overridden: g.filter(x => own.some(o => o.name === x.name)).map(x => x.name)
  };
}

export const toolsOf = text => String(text ?? '').split(',').map(x => x.trim()).filter(Boolean);
export const agentPayload = (f, scope) => ({name: f.name.trim(), soul_md: f.soul_md, system_prompt: f.system_prompt, model: f.model.trim(), tool_allow: toolsOf(f.tools), scope});
export const agentToForm = d => ({name: d.name, soul_md: d.soul_md, system_prompt: d.system_prompt, model: d.model, tools: (d.tool_allow ?? []).join(', ')});
export const promptProblem = f => (String(f.system_prompt ?? '').trim() ? '' : 'Enter a system prompt. The controller refuses an agent without one.');
export const agentProblem = f => (!f.name.trim() ? 'Enter a name.' : !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(f.name.trim()) ? 'Use letters, digits, dots, dashes and underscores, starting with a letter or digit.' : promptProblem(f));
