<script>
  // Create or edit one memory entry (POST /api/memory/entries, PUT /api/memory/entries/:id). Scope owners and sources are chosen from loaded lists. When editing, the
  // status, the superseded-by link and the access counters stay as the controller has them.
  import {onMount} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import MemoryDeleted from './MemoryDeleted.svelte';
  import Combo from './Combo.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, put, enc} from '../lib/api.js';
  import {shortId} from '../lib/format.js';
  import {conflictError, saveOver} from '../lib/editConflict.js';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {KINDS, SCOPE_TYPES, TITLE_MAX, BODY_MAX, EVIDENCE_MAX, blankEntry, entryToForm, entryProblem, formToEntry, kindOptions, tagWarning, tagsOf, KIND_HELP, entryText, newerRows, scopeLabel} from '../lib/memory.js';

  let {entry = null, ownerOptions = {}, sourceOpts = [], ctx = {}, onsaved, oncancel, onstale} = $props();
  // The form is keyed by entry id, so the starting values are read once. base is the version that the next save replaces.
  // svelte-ignore state_referenced_locally
  const first = entry ? entryToForm(entry) : blankEntry();
  // svelte-ignore state_referenced_locally
  let base = $state.raw(entry);
  let original = $state.raw(JSON.stringify(first)), conflict = $state.raw(null), gone = $state(false);
  let f = $state(first), err = $state('');
  // The form owns its draft. The parent guards its own row and panel changes with this record (allowDiscard);
  // view and project changes reach it through the registry. Nothing is written to browser storage.
  export const draft = {scope: 'view', label: 'memory entry', dirty: () => JSON.stringify(f) !== original, discard: () => { f = JSON.parse(original); err = ''; conflict = null; oncancel?.(); }};
  onMount(() => registerDraft(draft));
  const uid = Math.random().toString(36).slice(2, 7);
  const problem = $derived(entryProblem(f));
  const warn = $derived(tagWarning(f));
  const owners = $derived(f.scopeType === 'project' ? ownerOptions.projects ?? [] : f.scopeType === 'agent' ? ownerOptions.agents ?? [] : f.scopeType === 'session' ? ownerOptions.sessions ?? [] : []);
  const withSaved = $derived([...sourceOpts, ...(f.source && !sourceOpts.some(o => o.value === f.source) ? [{value: f.source, label: f.source, sub: 'kept from the saved entry'}] : [])]);
  const ownerLabel = $derived(f.scopeType === 'project' ? 'Project' : f.scopeType === 'agent' ? 'Agent' : 'Session');
  const chars = (s, max) => `${[...s].length} of ${max}`;

  function setType(t) { f.scopeType = t; f.scopeId = ''; }
  const addEvidence = () => { f.evidence = [...f.evidence, {quote: '', source: ''}]; };
  const dropEvidence = i => { f.evidence = f.evidence.filter((_, k) => k !== i); };
  async function save() {
    if (problem || gone) return; err = '';
    const body = formToEntry(f, base);
    const ok = await submit(async () => {
      if (!base) return post('/memory/entries', body);
      const read = async () => {
        try { const entry = await api(`/memory/entries/${enc(base.id)}`); return {form: entryToForm(entry), version: entry.updated_at, entry}; }
        catch (e) { if (e.status === 404) return null; throw e; }
      };
      try {
        const done = await saveOver({what: 'entry', form: $state.snapshot(f), original: JSON.parse(original), version: base.updated_at, joined: [['scopeType', 'scopeId']], sent: entryToForm(body), read,
          write: () => put(`/memory/entries/${enc(base.id)}`, {...body, expected_updated_at: base.updated_at})});
        return done.result ?? done.stored.entry;
      } catch (e) { if (e.status === 404 || e.gone) deleted(e); if (e.newer) takeNewer(e.newer); throw e; }
    }, r => `Memory ${r.title} saved.`, f.title.trim());
    if (!ok) { err = ui.failure; return; }
    onsaved?.();
  }
  function deleted(cause) { gone = true; conflict = null; onstale?.(); throw conflictError('This entry was deleted after you opened it. Nothing was saved.', cause); }
  // Someone else saved this entry first. Read that version and keep the typed text; the next save names the version shown here.
  function takeNewer({entry: fresh, form, original: start, changes}) {
    conflict = {rows: newerRows(changes, base, fresh, s => scopeLabel(s, ctx, shortId))};
    f = form; original = JSON.stringify(start); base = fresh; onstale?.();
  }
  function useNewer() { if (draft.dirty() && !allowDiscard({...draft, discard: () => {}})) return; f = JSON.parse(original); conflict = null; err = ''; }
</script>

