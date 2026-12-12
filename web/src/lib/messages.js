// Agent messages and conversations (M775). Pure helpers, no DOM: the message entry of a transcript and of the chat stream, the pairing of a
// message with the agent_message tool call that made it, read state, the thread list and its filters, reply nesting, and the child-card block.
//
// A message entry (transcript role "message", chat SSE `event: message`, or nested in subagent_event) is JSON
// {id, direction: sent|received, sender, recipients, channel, reply_to, body_excerpt, files: [{name, size, sha256, transfer_id}], delivered_paths?}.
// A row of GET /api/messages is {id, project, sender, recipients, channel, reply_to, body, files, created_at, read_by: [{address, read_at}]}.
// See GLOSSARY.md: Inbox, Transferred file.

const s = v => (typeof v === 'string' ? v : '');
const int = v => (Number.isInteger(v) ? v : typeof v === 'string' && /^\d+$/.test(v) ? Number(v) : null);
const strs = v => (Array.isArray(v) ? v.filter(x => typeof x === 'string' && x) : []);

/** One transferred file: {name, size (null when unknown), sha256, transferId}. null without a name. */
export function fileOf(f) {
  if (!f || typeof f !== 'object' || !s(f.name)) return null;
  return {name: f.name, size: Number.isFinite(f.size) && f.size >= 0 ? f.size : null, sha256: s(f.sha256), transferId: s(f.transfer_id)};
}

/** A message from an entry or event object. null when it has no usable id. */
export function messageOf(j) {
  if (!j || typeof j !== 'object' || Array.isArray(j)) return null;
  const id = int(j.id);
  if (id === null) return null;
  const files = (Array.isArray(j.files) ? j.files : []).map(fileOf).filter(Boolean);
  const paths = strs(j.delivered_paths);
  return {kind: 'message', id, direction: j.direction === 'received' ? 'received' : 'sent', sender: s(j.sender), recipients: strs(j.recipients),
    ...(j.room_key !== undefined ? {roomKey: typeof j.room_key === 'string' ? j.room_key : null} : {}),
    channel: s(j.channel) || null, replyTo: int(j.reply_to), body: s(j.body_excerpt ?? j.body), files,
    deliveredPaths: paths, at: s(j.created_at) || null, readBy: Array.isArray(j.read_by) ? readByOf(j.read_by) : null};
}

/** A typed room determines the destination. A DM can have a channel scope but no room.
 * Only controllers that omit room_key use the old display-name routing. */
export function replyRoute({id, roomKey, channel}) {
  if (roomKey === undefined) return {reply_to: id, ...(channel ? {channel} : {})};
  if (roomKey === null) return {reply_to: id};
  return {reply_to: id, room_key: roomKey, channel: roomKey === '' ? 'project' : roomKey.replace(/^(card|named):/, '')};
}

/** A recorded "message" transcript entry (its text is the JSON). null when the text is not one. */
export function parseMessageEntry(text) {
  let j; try { j = JSON.parse(String(text ?? '')); } catch { return null; }
  return messageOf(j);
}

/**
 * read_by as [{address, readAt}]. It lists only the recipients who have read the message; a recipient missing from it has not read it.
 * readAt null is a legacy read with no reliable time: it still counts as read ("time unknown").
 */
export const readByOf = list => (Array.isArray(list) ? list : []).filter(r => r && s(r.address)).map(r => ({address: r.address, readAt: s(r.read_at) || null}));

/** The inbox path where a received file was delivered: the delivered path that ends with its name, else the one at its index. */
export function deliveredPath(msg, file, index) {
  const paths = msg?.deliveredPaths ?? [];
  return paths.find(p => p.endsWith('/' + file.name)) ?? paths[index] ?? '';
}

/** "orchestrator → reader, tester", or "orchestrator → #release" for a channel message. */
export function routeText(m) {
  if (!m) return '';
  const to = m.channel ? `#${m.channel}` : m.recipients.length ? m.recipients.join(', ') : 'no recipient';
  return `${m.sender || 'unknown sender'} \u2192 ${to}`;
}

/**
 * Read state of a sent message. recipients is the denominator; readBy lists only the recipients who read it (readAt null: read, time
 * unknown). readBy undefined (not loaded) gives {state: 'unknown'}: the page shows only that the controller stored it. 'delivered' when no
 * recipient read it, 'read' when every recipient did, 'partial' otherwise. readers are the recipients found in readBy, in recipient order;
 * unread are the recipients missing from it. A read_by address that is not a recipient is ignored.
 */
