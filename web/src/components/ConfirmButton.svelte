<script>
  // Two-step button for actions that cannot be undone.
  let {label, confirmLabel = 'Confirm', onconfirm, disabled = false, danger = true, small = false} = $props();
  let armed = $state(false), timer;
  function click() {
    if (!armed) { armed = true; clearTimeout(timer); timer = setTimeout(() => (armed = false), 5000); return; }
    clearTimeout(timer); armed = false; onconfirm();
  }
</script>

<button type="button" class="btn" class:danger={danger} class:armed class:small {disabled} onclick={click} onblur={() => (armed = false)}>
  {armed ? confirmLabel : label}
</button>
