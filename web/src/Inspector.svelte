<script>
  import {checkState} from './checks.js';
  let {data, cards, select, act, busy} = $props();
  const actions = {draft:['ready'], ready:['pause','cancel'], running:['review','pause','cancel'], paused:['resume'], blocked:['resume'], review:['done']};
  let card = $derived(data.card);
</script>

<section aria-labelledby="inspect">
  <small>Card record</small><h2 id="inspect">Inspector</h2>
  {#if data.errors?.length}<p role="alert">{data.errors.join(' · ')}</p>{/if}
  {#if card}
    <h3>{card.title}</h3><code>{card.id}</code>
    <p class="body-copy">{card.body || 'No description.'}</p>
    <div class="actions">{#each actions[card.status.toLowerCase()] || [] as action}
      <button disabled={busy} onclick={() => act(action)}>{action[0].toUpperCase() + action.slice(1)}</button>
    {/each}</div>
    <h4>Dependencies</h4>
    {#each card.dependencies as id}
      <button class="link" disabled={busy} onclick={() => select(id)}>{cards.find(c => c.id === id)?.title || id}</button>
    {:else}<p>None.</p>{/each}
    <h4>Dependent work</h4>
    {#each cards.filter(c => c.dependencies.includes(card.id)) as child}
      <button class="link" disabled={busy} onclick={() => select(child.id)}>{child.title}</button>
    {:else}<p>No cards depend on this card.</p>{/each}
    <h4>Workspace</h4>
    <dl><dt>File owner</dt><dd>{data.workspace ? data.workspace.file_owner ?? 'Unclaimed' : 'Unavailable'}</dd>
      <dt>Mode</dt><dd>{data.workspace?.mode ?? 'Unavailable'}</dd>
      <dt>Budget</dt><dd>{data.budget?.status ?? 'Unavailable'}</dd></dl>
    <h4>Patch</h4>
    {#if !data.patch}<p>Unavailable</p>{:else if !data.patch.length}<p>No recorded changes.</p>
    {:else}<pre>{JSON.stringify(data.patch,null,2)}</pre>{/if}
    <h4>Checks</h4>
    {#if !data.checks}<p>Unavailable</p>{:else}
      {#each data.checks as check}<p>{check.name} · <code>{checkState(check)}</code></p>
      {:else}<code>not_run</code>{/each}
    {/if}
    <details><summary>Attempts {data.attempts ? `(${data.attempts.length})` : ''}</summary>
      {#each data.attempts ?? [] as attempt}<p><code>{attempt.id}</code><br>Reserved {attempt.reserved_at}</p>
      {:else}<p>{data.attempts ? 'No attempts.' : 'Unavailable'}</p>{/each}</details>
    <details><summary>Events {data.events ? `(${data.events.length})` : ''}</summary>
      {#each data.events ?? [] as event}<p><b>{event.kind}</b> · {event.detail}<br><time>{event.at}</time></p>
      {:else}<p>{data.events ? 'No events.' : 'Unavailable'}</p>{/each}</details>
  {:else}<p>Card detail unavailable.</p>{/if}
</section>
