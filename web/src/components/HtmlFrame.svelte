<script>
  // A page an agent rendered (M7.31), in an isolated frame: sandbox="allow-scripts" only (no same origin, so the page cannot read this app,
  // its cookies or storage; no forms, popups or top navigation) and a strict CSP as the first element of the document (no network, no
  // frames). The page reports its height and may call window.entropy.submit(data, summary); messages count only from this frame's window,
  // with this frame's channel, and a submit only while onsubmit is set (the row is pending and answerable). The theme tokens are passed in
  // as CSS variables so the page can match the panel.
  import {onMount} from 'svelte';
  import {SANDBOX, THEME_TOKENS, buildSrcdoc, bridgeMessage} from '../lib/interactions.js';
  import {activeTheme} from '../lib/store.svelte.js';
  let {html = '', title = 'Rendered page', canSubmit = false, pending = false, onsubmit = null} = $props();
  let frame = $state(), height = $state(160);
  const channel = Array.from(crypto.getRandomValues(new Uint8Array(12)), b => b.toString(16).padStart(2, '0')).join('');
  function tokens() {
    const cs = getComputedStyle(document.documentElement), out = {};
    const theme = activeTheme().tokens; // colours from the active theme itself, so a switch never reads the previous values
    for (const k of THEME_TOKENS) { const v = theme[k.slice(2)] ?? cs.getPropertyValue(k).trim(); if (v) out[k] = v; }
    return out;
  }
  // The theme is read again when it changes; the page then reloads with the new tokens.
  const doc = $derived((activeTheme().id, buildSrcdoc(html, {channel, canSubmit, tokens: tokens()})));
  onMount(() => {
    const on = ev => {
      const m = bridgeMessage(ev, {source: frame?.contentWindow, channel, pending, canSubmit: canSubmit && !!onsubmit});
      if (!m) return;
      if (m.type === 'height') height = m.height;
      else if (m.type === 'submit') onsubmit?.(m.data, m.summary);
    };
    addEventListener('message', on);
    return () => removeEventListener('message', on);
  });
</script>

<iframe bind:this={frame} class="ia-frame" sandbox={SANDBOX} srcdoc={doc} {title} style="height:{height}px" referrerpolicy="no-referrer" data-render-frame></iframe>
