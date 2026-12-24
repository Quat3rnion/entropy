<script>
  import ConfirmButton from './ConfirmButton.svelte';
  import EditConflict from './EditConflict.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {onMount, tick} from 'svelte';
  import {api, enc, outcomeUnknown} from '../lib/api.js';
  import {conflictError} from '../lib/editConflict.js';
  import {redactText} from '../lib/format.js';
  import {PLAN_FIELDS, planFields, planDraft, planProblem, adoptPlan, decisionProblem} from '../lib/planMode.js';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {ui, need, submit, isBusy, refreshDetail, refreshBoard} from '../lib/store.svelte.js';

  let {card, onrunning} = $props();
  const plan = $derived(card.plan);
  const path = $derived(`/cards/${enc(card.id)}/plan`);
  const role = $derived(need('PATCH', path));
  let fields = $state(planFields()), editing = $state(false), editRevision = $state(0), comment = $state(''), original = '', deciding = false;
  let error = $state(''), conflict = $state(null), heading = $state();
  const busy = $derived(isBusy(`card:${card.id}`));
  const draft = $derived(planDraft(fields));
  const problem = $derived(planProblem(draft));
  const approveProblem = $derived(decisionProblem(comment, false));
  const rejectProblem = $derived(decisionProblem(comment, true));
  const waiting = $derived(card.status === 'plan_ready');

  // The text of a decision that is on its way is not a draft: a run can take minutes after the approval.
  const edited = {label: 'card plan', dirty: () => editing && JSON.stringify(fields) !== original, discard: () => { editing = false; }};
  onMount(() => registerDraft({scope: 'inspector', label: 'card plan', dirty: () => (!!comment.trim() && !deciding) || edited.dirty(), discard: () => { comment = ''; editing = false; }}));
  function cancelEdit() { if (allowDiscard(edited)) { editing = false; heading?.focus(); } }

  // The plan changed before the save (409), or no answer came. Read it again: the edit continues from the newer plan and keeps the typed
  // text. Nothing is sent here. Returns 'saved' when the plan already has this text, 'newer' when the form took a newer version.
  async function takeNewer(id, sent) {
    const newer = (await api(`/cards/${enc(id)}`).catch(() => null))?.plan;
    if (id !== card.id || !newer?.draft || newer.state !== 'ready' || newer.revision === editRevision) return '';
    if (JSON.stringify(planFields(newer.draft)) === JSON.stringify(planFields(sent))) return 'saved';
    const next = adoptPlan($state.snapshot(fields), JSON.parse(original), newer);
    fields = next.fields; original = JSON.stringify(next.original); editRevision = next.revision; conflict = {rows: next.rows};
    return 'newer';
  }
  function useNewer() {
    if (!allowDiscard({...edited, discard: () => { fields = JSON.parse(original); }})) return;
    conflict = null; heading?.focus();
  }

  function edit() {
    error = ''; conflict = null;
    fields = planFields(plan.draft);
    original = JSON.stringify(fields);
    editRevision = plan.revision;
    editing = true;
  }
  async function send(action, run = true) {
    const id = card.id, title = card.title, key = `card:${id}`, edit = action === 'edit';
    if (role || isBusy(key)) return;
    const payload = edit ? {revision: editRevision, draft} : {revision: plan.revision, comment, ...(run ? {} : {run:false})};
    error = ''; deciding = !edit;
    if (!edit && run) onrunning?.(id, true);
    // 1.06: the card key, not the global lock. A run elsewhere does not block this decision; a second press here starts nothing.
    let failure = 'This card already has an action in progress. Wait for it to finish.';
    try {
      const ok = await submit(async () => {
        failure = '';
        try {
          const result = await api(edit ? path : `${path}/${action}`, {method: edit ? 'PATCH' : 'POST', body: JSON.stringify(payload), timeout: edit ? 12000 : 600000});
          await Promise.all([refreshBoard(), id === ui.selected && refreshDetail()]);
          ui.transcriptRev = (ui.transcriptRev ?? 0) + 1;
          if (!edit && result.error && id === card.id) error = result.error;
          return result;
        } catch (e) {
          failure = e.message;
          const found = edit && (e.status === 409 || e.unknown) ? await takeNewer(id, payload.draft) : '';
          if (found === 'saved') { await Promise.all([refreshBoard(), id === ui.selected && refreshDetail()]); return; }
          if (found !== 'newer') throw e;
          failure = '';
          throw conflictError('The plan changed after you opened it. Your edit is not saved; the newer version is shown.', e);
        }
      }, edit ? 'Plan saved.' : action === 'approve' ? 'Plan approved.' : 'Plan rejected.', title,
      {key, label: edit ? `Saving plan for ${title}` : action === 'approve' ? (run ? `Approving and running ${title}` : `Approving plan for ${title}`) : `Rejecting plan for ${title}`});
      if (id !== card.id) return;
      if (!ok) {
        error = failure;
        if (id === ui.selected) refreshDetail();
      } else {
        editing = false;
        if (!edit) comment = '';
        await tick();
        heading?.focus();
      }
    } finally {
      deciding = false;
      if (!edit && run) onrunning?.(id, false);
    }
  }
