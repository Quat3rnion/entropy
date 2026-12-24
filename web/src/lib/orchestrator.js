// Pure helpers for the Chat view, tool permissions and agent scopes (M7.9). No network, no DOM.
import {shortId} from './format.js';
import {conflictRows, mergeEdit} from './editConflict.js';
import {toolSummary, summaryText, parseArgs} from './toolfmt.js';
import {wildcard} from './toolcatalog.js';

// ================= Chat =================
export const MAX_TOOL_LINE = 1200;
export const bound = (text, max = MAX_TOOL_LINE) => { const s = String(text ?? ''); return s.length > max ? {text: s.slice(0, max), cut: s.length - max} : {text: s, cut: 0}; };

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
  const cmd = /^(\s*)(\/[A-Za-z0-9_.:-]*)$/.exec(before);
  if (cmd) return {kind: 'command', start: cmd[1].length, end: caret, query: cmd[2].slice(1)};
  const sk = /(^|[^A-Za-z0-9_-])\$([A-Za-z0-9_-]*)$/.exec(before);
  if (sk) return {kind: 'skill', start: caret - sk[2].length - 1, end: caret, query: sk[2]};
  const tl = /(^|[^A-Za-z0-9_-])@([A-Za-z0-9_-]*)$/.exec(before);
  if (tl) return {kind: 'tool', start: caret - tl[2].length - 1, end: caret, query: tl[2]};
  return null;
}

