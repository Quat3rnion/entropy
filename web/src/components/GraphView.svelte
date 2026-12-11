<script>
  // Dependency graph: cards are nodes, each dependency is a connector from the parent to the card. SVG and Svelte only.
  // `ghost` renders proposed cards that do not exist yet (the plan card-graph preview): dashed boxes, no card
  // selection, and a "not created yet" label. The board never passes it, so board behaviour is unchanged.
  import InfoNote from './InfoNote.svelte';
  import {ui, selectCard} from '../lib/store.svelte.js';
  import {graphLayout, fitScale, shortId, NODE} from '../lib/format.js';
  let {cards, all, ghost = false} = $props();
  const g = $derived(graphLayout(cards, all));
  let view = $state({x: 0, y: 0, k: 1}), box = $state(), size = $state({width: 800, height: 420}), fitted = $state(''), panning = null, focusId = $state('');
  const sig = $derived(g.nodes.map(n => n.id).join('|') + g.width + g.height);
  const selected = $derived(ui.selected);
  const touching = $derived(new Set(g.edges.filter(e => e.from === selected || e.to === selected).map(e => e.from + '>' + e.to)));
  function fit() { const k = fitScale({width: g.width, height: g.height}, size, 1); view = {k, x: Math.max(0, (size.width - g.width * k) / 2), y: Math.max(0, (size.height - g.height * k) / 2)}; fitted = sig; }
  $effect(() => { if (size.width && fitted !== sig) fit(); });
  function zoom(f, cx = size.width / 2, cy = size.height / 2) { const k = Math.min(3, Math.max(0.1, view.k * f)); view = {k, x: cx - (cx - view.x) * (k / view.k), y: cy - (cy - view.y) * (k / view.k)}; }
  function wheel(e) { if (!e.ctrlKey && !e.metaKey) return; e.preventDefault(); const r = box.getBoundingClientRect(); zoom(e.deltaY < 0 ? 1.15 : 1 / 1.15, e.clientX - r.left, e.clientY - r.top); }
  function down(e) { if (e.target.closest('[data-node]')) return; panning = {x: e.clientX - view.x, y: e.clientY - view.y}; box.setPointerCapture(e.pointerId); }
  function move(e) { if (panning) view = {...view, x: e.clientX - panning.x, y: e.clientY - panning.y}; }
  function up() { panning = null; }
  function key(e) {
    if (e.target.closest('[data-node]')) return;
    const step = 40, m = {ArrowLeft: [step, 0], ArrowRight: [-step, 0], ArrowUp: [0, step], ArrowDown: [0, -step]}[e.key];
    if (m) { e.preventDefault(); view = {...view, x: view.x + m[0], y: view.y + m[1]}; }
    else if (e.key === '+' || e.key === '=') { e.preventDefault(); zoom(1.2); } else if (e.key === '-') { e.preventDefault(); zoom(1 / 1.2); } else if (e.key === '0') { e.preventDefault(); fit(); }
  }
  function nodeKey(e, n) {
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); if (n.card) selectCard(n.card.id); return; }
    const dir = {ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1]}[e.key]; if (!dir) return;
    e.preventDefault();
    const cands = g.nodes.filter(o => o !== n && ((dir[0] > 0 && o.x > n.x) || (dir[0] < 0 && o.x < n.x) || (dir[1] > 0 && o.x === n.x && o.y > n.y) || (dir[1] < 0 && o.x === n.x && o.y < n.y)));
    cands.sort((a, b) => (Math.abs(a.x - n.x) + Math.abs(a.y - n.y)) - (Math.abs(b.x - n.x) + Math.abs(b.y - n.y)));
    const to = cands[0]; if (to) { focusId = to.id; document.querySelector(`[data-node="${to.id}"]`)?.focus(); }
  }
  const nameOf = id => g.nodes.find(n => n.id === id)?.card?.title ?? shortId(id);
</script>

