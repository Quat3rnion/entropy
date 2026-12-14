<script>
  // Actions valid for the card's status, with the typed operations of the kanban workflow.
  // The controller validates every one of them; a refused action shows its error.
  import {onMount} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import StatusMark from './StatusMark.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ContractPanel from './ContractPanel.svelte';
  import CardReview from './CardReview.svelte';
  import CardAutoReview from './CardAutoReview.svelte';
  import RunReview from './RunReview.svelte';
  import {publicationOwnsCard} from '../lib/publication.js';
  import {ui, cardChoices, cardAction, workflow, dispatchTick, moveCard, need} from '../lib/store.svelte.js';
  import {checkState} from '../lib/checks.js';
  import {statusActions, activeBlock, blockHistory, nextBlock, unblockTarget, openParentsOf, BLOCK_KINDS, BLOCK_RECURRENCE_LIMIT,
    contractFrom, completionMetadata, buildColumns, sectionOptions, missingChecks, recipientOptions, relTime, shortId} from '../lib/format.js';
  import {moveTarget} from '../lib/boardText.js';
  let {card, events, checks} = $props();

  const cards = $derived(cardChoices());
  const history = $derived(events ? blockHistory(events) : []);
  const block = $derived(events ? activeBlock(events, card.status) : null);
  const publicationOwns = $derived(publicationOwnsCard(card.publish));
  const actions = $derived(publicationOwns ? [] : statusActions(card));
  const contract = $derived(events ? contractFrom(events) : null);
  const recorded = $derived((checks ?? []).map(c => ({...c, state: checkState(c)})));
  const passedNames = $derived(recorded.filter(c => c.state === 'passed').map(c => c.name));
  const openParents = $derived(openParentsOf(card, cards));
  let review = $state(null);
  const reviewReadOnly = $derived(!!need('POST', '/cards/card/review/approve'));
  const legacyReview = $derived(!!review && !review.attempt_id && !reviewReadOnly);
  const hasReview = $derived(card.status === 'review' || !!review?.attempt_id || events?.some(event => event.kind.startsWith('review.')));
  const reviewers = $derived([{value: 'operator', label: 'operator', sub: 'this page: the human reviewer'},
    ...recipientOptions({agents: ui.agents ?? [], global: ui.agentsGlobal, runs: ui.runs ?? [], sessions: ui.sessions ?? []})]);

  // forms
  let goal = $state(''), approach = $state(''), acceptance = $state('');
  let kind = $state('needs_input'), reason = $state('');
  let reviewer = $state(''), rationale = $state('');
  let summary = $state(''), files = $state(''), verification = $state(''), risk = $state(''), retry = $state(''), passed = $state([]);
  let contractDraft = $state([]), addName = $state(''), contractFor = $state(''), contractBase = '';
  const resetForms = () => { moveTo = ''; goal = approach = acceptance = reason = rationale = summary = files = verification = risk = retry = addName = ''; kind = 'needs_input'; reviewer = ''; passed = []; contractFor = ''; };
  // Reset the forms only when another card is opened. `card` is replaced on every poll, so depend on the id value, not on the object.
  const cardId = $derived(card.id);
  $effect(() => { cardId; resetForms(); });
  // Start the contract editor from the recorded contract once per card.
  $effect(() => { if (events && contractFor !== card.id) { contractDraft = [...(contract?.checks ?? [])]; contractBase = JSON.stringify(contractDraft); contractFor = card.id; } });
  // Typed text in these forms is one card-scoped record: changing the card or the inspector tab asks before it is lost.
  // Only typed values count; a chosen section or block kind alone is not a draft. Nothing is written to browser storage.
  const workflowDraft = {scope: 'card', label: 'workflow form',
    dirty: () => [goal, approach, acceptance, reason, rationale, summary, files, verification, risk, retry, addName].some(v => v.trim()) || passed.length > 0
      || (contractFor === card.id && JSON.stringify(contractDraft) !== contractBase),
    discard: resetForms};
  onMount(() => registerDraft(workflowDraft));

  // Move to a section: the keyboard and touch alternative to dragging. The controller decides.
  let moveTo = $state('');
  const cols = $derived(buildColumns(ui.sections ?? [], [], {showArchived: true}).columns);
  const moveSection = $derived(cols.find(c => c.section.id === moveTo)?.section ?? null);
  const targetAction = $derived(moveSection && moveTarget(card, moveSection.status));
  const doMove = () => moveCard(card, moveSection.status);
  let handoff = $state(null), reviewPanel = $state(null), completionBlocker = $state(null), completingFrom = $state('');
  const completionHold = $derived(publicationOwns ? 'Publication controls this card. Check Publish for its status.'
    : card.status === 'plan_ready' ? 'Approve or reject the plan in Overview before completing this card.' : '');
  $effect(() => {
    if (ui.workflowTarget !== 'done') return;
    completingFrom = card.status;
    const field = completionHold ? completionBlocker : handoff ?? (card.status === 'review' ? reviewPanel : null);
    if (!field) return;
    field.focus();
    field.scrollIntoView({block: 'center'});
    ui.workflowTarget = '';
  });
  const closeMove = $derived(['canceled', 'archived'].includes(moveSection?.status));
  const preview = $derived(nextBlock(kind, reason.trim(), history));
  const target = $derived(unblockTarget(block?.sourcePhase, openParents.length));
  const required = $derived(contract?.checks ?? []);
  const missing = $derived(missingChecks(required, passed));
  const contractOpts = $derived([...new Set([...contractDraft, ...required, ...recorded.map(c => c.name)])].map(n => ({value: n, label: n, sub: required.includes(n) ? 'in the contract' : recorded.some(c => c.name === n) ? 'recorded on this card' : 'new name'})));
  const dupAdd = $derived(!!addName.trim() && contractDraft.includes(addName.trim()));
  function addCheck() { const n = addName.trim(); if (n && !n.includes(',') && !contractDraft.includes(n)) { contractDraft = [...contractDraft, n]; addName = ''; } }
  const label = a => ({specify: 'Specify', block: 'Block', unblock: 'Unblock', changes: 'Request changes', reopen: 'Reopen review', complete: 'Complete', archive: 'Archive', promote: 'Promote', ready: 'Ready', pause: 'Pause', resume: 'Resume', review: 'Request review', cancel: 'Cancel'}[a] ?? a);

  // A form that the controller accepted is no longer a draft: clear it, so a later tab change does not ask about sent text.
  const specify = async () => { if (await workflow('specify', {goal: goal.trim(), approach: approach.trim(), acceptance: acceptance.trim()}, r => `Specified. The card is now ${r.status}.`)) goal = approach = acceptance = ''; };
  const doBlock = async () => { if (await workflow('block', {kind, reason: reason.trim()}, r => `Block recorded (${kind}). The card is now ${r.status}.`)) reason = ''; };
  // The block record is read from events, which refresh after the action: capture the source phase first.
  const unblock = () => { const src = block?.sourcePhase; return workflow('unblock', {}, r => `Unblocked. The controller restored the card to ${r.status}${src ? ` (source phase ${src})` : ''}.`); };
  const changes = async () => { if (await workflow('changes', {reviewer, rationale: rationale.trim()}, r => `Changes requested by ${reviewer}. The card is now ${r.status}.`)) { reviewer = ''; rationale = ''; } };
  const reopen = () => workflow('reopen-review', {}, r => `Review reopened. The card is ${r.status}.`);
  const archive = () => workflow('archive', {}, r => `Archived. The card is now ${r.status}.`);
  const complete = async () => { if (await workflow('complete', {summary: summary.trim(), metadata: completionMetadata({changedFiles: files, verification, residualRisk: risk, retryNotes: retry, checksPassed: passed})}, r => `Completed. The card is now ${r.status}.`)) { summary = files = verification = risk = retry = ''; passed = []; } };
  const saveContract = async () => { const sent = JSON.stringify(contractDraft); if (await workflow('contract', {checks: [...contractDraft]}, () => `Completion contract set: ${contractDraft.length} required ${contractDraft.length === 1 ? 'check' : 'checks'}.`)) contractBase = sent; };
