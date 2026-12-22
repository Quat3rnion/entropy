// Workstations (M770): the persistent computer each agent sees in a project (its root filesystem layer, its home and its terminals).
// Pure helpers for the Workstations view and the managed_shell footer in tool rows. No DOM, no network.
// GET /api/workstations?project=<id> answers {workstations: [{project, agent, home_bytes, overlay_bytes, quota_bytes, overlay_available,
// terminals: [{session, name, cwd, env_count, venv, last_command, exit_code, recent_commands: [string]}]}]}.

const str = v => (typeof v === 'string' ? v : '');
// A size or count the controller did not send stays unknown (null), never 0.
const count = v => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null);
const int = v => (typeof v === 'number' && Number.isInteger(v) ? v : null);

export const workstationsPath = project => `/workstations?project=${encodeURIComponent(project)}`;
export const workstationPath = (project, agent, op) => `/workstations/${encodeURIComponent(project)}/${encodeURIComponent(agent)}/${op}`;

export function mapWorkstationSnapshots(d) {
  if (!Array.isArray(d?.snapshots)) return [];
  return d.snapshots.filter(s => str(s?.id)).map(s => ({
    id: s.id,
    created: Number.isFinite(Date.parse(str(s.created_at))) ? s.created_at : '',
    size: count(s.size_bytes),
    scope: s.scope === 'home_and_overlay' ? 'Home and overlay' : ''
  }));
}

export function newRestoreRequestId() {
  // getRandomValues also works on a trusted local HTTP connection.
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 15) | 64;
  bytes[8] = (bytes[8] & 63) | 128;
  const hex = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

// A restore without a known result keeps its request ID here. The same restore then sends the same ID, and the controller does not run it twice.
const unconfirmed = new Map();
const restoreKey = (project, agent, snapshot) => JSON.stringify([project, agent, snapshot]);
export const restoreRequestId = (project, agent, snapshot) => unconfirmed.get(restoreKey(project, agent, snapshot)) ?? newRestoreRequestId();
/** Record that the result of a restore is not known. */
export const restoreUnconfirmed = (project, agent, snapshot, id) => { unconfirmed.set(restoreKey(project, agent, snapshot), id); };
/** The controller gave the result of a restore: the next one is a new request. */
export const restoreAnswered = (project, agent, snapshot) => { unconfirmed.delete(restoreKey(project, agent, snapshot)); };

/** Bytes as people read them: 0 B, 512 B, 1.5 KiB, 12.0 MiB, 2.00 GiB. Unknown is "unknown". */
export function fmtBytes(n) {
  if (typeof n !== 'number' || !Number.isFinite(n) || n < 0) return 'unknown';
  if (n < 1024) return `${Math.round(n)} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let v = n / 1024, i = 0;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(v < 10 && i >= 2 ? 2 : 1)} ${units[i]}`;
}

/**
 * Quota use: home plus overlay against the quota. {used, quota, pct, tone, state}. state: known | no_quota | unknown.
 * tone: ok below 80%, warn at 80% or more, bad at 95% or more; unknown when a size is missing (never shown as 0%).
 */
export function quotaOf(home, overlay, quota) {
  const h = count(home), o = count(overlay), q = count(quota);
  const used = h === null || o === null ? null : h + o;
  if (used === null) return {used: null, quota: q, pct: null, tone: 'unknown', state: 'unknown'};
  if (!q) return {used, quota: q, pct: null, tone: 'unknown', state: 'no_quota'};
  const pct = (used / q) * 100;
  return {used, quota: q, pct, tone: pct >= 95 ? 'bad' : pct >= 80 ? 'warn' : 'ok', state: 'known'};
}

/** The percent as text: "42%", "<1%" for a small non-zero share, one decimal between 99 and 100 so a full quota is not rounded up. */
export function pctText(p) {
  if (typeof p !== 'number' || !Number.isFinite(p)) return 'unknown';
  if (p > 0 && p < 1) return '<1%';
  if (p >= 99 && p < 100) return `${Math.floor(p * 10) / 10}%`;
  return `${Math.round(p)}%`;
}

function terminalOf(t) {
  const x = t && typeof t === 'object' ? t : {};
  return {
    session: str(x.session), name: str(x.name) || 'unnamed', cwd: str(x.cwd), envCount: int(x.env_count), venv: str(x.venv),
    lastCommand: str(x.last_command), exit: int(x.exit_code),
    recent: Array.isArray(x.recent_commands) ? x.recent_commands.filter(c => typeof c === 'string' && c) : []
  };
}

/** The view model of one workstation, or null when the record has no agent. */
export function workstationOf(w) {
  if (!w || typeof w !== 'object' || typeof w.agent !== 'string' || !w.agent) return null;
  const home = count(w.home_bytes), overlay = count(w.overlay_bytes), quota = count(w.quota_bytes);
  return {
    project: str(w.project), agent: w.agent, home, overlay, quota, q: quotaOf(home, overlay, quota),
    // Only an explicit false is the fallback; a missing field is unknown.
    overlay_available: w.overlay_available === false ? false : w.overlay_available === true ? true : null,
    terminalCount: Array.isArray(w.terminals) ? w.terminals.length : null,
    terminals: Array.isArray(w.terminals) ? w.terminals.map(terminalOf) : []
  };
}

