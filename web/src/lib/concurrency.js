// Per-provider concurrency caps (GET /api/concurrency, PUT /api/concurrency/:provider_id {max}).
// GET lists only providers with a stored cap; a provider absent from it has no limit. max 0 pauses the provider; null clears the cap.
export const CAP_LIMIT = 10000;

/** The status row for one provider, or null when it has no stored cap. */
export function capOf(list, id) {
  return (Array.isArray(list) ? list : []).find(r => r?.provider_id === id && r.max !== null && r.max !== undefined) ?? null;
}

/** Problem text for the cap field, '' when valid. An empty field means no limit. */
export function capProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return '';
  if (!/^\d+$/.test(s)) return 'Enter a whole number from 0 to 10000, or leave the field empty for no limit.';
  if (Number(s) > CAP_LIMIT) return `The highest cap is ${CAP_LIMIT}.`;
  return '';
}

/** Request body for PUT /api/concurrency/:id. */
export function capPayload(text) {
  const s = String(text ?? '').trim();
  return {max: s ? Number(s) : null};
}

/** The field text for a stored cap. */
export const capText = row => (row ? String(row.max) : '');

/** One sentence that states what the stored cap does. */
export function capSummary(row) {
  if (!row) return 'No limit: the controller does not bound requests to this provider.';
  if (row.max === 0) return 'Paused (cap 0): the controller refuses every inference request to this provider.';
  return `At most ${row.max} concurrent inference ${row.max === 1 ? 'request' : 'requests'}.`;
}

/** Live counters, as reported by the controller when the list was read. */
export function counterText(row) {
  if (!row) return '';
  const n = v => (Number.isFinite(v) ? v : 0);
  return `${n(row.in_flight)} of ${row.max} in flight, ${n(row.waiting)} waiting.`;
}

/** True when a cap this low can starve agents that run in parallel. */
export const lowCap = text => { const s = String(text ?? '').trim(); return /^\d+$/.test(s) && Number(s) <= 1; };

/** True when the error text is the chat fast-fail answer at the cap. */
export const isBusy = text => /^Model busy:|at its concurrency limit/.test(String(text ?? ''));