export function readState(readBy, recipients = []) {
  const to = [...new Set(strs(recipients))];
  if (!Array.isArray(readBy)) return {state: 'unknown', readers: [], unread: to, total: to.length};
  const by = new Map(readBy.filter(r => r && r.address).map(r => [r.address, r]));
  const readers = to.filter(a => by.has(a)).map(a => ({address: a, readAt: by.get(a).readAt ?? null}));
  const unread = to.filter(a => !by.has(a));
  const state = !to.length || !readers.length ? 'delivered' : readers.length === to.length ? 'read' : 'partial';
  return {state, readers, unread, total: to.length};
}

/** "✓ delivered", "✓✓ read", "✓✓ 2/3 read". */
export function readText(r) {
  if (r.state === 'read') return '\u2713\u2713 read';
  if (r.state === 'partial') return `\u2713\u2713 ${r.readers.length}/${r.total} read`;
  return '\u2713 delivered';
}

/** "reader read it 10:02" or "reader read it (time unknown)" for a legacy read without a time. */
export const readerText = (x, clockFn = v => v) => `${x.address} read it ${x.readAt ? clockFn(x.readAt) : '(time unknown)'}`;

// ---- Pairing a message with its agent_message call ----
// The agent_message tool takes {tool: {tool: send|post|ask|process|read|unread|join|take_wake|ack, ...}}. send, post, ask and a process that
// replies each emit one "sent" message: it belongs to that call. Received messages belong to the read call that delivered them (any number).
// join, take_wake and ack emit no message: they are small system lines (messageSystemText).
const SEND = new Set(['send', 'post', 'ask', 'process', 'broadcast']), RECV = new Set(['read', 'unread']);
const SYSTEM = new Set(['join', 'take_wake', 'ack']);
/** The messaging action of an agent_message call ('send', 'read', ...), or '' when the arguments do not say. */
export function messagingAction(call) {
  const a = call?.args ?? call?.arguments;
  const t = a && typeof a === 'object' ? a.tool : null;
  return s(t && typeof t === 'object' ? t.tool ?? t.action ?? t.kind : t);
}
const accepts = (call, msgs, m) => {
  const act = messagingAction(call);
  if (SYSTEM.has(act)) return false;
  if (m.direction === 'sent') return (SEND.has(act) || !act) && !msgs.some(x => x.direction === 'sent');
  return RECV.has(act) || (!act && !msgs.length);
};
export const isMessageCall = call => call?.name === 'agent_message';

/** The system line of an agent_message call that emits no message ("joined #release", "acknowledged #42"), or '' for other calls. */
export function messageSystemText(call) {
  if (!isMessageCall(call)) return '';
  const act = messagingAction(call);
  if (!SYSTEM.has(act)) return '';
  const a = call.args?.tool && typeof call.args.tool === 'object' ? call.args.tool : {};
  if (act === 'join') { const c = s(a.channel ?? a.name); return c ? `joined #${c.replace(/^#/, '')}` : 'joined a channel'; }
  if (act === 'ack') { const id = int(a.id ?? a.message_id ?? a.message); return id !== null ? `acknowledged #${id}` : 'acknowledged a message'; }
  return 'took the wake signal';
}
/** True when the call draws as message lines or a system line instead of a generic tool row. */
export const isMessagingLine = call => !!(call?.messages?.length || messageSystemText(call));

/**
 * The message ids a finished agent_message call reports in its output: a bare id ("41"), {id} or {message_id}, or a list of those (read).
 * null when the output names no id (an error, or a shape this page does not know): the pairing is then neither confirmed nor corrected.
 */
export function resultIds(output) {
  const o = String(output ?? '').trim();
  if (/^\d+$/.test(o)) return [Number(o)];
  let j; try { j = JSON.parse(o); } catch { return null; }
  const one = x => int(x) ?? (x && typeof x === 'object' ? int(x.id) ?? int(x.message_id) : null);
  if (Array.isArray(j)) { const ids = j.map(one).filter(x => x !== null); return ids.length || !j.length ? ids : null; }
  const id = one(j) ?? int(j?.reply_id);
  return id === null ? null : [id];
}

/**
 * The call a message belongs to, among calls in their call order. The agent loop sends every tool_call of a batch first, then runs the
 * agent_message calls in order; each message arrives before its call's result. So a message belongs to the earliest call that is still
 * unpaired for it (done(c) false, it can produce that direction, and for a sent message it has none yet). When that earliest call does not
 * name its action, and another call could also take the message, the pairing is ambiguous: null, and the message stands alone.
 */
export function earliestCallFor(calls, m, {done = () => false, msgsOf = c => c.messages ?? []} = {}) {
  const cands = (calls ?? []).filter(c => isMessageCall(c) && !done(c) && accepts(c, msgsOf(c), m));
  if (!cands.length) return null;
  if (!messagingAction(cands[0]) && cands.length > 1) return null;
  return cands[0];
}

