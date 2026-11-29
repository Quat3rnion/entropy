<script>
  import {groupEvents, clock, relTime} from '../lib/format.js';
  let {events} = $props();
  const groups = $derived(groupEvents(events));
</script>

{#each groups as g, i (i)}
  <details class="egroup" open={i === groups.length - 1}>
    <summary><b>{g.label}</b> <span class="count">{g.events.length}</span> <span class="faint">{relTime(g.events[g.events.length - 1].at)}</span></summary>
    <ul class="plain">
      {#each g.events as e (e.seq)}
        <li>
          <div class="ev"><code>{e.kind}</code><span class="grow ellipsis">{e.detail}</span><time class="faint" datetime={e.at} title={clock(e.at)}>{relTime(e.at)}</time></div>
          <details class="raw"><summary>Raw event</summary><pre>{JSON.stringify(e, null, 2)}</pre></details>
        </li>
      {/each}
    </ul>
  </details>
{:else}<p class="hint">No events recorded.</p>{/each}
