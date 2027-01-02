<script>
  // Explanatory popup note (M7.25). DESIGN.md: explanations live here; errors, blocking states, empty states and outcome messages stay inline.
  // The trigger is a real button ("About <topic>") beside the control it explains. It opens after a short hover delay with a mouse, on
  // click or tap, and on Enter or Space; it closes on Escape (focus stays on the trigger), an outside press, and when focus leaves.
  // The popup is a non-interactive role=tooltip in the top layer (popover="manual"), so no stacking context or dialog clips it; it stays
  // next to the trigger in the DOM, so it is announced in order and its text is present while closed. Content must be text: no controls.
  import {tick} from 'svelte';
  import {placeNote, noteLabel} from '../lib/infonote.js';
  // M7.27: `trigger` replaces the round "i" with custom content (the context meter), `triggerLabel` then names the button.
  let {topic, children, trigger, triggerLabel = '', btnClass = '', open = $bindable(false), ...rest} = $props();
  const uid = 'in-' + Math.random().toString(36).slice(2, 8);
  const label = $derived(triggerLabel || noteLabel(topic));
  let btn = $state(), panel = $state(), pos = $state(''), pinned = false, enter, leave;
  // AI-16, CD-19, OP-20: a note that is the only content of its paragraph would be a bare "i" on its own line. Then the trigger also shows
  // its name ("About runs") as visible text, so sighted users see what it explains.
  let solo = $state(false);
  $effect(() => {
    const own = btn?.parentElement, box = own?.parentElement;
    if (trigger || !box || !['P', 'DIV', 'LI'].includes(box.tagName)) return;
    solo = ![...box.childNodes].some(n => n !== own && (n.textContent ?? '').trim());
  });
  const OPEN_DELAY = 300, CLOSE_DELAY = 150;

  function place() {
    if (!btn || !panel) return;
    const r = btn.getBoundingClientRect(), p = panel.getBoundingClientRect();
    const floor = document.querySelector('.foot')?.getBoundingClientRect().top;
    const at = placeNote(r, {width: p.width, height: p.height}, {width: document.documentElement.clientWidth, height: window.innerHeight, floor});
    pos = `top:${at.top}px;left:${at.left}px;max-height:${at.maxHeight}px`;
    panel.dataset.side = at.side;
  }
  function show(pin = false) {
    clearTimeout(enter); clearTimeout(leave);
    pinned = pinned || pin;
    if (open) return;
    open = true;
    try { panel?.showPopover?.(); } catch { /* already open */ }
    // data-open flips with the next DOM update; measure after it, so the popup has its real size.
    tick().then(() => { place(); requestAnimationFrame(place); });
  }
  function hide() {
    clearTimeout(enter); clearTimeout(leave);
    pinned = false;
    if (!open) return;
    open = false;
    try { panel?.hidePopover?.(); } catch { /* already closed */ }
  }
  // The trigger may sit in a clickable row or a <summary>: the click is its own, so it neither selects the row nor toggles the details.
  function toggle(e) { e?.stopPropagation(); if (e?.currentTarget?.closest('summary')) e.preventDefault(); if (open && pinned) hide(); else show(true); }
  function hoverIn(e) { if (e.pointerType !== 'mouse') return; clearTimeout(leave); if (!open) enter = setTimeout(() => show(false), OPEN_DELAY); }
  function hoverOut(e) { if (e.pointerType !== 'mouse') return; clearTimeout(enter); if (open && !pinned) leave = setTimeout(hide, CLOSE_DELAY); }
  function key(e) { if (e.key === 'Escape' && open) { const restore = pinned || document.activeElement === btn; e.preventDefault(); e.stopPropagation(); hide(); if (restore) btn?.focus(); } }

  $effect(() => {
    if (!open) return;
    const outside = e => { if (!btn?.contains(e.target) && !panel?.contains(e.target)) hide(); };
    const esc = e => { if (e.key === 'Escape') key(e); };
    const reflow = () => place();
    window.addEventListener('pointerdown', outside, true);
    window.addEventListener('keydown', esc, true);
    window.addEventListener('scroll', reflow, true);
    window.addEventListener('resize', reflow);
    return () => { window.removeEventListener('pointerdown', outside, true); window.removeEventListener('keydown', esc, true); window.removeEventListener('scroll', reflow, true); window.removeEventListener('resize', reflow); };
  });
  $effect(() => () => { clearTimeout(enter); clearTimeout(leave); });
</script>

<span class="info-note" data-info-note>
  <button bind:this={btn} type="button" class={trigger ? btnClass : solo ? 'info-btn solo' : 'info-btn'} aria-label={label} aria-expanded={open} aria-controls={uid} aria-describedby={open ? uid : undefined}
    data-info-trigger onclick={toggle} onpointerenter={hoverIn} onpointerleave={hoverOut} onblur={e => { if (!panel?.contains(e.relatedTarget)) hide(); }}>
    {#if trigger}{@render trigger()}{:else}<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true" focusable="false"><circle cx="8" cy="4" r="1.3" fill="currentColor"/><rect x="6.9" y="6.5" width="2.2" height="7" rx="1" fill="currentColor"/></svg>{#if solo}<span class="info-solo" data-info-solo>{label}</span>{/if}{/if}
  </button>
  <span bind:this={panel} id={uid} role="tooltip" popover="manual" class="info-pop" style={pos} data-info-pop data-open={open}
    onpointerenter={hoverIn} onpointerleave={hoverOut} {...rest}>{@render children?.()}</span>
</span>
