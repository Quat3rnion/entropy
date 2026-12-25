<script>
  // Context occupancy meter (M7.27): a small ring and "4.2k / 262k · 2%". Neutral below 75% of the window, warning at 75%, error at 90%;
  // "~" when the controller estimated the count. With no known window it shows "4.2k tokens" with an empty ring. With no snapshot it renders
  // nothing (empty="hide"), or "not measured" where a value slot is expected (empty="text"). Never 0 for unknown.
  // Full meters open a popup (InfoNote) with model, tokens, window, percent, compactions and the time. Compact meters (board tiles and rows)
  // are text only, because they sit inside a button that opens the card.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {relTime, clock} from '../lib/format.js';
  import {contextView, contextFacts, COMPACT_AT} from '../lib/context.js';
  import {api} from '../lib/api.js';
  import SpendMark from './SpendMark.svelte';
  import {coalesced} from '../lib/coalesce.js';
  let {snap = null, compact = false, empty = 'hide', name = 'Context', spendingPath = '', onspend} = $props();
  let spend = $state(null), spendReader = $state(null);
  // One reader per spending path: the first read starts at once. A streamed turn sends a measurement per model request; those share
  // one trailing read at most every 2 s (3.07), and the last measurement is always followed by a read.
  $effect(() => {
    const path = spendingPath;
    if (!path) { spend = null; spendReader = null; return; }
    const reader = coalesced(signal => api(path, {signal}).then(data => {
      if (!signal.aborted) spend = {path, data};
    }, () => {
      if (!signal.aborted) spend = null;
    }));
    spendReader = reader;
    return () => reader.cancel();
  });
  $effect(() => { onspend?.(spend?.path === spendingPath ? spend.data : null); return () => onspend?.(null); });
  // Reload recorded spend when the meter receives another measurement.
  $effect(() => { snap; spendReader?.request(); });
  const v = $derived(contextView(snap));
  // The count and the share are separate, so a narrow composer can show only the share.
  const cut = $derived(v.state === 'known' ? v.label.lastIndexOf('\u00b7') + 2 : 0);
  const facts = $derived(contextFacts(snap, t => `${relTime(t, ui.now)} (${clock(t)})`));
  // The ring: the arc is the share of the window, capped at a full circle. pathLength 100 makes the dash a percent.
  const arc = $derived(v.ratio === null ? 0 : Math.max(v.ratio > 0 ? 2 : 0, Math.min(100, v.ratio * 100)));
</script>

{#snippet ring()}
  <svg class="cm-ring" viewBox="0 0 20 20" width="16" height="16" aria-hidden="true" focusable="false">
    <circle class="cm-track" cx="10" cy="10" r="8" pathLength="100" />
    {#if arc}<circle class="cm-arc" cx="10" cy="10" r="8" pathLength="100" stroke-dasharray="{arc} 100" transform="rotate(-90 10 10)" />{/if}
  </svg>
{/snippet}

{#if v.state === 'none'}
  {#if empty === 'text'}<span class="cm cm-none faint" data-context-meter data-state="none">not measured</span>{/if}
{:else if compact}
  <span class="cm cm-compact" data-context-meter data-state={v.state} data-tone={v.tone} title="{name}: {v.label}{v.snap.estimated ? ' (estimated)' : ''}">
    {@render ring()}<span class="cm-l num">{v.short}</span>
    {#if v.state === 'known'}<span class="sr" role="meter" aria-label={name} aria-valuemin="0" aria-valuemax={v.snap.window} aria-valuenow={Math.min(v.snap.tokens, v.snap.window)} aria-valuetext={v.aria}></span>
    {:else}<span class="sr">{name}: {v.aria}</span>{/if}
  </span>
{:else}
  <span class="cm" data-context-meter data-state={v.state} data-tone={v.tone}>
    {#if v.state === 'known'}<span class="sr" role="meter" aria-label={name} aria-valuemin="0" aria-valuemax={v.snap.window} aria-valuenow={Math.min(v.snap.tokens, v.snap.window)} aria-valuetext={v.aria}></span>{/if}
    <InfoNote topic={name.toLowerCase()} triggerLabel="{name}: {v.label}. Details" btnClass="cm-btn" data-context-pop>
      {#snippet trigger()}{@render ring()}<span class="cm-l num" data-context-label><span class="cm-abs">{v.label.slice(0, cut)}</span>{v.label.slice(cut)}</span>{/snippet}
      <b>{name}</b>{#each facts as [k, val] (k)}<span class="cm-row"><span class="cm-k">{k}</span><span data-fact={k.toLowerCase()} data-unknown-window={k === 'Window' && v.state === 'unknown' ? '' : undefined}>{val}</span></span>{/each}
      <span class="cm-row cm-foot">Entropy compacts the history at {Math.round(COMPACT_AT * 100)}% of a known window.</span>
    </InfoNote>
  </span>
{/if}
<SpendMark row={spend?.path === spendingPath ? spend.data : null} />
