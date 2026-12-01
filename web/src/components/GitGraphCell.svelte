<script>
  // The graph cell of one timeline row. Lanes come from layoutGraph(); the node sits NODE px below the row top, so rows of any height line up:
  // the upper SVG has a fixed height and the lower one stretches to the row bottom (non-scaling strokes keep the line width).
  let {row, lanes = 1, clipped = false} = $props();
  const W = 12, NODE = 15, R = 4;
  const x = i => Math.min(i, lanes - 1) * W + W / 2;
  const width = $derived(lanes * W);
</script>

<span class="gg" style="width:{width}px" aria-hidden="true">
  <svg class="gg-top" width={width} height={NODE} viewBox="0 0 {width} {NODE}" preserveAspectRatio="none">
    {#each row.top as [a, b] (a + '-' + b)}<line x1={x(a)} y1="0" x2={x(b)} y2={NODE} />{/each}
  </svg>
  <svg class="gg-bot" width={width} viewBox="0 0 {width} 100" preserveAspectRatio="none">
    {#each row.bottom as [a, b] (a + '-' + b)}<line x1={x(a)} y1="0" x2={x(b)} y2="100" vector-effect="non-scaling-stroke" />{/each}
  </svg>
  <span class="gg-node" class:merge={row.merge} class:root={row.root} class:far={clipped && row.col >= lanes} style="left:{x(row.col) - R}px;top:{NODE - R}px"></span>
</span>
