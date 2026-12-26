<script>
  import {api, enc, post} from '../lib/api.js';
  import {profilesPath} from '../lib/profiles.js';
  import {isBusy, need, refreshBoard, refreshDetail, submit, ui} from '../lib/store.svelte.js';
  import {localApprovalKey, localCompletion, PUBLISH_POLICIES} from '../lib/review.js';
  import RoleNeed from './RoleNeed.svelte';
  import {reviewProse} from '../lib/auto-review.js';

  let {card, review, publicationOwns, events} = $props();
  const path = $derived(`/cards/${enc(card.id)}/review/run`);
  const required = $derived(need('POST', path));
  const key = $derived(`review:${card.id}`);
  const profile = $derived(ui.boardErrors.some(e => e.startsWith('settings:')) ? undefined : ui.settings?.auto_review_profile);
  const revision = $derived(review?.checks?.candidate_revision);
  const project = $derived(card.project_id);
  let reviewerName = $state('');
  $effect(() => {
    const id = profile, scope = project;
    reviewerName = '';
    if (!id || !scope || !eligible) return;
    let active = true;
    api(profilesPath(scope)).then(data => {
      if (active) reviewerName = data.profiles?.find(row => row.id === id)?.name ?? '';
    }).catch(() => {}); // The saved profile ID still identifies the reviewer.
    return () => { active = false; };
  });
  // Events arrive oldest first. A later claim supersedes any earlier failure.
  const latest = $derived.by(() => {
    for (let i = (events?.length ?? 0) - 1; i >= 0; i--) {
      const event = events[i];
      if (event.card_id !== card.id || !['auto_review.claimed', 'auto_review.unsent', 'auto_review.finished', 'auto_review.stopped', 'manual_review.claimed', 'manual_review.finished'].includes(event.kind)) continue;
      let detail;
      try { detail = JSON.parse(event.detail); }
      catch { return {blocked: true}; }
      if (!detail?.attempt_id) return {blocked: true};
      if (detail.attempt_id !== review?.attempt_id) continue;
      return {kind: event.kind, detail};
    }
    return null;
  });
  const retry = $derived.by(() => {
    const d = latest?.detail;
    if (!d || !['manual_review.finished', 'auto_review.finished'].includes(latest.kind) ||
      d.result !== 'needs_operator' || d.verdict !== null || d.candidate_revision !== revision ||
      typeof d.reviewer_session !== 'string' || !d.reviewer_session.trim() ||
      ui.sessions?.some(s => s.id === d.reviewer_session && s.status === 'running')) return null;
    return d;
  });
  // The automatic review stopped before it sent a request. After these reasons the controller lets the operator start one.
  const stopped = $derived(latest?.kind === 'auto_review.stopped' && ['sensitive_evidence', 'reviewer_unavailable'].includes(latest.detail.reason_code));
  // The controller removed the claim because the request was not sent.
  const unsent = $derived(latest?.kind === 'auto_review.unsent');
  const eligible = $derived(card.status === 'review' && !card.recipe && !card.phone_workspace_notice && review?.checks?.workspace !== 'folder' &&
    !!events && (!latest || stopped || unsent || !!retry) && !card.parent_id && !publicationOwns && !review?.publish_requested &&
    !!review?.attempt_id && review.checks?.regression === 'passed' &&
    typeof revision === 'string' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(revision) &&
    Object.hasOwn(PUBLISH_POLICIES, review.publish_policy));
  const local = $derived(localCompletion(card, review));
  const disabled = $derived(!eligible || !profile || !!required || ui.busy || isBusy(key) || isBusy(`card:${card.id}`) || ui.moving[card.id]);
  const target = $derived(disabled ? '' : JSON.stringify([localApprovalKey(card, review), profile, local, ui.auth.principal?.id, retry?.reviewer_session]));
  let armedFor = $state(''), running = $state(false), message = $state(''), error = $state('');
  const armed = $derived(!!target && armedFor === target);
  let pending = $state(null), acknowledged = $state(false);
  const warning = $derived(target && pending?.target === target ? pending.warning : null);
  function cancel() {
    armedFor = '';
    pending = null;
    acknowledged = false;
  }
  $effect(() => {
    if ((armedFor && armedFor !== target) || (pending && pending.target !== target)) cancel();
  });

  function validWarning(value) {
    const text = v => typeof v === 'string' && v.trim().length > 0;
    return text(value?.confirmation) && text(value.provider) && text(value.model) &&
      typeof value.hosted === 'boolean' && Array.isArray(value.locations) && value.locations.length > 0 &&
      value.locations.every(loc => text(loc?.path) && Number.isSafeInteger(loc.line) && loc.line > 0);
  }

  async function run() {
    if (!target || running || (warning && !acknowledged)) return;
    message = error = '';
    if (!armed && !warning) { armedFor = target; return; }
    const requested = target, confirmation = warning?.confirmation;
    cancel();
    running = true;
    const body = {attempt_id: review.attempt_id, candidate_revision: revision, publish_policy: review.publish_policy};
    if (retry) body.retry_session_id = retry.reviewer_session;
    if (confirmation) body.credential_confirmation = confirmation;
    let challenge;
    try {
      await submit(async () => {
        try {
          const result = await post(path, body, 600000);
          message = result.message;
          return message;
        } catch (e) {
          if (e.status === 409 && e.detail?.credential_warning) {
            if (!confirmation && validWarning(e.detail.credential_warning)) {
              challenge = e.detail.credential_warning;
              return 'Review paused. Check the possible credentials before continuing.';
            }
            error = 'Review confirmation is unavailable or stale. Start a new review.';
            throw new Error(error);
          }
          error = e.detail?.error || e.message;
          throw e;
        } finally {
          await Promise.all([refreshDetail(), refreshBoard()]);
        }
      }, text => text, card.title, {key, label: `Reviewing ${card.title}`});
      // submit has released the busy key and both reads have refreshed the target.
      if (challenge && requested === target) pending = {target: requested, warning: challenge};
    } finally { running = false; }
  }
