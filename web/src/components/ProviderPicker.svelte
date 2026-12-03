<script>
  // Add provider (M7.40): a searchable list over the whole preset catalog (GET /api/providers/presets) plus a custom endpoint.
  // Each entry says how it connects and carries official or unofficial badges. Choosing one calls onpick(entry) or onpick('custom').
  import {onMount} from 'svelte';
  import ErrorDetails from './ErrorDetails.svelte';
  import {filterPresets, plainError} from '../lib/management.js';

  let {presets = null, error = '', keyNeed = '', signNeed = '', onpick, onclose, onretry} = $props();
  let q = $state(''), search = $state(), listEl = $state();
  const entries = $derived(filterPresets(presets, q));
  const blocked = e => (e === 'custom' || e.setup !== 'signin' ? keyNeed : signNeed);
  const absent = $derived(/\(404\)/.test(error));
  onMount(() => search?.focus());

  function key(e) {
    const items = [...(listEl?.querySelectorAll('button[data-preset-pick]:not(:disabled)') ?? [])];
    const i = items.indexOf(document.activeElement);
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onclose?.(); }
    else if (e.key === 'ArrowDown') { e.preventDefault(); items[Math.min(items.length - 1, i + 1)]?.focus(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); if (i <= 0) search?.focus(); else items[i - 1]?.focus(); }
    else if (e.key === 'Enter' && e.target === search) { e.preventDefault(); items[0]?.click(); }
  }
</script>

<section class="panel" id="pv-add" aria-labelledby="pv-add-h" data-provider-picker>
  <header><h2 id="pv-add-h">Add a provider</h2><button type="button" class="btn small ghost" onclick={() => onclose?.()}>Close</button></header>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="body" onkeydown={key}>
    <label class="field"><span>Search providers</span>
      <input bind:this={search} bind:value={q} type="search" autocomplete="off" spellcheck="false" placeholder="Name, protocol or sign-in method" aria-controls="pv-add-list"></label>
    {#if keyNeed && signNeed}<p class="hint">Your role cannot add providers.</p>
    {:else if signNeed}<p class="hint" data-sign-need>Sign-in providers need you to sign in to Entropy as an operator. If panel sign-in is off, turn it on in Control Center, Access. API keys and custom endpoints work now.</p>
    {:else if keyNeed}<p class="hint" data-key-need>API keys and custom endpoints need the admin role. You can use the sign-in providers.</p>{/if}
    {#if error && absent}<div class="note warn" role="status" data-presets-absent><p>This controller has no provider catalog. You can still add a custom endpoint.</p><ErrorDetails detail={plainError(error).detail} /></div>
    {:else if error}{@const pe = plainError(error)}<div class="note bad" role="alert" data-presets-error><p>Could not read the provider catalog. {pe.text} You can still add a custom endpoint.</p><div class="cluster"><button type="button" class="btn small" onclick={() => onretry?.()}>Retry</button><ErrorDetails detail={pe.detail} /></div></div>
    {:else if presets === null}<p class="hint" role="status">Loading the provider catalog...</p>{/if}
    <ul class="plain pp-list" id="pv-add-list" aria-label="Providers you can add" bind:this={listEl}>
      {#each entries as e (e.id)}
        <li><button type="button" class="pp-item" data-preset-pick={e.id} disabled={!!blocked(e)} onclick={() => onpick?.(e)}>
          <span class="pp-name">{e.name}</span>
          <span class="badges"><span class="badge plain">{e.method}</span>{#each e.badges as b (b.text)}<span class="badge" data-tone={b.tone}><span class="shape" aria-hidden="true"></span>{b.text}</span>{/each}</span>
          {#if e.kind}<span class="pp-sub faint xs">{e.kind} protocol</span>{/if}
        </button></li>
      {/each}
      {#if presets && !entries.length}<li class="hint pp-none" role="status">No provider in the catalog matches "{q.trim()}".</li>{/if}
      <li><button type="button" class="pp-item pp-custom" data-preset-pick="custom" disabled={!!keyNeed} onclick={() => onpick?.('custom')}>
        <span class="pp-name">Custom endpoint</span><span class="badges"><span class="badge plain">API key or none</span></span>
        <span class="pp-sub faint xs">Any OpenAI- or Anthropic-compatible address, or a local server.</span></button></li>
    </ul>
    <p class="sr" role="status">{entries.length} {entries.length === 1 ? 'provider' : 'providers'} listed.</p>
  </div>
</section>
