<script>
  import {onMount} from 'svelte';
  import {api, enc, outcomeUnknown, post} from '../lib/api.js';
  import {need, refreshBoard, refreshDetail, selectCard, submit, ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';
  import {MAX_CHILDREN, splitChildren} from '../lib/delegation.js';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import StatusMark from './StatusMark.svelte';

  let {card} = $props();
  let open = $state(false), rows = $state([]), owners = $state([]);
  let loading = $state(false), ownerError = $state(null), error = $state('');
  let splitButton = $state(), addButton = $state();
  let next = 0;
  const add = () => (rows = [...rows, {id: ++next, title: '', goal: '', deliverable: '', owner: '', files: ''}]);
  const path = $derived(`/cards/${enc(card.id)}/children`);
  const role = $derived(need('POST', path));
  const children = $derived(ui.detail?.children);
  const problem = $derived(ui.detail?.childrenError);
  const payload = $derived(splitChildren(rows, owners));
  // 2.08: say which fields keep Create disabled, per child, in the order of the form. splitChildren stays the authority on the payload.
  const uid = 'split-' + Math.random().toString(36).slice(2, 7);
  const names = list => list.length < 2 ? list.join('') : `${list.slice(0, -1).join(', ')} and ${list.at(-1)}`;
  const missing = $derived.by(() => {
    if (!open || payload) return '';
    if (loading) return 'Loading agent profiles.';
    if (ownerError) return 'Agent profiles could not be read. Retry profiles to choose owners.';
    if (!owners.length) return 'This project has no agent profiles to own a child card.';
    const known = new Set(owners.map(o => o.value));
    const lines = rows.map((row, i) => {
      const gaps = [!row.title.trim() && 'a title', !row.goal.trim() && 'a goal', !row.deliverable.trim() && 'a deliverable', !known.has(row.owner) && 'an owner'].filter(Boolean);
      return gaps.length ? `Child ${i + 1} needs ${names(gaps)}.` : '';
    }).filter(Boolean);
    return lines.join(' ') || 'Add at least one child card.';
  });
  const canSplit = $derived(!card.parent_id && !['running', 'paused', 'plan_ready', 'review', 'done', 'canceled', 'archived'].includes(card.status));

  const draft = {
    scope: 'card', label: 'child cards',
    dirty: () => open && rows.some(({id, ...fields}) => Object.values(fields).some(value => value?.trim())),
    discard: () => { open = false; rows = []; }
  };
  onMount(() => registerDraft(draft));

  async function loadOwners() {
    loading = true; ownerError = null;
    try {
      const result = await api(`/agents?project=${enc(card.project_id)}`);
      owners = result.agents.map(row => ({value: row.name, label: row.name}));
    } catch (e) { ownerError = e; }
    finally { loading = false; }
  }

  function show() {
    open = true; error = ''; rows = []; add();
    loadOwners();
  }

  function close() {
    open = false;
    splitButton?.focus();
  }
  const cancel = () => { if (allowDiscard(draft)) close(); };

  function remove(id) {
    rows = rows.filter(row => row.id !== id);
    addButton?.focus();
  }

  async function create(event) {
    event.preventDefault();
    if (!payload || role) return;
    error = '';
    const saved = await submit(async () => {
      const created = await post(path, {children: payload});
      open = false; // The rows are saved. The board read below can take time.
      if (ui.selected === card.id && ui.detail) {
        ui.detail.children = [...new Map([...(children ?? []), ...created].map(row => [row.card_id, row])).values()];
      }
      await refreshBoard();
      return created;
    }, 'Child cards created.', card.title);
    if (saved) close();
    else {
      error = ui.failure;
      // The cards can exist: read the list again, so that the operator can look before another press.
      if (outcomeUnknown(error)) refreshDetail();
    }
  }
</script>

{#if card.parent_id}
  <button class="btn small" onclick={() => selectCard(card.parent_id, 'overview')}>Open parent card</button>
{/if}
{#if problem?.status === 404}
  <p class="note warn slim" role="status">This controller does not report child cards.</p>
{:else if problem}
  <div class="note bad slim" role="alert">
    <p>{problem.message}</p>
    <button class="btn small" onclick={refreshDetail}>Retry child cards</button>
  </div>
{:else if canSplit || children?.length}
  <div class="stack tight">
    <h3>Child cards</h3>
    {#if children?.length}
      <ul class="plain stack tight" aria-label="Child cards">
        {#each children as child (child.card_id)}
          <li class="item-card">
            <div class="between"><button class="cell-title wrap-any" onclick={() => selectCard(child.card_id, 'overview')}>{redactText(child.title)}</button><StatusMark status={child.status} /></div>
            <p class="hint wrap-any">{redactText(child.owner)}</p>
            {#if child.deliverable}<p class="wrap-any">{redactText(child.deliverable)}</p>{/if}
          </li>
        {/each}
      </ul>
    {:else if children}<p class="hint">No child cards.</p>{/if}
    {#if canSplit && children}
      <div class="cluster">
        <button class="btn small" bind:this={splitButton} aria-expanded={open} onclick={open ? cancel : show} disabled={ui.busy || !!role}>Split into child cards</button>
        <RoleNeed need={role} what="split into child cards" />
      </div>
    {/if}
    {#if open && canSplit}
      <form class="form" aria-label="Child card assignments" onsubmit={create}>
        {#each rows as row, i (row.id)}
          <fieldset class="field item-card">
            <legend>Child {i + 1}</legend>
            <label class="field"><span>Title</span><input maxlength="160" bind:value={row.title} /></label>
            <label class="field"><span>Goal</span><textarea rows="2" maxlength="8000" bind:value={row.goal}></textarea></label>
            <label class="field"><span>Deliverable</span><input maxlength="2000" bind:value={row.deliverable} /></label>
            <Combo label="Owner" placeholder="Search agent profiles" options={owners} bind:value={row.owner} loading={loading} empty="No agent profiles for this project." error={ownerError?.message ?? ''} />
            <label class="field"><span>Files to claim (optional, one path per line)</span><textarea rows="2" bind:value={row.files}></textarea></label>
            {#if rows.length > 1}<button type="button" class="btn small" onclick={() => remove(row.id)}>Remove child {i + 1}</button>{/if}
          </fieldset>
        {/each}
        {#if ownerError}
          <p class="note bad slim" role="alert">{ownerError.message}</p>
          <button type="button" class="btn small" onclick={loadOwners}>Retry profiles</button>
        {/if}
        {#if error}<p class="note bad slim" role="alert" data-row-error>{#if outcomeUnknown(error)}Result not known. {error} The child cards can exist already. Check the list of child cards of this card first: a second Create can make duplicates. Your rows are kept.{:else}Child cards were not created: {error} Your rows are kept; correct them or press Create again.{/if}</p>{/if}
        {#if missing}<p class="hint" id="{uid}-missing" data-split-problem aria-live="polite">{missing}</p>{/if}
        <div class="cluster">
          <button type="button" class="btn" bind:this={addButton} onclick={add} disabled={ui.busy || rows.length >= MAX_CHILDREN}>Add child card</button>
          <button class="btn primary" disabled={ui.busy || !!role || !payload} aria-describedby={missing ? `${uid}-missing` : undefined}>Create child cards</button>
          <button type="button" class="btn" onclick={cancel} disabled={ui.busy}>Cancel split</button>
        </div>
      </form>
    {/if}
  </div>
{/if}
