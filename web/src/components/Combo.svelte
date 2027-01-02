<script>
  // Searchable select (ARIA combobox with a listbox). The operator can type to filter the loaded
  // options and can choose only one of them. Typed text is never a value: on blur it is dropped.
  // With no options the control is disabled and the reason is shown as text, never a manual field.
  import {filterOptions} from '../lib/format.js';

  // The list is moved to <body> and placed with position:fixed. The sticky header uses
  // backdrop-filter, which makes it a stacking context and the containing block of fixed
  // descendants, so a list left inside it was painted under the job strip and mispositioned.
  function portal(node) {
    (node.closest('dialog') ?? document.body).appendChild(node);
    return {destroy() { node.remove(); }};
  }
  let {
    options = [], value = $bindable(''), values = $bindable([]), multiple = false,
    label, hideLabel = false, placeholder = 'Type to search', empty = 'Nothing to choose from.', error = '', loading = false,
    disabled = false, onchange, onquery, sheet = false, hint = '', clearable = false, fallback = '',
    inputId, filter = $bindable()
  } = $props();
  const uid = 'cb-' + Math.random().toString(36).slice(2, 8);
  let open = $state(false), q = $state(''), active = $state(0), input = $state(), root = $state(), listEl = $state(), remote = $state(null), pos = $state(''), timer;
  const byValue = $derived(new Map(options.map(o => [o.value, o])));
  const chosen = $derived(multiple ? values : value ? [value] : []);
  const selectedLabel = $derived(!multiple && value ? (byValue.get(value)?.label ?? fallback) : '');
  const matches = $derived.by(() => {
    const local = filterOptions(options, filter ?? q);
    if (!remote || !q.trim()) return local;
    const ids = new Set(remote);
    return options.filter(o => ids.has(o.value) || local.includes(o));
  });
  const none = $derived(!loading && !error && options.length === 0);
  const reason = $derived(error ? `Could not load: ${error}` : loading ? 'Loading...' : none ? empty : '');

  const fieldBox = () => root?.querySelector('.combo-box')?.getBoundingClientRect();
  // The part of the layout viewport that is visible. A soft keyboard makes the visual viewport shorter and can move it.
  function seen() { const v = window.visualViewport; return v ? {top: v.offsetTop, bottom: v.offsetTop + v.height} : {top: 0, bottom: window.innerHeight}; }
  function place() {
    const box = fieldBox(); if (!box) return;
    const vw = window.innerWidth, vh = window.innerHeight, gap = 4, margin = 8, view = seen();
    const width = Math.min(Math.max(box.width, sheet ? 288 : 0), vw - 2 * margin);
    const left = Math.max(margin, Math.min(box.left, vw - width - margin));
    // Keep clear of the health footer: it is a sticky layer the list must not cover.
    const floor = Math.min(view.bottom, document.querySelector('.foot')?.getBoundingClientRect().top ?? view.bottom);
    const below = floor - box.bottom - gap - margin, above = box.top - view.top - gap - margin;
    const flip = below < 180 && above > below, room = Math.max(96, Math.min(280, flip ? above : below));
    pos = `left:${left}px;width:${width}px;max-height:${room}px;` + (flip ? `bottom:${vh - box.top + gap}px;` : `top:${box.bottom + gap}px;`);
  }
  let openWidth = 0, away = $state(false);
  function show() { if (disabled || options.length === 0) return; place(); openWidth = window.innerWidth; open = true; q = ''; remote = null; active = Math.max(0, matches.findIndex(o => chosen.includes(o.value))); }
  // The list is fixed, so it follows its field. A soft keyboard opening changes only the viewport height, and the browser then scrolls
  // the focused field into view, in steps. The list stays open and is placed again; while the field is out of the visible area the
  // list is hidden, not closed. The list closes when the operator scrolls (wheel or touch outside the list and the field), presses
  // outside, leaves the field, or the width changes (rotation, window resize).
  $effect(() => {
    if (!open) { away = false; return; }
    const outside = e => { if (!root?.contains(e.target) && !listEl?.contains(e.target)) hide(); };
    // Shortly after the viewport height changed (a keyboard opens or closes), the browser can still be bringing the field into view:
    // a field out of view then only hides the list. Otherwise a field that is out of the page or covered (under the sticky header)
    // closes the list.
    let settle = 0, recheck;
    const covered = box => {
      const x = box.left + Math.min(24, box.width / 2), y = box.top + box.height / 2;
      if (y < 0 || y > window.innerHeight) return true;
      const top = document.elementFromPoint(x, y); return !top || !(root?.contains(top) || listEl?.contains(top));
    };
    const follow = () => {
      const box = fieldBox(), view = seen();
      if (!box) { hide(); return; }
      const out = box.bottom <= view.top || box.top >= view.bottom || covered(box);
      if (out && performance.now() > settle) { hide(); return; }
      away = out; if (!away) place();
    };
    const scrolled = e => { if (!listEl?.contains(e.target)) follow(); };
    const heightChanged = () => { settle = performance.now() + 700; clearTimeout(recheck); recheck = setTimeout(follow, 750); follow(); };
    const resized = () => { if (window.innerWidth !== openWidth) hide(); else heightChanged(); };
    const gesture = e => { if (!listEl?.contains(e.target) && !root?.contains(e.target)) hide(); };
    const vv = window.visualViewport;
    window.addEventListener('pointerdown', outside, true);
    window.addEventListener('scroll', scrolled, true);
    window.addEventListener('resize', resized);
    window.addEventListener('wheel', gesture, {capture: true, passive: true});
    window.addEventListener('touchmove', gesture, {capture: true, passive: true});
    vv?.addEventListener('resize', heightChanged); vv?.addEventListener('scroll', follow);
    return () => {
      clearTimeout(recheck);
      window.removeEventListener('pointerdown', outside, true); window.removeEventListener('scroll', scrolled, true); window.removeEventListener('resize', resized);
      window.removeEventListener('wheel', gesture, {capture: true}); window.removeEventListener('touchmove', gesture, {capture: true});
      vv?.removeEventListener('resize', heightChanged); vv?.removeEventListener('scroll', follow);
    };
  });
  function hide() { open = false; q = ''; remote = null; clearTimeout(timer); }
  function pick(o) {
    if (!byValue.has(o.value)) return; // only loaded options can be chosen
    if (multiple) { values = values.includes(o.value) ? values.filter(v => v !== o.value) : [...values, o.value]; q = ''; input?.focus(); }
    else { value = o.value; hide(); }
    onchange?.(multiple ? values : value);
  }
  function clear() { if (multiple) values = []; else value = ''; onchange?.(multiple ? values : ''); }
  function typed() {
    if (!open) { place(); openWidth = window.innerWidth; }
    open = true; active = 0; clearTimeout(timer);
    if (onquery && q.trim()) timer = setTimeout(async () => { const t = q; try { const ids = await onquery(t); if (t === q) remote = ids; } catch { remote = null; } }, 250);
    else remote = null;
  }
  function key(e) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault(); if (!open) { show(); return; }
      active = Math.max(0, Math.min(matches.length - 1, active + (e.key === 'ArrowDown' ? 1 : -1)));
      document.getElementById(`${uid}-o${active}`)?.scrollIntoView({block: 'nearest'});
    } else if (open && (e.key === 'Home' || e.key === 'End')) {
      e.preventDefault();
      active = e.key === 'Home' ? 0 : Math.max(0, matches.length - 1);
      document.getElementById(`${uid}-o${active}`)?.scrollIntoView({block: 'nearest'});
    } else if (e.key === 'Enter') {
      if (open) { e.preventDefault(); const o = matches[active]; if (o) pick(o); }
    } else if (e.key === 'Escape') {
      if (open) { e.preventDefault(); e.stopPropagation(); hide(); }
    } else if (e.key === 'Backspace' && multiple && !q && values.length) {
      values = values.slice(0, -1); onchange?.(values);
    } else if (e.key === 'Tab') hide();
  }
  function focusout(e) { if (!root?.contains(e.relatedTarget)) hide(); }
