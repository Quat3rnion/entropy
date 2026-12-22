<script>
  import {groupEvents, clock, relTime, redactDeep} from '../lib/format.js';
  import Markdown from './Markdown.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {eventLabel, eventSummary} from '../lib/boardText.js';
  let {events} = $props();
  const groups = $derived(groupEvents(events));
  const titles = $derived(new Map((ui.board?.cards ?? []).map(c => [c.id, c.title])));
  const titleOf = id => titles.get(id);
</script>

{#each groups as g, i (i)}
  <details class="disclosure" open={i === groups.length - 1}>
    <summary><b>{g.label}</b> <span class="count">{g.events.length}</span> <span class="faint">{relTime(g.events[g.events.length - 1].at)}</span></summary>
    <div class="dbody">
      <ul class="plain">
        {#each g.events as e (e.seq)}
          <li>
            <div class="ev"><code>{e.kind}</code>{#if !eventLabel(e)}<span class="grow truncate" title={eventSummary(e, titleOf)}>{eventSummary(e, titleOf)}</span>{/if}<time class="faint xs" datetime={e.at} title={clock(e.at)}>{relTime(e.at)}</time></div>
            {#if eventLabel(e)}<p class="ev-label">{eventLabel(e)}</p>{/if}
            <details class="raw"><summary class="faint xs" style="cursor:pointer">Detail and raw event (redacted)</summary>{#if e.detail}<Markdown text={e.detail} label="{e.kind} detail" compact />{/if}<pre>{JSON.stringify(redactDeep(e), null, 2)}</pre></details>
          </li>
        {/each}
      </ul>
    </div>
  </details>
{:else}<p class="hint">No events recorded.</p>{/each}

<style>
  .ev-label { margin: 0; overflow-wrap: anywhere; }
</style>
