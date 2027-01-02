<script>
  // Two-step button for actions that cannot be undone. While armed, a status line says what the next press does (SH-14).
  let {label, confirmLabel = 'Confirm', onconfirm, disabled = false, danger = true, small = false} = $props();
  let armed = $state(false), said = $state(''), timer;
  const uid = 'cf-' + Math.random().toString(36).slice(2, 8);
  function disarm(why) { if (!armed) return; armed = false; said = why; }
  function click() {
    if (!armed) { armed = true; said = `Press ${confirmLabel} again to confirm, Escape to cancel, or wait 8 seconds.`; clearTimeout(timer); timer = setTimeout(() => disarm(`${label}: not confirmed.`), 8000); return; }
    clearTimeout(timer); armed = false; said = ''; onconfirm();
  }
  function key(e) {
    if (e.key === 'Escape' && armed) { e.preventDefault(); e.stopPropagation(); clearTimeout(timer); disarm(`${label}: cancelled.`); }
  }
  $effect(() => () => clearTimeout(timer));
</script>

<button type="button" class="btn" class:danger={danger} class:armed class:small {disabled} onclick={click} onkeydown={key} onblur={() => { clearTimeout(timer); disarm(`${label}: not confirmed.`); }}
  aria-describedby={armed ? uid : undefined}>
  {armed ? confirmLabel : label}
</button><span class="sr" id={uid} role="status">{said}</span>
