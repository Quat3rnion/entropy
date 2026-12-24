// Pure helpers for the Control Center panels added in M7.14: authentication, schedules, notifications, extension configuration and the runtime page.
// No network, no DOM. Every rule mirrors what the controller (9e2c95b) enforces; the controller still decides.

import {shortPassword} from './auth.js';
import {outcomeUnknown} from './api.js';
import {sameForm} from './editConflict.js';

// ---- authentication: POST /api/auth/password {name, role, password} ----
export const ROLES = ['viewer', 'operator', 'admin', 'owner'];
export const ROLE_HELP = {
  viewer: 'can read through the API when sign-in is required',
  operator: 'viewer, plus board and chat actions',
  admin: 'operator, plus management',
  owner: 'everything, including changing credentials'
};
export function passwordProblem(f) {
  if (!f.name.trim()) return 'Enter the user name.';
  if (!ROLES.includes(f.role)) return 'Choose a role.';
  if (!f.password.trim()) return 'Enter a password.';
  if (shortPassword(f.password)) return shortPassword(f.password);
  if (!f.confirm) return 'Repeat the password.';
  if (f.password !== f.confirm) return 'The two passwords differ.';
  return '';
}
// The body carries the password once. The caller clears the form afterwards.
export const passwordPayload = f => ({name: f.name.trim(), role: f.role, password: f.password});
// 401 from this route means the controller wants an owner session (ENTROPY_REQUIRE_AUTH is on and this browser holds none, or not an owner one).
export const authFailure = message => (outcomeUnknown(String(message ?? '')) ? 'unknown' : /\(401\)/.test(String(message ?? '')) ? 'unauthorised' : /\(404\)/.test(String(message ?? '')) ? 'missing' : 'refused');

// ---- schedules: GET/POST /api/schedules, POST /:id/run, POST /:id/enable, DELETE /:id ----
export const UNITS = [['seconds', 1], ['minutes', 60], ['hours', 3600], ['days', 86400]];
// A schedule runs a card (readied and dispatched) or a prompt (sent to orchestrator chat with the configured model).
export const blankSchedule = () => ({project: '', target: 'card', card: '', prompt: '', type: 'daily', time: '09:00', every: 1, unit: 'hours'});
export const intervalSeconds = f => Math.floor(Number(f.every) * (UNITS.find(([u]) => u === f.unit)?.[1] ?? 1));
export function scheduleProblem(f) {
  if (!f.project) return 'Choose the project.';
  if (f.target === 'prompt') { if (!f.prompt.trim()) return 'Write the prompt to send.'; } else if (!f.card) return 'Choose the card to run.';
  return kindProblem(f);
}
// The repeat part of the form, shared with the card inspector.
export function kindProblem(f) {
  if (f.type === 'daily') return /^([01]\d|2[0-3]):[0-5]\d$/.test(f.time) ? '' : 'Enter the time as HH:MM (24 hours, UTC).';
  const s = intervalSeconds(f);
  return Number.isFinite(s) && s >= 1 && Number.isInteger(Number(f.every)) ? '' : 'Enter a whole number of at least 1.';
}
export const kindPayload = f => (f.type === 'daily' ? {type: 'daily', time: f.time} : {type: 'interval', seconds: intervalSeconds(f)});
// POST /api/schedules {project_id, target, kind}. A card target also sends card_id: the controller at 299addb reads the card from card_id, and the target is what it stores.
export const schedulePayload = f => (f.target === 'prompt' ? {project_id: f.project, target: {type: 'prompt', text: f.prompt.trim()}, kind: kindPayload(f)} : {project_id: f.project, target: {type: 'card', id: f.card}, card_id: f.card, kind: kindPayload(f)});
// POST /api/cards/:id/schedule {kind}: the project comes from the card.
export const cardSchedulePayload = f => ({kind: kindPayload(f)});
// What a stored schedule runs. Older records have no target and a card id only.
export function targetOf(s) {
  const t = s?.target;
  if (t?.type === 'prompt') return {type: 'prompt', text: String(t.text ?? '')};
  if (t?.type === 'card' && t.id) return {type: 'card', id: t.id};
  return s?.card_id ? {type: 'card', id: s.card_id} : null;
}
// POST /api/schedules/:id/run answers {schedule_id, target, ok, detail, at}: the run was executed, and ok says whether it worked. A bare schedule record (older controller) is not a run result.
export function runResult(r) {
  if (!r || typeof r !== 'object' || typeof r.ok !== 'boolean') return {known: false, ok: null, detail: '', target: '', at: null};
  return {known: true, ok: r.ok, detail: typeof r.detail === 'string' ? r.detail : '', target: typeof r.target === 'string' ? r.target : '', at: r.at ?? null};
}
export const waitingReason = r => r?.ok === false && typeof r.detail === 'string' && r.detail.startsWith('deferred: ') ? r.detail.slice('deferred: '.length) : null;
export const runsSummary = runs => {
  const l = Array.isArray(runs) ? runs : [];
  return {n: l.length, ok: l.filter(r => r?.ok === true).length, failed: l.filter(r => r?.ok === false && waitingReason(r) === null).length, waiting: l.filter(r => waitingReason(r) !== null).length};
};
// A short warning, not a rule of the controller: it accepts any interval of one second or more.
export const frequentWarning = f => (f.type === 'interval' && intervalSeconds(f) >= 1 && intervalSeconds(f) < 60 ? 'An interval under one minute runs this card very often.' : '');
export function intervalText(seconds) {
  const s = Number(seconds); if (!Number.isFinite(s) || s < 1) return 'unknown interval';
  for (const [name, size] of [['day', 86400], ['hour', 3600], ['minute', 60]]) if (s % size === 0) { const n = s / size; return `every ${n} ${name}${n === 1 ? '' : 's'}`; }
  return `every ${s} seconds`;
}
export const kindText = k => (k?.type === 'daily' ? `daily at ${k.time} UTC` : k?.type === 'interval' ? intervalText(k.seconds) : 'unknown schedule');
// The controller's serde shape for a kind is {"daily":{"time":..}} or {"interval":{"seconds":..}} (externally tagged); accept both that and {type, ...}.
export function normaliseKind(k) {
  if (k && typeof k === 'object') {
    if (k.type) return k;
    if (k.daily) return {type: 'daily', time: k.daily.time};
    if (k.interval) return {type: 'interval', seconds: k.interval.seconds};
    if (k.Daily) return {type: 'daily', time: k.Daily.time};
    if (k.Interval) return {type: 'interval', seconds: k.Interval.seconds};
  }
  return null;
}
export const sortSchedules = list => [...(list ?? [])].sort((a, b) => (a.enabled === b.enabled ? String(a.next_at).localeCompare(String(b.next_at)) : a.enabled ? -1 : 1));

