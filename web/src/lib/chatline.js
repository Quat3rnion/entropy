// Chat density (M7.37). Comfy is the block layout of M7.26; Compact is an IRC style line: `HH:MM nick> text`, with a fixed-width nick column
// tinted per role or agent from the theme tokens and the text on the same line (hanging indent when it wraps). This file holds the pure line
// model; the components draw it. The setting is `chatDensity` in the stored preferences (separate from the board's row `density`).

export const CHAT_DENSITIES = ['comfy', 'compact'];
export const DEFAULT_CHAT_DENSITY = 'comfy';
export const chatDensityOf = v => (v === 'compact' ? 'compact' : DEFAULT_CHAT_DENSITY);
export const otherChatDensity = v => (chatDensityOf(v) === 'compact' ? 'comfy' : 'compact');
export const CHAT_DENSITY_LABEL = {comfy: 'Comfy', compact: 'Compact'};
/** The palette entry: it names the density the command switches to. */
export const paletteLabel = v => `Chat density: ${CHAT_DENSITY_LABEL[otherChatDensity(v)]}`;

// Nick colours are theme tones that every built-in theme keeps readable as text on --bg and --surface (test/chatline.test.js checks this).
export const NICK_TONES = ['accent', 'info', 'ok', 'warn', 'review'];
const ROLE_TONE = {user: 'accent', operator: 'accent', assistant: 'info', system: 'warn', tool: 'ok', actions: 'review'};
// Agent names that are not a known role take a stable tone from their name, so one agent keeps one colour.
const AGENT_TONES = ['info', 'ok', 'review', 'warn'];

/** A small stable hash of a name (FNV-1a, 32 bit). */
export function nameHash(s) {
  let h = 0x811c9dc5;
  for (const ch of String(s)) { h ^= ch.codePointAt(0); h = Math.imul(h, 0x01000193) >>> 0; }
  return h >>> 0;
}

/** The colour token for a nick: a known role maps to a fixed tone, another name hashes into the agent tones. */
export function nickTone(role, name = '') {
  const r = String(role ?? '').toLowerCase();
  if (!name && ROLE_TONE[r]) return ROLE_TONE[r];
  const n = String(name || role || '').trim();
  if (!n) return 'info';
  return ROLE_TONE[n.toLowerCase()] ?? AGENT_TONES[nameHash(n.toLowerCase()) % AGENT_TONES.length];
}

/** The marker after the nick: `>` for the operator, `*` for the assistant (an agent speaking), `:` for every other line (system, tool, actions). */
export function nickMarker(role) {
  const r = String(role ?? '').toLowerCase();
  return r === 'user' || r === 'operator' ? '>' : r === 'assistant' ? '*' : ':';
}

/** Local `HH:MM` of a timestamp, or '' when it is missing or invalid (the line then shows no time). */
export function hhmm(at) {
  if (!at) return '';
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return '';
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/**
 * The line model of one message head: {nick, tone, marker, time, datetime, title}. `name` is an agent name when it is known (else the role
 * is the nick); `extra` is text for the title (the model, the turn number), shown on hover and kept for screen readers by the caller.
 */
export function lineHead({role, name = '', at = '', extra = ''} = {}) {
  const nick = String(name || role || 'unknown').trim() || 'unknown';
  const time = hhmm(at);
  const full = at && time ? new Date(at).toISOString().replace('T', ' ').slice(0, 19) + 'Z' : '';
  return {nick, tone: nickTone(role, name), marker: nickMarker(role), time, datetime: time ? at : '', title: [full, nick, extra].filter(Boolean).join(' · ')};
}
