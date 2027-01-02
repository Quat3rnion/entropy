<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import StateArt from './StateArt.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  // Ultra-plan mode (card t_91ba88ec), slice 3: the plan review surface. A plan artifact is a
  // Markdown deliverable the planning agents draft for the operator. The list and the detail follow
  // the Knowledge plans tab; the edit/approve/reject state machine follows CardPlan: every write
  // carries the revision this panel last saw, a stale one surfaces the controller's 409 and shows the
  // server copy; an open edit stays open beside it, and the operator chooses. Mutations are Operator-gated by the route hints.
  // The final slice adds the card-graph preview: the proposed tree renders as a ghost graph (the
  // board's GraphView, nothing written), and generation carries the reviewed revision the preview
  // showed, exactly like the optimistic-revision contract everywhere else in this view.
  import NoProject from './NoProject.svelte';
  import InfoNote from './InfoNote.svelte';
  import Markdown from './Markdown.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import GraphView from './GraphView.svelte';
  import {onMount, tick} from 'svelte';
  import {ui, need, submit, isBusy, cardChoices} from '../lib/store.svelte.js';
  import {conflictError} from '../lib/editConflict.js';
  import {api, post, enc, outcomeUnknown} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {redactText, shortId, relTime, clock} from '../lib/format.js';
  import {openPlanList, takePlanListFocus} from '../lib/planLists.js';
  import {listDetail} from '../lib/listDetail.js';
  import {
    stateLabel, actionLabel, outcomeLabel, canDraft, canEdit, canDecide, lockReason,
    createProblem, decisionProblem, ceilingPayload, spendText, ceilingText, isConflict,
    canGenerate, cardGraphCards
  } from '../lib/planReview.js';

  let {inspectGeneratedCard} = $props();
  const cardTitles = $derived(new Map(cardChoices().map(card => [card.id, card.title])));
  function followCard(event, id) {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || event.button !== 0) return;
    event.preventDefault();
    inspectGeneratedCard(id, event.currentTarget);
  }
  let plans = $state(null); // null: not loaded yet; array: the controller's list, full artifacts included
  let plansError = $state('');
  let selPlan = $state(''); // chosen only from the loaded rows; there is no ID entry anywhere
  let showNew = $state(false);
  let nTitle = $state(''), nPrompt = $state(''), nCeiling = $state('');
  let editing = $state(false), draftMd = $state(''), editRevision = $state(''), conflict = $state(false);
  let rationale = $state('');
  let drafting = $state({}); // plan id -> true while a draft request from this tab runs
  let error = $state('');
  let heading = $state();
  let loadSeq = 0, scope = 0;
  // The card-graph preview (final slice). `graph` is the controller's preview payload for the
  // selected plan or null; it carries the revision it was computed from, and generation sends
  // exactly that revision, so a plan that moved on is refused by the controller like every
  // other optimistic-revision write in this view.
  let graph = $state(null);
  let graphError = $state('');
  let graphBusy = $state(false);
  // The reviewer the controller will record: the signed-in principal, or "operator" while sign-in is off.
  const reviewer = $derived(ui.auth.required ? ui.auth.principal?.name ?? '' : 'operator');
  const P = () => enc(ui.project);

  const load = polledRead(async () => {
    const project = ui.project;
    if (!project) { plans = null; plansError = ''; return; }
    const seq = ++loadSeq;
    try {
      const list = await api(`/projects/${P()}/plans`);
      if (seq !== loadSeq || project !== ui.project) return;
      plans = Array.isArray(list) ? list : [];
      plansError = '';
    } catch (e) {
      if (seq !== loadSeq || project !== ui.project) return;
      plans = null;
      plansError = e.message;
    }
  });
  $effect(() => {
    ui.project;
    selPlan = draftMd = editRevision = rationale = error = '';
    nTitle = nPrompt = nCeiling = ''; showNew = editing = conflict = false;
    clearGraph(); plans = null; plansError = ''; load();
    return () => { scope++; loadSeq++; };
  });
  onMount(() => { const t = setInterval(() => { if (!document.hidden) load.tick(); }, 5000); return () => clearInterval(t); });
  // 2.01: arriving from the Knowledge plan list puts focus on this list's heading.
  let listHeading = $state();
  const planNav = listDetail();
  let planDetail = $state(), showBack = $state(false);
  async function pickPlan(id, opener) {
    if (selPlan !== id) {
      if (!allowDiscard(reviewDraft)) return;
      selPlan = id; editing = conflict = false; rationale = ''; error = ''; clearGraph();
    }
    showBack = await planNav.reveal({list: listHeading, detail: () => planDetail, opener, show: tick});
  }
  onMount(() => { if (takePlanListFocus('plans')) tick().then(() => listHeading?.focus()); });

  const plan = $derived((plans ?? []).find(p => p.id === selPlan) ?? null);
  const populatedSections = $derived(plan ? [['Research references', plan.sections?.research_refs], ['Stats', plan.sections?.stats], ['Acceptance criteria', plan.sections?.acceptance_criteria]].filter(([, items]) => items?.length) : []);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('plans', () => ({plans: plans?.length, title: plan?.title, state: plan?.state, excerpt: plan?.markdown}));
  let originalMd = $state('');
  const reviewDraft = {
    scope: 'view', label: 'plan review',
    dirty: () => !!rationale || (editing && draftMd !== originalMd),
    discard: () => { editing = conflict = false; draftMd = rationale = ''; }
  };
  const editDraft = {label: 'plan edit', dirty: () => editing && draftMd !== originalMd, discard: () => {}};
  function cancelEdit() {
    if (!allowDiscard(editDraft)) return;
    editing = conflict = false; draftMd = ''; error = '';
    focusHeading();
  }
  const newDraft = {
    scope: 'view', label: 'new plan',
    dirty: () => showNew && !!(nTitle || nPrompt || nCeiling === 0 || nCeiling),
    discard: () => { nTitle = nPrompt = nCeiling = ''; showNew = false; }
  };
  function toggleNew() {
    if (showNew) { if (!allowDiscard(newDraft)) return; newDraft.discard(); }
    else showNew = true;
  }
  onMount(() => registerDraft(reviewDraft));
  onMount(() => registerDraft(newDraft));
  const newProblem = $derived(createProblem(nTitle, nPrompt, nCeiling));
  const createNeed = $derived(need('POST', `/projects/${P()}/plans`));
  const draftNeed = $derived(plan ? need('POST', `/plans/${enc(plan.id)}/draft`) : '');
  const editNeed = $derived(plan ? need('POST', `/plans/${enc(plan.id)}/edit`) : '');
  const reviewNeed = $derived(plan ? need('POST', `/plans/${enc(plan.id)}/review`) : '');
  const generateNeed = $derived(plan ? need('POST', `/plans/${enc(plan.id)}/generate`) : '');
  const approveProblem = $derived(plan ? decisionProblem('approve', rationale) : '');
  const rejectProblem = $derived(plan ? decisionProblem('reject', rationale) : '');
  const reviseProblem = $derived(plan ? decisionProblem('request_revision', rationale) : '');

  // The preview belongs to the selected plan only while it was fetched for it. A preview whose
  // revision is no longer the plan's current one is stale: generation carries the reviewed
  // revision and the controller refuses it, so the panel says so before the click.
  const previewed = $derived(!!(graph && plan && graph.plan_id === plan.id));
  const ghostCards = $derived(previewed ? cardGraphCards(graph) : []);
  const graphStale = $derived(previewed && !!plan && !!graph.revision && graph.revision !== plan.revision);
  function clearGraph() { graph = null; graphError = ''; graphBusy = false; }

  // Replace one plan in the loaded list with the controller's answer (or add one the list never
  // held, like a plan this tab just created). The list is only as fresh as the last read or write.
  function adopt(updated) {
    if (!updated?.id || !plans) return;
    loadSeq++; // a list read issued before this write must not put the older copy back
    const i = plans.findIndex(p => p.id === updated.id);
    plans = i >= 0 ? plans.map(p => (p.id === updated.id ? updated : p)) : [...plans, updated];
  }
  async function focusHeading() { await tick(); heading?.focus(); }
  // A write lost the revision race: read the controller's copy, show it, and say why. An open edit keeps its text; its next save
  // carries the fresh revision, because the operator then sees the version that the save replaces.
  let conflictNote = $state();
  async function loseRace(id, message, cause) {
    const origin = scope;
    const fresh = await api(`/plans/${enc(id)}`).catch(() => null);
    if (scope !== origin || selPlan !== id) throw cause;
    if (fresh) adopt(fresh);
    if (editing && fresh && fresh.revision !== editRevision) {
      const typed = draftMd !== originalMd;
      editRevision = fresh.revision; originalMd = fresh.markdown; conflict = typed;
      if (!typed) draftMd = fresh.markdown;
      await tick(); conflictNote?.focus();
    }
    throw conflictError(fresh ? message : message.replace(/;[^;]*$/, '; the newer version could not be read. Try again.'), cause);
  }

  // 1.06: scoped keys. Every write on one plan holds `plan:<id>`, so a second draft, edit, decision or generation on that plan
  // starts nothing, while other plans, other views and the polls go on. Create holds a key for this project's create form.
  const planKey = id => `plan:${id}`;
  const createKey = project => `plans:create:${project}`;
  const BUSY_TEXT = 'This plan already has an action in progress. Wait for it to finish.';
  const creating = $derived(isBusy(createKey(ui.project)));
  const planBusy = $derived(!!plan && isBusy(planKey(plan.id)));
  const draftBusy = $derived(!!plan && !!drafting[plan.id]);

  // The draft runs as its own scoped action on the new plan, so the plan's other actions wait for it.
  async function draftPlan(id, title, origin, after) {
    let failure = BUSY_TEXT;
    drafting[id] = true;
    try {
      const ok = await submit(async () => {
        failure = '';
        try {
          const drafted = await post(`/plans/${enc(id)}/draft`, {}, 600000);
          if (scope !== origin) return drafted;
          adopt(drafted);
          if (selPlan === id) await focusHeading();
          return drafted;
        } catch (e) {
          failure = after ? after(e) : e.message;
          throw after ? new Error(failure, {cause: e}) : e;
        }
      }, 'Draft complete. The plan is ready for review.', title, {key: planKey(id), label: `Drafting plan ${title}`});
      return {ok, failure};
    } finally { delete drafting[id]; }
  }

  async function createAndDraft() {
    const project = ui.project, key = createKey(project);
    if (createNeed || newProblem || isBusy(key) || !allowDiscard(reviewDraft)) return;
    const title = nTitle.trim(), origin = scope;
    let created = null, failure = 'A plan is already being created. Wait for it to finish.';
    const ok = await submit(async () => {
      failure = '';
      try { created = await post(`/projects/${enc(project)}/plans`, {title, source_prompt: nPrompt.trim(), cost_ceiling_usd: ceilingPayload(nCeiling)}, 30000); }
      catch (e) { failure = e.message; throw e; }
      if (scope !== origin) return created;
      adopt(created);
      selPlan = created.id;
      showNew = false;
      nTitle = ''; nPrompt = ''; nCeiling = '';
      error = '';
      return created;
    }, 'Plan created.', title, {key, label: `Creating plan ${title}`});
    if (scope !== origin) return;
    if (!ok) { error = failure; await load(); if (scope === origin) await focusHeading().catch(() => {}); return; }
    // The plan exists and stays in Drafting with the failed run recorded as provenance.
    const draft = await draftPlan(created.id, created.title, origin,
      e => (outcomeUnknown(e) ? `Plan "${created.title}" was created, but the result of the draft is not known: ${e.message}`
        : `Plan "${created.title}" was created, but the draft did not complete: ${e.message} It stays in Drafting with the failed run recorded.`));
    if (scope !== origin || selPlan !== created.id) return;
    if (draft.ok) error = '';
    else { error = draft.failure; await load(); if (scope === origin) await focusHeading().catch(() => {}); }
  }

  async function runDraft(id) {
    const origin = scope;
    const current = (plans ?? []).find(p => p.id === id);
    if (!current || isBusy(planKey(id)) || draftNeed || !canDraft(current.state)) return;
    error = '';
    const draft = await draftPlan(id, current.title, origin);
    if (scope !== origin || selPlan !== id) return;
    if (draft.ok) error = '';
    else { error = draft.failure; await load(); } // the failed run is recorded; show the honest state
  }

  function startEdit() {
    if (!plan || !canEdit(plan.state)) return;
    originalMd = draftMd = plan.markdown;
    editRevision = plan.revision; // the revision this panel last saw; a save carries it
    editing = true; conflict = false; error = '';
  }

  async function saveEdit() {
    const current = plan, origin = scope;
    if (!current || !editing || isBusy(planKey(current.id)) || editNeed || !canEdit(current.state)) return;
    let failure = BUSY_TEXT;
    const ok = await submit(async () => {
      failure = '';
      try {
        const updated = await post(`/plans/${enc(current.id)}/edit`, {markdown: draftMd, revision: editRevision}, 30000);
        if (scope !== origin) return;
        adopt(updated);
        if (selPlan !== current.id) return updated;
        editing = conflict = false;
        error = '';
        await focusHeading();
        return updated;
      } catch (e) {
        failure = e.message;
        if (scope === origin && e.unknown) {
          // The save can be complete, and another user can have saved meanwhile. Read the plan before the next press.
          const now = await api(`/plans/${enc(current.id)}`).catch(() => null);
          if (scope !== origin || selPlan !== current.id || !now || now.revision === editRevision) throw e;
          if (now.markdown === draftMd) { adopt(now); editing = conflict = false; error = ''; await focusHeading(); return now; }
        }
        if (scope === origin && (isConflict(e) || e.unknown)) await loseRace(current.id, 'The plan changed while you edited it. Your edit was not saved; the server copy is shown.', e).catch(err => { failure = err.message; throw err; });
        throw e;
      }
    }, 'Plan saved.', current.title, {key: planKey(current.id), label: `Saving plan ${current.title}`});
    if (!ok && scope === origin && selPlan === current.id) { error = failure; await load(); }
  }

  async function decide(action) {
    const current = plan, origin = scope;
    if (!current || isBusy(planKey(current.id)) || reviewNeed || !canDecide(current.state)) return;
    const comment = rationale.trim();
    let failure = BUSY_TEXT;
    const ok = await submit(async () => {
      failure = '';
      try {
        const updated = await post(`/plans/${enc(current.id)}/review`, {action, revision: current.revision, comment}, 30000);
        if (scope !== origin) return;
        adopt(updated);
        if (selPlan !== current.id) return updated;
        rationale = '';
        error = '';
        await focusHeading();
        return updated;
      } catch (e) {
        failure = e.message;
        if (scope === origin && isConflict(e)) await loseRace(current.id, 'The plan changed since you opened it. Your decision was not recorded; the server copy is shown.', e).catch(err => { failure = err.message; throw err; });
        throw e;
      }
    }, action === 'approve' ? 'Plan approved.' : action === 'reject' ? 'Plan rejected.' : 'Revision requested.', current.title,
    {key: planKey(current.id), label: `${action === 'approve' ? 'Approving' : action === 'reject' ? 'Rejecting' : 'Requesting revision of'} plan ${current.title}`});
    if (!ok && scope === origin && selPlan === current.id) { error = failure; await load(); }
  }

  // The card-graph preview is a read: it renders the proposed tree and writes nothing. A refusal
  // (a cycle or invalid steps, 400) shows the controller's reason unchanged.
  async function previewCards() {
    const current = plan, origin = scope;
    if (!current || graphBusy) return;
    graphBusy = true; graphError = '';
    try {
      const g = await api(`/plans/${enc(current.id)}/card-graph`);
      if (scope === origin && selPlan === current.id) graph = g;
    } catch (e) {
      if (scope === origin && selPlan === current.id) { graph = null; graphError = e.message; }
    }
    if (scope === origin && selPlan === current.id) graphBusy = false;
  }

  // Generation writes the previewed tree, bound to the revision the preview showed — the
  // reviewed revision, exactly like the edit and review paths above. A 409 means the plan is
  // no longer the one this preview reviewed: adopt the server copy and say so.
  async function generateCards() {
    const current = plan, origin = scope;
    if (!current || !previewed || isBusy(planKey(current.id)) || generateNeed || !canGenerate(current.state)) return;
    const reviewed = graph.revision;
    let failure = BUSY_TEXT;
    const ok = await submit(async () => {
      failure = '';
      try {
        const updated = await post(`/plans/${enc(current.id)}/generate`, {revision: reviewed}, 30000);
        if (scope !== origin) return;
        adopt(updated);
        if (selPlan !== current.id) return updated;
        clearGraph();
        await focusHeading();
        return updated;
      } catch (e) {
        if (scope === origin && isConflict(e)) {
          const fresh = await api(`/plans/${enc(current.id)}`).catch(() => null);
          if (scope !== origin || selPlan !== current.id) throw e;
          if (fresh) adopt(fresh);
          clearGraph();
          failure = 'The controller refused generation: this plan is no longer the one the preview reviewed. The current plan is shown; preview the card graph again before generating.';
          throw conflictError(failure, e);
        }
        failure = e.message;
        throw e;
      }
    }, 'Card generation complete. The plan cards are drafts on the board; promoting any of them is an explicit move.', current.title,
    {key: planKey(current.id), label: `Generating cards for ${current.title}`});
    if (scope !== origin || selPlan !== current.id) return;
    if (!ok) error = failure;
    else error = '';
  }

  function openBoard() { ui.view = 'board'; }
