// Streamed chat (M7.26). POST /api/chat/stream answers text/event-stream with the events thinking, delta, tool_call, tool_result, approval,
// done and error. These helpers parse the stream and fold the events into one turn object, in the order they came. They are pure (no DOM, no
// fetch), so node tests cover them. The done event carries the same answer as POST /api/chat and is authoritative for the final text.
import {makeTurn} from './orchestrator.js';
import {usageOf} from './subagents.js';
import {messageOf, liveCallFor, resultIds, parseChildCard} from './messages.js';
import {deliveredRole} from './steering.js';
import {phaseLabel} from './phaseModels.js';
import {harnessNotice} from './harnessNotice.js';
import {FAILED_PREFIX} from './openui.js';
import {INPUTS, continuesTurn, endsTurn} from './turnRows.js';
export {unansweredRows} from './turnRows.js';
import {shortId} from './format.js';

const allMessages = parts => (parts ?? []).flatMap(p => (p.kind === 'message' ? [p] : p.kind === 'tool' && p.messages ? p.messages : []));

/** An incremental SSE parser. push() takes text chunks split anywhere; each complete event calls onEvent(name, data). */
export function sseParser(onEvent) {
  let buf = '', name = '', data = [];
  const dispatch = () => {
    if (!data.length) { name = ''; return; }
    const raw = data.join('\n'); let value = raw;
    try { value = JSON.parse(raw); } catch { /* keep the raw text */ }
    onEvent(name || 'message', value); name = ''; data = [];
  };
  const line = l => {
    if (l === '') return dispatch();
    if (l.startsWith(':')) return;
    const i = l.indexOf(':'), field = i < 0 ? l : l.slice(0, i); let v = i < 0 ? '' : l.slice(i + 1);
    if (v.startsWith(' ')) v = v.slice(1);
    if (field === 'event') name = v; else if (field === 'data') data.push(v);
  };
  return {
    push(chunk) {
      buf += chunk; let m;
      while ((m = /\r\n|\r|\n/.exec(buf))) {
        // A lone \r at the end of a chunk may be the first half of \r\n: wait for more text.
        if (m[0] === '\r' && m.index === buf.length - 1) break;
        const l = buf.slice(0, m.index); buf = buf.slice(m.index + m[0].length); line(l);
      }
    },
    end() { if (buf) { line(buf); buf = ''; } dispatch(); }
  };
}

/**
 * Classify the answer to POST /api/chat/stream. 'json' is the only fallback: 404/405 say the route is
 * definitively unsupported, so nothing ran and the JSON answer cannot duplicate a turn. A thrown fetch or a
 * response with no body may follow acceptance, so those are 'unknown': keep the draft, never resend.
 * 'refused' is a definitive controller error; 'stream' reads the answer as it arrives.
 */
export function streamOutcome(res, threw) {
  if (threw || !res) return 'unknown';
  if (res.status === 404 || res.status === 405) return 'json';
  if (!res.body) return 'unknown';
  return res.ok ? 'stream' : 'refused';
}

/** A new turn that is waiting for its stream. */
export function streamTurn(input, at, id) {
  return {id, at, input, parts: [], streaming: true, stopped: false, streamError: '', done: false,
    text: '', tools: [], actions: [], commands: [], skills: [], toolCalls: [], model: null, modelError: null, echo: false, context: null};
}

const closeThinking = (turn, now) => { const p = turn.parts.at(-1); if (p?.kind === 'thinking' && p.endedAt === null) p.endedAt = now; };
const str = v => (typeof v === 'string' ? v : v === null || v === undefined ? '' : JSON.stringify(v));

/** True when a tool's output reports an error (the controller starts those with "error:"). */
export const isErrorOutput = s => /^\s*error:/i.test(String(s ?? ''));