/**
 * Pair the messages of an ordered list (a recorded transcript) with their agent_message calls. callOf(x) gives the call of an item (or null),
 * msgOf(x) its message (or null). First, a call whose output names message ids takes exactly those messages. Then each remaining message goes
 * to the earliest still-unpaired call among the neighbouring calls and messages (never past other items) whose output names no id; an
 * ambiguous one stays alone. Returns {byCall: Map(call index -> [messages]), paired: Set(message indexes)}.
 */
export function pairMessages(list, callOf, msgOf) {
  const items = Array.isArray(list) ? list : [];
  const byCall = new Map(), paired = new Set();
  const isCall = i => isMessageCall(callOf(items[i]));
  const near = i => callOf(items[i]) || msgOf(items[i]);
  const add = (j, m, i) => { byCall.set(j, [...(byCall.get(j) ?? []), m]); paired.add(i); };
  const ids = new Map();
  items.forEach((x, j) => { if (isCall(j)) { const r = resultIds(callOf(x).output); if (r) ids.set(j, new Set(r)); } });
  // Exact: the call's result names the message, within the same run of calls and messages.
  items.forEach((x, i) => {
    const m = msgOf(x); if (!m) return;
    const run = []; for (let j = i - 1; j >= 0 && near(j); j--) run.push(j); for (let j = i + 1; j < items.length && near(j); j++) run.push(j);
    const j = run.filter(k => ids.get(k)?.has(m.id)).sort((a, b) => a - b)[0];
    if (j !== undefined) add(j, m, i);
  });
  // Positional: earliest unpaired call without a usable result, in the same run.
  items.forEach((x, i) => {
    const m = msgOf(x); if (!m || paired.has(i)) return;
    let lo = i, hi = i; while (lo > 0 && near(lo - 1)) lo--; while (hi < items.length - 1 && near(hi + 1)) hi++;
    const calls = []; for (let j = lo; j <= hi; j++) if (isCall(j) && !ids.has(j)) calls.push(j);
    const pick = earliestCallFor(calls.map(j => ({...callOf(items[j]), j})), m, {msgsOf: c => byCall.get(c.j) ?? []});
    if (pick) add(pick.j, m, i);
  });
  return {byCall, paired};
}

/** Live stream: the earliest agent_message tool part still running (no result yet) that can take the message; null when none or ambiguous. */
export function liveCallFor(parts, m) {
  return earliestCallFor((parts ?? []).filter(p => p?.kind === 'tool'), m, {done: p => p.state !== 'pending'});
}

// ---- Conversations ----
// The built-in project room has an explicit empty key.
const q = o => Object.entries(o).filter(([k, v]) => v !== undefined && v !== null && (v !== '' || k === 'room_key')).map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join('&');
/** GET /api/messages/threads for a project, card or session scope. */
export const threadsPath = ({project, card, session}) => `/messages/threads?${q({project, card, session})}`;
/** GET /api/messages for a scope and filters (all ANDed by the controller). */
export const messagesPath = ({project, card, session, channel, roomKey, agent, thread, participant, unreadFor}) => `/messages?${q({project, card, session, channel, room_key: roomKey, agent, thread, participant, unread_for: unreadFor})}`;

/** A thread row: {rootId, channel, participants, lastAt, count, unread, subject}. null without a root id. */
export function threadOf(t) {
  const rootId = int(t?.root_id);
  if (rootId === null) return null;
  return {rootId, channel: s(t.channel) || null, participants: strs(t.participants), lastAt: s(t.last_at) || null,
    count: Number.isInteger(t.count) && t.count >= 0 ? t.count : null, unread: Number.isInteger(t.unread_count) && t.unread_count >= 0 ? t.unread_count : 0, subject: s(t.subject)};
}
export const mapThreads = d => (Array.isArray(d) ? d : []).map(threadOf).filter(Boolean);
export const mapMessages = d => (Array.isArray(d) ? d : []).map(messageOf).filter(Boolean);

/** The root id of a message: follow reply_to through the known messages; a reply to an unknown message is its own root. */
export function rootOf(id, byId) {
  let cur = byId.get(id), seen = new Set();
  while (cur && cur.replyTo !== null && byId.has(cur.replyTo) && !seen.has(cur.id)) { seen.add(cur.id); cur = byId.get(cur.replyTo); }
  return cur ? cur.id : id;
}

/** True when address is a recipient of the message and is missing from its read_by (read_by lists only readers). False when read_by is not loaded. */
export const unreadBy = (m, address) => !!address && Array.isArray(m.readBy) && m.recipients.includes(address) && !m.readBy.some(r => r.address === address);

/**
 * Threads from flat message rows (when the controller has no thread endpoint), newest first, in the same shape as threadOf. The subject is the
 * first line of the root's text, shortened; unread counts the messages that address has not read.
 */
