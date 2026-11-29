<script>
  import StatusMark from './StatusMark.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {relTime} from '../lib/format.js';
  let {card, position = null, byId} = $props();
  const meta = $derived(ui.meta[card.id]);
  const openDeps = $derived(card.dependencies.filter(d => byId.get(d)?.status !== 'done' && byId.get(d)?.status !== 'canceled').length);
  const owner = $derived(meta?.owner === undefined ? (meta ? 'unknown' : 'loading') : (meta.owner || 'unclaimed'));
  const attempts = $derived(meta?.attempts === undefined ? (meta ? 'unknown' : '...') : meta.attempts);
</script>

<button class="row" data-row aria-pressed={ui.selected === card.id} onclick={() => selectCard(card.id)}>
  <span class="prio" title="Priority {card.priority}" class:hi={card.priority > 0} class:lo={card.priority < 0}>P{card.priority > 0 ? '+' : ''}{card.priority}</span>
  <span class="grow">
    <span class="title ellipsis block">{card.title}</span>
    <span class="sub faint">
      owner {owner} | attempts {attempts} |
      {#if card.dependencies.length}deps {card.dependencies.length}{#if openDeps} ({openDeps} open){/if}{:else}no deps{/if}
      {#if position} | queue #{position}{/if} | {relTime(card.created_at)}
    </span>
  </span>
  <StatusMark status={card.status} />
</button>
