<script>
  // Caption buttons of the desktop title bar (t_c5c14e97). They are a manual popover, so they sit in the top layer above the header,
  // sheets and popovers. A modal dialog makes the rest of the page inert, so Dialog.svelte shows its own copy after it opens.
  import {bridge, desktop} from '../lib/desktop.svelte.js';
  let {base = false} = $props();
  let el = $state();
  $effect(() => { if (el && !el.matches(':popover-open')) { try { el.showPopover?.(); } catch { /* fixed fallback below */ } } });
</script>

{#if bridge && desktop.titleBar}
<div bind:this={el} class="caption" popover="manual" role="group" aria-label="Window" data-caption data-base={base || undefined}>
  <button type="button" class="cap" aria-label="Minimize" title="Minimize" onclick={() => bridge.minimize()} data-cap="minimize">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M0 5.5h10" stroke="currentColor"/></svg>
  </button>
  <button type="button" class="cap" aria-label={desktop.maximized ? 'Restore' : 'Maximize'} title={desktop.maximized ? 'Restore' : 'Maximize'} onclick={() => bridge.toggleMaximize()} data-cap="maximize">
    {#if desktop.maximized}<svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M2.5 2.5V.5h7v7h-2M.5 2.5h7v7h-7z" fill="none" stroke="currentColor"/></svg>
    {:else}<svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><rect x=".5" y=".5" width="9" height="9" fill="none" stroke="currentColor"/></svg>{/if}
  </button>
  <button type="button" class="cap close" aria-label="Close" title="Close" onclick={() => bridge.close()} data-cap="close">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M.5.5l9 9M9.5.5l-9 9" stroke="currentColor"/></svg>
  </button>
</div>
{/if}
