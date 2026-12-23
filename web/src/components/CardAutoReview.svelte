<script>
  import {reviewHistory} from '../lib/auto-review.js';
  import {ui} from '../lib/store.svelte.js';

  let {card, review, events} = $props();
  const current = $derived(card.status === 'review' && ui.settings?.auto_review_profile ? review?.attempt_id : '');
  const history = $derived(reviewHistory(events, card.id, current));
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