// GET /api/tools answers names (older controllers) or {name, description, input_schema} records (e9503d7 and later). Only the names are used here.
export const toolNames = r => (Array.isArray(r) ? [...new Set(r.map(x => (typeof x === 'string' ? x : x && typeof x.name === 'string' ? x.name : '')).filter(Boolean))].sort() : []);
export function commandWithArguments(text, commands) {
  const name = /^\s*(\/\S+)\s/.exec(text)?.[1];
  return commands?.find(x => x.name === name);
}
export const commandHint = (text, commands) => commandWithArguments(text, commands)?.argument_hint ?? '';
// M773: after @, the project's agents (agentCompletions in subagents.js: {name, description}) come first, then the tools.
export function suggest(token, commands, skills, limit = 8, tools = [], agents = []) {
  if (!token) return [];
  const q = token.query.toLowerCase(), list = token.kind === 'command' ? commands : token.kind === 'tool' ? [...(agents ?? []).map(a => ({...a, agent: true})), ...(tools ?? []).map(n => ({name: n, description: 'built-in tool'}))] : skills;
  const name = x => (token.kind === 'command' ? x.name.slice(1) : x.name).toLowerCase();
  const rank = l => [...l.filter(x => name(x).startsWith(q)), ...l.filter(x => !name(x).startsWith(q) && name(x).includes(q))].slice(0, limit);
  // Agents and tools are ranked and capped separately, so agents never push tools out of the list.
  return (token.kind === 'tool' ? [...rank(list.filter(x => x.agent)), ...rank(list.filter(x => !x.agent))] : rank(list)).map(x => ({kind: x.agent ? 'agent' : token.kind, name: x.name, insert: token.kind === 'command' ? x.name : token.kind === 'tool' ? '@' + x.name : '$' + x.name, description: x.description,
    ...(token.kind === 'command' ? {source: x.source, argument_hint: x.argument_hint, ...(x.conflict ? {conflict: x.conflict} : {})} : {})}));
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
export const PERMISSION_FIELDS = ['path', 'command', 'host', 'server', 'name', 'skill', 'agent'];

function permissionRule(rule) {
  const permission = PERMISSIONS.includes(rule.permission) ? rule.permission : 'deny';
  if (typeof rule.tool !== 'string') return {pattern: String(rule.pattern ?? '').trim(), permission};
  const result = {tool: rule.tool.trim(), permission};
  for (const field of PERMISSION_FIELDS) {
    const value = rule[field];
    if (typeof value === 'string' && value.trim()) result[field] = value;
  }
  if (rule.literal === true) result.literal = true;
  if (typeof rule.project === 'string' && rule.project) result.project = rule.project;
  return result;
}

// GET /api/permissions/:agent answers the policy directly: {default, rules}. A different shape is an error, not a guess.
export function permissionSet(set) {
  if (!set || typeof set !== 'object' || !PERMISSIONS.includes(set.default) || !Array.isArray(set.rules)) throw new Error('The controller answered with an unexpected permission shape.');
  return permissionPayload(set.default, set.rules, set.order);
}

export const permissionOrder = (rules, order) => rules.some(r => typeof r.tool === 'string') ? 'last_match' : order ?? (rules.length ? 'legacy' : 'last_match');

// Only a trailing * is a wildcard. Anything else is an exact tool name.
export function patternProblem(p) {
  const s = String(p ?? '');
  if (!s.trim()) return 'Enter a tool name or a prefix ending in *.';
  if (s !== s.trim() || /\s/.test(s)) return 'A pattern has no spaces.';
  if (s.includes('*') && (s.indexOf('*') !== s.length - 1)) return 'Only one * is allowed, and only at the end (a prefix such as read*).';
  if (s === '*') return '';
  return '';
}

export function rulesProblem(rules, order) {
  const legacy = permissionOrder(rules, order) === 'legacy';
  const seen = new Map();
  for (const [i, r] of rules.entries()) {
    if (typeof r.tool === 'string') {
      if (!r.tool || /\s/.test(r.tool)) return `Rule ${i + 1}: Enter a tool name or glob without spaces.`;
      continue;
    }
    const p = patternProblem(r.pattern); if (p) return `Rule ${i + 1}: ${p}`;
    if (legacy && seen.has(r.pattern)) return `Rule ${i + 1} repeats the pattern of rule ${seen.get(r.pattern) + 1}. The first one wins, so the second does nothing.`;
    seen.set(r.pattern, i);
  }
  return '';
}

// The same matcher as the controller (lib/toolcatalog.js ports `wildcard` from tool_permissions.rs).
const permissionGlob = wildcard;
const asciiLower = s => s.replace(/[A-Z]/g, c => c.toLowerCase());

// The preview accepts one already normalized resource.
export function evaluatePermission(set, tool, resource = {}) {
  const orderedMatch = r => {
    if (typeof r.tool !== 'string' || (r.project && r.project !== resource.project)) return false;
    const match = (pattern, value) => r.literal ? pattern === value : permissionGlob(pattern, value);
    return match(r.tool, tool) && PERMISSION_FIELDS.every(field => {
      if (!r[field]) return true;
      if (typeof resource[field] !== 'string' || !resource[field]) return false;
      let pattern = r[field], value = resource[field];
      if (field === 'host' && !r.literal) { pattern = asciiLower(pattern); value = asciiLower(value); }
      return match(pattern, value) || (!r.literal && field === 'command' && pattern.endsWith(' *') && match(pattern.slice(0, -2), value));
    });
  };
  if (permissionOrder(set.rules, set.order) === 'last_match') {
    const i = set.rules.findLastIndex(r => orderedMatch(r) || (typeof r.pattern === 'string' && (r.pattern.endsWith('*') ? tool.startsWith(r.pattern.slice(0, -1)) : r.pattern === tool)));
    if (i === -1) return {permission: set.default, rule: i, why: 'no rule matches, so the default applies'};
    const r = set.rules[i];
    return {permission: r.permission, rule: i, why: `last matching rule ${i + 1} (${r.tool ?? r.pattern})`};
  }
  let best = null;
  for (const [i, r] of set.rules.entries()) {
    if (typeof r.pattern !== 'string') continue;
    if (r.pattern.endsWith('*')) {
      const prefix = r.pattern.slice(0, -1);
      if (tool.startsWith(prefix) && (!best || prefix.length > best.len)) best = {len: prefix.length, i, permission: r.permission};
    } else if (r.pattern === tool) return {permission: r.permission, rule: i, why: `exact rule ${i + 1} (${r.pattern})`};
  }
  return best ? {permission: best.permission, rule: best.i, why: `longest matching prefix, rule ${best.i + 1} (${set.rules[best.i].pattern})`} : {permission: set.default, rule: -1, why: 'no rule matches, so the default applies'};
}

export const permissionPayload = (def, rules, order) => ({default: def, rules: rules.map(permissionRule), ...(order ? {order: permissionOrder(rules, order)} : {})});
export const RULE_ORDER_TEXT = {legacy: 'An exact name wins, then the longest prefix', last_match: 'The last rule that matches wins'};
/**
 * Continue an edit from a newer policy. mine is the edited policy, saved what it started from, raw the newer policy. The default, the rules
 * and their order are one policy: an edited policy stays complete, and parts of two policies are never mixed.
 */
export function adoptPolicy(mine, saved, raw) {
  const whole = set => ({...permissionPayload(set.default, set.rules, permissionOrder(set.rules, set.order))});
  const {form, changes} = mergeEdit(whole(mine), whole(saved), whole(permissionSet(raw)), [['default', 'rules', 'order']]);
  return {policy: form, rows: conflictRows(changes, {default: 'Default', rules: 'Rules', order: 'Rule order'}, ({field, value}) =>
    (field === 'rules' ? value.map((r, i) => `${i + 1}. ${JSON.stringify(r)}`).join('\n') || 'No rules' : field === 'order' ? RULE_ORDER_TEXT[value] : undefined))};
}
export const sameSet = (a, b) => !!a && !!b && a.default === b.default && permissionOrder(a.rules, a.order) === permissionOrder(b.rules, b.order) && JSON.stringify(a.rules.map(permissionRule)) === JSON.stringify(b.rules.map(permissionRule));

// Agent names for the permission select: every defined agent, the orchestrator and the implicit card worker. Permissions are keyed
// by agent name. A card run without an agent definition runs as "worker" (card_run_lifecycle/execute.rs), so its policy and any
// "Always for this project" grant live under that name even when no agent of that name is defined (t_f72b10cd).
export const IMPLICIT_WORKER = 'worker';
export function permissionAgents({orchestrator = 'orchestrator', agents = [], globals = [], project = []} = {}) {
  const m = new Map();
  const add = (name, why) => { if (name) m.set(name, [...(m.get(name) ?? []), why]); };
  add(orchestrator, 'orchestrator');
  add(IMPLICIT_WORKER, 'card worker without a definition');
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

export const toolsOf = text => (Array.isArray(text) ? text.map(x => String(x).trim()) : String(text ?? '').split(',').map(x => x.trim())).filter(Boolean);
export const agentPayload = (f, scope) => ({name: f.name.trim(), soul_md: f.soul_md, system_prompt: f.system_prompt, model: f.model.trim(), tool_allow: toolsOf(f.tools), scope,
  ...(f.planner_model ? {planner_model: f.planner_model} : {}), ...(f.editor_model ? {editor_model: f.editor_model} : {})});
export const agentToForm = d => ({name: d.name, soul_md: d.soul_md, system_prompt: d.system_prompt, model: d.model, tools: [...(d.tool_allow ?? [])],
  ...(d.planner_model ? {planner_model: d.planner_model} : {}), ...(d.editor_model ? {editor_model: d.editor_model} : {})});
export const promptProblem = f => (String(f.system_prompt ?? '').trim() ? '' : 'Enter a system prompt. The controller refuses an agent without one.');
export const agentProblem = f => (!f.name.trim() ? 'Enter a name.' : !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(f.name.trim()) ? 'Use letters, digits, dots, dashes and underscores, starting with a letter or digit.' : promptProblem(f));
