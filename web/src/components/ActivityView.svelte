<script>
  import InfoNote from './InfoNote.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import NoProject from './NoProject.svelte';
  import {onMount} from 'svelte';
  import EventGroups from './EventGroups.svelte';
  import Markdown from './Markdown.svelte';
  import StatusMark from './StatusMark.svelte';
  import FilterBar from './FilterBar.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {filterCards, relTime, clock, feedRows, phaseOf, PHASE_LABEL, redactDeep} from '../lib/format.js';
  import {eventSummary} from '../lib/boardText.js';
  let loaded = $state(null), errors = $state([]), phase = $state('all'), limit = $state(60), fresh = $state(new Set()), cap = 40;
  let seen = null;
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
    // Rows that were not in the previous read get a short highlight. First read highlights nothing.
    const keys = new Set(feedRows(rows).map(r => r.key));
    fresh = seen ? new Set([...keys].filter(k => !seen.has(k))) : new Set();
    seen = keys;
    loaded = rows; errors = errs;
  }
  const lastAt = r => r.events?.length ? r.events[r.events.length - 1].at : r.card.created_at;
  // The board poll replaces the card list every five seconds, which reruns this effect.
  $effect(() => { if (ui.board) load(); });
  onMount(() => () => { version++; });

  const feed = $derived(feedRows(loaded, phase));
  const titles = $derived(new Map((ui.board?.cards ?? []).map(c => [c.id, c.title])));
  const titleOf = id => titles.get(id);
  const phases = $derived(['all', ...new Set((loaded ?? []).flatMap(r => (r.events ?? []).map(e => phaseOf(e.kind))))]);
</script>

{#if !ui.project}<NoProject text="Activity is read per project." />
{:else}
  {#if errors.length}<p class="note bad" role="alert">{errors.join(' | ')}</p>{/if}

  <section class="panel" aria-labelledby="feed-h">
    <header><span class="cluster"><h2 id="feed-h">Event feed {#if loaded}<span class="count">{feed.length}</span>{/if}</h2><InfoNote topic="the event feed" data-activity-note>The controller has no project-wide event feed and no push stream. This page polls the events of up to {cap} non-draft cards every 5 seconds and merges them here. New rows are highlighted briefly.</InfoNote></span>
      <div class="seg scroll" role="group" aria-label="Event phase">
        {#each phases as p (p)}<button aria-pressed={phase === p} onclick={() => { phase = p; limit = 60; }}>{p === 'all' ? 'All' : PHASE_LABEL[p] ?? p}</button>{/each}
      </div></header>
    <FilterBar shown={target.length} />
    <div class="body flush">
      {#if !loaded}
        {#if !ui.board && ui.boardErrors.length}<p class="note bad" role="alert">{ui.boardErrors.join(' | ')}</p>
        {:else}<PanelSkeleton label="Loading activity..." />{/if}
      {:else if !feed.length}<div class="empty"><h2>No activity</h2><p>No event matches. Non-draft cards that match the filters have no {phase === 'all' ? '' : PHASE_LABEL[phase] ?? phase} events.</p></div>
      {:else}
        <ul class="feed" aria-label="Events, newest first">
          {#each feed.slice(0, limit) as r (r.key)}
            <li class:fresh={fresh.has(r.key)}>
              <details>
                <summary>
                  <time class="faint num" datetime={r.e.at} title={clock(r.e.at)}>{relTime(r.e.at, ui.now)}</time>
                  <code class="truncate" title={r.e.kind}>{r.e.kind}</code>
                  <span class="truncate" title={r.card.title}>{r.card.title}</span>
                  <span class="truncate muted" title={eventSummary(r.e, titleOf)}>{eventSummary(r.e, titleOf)}</span>
                </summary>
                <div class="fbody">
                  <div class="cluster"><StatusMark status={r.card.status} /><button class="btn small" onclick={() => selectCard(r.card.id, 'activity')}>Open card</button><span class="faint xs">{clock(r.e.at)} | seq {r.e.seq}</span></div>
                  {#if r.e.detail}<Markdown text={r.e.detail} label="{r.e.kind} detail" compact />{/if}
                  <details class="raw"><summary class="faint xs">Raw event (redacted)</summary><pre>{JSON.stringify(redactDeep(r.e), null, 2)}</pre></details>
                </div>
              </details>
            </li>
          {/each}
        </ul>
        {#if feed.length > limit}<div style="padding: var(--s-3) var(--s-4)"><button class="btn small" onclick={() => (limit += 60)}>Show {Math.min(60, feed.length - limit)} more</button></div>{/if}
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="jobs-h">
    <header><span class="cluster"><h2 id="jobs-h">Job cards {#if loaded}<span class="count">{loaded.length}</span>{/if}</h2><InfoNote topic="job cards">Newest card activity first. Expand a card for its events, grouped by phase.</InfoNote></span></header>
    <div class="body">
      {#if !loaded}<p class="hint">{!ui.board && ui.boardErrors.length ? 'Job cards unavailable.' : 'Loading...'}</p>
      {:else if !loaded.length}<p class="hint">No non-draft cards match the filters.</p>
      {:else}
        <div class="divided-list">
          {#each loaded as r (r.card.id)}
            <details class="disclosure">
              <summary>
                <StatusMark status={r.card.status} /><b class="wrap-any">{r.card.title}</b>
                <span class="faint small">{r.events ? `${r.events.length} events` : 'events unavailable'} | {relTime(lastAt(r), ui.now)}</span>
              </summary>
              <div class="dbody">
                <div><button class="btn small" onclick={() => selectCard(r.card.id, 'activity')}>Open card</button></div>
                {#if r.events}<EventGroups events={r.events} />{:else}<p class="hint err">Events unavailable.</p>{/if}
              </div>
            </details>
          {/each}
        </div>
      {/if}
    </div>
  </section>
{/if}
