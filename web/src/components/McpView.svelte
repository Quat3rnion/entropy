<script>
  // MCP servers: external tool servers. Installed (proposals, trusted servers, connect and per-tool access) and Browse registries (local indexes of third-party catalogs).
  import InfoNote from './InfoNote.svelte';
  import Tabs from './Tabs.svelte';
  import CatalogPanel from './CatalogPanel.svelte';
  import RegistryBrowser from './RegistryBrowser.svelte';
  let tab = $state('installed'), reload = $state(0);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('mcp', () => ({tab}));
  const tabs = [{id: 'installed', label: 'Installed'}, {id: 'browse', label: 'Browse registries'}];
</script>

<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">MCP servers</h2><InfoNote topic="MCP servers" data-view-note>External tool servers. Agents can call only the tools you mark read-only.</InfoNote></div>
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="MCP server views" idPrefix="mc" /></div>
  <div id="mc-panel" role="tabpanel" aria-labelledby="mc-{tab}">
    {#if tab === 'installed'}<CatalogPanel kind="mcp" reloadKey={reload} />
    {:else}<RegistryBrowser kind="mcp" onimported={() => { reload++; }} />
      <p class="hint" data-after-import><button class="link" onclick={() => (tab = 'installed')}>Open Installed</button> to review what you imported.</p>{/if}
  </div>
</div>
