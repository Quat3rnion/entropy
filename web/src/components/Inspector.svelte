<script>
  import Tabs from './Tabs.svelte';
  import StatusMark from './StatusMark.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EventGroups from './EventGroups.svelte';
  import {tick, untrack} from 'svelte';
  import {ui, cards, selectCard, cardAction, releaseCard, cardContextOf, cardCompactionsOf, cardSpendingOf, isBusy, refreshDetail, refreshDetailFor} from '../lib/store.svelte.js';
  import {missing} from '../lib/cardDetail.js';
  const cardBusy = $derived(isBusy(`card:${ui.selected}`) || !!ui.moving[ui.selected]);
  import StalledMark from './StalledMark.svelte';
  import {api, enc} from '../lib/api.js';
  import {checkState} from '../lib/checks.js';
  import Receipts from './Receipts.svelte';
  import WorkflowTab from './WorkflowTab.svelte';
  import CardReviewTab from './CardReviewTab.svelte';
  import LinksTab from './LinksTab.svelte';
  import ForgeCardLinks from './ForgeCardLinks.svelte';
  import CardForgeActivity from './CardForgeActivity.svelte';
  import ForgeWaitBadge from './ForgeWaitBadge.svelte';
  import CardPublication from './CardPublication.svelte';
  import {publicationLabel} from '../lib/publication.js';
  import CardWorktree from './CardWorktree.svelte';
  import CardRunBudget from './CardRunBudget.svelte';
  import CardBuildLogs from './CardBuildLogs.svelte';
  import EnvironmentSelection from './EnvironmentSelection.svelte';
  import Markdown from './Markdown.svelte';
  import ContractPanel from './ContractPanel.svelte';
  import CardSchedule from './CardSchedule.svelte';
  import CardProfile from './CardProfile.svelte';
  import CardAutoRun from './CardAutoRun.svelte';
  import CardBestOf from './CardBestOf.svelte';
  import CardPlan from './CardPlan.svelte';
  import Experiment from './Experiment.svelte';
  import CardRecipe from './CardRecipe.svelte';
  import CardLiveRun from './CardLiveRun.svelte';
  import CardResourceWait from './CardResourceWait.svelte';
  import CardTranscript from './CardTranscript.svelte';
  import CardDelegation from './CardDelegation.svelte';
  import CardTriageResult from './CardTriageResult.svelte';
  import CardInteractions from './CardInteractions.svelte';
  import TransferredFiles from './TransferredFiles.svelte';
  import ConversationsView from './ConversationsView.svelte';
  import InfoNote from './InfoNote.svelte';
  import ContextMeter from './ContextMeter.svelte';
  import SpendMark from './SpendMark.svelte';
  import SpendingForm from './SpendingForm.svelte';
  import {phaseLabel} from '../lib/phaseModels.js';
  import {shortId, relTime, clock, redactText, runPresence, stallOf} from '../lib/format.js';
  import {runForAttempt, quickLabel, autoRunOffered} from '../lib/boardText.js';

  // outcome: the result of the last action, given only while this inspector covers the page (App.svelte).
  let {outcome = null, wide = false, onwide = null} = $props();
  // Quick transitions only. Typed operations (specify, block, unblock, changes, complete, archive, contract) are in the Workflow tab.
  const QUICK = {draft: ['ready'], ready: ['pause'], running: ['review', 'pause'], paused: ['resume']};
  const NEEDS_WORKFLOW = new Set(['draft', 'triage', 'todo', 'blocked', 'review', 'done', 'canceled']);

  const d = $derived(ui.detail);
  import {inspector} from '../lib/pageSummary.svelte.js';
  $effect(() => {
    inspector.open = true;
    return () => { inspector.open = false; };
  });
  const card = $derived(d?.card);
  // Every poll replaces `card`. Children get these values, not card.id: a prop that reads the object runs their effects again at each poll.
  const cardId = $derived(card?.id), projectId = $derived(card?.project_id);
  // 3.04: each tab reads its own evidence. Opening a tab reads what it shows when it is not loaded or older than one poll;
  // until the first read of that evidence answers, the tab says it is loading, never "unavailable".
  $effect(() => { const tab = ui.tab; if (ui.selected) untrack(() => refreshDetailFor(tab)); });
  const loadingTab = $derived(missing(d, ui.tab));
  let focusCard = '';
  function openTriageCard(id) { focusCard = id; selectCard(id, 'overview'); }
  function focusLinkedTitle(node) {
    if (card?.id === focusCard) node.focus();
    focusCard = '';
  }
  const presence = $derived(runPresence(card, ui.runs, d?.attempts));
  const listed = $derived(card ? stallOf(card.id, ui.stalled) : null);
  const stall = $derived(listed?.stopped || card?.status === 'running' ? listed : null);
  const all = $derived(cards());
  // The compactions of the runs and subagents of this card. Child cards have their own count.
  const compacted = $derived(cardCompactionsOf(cardId));
  const childCompactions = $derived(all.reduce((n, c) => n + (c.parent_id === cardId ? cardCompactionsOf(c.id)?.total ?? 0 : 0), 0));
  const checks = $derived(d?.checks ? d.checks.map(c => ({...c, state: checkState(c)})) : null);
  const failed = $derived(checks?.filter(c => c.state === 'failed').length ?? 0);
  // Keep the original destination ids in the store: links from other views select a leaf directly.
  const groups = [
    {id: 'overview', label: 'Overview', pages: ['overview', 'links']},
    {id: 'execution', label: 'Execution', pages: ['attempts', 'workflow']},
    {id: 'changes', label: 'Changes', pages: ['workspace', 'files', 'patch']},
    {id: 'review', label: 'Review', pages: ['review', 'checks', 'publish']},
    {id: 'activity', label: 'Activity', pages: ['activity', 'conversations', 'knowledge']}
  ];
  const group = $derived(groups.find(g => g.pages.includes(ui.tab)) ?? groups[0]);
  const counts = $derived({
    links: card ? card.dependencies.length + all.filter(c => c.dependencies.includes(card.id)).length + (ui.forgeLinks ?? []).filter(l => l.card_id === card.id).length : undefined,
    patch: d?.patch?.length, checks: checks?.length, activity: d?.events?.length, attempts: d?.attempts?.length
  });
  const labels = {overview: 'Details', activity: 'History', review: 'Decision'};
  const pages = $derived(group.pages.map(id => ({id, label: labels[id] ?? id[0].toUpperCase() + id.slice(1), count: counts[id]})));
  let headHeight = $state(0);
  function openGroup(id) { ui.tab = groups.find(g => g.id === id).pages[0]; }
  async function workflow() {
    ui.tab = 'workflow';
    await tick();
    (document.getElementById('insp-workflow') ?? document.getElementById('insp-panel'))?.focus();
  }

  // Lazy data for the Knowledge and Overview tabs.
  let artifacts = $state(null), artifactErr = $state(''), runs = $state({});
  let launching = $state('');
  let bestOfActive = $state(false);
  // 2.08: a card that waits for a plan decision shows the plan above the detail tabs, so the decision is the first thing below the
  // header (also on a phone). It stays there for this card after the decision, so the plan section is not remounted and keeps focus.
  let planFirstFor = $state('');
  $effect(() => { if (card?.status === 'plan_ready' && card.plan) planFirstFor = card.id; });
  const planFirst = $derived(!!card?.plan && planFirstFor === card.id);
  // 2.09: a failed detail read can be read again on request. Polling also retries; this does not change anything on the controller.
  let retrying = $state(false);
  async function retryDetail() {
    retrying = true;
    try { await refreshDetail(); } finally { retrying = false; }
  }
  let artifactRev = $state(0);
  async function openReview() {
    ui.tab = 'review';
    await tick();
    document.getElementById('insp-panel')?.focus();
  }
  async function openLiveRun() {
    ui.tab = 'attempts';
    await tick();
    document.getElementById('insp-panel')?.focus();
  }
  function focusAutoRun() {
    const el = document.querySelector('#inspector [data-card-autorun]');
    if (el) { el.scrollIntoView({block: 'nearest'}); el.querySelector('button:not(:disabled)')?.focus(); }
  }
  function markLaunching(id, active) {
    if (active) { launching = id; ui.tab = 'attempts'; }
    else if (launching === id) launching = '';
  }
  // Keep the result mounted when a status change hides the automatic run form.
  let autoRanOn = $state('');
  const markAutoRun = (id, active) => { if (active) autoRanOn = id; markLaunching(id, active); };
  $effect(() => {
    if (ui.tab !== 'knowledge' || !ui.selected || !ui.project) return;
    artifactRev;
    let active = true;
    const id = ui.selected; artifacts = null; artifactErr = '';
    api(`/knowledge/artifacts?project=${enc(ui.project)}&kind=card&owner=${enc(id)}`)
      .then(r => { if (active && id === ui.selected) artifacts = r; }).catch(e => { if (active) artifactErr = e.message; });
    return () => { active = false; };
  });
  // GET /api/runs/{run_id} takes the run id, not the attempt id: find the run of the attempt first. The run list has only the newest closed runs.
  async function checkRun(attemptId) {
    runs[attemptId] = {loading: true};
    try {
      const found = runForAttempt(await api(`/runs?attempt=${enc(attemptId)}`), attemptId);
      runs[attemptId] = found ? {run: await api(`/runs/${enc(found.id)}`)} : {none: true};
    } catch (e) { runs[attemptId] = {error: e.message}; }
  }
  const lines = text => String(text ?? '').split('\n');
