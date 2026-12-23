import {redactText} from './format.js';

export function reviewProse(value, max) {
  if (typeof value !== 'string') return '';
  // Show the reviewer's explanation, not a pasted payload or patch.
  if (/^\s*(?:\{|\[)|```|diff --git |@@ -\d|-----BEGIN [^-]*PRIVATE KEY-----/m.test(value)) return 'Embedded data omitted.';
  return redactText(value).slice(0, max);
}

const outcomes = {
  done: ['Marked Done', 'The controller marked the card Done under the local patch policy.'],
  publication_requested: ['Publication requested', 'Publication was requested. This record does not mean the forge checks passed or the card moved to Done.'],
  rework_pending: ['Rework pending', 'The reviewer requested another attempt.'],
  needs_operator: ['Operator needed', 'The controller left this attempt for an operator.'],
  stale: ['Result not applied', 'The review no longer matched the candidate or its binding.'],
};
const verdicts = {approve: 'Recommended approval', request_changes: 'Requested changes', needs_input: 'Needs more evidence'};
const id = value => typeof value === 'string' && /^[\w.-]{1,192}$/.test(value) && redactText(value) === value;

// The Board returns events in ascending sequence. A finished record contains its
// own complete identity; never borrow a verdict or identity from another attempt.
// `current` is the attempt that automatic review can still claim, or nothing.
export function reviewHistory(events, cardId, current = '') {
  const rows = new Map();
  const latestByAttempt = new Map();
  let unreadable = false;
  for (const e of events ?? []) {
    if (e.card_id !== cardId) continue;
    const dispatched = e.kind === 'auto_review.rework_dispatched', blocked = e.kind === 'auto_review.rework_needs_operator';
    if (!dispatched && !blocked && !['auto_review.claimed', 'auto_review.unsent', 'auto_review.finished', 'auto_review.stopped', 'manual_review.claimed', 'manual_review.finished'].includes(e.kind)) continue;
    try {
      const d = JSON.parse(e.detail);
      if (dispatched || blocked) {
        const prior = latestByAttempt.get(dispatched ? d?.predecessor : d?.attempt_id);
        if (!prior?.pendingRework) continue;
        // A stopped rework can start again, and can stop again: the latest readable follow-up wins.
        if (dispatched && id(d.attempt_id) && d.attempt_id !== d.predecessor)
          prior.followup = {label: 'Replacement attempt reserved', successor: d.attempt_id};
        if (blocked && typeof d.reason === 'string' && d.reason.trim())
          prior.followup = {label: 'Rework needs an operator', reason: reviewProse(d.reason, 512)};
        continue;
      }
      if (e.kind === 'auto_review.unsent') {
        if (!d || !id(d.attempt_id) || !id(d.reviewer_session)) { unreadable = true; continue; }
        // The controller removed this claim. The event names only the attempt and the session: the claim has the rest.
        const claim = rows.get(`${d.attempt_id}:${d.reviewer_session}`);
        if (claim?.claimed) Object.assign(claim, {claimed: false, unsent: true, reason: reviewProse(d.reason, 512),
          label: d.attempt_id === current ? 'Not sent. Automatic review tries again' : 'Not sent',
          detail: 'The review request did not leave the controller. No reviewer received it.'});
        continue;
      }
      const stopped = e.kind === 'auto_review.stopped';
      if (!d || !id(d.attempt_id) || !id(d.reviewer_profile) || typeof d.candidate_revision !== 'string' || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(d.candidate_revision) ||
        (stopped ? d.result !== 'needs_operator' || Object.hasOwn(d, 'reviewer_session') || Object.hasOwn(d, 'verdict') : !id(d.reviewer_session))) {
        unreadable = true; continue;
      }
      const finished = e.kind === 'auto_review.finished' || e.kind === 'manual_review.finished' || stopped;
      const outcome = finished && Object.hasOwn(outcomes, d.result) ? outcomes[d.result] : null;
      const v = outcome && d.result !== 'stale' && d.verdict;
      const verdict = v && Object.hasOwn(verdicts, v.decision) && typeof v.rationale === 'string' && Array.isArray(v.findings) ? v : null;
      const key = `${d.attempt_id}:${d.reviewer_session ?? ''}`;
      const row = {
        key,
        attempt: d.attempt_id, revision: d.candidate_revision, profile: d.reviewer_profile, session: d.reviewer_session, stopped, claimed: !finished,
        label: outcome?.[0] ?? (finished ? 'Outcome unavailable' : 'Claim recorded'),
        detail: outcome?.[1] ?? (finished ? 'The controller reported an unrecognized outcome.' : 'No result is recorded for this claim. Current reviewer activity is unknown.'),
        decision: verdict ? (verdict.decision === 'approve' && ['done','publication_requested'].includes(d.result) ? 'Signed off' : verdicts[verdict.decision]) : '',
        pendingRework: finished && d.result === 'rework_pending' && verdict?.decision === 'request_changes',
        reason: outcome ? reviewProse(d.reason, 512) : '', rationale: reviewProse(verdict?.rationale, 2048),
        findings: (verdict?.findings ?? []).slice(0, 8).map(s => reviewProse(s, 512)).filter(Boolean),
      };
      // A later record of the attempt replaces a request that was not sent.
      const prior = latestByAttempt.get(d.attempt_id);
      if (prior?.unsent) rows.delete(prior.key);
      rows.set(key, row);
      latestByAttempt.set(d.attempt_id, row);
    } catch { unreadable = true; }
  }
  return {rows: [...rows.values()].reverse(), unreadable};
}
