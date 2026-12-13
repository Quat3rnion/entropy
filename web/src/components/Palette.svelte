<script>
  import {tick} from 'svelte';
  import {NAV} from '../lib/nav.js';
  import {ui, dispatchTick, openProject, selectCard, cards, projectRows, activeTheme, useMode, useTheme} from '../lib/store.svelte.js';
  import {allThemes} from '../lib/themes.js';
  import {paletteLabel, otherChatDensity} from '../lib/chatline.js';
  import {CC_SECTIONS, CC_SUBSECTIONS, sectionTopics, focusSection} from '../lib/settingsSections.js';
  let q = $state(''), idx = $state(0), input = $state(), opener;
  // 2.13: other names people type for a destination. Every word of the query must be in the label or in these words.
  const ALIASES = {settings: 'settings preferences options configuration'};
  // Open a Control Center section, or one panel in it, and move keyboard focus there. The view mounts on the next frames.
  function openSection(section, heading) {
    ui.view = 'settings'; ui.cc = section; ui.rail = false;
    let tries = 12;
    const ready = () => document.getElementById('cc-panel') && (!heading || document.getElementById(heading));
    const go = () => tick().then(() => { if (ready() || !--tries) focusSection(section, heading); else requestAnimationFrame(go); });
    go();
  }
  const commands = $derived([
    ...NAV.map(([id, l]) => ({label: `Go to ${l}`, words: ALIASES[id], run: () => (ui.view = id)})),
    ...CC_SECTIONS.map(s => ({key: `cc:${s.id}`, label: `Control Center: ${s.label}`, words: `${ALIASES.settings} ${s.group} ${sectionTopics(s.id)}`, run: () => openSection(s.id)})),
    ...CC_SUBSECTIONS.map(([heading, label, section, words]) => ({key: `cc:${section}:${heading}`, label: `Control Center: ${label}`, words: `${ALIASES.settings} ${words}`, run: () => openSection(section, heading)})),
    {label: 'Switch board to Kanban', run: () => { ui.view = 'board'; ui.boardMode = 'kanban'; }},
    {label: 'Switch board to Graph', run: () => { ui.view = 'board'; ui.boardMode = 'graph'; }},
    {label: 'Run dispatch tick', run: dispatchTick, off: !ui.project || ui.busy},
    {label: activeTheme().mode === 'dark' ? 'Use light theme' : 'Use dark theme', run: () => useMode(activeTheme().mode === 'dark' ? 'light' : 'dark')},
    {label: 'Theme: Follow system', run: () => (ui.themeFollow = true), off: ui.themeFollow},
    ...allThemes(ui.customThemes).map(t => ({key: `theme:${t.id}`, label: `Theme: ${t.name}${t.builtin ? '' : ' (custom)'}`, run: () => useTheme(t)})),
    {label: ui.density === 'compact' ? 'Use comfortable density' : 'Use compact density', run: () => (ui.density = ui.density === 'compact' ? 'comfortable' : 'compact')},
    {key: 'chat-density', label: paletteLabel(ui.chatDensity), run: () => (ui.chatDensity = otherChatDensity(ui.chatDensity))},
    {label: ui.zen ? 'Turn Zen mode off (show every step)' : 'Turn Zen mode on (answers only)', run: () => (ui.zen = !ui.zen)},
    ...projectRows().rows.map(r => ({label: `Open project ${r.name || r.id.replace(/^prj-/, '').slice(0, 8)}`, run: () => openProject(r.id, r.name)})),
    // 2.07: every card of the board is searchable; only the displayed list is bounded below.
    ...cards().map(c => ({key: `card:${c.id}`, label: `Card: ${c.title}`, run: () => { ui.view = 'board'; selectCard(c.id); }}))
  ].filter(c => !c.off));
  const LIMIT = 30;
  // A command matches when its label contains the query. A command with extra words also matches when every word of the query is in
  // its label or its words, so "settings prov" finds "Control Center: Providers".
  const query = $derived(q.trim().toLowerCase());
  const terms = $derived(query.split(/\s+/).filter(Boolean));
  const hit = c => c.label.toLowerCase().includes(query) || (!!c.words && terms.every(term => `${c.label} ${c.words}`.toLowerCase().includes(term)));
  const matches = $derived(commands.filter(hit));
  const shown = $derived(matches.slice(0, LIMIT));
  $effect(() => { if (ui.palette) { opener = document.activeElement; q = ''; idx = 0; tick().then(() => input?.focus()); } });
  function close() { ui.palette = false; opener?.focus?.(); }
  // Keep the active option in view while the arrow keys move it (SH-5).
  function reveal() { tick().then(() => document.getElementById(`pal-${idx}`)?.scrollIntoView({block: 'nearest'})); }
  function key(e) {
    if (e.key === 'Escape') { e.preventDefault(); close(); }
    else if (e.key === 'ArrowDown') { e.preventDefault(); idx = Math.min(idx + 1, shown.length - 1); reveal(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); idx = Math.max(idx - 1, 0); reveal(); }
    else if (e.key === 'Home' && e.ctrlKey) { e.preventDefault(); idx = 0; reveal(); }
    else if (e.key === 'End' && e.ctrlKey) { e.preventDefault(); idx = Math.max(0, shown.length - 1); reveal(); }
    else if (e.key === 'Enter') { e.preventDefault(); const c = shown[idx]; if (c) { ui.palette = false; c.run(); } }
    else if (e.key === 'Tab') { e.preventDefault(); input?.focus(); }
  }
</script>

{#if ui.palette}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div class="scrim palette-scrim" role="presentation" onclick={close}></div>
  <div class="palette" role="dialog" aria-modal="true" aria-label="Command palette" tabindex="-1" onkeydown={key}>
    <input bind:this={input} bind:value={q} oninput={() => (idx = 0)} placeholder="Type a command, project or card" role="combobox" aria-expanded="true"
      aria-controls="pal-list" aria-activedescendant={shown[idx] ? `pal-${idx}` : undefined} autocomplete="off" aria-label="Command"
      aria-describedby={matches.length > shown.length ? 'pal-more' : undefined}>
    <ul id="pal-list" role="listbox" aria-label="Commands">
      {#each shown as c, i (c.key ?? c.label)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li id="pal-{i}" role="option" aria-selected={i === idx} class:on={i === idx}
          onclick={() => { ui.palette = false; c.run(); }} onmousemove={() => (idx = i)}>{c.label}</li>
      {:else}<li class="faint" role="option" aria-selected="false">No matching command</li>{/each}
    </ul>
    {#if matches.length > shown.length}
      <p id="pal-more" class="pal-more faint" data-pal-more>{shown.length} of {matches.length} matches shown. Type more to narrow the list.</p>
    {/if}
  </div>
{/if}

<style>
  .pal-more { margin: 0; padding: var(--s-2) var(--s-3); border-top: 1px solid var(--line); font-size: var(--fs-xs); }
</style>