/** Fold one stream event into the turn. Mutates and returns it. now is a millisecond clock. */
export function applyEvent(turn, name, data, now = 0) {
  const parts = turn.parts, last = parts.at(-1);
  if (name.startsWith('subagent_') || ((name === 'tool_call' || name === 'tool_result') && isTaskEvent(turn, data))) return applySubagent(turn, name, data, now);
  if (name === 'run_model' && phaseLabel(data?.phase, data?.model)) {
    closeThinking(turn, now);
    if (Number.isFinite(data.estimated_input)) {
      turn.context = {tokens: data.estimated_input, window: data.window, model: data.model, estimated: true, live: true};
    } else if (turn.runModel?.phase !== data.phase || turn.runModel?.model !== data.model) turn.context = null;
    turn.runModel = data;
    parts.push({kind: 'run_model', phase: data.phase, model: data.model, window: data.window});
  } else if (name === 'harness_notice') {
    const notice = harnessNotice(data);
    if (!notice || !parts.some(p => p.kind === name && p.notice?.id === notice.id)) {
      closeThinking(turn, now);
      parts.push({kind: name, notice});
    }
  } else if (name === 'injection_delivered') {
    const injection = data?.injection;
    if (injection?.id && !parts.some(p => p.kind === 'guidance' && p.id === injection.id)) {
      closeThinking(turn, now);
      parts.push({kind: 'guidance', id: injection.id, role: deliveredRole(injection), text: str(injection.text), interrupted: data.interrupted === true});
    }
  } else if (name === 'correction') {
    // The controller asked the agent to correct a block. The reply before it stays; the done answer replaces only what follows.
    closeThinking(turn, now);
    parts.push({kind: 'guidance', id: `correction-${parts.length}`, role: 'system', text: str(data?.text)});
  } else if (name === 'thinking') {
    if (last?.kind === 'thinking' && last.endedAt === null) last.text += str(data);
    else parts.push({kind: 'thinking', text: str(data), startedAt: now, endedAt: null});
  } else if (name === 'delta') {
    closeThinking(turn, now);
    if (last?.kind === 'text') last.text += str(data); else parts.push({kind: 'text', text: str(data)});
  } else if (name === 'tool_call') {
    closeThinking(turn, now); const d = data ?? {};
    parts.push({kind: 'tool', id: str(d.id), name: str(d.name) || 'tool', args: d.arguments ?? {}, state: 'pending', output: '', truncated: false});
  } else if (name === 'forge_wait') {
    const call = parts.find(p => p.kind === 'tool' && p.name === 'forge_wait' && p.state === 'pending' && p.id === str(data?.id));
    if (call) call.progress = data;
  } else if (name === 'resource_wait') {
    // Resource guard: a pending call waits for a slot (queued, with position and estimate) or got it (granted, with the time waited).
    const call = parts.find(p => p.kind === 'tool' && p.state === 'pending' && p.id === str(data?.id));
    if (call && data && typeof data === 'object') call.resourceWait = data;
  } else if (name === 'tool_result') {
    const d = data ?? {};
    if (d.output === 'error: interrupted by the operator')
      for (const part of parts) if (part.kind === 'approval' && part.id === d.id) part.orphan = true;
    const p = parts.find(x => x.kind === 'tool' && x.state === 'pending' && d.id && x.id === d.id) ?? parts.find(x => x.kind === 'tool' && x.state === 'pending' && x.name === d.name);
    const waited = d.resource_wait && typeof d.resource_wait === 'object' ? d.resource_wait : null;
    if (p) { p.output = str(d.output); p.truncated = d.truncated === true; p.state = isErrorOutput(p.output) ? 'error' : 'done'; if (waited) p.resourceWait = waited; if (p.name === 'agent_message') confirmMessages(parts, p); }
    else parts.push({kind: 'tool', id: str(d.id), name: str(d.name) || 'tool', args: null, state: isErrorOutput(d.output) ? 'error' : 'done', output: str(d.output), truncated: d.truncated === true, ...(waited ? {resourceWait: waited} : {})});
  } else if (name === 'approval') {
    closeThinking(turn, now); const d = data ?? {};
    const requestId = str(d.request_id);
    const retry = requestId && parts.find(p => p.kind === 'approval' && p.requestId === requestId);
    const details = {id: str(d.id), name: str(d.name) || 'tool', requestId, args: d.arguments ?? {}, resources: Array.isArray(d.resources) ? d.resources : [], options: Array.isArray(d.remember_options) ? d.remember_options : [], orphan: false};
    if (retry) {
      if (!retry.decision) Object.assign(retry, details);
      if (d.transcript_session) retry.transcriptSession = d.transcript_session;
    } else parts.push({kind: 'approval', ...details, transcriptSession: d.transcript_session, decision: '', error: ''});
  } else if (name === 'approval_resolved') {
    const p = parts.find(x => x.kind === 'approval' && x.requestId === data?.request_id);
    if (p && ['approved', 'denied', 'expired'].includes(data?.state)) {
      p.decision = data.state;
      p.remembered = data.remembered === true;
      if (data.transcript_session) p.transcriptSession = data.transcript_session;
    }
  } else if (name === 'context') {
    // M7.27: one per model request; the latest is current. The meter reads it; nothing is added to the parts.
    if (data && typeof data === 'object') turn.context = {...(turn.context ?? {}), ...data, ...(turn.runModel ? {model: turn.runModel.model} : {}), live: true};
  } else if (name === 'interaction') {
    // M7.31: an operator interaction (question, render, secret). It stays visible in Zen, like an approval.
    closeThinking(turn, now); const d = data ?? {};
    if (d.id && !parts.some(p => p.kind === 'interaction' && p.id === str(d.id))) parts.push({kind: 'interaction', id: str(d.id), ikind: str(d.kind), payload: d.payload && typeof d.payload === 'object' ? d.payload : {}, state: 'pending'});
  } else if (name === 'interaction_resolved') {
    const d = data ?? {}, p = parts.find(x => x.kind === 'interaction' && x.id === str(d.id));
    if (p && typeof d.state === 'string') { p.state = d.state; p.rev = (p.rev ?? 0) + 1; }
  } else if (name === 'message') {
    // M775: an agent message. It joins the agent_message call that made it (that call then draws as a conversation line, its Raw kept);
    // without one it is a line of its own. A repeated id is ignored.
    const m = messageOf(data);
    if (m && !allMessages(parts).some(x => x.id === m.id)) {
      const call = liveCallFor(parts, m);
      if (call) call.messages = [...(call.messages ?? []), m]; else { closeThinking(turn, now); parts.push(m); }
    }
  } else if (name === 'child_card') {
    const child = parseChildCard(JSON.stringify(data));
    if (child && !parts.some(p => p.kind === 'child_card' && p.cardId === child.cardId)) {
      closeThinking(turn, now); parts.push(child);
    }
  } else if (name === 'done') {
    finishTurn(turn, data, now);
  } else if (name === 'error') {
    closeThinking(turn, now); endStream(turn); turn.streamError = str(data) || 'the stream reported an error without a message';
  }
  return turn;
}