<form class="form" onsubmit={e => { e.preventDefault(); save(); }} aria-label={entry ? 'Edit memory entry' : 'New memory entry'}>
  {#if gone}<MemoryDeleted text={entryText(f)} />
  {:else if conflict}{#key conflict}<EditConflict what="entry" rows={conflict.rows} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
  {#if problem}
    <details class="disclosure"><summary class="hint" id="memory-requirement-{uid}" data-problem>Before saving: {problem}</summary>
      <p class="dbody hint">Enter a title and the memory text. If the memory is not global, select the project, agent or session it belongs to.</p></details>
  {/if}
  <label class="field"><span>Title <span class="faint xs" data-count="title">{chars(f.title, TITLE_MAX)}</span></span><input bind:value={f.title} required maxlength={TITLE_MAX + 20} autocomplete="off" aria-invalid={f.title && problem.startsWith('The title') ? 'true' : undefined}></label>
  <label class="field"><span>Memory <span class="faint xs" data-count="body">{chars(f.body, BODY_MAX)}</span></span><textarea rows="5" bind:value={f.body} required></textarea></label>
  <div class="split">
    <Combo label="Kind of memory" bind:value={f.kind} options={kindOptions()} empty="No kinds." placeholder="Search kinds" />
    <div class="field"><span id="ms-{uid}">Belongs to</span>
      <div class="seg scroll" role="group" aria-labelledby="ms-{uid}">{#each SCOPE_TYPES as t (t)}<button type="button" aria-pressed={f.scopeType === t} onclick={() => setType(t)}>{t}</button>{/each}</div></div>
  </div>
  {#if f.scopeType !== 'global'}
    <Combo label="{ownerLabel} this memory belongs to" bind:value={f.scopeId} options={owners} fallback={f.scopeId ? `${f.scopeType} ${f.scopeId} (not in the loaded list)` : ''}
      empty="Nothing of this kind is loaded. {f.scopeType === 'session' ? 'Sessions are listed for the open project.' : ''}" placeholder="Search" />
  {/if}
  <p class="hint xs">{KIND_HELP[f.kind]}. Global memory is seen by every agent; the other scopes limit who recalls it.</p>
  <div class="split">
    <label class="field"><span>Salience {Math.round(f.salience * 100)}%</span><input type="range" min="0" max="1" step="0.05" bind:value={f.salience} aria-label="Salience, how useful for unrelated future work"></label>
    <label class="field"><span>Confidence {Math.round(f.confidence * 100)}%</span><input type="range" min="0" max="1" step="0.05" bind:value={f.confidence} aria-label="Confidence, how strongly the claim is held"></label>
  </div>
  <label class="field"><span>Tags (separate with commas or spaces)</span><input bind:value={f.tags} autocomplete="off" spellcheck="false" placeholder="infra, deploy"></label>
  {#if warn}<p class="hint warn-t" data-tag-warning>{warn}</p>{/if}
  <label class="check"><input type="checkbox" bind:checked={f.pinned}> Pinned: recall ranks it higher</label>
  <Combo label="Source (where this was learned)" bind:value={f.source} options={withSaved} clearable empty="No session or card is loaded for the open project. The source stays empty." placeholder="None" />

  <fieldset class="field evid"><legend>Evidence <span class="faint xs">{f.evidence.length} of {EVIDENCE_MAX}</span></legend>
    {#each f.evidence as x, i (i)}
      <div class="item-card" data-evidence-form={i}>
        <label class="field"><span>Quote {i + 1}</span><textarea rows="2" bind:value={x.quote}></textarea></label>
        <Combo label="Evidence {i + 1} source" bind:value={x.source} options={sourceOpts} clearable fallback={x.source} empty="No session or card is loaded." placeholder="None" />
        <div><button type="button" class="btn small" onclick={() => dropEvidence(i)} aria-label="Remove evidence {i + 1}">Remove evidence</button></div>
      </div>
    {/each}
    <div><button type="button" class="btn small" onclick={addEvidence} disabled={f.evidence.length >= EVIDENCE_MAX}>Add evidence</button></div>
  </fieldset>

  {#if base && base.status !== 'active'}<p class="note warn" role="status">This entry is {base.status}{base.superseded_by ? ' (superseded by another entry)' : ''}. Saving keeps that status.</p>{/if}
  <div class="cluster"><button class="btn primary" aria-describedby={problem ? `memory-requirement-${uid}` : undefined} disabled={ui.busy || !!problem || gone}>{entry ? 'Save changes' : 'Create entry'}</button><button type="button" class="btn" onclick={() => { if (!draft.dirty()) oncancel?.(); else allowDiscard(draft); }}>Cancel</button></div>
  {#if err && !gone && !conflict}<p class="note bad" role="alert" data-form-error>{err}</p>{/if}
</form>
