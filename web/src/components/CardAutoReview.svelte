<script module>
  import {redactText} from '../lib/format.js';

  export function reviewProse(value, max) {
    if (typeof value !== 'string') return '';
    // Show the reviewer's explanation, not a pasted payload or patch.
    if (/^\s*(?:\{|\[)|```|diff --git |@@ -\d|-----BEGIN [^-]*PRIVATE KEY-----/m.test(value)) return 'Embedded data omitted.';
    return redactText(value).slice(0, max);
  }
</script>

<script>
  import {ui} from '../lib/store.svelte.js';

  let {card, events} = $props();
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
  const history = $derived.by(() => {
    const rows = new Map();
    const latestByAttempt = new Map();
    let unreadable = false;
    for (const e of events ?? []) {
      if (e.card_id !== card.id) continue;
      const dispatched = e.kind === 'auto_review.rework_dispatched', blocked = e.kind === 'auto_review.rework_needs_operator';
      if (!dispatched && !blocked && !['auto_review.claimed', 'auto_review.finished', 'auto_review.stopped', 'manual_review.claimed', 'manual_review.finished'].includes(e.kind)) continue;
      try {
        const d = JSON.parse(e.detail);
        if (dispatched || blocked) {
          const prior = latestByAttempt.get(dispatched ? d?.predecessor : d?.attempt_id);
          if (!prior?.pendingRework || prior.followup) continue;
          if (dispatched && id(d.attempt_id) && d.attempt_id !== d.predecessor)
            prior.followup = {label: 'Replacement attempt reserved', successor: d.attempt_id};
          if (blocked && typeof d.reason === 'string' && d.reason.trim())
            prior.followup = {label: 'Rework needs an operator', reason: reviewProse(d.reason, 512)};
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
          attempt: d.attempt_id, revision: d.candidate_revision, profile: d.reviewer_profile, session: d.reviewer_session, stopped,
          label: outcome?.[0] ?? (finished ? 'Outcome unavailable' : 'Claim recorded'),
          detail: outcome?.[1] ?? (finished ? 'The controller reported an unrecognized outcome.' : 'No result is recorded for this claim. Current reviewer activity is unknown.'),
          decision: verdict ? (verdict.decision === 'approve' && ['done','publication_requested'].includes(d.result) ? 'Signed off' : verdicts[verdict.decision]) : '',
          pendingRework: finished && d.result === 'rework_pending' && verdict?.decision === 'request_changes',
          reason: outcome ? reviewProse(d.reason, 512) : '', rationale: reviewProse(verdict?.rationale, 2048),
          findings: (verdict?.findings ?? []).slice(0, 8).map(s => reviewProse(s, 512)).filter(Boolean),
        };
        rows.set(key, row);
        latestByAttempt.set(d.attempt_id, row);
      } catch { unreadable = true; }
    }
    return {rows: [...rows.values()].reverse(), unreadable};
  });
  const knownSession = r => card.project_id === ui.project && ui.sessions?.some(s => s.id === r.session && s.project === card.project_id && s.profile_id === r.profile);
  function openSession(r) { if (knownSession(r)) { ui.session = r.session; ui.view = 'sessions'; } }
</script>

{#if history.rows.length || history.unreadable || card.status === 'review'}
  <section class="stack tight" aria-label="Adversarial review records">
    <h3>Adversarial review records</h3>
    {#if !events}<p class="hint">Card events unavailable. Reviewer sign-off is unknown.</p>
    {:else if !history.rows.length && !history.unreadable}<p class="hint">No adversarial review recorded.</p>{/if}
    {#if history.unreadable}<p class="note warn">A reviewer record could not be read.</p>{/if}
    {#each history.rows as r (r.key)}
      <details class="disclosure">
        <summary><strong>{r.followup ? 'Rework requested' : r.label}</strong><span class="faint wrap-any">Attempt <code>{r.attempt}</code></span>
          {#if r.followup}<span class="hint">{r.followup.successor ? 'Replacement reserved' : 'Operator needed'}</span>{/if}
        </summary>
        <div class="dbody">
          <dl class="kv">
            <dt>Reviewer verdict</dt><dd>{r.decision || 'No verdict recorded'}</dd>
            {#if r.followup}<dt>Outcome at review</dt><dd>{r.label}</dd>{/if}
            <dt>Candidate</dt><dd><code class="wrap-any">{r.revision}</code></dd>
            <dt>Reviewer profile</dt><dd><code class="wrap-any">{r.profile}</code></dd>
            <dt>Session</dt><dd>{#if r.stopped}No session started{:else if knownSession(r)}<button class="link wrap-any" onclick={() => openSession(r)} aria-label="Open reviewer session {r.session}">{r.session}</button>{:else}<code class="wrap-any">{r.session}</code><span class="hint block">Not in the loaded sessions.</span>{/if}</dd>
          </dl>
          {#if r.rationale}<p class="wrap-any"><b>Rationale:</b> {r.rationale}</p>{/if}
          {#if r.findings.length}
            <div><h4>Findings</h4><ul aria-label="Reviewer findings">{#each r.findings as finding}<li class="wrap-any">{finding}</li>{/each}</ul></div>
          {/if}
          <p class="hint">{r.detail}</p>
          {#if r.reason}<p class="hint wrap-any">{r.reason}</p>{/if}
          {#if r.followup}
            <div class="note" class:warn={!!r.followup.reason}>
              <b>{r.followup.label}</b>
              {#if r.followup.successor}<p>Attempt <code class="wrap-any">{r.followup.successor}</code>. The reservation does not report current activity.</p>
              {:else}<p class="wrap-any">{r.followup.reason}</p>{/if}
            </div>
          {/if}
        </div>
      </details>
    {/each}
  </section>
{/if}
