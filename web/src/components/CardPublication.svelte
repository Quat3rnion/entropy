<script>
  import ConfirmButton from './ConfirmButton.svelte';
  import {post, enc} from '../lib/api.js';
  import {ui, need, refreshBoard, refreshDetail, submit} from '../lib/store.svelte.js';
  import {safeHref} from '../lib/toolfmt.js';
  import {publicationLabel, canAbandonPublication} from '../lib/publication.js';
  let {card} = $props();
  const publication = $derived(card.publish);
  const href = $derived(safeHref(publication?.url));
  const path = $derived(`/cards/${enc(card.id)}/publish`);
  const canOperate = $derived(!need('POST', path + '/retry'));
  const checks = $derived(publication?.check_details ?? card.waiting_on_forge?.check_details);
  const checkLabels = {success: 'Passed', failure: 'Failed', queued: 'Queued', running: 'Running', cancelled: 'Canceled', skipped: 'Skipped'};
  let busy = $state(false), error = $state(''), receipt = $state('');
  const ACTION = {retry: 'Retry publish', abandon: 'Abandon publish'};

  // 2.09: one press sends one request and records one receipt: accepted with the state the controller answered, or the refusal.
  // The local busy flag stays; a refresh only reads, so it cannot send the action again.
  async function act(action) {
    if (busy) return;
    const id = card.id, title = card.title;
    error = ''; receipt = ''; busy = true;
    try {
      const accepted = await submit(async () => {
        try { return await post(`${path}/${action}`, {confirm: true}); }
        catch (e) {
          if (id === card.id) error = e.message;
          throw e;
        }
      }, row => {
        const text = `${ACTION[action]} accepted. ${publicationLabel(row?.state ? row : null)}.`;
        if (id === card.id) receipt = text;
        return text;
      }, title, {key: `publication:${id}`, label: ACTION[action]});
      if (!accepted || id !== card.id) return;
      await Promise.all([refreshBoard(), refreshDetail()]);
    } finally { busy = false; }
  }
</script>

<section class="stack tight" aria-label="Publication">
  <h3>Publication</h3>
  <p role="status" data-publish-state>{publicationLabel(publication)}</p>
  {#if publication}
    <dl class="kv">
      {#if publication.secondary_publication}
        <dt>Secondary</dt><dd class="wrap-any">{publication.secondary_publication.repository_key}</dd>
        {#if publication.branch}<dt>Branch</dt><dd class="wrap-any">{publication.branch}</dd>{/if}
      {/if}
      {#if href}<dt>Forge</dt><dd><a href={href} target="_blank" rel="noopener noreferrer">{publication.forge === 'GitLab' ? 'MR' : 'PR'} #{publication.number}</a></dd>{/if}
      {#if publication.candidate_revision}<dt>Candidate</dt><dd><code class="wrap-any">{publication.candidate_revision}</code></dd>{/if}
      {#if publication.merge_commit}<dt>Merge commit</dt><dd><code class="wrap-any">{publication.merge_commit}</code></dd>{/if}
      {#if publication.reason}<dt>Reason</dt><dd class="wrap-any">{publication.reason}</dd>{/if}
    </dl>
    {#if publication.secondary_publication}
      <p class="hint">Entropy does not merge this branch. Create releases outside Entropy.</p>
    {/if}
    {#if checks?.length}
      <ul class="plain stack tight" aria-label="Forge checks">
        {#each checks as check}
          {@const link = safeHref(check.url)}
          <li class="cluster">
            <span class="badge" data-tone={check.status === 'success' ? 'ok' : check.status === 'failure' ? 'bad' : 'info'}>{checkLabels[check.status] ?? 'Unknown'}</span>
            {#if link}<a href={link} target="_blank" rel="noopener noreferrer">{check.name}</a>{:else}<span>{check.name}</span>{/if}
          </li>
        {/each}
      </ul>
    {:else if card.waiting_on_forge}
      <p class="hint">The forge has not reported checks.</p>
    {/if}
    {#if publication.state === 'draft_open'}
      <p class="hint">Finish this draft on the forge.</p>
    {/if}
    {#if canAbandonPublication(publication)}
      {#if canOperate}
        <div class="cluster">
          {#if publication.state === 'failed'}
            <ConfirmButton label="Retry publish" confirmLabel="Confirm retry publish" disabled={busy || ui.busy} danger={false} onconfirm={() => act('retry')} />
          {/if}
          <ConfirmButton label="Abandon publish" confirmLabel="Confirm abandon publish" disabled={busy || ui.busy} onconfirm={() => act('abandon')} />
        </div>
        {#if publication.state === 'failed'}<p class="hint">Before retrying, check the PR on the forge.</p>{/if}
        <p class="hint">Abandon stops publication in Entropy. It does not close the PR or delete its branch.</p>
      {:else}<p class="hint">Only operators can retry or abandon publication.</p>{/if}
    {/if}
  {/if}
  {#if error}<p role="alert" class="note bad">{error}</p>
  {:else if receipt}<p role="status" class="note ok slim" data-publish-receipt>{receipt}</p>{/if}
</section>
