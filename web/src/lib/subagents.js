// Subagents (M773): pure helpers for the nested subagent blocks in chat, card and session transcripts, and for @agent completion. No DOM.
// The stream reducer itself is in chatstream.js (applyEvent folds subagent_* events into {kind: 'subagent'} parts).

// unknown: a recorded entry that still says running (for example after a controller restart); the page never spins for it.
export const STATUS_LABEL = {running: 'running', done: 'done', error: 'error', stopped: 'stopped', lost: 'no result', unknown: 'status unknown'};
export const STATUS_TONE = {running: 'info', done: 'ok', error: 'bad', stopped: 'warn', lost: 'unknown', unknown: 'unknown'};

/** Every part of a turn, the parts inside subagent children included, depth first. */
export function allParts(parts) {
  const out = [];
  for (const p of Array.isArray(parts) ? parts : []) { out.push(p); if (p?.kind === 'subagent') out.push(...allParts(p.child?.parts)); }
  return out;
}

/**
 * The approval and interaction cards inside the children of these subagent parts, at any depth, in order. They are drawn at the top-level block
 * (or beside a Zen line), so they stay visible and actionable while a block is collapsed. Each is {owner, part, index, agent}: owner is the child
 * turn that holds the part, index its position there.
 */
export function asksIn(parts) {
  const out = [];
  const walk = sub => (sub.child?.parts ?? []).forEach((p, index) => {
    if (p.kind === 'approval' || p.kind === 'interaction') out.push({owner: sub.child, part: p, index, agent: sub.agent});
    else if (p.kind === 'subagent') walk(p);
  });
  for (const p of Array.isArray(parts) ? parts : []) if (p?.kind === 'subagent') walk(p);
  return out;
}

/** "12 tokens", "4.2k tokens", "1.3M tokens"; '' when unknown. */
export function tokensText(n) {
  if (!Number.isFinite(n) || n < 0) return '';
  if (n < 1000) return `${n} ${n === 1 ? 'token' : 'tokens'}`;
  if (n < 1e6) return `${(n / 1000).toFixed(n < 10000 ? 1 : 0)}k tokens`;
  return `${(n / 1e6).toFixed(1)}M tokens`;
}
/** "$0.0042", "$1.20"; '' when the cost is unknown (null): never $0 for unknown. */
export function costText(c) {
  if (!Number.isFinite(c) || c < 0) return '';
  return c === 0 ? '$0' : c < 0.01 ? `$${c.toFixed(4)}` : `$${c.toFixed(2)}`;
}
/** Tokens and cost as one line, for example "4.2k tokens · $0.03"; "cost unknown" when the tokens are known and the cost is null; "~" when estimated. */
export function usageText(u) {
  if (!u || typeof u !== 'object') return '';
  const t = (u.estimated && tokensText(u.tokens) ? '~' : '') + tokensText(u.tokens), c = costText(u.cost);
  return [t, c || (t ? 'cost unknown' : '')].filter(Boolean).join(' \u00b7 ');
}

const s = v => (typeof v === 'string' ? v : '');
/** A recorded "subagent" transcript entry: JSON {id, session_id, agent, description, status, result_excerpt, usage}. null when the text is not one. */
export function parseSubagentEntry(text) {
  let j; try { j = JSON.parse(String(text ?? '')); } catch { return null; }
  if (!j || typeof j !== 'object' || Array.isArray(j) || typeof j.id !== 'string' || !j.id) return null;
  const u = j.usage && typeof j.usage === 'object' ? j.usage : null, st = s(j.status);
  return {kind: 'subagent', recorded: true, id: j.id, sessionId: s(j.session_id), agent: s(j.agent), description: s(j.description),
    status: st === 'running' ? 'unknown' : ['done', 'error', 'stopped'].includes(st) ? st : 'lost', resultExcerpt: s(j.result_excerpt),
    usage: usageOf(u)};
}
/** {tokens, cost, estimated} from a usage object; null when there is none. Unknown numbers stay null. */
export function usageOf(u) {
  if (!u || typeof u !== 'object') return null;
  return {tokens: Number.isFinite(u.tokens) ? u.tokens : null, cost: Number.isFinite(u.cost) ? u.cost : null, ...(u.estimated === true ? {estimated: true} : {})};
}

/**
 * @agent completion entries from GET /api/agents?project=ID ({agents, global}; the controller lists the effective definitions): the agents of this project and the global ones (a project agent overrides a
 * global one of the same name), without the orchestrator. description is the definition's description, else the first line of its system prompt,
 * else its model.
 */
export function agentCompletions(agents, global, project) {
  const orch = global?.name || 'orchestrator', byName = new Map();
  for (const a of Array.isArray(agents) ? agents : []) {
    if (!a || typeof a.name !== 'string' || !a.name || a.name === orch) continue;
    const scope = a.scope, own = scope && typeof scope === 'object' && scope.project === project, glob = scope === 'global';
    if (!own && !glob) continue;
    if (byName.has(a.name) && !own) continue;
    const line = s(a.description).trim() || s(a.system_prompt).split('\n').map(x => x.trim()).find(Boolean) || '';
    const desc = line ? (line.length > 90 ? line.slice(0, 89) + '\u2026' : line) : a.model ? `model ${a.model}` : 'agent';
    byName.set(a.name, {name: a.name, description: desc, scope: own ? 'project' : 'global'});
  }
  return [...byName.values()].sort((x, y) => x.name.localeCompare(y.name));
}
