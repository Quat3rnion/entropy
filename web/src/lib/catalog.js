// Pure helpers for the Skills, MCP servers and Plugins pages, the registry browser, dream history and the readiness checklist (M7.15). No network, no DOM.
//
// One model, three things:
//  - a SKILL is a SKILL.md knowledge document. An approved skill is loaded into chat only when named with $skill, and agents read it with skill_view. It is never executed.
//  - an MCP SERVER is an external tool server. It is metadata until an operator trusts it, connects it and marks single tools read-only. Only read-only tools are callable by agents (tool `mcp`).
//  - a PLUGIN is sandboxed Lua hook code with capability grants.
// The API path /api/extensions stays; the interface never presents it as a thing.

// ---------- wording ----------
export const SKILL_WHAT = 'A skill is a SKILL.md document: instructions for an agent. Once you approve it, its text is loaded into chat only when a message names it with $name, and agents can read it with the skill_view tool. It is text. It is never run as code.';
export const SKILL_CONSENT = 'I have read this skill. I understand it is instructions that will be put in front of a model when it is named, and that it is never executed.';
export const MCP_WHAT = 'An MCP server is an external program or service that offers tools. Until you trust it, it is only a record. After you trust it you can connect it, and then you mark each tool read-only or leave it blocked. Only read-only tools can be called by agents, through the mcp tool.';
export const mcpConsent = t => (t?.kind === 'url'
  ? 'I trust this server. Connecting contacts a network endpoint: the controller will send requests to the address shown above.'
  : t?.kind === 'command'
    ? 'I trust this server. Connecting runs a process on the controller host: the program shown above will be started with the arguments shown.'
    : 'I trust this server. Connecting starts a process or contacts a network endpoint, as its configuration says.');
export const PLUGIN_WHAT = 'Plugins can run sandboxed Lua, WebAssembly, or a separate process. They can use only what you grant them through the SDK. WebAssembly is the default for packages; a separate process needs a higher trust level.';
export const SKILLS_SH_NOTE = 'skills.sh is third-party content. The index is built from its public sitemap. Nothing you find here is trusted or enabled automatically: Import only creates an untrusted proposal in your Installed list.';
export const MCP_SOURCES = [
  {id: 'mcp-registry', label: 'Official MCP Registry', badge: 'structured, recommended', note: 'The official registry lists packages and remote endpoints in a structured way. Import turns the first remote or package into a record; it never guesses a command for a package type it does not know.'},
  {id: 'mcpmarket', label: 'MCP Market', badge: 'listing only, third-party', note: 'MCP Market has no public API, and its terms do not authorise bulk scraping, so only its sitemap is listed. Its detail page is fetched only when you open one entry. Import needs the detail of that entry.'}
];

