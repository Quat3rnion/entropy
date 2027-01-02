<script>
  // Dependency graph: cards are nodes, each dependency is a connector from the parent to the card. SVG and Svelte only.
  // `ghost` renders proposed cards that do not exist yet (the plan card-graph preview): dashed boxes, no card
  // selection, and a "not created yet" label. The board never passes it, so board behaviour is unchanged.
  // 2.05: the box is a group of card buttons with one roving tab stop (placeholders and proposed cards are read-only
  // images), it opens at a readable zoom instead of shrinking a large graph to tiny text, a focused card is panned into
  // view, and the dependency list below the box is always visible and selects cards.
  import InfoNote from './InfoNote.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {graphLayout, fitScale, shortId, NODE} from '../lib/format.js';
  import {startView, revealView, relations} from '../lib/graph.js';
  let {cards, all, ghost = false} = $props();
  const uid = $props.id();
  let connectedOnly = $state(false);
  const fullGraph = $derived(graphLayout(cards, all));
  const connectedIds = $derived(new Set(fullGraph.edges.flatMap(e => [e.from, e.to])));
  const shownCards = $derived(connectedOnly && connectedIds.size ? cards.filter(c => connectedIds.has(c.id)) : cards);
  const g = $derived(graphLayout(shownCards, all));
  const rel = $derived(relations(g));
  let view = $state({x: 0, y: 0, k: 1}), box = $state(), size = $state({width: 0, height: 0}), fitted = $state(''), partial = $state(false), panning = null, focusId = $state('');
  const sig = $derived(g.nodes.map(n => n.id).join('|') + g.width + g.height);
  const selected = $derived(ui.selected);
  const touching = $derived(new Set(g.edges.filter(e => e.from === selected || e.to === selected).map(e => e.from + '>' + e.to)));
  const pickable = n => !ghost && !!n.card;
  const pickIds = $derived(g.nodes.filter(pickable).map(n => n.id));
  // The one node in the tab order: the last focused card, else the selected card, else the first card in layout order.
  const stop = $derived(pickIds.includes(focusId) ? focusId : pickIds.includes(selected) ? selected : (pickIds[0] ?? ''));
  const cardCount = $derived(g.nodes.length - g.missing.length);
  // `partial` is set only by the first view and by Fit, so the note above the box does not appear or disappear while the
  // operator pans or zooms, and the box does not move under the pointer.
  const setView = v => { view = v; };
  function start() { const v = startView(g, size); view = {x: v.x, y: v.y, k: v.k}; partial = v.partial; fitted = sig; }
  function fit() { const k = fitScale({width: g.width, height: g.height}, size, 1); view = {k, x: Math.max(0, (size.width - g.width * k) / 2), y: Math.max(0, (size.height - g.height * k) / 2)}; partial = false; fitted = sig; }
  function centerSelected() {
    const n = g.nodes.find(x => x.id === selected);
    if (n && size.width && size.height) view = revealView(view, n, size);
  }
  $effect(() => { if (size.width && size.height && fitted !== sig) start(); });
  function zoomed(f, cx = size.width / 2, cy = size.height / 2) { const k = Math.min(3, Math.max(0.1, view.k * f)); return {k, x: cx - (cx - view.x) * (k / view.k), y: cy - (cy - view.y) * (k / view.k)}; }
  function wheel(e) { if (!e.ctrlKey && !e.metaKey) return; e.preventDefault(); const r = box.getBoundingClientRect(); view = zoomed(e.deltaY < 0 ? 1.15 : 1 / 1.15, e.clientX - r.left, e.clientY - r.top); }
  function down(e) { if (e.target.closest('[data-node]')) return; panning = {x: e.clientX - view.x, y: e.clientY - view.y}; box.setPointerCapture(e.pointerId); }
  function move(e) { if (panning) view = {...view, x: e.clientX - panning.x, y: e.clientY - panning.y}; }
  function up() { panning = null; }
  function key(e) {
    if (e.target.closest('[data-node]')) return;
    const step = 40, m = {ArrowLeft: [step, 0], ArrowRight: [-step, 0], ArrowUp: [0, step], ArrowDown: [0, -step]}[e.key];
    if (m) { e.preventDefault(); view = {...view, x: view.x + m[0], y: view.y + m[1]}; }
    else if (e.key === '+' || e.key === '=') { e.preventDefault(); setView(zoomed(1.2)); } else if (e.key === '-') { e.preventDefault(); setView(zoomed(1 / 1.2)); } else if (e.key === '0') { e.preventDefault(); fit(); }
  }
  function nodeKey(e, n) {
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); selectCard(n.card.id); return; }
    const dir = {ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1]}[e.key]; if (!dir) return;
    e.preventDefault();
    const cands = g.nodes.filter(o => o !== n && pickable(o) && ((dir[0] > 0 && o.x > n.x) || (dir[0] < 0 && o.x < n.x) || (dir[1] > 0 && o.x === n.x && o.y > n.y) || (dir[1] < 0 && o.x === n.x && o.y < n.y)));
    cands.sort((a, b) => (Math.abs(a.x - n.x) + Math.abs(a.y - n.y)) - (Math.abs(b.x - n.x) + Math.abs(b.y - n.y)));
    const to = cands[0]; if (to) { focusId = to.id; box?.querySelector(`[data-node="${CSS.escape(to.id)}"]`)?.focus(); }
  }
  // A card focused from the keyboard is panned into the box, so focus never sits on a card the operator cannot see. A pointer
  // focus does not pan: moving the card between press and release would send the click to the background.
  function focused(e, n) { focusId = n.id; if (size.width && e.currentTarget.matches(':focus-visible')) view = revealView(view, n, size); }
  const nameOf = id => g.nodes.find(n => n.id === id)?.card?.title ?? shortId(id);
  const names = ids => ids.length > 5 ? `${ids.slice(0, 5).map(nameOf).join(', ')} and ${ids.length - 5} more` : ids.map(nameOf).join(', ');
  function nodeLabel(n) {
    const r = rel.get(n.id) ?? {waits: [], blocks: []};
    const links = `${r.waits.length ? ` Depends on ${names(r.waits)}.` : ''}${r.blocks.length ? ` Blocks ${names(r.blocks)}.` : ''}`;
    if (n.missing) return `Missing card ${shortId(n.id) || n.id}, not among the loaded cards.${links}`;
    if (ghost) return `Proposed card ${n.card?.title ?? n.id}.${links}`;
    return `${n.card.title}, status ${n.card.status}, priority ${n.card.priority}.${links} Press Enter to inspect.`;
  }
  const isCard = id => !ghost && !!g.nodes.find(n => n.id === id)?.card;