export function groupThreads(messages, address = '') {
  const list = Array.isArray(messages) ? messages : [], byId = new Map(list.map(m => [m.id, m])), groups = new Map();
  for (const m of list) { const r = rootOf(m.id, byId); if (!groups.has(r)) groups.set(r, []); groups.get(r).push(m); }
  const out = [];
  for (const [rootId, ms] of groups) {
    const root = byId.get(rootId) ?? ms[0], who = new Set();
    for (const m of ms) { if (m.sender) who.add(m.sender); m.recipients.forEach(x => who.add(x)); }
    const lastAt = ms.map(m => m.at).filter(Boolean).sort().at(-1) ?? null;
    out.push({rootId, channel: root.channel, participants: [...who], lastAt, count: ms.length, unread: ms.filter(m => unreadBy(m, address)).length, subject: subjectOf(root.body)});
  }
  return out.sort((a, b) => String(b.lastAt ?? '').localeCompare(String(a.lastAt ?? '')) || b.rootId - a.rootId);
}
/** The first non-empty line, without Markdown heading marks, at most 80 characters. */
export function subjectOf(body) {
  const line = String(body ?? '').split('\n').map(x => x.replace(/^#+\s*/, '').trim()).find(Boolean) ?? '';
  return line.length > 80 ? line.slice(0, 79) + '\u2026' : line;
}

/** Thread filters: {channel, participant, unread}. Empty values match everything. */
export function filterThreads(threads, f = {}) {
  return (threads ?? []).filter(t => (!f.channel || t.channel === f.channel) && (!f.participant || t.participants.includes(f.participant)) && (!f.unread || t.unread > 0));
}
/** Channel options from the loaded threads. */
export const channelOptions = threads => [...new Set((threads ?? []).map(t => t.channel).filter(Boolean))].sort().map(c => ({value: c, label: `#${c}`}));
/** Participant options: the agents of the project and the addresses in the loaded threads, once each. */
export function participantOptions(agentNames, threads) {
  const seen = new Map();
  for (const a of agentNames ?? []) if (a) seen.set(a, 'agent');
  for (const t of threads ?? []) for (const p of t.participants) if (!seen.has(p)) seen.set(p, 'in a thread');
  return [...seen].sort((a, b) => a[0].localeCompare(b[0])).map(([value, sub]) => ({value, label: value, sub}));
}

/**
 * The messages of one thread in reading order with reply nesting: each reply sits under the message it answers, siblings by time then id.
 * Returns [{msg, depth}] (depth 0 for the root; capped at 4 so a deep chain stays readable at 360px).
 */
export function threadTree(messages, max = 4) {
  const list = Array.isArray(messages) ? messages : [], byId = new Map(list.map(m => [m.id, m])), kids = new Map(), roots = [];
  const order = (a, b) => String(a.at ?? '').localeCompare(String(b.at ?? '')) || a.id - b.id;
  for (const m of list) {
    if (m.replyTo !== null && byId.has(m.replyTo) && m.replyTo !== m.id) { if (!kids.has(m.replyTo)) kids.set(m.replyTo, []); kids.get(m.replyTo).push(m); }
    else roots.push(m);
  }
  const out = [], seen = new Set();
  const walk = (m, d) => { if (seen.has(m.id)) return; seen.add(m.id); out.push({msg: m, depth: Math.min(d, max)}); (kids.get(m.id) ?? []).sort(order).forEach(k => walk(k, d + 1)); };
  roots.sort(order).forEach(m => walk(m, 0));
  list.filter(m => !seen.has(m.id)).sort(order).forEach(m => walk(m, 0));
  return out;
}

/** Map of message id -> read_by for the rows of GET /api/messages (for read state in transcripts). */
export const readsById = rows => new Map(mapMessages(rows).map(m => [m.id, m.readBy]));

// ---- Child cards (M775) ----
export const CHILD_STATUS_TONE = {done: 'ok', review: 'review', running: 'info', ready: 'info', blocked: 'warn', canceled: 'unknown', failed: 'bad'};
/** A "child_card" entry: {card_id, title, status, assignee, result_excerpt, usage}. null when the text is not one. */
export function parseChildCard(text) {
  let j; try { j = JSON.parse(String(text ?? '')); } catch { return null; }
  if (!j || typeof j !== 'object' || Array.isArray(j) || !s(j.card_id)) return null;
  const u = j.usage && typeof j.usage === 'object' ? j.usage : null;
  return {kind: 'child_card', cardId: j.card_id, title: s(j.title), status: s(j.status) || 'unknown', assignee: s(j.assignee), resultExcerpt: s(j.result_excerpt),
    usage: u ? {tokens: Number.isFinite(u.tokens) ? u.tokens : null, cost: Number.isFinite(u.cost) ? u.cost : null, ...(u.estimated === true ? {estimated: true} : {})} : null};
}
