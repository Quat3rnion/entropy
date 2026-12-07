// Resource guard (t_07e2ebac): FIFO slots for builds, the GPU and custom resources. GET /api/resources returns a snapshot
// {resources:[{name, capacity, capacity_source, builtin, holders, queue, history}], settings, settings_source, settings_env?}; every write
// (PUT /api/resources/{name}, PUT /api/resources/settings, DELETE /api/resources/{name}, POST /api/resources/tickets/{id}/cancel) returns the same
// snapshot. The controller decides and enforces; these helpers only read, format and check input before a request.

export const NAME_RE = /^[a-z][a-z0-9-]{0,39}$/;
export const RESERVED = ['settings', 'tickets'];
export const CAPACITY = [1, 256];
export const TIME_BOUNDS = {default_hold_seconds: [1, 86400], max_hold_seconds: [1, 86400], max_wait_seconds: [1, 86400], backfill_seconds: [0, 120]};
// A build command prefix: words of ASCII letters, digits and _ - . / + (resource_guard/commands.rs valid_prefix).
export const PREFIX_RE = /^[A-Za-z0-9_\-./+]+( [A-Za-z0-9_\-./+]+)*$/;
// Ticket states (resource_guard.rs): waiting, held, stopping (max hold reached), released, canceled, expired.
export const STATE_TONE = {waiting: 'warn', held: 'ok', stopping: 'warn', released: 'ok', canceled: 'unknown', expired: 'bad'};
export const SETTING_KEYS = ['quiet_enabled', 'build_commands', 'default_hold_seconds', 'max_hold_seconds', 'max_wait_seconds', 'backfill_seconds'];
export const SETTING_LABEL = {quiet_enabled: 'Quiet host', build_commands: 'Build commands', default_hold_seconds: 'Default hold time', max_hold_seconds: 'Maximum hold time',
  max_wait_seconds: 'Maximum wait for a slot', backfill_seconds: 'Backfill limit'};
export const SOURCE_LABEL = {default: 'default', env: 'environment seed', saved: 'saved setting'};
export const sourceText = s => SOURCE_LABEL[s] ?? 'source not reported';

const isObj = v => v && typeof v === 'object' && !Array.isArray(v);
const str = v => (typeof v === 'string' ? v : '');
const intOr = (v, d = null) => (Number.isFinite(v) ? v : d);

/** A ticket as the panel uses it. Unknown fields are dropped; missing optional fields are null. */
export function ticketOf(t) {
  if (!isObj(t)) return null;
  return {id: str(t.id), resource: str(t.resource), runId: str(t.run_id), sessionId: str(t.session_id), cardId: str(t.card_id), toolCallId: str(t.tool_call_id),
    exclusive: t.exclusive === true, state: str(t.state), createdAt: str(t.created_at), grantedAt: str(t.granted_at), endedAt: str(t.ended_at), deadline: str(t.deadline),
    position: intOr(t.position), waitSeconds: intOr(t.wait_seconds), reason: str(t.reason)};
}

/** The snapshot, normalised. Returns null for a body that is not a snapshot. */
export function snapshotOf(data) {
  if (!isObj(data) || !Array.isArray(data.resources)) return null;
  const list = t => (Array.isArray(t) ? t.map(ticketOf).filter(Boolean) : []);
  const resources = data.resources.filter(r => isObj(r) && typeof r.name === 'string').map(r => ({
    name: r.name, capacity: intOr(r.capacity, 0), capacitySource: str(r.capacity_source), builtin: r.builtin === true,
    holders: list(r.holders), queue: list(r.queue).sort((a, b) => (a.position ?? 1e9) - (b.position ?? 1e9)), history: list(r.history)
  }));
  const s = isObj(data.settings) ? data.settings : null;
  const settings = s ? {quiet_enabled: s.quiet_enabled === true, build_commands: Array.isArray(s.build_commands) ? s.build_commands.filter(c => typeof c === 'string') : [],
    default_hold_seconds: intOr(s.default_hold_seconds), max_hold_seconds: intOr(s.max_hold_seconds), max_wait_seconds: intOr(s.max_wait_seconds), backfill_seconds: intOr(s.backfill_seconds)} : null;
  return {resources, settings, settingsSource: isObj(data.settings_source) ? data.settings_source : {}, settingsEnv: isObj(data.settings_env) ? data.settings_env : {}};
}

/** "2m 10s", "45s", "1h 5m", "0s". Null or a negative value gives ''. */
export function duration(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return '';
  const s = Math.round(seconds);
  if (s < 60) return `${s}s`;
  if (s < 3600) { const m = Math.floor(s / 60), r = s % 60; return r ? `${m}m ${r}s` : `${m}m`; }
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60); return m ? `${h}h ${m}m` : `${h}h`;
}
/** Seconds between two ISO times, or null. */
export function secondsBetween(a, b) { const x = Date.parse(a), y = Date.parse(b); return Number.isFinite(x) && Number.isFinite(y) && y >= x ? (y - x) / 1000 : null; }