</script>

<section class="stack inspector" aria-labelledby="insp-title" style:--head-size="{headHeight}px">
  {#if !ui.selected}
    <p class="hint">Select a card to inspect.</p>
  {:else}
    <div class="sticky-head" bind:offsetHeight={headHeight}>
      <header class="between">
        <span class="eyebrow">Card <code>{shortId(ui.selected)}</code></span>
        <span class="cluster">
          {#if onwide}<button class="btn small ghost" aria-pressed={wide} onclick={onwide} aria-label={wide ? 'Standard inspector width' : 'Widen inspector'} title={wide ? 'Standard width' : 'Widen inspector'}>{wide ? 'Standard' : 'Wide'}</button>{/if}
          <button class="btn small ghost" onclick={() => selectCard('')} aria-label="Close inspector">Close</button>
        </span>
      </header>
      {#if card}
        <h2 id="insp-title" tabindex="-1" use:focusLinkedTitle>{card.title}</h2>
        <div class="cluster">
          <StatusMark status={card.status} /><StalledMark id={cardId} />{#if card.checking}<span class="badge plain wrap-any" data-checking>Checking: <code>{card.checking.command}</code></span>{/if}
          {#if card.labels?.includes('proposal')}<span class="badge plain">Proposal</span>{/if}
          {#if !bestOfActive && card.status === 'ready' && !card.waiting_on_model && autoRunOffered(card.status)}<button class="btn primary" disabled={cardBusy} onclick={focusAutoRun}>Run automatically</button>{/if}
          {#if card.status === 'running' && ui.tab !== 'attempts'}<button class="btn primary" onclick={openLiveRun}>Open live run</button>{/if}
          {#if card.status === 'review'}<button class="btn primary" onclick={openReview}>Review changes</button>{/if}
          {#each (bestOfActive ? [] : QUICK[card.status] ?? []) as a (a)}<button class="btn" class:primary={a === QUICK[card.status][0] && card.status !== 'ready' && !(card.status === 'running' && ui.tab !== 'attempts')} disabled={cardBusy} onclick={() => cardAction(a)}>{quickLabel(a)}</button>{/each}
          {#if NEEDS_WORKFLOW.has(card.status)}<button class="btn" class:primary={card.status !== 'draft' && card.status !== 'review'} onclick={workflow}>Workflow actions</button>{/if}
          {#if !bestOfActive && card.allowed_moves?.includes('canceled')}<ConfirmButton label="Cancel card" confirmLabel="Confirm cancel" disabled={cardBusy} onconfirm={() => cardAction('cancel')} />{/if}
        </div>
      {:else}<h2 id="insp-title">{d ? 'Card unavailable' : 'Loading card...'}</h2>{/if}
    </div>
    {#if outcome}<div class="sheet-outcome" data-sheet-outcome>{@render outcome()}</div>{/if}
    {#if d?.errors?.length}<div class="note bad cluster between" role="alert" data-detail-errors><p>Some card details could not be read: {d.errors.join(' | ')}</p>
      <button type="button" class="btn small" disabled={retrying} onclick={retryDetail}>{retrying ? 'Retrying...' : 'Retry'}</button></div>{/if}
    {#if card}
        {#if stall?.stopped}<div class="note warn" role="status" data-stopped-card><p><b>This card stopped, but the controller cannot prove that its worker ended.</b> Make sure that the worker ended, then release the card. The card keeps its status.</p>
          <p class="wrap-any">Reason: {redactText(stall.reason)}{#if stall.last_seen}; last seen {relTime(stall.last_seen, ui.now)}{/if}</p>
          <div class="cluster"><ConfirmButton small danger={false} label="Release attempt" confirmLabel="Confirm release" disabled={cardBusy} onconfirm={() => releaseCard(card.id, card.title)} /></div></div>
        {:else if stall && bestOfActive}<p class="note warn" role="status" data-stalled-card><b>Best-of attempt stalled.</b> {stall.reason}; last seen {relTime(stall.last_seen, ui.now)}. It will not retry automatically.</p>
        {:else if stall}<div class="note warn" role="status" data-stalled-card><p><b>Stalled.</b> {stall.reason}; last seen {relTime(stall.last_seen, ui.now)}. Nothing works on this card, and it still takes a capacity slot. The controller does not release it by itself.</p>
          <div class="cluster"><ConfirmButton small danger={false} label="Release to ready" confirmLabel="Confirm release" disabled={cardBusy} onconfirm={() => releaseCard(card.id, card.title)} /></div></div>
        {:else if ui.stalled === null && presence.state === 'orphan'}<p class="note warn" role="status" data-orphan-card><b>No worker reports on this card.</b> The controller reserved {#if presence.attempt}attempt <code>{shortId(presence.attempt.id)}</code> {relTime(presence.attempt.reserved_at, ui.now)}{:else}an attempt{/if}, but no open run exists, so nothing works on it. It still takes a capacity slot. {ui.stalledAbsent ? 'This controller has no stalled-card endpoint, so it cannot release the card; pause or cancel it to free the slot.' : 'The stalled-card list could not be read.'}</p>
        {:else if presence.state === 'unknown'}<p class="hint xs" data-orphan-card="unknown">The run list is not loaded, so it is unknown whether a worker reports on this card.</p>{/if}
        <ForgeWaitBadge wait={card.waiting_on_forge} reason={card.forge_block_reason} explain />
        {#if card.waiting_on_model}
          <p class="note warn" role="status" data-model-wait>{redactText(phaseLabel(card.waiting_on_model.phase, card.waiting_on_model.model))} is waiting for provider capacity. The run continues when a slot is available.</p>
        {/if}
        {#if card.status === 'running'}{#key card.id}<CardResourceWait {card} />{/key}{/if}
        {#if (card.status === 'running' || launching === card.id) && ui.tab !== 'attempts'}
          <div class="note info between" role="status" data-live-run-banner><span>A run is in progress. Live output and any pending tool approvals appear in Execution &gt; Attempts.</span><button class="btn small" onclick={openLiveRun}>Open live run</button></div>
        {/if}
        {#if card.publish && ui.tab !== 'publish'}<button class="btn small" onclick={() => (ui.tab = 'publish')}>{publicationLabel(card.publish)}</button>{/if}
        <CardInteractions {card} />
        {#if card.auto_dispatch_hold && card.status === 'ready'}<p class="note info" role="status" data-dispatch-hold>On hold: start it with Run. Automatic dispatch skips this card until you do.</p>{/if}
        {#if card.phone_workspace_notice}<p class="note info">{card.phone_workspace_notice}</p>{/if}
      {#if planFirst}{#key card.id}<CardPlan {card} onrunning={markLaunching} />{/key}{/if}
      <Tabs tabs={groups} value={group.id} onchange={openGroup} label="Card detail" idPrefix="insp-group" />
      <div id="insp-group-panel" role="tabpanel" aria-labelledby="insp-group-{group.id}">
      <Tabs tabs={pages} bind:value={ui.tab} label="{group.label} sections" idPrefix="insp" />
      <section class="panel"><div class="body insp-body" id="insp-panel" role="tabpanel" aria-labelledby="insp-{ui.tab}" tabindex="-1">
        {#if loadingTab}
          <p class="hint" role="status" data-tab-loading>Loading this section...</p>
        {:else if ui.tab === 'overview'}
          <p class="desc">{card.body || 'No description.'}</p>
          {#if ui.auth.principal?.id && ui.project && ui.selected === card.id}
            {#key JSON.stringify([ui.project, card.id, ui.auth.principal.id])}
              <Experiment project={ui.project} card={cardId} actor={ui.auth.principal.id} />
            {/key}
          {/if}
          <CardTriageResult {card} events={d.events} onopen={openTriageCard} />
          {#if card.acceptance_checks?.length}
            <h3>Acceptance checks</h3>
            <ul>{#each card.acceptance_checks as check}<li>{check}</li>{/each}</ul>
          {/if}
          <dl class="kv">
            <dt>ID</dt><dd><code>{card.id}</code></dd>
            <dt>Priority</dt><dd>{card.priority}</dd>
            {#if card.labels?.length}<dt>Labels</dt><dd>{card.labels.join(', ')}</dd>{/if}
            <dt>Created</dt><dd><time datetime={card.created_at} title={clock(card.created_at)}>{relTime(card.created_at)}</time></dd>
            <dt>Context</dt><dd data-card-context><span class="cluster">{#if ui.cardCtxError && !ui.cardCtx}<span class="bad-t" role="alert">Could not be read: {ui.cardCtxError}</span>{:else if ui.cardCtx === null}<span class="faint">loading...</span>{:else}<ContextMeter snap={cardContextOf(card.id)} empty="text" name="Card context" />{/if}<SpendMark row={cardSpendingOf(card.id)} badge /></span></dd>
            <dt>Compactions</dt><dd data-card-compactions>{#if !compacted && ui.cardCtx === null && !ui.cardCtxError}<span class="faint">loading...</span>
              {:else if !compacted}<span class="faint">unknown</span>
              {:else if !compacted.total}<span class="faint">none recorded</span>
              {:else}{compacted.total} in {compacted.runs.length === 1 ? 'one run' : `${compacted.runs.length} runs`}
                <ul class="plain small" aria-label="Compactions for each run">{#each compacted.runs as r (r.session_id)}<li data-run-compactions={r.session_id}>Run of <time datetime={r.started_at}>{clock(r.started_at)}</time> <code class="faint" title={r.session_id}>{shortId(r.session_id)}</code>: {r.count}×</li>{/each}</ul>{/if}
              {#if childCompactions}<span class="block small" data-child-compactions>Child cards: {childCompactions}×</span>{/if}</dd>
          </dl>
          {#key card.id}
            <details class="disclosure">
              <summary>Advanced options</summary>
              <div class="dbody stack">
                <CardRunBudget {card} />
                {#if card.owner_profile}<CardProfile {card} locked={bestOfActive || launching === card.id} />{/if}
                <h3>Spending limit</h3>
                <SpendingForm id={cardId} name={card.title} />
                {#if !card.recipe}<CardSchedule {card} />{/if}
              </div>
            </details>
          {/key}
          {#if card.recipe}{#key card.id}<CardRecipe {card} revision={d.key} />{/key}
          {:else}{#key card.id}<CardDelegation {card} />{/key}{/if}
          <h3>Action log (this tab)</h3>
          <Receipts target={card.title} limit={5} />
        {:else if ui.tab === 'attempts'}
          <h3>Attempts {d.attempts ? `(${d.attempts.length})` : ''}</h3>
          {#if !d.attempts}<p class="hint err">Attempts unavailable.</p>
          {:else if !d.attempts.length}<p class="hint">No attempts yet.</p>
          {:else}
            <ul class="plain stack tight">
              {#each d.attempts as a (a.id)}
                <li class="item-card">
                  <div class="between"><code>{shortId(a.id)}</code><span class="faint">reserved {relTime(a.reserved_at)}{a.finished_at ? `, finished ${relTime(a.finished_at)}` : ', not finished'}</span>
                    <button class="btn small" onclick={() => checkRun(a.id)} disabled={runs[a.id]?.loading}>Check run</button></div>
                  {#if runs[a.id]?.run}
                    {@const r = runs[a.id].run}
                    <p class="sub">Run <code>{shortId(r.id)}</code> worker {r.worker}: {r.state}{r.terminal ? `, terminal ${r.terminal}` : ''}, failures {r.failures}, last heartbeat {relTime(r.last_heartbeat)}</p>
                  {:else if runs[a.id]?.none}<p class="sub" data-run-none>No run is recorded for this attempt.</p>
                  {:else if runs[a.id]?.error}<p class="sub err">{runs[a.id].error}</p>{/if}
                </li>
              {/each}
            </ul>
          {/if}
          {#if launching === card.id || card.status === 'running'}{#key card.id}<CardLiveRun {card} />{/key}{/if}
          <CardTranscript {card} />
        {:else if ui.tab === 'workspace'}
          <dl class="kv">
            <dt>File owner</dt><dd>{d.workspace ? d.workspace.file_owner ?? 'Unclaimed' : 'Unavailable'}</dd>
            <dt>Mode</dt><dd>{d.workspace?.mode ?? 'Unavailable'}</dd>
            <dt>Budget</dt><dd>{d.budget?.status ?? 'Unavailable'}</dd>
          </dl>
          <p class="hint">As the controller reports them.<InfoNote topic="workspace values">Values are what the controller reports. The controller enforces claims and budgets, not this page.</InfoNote></p>
          {#key card.id}<CardWorktree {card} />{/key}
          {#if !card.phone_workspace_notice}{#key card.id}<EnvironmentSelection project={projectId} {card} />{/key}{/if}
        {:else if ui.tab === 'patch'}
          {#if !d.patch}<p class="hint err">Patch unavailable.</p>
          {:else if !d.patch.length}<p class="hint">No recorded changes.</p>
          {:else}
            <p class="hint">Full file content per edit.<InfoNote topic="recorded changes">The controller records the full file content after each edit, not a line diff. Each file shows its base and result revisions.</InfoNote></p>
            {#each d.patch as p, i (i)}
              <figure class="diff">
                <figcaption>
                  <b class="truncate">{p.path}</b>
                  <span class="faint small">owner {p.owner} | claim gen {p.claim_generation}</span>
                  <code class="faint">{shortId(p.base_revision)} -> {shortId(p.result_revision)}</code>
                </figcaption>
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <pre tabindex="0" aria-label="Content of {p.path} after edit">{#each lines(p.after) as l, n (n)}<span class="ln">{n + 1}</span>{l}
{/each}</pre>
              </figure>
            {/each}
          {/if}
        {:else if ui.tab === 'review'}
          {#key card.id}<CardReviewTab {card} events={d.events} />{/key}
        {:else if ui.tab === 'checks'}
          {#if !checks}<p class="hint err">Checks unavailable. This is not the same as not run.</p>
          {:else if !checks.length}
            <p><code class="state not_run">not_run</code></p>
            <p class="hint">No check has been recorded for this card. A missing check is never treated as passed.</p>
          {:else}
            <p class="muted">{checks.length} recorded | {checks.filter(c => c.state === 'passed').length} passed | {failed} failed{checks.some(c => c.state === 'not_run') ? ` | ${checks.filter(c => c.state === 'not_run').length} not_run` : ''}</p>
            <ul class="plain">
              {#each checks as c, i (i)}
                <li class="ev"><span class="grow">{c.name}</span><code class="state {c.state}">{c.state}</code>
                  <span class="faint xs">rev {shortId(c.revision)} | {relTime(c.recorded_at)}</span></li>
              {/each}
            </ul>
          {/if}
          {#key `${card.id}:${d.key}`}<CardBuildLogs {cardId} />{/key}
          <ContractPanel events={d.events} checks={d.checks} />
        {:else if ui.tab === 'activity'}
          {#key card.id}<CardForgeActivity {card} />{/key}
          {#if !d.events}<p class="hint err">Events unavailable.</p>{:else}<EventGroups events={d.events} />{/if}
        {:else if ui.tab === 'workflow'}
          {#key card.id}<WorkflowTab {card} events={d.events} checks={d.checks} />{/key}
        {:else if ui.tab === 'links'}
          <LinksTab {card} />
          {#key card.id}<ForgeCardLinks {card} />{/key}
        {:else if ui.tab === 'publish'}
          {#key card.id}<CardPublication {card} />{/key}
          <dl class="kv">
            <dt>Policy</dt><dd><code>{ui.settings?.policy ?? 'Unavailable'}</code></dd>
            <dt>Enforced by</dt><dd>{ui.settings?.enforced_by ?? 'Unavailable'}</dd>
            <dt>Evidence</dt>
            <dd>{#if !checks}unavailable{:else if !checks.length}<code class="state not_run">not_run</code>{:else if failed}<code class="state failed">failed</code> ({failed} of {checks.length}){:else if checks.some(c => c.state !== 'passed')}<code class="state not_run">not_run</code> ({checks.filter(c => c.state !== 'passed').length} of {checks.length} not passed){:else}<code class="state passed">passed</code> ({checks.length} recorded){/if}</dd>
          </dl>
          <p class="hint">The controller enforces the policy.<InfoNote topic="publishing" data-publish-note>The controller enforces the publication policy and runs every publish step; this tab shows its state. Effect records (idempotency keys) cannot be looked up here: the controller has no endpoint that lists them, and the keys are opaque hashes. They are not typed in by hand.</InfoNote></p>
          <ContractPanel events={d.events} checks={d.checks} compact />
        {:else if ui.tab === 'conversations'}
          {#key card.id}<ConversationsView project={projectId} card={cardId} />{/key}
        {:else if ui.tab === 'files'}
          {#key card.id}<TransferredFiles project={projectId} card={cardId} />{/key}
        {:else if ui.tab === 'knowledge'}
          {#if artifactErr}<div class="note bad cluster between" role="alert" data-artifact-error><p>Artifacts could not be read: {artifactErr}</p>
            <button type="button" class="btn small" onclick={() => artifactRev++}>Retry</button></div>
          {:else if !artifacts}<p class="hint">Loading artifacts...</p>
          {:else if !artifacts.length}<p class="hint">No artifacts are linked to this card (owner kind "card").</p>
          {:else}
            <ul class="plain">{#each artifacts as a (a.id)}<li class="art"><b>{a.kind}</b> <code class="faint">{a.reference}</code><div class="muted"><Markdown text={a.summary} label="Artifact summary {a.kind}" compact /></div></li>{/each}</ul>
          {/if}
          <button class="btn small" onclick={() => (ui.view = 'knowledge')}>Open project knowledge</button>
        {/if}
      </div></section>
      </div>
      {#if card.plan && !planFirst}{#key card.id}<CardPlan {card} onrunning={markLaunching} />{/key}{/if}
      {#if !card.recipe && !card.phone_workspace_notice}{#key card.id}<CardBestOf {card} onactive={value => bestOfActive = value} />{/key}{/if}
      {#if !bestOfActive && !card.waiting_on_model && (autoRunOffered(card.status) || autoRanOn === card.id)}
        <div data-card-autorun>{#key [card.project_id, card.id, ui.auth.principal?.id].join(':')}<CardAutoRun {card} onrunning={markAutoRun} />{/key}</div>
      {:else if !bestOfActive && card.status === 'running'}<p class="hint xs" data-autorun-hidden>A run is in progress, so an automatic run is not offered.</p>{/if}
    {/if}
  {/if}
</section>

<style>
  .sticky-head { position: sticky; top: 0; z-index: var(--z-sticky); background: var(--bg); padding: var(--s-2) 0 var(--s-3); display: grid; gap: var(--gap-in); border-bottom: 1px solid var(--line); max-height: 40dvh; overflow: auto; }
  #insp-title { font-size: var(--fs-lg); line-height: 1.25; overflow-wrap: anywhere; }
  .sheet-outcome { position: sticky; top: var(--head-size); z-index: var(--z-sticky); background: var(--bg); display: grid; gap: var(--gap-in); max-height: 30dvh; overflow: auto; overflow-wrap: anywhere; }
  .sheet-outcome:not(:has(:global(.note))) { position: absolute; }
  .inspector { gap: var(--gap-in); }
  .inspector :global(:is(button,input,summary,select,textarea,[tabindex],details)) { scroll-margin-top: calc(var(--head-size) + var(--s-2)); }
  .inspector :global(.seg[role=tablist] > button) { justify-content: center; padding-inline: var(--s-1); flex: 1; }
  #insp-group-panel > :global(.seg[role=tablist]) { border: none; background: transparent; padding-inline: 0; margin-bottom: var(--s-2); }
  #insp-group-panel > :global(.seg[role=tablist] > button) { flex: none; padding-inline: var(--s-2); border-color: transparent; }
  #insp-group-panel > :global(.seg[role=tablist] > button.on) { color: var(--accent); background: var(--accent-soft); }
  .desc { overflow-wrap: anywhere; }
  @media (max-width: 390px) {
    .inspector :global(.seg[role=tablist] > button) { font-size: var(--fs-xs); padding-inline: 2px; }
  }
</style>
