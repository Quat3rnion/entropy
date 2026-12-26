<script>
  // A compact button that opens a small panel of controls (M7.27): the chat's session switcher in the header and the model and route picker in
  // the composer toolbar. The panel stays in the DOM while closed (hidden), so its state and messages survive. It opens on click, Enter or Space,
  // moves focus to its first control, and closes on Escape (focus returns to the button), on a press outside, and when focus leaves it.
  // fieldFirst = false focuses the first button instead, so the panel does not open the keyboard of a phone. [data-autofocus] wins over both.
  // The panel takes the focus of a press on its plain text (tabindex -1). Without it the focus went to the page, and the panel closed.
  // Combo lists and InfoNote popups are portaled outside the panel; a press in them counts as inside. No shadow; the z-index is from the scale.
  import {tick} from 'svelte';
  let {label, title = '', side = 'up', align = 'start', btnLabel = '', fieldFirst = true, children, button, open = $bindable(false), ...rest} = $props();
  const uid = 'cp-' + Math.random().toString(36).slice(2, 8);
  let btn = $state(), panel = $state(), wrap = $state();
  const inside = t => wrap?.contains(t) || !!t?.closest?.('.combo-list, .info-pop');
  // A field in a closed <details> cannot take the focus.
  const first = sel => [...(panel?.querySelectorAll(sel) ?? [])].find(e => e.checkVisibility?.() ?? true);
  async function show() { open = true; await tick(); (first('[data-autofocus]') || (fieldFirst && first('input:not([disabled])')) || first('button:not([disabled]), summary, [tabindex="0"]'))?.focus(); }
  function hide(back = true) { if (!open) return; open = false; if (back) btn?.focus(); }
  function key(e) { if (e.key === 'Escape' && open) { e.preventDefault(); e.stopPropagation(); hide(); } }
  $effect(() => {
    if (!open) return;
    const outside = e => { if (!inside(e.target)) hide(false); };
    window.addEventListener('pointerdown', outside, true);
    return () => window.removeEventListener('pointerdown', outside, true);
  });
  // Closed from outside (for example after a choice): focus must not stay in the hidden panel.
  $effect(() => { if (!open && panel?.contains(document.activeElement)) btn?.focus(); });
  function focusout(e) { if (open && e.relatedTarget && !inside(e.relatedTarget)) hide(false); }
</script>

<div class="cpop" class:open bind:this={wrap} onfocusout={focusout} onkeydown={key} role="presentation">
  <button bind:this={btn} type="button" class="cpop-btn" aria-expanded={open} aria-controls={uid} aria-haspopup="dialog" aria-label={btnLabel || undefined} {title}
    onclick={() => (open ? hide() : show())}>{@render button?.()}<span class="cpop-chev" aria-hidden="true"></span></button>
  <div bind:this={panel} id={uid} class="cpop-panel" data-side={side} data-align={align} role="dialog" tabindex="-1" aria-label={label} hidden={!open} data-chat-pop {...rest}>
    {@render children?.()}
  </div>
</div>
