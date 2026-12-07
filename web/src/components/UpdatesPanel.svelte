<script>
  import {need} from '../lib/store.svelte.js';
  import {needText} from '../lib/auth.js';
  import {panelVersion, panelUpdate, connected, checkUpdates, desktopVersion, desktopUpdate} from '../lib/updates.svelte.js';

  const update = $derived(panelUpdate());
  const dupdate = $derived(desktopUpdate());
  const readNeed = $derived(need('GET', '/updates'));
  const checkNeed = $derived(need('POST', '/updates/check'));
</script>

<section class="panel" aria-labelledby="updates-heading">
  <header>
    <h2 id="updates-heading" tabindex="-1">Panel updates</h2>
    <span class="badge" data-tone={update.tone} role="status"><span class="shape" aria-hidden="true"></span>{update.status}</span>
  </header>
  <div class="body">
    <dl class="kv">
      <dt>Panel version</dt><dd><code>{panelVersion}</code></dd>
      {#if dupdate}<dt>Desktop app version</dt><dd data-desktop-version><code>{desktopVersion}</code>
        <span class="badge" data-tone={dupdate.tone}><span class="shape" aria-hidden="true"></span>{dupdate.status}</span></dd>{/if}
      <dt>{update.cached ? 'Last known release' : 'Available release'}</dt>
      <dd>{#if typeof update.release?.version === 'string'}<code>{update.release.version}</code>
        {#if update.release.prerelease}<span class="badge plain">Pre-release</span>{/if}
        {:else}Not available{/if}</dd>
      <dt>Last reported check</dt><dd>{#if Number.isFinite(update.checked)}<time datetime={new Date(update.checked).toISOString()}>{new Date(update.checked).toLocaleString()}</time>{:else}Not reported{/if}</dd>
    </dl>
    {#if readNeed || checkNeed}<p class="hint">{needText(readNeed || checkNeed)}</p>{/if}
    {#if update.message}<p class="note warn">{update.message}</p>{/if}
    <p class="hint">At startup, the controller reuses checks from the past 24 hours. Check now reuses a check from the past minute. Nothing is installed.</p>
    <div class="cluster">
      {#if update.release && update.notes}<a href={update.notes} target="_blank" rel="noopener noreferrer">Release notes on GitHub</a>{/if}
      <button class="btn" disabled={update.busy || !connected() || !!checkNeed || !!readNeed} onclick={() => checkUpdates(true)}>Check now</button>
    </div>
  </div>
</section>
