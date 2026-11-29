<script>
  import {groupEvents, clock, relTime, redactText, redactDeep} from '../lib/format.js';
  import Markdown from './Markdown.svelte';
  let {events} = $props();
  const groups = $derived(groupEvents(events));
</script>

{#each groups as g, i (i)}
  <details class="disclosure" open={i === groups.length - 1}>
    <summary><b>{g.label}</b> <span class="count">{g.events.length}</span> <span class="faint">{relTime(g.events[g.events.length - 1].at)}</span></summary>
    <div class="dbody">
      <ul class="plain">
        {#each g.events as e (e.seq)}
          <li>
            <div class="ev"><code>{e.kind}</code><span class="grow truncate" title={redactText(e.detail)}>{redactText(e.detail)}</span><time class="faint xs" datetime={e.at} title={clock(e.at)}>{relTime(e.at)}</time></div>
            <details class="raw"><summary class="faint xs" style="cursor:pointer">Detail and raw event (redacted)</summary>{#if e.detail}<Markdown text={e.detail} label="{e.kind} detail" compact />{/if}<pre>{JSON.stringify(redactDeep(e), null, 2)}</pre></details>
          </li>
        {/each}
      </ul>
    </div>
  </details>
{:else}<p class="hint">No events recorded.</p>{/each}