/**
 * M775: an agent_message call finished. Its result names the message ids it made or read: messages paired with it that it does not name leave
 * it (to the earliest call still running that can take them, else a line of their own after it); messages it names that sit elsewhere join it.
 * A result that names no id (an error, an unknown shape) leaves the pairing as it is.
 */
function confirmMessages(parts, call) {
  const ids = resultIds(call.output);
  if (!ids) return;
  const want = new Set(ids), mine = call.messages ?? [];
  const out = mine.filter(m => !want.has(m.id));
  let keep = mine.filter(m => want.has(m.id));
  for (const id of ids) {
    if (keep.some(m => m.id === id)) continue;
    const at = parts.findIndex(x => x.kind === 'message' && x.id === id);
    if (at >= 0) { keep.push(parts[at]); parts.splice(at, 1); continue; }
    const other = parts.find(x => x !== call && x.kind === 'tool' && x.messages?.some(m => m.id === id));
    if (other) { keep.push(other.messages.find(m => m.id === id)); other.messages = other.messages.filter(m => m.id !== id); }
  }
  keep = keep.sort((a, b) => ids.indexOf(a.id) - ids.indexOf(b.id));
  if (keep.length) call.messages = keep; else delete call.messages;
  let pos = parts.indexOf(call) + 1;
  for (const m of out) { const next = liveCallFor(parts, m); if (next) next.messages = [...(next.messages ?? []), m]; else parts.splice(pos++, 0, m); }
}

function endStream(turn) {
  turn.streaming = false;
  for (const p of turn.parts) {
    if (p.kind === 'tool' && p.state === 'pending') p.state = turn.stopped ? 'stopped' : 'no_result';
    if (p.kind === 'approval' && !p.decision) p.orphan = true;
    // M773: a subagent with no finished event when the parent stream ends: stopped when the operator stopped, else it ended without a result.
    if (p.kind === 'subagent') {
      if (!p.finished) p.status = turn.stopped ? 'stopped' : 'lost';
      if (p.child.streaming) { unknownThinking(p.child); p.child.stopped = turn.stopped || p.status === 'stopped'; endStream(p.child); }
    }
  }
}

