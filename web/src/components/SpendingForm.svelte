<script>
  import {registerDraft} from '../lib/unsaved.js';
  import {onMount} from 'svelte';
  import {api, enc, put, post} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, refreshDetail, cardSpendingOf} from '../lib/store.svelte.js';
  import {spendingEditWarning, limitPayload, limitProblem, spendLabel, usd} from '../lib/spending.js';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';

  // The caller keys this form by its scope so changing projects/cards does
  // not carry an unsaved value or a pending read into another form.
  let {id, project = false, name = ''} = $props();
  const path = $derived(`/${project ? 'projects' : 'cards'}/${enc(id)}/spending`);
  const role = $derived(need('PUT', path));
  let row = $state(null), loaded = $state(false), error = $state(''), writeError = $state(''), absent = $state(false);
  let total = $state(''), daily = $state(''), block = $state(false);
  let reviewing = $state(false), confirmation = $state(null), changed = $state('');
  const cap = $derived(row?.parent_remaining_usd);
  const pause = $derived(project ? null : (cardSpendingOf(id) ? cardSpendingOf(id).paused : row?.paused));
  const ownEditWarning = $derived(spendingEditWarning(cardSpendingOf(id) ?? row, true));
  const problem = $derived(limitProblem(total, cap) || (project ? limitProblem(daily) : ''));
  const payload = $derived(limitPayload(total, project ? daily : undefined, block));
  const dirty = $derived(row && Object.keys(payload).some(k => payload[k] !== row.limits[k]));
  let readToken = 0;

  const stored = (data, limits) => Object.keys(limits).every(k => (limits[k] ?? null) === (data.limits[k] ?? null));
  const field = value => String(value ?? '');
  // Another operator can save a limit while this form is open, and a save sends every limit. Fields without an edit take the new value.
  function adopt(latest) {
    const before = row.limits, now = latest.limits, list = [];
    if ((before.limit_usd ?? null) !== (now.limit_usd ?? null)) {
      list.push(`${project ? 'project' : 'card'} limit ${now.limit_usd == null ? 'off' : usd(now.limit_usd)}`);
      if (total === field(before.limit_usd)) total = field(now.limit_usd);
    }
    if (project && (before.daily_limit_usd ?? null) !== (now.daily_limit_usd ?? null)) {
      list.push(`daily limit ${now.daily_limit_usd == null ? 'off' : usd(now.daily_limit_usd)}`);
      if (daily === field(before.daily_limit_usd)) daily = field(now.daily_limit_usd);
    }
    if (project && (before.block_unpriced === true) !== (now.block_unpriced === true)) {
      list.push(`pause on unpriced calls ${now.block_unpriced ? 'on' : 'off'}`);
      if (block === (before.block_unpriced === true)) block = now.block_unpriced === true;
    }
    row = latest;
    changed = list.join(', ');
    return list.length > 0;
  }
  function apply(data) {
    row = data; changed = '';
    total = String(data.limits.limit_usd ?? '');
    daily = String(data.limits.daily_limit_usd ?? '');
    block = data.limits.block_unpriced === true;
  }
  async function load() {
    const token = ++readToken;
    error = ''; absent = false;
    try { const data = await api(path); if (token === readToken) apply(data); }
    catch (e) { if (token === readToken) { error = e.message; absent = e.status === 404; } }
    finally { if (token === readToken) loaded = true; }
  }
  onMount(() => { load(); return () => { readToken++; }; });
  onMount(() => registerDraft({get scope() { return project ? 'view' : 'card'; }, label: 'spending limits', dirty: () => !!dirty && !role, discard: () => apply(row)}));
  async function stage(once, confirmed = false) {
    if (role || ui.busy || reviewing || (!once && (problem || !dirty))) return;
    const token = ++readToken;
    reviewing = true; writeError = ''; changed = '';
    try {
      const latest = await api(path);
      if (token !== readToken) return;
      if (!once && !stored(row, payload) && stored(latest, payload)) { apply(latest); return; }
      if (!once && adopt(latest)) return;
      const warning = spendingEditWarning(latest, once);
      if (warning && !confirmed) confirmation = {once, warning};
      else await write(once);
    } catch (e) { if (token === readToken) writeError = e.message; }
    finally { reviewing = false; }
  }
  async function write(once) {
    if (role || ui.busy || (!once && (problem || !dirty))) return;
    writeError = '';
    await submit(async () => {
      try {
        if (once) { await post(`${path}/resume`, {}); await load(); }
        else {
          const sent = payload;
          let data;
          try { data = await put(path, sent); }
          catch (e) {
            // Without an answer the save can be complete.
            data = e.unknown && await api(path).catch(() => null);
            if (!data || !stored(data, sent)) throw e;
          }
          apply(data);
        }
        await Promise.all([refreshBoard(), refreshDetail()]);
      } catch (e) { writeError = e.message; throw e; }
    }, once ? 'The card can make one provider request.' : 'Spending limits saved.', name);
  }