</script>

{#if !ui.project}
  <NoProject text="Plan artifacts are drafted and reviewed per project." />
{:else}
  <div class="stack" data-plans>
    <div class="view-head"><h2 style="font-size:var(--fs-lg)">Plans</h2>
      <InfoNote topic="agent-drafted plans">Planning agents write these plans from a source prompt. You read, edit and decide; the controller never lets an agent approve its own plan. An approved plan can generate cards on the board. Plans that you write yourself, with todos and checklists, are in Knowledge → Plans.</InfoNote>
    </div>
    <div class="grid-2 wide-r">
      <section class="panel" aria-labelledby="pl-h" data-plan-list>
        <header><h2 id="pl-h" tabindex="-1" bind:this={listHeading}>Agent-drafted plans {#if plans}<span class="count">{plans.length}</span>{/if}</h2>
          <button class="btn small" onclick={toggleNew} aria-expanded={showNew}>Draft a plan with agents</button></header>
        <div class="body stack tight" style="border-bottom:1px solid var(--line-soft)" data-plan-kind>
          <p class="hint">Agents draft these plans from your prompt. To write a plan yourself, without an agent run, use Knowledge → Plans.</p>
          <button type="button" class="link small" style="align-self:flex-start" onclick={() => openPlanList('knowledge')}>Open handwritten plans in Knowledge</button>
        </div>
        {#if showNew}
          <form class="body form" style="border-bottom:1px solid var(--line-soft)" data-plan-new onsubmit={e => { e.preventDefault(); createAndDraft(); }}>
             <p class="hint">Creating a plan starts a draft: one planner agent turns the source prompt into the deliverable. The plan waits for your review afterwards.</p>
             {#if newProblem}
               <details class="disclosure"><summary class="hint" id="plan-create-requirement" data-problem>Before drafting: {newProblem}</summary>
                 <p class="dbody hint">A title and a source prompt are required. The spending ceiling is optional.</p></details>
             {/if}
            <label class="field"><span>Title</span><input required bind:value={nTitle} disabled={creating}></label>
            <label class="field"><span>Source prompt</span><textarea rows="4" required bind:value={nPrompt} disabled={creating}></textarea></label>
            <label class="field"><span>Cost ceiling in USD (optional, per draft run)</span><input type="number" min="0" step="any" bind:value={nCeiling} disabled={creating}></label>
             <div class="cluster"><button class="btn primary" aria-describedby={newProblem ? 'plan-create-requirement' : undefined} disabled={creating || !!createNeed || !!newProblem}>{creating ? 'Creating...' : 'Create and draft'}</button>
              <button class="btn" type="button" disabled={creating} onclick={toggleNew}>Cancel</button></div>
            <RoleNeed need={createNeed} what="creating a plan" />
          </form>
        {/if}
        <div class="body flush">
          {#if plansError}<p class="note bad" role="alert" data-plans-error>Plans: {plansError}</p>
          {:else if plans === null}<PanelSkeleton label="Loading plans..." />
          {:else if !plans.length}<div class="empty" data-plans-empty><StateArt name="plans" /><h3>No agent-drafted plans</h3><p>Planning agents write these plans from your prompt, then wait for your review. Choose Draft a plan with agents to start one.</p></div>{/if}
          <ul class="rows">
            {#each plans ?? [] as p (p.id)}
              <li><button class="rowbtn" aria-pressed={selPlan === p.id} onclick={e => pickPlan(p.id, e.currentTarget)}>
                <span class="grow"><span class="title truncate block">{p.title}</span>
                  <span class="sub">rev {shortId(p.revision)} | updated {relTime(p.updated_at)}</span></span>
                <span class="pill" data-plan={p.state}>{stateLabel(p.state)}</span>
              </button></li>
            {/each}
          </ul>
        </div>
      </section>

      <div class="stack" data-plan-detail bind:this={planDetail}>
        {#if error}<p class="note bad" role="alert" data-plan-error>{error}</p>{/if}
        {#if !plan}
          <section class="panel"><div class="empty left"><p>Select a plan to read it and act on its review.</p></div></section>
        {:else}
          <section class="panel" aria-labelledby="plan-title">
            <header><h2 id="plan-title" tabindex="-1" bind:this={heading}>{plan.title}</h2>
              {#if showBack}<button class="btn small" onclick={() => { showBack = false; planNav.back(); }}>Back to plans</button>{/if}
              <span class="pill" data-plan={plan.state}>{stateLabel(plan.state)}</span></header>
            <div class="body">
              <dl class="kv">
                <dt>Current revision</dt><dd><code>{shortId(plan.revision)}</code> <span class="faint xs">{plan.revision}</span></dd>
                <dt>Cost ceiling</dt><dd>{ceilingText(plan.cost_ceiling_usd)}</dd>
                <dt>Spend</dt><dd>{spendText(plan.spend)}</dd>
                <dt>Created</dt><dd><time datetime={plan.created_at} title={clock(plan.created_at)}>{relTime(plan.created_at)}</time></dd>
                <dt>Updated</dt><dd><time datetime={plan.updated_at} title={clock(plan.updated_at)}>{relTime(plan.updated_at)}</time></dd>
              </dl>

              <details class="disclosure"><summary>Source prompt</summary>
                <p class="pre-wrap wrap-any" style="padding:var(--s-2) 0">{redactText(plan.source_prompt)}</p>
              </details>

              {#if draftBusy}
                <p class="note info" role="status" data-drafting>The planner agent is writing the deliverable. This runs on the controller and can take a few minutes.</p>
              {/if}

              {#if editing && (canEdit(plan.state) || draftMd !== originalMd)}
                <form class="form" aria-label="Edit plan markdown" data-plan-edit onsubmit={e => { e.preventDefault(); saveEdit(); }}>
                  {#if conflict}
                    <div class="note warn" role="group" aria-label="Plan conflict" tabindex="-1" bind:this={conflictNote} data-plan-conflict>
                      <p><b>A newer version was saved while you edited.</b> Your text is not saved. The newer version is below your text.</p>
                      <p>{#if canEdit(plan.state)}Save plan replaces the newer version with your text.{' '}{/if}Use the newer version discards your text.</p>
                    </div>
                  {/if}
                  <label class="field"><span>Markdown</span><textarea rows="12" bind:value={draftMd} disabled={planBusy}></textarea></label>
                  <p class="hint">Saving checks revision <code>{shortId(editRevision)}</code>. {conflict ? 'This is the newer version that is shown below.' : 'If the plan changed since you opened it, your text stays here and the newer version is shown.'}</p>
                  {#if !canEdit(plan.state)}<p class="note warn" role="status">{lockReason(plan.state)} You can copy your text, but you cannot save it.</p>{/if}
                  <div class="cluster"><button class="btn primary" disabled={planBusy || !!editNeed || !canEdit(plan.state)}>Save plan</button>
                    <button class="btn" type="button" disabled={planBusy} onclick={cancelEdit}>{conflict ? 'Use the newer version' : 'Cancel edit'}</button></div>
                  <RoleNeed need={editNeed} what="editing the plan" />
                  {#if conflict}<div class="stack tight" data-plan-newer><h3>Newer version</h3><Markdown text={plan.markdown} toggle label="Newer plan version" /></div>{/if}
                </form>
              {:else if plan.markdown}
                <Markdown text={plan.markdown} toggle label="Plan markdown" />
                <div class="cluster">
                  {#if canEdit(plan.state)}
                    <button class="btn small" disabled={planBusy || !!editNeed} onclick={startEdit}>Edit markdown</button>
                  {:else}
                    <button class="btn small" disabled aria-describedby="plan-lock">Edit markdown</button>
                  {/if}
                  {#if !canEdit(plan.state)}<span class="hint xs" id="plan-lock" data-plan-locked>{lockReason(plan.state)}</span>{/if}
                  <RoleNeed need={editNeed} what="editing the plan" />
                </div>
              {:else if canDraft(plan.state)}
                <p class="hint">No deliverable yet. A draft run produces the Markdown document; until then there is nothing to read or edit.</p>
              {/if}

              {#if canDraft(plan.state)}
                <div class="cluster" style="margin-top:var(--s-2)">
                  <button class="btn primary" disabled={planBusy || !!draftNeed}
                    onclick={() => runDraft(plan.id)}>{plan.state === 'drafting' ? 'Draft' : 'Draft again'}</button>
                  {#if draftNeed}<RoleNeed need={draftNeed} what="drafting the plan" />{/if}
                </div>
                {#if plan.state !== 'drafting'}
                  <p class="hint">Drafting again runs the planner on the source prompt; the recorded feedback below is not sent to it yet.</p>
                {/if}
              {/if}

              {#if populatedSections.length}
                <h3>Plan sections</h3>
                {#each populatedSections as [label, items]}
                  <div><h4>{label}</h4>
                    <ul>{#each items as item}<li class="wrap-any">{redactText(item)}</li>{/each}</ul>
                  </div>
                {/each}
              {/if}

              <h3>Steps</h3>
              {#if plan.steps?.length}
                <ol>{#each plan.steps as step (step.id)}
                  <li><b>{step.title}</b>{#if step.description}<p class="pre-wrap wrap-any muted">{redactText(step.description)}</p>{/if}
                    {#if step.deps?.length}<p class="sub">Depends on: {step.deps.join(', ')}</p>{/if}</li>
                {/each}</ol>
              {:else}<p class="hint">No steps recorded.</p>{/if}
            </div>
          </section>

          <section class="panel" aria-labelledby="rv-h" data-plan-review>
            <header><h2 id="rv-h">Review</h2></header>
            <div class="body">
              {#if canDecide(plan.state)}
                <p class="hint">Your decision is recorded against revision <code>{shortId(plan.revision)}</code> as <b>{reviewer || 'operator'}</b>. Agents cannot decide their own plan.</p>
                {#if !ui.auth.required}<p class="hint xs">Sign-in is off. The controller records operator, not a personal identity.</p>{/if}
                <label class="field"><span>Reason (required to reject or request revision)</span>
                  <textarea rows="3" bind:value={rationale} disabled={planBusy || !!reviewNeed}></textarea></label>
                {#if approveProblem}<p class="hint bad-t" data-problem>{approveProblem}</p>{/if}
                <div class="cluster">
                  <button class="btn primary" disabled={planBusy || !!reviewNeed || !!approveProblem} onclick={() => decide('approve')}>Approve</button>
                  <ConfirmButton small label="Reject" confirmLabel="Confirm rejection" disabled={planBusy || !!reviewNeed || !!rejectProblem} onconfirm={() => decide('reject')} />
                  <button class="btn" disabled={planBusy || !!reviewNeed || !!reviseProblem} onclick={() => decide('request_revision')}>Request revision</button>
                  <RoleNeed need={reviewNeed} what="reviewing the plan" />
                </div>
              {/if}
              {#if plan.review}
                <h3>Recorded decision</h3>
                <p><b>{actionLabel(plan.review.action)}</b> by {plan.review.reviewer} on <time datetime={plan.review.at} title={clock(plan.review.at)}>{relTime(plan.review.at)}</time></p>
                {#if plan.review.rationale}<p class="pre-wrap wrap-any">{redactText(plan.review.rationale)}</p>{/if}
                <p class="hint">Reviewed revision <code>{shortId(plan.review.revision)}</code>{#if plan.review.revision !== plan.revision}<b class="warn-t"> — the plan changed after this review</b>{/if}</p>
              {:else if !canDecide(plan.state)}
                <p class="hint">No review recorded.</p>
              {/if}
              <h3>Draft runs</h3>
              {#if plan.provenance?.length}
                <ul class="plain">{#each plan.provenance as run}
                  <li><b>{outcomeLabel(run.outcome)}</b> <span class="muted">{relTime(run.at)}</span> — model {run.model}
                    {#if run.error}<p class="pre-wrap wrap-any bad-t">{redactText(run.error)}</p>{/if}
                    <span class="sub">run card {shortId(run.card)} | session {shortId(run.session)}</span></li>
                {/each}</ul>
              {:else}<p class="hint">No draft runs recorded.</p>{/if}
            </div>
          </section>

          <section class="panel" aria-labelledby="cg-h" data-plan-cardgraph>
            <header><h2 id="cg-h">Card graph</h2></header>
            <div class="body">
              <p class="hint">One card per step and one dependency per step dependency. The preview reads the plan and writes nothing; generation writes the whole tree only after you confirm it, and every card lands as a draft.</p>

              {#if plan.generation}
                <div class="note info" data-plan-generated>
                  <b>Generated.</b> {plan.generation.cards.length} cards from reviewed revision <code>{shortId(plan.generation.revision)}</code> on <time datetime={plan.generation.at} title={clock(plan.generation.at)}>{relTime(plan.generation.at)}</time>. Generating again changes nothing: the controller reuses the same card ids.
                  {#if plan.generation.cards.length}
                    <ul class="plain">{#each plan.generation.cards as id, index (id)}<li>
                      <a class="link wrap-any" href="?project={enc(ui.project)}&amp;view=board&amp;card={enc(id)}&amp;tab=overview" onclick={event => followCard(event, id)}>{redactText(cardTitles.get(id) || `Generated card ${index + 1}`)}</a>
                    </li>{/each}</ul>
                  {:else}<p class="hint">The plan has no steps, so no card ids were recorded.</p>{/if}
                  <button class="btn small" onclick={openBoard}>Open the board</button>
                </div>
              {/if}

              {#if graphError}<p class="note bad" role="alert" data-cardgraph-error>The controller refused the preview: {graphError}</p>{/if}

              {#if graphBusy}
                <p class="note info" role="status" data-cardgraph-busy>Reading the proposed card graph...</p>
              {:else if !plan.steps?.length}
                <p class="hint" data-cardgraph-empty>This plan records no steps, so generating cards would write nothing.</p>
              {:else if previewed}
                {#if graphStale}
                  <div class="note warn stack tight" role="status" data-cardgraph-stale>
                    <p>This preview was computed from revision <code>{shortId(graph.revision)}</code>, but the plan is now at <code>{shortId(plan.revision)}</code>. Generation carries the reviewed revision and the controller refuses a stale one; preview again first.</p>
                    <div><button class="btn small primary" disabled={graphBusy} onclick={previewCards}>Refresh preview</button></div>
                  </div>
                {/if}
                <div data-cardgraph>
                  <GraphView cards={ghostCards} all={ghostCards} ghost />
                </div>
                {#if plan.generation}
                  <p class="hint">These are the cards already on the board, computed from revision <code>{shortId(graph.revision)}</code>.</p>
                {:else}
                  <p class="hint">Computed from revision <code>{shortId(graph.revision)}</code>: exactly what generation writes. None of these cards exists yet.</p>
                {/if}
                {#if canGenerate(plan.state)}
                  <div class="cluster">
                    <button class="btn primary" disabled={planBusy || !!generateNeed} onclick={generateCards}>Confirm &amp; generate</button>
                    {#if plan.generation}<span class="hint">The cards already exist: generating again is a no-op.</span>{/if}
                    <RoleNeed need={generateNeed} what="generating the plan cards" />
                  </div>
                  <p class="hint">Generation writes the previewed tree in one step and records it on the plan. Moving a card from Draft to Ready stays an explicit operator move.</p>
                {:else}
                  <p class="hint">Card generation unlocks when the plan is approved.</p>
                {/if}
              {:else}
                <div class="cluster">
                  <button class="btn small" disabled={graphBusy} onclick={previewCards}>Preview card graph</button>
                  {#if canGenerate(plan.state)}
                    <span class="hint">Generation unlocks after a preview: it writes exactly what the preview shows.</span>
                  {:else}
                    <span class="hint">Card generation unlocks when the plan is approved.</span>
                  {/if}
                </div>
              {/if}
            </div>
          </section>
        {/if}
      </div>
    </div>
  </div>
{/if}
