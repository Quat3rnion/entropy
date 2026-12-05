<script>
  let {area, conversation, controls} = $props();
  let min = $state(0), max = $state(0), value = $state(0), drag = $state(null);
  const help = 'Drag or use the Up and Down arrows. Use Home or End for the limits. Press Enter or double-click to reset.';

  $effect(() => {
    if (!area || !conversation) return;
    const wrap = conversation.parentElement, panel = wrap.parentElement;
    function measure() {
      const floor = Math.round(parseFloat(getComputedStyle(area).minHeight));
      // Reserve the transcript minimum and the actual height of the header,
      // toolbars, attachments and notices (including wrapped controls).
      const chrome = panel.offsetHeight - conversation.offsetHeight - area.offsetHeight;
      const limit = Math.max(floor, Math.floor(parseFloat(getComputedStyle(panel).minHeight) - chrome - parseFloat(getComputedStyle(wrap).minHeight)));
      if (area.style.height && area.offsetHeight > limit) area.style.height = `${limit}px`;
      value = area.offsetHeight;
      min = floor;
      max = Math.max(limit, area.offsetHeight);
    }
    let frame;
    const schedule = () => { cancelAnimationFrame(frame); frame = requestAnimationFrame(measure); };
    const observer = new ResizeObserver(schedule);
    window.addEventListener('resize', schedule);
    for (const el of [panel, conversation, area, area.form]) observer.observe(el);
    measure();
    return () => { observer.disconnect(); window.removeEventListener('resize', schedule); cancelAnimationFrame(frame); };
  });
  function resize(size) {
    area.style.height = size === null ? '' : `${Math.max(min, Math.min(max, Math.round(size)))}px`;
    value = area.offsetHeight;
  }
  function start(e) {
    if (drag || !e.isPrimary || e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    drag = {id: e.pointerId, y: e.clientY, height: area.offsetHeight};
  }
  function key(e) {
    const step = parseFloat(getComputedStyle(area).lineHeight);
    if (e.key === 'ArrowUp') resize(value + Math.round(step));
    else if (e.key === 'ArrowDown') resize(value - Math.round(step));
    else if (e.key === 'Home') resize(min);
    else if (e.key === 'End') resize(max);
    else if (e.key === 'Enter') resize(null);
    else return;
    e.preventDefault();
  }
</script>

<span class="sr" id="{controls}-resize-help">{help}</span>
<!-- A focusable ARIA separator is a keyboard-operated range widget. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div role="separator" tabindex="0" aria-orientation="horizontal" aria-label="Message input height" aria-controls={controls}
  aria-valuemin={min} aria-valuemax={max} aria-valuenow={value} aria-valuetext="{value} pixels" aria-describedby="{controls}-resize-help" title={help}
  class:dragging={!!drag} onkeydown={key} ondblclick={() => resize(null)} onpointerdown={start}
  onpointermove={e => { if (e.pointerId === drag?.id) resize(drag.height + drag.y - e.clientY); }}
  onlostpointercapture={e => { if (e.pointerId === drag?.id) drag = null; }}></div>

<style>
  [role='separator'] { display: grid; place-items: center; flex: none; height: var(--s-5); border-top: 1px solid var(--line); background: var(--surface); cursor: row-resize; touch-action: none; user-select: none; }
  @media (max-width: 760px) { [role='separator'] { margin-bottom: var(--s-3); } }
  [role='separator']::after { content: ''; width: var(--s-6); height: var(--s-1); border-radius: var(--r-pill); background: var(--line-strong); }
  [role='separator']:is(:hover, :focus-visible, .dragging)::after { background: var(--accent); }
  [role='separator']:focus-visible { outline: none; }
  [role='separator']:focus-visible::after { outline: 2px solid var(--focus); outline-offset: var(--s-1); }
</style>
