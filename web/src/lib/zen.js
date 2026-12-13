// Zen mode (M7.29): a transcript shows only the answers. Each run of consecutive work (thinking blocks and tool calls) becomes one collapsed
// line, for example "Worked · 3 tools · thought 6s". Nothing is removed: the line expands to the same rows as without Zen. Pure: no DOM.
import {toolStatus} from './toolfmt.js';
import {isMessagingLine} from './messages.js';

/** Thinking and tool parts of a streamed turn are work; text and approvals are not (an approval blocks the run, so it stays visible). */
// M773: a subagent block is work too; the approvals and questions inside it are drawn beside the line, so they stay visible.
// M775: an agent message line is work too ("· 3 messages").
export const isWorkPart = p => p?.kind === 'thinking' || p?.kind === 'tool' || p?.kind === 'subagent' || p?.kind === 'message';

/**
 * Split an ordered list into runs. Consecutive items for which isWork(item) is true become one {work: true, key, items: [{item, index}]};
 * every other item is {work: false, key, item, index}. key is the index of the first item, so it stays stable while a stream grows.
 */
export function runs(list, isWork) {
  const out = []; let cur = null;
  (Array.isArray(list) ? list : []).forEach((item, index) => {
    if (isWork(item, index)) { if (!cur) { cur = {work: true, key: index, items: []}; out.push(cur); } cur.items.push({item, index}); }
    else { cur = null; out.push({work: false, key: index, item, index}); }
  });
  return out;
}

// Unlike Zen, normal mode groups only consecutive completed calls. Active work,
// errors, approvals and messages must stay visible even when a group is closed.
export function toolRuns(list, callOf) {
  return runs(list, (item, index) => {
    const call = callOf(item, index);
    return call && !isMessagingLine(call) && call.ok !== false && toolStatus(call.state, call.output) === 'done'
      && !/^exit -?[1-9]\d*\b/.test(call.output ?? '');
  }).flatMap(group => group.work && group.items.length === 1
    ? [{work: false, key: group.key, ...group.items[0]}] : [group]);
}

/**
 * Counts of one work run. entries are chat parts: {kind: 'thinking', startedAt, endedAt} or {kind: 'tool', state, output}. A recorded call
 * has no state; its output decides. thoughtMs is null when no thinking block has a known duration.
 */
export function workStats(entries) {
  const s = {tools: 0, thoughts: 0, errors: 0, thoughtMs: null, streaming: false};
  for (const p of Array.isArray(entries) ? entries : []) {
    if (p?.kind === 'thinking') {
      s.thoughts++;
      if (p.startedAt !== null && p.startedAt !== undefined && p.endedAt === null) s.streaming = true;
      else if (Number.isFinite(p.startedAt) && Number.isFinite(p.endedAt)) s.thoughtMs = (s.thoughtMs ?? 0) + Math.max(0, p.endedAt - p.startedAt);
    } else if (p?.kind === 'subagent') {
      s.subagents = (s.subagents ?? 0) + 1;
      if (p.status === 'running') s.streaming = true; else if (p.status === 'error') s.errors++;
    } else if (p?.kind === 'message') {
      s.messages = (s.messages ?? 0) + 1;
    } else if (p?.kind === 'tool' && p.messages?.length) {
      // M775: an agent_message call with its messages counts as those messages, not as a tool.
      s.messages = (s.messages ?? 0) + p.messages.length;
      const st = toolStatus(p.state || 'done', p.output);
      if (st === 'running') s.streaming = true; else if (st === 'error') s.errors++;
    } else if (p?.kind === 'tool') {
      s.tools++;
      const st = toolStatus(p.state || 'done', p.output);
      if (st === 'running') s.streaming = true; else if (st === 'error') s.errors++;
    }
  }
  return s;
}

/** Chat parts grouped for Zen. While the turn streams, its last group is live even between two model steps. */
export function zenParts(parts, streaming = false) {
  const g = runs(parts, isWorkPart);
  for (const r of g) if (r.work) r.stats = workStats(r.items.map(x => x.item));
  const last = g.at(-1);
  if (streaming && last?.work) last.stats.streaming = true;
  return g;
}

/** Recorded tool calls ({name, args, output}) as one work run. */
export const callStats = calls => workStats((Array.isArray(calls) ? calls : []).map(c => (c?.kind === 'subagent' || c?.kind === 'message' || c?.kind === 'child_card' ? c : {kind: 'tool', state: '', output: c?.output, ...(c?.messages?.length ? {messages: c.messages} : {})})));

const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;
/** "thought 6s", "thought <1s", or "thought" when the time is not known. */
export function thoughtText(s) {
  if (!s?.thoughts) return '';
  if (s.thoughtMs === null) return 'thought';
  return s.thoughtMs < 1000 ? 'thought <1s' : `thought ${Math.round(s.thoughtMs / 1000)}s`;
}

/** The collapsed line: {head, facts, error}. head is "Working…" while live, else "Worked"; error is "1 error" or ''. */
export function workLabel(s) {
  const facts = [];
  if (s?.tools) facts.push(plural(s.tools, 'tool'));
  if (s?.subagents) facts.push(plural(s.subagents, 'subagent'));
  if (s?.messages) facts.push(plural(s.messages, 'message'));
  const t = thoughtText(s); if (t) facts.push(t);
  return {head: s?.streaming ? 'Working\u2026' : 'Worked', facts, error: s?.errors ? plural(s.errors, 'error') : ''};
}

/** The whole line as text, for an accessible name: "Worked · 3 tools · thought 6s · 1 error". */
export const workText = s => { const l = workLabel(s); return [l.head, ...l.facts, l.error].filter(Boolean).join(' \u00b7 '); };
