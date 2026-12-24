<script>
  // A newer version of the record was saved during an edit. The form keeps the typed values; this note shows what the newer version changed
  // and lets the user choose: Save again, or use the newer version. rows: [{label, value, kept, note?}] from lib/editConflict.js.
  import {onMount} from 'svelte';
  let {what, rows, save = 'Save changes', use = 'Use the newer version', disabled = false, onuse} = $props();
  let note = $state();
  const kept = $derived(rows.filter(r => r.kept));
  onMount(() => note?.focus());
</script>

<div class="note warn conflict" role="group" aria-label="Newer version of this {what}" tabindex="-1" bind:this={note} data-edit-conflict>
  <p><b>A newer version of this {what} was saved while you edited.</b> Your changes are not saved. They are still in the form.</p>
  <p>{#if kept.length}{save} replaces the newer {kept.map(r => r.label).join(', ')} with your value.{:else if rows.length}You changed other fields, so {save} keeps the newer values below.{:else}Its values are the same as before. You can save again.{/if}</p>
  {#if rows.length}
    <dl class="versions">
      {#each rows as r (r.label)}
        <div data-newer-field={r.label} data-kept={String(r.kept)}>
          <dt>Newer {r.label} <span class="badge plain">{r.note ?? (r.kept ? 'yours differs' : 'now in the form')}</span></dt>
          <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard scrolling) -->
          <dd><pre class="md-plain" tabindex="0" aria-label="Newer {r.label}">{r.value || '(empty)'}</pre></dd>
        </div>
      {/each}
    </dl>
  {/if}
  <div><button type="button" class="btn small" {disabled} onclick={onuse}>{use}</button></div>
</div>

<style>
  .conflict { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--gap-in); }
  .conflict p { margin: 0; }
  .versions { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--gap-in); margin: 0; }
  .versions dt { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-2); font-weight: 600; }
  .versions dd { margin: var(--s-1) 0 0; }
  .versions pre { margin: 0; max-height: 12rem; }
</style>
