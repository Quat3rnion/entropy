<script>
  // The files sent with one user message (M7.32). Images (png, jpeg, webp, gif) show as thumbnails that open the lightbox; other files are chips
  // with the name, the size and a Download link to /api/attachments/:id/content. A live message passes the records it sent; a recorded one passes
  // the IDs from its "attachments" transcript entry, and the records are read with GET /api/attachments/:id (shared cache, read together).
  import ChatImage from './ChatImage.svelte';
  import {attachmentRecords} from '../lib/attachrecords.js';
  import {attachmentSrc, isInlineImage} from '../lib/images.js';
  import {humanSize, shortId} from '../lib/format.js';
  let {ids = [], records = null} = $props();
  let loaded = $state(null), token = 0;
  const key = $derived((ids ?? []).join(','));
  $effect(() => {
    if (records) return;
    const list = key ? key.split(',') : [], my = ++token; loaded = null;
    attachmentRecords(list).then(r => { if (my === token) loaded = r; });
  });
  const rows = $derived(records ? records.map(rec => ({id: rec.id, rec})) : loaded);
  const images = $derived((rows ?? []).filter(r => r.rec && isInlineImage(r.rec.mime) && attachmentSrc(r.rec.id)));
  const files = $derived((rows ?? []).filter(r => !(r.rec && isInlineImage(r.rec.mime) && attachmentSrc(r.rec.id))));
  const count = $derived(records ? records.length : ids.length);
</script>

<div class="att-sent" data-attachments={count}>
  {#if rows === null}<p class="hint xs" data-attachments-loading>Loading {count} {count === 1 ? 'attachment' : 'attachments'}...</p>
  {:else}
    {#if images.length}
      <ul class="plain att-thumbs" aria-label="Attached images">
        {#each images as r (r.id)}<li><ChatImage src={attachmentSrc(r.rec.id)} id={r.rec.id} name={r.rec.name} alt={r.rec.name} kind={r.rec.kind || 'upload'} size="thumb" /></li>{/each}
      </ul>
    {/if}
    {#if files.length}
      <ul class="plain att-files" aria-label="Attached files">
        {#each files as r (r.id)}
          {#if r.rec}
            <li class="att-file" data-attachment-file={r.id}><span class="truncate att-name" title={r.rec.name}>{r.rec.name}</span><span class="faint xs nowrap">{humanSize(r.rec.size)}</span>
              {#if attachmentSrc(r.rec.id)}<a class="xs nowrap" href={attachmentSrc(r.rec.id)} download={r.rec.name} aria-label="Download {r.rec.name}">Download</a>{/if}</li>
          {:else if r.missing}
            <li class="att-file att-gone" data-attachment-missing={r.id}><span>attachment no longer available</span><code class="faint xs" title={r.id}>{shortId(r.id)}</code></li>
          {:else}
            <li class="att-file att-gone" data-attachment-error={r.id} role="alert"><span>The attachment could not be read: {r.error}</span></li>
          {/if}
        {/each}
      </ul>
    {/if}
  {/if}
</div>
