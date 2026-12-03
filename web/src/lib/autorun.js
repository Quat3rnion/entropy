// Automatic card run (M7.22): POST /api/cards/:id/auto-run {max_attempts} -> CardRunOutcome
// {card_id, status: review|ran|blocked|failed|already_running|circuit_broken, card_state, steps, checks{regression, base, candidate_revision}, error, steps_summary}.
export const DEFAULT_ATTEMPTS = 3;
export const MAX_ATTEMPTS = 10;

export function attemptsProblem(text) {
  const s = String(text ?? '').trim();
  if (!/^\d+$/.test(s) || Number(s) < 1 || Number(s) > MAX_ATTEMPTS) return `Enter a whole number from 1 to ${MAX_ATTEMPTS}.`;
  return '';
}
export const attemptsPayload = text => ({max_attempts: Number(String(text).trim())});

const CHECKS = ['regression', 'base'];
const STATE = v => (v === 'passed' || v === 'failed' ? v : 'not_run');

/** A view model of the outcome. Checks the controller did not send are not_run, never passed. */
export function autoRunView(o) {
  if (!o || typeof o !== 'object') return null;
  const checks = CHECKS.map(name => ({name, state: STATE(o.checks?.[name])}));
  const base = {checks, revision: String(o.checks?.candidate_revision ?? ''), error: o.error ? String(o.error) : '', state: String(o.card_state ?? ''), steps: Number.isFinite(o.steps) ? o.steps : null,
    tools: (Array.isArray(o.steps_summary) ? o.steps_summary : []).map(s => String(s?.tool ?? '')).filter(Boolean)};
  switch (o.status) {
    case 'plan_ready':
      return {...base, tone: 'info', role: 'status', title: 'Plan ready', text: 'The card waits for plan approval. Verification has not run.'};
    case 'review': case 'ran':
      return {...base, tone: 'ok', role: 'status', title: 'Run landed on review', text: o.checks?.regression === 'passed'
        ? 'The candidate passed verification. The card waits for your review; the controller did not complete it.'
        : 'A deliverable is available for review. The controller did not report a passed verification check.'};
    case 'blocked':
      return {...base, tone: 'warn', role: 'alert', title: 'Run blocked the card', text: 'Verification did not pass. The changes are kept for inspection, and the card is blocked.'};
    case 'failed':
      return {...base, tone: 'bad', role: 'alert', title: 'Run failed', text: 'The run did not finish. The controller error is below.'};
    case 'circuit_broken':
      return {...base, tone: 'bad', role: 'alert', title: 'Circuit breaker open', text: 'The card failed its automatic runs too many times in a row, so the controller stopped retrying and blocked it. Fix the cause, then unblock the card before you run it again.'};
    case 'waiting_for_operator':
      return {...base, tone: 'warn', role: 'status', title: 'Waiting for you', text: 'The agent asked you something and stopped; the card is blocked until you answer. The question is shown above. Answering makes the card eligible again; it does not start it.'};
    case 'spending_paused':
      return {...base, tone: 'warn', role: 'status', title: 'Spending paused', text: 'The controller stopped before the next provider request. Raise the limit or use Resume once in the card inspector.'};
    case 'waiting_on_children':
      return {...base, tone: 'warn', role: 'status', title: 'Waiting for child cards', text: 'Run the child cards listed in the Overview. The controller assembles their deliverables after they finish.'};
    case 'waiting_on_model':
      return {...base, tone: 'warn', role: 'status', title: 'Waiting for provider capacity', text: 'The controller will continue the queued phase when a slot is available.'};
    case 'already_running':
      return {...base, tone: 'info', role: 'status', title: 'Already running', text: 'The card is already reserved by a run. Nothing new was started.'};
    default:
      return {...base, tone: 'unknown', role: 'status', title: `Unknown result: ${String(o.status ?? 'none')}`, text: 'The controller answered with a status this page does not know.'};
  }
}
