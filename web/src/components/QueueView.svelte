<script>
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import StatusMark from './StatusMark.svelte';
  import FilterBar, {filterCount, clearFilters} from './FilterBar.svelte';
  import BoardMetaNote from './BoardMetaNote.svelte';
  import {ui, selectCard, dispatchTick, refreshBoard} from '../lib/store.svelte.js';
  const unavailable = $derived(ui.boardErrors.some(error => error.startsWith('board:')));
  import {queueRows, filterCards, redactText, shortId, STATUSES, STATUS_HELP} from '../lib/format.js';
  import {queueDecision} from '../lib/boardText.js';
  import {metaCell} from '../lib/boardMeta.js';
  import {localAndUtc} from '../lib/scheduleTime.js';
  const rows = $derived(queueRows(ui.board));
  const visible = $derived(rows.filter(r => r.card && filterCards([r.card], ui.filters, ui.meta).length));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('queue', () => ({matchingRows: ui.board && visible.length}));
  const missing = $derived(rows.filter(r => !r.card).length);
  // 2.06: the filter bar counts the cards of the queue rows, not every card of the board.
  const queued = $derived(rows.filter(r => r.card).map(r => r.card));
  const filters = $derived(filterCount(false));
  const title = id => ui.board?.cards.find(c => c.id === id)?.title ?? shortId(id);
  const owner = c => metaCell(ui.metaState, ui.meta, c.id, 'owner');
  const metaFaint = v => ['loading', 'unavailable', 'unknown', 'not read yet', 'unassigned'].includes(v);
  const tick = $derived(ui.lastTick?.project === ui.project ? ui.lastTick : null);
  // Controller order is kept inside each group. Statuses follow the lane order of the board.
  const sections = $derived(ui.queueGrouped
    ? STATUSES.map(s => ({key: s, status: s, rows: visible.filter(r => r.card.status === s)})).filter(g => g.rows.length)
    : [{key: 'all', status: '', rows: visible}]);
</script>

