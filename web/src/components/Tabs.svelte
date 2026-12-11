<script>
  import {overflowing} from '../lib/overflow.js';
  // Segmented tab list with roving tabindex. The parent renders the matching tabpanel.
  let {tabs, value = $bindable(), label, idPrefix = 'tab', onchange} = $props();
  function move(e, i) {
    const keys = {ArrowRight: 1, ArrowLeft: -1, Home: 'first', End: 'last'};
    if (!(e.key in keys)) return;
    e.preventDefault();
    const n = tabs.length;
    const next = keys[e.key] === 'first' ? 0 : keys[e.key] === 'last' ? n - 1 : (i + keys[e.key] + n) % n;
    value = tabs[next].id; onchange?.(value);
    queueMicrotask(() => document.getElementById(`${idPrefix}-${tabs[next].id}`)?.focus());
  }
  // A tab list wider than its box scrolls (style.css gives .seg.scroll an edge shadow as the cue). Keep the selected tab in view.
  let list = $state();
  $effect(() => { const id = value; const b = list?.querySelector(`[role=tab][aria-selected=true]`); if (!id || !b || list.scrollWidth <= list.clientWidth) return;
    // Scroll the list only, never the page (scrollIntoView would also move the page vertically).
    const lr = list.getBoundingClientRect(), br = b.getBoundingClientRect();
    if (br.left < lr.left) list.scrollLeft -= lr.left - br.left + 16; else if (br.right > lr.right) list.scrollLeft += br.right - lr.right + 16;
  });
</script>

<div class="seg scroll" role="tablist" aria-label={label} bind:this={list} use:overflowing>
  {#each tabs as t, i (t.id)}
    <button role="tab" id="{idPrefix}-{t.id}" aria-selected={value === t.id} aria-controls="{idPrefix}-panel"
      tabindex={value === t.id ? 0 : -1} class:on={value === t.id}
      onclick={() => { value = t.id; onchange?.(value); }} onkeydown={e => move(e, i)}>
      {t.label}{#if t.count !== undefined && t.count !== null}<span class="count">{t.count}</span>{/if}
    </button>
  {/each}
</div>
