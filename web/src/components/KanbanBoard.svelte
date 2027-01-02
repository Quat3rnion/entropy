<script>
  // Kanban columns from the project's sections (or the default set). Cards drag between columns; a drop calls the controller.
  // Keyboard: focus a card, Space picks it up, Left and Right choose the column, Space or Enter drops, Escape cancels.
  import {stallOf} from '../lib/format.js';
  import StalledMark from './StalledMark.svelte';
  import InfoNote from './InfoNote.svelte';
  import StatusMark from './StatusMark.svelte';
  import ForgeBadges from './ForgeBadges.svelte';
  import ForgeUnreadBadge from './ForgeUnreadBadge.svelte';
  import ForgeWaitBadge from './ForgeWaitBadge.svelte';
  import PublishBadge from './PublishBadge.svelte';
  import {mergingPublication} from '../lib/publication.js';
  import ContextMeter from './ContextMeter.svelte';
  import CompactionMark from './CompactionMark.svelte';
  import SpendMark from './SpendMark.svelte';
  import {ui, selectCard, moveCard, cardContextOf, cardSpendingOf} from '../lib/store.svelte.js';
  import {buildColumns, shortId, closesDependency} from '../lib/format.js';
  import {moveTarget, cardStateText} from '../lib/boardText.js';
  import {metaCell} from '../lib/boardMeta.js';
  import VirtualList from './VirtualList.svelte';
  import Dialog from './Dialog.svelte';
  let {cards, byId} = $props();
  let collapseEmpty = $state(false), expandedCols = $state(new Set()), pendingMove = $state(null);
  const built = $derived(buildColumns(ui.sections ?? [], cards, {showArchived: ui.filters.showArchived || ui.filters.status.includes('archived')}));
  const cols = $derived(built.columns);
  const focusLists = new Map();
  function register(section, focus) {
    focusLists.set(section, focus);
    return () => focusLists.delete(section);
  }
  function restoreFocus(id) {
    if (document.activeElement !== document.body && document.activeElement?.dataset.card !== id) return;
    const col = cols.find(c => c.cards.some(card => card.id === id));
    focusLists.get(col?.section.id ?? 'unmapped')?.(id);
  }
  let drag = $state(null), over = $state(''), grab = $state(null), live = $state('');
  // Overflow cue: fade the edge where more columns are hidden, so a cut column does not look like the end of the board.
  let more = $state({left: false, right: false});
  function measure(el) { more = {left: el.scrollLeft > 2, right: el.scrollLeft + el.clientWidth < el.scrollWidth - 2}; }
  let board = null;
  $effect(() => { cols.length; built.unmapped.length; if (board) measure(board); });
  function overflowCue(el) {
    board = el; const update = () => measure(el); update();
    const ro = new ResizeObserver(update); ro.observe(el);
    el.addEventListener('scroll', update, {passive: true});
    return () => { board = null; ro.disconnect(); el.removeEventListener('scroll', update); };
  }
  const owner = c => { const m = ui.meta[c.id]; return m?.owner === undefined ? null : (m.owner || 'unclaimed'); };
  // 2.06: the titles of the open dependencies, so the card can say what it waits on, not only how many.
  const blockers = c => c.dependencies.filter(d => !closesDependency(byId.get(d)?.status)).map(d => byId.get(d)?.title ?? `card ${shortId(d)}`);
  const openDeps = c => blockers(c).length;
  const label = c => cardStateText(c, {stopped: stallOf(c.id, ui.stalled)?.stopped === true, owner: metaCell(ui.metaState, ui.meta, c.id, 'owner'), blockers: blockers(c), stalled: !!stallOf(c.id, ui.stalled), unread: c.forge_unread, moving: !!ui.moving[c.id]});
  // The card in hand: dragged with the pointer or picked up with the keyboard. Columns show the likely result before the drop.
  const held = $derived(drag ?? (grab ? cards.find(c => c.id === grab.id) ?? null : null));

  function dragStart(e, card) { drag = card; e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', card.id); }
  function dragEnd() { drag = null; over = ''; }
  // While a card is dragged, the board scrolls sideways when the pointer is near its left or right edge.
  function edge(e) { if (!drag) return; const r = e.currentTarget.getBoundingClientRect(); if (e.clientX < r.left + 56) e.currentTarget.scrollLeft -= 18; else if (e.clientX > r.right - 56) e.currentTarget.scrollLeft += 18; }
  function allow(e, col) { if (!drag) return; e.preventDefault(); e.dataTransfer.dropEffect = 'move'; over = col.section.id; }
  async function drop(e, col) { e.preventDefault(); const card = drag; drag = null; over = ''; if (card) await place(card, col); }
  async function place(card, col) {
    if (card.status === col.section.status) { live = `"${card.title}" is already in ${col.section.status}.`; ui.notice = live; return; }
    if (['canceled', 'archived'].includes(col.section.status)) {
      pendingMove = {card, col};
      return;
    }
    await executePlace(card, col);
  }
  async function executePlace(card, col) {
    const target = moveTarget(card, col.section.status);
    const ok = await moveCard(card, col.section.status);
    live = ok ? (target.action === 'workflow' ? target.hint : ui.notice) : ui.failure;
  }
  async function confirmPendingMove() {
    if (!pendingMove) return;
    const {card, col} = pendingMove;
    pendingMove = null;
    await executePlace(card, col);
  }
  function cancelPendingMove() {
    pendingMove = null;
    live = 'Move canceled.';
  }
  const isCollapsed = col => collapseEmpty && !col.cards.length && !expandedCols.has(col.section.id) && over !== col.section.id;
  function expandCol(id) { expandedCols = new Set([...expandedCols, id]); }

  function cardKey(e, card, ci, arrow) {
    if (grab && grab.id === card.id) {
      if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
        e.preventDefault(); grab.col = Math.max(0, Math.min(cols.length - 1, grab.col + (e.key === 'ArrowRight' ? 1 : -1)));
        const {section} = cols[grab.col]; over = section.id;
        board?.children[grab.col]?.scrollIntoView({block: 'nearest', inline: 'nearest'});
        live = `Target column ${section.name}, status ${section.status}. ${moveTarget(card, section.status).hint}`;
      }
      else if (e.key === ' ' || e.key === 'Enter') {
        e.preventDefault(); const col = cols[grab.col]; const id = card.id; grab = null; over = '';
        const restore = moveTarget(card, col.section.status).action === 'move';
        place(card, col).then(() => { if (restore) restoreFocus(id); });
      }
      else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); grab = null; over = ''; live = 'Move cancelled.'; restoreFocus(card.id); }
      return;
    }
    if (e.key === ' ') { e.preventDefault(); grab = {id: card.id, col: ci}; over = cols[ci].section.id; live = `Picked up "${card.title}" from ${cols[ci].section.name}. Left and Right choose a column, Space drops, Escape cancels.`; }
    else if (e.key === 'Enter') { e.preventDefault(); selectCard(card.id); }
    else arrow(e);
  }
