<script>
  import {tick} from 'svelte';
  import {ui} from '../lib/store.svelte.js';
  import {VIEW_LOADERS} from '../lib/lazyView.js';
  import LazyView from './LazyView.svelte';
  import ViewIcon from './ViewIcon.svelte';

  let {drawerOpen} = $props();
  const full = $derived(ui.view === 'chat');
  // Ordinary page visits keep Chat's existing leave/restore behavior. Only an
  // explicit mini chat stays mounted when hidden or on a different page.
  let pinned = $state(false), collapsed = $state(false);
  let previous = 'board', launcher = $state(), panel = $state();
  $effect(() => { if (!full) previous = ui.view; });

  async function open() {
    if (full) ui.view = previous;
    if (full) return;
    pinned = true;
    collapsed = false;
    await tick();
    panel?.focus();
  }
  async function collapse() {
    collapsed = true;
    await tick();
    launcher?.focus();
  }
  async function expand() {
    ui.view = 'chat';
    if (!full) return;
    await tick();
    panel?.focus();
  }
  function miniKey(e) {
    if (e.key === 'Escape' && !full && !collapsed && !e.defaultPrevented && !e.target?.closest?.('dialog, [role=dialog], [popover]')) {
      e.preventDefault();
      collapse();
    }
  }
</script>

{#if !full && ui.project && (!pinned || collapsed)}
  <button type="button" class="btn primary chat-launcher" class:beside={drawerOpen}
    bind:this={launcher} aria-label="Open mini chat" title="Open mini chat" onclick={open}>
    <ViewIcon name="chat" /> Chat
  </button>
{/if}
{#if full || pinned}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div class:mini={!full} class:beside={drawerOpen} hidden={!full && collapsed}
    bind:this={panel} tabindex="-1" role="region" aria-label={full ? 'Full chat' : 'Mini chat'} onkeydown={miniKey}>
    <LazyView load={VIEW_LOADERS.chat} label="Chat" mini={!full} onminimize={open} onexpand={expand} oncollapse={collapse} />
  </div>
{/if}

<style>
  .chat-launcher, .mini {
    position: fixed; z-index: var(--z-side);
    right: var(--s-3); bottom: calc(var(--foot-h) + var(--s-3));
  }
  .chat-launcher { border-radius: var(--r-pill); }
  :global(.main):has(.chat-launcher) { padding-bottom: calc(var(--s-4) + 52px); }
  @media (max-width: 760px) {
    .chat-launcher { display: none; }
    :global(.main):has(.chat-launcher) { padding-bottom: var(--s-3); }
  }
  .mini {
    width: min(30rem, 100vw - 2 * var(--s-3));
    height: min(38rem, 100dvh - var(--chrome-h) - var(--foot-h) - 2 * var(--s-3));
    overflow: auto; overscroll-behavior: contain;
    background: var(--surface); border: 1px solid var(--line-strong); border-radius: var(--r-card);
  }
  .mini :global(.chat-page) { min-height: 100%; }
  .mini :global(.console) { flex: 1; min-height: 0; border: none; }
  .mini :global(.console > .chat-wrap) { min-height: 5rem; }
  .mini :global(.console .c-head > .cpop) { min-width: 0; max-width: 100%; }
  .mini :global(.chat-welcome) { grid-template-columns: minmax(0, 1fr); }
  .mini :global(.chat-welcome img) { display: none; }
  @media (min-width: 1181px) {
    .beside { right: calc(var(--drawer-w) + var(--s-3)); }
  }
  @media (761px <= width <= 1180px) {
    /* Leave room for the floating inspector. On smaller tablets the
       remaining space also contains the rail, which is above main. */
    :global(.main):has(.beside:not([hidden])) { z-index: var(--z-side); }
    .beside {
      right: calc(var(--drawer-w-floating) + var(--s-3));
      max-width: calc(100vw - var(--drawer-w-floating) - 2 * var(--s-3));
    }
  }
</style>
