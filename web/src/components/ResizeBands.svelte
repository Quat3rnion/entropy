<script>
  // Invisible resize bands at the window edges of the desktop app (t_c5c14e97). They are a few pixels wide and the right and bottom
  // bands move inside a classic page scrollbar, so the scrollbar stays usable. Not shown while the window is maximized.
  import {bridge, desktop} from '../lib/desktop.svelte.js';
  import {EDGES, resizePress} from '../lib/desktop.js';
  let sb = $state({x: 0, y: 0});
  $effect(() => {
    const set = () => { const d = document.documentElement; sb = {x: Math.max(0, innerWidth - d.clientWidth), y: Math.max(0, innerHeight - d.clientHeight)}; };
    set(); addEventListener('resize', set); const ro = new ResizeObserver(set); ro.observe(document.body);
    return () => { removeEventListener('resize', set); ro.disconnect(); };
  });
</script>

{#if bridge && desktop.titleBar && !desktop.maximized}
<div class="resize-bands" style="--sb-x: {sb.x}px; --sb-y: {sb.y}px" aria-hidden="true" data-resize-bands>
  {#each EDGES as edge (edge)}<!-- svelte-ignore a11y_no_static_element_interactions --><div class="rb" data-edge={edge} onmousedown={e => resizePress(bridge, edge, e, desktop.maximized)}></div>{/each}
</div>
{/if}