// ---------- records ----------
// A record's scope arrives as "user", {"project": id} or {"type": "user"|"project", "id": id}.
export function scopeOf(r) {
  const s = r?.scope;
  if (s === 'user' || s == null) return {type: 'user', id: ''};
  if (typeof s === 'string') return s.startsWith('project:') ? {type: 'project', id: s.slice(8)} : {type: 'user', id: ''};
  if (s.type === 'project') return {type: 'project', id: s.id ?? ''};
  if (s.project) return {type: 'project', id: s.project};
  return {type: 'user', id: ''};
}
export const scopeParam = scope => (scope === 'user' ? 'user' : String(scope ?? '').startsWith('prj') || scope ? String(scope) : 'user');
export const scopeText = (r, projectName = () => '', short = x => String(x).slice(0, 8)) => { const s = scopeOf(r); return s.type === 'user' ? 'user (every project)' : `project ${projectName(s.id) || short(s.id)}`; };
export const isTrusted = r => !!r && r.trusted === true && !!r.installed_at;
export const isProposal = r => !!r && !isTrusted(r);
export function statusLabel(r) {
  if (isProposal(r)) return r?.status === 'failed' ? {label: 'failed', tone: 'bad'} : {label: 'proposal: untrusted', tone: 'unknown'};
  return ({enabled: {label: 'enabled', tone: 'ok'}, disabled: {label: 'disabled', tone: 'warn'}, installed: {label: 'approved, not enabled', tone: 'info'}, failed: {label: 'failed', tone: 'bad'}})[r.status] ?? {label: 'status unknown', tone: 'unknown'};
}
export const sortRecords = list => [...(list ?? [])].sort((a, b) => (isTrusted(b) - isTrusted(a)) || String(a.name).localeCompare(String(b.name)));
export const filterRecords = (list, {scope = 'all', q = '', show = 'all'} = {}) => (list ?? []).filter(r => {
  const s = scopeOf(r);
  if (scope === 'user' && s.type !== 'user') return false; if (scope !== 'all' && scope !== 'user' && !(s.type === 'project' && s.id === scope)) return false;
  if (show === 'trusted' && !isTrusted(r)) return false; if (show === 'proposals' && isTrusted(r)) return false;
  const t = String(q ?? '').trim().toLowerCase(); return !t || [r.name, r.source, r.note].join(' ').toLowerCase().includes(t);
});
// Where a record came from, as one plain line.
export function originText(r) {
  const s = String(r?.source ?? '');
  if (s.startsWith('skills.sh:')) return {kind: 'skills.sh', text: `imported from skills.sh, ${s.slice(10)}`};
  if (s.startsWith('mcp-registry:')) return {kind: 'mcp-registry', text: `imported from the Official MCP Registry, ${s.slice(13)}`};
  if (s.startsWith('mcpmarket:')) return {kind: 'mcpmarket', text: `imported from MCP Market, ${s.slice(10)}`};
  if (s.startsWith('git:') || s.startsWith('path:') || s.startsWith('npm:')) return {kind: 'manual', text: `added by hand, ${s}`};
  return {kind: 'unknown', text: s ? `source ${s}` : 'source not recorded'};
}
export const installProblem = (consent, note) => (!consent ? 'Tick the box to approve it.' : !String(note ?? '').trim() ? 'Write a note that says why you trust this source.' : '');

// ---------- MCP records ----------
export function mcpView(r) {
  const c = r?.config && typeof r.config === 'object' ? r.config : {};
  const transport = typeof c.url === 'string' && c.url ? {kind: 'url', url: c.url, type: c.transport ?? 'http'} : typeof c.command === 'string' && c.command ? {kind: 'command', command: c.command, args: Array.isArray(c.args) ? c.args.map(String) : []} : null;
  const tools = (Array.isArray(c.tools) ? c.tools : []).filter(t => t && typeof t.name === 'string').map(t => ({name: t.name, description: String(t.description ?? ''), schema: t.inputSchema ?? null}));
  const access = c.access && typeof c.access === 'object' ? c.access : {};
  return {transport, envNames: Array.isArray(c.env_names) ? c.env_names.filter(x => typeof x === 'string') : [], tools, access, serverName: typeof c.server_name === 'string' ? c.server_name : '', testedAt: typeof c.tested_at === 'string' ? c.tested_at : '',
    tools_known: tools.length > 0};
}
export const toolAccess = (view, name) => (view?.access?.[name] === 'read_only' ? 'read_only' : 'blocked');
export const callableTools = view => (view?.tools ?? []).filter(t => toolAccess(view, t.name) === 'read_only');
export const transportText = t => (!t ? 'no transport in the configuration' : t.kind === 'url' ? `network endpoint ${t.url}` : `process ${[t.command, ...t.args].join(' ')}`);
// POST /api/mcp/:id/connect answers {ok, protocol_version, server_name, tools, error}.
export function connectOutcome(r) {
  if (!r || typeof r !== 'object' || typeof r.ok !== 'boolean') return {known: false};
  const tools = (Array.isArray(r.tools) ? r.tools : []).filter(t => t && typeof t.name === 'string');
  return {known: true, ok: r.ok, protocol: typeof r.protocol_version === 'string' ? r.protocol_version : '', server: typeof r.server_name === 'string' ? r.server_name : '', tools, error: typeof r.error === 'string' ? r.error : ''};
}
export const accessLabel = a => (a === 'read_only' ? 'read-only: agents may call it' : 'blocked: agents cannot call it');

