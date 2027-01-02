<script>
  // Signed-in user in the header (M7.30): name and role chip, and a small menu with Access and Sign out. Nothing shows when nobody is
  // signed in. The menu is a native popover (top layer, so the header's backdrop filter does not clip it): Escape and a press outside
  // close it, and focus returns to the button.
  import {tick} from 'svelte';
  import {ui, signOut} from '../lib/store.svelte.js';
  let btn = $state(), pop = $state(), open = $state(false), pos = $state(''), err = $state('');
  const p = $derived(ui.auth.principal);

  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect(), w = document.documentElement.clientWidth;
    pos = `top:${Math.round(r.bottom + 4)}px;right:${Math.max(8, Math.round(w - r.right))}px`;
  }
  async function toggled(e) {
    open = e.newState === 'open';
    if (open) { place(); await tick(); pop?.querySelector('[role=menuitem]')?.focus(); }
    else if (pop?.contains(document.activeElement) || document.activeElement === document.body) btn?.focus();
  }
  $effect(() => {
    if (!open) return;
    window.addEventListener('resize', place);
    return () => window.removeEventListener('resize', place);
  });
  function access() { pop?.hidePopover(); ui.view = 'settings'; ui.cc = 'auth'; btn?.focus(); }
  async function out() {
    err = '';
    try { await signOut(); pop?.hidePopover(); } catch (e) { err = e.message; }
  }
  function key(e) {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const items = [...pop.querySelectorAll('[role=menuitem]')], i = items.indexOf(document.activeElement);
    e.preventDefault();
    if (e.key === 'Home') items[0]?.focus();
    else if (e.key === 'End') items.at(-1)?.focus();
    else items[(i + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length]?.focus();
  }
</script>

{#if p}
  <button bind:this={btn} class="user-btn" popovertarget="user-menu" aria-haspopup="menu" aria-expanded={open} aria-controls="user-menu" aria-label="Signed in as {p.name}, {p.role}. Account menu" data-user-btn>
    <span class="truncate un hide-s">{p.name}</span><span class="badge plain role-chip" data-role-chip={p.role}>{p.role}</span>
  </button>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div bind:this={pop} id="user-menu" class="user-pop" role="menu" tabindex="-1" aria-label="Account" popover="auto" style={pos} ontoggle={toggled} onkeydown={key} data-user-menu>
    <p class="up-who"><b class="wrap-any">{p.name}</b> <span class="badge plain">{p.role}</span></p>
    {#if !ui.auth.required}<p class="hint xs">Sign-in is off: roles are not enforced.</p>{/if}
    <button type="button" role="menuitem" class="btn small ghost" onclick={access}>Access settings</button>
    <button type="button" role="menuitem" class="btn small" onclick={out} data-sign-out>Sign out</button>
    {#if err}<p class="note bad slim" role="alert">{err}</p>{/if}
  </div>
{/if}
