<script>
  // SVG map of memory entries (nodes) and typed links (arrowed edges coloured and dashed by kind). The layout is deterministic (lib/memory.js layoutGraph).
  // One node is a tab stop (roving tabindex): arrow keys move to the nearest node in that direction, Home and End to the first and last, Enter or Space opens it,
  // Escape closes it. A glyph (F P R D E O C) names the kind and the outline tells the status, so colour is never the only signal.
  import {layoutGraph, edgeCurves, edgeGeometry, nodeRadius, nearestInDirection, entryLabel, orderedIds, linkKey, LINK_KINDS, LINK_INFO} from '../lib/memory.js';
  let {nodes = [], edges = [], selected = '', hl = null, hlEdges = null, zoom = 1, onselect, onclose, label = 'Memory map'} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let focusId = $state(''), svg = $state();
  const lay = $derived(layoutGraph(nodes, edges));
  const curves = $derived(edgeCurves(edges));
  const byId = $derived(new Map(nodes.map(n => [n.id, n])));
  const ids = $derived(orderedIds(nodes));
  const stop = $derived(ids.includes(focusId) ? focusId : ids.includes(selected) ? selected : (ids[0] ?? ''));
  const glyph = n => String(n.kind ?? '?')[0].toUpperCase();
  const touching = $derived(selected ? new Set(edges.filter(e => e.from === selected || e.to === selected).map(linkKey)) : new Set());
  const dim = $derived(!!hl && hl.size > 0);

  function geo(e) {
    const a = byId.get(e.from), b = byId.get(e.to), pa = lay.pos[e.from], pb = lay.pos[e.to]; if (!a || !b || !pa || !pb) return null;
    return edgeGeometry(pa, pb, nodeRadius(a), nodeRadius(b), curves.get(linkKey(e)) ?? 0);
  }
  const lines = $derived(edges.map(e => ({e, g: geo(e)})).filter(x => x.g));
  async function go(id) { if (!id) return; focusId = id; await Promise.resolve(); svg?.querySelector(`[data-node="${CSS.escape(id)}"]`)?.focus(); }
  function key(e, id) {
    const dirs = {ArrowRight: 'right', ArrowLeft: 'left', ArrowDown: 'down', ArrowUp: 'up'};
    if (e.key in dirs) { e.preventDefault(); go(nearestInDirection(lay.pos, id, dirs[e.key])); }
    else if (e.key === 'Home') { e.preventDefault(); go(ids[0]); } else if (e.key === 'End') { e.preventDefault(); go(ids[ids.length - 1]); }
    else if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onselect?.(id); }
    else if (e.key === 'Escape' && selected) { e.preventDefault(); e.stopPropagation(); onclose?.(); }
  }
  const aria = (n, c) => `${n.title}. ${n.kind}, ${n.status}${n.pinned ? ', pinned' : ''}. ${c} ${c === 1 ? 'link' : 'links'}.`;
  const degree = $derived.by(() => { const m = new Map(); for (const e of edges) { m.set(e.from, (m.get(e.from) ?? 0) + 1); m.set(e.to, (m.get(e.to) ?? 0) + 1); } return m; });
</script>

<div class="mem-scroll" data-map-scroll>
  <svg bind:this={svg} class="mem-svg" role="group" aria-label="{label}: {nodes.length} {nodes.length === 1 ? 'entry' : 'entries'}, {edges.length} {edges.length === 1 ? 'link' : 'links'}" viewBox="0 0 {lay.width} {lay.height}"
    width={Math.round(lay.width * zoom)} height={Math.round(lay.height * zoom)} data-width={lay.width} data-height={lay.height} data-zoom={zoom}>
    <defs>
      {#each LINK_KINDS as k (k)}
        <marker id="mk-{uid}-{k}" class="mk mk-{k}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse" markerUnits="userSpaceOnUse"><path d="M0 0 L10 5 L0 10 z" /></marker>
      {/each}
    </defs>
    <g class="edges" aria-hidden="true">
      {#each lines as {e, g} (linkKey(e))}
        {@const on = touching.has(linkKey(e)) || (hlEdges?.has(linkKey(e)) ?? false)}
        <g class="edge e-{e.kind}" class:on class:dim={dim && !(hlEdges?.has(linkKey(e)))} data-edge={e.kind} data-from={e.from} data-to={e.to}>
          <path d={g.d} fill="none" stroke-dasharray={LINK_INFO[e.kind]?.dash || undefined} stroke-width={0.8 + (e.weight ?? 0.5) * 1.8 + (on ? 1 : 0)} marker-end="url(#mk-{uid}-{e.kind})" />
          <title>{byId.get(e.from)?.title} {LINK_INFO[e.kind]?.label ?? e.kind} {byId.get(e.to)?.title}, weight {e.weight}{e.note ? ': ' + e.note : ''}</title>
        </g>
      {/each}
    </g>
    <g class="nodes">
      {#each nodes as n (n.id)}
        {@const p = lay.pos[n.id]}{@const r = nodeRadius(n)}{@const c = degree.get(n.id) ?? 0}
        {#if p}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <g class="node s-{n.status}" class:sel={selected === n.id} class:hl={hl?.has(n.id)} class:dim={dim && !hl?.has(n.id)} transform="translate({p.x} {p.y})" role="button" tabindex={stop === n.id ? 0 : -1}
            aria-pressed={selected === n.id} aria-label={aria(n, c)} data-node={n.id} data-title={n.title} data-kind={n.kind} data-status={n.status}
            onclick={() => onselect?.(n.id)} onkeydown={e => key(e, n.id)} onfocus={() => (focusId = n.id)}>
            <circle class="ring" r={r + 6} />
            <circle class="shape" {r} />
            {#if n.pinned}<circle class="pin" cx={r * 0.72} cy={-r * 0.72} r="3.5" />{/if}
            <text class="glyph" text-anchor="middle" dominant-baseline="central" aria-hidden="true">{glyph(n)}</text>
            <text class="lbl" y={r + 14} text-anchor="middle" aria-hidden="true">{entryLabel(n)}</text>
          </g>
        {/if}
      {/each}
    </g>
  </svg>
</div>