<div class="graph-wrap">
  <div class="toolbar graph-tools" role="group" aria-label="Graph view controls">
    <button class="btn small" onclick={() => zoom(1 / 1.2)} aria-label="Zoom out">-</button><button class="btn small" onclick={() => zoom(1.2)} aria-label="Zoom in">+</button>
    <button class="btn small" onclick={fit}>Fit</button><button class="btn small" onclick={() => (view = {x: NODE.pad, y: NODE.pad, k: 1})}>100%</button>
    <span class="faint xs">{g.nodes.length} nodes, {g.edges.length} connectors | zoom {Math.round(view.k * 100)}%</span><InfoNote topic="graph controls">Drag the background to pan. Ctrl and the wheel zoom. Arrow keys pan; + and - zoom; 0 fits the graph.</InfoNote>
  </div>
  {#if g.cycleIds.length}<p class="note bad" role="alert" data-graph-note="cycle"><b>Dependency cycle.</b> {g.cycleIds.length} cards form a loop: {g.cycleIds.map(nameOf).join(', ')}. The connectors that close the loop are dashed red. The controller rejects new cycles, so this comes from existing data.</p>{/if}
  {#if g.missing.length}<p class="note warn" role="status" data-graph-note="missing"><b>{g.missing.length} dependency {g.missing.length === 1 ? 'target is' : 'targets are'} not among the loaded cards</b> ({g.missing.map(shortId).join(', ')}); shown as dashed placeholder nodes.</p>{/if}
  {#if g.hiddenEdges}<p class="note info slim" role="status" data-graph-note="hidden">{g.hiddenEdges} {g.hiddenEdges === 1 ? 'connector is' : 'connectors are'} hidden because a card is filtered out (status filter, search or archived).</p>{/if}
  {#if !g.nodes.length}<div class="empty"><h3>No cards to draw</h3><p>No card matches the filters.</p></div>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="graph-box" bind:this={box} bind:clientWidth={size.width} bind:clientHeight={size.height} role="group" aria-label="Dependency graph. Arrow keys pan." tabindex="0"
      onwheel={wheel} onpointerdown={down} onpointermove={move} onpointerup={up} onpointercancel={up} onkeydown={key}>
      <svg class="graph" width="100%" height="100%" role="img" aria-label={ghost ? `Proposed card graph with ${g.nodes.length} cards and ${g.edges.length} dependencies` : `Dependency graph with ${g.nodes.length} cards and ${g.edges.length} dependencies`}>
        <defs>
          <marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--text-2)" /></marker>
          <marker id="arrow-hot" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--accent)" /></marker>
          <marker id="arrow-bad" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--bad)" /></marker>
        </defs>
        <g transform="translate({view.x} {view.y}) scale({view.k})">
          {#each g.edges as e (e.from + '>' + e.to)}
            <path class="edge" class:hot={touching.has(e.from + '>' + e.to)} class:cycle={e.cycle} class:ghost={e.missing} d={e.d} data-edge="{e.from}>{e.to}" data-from={e.from} data-to={e.to}
              marker-end={e.cycle ? 'url(#arrow-bad)' : touching.has(e.from + '>' + e.to) ? 'url(#arrow-hot)' : 'url(#arrow)'} fill="none"><title>{nameOf(e.from)} blocks {nameOf(e.to)}{e.cycle ? ' (closes a cycle)' : ''}</title></path>
          {/each}
          {#each g.nodes as n (n.id)}
            <g class="node" class:sel={n.id === selected} class:missing={n.missing} class:ghost={ghost && !n.missing} class:archived={n.card?.status === 'archived'} data-node={n.id} data-status={ghost ? 'proposed' : (n.card?.status ?? 'unknown')} transform="translate({n.x} {n.y})"
              role={ghost && !n.missing ? undefined : 'button'} tabindex={ghost && !n.missing ? -1 : (n.card ? 0 : -1)} aria-disabled={ghost && !n.missing ? true : (n.missing || undefined)}
              aria-label={ghost && !n.missing ? `Proposed card ${n.card?.title ?? n.id}.` : (n.card ? `${n.card.title}, status ${n.card.status}, priority ${n.card.priority}. Press Enter to inspect.` : `Missing card ${n.id}`)}
              onclick={ghost && !n.missing ? undefined : () => n.card && selectCard(n.card.id)} onkeydown={e => { if (!(ghost && !n.missing)) nodeKey(e, n); }}>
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
    <details class="disclosure graph-list"><summary>Connectors as a list <span class="count">{g.edges.length}</span></summary>
      <div class="dbody">{#if !g.edges.length}<p class="hint">No card depends on another card.</p>{:else}<ul class="plain" aria-label="Dependencies">{#each g.edges as e (e.from + '>' + e.to)}<li class="ev"><span class="truncate">{nameOf(e.from)}</span><span class="faint">blocks</span><span class="truncate">{nameOf(e.to)}</span>{#if e.cycle}<span class="badge" data-tone="bad"><span class="shape" aria-hidden="true"></span>cycle</span>{/if}</li>{/each}</ul>{/if}</div></details>
  {/if}
</div>
