<script>
  import {mergingPublication} from '../lib/publication.js';
  import {safeHref} from '../lib/toolfmt.js';
  let {publication} = $props();
  const href = $derived(safeHref(publication?.url));
  const label = $derived(`${publication?.forge === 'GitLab' ? 'MR' : 'PR'} #${publication?.number} · merging`);
</script>

{#if mergingPublication(publication)}
  {#if href}<a class="badge" data-tone="info" data-publish-badge href={href} target="_blank" rel="noopener noreferrer">{label}</a>
  {:else}<span class="badge" data-tone="info" data-publish-badge>{label}</span>{/if}
{/if}
