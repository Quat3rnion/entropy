<script>
  import {ui} from '../lib/store.svelte.js';
  import {outcomeUnknown} from '../lib/api.js';
  import {clock} from '../lib/format.js';
  let {limit = 12, target = ''} = $props();
  const list = $derived(ui.receipts.filter(r => !target || r.target === target).slice(0, limit));
</script>

{#if !list.length}
  <p class="hint">{target ? 'No action was taken on this card in this browser tab.' : 'No action has been taken in this browser tab yet.'}</p>
{:else}
  <ul class="rows" aria-label="Action log of this tab">
    {#each list as r (r.at + r.text)}
      <li class="between" style="padding: var(--s-2) var(--s-4)">
        <span class="cluster">
          <span class="badge" data-tone={r.ok ? 'ok' : outcomeUnknown(r.text) ? 'warn' : 'bad'}><span class="shape" aria-hidden="true"></span>{r.ok ? 'accepted' : outcomeUnknown(r.text) ? 'not known' : 'rejected'}</span>
          <span>{r.text}</span>{#if r.target && !target}<span class="faint">{r.target}</span>{/if}
        </span>
        <time class="faint xs num" datetime={r.at} title={clock(r.at)}>{r.at.slice(11, 19)}Z</time>
      </li>
    {/each}
  </ul>
{/if}
