<script module>
  // Natural sizes and failures by address, shared by every copy of an image. A streamed answer re-renders its Markdown many times; with this
  // cache a re-rendered image takes its final box at once, so nothing moves.
  const known = new Map(); // src -> {w, h} | {error: true, reason}
</script>

<script>
  // One image in the chat (M7.32): an uploaded file, a screenshot or a generated image, from a controller address only (lib/images.js decides).
  // Loading shows a skeleton of the expected box; once the natural size is known the box keeps it. A failure shows "Image unavailable" with the
  // reason the controller gave (the address is read once more to learn the status). Pressing the image opens the lightbox with the other images
  // of the same message. size: thumb (user attachments, 160px high), inline (answers and tool rows), mini (Zen strip), full (the lightbox).
  import {fitBox, unavailableReason, kindLabel} from '../lib/images.js';
  import {openImage} from '../lib/lightbox.svelte.js';
  import {attachmentRecord} from '../lib/attachrecords.js';
  // lookup: read the attachment record (shared cache) for the file name and kind, for images an answer embedded by ID only.
  let {src, alt = '', name: nameIn = '', kind: kindIn = '', id = '', size = 'inline', interactive = true, shot = undefined, lookup = false} = $props();
  let rec = $state(null);
  $effect(() => { if (lookup && id) { const want = id; attachmentRecord(want).then(x => { if (want === id) rec = x.rec ?? null; }); } });
  const name = $derived(nameIn || rec?.name || '');
  const kind = $derived(kindIn || rec?.kind || '');
  const LIMIT = {thumb: [160, 320], inline: [420, 720], mini: [40, 72], full: [4000, 4000]};
  const SKELETON = {thumb: [160, 120], inline: [320, 180], mini: [54, 40], full: [480, 320]};
  let dims = $state(null), failed = $state(null), checking = $state(false);
  // Before the first paint and on every new address: take what an earlier copy of this image learned.
  $effect.pre(() => { const k = known.get(src); dims = k && !k.error ? k : null; failed = k?.error ? k : null; });
  const box = $derived(dims ? fitBox(dims.w, dims.h, ...LIMIT[size] ?? LIMIT.inline) : null);
  const sk = $derived(SKELETON[size] ?? SKELETON.inline);
  const state = $derived(failed ? 'error' : dims ? 'ok' : 'loading');
  const label = $derived(alt || name || (kind === 'screenshot' ? 'Screenshot' : kind === 'generated' ? 'Generated image' : 'Image'));
  const style = $derived(box ? `--iw:${box.w}px;--ar:${dims.w} / ${dims.h}` : `--iw:${sk[0]}px;--ar:${sk[0]} / ${sk[1]}`);

  function loaded(e) {
    const img = e.currentTarget, d = {w: img.naturalWidth, h: img.naturalHeight};
    if (!(d.w > 0 && d.h > 0)) return broken();
    known.set(src, d); dims = d; failed = null;
  }
  async function broken() {
    if (checking) return; checking = true; let status = 0; const at = src;
    try { const r = await fetch(at, {cache: 'no-store'}); status = r.status; r.body?.cancel?.().catch?.(() => {}); } catch { status = 0; }
    const f = {error: true, reason: unavailableReason(status) || 'The controller could not be reached.'};
    known.set(at, f); if (at === src) failed = f; checking = false;
  }
  function retry() { known.delete(src); failed = null; dims = null; }
</script>

<span class="cimg" data-size={size} data-state={state} data-chat-img data-src={src} data-name={name} data-alt={alt} data-kind={kind} data-id={id}
  data-lightbox={interactive ? undefined : 'false'} aria-busy={state === 'loading' ? 'true' : undefined} {style}>
  {#if failed}
    <span class="cimg-bad" data-image-unavailable>
      <span class="cimg-bad-h">Image unavailable</span>{#if size !== 'mini'}<span class="cimg-bad-r">{label}. {failed.reason}</span>
      <button type="button" class="link xs" onclick={retry}>Retry</button>{:else}<span class="sr">{label}. {failed.reason}</span>{/if}
    </span>
  {:else if interactive}
    <button type="button" class="cimg-btn" aria-label="View {label}{kindLabel(kind) ? `, ${kindLabel(kind)}` : ''}, full size" onclick={e => openImage(e.currentTarget)}>
      {#key src}<img {src} alt={label} loading="lazy" decoding="async" width={dims?.w} height={dims?.h} data-screenshot={shot} onload={loaded} onerror={broken}>{/key}
    </button>
  {:else}
    <span class="cimg-btn">{#key src}<img {src} alt={label} decoding="async" width={dims?.w} height={dims?.h} data-screenshot={shot} onload={loaded} onerror={broken}>{/key}</span>
  {/if}
</span>
