<script module>
  // One read per scope and page load, shared by the tool and MCP fields.
  import {api} from '../lib/api.js';
  const cache = new Map();
  function read(path) {
    if (!cache.has(path)) cache.set(path, api(path).catch(e => { cache.delete(path); throw e; }));
    return cache.get(path);
  }
  // Retry in one picker reads the list again for every picker in that scope.
  const listeners = new Set();
  function reread(path) { cache.delete(path); listeners.forEach(fn => fn(path)); }
</script>

<script>
  // Rule and allowlist picker (M7.40): an editable ARIA combobox. The list shows the tools the controller reports, grouped by source,
  // and filters as you type. The typed text is the value (a rule pattern can name tools that are not listed yet); the first entry,
  // "Use pattern ...", keeps it and says what it matches now. The matching mirrors the controller (lib/toolcatalog.js).
  // With `multiple`, Enter adds the active entry as a chip (an allowlist); typed text without Enter is reported through `pending` and the page saves it too.
  import {untrack} from 'svelte';
  import {catalogueOptions, matchSummary, pickerMatches, customEntry, splitNames} from '../lib/toolcatalog.js';
  import {ui} from '../lib/store.svelte.js';

  function portal(node) {
    (node.closest('dialog:is([data-variant="best-of"], [data-variant="agent-editor"])') ?? document.body).appendChild(node);
    return {destroy() { node.remove(); }};
  }
  let {
    label, note = '', value = $bindable(), values = $bindable([]), multiple = false, source = 'tools', mode = 'glob', serverPattern = '', project = '', profile = '',
    placeholder = '', readonly = false, disabled = false, invalid = false, summaryId = '', summary = $bindable(), pending = $bindable([]), quiet = false, class: cls = '', onchange
  } = $props();
  const uid = 'rp-' + Math.random().toString(36).slice(2, 8);
  const NOUN = {tools: 'known tools', 'mcp-servers': 'known MCP servers', 'mcp-tools': 'known MCP tools'};
  const noun = $derived(NOUN[source] ?? 'known tools');
  const path = $derived.by(() => {
    const scope = project || ui.project;
    const params = new URLSearchParams();
    if (scope) params.set('project', scope);
    if (scope && profile) params.set('profile', profile);
    return '/tools/catalogue' + (params.size ? `?${params}` : '');
  });
  let data = $state(null), loadErr = $state(null), open = $state(false), q = $state(''), active = $state(0), root = $state(), listEl = $state(), pos = $state(''), input = $state();

  async function load(request, current) {
    loadErr = null;
    data = null;
    try { const rows = await read(request); if (current()) data = rows; }
    catch (e) { if (current()) loadErr = e; }
  }
  $effect(() => {
    const request = path;
    let generation = 0;
    const fn = key => {
      if (key !== request) return;
      const readId = ++generation;
      load(request, () => readId === generation);
    };
    fn(request);
    listeners.add(fn);
    return () => { generation++; listeners.delete(fn); };
  });
  const retry = () => reread(path);

  const options = $derived(catalogueOptions(data, source, serverPattern, mode));
  const names = $derived(options.map(o => o.value));
  const text = $derived(multiple ? q : (value ?? ''));
  const custom = $derived(customEntry(text, names, mode, noun));
  const filtered = $derived(pickerMatches(options, text, mode));
  // A pattern field offers the typed text first. A name field (allowlist, probe) offers the known names first: a name must be exact.
  const entries = $derived(!custom ? filtered : mode === 'exact' ? [...filtered, custom] : [custom, ...filtered]);
  const absent = $derived(loadErr?.status === 404);
  const loading = $derived(!data && !loadErr);

  // The line under the field: what the value matches, or why it cannot say.
  const status = $derived.by(() => {
    if (loadErr) return {tone: absent ? '' : 'bad', text: absent ? `This controller does not list its ${noun.replace('known ', '')}. You can still type a ${mode === 'exact' ? 'name' : 'pattern'}.` : `Could not load the ${noun.replace('known ', '')} list: ${loadErr.message}. You can still type a ${mode === 'exact' ? 'name' : 'pattern'}.`, retry: !absent};
    if (loading) return {text: `Loading the ${noun.replace('known ', '')} list...`};
    if (multiple && !open && splitNames(q).some(v => !values.includes(v))) return {tone: 'warn', text: `"${q.trim()}" is not a chip yet. Save adds it; press Enter to add it now.`};
    if (multiple) {
      if (!values.length) return {text: 'Empty list: the agent may use every tool that its tool permissions allow.'};
      const unknown = values.filter(v => !names.includes(v));
      return {text: `${values.length} ${values.length === 1 ? 'tool' : 'tools'} allowed.${unknown.length ? ` Not ${unknown.length === 1 ? 'a known tool' : 'known tools'}: ${unknown.join(', ')}. The controller compares exact names.` : ''}`, tone: unknown.length ? 'warn' : ''};
    }
    if (!text) return {text: options.length ? `${options.length} ${noun}. Type to search, or type a pattern with * or ?.` : `No ${noun} are listed. Type a pattern.`};
    return {text: matchSummary(text, names, mode, noun).text};
  });
  $effect(() => { summary = {...status, retry: status.retry ? retry : null}; });
  // Allowlist text typed without Enter. The page adds it on save (allowedWith), so nothing typed is dropped and nothing moves on blur.
  $effect(() => { pending = multiple ? splitNames(q).filter(v => !values.includes(v)) : []; });
  // After a save reads the list back with the typed names in it, the field is cleared.
  $effect(() => { const list = values; untrack(() => { if (multiple && q && document.activeElement !== input && splitNames(q).every(v => list.includes(v))) q = ''; }); });

  function place() {
    const box = root?.querySelector('.combo-box')?.getBoundingClientRect(); if (!box) return;
    const vw = window.innerWidth, vh = window.innerHeight, gap = 4, margin = 8;
    const width = Math.min(Math.max(box.width, 288), vw - 2 * margin);
    const left = Math.max(margin, Math.min(box.left, vw - width - margin));
    const floor = Math.min(vh, document.querySelector('.foot')?.getBoundingClientRect().top ?? vh);
    const below = floor - box.bottom - gap - margin, above = box.top - gap - margin;
    const flip = below < 180 && above > below, room = Math.max(96, Math.min(320, flip ? above : below));
    pos = `left:${left}px;width:${width}px;max-height:${room}px;` + (flip ? `bottom:${vh - box.top + gap}px;` : `top:${box.bottom + gap}px;`);
  }
  // The list is fixed, so it follows the field: a scroll moves it, and so does a change of the field's place after typing (a note
  // above or below appears or goes away, and the browser anchors or clamps the scroll position). Those scrolls come from layout, not from
  // the operator, and the event can arrive frames later, so a scroll event alone does not close the list. The operator scrolling (wheel or
  // touch outside the list) closes it, and so does the field leaving the viewport.
  const fieldBox = () => root?.querySelector('.combo-box')?.getBoundingClientRect();
  function show() { if (disabled || readonly) return; place(); open = true; active = 0; }
  function hide() { open = false; }
  $effect(() => { text; entries.length; untrack(() => { if (open) place(); }); });
  $effect(() => {
    if (!open) return;
    const outside = e => { if (!root?.contains(e.target) && !listEl?.contains(e.target)) hide(); };
    const scrolled = e => { if (listEl?.contains(e.target)) return; const box = fieldBox(); if (!box || box.bottom < 0 || box.top > window.innerHeight) hide(); else place(); };
    const gesture = e => { if (!listEl?.contains(e.target)) hide(); };
    window.addEventListener('pointerdown', outside, true); window.addEventListener('scroll', scrolled, true); window.addEventListener('resize', hide);
    window.addEventListener('wheel', gesture, {capture: true, passive: true}); window.addEventListener('touchmove', gesture, {capture: true, passive: true});
    return () => {
      window.removeEventListener('pointerdown', outside, true); window.removeEventListener('scroll', scrolled, true); window.removeEventListener('resize', hide);
      window.removeEventListener('wheel', gesture, {capture: true}); window.removeEventListener('touchmove', gesture, {capture: true});
    };
  });
  $effect(() => { if (active > entries.length - 1) active = Math.max(0, entries.length - 1); });

  function add(list) { const next = [...values]; for (const v of list) if (!next.includes(v)) next.push(v); values = next; onchange?.(values); }
  function choose(o) {
    if (multiple) {
      if (o.custom) add(splitNames(o.value));
      else if (values.includes(o.value)) { values = values.filter(v => v !== o.value); onchange?.(values); }
      else add([o.value]);
      q = ''; active = 0; input?.focus();
    } else { value = o.value; onchange?.(value); hide(); }
  }
  function typed(t) {
    if (multiple) q = t; else { value = t; onchange?.(value); }
    if (!open) show(); active = 0;
  }
  function key(e) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault(); if (!open) { show(); return; }
      active = Math.max(0, Math.min(entries.length - 1, active + (e.key === 'ArrowDown' ? 1 : -1)));
      document.getElementById(`${uid}-o${active}`)?.scrollIntoView({block: 'nearest'});
    } else if (e.key === 'Home' && open) { e.preventDefault(); active = 0; }
    else if (e.key === 'End' && open) { e.preventDefault(); active = Math.max(0, entries.length - 1); }
    else if (e.key === 'Enter') {
      if (open && entries[active]) { e.preventDefault(); choose(entries[active]); }
      else if (multiple && q.trim()) { e.preventDefault(); add(splitNames(q)); q = ''; }
    } else if (e.key === 'Escape') { if (open) { e.preventDefault(); e.stopPropagation(); hide(); } }
    else if (e.key === 'Backspace' && multiple && !q && values.length) { values = values.slice(0, -1); onchange?.(values); }
    else if (e.key === 'Tab') hide();
  }
  function focusout(e) { if (!root?.contains(e.relatedTarget) && !listEl?.contains(e.relatedTarget)) hide(); }
  const describedBy = $derived(summaryId || (quiet ? undefined : `${uid}-h`));
