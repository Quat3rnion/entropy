<script>
  import {untrack, tick} from 'svelte';
  import {api, enc, post, put} from '../lib/api.js';
  import {ui, need, cardChoices, selectCard, submit, refreshBoard} from '../lib/store.svelte.js';
  import {cardOptions, clock, redactText, relTime} from '../lib/format.js';
  import {goalDraft, goalInput, goalProgress, goalSpend, nextHeartbeat} from '../lib/goals.js';
  import {usd} from '../lib/spending.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import InfoNote from './InfoNote.svelte';
  import StatusMark from './StatusMark.svelte';

  let {project} = $props();
  let rows = $state(null), selected = $state(''), readError = $state(null), writeError = $state('');
  let editing = $state(null), draft = $state(goalDraft()), note = $state('');
  let owners = $state(null), ownerError = $state(''), panel = $state(), panelFocus = $state();
  let seq = 0, ownerSeq = 0;
  const listPath = $derived(`/projects/${enc(project)}/goals`);
  const role = $derived(need('POST', listPath));
  const disabled = $derived(ui.busy || !!role);
  const detail = $derived(rows?.find(row => row.id === selected));
  const availableCards = $derived(cardOptions(cardChoices().filter(card => !detail?.cards.some(link => link.id === card.id)))
    .map(row => ({...row, label: redactText(row.label)})));
  const payload = $derived(goalInput(draft, owners ?? []));
  const clean = value => redactText(String(value ?? ''));
  const stamp = value => relTime(value, ui.now);

  async function load(id) {
    const token = ++seq;
    try {
      const value = await api(`/projects/${enc(id)}/goals`);
      if (token !== seq) return;
      rows = value; readError = null;
    } catch (err) {
      if (token === seq) readError = err;
    }
  }
  async function loadOwners(id) {
    const token = ++ownerSeq;
    owners = null; ownerError = '';
    try {
      const value = await api(`/projects/${enc(id)}/agents`);
      if (token === ownerSeq) owners = value.map(agent => ({value: agent.name, label: clean(agent.name)}));
    } catch (err) {
      if (token === ownerSeq) ownerError = err.message;
    }
  }
  $effect(() => {
    const id = project;
    untrack(() => { load(id); });
    const timer = setInterval(() => load(id), 5000);
    return () => { clearInterval(timer); seq++; ownerSeq++; };
  });

  function openGoal(id) {
    selected = id; editing = null; note = ''; writeError = '';
    tick().then(() => panelFocus?.focus());
  }
  function closeGoal() {
    panel?.querySelector('[data-goal-row][aria-pressed="true"]')?.focus();
    selected = ''; editing = null; writeError = '';
  }
  function openForm(goal) {
    editing = goal?.id ?? ''; draft = goalDraft(goal); writeError = '';
    if (!goal) selected = '';
    loadOwners(project);
    tick().then(() => panelFocus?.focus());
  }
  async function write(fn, message) {
    writeError = '';
    return submit(async () => {
      // Drop any list response issued before the write.
      seq++;
      try {
        const result = await fn();
        if (result?.id) selected = result.id;
        await load(project);
        return result;
      } catch (err) {
        writeError = err.message;
        throw err;
      }
    }, message, detail?.title ?? 'Goals');
  }
  async function saveGoal(event) {
    event.preventDefault();
    if (!payload.data || disabled) return;
    const id = editing;
    const saved = await write(() => id ? put(`/goals/${enc(id)}`, payload.data) : post(listPath, payload.data),
      id ? 'Goal updated.' : 'Goal created.');
    if (saved) { editing = null; await tick(); panelFocus?.focus(); }
  }
  async function cancelEdit() {
    editing = null; writeError = '';
    await tick();
    if (detail) panelFocus?.focus();
    else panel?.querySelector('[data-new-goal]')?.focus();
  }
  async function action(name, body = {}) {
    const id = selected;
    const saved = await write(async () => {
      const result = await post(`/goals/${enc(id)}/${name}`, body, name === 'run' ? 120000 : undefined);
      if (name === 'run') await refreshBoard();
      return result;
    }, result => name === 'run' ? (result.ok ? 'Heartbeat finished.' : 'Heartbeat did not finish. See the goal.') : 'Goal updated.');
    if (saved && name === 'note') note = '';
    if (saved && ['complete', 'abandon', 'pause', 'resume'].includes(name)) { await tick(); panelFocus?.focus(); }
  }