/** The list from the controller's answer, sorted by agent name. Records without an agent are dropped. */
export function mapWorkstations(d) {
  const list = Array.isArray(d?.workstations) ? d.workstations : Array.isArray(d) ? d : [];
  return list.map(workstationOf).filter(Boolean).sort((a, b) => a.agent.localeCompare(b.agent));
}

/** Keep the controller list's name order for ties and put missing data last. */
export function inventoryRows(list, query, sort) {
  const term = query.trim().toLowerCase();
  const rows = list.filter(w => w.agent.toLowerCase().includes(term));
  if (sort === 'disk') rows.sort((a, b) => (b.q.pct ?? -1) - (a.q.pct ?? -1));
  if (sort === 'terminals') rows.sort((a, b) => (b.terminalCount ?? -1) - (a.terminalCount ?? -1));
  return rows;
}

/** Reset parts. The body is {part}. lost says what the operator loses. */
export const RESET_PARTS = [
  {value: 'overlay', label: 'Overlay', lost: 'Removes the overlay: what the agent installed under /usr/local and /opt. The home stays.'},
  {value: 'home', label: 'Home', lost: 'Removes the agent home: user-space tools, caches, dotfiles and the inbox. The overlay stays.'},
  {value: 'all', label: 'Everything', lost: 'Removes the overlay and the home. The agent starts from a clean workstation.'}
];
export const resetPart = v => RESET_PARTS.find(p => p.value === v) ?? RESET_PARTS[0];
/** The reset parts for one workstation. Without the overlay (sandbox fallback) only Home has something to remove. */
export const resetPartsFor = w => RESET_PARTS.map(p => ({...p, disabled: w?.overlay_available === false && p.value !== 'home'}));
export const defaultPart = w => (w?.overlay_available === false ? 'home' : 'overlay');

/** Text of an exit status: "exit 0", or "" when the controller did not report one. */
export const exitText = e => (typeof e === 'number' ? `exit ${e}` : '');
export const exitTone = e => (typeof e !== 'number' ? 'unknown' : e === 0 ? 'ok' : 'bad');

// ---- managed_shell footer ----
// managed_shell output ends with one line: "[terminal default · cwd crates/harness · env +2 · venv .venv · exit 0]".
// "terminal NAME" is first and required; cwd, env, venv and exit are optional, each at most once. Anything else is not a footer.
const SEP = ' \u00b7 ';
const KEYS = ['cwd', 'env', 'venv', 'exit'];

/** Parse a footer line. Returns {terminal, cwd, env, venv, exit} (missing parts are null) or null when the line is not a footer. */
export function parseFooterLine(line) {
  const m = /^\[(.*)\]$/.exec(String(line ?? '').trim());
  if (!m) return null;
  const parts = m[1].split(SEP);
  const first = /^terminal (\S.*)$/.exec(parts[0]);
  if (!first) return null;
  const f = {terminal: first[1].trim(), cwd: null, env: null, venv: null, exit: null};
  for (const p of parts.slice(1)) {
    const k = /^([a-z]+) (\S.*)$/.exec(p);
    if (!k || !KEYS.includes(k[1]) || f[k[1]] !== null) return null;
    const v = k[2].trim();
    if (k[1] === 'env') { if (!/^[+-]?\d+$/.test(v)) return null; f.env = Number(v); }
    else if (k[1] === 'exit') { if (!/^-?\d+$/.test(v)) return null; f.exit = Number(v); }
    else f[k[1]] = v;
  }
  return f;
}

/** Split managed_shell output into the body and its trailing footer. A malformed or missing footer leaves the output as it came. */
export function splitShellFooter(output) {
  const s = String(output ?? '');
  const trimmed = s.replace(/\s+$/, '');
  const i = trimmed.lastIndexOf('\n');
  const last = trimmed.slice(i + 1);
  const footer = parseFooterLine(last);
  if (!footer) return {body: s, footer: null};
  return {body: i < 0 ? '' : trimmed.slice(0, i), footer};
}

/** The chips of a footer, in order: [{key, text, title}]. */
export function footerChips(f) {
  if (!f) return [];
  const out = [{key: 'terminal', text: f.terminal, title: `Terminal ${f.terminal}`}];
  if (f.cwd !== null) out.push({key: 'cwd', text: f.cwd, title: `Working folder ${f.cwd}`});
  if (f.env !== null) out.push({key: 'env', text: `env ${f.env >= 0 ? '+' : ''}${f.env}`, title: `${Math.abs(f.env)} environment ${Math.abs(f.env) === 1 ? 'change' : 'changes'} in this terminal`});
  if (f.venv !== null) out.push({key: 'venv', text: `venv ${f.venv}`, title: `Python virtual environment ${f.venv}`});
  if (f.exit !== null) out.push({key: 'exit', text: `exit ${f.exit}`, title: `Exit status ${f.exit}`, tone: f.exit === 0 ? 'ok' : 'bad'});
  return out;
}
