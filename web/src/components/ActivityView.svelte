<script>
  import InfoNote from './InfoNote.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import NoProject from './NoProject.svelte';
  import {onMount, untrack} from 'svelte';
  import EventGroups from './EventGroups.svelte';
  import Markdown from './Markdown.svelte';
  import StatusMark from './StatusMark.svelte';
  import FilterBar from './FilterBar.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {filterCards, relTime, clock, feedRows, phaseOf, PHASE_LABEL, redactDeep} from '../lib/format.js';
  import {eventSummary} from '../lib/boardText.js';
  // 3.03: one bounded project event cursor replaces the per-card history fan-out.
  // The first read takes the newest page; every later board tick polls only events
  // newer than the highest seq already held; "Load older" walks back through history.
  const PAGE = 100;
  let errors = $state([]), phase = $state('all'), limit = $state(60), fresh = $state(new Set()), mode = $state('timeline');
  // eventsBySeq keeps every held event exactly once, keyed by its global seq. rev bumps
  // on every merge so the reactive row grouping below recomputes without any reread.
  let eventsBySeq = new Map(), seen = null, rev = $state(0);
  let loadedFor = '', inFlight = false, loadingOlder = $state(false);
  // before/after cursors are exclusive, like the server: before is the smallest held seq.
  let afterCursor = 0, beforeCursor = null;
  // Rendered coverage state. Cursors stay plain: only they never drive markup.
  let initialized = $state(false), totalEvents = $state(0), hasOlder = $state(false);
  const nonDraft = $derived((ui.board?.cards ?? []).filter(c => c.status !== 'draft'));
  const target = $derived(filterCards(nonDraft, ui.filters, ui.meta)
    .sort((a, b) => b.created_at.localeCompare(a.created_at)));
  // Rows regroup from the held events and the current filter on every change: filtering
  // never rereads the controller, and an empty match is a view state, not a coverage claim.
  const rows = $derived.by(() => {
    void rev;
    const cards = new Map((ui.board?.cards ?? []).map(c => [c.id, c]));
    const allowed = new Set(target.map(c => c.id));
    const out = [];
    for (const id of allowed) {
      const events = [...eventsBySeq.values()].filter(e => e.card_id === id).sort((a, b) => a.seq - b.seq);
      if (events.length) out.push({card: cards.get(id), events});
    }
    return out;
  });
  const held = $derived.by(() => { void rev; return eventsBySeq.size; });
  let version = 0;
  function merge(events) {
    for (const e of events ?? []) if (!eventsBySeq.has(e.seq)) eventsBySeq.set(e.seq, e);
    rev++;
  }
  function maxSeq() { let m = 0; for (const s of eventsBySeq.keys()) if (s > m) m = s; return m; }
  function minSeq() { let m = Infinity; for (const s of eventsBySeq.keys()) if (s < m) m = s; return m; }
  // Rows that were not in the previous read get a short highlight. First read highlights nothing.
  // Only a merge (rev) re-checks highlights; filter and phase changes never mark rows fresh.
  let lastFreshRev = -1;
  $effect(() => {
    const r = rev;
    if (r === lastFreshRev) return;
    lastFreshRev = r;
    const keys = new Set(feedRows(rows, phase).map(x => x.key));
    if (seen !== null) fresh = new Set([...keys].filter(k => !seen.has(k)));
    seen = keys;
  });
  const lastAt = r => r.events?.length ? r.events[r.events.length - 1].at : r.card.created_at;
  async function load() {
    const project = ui.project;
    if (!project || !ui.board) return;
    // An idle poll never stacks on the same project. The check comes before the token
    // bump: a skipped call must not retire the response of the request that is running.
    if (project === loadedFor && inFlight) return;
    const token = ++version;
    if (project !== loadedFor) {
      // A project switch clears the old rows at once, even while a request is held:
      // the token check retires that response and the fresh load starts immediately.
      loadedFor = project;
      initialized = false; eventsBySeq = new Map(); seen = null;
      afterCursor = 0; beforeCursor = null; totalEvents = 0; hasOlder = false;
      errors = []; fresh = new Set(); rev++;
    }
    inFlight = true;
    try {
      if (!initialized) {
        const page = await api(`/projects/${enc(project)}/events?limit=${PAGE}`);
        if (token !== version || project !== ui.project) return;
        merge(page.events);
        afterCursor = maxSeq();
        beforeCursor = eventsBySeq.size ? minSeq() : null;
        totalEvents = page.total; hasOlder = page.has_older;
        initialized = true; errors = [];
      } else {
        const page = await api(`/projects/${enc(project)}/events?after=${afterCursor}&limit=${PAGE}`);
        if (token !== version || project !== ui.project) return;
        // A forward page says nothing about the oldest held page: hasOlder stays as the
        // backfill and initial reads stated it.
        totalEvents = page.total;
        if (page.events.length) { merge(page.events); afterCursor = Math.max(afterCursor, maxSeq()); }
        errors = [];
      }
    } catch (e) {
      if (token !== version || project !== ui.project) return;
      // One summarized note per failed read, never a per-card pile-up.
      errors = [e.message];
    } finally {
      if (token === version) inFlight = false;
    }
  }
  async function loadOlder() {
    if (beforeCursor === null || inFlight) return; // before the token bump, like load()
    const project = loadedFor, token = ++version;
    inFlight = true; loadingOlder = true;
    try {
      const page = await api(`/projects/${enc(project)}/events?before=${beforeCursor}&limit=${PAGE}`);
      if (token !== version || project !== ui.project) return;
      merge(page.events);
      beforeCursor = minSeq(); // exclusive cursor: the next page starts below the smallest held seq
      hasOlder = page.has_older; errors = [];
    } catch (e) {
      if (token !== version || project !== ui.project) return;
      errors = [e.message];
    } finally {
      if (token === version) { inFlight = false; loadingOlder = false; }
    }
  }
  // The board poll replaces the card list every five seconds, which reruns this effect.
  // An idle poll reads one empty forward page, never the histories of every card.
  $effect(() => { if (ui.board) untrack(load); });
  onMount(() => () => { version++; });

  const feed = $derived(feedRows(rows, phase));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('activity', () => ({phase, matchingEvents: initialized ? feed.length : null}));
  const titles = $derived(new Map((ui.board?.cards ?? []).map(c => [c.id, c.title])));
  const titleOf = id => titles.get(id);
  const phases = $derived(['all', ...new Set(rows.flatMap(r => (r.events ?? []).map(e => phaseOf(e.kind))))]);
