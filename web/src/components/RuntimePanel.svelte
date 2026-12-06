<script>
  // Runtime: what the controller process was started with. These are host settings read once when the process starts; this page cannot change them, and the controller
  // has no endpoint that reports most of them. Each row says what this page can and cannot read. Secret values are never shown, because none is ever returned.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import {ui, refreshHealth} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {relTime} from '../lib/format.js';
  import {RUNTIME} from '../lib/settings.js';

  let roots = $state(null), rootsErr = $state('');
  async function load() { try { roots = await api('/fs/roots'); rootsErr = ''; } catch (e) { rootsErr = e.message; } }
  onMount(() => { load(); refreshHealth(); });
  const origin = typeof location !== 'undefined' ? location.origin : 'unknown';
</script>

<div class="stack">
  <p class="hint"><b>Read-only, and set on the host.</b><InfoNote topic="runtime values"><b>Read-only, and set on the host.</b> These values are fixed when the controller process starts (environment variables or its service file). Change them on the host and restart the controller; nothing here edits them.</InfoNote></p>

  <section class="panel" aria-labelledby="rt-h">
    <header><h2 id="rt-h">Controller process</h2>
      <span class="badge" data-tone={ui.health?.error ? 'bad' : ui.health ? 'ok' : 'unknown'}><span class="shape" aria-hidden="true"></span>{ui.health?.error ? 'unreachable' : ui.health ? ui.health.status : 'checking'}</span></header>
    <div class="body">
      <dl class="kv" data-runtime-facts>
        <dt>Health</dt><dd data-rt-health>{ui.health?.error ? `GET /api/health failed: ${ui.health.error}` : ui.health ? `${ui.health.status}, ${ui.health.ms ?? '?'} ms round trip, checked ${ui.health.at ? relTime(new Date(ui.health.at).toISOString(), ui.now) : 'not yet'}` : 'checking...'}</dd>
        <dt>This page reaches it at</dt><dd><code data-rt-origin>{origin}/api</code> <span class="faint">the same-origin proxy of this page, not the address the controller listens on</span></dd>
      </dl>
      <div class="table-wrap free rt-wrap">
        <table class="data rt-table" data-runtime-table>
          <caption class="sr">Process-start settings of the controller and what this page can read</caption>
          <thead><tr><th scope="col">Setting</th><th scope="col" class="wrap">What it controls</th><th scope="col" class="wrap">What this page can read</th></tr></thead>
          <tbody>
            {#each RUNTIME as r (r.name)}
              <tr data-setting={r.name}>
                <th scope="row" data-label="Setting"><code>{r.name}</code></th>
                <td class="wrap" data-label="What it controls">{r.what}</td>
                <td class="wrap" data-label="What this page can read">
                  {#if r.name === 'ENTROPY_FS_ROOTS'}
                    {#if rootsErr}<span class="bad-t" data-rt-roots-error>GET /api/fs/roots failed: {rootsErr}</span>
                    {:else if !roots}Loading...
                    {:else}<span data-rt-roots-count>{roots.length} {roots.length === 1 ? 'root' : 'roots'}, listed below.</span>{/if}
                  {:else if r.secret}<span class="badge plain" data-secret>secret, never shown</span> <span class="faint">No endpoint returns it.</span>
                  {:else}<span class="badge plain" data-not-exposed>not exposed</span> <span class="faint">No controller endpoint reports it.</span>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="hint">Sign-in: the reads on this page succeed, which means either <code>ENTROPY_REQUIRE_AUTH</code> is off or this browser holds a valid session. They cannot tell which.</p>
    </div>
  </section>

  <section class="panel" aria-labelledby="fr-h">
    <header><h2 id="fr-h">Filesystem roots {#if roots}<span class="count">{roots.length}</span>{/if}</h2><button class="btn small" onclick={load}>Refresh</button></header>
    <div class="body">
      <p class="hint">The directories the file browser and the path pickers may open, from <code>GET /api/fs/roots</code>. A path outside them is refused by the controller.</p>
      {#if rootsErr}<p class="note bad" role="alert">The roots could not be read: {rootsErr}</p>
      {:else if !roots}<p class="hint">Loading...</p>
      {:else if !roots.length}<p class="note warn" role="status" data-roots-empty>The controller reports no filesystem root, so the pickers have nothing to open.</p>
      {:else}<ul class="plain stack tight" aria-label="Filesystem roots">{#each roots as r (r)}<li class="item-card"><code class="wrap-any" data-root>{r}</code></li>{/each}</ul>{/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="ob-h">
    <header><h2 id="ob-h">Telemetry</h2></header>
    <div class="body"><p class="hint" data-otlp>OpenTelemetry export is configured on the host with <code>ENTROPY_OTLP_ENDPOINT</code>. The controller reports neither the endpoint nor whether it is set: <code>POST /api/otlp/export</code> answers "OTLP export is not configured" only when a span is sent, and this page sends none.</p></div>
  </section>
</div>

<style>
  /* CC-9: at 1024 px the Control Center nav leaves too little room for three columns. Stack each row as a card when the panel, not
     the window, is narrow, so the "What this page can read" column is never cut off. */
  .rt-wrap { container-type: inline-size; }
  @container (max-width: 640px) {
    .rt-table thead { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0, 0, 0, 0); }
    .rt-table, .rt-table tbody, .rt-table tr, .rt-table td, .rt-table th[scope='row'] { display: block; width: 100%; }
    .rt-table tr { padding: 10px var(--s-3); border-bottom: 1px solid var(--line); }
    .rt-table td, .rt-table th[scope='row'] { white-space: normal; border: none; padding: 3px 0; text-align: left; max-width: none; min-width: 0; }
    .rt-table td[data-label]::before, .rt-table th[scope='row'][data-label]::before { content: attr(data-label); display: block; font-size: var(--fs-xs); color: var(--muted); font-weight: 400; }
  }
</style>
