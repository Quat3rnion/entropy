import {limitPayload, limitProblem, spendLabel} from './spending.js';

export function goalDraft(goal) {
  return {
    title: goal?.title ?? '', objective: goal?.objective ?? '', owner: goal?.owner ?? '',
    criteria: goal?.criteria?.map(item => item.text).join('\n') ?? '',
    type: goal?.schedule?.kind?.type ?? 'interval',
    seconds: goal?.schedule?.kind?.seconds ?? 3600, time: goal?.schedule?.kind?.time ?? '09:00',
    limit: goal?.limit_usd == null ? '' : String(goal.limit_usd), cardIds: [],
  };
}

export function goalInput(draft, owners) {
  const title = draft.title.trim(), objective = draft.objective.trim();
  const criteria = draft.criteria.split('\n').map(value => value.trim()).filter(Boolean);
  const bytes = s => new TextEncoder().encode(s).length;
  const problem = !title || bytes(title) > 240 ? 'Enter a title of 1 to 240 bytes.'
    : !objective || bytes(objective) > 16384 ? 'Enter an objective of 1 to 16384 bytes.'
    : !owners.some(row => row.value === draft.owner) ? 'Select an agent from this project.'
    : !criteria.length || criteria.length > 50 || criteria.some(row => bytes(row) > 2048)
      ? 'Enter 1 to 50 success criteria, one per line, with at most 2048 bytes each.'
    : new Set(criteria).size !== criteria.length ? 'Success criteria must be distinct.'
    : draft.type === 'daily' && !/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(draft.time)
      ? 'Enter a daily time in UTC (HH:MM).'
    : draft.type === 'interval' && (!Number.isSafeInteger(draft.seconds) || draft.seconds <= 0)
      ? 'Enter a positive whole number of seconds.'
    : limitProblem(draft.limit);
  if (problem) return {problem};
  const kind = draft.type === 'daily' ? {type: 'daily', time: draft.time}
    : {type: 'interval', seconds: draft.seconds};
  return {data: {title, objective, owner: draft.owner, criteria, kind, ...limitPayload(draft.limit), card_ids: [...draft.cardIds]}};
}

export function goalProgress(goal) {
  const rows = goal.criteria;
  return Array.isArray(rows) && rows.every(row => typeof row.checked === 'boolean')
    ? `${rows.filter(row => row.checked).length} / ${rows.length}` : 'unknown';
}

export function goalSpend(goal) {
  return spendLabel(goal.spend) || (goal.spend?.priced_calls === 0 && goal.spend?.unpriced_calls === 0
    ? 'No calls recorded' : 'unknown');
}

export function nextHeartbeat(goal) {
  return goal.status === 'active' && !goal.budget_pause && goal.schedule?.enabled
    ? goal.schedule.next_at ?? null : null;
}
