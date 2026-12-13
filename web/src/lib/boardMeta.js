// 3.01: owner and attempt counts of every card of a project come from one summary read,
// GET /api/board/meta?project=P -> {project, total, cards: {[id]: {owner, attempts}}}.
// Owner is the assigned owner of a delegated card; an empty or null owner means the card has none.

const count = v => (Number.isInteger(v) && v >= 0 ? v : undefined);

/**
 * The per-card map of a summary, or null when the payload does not belong to `project` or has no card map.
 * A malformed row keeps its card with undefined fields, so the view shows "unknown" instead of a guess.
 */
export function metaCards(payload, project) {
  if (!payload || typeof payload !== 'object' || payload.project !== project) return null;
  const cards = payload.cards;
  if (!cards || typeof cards !== 'object' || Array.isArray(cards)) return null;
  const out = {};
  for (const [id, row] of Object.entries(cards)) {
    const owner = row?.owner === null ? '' : typeof row?.owner === 'string' ? row.owner : undefined;
    out[id] = {owner, attempts: count(row?.attempts)};
  }
  return out;
}

/** The text of one Owner or Attempts cell. `state` is ui.metaState: idle, loading, ready or unavailable. */
export function metaCell(state, meta, id, field) {
  const s = state?.state;
  if (s === 'unavailable') return 'unavailable';
  if (s !== 'ready') return 'loading';
  const row = meta?.[id];
  // A card created after the last summary read: the next board refresh reads it.
  if (!row) return 'not read yet';
  const v = row[field];
  if (v === undefined) return 'unknown';
  if (field === 'owner') return v || 'unassigned';
  return String(v);
}

/**
 * Owner filter choices: each known owner, then "Unassigned" (value 'unclaimed', the saved filter value).
 * A saved choice that no card has (another project, or the summary is unavailable) stays listed, so the select
 * shows what filters the view and Clear can remove it.
 */
export function ownerOptions(meta, current, state) {
  const names = new Set();
  let none = false;
  for (const row of Object.values(meta ?? {})) {
    if (row?.owner === undefined) continue;
    if (row.owner) names.add(row.owner); else none = true;
  }
  const opts = [...names].sort((a, b) => a.localeCompare(b)).map(o => ({value: o, label: o}));
  if (none) opts.push({value: 'unclaimed', label: 'Unassigned'});
  if (current && current !== 'all' && !opts.some(o => o.value === current)) {
    const name = current === 'unclaimed' ? 'Unassigned' : current;
    opts.push({value: current, label: state?.state === 'ready' ? `${name} (no cards)` : `${name} (owners not read)`});
  }
  return opts;
}