</script>

{#if !ui.project}<NoProject text="Activity is read per project." />
{:else}
  {#if errors.length}<div class="note bad between" role="alert"><span>{errors.join(' | ')}</span><button class="btn small" onclick={load}>Retry</button></div>{/if}

  <section class="panel" aria-labelledby={mode === 'timeline' ? 'feed-h' : 'jobs-h'}>
    <header><span class="cluster"><h2 id={mode === 'timeline' ? 'feed-h' : 'jobs-h'}>{mode === 'timeline' ? 'Event feed' : 'Job cards'} {#if initialized}<span class="count">{mode === 'timeline' ? feed.length : rows.length}</span>{/if}</h2><InfoNote topic="the event feed" data-activity-note>The controller serves one bounded project event page per refresh: the newest events first, then only events newer than the last page read. Coverage is stated, never guessed. New rows are highlighted briefly.</InfoNote></span>
      <div class="cluster">
        <div class="seg" role="group" aria-label="Activity view">
          <button aria-pressed={mode === 'timeline'} onclick={() => (mode = 'timeline')}>Timeline</button>
          <button aria-pressed={mode === 'cards'} onclick={() => (mode = 'cards')}>By card</button>
        </div>
        {#if mode === 'timeline'}
          <div class="seg scroll" role="group" aria-label="Event phase">
            {#each phases as p (p)}<button aria-pressed={phase === p} onclick={() => { phase = p; limit = 60; }}>{p === 'all' ? 'All' : PHASE_LABEL[p] ?? p}</button>{/each}
          </div>
        {/if}
      </div></header>
    <FilterBar shown={target.length} pool={nonDraft} />
    <div class="body flush">
      {#if !initialized}
        {#if !errors.length}
          {#if !ui.board && ui.boardErrors.length}<p class="note bad" role="alert">{ui.boardErrors.join(' | ')}</p>
          {:else}<PanelSkeleton label="Loading activity..." />{/if}
        {/if}
      {:else}
        <p class="hint" data-activity-coverage>Coverage: {held} of {totalEvents} project events loaded{hasOlder ? '. Older events are available.' : '.'} The feed shows events of cards that match the filters.</p>
        {#if mode === 'timeline'}
          {#if !feed.length}
            <div class="empty"><h3>No activity</h3><p>No event matches. Non-draft cards that match the filters have no {phase === 'all' ? '' : PHASE_LABEL[phase] ?? phase} events.</p></div>
          {:else}
            <ul class="feed" aria-label="Events, newest first">
              {#each feed.slice(0, limit) as r (r.key)}
                <li class:fresh={fresh.has(r.key)}>
                  <details>
                    <summary>
                      <time class="faint num" datetime={r.e.at} title={clock(r.e.at)}>{relTime(r.e.at, ui.now)}</time>
                      <span class="truncate" title={r.card.title}>{r.card.title}</span>
                      <span class="truncate muted" title={eventSummary(r.e, titleOf)}>{eventSummary(r.e, titleOf)}</span>
                      <code class="truncate faint xs" title={r.e.kind}>{r.e.kind}</code>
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
          {/if}
          {#if hasOlder}<div style="padding: var(--s-3) var(--s-4)"><button class="btn small" disabled={loadingOlder} onclick={loadOlder}>{loadingOlder ? 'Loading older events...' : 'Load older events'}</button></div>{/if}
          {#if feed.length > limit}<div style="padding: var(--s-3) var(--s-4)"><button class="btn small" onclick={() => (limit += 60)}>Show {Math.min(60, feed.length - limit)} more</button></div>{/if}
        {:else}
          <div style="padding: var(--pad-panel)">
            {#if !rows.length}<p class="hint">No cards have loaded events.</p>
            {:else}
              <div class="divided-list">
                {#each rows as r (r.card.id)}
                  <details class="disclosure">
                    <summary>
                      <StatusMark status={r.card.status} /><b class="wrap-any">{r.card.title}</b>
                      <span class="faint small">{r.events.length} events loaded | {relTime(lastAt(r), ui.now)}</span>
                    </summary>
                    <div class="dbody">
                      <div><button class="btn small" onclick={() => selectCard(r.card.id, 'activity')}>Open card</button></div>
                      <EventGroups events={r.events} />
                    </div>
                  </details>
                {/each}
              </div>
            {/if}
            {#if hasOlder}<div style="margin-top: var(--s-3)"><button class="btn small" disabled={loadingOlder} onclick={loadOlder}>{loadingOlder ? 'Loading older events...' : 'Load older events'}</button></div>{/if}
          </div>
        {/if}
      {/if}
    </div>
  </section>
{/if}