const unknownThinking = t => { const p = t.parts.at(-1); if (p?.kind === 'thinking' && p.endedAt === null) p.startedAt = null; };

// ---- M773: subagents ----
// event: subagent_started {id, parent_session, session_id, agent, description, depth}; event: subagent_event {id, event: {type, data}} with an existing
// event name and payload; event: subagent_finished {id, status, result_excerpt, usage: {tokens, cost}}. The subagent id is the id of the task tool call,
// so that call becomes the subagent part instead of a tool row. A child's events fold into part.child with this same reducer (recursion), and events may
// arrive out of order: a finished or nested event before started creates the part, and started then fills it in without resetting its status.
export const SUB_STATUSES = ['running', 'done', 'error', 'stopped', 'lost'];
const subPart = (id, owner) => ({kind: 'subagent', id, sessionId: '', parentSession: '', agent: '', description: '', prompt: '', depth: (owner?.depth ?? 0) + 1,
  status: 'running', resultExcerpt: '', usage: null, output: '', taskCall: false, started: false, finished: false,
  child: {id: 'sa-' + id, depth: (owner?.depth ?? 0) + 1, parts: [], streaming: true, stopped: false, streamError: '', context: null}});

/** The subagent part with this id anywhere under parts (depth first), or null. */
export function findSub(parts, id) {
  for (const p of parts ?? []) if (p.kind === 'subagent') { if (p.id === id) return p; const f = findSub(p.child.parts, id); if (f) return f; }
  return null;
}
function findSubBySession(parts, sid) {
  for (const p of parts ?? []) if (p.kind === 'subagent') { if (sid && p.sessionId === sid) return p; const f = findSubBySession(p.child.parts, sid); if (f) return f; }
  return null;
}
function ownerList(parts, target) {
  if (parts.includes(target)) return parts;
  for (const p of parts) if (p.kind === 'subagent') { const l = ownerList(p.child.parts, target); if (l) return l; }
  return null;
}
function isTaskEvent(turn, data) {
  const id = str(data?.id);
  return (id && !!findSub(turn.parts, id)) || str(data?.name) === 'task';
}
function ensureSub(turn, id, now) {
  let p = findSub(turn.parts, id);
  if (!p) { closeThinking(turn, now); p = subPart(id, turn); turn.parts.push(p); }
  return p;
}
const setIf = (p, k, v) => { if (typeof v === 'string' && v) p[k] = v; };

function applySubagent(turn, name, data, now) {
  const d = data && typeof data === 'object' ? data : {}, id = str(d.id);
  if (name === 'tool_call') {
    // The task tool call (name "task", arguments {agent, prompt, description}).
    const a = d.arguments && typeof d.arguments === 'object' ? d.arguments : {};
    const p = id ? ensureSub(turn, id, now) : (closeThinking(turn, now), turn.parts[turn.parts.push(subPart('task-' + turn.parts.length, turn)) - 1]);
    p.taskCall = true; p.args = a; if (!p.agent) setIf(p, 'agent', a.agent); if (!p.description) setIf(p, 'description', a.description); setIf(p, 'prompt', a.prompt);
  } else if (name === 'tool_result') {
    const p = (id && findSub(turn.parts, id)) || turn.parts.find(x => x.kind === 'subagent' && x.taskCall && !x.output);
    // A task the controller refused (unknown agent, too many siblings) never starts a child: it stays a generic task tool row.
    if (p && !p.started && !p.finished && !p.child.parts.length) {
      const list = ownerList(turn.parts, p), out = str(d.output);
      list[list.indexOf(p)] = {kind: 'tool', id: p.id, name: 'task', args: p.args ?? {}, state: isErrorOutput(out) ? 'error' : 'done', output: out, truncated: d.truncated === true};
    } else if (p) { p.output = str(d.output); if (!p.finished && isErrorOutput(p.output)) p.status = 'error'; }
    else turn.parts.push({kind: 'tool', id, name: 'task', args: null, state: isErrorOutput(d.output) ? 'error' : 'done', output: str(d.output), truncated: d.truncated === true});
  } else if (name === 'subagent_started') {
    if (!id) return turn;
    let p = findSub(turn.parts, id);
    if (!p) {
      const owner = findSubBySession(turn.parts, str(d.parent_session));
      closeThinking(turn, now); p = subPart(id, owner?.child ?? turn); (owner ? owner.child.parts : turn.parts).push(p);
    }
    p.started = true; setIf(p, 'agent', d.agent); setIf(p, 'description', d.description); setIf(p, 'sessionId', d.session_id); setIf(p, 'parentSession', d.parent_session);
    if (Number.isInteger(d.depth) && d.depth > 0) { p.depth = d.depth; p.child.depth = d.depth; }
    // A sessionless chat: the controller recorded a parent session for this subagent. The page adopts it.
    if (p.depth <= 1 && p.parentSession && !turn.parentSession && turn.depth === undefined) turn.parentSession = p.parentSession;
  } else if (name === 'subagent_event') {
    if (!id) return turn;
    const e = d.event && typeof d.event === 'object' ? d.event : null, type = str(e?.type);
    if (!type || type === 'done') return turn;
    const p = ensureSub(turn, id, now);
    applyEvent(p.child, type, e.data, now);
  } else if (name === 'subagent_finished') {
    if (!id) return turn;
    const p = ensureSub(turn, id, now), st = str(d.status);
    p.finished = true; p.status = ['done', 'error', 'stopped'].includes(st) ? st : 'done';
    p.resultExcerpt = str(d.result_excerpt);
    p.usage = usageOf(d.usage);
    if (p.child.streaming) { closeThinking(p.child, now); p.child.stopped = p.status === 'stopped'; endStream(p.child); }
  }
  return turn;
}

