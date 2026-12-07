<script>
  // A modal dialog (native <dialog>, in the browser top layer). It traps Tab, closes on Escape and on the backdrop, and gives focus back to what opened it.
  import {tick} from 'svelte';
  import {desktop} from '../lib/desktop.svelte.js';
  import WindowControls from './WindowControls.svelte';
  let {title, onclose, children, foot, label = 'Close', variant = ''} = $props();
  let el = $state(), shown = $state(false);
  const opener = typeof document !== 'undefined' ? document.activeElement : null;
  const uid = Math.random().toString(36).slice(2, 7);
  $effect(() => { if (el && !el.open) el.showModal(); shown = !!el?.open; tick().then(() => (el?.querySelector('[data-autofocus]') ?? el?.querySelector('button:not(:disabled)'))?.focus()); return () => opener?.focus?.(); });
  function key(e) {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onclose(); return; }
    if (e.key !== 'Tab') return;
    const f = [...el.querySelectorAll('button:not(:disabled), [href], input, select, textarea, [tabindex="0"]')].filter(x => x.offsetParent !== null);
    if (!f.length) return; const first = f[0], last = f[f.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); } else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  }
</script>

<!-- A native modal <dialog>: it is shown in the browser top layer, so no parent stacking context (.main isolates) can put it under the header, and no node is moved. -->
<dialog class="dialog" data-variant={variant || undefined} aria-labelledby="dlg-{uid}" bind:this={el} onkeydown={key} oncancel={e => { e.preventDefault(); onclose(); }} onclick={e => { if (e.target === el) onclose(); }}>
  <header class="dialog-head"><h2 id="dlg-{uid}">{title}</h2><button class="btn small ghost" onclick={onclose} aria-label="{label}">Close</button></header>
  <div class="dialog-body">{@render children?.()}</div>
  {#if foot}<footer class="dialog-foot">{@render foot()}</footer>{/if}
  <!-- The modal makes the page inert. In the desktop app the caption buttons stay usable above it (t_c5c14e97). -->
  {#if desktop.titleBar && shown}<WindowControls />{/if}
</dialog>
