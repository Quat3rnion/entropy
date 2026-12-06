const paths = value => Array.isArray(value) ? value.filter(path => typeof path === 'string') : [];

export function restoreModel(preview) {
  const conflicts = paths(preview?.conflicts);
  return {
    diff: typeof preview?.diff === 'string' ? preview.diff : '',
    files: paths(preview?.restored), kept: paths(preview?.kept), conflicts,
    canForce: conflicts.length > 0,
  };
}

export function turnCheckpoints(rows) {
  const turns = new Map(), changed = new Set();
  for (const row of Array.isArray(rows) ? rows : []) {
    if (!Number.isInteger(row?.message_index)) continue;
    const k = row.message_index;
    if (!turns.has(k) || row.step < turns.get(k).step) turns.set(k, row);
    if (paths(row.changed).length) changed.add(k);
  }
  for (const k of turns.keys()) if (!changed.has(k)) turns.delete(k);
  return turns;
}

/** Indices of the transcript rows that get the restore button: the last assistant or tool row of each turn that is not reverted, once per turn. */
export function restoreRows(rows) {
  const last = new Map();
  (Array.isArray(rows) ? rows : []).forEach((m, i) => {
    if ((m?.role === 'assistant' || m?.role === 'tool') && !m.reverted) last.set(m.turn === undefined ? `row${i}` : m.turn, i);
  });
  return new Set([...last.values()].sort((a, b) => a - b));
}
