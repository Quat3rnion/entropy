<script>
  // Skills: SKILL.md knowledge documents. Installed (your records, proposals first reviewed) and Browse skills.sh (a local index of a third-party catalog).
  import InfoNote from './InfoNote.svelte';
  import Tabs from './Tabs.svelte';
  import CatalogPanel from './CatalogPanel.svelte';
  import RegistryBrowser from './RegistryBrowser.svelte';
  import SkillsHub from './SkillsHub.svelte';
  let tab = $state('installed'), reload = $state(0);
  const tabs = [{id: 'installed', label: 'Installed'}, {id: 'hub', label: 'Skills Hub'}, {id: 'browse', label: 'Browse skills.sh'}];
</script>

<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Skills</h2><InfoNote topic="skills" data-view-note>SKILL.md instructions. Chat adds the text of a trusted, enabled skill to the model request when a message names it with <code>$name</code>. A skill is never run as code.</InfoNote></div>
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Skills views" idPrefix="sk" /></div>
  <div id="sk-panel" role="tabpanel" aria-labelledby="sk-{tab}">
    {#if tab === 'installed'}<CatalogPanel kind="skill" reloadKey={reload} />
    {:else if tab === 'hub'}<SkillsHub />
    {:else}<RegistryBrowser kind="skill" onimported={() => { reload++; }} />
      <p class="hint" data-after-import><button class="link" onclick={() => (tab = 'installed')}>Open Installed</button> to review what you imported.</p>{/if}
  </div>
</div>
