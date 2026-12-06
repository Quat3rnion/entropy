<script>
  import {harnessNotice} from '../lib/harnessNotice.js';
  import {clock} from '../lib/format.js';
  let {notice = null, record = '', at = ''} = $props();
  const item = $derived(notice ?? harnessNotice(record));
</script>

<p class="note slim wrap-any" class:info={item?.tone === 'info'} class:warn={item?.tone !== 'info'} data-harness-notice>
  <strong>Harness</strong> &middot; {item?.summary ?? 'Notice details unavailable.'}
  {#if at}<time class="sr" datetime={at}>{clock(at)}</time>{/if}
</p>

<style>
  p { margin: 0; }
  :global(.turn.hist) > p { margin: var(--s-1) var(--s-3); }
  :global([data-chat-density='compact']) p {
    padding: 0 var(--s-2); border-width: 0 0 0 2px; border-radius: 0; background: none;
  }
</style>