</script>

<div class="combo" class:sheet bind:this={root} onfocusout={focusout}>
  <label class="field" for={inputId ?? uid}>
    <span class:sr={hideLabel}>{label}</span>
  </label>
  {#if multiple && chosen.length}
    <ul class="chips-sel plain" aria-label="Selected {label}">
      {#each chosen as v (v)}
        <li class="chip-sel"><span class="truncate" title={byValue.get(v)?.label ?? v}>{byValue.get(v)?.label ?? fallback}</span>
          <button type="button" class="x" aria-label="Remove {byValue.get(v)?.label ?? v}" onclick={() => { values = values.filter(x => x !== v); onchange?.(values); }}>x</button></li>
      {/each}
    </ul>
  {/if}
  <div class="combo-box">
    <input bind:this={input} id={inputId ?? uid} type={filter === undefined ? 'text' : 'search'} role="combobox" autocomplete="off" spellcheck="false" aria-autocomplete="list" aria-haspopup="listbox"
      aria-expanded={open} aria-controls={open ? `${uid}-l` : undefined} aria-activedescendant={open && matches[active] ? `${uid}-o${active}` : undefined}
      aria-describedby={reason || hint ? `${uid}-h` : undefined}
      disabled={disabled || (filter === undefined && (loading || options.length === 0))} placeholder={open ? (selectedLabel || placeholder) : placeholder} title={selectedLabel || undefined}
      value={filter ?? (open ? q : selectedLabel)} oninput={e => { q = e.currentTarget.value; if (filter !== undefined) filter = q; if (options.length) typed(); }} onfocus={show} onclick={() => { if (!open) show(); }} onkeydown={key}>
    <span class="combo-caret" aria-hidden="true"></span>
    {#if clearable && chosen.length && !multiple}<button type="button" class="clear" aria-label="Clear {label}" onclick={clear}>x</button>{/if}
  </div>
  {#if open && options.length}
    <ul class="combo-list" use:portal bind:this={listEl} style={pos + (away ? 'visibility:hidden;' : '')} id="{uid}-l" role="listbox" aria-label={label} aria-multiselectable={multiple || undefined}>
      {#each matches as o, i (o.value)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li id="{uid}-o{i}" role="option" aria-selected={chosen.includes(o.value)} class:on={i === active} class:sel={chosen.includes(o.value)}
          onmousedown={e => e.preventDefault()} onclick={() => pick(o)} onmousemove={() => (active = i)}>
          {#if o.swatches}<span class="o-sw" aria-hidden="true">{#each o.swatches as c, j (j)}<i style:background={c}></i>{/each}</span>{/if}{#if o.provider && o.model}<span class="o-l o-model">{o.model}<span class="o-provider">{` \u00b7 ${o.provider}`}</span></span>{:else}<span class="o-l truncate">{o.label}</span>{/if}{#if o.sub}<span class="o-s truncate">{o.sub}</span>{/if}
        </li>
      {:else}<li class="none" role="option" aria-selected="false" aria-disabled="true">No loaded option matches "{filter ?? q}". {options.length} loaded.</li>{/each}
    </ul>
  {/if}
  <p class="sr" role="status">{open && options.length ? `${matches.length} of ${options.length} options` : ''}</p>
  {#if reason || hint}<p id="{uid}-h" class="hint" class:bad-t={!!error}>{reason || hint}</p>{/if}
</div>
