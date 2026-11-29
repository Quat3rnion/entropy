<script>
  import {onMount} from 'svelte';
  import Tabs from './Tabs.svelte';
  import {probe} from '../lib/api.js';
  import {redactDeep} from '../lib/format.js';

  let tab = $state('installed'), kind = $state('skills'), q = $state(''), state = $state({skills: null, mcp: null});
  const tabs = [{id: 'installed', label: 'Installed'}, {id: 'catalog', label: 'Catalog'}, {id: 'config', label: 'Configuration'}];
  async function load() {
    const [skills, mcp] = await Promise.all([probe('/skills'), probe('/mcp')]);
    state = {skills, mcp};
  }
  onMount(load);
  const cur = $derived(state[kind]);
  const items = $derived(Array.isArray(cur?.data) ? cur.data.filter(i => JSON.stringify(i).toLowerCase().includes(q.trim().toLowerCase())) : []);
  const reason = $derived(cur ? (cur.status === 404 ? 'The controller has no /api/' + (kind === 'mcp' ? 'mcp' : 'skills') + ' endpoint yet (HTTP 404).' : cur.error || 'Unavailable.') : 'Checking...');
</script>

<div class="stack">
<div class="note info" role="note">
  <b>The controller enforces trust.</b> This page is a management surface, not a security boundary. Installs that run code, new permissions and secrets are approved, scoped and stored by the controller, never by this page.
</div>

<section class="panel" aria-labelledby="ex-h">
  <header><h2 id="ex-h">Extensions</h2>
    <div class="cluster">
      <label class="sel"><span class="sr">Type</span><select bind:value={kind}><option value="skills">Skills</option><option value="mcp">MCP servers</option></select></label>
      <label class="search"><span class="sr">Search</span><input type="search" bind:value={q} placeholder="Search {kind === 'mcp' ? 'MCP servers' : 'skills'}"></label>
    </div></header>
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Extension views" idPrefix="ex" /></div>
  <div id="ex-panel" class="body" role="tabpanel" aria-labelledby="ex-{tab}" tabindex="-1">
  {#if tab === 'installed'}
    {#if !cur}<p class="hint">Checking...</p>
    {:else if !cur.ok}<div class="note warn" role="status"><b>Installed {kind === 'mcp' ? 'MCP servers' : 'skills'} are not available.</b> {reason} Nothing is shown rather than inventing a list.</div>
    {:else if !Array.isArray(cur.data)}<p class="note bad" role="alert">The endpoint answered with an unexpected shape, so nothing is listed.</p>
    {:else if !items.length}<p class="hint">{cur.data.length ? 'No entries match the search.' : 'Nothing is installed.'}</p>
    {:else}
      <ul class="plain stack tight">
        {#each items as it, i (it.id ?? it.name ?? i)}
          <li class="item-card">
            <div class="between"><b>{it.name ?? it.id ?? 'unnamed'}</b>
              <span class="badges"><span class="badge plain">{it.scope ?? 'scope unknown'}</span><span class="badge plain" class:off={it.enabled === false}>{it.enabled === false ? 'disabled' : it.enabled === true ? 'enabled' : 'state unknown'}</span>
                {#if it.runs_code}<span class="badge warn"><span class="shape" aria-hidden="true"></span>runs code</span>{/if}</span></div>
            <p class="sub">{it.source ?? 'source not reported'}</p>
            <details class="disclosure"><summary>Configuration (secrets redacted)</summary><div class="dbody"><pre>{JSON.stringify(redactDeep(it), null, 2)}</pre></div></details>
            <div class="cluster" style="margin-top:var(--s-2)">
              {#each ['Enable or disable', 'Test connection', 'Remove'] as label (label)}<button class="btn small" disabled title="The controller exposes no management endpoint for this action">{label}</button>{/each}</div>
          </li>
        {/each}
      </ul>
    {/if}
  {:else if tab === 'catalog'}
    <div class="note warn" role="status"><b>Catalog not available.</b> The controller has no catalog endpoint, so there is nothing to browse or install. When one exists, each entry must show its scope (user, project or global), its source and ref, and whether it runs code or only adds instructions before an install is offered.</div>
  {:else}
    <div class="note warn" role="status"><b>Configuration is read-only for now.</b> The controller has no endpoint to change {kind === 'mcp' ? 'MCP server' : 'skill'} configuration. {kind === 'mcp' ? 'A server entry would hold a transport (URL or stdio command), arguments, environment variables, headers and tool filters.' : 'A skill entry would hold its name, description, instructions, scope and supporting files.'}</div>
    <h4>How secrets are shown</h4>
    <p class="hint">Any field whose name looks secret (key, token, secret, password, authorization, credential, cookie) and any value shaped like a known token is displayed as <code>[redacted]</code>. Entering a secret on this page is not offered because the controller cannot store it yet.</p>
    <pre>{JSON.stringify(redactDeep({command: 'example-server', args: ['--stdio'], env: {API_TOKEN: 'sk-example-not-a-real-token', REGION: 'eu'}}), null, 2)}</pre>
    <p class="hint">The block above is an illustration of redaction, not a configured server.</p>
  {/if}
  </div>
</section>
</div>
