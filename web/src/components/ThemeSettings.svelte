<script>
  // Display → Theme (M7.35): follow the system with a dark and a light theme, or pin one theme. Custom themes: duplicate any theme, edit it
  // with a live preview and contrast checks, import and export JSON files, delete. Everything is stored in this browser (localStorage); to
  // give a theme to another operator, export the file and import it there.
  import {ui, activeTheme, themePair, useTheme} from '../lib/store.svelte.js';
  import {allThemes, findTheme, swatches, exportTheme, importTheme, duplicate, failures} from '../lib/themes.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';
  import ThemeEditor from './ThemeEditor.svelte';
  /** part: 'choice' (inside the Display panel) or 'custom' (its own panel after it). */
  let {part = 'choice'} = $props();

  const cur = $derived(activeTheme()), pair = $derived(themePair());
  const opt = t => ({value: t.id, label: t.name, sub: `${t.mode === 'dark' ? 'Dark' : 'Light'}${t.builtin ? '' : ', custom'}${t.contrast === 'aaa' ? ', AAA text' : ''}`, swatches: swatches(t), keywords: t.family ?? ''});
  const all = $derived(allThemes(ui.customThemes));
  const darkOpts = $derived(all.filter(t => t.mode === 'dark').map(opt)), lightOpts = $derived(all.filter(t => t.mode === 'light').map(opt)), allOpts = $derived(all.map(opt));

  let darkSel = $state(''), lightSel = $state(''), fixedSel = $state('');
  $effect(() => { darkSel = pair.dark.id; lightSel = pair.light.id; fixedSel = cur.id; });
  function setFollow(v) { ui.themeFollow = v; if (!v) ui.theme = cur.mode; }
  function pickFixed(id) { const t = findTheme(id, ui.customThemes); if (t) useTheme(t); }

  // ---------- custom themes ----------
  let editing = $state(null), dupFrom = $state(''), importText = $state(''), importErrors = $state([]), importWarnings = $state([]), notice = $state(''), fileInput = $state();
  $effect(() => { if (!dupFrom) dupFrom = cur.id; });
  function startDuplicate() {
    const t = findTheme(dupFrom, ui.customThemes); if (!t) return;
    editing = {theme: duplicate(t), isNew: true}; notice = '';
  }
  function edit(t) { editing = {theme: structuredClone($state.snapshot(t)), isNew: false}; notice = ''; }
  function saved(t) {
    const i = ui.customThemes.findIndex(x => x.id === t.id);
    if (i >= 0) ui.customThemes[i] = t; else ui.customThemes.push(t);
    editing = null; notice = `Saved "${t.name}" in this browser.`;
  }
  function remove(t) {
    ui.customThemes = ui.customThemes.filter(x => x.id !== t.id);
    notice = `Deleted "${t.name}".`;
    // The store falls back to Entropy Night or Day when a pair id no longer exists.
  }
  function download(t) {
    const url = URL.createObjectURL(new Blob([exportTheme(t)], {type: 'application/json'}));
    const a = Object.assign(document.createElement('a'), {href: url, download: `${t.name.replace(/[^\w.-]+/g, '-').toLowerCase()}.entropy-theme.json`});
    document.body.appendChild(a); a.click(); a.remove(); setTimeout(() => URL.revokeObjectURL(url), 1000);
    notice = `Exported "${t.name}" as a JSON file.`;
  }
  let copied = $state('');
  async function copy(t) {
    try { await navigator.clipboard.writeText(exportTheme(t)); copied = t.id; setTimeout(() => (copied = ''), 1500); }
    catch { notice = 'The browser did not allow the copy. Use Export file instead.'; }
  }
  function runImport(text) {
    const r = importTheme(text);
    importErrors = r.errors; importWarnings = r.warnings;
    if (import.meta.env?.DEV && r.warnings.length) console.warn('[themes] import:', ...r.warnings);
    if (!r.theme) return;
    const name = ui.customThemes.some(t => t.name === r.theme.name) || all.some(t => t.builtin && t.name === r.theme.name) ? `${r.theme.name} (imported)` : r.theme.name;
    const t = {...r.theme, name};
    ui.customThemes.push(t); importText = '';
    notice = `Imported "${t.name}"${failures(t).length ? `; ${failures(t).length} contrast pairs are below their bar (open Edit to see them)` : ''}.`;
  }
  async function pickFile(e) {
    const f = e.currentTarget.files?.[0]; e.currentTarget.value = '';
    if (!f) return;
    if (f.size > 64 * 1024) { importErrors = ['The file is larger than 64 KB; a theme file is about 2 KB.']; importWarnings = []; return; }
    runImport(await f.text());
  }
</script>

