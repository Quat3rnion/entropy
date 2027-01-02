<script>
  // A page an agent rendered (M7.31), in an isolated frame: sandbox="allow-scripts" only (no same origin, so the page cannot read this app,
  // its cookies or storage; no forms, popups or top navigation) and a strict CSP as the first element of the document (no network, no
  // frames). The panel's own policy stops the page from opening another address, and a page that navigates is removed.
  // A theme change restyles the loaded page by message, never by a reload (5.07). The page reports its height and may call
  // window.entropy.submit(data, summary); messages count only from this frame's window,
  // with this frame's channel, and a submit only while onsubmit is set (the row is pending and answerable). The theme tokens are passed in
  // as CSS variables so the page can match the panel.
  import {onMount, untrack} from 'svelte';
  import {SANDBOX, THEME_TOKENS, buildSrcdoc, bridgeMessage, themeMessage, blockFrameNavigation, frameWatch, LOAD_GRACE} from '../lib/interactions.js';
  import {activeTheme} from '../lib/store.svelte.js';
  let {html = '', title = 'Rendered page', canSubmit = false, pending = false, onsubmit = null} = $props();
  let frame = $state(), height = $state(160), left = $state(false), inert = $state(false);
  blockFrameNavigation();
  const channel = Array.from(crypto.getRandomValues(new Uint8Array(12)), b => b.toString(16).padStart(2, '0')).join('');
  let watch = frameWatch(channel);
  function tokens() {
    const cs = getComputedStyle(document.documentElement), out = {};
    const theme = activeTheme().tokens; // colours from the active theme itself, so a switch never reads the previous values
    for (const k of THEME_TOKENS) { const v = theme[k.slice(2)] ?? cs.getPropertyValue(k).trim(); if (v) out[k] = v; }
    return out;
  }
  // 5.07: the document is built from the tokens of the first render only, so a theme change never reloads the page and never loses what
  // the operator typed. A new theme goes to the loaded page as a theme message instead (filtered tokens, this frame's channel), and
  // again on each load, so a page that loads after the change also gets it. Nothing the page holds is copied out or stored.
  const doc = $derived(buildSrcdoc(html, {channel, canSubmit, tokens: untrack(tokens), mode: untrack(() => activeTheme().mode)}));
  const sendTheme = msg => { try { frame?.contentWindow?.postMessage(msg, '*'); } catch { /* the frame is gone */ } };
  $effect(() => { sendTheme(themeMessage(channel, tokens())); });
  function loaded() {
    const win = frame?.contentWindow;
    if (watch.reloaded(win)) { left = true; return; }
    setTimeout(() => {
      if (win !== frame?.contentWindow) return;
      if (watch.replaced(win)) left = true;
      else if (watch.silent(win)) { inert = true; height = Math.max(height, 480); }
    }, LOAD_GRACE);
    sendTheme(themeMessage(channel, untrack(tokens)));
  }
  function again() { watch = frameWatch(channel); height = 160; left = inert = false; }
  onMount(() => {
    const on = ev => {
      if (left) return;
      watch.message(ev, frame?.contentWindow);
      if (inert && !watch.silent(frame?.contentWindow)) inert = false;
      const m = bridgeMessage(ev, {source: frame?.contentWindow, channel, pending, canSubmit: canSubmit && !!onsubmit});
      if (!m) return;
      if (m.type === 'height') height = m.height;
      else if (m.type === 'submit') onsubmit?.(m.data, m.summary);
    };
    addEventListener('message', on);
    return () => removeEventListener('message', on);
  });
</script>

{#if left}
  <div class="note warn stack tight" role="status" data-frame-left>
    <p><b>Page removed.</b> The page tried to open another address. A page from an agent cannot do this.</p>
    <div><button type="button" class="btn small" onclick={again}>Show the page again</button></div>
  </div>
{:else}
  {#if inert}<p class="note warn slim wrap-any" role="status" data-frame-static>This app shows the page but does not run its controls. {canSubmit ? 'To answer' : 'To use the page'}, open the panel in a browser: <code>{location.origin}</code></p>{/if}
  {#key doc}<iframe bind:this={frame} class="ia-frame" sandbox={SANDBOX} srcdoc={doc} {title} style="height:{height}px" referrerpolicy="no-referrer" onload={loaded} data-render-frame></iframe>{/key}
{/if}
