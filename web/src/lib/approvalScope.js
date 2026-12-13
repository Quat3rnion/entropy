// 1.03: scope the pending-approval list by agent without hiding requests behind a filter the operator cannot see.
// `pending` is the last read list (null before the first read); `filter` is 'all' or an agent name.
// A filter whose agent has no request left is dropped and reported in `cleared`. The active filter is always one of
// `agents`, and `selectable` is true whenever the selector changes what is shown or a filter is applied.
export function approvalScope(pending, filter = 'all') {
  const rows = pending ?? [];
  const names = [...new Set(rows.map(r => r.agent))].sort();
  let active = filter || 'all', cleared = '';
  if (pending && active !== 'all' && !names.includes(active)) { cleared = active; active = 'all'; }
  const agents = active !== 'all' && !names.includes(active) ? [...names, active].sort() : names;
  const shown = active === 'all' ? rows : rows.filter(r => r.agent === active);
  return {agents, filter: active, shown, total: rows.length, cleared, selectable: active !== 'all' || agents.length > 1};
}