</script>

<div class="combo rpick {cls}" bind:this={root} onfocusout={focusout} data-rule-picker={source}>
  <label class="field" for={uid}><span>{label}{#if note}{' '}<small class="faint">{note}</small>{/if}</span></label>
  {#if multiple && values.length}
    <ul class="chips-sel plain" aria-label="Selected {label}">
      {#each values as v (v)}
        <li class="chip-sel" data-unknown={!loading && !loadErr && !names.includes(v) ? '' : undefined}><span class="truncate" title={v}>{v}</span>{#if !loading && !loadErr && !names.includes(v)}<span class="rp-unknown">not listed</span>{/if}
          <button type="button" class="x" aria-label="Remove {v}" disabled={disabled || readonly} onclick={() => { values = values.filter(x => x !== v); onchange?.(values); }}>x</button></li>
      {/each}
    </ul>
  {/if}
  <div class="combo-box">
    <input bind:this={input} id={uid} type="text" role="combobox" autocomplete="off" spellcheck="false" aria-autocomplete="list" aria-haspopup="listbox"
      aria-expanded={open} aria-controls="{uid}-l" aria-activedescendant={open && entries[active] ? `${uid}-o${active}` : undefined}
      aria-describedby={describedBy} aria-invalid={invalid ? 'true' : undefined} {readonly} {disabled} placeholder={placeholder}
      value={text} oninput={e => typed(e.currentTarget.value)} onclick={() => { if (!open) show(); }} onkeydown={key}>
    {#if !readonly}<span class="caret" aria-hidden="true"></span>{/if}
  </div>
  {#if open}
    <ul class="combo-list rp-list" use:portal bind:this={listEl} style={pos} id="{uid}-l" role="listbox" aria-label={label} aria-multiselectable={multiple || undefined}>
      {#each entries as o, i (o.custom ? '\u0000custom' : o.value)}
        {#if !o.custom && o.group && (i === 0 || entries[i - 1].custom || entries[i - 1].group !== o.group)}<li class="rp-group" role="presentation" aria-hidden="true">{o.group}</li>{/if}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li id="{uid}-o{i}" role="option" aria-selected={o.custom ? false : multiple ? values.includes(o.value) : value === o.value} class:on={i === active} class:sel={!o.custom && (multiple ? values.includes(o.value) : value === o.value)} class:rp-custom={o.custom}
          data-custom={o.custom ? '' : undefined} onmousedown={e => e.preventDefault()} onclick={() => choose(o)} onmousemove={() => (active = i)}>
          <span class="o-l truncate">{o.label}</span>{#if o.sub}<span class="o-s">{o.sub}</span>{/if}{#if o.group && !o.custom}<span class="sr">, {o.group}</span>{/if}
        </li>
      {:else}
        <li class="none" role="option" aria-selected="false" aria-disabled="true">{loading ? 'Loading...' : loadErr ? 'The list could not be loaded. Type a value.' : `No ${noun} are listed.`}</li>
      {/each}
    </ul>
    <p class="sr" role="status">{entries.length} {entries.length === 1 ? 'entry' : 'entries'}{custom ? `, first: ${custom.label}` : ''}</p>
  {/if}
  {#if !summaryId && !quiet}<p id="{uid}-h" class="hint" class:bad-t={status.tone === 'bad'} class:warn-t={status.tone === 'warn'} data-matches>{status.text}{#if status.retry}{' '}<button type="button" class="link" onclick={retry}>Retry</button>{/if}</p>{/if}
</div>