</script>

<div class="k-wrap">
  <p class="sr" role="status" aria-live="assertive">{live}</p>
  <div class="kanban" class:more-left={more.left} class:more-right={more.right} role="group" aria-label="Kanban board" ondragover={edge} {@attach overflowCue}>
    {#each cols as col, ci (col.section.id)}
      {@const target = held && moveTarget(held, col.section.status)}
      {@const folded = isCollapsed(col)}
      <section class="k-col" class:folded class:over={over === col.section.id} class:hint-ok={target && !['same', 'blocked'].includes(target.action)} class:hint-no={target?.action === 'blocked'}
        data-section={col.section.id} data-status={col.section.status} aria-label="{col.section.name}, status {col.section.status}, {col.cards.length} cards" ondragover={e => allow(e, col)} ondragleave={e => { if (over === col.section.id && !e.currentTarget.contains(e.relatedTarget)) over = ''; }} ondrop={e => drop(e, col)}>
        {#if folded}
          <button type="button" class="k-fold-btn" onclick={() => expandCol(col.section.id)} title="Expand empty column {col.section.name}">
            <span class="badge plain" data-status={col.section.status}><span class="shape" aria-hidden="true"></span>{col.section.name}</span>
            <span class="count">0</span>
          </button>
        {:else}
        <header class="k-head"><span class="badge plain" data-status={col.section.status}><span class="shape" aria-hidden="true"></span>{col.section.name}</span><span class="count">{col.cards.length}</span></header>
        {#if !built.usingDefaults}<p class="k-map xs faint">status {col.section.status}{#if col.shares} | cards show in {col.shares.name}{/if}</p>{/if}
        <VirtualList class="k-cards plain" items={col.cards} scrollRoot=".kanban" pin={held?.id}
          aria-label={col.section.name} register={focus => register(col.section.id, focus)}>
          {#snippet children(card, index, arrow)}
            {@const hasAlerts = !!stallOf(card.id, ui.stalled) || (card.auto_dispatch_hold && card.status === 'ready') || openDeps(card) > 0 || !!card.checking || !!card.forge_unread}
            <button class="k-card" class:grabbed={grab?.id === card.id} class:dragging={drag?.id === card.id} class:secondary={card.status === 'archived'} draggable="true" data-card={card.id} data-status={card.status}
              aria-current={ui.selected === card.id ? 'true' : undefined} aria-roledescription="draggable card" aria-keyshortcuts="Space" aria-label={label(card)}
              ondragstart={e => dragStart(e, card)} ondragend={dragEnd} onclick={() => selectCard(card.id)} onkeydown={e => cardKey(e, card, ci, arrow)}>
              <span class="k-title">{card.title} {#if card.labels?.includes('proposal')}<span class="badge plain">Proposal</span>{/if}</span>
              {#if hasAlerts}
                <span class="k-meta k-alerts">
                  <StalledMark id={card.id} plain />
                  {#if card.auto_dispatch_hold && card.status === 'ready'}<span class="badge warn xs" data-hold-badge title="Automatic dispatch skips this card until you run it.">On hold</span>{/if}
                  {#if openDeps(card)}<span class="badge warn xs" data-blockers title="Waits on: {blockers(card).join(', ')}">Waits on {openDeps(card)}</span>{/if}
                  {#if card.checking}<span class="badge plain xs" data-checking title={card.checking.command}>Checking</span>{/if}
                  <ForgeUnreadBadge count={card.forge_unread} />
                </span>
              {/if}
              <span class="k-meta"><span class="prio" class:hi={card.priority > 0} class:lo={card.priority < 0}>P{card.priority > 0 ? '+' : ''}{card.priority}</span><code class="xs">{shortId(card.id)}</code>
                <ForgeBadges id={card.id} /><ContextMeter compact snap={cardContextOf(card.id)} name="Card context" /><CompactionMark id={card.id} /><SpendMark row={cardSpendingOf(card.id)} badge />
                {#if owner(card) && owner(card) !== 'unclaimed'}<span class="faint xs">{owner(card)}</span>{/if}
                {#if ui.moving[card.id]}<span class="faint xs">moving...</span>{/if}</span>
            </button>{#if mergingPublication(card.publish) || card.waiting_on_forge}<div class="forge-wait-link">{#if mergingPublication(card.publish)}<PublishBadge publication={card.publish} />{:else}<ForgeWaitBadge wait={card.waiting_on_forge} />{/if}</div>{/if}
          {/snippet}
          {#snippet empty()}<li class="k-empty faint small">No cards</li>{/snippet}
        </VirtualList>
        {#if over === col.section.id && target?.action === 'blocked'}<p class="k-refuse xs" data-refuse-hint>{target.hint}</p>
        {:else if over === col.section.id && target && !['same', 'move'].includes(target.action)}<p class="hint xs">{target.hint}</p>{/if}
        {/if}
      </section>
    {/each}
    {#if built.unmapped.length}
      <section class="k-col k-unmapped" aria-label="Unmapped, {built.unmapped.length} cards" data-section="unmapped">
        <header class="k-head"><span class="badge plain" data-tone="warn"><span class="shape" aria-hidden="true"></span>Unmapped</span><span class="count">{built.unmapped.length}</span></header>
        <p class="k-map xs faint">no section maps to these statuses; not a drop target</p>
        <VirtualList class="k-cards plain" items={built.unmapped} scrollRoot=".kanban" aria-label="Unmapped"
          register={focus => register('unmapped', focus)}>
          {#snippet children(card, index, arrow)}
            <button class="k-card" data-card={card.id} data-status={card.status} onclick={() => selectCard(card.id)} onkeydown={arrow} aria-current={ui.selected === card.id ? 'true' : undefined} aria-label="{card.title}, status {card.status}, unmapped"><span class="k-title">{card.title} {#if card.labels?.includes('proposal')}<span class="badge plain">Proposal</span>{/if}</span><span class="k-meta"><StatusMark status={card.status} /></span></button>{#if mergingPublication(card.publish) || card.waiting_on_forge}<div class="forge-wait-link">{#if mergingPublication(card.publish)}<PublishBadge publication={card.publish} />{:else}<ForgeWaitBadge wait={card.waiting_on_forge} />{/if}</div>{/if}
          {/snippet}
        </VirtualList>
      </section>
    {/if}
  </div>
  <div class="k-foot between">
    <p class="hint k-hint">{#if built.usingDefaults}Default columns (one per status, not saved).{:else}Columns are the project's sections.{/if}<InfoNote topic="moving cards" data-kanban-note>Drag a card to another column, or focus it and press Space, then Left or Right, then Space. On a touch screen, choose the column in Execution, then Workflow. Each column maps to one status. The controller decides every move; a refused move goes back with its error.</InfoNote></p>
    {#if cols.some(c => !c.cards.length)}
      <label class="check xs k-collapse"><input type="checkbox" bind:checked={collapseEmpty}> Collapse empty columns</label>
    {/if}
  </div>
  {#if pendingMove}
    <Dialog title="Confirm move" onclose={cancelPendingMove}>
      <p>Move <b>{pendingMove.card.title}</b> to <b>{pendingMove.col.section.status}</b>?</p>
      {#snippet foot()}
        <button type="button" class="btn danger" onclick={confirmPendingMove}>Move to {pendingMove.col.section.status}</button>
        <button type="button" class="btn" onclick={cancelPendingMove}>Cancel</button>
      {/snippet}
    </Dialog>
  {/if}
</div>

<style>
  .k-foot { padding: 0 var(--s-3) var(--s-2); gap: var(--s-2); }
  .k-collapse { flex: 0 0 auto; }
  .kanban { align-items: stretch; height: max(240px, calc(100dvh - var(--chrome-h) - var(--foot-h) - 264px)); padding: var(--s-3); }
  .k-col.folded { flex: 0 0 44px; padding: var(--s-2) var(--s-1); align-items: center; }
  .k-fold-btn { display: flex; flex-direction: column; align-items: center; gap: var(--s-2); width: 100%; height: 100%; border: 0; background: none; color: var(--text-2); cursor: pointer; padding: var(--s-1) 0; }
  .k-fold-btn .badge { writing-mode: vertical-rl; transform: rotate(180deg); border: none; background: none; padding: 0; }
  .k-fold-btn:hover { color: var(--text); }
  .k-alerts { padding-bottom: 2px; border-bottom: 1px solid var(--line-soft); }
  .k-wrap { --row-gap: var(--s-2); }
  .k-card:focus-visible, .k-card.grabbed { outline-offset: -2px; }
  .k-head { padding: var(--s-1) var(--s-1) var(--s-2); }
  .k-head .badge { border: none; background: none; padding: 0; font-size: var(--fs-md); overflow-wrap: anywhere; }
  .k-card { padding: var(--pad-card); gap: var(--gap-in); }
  .k-meta code { color: var(--text-2); background: transparent; }
  .k-meta .prio.hi { background: var(--warn-bg); }
  .k-meta .prio.lo { opacity: 1; color: var(--info); border-color: var(--info-line); }
  .k-meta .prio:not(.hi,.lo) { border: none; min-width: 0; padding: 0; }
  .k-hint { padding: 0; border: none; margin: 0; }
  .forge-wait-link { padding: var(--s-1) var(--s-2) 0; }
  .kanban.more-right { mask-image: linear-gradient(to right, #000 calc(100% - 40px), transparent); }
  .kanban.more-left { mask-image: linear-gradient(to right, transparent, #000 40px); }
  .kanban.more-left.more-right { mask-image: linear-gradient(to right, transparent, #000 40px, #000 calc(100% - 40px), transparent); }
  .k-card[aria-current='true'] { border-color: var(--accent); box-shadow: inset 3px 0 0 var(--accent); }
  .k-refuse { margin: 0 var(--s-2); padding: var(--s-1) var(--s-2); border-radius: var(--r-sm); background: var(--warn-bg); color: var(--warn); border: 1px dashed var(--warn-line); }
</style>