</script>

{#if eligible || running || message || error}
  <section class="stack tight" aria-label="Run adversarial review">
    {#if running}
      <p class="note info" role="status">Review in progress. This can take several minutes.</p>
    {:else if eligible}
      {#if retry}
        <p class="note warn wrap-any"><strong>Previous review:</strong> {reviewProse(retry.reason, 512) || 'No verdict recorded.'}</p>
      {/if}
      {#if profile}
        <p class="hint wrap-any">Reviewer: <strong>{reviewerName || profile}</strong> · Candidate <code>{revision.slice(0, 12)}</code></p>
      {:else if profile === undefined}
        <p class="note warn">Reviewer settings are unavailable.</p>
      {:else}
        <p class="note warn">No reviewer configured. Set an adversarial reviewer in the project settings.</p>
      {/if}
      {#if armed || warning}
        <div class="note warn stack tight wrap-any" id="review-consequences" role="status">
          {#if retry}<p>The previous review may have been billed. Retrying sends a new request.</p>{/if}
          {#if warning}
            <strong>Possible credentials in the patch</strong>
            <p>{warning.hosted ? 'Hosted' : 'Local'} reviewer: <b>{warning.provider}</b> · <b>{warning.model}</b></p>
            <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard users must be able to scroll a long list) -->
            <ul class="plain matches" tabindex="0" aria-label="Possible credential locations">
              {#each warning.locations as location}
                <li><code>{location.path}</code> · diff line {location.line}</li>
              {/each}
            </ul>
            <p>Review once sends the full, unchanged patch to this reviewer and applies the verdict to <code>{revision.slice(0, 12)}</code>.</p>
          {:else}
            <p>Apply the verdict to <code>{revision}</code>?</p>
          {/if}
          <p>
            {#if local}Approval can mark this card Done without publication.
            {:else}Approval can start publication. {PUBLISH_POLICIES[review.publish_policy].label}: {PUBLISH_POLICIES[review.publish_policy].detail}{/if}
            A request for changes can start another run for rework.
          </p>
        </div>
      {/if}
      {#if warning}
        <label class="check"><input type="checkbox" bind:checked={acknowledged} aria-describedby="review-consequences">
          I checked every match. These are test values, not real credentials.</label>
      {/if}
      <div class="cluster">
        <button type="button" class="btn primary" disabled={disabled || (!!warning && !acknowledged)} onclick={run} aria-describedby={armed || warning ? 'review-consequences' : undefined}>
          {warning ? 'Review once' : armed ? 'Confirm and apply verdict' : retry ? 'Retry review' : 'Run review'}
        </button>
        {#if armed || warning}<button type="button" class="btn ghost" onclick={cancel}>Cancel</button>{/if}
        <RoleNeed need={required} role="operator" what="running a review" />
      </div>
    {/if}
    {#if error}<p class="note bad wrap-any" role="alert">{error}</p>
    {:else if message}<p class="note info wrap-any" role="status">{message}</p>{/if}
  </section>
{/if}

<style>
  .matches { max-height: 10rem; overflow: auto; }
  .matches code { white-space: normal; overflow-wrap: anywhere; }
</style>