// ---- notifications: GET /api/notifications[?unread=1][&limit=&cursor=][&count=1], POST /:id/read ----
export const NOTE_KINDS = {dispatched: 'info', completed: 'ok', question: 'warn', blocked: 'warn', failed: 'bad', published: 'ok'};
export const noteTone = k => NOTE_KINDS[k] ?? 'unknown';
export const unreadCount = list => (list ?? []).filter(n => !n.read).length;
export const notificationQuery = unread => (unread ? '?unread=1' : '');
// 6.04: the inbox reads one bounded page at a time, newest first. An older page
// continues exclusively from the last loaded row's "at|id"; the controller counts
// exact matches on count requests, so nothing is downloaded whole just to count.
export const NOTE_PAGE = 100;
export const notificationPageQuery = (unread, cursor) => {
  const q = new URLSearchParams();
  if (unread) q.set('unread', '1');
  q.set('limit', String(NOTE_PAGE));
  if (cursor) q.set('cursor', cursor);
  return `?${q}`;
};
export const notificationCountQuery = unread => `?unread=${unread ? 1 : 0}&count=1`;
export const sortNotes = list => [...(list ?? [])].sort((a, b) => String(b.at).localeCompare(String(a.at)));

// ---- extension configuration: PUT /api/extensions/:id/config {config} ----
// A config that holds a value the redaction filter would mask is never put in the editor: the editor would show a placeholder and saving would overwrite the real value.
export function configDraft(config, redacted) {
  const raw = JSON.stringify(config ?? {}, null, 2), safe = JSON.stringify(redacted ?? {}, null, 2);
  return raw === safe ? {text: raw, hidden: false} : {text: '', hidden: true};
}
export function configParse(text) {
  const t = String(text ?? '').trim(); if (!t) return {error: 'Enter the configuration as JSON.'};
  let v; try { v = JSON.parse(t); } catch (e) { return {error: `Not valid JSON: ${e.message}`}; }
  if (!v || typeof v !== 'object' || Array.isArray(v)) return {error: 'The configuration is a JSON object, for example {"instructions": "..."}.'};
  return {value: v};
}
// Mirrors check_config of the controller. It stays a hint: the controller answers with the real verdict.
export function configProblem(kind, v) {
  const text = x => typeof x === 'string' && x.trim() !== '';
  if (kind === 'skill') return text(v.instructions) ? '' : 'A skill needs a non-blank "instructions" text.';
  if (v.command === undefined && v.url === undefined) return 'An MCP server needs a "command" or a "url".';
  if (v.command !== undefined) {
    if (!text(v.command)) return 'The MCP "command" must be non-blank text.';
    if (/[\s\u0000-\u001f|&;<>()$`\\"'*!?[\]{}~#]/.test(v.command)) return 'The MCP "command" must be one program name: no spaces, control characters or shell characters. Put arguments in "args".';
  }
  if (v.url !== undefined && !text(v.url)) return 'The MCP "url" must be non-blank text.';
  return '';
}
/** True for equal JSON values. The controller can return the fields of an object in another order. */
export const sameJson = (a, b) => sameForm({a}, {a: b});

// ---- runtime page ----
// Process-start settings of the controller. None of them has a read endpoint: the page says so instead of guessing.
export const RUNTIME = [
  {name: 'ENTROPY_LISTEN', what: 'Address and port the controller listens on.', secret: false},
  {name: 'ENTROPY_STATE_DIR', what: 'Directory that holds every controller database and uploaded file.', secret: false},
  {name: 'ENTROPY_CAPACITY', what: 'How many cards may run at once.', secret: false},
  {name: 'ENTROPY_REQUIRE_AUTH', what: 'Forces sign-in on. Without it, an owner can turn sign-in on or off in Control Center, Access. When sign-in is on, every call except health and sign-in needs a session, and each role is enforced.', secret: false},
  {name: 'ENTROPY_OTLP_ENDPOINT', what: 'Where the controller exports OpenTelemetry spans.', secret: false},
  {name: 'ENTROPY_OTLP_TOKEN_ENV', what: 'Name of the host variable that holds the OTLP bearer token.', secret: true},
  {name: 'ENTROPY_SECRET_KEY', what: 'Key that encrypts stored provider credentials.', secret: true},
  {name: 'ENTROPY_FS_ROOTS', what: 'Directories the file browser and path pickers may open. Read below from GET /api/fs/roots.', secret: false}
];

// ---- language servers (M7.19): GET /api/lsp, PUT /api/lsp/:language ----
// The row state comes from two lists: a server row says whether the configured command resolves on the controller host, and an override says
// whether the operator turned the language off. A disabled language also reads as "not installed" in the server list (the controller cannot
// resolve a server it will not use), so the override decides first.
export const LSP_STATES = {installed: {label: 'Installed', tone: 'ok'}, missing: {label: 'Unavailable', tone: 'unknown'}, disabled: {label: 'Disabled', tone: 'warn'}};
export function lspRows(r) {
  const servers = Array.isArray(r?.servers) ? r.servers : [], overrides = Array.isArray(r?.overrides) ? r.overrides : [];
  return servers.filter(s => s && typeof s.language === 'string' && s.language).map(s => {
    const o = overrides.find(x => x?.language === s.language) ?? null;
    const enabled = o ? o.enabled !== false : true;
    const state = !enabled ? 'disabled' : s.installed ? 'installed' : 'missing';
    return {language: s.language, command: String(s.command ?? ''), override: o?.command ? String(o.command) : '', enabled, state, installed: !!s.installed,
      path: s.installed ? String(s.resolved_path ?? '') : '', hint: s.install_hint ? String(s.install_hint) : '', prerequisite: s.prerequisite ? String(s.prerequisite) : '',
      lookupIssue: state === 'missing' ? s.lookup_issue : undefined};
  });
}
export const lspCounts = rows => ({installed: rows.filter(r => r.state === 'installed').length, missing: rows.filter(r => r.state === 'missing').length, disabled: rows.filter(r => r.state === 'disabled').length});
// PUT replaces both fields. A toggle keeps the saved command; a command save keeps the enabled state. An empty command is sent as null, which
// clears the override: the controller stores an empty string as a command that never resolves.
export const lspPayload = (row, {enabled = row.enabled, command = row.override} = {}) => ({command: String(command ?? '').trim() || null, enabled: !!enabled});
export function lspCommandProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return '';
  if (/\s/.test(s)) return 'Enter one program name or an absolute path, without arguments or spaces.';
  if (/[;&|$`'"<>(){}\\]/.test(s)) return 'A command has no shell characters: the controller runs it without a shell.';
  if (s.length > 512) return 'The command is too long.';
  return '';
}
