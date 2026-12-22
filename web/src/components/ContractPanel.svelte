<script>
  // Completion contract and its evidence. Required checks come from the card's completion.contract_set events
  // (the API has no read endpoint for the contract). Recorded checks come from GET /api/checks/:id.
  import InfoNote from './InfoNote.svelte';
  import StatusMark from './StatusMark.svelte';
  import {contractFrom, contractRows, relTime} from '../lib/format.js';
  import {checkState, uncountedChecks, RECORDED_CHECKS} from '../lib/checks.js';
  import {ui} from '../lib/store.svelte.js';
  let {events, checks, compact = false} = $props();
  const contract = $derived(events ? contractFrom(events) : null);
  const rows = $derived(contractRows(contract?.checks ?? [], checks ?? [], checkState));
  const uncounted = $derived(uncountedChecks(contract?.checks));
  const notRun = $derived(rows.required.filter(r => r.state === 'not_run').length);
  const notPassed = $derived(rows.required.filter(r => r.state !== 'passed').length);
</script>

<section class="stack tight" aria-label="Completion contract">
  <h3>Completion contract</h3>
  {#if !events}<p class="hint err">The card events could not be read, so the contract is unknown. This is not the same as no contract.</p>
  {:else if !contract}
    <p class="hint">No completion contract is recorded for this card, so completion does not require named checks.{#if !compact}<InfoNote topic="the contract source">The API has no read endpoint for the contract; it is read from the card events.</InfoNote>{/if}</p>
  {:else}
    <p class="muted small">{contract.checks.length} required {contract.checks.length === 1 ? 'check' : 'checks'}, set {relTime(contract.at, ui.now)}.
      {#if !checks}<b class="warn-t">Recorded checks could not be read, so the state of each required check is unknown.</b>
      {:else if notPassed}<b class="warn-t">{notPassed} not passed ({notRun} not_run).</b> The controller refuses completion until every required check is passed.
      {:else}<span class="ok-t">Every required check has a recorded pass.</span>{/if}</p>
    {#if !contract.checks.length}<p class="hint">The contract lists no checks.</p>
    {:else}
      <ul class="plain" aria-label="Required checks">
        {#each rows.required as r (r.name)}
          <li class="ev"><span class="grow">{r.name}</span>
            {#if checks}<code class="state {r.state}">{r.state}</code>{:else}<code class="state unknown">unknown</code>{/if}
            <span class="faint xs">{r.recorded ? `rev ${(r.row.revision ?? '').toString().replace(/^.*-/, '').slice(0, 8)} | ${relTime(r.row.recorded_at, ui.now)}` : 'no record'}</span></li>
        {/each}
      </ul>
    {/if}
    <p class="hint">Missing checks are <code class="state not_run">not_run</code>.<InfoNote topic="missing checks">A missing check is <code class="state not_run">not_run</code>, never passed. The controller refuses completion until every required check has a recorded pass.</InfoNote></p>
  {/if}
  <p class="hint" data-recorded-checks>Entropy records {#each RECORDED_CHECKS as name, i (name)}{i ? ' and ' : ''}<code>{name}</code>{/each} for a verified candidate. A published pull request adds the names of the forge checks that passed. Other names stay <code class="state not_run">not_run</code> and block completion.</p>
  {#if uncounted.length}<p class="note warn slim wrap-any" data-uncounted-checks>Entropy does not record {#each uncounted as name, i (name)}{i ? ', ' : ''}<code>{name}</code>{/each}. The card cannot complete until a forge check with that name passes. If the forge does not run it, remove it from the contract.</p>{/if}
  {#if checks && contract && rows.extra.length}
    <h4>Other recorded checks (not in the contract)</h4>
    <ul class="plain">{#each rows.extra as r (r.name)}<li class="ev"><span class="grow">{r.name}</span><code class="state {r.state}">{r.state}</code></li>{/each}</ul>
  {/if}
</section>
