<script>
  import {untrack} from 'svelte';
  import {api, enc} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {toolRecord} from '../lib/tool-text.js';
  import {goTo, ui} from '../lib/store.svelte.js';

  // revision: the inspector's attempt key (card status and attempts). 3.04: progress is read when the card opens, when the
  // revision changes, on Refresh, and at the board poll (ui.loadedAt) only while the card runs. It no longer follows the
  // 2 s clock. A new revision clears the old progress first, so evidence of an older attempt is never shown as current.
  let {card, revision = ''} = $props();
  let rows = $state(null), runbook = $state(null), error = $state(''), missing = $state(false);
  let token = 0, shown = null;
  async function load(id) {
    const seq = ++token;
    try {
      const data = await api(`/cards/${enc(id)}/recipe`);
      if (seq === token) { rows = data.progress; runbook = data.runbook; error = ''; missing = false; }
    } catch (e) {
      // A failed read keeps the progress of the same revision beside the error.
      if (seq === token) { error = e.message; missing = e.status === 404; }
    }
  }
  // The poll replaces the card object; these change only when the value changes, so an unchanged poll reads nothing.
  const cardId = $derived(card.id), running = $derived(card.status === 'running'), rev = $derived(revision);
  $effect(() => {
    const id = cardId, now = rev;
    if (running) ui.loadedAt;
    untrack(() => {
      if (shown !== null && shown !== now) { rows = null; runbook = null; error = ''; missing = false; }
      shown = now;
      load(id);
    });
    return () => { ++token; };
  });
  const tone = state => state === 'passed' ? 'ok' : ['failed', 'interrupted', 'unknown'].includes(state) ? 'bad' : state === 'running' ? 'info' : 'unknown';
</script>

<section class="item-card" aria-labelledby="recipe-run-heading" data-recipe-run>
  <div class="between"><h3 id="recipe-run-heading">Recipe: {card.recipe.name} · v{card.recipe.version}</h3>
    <button class="btn small" onclick={() => load(card.id)}>Refresh</button></div>
  <dl class="kv small-kv"><dt>Content hash</dt><dd><code class="wrap-any">{card.recipe.hash}</code></dd>
    {#each Object.entries(card.recipe.parameters ?? {}) as [key, value] (key)}
      <dt class="wrap-any">{key}</dt><dd class="wrap-any">{redactText(String(value))}</dd>
    {/each}
  </dl>
  {#if runbook}
    <div class="between"><span class="wrap-any">Host run: {runbook.state.replaceAll('_', ' ')}</span>
      <button class="btn small" onclick={() => goTo('hosts')}>Open Hosts</button></div>
  {/if}
  {#if error}<p class="note" class:warn={missing} class:bad={!missing} role={missing ? 'status' : 'alert'}>{error}</p>{/if}
  {#if rows === null && !error}<p class="hint" role="status">Loading recipe progress…</p>
  {:else if rows}
    <ul class="plain stack tight">
      {#each rows as row (row.id)}
        {@const evidence = row.evidence ?? {}}
        {@const state = evidence.state ?? 'not_run'}
        <li data-recipe-step={row.id}>
          <div class="between"><b class="wrap-any">{redactText(row.id)}{#if row.recipe && row.id !== 'prompt'} · {row.recipe.name} v{row.recipe.version}{/if}</b>
            <span class="badge state {state}" data-tone={tone(state)}>{state}</span></div>
          {#if evidence.exit_code != null}<p class="hint">Exit code: {evidence.exit_code}</p>{/if}
          {#if evidence.reason || evidence.error}<p class="hint wrap-any">{redactText(evidence.reason || evidence.error)}</p>{/if}
          {#if evidence.output}<details class="disclosure flat"><summary>Output</summary><div class="dbody">
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <pre tabindex="0" aria-label="Recipe step output">{toolRecord(redactText(evidence.output))}</pre></div></details>{/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>
