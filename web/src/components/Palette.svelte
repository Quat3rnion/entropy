<script>
  import {tick} from 'svelte';
  import {NAV} from '../lib/nav.js';
  import {ui, dispatchTick, openProject, closeProject, selectCard, cards, projectRows, activeTheme, useMode, useTheme} from '../lib/store.svelte.js';
  import {allThemes} from '../lib/themes.js';
  import {paletteLabel, otherChatDensity} from '../lib/chatline.js';
  import {CC_SECTIONS, CC_SUBSECTIONS, sectionTopics} from '../lib/settingsSections.js';
  let q = $state(''), idx = $state(0), input = $state(), dlg = $state(), opener, downOnBackdrop = false;
  // 2.13: other names people type for a destination. Every word of the query must be in the label or in these words.
  const ALIASES = {settings: 'settings preferences options configuration'};
  // Settings consumes this request after mounting, even on a slow first load.
  function openSection(section, heading) {
    ui.view = 'settings'; ui.cc = section; ui.rail = false;
    if (ui.view === 'settings') ui.ccFocus = {section, heading};
  }
  $effect(() => { if (ui.view !== 'settings' || ui.palette) ui.ccFocus = null; });
  const commands = $derived([
    ...NAV.map(([id, l]) => ({label: `Go to ${l}`, words: ALIASES[id], run: () => (ui.view = id)})),
    ...CC_SECTIONS.map(s => ({key: `cc:${s.id}`, label: `Control Center: ${s.label}`, words: `${ALIASES.settings} ${s.group} ${sectionTopics(s.id)}`, run: () => openSection(s.id)})),
    ...CC_SUBSECTIONS.map(([heading, label, section, words]) => ({key: `cc:${section}:${heading}`, label: `Control Center: ${label}`, words: `${ALIASES.settings} ${words}`, run: () => openSection(section, heading)})),
    {label: 'Switch project', words: 'open change workspace', run: () => (ui.projectSwitcher = true)},
    {label: 'Close project', words: 'leave workspace', run: closeProject, off: !ui.project, keepFocus: true},
    {label: ui.iconsOnly ? 'Show sidebar labels' : 'Use icons-only sidebar', words: 'rail compact collapse', run: () => (ui.iconsOnly = !ui.iconsOnly), keepFocus: true},
    {label: 'Switch board to Kanban', words: 'columns view', run: () => { ui.view = 'board'; ui.boardMode = 'kanban'; }},
    {label: 'Switch board to List', words: 'table view', run: () => { ui.view = 'board'; ui.boardMode = 'list'; }},
    {label: 'Switch board to Graph', words: 'dependencies view', run: () => { ui.view = 'board'; ui.boardMode = 'graph'; }},
    {label: 'Run dispatch tick', words: 'start worker cards', run: dispatchTick, off: !ui.project || ui.busy, keepFocus: true},
    {label: activeTheme().mode === 'dark' ? 'Use light theme' : 'Use dark theme', words: 'appearance mode', run: () => useMode(activeTheme().mode === 'dark' ? 'light' : 'dark'), keepFocus: true},
    {label: 'Theme: Follow system', words: 'auto appearance', run: () => (ui.themeFollow = true), off: ui.themeFollow, keepFocus: true},
    ...allThemes(ui.customThemes).map(t => ({key: `theme:${t.id}`, label: `Theme: ${t.name}${t.builtin ? '' : ' (custom)'}`, words: t.mode, run: () => useTheme(t), keepFocus: true})),
    {label: ui.density === 'compact' ? 'Use comfortable density' : 'Use compact density', words: 'rows spacing', run: () => (ui.density = ui.density === 'compact' ? 'comfortable' : 'compact'), keepFocus: true},
    {key: 'chat-density', label: paletteLabel(ui.chatDensity), words: 'comfy compact chat', run: () => (ui.chatDensity = otherChatDensity(ui.chatDensity)), keepFocus: true},
    {label: ui.zen ? 'Turn Zen mode off (show every step)' : 'Turn Zen mode on (answers only)', words: 'chat quiet', run: () => (ui.zen = !ui.zen), keepFocus: true},
    ...projectRows().rows.map(r => ({label: `Open project ${r.name || r.id.replace(/^prj-/, '').slice(0, 8)}`, words: r.id, run: () => openProject(r.id, r.name)})),
    // 2.07: every card of the board is searchable; only the displayed list is bounded below.
    ...cards().map(c => ({key: `card:${c.id}`, label: `Card: ${c.title}`, words: `${c.status} ${c.id}`, run: () => { ui.view = 'board'; selectCard(c.id); }}))
  ].filter(c => !c.off));
  const LIMIT = 30;
  // Universal multi-word matching: every query word must appear in the command label or its search keywords.
  const query = $derived(q.trim().toLowerCase());
  const terms = $derived(query.split(/\s+/).filter(Boolean));
  const hit = c => !terms.length || terms.every(term => `${c.label} ${c.words ?? ''}`.toLowerCase().includes(term));
  const matches = $derived(commands.filter(hit));
  const shown = $derived(matches.slice(0, LIMIT));
  $effect(() => {
    if (!ui.palette) return;
    opener = document.activeElement; q = ''; idx = 0;
    tick().then(() => {
      if (dlg && !dlg.open) dlg.showModal();
      input?.focus();
    });
  });
  function close(restore = true) {
    ui.palette = false;
    if (restore && opener?.isConnected) tick().then(() => opener?.focus?.());
  }
  function runCommand(c) {
    if (!c) return;
    const back = opener;
    ui.palette = false;
    c.run();
    if (c.keepFocus && back?.isConnected) tick().then(() => back.focus?.());
  }
  // Keep the active option in view while the arrow keys move it (SH-5).
  function reveal() { tick().then(() => document.getElementById(`pal-${idx}`)?.scrollIntoView({block: 'nearest'})); }
  function key(e) {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === 'ArrowDown') { e.preventDefault(); idx = shown.length ? (idx + 1) % shown.length : 0; reveal(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); idx = shown.length ? (idx - 1 + shown.length) % shown.length : 0; reveal(); }
    else if (e.key === 'Home' && e.ctrlKey) { e.preventDefault(); idx = 0; reveal(); }
    else if (e.key === 'End' && e.ctrlKey) { e.preventDefault(); idx = Math.max(0, shown.length - 1); reveal(); }
    else if (e.key === 'Enter') { e.preventDefault(); runCommand(shown[idx]); }
    else if (e.key === 'Tab') { e.preventDefault(); input?.focus(); }
  }
  function down(e) { downOnBackdrop = e.target === dlg; }
  function backdrop(e) { const start = downOnBackdrop; downOnBackdrop = false; if (e.target === dlg && start) close(); }