/** Apply the done answer. Its text replaces the text streamed after the last tool round; earlier text stays as it came. */
export function finishTurn(turn, response, now = 0) {
  const r = response && typeof response === 'object' ? response : {};
  const m = makeTurn(turn.input, r, turn.at);
  closeThinking(turn, now);
  Object.assign(turn, {text: m.text, tools: m.tools, actions: m.actions, commands: m.commands, skills: m.skills, toolCalls: m.toolCalls, model: m.model, modelError: m.modelError, echo: m.echo});
  let cut = turn.parts.length;
  while (cut > 0 && ['text', 'harness_notice'].includes(turn.parts[cut - 1].kind)) cut--;
  let remaining = !m.modelError && m.text.trim() ? m.text : '';
  // A notice can split the final model round. Keep confirmed prefixes before
  // their notices, and put the remaining answer at its last streamed position.
  const finalRound = turn.parts.splice(cut), lastText = finalRound.findLast(p => p.kind === 'text');
  for (const p of finalRound) {
    if (p.kind === 'harness_notice') turn.parts.push(p);
    else if (p === lastText) {
      if (remaining) turn.parts.push({kind: 'text', text: remaining});
      remaining = '';
    } else if (remaining.startsWith(p.text)) {
      turn.parts.push(p); remaining = remaining.slice(p.text.length);
    }
  }
  // After a correction that failed, the answer is a reply that the stream already showed.
  const tail = turn.parts.findLast(p => p.kind !== 'harness_notice');
  if (tail?.kind === 'guidance' && tail.text.startsWith(FAILED_PREFIX)) remaining = '';
  if (remaining) turn.parts.push({kind: 'text', text: remaining});
  const thought = typeof r.thinking === 'string' ? r.thinking : '';
  if (thought.trim() && !turn.parts.some(p => p.kind === 'thinking')) turn.parts.unshift({kind: 'thinking', text: thought, startedAt: null, endedAt: null});
  if (r.context && typeof r.context === 'object') turn.context = r.context;
  if (Number.isInteger(r.message_index)) turn.messageIndex = r.message_index;
  turn.done = true; endStream(turn);
  return turn;
}

/** The operator stopped the stream. What arrived stays. */
export function stopTurn(turn, now = 0) {
  closeThinking(turn, now); turn.stopped = true; endStream(turn); return turn;
}

export function splitTurn(turn, interrupted, now = 0) {
  closeThinking(turn, now);
  turn.interrupted = interrupted === true;
  turn.text = answerText(turn);
  endStream(turn);
  return turn;
}

