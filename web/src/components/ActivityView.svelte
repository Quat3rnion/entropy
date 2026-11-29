<script>
  import {onMount} from 'svelte';
  import EventGroups from './EventGroups.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {filterCards, relTime} from '../lib/format.js';
  let loaded = $state(null), errors = $state([]), cap = 40;
  const target = $derived(filterCards((ui.board?.cards ?? []).filter(c => c.status !== 'draft'), ui.filters, ui.meta)
    .sort((a, b) => b.created_at.localeCompare(a.created_at)).slice(0, cap));
  let version = 0;
  async function load() {
    const token = ++version, list = target;
    const errs = [];
    const rows = await Promise.all(list.map(async c => {
      try { return {card: c, events: await api(`/cards/${enc(c.id)}/events`)}; }
      catch (e) { errs.push(`${c.title}: ${e.message}`); return {card: c, events: null}; }
    }));
    if (token !== version) return;
    rows.sort((a, b) => lastAt(b).localeCompare(lastAt(a)));
    loaded = rows; errors = errs;
  }
  const lastAt = r => r.events?.length ? r.events[r.events.length - 1].at : r.card.created_at;
  // The board poll replaces the card list every five seconds, which reruns this effect.
  $effect(() => { if (ui.board) load(); });
  onMount(() => () => { version++; });
</script>

{#if !ui.project}<div class="empty"><h2>No project open</h2><p>Open a project to read recent card activity.</p></div>
{:else}
  <section class="pad">
    <p class="muted">Recent events per card, newest card first. The controller has no project-wide event feed, so this reads events for up to {cap} non-draft cards.</p>
    {#if errors.length}<p class="alert" role="alert">{errors.join(' | ')}</p>{/if}
    {#if !loaded}<p class="hint">Loading activity...</p>
    {:else if !loaded.length}<div class="empty"><h2>No activity</h2><p>No non-draft cards match the filters.</p></div>
    {:else}
      {#each loaded as r (r.card.id)}
        <article class="act-card">
          <header class="between">
            <button class="link" onclick={() => selectCard(r.card.id, 'activity')}>{r.card.title}</button>
            <span class="faint">{r.card.status} | {relTime(lastAt(r))}</span>
          </header>
          {#if r.events}<EventGroups events={r.events} />{:else}<p class="hint err">Events unavailable.</p>{/if}
        </article>
      {/each}
    {/if}
  </section>
{/if}
