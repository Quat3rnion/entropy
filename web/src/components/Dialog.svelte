<script module>
  // Open dialogs, the last one on top. Escape from outside a dialog goes only to the top one.
  const stack = [];
  // The last focused control and its ancestors, kept when it is removed. A menu item that opens a dialog is often removed with its menu
  // before the dialog mounts, and focus is then on the page body.
  let lastChain = [];
  if (typeof document !== 'undefined') document.addEventListener('focusin', e => {
    if (e.target?.closest?.('dialog')) return;
    lastChain = []; for (let a = e.target; a && a !== document.body; a = a.parentElement) lastChain.push(a);
  }, true);
</script>

<script>
  // A modal dialog (native <dialog>, in the browser top layer). It traps Tab, closes on Escape and on the backdrop, and gives focus back to what opened it.
  import {tick} from 'svelte';
  import {desktop} from '../lib/desktop.svelte.js';
  import WindowControls from './WindowControls.svelte';
  let {title, onclose, children, foot, label = 'Close', variant = ''} = $props();
  let el = $state(), shown = $state(false), downOnBackdrop = false;
  const active = typeof document !== 'undefined' ? document.activeElement : null;
  // Focus on the body: use the last focused control only when it was removed (it opened this dialog), not after the operator clicked away.
  const chain = active && active !== document.body ? [] : lastChain[0] && !lastChain[0].isConnected ? lastChain : [];
  const opener = active && active !== document.body ? active : chain[0] ?? null;
  // The opener can be gone when the dialog closes (a menu item that opened it). Then focus goes to the control that opened that menu, or
  // to the first control in the nearest part of the page that is still there, never to the page body.
  const FOCUSABLE = 'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), summary, [tabindex]:not([tabindex="-1"])';
  const visibleFocus = x => (x.checkVisibility?.() ?? (x.offsetParent !== null || getComputedStyle(x).position === 'fixed')) && !x.closest('[inert], [hidden]');
  const ancestors = chain.length ? chain.slice(1) : []; if (!chain.length) for (let a = opener?.parentElement; a && a !== document.body; a = a.parentElement) ancestors.push(a);
  function giveBack() {
    if (opener?.isConnected) { opener.focus?.(); if (document.activeElement === opener) return; }
    const keep = ancestors.find(a => a.isConnected); if (!keep) return;
    const usable = x => x.offsetParent !== null && !x.closest('[inert]');
    const next = [...keep.querySelectorAll('[aria-haspopup]'), ...keep.querySelectorAll(FOCUSABLE)].find(usable);
    next?.focus();
  }
  const uid = Math.random().toString(36).slice(2, 7);
  $effect(() => {
    if (el && !el.open) el.showModal(); shown = !!el?.open;
    tick().then(() => (el?.querySelector('[data-autofocus]') ?? el?.querySelector('button:not(:disabled)'))?.focus());
    stack.push(el); window.addEventListener('keydown', pageEscape, true);
    return () => { window.removeEventListener('keydown', pageEscape, true); const i = stack.lastIndexOf(el); if (i >= 0) stack.splice(i, 1); giveBack(); };
  });
  // Escape with focus outside the dialog (on the page body, for example after the focused control was removed) closes only the top dialog.
  // The event stops here, so the page under the dialog does not also act on it (the card inspector stays open).
  function pageEscape(e) {
    if (e.key !== 'Escape' || stack.at(-1) !== el || el?.contains(e.target)) return;
    e.preventDefault(); e.stopPropagation(); onclose();
  }
  // Only a press that starts and ends on the backdrop closes the dialog. A text selection dragged out of a field ends on the backdrop too.
  function down(e) { downOnBackdrop = e.target === el; }
  function backdrop(e) { const start = downOnBackdrop; downOnBackdrop = false; if (e.target === el && start) onclose(); }
  function key(e) {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onclose(); return; }
    if (e.key !== 'Tab') return;
    const f = [...el.querySelectorAll(FOCUSABLE)].filter(visibleFocus);
    if (!f.length) return; const first = f[0], last = f[f.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); } else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  }
</script>

<!-- A native modal <dialog>: it is shown in the browser top layer, so no parent stacking context (.main isolates) can put it under the header, and no node is moved. -->
<dialog class="dialog" data-variant={variant || undefined} aria-labelledby="dlg-{uid}" bind:this={el} onkeydown={key} oncancel={e => { e.preventDefault(); onclose(); }} onpointerdown={down} onclick={backdrop}>
  <header class="dialog-head"><h2 id="dlg-{uid}">{title}</h2><button class="btn small ghost" onclick={onclose} aria-label="{label}">Close</button></header>
  <div class="dialog-body">{@render children?.()}</div>
  {#if foot}<footer class="dialog-foot">{@render foot()}</footer>{/if}
  <!-- The modal makes the page inert. In the desktop app the caption buttons stay usable above it (t_c5c14e97). -->
  {#if desktop.titleBar && shown}<WindowControls />{/if}
</dialog>