/** "Thinking", "Thought for 4s" or "Thought" when the time is not known (a fallback answer). */
export function thinkLabel(part) {
  if (!part) return '';
  if (part.endedAt === null && part.startedAt !== null) return 'Thinking';
  if (part.startedAt === null || part.endedAt === null) return 'Thought';
  const s = (part.endedAt - part.startedAt) / 1000;
  return s < 1 ? 'Thought for less than a second' : `Thought for ${Math.round(s)}s`;
}

/** A one-line summary of tool arguments: key: value pairs, each value shortened. */
export function argSummary(args, max = 80) {
  if (args === null || args === undefined) return '';
  let s;
  if (typeof args !== 'object' || Array.isArray(args)) s = typeof args === 'string' ? args : JSON.stringify(args);
  else s = Object.entries(args).map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`).join(', ');
  s = s.replace(/\s+/g, ' ').trim();
  return s.length > max ? s.slice(0, max - 3) + '...' : s;
}

/** Pretty JSON for the expanded view of the arguments. */
export const argsJson = args => { try { return JSON.stringify(args ?? {}, null, 2); } catch { return String(args); } };

/** True when a scroller is at (or very near) its bottom. */
export const atBottom = (el, slack = 32) => !!el && el.scrollHeight - el.scrollTop - el.clientHeight <= slack;

/** The answer text of a streamed turn so far: every text part, in order. */
export const answerText = turn => (turn?.parts ?? []).filter(p => p.kind === 'text').map(p => p.text).join('');

/**
 * What a cut-off stream showed and the record does not show yet. The controller records the text next to tool calls when the calls arrive, so
 * that part of the partial reply is already in the entries.
 */
export function unrecordedReply(partial, entries) {
  const list = entries ?? [], from = list.findLastIndex(e => !e?.reverted && INPUTS.includes(e?.role));
  let rest = String(partial ?? '').trim();
  for (let i = from + 1; i < list.length; i++) {
    const e = list[i], recorded = e?.role === 'assistant_progress' || (e?.role === 'assistant' && continuesTurn(list[i + 1]));
    const text = recorded ? String(e.text ?? '').trim() : '';
    if (!text) continue;
    if (!rest.startsWith(text)) return text.startsWith(rest) ? '' : rest;
    rest = rest.slice(text.length).trim();
  }
  return rest;
}

/** True when the record has an input after the one with this index: that turn is closed, so the record has the text of its reply. */
export const hasNewerInput = (entries, index) => Number.isInteger(index) && (entries ?? []).some(e => !e?.reverted && INPUTS.includes(e?.role) && e.index > index);

/** Recorded entries without the turn that the page still draws from its stream: its message and all that it recorded so far. */
export function withoutLiveTurn(entries, input) {
  const at = entries.findLastIndex(e => !e?.reverted && INPUTS.includes(e?.role) && e.text === input);
  const after = entries.slice(at + 1);
  return at < 0 || after.some((_, i) => endsTurn(after, i)) ? entries : entries.slice(0, at);
}

/** Body and decision path for an approval. */
export const approvalPath = (requestId, verb) => `/permissions/approvals/${encodeURIComponent(requestId)}/${verb === 'approve' ? 'approve' : 'deny'}`;

/**
 * The note on the turn that started recording. turn.recordingStarted is the session the controller made; the reason names a subagent only
 * when that session came from subagent_started (turn.parentSession), not when the controller recorded the root session lazily.
 */
export function recordingNote(turn) {
  const made = typeof turn?.recordingStarted === 'string' ? turn.recordingStarted : '';
  if (!made && turn?.recordingStarted !== true) return '';
  return made && turn.parentSession === made
    ? 'Recording started with this message. A subagent needs a recorded session, so the controller made one. Earlier messages of this tab are not in it.'
    : `Recording started with this message${made ? ` in session ${shortId(made)}` : ''}. Earlier messages of this tab are not in it.`;
}

/** A control response is line-based controller text: each single line break stays a line break (Markdown hard break), except in code fences. */
export function controlText(text) {
  const lines = String(text ?? '').split('\n');
  let fence = false;
  return lines.map((l, i) => {
    if (/^\s*(```|~~~)/.test(l)) { fence = !fence; return l; }
    const next = lines[i + 1];
    return !fence && l.trim() && next !== undefined && next.trim() && !/^\s*(```|~~~)/.test(next) ? l.replace(/\s*$/, '  ') : l;
  }).join('\n');
}
