<script>
  import {onMount} from 'svelte';
  import StateArt from './StateArt.svelte';
  import StalledMark from './StalledMark.svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import Readiness from './Readiness.svelte';
  import StatusMark from './StatusMark.svelte';
  import ForgeBadges from './ForgeBadges.svelte';
  import ForgeUnreadBadge from './ForgeUnreadBadge.svelte';
  import ForgeWaitBadge from './ForgeWaitBadge.svelte';
  import PublishBadge from './PublishBadge.svelte';
  import ContextMeter from './ContextMeter.svelte';
  import CompactionMark from './CompactionMark.svelte';
  import SpendMark from './SpendMark.svelte';
  import FilterBar, {filterCount, clearFilters} from './FilterBar.svelte';
  import Combo from './Combo.svelte';
  import KanbanBoard from './KanbanBoard.svelte';
  import VirtualList from './VirtualList.svelte';
  import GraphView from './GraphView.svelte';
  import SectionManager from './SectionManager.svelte';
  import Goals from './Goals.svelte';
  import {ui, need, cards, cardChoices, createCard, createTriage, selectCard, cardContextOf, cardCompactionsOf, cardSpendingOf, refreshBoard} from '../lib/store.svelte.js';
  const unavailable = $derived(ui.boardErrors.some(error => error.startsWith('board:')));
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import RoleNeed from './RoleNeed.svelte';
  const opNeed = $derived(need('POST', '/projects/id/cards'));
  import {STATUSES, STATUS_HELP, filterCards, queueRows, relTime, cardOptions, closesDependency} from '../lib/format.js';
  import {metaCell} from '../lib/boardMeta.js';
  import {statusCounts} from '../lib/boardText.js';
  import BoardMetaNote from './BoardMetaNote.svelte';
  let title = $state(''), body = $state(''), priority = $state(0), deps = $state([]), open = $state(false), jump = $state(''), start = $state('triage');
  const choices = $derived(cardOptions(cardChoices()));
  const all = $derived(cards());
  const byId = $derived(new Map(all.map(c => [c.id, c])));
  const searchable = $derived(choices.map(o => ({...o, keywords: `${o.keywords} ${byId.get(o.value)?.body ?? ''}`})));
  const shown = $derived(filterCards(all, ui.filters, ui.meta));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('board', () => ({matchingCards: ui.board && shown.length}));
  const filters = $derived(filterCount(true));
  // The same total as the filter bar: archived cards count only while they are shown, or when they are all there is.
  const hiddenCount = $derived(statusCounts(all, ui.filters.showArchived || ui.filters.status.includes('archived')).all || all.length);
  const pos = $derived(new Map(queueRows(ui.board).map(r => [r.cardId, r.position])));
  let sortBy = $state('queue'), sortDir = $state('asc');
  function toggleSort(col) {
    if (sortBy === col) sortDir = sortDir === 'asc' ? 'desc' : 'asc';
    else { sortBy = col; sortDir = ['priority', 'attempts', 'created'].includes(col) ? 'desc' : 'asc'; }
  }
  const sortOrder = (a, b) => {
    const dir = sortDir === 'asc' ? 1 : -1;
    let cmp = 0;
    if (sortBy === 'priority') cmp = (a.priority ?? 0) - (b.priority ?? 0);
    else if (sortBy === 'title') cmp = a.title.localeCompare(b.title);
    else if (sortBy === 'status') cmp = STATUSES.indexOf(a.status) - STATUSES.indexOf(b.status);
    else if (sortBy === 'attempts') cmp = (Number(attempts(a)) || 0) - (Number(attempts(b)) || 0);
    else if (sortBy === 'created') cmp = a.created_at.localeCompare(b.created_at);
    else cmp = (pos.get(a.id) ?? 1e6) - (pos.get(b.id) ?? 1e6);
    return (cmp * dir) || b.created_at.localeCompare(a.created_at);
  };
  const groups = $derived(STATUSES.map(s => ({status: s, rows: shown.filter(c => c.status === s).toSorted(sortOrder)})).filter(g => g.rows.length));
  const flat = $derived(shown.toSorted(sortOrder));
  // Include status headings in the measured order and ARIA row indices, but
  // skip them when an arrow key moves between card titles.
  const listRows = $derived(ui.grouped
    ? groups.flatMap(g => [{id: `group:${g.status}`, group: g.status, count: g.rows.length}, ...g.rows])
    : flat);
  function clearNew() { title = body = ''; deps = []; priority = 0; open = false; }
  const newCardDraft = {scope: 'view', label: 'new card', dirty: () => open && !!(title || body || priority || deps.length), discard: clearNew};
  function toggleNewCard() {
    if (open) { if (!allowDiscard(newCardDraft)) return; clearNew(); }
    else open = true;
  }
  onMount(() => registerDraft(newCardDraft));
  async function submit(e) {
    e.preventDefault();
    const ok = start === 'triage' ? await createTriage({title, body, priority}) : await createCard({title, body, priority, dependencies: [...deps]});
    if (ok) clearNew();
  }
  // 3.01: one project-scoped summary gives the owner and attempts of every card; loading and unavailable are explicit.
  const owner = c => metaCell(ui.metaState, ui.meta, c.id, 'owner');
  const attempts = c => metaCell(ui.metaState, ui.meta, c.id, 'attempts');
  const metaFaint = v => ['loading', 'unavailable', 'unknown', 'not read yet', 'unassigned'].includes(v);
  const openDeps = c => c.dependencies.filter(d => !closesDependency(byId.get(d)?.status)).length;
