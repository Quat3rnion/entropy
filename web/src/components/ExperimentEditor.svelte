<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import {beginRevision} from '../lib/experiment.js';
  import {newBatchId} from '../lib/best-of.js';
  import Combo from './Combo.svelte';
  import GitDiff from './GitDiff.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let {exp, actor, send, busy, launching, editable, name = $bindable('')} = $props();
  let draft = $state(null), history = $state(''), original = '';
  const names = $derived(Object.keys(exp.variants));
  const variant = $derived(Object.hasOwn(exp.variants, name) ? exp.variants[name] : null);
  const latest = $derived(variant?.snapshots.at(-1));
  const snapshot = $derived(variant?.snapshots[Number(history || -1)] ?? latest);
  const conflict = $derived(draft && (draft.parent ? exp.variants[draft.name]?.snapshots.at(-1)?.revision !== draft.parent : Object.hasOwn(exp.variants, draft.name.trim())));
  const dirty = () => !!draft && (draft.patch !== original || (!draft.parent && !!draft.name));
  const discard = () => { draft = null; };
  onMount(() => registerDraft({scope:'card', label:'the variant patch', dirty, discard}));
  function start(copy) {
    draft = copy ? beginRevision(name,variant,actor) : {name:'',patch:''};
    original = draft.patch;
  }
  async function save() {
    if (conflict || !draft.patch.trim() || !draft.name.trim()) return;
    const next = draft.parent ? draft.name : draft.name.trim();
    if (await send('variant',{...draft, name:next})) {
      name = next; history = ''; discard();
    }
  }
</script>

<svelte:window onbeforeunload={event => { if (dirty()) { event.preventDefault(); event.returnValue = true; } }} />
<section class="panel" data-experiment-editor>
  <header><h3>Variants and patches</h3>
    {#if editable && !draft}<button class="btn small" disabled={busy} onclick={() => start(false)}>New variant</button>{/if}
  </header>
  <div class="body">
    {#if draft}
      <form class="form" onsubmit={e => { e.preventDefault(); save(); }}>
        <label class="field"><span>Variant name</span><input bind:value={draft.name} disabled={!!draft.parent || busy} required /></label>
        {#if draft.parent}<p class="hint">Parent <code>{draft.parent}</code></p>{/if}
        <label class="field"><span>Unified patch</span>
          <textarea class="mono" rows="12" spellcheck="false" autocapitalize="off" autocomplete="off" bind:value={draft.patch} disabled={busy} required></textarea>
        </label>
        <p class="hint">The editor does not change the checkout. Saving adds an immutable revision and cancels unused agent approvals for this variant.</p>
        {#if conflict}<p class="note warn" role="alert">{draft.parent ? 'The revision changed. Copy your patch before you reload the latest revision.' : 'This name is already in use. Choose another name.'}</p>{/if}
        <div class="cluster">
          <button class="btn primary small" disabled={busy || !editable || conflict || !draft.name.trim() || !draft.patch.trim() || !dirty()}>Save revision</button>
          <button class="btn small" type="button" disabled={busy} onclick={() => { if (!dirty() || confirm('Discard this patch?')) discard(); }}>Cancel edit</button>
        </div>
        {#if draft.patch}<details class="disclosure"><summary>Preview diff</summary><GitDiff patch={draft.patch} /></details>{/if}
      </form>
    {:else}
      <Combo label="Variant" options={names.map(value => ({value,label:value}))} value={name} onchange={value => { name = value; history = ''; }} empty="No saved variants." />
      {#if latest}
        <p class="hint">Author: {variant.author}</p>
        <Combo label="Revision history" value={history || String(variant.snapshots.length-1)}
          options={variant.snapshots.map((s,i) => ({value:String(i),label:`${i+1} · ${s.revision}`})).reverse()} onchange={value => history = value} />
        <p class="mono">{snapshot.revision}</p>
        {#if editable && variant.author === actor && snapshot === latest}
          <div class="cluster">
            <button class="btn small" disabled={busy} onclick={() => start(true)}>Edit patch</button>
            {#if exp.contract}
              {#key JSON.stringify([name,latest.revision,exp.contract])}
                <ConfirmButton small danger={false} label="Run revision" confirmLabel="Confirm run" disabled={busy || launching}
                  onconfirm={() => send('run',{variant:name,revision:latest.revision,key:newBatchId()})} />
              {/key}
            {/if}
          </div>
        {/if}
        <GitDiff patch={snapshot.patch} />
      {/if}
    {/if}
  </div>
</section>