{#if !ui.project}<NoProject text="The dispatch plan belongs to a project." />
{:else}
  {#if ui.boardErrors.length}<p class="note bad" role="alert">
    {#if unavailable}<b>Dispatch plan unavailable.</b> {ui.board ? 'Showing the last successful read.' : ''}{/if}
    {ui.boardErrors.join(' | ')} <button class="btn small" onclick={refreshBoard}>Retry board</button>
  </p>{/if}
  {#if tick}
    <p class="note ok" role="status"><b>Last dispatch tick from this tab:</b> <time datetime={tick.at}>{localAndUtc(tick.at)}</time>. Started {tick.reserved.length} {tick.reserved.length === 1 ? 'card' : 'cards'}{#if tick.reserved.length}: {tick.reserved.map(id => title(typeof id === 'string' ? id : id?.card_id ?? '')).join(', ')}{/if}.</p>
  {/if}
  <section class="panel" aria-labelledby="queue-h">
    <header><span class="cluster"><h2 id="queue-h">Dispatch plan {#if ui.board}<span class="count">{visible.length}</span>{/if}</h2><InfoNote topic="the dispatch plan" data-queue-note>The rows show the controller's current plan. A row marked <b>next</b> is a candidate to start on the next tick. A <b>waiting</b> row can start later, for example when its dependencies finish or capacity is free. A <b>not eligible</b> row has a status that prevents dispatch, for example draft, running or done. The controller checks eligibility again before each run.</InfoNote></span>
      <div class="cluster"><label class="check"><input type="checkbox" bind:checked={ui.queueGrouped}> Group by status</label>
        <button class="btn primary" disabled={ui.busy || unavailable || !rows.length} onclick={dispatchTick}>Run dispatch tick</button></div></header>
    <FilterBar shown={visible.length} pool={queued} noun="queue rows" />
    {#if ui.board}<div class="meta-note"><BoardMetaNote cards={rows.filter(r => r.card).map(r => r.card)} /></div>{/if}
    <div class="body flush">
      {#if !ui.board}{#if !unavailable}<p class="hint" style="padding: var(--s-4)">Loading queue...</p>{/if}
      {:else if !rows.length}<div class="empty"><h2>Queue is empty</h2><p>The dispatcher has no decisions. Cards must be ready before they join the plan.</p></div>
      {:else if !visible.length}<div class="empty" data-filter-empty><h2>No queue rows match the filters</h2><p>{queued.length} queue {queued.length === 1 ? 'row' : 'rows'} hidden.</p>
        {#if filters}<button class="btn" onclick={() => clearFilters(false)}>Clear {filters} {filters === 1 ? 'filter' : 'filters'}</button>{/if}</div>
      {:else}
        <div class="table-wrap">
          <table class="data stackable">
            <caption class="sr">Dispatch plan in controller order</caption>
            <thead><tr><th scope="col">#</th><th scope="col">Pri</th><th scope="col">Card</th><th scope="col">Decision</th><th scope="col">Owner</th><th scope="col">Status</th></tr></thead>
            {#each sections as g (g.key)}
            <tbody>
              {#if g.status}<tr class="grp"><th colspan="6" scope="colgroup"><span class="cluster"><span class="badge plain" data-status={g.status}><span class="shape" aria-hidden="true"></span>{g.status}</span><span class="count">{g.rows.length}</span><InfoNote topic="status {g.status}">{STATUS_HELP[g.status]}</InfoNote></span></th></tr>{/if}
              {#each g.rows as r (r.cardId)}
                {@const lastWait = tick?.waiting[r.cardId]}
                <tr aria-current={ui.selected === r.cardId ? 'true' : undefined} class:secondary={r.card.status === 'archived'} onclick={() => selectCard(r.cardId)}>
                  <td data-label="Position"><span class="pos" aria-label="Queue position {r.position}">{r.position}</span></td>
                  <td data-label="Priority"><span class="prio" title="Priority {r.card.priority}" class:hi={r.card.priority > 0} class:lo={r.card.priority < 0}>P{r.card.priority > 0 ? '+' : ''}{r.card.priority}</span></td>
                  <td data-label="Card" class="wrap"><button class="cell-title" onclick={e => { e.stopPropagation(); selectCard(r.cardId); }} aria-pressed={ui.selected === r.cardId}>{r.card.title}</button></td>
                  <td data-label="Decision" class="wrap">
                    {#if r.next}<span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>next</span> <span class="faint">candidate to start on the next tick</span>
                    {:else}{@const d = queueDecision(r)}<span class="badge" class:plain={!d.tone} data-tone={d.tone || undefined} data-decision={d.label}><span class="shape" aria-hidden="true"></span>{d.label}</span> {r.wait?.text ?? 'No reason reported'}
                      {#if r.wait?.ids?.length}<span class="faint"> ({#each r.wait.ids as wid, idx (wid)}{#if idx > 0}, {/if}<button type="button" class="link" onclick={e => { e.stopPropagation(); selectCard(wid); }}>{title(wid)}</button>{/each})</span>{/if}
                    {/if}
                    {#if r.card.auto_dispatch_hold && r.card.status === 'ready'} <span class="badge warn xs" data-hold-badge>On hold</span>{/if}
                    {#if r.card.status === 'ready' && typeof lastWait === 'string'}<span class="cell-sub">Last tick: {redactText(lastWait)}</span>{/if}
                  </td>
                  <td data-label="Owner" class:faint={metaFaint(owner(r.card))}>{owner(r.card)}</td>
                  <td data-label="Status"><StatusMark status={r.card.status} /></td>
                </tr>
              {/each}
            </tbody>
            {/each}
          </table>
        </div>
        {#if missing}<p class="hint" style="padding: var(--s-3) var(--s-4)">{missing} queue {missing === 1 ? 'row refers' : 'rows refer'} to cards not in the board payload.</p>{/if}
      {/if}
    </div>
  </section>
{/if}

<style>
  tr[aria-current='true'] { background: var(--accent-soft); box-shadow: inset 3px 0 0 var(--accent); }
  .meta-note:not(:has(*)) { display: none; }
  .meta-note { padding: 0 var(--s-3) var(--s-2); }
</style>