</script>

{#if !ui.project}
  <NoProject text="The board shows the cards of one project." />
{:else}
  {#if ui.boardErrors.length}
    <p class="note bad" role="alert">
      {#if unavailable}<b>Board unavailable.</b> {ui.board ? 'Showing the last successful read.' : ''}{/if}
      {ui.boardErrors.join(' | ')}
      <button class="btn small" onclick={refreshBoard}>Retry board</button>
    </p>
  {/if}

  <section class="panel board-panel" aria-labelledby="board-h">
    <header><h2 id="board-h">Cards {#if ui.board}<span class="count">{shown.length}</span>{/if}</h2>
      <div class="seg" role="group" aria-label="Board layout">
        <button aria-pressed={ui.boardMode === 'kanban'} onclick={() => (ui.boardMode = 'kanban')}>Kanban</button>
        <button aria-pressed={ui.boardMode === 'list'} onclick={() => (ui.boardMode = 'list')}>List</button>
        <button aria-pressed={ui.boardMode === 'graph'} onclick={() => (ui.boardMode = 'graph')}>Graph</button></div>
      <button class="btn primary" aria-expanded={open} aria-controls="new-card" onclick={toggleNewCard}>New card</button>
    </header>
    <div class="body" id="new-card" hidden={!open}>
      <form class="form" onsubmit={submit}>
        <div class="field"><span>Start in <InfoNote topic="new cards">Raw ideas start in triage. Specify one to promote it to todo. A draft is marked ready by hand.</InfoNote></span>
          <div class="seg" role="group" aria-label="Start in">
            <button type="button" aria-pressed={start === 'triage'} onclick={() => (start = 'triage')}>Triage</button>
            <button type="button" aria-pressed={start === 'draft'} onclick={() => (start = 'draft')}>Draft</button>
          </div></div>
        <label class="field"><span>Title</span><input required bind:value={title}></label>
        <label class="field"><span>Description</span><textarea rows="3" bind:value={body}></textarea></label>
        <div class="split">
          <label class="field"><span>Priority</span><input required type="number" step="1" min="-2147483648" max="2147483647" bind:value={priority}></label>
          {#if start === 'draft'}<Combo multiple label="Depends on (cards in this project)" bind:values={deps} options={choices} loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError} empty="This project has no cards yet, so there is nothing to depend on." placeholder="Search cards by title or id" />{:else}<p class="hint">No parents in triage.<InfoNote topic="parents in triage">Parents are linked after the card is specified, from its Links tab. The triage endpoint takes no dependencies.</InfoNote></p>{/if}
        </div>
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !title.trim() || !!opNeed}>Create card</button><button type="button" class="btn" onclick={toggleNewCard}>Cancel</button><RoleNeed need={opNeed} what="Create card" /></div>
      </form>
    </div>
    <FilterBar showGroup={ui.boardMode === 'list'} shown={shown.length}>
      {#snippet search()}
        <Combo label="Open a card" hideLabel inputId="search" bind:filter={ui.filters.search} bind:value={jump} options={searchable}
          disabled={!all.length && !choices.length} loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError} empty="This project has no cards yet."
          placeholder="Search cards or open  ( / )" onchange={id => { if (id) { selectCard(id); jump = ''; ui.filters.search = ''; } }} />
      {/snippet}
    </FilterBar>
    {#if ui.board}<div class="meta-note"><BoardMetaNote cards={all} /></div>{/if}
    <div class="body flush">
      {#if !ui.board}{#if !unavailable}<p class="hint" style="padding: var(--s-4)">Loading board...</p>{/if}
      {:else if !all.length}<div class="empty"><StateArt name="board" /><h2>No cards yet</h2><p>Create a card to start.</p></div><div class="pad"><Readiness variant="inline" why="While you have no cards, these steps get the controller ready to run them." /></div>
      {:else if !shown.length}<div class="empty" data-filter-empty><StateArt name="search" /><h2>No cards match the filters</h2><p>{hiddenCount} {hiddenCount === 1 ? 'card' : 'cards'} hidden.{#if !filters} Every card is archived; turn on Show archived under Filters to see them.{/if}</p>
        {#if filters}<button class="btn" onclick={() => clearFilters(true)}>Clear {filters} {filters === 1 ? 'filter' : 'filters'}</button>{/if}</div>
      {:else if ui.boardMode === 'kanban'}<KanbanBoard cards={shown} {byId} />
      {:else if ui.boardMode === 'graph'}<GraphView cards={shown} {all} />
      {:else}
        <VirtualList class="table-wrap" items={listRows} columns={8} estimate={60} isGroup={row => !!row.group}>
          {#snippet tableHead()}
            <caption class="sr">Cards{ui.grouped ? ', grouped by status' : ''}</caption>
            <thead><tr aria-rowindex="1">
              {#each [['priority', 'Pri', false], ['title', 'Card', false], ['status', 'Status', false]] as [col, lbl, num]}
                <th scope="col" class:num aria-sort={sortBy === col ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined}>
                  <button type="button" class="th-sort" onclick={() => toggleSort(col)}>{lbl}<span class="th-dir" aria-hidden="true">{sortBy === col ? (sortDir === 'asc' ? '▲' : '▼') : '⇅'}</span></button>
                </th>
              {/each}
              <th scope="col">Owner</th>
              <th scope="col" class="num" aria-sort={sortBy === 'attempts' ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined}><button type="button" class="th-sort" onclick={() => toggleSort('attempts')}>Attempts<span class="th-dir" aria-hidden="true">{sortBy === 'attempts' ? (sortDir === 'asc' ? '▲' : '▼') : '⇅'}</span></button></th>
              <th scope="col">Deps</th>
              <th scope="col" aria-sort={sortBy === 'queue' ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined}><button type="button" class="th-sort" onclick={() => toggleSort('queue')}>Queue<span class="th-dir" aria-hidden="true">{sortBy === 'queue' ? (sortDir === 'asc' ? '▲' : '▼') : '⇅'}</span></button></th>
              <th scope="col" aria-sort={sortBy === 'created' ? (sortDir === 'asc' ? 'ascending' : 'descending') : undefined}><button type="button" class="th-sort" onclick={() => toggleSort('created')}>Created<span class="th-dir" aria-hidden="true">{sortBy === 'created' ? (sortDir === 'asc' ? '▲' : '▼') : '⇅'}</span></button></th>
            </tr></thead>
          {/snippet}
          {#snippet children(c, index, arrow, measure)}
            {#if c.group}
              <tr class="grp" data-index={index} aria-rowindex={index + 2} {@attach measure}><th colspan="8" scope="colgroup"><span class="cluster"><span class="badge plain" data-status={c.group}><span class="shape" aria-hidden="true"></span>{c.group}</span><span class="count">{c.count}</span><InfoNote topic="status {c.group}">{STATUS_HELP[c.group]}</InfoNote></span></th></tr>
            {:else}
              <tr data-index={index} aria-rowindex={index + 2} {@attach measure} aria-current={ui.selected === c.id ? 'true' : undefined} class:secondary={c.status === 'archived'} onclick={() => selectCard(c.id)}>
                <td data-label="Priority"><span class="prio" title="Priority {c.priority}" class:hi={c.priority > 0} class:lo={c.priority < 0}>P{c.priority > 0 ? '+' : ''}{c.priority}</span></td>
                <td data-label="Card" class="wrap"><button class="cell-title" data-row aria-pressed={ui.selected === c.id} onkeydown={arrow} onclick={e => { e.stopPropagation(); selectCard(c.id); }}>{c.title}</button>{#if c.labels?.includes('proposal')}<span class="badge plain">Proposal</span>{/if}<span class="cell-sub mono">{c.id.replace(/^card-/, '').slice(0, 8)}</span>{#if cardContextOf(c.id) || cardSpendingOf(c.id) || cardCompactionsOf(c.id)?.total}<span class="row-ctx"><ContextMeter compact snap={cardContextOf(c.id)} name="Card context" /><CompactionMark id={c.id} /><SpendMark row={cardSpendingOf(c.id)} badge /></span>{/if}{#if (ui.forgeLinks ?? []).some(l => l.card_id === c.id)}<span class="badges forge-cell"><ForgeBadges id={c.id} /></span>{/if}</td>
                <td data-label="Status"><StatusMark status={c.status} /><StalledMark id={c.id} />{#if c.auto_dispatch_hold && c.status === 'ready'} <span class="badge warn xs" data-hold-badge title="Automatic dispatch skips this card until you run it.">On hold</span>{/if}{#if c.checking} <span class="badge plain xs" data-checking title={c.checking.command}>Checking</span>{/if}<ForgeUnreadBadge count={c.forge_unread} /><PublishBadge publication={c.publish} />{#if c.waiting_on_forge && !c.publish}<ForgeWaitBadge wait={c.waiting_on_forge} />{/if}</td>
                <td data-label="Owner" class:faint={metaFaint(owner(c))}>{owner(c)}</td>
                <td data-label="Attempts" class="num" class:faint={metaFaint(attempts(c))}>{attempts(c)}</td>
                <td data-label="Dependencies" class:none={!c.dependencies.length}>{#if c.dependencies.length}{c.dependencies.length}{#if openDeps(c)} <span class="warn-t">({openDeps(c)} open)</span>{/if}{:else}<span class="faint">none</span>{/if}</td>
                <td data-label="Queue position" class:none={!pos.get(c.id)}>{#if pos.get(c.id)}#{pos.get(c.id)}{:else}<span class="faint">none</span>{/if}</td>
                <td data-label="Created" class="nowrap"><time datetime={c.created_at}>{relTime(c.created_at, ui.now)}</time></td>
              </tr>
            {/if}
          {/snippet}
        </VirtualList>
      {/if}
      {#if ui.boardMode === 'kanban' && ui.board}<div class="board-foot"><SectionManager /></div>{/if}
    </div>
  </section>
  {#key ui.project}<Goals project={ui.project} />{/key}
{/if}

<style>
  .board-panel { container-type: inline-size; }
  .board-panel > header { padding: var(--s-2) var(--s-3); gap: var(--gap-in); border: none; }
  .board-panel .seg { margin-right: auto; }
  @container (max-width: 380px) {
    #board-h { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
    .board-panel > header { flex-wrap: wrap; }
  }
  /* Selected row: aria-current, because aria-selected is not valid on a row of a plain table. */
  tr[aria-current='true'] { background: var(--accent-soft); box-shadow: inset 3px 0 0 var(--accent); }
  /* ContextMeter and SpendMark render nothing when no data is measured; an empty box must not add a line to the row. */
  .row-ctx:not(:has(*)) { display: none; }
  .meta-note:not(:has(*)) { display: none; }
  .meta-note { padding: 0 var(--s-3) var(--s-2); }
  /* 2.06: a stacked phone row leaves out the fields that only say "none"; desktop keeps the cell so columns line up. */
  @media (max-width: 640px) { td.none { display: none; } }
</style>
