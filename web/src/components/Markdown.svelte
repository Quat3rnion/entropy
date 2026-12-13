<script>
  // Renders agent-written Markdown safely (see lib/markdown.js). Secrets are redacted first. If rendering fails, or Source is chosen,
  // the original text is shown as plain text, so nothing is lost.
  // copy (M7.26): each code block gets a header with its language and a Copy button. The button is made with DOM calls after the
  // sanitised HTML is in place, so the sanitiser never has to allow buttons; it copies the text of that block's <code>.
  // M7.32: each controller image the sanitiser kept (<img class="md-img">) is replaced by a ChatImage (skeleton, unavailable state, lightbox).
  import {mount, unmount, onDestroy} from 'svelte';
  import ChatImage from './ChatImage.svelte';
  import {imageTarget} from '../lib/images.js';
  import {renderMarkdown} from '../lib/markdown.js';
  import {redactText} from '../lib/format.js';
  import {toolExact} from '../lib/tool-text.js';
  let {text = '', redact = true, toggle = false, source = undefined, compact = false, label = 'Text', start = 'rendered', copy = false, toolPreview = false} = $props();
  let view = $state(start), mdEl = $state();
  const shown = $derived(redact ? redactText(text) : String(text ?? ''));
  const showSource = $derived(source ?? view === 'source');
  const r = $derived(showSource ? null : renderMarkdown(shown, {toolPreview}));
  const uid = Math.random().toString(36).slice(2, 7);

  $effect(() => {
    if (!copy || !mdEl || !r?.ok) return; r.html;
    for (const fig of mdEl.querySelectorAll('figure.md-code')) {
      if (fig.querySelector(':scope > .md-code-bar')) continue;
      const cap = fig.querySelector(':scope > figcaption'), bar = document.createElement('div'), name = document.createElement('span'), btn = document.createElement('button');
      bar.className = 'md-code-bar'; name.className = 'md-code-lang'; name.textContent = cap?.textContent || 'code';
      btn.type = 'button'; btn.className = 'md-copy'; btn.textContent = 'Copy'; btn.setAttribute('aria-label', `Copy ${name.textContent} code`);
      bar.append(name, btn); cap?.remove(); fig.prepend(bar);
    }
  });
  // A code block can scroll sideways, so the keyboard must reach it (WCAG scrollable-region-focusable): each <pre> gets tabindex 0 and a name.
  $effect(() => {
    if (!mdEl || !r?.ok) return; r.html;
    for (const pre of mdEl.querySelectorAll('pre')) {
      if (pre.hasAttribute('tabindex')) continue;
      const lang = pre.closest('figure.md-code')?.querySelector(':scope > figcaption, :scope > .md-code-bar .md-code-lang')?.textContent?.trim();
      pre.tabIndex = 0;
      pre.setAttribute('aria-label', `${lang ? `${lang} code` : 'Code'} in ${label}`);
    }
  });
  // 3.07: a streamed answer replaces its HTML on every frame. An image that is still in the new HTML (same address, alt text and
  // position among equal images) keeps its mounted ChatImage: the host is moved into the new HTML instead of mounting a new one, so
  // the image is not torn down and requested again for each frame. Images that left the HTML are unmounted.
  let images = new Map(); // key -> {host, component}
  const dropImages = keep => { for (const [k, v] of images) if (!keep.has(k)) unmount(v.component); };
  $effect(() => {
    if (!mdEl || !r?.ok) { dropImages(new Map()); images = new Map(); return; }
    r.html;
    const next = new Map(), seen = new Map();
    for (const img of mdEl.querySelectorAll('img.md-img')) {
      const src = img.getAttribute('src') ?? '', t = imageTarget(src), alt = img.getAttribute('alt') ?? '';
      if (t.kind === 'external' || t.src !== src) { img.remove(); continue; }
      const base = JSON.stringify([src, alt]), n = seen.get(base) ?? 0; seen.set(base, n + 1);
      const key = `${base}#${n}`, old = images.get(key);
      if (old) { img.replaceWith(old.host); next.set(key, old); continue; }
      const host = document.createElement('span'); host.className = 'md-img-host'; img.replaceWith(host);
      next.set(key, {host, component: mount(ChatImage, {target: host, props: {src, alt, id: t.kind === 'attachment' ? t.id : '', kind: t.kind === 'screenshot' ? 'screenshot' : '', size: 'inline', lookup: t.kind === 'attachment'}})});
    }
    dropImages(next); images = next;
  });
  onDestroy(() => { dropImages(new Map()); images = new Map(); });
  async function onclick(e) {
    const btn = e.target.closest?.('button.md-copy'); if (!btn || !mdEl?.contains(btn)) return;
    const code = btn.closest('figure.md-code')?.querySelector('pre code')?.textContent ?? '';
    try { await navigator.clipboard.writeText(code); btn.textContent = 'Copied'; } catch { btn.textContent = 'Copy failed'; }
    setTimeout(() => { if (btn.isConnected) btn.textContent = 'Copy'; }, 1600);
  }
</script>

<div class="md-wrap" class:compact>
  {#if toggle}
    <div class="seg small" role="group" aria-label="{label} view">
      <button type="button" aria-pressed={!showSource} onclick={() => (view = 'rendered')}>Rendered</button>
      <button type="button" aria-pressed={showSource} onclick={() => (view = 'source')}>Source</button>
    </div>
  {/if}
  {#if showSource}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="md-plain" tabindex="0" aria-label="{label}, Markdown source">{toolPreview ? toolExact(shown) : shown}</pre>
  {:else if r.ok}
    <!-- The HTML comes from lib/markdown.js: raw HTML is escaped, links are checked and DOMPurify cleans it. The click handler only
         serves the Copy buttons that the effect above adds; they are real buttons, so the keyboard reaches them. -->
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="md" data-rendered="true" bind:this={mdEl} onclick={copy ? onclick : undefined}>{@html r.html}</div>
  {:else}
    <p class="note warn" role="status" id="mdw-{uid}">Could not render this as Markdown ({r.error}). The original text is shown as plain text.</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="md-plain" tabindex="0" aria-label="{label}, plain text" aria-describedby="mdw-{uid}">{toolPreview ? toolExact(shown) : shown}</pre>
  {/if}
</div>
