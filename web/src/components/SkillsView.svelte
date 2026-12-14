<script>
  // Skills: SKILL.md knowledge documents. Installed (your records, proposals first reviewed) and Browse skills.sh (a local index of a third-party catalog).
  import InfoNote from './InfoNote.svelte';
  import Tabs from './Tabs.svelte';
  import CatalogPanel from './CatalogPanel.svelte';
  import RegistryBrowser from './RegistryBrowser.svelte';
  import SkillsHub from './SkillsHub.svelte';
  let tab = $state('installed'), reload = $state(0);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('skills', () => ({tab}));
  const tabs = [{id: 'installed', label: 'Installed'}, {id: 'hub', label: 'Skills Hub'}, {id: 'browse', label: 'Browse skills.sh'}];
</script>

<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Skills</h2><InfoNote topic="skills" data-view-note>SKILL.md instructions. Chat adds the text of a trusted, enabled skill to the model request when a message names it with <code>$name</code>. A skill is never run as code.</InfoNote></div>
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Skills views" idPrefix="sk" /></div>
  <div id="sk-panel" role="tabpanel" aria-labelledby="sk-{tab}">
    {#if tab === 'installed'}<p class="hint" data-skills-relation>Installed lists skill records for all projects or for one project. An enabled record is loaded when a message names it with <code>$name</code>. Skills that you pin in Skills Hub are not in this list: they belong to a skill profile.</p>
      <CatalogPanel kind="skill" reloadKey={reload} />
    {:else if tab === 'hub'}<p class="hint" data-skills-relation>Skills Hub pins a reviewed version of a skill for a skill profile. Chat uses a pin when you choose that profile and name the skill with <code>$name</code>. Pins do not show in Installed, and Installed records do not need a pin.</p>
      <SkillsHub />
    {:else}<RegistryBrowser kind="skill" onimported={() => { reload++; }} />
      <p class="hint" data-after-import><button class="link" onclick={() => (tab = 'installed')}>Open Installed</button> to review what you imported.</p>{/if}
  </div>
</div>
