<script>
  // GitLab for the open project: connection and settings, issues, merge requests and card links.
  // Every call goes through the controller, which holds the token. The page never contacts GitLab itself.
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import Tabs from './Tabs.svelte';
  import ForgeConnection from './ForgeConnection.svelte';
  import ForgeItems from './ForgeItems.svelte';
  import ForgeLinksTab from './ForgeLinksTab.svelte';
  import {ui, need, projectLabel, refreshForgeLinks, refreshCardList} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {settingsView} from '../lib/forge.js';
  let settings = $state(null), err = $state(''), tab = $state('issues'), forProject = '';
  const v = $derived(settingsView(settings));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('gitlab', () => ({tab}));
  const tabs = $derived([{id: 'issues', label: 'Issues'}, {id: 'merge_requests', label: 'Merge requests'}, {id: 'links', label: 'Links', count: ui.forgeLinks?.length}]);
  async function load() {
    const p = ui.project; if (!p) return;
    try { const r = await api(`/projects/${enc(p)}/forge`); if (p === ui.project) { settings = r; err = ''; } } catch (e) { if (p === ui.project) { err = e.status ? `Request failed (${e.status}).` : 'The controller did not respond.'; settings = null; } }
  }
  $effect(() => { const p = ui.project; if (p && p !== forProject) { forProject = p; settings = null; err = ''; load(); refreshForgeLinks(); if (ui.cardList === null) refreshCardList(); } });
</script>

{#if !ui.project}
  <NoProject text="GitLab settings, issues and merge requests belong to one project." />
{:else}
<div class="stack" data-gitlab>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Forge</h2><span class="badge plain" data-forge-kind>GitLab</span><InfoNote topic="the Forge view" data-view-note>Issues, merge requests and card links for {projectLabel(ui.project)}. Only the controller contacts GitLab.</InfoNote></div>
  {#key JSON.stringify([ui.project, ui.auth.required, ui.auth.principal?.id, ui.auth.principal?.role])}
    <ForgeConnection project={ui.project} {settings} error={err} onsaved={load} />
  {/key}
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="GitLab views" idPrefix="gl" /></div>
  <div id="gl-panel" role="tabpanel" aria-labelledby="gl-{tab}">
    {#if tab === 'links'}<ForgeLinksTab project={ui.project} />
    {:else if !settings && err && !/\(404\)/.test(err)}<div class="note bad" role="alert" data-gl-lists-error><b>The lists are not loaded.</b> They need the GitLab settings, and reading them failed: {err}
        <div class="cluster" style="margin-top:var(--s-2)"><button class="btn small" onclick={load} data-gl-retry>Retry</button></div></div>
    {:else if !settings && err}<p class="note warn" role="status" data-gl-lists-error>The lists are not available: this controller has no GitLab endpoint.</p>
    {:else if !settings}<p class="hint">Reading the GitLab settings...</p>
    {:else if !v.gitlab}<div class="empty left" data-choose-project><h3>Choose the GitLab project first</h3><p>{need('GET', '/forge/whoami') ? 'An Operator can test the connection and save a GitLab project. Then you can see' : 'Test the connection, then choose and save a GitLab project to see'} its {tab === 'issues' ? 'issues' : 'merge requests'}.</p></div>
    {:else}{#key `${tab}|${v.gitlab}`}<ForgeItems kind={tab === 'issues' ? 'issue' : 'merge_request'} project={ui.project} gitlab={v.gitlab} />{/key}{/if}
  </div>
</div>
{/if}
