<script>
  import {tick} from 'svelte';
  import {api, enc, post, del, apiUrl} from '../lib/api.js';
  import {need, refreshBoard, refreshDetail, submit, ui} from '../lib/store.svelte.js';
  import {PUBLISH_POLICIES, localApprovalKey, localCompletion, reviewLocation, reviewThreads, secondaryCandidate} from '../lib/review.js';
  import ReviewPublication from './ReviewPublication.svelte';
  import {candidateChecks, sharedTreeHint} from '../lib/checks.js';
  import {clock} from '../lib/format.js';
  import ConfirmButton from './ConfirmButton.svelte';
  import GitDiff from './GitDiff.svelte';

  let {card, review = $bindable(null)} = $props();
  const cardId = $derived(card.id);
  const base = $derived(`/cards/${enc(cardId)}/review`);
  const readOnly = $derived(!!need('POST', `${base}/comments`));
  const waiting = $derived(review?.publish_requested);
  const canDecide = $derived(!readOnly && card.status === 'review' && !!review?.attempt_id && !waiting);
  const author = $derived(ui.auth.principal?.name ?? 'operator');
  const phone = $derived(!!card.phone_workspace_notice);
  const revision = $derived(secondaryCandidate(card, review));
  const local = $derived(localCompletion(card, review));
  const threads = $derived(reviewThreads(review?.attempt_id, review?.comments));
  let history = $derived((review?.attempts ?? []).map(attempt => ({
    ...attempt,
    rows: threads.history.get(attempt.id) ?? [],
    decisions: review.history.filter(decision => decision.attempt_id === attempt.id),
  })).filter(attempt => attempt.rows.length || attempt.decisions.length || attempt.id === review.attempt_id));

  let anchor = $state(null), inlineBody = $state(''), generalBody = $state(''), summary = $state(''), note = $state('');
  let editing = $state(''), editBody = $state(''), busy = $state(false), error = $state(''), readError = $state('');
  let inlineField = $state(null);
  let readNumber = 0;

  async function load(path) {
    const number = ++readNumber;
    try {
      const result = await api(`${path}/comments`);
      if (path === base && number === readNumber) {
        readError = '';
        review = result;
      }
    } catch (e) {
      if (path === base && number === readNumber) readError = e.message;
    }
  }
  $effect(() => { const path = base; card.status; ui.loadedAt; void load(path); });
  $effect(() => {
    review?.attempt_id;
    anchor = null; inlineBody = generalBody = summary = note = editBody = ''; editing = '';
  });
  const sameAnchor = (a, b) => a && b && a.path === b.path && a.side === b.side && a.line === b.line;
  async function chooseAnchor(row) {
    anchor = row; inlineBody = '';
    await tick();
    inlineField?.focus();
  }
  async function write(message, action, finish, updateCard = false) {
    if (busy) return;
    const path = base;
    busy = true; error = '';
    try {
      const accepted = await submit(async () => {
        try { await action(path); }
        catch (e) {
          if (path === base) {
            error = e.message;
            if (e.status === 409) void load(path);
          }
          throw e;
        }
      }, message, card.title, {key: `review:${cardId}`, label: 'Saving review'});
      if (!accepted || path !== base) return;
      finish?.();
      await load(path);
      if (updateCard) await Promise.all([refreshDetail(), refreshBoard()]);
    } finally {
      busy = false;
    }
  }
  function add(text, location = {}) {
    const attempt_id = review.attempt_id;
    return write('Review comment added.', path => post(`${path}/comments`, {attempt_id, ...location, body: text}), () => {
      if (location.line) { anchor = null; inlineBody = ''; }
      else generalBody = '';
    });
  }
  const edit = (row, patch, finish) => write('Review comment updated.', path => api(`${path}/comments/${enc(row.id)}`, {method: 'PATCH', body: JSON.stringify(patch)}), finish);
  const remove = row => write('Review comment deleted.', path => del(`${path}/comments/${enc(row.id)}`));
  function decide(action, secondary) {
    const {attempt_id, publish_policy} = review;
    const payload = action === 'approve' ? {attempt_id, publish_policy, note} : {attempt_id, summary};
    if (secondary) {
      if (!canDecide || !revision || secondary.candidate_revision !== revision) return;
      payload.secondary_publication = secondary;
    }
    const message = action === 'approve' ? 'Review approved.' : 'Changes requested.';
    return write(message, path => post(`${path}/${action}`, payload), () => { summary = note = ''; anchor = null; }, true);
  }
  function publishBranch() {
    const attempt_id = review.attempt_id;
    return write('Branch publication requested.', () => post(`/cards/${enc(cardId)}/publish/branch`, {attempt_id}, 120000));
  }
  const decisionLabel = kind => ({'review.changes_requested': 'Changes requested', 'review.approved': 'Approved', 'review.publish_requested': 'Publication requested'})[kind];
