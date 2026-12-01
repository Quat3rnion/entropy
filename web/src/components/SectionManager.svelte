<script>
  import InfoNote from './InfoNote.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, createSection, deleteSection, renameSection, saveDefaultSections} from '../lib/store.svelte.js';
  import {STATUSES, STATUS_HELP, DEFAULT_SECTIONS, nextSectionPosition} from '../lib/format.js';
  let name = $state(''), status = $state('ready'), renaming = $state(''), rename = $state('');
  const sections = $derived([...(ui.sections ?? [])].sort((a, b) => a.position - b.position || a.name.localeCompare(b.name)));
  const dup = $derived(sections.some(s => s.name === name.trim()));
  const renDup = $derived(!!rename.trim() && sections.some(s => s.name === rename.trim() && s.id !== renaming));
  async function add(e) { e.preventDefault(); if (await createSection(name, status, nextSectionPosition(ui.sections))) name = ''; }
  async function doRename(s) { if (await renameSection(s, rename)) { renaming = ''; rename = ''; } }
</script>

<details class="disclosure" aria-label="Sections">
  <summary><b>Sections</b><span class="faint small">{ui.sections === null ? (ui.sectionsError ? 'could not be loaded' : 'loading') : sections.length ? `${sections.length} saved` : 'default columns, none saved'}</span></summary>
  <div class="dbody">
    <p class="hint">Each section is a board column for one card status.<InfoNote topic="sections" data-sections-note>A section is a board column that maps to <b>one card status</b>. Dropping a card in a section asks the controller to move it to that status. The controller refuses moves the workflow does not allow; for example, nothing moves into triage or todo by hand. Deleting a section does not change any card: cards whose status no section maps to appear in an Unmapped column. Reordering is not offered, because the controller has no update endpoint for sections.</InfoNote></p>
    {#if ui.sectionsError}<p class="note bad" role="alert">Sections could not be loaded: {ui.sectionsError}</p>{/if}
    {#if ui.sections && !sections.length}
      <p class="hint">This project has no saved sections, so the board shows one default column per status. Save them to rename, remove or add columns.</p>
      <div><button class="btn small" disabled={ui.busy} onclick={() => saveDefaultSections(DEFAULT_SECTIONS.filter(d => d.status !== 'archived'))}>Save the default sections</button></div>
    {/if}
    {#if sections.length}
      <ul class="plain stack tight" aria-label="Saved sections">
        {#each sections as s (s.id)}
          <li class="item-card"><div class="between">
            {#if renaming === s.id}
              <form class="inline-form" onsubmit={e => { e.preventDefault(); doRename(s); }}><label class="field"><span>New name for {s.name}</span><input bind:value={rename} required autocomplete="off"></label>
                <button class="btn small primary" disabled={ui.busy || !rename.trim() || rename.trim() === s.name || renDup}>Rename</button><button type="button" class="btn small ghost" onclick={() => (renaming = '')}>Cancel</button></form>
            {:else}
              <span class="cluster"><b>{s.name}</b><span class="badge plain" data-status={s.status}><span class="shape" aria-hidden="true"></span>{s.status}</span><span class="faint xs">position {s.position}</span></span>
              <span class="cluster"><button class="btn small ghost" onclick={() => { renaming = s.id; rename = s.name; }} aria-label="Rename section {s.name}">Rename</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy} onconfirm={() => deleteSection(s)} /></span>
            {/if}
          </div>
          {#if renaming === s.id}<p class="hint" class:bad-t={renDup}>{renDup ? 'Another section already has that name.' : 'The controller has no rename endpoint: this deletes the section and creates it again with the same status and position, so its id changes. Cards are not affected.'}</p>{/if}</li>
        {/each}
      </ul>
    {/if}
    <form class="form" onsubmit={add} aria-label="Add a section">
      <div class="split"><label class="field"><span>New section name</span><input bind:value={name} required autocomplete="off" aria-describedby="sec-h"></label>
        <label class="field"><span>Maps to status</span><select bind:value={status}>{#each STATUSES as s (s)}<option value={s}>{s}</option>{/each}</select></label></div>
      <p id="sec-h" class="hint" class:bad-t={dup}>{dup ? 'A section with this name already exists in the project.' : STATUS_HELP[status]}</p>
      <div><button class="btn small primary" disabled={ui.busy || !name.trim() || dup || ui.sections === null}>Add section</button></div>
    </form>
  </div>
</details>