</script>

<section class="item-card" aria-labelledby="card-plan-heading" data-card-plan>
  <h3 id="card-plan-heading" tabindex="-1" bind:this={heading}>{plan.recipe_gate ? 'Recipe approval' : 'Plan'}</h3>
  {#if waiting}
    <p class="note info slim" role="status">{plan.recipe_gate ? 'The recipe waits for approval before it continues.' : 'The card waits for plan approval. No changes can run yet.'}</p>
  {:else if plan.state === 'approved'}
    <p class="hint">Approved plan, revision {plan.revision}.</p>
    {#if plan.approval_comment}<p class="pre-wrap wrap-any">{redactText(plan.approval_comment)}</p>{/if}
  {:else if plan.comment}
    <p class="hint">Operator feedback on the rejected plan:</p>
    <p class="pre-wrap wrap-any">{redactText(plan.comment)}</p>
  {:else}
    <p class="hint">The agent can read but cannot change the project during planning.</p>
  {/if}

  {#if editing}
    {#if !waiting}<p class="note warn slim" role="status" data-plan-closed>The card does not wait for plan approval now, so this edit cannot be saved. Your text stays here until you select Cancel edit.</p>{/if}
    <form class="form" aria-label="Edit card plan" onsubmit={event => { event.preventDefault(); if (!problem && waiting) send('edit'); }}>
      <p class="hint">Enter one item per line.</p>
      {#each Object.entries(PLAN_FIELDS) as [key, label] (key)}
        <label class="field"><span>{label}</span><textarea rows="3" bind:value={fields[key]} disabled={busy} readonly={!waiting}></textarea></label>
      {/each}
      {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
      {#if conflict && waiting}{#key conflict}<EditConflict what="plan" save="Save plan" rows={conflict.rows.map(r => ({...r, value: redactText(r.value)}))} disabled={busy} onuse={useNewer} />{/key}{/if}
      <div class="cluster">
        <button class="btn small primary" disabled={busy || !!role || !!problem || !waiting}>Save plan</button>
        <button class="btn small" type="button" disabled={busy} onclick={cancelEdit}>Cancel edit</button>
      </div>
    </form>
  {/if}
  {#if !(editing && waiting) && plan.draft && plan.state !== 'planning'}
    <div class="stack tight">
      {#each Object.entries(PLAN_FIELDS) as [key, label] (key)}
        <div>
          <h4>{label}</h4>
          {#if plan.draft[key].length}
            {#if key === 'steps'}<ol>{#each plan.draft[key] as line}<li class="wrap-any">{redactText(line)}</li>{/each}</ol>
            {:else}<ul>{#each plan.draft[key] as line}<li class="wrap-any">{redactText(line)}</li>{/each}</ul>{/if}
          {:else}<p class="hint">None listed.</p>{/if}
        </div>
      {/each}
    </div>
  {/if}

  {#if waiting && !editing}
    <label class="field">
      <span>Decision comment (required to reject)</span>
      <textarea rows="2" bind:value={comment} disabled={busy || !!role}></textarea>
    </label>
    {#if approveProblem}<p class="hint bad-t" data-problem>{approveProblem}</p>{/if}
    <div class="cluster">
      {#if !plan.recipe_gate}<button class="btn small" disabled={busy || !!role} onclick={edit}>Edit plan</button>{/if}
      <button class="btn small primary" disabled={busy || !!role || !!approveProblem} onclick={() => send('approve')}>Approve and run</button>
      <button class="btn small" disabled={busy || !!role || !!approveProblem} onclick={() => send('approve', false)}>{plan.recipe_gate ? 'Approve only' : 'Approve plan only'}</button>
      <ConfirmButton small label={plan.recipe_gate ? 'Reject and cancel recipe' : 'Reject plan'} confirmLabel="Confirm rejection" disabled={busy || !!role || !!rejectProblem} onconfirm={() => send('reject')} />
      <RoleNeed need={role} what="changing the plan" />
    </div>
  {/if}
  {#if error}{@const unknown = outcomeUnknown(error)}<p class="note {unknown ? 'warn' : 'bad'}" role="alert" data-row-error>{#if unknown}<b>Result not known.</b>{' '}{/if}{error}{#if unknown && (editing || comment.trim())}{' '}Your text is still here.{/if}</p>{/if}
</section>