</script>

{#snippet commentRow(row, showLocation = false)}
  <article class="item-card review-comment" data-review-comment={row.id} aria-label={`Review comment by ${row.author}`}>
    <div class="cluster">
      <strong class="wrap-any">{row.author}</strong>
      <time class="faint xs" datetime={row.created_at}>{clock(row.created_at)}</time>
      {#if showLocation}<span class="muted wrap-any">{reviewLocation(row)}</span>{/if}
      {#if row.outdated}<span class="badge" data-tone="warn">Outdated</span>{/if}
      {#if row.resolved_at}<span class="badge" data-tone="ok">Resolved</span>{/if}
    </div>
    {#if editing === row.id}
      <form class="form" onsubmit={e => { e.preventDefault(); edit(row, {body: editBody}, () => editing = ''); }}>
        <label class="field">Edit comment<textarea rows="2" maxlength="2048" required bind:value={editBody}></textarea></label>
        <div class="cluster">
          <button class="btn small" disabled={busy || !editBody.trim()}>Save comment</button>
          <button class="btn small ghost" type="button" onclick={() => editing = ''}>Cancel edit</button>
        </div>
      </form>
    {:else}
      <p class="review-text wrap-any">{row.body}</p>
    {/if}
    {#if !readOnly && editing !== row.id}
      <div class="cluster">
        <button class="btn small" type="button" disabled={busy} onclick={() => edit(row, {resolved: !row.resolved_at})}>{row.resolved_at ? 'Unresolve' : 'Resolve'}</button>
        {#if row.author === author}
          <button class="btn small ghost" type="button" disabled={busy} onclick={() => { editing = row.id; editBody = row.body; }}>Edit</button>
          <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={busy} onconfirm={() => remove(row)} />
        {/if}
      </div>
    {/if}
  </article>
{/snippet}

{#snippet inlineThread(row, comments)}
  {#if comments.length || (canDecide && sameAnchor(row, anchor))}
    <div class="stack tight inline-thread" data-review-thread={reviewLocation(row)}>
      {#each comments as comment (comment.id)}{@render commentRow(comment)}{/each}
      {#if canDecide && sameAnchor(row, anchor)}
        <form class="form" onsubmit={e => { e.preventDefault(); add(inlineBody, row); }}>
          <label class="field">Comment on {reviewLocation(row)}<textarea rows="2" maxlength="2048" required bind:this={inlineField} bind:value={inlineBody}></textarea></label>
          <div class="cluster">
            <button class="btn small" disabled={busy || !inlineBody.trim()}>Add inline comment</button>
            <button type="button" class="btn small ghost" onclick={() => anchor = null}>Cancel comment</button>
          </div>
        </form>
      {/if}
    </div>
  {/if}
{/snippet}

{#if readError}<p class="note bad" role="alert">Review unavailable. {readError}</p>
{:else if !review}<p class="hint">Loading review.</p>
{:else}
  {#if error}<p class="note bad" role="alert">{error}</p>{/if}
  {#if waiting}
    {@const destination = waiting.secondary_publication}
    <p class="note info wrap-any" role="status" data-publish-requested>Approved: waiting for publish ({destination
      ? `${destination.action === 'branch' ? 'Branch' : 'Draft PR or MR'} on ${destination.repository_key}`
      : PUBLISH_POLICIES[waiting.policy]?.label ?? waiting.policy}).</p>
  {/if}
  {#if review.manual_rework && card.status === 'todo'}<p class="note info">Changes requested. This card stays in Todo until an operator starts the next run.</p>{/if}
  {#if review.attempt_id}
    <p class="hint">Candidate checks: {candidateChecks(review.checks).map(c => `${c.label.toLowerCase()} ${c.state}`).join(', ')}.</p>
    {#if sharedTreeHint(review.checks)}<p class="hint" data-shared-tree-hint>{sharedTreeHint(review.checks)}</p>{/if}
    {#if phone && review.checks?.candidate_revision}<a class="btn small" href={apiUrl(`${base}/patch`)} download="entropy-card.patch">Download patch</a>{/if}
    {#key review.attempt_id}
      <details class="disclosure">
        <summary><h4>Candidate diff</h4></summary>
        <div class="dbody">
          {#if canDecide}<p class="hint">Select a line number to add a comment.</p>{/if}
          <GitDiff patch={review.patch ?? ''} truncated={review.truncated} reviewThread={inlineThread} onanchor={canDecide ? chooseAnchor : undefined} threadsFor={threads.at} />
        </div>
      </details>
    {/key}
    <h4>General comments</h4>
    {#each threads.general as comment (comment.id)}{@render commentRow(comment)}{/each}
    {#if canDecide}
      <form class="form" onsubmit={e => { e.preventDefault(); add(generalBody); }}>
        <label class="field">General comment<textarea rows="2" maxlength="2048" required bind:value={generalBody}></textarea></label>
        <div><button class="btn small" disabled={busy || !generalBody.trim()}>Add general comment</button></div>
      </form>
    {:else if !threads.general.length}<p class="hint">No general comments.</p>{/if}
  {:else}<p class="hint">No verified candidate diff is available for this attempt.</p>{/if}
  {#if canDecide}
    <form class="form" onsubmit={e => { e.preventDefault(); decide('request-changes'); }}>
      <h4>Request changes</h4>
      <label class="field">Summary<textarea rows="3" maxlength="2048" required bind:value={summary}></textarea></label>
      {#if threads.unresolved.length}
        <p class="hint">Unresolved comments for the next run:</p>
        <ul class="plain stack tight" aria-label="Unresolved comments">
          {#each threads.unresolved as comment (comment.id)}
            <li class="wrap-any"><b>{reviewLocation(comment)}</b> — {comment.body}{#if comment.outdated} <span class="badge" data-tone="warn">Outdated</span>{/if}</li>
          {/each}
        </ul>
      {:else}<p class="hint">No unresolved comments. The next run receives the summary.</p>{/if}
      <div><button class="btn" disabled={busy || !summary.trim()}>Request changes</button></div>
    </form>
    <div class="form">
      <h4>Approve</h4>
      <label class="field">Approval note (optional)<textarea rows="2" maxlength="2048" bind:value={note}></textarea></label>
      {#if local}
        <p class="note info wrap-any" data-local-completion>Local completion: approval moves the card to Done and keeps the candidate as a local patch.
          {review.publish_policy === 'patch_only' ? 'The project policy is Local patch only.' : 'This is a delegated child card; its parent card publishes the work.'}
          No branch is pushed and no forge is contacted.</p>
        <!-- t_f72b10cd: an armed confirmation never carries over to another card, attempt, policy or revision. -->
        {#key localApprovalKey(card, review)}
          {@const armedFor = localApprovalKey(card, review)}
          <div><ConfirmButton danger={false} label="Approve" confirmLabel="Confirm local completion" disabled={busy}
            onconfirm={() => { if (armedFor === localApprovalKey(card, review)) decide('approve'); }} /></div>
        {/key}
      {:else if PUBLISH_POLICIES[review.publish_policy]}
        {#key JSON.stringify([card.project_id, cardId, review.attempt_id, review.publish_policy, revision])}
          <ReviewPublication project={card.project_id} {revision} policy={review.publish_policy} {busy}
            approve={selection => decide('approve', selection)} />
        {/key}
      {:else}<p class="hint">The publication policy is unavailable.</p>{/if}
    </div>
  {:else if readOnly && card.status === 'review'}<p class="hint">The operator role is required to review this card.</p>{/if}
  {#if phone && !readOnly && card.status === 'done' && review.attempt_id && review.history.some(row => row.kind === 'review.approved' && row.attempt_id === review.attempt_id)}
    {#if review.phone_branch}<p class="note ok" role="status">{review.phone_branch.message}: <code>{review.phone_branch.branch}</code></p>
    {:else}<ConfirmButton danger={false} label="Publish branch" confirmLabel="Confirm branch push" disabled={busy} onconfirm={publishBranch} />{/if}
  {/if}
  <h4>Review history</h4>
  {#each history as attempt (attempt.id)}
    <details class="disclosure">
      <summary>Attempt {attempt.number}{attempt.id === review.attempt_id ? ' (current)' : ''}</summary>
      <div class="stack tight history-body">
        {#each attempt.decisions as decision}
          <p class="review-text wrap-any"><b>{decisionLabel(decision.kind)}</b> — {decision.reviewer}, {clock(decision.at)}{#if decision.summary || decision.note}: {decision.summary || decision.note}{/if}</p>
        {/each}
        {#each attempt.rows as comment (comment.id)}{@render commentRow(comment, true)}{/each}
        {#if !attempt.rows.length && !attempt.decisions.length}<p class="hint">No review decision.</p>{/if}
      </div>
    </details>
  {:else}<p class="hint">No review history.</p>{/each}
{/if}

<style>
  .inline-thread, .history-body {min-width: 0; padding: var(--s-2);}
  .inline-thread {background: var(--surface-2); border-block: 1px solid var(--line-soft);}
  .review-comment {min-width: 0; background: var(--surface);}
  .review-text {white-space: pre-wrap;}
  textarea {width: 100%; min-width: 0;}
</style>
