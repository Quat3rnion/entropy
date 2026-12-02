<script>
  // Questions a card's run is waiting on (M7.31). A card run that asks the operator stops as blocked "waiting for the operator"; this list is
  // GET /api/interactions?card=ID&state=pending, read when the card is blocked or the inbox names it. An answer makes the card eligible again;
  // it does not start it.
  import {untrack} from 'svelte';
  import InteractionCard from './InteractionCard.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {listPath, normalizeRow} from '../lib/interactions.js';
  let {card} = $props();
  let rows = $state(null), err = $state(''), answered = $state(false), forKey = '', token = 0;
  const inInbox = $derived((ui.interactions ?? []).some(r => r?.card_id === card.id));
  const wanted = $derived(card.status === 'blocked' || inInbox);
  async function load() {
    const id = card.id, my = ++token; err = '';
    try { const r = await api(listPath({card: id, state: 'pending'})); if (my === token) rows = (Array.isArray(r) ? r : []).map(normalizeRow).filter(Boolean); }
    catch (e) { if (my !== token) return; if (e.status === 404) rows = []; else err = e.message; }
  }
  $effect(() => {
    const k = `${card.id}|${wanted}|${ui.interactionsRev}`;
    if (k !== forKey) { if (!forKey.startsWith(card.id + '|')) { rows = null; answered = false; } forKey = k; if (wanted) load(); else rows = null; }
  });
  // Keep answered cards on screen with their outcome until the operator leaves the card, so the result stays visible.
  let shown = $state([]);
  $effect(() => {
    const r = rows, done = answered, id = card.id;
    untrack(() => { if (r) { const keep = shown.filter(x => x.card_id === id && x.state !== 'pending' && !r.some(y => y.id === x.id)); shown = [...r, ...keep]; } else if (!done) shown = []; });
  });
  function resolved(r) { answered = true; shown = shown.map(x => (x.id === r.id ? r : x)); }
</script>

{#if (wanted || answered) && (err || shown.length || answered)}
  <div class="ci" data-card-interactions={card.id}>
    {#if err}<div class="note bad" role="alert" data-ci-error><p>The questions this card waits on could not be read: {err}</p><button type="button" class="btn small" onclick={load}>Retry</button></div>{/if}
    {#if shown.some(x => x.state === 'pending')}<p class="note warn slim" role="status" data-ci-waiting><b>Waiting for you.</b> The run asked {shown.filter(x => x.state === 'pending').length === 1 ? 'a question' : `${shown.filter(x => x.state === 'pending').length} questions`} and stopped; the card stays blocked until you answer.</p>{/if}
    {#each shown as r (r.id)}<InteractionCard id={r.id} row={r} where="card" onresolved={resolved} />{/each}
    {#if answered}<p class="note ok slim" role="status" data-ci-answered>Answered. The card is eligible again; start it or wait for auto-run.</p>{/if}
  </div>
{/if}