/** What a resource is for, in one short phrase. */
export const slotNoun = name => (name === 'build' ? 'build slot' : name === 'gpu' ? 'GPU lease' : `${name} slot`);

/** A capacity problem, or ''. */
export function capacityProblem(raw) {
  const s = String(raw ?? '').trim();
  if (!/^\d+$/.test(s)) return 'Enter a whole number.';
  const n = Number(s);
  if (n < CAPACITY[0] || n > CAPACITY[1]) return `Enter a number from ${CAPACITY[0]} to ${CAPACITY[1]}.`;
  return '';
}

/** A problem with a new resource name, or ''. existing is the list of current names. */
export function nameProblem(raw, existing = []) {
  const s = String(raw ?? '').trim();
  if (!s) return 'Enter a name.';
  if (!NAME_RE.test(s)) return 'Use 1 to 40 characters: a lowercase letter first, then lowercase letters, digits or hyphens.';
  if (RESERVED.includes(s)) return `The name ${s} is reserved.`;
  if (existing.includes(s)) return `A resource named ${s} exists. Change its capacity in its row.`;
  return '';
}

/** The build command list from a text area: one prefix per line or comma separated, trimmed, without empties and duplicates. */
export function parseCommands(text) {
  const out = [];
  for (const part of String(text ?? '').split(/[\n,]/)) { const c = part.trim().replace(/\s+/g, ' '); if (c && !out.includes(c)) out.push(c); }
  return out;
}

/** Problems in a settings draft, by key. draft has strings for the numbers and the command text. Empty object when it is valid. */
export function settingsProblems(d) {
  const p = {};
  const nums = {};
  for (const [k, [lo, hi]] of Object.entries(TIME_BOUNDS)) {
    const s = String(d?.[k] ?? '').trim();
    if (!/^\d+$/.test(s)) { p[k] = 'Enter a whole number of seconds.'; continue; }
    const n = Number(s); nums[k] = n;
    if (n < lo || n > hi) p[k] = `Enter ${lo} to ${hi} seconds.`;
  }
  if (!p.default_hold_seconds && !p.max_hold_seconds && nums.default_hold_seconds > nums.max_hold_seconds) p.default_hold_seconds = 'The default hold time cannot be more than the maximum hold time.';
  const cmds = parseCommands(d?.build_commands);
  if (cmds.length > 256) p.build_commands = 'Use at most 256 command prefixes.';
  else if (cmds.some(c => c.length > 128)) p.build_commands = 'A command prefix can have at most 128 characters.';
  else { const bad = cmds.find(c => !PREFIX_RE.test(c)); if (bad) p.build_commands = `${bad}: use words of letters, digits and _ - . / + only.`; }
  return p;
}

/** The PUT /api/resources/settings body from a valid draft. */
export function settingsPayload(d) {
  return {quiet_enabled: d.quiet_enabled === true, build_commands: parseCommands(d.build_commands), default_hold_seconds: Number(d.default_hold_seconds),
    max_hold_seconds: Number(d.max_hold_seconds), max_wait_seconds: Number(d.max_wait_seconds), backfill_seconds: Number(d.backfill_seconds)};
}
/** A draft from saved settings. */
export function settingsDraft(s) {
  if (!s) return null;
  return {quiet_enabled: s.quiet_enabled, build_commands: s.build_commands.join('\n'), default_hold_seconds: String(s.default_hold_seconds ?? ''),
    max_hold_seconds: String(s.max_hold_seconds ?? ''), max_wait_seconds: String(s.max_wait_seconds ?? ''), backfill_seconds: String(s.backfill_seconds ?? '')};
}
/** True when the draft differs from the saved settings. */
export function settingsChanged(d, s) {
  if (!d || !s) return false;
  const a = settingsPayload(d);
  return SETTING_KEYS.some(k => JSON.stringify(a[k]) !== JSON.stringify(s[k]));
}

/** The confirmation text for a lower capacity, or '' when the capacity does not go down. */
export function decreaseText(r, next) {
  if (!r || !(next < r.capacity)) return '';
  const n = r.holders.length;
  const now = n ? `${n} ${n === 1 ? 'holder has' : 'holders have'} a ${slotNoun(r.name)} now. ${n === 1 ? 'It finishes' : 'They finish'} normally; no work is stopped.` : 'No work holds a slot now.';
  return `Lower ${r.name} from ${r.capacity} to ${next}? ${now} New tickets wait until fewer than ${next} ${next === 1 ? 'slot is' : 'slots are'} in use.`;
}

/** "position 3, about 2m 10s" for a queued ticket. */
export function queueText(t) {
  const parts = [];
  if (Number.isFinite(t?.position)) parts.push(`position ${t.position}`);
  if (Number.isFinite(t?.waitSeconds)) parts.push(t.waitSeconds > 0 ? `about ${duration(t.waitSeconds)}` : 'next');
  return parts.join(', ');
}

