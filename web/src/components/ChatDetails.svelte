<script>
  // The end of the small line under the message box: the context ring with its share, "compacted N×" when the session was compacted, and a panel
  // with the rest: context facts, the list of compactions, the recorded cost, usage, and the keys. Unknown stays unknown, never 0.
  import ChatPop from './ChatPop.svelte';
  import ChatUsage from './ChatUsage.svelte';
  import ContextMeter from './ContextMeter.svelte';
  import SpendMark from './SpendMark.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {relTime, clock} from '../lib/format.js';
  import {contextView, contextFacts, compactionText, timesText, COMPACT_AT} from '../lib/context.js';
  import {spendDetail} from '../lib/spending.js';
  import {MAX_LABEL} from '../lib/attachments.js';
  // compactions: {total, entries}, or null when the count is not known.
  let {snap = null, error = '', compactions = null, spendingPath = '', usage = null, usageErr = '', usageScope = 'all', acp = false, specialist = '', catalogLine = ''} = $props();
  let open = $state(false), spend = $state(null);
  const v = $derived(contextView(error ? null : snap));
  const total = $derived(compactions?.total ?? null);
  const facts = $derived(contextFacts(error ? null : snap, t => `${relTime(t, ui.now)} (${clock(t)})`, total));
  const cost = $derived(spendDetail(spend?.spend));
  const newest = $derived([...(compactions?.entries ?? [])].reverse());
  const label = $derived(acp ? 'Chat details' : [error ? 'Chat context: unavailable' : `Chat context: ${v.label}`, total ? `Compacted ${timesText(total)}` : '', 'Details'].filter(Boolean).join('. '));
</script>

<ChatPop label="Chat details" bind:open align="end" fieldFirst={false} btnLabel={label} title={label} data-context-pop>
  {#snippet button()}
    <!-- The meter stays mounted without a measurement: it also reads the recorded cost. -->
    {#if !acp}<ContextMeter compact {snap} name="Chat context" {spendingPath} onspend={row => (spend = row)} mark={false} />{/if}
    {#if error && !acp}<span class="cm cm-err xs" data-context-error title={error}>Context unavailable</span>
    {:else if acp || v.state === 'none'}<span>Details</span>{/if}
    {#if total && !acp}<span class="nowrap" data-compactions>compacted {total}×</span>{/if}
  {/snippet}
  <div class="cd">
    <h3 tabindex="-1" data-autofocus>Chat details</h3>
    {#if !acp}
      {#if error}<p class="note bad slim wrap-any" role="alert">The context could not be read: {error}</p>
      {:else if facts.length}
        <dl class="kv small-kv cd-kv">{#each facts as [k, val] (k)}<dt>{k}</dt><dd class="wrap-any" data-fact={k.toLowerCase()} data-unknown-window={k === 'Window' && v.state === 'unknown' ? '' : undefined}>{val}</dd>{/each}</dl>
      {:else}<p class="hint xs">The context is not measured yet. {total === null ? 'The number of compactions is unknown.' : total ? `This session was compacted ${timesText(total)}.` : ''}</p>{/if}
      {#if newest.length}
        <ul class="plain cd-list" aria-label="Compactions, newest first" data-compaction-list>
          {#each newest as c (c.id)}<li><span class="faint">{#if c.at}<time datetime={c.at} title={relTime(c.at, ui.now)}>{clock(c.at)}</time>{:else}during this answer{/if}</span> <span class="num">{compactionText(c)}</span></li>{/each}
        </ul>
      {/if}
      <p class="hint xs">Entropy compacts the history at {Math.round(COMPACT_AT * 100)}% of a known window. The token counts of a compaction are estimates.</p>
      {#if cost}<p class="hint xs" data-cost><SpendMark row={spend} /> {cost}</p>{/if}
    {/if}
    <ChatUsage {usage} {usageErr} {usageScope} />
    <details class="disclosure flat"><summary>{acp ? 'Keys' : 'Keys, skills and files'}</summary><div class="dbody">
      <p class="hint xs" data-limit>Enter sends{acp ? '' : ', or queues while the agent runs'}. {#if !acp}Ctrl+Enter or Cmd+Enter interrupts the run with your message. {/if}Shift+Enter adds a line. Up and Down recall earlier messages.
        {#if acp}Text only: an ACP agent takes no attachments.{:else}Type $ for skills and @ for {specialist ? 'profiles' : 'agents and tools'}. Files up to {MAX_LABEL}. Attached file content may be sent to the providers you configured. Drop files on the message box, paste an image, or use +.{#if catalogLine}{' '}<span data-catalog>{catalogLine}</span> Only a trusted, enabled skill that a message names with <code>$name</code> adds its instructions to the model request (up to 6000 characters).{/if}{/if}</p>
    </div></details>
  </div>
</ChatPop>

<style>
  .cd { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--gap-in); min-width: 0; }
  .cd h3 { font-size: var(--fs-sm); }
  .cd h3:focus { outline: none; }
  .cd :is(p, dl) { margin: 0; }
  .cd-kv { grid-template-columns: max-content minmax(0, 1fr); gap: 2px var(--s-3); font-size: var(--fs-xs); }
  .cd-kv dd { margin: 0; }
  .cd-list { display: grid; gap: 2px; max-height: 9.5rem; overflow: auto; padding: var(--s-1) var(--s-2); border: 1px solid var(--line-soft); border-radius: var(--r-sm); font-size: var(--fs-xs); }
  .cd-list li { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 0 var(--s-3); }
</style>