// ---------- manual add forms ----------
export const blankSkill = () => ({name: '', source: '', scope: 'user', instructions: ''});
export const blankMcp = () => ({name: '', source: '', scope: 'user', transport: 'command', command: '', args: '', url: ''});
const SHELL = '|&;<>()$`\\"\'*!?[]{}~#';
export function manualProblem(kind, f, looksSecret = () => false) {
  if (!f.name.trim()) return 'Enter a name.'; if (!f.source.trim()) return 'Enter the source (a repository, package or path).';
  if (kind === 'skill') return f.instructions.trim() ? '' : 'A skill needs instructions text.';
  if (f.transport === 'url') { if (!f.url.trim()) return 'Enter the server url.'; try { const u = new URL(f.url.trim()); if (u.username || u.password) return 'The url must not contain a user name or password.'; } catch { return 'The url is not valid.'; } return looksSecret(f.url) ? 'The url looks like it carries a secret.' : ''; }
  const c = f.command.trim(); if (!c) return 'Enter the command name.';
  if ([...c].some(ch => /\s/.test(ch) || ch.charCodeAt(0) < 32 || SHELL.includes(ch))) return 'The command is one program name or path: no spaces or shell characters. Put arguments below.';
  if (f.args.split('\n').some(a => looksSecret(a))) return 'An argument looks like a secret. Secrets stay on the controller host.';
  return '';
}
export const manualPayload = (kind, f) => ({kind, name: f.name.trim(), source: f.source.trim(), scope: f.scope,
  config: kind === 'skill' ? {instructions: f.instructions} : {...(f.transport === 'url' ? {url: f.url.trim()} : {command: f.command.trim()}), ...(f.args.trim() ? {args: f.args.split('\n').map(x => x.trim()).filter(Boolean)} : {})}});

