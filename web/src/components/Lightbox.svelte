<script>
  // The chat image lightbox (M7.32), one per page (App.svelte). It is a Dialog: Escape and a press outside close it, Tab stays inside, and focus
  // returns to the image that opened it. Left and Right (and Home, End) move between the images of the same message.
  import Dialog from './Dialog.svelte';
  import ChatImage from './ChatImage.svelte';
  import {lightbox, closeLightbox} from '../lib/lightbox.svelte.js';
  import {galleryStep, kindLabel} from '../lib/images.js';
  const cur = $derived(lightbox.items[lightbox.index] ?? null);
  const count = $derived(lightbox.items.length);
  const title = $derived(cur ? (cur.name || cur.alt || (cur.kind === 'screenshot' ? 'Screenshot' : cur.kind === 'generated' ? 'Generated image' : 'Image')) : 'Image');
  const fileName = $derived(cur?.name || `${cur?.kind === 'screenshot' ? 'screenshot' : 'image'}${cur?.id ? '-' + cur.id : ''}`);
  function go(dir) { if (count > 1) lightbox.index = (lightbox.index + dir + count) % count; }
  function key(e) {
    if (!lightbox.open || e.altKey || e.ctrlKey || e.metaKey) return;
    const t = e.target; if (t?.matches?.('input, textarea, select')) return;
    const n = galleryStep(e.key, lightbox.index, count);
    if (n !== null && count > 1) { e.preventDefault(); lightbox.index = n; }
  }
</script>

<svelte:window onkeydown={key} />
<Dialog {title} onclose={closeLightbox} label="Close the image" variant="lightbox">
  {#if cur}
    <figure class="lb-fig" data-lightbox-image data-src={cur.src}>
      {#key cur.src}<ChatImage src={cur.src} alt={cur.alt} name={cur.name} kind={cur.kind} id={cur.id} size="full" interactive={false} />{/key}
      <figcaption class="lb-cap">
        {#if kindLabel(cur.kind)}<span class="badge plain" data-lightbox-kind>{kindLabel(cur.kind)}</span>{/if}
        {#if cur.alt && cur.alt !== title}<span class="muted small wrap-any">{cur.alt}</span>{/if}
        {#if count > 1}<span class="faint xs num" data-lightbox-pos>{lightbox.index + 1} of {count}</span>
          <span class="sr" aria-live="polite">{title}{cur.alt && cur.alt !== title ? `: ${cur.alt}` : ''}, image {lightbox.index + 1} of {count}</span>{/if}
      </figcaption>
    </figure>
  {/if}
  {#snippet foot()}
    {#if count > 1}<button type="button" class="btn small" data-lightbox-prev onclick={() => go(-1)} aria-label="Previous image">Previous</button>
      <button type="button" class="btn small" data-lightbox-next onclick={() => go(1)} aria-label="Next image">Next</button>{/if}
    <span class="grow"></span>
    {#if cur}<a class="btn small" href={cur.src} target="_blank" rel="noopener noreferrer" data-lightbox-open>Open original</a>
      <a class="btn small" href={cur.src} download={fileName} data-lightbox-download>Download</a>{/if}
  {/snippet}
</Dialog>