</script>

{#snippet end(id)}
  {#if isCard(id)}<button type="button" class="link" onclick={() => selectCard(id)} aria-current={id === selected ? 'true' : undefined}>{nameOf(id)}</button>
  {:else if g.missing.includes(id)}<span class="dep-name">{shortId(id) || id}</span> <span class="faint">(not loaded)</span>
  {:else}<span class="dep-name">{nameOf(id)}</span>{/if}
{/snippet}

<div class="graph-wrap">
  <div class="toolbar graph-tools" role="group" aria-label="Graph view controls">
    <button class="btn small" onclick={() => setView(zoomed(1 / 1.2))} aria-label="Zoom out">-</button><button class="btn small" onclick={() => setView(zoomed(1.2))} aria-label="Zoom in">+</button>
    <button class="btn small" onclick={fit}>Fit</button><button class="btn small" onclick={() => setView({x: NODE.pad, y: NODE.pad, k: 1})}>100%</button>
    {#if !ghost && selected && g.nodes.some(n => n.id === selected)}<button class="btn small" onclick={centerSelected}>Center selected</button>{/if}
    {#if !ghost && fullGraph.edges.length && fullGraph.nodes.length > connectedIds.size}<label class="check xs"><input type="checkbox" bind:checked={connectedOnly}> Connected only</label>{/if}
    <span class="faint xs">{cardCount} {cardCount === 1 ? 'card' : 'cards'}, {g.edges.length} {g.edges.length === 1 ? 'dependency' : 'dependencies'} | zoom {Math.round(view.k * 100)}%</span><InfoNote topic="graph controls">Tab moves to a card; the arrow keys move between cards and Enter opens one. On the background, drag or use the arrow keys to pan; + and - zoom; 0 fits the graph. Ctrl and the wheel zoom.</InfoNote>
  </div>
  {#if g.cycleIds.length}<p class="note bad" role="alert" data-graph-note="cycle"><b>Dependency cycle.</b> {g.cycleIds.length} cards form a loop: {g.cycleIds.map(nameOf).join(', ')}. The connectors that close the loop are dashed red. The controller rejects new cycles, so this comes from existing data.</p>{/if}
  {#if g.missing.length}<p class="note warn" role="status" data-graph-note="missing"><b>{g.missing.length} dependency {g.missing.length === 1 ? 'target is' : 'targets are'} not among the loaded cards</b> ({g.missing.map(shortId).join(', ')}); shown as dashed placeholder nodes.</p>{/if}
  {#if g.hiddenEdges}<p class="note info slim" role="status" data-graph-note="hidden">{g.hiddenEdges} {g.hiddenEdges === 1 ? 'connector is' : 'connectors are'} hidden because a card is filtered out (status filter, search or archived).</p>{/if}
  {#if !g.nodes.length}<div class="empty"><h3>No cards to draw</h3><p>No card matches the filters.</p></div>
  {:else}
    {#if partial}<p class="hint" data-graph-note="partial">This view shows part of the graph at a readable size. Drag or use the arrow keys to see the rest, or press Fit to see all cards at once. The list below names every dependency.</p>{/if}
    <p class="vh" id="{uid}-help">{ghost ? 'Proposed cards are read-only.' : 'Tab to a card, use the arrow keys to move between cards and press Enter to inspect one.'} On the background, the arrow keys pan, plus and minus zoom and 0 fits the graph.</p>
    <!-- The box is a focusable pan and zoom surface; its keys and pointer handlers are described by aria-describedby. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
    <div class="graph-box" bind:this={box} bind:clientWidth={size.width} bind:clientHeight={size.height} role="group" tabindex="0" aria-describedby="{uid}-help"
      aria-label={ghost ? `Proposed card graph with ${cardCount} cards and ${g.edges.length} dependencies` : `Dependency graph with ${cardCount} cards and ${g.edges.length} dependencies`}
      onwheel={wheel} onpointerdown={down} onpointermove={move} onpointerup={up} onpointercancel={up} onkeydown={key}>
      <svg class="graph" width="100%" height="100%">
        <defs aria-hidden="true">
          <marker id="{uid}-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--text-2)" /></marker>
          <marker id="{uid}-arrow-hot" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--accent)" /></marker>
          <marker id="{uid}-arrow-bad" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--bad)" /></marker>
        </defs>
        <g transform="translate({view.x} {view.y}) scale({view.k})">
          <g aria-hidden="true">
            {#each g.edges as e (e.from + '>' + e.to)}
              <path class="edge" class:hot={touching.has(e.from + '>' + e.to)} class:cycle={e.cycle} class:ghost={e.missing} d={e.d} data-edge="{e.from}>{e.to}" data-from={e.from} data-to={e.to}
                marker-end={e.cycle ? `url(#${uid}-arrow-bad)` : touching.has(e.from + '>' + e.to) ? `url(#${uid}-arrow-hot)` : `url(#${uid}-arrow)`} fill="none"><title>{nameOf(e.from)} blocks {nameOf(e.to)}{e.cycle ? ' (closes a cycle)' : ''}</title></path>
            {/each}
          </g>
          {#each g.nodes as n (n.id)}
            {@const pick = pickable(n)}
            <g class="node" class:sel={n.id === selected} class:missing={n.missing} class:ghost={ghost && !n.missing} class:archived={n.card?.status === 'archived'} data-node={n.id} data-status={ghost ? 'proposed' : (n.card?.status ?? 'unknown')} transform="translate({n.x} {n.y})"
              role={pick ? 'button' : 'img'} tabindex={pick ? (n.id === stop ? 0 : -1) : undefined} aria-label={nodeLabel(n)}
              onclick={pick ? () => selectCard(n.card.id) : undefined} onkeydown={pick ? e => nodeKey(e, n) : undefined} onfocus={pick ? e => focused(e, n) : undefined}>
              <rect width={n.w} height={n.h} rx="8" class="nbox" />
              <g class="mark" transform="translate(14 {n.h / 2})" aria-hidden="true">
                {#if n.missing}<circle r="6" class="hollow dashed" />
                {:else if ['draft', 'canceled', 'archived', 'triage'].includes(n.card.status)}<circle r="6" class="hollow" class:dashed={n.card.status === 'triage'} class:dotted={n.card.status === 'archived'} />
                {:else if n.card.status === 'blocked'}<rect x="-6" y="-6" width="12" height="12" transform="rotate(45)" class="solid" />
                {:else if n.card.status === 'paused'}<path d="M0,-7 L7,6 L-7,6 z" class="solid" />
                {:else if n.card.status === 'review' || n.card.status === 'todo'}<rect x="-6" y="-6" width="12" height="12" rx="2" class:solid={n.card.status === 'review'} class:hollow={n.card.status === 'todo'} />
                {:else}<circle r="6" class="solid" />{/if}
              </g>
              <text x="30" y="24" class="t-title">{n.title}</text>
              <text x="30" y="44" class="t-sub">{ghost && !n.missing ? 'proposed' : (n.card ? `${n.card.status} | P${n.card.priority > 0 ? '+' : ''}${n.card.priority}` : 'not in the loaded cards')}</text>
              <title>{ghost && !n.missing ? `Proposed card: ${n.card?.title ?? n.id}` : (n.card ? `${n.card.title} (${n.card.status}, priority ${n.card.priority})` : n.id)}</title>
            </g>
          {/each}
        </g>
      </svg>
    </div>
    <section class="graph-list graph-deps" aria-labelledby="{uid}-deps">
      <!-- The plan preview sits under the "Card graph" h3, the board under its h2. -->
      <svelte:element this={ghost ? 'h4' : 'h3'} id="{uid}-deps" class="deps-h">Dependencies <span class="count">{g.edges.length}</span></svelte:element>
      {#if !g.edges.length}<p class="hint">No card depends on another card.</p>
      {:else}<ul class="plain" aria-label="Dependencies">{#each g.edges as e (e.from + '>' + e.to)}
        <li class:hot={touching.has(e.from + '>' + e.to)}>{@render end(e.to)} <span class="faint">waits for</span> {@render end(e.from)}{#if e.cycle} <span class="badge" data-tone="bad"><span class="shape" aria-hidden="true"></span>cycle</span>{/if}</li>
      {/each}</ul>{/if}
    </section>
  {/if}
</div>

<style>
  .vh { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
  .graph-deps .deps-h { display: flex; align-items: center; gap: var(--s-1); margin: 0 0 var(--s-1); font-size: var(--fs-md); }
  .graph-deps li { display: flex; flex-wrap: wrap; align-items: center; column-gap: var(--s-2); padding: 2px 0 2px var(--s-2); border-left: 2px solid transparent; font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .graph-deps li.hot { border-left-color: var(--accent); }
  .graph-deps .link { min-height: var(--ctl-sm); font-size: var(--fs-sm); }
  .graph-deps .link[aria-current='true'] { text-decoration-thickness: 2px; }
  .graph-deps .dep-name { color: var(--text); font-weight: 600; }
</style>