// ---------- registry ----------
// The controller does not percent-decode query values, so a value goes out raw and only when it needs no encoding.
export const rawSafe = v => /^[A-Za-z0-9._~/@:+-]+$/.test(String(v ?? ''));
export const searchTerms = text => String(text ?? '').trim().split(/\s+/).filter(Boolean);
// The controller matches one raw word with LIKE. The longest safe word is sent; the other words narrow the answer here, in the browser.
export function searchPlan(text) {
  const words = searchTerms(text), safe = words.filter(w => /^[A-Za-z0-9._:-]+$/.test(w)).sort((a, b) => b.length - a.length);
  return {server: safe[0] ?? '', rest: words.filter(w => w !== safe[0]).map(w => w.toLowerCase()), dropped: words.filter(w => !/^[A-Za-z0-9._:-]+$/.test(w))};
}
export function searchQuery({q = '', source = '', kind = '', limit = 30, offset = 0} = {}) {
  const p = []; if (q) p.push(`q=${q}`); if (source) p.push(`source=${source}`); if (kind) p.push(`kind=${kind}`); p.push(`limit=${limit}`); if (offset) p.push(`offset=${offset}`); return '?' + p.join('&');
}
export const narrow = (entries, rest) => (entries ?? []).filter(e => rest.every(w => [e.name, e.key, e.description].join(' ').toLowerCase().includes(w)));
export const keyQuery = key => (rawSafe(key) ? `?key=${key}` : null);
export function indexStatus(stats, source, kind) {
  const row = (Array.isArray(stats) ? stats : []).find(s => s.source === source && (!kind || s.kind === kind));
  if (!row || !row.entries) return {state: 'empty', entries: 0, last: null};
  return {state: 'ready', entries: row.entries, last: row.last_fetched ?? null};
}
export function syncBody(source, {next = null, search = '', limit = 50, files = 1} = {}) {
  if (source === 'mcp-registry') return {source, limit, ...(next ? {cursor: next} : {}), ...(search && /^[A-Za-z0-9._:-]+$/.test(search) ? {search} : {})};
  const offset = next == null || next === '' ? 0 : Number(next); return {source, files, offset: Number.isFinite(offset) ? offset : 0};
}
export function syncOutcome(r) {
  if (!r || typeof r !== 'object') return {known: false};
  return {known: true, fetched: Number(r.fetched) || 0, stored: Number(r.stored) || 0, next: r.next ?? null, error: typeof r.error === 'string' && r.error ? r.error : ''};
}
export const syncText = (o, source) => (!o.known ? '' : o.error ? `Sync stopped: ${o.error}` : `Fetched ${o.fetched}, stored ${o.stored}${o.next != null && o.next !== '' ? '. More is available: press Sync the next page to continue.' : '. The index is complete for this source.'}`);
// The controller does not keep the sync position, so this browser keeps it, per source. Without it, a sync starts again at the first page.
export const cursorKey = source => `entropy.registry.cursor.${source}`;
export function readCursor(storage, source) { try { const v = storage?.getItem(cursorKey(source)); return v == null || v === '' ? null : v; } catch { return null; } }
export function writeCursor(storage, source, next) { try { if (next == null || next === '') storage?.removeItem?.(cursorKey(source)); else storage?.setItem(cursorKey(source), String(next)); } catch { /* storage full or blocked: the position stays in memory only */ } }
export const syncLabel = ({syncing = false, next = null, state = 'empty'} = {}) => (syncing ? 'Syncing...' : next != null && next !== '' ? 'Sync the next page' : state === 'ready' ? 'Sync the first page again' : 'Sync now');
export function mcpEntryView(e) {
  const d = e?.data && typeof e.data === 'object' ? e.data : {};
  const packages = (Array.isArray(d.packages) ? d.packages : []).map(p => ({registry: String(p.registryType ?? ''), id: String(p.identifier ?? ''), version: String(p.version ?? ''), env: (Array.isArray(p.environmentVariables) ? p.environmentVariables : []).map(v => v.name).filter(Boolean)}));
  const remotes = (Array.isArray(d.remotes) ? d.remotes : []).map(r => ({type: String(r.type ?? ''), url: String(r.url ?? '')})).filter(r => r.url);
  const importable = remotes.length > 0 || packages.some(p => p.registry === 'npm' || p.registry === 'pypi');
  return {title: e?.name || e?.key || '', description: String(e?.description || d.description || ''), url: e?.url || d.websiteUrl || '', version: String(d.version ?? ''), repository: d.repository?.url ?? '', packages, remotes, importable,
    needsDetail: e?.source === 'mcpmarket' && !remotes.length && !packages.length};
}
// A SKILL.md starts with a YAML front matter block between --- lines. Shown on its own, as text, so Markdown does not turn it into a heading.
export function splitFrontMatter(text) {
  const s = String(text ?? ''), m = /^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(s);
  return m ? {front: m[1], body: s.slice(m[0].length)} : {front: '', body: s};
}
// Characters that a screen does not show, or that change the direction of the text around them. Line feeds and tabs are normal text.
const HIDDEN = /(?:(?![\n\t])[\p{Cc}\p{Cf}\p{Cs}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u2800])+/gu;
/** A text in order as {text} and {marks, count}: marks names each hidden character of a run, for example "U+202E U+2066". */
export function sourceParts(text) {
  const s = String(text ?? '').replace(/\r\n/g, '\n'), out = []; let from = 0;
  for (const m of s.matchAll(HIDDEN)) {
    if (m.index > from) out.push({text: s.slice(from, m.index)});
    const codes = [...m[0]].map(c => 'U+' + c.codePointAt(0).toString(16).toUpperCase().padStart(4, '0'));
    out.push({marks: codes.join(' '), count: codes.length}); from = m.index + m[0].length;
  }
  if (from < s.length) out.push({text: s.slice(from)});
  return out;
}
export const skillKeyParts = key => { const p = String(key ?? '').split('/'); return p.length === 3 ? {owner: p[0], repo: p[1], skill: p[2]} : null; };
export const importScope = (value, ui) => (value || 'user');
export const previewState = p => (p && typeof p.content === 'string' ? {ok: true, truncated: !!p.truncated, sha: String(p.sha256 ?? ''), command: String(p.install_command ?? ''), url: String(p.url ?? '')} : {ok: false});