</script>

<div class="stack">
  <section class="stack tight" aria-label="Phase">
    <div class="cluster"><StatusMark status={card.status} /><span class="muted small">Actions the controller accepts from this phase:</span>
      {#each actions as a (a)}<span class="badge plain">{label(a)}</span>{:else}<span class="faint small">{publicationOwns || card.allowed_actions ? (card.status === 'archived' ? 'none (archived is final)' : 'none') : 'not reported'}</span>{/each}</div>
    <p class="hint">The controller enforces every transition.<InfoNote topic="the card lifecycle">Lifecycle: triage, todo, ready, running, then review, blocked or done, then archived. Canceled is the operator's stop. The controller enforces every transition.</InfoNote></p>
  </section>

  {#key ui.auth.principal?.id}
    <RunReview {card} {review} {publicationOwns} {events} />
  {/key}
  <CardAutoReview {card} {events} />

  <section class="stack tight" aria-label="Move">
    <div class="cluster"><h3>Move to a section</h3><InfoNote topic="moving to a section">Same as dragging the card on the Kanban board. The controller enforces the workflow and answers with the status it applied.</InfoNote></div>
    <Combo label="Section" bind:value={moveTo} options={sectionOptions(cols)} empty="No section exists." placeholder="Search sections" />
    {#if targetAction}<p class="note" class:warn={targetAction.action === 'blocked'}>{targetAction.hint}</p>{/if}
    <div>{#if closeMove}
      {#key moveSection.status}<ConfirmButton label="Move card" confirmLabel="Confirm move to {moveSection.status}" disabled={ui.busy || moveSection.status === card.status} onconfirm={doMove} small />{/key}
    {:else}<button class="btn small" disabled={ui.busy || !moveSection || moveSection.status === card.status || targetAction?.action === 'blocked'} onclick={doMove}>Move card</button>{/if}</div>
  </section>

  <section class="stack tight" aria-label="Block state">
    <h3>Block</h3>
    {#if !events}<p class="hint err">Card events could not be read, so block details are unknown.</p>
    {:else if block}
      <dl class="kv">
        <dt>Kind</dt><dd><span class="badge" data-tone="bad"><span class="shape" aria-hidden="true"></span>{block.kind}</span></dd>
        <dt>Reason</dt><dd class="pre-wrap">{block.reason}</dd>
        <dt>Recurrence</dt><dd>{block.count} of {BLOCK_RECURRENCE_LIMIT} {block.count >= BLOCK_RECURRENCE_LIMIT ? '(limit reached)' : '(limit sends the card to triage)'}</dd>
        <dt>Source phase</dt><dd>{block.sourcePhase ?? 'not reported'}</dd>
        <dt>Since</dt><dd><time datetime={block.at}>{relTime(block.at, ui.now)}</time></dd>
      </dl>
    {:else if card.status === 'triage' && history.at(-1)?.toTriage}<p class="note warn">This card returned to triage after block {history.at(-1).count} of {history.at(-1).kind} ("{history.at(-1).reason}"): the recurrence limit is {BLOCK_RECURRENCE_LIMIT}. Specify it again to continue.</p>
    {:else}<p class="hint">{card.status === 'todo' && openParents.length ? `Waiting on ${openParents.length} open ${openParents.length === 1 ? 'parent' : 'parents'}, not blocked. It is promoted when they close.` : 'No active block.'}</p>{/if}
    {#if history.length}
      <details class="disclosure"><summary>Block history <span class="count">{history.length}</span></summary>
        <div class="dbody"><ul class="plain">{#each [...history].reverse() as h (h.seq)}
          <li class="ev"><code>{h.kind}</code><span class="grow truncate" title={h.reason}>{h.reason}</span><span class="faint xs">count {h.count}{h.sourcePhase ? `, from ${h.sourcePhase}` : ''}{h.toTriage ? ', sent to triage' : ''}</span></li>{/each}</ul>
          <p class="hint">From the card's block events.<InfoNote topic="block history">Read from the card's block events. The API has no separate endpoint for block records.</InfoNote></p></div></details>
    {/if}
  </section>

  {#if actions.includes('specify')}
    <section class="stack tight" aria-label="Specify">
      <h3>Specify this card</h3>
      <p class="hint">Raw idea: {card.body || 'no description'}.<InfoNote topic="specifying" data-specify-note>Specifying records the goal, the approach and the acceptance criteria, and promotes the card to todo. The API stores the specification but serves back only the goal (in the card.specified event), so the approach and the acceptance criteria cannot be shown again here.</InfoNote></p>
      <form class="form" onsubmit={e => { e.preventDefault(); specify(); }}>
        <label class="field"><span>Goal</span><textarea rows="2" required bind:value={goal}></textarea></label>
        <label class="field"><span>Approach</span><textarea rows="3" bind:value={approach}></textarea></label>
        <label class="field"><span>Acceptance criteria</span><textarea rows="3" required bind:value={acceptance}></textarea></label>
        <div><button class="btn primary" disabled={ui.busy || !goal.trim() || !acceptance.trim()}>Specify and promote to todo</button></div>
      </form>
    </section>
  {/if}

  {#if actions.includes('promote')}
    <section class="stack tight" aria-label="Promote">
      <h3>Promote to ready</h3>
      {#if openParents.length}<p class="note warn">{openParents.length} open {openParents.length === 1 ? 'parent holds' : 'parents hold'} this card in todo. It is promoted automatically when they are done or archived, or when the last one is unlinked (Links tab).</p>
      {:else if review?.manual_rework}<p class="hint">Start the next run when the card is ready for rework.</p>
      {:else}<p class="hint">No open parent. A dispatch tick promotes eligible cards to Ready and starts agent runs for eligible cards in this project.<InfoNote topic="promotion" data-promote-note>Reading the board does not change card status. There is no per-card promote endpoint.</InfoNote></p>
        <div><button class="btn small" disabled={ui.busy} onclick={dispatchTick}>Run dispatch tick</button></div>{/if}
    </section>
  {/if}

  {#if actions.includes('block')}
    <section class="stack tight" aria-label="Block this card">
      <h3>Block this card</h3>
      <form class="form" onsubmit={e => { e.preventDefault(); doBlock(); }}>
        <div class="field"><span>Kind</span>
          <div class="seg scroll" role="group" aria-label="Block kind">{#each BLOCK_KINDS as k (k.id)}<button type="button" aria-pressed={kind === k.id} onclick={() => (kind = k.id)}>{k.label}</button>{/each}</div>
          <p class="hint">{BLOCK_KINDS.find(k => k.id === kind).help}</p></div>
        <label class="field"><span>Reason and rationale</span><textarea rows="3" required bind:value={reason}></textarea></label>
        {#if reason.trim()}<p class="note" class:warn={preview.toTriage}>This would be block number {preview.count} for the same kind and reason.
          {#if preview.toTriage}<b>The limit is {BLOCK_RECURRENCE_LIMIT}: the card goes to triage instead of blocked.</b>{:else if preview.count > 1}One more repeat reaches the limit.{:else}Repeating it {BLOCK_RECURRENCE_LIMIT - 1 > 1 ? 'again' : 'once'} sends the card to triage.{/if}</p>{/if}
        <div><button class="btn danger" disabled={ui.busy || !reason.trim()}>Block card</button></div>
      </form>
    </section>
  {/if}

  {#if actions.includes('unblock')}
    <section class="stack tight" aria-label="Unblock">
      <h3>Unblock</h3>
      <p class="note info">Expected result: <b>{target}</b>. {block?.sourcePhase ? `Source phase was ${block.sourcePhase}.` : 'The source phase is not reported by the events.'}
        {openParents.length ? ` ${openParents.length} open ${openParents.length === 1 ? 'parent keeps' : 'parents keep'} a non-review card in todo.` : ''} The controller decides; the notice after the action shows the status it returned.</p>
      <div><button class="btn primary" disabled={ui.busy} onclick={unblock}>Unblock</button></div>
    </section>
  {/if}

  {#if hasReview}
    <section class="stack tight" aria-label="Review" tabindex="-1" bind:this={reviewPanel}>
      <h3>Review</h3>
      <CardReview {card} bind:review />
      {#if legacyReview && actions.includes('changes')}
        <form class="form" onsubmit={e => { e.preventDefault(); changes(); }}>
          <Combo label="Reviewer" bind:value={reviewer} options={reviewers} empty="No reviewer can be offered." placeholder="Search reviewers" />
          <label class="field"><span>Rationale</span><textarea rows="3" required bind:value={rationale}></textarea></label>
          <p class="hint">Sends the card back to ready.<InfoNote topic="requesting changes">Routes the card back to ready, or to todo while a parent is open. It does not use up a block recurrence.</InfoNote></p>
          <div><button class="btn" disabled={ui.busy || !reviewer || !rationale.trim()}>Request changes</button></div>
        </form>
      {/if}
      {#if legacyReview && actions.includes('reopen')}
        <div class="cluster"><button class="btn small" disabled={ui.busy} onclick={reopen} title="The controller accepts this only while the card is in review">Reopen review</button>
          <InfoNote topic="reopening a review">Records review.reopened. The controller accepts it only while the card is in review.</InfoNote></div>
      {/if}
    </section>
  {/if}

  {#if completingFrom === card.status && completionHold}
    <p class="note warn" tabindex="-1" bind:this={completionBlocker}>{completionHold}</p>
  {:else if !completionHold && (actions.includes('complete') || completingFrom === card.status) && (card.status !== 'review' || legacyReview)}
    <section class="stack tight" aria-label="Complete">
      <h3>Complete this card</h3>
      <form class="form" onsubmit={e => { e.preventDefault(); complete(); }}>
        <label class="field"><span>Summary (handoff for dependent cards)</span><textarea rows="3" required bind:this={handoff} bind:value={summary}></textarea></label>
        <label class="field"><span>Changed files (one per line)</span><textarea rows="2" bind:value={files}></textarea></label>
        <label class="field"><span>Verification</span><textarea rows="2" bind:value={verification}></textarea></label>
        <label class="field"><span>Residual risk</span><input bind:value={risk}></label>
        <label class="field"><span>Retry notes</span><input bind:value={retry}></label>
        <Combo multiple label="Checks passed (recorded as passed on this card)" bind:values={passed} options={passedNames.map(n => ({value: n, label: n, sub: 'recorded passed'}))} loading={!checks && !events}
          empty="No check is recorded as passed on this card, so none can be claimed. A missing check is not_run." placeholder="Search recorded checks"
          hint="Only checks with a recorded pass can be listed. The controller compares this list with the contract." />
        {#if required.length}<p class="note" class:warn={missing.length}>{#if missing.length}<b>Contract requires {missing.length} more: {missing.join(', ')}.</b> Those are not_run or not selected. The controller will refuse completion; you may still submit to see its answer.{:else}Every required check is listed.{/if}</p>{/if}
        <div><button class="btn primary" disabled={ui.busy || !summary.trim()}>Complete card</button></div>
      </form>
    </section>
  {/if}

  {#if actions.includes('cancel')}
    <section class="stack tight" aria-label="Cancel card">
      <h3>Cancel</h3>
      <div><ConfirmButton label="Cancel card" confirmLabel="Confirm cancel" disabled={ui.busy} onconfirm={() => cardAction('cancel')} /></div>
    </section>
  {/if}

  {#if actions.includes('archive')}
    <section class="stack tight" aria-label="Archive">
      <h3>Archive</h3>
      <p class="hint">Archive is the recoverable close. An archived card satisfies its children's dependencies. The API has no unarchive.</p>
      <div><ConfirmButton label="Archive card" confirmLabel="Confirm archive" danger={false} disabled={ui.busy} onconfirm={archive} /></div>
    </section>
  {/if}

  <section class="stack tight" aria-label="Contract editor">
    <ContractPanel {events} {checks} compact />
    <h4>Edit the contract</h4>
    <form class="form" onsubmit={e => { e.preventDefault(); saveContract(); }}>
      <Combo multiple label="Required checks" bind:values={contractDraft} options={contractOpts} empty="No check name is known yet. Add one by name below." placeholder="Search known checks"
        hint="Choose from checks recorded on this card or in the contract, or add a new check by name." />
      <div class="inline-form"><label class="field"><span>New check name</span><input bind:value={addName} autocomplete="off" aria-describedby="chk-h"></label>
        <button type="button" class="btn small" disabled={!addName.trim() || addName.includes(',') || dupAdd} onclick={addCheck}>Add check</button></div>
      <p id="chk-h" class="hint" class:bad-t={dupAdd || addName.includes(',')}>{dupAdd ? 'That check is already listed.' : addName.includes(',') ? 'A check name cannot contain a comma.' : 'A check is a name, not an id. Saving replaces the whole contract.'}</p>
      <div><button class="btn" disabled={ui.busy}>Save contract</button></div>
    </form>
  </section>
</div>