/** Counts for the header of one resource. */
export function usage(r) {
  const exclusive = r.holders.some(t => t.exclusive);
  return {held: r.holders.length, waiting: r.queue.length, exclusive, free: exclusive ? 0 : Math.max(0, r.capacity - r.holders.length)};
}

/** The queued tickets of a card (by card_id), with the resource name. */
export function waitsOfCard(snapshot, cardId) {
  if (!snapshot || !cardId) return [];
  return snapshot.resources.flatMap(r => r.queue.filter(t => t.cardId === cardId).map(t => ({...t, resource: t.resource || r.name})));
}

/** The resource wait record of a tool call: the live `resource_wait` event or the recorded `resource_wait` key. Null when absent or malformed. */
export function waitOf(v) {
  if (!isObj(v) || typeof v.resource !== 'string' || !v.resource) return null;
  return {resource: v.resource, ticket: str(v.ticket), exclusive: v.exclusive === true, state: ['queued', 'waiting'].includes(v.state) ? 'queued' : ['granted', 'held'].includes(v.state) ? 'granted' : '',
    position: intOr(v.position), waitSeconds: intOr(v.wait_seconds), waitedSeconds: intOr(v.waited_seconds)};
}

/** The line a tool row shows for a resource wait: {text, tone}, or null. running is true while the call has no result. */
export function waitLine(v, running = false) {
  const w = waitOf(v); if (!w) return null;
  const what = w.exclusive ? 'the quiet host' : `a ${slotNoun(w.resource)}`;
  if (running && w.state !== 'granted') {
    const extra = [Number.isFinite(w.position) ? `position ${w.position}` : '', Number.isFinite(w.waitSeconds) && w.waitSeconds > 0 ? `about ${duration(w.waitSeconds)}` : ''].filter(Boolean).join(', ');
    return {text: `Waiting for ${what}${extra ? `, ${extra}` : ''}`, tone: 'warn', waiting: true};
  }
  if (Number.isFinite(w.waitedSeconds) && w.waitedSeconds >= 1) return {text: `Waited ${duration(w.waitedSeconds)} for ${what}`, tone: 'info', waiting: false};
  return null;
}

/** The output view of a resource_* tool: a Ticket (acquire, wait, release) or a snapshot (status). Null when it does not parse. */
export function toolView(name, output) {
  let j; try { j = JSON.parse(String(output ?? '')); } catch { return null; }
  if (name === 'resource_status') {
    const s = snapshotOf(j); if (!s) return null;
    if (!s.resources.length) return {kind: 'kv', pairs: [['Resources', 'none reported']], notes: [], chip: null};
    const pairs = s.resources.map(r => { const u = usage(r); return [r.name, `${u.held} of ${r.capacity} in use${u.exclusive ? ' (quiet host)' : ''}, ${u.waiting} waiting`]; });
    const waiting = s.resources.reduce((n, r) => n + r.queue.length, 0);
    return {kind: 'kv', pairs, notes: [], chip: waiting ? {text: `${waiting} waiting`, tone: 'warn'} : null};
  }
  const t = ticketOf(j); if (!t || !t.id) return null;
  const pairs = [['Resource', t.resource || 'not reported'], ['Ticket state', t.state || 'not reported']];
  if (t.exclusive) pairs.push(['Hold', 'exclusive (quiet host)']);
  if (t.state === 'waiting') { const q = queueText(t); if (q) pairs.push(['Queue', q]); }
  if (t.grantedAt && t.createdAt) { const w = secondsBetween(t.createdAt, t.grantedAt); if (w !== null) pairs.push(['Waited', duration(w)]); }
  if (t.deadline) pairs.push(['Hold ends at', t.deadline]);
  if (t.reason) pairs.push(['Reason', t.reason]);
  return {kind: 'kv', pairs, notes: [], chip: t.state ? {text: t.state, tone: STATE_TONE[t.state] ?? ''} : null};
}

/** The one-line summary of a resource_* tool call, as toolSummary parts. Null for other tools. */
export function toolSummaryOf(name, a) {
  const res = typeof a.resource === 'string' && a.resource ? a.resource : 'build';
  const ex = a.exclusive === true ? 'exclusive (quiet host)' : '';
  switch (name) {
    case 'resource_acquire': return ['Ask for a slot on', res, ex];
    case 'resource_wait': return ['Wait for a slot on', res, ''];
    case 'resource_release': return ['Release a slot on', typeof a.resource === 'string' ? a.resource : '', ''];
    case 'resource_status': return ['Read resource status', typeof a.resource === 'string' ? a.resource : '', ''];
    case 'resource_run': return ['Run with a slot on ' + res + ':', typeof a.command === 'string' ? a.command : '', ex];
    default: return null;
  }
}