{#if part === 'choice'}
<div class="stack tight" data-theme-settings>
  <fieldset class="field"><legend>Theme <InfoNote topic="themes">A theme sets every colour of the panel. Follow system uses the dark theme when the operating system prefers dark, and the light theme otherwise. The header Dark and Light buttons switch between the two themes chosen here and stop following the system. Saved in this browser.</InfoNote></legend>
    <div class="seg" role="group" aria-label="Theme choice">
      <button type="button" aria-pressed={ui.themeFollow} onclick={() => setFollow(true)} data-theme-follow>Follow system</button>
      <button type="button" aria-pressed={!ui.themeFollow} onclick={() => setFollow(false)} data-theme-fixed>Fixed</button>
    </div>
  </fieldset>
  {#if ui.themeFollow}
    <div class="split th-sel">
      <div class="th-pick"><Combo label="Dark theme" bind:value={darkSel} options={darkOpts} placeholder="Search dark themes" onchange={v => v && (ui.themeDark = v)} /><span class="th-sw" aria-hidden="true">{#each swatches(pair.dark) as c, j (j)}<i style:background={c}></i>{/each}</span></div>
      <div class="th-pick"><Combo label="Light theme" bind:value={lightSel} options={lightOpts} placeholder="Search light themes" onchange={v => v && (ui.themeLight = v)} /><span class="th-sw" aria-hidden="true">{#each swatches(pair.light) as c, j (j)}<i style:background={c}></i>{/each}</span></div>
    </div>
    <p class="hint" data-theme-now>The system prefers {ui.systemDark ? 'dark' : 'light'}: <b>{cur.name}</b> is in use.</p>
  {:else}
    <div class="th-pick narrow"><Combo label="Theme" bind:value={fixedSel} options={allOpts} placeholder="Search themes" onchange={v => v && pickFixed(v)} /><span class="th-sw" aria-hidden="true">{#each swatches(cur) as c, j (j)}<i style:background={c}></i>{/each}</span></div>
    <p class="hint" data-theme-now><b>{cur.name}</b> is in use. The header switch goes to <b>{cur.mode === 'dark' ? pair.light.name : pair.dark.name}</b>.</p>
  {/if}
</div>

{:else}
<section class="panel" aria-labelledby="ct-h" data-custom-themes>
  <header><span class="cluster"><h2 id="ct-h">Custom themes {#if ui.customThemes.length}<span class="count">{ui.customThemes.length}</span>{/if}</h2><InfoNote topic="custom themes">Custom themes live in this browser only (local storage). To share one with another operator, export it as a JSON file and import it in their browser. The controller does not store themes.</InfoNote></span>
    <span class="cluster"><button class="btn small" onclick={() => download(cur)} data-export-current>Export current theme</button></span></header>
  <div class="body">
    {#if notice}<p class="note ok slim" role="status" data-theme-notice>{notice}</p>{/if}
    {#if editing}
      <ThemeEditor theme={editing.theme} isNew={editing.isNew} onsave={saved} oncancel={() => (editing = null)} />
    {:else}
      <div class="th-dup">
        <Combo label="Duplicate from" bind:value={dupFrom} options={allOpts} placeholder="Search themes" />
        <button class="btn" onclick={startDuplicate} disabled={!dupFrom} data-theme-duplicate>Duplicate and edit</button>
      </div>
      {#if ui.customThemes.length}
        <ul class="plain stack tight" aria-label="Custom themes">
          {#each ui.customThemes as t (t.id)}
            <li class="item-card th-item" data-custom-theme={t.id}>
              <div class="between"><span class="cluster"><span class="th-sw" aria-hidden="true">{#each swatches(t) as c, j (j)}<i style:background={c}></i>{/each}</span><b class="wrap-any">{t.name}</b>
                <span class="badges"><span class="badge plain">{t.mode}</span>{#if t.contrast === 'aaa'}<span class="badge plain">AAA</span>{/if}{#if cur.id === t.id}<span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>in use</span>{/if}{#if failures(t).length}<span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>{failures(t).length} below bar</span>{/if}</span></span></div>
              <div class="cluster row-acts">
                <button class="btn small" onclick={() => useTheme(t)} disabled={cur.id === t.id}>Use</button>
                <button class="btn small" onclick={() => edit(t)}>Edit</button>
                <button class="btn small" onclick={() => download(t)}>Export file</button>
                <button class="btn small" onclick={() => copy(t)}>{copied === t.id ? 'Copied' : 'Copy JSON'}</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" onconfirm={() => remove(t)} />
              </div>
            </li>
          {/each}
        </ul>
      {:else}
        <div class="empty left"><h3>No custom themes</h3><p>Duplicate a theme to edit it, or import a theme file.</p></div>
      {/if}
      <details class="disclosure" data-theme-import>
        <summary>Import a theme</summary>
        <div class="dbody stack tight">
          <div class="cluster"><input type="file" accept="application/json,.json" class="sr" bind:this={fileInput} onchange={pickFile} tabindex="-1" aria-hidden="true" aria-label="Theme JSON file">
            <button class="btn small" onclick={() => fileInput?.click()}>Choose a JSON file</button><span class="hint">or paste the JSON below.</span></div>
          <label class="field"><span>Theme JSON</span><textarea bind:value={importText} rows="5" spellcheck="false" class="mono" data-theme-import-text placeholder={'{"format": "entropy-theme", "name": "...", "mode": "dark", "tokens": {...}}'}></textarea></label>
          <div class="cluster"><button class="btn" onclick={() => runImport(importText)} disabled={!importText.trim()} data-theme-import-go>Import</button></div>
          {#if importErrors.length}<div class="note bad" role="alert" data-theme-import-errors><b>The theme was not imported.</b><ul>{#each importErrors as e, i (i)}<li>{e}</li>{/each}</ul></div>{/if}
          {#if importWarnings.length}<div class="note warn" role="status" data-theme-import-warnings><ul>{#each importWarnings as w, i (i)}<li>{w}</li>{/each}</ul></div>{/if}
        </div>
      </details>
    {/if}
  </div>
</section>
{/if}
