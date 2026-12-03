<script>
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {tick} from 'svelte';
  import {api, enc} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {PLAN_FIELDS, planFields, planDraft, planProblem, decisionProblem} from '../lib/planMode.js';
  import {ui, need, submit, refreshDetail, refreshBoard} from '../lib/store.svelte.js';

  let {card, onrunning} = $props();
  const plan = $derived(card.plan);
  const path = $derived(`/cards/${enc(card.id)}/plan`);
  const role = $derived(need('PATCH', path));
  let fields = $state(planFields()), editing = $state(false), editRevision = $state(0), comment = $state('');
  let error = $state(''), busy = $state(false), heading = $state();
  const draft = $derived(planDraft(fields));
  const problem = $derived(planProblem(draft));
  const approveProblem = $derived(decisionProblem(comment, false));
  const rejectProblem = $derived(decisionProblem(comment, true));
  const waiting = $derived(card.status === 'plan_ready');

  function edit() {
    error = '';
    fields = planFields(plan.draft);
    editRevision = plan.revision;
    editing = true;
  }
  async function send(action, run = true) {
    if (role || busy) return;
    const id = card.id, edit = action === 'edit';
    const payload = edit ? {revision: editRevision, draft} : {revision: plan.revision, comment, ...(run ? {} : {run:false})};
    busy = true; error = '';
    if (!edit && run) onrunning?.(id, true);
    try {
      const ok = await submit(async () => {
        const result = await api(edit ? path : `${path}/${action}`, {method: edit ? 'PATCH' : 'POST', body: JSON.stringify(payload), timeout: edit ? 12000 : 600000});
        await Promise.all([refreshBoard(), id === ui.selected && refreshDetail()]);
        ui.transcriptRev = (ui.transcriptRev ?? 0) + 1;
        if (!edit && result.error) error = result.error;
        return result;
      }, edit ? 'Plan saved.' : action === 'approve' ? 'Plan approved.' : 'Plan rejected.', card.title);
      if (!ok) {
        error = ui.failure;
        if (id === ui.selected) refreshDetail();
      } else {
        editing = false;
        if (!edit) comment = '';
        await tick();
        heading?.focus();
      }
    } finally {
      busy = false;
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

  {#if editing && waiting}
    <form class="form" aria-label="Edit card plan" onsubmit={event => { event.preventDefault(); if (!problem) send('edit'); }}>
      <p class="hint">Enter one item per line.</p>
      {#each Object.entries(PLAN_FIELDS) as [key, label] (key)}
        <label class="field"><span>{label}</span><textarea rows="3" bind:value={fields[key]} disabled={busy}></textarea></label>
      {/each}
      {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
      <div class="cluster">
        <button class="btn small primary" disabled={ui.busy || busy || !!role || !!problem}>Save plan</button>
        <button class="btn small" type="button" disabled={busy} onclick={() => { editing = false; heading?.focus(); }}>Cancel edit</button>
      </div>
    </form>
  {:else if plan.draft && plan.state !== 'planning'}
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
      {#if !plan.recipe_gate}<button class="btn small" disabled={ui.busy || busy || !!role} onclick={edit}>Edit plan</button>{/if}
      <button class="btn small primary" disabled={ui.busy || busy || !!role || !!approveProblem} onclick={() => send('approve')}>Approve and run</button>
      <button class="btn small" disabled={ui.busy || busy || !!role || !!approveProblem} onclick={() => send('approve', false)}>{plan.recipe_gate ? 'Approve only' : 'Approve plan only'}</button>
      <ConfirmButton small label={plan.recipe_gate ? 'Reject and cancel recipe' : 'Reject plan'} confirmLabel="Confirm rejection" disabled={ui.busy || busy || !!role || !!rejectProblem} onconfirm={() => send('reject')} />
      <RoleNeed need={role} what="changing the plan" />
    </div>
  {/if}
  {#if error}<p class="note bad" role="alert" data-row-error>{error}</p>{/if}
</section>