</script>

<div class="stack tight" data-spending-form>
  {#if error}
    <div class="note {absent ? 'warn' : 'bad'} slim" role={absent ? 'status' : 'alert'}>
      {absent ? 'This controller does not have spending limits.' : error}
      {#if !absent}<button class="btn small" onclick={load}>Retry</button>{/if}
    </div>
  {:else if !loaded}
    <p class="hint" role="status">Loading spending limits...</p>
  {:else if row}
    {#if project}
      <dl class="kv">
        <dt>Recorded spend: model calls, provider image and search</dt><dd>{spendLabel(row.spend) || 'No recorded calls'}</dd>
        <dt>Today (UTC)</dt><dd>{spendLabel(row.daily_spend) || 'No recorded calls'}</dd>
      </dl>
    {/if}
    {#if pause}
      <div class="note warn slim" role="status" data-spending-paused>
        <p><b>Spending paused.</b> {pause} Raise the applicable limit or allow one more provider request.</p>
        {#if ownEditWarning}<p>{ownEditWarning}</p>{/if}
        <div class="cluster">
          {#if ownEditWarning}
            <button class="btn small" disabled={ui.busy || reviewing || !!role} onclick={() => stage(true)}>Resume once</button>
          {:else}
            <ConfirmButton small danger={false} label="Resume once" confirmLabel="Allow one request"
              disabled={ui.busy || reviewing || !!role} onconfirm={() => stage(true)} />
          {/if}
        </div>
      </div>
    {/if}
    {#if cap != null}<p class="hint">Parent budget remaining: {usd(cap)} USD.</p>{/if}
    <form class="form narrow" aria-label={project ? 'Project spending limits' : 'Card spending limit'}
      onsubmit={e => { e.preventDefault(); stage(false); }}>
      <label class="field"><span>{project ? 'Project limit (USD)' : 'Card limit (USD)'}</span>
        <input inputmode="decimal" bind:value={total} disabled={ui.busy || !!role} placeholder="No limit" />
      </label>
      {#if project}
        <label class="field"><span>Daily project limit (USD)</span>
          <input inputmode="decimal" bind:value={daily} disabled={ui.busy || !!role} placeholder="No daily limit" />
        </label>
        <label class="check"><input type="checkbox" bind:checked={block} disabled={ui.busy || !!role} /> Pause on unpriced calls when a limit applies</label>
      {/if}
      {#if changed}<p class="note warn slim" role="status" data-draft-conflict>The saved limits changed while you edited them: {changed}. Nothing was saved. Fields that you did not change show the new values. Check the limits, then save again to use the values in this form.</p>{/if}
      {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
      {#if writeError}<p class="note bad slim" role="alert" data-row-error>{writeError}</p>{/if}
      <div class="cluster"><button class="btn primary" disabled={ui.busy || reviewing || !!role || !!problem || !dirty}>Save {project ? 'project limits' : 'card limit'}</button>
        <RoleNeed need={role} what="spending limits" />
        <InfoNote topic="spending limits">Limits cover model calls, provider image and search. The controller checks recorded spend before each of these calls. It warns at 80%. Leave an amount blank for no limit. Daily limits reset at midnight UTC.</InfoNote>
      </div>
    </form>
  {/if}
</div>

{#if confirmation}
  <Dialog title={confirmation.once ? 'Resume once?' : 'Change the spending limit?'} onclose={() => (confirmation = null)}>
    <p class="note warn">{confirmation.warning}</p>
    {#snippet foot()}
      <button class="btn" data-autofocus onclick={() => (confirmation = null)}>Cancel</button>
      <button class="btn danger" disabled={ui.busy || !!role} onclick={() => {
        const {once} = confirmation; confirmation = null; stage(once, true);
      }}>{confirmation.once ? 'Resume once and discard edits' : 'Save and accept edit loss'}</button>
    {/snippet}
  </Dialog>
{/if}