</script>

{#if ui.palette}
  <dialog class="palette" bind:this={dlg} aria-label="Command palette" onkeydown={key} oncancel={e => { e.preventDefault(); close(); }} onpointerdown={down} onclick={backdrop}>
    <input bind:this={input} bind:value={q} oninput={() => (idx = 0)} placeholder="Type a command, project or card" role="combobox" aria-expanded="true"
      aria-controls="pal-list" aria-activedescendant={shown[idx] ? `pal-${idx}` : undefined} autocomplete="off" aria-label="Command"
      aria-describedby={matches.length > shown.length ? 'pal-more' : undefined}>
    <ul id="pal-list" role="listbox" aria-label="Commands">
      {#each shown as c, i (c.key ?? c.label)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <li id="pal-{i}" role="option" aria-selected={i === idx} class:on={i === idx}
          onclick={() => runCommand(c)} onmousemove={() => (idx = i)}>{c.label}</li>
      {:else}<li class="faint" role="option" aria-disabled="true">No matching command</li>{/each}
    </ul>
    {#if matches.length > shown.length}
      <p id="pal-more" class="pal-more faint" data-pal-more>{shown.length} of {matches.length} matches shown. Type more to narrow the list.</p>
    {/if}
  </dialog>
{/if}

<style>
  dialog.palette { margin: 0; padding: 0; color: var(--text); }
  dialog.palette::backdrop { background: var(--scrim); }
  dialog.palette input:focus-visible { outline-offset: -2px; }
  .pal-more { margin: 0; padding: var(--s-2) var(--s-3); border-top: 1px solid var(--line); font-size: var(--fs-xs); }
</style>
