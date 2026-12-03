<script>
  // Small forge badges for a card: one per linked issue or change. Data comes from the project's link list,
  // read once per board refresh (ui.forgeLinks); this component never fetches.
  import {ui} from '../lib/store.svelte.js';
  import {ref, kindLabel} from '../lib/forge.js';
  import {redactText} from '../lib/format.js';
  let {id, max = 3} = $props();
  const links = $derived((ui.forgeLinks ?? []).filter(l => l.card_id === id));
  const shown = $derived(links.slice(0, max));
</script>

{#each shown as l (l.id)}
  {@const github = l.web_url?.startsWith('https://github.com/')}
  {@const display = github ? (l.kind === 'merge_request' ? 'GitHub pull request' : 'GitHub issue') : `GitLab ${kindLabel(l.kind)}`}
  {@const number = github ? `#${l.iid}` : ref(l.kind, l.iid)}
  <span class="badge plain forge-b" data-forge={l.kind} data-forge-state={l.state} title="{display} {number}: {redactText(l.title)} ({l.state})">
    <svg class="forge-i" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      {#if l.kind === 'merge_request'}<circle cx="3" cy="2.5" r="1.5"/><circle cx="3" cy="9.5" r="1.5"/><circle cx="9" cy="9.5" r="1.5"/><path d="M3 4v4M9 8V5.5A2 2 0 0 0 7 3.5H5.5"/>
      {:else}<circle cx="6" cy="6" r="4.6"/><circle cx="6" cy="6" r="1.2" class="dot"/>{/if}
    </svg><span class="sr">{`${display} `}</span>{number}</span>
{/each}
{#if links.length > shown.length}<span class="badge plain forge-b" title="{links.length - shown.length} more forge links">+{links.length - shown.length}</span>{/if}
