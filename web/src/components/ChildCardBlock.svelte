<script>
  // A child card in its parent card's transcript (M775), drawn like a subagent block: the header has the status, the title, the assignee and the
  // usage ("~" when estimated); expanded it shows the result excerpt and Open card, which selects the child in the inspector. The controller
  // updates the entry in place; the transcript reads it again with the card transcript route.
  import AnswerText from './AnswerText.svelte';
  import {CHILD_STATUS_TONE} from '../lib/messages.js';
  import {usageText} from '../lib/subagents.js';
  import {redactText, shortId} from '../lib/format.js';
  import {selectCard} from '../lib/store.svelte.js';
  let {child} = $props();
  const uid = 'cc-' + Math.random().toString(36).slice(2, 8);
  let open = $state(false);
  const use = $derived(usageText(child?.usage));
  const title = $derived(child?.title || shortId(child?.cardId));
  const name = $derived(`Child card ${title}, ${child?.status}${child?.assignee ? `, assigned to ${child.assignee}` : ''}${use ? `, ${use}` : ''}`);
</script>

<section class="sub ccard" data-child-card={child?.cardId} data-status={child?.status} data-open={open ? 'true' : 'false'} aria-label={name}>
  <div class="sub-h">
    <button type="button" class="sub-t" aria-expanded={open} aria-controls={uid} aria-label="{name}. {open ? 'Hide' : 'Show'} its result" onclick={() => (open = !open)}>
      <span class="think-chev" aria-hidden="true"></span>
      <span class="badge" data-status={child?.status} data-tone={CHILD_STATUS_TONE[child?.status] ?? 'unknown'} data-cc-status><span class="shape" aria-hidden="true"></span>{child?.status}</span>
      <span class="sub-k">child card</span>
      <b class="sub-a" data-cc-title>{redactText(title)}</b>
      {#if child?.assignee}<span class="sub-d" data-cc-assignee>{redactText(child.assignee)}</span>{/if}
    </button>
    {#if use}<span class="sub-u faint xs num" data-cc-usage>{use}</span>{/if}
  </div>
  <div class="sub-b" id={uid} hidden={!open}>
    {#if open}
      {#if child.resultExcerpt}<div class="sub-res" data-cc-result><span class="eyebrow">Result</span><AnswerText text={child.resultExcerpt} label="result of child card {title}" compact /></div>
      {:else}<p class="hint xs" data-cc-noresult>No result yet.</p>{/if}
    {/if}
  </div>
  <div class="sub-f ccard-f"><button type="button" class="btn small ghost" data-cc-open aria-label="Open card {title}" onclick={() => selectCard(child.cardId)}>Open card</button><code class="faint xs" title={child?.cardId}>{shortId(child?.cardId)}</code></div>
</section>