</script>

<section class="panel" aria-labelledby="goals-h" data-goals bind:this={panel}>
  <header>
    <span class="cluster"><h2 id="goals-h">Goals {#if rows}<span class="count">{rows.length}</span>{/if}</h2>
      <InfoNote topic="standing goals">An owner agent checks progress on a schedule. Only an operator can close a goal.</InfoNote></span>
    <div class="cluster"><button class="btn small" onclick={() => load(project)}>Refresh goals</button>
      <button class="btn small primary" data-new-goal disabled={disabled || readError?.status === 404} onclick={() => openForm()}>New goal</button></div>
  </header>
  <div class="body stack">
    <RoleNeed need={role} what="Change goals" />
    {#if readError?.status === 404}
      <p class="note warn" role="status">This controller does not provide standing goals.</p>
    {:else if readError}
      <p class="note bad" role="alert">{readError.message}</p>
    {:else if rows === null}
      <p class="hint" role="status">Loading goals...</p>
    {:else if !rows.length && editing === null}
      <div class="empty left"><h3>No standing goals</h3><p>Create a goal to track long-running work.</p></div>
    {/if}
    {#if rows?.length}
      <ul class="plain stack tight goals-list">
        {#each rows as goal (goal.id)}
          {@const next = nextHeartbeat(goal)}
          <li class="item-card wrap-any">
            <div class="between"><button type="button" class="cell-title" data-goal-row aria-pressed={goal.id === selected} onclick={() => openGoal(goal.id)}>{clean(goal.title)}</button><span class="badge plain">{goal.status}</span></div>
            <dl class="kv small-kv">
              <dt>Progress</dt><dd>{goalProgress(goal)}</dd>
              <dt>Last heartbeat</dt><dd>{#if goal.last_heartbeat}<time datetime={goal.last_heartbeat.started_at} title={clock(goal.last_heartbeat.started_at)}>{stamp(goal.last_heartbeat.started_at)}</time>{:else}Not run{/if}</dd>
              <dt>Next heartbeat</dt><dd>{#if next}<time datetime={next}>{clock(next)}</time>{:else if goal.budget_pause}Paused by spending limit{:else if goal.status !== 'active'}Goal closed{:else if goal.schedule?.enabled === false}Paused{:else}Not scheduled{/if}</dd>
              <dt>Next action</dt><dd>{clean(goal.next_action) || 'Not recorded'}</dd>
              <dt>Linked cards</dt><dd>{goal.cards?.length ?? 'unknown'}</dd>
              <dt>Spend</dt><dd>{goalSpend(goal) + (goal.limit_usd == null ? '' : ` / ${usd(goal.limit_usd)}`)}</dd>
            </dl>
          </li>
        {/each}
      </ul>
    {/if}
    {#if editing !== null}
      <form class="form narrow" onsubmit={saveGoal}>
        <h3 tabindex="-1" bind:this={panelFocus}>{editing ? 'Edit goal' : 'New standing goal'}</h3>
        <label class="field"><span>Goal title</span><input required bind:value={draft.title} /></label>
        <label class="field"><span>Objective</span><textarea rows="3" required bind:value={draft.objective}></textarea></label>
        <label class="field"><span>Success criteria (one per line)</span><textarea rows="4" required bind:value={draft.criteria}></textarea></label>
        <Combo label="Owner agent" bind:value={draft.owner} options={owners ?? []} loading={!owners && !ownerError}
          error={ownerError} empty="No agents are registered in this project." placeholder="Search agents" />
        <Combo multiple label="Add linked cards" bind:values={draft.cardIds} options={availableCards}
          loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError}
          empty="No more cards to link in this project." placeholder="Search cards" />
        <div class="split">
          <label class="field"><span>Heartbeat schedule</span><select bind:value={draft.type}><option value="interval">Interval</option><option value="daily">Daily</option></select></label>
          {#if draft.type === 'daily'}<label class="field"><span>Daily time (UTC)</span><input type="time" required bind:value={draft.time} /></label>
          {:else}<label class="field"><span>Interval in seconds</span><input type="number" min="1" step="1" required bind:value={draft.seconds} /></label>{/if}
          <label class="field"><span>Spending limit (USD)</span><input inputmode="decimal" bind:value={draft.limit} placeholder="No limit" /></label>
        </div>
        {#if payload.problem}<p data-problem class="hint bad-t">{payload.problem}</p>{/if}
        <div class="cluster"><button class="btn primary" disabled={disabled || !payload.data}>Save goal</button>
          <button class="btn" type="button" onclick={cancelEdit}>Cancel edit</button></div>
      </form>
    {:else if detail}
      <div class="item-card stack wrap-any" data-goal-detail>
        <div class="between"><h3 tabindex="-1" bind:this={panelFocus}>{clean(detail.title)}</h3><button class="btn small ghost" onclick={closeGoal}>Close goal detail</button></div>
        <p>{clean(detail.objective)}</p>
        <p class="hint">Owner: {clean(detail.owner)}</p>
        {#if detail.budget_pause}<p class="note warn" role="status">{clean(detail.budget_pause)}</p>{/if}
        {#if detail.last_heartbeat?.ok === false}<p class="note warn" role="status">{clean(detail.last_heartbeat.detail)}</p>
        {:else if detail.last_heartbeat?.ok === null}<p class="note info" role="status">Heartbeat in progress.</p>{/if}
        <h4>Success criteria</h4>
        <ul class="plain stack tight">
          {#each detail.criteria as criterion (criterion.id)}
            <li><b>{criterion.checked ? 'Met' : 'Open'}:</b> {clean(criterion.text)}
              {#if criterion.evidence}<p class="hint">{clean(criterion.evidence)}</p>{/if}</li>
          {/each}
        </ul>
        <h4>Linked cards</h4>
        {#if detail.cards.length}
          <ul class="plain stack tight">
            {#each detail.cards as card (card.id)}
              <li class="cluster"><button class="btn small goal-card-link" onclick={() => selectCard(card.id)}>{clean(card.title)}</button><StatusMark status={card.status} /></li>
            {/each}
          </ul>
        {:else}<p class="hint">No linked cards.</p>{/if}
        <h4>Progress notes</h4>
        {#if detail.notes.length}
          <ol class="plain stack tight">
            {#each detail.notes as row (row.id)}
              <li><p class="hint">{clean(row.author)} ({row.source}) · <time datetime={row.at}>{stamp(row.at)}</time></p><p>{clean(row.text)}</p></li>
            {/each}
          </ol>
        {:else}<p class="hint">No progress notes yet.</p>{/if}
        <form class="form narrow" onsubmit={event => { event.preventDefault(); if (note.trim()) action('note', {text: note}); }}>
          <label class="field"><span>New progress note</span><textarea rows="2" bind:value={note}></textarea></label>
          <div><button class="btn small" disabled={disabled || !note.trim()}>Add progress note</button></div>
        </form>
        {#if detail.status === 'active'}
          <div class="cluster row-acts">
            <button class="btn small" {disabled} onclick={() => openForm(detail)}>Edit goal</button>
            {#if detail.schedule?.enabled}<button class="btn small" {disabled} onclick={() => action('pause')}>Pause heartbeats</button>
            {:else}<button class="btn small" {disabled} onclick={() => action('resume')}>Resume heartbeats</button>{/if}
            <button class="btn small" disabled={disabled || !!detail.budget_pause} onclick={() => action('run')}>Run heartbeat now</button>
            <ConfirmButton small label="Complete goal" confirmLabel="Confirm complete" {disabled} onconfirm={() => action('complete')} />
            <ConfirmButton small label="Abandon goal" confirmLabel="Confirm abandon" {disabled} onconfirm={() => action('abandon')} />
          </div>
        {/if}
      </div>
    {/if}
    {#if writeError}<p class="note bad" role="alert" data-row-error>{writeError}</p>{/if}
  </div>
</section>