// ---------- plugins ----------
export const CAPABILITIES = [
  {id: 'hooks:observe', label: 'Observe events', plain: 'Lets the plugin watch what happens (messages, tool calls, model requests and results). It can read those events. It cannot change or stop anything.', risk: 'reads session and tool data, including arguments and outputs'},
  {id: 'hooks:control', label: 'Control events', plain: 'Lets the plugin block or change a tool call, a model request or a permission decision before it happens. A faulty or hostile plugin could stop agents from working, or change what they do.', risk: 'can block or rewrite agent actions'},
  {id: 'storage', label: 'Store data', plain: 'Lets the plugin keep small values between events, in a private area that only this plugin reads and writes. Deleting the plugin deletes the data.', risk: 'writes to the controller database, in its own area'},
  {id: 'tools', label: 'Offer tools', plain: 'Lets the plugin propose new tools. A proposal is only a record; the controller decides whether to expose it, and the plugin does not run it itself.', risk: 'proposes tools for agents'},
  {id: 'commands', label: 'Offer commands', plain: 'Lets the plugin register commands for controller calls.', risk: 'adds commands for operators'},
  {id: 'http:fetch', label: 'Fetch HTTP', plain: 'Lets the controller make bounded GET requests to public destinations for this plugin.', risk: 'a plugin can send data to a public destination'},
  {id: 'ui:panels', label: 'Show UI panels', plain: 'Lets the plugin display views and cards in isolated browser frames.', risk: 'shows plugin content and gives it the approved panel SDK access'}
];
export const capLabel = id => CAPABILITIES.find(c => c.id === id)?.label ?? id;
export const PLUGIN_EVENTS = {
  observer: ['session_start', 'session_end', 'agent_start', 'agent_end', 'turn_start', 'turn_end', 'message', 'tool_call', 'tool_result', 'model_request', 'model_response'],
  control: ['tool_call', 'model_request', 'permission_evaluate']
};
export const eventOptions = () => [...new Set([...PLUGIN_EVENTS.observer, ...PLUGIN_EVENTS.control])].map(e => ({value: e, label: e, sub: `${PLUGIN_EVENTS.observer.includes(e) ? 'observer' : ''}${PLUGIN_EVENTS.observer.includes(e) && PLUGIN_EVENTS.control.includes(e) ? ' and ' : ''}${PLUGIN_EVENTS.control.includes(e) ? 'control' : ''} event`}));
export const slug = name => String(name ?? '').toLowerCase().normalize('NFKD').replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48);
export const blankPlugin = () => ({name: '', version: '1.0.0', description: '', scope: 'global', project: '', caps: [], source: 'function setup(entropy)\n  entropy.on({\n    event = "session_start",\n    handler = function(event)\n      entropy.log({ message = "session " .. tostring(event.session_id) })\n    end\n  })\nend\n', config: '{}'});
export function pluginProblem(f, existingIds = []) {
  if (!f.name.trim()) return 'Enter a name.'; if (!slug(f.name)) return 'The name needs at least one letter or digit.'; if (!f.version.trim()) return 'Enter a version.';
  if (f.scope === 'project' && !f.project) return 'Choose the project, or make the plugin global.';
  if (!f.source.trim()) return 'Paste the Lua source.'; if (!/function\s+setup\s*\(/.test(f.source)) return 'The source needs a global function setup(entropy) that registers its handlers.';
  const c = configParse(f.config); if (c.error) return c.error; return '';
}
export function configParse(text) {
  const t = String(text ?? '').trim(); if (!t) return {value: {}}; let v; try { v = JSON.parse(t); } catch (e) { return {error: `The configuration is not valid JSON: ${e.message}`}; }
  return v && typeof v === 'object' && !Array.isArray(v) ? {value: v} : {error: 'The configuration is a JSON object, for example {"threshold": 3}.'};
}
export const pluginPayload = f => ({manifest: {id: slug(f.name), name: f.name.trim(), version: f.version.trim(), description: f.description.trim(), capabilities: [...f.caps], scope: f.scope === 'project' ? {type: 'project', id: f.project} : {type: 'global'}}, source: f.source, config: configParse(f.config).value ?? {}});
export const pluginScope = p => (p?.manifest?.scope?.type === 'project' ? {type: 'project', id: p.manifest.scope.id} : {type: 'global', id: ''});
export function pluginStatus(p) {
  if (p?.status === 'failed' || p?.error) return {label: 'failed', tone: 'bad'};
  if (p?.status === 'enabled' || (p?.enabled && p?.trusted)) return {label: 'enabled', tone: 'ok'};
  if (p?.status === 'disabled') return {label: 'disabled', tone: 'warn'};
  return {label: 'proposed: not trusted, not running', tone: 'unknown'};
}
export const grantedCaps = p => (p?.trusted ? (p.manifest?.capabilities ?? []) : []);
export const requestedCaps = p => (p?.requested_capabilities ?? p?.manifest?.capabilities ?? []);
export const grantProblem = (caps, trusted) => (!trusted ? 'Tick the box that says you trust this plugin.' : !caps.length ? 'Grant at least one capability. With none, the plugin stays proposed.' : '');
export const receiptTone = r => (r?.ok ? 'ok' : 'bad');
export const receiptSummary = list => { const l = Array.isArray(list) ? list : []; return {n: l.length, ok: l.filter(r => r.ok).length, failed: l.filter(r => !r.ok).length}; };
export function emitOutcome(r) {
  if (!r || typeof r !== 'object') return {known: false};
  return {known: true, blocked: typeof r.blocked === 'string' && r.blocked ? r.blocked : '', errors: (r.errors ?? []).map(String), logs: (r.logs ?? []).map(String), handled: Number(r.handled) || 0, registrations: Array.isArray(r.registrations) ? r.registrations : []};
}
// Enabled plugins whose handlers can block an action or send data out. A test event runs them for real, so the page asks first.
const RISKY = ['hooks:control', 'http:fetch'];
export const emitRisk = list => (Array.isArray(list) ? list : []).filter(p => p?.enabled && p?.trusted).map(p => ({id: p.manifest?.id, name: p.manifest?.name ?? p.manifest?.id, caps: grantedCaps(p).filter(c => RISKY.includes(c))})).filter(p => p.caps.length);

// ---------- plugin settings (manifest.settings, docs/plugin-api.md "Settings schema") ----------
// The controller masks a stored secret as "[configured]". Leaving the field empty keeps it; the key is then not sent.
export const SECRET_MASK = '[configured]';
export const settingsFields = p => (Array.isArray(p?.manifest?.settings) ? p.manifest.settings.filter(f => f && typeof f.key === 'string' && f.key) : []);
export function settingsDraft(fields, config) {
  const c = config && typeof config === 'object' && !Array.isArray(config) ? config : {}, values = {}, configured = {};
  for (const f of fields) {
    const has = Object.hasOwn(c, f.key) && c[f.key] !== null, v = has ? c[f.key] : f.default;
    if (f.kind === 'secret') { values[f.key] = ''; if (has) configured[f.key] = true; }
    else if (f.kind === 'boolean') values[f.key] = v === true;
    else values[f.key] = v == null ? '' : String(v);
  }
  return {values, configured};
}
/** The configuration that the controller has after a save: it keeps absent keys, removes a null and shows a stored secret as a mask. */
export function storedConfig(fields, before, sent) {
  const out = {...(before && typeof before === 'object' && !Array.isArray(before) ? before : {})};
  for (const [key, value] of Object.entries(sent ?? {})) {
    if (value === null) delete out[key];
    else out[key] = fields.some(f => f.key === key && f.kind === 'secret') ? SECRET_MASK : value;
  }
  return out;
}
/** True when a save sends a secret that the controller never shows. */
export const sendsSecret = (fields, sent) => fields.some(f => f.kind === 'secret' && sent?.[f.key] != null && sent[f.key] !== SECRET_MASK);
export function settingsPayload(fields, values, configured = {}) {
  const out = {};
  for (const f of fields) {
    const v = values?.[f.key];
    if (f.kind === 'boolean') out[f.key] = v === true;
    else if (f.kind === 'secret') { const t = String(v ?? '').trim(); if (t) out[f.key] = t; else if (!configured[f.key]) continue; }
    else if (f.kind === 'number') { const t = String(v ?? '').trim(); out[f.key] = t ? Number(t) : null; }
    else { const t = String(v ?? '').trim(); out[f.key] = t || null; }
  }
  return out;
}
const fieldMessage = (f, code) => code === 'required' ? `${f.label} is required. Enter a value.` : code === 'invalid_choice' ? `Choose one of: ${(f.choices ?? []).join(', ')}.` : code === 'wrong_type' ? (f.kind === 'number' ? 'Enter a number.' : f.kind === 'boolean' ? 'Choose on or off.' : 'Enter text.') : code === 'unknown_kind' ? 'The plugin declares an unknown kind for this setting, so the controller cannot accept a value.' : `The controller refused this value (${code}).`;
export function settingsProblems(fields, values, configured = {}) {
  const out = {};
  for (const f of fields) {
    const v = values?.[f.key], t = String(v ?? '').trim();
    if (f.kind === 'boolean') continue;
    if (!t) { if (f.required && !(f.kind === 'secret' && configured[f.key])) out[f.key] = fieldMessage(f, 'required'); continue; }
    if (f.kind === 'number' && !Number.isFinite(Number(t))) out[f.key] = fieldMessage(f, 'wrong_type');
    else if (f.kind === 'select' && f.choices?.length && !f.choices.includes(t)) out[f.key] = fieldMessage(f, 'invalid_choice');
    else if (!['text', 'secret', 'select', 'number'].includes(f.kind)) out[f.key] = fieldMessage(f, 'unknown_kind');
  }
  return out;
}
// A 400 from PUT /api/plugins/:id/config carries {error, diagnostics: [{key?, code}]}. Diagnostics hold no values.
export function settingsDiagnostics(fields, err) {
  const list = Array.isArray(err?.detail?.diagnostics) ? err.detail.diagnostics : [], out = {fields: {}, other: []};
  for (const d of list) {
    const f = d?.key ? fields.find(x => x.key === d.key) : null;
    if (f) out.fields[f.key] = fieldMessage(f, d.code);
    else if (d?.code === 'unknown_setting') out.other.push(`The stored configuration has the undeclared setting "${d.key}". Remove it with the JSON editor: set it to null.`);
    else if (d?.code === 'invalid_config') out.other.push('The configuration must be a JSON object.');
    else out.other.push(`The controller refused the configuration (${d?.code ?? 'unknown'}${d?.key ? `, ${d.key}` : ''}).`);
  }
  return out;
}

// ---------- dreams ----------
export const dreamBadge = run => (run?.applied ? {label: 'applied', tone: 'ok', help: 'This pass changed memory. Its preimages are kept, so it can be restored.'} : {label: 'preview', tone: 'info', help: 'This pass only proposed changes. Nothing was written, so there is nothing to restore.'});
// A proposal is {id, action: {action: link|consolidate|supersede, ...}, score, reason, sources}.
export function proposalView(p, title = id => id) {
  const a = p?.action ?? {}, kind = String(a.action ?? 'proposal');
  const text = kind === 'link' ? `link ${title(a.from)} to ${title(a.to)} as ${String(a.kind ?? '').replace(/_/g, ' ')}` : kind === 'consolidate' ? `consolidate ${(a.sources ?? []).length} entries into "${a.title ?? ''}"` : kind === 'supersede' ? `supersede ${(a.old ?? []).length} ${(a.old ?? []).length === 1 ? 'entry' : 'entries'} by ${title(a.by)}` : 'proposal';
  return {kind, text, score: Number(p?.score) || 0, reason: String(p?.reason ?? ''), sources: Array.isArray(p?.sources) ? p.sources : []};
}
export function restorePlan(run, entryTitle = () => '') {
  const pre = (run?.preimages ?? []).map(e => ({id: e.id, title: e.title || entryTitle(e.id) || e.id, status: e.status}));
  const created = (run?.created ?? []).map(id => ({id, title: entryTitle(id) || id}));
  return {restore: pre, retract: created, can: !!run?.applied && (pre.length > 0 || created.length > 0), preview: !run?.applied};
}
export const restoreResult = r => (r && typeof r === 'object' && typeof r.restored === 'number' ? {known: true, restored: r.restored, retracted: Number(r.retracted) || 0} : {known: false});

// ---------- readiness ----------
export const VIEW_TARGETS = {'settings:providers': {view: 'settings', cc: 'providers', label: 'Control Center, Providers'}, 'settings:location': {view: 'settings', cc: 'location', label: 'Control Center, Project location'}, 'settings:agents': {view: 'settings', cc: 'agents', label: 'Control Center, Agents'}, 'settings:environments': {view: 'settings', cc: 'environments', label: 'Control Center, Environments'}, 'settings:profiles': {view: 'settings', cc: 'profiles', label: 'Control Center, Profiles'}, projects: {view: 'projects', label: 'the Projects page'}, skills: {view: 'skills', label: 'Skills'}, mcp: {view: 'mcp', label: 'MCP servers'}, plugins: {view: 'plugins', label: 'Plugins'}};
export const readinessTarget = view => VIEW_TARGETS[view] ?? null;
Object.assign(VIEW_TARGETS, {
  'settings:access': {view: 'settings', cc: 'auth', label: 'Control Center, Access'},
  hosts: {view: 'hosts', label: 'Hosts'}, recipes: {view: 'recipes', label: 'Recipes'}, board: {view: 'board', label: 'Board'},
});
// Worker sandbox state, kept apart from the setup steps. An older controller
// without the field stays unknown: no state is invented.
const SANDBOX_STATES = new Set(['preparing', 'ready', 'failed', 'not_required']);
const sandboxView = s => (s && typeof s === 'object' && SANDBOX_STATES.has(s.status)
  ? {status: s.status, reason: typeof s.reason === 'string' ? s.reason : ''}
  : null);
export function readinessView(r) {
  if (!r || typeof r !== 'object' || !Array.isArray(r.steps)) return {known: false, steps: [], ready: false, open: 0, done: 0, sandbox: null};
  const steps = r.steps.map(s => ({id: String(s.id), title: String(s.title), done: !!s.done, detail: String(s.detail ?? ''), view: String(s.view ?? ''), optional: /optional/i.test(String(s.title))}));
  return {known: true, ready: !!r.ready, steps, done: steps.filter(s => s.done).length, open: steps.filter(s => !s.done && !s.optional).length, next: steps.find(s => !s.done && !s.optional) ?? steps.find(s => !s.done) ?? null, sandbox: sandboxView(r.sandbox)};
}
export const modelStep = v => (v?.steps ?? []).find(s => s.id === 'provider' || s.id === 'models') ?? null;

// ---------- permissions ----------
export const savedState = r => (r && typeof r.saved === 'boolean' ? (r.saved ? 'saved' : 'unsaved') : 'unknown');
