<script>
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import CardReview from './CardReview.svelte';
  import CardAutoReview from './CardAutoReview.svelte';
  import RunReview from './RunReview.svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import {publicationOwnsCard} from '../lib/publication.js';
  import {ui, workflow, need} from '../lib/store.svelte.js';
  import {statusActions, recipientOptions} from '../lib/format.js';

  let {card, events} = $props();
  const publicationOwns = $derived(publicationOwnsCard(card.publish));
  const actions = $derived(publicationOwns ? [] : statusActions(card));
  let review = $state(null);
  const reviewReadOnly = $derived(!!need('POST', '/cards/card/review/approve'));
  const legacyReview = $derived(!!review && !review.attempt_id && !reviewReadOnly);
  const hasReview = $derived(card.status === 'review' || !!review?.attempt_id || events?.some(event => event.kind.startsWith('review.')));
  const reviewers = $derived([{value: 'operator', label: 'operator', sub: 'this page: the human reviewer'},
    ...recipientOptions({agents: ui.agents ?? [], global: ui.agentsGlobal, runs: ui.runs ?? [], sessions: ui.sessions ?? []})]);

  let reviewer = $state(''), rationale = $state('');
  const cardId = $derived(card.id);
  $effect(() => { cardId; reviewer = ''; rationale = ''; });
  onMount(() => registerDraft({
    scope: 'card', label: 'review form',
    dirty: () => !!rationale.trim(),
    discard: () => { reviewer = ''; rationale = ''; }
  }));

  const changes = async () => {
    if (await workflow('changes', {reviewer, rationale: rationale.trim()}, r => `Changes requested by ${reviewer}. The card is now ${r.status}.`)) {
      reviewer = ''; rationale = '';
    }
  };
  const reopen = () => workflow('reopen-review', {}, r => `Review reopened. The card is ${r.status}.`);
</script>

<div class="stack">
  {#key ui.auth.principal?.id}
    <RunReview {card} {review} {publicationOwns} {events} />
  {/key}
  <CardAutoReview {card} {review} {events} />

  {#if hasReview}
    <section class="stack tight" aria-label="Review">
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
  {:else}
    <p class="hint">No candidate review is recorded for this card yet. When a run submits changes for review, the diff and approval controls appear here.</p>
  {/if}
</div>
